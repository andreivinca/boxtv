//! WireGuard în memorie: BoxTV ține singur legătura VPN, fără root și fără interfață de rețea în sistem.
//! Transmission ajunge la ea doar prin două socketuri locale din `dir`:
//! - `stream`: o conexiune TCP. Începe cu antetul (familie, adresă, port) sau cu SOCKS5, folosit de curl.
//!   `D`, lungimea și un nume întorc adresa IPv4 a numelui.
//! - `udp`: pachete UDP, fiecare cu același antet înainte.
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{SocketAddr, ToSocketAddrs};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use boringtun::noise::{Tunn, TunnResult};
use boringtun::x25519::{PublicKey, StaticSecret};
use mio::net::{UdpSocket, UnixDatagram, UnixListener, UnixStream};
use mio::{Events, Interest, Poll, Token};
use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::{dns, tcp, udp};
use smoltcp::time::{Duration as Wait, Instant as Clock};
use smoltcp::wire::{DnsQueryType, HardwareAddress, IpAddress, IpCidr, IpEndpoint, Ipv4Address};

use crate::vpn::Conf;

/// Familia (4), adresa (16 octeți) și portul (2).
pub const HEADER: usize = 19;
pub const PEER_PORT: u16 = 51414;
/// Un server sănătos răspunde la salut în mult mai puțin.
const ANSWER: Duration = Duration::from_secs(8);
const RETRY: Duration = Duration::from_secs(10);

// --- Pachetele dintre WireGuard și conexiuni --------------------------------------

struct Phy {
    rx: VecDeque<Vec<u8>>,
    tx: VecDeque<Vec<u8>>,
    mtu: usize,
}
struct Rx(Vec<u8>);
struct Tx<'a>(&'a mut VecDeque<Vec<u8>>);

impl RxToken for Rx {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}

impl TxToken for Tx<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut packet = vec![0; len];
        let result = f(&mut packet);
        self.0.push_back(packet);
        result
    }
}

impl Device for Phy {
    type RxToken<'a> = Rx;
    type TxToken<'a> = Tx<'a>;
    fn receive(&mut self, _: Clock) -> Option<(Rx, Tx<'_>)> {
        Some((Rx(self.rx.pop_front()?), Tx(&mut self.tx)))
    }
    fn transmit(&mut self, _: Clock) -> Option<Tx<'_>> {
        (self.tx.len() < 256).then_some(Tx(&mut self.tx))
    }
    fn capabilities(&self) -> DeviceCapabilities {
        let mut c = DeviceCapabilities::default();
        (c.medium, c.max_transmission_unit) = (Medium::Ip, self.mtu);
        c
    }
}

// --- Legătura cu serverul VPN -----------------------------------------------------

struct Server {
    tunn: Tunn,
    socket: Option<UdpSocket>,
    buffer: Vec<u8>,
    /// De când așteptăm răspuns la salut.
    asked: Option<Instant>,
    tried: Instant,
}

impl Server {
    fn new(conf: &Conf) -> Self {
        let tunn = Tunn::new(StaticSecret::from(conf.private), PublicKey::from(conf.public), conf.preshared, Some(25), rand_index(), None);
        Self { tunn, socket: None, buffer: vec![0; 65536], asked: None, tried: Instant::now() }
    }

    fn send(socket: &Option<UdpSocket>, asked: &mut Option<Instant>, packet: &[u8]) {
        if packet[0] == 1 {
            asked.get_or_insert_with(Instant::now);
        }
        // Un pachet netrimis e ca unul pierdut pe drum.
        if let Some(s) = socket {
            let _ = s.send(packet);
        }
    }

    fn output(&mut self, packet: &[u8]) {
        if let TunnResult::WriteToNetwork(b) = self.tunn.encapsulate(packet, &mut self.buffer) {
            Self::send(&self.socket, &mut self.asked, b);
        }
    }

    /// Un pachet de la server; întoarce ce era pentru noi.
    fn input(&mut self, datagram: &[u8]) -> Option<Vec<u8>> {
        match self.tunn.decapsulate(None, datagram, &mut self.buffer) {
            TunnResult::WriteToTunnelV4(p, _) => return Some(p.to_vec()),
            TunnResult::WriteToNetwork(b) => {
                // Răspunsul la salut, acceptat.
                if datagram.first() == Some(&2) {
                    self.asked = None;
                }
                Self::send(&self.socket, &mut self.asked, b);
            }
            _ => return None,
        }
        while let TunnResult::WriteToNetwork(b) = self.tunn.decapsulate(None, &[], &mut self.buffer) {
            Self::send(&self.socket, &mut self.asked, b);
        }
        None
    }

    fn connected(&self) -> bool {
        self.tunn.time_since_last_handshake().is_some() && self.asked.is_none_or(|a| a.elapsed() < ANSWER)
    }

    /// Un socket nou: serverul sau rețeaua acestui calculator și-au putut schimba adresa.
    fn open(&mut self, endpoint: &str, poll: &Poll) -> Result<()> {
        self.tried = Instant::now();
        let all: Vec<SocketAddr> = endpoint.to_socket_addrs().context("Nu găsesc serverul VPN. Merge internetul?")?.collect();
        let to = all.iter().find(|a| a.is_ipv4()).or(all.first()).context("Serverul VPN nu are adresă")?;
        let mut socket = UdpSocket::bind(if to.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" }.parse()?)?;
        socket.connect(*to).context("Nu ajung la serverul VPN. Merge internetul?")?;
        let size: libc::c_int = 4 << 20;
        for option in [libc::SO_RCVBUF, libc::SO_SNDBUF] {
            // SAFETY: descriptorul e deschis, iar valoarea are mărimea declarată.
            unsafe { libc::setsockopt(socket.as_raw_fd(), libc::SOL_SOCKET, option, (&raw const size).cast(), 4) };
        }
        poll.registry().register(&mut socket, Token(0), Interest::READABLE)?;
        self.socket = Some(socket);
        if let TunnResult::WriteToNetwork(b) = self.tunn.format_handshake_initiation(&mut self.buffer, true) {
            Self::send(&self.socket, &mut self.asked, b);
        }
        Ok(())
    }

    fn tick(&mut self) {
        if let TunnResult::WriteToNetwork(b) = self.tunn.update_timers(&mut self.buffer) {
            Self::send(&self.socket, &mut self.asked, b);
        }
    }
}

fn random() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    std::collections::hash_map::RandomState::new().build_hasher().finish()
}

fn rand_index() -> u32 {
    (random() >> 40) as u32
}

// --- Cererile lui Transmission ----------------------------------------------------

enum Step {
    Ask { body: Vec<u8>, greeted: bool },
    Name { query: dns::QueryHandle, port: Option<u16> },
    Connect { socks: bool },
    Open,
}

struct Conn {
    stream: UnixStream,
    tcp: Option<SocketHandle>,
    step: Step,
    readable: bool,
    writable: bool,
    /// Transmission nu mai trimite nimic.
    ended: bool,
    /// Transmission a închis de tot.
    gone: bool,
}

#[derive(PartialEq)]
enum Next {
    Keep,
    Drop,
}

/// Câți octeți mai trebuie citiți din cerere; None = e întreagă.
fn missing(b: &[u8], greeted: bool) -> Result<Option<usize>> {
    let with_length = |at: usize, rest: usize| b.get(at).map_or(at + 1, |n| at + rest + *n as usize);
    let need = match (b.first(), greeted) {
        (None, _) => 1,
        (Some(5), true) => match b.get(3) {
            None => 4,
            Some(1) => 10,
            Some(3) => with_length(4, 3),
            _ => bail!("adresă nesuportată"),
        },
        (Some(4), false) => HEADER,
        (Some(b'D' | 5), false) => with_length(1, 1),
        _ => bail!("cerere necunoscută"),
    };
    Ok(need.checked_sub(b.len()).filter(|n| *n > 0))
}

fn v4(b: &[u8]) -> IpAddress {
    Ipv4Address::new(b[0], b[1], b[2], b[3]).into()
}

fn port(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[b.len() - 2], b[b.len() - 1]])
}

struct Net {
    phy: Phy,
    iface: Interface,
    sockets: SocketSet<'static>,
    dns: SocketHandle,
    udp: SocketHandle,
    next_port: u16,
}

impl Net {
    fn new(conf: &Conf) -> Result<Self> {
        let mut phy = Phy { rx: VecDeque::new(), tx: VecDeque::new(), mtu: conf.mtu };
        let mut config = Config::new(HardwareAddress::Ip);
        config.random_seed = random();
        let mut iface = Interface::new(config, &mut phy, Clock::now());
        iface.update_ip_addrs(|a| _ = a.push(IpCidr::new(conf.address.into(), 32)));
        iface.routes_mut().add_default_ipv4_route(conf.address).map_err(|e| anyhow!("rută: {e:?}"))?;
        let mut sockets = SocketSet::new(vec![]);
        let servers: Vec<IpAddress> = conf.dns.iter().map(|a| (*a).into()).collect();
        let dns = sockets.add(dns::Socket::new(&servers, vec![]));
        let packets = |n: usize, bytes: usize| udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; n], vec![0; bytes]);
        let mut u = udp::Socket::new(packets(4096, 4 << 20), packets(1024, 1 << 20));
        u.bind(PEER_PORT).map_err(|e| anyhow!("UDP: {e:?}"))?;
        let udp = sockets.add(u);
        Ok(Self { phy, iface, sockets, dns, udp, next_port: 20000 + (random() % 40000) as u16 })
    }

    fn poll(&mut self) {
        self.iface.poll(Clock::now(), &mut self.phy, &mut self.sockets);
    }

    fn resolve(&mut self, name: &[u8]) -> Result<dns::QueryHandle> {
        let name = std::str::from_utf8(name)?;
        self.sockets
            .get_mut::<dns::Socket>(self.dns)
            .start_query(self.iface.context(), name, DnsQueryType::A)
            .map_err(|e| anyhow!("DNS: {e:?}"))
    }

    fn connect(&mut self, to: IpAddress, port: u16) -> Result<SocketHandle> {
        let buffer = |bytes: usize| tcp::SocketBuffer::new(vec![0; bytes]);
        let mut s = tcp::Socket::new(buffer(1 << 20), buffer(256 << 10));
        s.set_congestion_control(tcp::CongestionControl::Cubic);
        s.set_nagle_enabled(false);
        s.set_timeout(Some(Wait::from_secs(60)));
        self.next_port = if self.next_port >= 65000 { 20000 } else { self.next_port + 1 };
        s.connect(self.iface.context(), IpEndpoint::new(to, port), self.next_port).map_err(|e| anyhow!("conectare: {e:?}"))?;
        Ok(self.sockets.add(s))
    }

    /// Cererea întreagă devine pasul următor.
    fn start(&mut self, c: &mut Conn, body: &[u8], greeted: bool) -> Result<Step> {
        Ok(match (body[0], greeted) {
            (4, _) => {
                c.tcp = Some(self.connect(v4(&body[1..]), port(body))?);
                Step::Connect { socks: false }
            }
            (b'D', _) => Step::Name { query: self.resolve(&body[2..])?, port: None },
            (_, false) => {
                c.stream.write_all(&[5, 0])?;
                Step::Ask { body: vec![], greeted: true }
            }
            _ => {
                ensure!(body[1] == 1, "doar CONNECT");
                if body[3] == 1 {
                    c.tcp = Some(self.connect(v4(&body[4..]), port(body))?);
                    Step::Connect { socks: true }
                } else {
                    Step::Name { query: self.resolve(&body[5..body.len() - 2])?, port: Some(port(body)) }
                }
            }
        })
    }

    /// Duce o conexiune cât se poate de departe fără să aștepte.
    fn drive(&mut self, c: &mut Conn) -> Result<Next> {
        loop {
            match &mut c.step {
                Step::Ask { body, greeted } => {
                    if let Some(n) = missing(body, *greeted)? {
                        let at = body.len();
                        body.resize(at + n, 0);
                        let read = c.stream.read(&mut body[at..]);
                        body.truncate(at + *read.as_ref().unwrap_or(&0));
                        match read {
                            Ok(0) => return Ok(Next::Drop),
                            Ok(_) => continue,
                            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                                c.readable = false;
                                return Ok(Next::Keep);
                            }
                            Err(e) => return Err(e.into()),
                        }
                    }
                    let (body, greeted) = (std::mem::take(body), *greeted);
                    c.step = self.start(c, &body, greeted)?;
                }
                Step::Name { query, port } => {
                    let found = match self.sockets.get_mut::<dns::Socket>(self.dns).get_query_result(*query) {
                        Err(dns::GetQueryResultError::Pending) => return Ok(Next::Keep),
                        other => other.ok().and_then(|all| all.first().copied()),
                    };
                    // Întrebarea nu mai există, deci nici `close` nu mai are ce anula.
                    let port = *port;
                    c.step = Step::Connect { socks: true };
                    let found = found.context("nume negăsit")?;
                    let Some(port) = port else {
                        let IpAddress::Ipv4(a) = found;
                        c.stream.write_all(&a.octets())?;
                        return Ok(Next::Drop);
                    };
                    c.tcp = Some(self.connect(found, port)?);
                }
                Step::Connect { socks } => {
                    let s = self.sockets.get::<tcp::Socket>(c.tcp.context("fără conexiune")?);
                    if s.state() == tcp::State::SynSent {
                        return Ok(if c.gone { Next::Drop } else { Next::Keep });
                    }
                    ensure!(s.may_send(), "refuzat");
                    if *socks {
                        c.stream.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0])?;
                    }
                    c.step = Step::Open;
                }
                Step::Open => return self.copy(c),
            }
        }
    }

    fn copy(&mut self, c: &mut Conn) -> Result<Next> {
        let s = self.sockets.get_mut::<tcp::Socket>(c.tcp.context("fără conexiune")?);
        /// Câți octeți au trecut și ce a răspuns socketul.
        fn moved(r: io::Result<usize>) -> (usize, io::Result<usize>) {
            (*r.as_ref().unwrap_or(&0), r)
        }
        while c.readable && !c.ended && s.can_send() {
            match s.send(|b| moved(c.stream.read(b))).map_err(|e| anyhow!("{e:?}"))? {
                Ok(0) => {
                    c.ended = true;
                    s.close();
                }
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => c.readable = false,
                Err(e) => return Err(e.into()),
            }
        }
        while c.writable && s.can_recv() {
            match s.recv(|b| moved(c.stream.write(b))).map_err(|e| anyhow!("{e:?}"))? {
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => c.writable = false,
                Err(e) => return Err(e.into()),
            }
        }
        let finished = !s.may_recv() && s.recv_queue() == 0 || c.gone && c.ended && s.send_queue() == 0;
        Ok(if finished { Next::Drop } else { Next::Keep })
    }

    fn close(&mut self, c: &Conn) {
        if let Step::Name { query, .. } = c.step {
            self.sockets.get_mut::<dns::Socket>(self.dns).cancel_query(query);
        }
        if let Some(h) = c.tcp {
            self.sockets.get_mut::<tcp::Socket>(h).abort();
            self.poll();
            self.sockets.remove(h);
        }
    }
}

// --- Bucla ------------------------------------------------------------------------

/// Ce știe interfața despre legătură.
#[derive(Default, Clone)]
pub struct Seen {
    pub connected: bool,
    pub error: String,
}

pub struct Tunnel {
    conf: Conf,
    poll: Poll,
    server: Server,
    net: Net,
    listener: UnixListener,
    local: UnixDatagram,
    client: PathBuf,
}

impl Tunnel {
    /// Socketurile locale există de la început, și când serverul încă nu răspunde: Transmission așteaptă la ele.
    pub fn open(conf: Conf, dir: &Path) -> Result<Self> {
        for name in ["stream", "udp"] {
            match fs::remove_file(dir.join(name)) {
                Err(e) if e.kind() != ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        let (mut listener, mut local) = (UnixListener::bind(dir.join("stream"))?, UnixDatagram::bind(dir.join("udp"))?);
        let poll = Poll::new()?;
        poll.registry().register(&mut listener, Token(1), Interest::READABLE)?;
        poll.registry().register(&mut local, Token(2), Interest::READABLE)?;
        Ok(Self { server: Server::new(&conf), net: Net::new(&conf)?, conf, poll, listener, local, client: dir.join("udp-client") })
    }

    pub fn run(mut self, stop: &AtomicBool, report: impl Fn(Seen)) -> Result<()> {
        let (mut conns, mut next) = (HashMap::<usize, Conn>::new(), 10usize);
        let (mut server_ready, mut local_ready, mut busy) = (true, true, true);
        let (mut events, mut buffer, mut ticked) = (Events::with_capacity(1024), vec![0u8; 65536], None::<Instant>);
        let mut error = String::new();
        while !stop.load(Ordering::Relaxed) {
            if ticked.is_none_or(|t| t.elapsed() > Duration::from_millis(250)) {
                self.server.tick();
                if !self.server.connected() && (ticked.is_none() || self.server.tried.elapsed() > RETRY) {
                    error = self.server.open(&self.conf.endpoint, &self.poll).err().map(|e| format!("{e}")).unwrap_or_default();
                    server_ready = true;
                }
                report(Seen { connected: self.server.connected(), error: error.clone() });
                ticked = Some(Instant::now());
            }
            let longest = Duration::from_millis(100);
            let wait = match self.net.iface.poll_delay(Clock::now(), &self.net.sockets) {
                _ if busy => Duration::ZERO,
                Some(d) => longest.min(Duration::from_micros(d.total_micros())),
                None => longest,
            };
            match self.poll.poll(&mut events, Some(wait)) {
                Err(e) if e.kind() != ErrorKind::Interrupted => return Err(e.into()),
                _ => {}
            }
            for e in &events {
                match e.token().0 {
                    0 => server_ready = true,
                    1 => while let Ok((mut stream, _)) = self.listener.accept() {
                        self.poll.registry().register(&mut stream, Token(next), Interest::READABLE | Interest::WRITABLE)?;
                        let step = Step::Ask { body: vec![], greeted: false };
                        conns.insert(next, Conn { stream, tcp: None, step, readable: true, writable: true, ended: false, gone: false });
                        next += 1;
                    },
                    2 => local_ready = true,
                    t => if let Some(c) = conns.get_mut(&t) {
                        c.readable |= e.is_readable();
                        c.writable |= e.is_writable();
                        c.gone |= e.is_write_closed();
                    },
                }
            }
            self.receive(&mut server_ready, &mut buffer);
            self.send_udp(&mut local_ready, &mut buffer);
            self.net.poll();
            self.receive_udp(&mut buffer);
            let gone: Vec<usize> = conns.iter_mut().filter_map(|(id, c)| (!matches!(self.net.drive(c), Ok(Next::Keep))).then_some(*id)).collect();
            for id in gone {
                if let Some(c) = conns.remove(&id) {
                    self.net.close(&c);
                }
            }
            self.net.poll();
            while let Some(p) = self.net.phy.tx.pop_front() {
                self.server.output(&p);
            }
            busy = server_ready || local_ready && self.net.sockets.get::<udp::Socket>(self.net.udp).can_send() || !self.net.phy.rx.is_empty();
        }
        Ok(())
    }

    fn receive(&mut self, ready: &mut bool, buffer: &mut [u8]) {
        for _ in 0..128 {
            let Some(socket) = self.server.socket.as_ref().filter(|_| *ready) else { break };
            match socket.recv(buffer) {
                Ok(n) => self.net.phy.rx.extend(self.server.input(&buffer[..n])),
                // „Connection refused” vine o dată pentru fiecare pachet trimis, deci putem citi mai departe.
                Err(e) if e.kind() == ErrorKind::ConnectionRefused => {}
                Err(_) => *ready = false,
            }
        }
        *ready &= self.server.socket.is_some();
    }

    fn send_udp(&mut self, ready: &mut bool, buffer: &mut [u8]) {
        let socket = self.net.sockets.get_mut::<udp::Socket>(self.net.udp);
        for _ in 0..128 {
            if !*ready || !socket.can_send() {
                break;
            }
            match self.local.recv(buffer) {
                // Prea mare pentru tunel: se pierde, iar µTP învață mărimea potrivită.
                Ok(n) if n > HEADER && buffer[0] == 4 && n - HEADER + 28 <= self.conf.mtu => {
                    let _ = socket.send_slice(&buffer[HEADER..n], IpEndpoint::new(v4(&buffer[1..]), port(&buffer[..HEADER])));
                }
                Ok(_) => {}
                Err(_) => *ready = false,
            }
        }
    }

    fn receive_udp(&mut self, buffer: &mut [u8]) {
        let socket = self.net.sockets.get_mut::<udp::Socket>(self.net.udp);
        while let Ok((data, from)) = socket.recv() {
            let IpAddress::Ipv4(a) = from.endpoint.addr;
            let end = HEADER + data.len();
            if end > buffer.len() {
                continue;
            }
            buffer[..HEADER].fill(0);
            buffer[0] = 4;
            buffer[1..5].copy_from_slice(&a.octets());
            buffer[17..HEADER].copy_from_slice(&from.endpoint.port.to_be_bytes());
            buffer[HEADER..end].copy_from_slice(data);
            let _ = self.local.send_to(&buffer[..end], &self.client);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_read_exactly() {
        let need = |b: &[u8], greeted| missing(b, greeted).unwrap();
        assert_eq!((need(&[], false), need(&[4], false), need(&[4; HEADER], false)), (Some(1), Some(HEADER - 1), None));
        assert_eq!((need(b"D", false), need(b"D\x03ab", false), need(b"D\x03abc", false)), (Some(1), Some(1), None));
        assert_eq!((need(&[5, 1], false), need(&[5, 1, 0], false)), (Some(1), None));
        assert_eq!((need(&[5, 1, 0, 1], true), need(&[5, 1, 0, 3, 2], true), need(b"\x05\x01\x00\x03\x02ab\x00\x50", true)), (Some(6), Some(4), None));
        assert!(missing(&[9], false).is_err() && missing(&[5, 1, 0, 4], true).is_err() && missing(b"D", true).is_err());
    }
}
