//! VPN doar pentru torrente: fișierul WireGuard al utilizatorului, pornirea tunelului și ce se vede în Setări.
//! Cât e pornit, Transmission nu are altă ieșire; dacă VPN-ul cade, descărcările așteaptă.
use std::fs::{self, DirBuilder, File};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, prelude::BASE64_STANDARD};
use serde::Serialize;

use crate::config::RPC_PORT;
use crate::db::Db;
use crate::managed::find;
use crate::tunnel::{HEADER, Seen, Tunnel};

/// Cât poate avea calea unui socket local, cu tot cu numele lui.
const LONGEST: usize = 90;

// --- Fișierul de la furnizor ------------------------------------------------------

#[derive(Clone, PartialEq)]
pub struct Conf {
    pub private: [u8; 32],
    pub public: [u8; 32],
    pub preshared: Option<[u8; 32]>,
    pub address: Ipv4Addr,
    pub dns: Vec<Ipv4Addr>,
    pub endpoint: String,
    pub mtu: usize,
}

impl Conf {
    /// Mesajele de eroare nu conțin valori din fișier: acolo e cheia privată.
    pub fn parse(text: &str) -> Result<Self> {
        let (mut section, mut all, mut peers) = (String::new(), vec![], 0);
        for line in text.trim_start_matches('\u{feff}').lines() {
            let line = line.split('#').next().unwrap_or_default().trim();
            if line.starts_with('[') {
                section = line.to_ascii_lowercase();
                peers += usize::from(section == "[peer]");
            } else if let Some((key, value)) = line.split_once('=') {
                all.push((section.clone(), key.trim().to_ascii_lowercase(), value.trim().to_string()));
            }
        }
        ensure!(peers > 0 && all.iter().any(|(s, ..)| s == "[interface]"), "Nu e un fișier WireGuard. Ia de la furnizor fișierul .conf pentru WireGuard, nu pentru OpenVPN");
        ensure!(peers == 1, "Fișierul are mai multe servere. Alege unul cu un singur [Peer]");
        // Adresele pot fi pe un rând sau pe mai multe.
        let list = |section: &str, key: &str| -> Vec<String> {
            let values = all.iter().filter(|(s, k, _)| s == section && k == key);
            values.flat_map(|(.., v)| v.split(',')).map(|v| v.trim().to_string()).filter(|v| !v.is_empty()).collect()
        };
        let key = |section: &str, name: &str, what: &str| -> Result<Option<[u8; 32]>> {
            let Some(text) = list(section, name).into_iter().next() else { return Ok(None) };
            let bytes = BASE64_STANDARD.decode(text).ok().and_then(|b| b.try_into().ok());
            Ok(Some(bytes.with_context(|| format!("{what} din fișier nu e o cheie WireGuard"))?))
        };
        let v4 = |values: Vec<String>| values.into_iter().filter_map(|v| v.split('/').next()?.parse::<Ipv4Addr>().ok()).collect::<Vec<_>>();
        let routes = list("[peer]", "allowedips");
        ensure!(routes.iter().any(|r| r.contains('.') && (r.ends_with("/0") || r.ends_with("/1"))), "Fișierul nu trimite tot traficul prin VPN (AllowedIPs fără 0.0.0.0/0)");
        let endpoint = list("[peer]", "endpoint").into_iter().next().context("Din fișier lipsește serverul (Endpoint)")?;
        ensure!(endpoint.rsplit_once(':').is_some_and(|(host, port)| !host.is_empty() && port.parse::<u16>().is_ok_and(|p| p > 0)), "Serverul din fișier (Endpoint) nu are un port valid");
        let mut dns = v4(list("[interface]", "dns"));
        dns.truncate(4);
        if dns.is_empty() {
            // Întrebările pleacă tot prin VPN.
            dns = vec![Ipv4Addr::new(9, 9, 9, 9), Ipv4Addr::new(1, 1, 1, 1)];
        }
        let mtu = list("[interface]", "mtu").first().map_or(Ok(1420), |m| m.parse()).ok().filter(|m| (576..=1500).contains(m));
        Ok(Self {
            private: key("[interface]", "privatekey", "PrivateKey")?.context("Din fișier lipsește cheia privată (PrivateKey)")?,
            public: key("[peer]", "publickey", "PublicKey")?.context("Din fișier lipsește cheia serverului (PublicKey)")?,
            preshared: key("[peer]", "presharedkey", "PresharedKey")?,
            address: v4(list("[interface]", "address")).into_iter().next().context("Din fișier lipsește adresa IPv4 (Address). Un VPN doar cu IPv6 nu e suportat")?,
            dns,
            endpoint,
            mtu: mtu.context("MTU din fișier nu e valid")?,
        })
    }
}

/// Scrie un fișier pe care îl poate citi doar utilizatorul, întreg sau deloc.
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    // Un rest mai vechi ar putea avea alte drepturi.
    let _ = fs::remove_file(&tmp);
    let mut file = File::options().write(true).create_new(true).mode(0o600).open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(tmp, path)?;
    Ok(())
}

// --- Starea -----------------------------------------------------------------------

#[derive(Serialize)]
pub struct State {
    pub on: bool,
    /// off, busy, ok sau bad.
    pub kind: &'static str,
    pub text: String,
    pub file: String,
    pub server: String,
    pub test: String,
}

/// Ce îi trebuie lui Transmission ca să folosească tunelul.
#[derive(Clone)]
pub struct Exit {
    pub dir: PathBuf,
    pub mtu: usize,
    /// Un tunel nou are socketuri noi, deci și Transmission trebuie repornit.
    pub number: u64,
}

struct Running {
    conf: Conf,
    exit: Exit,
    since: Instant,
    stop: Arc<AtomicBool>,
    seen: Arc<Mutex<Seen>>,
    threads: Vec<JoinHandle<()>>,
}

impl Running {
    fn start(conf: Conf, dir: &Path, number: u64) -> Result<Self> {
        ensure!(find("transmission-daemon").is_some_and(|p| supported(&p)), "Transmission-ul din sistem nu știe de VPN. Folosește-l pe cel din arhiva BoxTV");
        let text = dir.to_str().context("Calea folderului cu date nu e validă")?;
        // Calea ajunge și în adresa dată lui curl.
        ensure!(text.len() <= LONGEST && !text.contains([' ', '%', '#', '?', '@', ':']), "Calea {text} e prea lungă sau are spații. Alege alta cu BOXTV_DATA");
        if !dir.is_dir() {
            DirBuilder::new().mode(0o700).create(dir)?;
        }
        let (stop, seen) = (Arc::new(AtomicBool::new(false)), Arc::new(Mutex::new(Seen::default())));
        let tunnel = Tunnel::open(conf.clone(), dir).context("Nu pot pregăti VPN-ul")?;
        let rpc = TcpListener::bind(("127.0.0.1", RPC_PORT)).with_context(|| format!("Portul {RPC_PORT} e ocupat"))?;
        rpc.set_nonblocking(true)?;
        let (stopped, reported) = (stop.clone(), seen.clone());
        let network = thread::spawn(move || {
            if let Err(e) = tunnel.run(&stopped, |s| *reported.lock().unwrap() = s) {
                eprintln!("VPN: {e:#}");
            }
        });
        let (stopped, socket) = (stop.clone(), dir.join("rpc"));
        let commands = thread::spawn(move || forward(&rpc, &socket, &stopped));
        let exit = Exit { dir: dir.into(), mtu: conf.mtu, number };
        Ok(Self { conf, exit, since: Instant::now(), stop, seen, threads: vec![network, commands] })
    }

    fn alive(&self) -> bool {
        !self.threads.iter().any(|t| t.is_finished())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

/// Transmission nu poate deschide porturi cât e în VPN, așa că îi ducem noi comenzile, pe aceeași adresă ca de obicei.
fn forward(listener: &TcpListener, socket: &Path, stop: &AtomicBool) {
    while !stop.load(Ordering::Relaxed) {
        let mut wait = libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: un singur descriptor, deschis cât trăiește `listener`.
        unsafe { libc::poll(&mut wait, 1, 200) };
        let Ok((client, _)) = listener.accept() else { continue };
        let Ok(server) = UnixStream::connect(socket) else { continue };
        let _ = (client.set_nonblocking(false), client.set_nodelay(true));
        let (Ok(c), Ok(s)) = (client.try_clone(), server.try_clone()) else { continue };
        fn carry(mut from: impl Read, mut to: impl Write, end: impl FnOnce()) {
            let _ = io::copy(&mut from, &mut to);
            end();
        }
        thread::spawn(move || carry(&c, &s, || _ = s.shutdown(Shutdown::Write)));
        thread::spawn(move || carry(&server, &client, || _ = client.shutdown(Shutdown::Both)));
    }
}

pub struct Vpn {
    db: Db,
    file: PathBuf,
    dir: PathBuf,
    running: Mutex<Option<Running>>,
    number: AtomicU64,
    error: Mutex<String>,
    test: Mutex<String>,
    /// Pagina care răspunde cu adresa celui care întreabă.
    address_url: String,
}

impl Vpn {
    pub fn new(db: Db, data: &Path) -> Self {
        Self {
            db,
            file: data.join("vpn.conf"),
            dir: data.join("vpn"),
            running: Mutex::default(),
            number: AtomicU64::new(0),
            error: Mutex::default(),
            test: Mutex::default(),
            address_url: std::env::var("BOXTV_ADDRESS_URL").unwrap_or_else(|_| "http://www.cloudflare.com/cdn-cgi/trace".into()),
        }
    }

    pub fn on(&self) -> Result<bool> {
        Ok(self.db.option("vpn")?.as_deref() == Some("1"))
    }

    fn conf(&self) -> Result<Conf> {
        Conf::parse(&fs::read_to_string(&self.file).context("Nu pot citi fișierul VPN. Încarcă-l din nou în Setări → Securitate")?)
    }

    /// Păstrează fișierul primit și pornește VPN-ul.
    pub fn save(&self, name: &str, text: &str) -> Result<()> {
        Conf::parse(text)?;
        write_private(&self.file, text.as_bytes())?;
        self.db.set_option("vpn_file", &name.chars().filter(|c| !c.is_control()).take(80).collect::<String>())?;
        self.db.set_option("vpn", "1")
    }

    pub fn switch(&self, on: bool) -> Result<()> {
        if on {
            self.conf()?;
        }
        self.db.set_option("vpn", if on { "1" } else { "0" })
    }

    pub fn delete(&self) -> Result<()> {
        ensure!(!self.on()?, "Oprește întâi VPN-ul");
        match fs::remove_file(&self.file) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    /// Aduce tunelul la setările salvate. `stop_torrents` e chemată înainte de orice schimbare, ca Transmission să nu rămână
    /// pornit cu setările vechi. O eroare înseamnă că nu are voie să pornească.
    pub fn keep(&self, stop_torrents: impl FnOnce()) -> Result<Option<Exit>> {
        let result = self.update(stop_torrents);
        *self.error.lock().unwrap() = result.as_ref().err().map(|e| format!("{e:#}")).unwrap_or_default();
        result
    }

    fn update(&self, stop_torrents: impl FnOnce()) -> Result<Option<Exit>> {
        let mut running = self.running.lock().unwrap();
        let wanted = if self.on()? { self.conf().map(Some) } else { Ok(None) };
        let same = match (&wanted, &*running) {
            (Ok(Some(c)), Some(r)) => *c == r.conf && r.alive(),
            (Ok(None), None) => true,
            _ => false,
        };
        if !same {
            stop_torrents();
            *running = None;
            self.test.lock().unwrap().clear();
            if let Some(conf) = wanted? {
                *running = Some(Running::start(conf, &self.dir, self.number.fetch_add(1, Ordering::Relaxed))?);
            }
        }
        Ok(running.as_ref().map(|r| r.exit.clone()))
    }

    pub fn stop(&self) {
        *self.running.lock().unwrap() = None;
    }

    pub fn state(&self) -> Result<State> {
        let on = self.on()?;
        let conf = self.file.is_file().then(|| self.conf());
        let error = self.error.lock().unwrap().clone();
        // Cât se schimbă tunelul, Transmission se oprește în liniște; pagina nu așteaptă după el.
        let running = self.running.try_lock();
        let waits = "Descărcările așteaptă; nu pornesc fără VPN.";
        let (kind, text) = match running.as_deref() {
            _ if !on => ("off", "Oprit. Torrentele folosesc conexiunea obișnuită.".into()),
            _ if !error.is_empty() => ("bad", format!("{}. {waits}", error.trim_end_matches('.'))),
            Err(_) | Ok(None) => ("busy", "Pornește…".into()),
            Ok(Some(r)) => match r.seen.lock().unwrap().clone() {
                s if s.connected => ("ok", "Conectat. Torrentele trec doar prin VPN.".into()),
                s if !s.error.is_empty() => ("bad", format!("{} {waits}", s.error)),
                _ if r.since.elapsed() < Duration::from_secs(15) => ("busy", "Se conectează…".into()),
                _ => ("bad", format!("Serverul VPN nu răspunde. {waits}")),
            },
        };
        let server = conf.and_then(Result::ok).map(|c| c.endpoint).unwrap_or_default();
        let file = if self.file.is_file() { self.db.option("vpn_file")?.filter(|n| !n.is_empty()).unwrap_or("vpn.conf".into()) } else { String::new() };
        Ok(State { on, kind, text, file, server, test: self.test.lock().unwrap().clone() })
    }

    /// Întreabă o pagină publică ce adresă vede, o dată prin VPN și o dată direct.
    pub fn check(&self) -> Result<String> {
        let dir = self.running.try_lock().ok().and_then(|r| r.as_ref().filter(|r| r.seen.lock().unwrap().connected).map(|r| r.exit.dir.clone()));
        let dir = dir.context("VPN-ul nu e conectat")?;
        let inside = address(&through(&dir, &self.address_url).context("Pagina de verificare nu răspunde prin VPN")?)?;
        let direct = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(10))).build().new_agent();
        let outside = direct.get(&self.address_url).call().ok().and_then(|mut r| r.body_mut().read_to_string().ok());
        let text = match outside.and_then(|t| address(&t).ok()) {
            Some(own) if own.0 == inside.0 => bail!("Prin VPN se vede aceeași adresă ca fără el: {}", own.0),
            Some(own) => format!("Ceilalți văd adresa {}{}. Conexiunea ta obișnuită are {}{}.", inside.0, inside.1, own.0, own.1),
            None => format!("Ceilalți văd adresa {}{}.", inside.0, inside.1),
        };
        *self.test.lock().unwrap() = text.clone();
        Ok(text)
    }
}

/// Adresa și, între paranteze, țara.
fn address(page: &str) -> Result<(String, String)> {
    let get = |key: &str| page.lines().find_map(|l| l.strip_prefix(key)).map(|v| v.trim().to_string());
    let ip = get("ip=").filter(|v| v.parse::<std::net::IpAddr>().is_ok()).context("Pagina de verificare a răspuns neașteptat")?;
    Ok((ip, get("loc=").filter(|l| l.len() == 2).map(|l| format!(" ({l})")).unwrap_or_default()))
}

/// O pagină simplă, cerută prin tunel, exact pe drumul torrentelor.
fn through(dir: &Path, url: &str) -> Result<String> {
    let (host, path) = url.strip_prefix("http://").and_then(|u| u.split_once('/')).context("Adresă de verificare greșită")?;
    let (name, port) = host.split_once(':').map_or(Ok((host, 80)), |(n, p)| p.parse::<u16>().map(|p| (n, p)))?;
    let open = || -> Result<UnixStream> {
        let s = UnixStream::connect(dir.join("stream"))?;
        s.set_read_timeout(Some(Duration::from_secs(10)))?;
        Ok(s)
    };
    let mut ask = open()?;
    ask.write_all(&[b"D", &[u8::try_from(name.len())?][..], name.as_bytes()].concat())?;
    let mut header = [0; HEADER];
    header[0] = 4;
    ask.read_exact(&mut header[1..5]).context("DNS nu răspunde prin VPN")?;
    header[17..].copy_from_slice(&port.to_be_bytes());
    let mut s = open()?;
    s.write_all(&header)?;
    s.write_all(format!("GET /{path} HTTP/1.0\r\nHost: {host}\r\nConnection: close\r\n\r\n").as_bytes())?;
    let mut reply = String::new();
    s.take(64 << 10).read_to_string(&mut reply)?;
    let (head, body) = reply.split_once("\r\n\r\n").context("Răspuns întrerupt")?;
    ensure!(head.split(' ').nth(1) == Some("200"), "Pagina de verificare a refuzat cererea");
    Ok(body.into())
}

/// Dacă Transmission-ul acesta știe să iasă doar prin tunel; cel din sistem nu știe.
fn supported(program: &Path) -> bool {
    fs::read(program).is_ok_and(|b| b.windows(13).any(|w| w == b"TR_TUNNEL_MTU"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmk=";

    fn sample(interface: &str, peer: &str) -> String {
        format!("[Interface]\nPrivateKey = {KEY}\n{interface}\n[Peer]\nPublicKey = {KEY}\n{peer}\n")
    }

    #[test]
    fn provider_files() {
        let good = Conf::parse(&sample("Address = 10.2.0.2/32, fd00::2/128\nDNS = 10.2.0.1, fd00::1, home.lan\n# Bouncing = 5", "AllowedIPs = 0.0.0.0/0,::/0\nEndpoint = nl.example.com:51820")).unwrap();
        assert_eq!((good.address, good.dns, good.mtu, good.endpoint.as_str()), (Ipv4Addr::new(10, 2, 0, 2), vec![Ipv4Addr::new(10, 2, 0, 1)], 1420, "nl.example.com:51820"));
        let bare = Conf::parse(&sample("address=10.0.0.2\nMTU=1280", "allowedips=0.0.0.0/1, 128.0.0.0/1\nendpoint=[2001:db8::1]:51820")).unwrap();
        assert!(bare.dns.len() == 2 && bare.mtu == 1280 && bare.preshared.is_none());
        let peer = "AllowedIPs = 0.0.0.0/0\nEndpoint = 1.2.3.4:51820";
        for (text, why) in [
            ("client\nremote vpn.example.com 1194".into(), "OpenVPN"),
            (sample("Address = fd00::2/128", peer), "IPv6"),
            (sample("Address = 10.0.0.2", "AllowedIPs = 10.0.0.0/24\nEndpoint = 1.2.3.4:51820"), "tot traficul"),
            (sample("Address = 10.0.0.2", "AllowedIPs = 0.0.0.0/0"), "Endpoint"),
            (sample("Address = 10.0.0.2", "AllowedIPs = 0.0.0.0/0\nEndpoint = 1.2.3.4"), "port"),
            (sample("Address = 10.0.0.2\nMTU = 90", peer), "MTU"),
            (sample("Address = 10.0.0.2", &format!("{peer}\n[Peer]\nPublicKey = {KEY}")), "mai multe"),
            (sample("Address = 10.0.0.2", peer).replace(KEY, "secret"), "PrivateKey"),
        ] {
            let error = format!("{:#}", Conf::parse(&text).err().expect(why));
            assert!(error.contains(why) && !error.contains("secret"), "{error}");
        }
    }

    #[test]
    fn nothing_starts_without_a_valid_file() {
        let dir = tempfile::tempdir().unwrap();
        let vpn = Vpn::new(Db::open(&dir.path().join("boxtv.db")).unwrap(), dir.path());
        assert!(vpn.keep(|| panic!("nimic de schimbat")).unwrap().is_none());
        assert!(vpn.switch(true).is_err() && vpn.save("x.conf", "nimic").is_err() && !vpn.on().unwrap());
        // Pornit, dar fișierul a dispărut: Transmission e oprit și nu are voie să pornească.
        vpn.db.set_option("vpn", "1").unwrap();
        let stopped = std::cell::Cell::new(false);
        assert!(vpn.keep(|| stopped.set(true)).is_err() && stopped.get());
        assert!(vpn.state().unwrap().kind == "bad" && vpn.delete().is_err());
        vpn.switch(false).unwrap();
        assert!(vpn.keep(|| {}).unwrap().is_none() && vpn.state().unwrap().kind == "off");
    }

    #[test]
    fn address_page() {
        assert_eq!(address("fl=1\nip=185.1.2.3\nloc=NL\n").unwrap(), ("185.1.2.3".into(), " (NL)".into()));
        assert_eq!(address("ip=185.1.2.3").unwrap().1, "");
        assert!(address("<html>").is_err());
    }
}
