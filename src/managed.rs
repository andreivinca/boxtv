//! Transmission și ReadyMedia pornite de BoxTV, fără root și separat de cele instalate ca servicii de sistem.
use std::fs::{self, File};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use crate::config::{Config, DLNA_PORT, RPC_PORT};

const PEER_PORT: u16 = 51414;

/// Programele de sistem pot sta în `sbin`, care pe unele distribuții lipsește din PATH-ul utilizatorului.
pub fn find(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .chain(["/usr/sbin", "/usr/local/sbin", "/sbin", "/usr/bin", "/usr/local/bin"].map(PathBuf::from))
        .map(|dir| dir.join(program))
        .find(|p| p.is_file())
}

pub struct Service {
    log: PathBuf,
    child: Option<Child>,
    /// Comanda și configurarea cu care rulează; dacă se schimbă, îl repornim.
    running: String,
    retry: Instant,
    pub error: String,
}

impl Service {
    pub fn new(log: PathBuf) -> Self {
        Self { log, child: None, running: String::new(), retry: Instant::now(), error: String::new() }
    }

    fn keep(&mut self, mut command: Command, config: &str) -> Result<()> {
        let wanted = format!("{command:?}\n{config}");
        if self.running != wanted {
            self.stop();
            self.running = wanted;
            self.retry = Instant::now();
        }
        if let Some(child) = &mut self.child {
            let Some(status) = child.try_wait()? else { return Ok(()) };
            self.child = None;
            self.retry = Instant::now() + Duration::from_secs(5);
            let log = fs::read(&self.log).unwrap_or_default();
            let log = String::from_utf8_lossy(&log);
            let last = log.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or_default();
            self.error = format!("S-a oprit ({status}). {}", last.chars().take(300).collect::<String>());
            eprintln!("{}: {}", self.log.display(), self.error);
        }
        if Instant::now() < self.retry {
            return Ok(());
        }
        let log = File::create(&self.log)?;
        command.stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log).process_group(0);
        // SAFETY: prctl este sigur între fork și exec. Dacă BoxTV cade, se opresc și ele.
        unsafe {
            command.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
        self.child = Some(command.spawn().context("Nu poate fi pornit")?);
        Ok(())
    }

    pub fn alive(&mut self) -> bool {
        self.child.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(None)))
    }

    /// Transmission își salvează progresul la oprire, deci îi lăsăm timp.
    pub fn stop(&mut self) {
        let Some(mut child) = self.child.take() else { return };
        // SAFETY: procesul e al nostru și nu a fost încă așteptat, deci PID-ul nu poate fi refolosit.
        unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
        for _ in 0..150 {
            if !matches!(child.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = child.kill();
        let _ = child.wait();
    }

    pub fn transmission(&mut self, program: &Path, cfg: &Config, data: &Path) -> Result<()> {
        let mut c = Command::new(program);
        c.arg("-f").arg("-g").arg(data.join("transmission"));
        c.args(["-T", "-r", "127.0.0.1", "-a", "127.0.0.1", "-p", &RPC_PORT.to_string(), "-P", &PEER_PORT.to_string()]);
        c.arg("-w").arg(&cfg.complete).arg("--incomplete-dir").arg(&cfg.incomplete);
        self.keep(c, "")
    }

    pub fn dlna(&mut self, program: &Path, cfg: &Config, data: &Path) -> Result<()> {
        let dir = data.join("minidlna");
        fs::create_dir_all(&dir)?;
        let conf = dlna_config(&cfg.library, &dir, default_interface().as_deref());
        let file = dir.join("minidlna.conf");
        fs::write(&file, &conf)?;
        let mut c = Command::new(program);
        c.arg("-S").arg("-f").arg(&file).arg("-P").arg(dir.join("minidlna.pid"));
        self.keep(c, &conf)
    }
}

fn dlna_config(library: &Path, dir: &Path, interface: Option<&str>) -> String {
    let (library, dir) = (library.display(), dir.display());
    let interface = interface.map_or(String::new(), |i| format!("network_interface={i}\n"));
    format!(
        "port={DLNA_PORT}\n{interface}friendly_name=BoxTV\nmedia_dir=V,{library}\ndb_dir={dir}\nlog_dir={dir}\n\
         inotify=yes\nnotify_interval=30\nroot_container=B\nstrict_dlna=no\nenable_tivo=no\n"
    )
}

/// ReadyMedia folosește doar câteva interfețe, iar cele Docker ar putea-o lăsa pe dinafară pe cea din LAN.
fn default_interface() -> Option<String> {
    route(&fs::read_to_string("/proc/net/route").ok()?)
}

fn route(table: &str) -> Option<String> {
    table
        .lines()
        .skip(1)
        .map(|l| l.split_whitespace().collect::<Vec<_>>())
        .filter(|c| c.len() > 7 && c[1] == "00000000" && c[7] == "00000000")
        .min_by_key(|c| c[6].parse::<u32>().unwrap_or(u32::MAX))
        .map(|c| c[0].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_default_route() {
        let head = "Iface Destination Gateway Flags RefCnt Use Metric Mask MTU Window IRTT\n";
        let rows = "docker0 000011AC 00000000 0001 0 0 0 0000FFFF 0 0 0\nwlan0 00000000 0101A8C0 0003 0 0 600 00000000 0 0 0\n\
                    eth0 00000000 0101A8C0 0003 0 0 100 00000000 0 0 0\n";
        assert_eq!(route(&format!("{head}{rows}")).as_deref(), Some("eth0"));
        assert_eq!(route(head), None);
    }

    #[test]
    fn restarts_only_when_needed_and_reports_failures() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Service::new(dir.path().join("log"));
        let sleep = |n: &str| { let mut c = Command::new("sleep"); c.arg(n); c };
        s.keep(sleep("30"), "").unwrap();
        let first = s.child.as_ref().unwrap().id();
        s.keep(sleep("30"), "").unwrap();
        assert_eq!(s.child.as_ref().unwrap().id(), first);
        s.keep(sleep("31"), "").unwrap();
        assert_ne!(s.child.as_ref().unwrap().id(), first);
        s.stop();
        let mut bad = Command::new("sh");
        bad.args(["-c", "echo port ocupat; exit 3"]);
        let again = |s: &mut Service| { let mut c = Command::new("sh"); c.args(["-c", "echo port ocupat; exit 3"]); s.keep(c, "").unwrap() };
        s.keep(bad, "").unwrap();
        for _ in 0..50 {
            again(&mut s);
            if !s.error.is_empty() { break; }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(s.error.contains("port ocupat") && s.child.is_none(), "{}", s.error);
    }
}
