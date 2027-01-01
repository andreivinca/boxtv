//! Serviciul unic care urmărește Transmission, pregătește fișierele și verifică DLNA.
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use rusqlite::params;
use serde::Deserialize;

use crate::config::{Config, GIB};
use crate::db::{Db, Media, Settings, now};
use crate::transmission::{self, Torrent};
use crate::{App, dlna, imdb, library, media, names, stills};

#[derive(Deserialize)]
struct Published {
    sig: (i64, i64),
    name: String,
}
type History = HashMap<String, Published>;

pub static STOP: AtomicBool = AtomicBool::new(false);

pub fn stopping() -> bool {
    STOP.load(Ordering::Relaxed)
}

pub fn pause(seconds: u64) {
    for _ in 0..seconds * 5 {
        if stopping() {
            return;
        }
        thread::sleep(Duration::from_millis(200));
    }
}

/// Ordine numerică, începând cu episodul ales; cele dinaintea lui rămân la urmă.
pub fn play_order(mut rows: Vec<Media>, start: Option<i64>) -> Vec<Media> {
    rows.sort_by(|a, b| {
        (&a.title, a.season, a.episode, &a.rel_path).cmp(&(&b.title, b.season, b.episode, &b.rel_path))
    });
    let at = rows.iter().position(|r| Some(r.file_index) == start).unwrap_or(0);
    rows.rotate_left(at);
    rows
}

#[derive(Debug, PartialEq)]
struct Promotion {
    next: i64,
    high: Option<i64>,
    normal: Option<i64>,
}

/// Ridică doar următorul episod și nu schimbă prioritățile puse manual.
fn promotion(t: &Torrent, s: &Settings, rows: Vec<Media>) -> Option<Promotion> {
    let series = rows.len() > 1 && rows.iter().any(|r| r.kind == "serial");
    if !s.auto_priority || !series || t.status == transmission::STOPPED {
        return None;
    }
    let next = play_order(rows, s.start_index).iter().map(|r| r.file_index).find(|i| t.missing(*i))?;
    if s.auto_index == Some(next) {
        return None;
    }
    let priority = |i: i64| t.at(i).map(|(_, s)| s.priority);
    Some(Promotion {
        next,
        high: (priority(next) == Some(0)).then_some(next),
        normal: s.auto_index.filter(|i| s.auto_set && t.missing(*i) && priority(*i) == Some(1)),
    })
}

/// Înregistrează fișierele video; hash + index rămân stabile când sezonul e mutat.
fn register(app: &App, t: &Torrent, history: &History) -> Result<()> {
    let (cfg, db) = (&app.cfg, &app.db);
    let settings = db.ensure_torrent(&t.hash, &t.name)?;
    let known: HashMap<i64, Media> = db.of_torrent(&t.hash)?.into_iter().map(|m| (m.file_index, m)).collect();
    for (index, f) in t.files.iter().enumerate() {
        let index = index as i64;
        if let Some(m) = known.get(&index) {
            if m.rel_path != f.name {
                db.run("UPDATE media SET rel_path=?2 WHERE id=?1", params![m.id, f.name])?;
            }
            continue;
        }
        if !names::is_video(&f.name) || f.length == 0 {
            continue;
        }
        let mut m = Media {
            hash: t.hash.clone(),
            file_index: index,
            rel_path: f.name.clone(),
            size: f.length,
            state: "new".into(),
            ..names::parse(&f.name, &t.name)
        };
        if let Some(old) = history.get(&f.name).filter(|o| o.sig.0 == f.length) {
            let target = format!("{}.mp4", old.name);
            let path = library::resolve(cfg, &target)?;
            if let Ok(meta) = path.metadata() {
                m.state = "indexing".into();
                m.target_size = meta.len() as i64;
                m.sub_used = if library::srt(&path).is_file() { "eng" } else { "" }.into();
                m.target = Some(target);
            } else {
                m.state = "deleted".into();
                m.note = "Copia a fost ștearsă înainte de BoxTV".into();
            }
        }
        db.insert(&m)?;
        println!("Fișier nou: {}", names::label(&m));
    }
    if let Some(episode) = settings.start_episode {
        let rows = play_order(db.of_torrent(&t.hash)?, None);
        let first = rows.iter().find(|r| r.episode >= episode).map(|r| r.file_index);
        db.run("UPDATE torrents SET start_episode=NULL, start_index=?2 WHERE hash=?1", params![t.hash, first])?;
    }
    Ok(())
}

fn sync(app: &App) -> Result<()> {
    let db = &app.db;
    let history: History = fs::read(app.cfg.work.join("published.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    for t in &app.transmission.torrents()? {
        if !t.has_metadata() || t.files.is_empty() {
            db.ensure_torrent(&t.hash, &t.name)?;
            continue;
        }
        register(app, t, &history)?;
        let rows = db.of_torrent(&t.hash)?;
        for m in rows.iter().filter(|m| m.state == "new" && !t.checking()) {
            if t.at(m.file_index).is_some_and(|(f, s)| s.wanted && f.done == f.length) {
                db.transition(m.id, "new", "waiting", "")?;
            }
        }
        let settings = db.settings(&t.hash)?.unwrap_or_default();
        if let Some(p) = promotion(t, &settings, rows) {
            app.transmission.set_priority(&t.hash, p.high, p.normal)?;
            db.run(
                "UPDATE torrents SET auto_index=?2, auto_set=?3 WHERE hash=?1",
                params![t.hash, p.next, p.high.is_some()],
            )?;
        }
    }
    Ok(())
}

/// Copia e publicată, întreagă și văzută de TV.
fn copy_ready(app: &App, m: &Media) -> bool {
    let copy = m.target.as_ref().and_then(|t| library::resolve(&app.cfg, t).ok());
    m.state == "ready"
        && m.target_size > 0
        && copy.and_then(|p| p.metadata().ok()).is_some_and(|f| f.len() as i64 == m.target_size)
}

/// Șters de utilizator din interfață. Dacă fișierul a dispărut altfel, nota spune asta
/// și păstrăm originalul.
fn dismissed(m: &Media) -> bool {
    m.state == "deleted" && m.note.is_empty()
}

#[derive(Debug, PartialEq)]
enum Cleanup {
    Nothing,
    /// Nu facem seeding; în plus, Transmission ar da eroare dacă dispar fișiere cât torrentul e activ.
    Stop,
    Files(Vec<i64>),
    Torrent,
}

/// Cât torrentul se descarcă nu atingem nimic. Apoi îl oprim și ștergem fiecare original care are copia gata,
/// iar torrentul când nu a mai rămas niciun original. Titlurile cu eroare își păstrează originalul.
fn cleanup(app: &App, t: &Torrent, s: &Settings, rows: &[Media]) -> Cleanup {
    let gone = |i: i64| rows.iter().any(|m| m.file_index == i && m.original_gone);
    let downloading = (0..t.files.len() as i64).any(|i| t.missing(i) && !gone(i));
    if !t.has_metadata() || t.checking() || downloading {
        return Cleanup::Nothing;
    }
    if t.status != transmission::STOPPED {
        return Cleanup::Stop;
    }
    if !s.delete_original {
        return Cleanup::Nothing;
    }
    let wanted: Vec<_> =
        rows.iter().filter(|m| m.original_gone || t.at(m.file_index).is_some_and(|(_, s)| s.wanted)).collect();
    let files: Vec<_> = wanted.iter()
        .filter(|m| !m.original_gone && (copy_ready(app, m) || dismissed(m))).map(|m| m.id).collect();
    if !files.is_empty() {
        return Cleanup::Files(files);
    }
    if !wanted.is_empty() && wanted.iter().all(|m| m.original_gone) { Cleanup::Torrent } else { Cleanup::Nothing }
}

fn clean_originals(app: &App) -> Result<()> {
    let torrents = app.transmission.torrents()?;
    // Titlurile șterse ies din evidență odată cu torrentul; până atunci le ținem minte ca să nu le refacem.
    for m in app.db.list("WHERE state='deleted' AND note=''", [])? {
        if !torrents.iter().any(|t| t.hash == m.hash) {
            app.db.run("DELETE FROM media WHERE id=?1", [m.id])?;
            let _ = fs::remove_file(stills::path(&app.cfg, &m));
            app.db.run(
                "DELETE FROM torrents WHERE hash=?1 AND NOT EXISTS (SELECT 1 FROM media WHERE hash=?1)",
                [&m.hash],
            )?;
        }
    }
    for t in &torrents {
        let _lock = library::lock(&app.cfg)?;
        let Some(settings) = app.db.settings(&t.hash)? else { continue };
        let rows = app.db.of_torrent(&t.hash)?;
        match cleanup(app, t, &settings, &rows) {
            Cleanup::Nothing => {}
            Cleanup::Stop => app.transmission.run(&t.hash, false)?,
            Cleanup::Files(ids) => {
                for m in rows.iter().filter(|m| ids.contains(&m.id)) {
                    if let Some(path) = library::source(&app.cfg, t, &m.rel_path, m.size) {
                        fs::remove_file(path).context("Nu pot șterge originalul")?;
                    }
                    app.db.run("UPDATE media SET original_gone=1 WHERE id=?1", [m.id])?;
                    println!("Original șters după conversie: {}", names::label(m));
                }
            }
            Cleanup::Torrent => {
                app.transmission.remove(&t.hash)?;
                println!("Torrent încheiat: {}", t.name);
            }
        }
    }
    Ok(())
}

fn legacy_active(app: &App) -> bool {
    !app.cfg.legacy_units.is_empty()
        && Command::new("systemctl").args(["--user", "is-active"]).args(&app.cfg.legacy_units).output().is_ok_and(
            |o| String::from_utf8_lossy(&o.stdout).lines().any(|l| l == "active" || l == "activating"),
        )
}

/// Lucrările în ordinea vizionării; cererile explicite trec primele.
fn queue<'a>(app: &App, torrents: &'a [Torrent]) -> Result<Vec<(Media, &'a Torrent, String)>> {
    let mut jobs = vec![];
    for t in torrents.iter().filter(|t| !t.checking()) {
        let Some(s) = app.db.settings(&t.hash)? else { continue };
        for (place, m) in play_order(app.db.of_torrent(&t.hash)?, s.start_index).into_iter().enumerate() {
            if m.state == "waiting" {
                jobs.push(((!m.requested, place, m.id), (m, t, s.sub_lang.clone())));
            }
        }
    }
    jobs.sort_by_key(|j| j.0);
    Ok(jobs.into_iter().map(|j| j.1).collect())
}

fn gib(n: i64) -> String {
    format!("{:.1} GiB", n as f64 / GIB as f64).replace('.', ",")
}

/// Întoarce false dacă lucrarea rămâne în așteptare.
fn prepare(app: &App, m: &Media, t: &Torrent, lang: &str, torrents: &[Torrent]) -> Result<bool> {
    let (cfg, db) = (&app.cfg, &app.db);
    if m.target.is_some() && adopt(app, m)? {
        return Ok(true);
    }
    let Some(path) = library::source(cfg, t, &m.rel_path, m.size) else {
        db.transition(m.id, "waiting", "waiting", "Aștept ca fișierul original să fie disponibil pe disc")?;
        return Ok(false);
    };
    let info = media::probe(&path)?;
    let choice = media::choose(&info, lang, &db.active_tv()?.profile)?;
    let direct = media::can_link(&path, &info, &choice);
    let seconds = info.duration()?;
    // O imagine recodată poate ieși mai mare decât originalul, de exemplu din AV1 în H.264.
    let video = if choice.video_args.is_some() { m.size * 2 } else { m.size };
    let output = if direct { 0 } else { video + (seconds * 30000.0) as i64 };
    let need = output + library::pending(cfg, torrents) + cfg.margin;
    let free = library::disk(&cfg.work)?.0;
    if free < need {
        let note = format!(
            "Spațiu insuficient: sunt liberi {}, e nevoie de {} (cu descărcările rămase și marja de {})",
            gib(free), gib(need), gib(cfg.margin)
        );
        db.transition(m.id, "waiting", "waiting", &note)?;
        return Ok(false);
    }
    if !db.transition(m.id, "waiting", "preparing", "")? {
        return Ok(true);
    }
    db.run("UPDATE media SET progress=0, warning=?2, duration=?3 WHERE id=?1", params![m.id, choice.warning, seconds.round() as i64])?;
    println!("Pregătesc {}", names::label(m));
    let tmp = JobDir::new(&app.cfg, &m.id.to_string())?;
    let (mut out, srt) = (tmp.0.join("video.mp4"), tmp.0.join("sub.srt"));
    if !direct || !choice.subs.is_empty() {
        let args = media::arguments(&path, seconds, &choice, (!direct).then_some(&out), &srt);
        let mut last = Instant::now();
        let progress = |value: f64| {
            if last.elapsed() > Duration::from_secs(1) {
                last = Instant::now();
                let _ = db.run("UPDATE media SET progress=?2 WHERE id=?1", params![m.id, value]);
            }
        };
        media::convert(&args, seconds, &tmp.0, progress, stopping)?;
    }
    if direct {
        out = path;
    } else {
        media::verify(seconds, &out, &choice)?;
    }
    let subtitle = (!choice.subs.is_empty()).then_some(srt.as_path());
    if subtitle.is_some() {
        ensure!(srt.metadata()?.len() > 0, "Subtitrarea extrasă este goală");
    }
    let _lock = library::lock(cfg)?;
    // Titlul poate fi corectat în timpul conversiei.
    let fresh = db.get(m.id)?.context("Titlul a dispărut din evidență")?;
    let target = names::target(&fresh);
    let taken = library::resolve(cfg, &target)?;
    if taken.exists() || library::srt(&taken).exists() {
        bail!("Există deja un fișier la {target}. Corectează titlul sau mută fișierul existent.");
    }
    // Ținta se scrie înainte de publicare: după o oprire bruscă o recunoaștem ca a noastră.
    db.run(
        "UPDATE media SET target=?2, target_size=?3, direct=?4, sub_used=?5, sub_count=?6, subs=?7 WHERE id=?1",
        params![m.id, target, out.metadata()?.len() as i64, direct, choice.sub_used, choice.subs.len() as i64,
                media::describe(choice.subs.iter().copied())],
    )?;
    let placed = library::write_title(cfg, &fresh, &target).and_then(|()| library::place(cfg, &out, subtitle, &target));
    if let Err(e) = placed {
        let _ = fs::remove_file(library::nfo(&taken));
        db.run("UPDATE media SET target=NULL, target_size=0 WHERE id=?1", [m.id])?;
        return Err(e);
    }
    publish(db, m.id)?;
    println!("Publicat: {target}");
    Ok(true)
}

fn publish(db: &Db, id: i64) -> Result<()> {
    db.run(
        "UPDATE media SET state='indexing', requested=0, progress=1, note='', tv_path='', updated_at=?2 WHERE id=?1",
        params![id, now()],
    )?;
    Ok(())
}

/// Dosar temporar; cele rămase după o oprire bruscă se șterg la pornirea workerului.
pub struct JobDir(pub PathBuf);

impl JobDir {
    pub fn new(cfg: &Config, id: &str) -> Result<Self> {
        let dir = cfg.work.join(format!("boxtv-job-{id}"));
        fs::create_dir(&dir).context("Nu pot crea dosarul temporar")?;
        Ok(Self(dir))
    }
}

impl Drop for JobDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Publicarea a fost întreruptă între scrierea fișierului și a stării.
fn adopt(app: &App, m: &Media) -> Result<bool> {
    let _lock = library::lock(&app.cfg)?;
    let path = library::resolve(&app.cfg, m.target.as_deref().unwrap_or_default())?;
    if path.metadata().is_ok_and(|f| f.len() as i64 == m.target_size) {
        publish(&app.db, m.id)?;
        return Ok(true);
    }
    if !path.exists() {
        let _ = fs::remove_file(library::srt(&path));
    }
    app.db.run("UPDATE media SET target=NULL, target_size=0, direct=0 WHERE id=?1", [m.id])?;
    Ok(false)
}

/// Încearcă lucrările pe rând; una fără spațiu nu le blochează pe cele mai mici.
/// Întoarce true dacă a avansat ceva.
fn convert_once(app: &App, torrents: &[Torrent]) -> Result<bool> {
    for (m, t, lang) in queue(app, torrents)? {
        if stopping() {
            return Ok(true);
        }
        match prepare(app, &m, t, &lang, torrents) {
            Ok(false) => continue,
            Ok(true) => {}
            Err(e) if e.is::<media::Interrupted>() => {
                app.db.transition(m.id, "preparing", "waiting", "Reluat după repornire")?;
            }
            Err(e) => {
                eprintln!("{}: {e:#}", names::label(&m));
                app.db.run(
                    "UPDATE media SET state='attention', note=?2, progress=0, updated_at=?3 WHERE id=?1",
                    params![m.id, format!("{e:#}"), now()],
                )?;
            }
        }
        return Ok(true);
    }
    Ok(false)
}

fn convert_loop(app: &App) {
    while !stopping() {
        let step = || -> Result<u64> {
            let legacy = legacy_active(app);
            app.db.set_status("legacy", if legacy { "1" } else { "" })?;
            if legacy || app.db.count("waiting")? == 0 {
                return Ok(3);
            }
            Ok(if convert_once(app, &app.transmission.torrents()?)? { 1 } else { 30 })
        };
        pause(step().unwrap_or_else(|e| {
            eprintln!("Coada de conversie: {e:#}");
            10
        }));
    }
}

fn check_dlna(app: &App) -> Result<()> {
    let db = &app.db;
    let rows = db.list("WHERE state IN ('indexing','ready') AND target IS NOT NULL", [])?;
    let name = app.dlna.server_name()?;
    let items = if rows.is_empty() { vec![] } else { app.dlna.catalogue()? };
    let shelf = app.cfg.library.file_name().unwrap_or_default().to_string_lossy();
    for m in rows {
        let target = m.target.clone().unwrap_or_default();
        {
            let _lock = library::lock(&app.cfg)?;
            // Între timp titlul putea fi mutat sau șters din interfață.
            let same = db.get(m.id)?.is_some_and(|n| n.target == m.target && n.state == m.state);
            if !same {
                continue;
            }
            if !library::resolve(&app.cfg, &target)?.is_file() {
                db.clear_copy(m.id, "deleted", "Copia a fost ștearsă din afara BoxTV")?;
                continue;
            }
        }
        let ready = m.state == "ready";
        match dlna::find(&items, &shelf, &target, &library::shown_title(&app.cfg, &target), m.target_size) {
            Some(hit) if ready || app.dlna.serves(&hit.url) => {
                let path = [std::slice::from_ref(&name), &hit.folders, std::slice::from_ref(&hit.title)].concat().join(" → ");
                if !ready || m.tv_path != path {
                    let changed = db.run(
                        "UPDATE media SET state='ready', note='', tv_path=?2,
                         updated_at=CASE WHEN state='ready' THEN updated_at ELSE ?4 END
                         WHERE id=?1 AND target=?3 AND state IN ('indexing','ready')",
                        params![m.id, path, target, now()],
                    )?;
                    if changed == 1 && !ready {
                        println!("Gata pe TV: {}", names::label(&m));
                    }
                }
            }
            _ if ready => {
                db.transition(m.id, "ready", "indexing", "A dispărut din catalogul ReadyMedia")?;
            }
            // ReadyMedia ratează uneori evenimentul de creare; îl repetăm o singură dată singuri.
            _ if now() - m.updated_at > 45 && m.note.is_empty() => {
                println!("Reanunț către ReadyMedia: {}", names::label(&m));
                library::reannounce(&app.cfg, db, m.id)?;
                let note = "ReadyMedia nu a preluat fișierul din prima, așa că l-am anunțat din nou.";
                db.transition(m.id, "indexing", "indexing", note)?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// Actualizează titlurile de pe televizor, de exemplu când sosește nota IMDb.
fn refresh_titles(app: &App) -> Result<()> {
    for m in app.db.list("WHERE state='ready' AND target IS NOT NULL", [])? {
        if library::has_title(&app.cfg, &m, m.target.as_deref().unwrap_or_default())? {
            continue;
        }
        if dlna::streaming(&app.cfg.dlna_url) {
            return Ok(());
        }
        let _lock = library::lock(&app.cfg)?;
        // Între timp titlul putea fi mutat sau șters din interfață.
        if let Some(now) = app.db.get(m.id)?.filter(|n| n.target == m.target && n.state == "ready") {
            library::write_title(&app.cfg, &now, now.target.as_deref().unwrap_or_default())?;
            println!("Titlu pe TV: {}", names::tv_title(&now));
        }
    }
    Ok(())
}

/// Copiile făcute înainte să păstrăm durata și lista subtitrărilor le primesc acum, din fișier.
fn fill_details(app: &App) {
    for m in app.db.list("WHERE state='ready' AND (duration=0 OR sub_count>0 AND subs='') AND target IS NOT NULL", []).unwrap_or_default() {
        let details = library::resolve(&app.cfg, m.target.as_deref().unwrap_or_default()).and_then(|p| media::describe_file(&p));
        let saved = details.and_then(|(subs, duration)| {
            app.db.run("UPDATE media SET subs=?2, duration=?3 WHERE id=?1 AND target=?4", params![m.id, subs, duration, m.target])
        });
        if let Err(e) = saved {
            eprintln!("Detaliile pentru {}: {e:#}", names::label(&m));
        }
    }
}

/// Fișierul din care luăm imaginea: copia TV sau, până apare ea, originalul descărcat complet.
fn still_source(app: &App, m: &Media) -> Result<PathBuf> {
    if let Some(target) = &m.target {
        return library::resolve(&app.cfg, target);
    }
    let t = app.transmission.torrent(&m.hash)?.context("Torrentul nu mai există")?;
    library::source(&app.cfg, &t, &m.rel_path, m.size).context("Originalul nu e disponibil")
}

/// Imaginile sunt decorative: un eșec se notează în jurnal și se reîncearcă doar când apare copia TV.
fn stills_loop(app: &App) {
    fill_details(app);
    let mut tried = HashSet::new();
    while !stopping() {
        let rows = app.db.list(
            "WHERE state IN ('waiting','preparing','indexing','ready','attention') ORDER BY state<>'preparing', season, episode",
            [],
        ).unwrap_or_default();
        let next = rows.into_iter().find(|m| !tried.contains(&(m.id, m.target.is_some())) && !stills::path(&app.cfg, m).exists());
        let Some(m) = next else {
            pause(5);
            continue;
        };
        tried.insert((m.id, m.target.is_some()));
        let video = still_source(app, &m);
        if let Err(e) = video.and_then(|v| stills::create(&v, &stills::path(&app.cfg, &m))) {
            eprintln!("Imagine pentru {}: {e:#}", names::label(&m));
        }
    }
}

/// Notele IMDb se încarcă o dată, când apare titlul, apoi doar la cerere din meniu.
fn ratings_loop(app: &App) {
    if app.cfg.imdb_url.is_empty() {
        return;
    }
    while !stopping() {
        let result = imdb::update(&app.db, &app.cfg.imdb_url, stopping);
        let text = result.err().filter(|_| !stopping()).map_or(String::new(), |e| format!("{e:#}"));
        let _ = app.db.set_status("imdb", &text);
        if text.is_empty() {
            pause(3);
        } else {
            eprintln!("imdb: {text}");
            pause(300);
        }
    }
}

pub fn watch_signals() -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let mut term = {
        let _guard = runtime.enter();
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?
    };
    thread::spawn(move || {
        runtime.block_on(async {
            tokio::select! { _ = term.recv() => {}, _ = tokio::signal::ctrl_c() => {} }
        });
        STOP.store(true, Ordering::Relaxed);
    });
    Ok(())
}

pub fn main(app: &App) -> Result<()> {
    watch_signals()?;
    run(app)
}

pub fn run(app: &App) -> Result<()> {
    let guard = fs::File::create(app.cfg.db.with_extension("worker.lock"))?;
    if guard.try_lock().is_err() {
        bail!("Rulează deja un worker BoxTV");
    }
    fs::create_dir_all(&app.cfg.work)?;
    for entry in fs::read_dir(&app.cfg.work)?.flatten() {
        if entry.file_name().to_string_lossy().starts_with("boxtv-job-") {
            fs::remove_dir_all(entry.path())?;
        }
    }
    library::finish_reannounce(&app.cfg, &app.db)?;
    app.db.run(
        "UPDATE media SET state='waiting', progress=0, note='Reluat după repornire' WHERE state='preparing'",
        [],
    )?;
    let report = |key: &str, result: Result<()>, prefix: &str| {
        let text = result.err().map_or(String::new(), |e| format!("{prefix}{e:#}"));
        if !text.is_empty() {
            eprintln!("{key}: {text}");
        }
        if let Err(e) = app.db.set_status(key, &text) {
            eprintln!("Nu pot scrie starea: {e:#}");
        }
    };
    thread::scope(|scope| {
        scope.spawn(|| convert_loop(app));
        scope.spawn(|| stills_loop(app));
        scope.spawn(|| ratings_loop(app));
        let mut checked: Option<Instant> = None;
        while !stopping() {
            report("transmission", sync(app), "");
            // Cât un titlu se indexează verificăm la fiecare pas; altfel e suficient un control rar.
            let busy = app.db.count("indexing").unwrap_or(0) > 0;
            if busy || checked.is_none_or(|t| t.elapsed() > Duration::from_secs(30)) {
                report("dlna", check_dlna(app), "ReadyMedia nu răspunde corect: ");
                checked = Some(Instant::now());
                if let Err(e) = refresh_titles(app) {
                    eprintln!("Titlurile de pe TV: {e:#}");
                }
            }
            // Dacă ReadyMedia nu răspunde, stările „gata” pot fi vechi, deci nu ștergem nimic.
            if app.db.status("dlna").is_ok_and(|s| s.is_some_and(|(v, _)| v.is_empty()))
                && let Err(e) = clean_originals(app)
            {
                eprintln!("Ștergerea originalelor: {e:#}");
            }
            pause(4);
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transmission::{File, Stat};
    use tempfile::TempDir;

    fn app() -> (TempDir, App) {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = crate::config::Config::at(&dir.path().canonicalize().unwrap());
        cfg.rpc_url = "http://127.0.0.1:1".into();
        for d in [&cfg.library, &cfg.downloads, &cfg.work] {
            fs::create_dir_all(d).unwrap();
        }
        (dir, App::new(cfg).unwrap())
    }

    /// (nume, complet, prioritate, selectat); fiecare fișier are 5 octeți.
    fn torrent(files: &[(&str, i64, i64, bool)]) -> Torrent {
        Torrent {
            hash: "h".into(), name: "Show.S01".into(), status: 4, percent_done: 0.5, left_until_done: 1,
            rate_download: 0, eta: -1, error: 0, error_string: String::new(),
            download_dir: "/downloads".into(),
            files: files.iter().map(|f| File { name: f.0.into(), length: 5, done: f.1 }).collect(),
            file_stats: files.iter().map(|f| Stat { priority: f.2, wanted: f.3 }).collect(),
            size_when_done: 1, metadata_percent_complete: 1.0, added_date: 0, peers_sending_to_us: 0,
        }
    }

    fn published(app: &App) -> Media {
        let source = app.cfg.work.join("x");
        fs::write(&source, "video").unwrap();
        let mut m = Media {
            hash: "h".into(), rel_path: "Show.S01E01.Pilot.mkv".into(), size: 5, state: "ready".into(),
            target_size: 5, ..names::parse("Show.S01E01.Pilot.mkv", "")
        };
        m.target = Some(names::target(&m));
        library::place(&app.cfg, &source, Some(&source), m.target.as_ref().unwrap()).unwrap();
        app.db.insert(&m).unwrap();
        app.db.of_torrent("h").unwrap().remove(0)
    }

    #[test]
    fn priorities_follow_episodes_and_respect_manual_ones() {
        let (_dir, app) = app();
        let mut f = [("Show.S01E10.mkv", 0, 0, true), ("Show.S01E01.mkv", 0, 0, true),
                     ("Show.S01E02.mkv", 0, 0, true), ("Show.S01E03.mkv", 0, 0, false)];
        let mut s = Settings { auto_priority: true, ..Default::default() };
        register(&app, &torrent(&f), &History::new()).unwrap();
        let rows = app.db.of_torrent("h").unwrap();
        let p = |next, high, normal| Some(Promotion { next, high, normal });
        let plan = |f: &[_], s: &Settings| promotion(&torrent(f), s, rows.clone());
        assert_eq!(plan(&f, &s), p(1, Some(1), None));
        (s.auto_index, s.auto_set, f[1].2) = (Some(1), true, 1);
        assert_eq!(plan(&f, &s), None);
        f[1].1 = 5;
        assert_eq!(plan(&f, &s), p(2, Some(2), None));
        (s.auto_index, f[2].2) = (Some(2), 1);
        s.start_index = Some(0); // utilizatorul alege E10
        assert_eq!(plan(&f, &s), p(0, Some(0), Some(2)));
        (s.auto_index, f[0].1, f[2].2) = (Some(0), 5, -1); // E02 are prioritate manuală mică
        assert_eq!(plan(&f, &s), p(2, None, None));
        s.auto_priority = false;
        assert_eq!(plan(&f, &s), None);
    }

    #[test]
    fn history_import_and_season_move() {
        let (_dir, app) = app();
        let rel = "Show.S01/Show.S01E01.mkv";
        fs::write(app.cfg.library.join("Show S01E01 - 4K.mp4"), "copy").unwrap();
        let history: History = serde_json::from_str(
            r#"{"Show.S01/Show.S01E01.mkv":{"sig":[5,1],"name":"Show S01E01 - 4K"},
                "Show.S01/Show.S01E02.mkv":{"sig":[5,1],"name":"sters"}}"#).unwrap();
        let t = torrent(&[(rel, 5, 0, true), ("Show.S01/Show.S01E02.mkv", 5, 0, true)]);
        register(&app, &t, &history).unwrap();
        register(&app, &t, &history).unwrap();
        let states: Vec<_> = app.db.of_torrent("h").unwrap().into_iter().map(|m| m.state).collect();
        assert_eq!(states, ["indexing", "deleted"]);
        assert!(queue(&app, std::slice::from_ref(&t)).unwrap().is_empty());
        let old = app.cfg.downloads.join("incomplete");
        fs::create_dir_all(old.join("Show.S01")).unwrap();
        fs::write(old.join(rel), "12345").unwrap();
        assert_eq!(library::source(&app.cfg, &t, rel, 5), Some(old.join(rel)));
        fs::rename(old.join("Show.S01"), app.cfg.downloads.join("Show.S01")).unwrap();
        assert_eq!(library::source(&app.cfg, &t, rel, 5), Some(app.cfg.downloads.join(rel)));
        assert_eq!(library::source(&app.cfg, &t, rel, 6), None);
        assert_eq!(library::source(&app.cfg, &t, "../x", 5), None);
    }

    #[test]
    fn delete_keeps_history_and_original() {
        let (_dir, app) = app();
        let m = published(&app);
        let original = app.cfg.downloads.join(&m.rel_path);
        fs::write(&original, "video").unwrap();
        library::delete_copy(&app.cfg, &app.db, m.id).unwrap();
        assert!(original.exists() && fs::read_dir(&app.cfg.library).unwrap().next().is_none());
        assert_eq!(app.db.get(m.id).unwrap().unwrap().state, "deleted");
        assert!(library::delete_copy(&app.cfg, &app.db, m.id).is_err());
    }

    #[test]
    fn relocation_never_overwrites() {
        let (_dir, app) = app();
        let mut m = published(&app);
        let other = app.cfg.library.join("Seriale/Show/Sezonul 01/E02 - Pilot.mp4");
        fs::write(&other, "alt").unwrap();
        m.episode = 2;
        app.db.save_title(&m).unwrap();
        assert!(library::relocate(&app.cfg, &app.db, m.id).is_err());
        assert_eq!(fs::read_to_string(&other).unwrap(), "alt");
        let old = app.cfg.library.join(m.target.as_ref().unwrap());
        assert!(old.exists());
        m.episode = 3;
        app.db.save_title(&m).unwrap();
        library::relocate(&app.cfg, &app.db, m.id).unwrap();
        assert!(!old.exists() && old.with_file_name("E03 - Pilot.mp4").exists());
        assert!(old.with_file_name("E03 - Pilot.srt").exists());
    }

    #[test]
    fn title_sits_next_to_the_film() {
        let (_dir, app) = app();
        let mut m = published(&app);
        (m.title, m.imdb) = ("Show <&> Co".into(), Some(8.1));
        let target = m.target.clone().unwrap();
        assert!(!library::has_title(&app.cfg, &m, &target).unwrap());
        library::write_title(&app.cfg, &m, &target).unwrap();
        assert!(library::has_title(&app.cfg, &m, &target).unwrap());
        assert_eq!(library::shown_title(&app.cfg, &target), "Show <&> Co S01E01 - Pilot · IMDb 8,1");
        library::delete_copy(&app.cfg, &app.db, m.id).unwrap();
        assert!(fs::read_dir(&app.cfg.library).unwrap().next().is_none());
    }

    #[test]
    fn reannounce_survives_a_crash() {
        let (_dir, app) = app();
        let m = published(&app);
        let path = app.cfg.library.join(m.target.as_ref().unwrap());
        library::reannounce(&app.cfg, &app.db, m.id).unwrap();
        assert!(path.exists() && path.with_extension("srt").exists());
        fs::rename(&path, app.cfg.work.join(format!("boxtv-reindex-{}.mp4", m.id))).unwrap();
        library::finish_reannounce(&app.cfg, &app.db).unwrap();
        assert!(path.exists());
    }

    #[test]
    fn originals_are_removed_one_by_one_after_download() {
        let (_dir, app) = app();
        let m = published(&app);
        let s = Settings { delete_original: true, ..Default::default() };
        let t = |done, status| Torrent {
            status, ..torrent(&[("Show.S01E01.Pilot.mkv", 5, 0, true), ("Show.S01E02.mkv", done, 0, true)])
        };
        let second = |state: &str| Media { id: 99, file_index: 1, state: state.into(), target: None, ..m.clone() };
        let gone = |m: Media| Media { original_gone: true, ..m };
        let both = [m.clone(), second("waiting")];
        assert_eq!(cleanup(&app, &t(4, 4), &s, &both), Cleanup::Nothing); // încă se descarcă
        assert_eq!(cleanup(&app, &t(5, 6), &s, &both), Cleanup::Stop);
        assert_eq!(cleanup(&app, &t(5, 0), &s, &both), Cleanup::Files(vec![m.id]));
        for state in ["waiting", "preparing", "indexing", "attention"] {
            assert_eq!(cleanup(&app, &t(5, 0), &s, &[gone(m.clone()), second(state)]), Cleanup::Nothing, "{state}");
        }
        assert_eq!(cleanup(&app, &t(5, 0), &s, &[gone(m.clone()), gone(second("deleted"))]), Cleanup::Torrent);
        assert_eq!(cleanup(&app, &t(5, 6), &s, &[second("deleted")]), Cleanup::Stop);
        assert_eq!(cleanup(&app, &t(5, 0), &s, &[second("deleted")]), Cleanup::Files(vec![99]));
        let lost = Media { note: "Copia a fost ștearsă din afara BoxTV".into(), ..second("deleted") };
        assert_eq!(cleanup(&app, &t(5, 0), &s, &[lost]), Cleanup::Nothing);
        assert_eq!(cleanup(&app, &t(5, 6), &Settings::default(), &both), Cleanup::Stop);
        assert_eq!(cleanup(&app, &t(5, 0), &Settings::default(), &both), Cleanup::Nothing);
        assert_eq!(cleanup(&app, &t(5, 0), &s, &[]), Cleanup::Nothing);
        fs::write(app.cfg.library.join(m.target.as_ref().unwrap()), "trunchiat").unwrap();
        assert_eq!(cleanup(&app, &t(5, 0), &s, &both), Cleanup::Nothing);
    }

    #[test]
    fn symlink_cannot_leave_library() {
        let (dir, app) = app();
        std::os::unix::fs::symlink(dir.path(), app.cfg.library.join("Seriale")).unwrap();
        assert!(library::resolve(&app.cfg, "Seriale/x.mp4").is_err());
    }

    #[test]
    fn interrupted_publish_is_adopted() {
        let (_dir, app) = app();
        let m = published(&app);
        assert!(adopt(&app, &m).unwrap());
        fs::remove_file(app.cfg.library.join(m.target.as_ref().unwrap())).unwrap();
        assert!(!adopt(&app, &m).unwrap());
        assert_eq!(app.db.get(m.id).unwrap().unwrap().target, None);
    }
}
