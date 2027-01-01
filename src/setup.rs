//! `boxtv` pornit fără argumente: arată ce lipsește, pornește singur Transmission și ReadyMedia, apoi interfața.
use std::fs::{self, File};
use std::io::Write;
use std::net::{SocketAddr, UdpSocket};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;

use anyhow::{Context, Result, bail, ensure};
use axum::extract::{Form, Request, State};
use axum::http::StatusCode;
use axum::response::{AppendHeaders, Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use minijinja::context;
use minijinja::value::Serde;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tower::ServiceExt;

use crate::auth::{self, Auth};
use crate::config::Config;
use crate::db::Db;
use crate::managed::{Service, find};
use crate::web::{self, Failure, Fields, Reply, bad, blocking, field};
use crate::{App, dlna::Dlna, transmission::Transmission, worker};

// --- Ce lipsește ------------------------------------------------------------------

#[derive(Serialize, Clone, Debug)]
struct Check {
    name: &'static str,
    /// ok, warn, busy, todo, missing sau bad.
    state: &'static str,
    text: String,
}

fn check(name: &'static str, state: &'static str, text: impl Into<String>) -> Check {
    Check { name, state, text: text.into() }
}

#[derive(Serialize)]
struct System {
    name: &'static str,
    #[serde(skip)]
    ids: &'static [&'static str],
    command: &'static str,
    note: &'static str,
    after: &'static str,
}

const DEBIAN_NOTE: &str = "Pachetele pornesc singure și două servicii de sistem, pe care BoxTV nu le folosește. \
    Dacă nu le aveai dinainte, oprește-le, ca pe televizor să nu apară și un server gol:";
const DEBIAN_AFTER: &str = "sudo systemctl disable --now minidlna transmission-daemon";

/// Fiecare comandă instalează tot; ce există deja este sărit de managerul de pachete.
const SYSTEMS: &[System] = &[
    System {
        name: "Ubuntu, Debian, Linux Mint, Raspberry Pi OS",
        ids: &["debian", "ubuntu"],
        command: "sudo apt update && sudo apt install ffmpeg transmission-daemon minidlna curl gzip",
        note: DEBIAN_NOTE,
        after: DEBIAN_AFTER,
    },
    System {
        name: "Arch, Manjaro, EndeavourOS, CachyOS",
        ids: &["arch"],
        command: "sudo pacman -Syu --needed ffmpeg transmission-cli minidlna curl gzip",
        note: "",
        after: "",
    },
    System {
        name: "Fedora",
        ids: &["fedora"],
        command: "sudo dnf install https://mirrors.rpmfusion.org/free/fedora/rpmfusion-free-release-$(rpm -E %fedora).noarch.rpm && sudo dnf install --allowerasing ffmpeg transmission-daemon minidlna curl gzip",
        note: "Prima parte adaugă depozitul RPM Fusion, pentru că FFmpeg din Fedora nu are toate codecurile.",
        after: "",
    },
    System {
        name: "openSUSE Tumbleweed",
        ids: &["opensuse-tumbleweed"],
        command: "sudo zypper addrepo -cfp 90 https://ftp.gwdg.de/pub/linux/misc/packman/suse/openSUSE_Tumbleweed/Essentials packman-essentials ; sudo zypper install --allow-vendor-change --from packman-essentials ffmpeg && sudo zypper install transmission-daemon minidlna curl gzip",
        note: "Prima parte adaugă depozitul Packman, pentru că FFmpeg din openSUSE nu poate citi H.264 și HEVC. Acceptă cheia lui când ți se cere.",
        after: "",
    },
    System {
        name: "Alpine",
        ids: &["alpine"],
        command: "doas apk add ffmpeg transmission-daemon minidlna curl gzip",
        note: "",
        after: "",
    },
];

fn system(os_release: &str) -> Option<&'static System> {
    let value = |key: &str| {
        os_release.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('=')).unwrap_or_default().trim_matches('"')
    };
    // Derivatele de RHEL se declară înrudite cu Fedora, dar comanda ei nu merge acolo.
    if value("ID_LIKE").contains("rhel") || value("ID") == "rhel" {
        return None;
    }
    let ids = [value("ID"), value("ID_LIKE")].join(" ");
    ids.split_whitespace().find_map(|id| SYSTEMS.iter().find(|s| s.ids.contains(&id)))
}

/// Unele distribuții livrează FFmpeg fără HEVC, formatul celor mai multe filme 4K.
fn decodes_hevc(ffmpeg: &Path) -> bool {
    type Seen = Option<(PathBuf, i64, bool)>;
    static SEEN: Mutex<Seen> = Mutex::new(None);
    let changed = ffmpeg.metadata().map_or(0, |m| m.ctime());
    let mut seen = SEEN.lock().unwrap();
    if let Some((_, _, answer)) = seen.as_ref().filter(|(p, at, _)| p == ffmpeg && *at == changed) {
        return *answer;
    }
    let answer = Command::new(ffmpeg).args(["-v", "quiet", "-decoders"]).output().is_ok_and(|o| {
        String::from_utf8_lossy(&o.stdout).lines().any(|l| l.split_whitespace().nth(1) == Some("hevc"))
    });
    *seen = Some((ffmpeg.into(), changed, answer));
    answer
}

fn tools() -> Vec<Check> {
    let mut all = vec![match (find("ffmpeg"), find("ffprobe")) {
        (Some(f), Some(_)) if decodes_hevc(&f) => check("FFmpeg", "ok", "Pregătește filmele pentru televizor"),
        (Some(_), Some(_)) => check("FFmpeg", "warn", "Versiunea instalată nu știe HEVC, deci filmele 4K nu vor avea imagine în BoxTV"),
        _ => check("FFmpeg", "missing", "Pregătește filmele pentru televizor. Nu e instalat."),
    }];
    if find("curl").is_none() || find("gzip").is_none() {
        all.push(check("curl și gzip", "missing", "Aduc notele IMDb. Nu sunt instalate."));
    }
    all
}

fn render(checks: Vec<Check>, form: minijinja::Value) -> Reply<Html<String>> {
    let done = checks.iter().all(|c| matches!(c.state, "ok" | "warn"));
    let install = checks.iter().any(|c| matches!(c.state, "missing"));
    let system = system(&fs::read_to_string("/etc/os-release").unwrap_or_default());
    web::setup_page(context! {
        ..form, ..context! { checks => Serde(checks), done, install, system => Serde(system), systems => Serde(SYSTEMS) }
    })
}

/// Pagina pentru instalările în care Transmission și ReadyMedia sunt administrate din afară.
pub fn external(app: &App) -> Reply<Html<String>> {
    let answers = |name, ok: bool, what: &str, url: &str| {
        if ok { check(name, "ok", what) } else { check(name, "bad", format!("{what}. Nu răspunde la {url}")) }
    };
    let mut all = tools();
    all.push(answers("Transmission", app.transmission.torrents().is_ok(), "Descarcă torrentele", &app.cfg.rpc_url));
    all.push(answers("ReadyMedia", app.dlna.server_name().is_ok(), "Trimite filmele la televizor", &app.cfg.dlna_url));
    all.push(check("Folderul pentru filme", "ok", app.cfg.library.display().to_string()));
    render(all, context! {})
}

// --- Setări și acces --------------------------------------------------------------

#[derive(Default, Serialize, Deserialize, Clone)]
struct Settings {
    folder: Option<PathBuf>,
    /// Versiunile vechi o țineau aici; acum e în baza de date.
    #[serde(skip_serializing)]
    password: Option<(String, String)>,
}

struct Setup {
    data: PathBuf,
    settings: Mutex<Settings>,
    auth: Arc<Auth>,
    /// Starea programelor pornite de noi.
    services: Mutex<Vec<Check>>,
    ready: OnceLock<Router>,
}

type Shared = Arc<Setup>;

impl Setup {
    fn open(data: PathBuf) -> Result<Self> {
        let mut settings: Settings = match fs::read(data.join("settings.json")) {
            Ok(text) => serde_json::from_slice(&text).context("settings.json este invalid")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
            Err(e) => return Err(e).context("Nu pot citi settings.json"),
        };
        let db = Db::open(&data.join("boxtv.db"))?;
        let old = settings.password.take();
        if let Some((salt, hash)) = &old && db.users()?.is_empty() {
            db.set_password("", &auth::stored(salt, hash))?;
        }
        let setup = Self {
            data, auth: Arc::new(Auth::new(db)?), settings: Mutex::new(settings.clone()),
            services: Mutex::default(), ready: OnceLock::new(),
        };
        if old.is_some() {
            setup.save(&settings)?;
        }
        Ok(setup)
    }

    fn save(&self, settings: &Settings) -> Result<()> {
        let (tmp, path) = (self.data.join("settings.tmp"), self.data.join("settings.json"));
        let mut file = File::options().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        file.write_all(&serde_json::to_vec_pretty(settings)?)?;
        file.sync_all()?;
        fs::rename(tmp, path)?;
        Ok(())
    }

    fn update(&self, f: &Fields) -> Reply<()> {
        let mut settings = self.settings.lock().unwrap();
        let mut new = settings.clone();
        // Verificăm tot formularul înainte să salvăm ceva.
        let first = !self.auth.has_password()?;
        if first {
            auth::long_enough(auth::secret(f, "password"))?;
        }
        if new.folder.is_none() {
            new.folder = Some(prepare(field(f, "folder")).map_err(|e| bad(format!("{e:#}")))?);
        }
        if first {
            self.auth.first(f)?;
        }
        self.save(&new)?;
        *settings = new;
        Ok(())
    }

    fn checks(&self) -> Vec<Check> {
        let settings = self.settings.lock().unwrap().clone();
        let mut all = tools();
        all.extend(self.services.lock().unwrap().iter().cloned());
        all.push(match settings.folder {
            Some(f) if f.is_dir() => check("Folderul pentru filme", "ok", f.display().to_string()),
            Some(f) => check("Folderul pentru filme", "bad", format!("{} nu există. E conectat discul?", f.display())),
            None => check("Folderul pentru filme", "todo", "Alege-l mai jos"),
        });
        all.push(match self.auth.has_password() {
            Ok(true) => check("Parola", "ok", "Setată"),
            _ => check("Parola", "todo", "Alege-o mai jos"),
        });
        all
    }
}

fn home() -> Result<PathBuf> {
    Ok(PathBuf::from(std::env::var_os("HOME").context("HOME lipsește")?))
}

/// Creează folderul și verifică exact ce face BoxTV în el: scriere și legături între fișiere.
fn prepare(text: &str) -> Result<PathBuf> {
    let path = match text.strip_prefix("~/") {
        Some(rest) => home()?.join(rest),
        None => PathBuf::from(text),
    };
    ensure!(path.is_absolute(), "Scrie calea completă, de exemplu /home/ana/BoxTV");
    ensure!(!text.chars().any(char::is_control), "Calea conține caractere nepermise");
    fs::create_dir_all(&path).with_context(|| format!("Nu pot crea {}", path.display()))?;
    let path = path.canonicalize()?;
    let cfg = Config::standalone(&path, &path)?;
    for dir in [&cfg.library, &cfg.complete, &cfg.incomplete, &cfg.work] {
        fs::create_dir_all(dir).with_context(|| format!("Nu pot scrie în {}", path.display()))?;
    }
    let (a, b) = (cfg.work.join("proba"), cfg.library.join(".proba"));
    let _ = fs::remove_file(&b);
    let linked = fs::write(&a, "x").context("Nu pot scrie în folder").and_then(|()| {
        fs::hard_link(&a, &b).context("Discul nu permite legături între fișiere (de exemplu exFAT sau FAT32). Alege un folder de pe alt disc")
    });
    let _ = (fs::remove_file(a), fs::remove_file(b));
    linked?;
    Ok(path)
}

// --- Pagini -----------------------------------------------------------------------

async fn page(State(s): State<Shared>) -> Reply<Html<String>> {
    blocking(move || {
        let settings = s.settings.lock().unwrap().clone();
        render(s.checks(), context! {
            need_folder => settings.folder.is_none(), need_password => !s.auth.has_password()?,
            folder => home()?.join("BoxTV").display().to_string(),
        })
    })
    .await
}

async fn save(State(s): State<Shared>, Form(f): Form<Fields>) -> Reply<Response> {
    blocking(move || {
        let first = !s.auth.has_password()?;
        s.update(&f)?;
        let cookie = if first { Some(s.auth.remember_only("")?) } else { None };
        Ok((cookie.map(AppendHeaders), Json(json!({}))).into_response())
    })
    .await
}

/// Până când totul e gata, orice pagină este „Pregătire”; apoi răspunde aplicația.
async fn rest(State(s): State<Shared>, request: Request) -> Response {
    if let Some(app) = s.ready.get() {
        return app.clone().oneshot(request).await.into_response();
    }
    let path = request.uri().path();
    if path.starts_with("/static/") {
        web::asset(request.uri().clone()).await
    } else if path.starts_with("/api/") {
        Failure(StatusCode::SERVICE_UNAVAILABLE, "BoxTV încă se pregătește".into()).into_response()
    } else {
        page(State(s)).await.into_response()
    }
}

fn router(s: Shared) -> Router {
    let access = s.auth.clone();
    let pages = Router::new()
        .route("/pregatire", get(page))
        .route("/api/setup", post(save))
        .fallback(rest)
        .with_state(s);
    auth::protect(access, pages)
}

// --- Pornire ----------------------------------------------------------------------

fn lan_address() -> Option<String> {
    // `connect` pe UDP doar alege ruta; nu trimite nimic.
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    Some(socket.local_addr().ok()?.ip().to_string())
}

/// Ține pornite programele și întoarce configurarea când răspund amândouă.
fn supervise(s: &Setup, transmission: &mut Service, dlna: &mut Service) -> Result<Option<Config>> {
    let settings = s.settings.lock().unwrap().clone();
    let cfg = settings.folder.filter(|f| f.is_dir()).map(|f| Config::standalone(&f, &s.data)).transpose()?;
    let mut checks = vec![];
    for (name, program, what) in [
        ("Transmission", "transmission-daemon", "Descarcă torrentele"),
        ("ReadyMedia", "minidlnad", "Trimite filmele la televizor"),
    ] {
        let is_torrent = program == "transmission-daemon";
        let service = if is_torrent { &mut *transmission } else { &mut *dlna };
        checks.push(match (find(program), &cfg) {
            (None, _) => check(name, "missing", format!("{what}. Nu e instalat.")),
            (_, None) => check(name, "ok", format!("{what}. Pornește după ce alegi folderul.")),
            (Some(path), Some(cfg)) => {
                let kept = if is_torrent { service.transmission(&path, cfg, &s.data) } else { service.dlna(&path, cfg, &s.data) };
                if let Err(e) = kept {
                    service.error = format!("{e:#}");
                }
                // Un alt program pe același port ar putea răspunde în locul celui pornit de noi.
                let answers = service.alive() && if is_torrent {
                    Transmission::new(&cfg.rpc_url).torrents().is_ok()
                } else {
                    Dlna::new(&cfg.dlna_url).server_name().is_ok()
                };
                if answers {
                    service.error.clear();
                    check(name, "ok", what)
                } else if service.error.is_empty() {
                    check(name, "busy", format!("{what}. Pornește…"))
                } else {
                    check(name, "bad", format!("{}. Reîncerc în câteva secunde.", service.error.trim_end_matches('.')))
                }
            }
        });
    }
    let ok = checks.iter().all(|c| c.state == "ok");
    *s.services.lock().unwrap() = checks;
    let has_password = s.auth.has_password()?;
    let tools = tools().iter().all(|c| c.state != "missing");
    Ok(cfg.filter(|_| ok && tools && has_password))
}

fn data_dir() -> Result<PathBuf> {
    Ok(match std::env::var_os("BOXTV_DATA") {
        Some(d) => PathBuf::from(d),
        None => std::env::var_os("XDG_DATA_HOME").filter(|d| !d.is_empty()).map_or(home()?.join(".local/share"), PathBuf::from).join("boxtv"),
    })
}

/// `boxtv parola`, pentru cine a uitat-o.
pub fn forget_password() -> Result<()> {
    let path = std::env::var_os("BOXTV_DB").map_or(data_dir()?.join("boxtv.db"), PathBuf::from);
    ensure!(path.is_file(), "Nu găsesc {}", path.display());
    Db::open(&path)?.forget_passwords()?;
    println!("Parola a fost ștearsă. Repornește BoxTV și alege alta de pe acest calculator sau cu codul afișat la pornire.");
    Ok(())
}

pub fn main() -> Result<()> {
    let data = data_dir()?;
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&data)?;
    let data = data.canonicalize()?;
    let guard = File::create(data.join("boxtv.lock"))?;
    if guard.try_lock().is_err() {
        bail!("BoxTV rulează deja");
    }
    let s = Arc::new(Setup::open(data)?);
    let listen = std::env::var("BOXTV_LISTEN").unwrap_or_else(|_| "0.0.0.0:8790".into());
    let runtime = tokio::runtime::Runtime::new()?;
    let listener = runtime
        .block_on(tokio::net::TcpListener::bind(&listen))
        .with_context(|| format!("Nu pot asculta pe {listen}. Alege alt port cu BOXTV_LISTEN=0.0.0.0:8795"))?;
    let port = listener.local_addr()?.port();
    println!("BoxTV: http://localhost:{port}");
    let shared = !listener.local_addr()?.ip().is_loopback();
    if let Some(ip) = lan_address().filter(|_| shared) {
        println!("Din rețea: http://{ip}:{port}");
    }
    if shared && !s.auth.has_password()? {
        println!("Până alegi o parolă, de pe alt calculator intri cu codul: {}", s.auth.code);
    }
    worker::watch_signals()?;
    let service = router(s.clone()).into_make_service_with_connect_info::<SocketAddr>();
    runtime.spawn(async move {
        if let Err(e) = axum::serve(listener, service).await {
            eprintln!("Interfața s-a oprit: {e}");
            worker::STOP.store(true, Ordering::Relaxed);
        }
    });

    fs::create_dir_all(s.data.join("transmission"))?;
    let mut transmission = Service::new(s.data.join("transmission.log"));
    let mut dlna = Service::new(s.data.join("minidlna.log"));
    let mut job: Option<thread::JoinHandle<Result<()>>> = None;
    let mut result = Ok(());
    while !worker::stopping() {
        match supervise(&s, &mut transmission, &mut dlna) {
            Ok(Some(cfg)) if job.is_none() => match App::new(cfg) {
                Ok(app) => {
                    let app = Arc::new(app);
                    let _ = s.ready.set(web::router(app.clone()));
                    job = Some(thread::spawn(move || worker::run(&app)));
                    println!("Totul e pregătit. Pe televizor caută „BoxTV”.");
                }
                Err(e) => eprintln!("BoxTV nu poate porni: {e:#}"),
            },
            Ok(_) => {}
            Err(e) => eprintln!("Pregătire: {e:#}"),
        }
        if job.as_ref().is_some_and(|j| j.is_finished()) {
            break;
        }
        worker::pause(2);
    }
    worker::STOP.store(true, Ordering::Relaxed);
    if let Some(job) = job {
        result = job.join().unwrap_or_else(|_| Err(anyhow::anyhow!("Procesarea s-a oprit neașteptat")));
    }
    transmission.stop();
    dlna.stop();
    runtime.shutdown_background();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_command_for_the_system() {
        let name = |text: &str| system(text).map(|s| s.ids[0]);
        assert_eq!(name("NAME=x\nID=ubuntu\nID_LIKE=debian\n"), Some("debian"));
        assert_eq!(name("ID=linuxmint\nID_LIKE=\"ubuntu debian\"\n"), Some("debian"));
        assert_eq!(name("ID=cachyos\nID_LIKE=arch"), Some("arch"));
        assert_eq!(name("ID=fedora"), Some("fedora"));
        assert_eq!(name("ID=\"rocky\"\nID_LIKE=\"rhel centos fedora\""), None);
        assert_eq!(name("ID=\"opensuse-tumbleweed\"\nID_LIKE=\"opensuse suse\""), Some("opensuse-tumbleweed"));
        assert_eq!(name("ID=nixos"), None);
        assert_eq!(name(""), None);
    }

    #[test]
    fn first_choices_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let s = Setup::open(dir.path().into()).unwrap();
        let folder = dir.path().join("filme");
        let form = |p: &str| Fields::from([("folder".into(), folder.display().to_string()), ("password".into(), p.into())]);
        assert!(s.update(&form("scurt")).is_err() && !folder.exists());
        assert!(s.update(&[("folder".into(), "relativ".into()), ("password".into(), "parola lunga".into())].into()).is_err());
        assert!(!s.auth.has_password().unwrap());
        s.update(&form("parola lunga")).ok().unwrap();
        assert!(folder.join("TV").is_dir());
        // A doua salvare nu poate schimba parola.
        s.update(&form("alta parola")).ok().unwrap();
        let again = Setup::open(dir.path().into()).unwrap();
        assert!(again.auth.accepts("x", "parola lunga").unwrap().is_some() && again.settings.lock().unwrap().folder.is_some());
        assert!(!fs::read_to_string(dir.path().join("settings.json")).unwrap().contains("password"));
    }

    #[test]
    fn old_password_moves_to_the_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(&path, r#"{"folder": "/x", "password": ["c2FyZQ==", "cmV6dW1hdA=="]}"#).unwrap();
        let s = Setup::open(dir.path().into()).unwrap();
        assert!(s.auth.has_password().unwrap() && s.settings.lock().unwrap().folder.is_some());
        assert!(!fs::read_to_string(path).unwrap().contains("password"));
    }

    #[test]
    fn refuses_relative_folders() {
        assert!(prepare("filme").is_err() && prepare("").is_err());
    }
}
