//! `boxtv` pornit fără argumente: arată ce lipsește, pornește singur Transmission, apoi interfața.
use std::fs::{self, File};
use std::net::{SocketAddr, UdpSocket};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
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
use crate::vpn::{self, Vpn};
use crate::web::{self, Failure, Fields, Reply, bad, blocking, field};
use crate::{App, transmission::Transmission, worker};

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
    vec![match (find("ffmpeg"), find("ffprobe")) {
        (Some(f), Some(_)) if decodes_hevc(&f) => check("FFmpeg", "ok", "Pregătește filmele pentru televizor"),
        (Some(_), Some(_)) => check("FFmpeg", "warn", "Versiunea instalată nu știe HEVC, deci filmele 4K nu vor avea imagine în BoxTV"),
        _ => check("FFmpeg", "missing", "Pregătește filmele pentru televizor. Lipsește."),
    }]
}

fn render(checks: Vec<Check>, form: minijinja::Value) -> Reply<Html<String>> {
    let done = checks.iter().all(|c| matches!(c.state, "ok" | "warn"));
    let install = checks.iter().any(|c| matches!(c.state, "missing"));
    web::setup_page(context! {
        ..form, ..context! { checks => Serde(checks), done, install }
    })
}

/// Pagina de când aplicația e pornită, inclusiv cu un Transmission administrat din afară.
pub fn external(app: &App) -> Reply<Html<String>> {
    let answers = |name, ok: bool, what: &str, url: &str| {
        if ok { check(name, "ok", what) } else { check(name, "bad", format!("{what}. Nu răspunde la {url}")) }
    };
    let mut all = tools();
    all.push(answers("Transmission", app.transmission.torrents().is_ok(), "Descarcă torrentele", &app.cfg.rpc_url));
    all.extend(vpn_check(app.vpn.as_deref())?);
    let broken = app.db.status("dlna")?.map_or(String::new(), |(v, _)| v);
    all.push(if broken.is_empty() { check("Televizorul", "ok", "Vede biblioteca prin DLNA, sub numele BoxTV") } else { check("Televizorul", "bad", broken) });
    all.push(check("Folderul pentru filme", "ok", app.cfg.library.display().to_string()));
    render(all, context! {})
}

fn vpn_check(vpn: Option<&Vpn>) -> Result<Option<Check>> {
    let state = vpn.map(Vpn::state).transpose()?.filter(|s| s.on);
    Ok(state.map(|s| check("VPN pentru torrente", s.kind, s.text)))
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
    vpn: Arc<Vpn>,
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
            vpn: Arc::new(Vpn::new(db.clone(), &data)), data, auth: Arc::new(Auth::new(db)?), settings: Mutex::new(settings.clone()),
            services: Mutex::default(), ready: OnceLock::new(),
        };
        if old.is_some() {
            setup.save(&settings)?;
        }
        Ok(setup)
    }

    fn save(&self, settings: &Settings) -> Result<()> {
        vpn::write_private(&self.data.join("settings.json"), &serde_json::to_vec_pretty(settings)?)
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
    for dir in [&cfg.library, &cfg.downloads, &cfg.work] {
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

/// Ține pornit Transmission și întoarce configurarea când răspunde.
fn supervise(s: &Setup, transmission: &mut Service) -> Result<Option<Config>> {
    let settings = s.settings.lock().unwrap().clone();
    let cfg = settings.folder.filter(|f| f.is_dir()).map(|f| Config::standalone(&f, &s.data)).transpose()?;
    let (name, what) = ("Transmission", "Descarcă torrentele");
    // Întâi se oprește Transmission, apoi se schimbă tunelul; fără un tunel cerut nu mai pornește.
    let exit = s.vpn.keep(|| transmission.stop());
    if exit.is_err() {
        transmission.stop();
    }
    let blocked = exit.is_err();
    let state = match (find("transmission-daemon"), &cfg) {
        (None, _) => check(name, "missing", format!("{what}. Lipsește.")),
        (_, None) => check(name, "ok", format!("{what}. Pornește după ce alegi folderul.")),
        _ if blocked => check(name, "bad", format!("{what}. Așteaptă VPN-ul.")),
        (Some(path), Some(cfg)) => {
            if let Err(e) = transmission.transmission(&path, cfg, &s.data, exit.ok().flatten().as_ref()) {
                transmission.error = format!("{e:#}");
            }
            // Un alt program pe același port ar putea răspunde în locul celui pornit de noi.
            if transmission.alive() && Transmission::new(&cfg.rpc_url).torrents().is_ok() {
                transmission.error.clear();
                check(name, "ok", what)
            } else if transmission.error.is_empty() {
                check(name, "busy", format!("{what}. Pornește…"))
            } else {
                check(name, "bad", format!("{}. Reîncerc în câteva secunde.", transmission.error.trim_end_matches('.')))
            }
        }
    };
    // Cu VPN-ul blocat, interfața pornește totuși: de acolo se repară.
    let ok = state.state == "ok" || blocked;
    *s.services.lock().unwrap() = std::iter::once(state).chain(vpn_check(Some(&s.vpn))?).collect();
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
    let mut job: Option<thread::JoinHandle<Result<()>>> = None;
    let mut result = Ok(());
    while !worker::stopping() {
        match supervise(&s, &mut transmission) {
            Ok(Some(cfg)) if job.is_none() => match fs::create_dir_all(&cfg.downloads).map_err(Into::into).and_then(|()| App::new(cfg, Some(s.vpn.clone()))) {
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
    s.vpn.stop();
    runtime.shutdown_background();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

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
