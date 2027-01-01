//! Programele folosite de BoxTV și Transmission, pornit fără root și separat de cel instalat ca serviciu de sistem.
use std::ffi::OsString;
use std::fs::{self, File};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use crate::config::{Config, RPC_PORT};

const PEER_PORT: u16 = 51414;

/// Programele incluse stau în `programe`, lângă executabil. Cine compilează din surse le are în sistem.
pub fn find(program: &str) -> Option<PathBuf> {
    included(program).or_else(|| installed(program))
}

fn included(name: &str) -> Option<PathBuf> {
    static DIR: LazyLock<Option<PathBuf>> = LazyLock::new(|| Some(std::env::current_exe().ok()?.parent()?.join("programe")));
    DIR.as_ref().map(|d| d.join(name)).filter(|p| p.is_file())
}

/// `find`, dar o eroare clară în loc de nimic.
pub fn command(program: &str) -> Result<Command> {
    Ok(Command::new(find(program).with_context(|| format!("Lipsește programul {program}"))?))
}

/// FFmpeg-ul inclus nu poate folosi placa video (NVENC, VAAPI); pentru codecurile pe care nu le are îl încercăm pe cel din sistem.
pub fn ffmpeg_for(args: &[OsString]) -> Result<Command> {
    static ENCODERS: LazyLock<String> = LazyLock::new(|| {
        let listed = included("ffmpeg").and_then(|f| Command::new(f).args(["-v", "quiet", "-encoders"]).output().ok());
        listed.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
    });
    let missing = |codec: &str| codec != "copy" && !ENCODERS.lines().any(|l| l.split_whitespace().nth(1) == Some(codec));
    let special = included("ffmpeg").is_some()
        && args.windows(2).any(|a| (a[0] == "-c:v" || a[0] == "-c:a") && a[1].to_str().is_some_and(missing));
    let mut ffmpeg = match installed("ffmpeg").filter(|_| special) {
        Some(system) => Command::new(system),
        None => command("ffmpeg")?,
    };
    // O conversie nu trebuie să întrerupă filmul la care se uită cineva.
    // SAFETY: ambele sunt apeluri de sistem simple, permise între fork și exec. Dacă eșuează, rămâne prioritatea obișnuită.
    unsafe {
        ffmpeg.pre_exec(|| {
            libc::setpriority(libc::PRIO_PROCESS, 0, 10);
            // ioprio_set(IOPRIO_WHO_PROCESS, acest proces, clasa „idle”)
            libc::syscall(libc::SYS_ioprio_set, 1, 0, 3 << 13);
            Ok(())
        });
    }
    Ok(ffmpeg)
}

/// Programele de sistem pot sta în `sbin`, care pe unele distribuții lipsește din PATH-ul utilizatorului.
fn installed(program: &str) -> Option<PathBuf> {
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
        c.arg("-w").arg(&cfg.downloads).arg("--no-incomplete-dir");
        // Transmission e compilat static și nu știe unde ține sistemul certificatele.
        if let Some(certificates) = included("certificate.pem") {
            c.env("CURL_CA_BUNDLE", certificates);
        }
        self.keep(c, "")
    }

}

#[cfg(test)]
mod tests {
    use super::*;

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
