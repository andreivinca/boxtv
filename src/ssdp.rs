//! Descoperirea în rețea (SSDP): televizorul întreabă cine e acolo, iar BoxTV răspunde și se anunță singur.
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use socket2::{Domain, Protocol, Socket, Type};

use crate::worker::stopping;

const GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
const PORT: u16 = 1900;
const EVERY: Duration = Duration::from_secs(30);
/// Cât timp ne consideră televizorul prezenți după un anunț.
const LIFETIME: u32 = 70;
const KINDS: [&str; 4] = [
    "upnp:rootdevice",
    "urn:schemas-upnp-org:device:MediaServer:1",
    "urn:schemas-upnp-org:service:ContentDirectory:1",
    "urn:schemas-upnp-org:service:ConnectionManager:1",
];

/// (adresa noastră, masca) pentru fiecare rețea IPv4.
fn networks() -> Vec<(Ipv4Addr, Ipv4Addr)> {
    let all = if_addrs::get_if_addrs().unwrap_or_default();
    all.into_iter()
        .filter_map(|i| match i.addr {
            if_addrs::IfAddr::V4(a) if !a.ip.is_loopback() => Some((a.ip, a.netmask)),
            _ => None,
        })
        .collect()
}

/// Adresa la care ne găsește `peer`. Celor din afara rețelei locale nu le răspundem, ca să nu fim folosiți la atacuri.
fn facing(networks: &[(Ipv4Addr, Ipv4Addr)], peer: Ipv4Addr) -> Option<Ipv4Addr> {
    networks.iter().find(|(ip, mask)| ip.to_bits() & mask.to_bits() == peer.to_bits() & mask.to_bits()).map(|n| n.0)
}

pub fn address_for(peer: Ipv4Addr) -> Option<Ipv4Addr> {
    facing(&networks(), peer)
}

/// Întreabă rețeaua cine e de felul `kind`; întoarce adresa fiecăruia și cea a descrierii lui.
pub fn search(kind: &str, wait: Duration) -> Result<Vec<(Ipv4Addr, String)>> {
    let nets = networks();
    let socket: UdpSocket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?.into();
    socket.set_read_timeout(Some(Duration::from_millis(200)))?;
    let ask = format!("M-SEARCH * HTTP/1.1\r\nHOST: {GROUP}:{PORT}\r\nMAN: \"ssdp:discover\"\r\nMX: 2\r\nST: {kind}\r\n\r\n");
    let (start, mut asked) = (Instant::now(), 0);
    let mut found: Vec<(Ipv4Addr, String)> = vec![];
    let mut buffer = [0; 2048];
    while start.elapsed() < wait {
        // UDP poate pierde pachete, deci întrebăm de două ori.
        if asked < 2 && start.elapsed() >= Duration::from_millis(700) * asked {
            asked += 1;
            for (ip, _) in &nets {
                // O rețea fără multicast nu le oprește pe celelalte.
                let _ = socket2::SockRef::from(&socket).set_multicast_if_v4(ip).and_then(|()| socket.send_to(ask.as_bytes(), (GROUP, PORT)));
            }
        }
        let Ok((size, SocketAddr::V4(from))) = socket.recv_from(&mut buffer) else { continue };
        let reply = String::from_utf8_lossy(&buffer[..size]);
        let location = reply.lines().filter_map(|l| l.split_once(':')).find(|(k, _)| k.trim().eq_ignore_ascii_case("location")).map(|(_, v)| v.trim().to_string());
        // Descrierea trebuie să fie chiar pe aparatul care a răspuns.
        let Some(url) = location.filter(|u| u.strip_prefix("http://").and_then(|r| r.split(['/', ':']).next()) == Some(&from.ip().to_string())) else { continue };
        if facing(&nets, *from.ip()).is_some() && !found.iter().any(|f| f.1 == url) && found.len() < 32 {
            found.push((*from.ip(), url));
        }
    }
    Ok(found)
}

/// Filmele se dau doar în casă: nici prin VPN, nici din internet.
pub fn is_local(peer: IpAddr) -> bool {
    match peer.to_canonical() {
        IpAddr::V4(ip) => ip.is_loopback() || facing(&networks(), ip).is_some(),
        IpAddr::V6(ip) => ip.is_loopback(),
    }
}

fn usn(uuid: &str, kind: &str) -> String {
    if kind == uuid { kind.into() } else { format!("{uuid}::{kind}") }
}

/// Ce căutare ne privește și cu ce răspundem la ea.
fn wanted(message: &str, uuid: &str) -> Vec<String> {
    let mut lines = message.lines();
    if !lines.next().is_some_and(|l| l.starts_with("M-SEARCH * HTTP/1.")) {
        return vec![];
    }
    let header = |name: &str| {
        lines.clone().filter_map(|l| l.split_once(':')).find(|(k, _)| k.trim().eq_ignore_ascii_case(name)).map_or("", |(_, v)| v.trim())
    };
    if header("man") != "\"ssdp:discover\"" {
        return vec![];
    }
    let all = || KINDS.iter().copied().chain([uuid]).map(String::from);
    match header("st") {
        "ssdp:all" => all().collect(),
        st => all().filter(|k| k == st).collect(),
    }
}

fn receiver() -> io::Result<UdpSocket> {
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    // Portul 1900 e comun: îl pot asculta și alte programe de pe același calculator.
    s.set_reuse_address(true)?;
    s.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, PORT).into())?;
    s.set_read_timeout(Some(Duration::from_secs(1)))?;
    Ok(s.into())
}

fn announce(uuid: &str, server: &str, port: u16, alive: bool) {
    for (ip, _) in networks() {
        let send = || -> io::Result<()> {
            let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
            s.bind(&SocketAddrV4::new(ip, 0).into())?;
            s.set_multicast_if_v4(&ip)?;
            s.set_multicast_ttl_v4(4)?;
            for kind in KINDS.iter().copied().chain([uuid]) {
                let head = format!("NOTIFY * HTTP/1.1\r\nHOST: {GROUP}:{PORT}\r\nNT: {kind}\r\nUSN: {}\r\n", usn(uuid, kind));
                let rest = if alive {
                    format!("NTS: ssdp:alive\r\nCACHE-CONTROL: max-age={LIFETIME}\r\nLOCATION: http://{ip}:{port}/rootDesc.xml\r\nSERVER: {server}\r\n\r\n")
                } else {
                    "NTS: ssdp:byebye\r\n\r\n".into()
                };
                s.send_to((head + &rest).as_bytes(), &SocketAddrV4::new(GROUP, PORT).into())?;
            }
            Ok(())
        };
        // O rețea fără multicast, de exemplu un VPN, nu le oprește pe celelalte.
        let _ = send();
    }
}

/// Rulează până la oprirea BoxTV sau până la o eroare.
pub fn run(uuid: &str, server: &str, port: u16) -> Result<()> {
    let socket = receiver().context("Portul UDP 1900, prin care televizorul găsește BoxTV, nu poate fi folosit")?;
    let (mut last, mut nets) = (None::<Instant>, vec![]);
    let mut buffer = [0; 2048];
    while !stopping() {
        if last.is_none_or(|t| t.elapsed() >= EVERY) {
            nets = networks();
            for (ip, _) in &nets {
                // O rețea deja adăugată dă eroare; una revenită după o întrerupere trebuie adăugată din nou.
                let _ = socket.join_multicast_v4(&GROUP, ip);
            }
            announce(uuid, server, port, true);
            last = Some(Instant::now());
        }
        let (size, from) = match socket.recv_from(&mut buffer) {
            Ok((size, SocketAddr::V4(from))) => (size, from),
            Ok(_) => continue,
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted) => continue,
            Err(e) => return Err(e).context("Căutările din rețea nu mai pot fi citite"),
        };
        let Some(ip) = facing(&nets, *from.ip()) else { continue };
        for kind in wanted(&String::from_utf8_lossy(&buffer[..size]), uuid) {
            let answer = format!(
                "HTTP/1.1 200 OK\r\nCACHE-CONTROL: max-age={LIFETIME}\r\nST: {kind}\r\nUSN: {}\r\nEXT:\r\nSERVER: {server}\r\n\
                 LOCATION: http://{ip}:{port}/rootDesc.xml\r\nContent-Length: 0\r\n\r\n",
                usn(uuid, &kind)
            );
            let _ = socket.send_to(answer.as_bytes(), from);
        }
    }
    announce(uuid, server, port, false);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_only_what_concerns_us() {
        let ask = |st: &str| format!("M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMan: \"ssdp:discover\"\r\nMX: 3\r\nst:{st}\r\n\r\n");
        assert_eq!(wanted(&ask("ssdp:all"), "uuid:x").len(), 5);
        assert_eq!(wanted(&ask("urn:schemas-upnp-org:device:MediaServer:1"), "uuid:x"), ["urn:schemas-upnp-org:device:MediaServer:1"]);
        assert_eq!(wanted(&ask("uuid:x"), "uuid:x"), ["uuid:x"]);
        assert!(wanted(&ask("urn:schemas-upnp-org:device:MediaRenderer:1"), "uuid:x").is_empty());
        assert!(wanted("NOTIFY * HTTP/1.1\r\nST: ssdp:all\r\n\r\n", "uuid:x").is_empty() && wanted("", "uuid:x").is_empty());
    }

    #[test]
    fn answers_only_the_local_network() {
        let ip = |s: &str| s.parse::<Ipv4Addr>().unwrap();
        let nets = [(ip("172.17.0.1"), ip("255.255.0.0")), (ip("192.168.1.141"), ip("255.255.255.0"))];
        assert_eq!(facing(&nets, ip("192.168.1.149")), Some(ip("192.168.1.141")));
        assert_eq!(facing(&nets, ip("8.8.8.8")), None);
        assert!(is_local("127.0.0.1".parse().unwrap()) && !is_local("8.8.8.8".parse().unwrap()));
    }
}
