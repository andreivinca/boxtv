use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, LazyLock};

use anyhow::{Context, Result};
use axum::extract::{DefaultBodyLimit, FromRequestParts, Form, Multipart, Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header, request::Parts};
use axum::middleware::{self, Next};
use axum::response::{AppendHeaders, Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use minijinja::value::Serde;
use minijinja::{Environment, context};
use regex::Regex;
use rusqlite::params;
use serde::Serialize;
use serde_json::{Value, json};

use crate::auth::User;
use crate::avatars::AVATARS;
use crate::config::WARN_FREE;
use crate::db::{Media, Person, now};
use crate::transmission::{DOWNLOADING, STOPPED, Torrent};
use crate::vpn::Vpn;
use crate::worker::{JobDir, play_order};
use tower::ServiceExt;
use tower_http::services::ServeFile;

use crate::{App, auth, library, media, names, stills, tv};

const MAX_TORRENT: usize = 10 << 20;
pub type Shared = Arc<App>;

/// Aplicația și cine o folosește, pentru pagini.
struct Visit {
    app: Shared,
    user: Option<User>,
}

impl std::ops::Deref for Visit {
    type Target = App;
    fn deref(&self) -> &App {
        &self.app
    }
}

impl FromRequestParts<Shared> for Visit {
    type Rejection = std::convert::Infallible;
    async fn from_request_parts(parts: &mut Parts, app: &Shared) -> Result<Self, Self::Rejection> {
        Ok(Self { app: app.clone(), user: parts.extensions.get().cloned() })
    }
}

impl Visit {
    fn name(&self) -> &str {
        self.user.as_ref().map_or("", |u| &u.0)
    }
}
pub type Fields = HashMap<String, String>;

pub struct Failure(pub StatusCode, pub String);

impl From<anyhow::Error> for Failure {
    fn from(e: anyhow::Error) -> Self {
        Self(StatusCode::CONFLICT, format!("{e:#}"))
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error": self.1}))).into_response()
    }
}

pub type Reply<T> = Result<T, Failure>;

pub fn bad(text: impl Into<String>) -> Failure {
    Failure(StatusCode::BAD_REQUEST, text.into())
}

fn missing(text: &str) -> Failure {
    Failure(StatusCode::NOT_FOUND, text.into())
}

/// Fișierele, SQLite și RPC sunt blocante, deci nu rulează pe firele async.
pub async fn blocking<T: Send + 'static>(job: impl FnOnce() -> Reply<T> + Send + 'static) -> Reply<T> {
    tokio::task::spawn_blocking(job)
        .await
        .unwrap_or_else(|_| Err(Failure(StatusCode::INTERNAL_SERVER_ERROR, "Eroare internă".into())))
}

// --- Șabloane ---------------------------------------------------------------------

fn size(n: f64) -> String {
    let (mut n, mut unit) = (n, 0);
    while n >= 1024.0 && unit < 4 {
        n /= 1024.0;
        unit += 1;
    }
    let digits = unit.max(2) - 2;
    format!("{n:.digits$} {}", ["B", "KiB", "MiB", "GiB", "TiB"][unit]).replace('.', ",")
}

/// „1 episod”, „10 episoade”, „20 de episoade”.
fn episodes(n: usize) -> String {
    match n {
        1 => "1 episod".into(),
        n if n == 0 || (1..20).contains(&(n % 100)) => format!("{n} episoade"),
        n => format!("{n} de episoade"),
    }
}

fn eta(seconds: i64) -> String {
    match (seconds, (seconds + 30) / 60) {
        (..0, _) => String::new(),
        (_, m) if m < 60 => format!("{} min", m.max(1)),
        (_, m) => format!("{} h {:02} min", m / 60, m % 60),
    }
}

/// Se schimbă odată cu fișierele, deci browserul le poate păstra oricât.
static ASSET: LazyLock<String> = LazyLock::new(|| {
    let mut hash = std::hash::DefaultHasher::new();
    (CSS, JS).hash(&mut hash);
    format!("{:x}", hash.finish())
});
const CSS: &str = include_str!("assets/style.css");
const JS: &str = include_str!("assets/app.js");

static TEMPLATES: LazyLock<Environment> = LazyLock::new(|| {
    let mut env = Environment::new();
    macro_rules! add {
        ($($name:literal),*) => { $(env.add_template($name, include_str!(concat!("templates/", $name))).unwrap();)* };
    }
    add!("avatar.html", "base.html", "parts.html", "home.html", "add.html", "torrent.html", "series.html", "setup.html", "login.html", "play.html",
        "settings.html", "settings_general.html", "settings_tvs.html", "settings_tv.html", "settings_security.html", "settings_profile.html", "vpn.html");
    env.add_filter("size", size);
    env.add_filter("eta", eta);
    env.add_filter("rating", |r: f64| format!("{r:.1}").replace('.', ","));
    env.add_filter("episodes", episodes);
    // Rotunjit în jos: 99,9% nu se afișează ca 100%.
    env.add_filter("percent", |x: f64| (x * 100.0) as i64);
    env.add_filter("width", |x: f64| format!("{:.1}%", x * 100.0));
    env.add_global("LANGUAGES", minijinja::Value::from(Serde(media::LANGUAGES)));
    env.add_global("AVATARS", minijinja::Value::from(Serde(AVATARS)));
    env.add_global("VIDEO", minijinja::Value::from(Serde(tv::VIDEO)));
    env.add_global("AUDIO", minijinja::Value::from(Serde(tv::AUDIO)));
    env.add_global("SIZES", minijinja::Value::from(Serde(tv::SIZES)));
    env.add_global("VIDEO_COMMANDS", minijinja::Value::from(Serde(tv::VIDEO_COMMANDS)));
    env.add_global("AUDIO_COMMANDS", minijinja::Value::from(Serde(tv::AUDIO_COMMANDS)));
    env
});

#[derive(Serialize)]
struct Item {
    #[serde(flatten)]
    m: Media,
    label: String,
    code: String,
    sub_name: String,
    /// (limba, precizări) pentru fiecare subtitrare din copia TV.
    sub_list: Vec<(String, String)>,
    status: &'static str,
    display: &'static str,
    fraction: f64,
    priority: i64,
    /// Originalul e complet în Transmission.
    original: bool,
    /// Torrentul e încă în Transmission.
    torrent: bool,
    /// Adresa cadrului extras din film, dacă există.
    still: Option<String>,
    /// Copia nu e la calea dată de titlul curent.
    untidy: bool,
}

/// Combină starea procesării cu progresul din Transmission.
fn item(app: &App, mut m: Media, t: Option<&Torrent>) -> Item {
    let live = t.and_then(|t| Some((t, t.at(m.file_index)?)));
    let (mut fraction, mut priority, mut original) = (0.0, 0, false);
    if let Some((_, (f, s))) = live {
        fraction = f.done as f64 / f.length.max(1) as f64;
        priority = s.priority;
        original = f.done == f.length && !m.original_gone;
    }
    let (status, display) = match (m.state.as_str(), live) {
        ("waiting", _) => ("waiting", "În așteptare"),
        ("preparing", _) => ("preparing", "Se pregătește"),
        ("indexing", _) => ("indexing", "Se publică"),
        ("ready", _) => ("ready", "Gata pe TV"),
        ("attention", _) => ("attention", "Necesită atenție"),
        ("deleted", _) => ("deleted", "Șters"),
        (_, None) => ("gone", "Indisponibil"),
        (_, Some((_, (_, s)))) if !s.wanted => ("skipped", "Neselectat"),
        (_, Some((t, _))) if t.checking() => ("checking", "Se verifică"),
        _ if original => ("waiting", "În așteptare"),
        (_, Some((t, _))) if t.status == STOPPED => ("paused", "În pauză"),
        _ => ("downloading", "Se descarcă"),
    };
    if status == "preparing" {
        fraction = m.progress;
    }
    if status == "gone" {
        m.note = "Nu pot citi torrentul din Transmission".into();
    }
    Item {
        label: names::label(&m),
        code: names::code(&m),
        sub_name: media::language_name(&m.sub_used).to_lowercase(),
        sub_list: media::sub_groups(if m.subs.is_empty() { &m.sub_used } else { &m.subs }),
        still: (m.state != "deleted" && stills::path(&app.cfg, &m).exists())
            .then(|| format!("/still/{}/{}", m.hash, m.file_index)),
        untidy: m.target.as_ref().is_some_and(|t| *t != names::target(&m)),
        m, status, display, fraction, priority, original, torrent: live.is_some(),
    }
}

#[derive(Serialize)]
struct Download<'a> {
    #[serde(flatten)]
    t: &'a Torrent,
    done: bool,
    downloading: bool,
    text: &'static str,
    title: String,
    count: usize,
    ready: usize,
}

fn download<'a>(t: &'a Torrent, rows: &[&Media]) -> Download<'a> {
    let done = t.left_until_done == 0 && t.has_metadata();
    let text = match t.status {
        STOPPED if done => "Descărcat",
        STOPPED => "În pauză",
        _ if !t.has_metadata() => "Se citesc metadatele",
        1 | 2 => "Se verifică",
        _ if done => "Descărcat",
        DOWNLOADING => "Se descarcă",
        _ => "La coadă",
    };
    let title = match rows {
        [] => t.name.clone(),
        [one] => names::label(one),
        [first, rest @ ..] if first.kind == "serial"
            && rest.iter().all(|r| (&r.title, r.season) == (&first.title, first.season)) =>
        {
            format!("{}, sezonul {}", first.title, first.season)
        }
        _ => t.name.clone(),
    };
    let ready = rows.iter().filter(|r| r.state == "ready").count();
    Download { t, done, downloading: t.status == DOWNLOADING, text, title, count: rows.len(), ready }
}

fn notes(app: &App, error: &str, free: i64) -> Result<Vec<(&'static str, String)>> {
    let mut notes = vec![];
    if !error.is_empty() {
        notes.push(("bad", format!("{error}. Progresul descărcărilor nu este disponibil.")));
    }
    if app.db.status("transmission")?.is_none_or(|(_, at)| now() - at > 120) {
        notes.push(("bad", "Serviciul de procesare BoxTV nu rulează (boxtv-worker).".into()));
    }
    if let Some((e, _)) = app.db.status("dlna")?.filter(|(v, _)| !v.is_empty()) {
        notes.push(("bad", format!("Televizorul nu poate vedea biblioteca: {e}")));
    }
    if app.db.status("legacy")?.is_some_and(|(v, _)| !v.is_empty()) {
        notes.push(("warn", "Automatizarea veche (philips-tv) este activă, așa că BoxTV nu pregătește fișiere.".into()));
    }
    if let Some((e, _)) = app.db.status("imdb")?.filter(|(v, _)| !v.is_empty()) {
        notes.push(("warn", format!("Nu pot lua notele IMDb: {e}. Reîncerc în câteva minute.")));
    }
    if let Some(s) = app.vpn.as_deref().map(Vpn::state).transpose()?.filter(|s| s.kind == "bad") {
        notes.push(("warn", format!("VPN: {}", s.text)));
    }
    if free < WARN_FREE {
        notes.push(("warn", format!("Spațiu puțin: {} liberi.", size(free as f64))));
    }
    Ok(notes)
}

fn page(app: &Visit, name: &str, path: &str, error: &str, data: minijinja::Value) -> Reply<Html<String>> {
    let (free, total) = library::disk(&app.cfg.downloads)?;
    let me = app.db.profiles()?.into_iter().find(|p| app.user.as_ref().is_some_and(|u| u.0 == p.name));
    let shared = context! {
        me => Serde(me),
        path, free, total, low => free < WARN_FREE, notes => Serde(notes(app, error, free)?), asset => ASSET.as_str(), used => 1.0 - free as f64 / total as f64,
    };
    let html = TEMPLATES.get_template(name).and_then(|t| t.render(context! { ..data, ..shared }));
    Ok(Html(html.map_err(|e| anyhow::anyhow!("Șablon {name}: {e:#}"))?))
}

/// Pagina „Pregătire” nu are nevoie de bază de date sau de folderul cu filme.
pub fn setup_page(data: minijinja::Value) -> Reply<Html<String>> {
    bare_page("setup.html", data)
}

/// Pagină fără meniu, pentru cine nu a ajuns încă în aplicație.
pub fn bare_page(name: &str, data: minijinja::Value) -> Reply<Html<String>> {
    let html = TEMPLATES
        .get_template(name)
        .and_then(|t| t.render(context! { ..data, ..context! { setup => true, asset => ASSET.as_str() } }));
    Ok(Html(html.map_err(|e| anyhow::anyhow!("Șablon {name}: {e:#}"))?))
}

fn live(app: &App) -> (Vec<Torrent>, String) {
    app.transmission.torrents().map_or_else(|e| (vec![], format!("{e:#}")), |t| (t, String::new()))
}

fn by_hash<'a>(torrents: &'a [Torrent], hash: &str) -> Option<&'a Torrent> {
    torrents.iter().find(|t| t.hash == hash)
}

// --- Pagini -----------------------------------------------------------------------

fn home(app: &Visit) -> Reply<Html<String>> {
    let (mut torrents, error) = live(app);
    torrents.sort_by_key(|t| -t.added_date);
    let rows = app.db.list("ORDER BY title,season,episode", [])?;
    // Cele descărcate se șterg singure după conversie; rămân aici doar dacă nu au niciun card cu care să ajungi la ele.
    let active: Vec<_> = torrents
        .iter()
        .map(|t| download(t, &rows.iter().filter(|r| r.hash == t.hash).collect::<Vec<_>>()))
        .filter(|d| !d.done || d.count == 0)
        .collect();
    let items: Vec<_> = rows.iter().map(|r| item(app, r.clone(), by_hash(&torrents, &r.hash))).collect();
    let titles = titles(&items, &app.db.show_ratings()?);
    page(app, "home.html", "/", &error, context! {
        active => Serde(active), titles => Serde(titles)
    })
}

fn torrent(app: &Visit, hash: &str) -> Reply<Html<String>> {
    let (torrents, error) = live(app);
    let t = by_hash(&torrents, hash);
    let settings = match (app.db.settings(hash)?, t) {
        (Some(s), _) => s,
        (None, Some(t)) => app.db.ensure_torrent(hash, &t.name)?,
        _ => return Err(missing("Torrentul nu există")),
    };
    let rows = play_order(app.db.of_torrent(hash)?, None);
    let following = t.and_then(|t| {
        let order = play_order(rows.clone(), settings.start_index);
        order.iter().map(|r| r.file_index).find(|i| t.missing(*i))
    });
    let series = rows.iter().any(|r| r.kind == "serial");
    let t_view = t.map(|t| download(t, &rows.iter().collect::<Vec<_>>()));
    let items: Vec<_> = rows.iter().map(|r| item(app, r.clone(), t)).collect();
    page(app, "torrent.html", "", &error, context! {
        t => Serde(t_view), rows => Serde(items), settings => Serde(settings), following, series
    })
}

/// Un titlu din galerie: un film sau un serial cu toate episoadele lui.
#[derive(Serialize)]
struct Title<'a> {
    title: &'a str,
    film: Option<&'a Item>,
    still: Option<&'a String>,
    seasons: usize,
    ready: usize,
    working: usize,
    imdb: Option<f64>,
    /// Un episod oarecare, pentru acțiunile pe tot serialul.
    id: i64,
    /// Episodul la care se lucrează acum.
    lead: Option<&'a Item>,
}

/// Cât de important e un titlu în lucru pentru cardul serialului; `None` dacă nu se lucrează la el.
fn urgency(i: &Item) -> Option<u8> {
    ["paused", "waiting", "checking", "downloading", "indexing", "preparing", "attention"]
        .iter()
        .position(|s| *s == i.status)
        .map(|p| p as u8)
}

/// Grupează titlurile gata sau în lucru.
fn titles<'a>(items: &'a [Item], ratings: &HashMap<String, f64>) -> Vec<Title<'a>> {
    let mut series: BTreeMap<&str, Vec<&Item>> = BTreeMap::new();
    let mut all = vec![];
    for i in items.iter().filter(|i| i.status == "ready" || urgency(i).is_some()) {
        if i.m.kind == "serial" {
            series.entry(&i.m.title).or_default().push(i);
        } else {
            all.push(Title { title: &i.m.title, film: Some(i), still: None, seasons: 0, ready: 0, working: 0, imdb: None, id: i.m.id, lead: None });
        }
    }
    all.extend(series.into_iter().map(|(title, rows)| {
        let ready = rows.iter().filter(|r| r.status == "ready").count();
        Title {
            title,
            film: None,
            still: rows.iter().find_map(|r| r.still.as_ref()),
            seasons: rows.iter().map(|r| r.m.season).collect::<HashSet<_>>().len(),
            ready,
            working: rows.len() - ready,
            imdb: ratings.get(title).copied(),
            id: rows[0].m.id,
            // La egalitate `max_by` îl ia pe ultimul, iar noi vrem primul episod.
            lead: rows.iter().rev().copied().filter(|r| r.status != "ready").max_by(|a, b| {
                (urgency(a), a.priority).cmp(&(urgency(b), b.priority)).then(a.fraction.total_cmp(&b.fraction))
            }),
        }
    }));
    all.sort_by_key(|t| t.title.to_lowercase());
    all
}

fn series(app: &Visit, title: &str) -> Reply<Response> {
    let (torrents, error) = live(app);
    let rows = app.db.list(
        "WHERE kind='serial' AND title=?1 AND NOT (state='deleted' AND note='') ORDER BY season,episode",
        [title],
    )?;
    let mut rows: Vec<_> = rows.into_iter().map(|r| { let t = by_hash(&torrents, &r.hash); item(app, r, t) }).collect();
    // Dacă Transmission nu răspunde, episoadele nedescărcate rămân pe pagină, ca indisponibile.
    rows.retain(|r| r.status != "skipped" && (r.status != "gone" || !error.is_empty()));
    if rows.is_empty() {
        // Ultimul episod a fost șters sau titlul a fost corectat.
        return Ok(Redirect::to("/").into_response());
    }
    let mut seasons: BTreeMap<i64, Vec<Item>> = BTreeMap::new();
    for r in rows {
        seasons.entry(r.m.season).or_default().push(r);
    }
    let seasons: Vec<_> = seasons
        .into_iter()
        .map(|(season, rows)| {
            let bytes: i64 = rows.iter().map(|r| r.m.target_size).sum();
            context! { season, bytes, count => rows.len(), rows => Serde(rows) }
        })
        .collect();
    page(app, "series.html", "/", &error, context! { title, seasons, imdb => app.db.show_ratings()?.get(title) }).map(IntoResponse::into_response)
}

fn tvs(app: &Visit) -> Reply<Html<String>> {
    let tvs: Vec<_> = app.db.tvs()?.into_iter().map(|t| {
        let names = |list, codes: &[String]| codes.iter().map(|c| tv::name(list, c)).collect::<Vec<_>>().join(", ");
        let p = &t.profile;
        let size = tv::SIZES.iter().find(|s| s.0 == p.height).map_or("", |s| s.2);
        context! { video => names(tv::VIDEO, &p.video), audio => names(tv::AUDIO, &p.audio), size, t => Serde(&t) }
    }).collect();
    page(app, "settings_tvs.html", "/setari/televizoare", "", context! { tvs })
}

/// Formularul unui televizor; `nou` pornește de la formatele obișnuite.
fn tv_page(app: &Visit, id: &str) -> Reply<Html<String>> {
    let tv = if id == "nou" {
        tv::Tv { id: 0, name: String::new(), active: false, profile: tv::Profile::default() }
    } else {
        app.db.tvs()?.into_iter().find(|t| t.id.to_string() == id).ok_or_else(|| missing("Televizorul nu există"))?
    };
    page(app, "settings_tv.html", "/setari/televizoare", "", context! { tv => Serde(tv) })
}

/// Un profil: numele, avatarul și parola lui; `nou` îl adaugă.
fn profile_page(app: &Visit, id: &str) -> Reply<Html<String>> {
    let all = app.db.profiles()?;
    let profile = if id == "nou" {
        let free = AVATARS.iter().find(|a| !all.iter().any(|p| p.avatar == a.0)).unwrap_or(&AVATARS[0]);
        Person { id: 0, name: String::new(), avatar: free.0.into() }
    } else {
        app.auth.profile(number_id(id)?)?
    };
    page(app, "settings_profile.html", "/setari/securitate", "", context! { profile => Serde(profile) })
}

fn number_id(id: &str) -> Reply<i64> {
    id.parse().map_err(|_| missing("Profilul nu există"))
}

// --- Acțiuni ----------------------------------------------------------------------

static MAGNET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^magnet:\?(?:.*&)?xt(?:\.\d+)?=urn:(?:btih:(?:[0-9a-f]{40}|[a-z2-7]{32})|btmh:[0-9a-f]+)(?:&|$)")
        .unwrap()
});

pub fn field<'a>(f: &'a Fields, key: &str) -> &'a str {
    f.get(key).map_or("", |v| v.trim())
}

fn language(f: &Fields, key: &str) -> Reply<&'static str> {
    media::language(field(f, key)).map(|l| l.code).ok_or_else(|| bad("Limbă necunoscută"))
}

fn number(f: &Fields, key: &str, range: std::ops::RangeInclusive<i64>) -> Reply<Option<i64>> {
    match field(f, key) {
        "" => Ok(None),
        v => v.parse().ok().filter(|n| range.contains(n)).map(Some).ok_or_else(|| {
            bad(format!("Valoare invalidă: {}", v.chars().take(20).collect::<String>()))
        }),
    }
}

fn add(app: &App, f: &Fields, file: Option<Vec<u8>>) -> Reply<Value> {
    let lang = language(f, "lang")?;
    let start = number(f, "start", 0..=999)?;
    let magnet = field(f, "magnet");
    let added = match (magnet, file) {
        ("", None) => return Err(bad("Alege un magnet sau un fișier .torrent")),
        ("", Some(data)) if data.len() > MAX_TORRENT => return Err(bad("Fișierul depășește 10 MiB")),
        ("", Some(data)) => {
            if !data.starts_with(b"d") || !data.windows(6).any(|w| w == b"4:info") {
                return Err(bad("Fișierul nu este un .torrent valid"));
            }
            app.transmission.add_file(&data)?
        }
        (_, Some(_)) => return Err(bad("Alege magnetul sau fișierul .torrent, nu amândouă")),
        (m, None) if !MAGNET.is_match(m) => return Err(bad("Linkul nu este un magnet BitTorrent valid")),
        (m, None) => app.transmission.add_magnet(m)?,
    };
    if !added.duplicate {
        app.db.ensure_torrent(&added.hash, &added.name)?;
        app.db.run(
            "UPDATE torrents SET sub_lang=?2, start_episode=?3, delete_original=?4 WHERE hash=?1",
            params![added.hash, lang, start, field(f, "original") != "keep"],
        )?;
    }
    Ok(json!({"url": format!("/torrent/{}", added.hash), "duplicate": added.duplicate, "name": added.name}))
}

fn torrent_action(app: &App, hash: &str, action: &str, f: &Fields) -> Reply<Value> {
    let db = &app.db;
    db.settings(hash)?.ok_or_else(|| missing("Torrentul nu există"))?;
    match action {
        "pause" => app.transmission.run(hash, false)?,
        "resume" => app.transmission.run(hash, true)?,
        "lang" => {
            db.run("UPDATE torrents SET sub_lang=?2 WHERE hash=?1", [hash, language(f, "value")?])?;
            return Ok(json!({"message": "Limba se aplică la următoarele pregătiri"}));
        }
        "auto" => {
            db.run("UPDATE torrents SET auto_priority=?2 WHERE hash=?1", params![hash, field(f, "value") == "1"])?;
        }
        "original" => {
            let delete = field(f, "value") != "keep";
            db.run("UPDATE torrents SET delete_original=?2 WHERE hash=?1", params![hash, delete])?;
        }
        "remove" => {
            app.transmission.remove(hash)?;
            return Ok(json!({"message": "Torrentul a fost șters. Ce era gata pe TV a rămas."}));
        }
        "title" => {
            let title = title(f)?;
            for mut m in db.of_torrent(hash)?.into_iter().filter(|m| m.kind == "serial") {
                m.title = title.clone();
                db.save_title(&m)?;
                library::relocate(&app.cfg, db, m.id)?;
            }
        }
        _ => return Err(missing("Acțiune necunoscută")),
    }
    Ok(json!({}))
}

fn title(f: &Fields) -> Reply<String> {
    let title: String = field(f, "title").chars().take(200).collect();
    if title.is_empty() { Err(bad("Titlul nu poate fi gol")) } else { Ok(title) }
}

fn media_action(app: &App, id: i64, action: &str, f: &Fields) -> Reply<Value> {
    let (cfg, db) = (&app.cfg, &app.db);
    let m = db.get(id)?.ok_or_else(|| missing("Titlul nu există"))?;
    let message = match action {
        "next" => {
            db.run(
                "UPDATE torrents SET start_index=?2, start_episode=NULL WHERE hash=?1",
                params![m.hash, m.file_index],
            )?;
            format!("{} este următorul", names::label(&m))
        }
        "delete" => {
            library::delete_copy(cfg, db, id)?;
            "Șters".into()
        }
        "tidy" => {
            library::relocate(cfg, db, id)?;
            String::new()
        }
        "rating" => {
            if db.refresh_rating(id)? { "Se actualizează nota IMDb" } else { "Nota IMDb se încarcă deja" }.into()
        }
        "redo" => {
            if !matches!(m.state.as_str(), "attention" | "deleted") {
                return Err(anyhow::anyhow!("Titlul este deja în lucru sau are o copie").into());
            }
            app.transmission
                .torrent(&m.hash)?
                .filter(|_| !m.original_gone)
                .filter(|t| t.at(m.file_index).is_some_and(|(f, _)| f.done == f.length))
                .and_then(|t| library::source(cfg, &t, &m.rel_path, m.size))
                .context("Originalul complet nu mai este disponibil")?;
            if library::has_copy(&m) {
                library::delete_copy(cfg, db, id)?;
            }
            db.run(
                "UPDATE media SET state='waiting', requested=1, note='', warning='', updated_at=?2
                 WHERE id=?1 AND state IN ('attention','deleted')",
                params![id, now()],
            )?;
            "Adăugat în coada de pregătire".into()
        }
        "title" => {
            let mut new = m.clone();
            new.title = title(f)?;
            new.year = number(f, "year", 1888..=2100)?;
            new.kind = field(f, "kind").into();
            match new.kind.as_str() {
                "film" => {}
                "serial" => {
                    let need = || bad("Un serial are nevoie de sezon și episod");
                    new.season = number(f, "season", 0..=99)?.ok_or_else(need)?;
                    new.episode = number(f, "episode", 0..=999)?.ok_or_else(need)?;
                    new.ep_title = field(f, "ep_title").chars().take(200).collect();
                    if new.episode != m.episode {
                        new.episode_end = None;
                    }
                }
                _ => return Err(bad("Tip necunoscut")),
            }
            db.save_title(&new)?;
            if let Err(e) = library::relocate(cfg, db, id) {
                db.save_title(&m)?;
                return Err(e.into());
            }
            String::new()
        }
        _ => return Err(missing("Acțiune necunoscută")),
    };
    Ok(json!({"message": message}))
}

fn save_tv(app: &App, id: &str, f: &Fields) -> Reply<Value> {
    let id = match id {
        "nou" => None,
        id => Some(id.parse().map_err(|_| missing("Televizorul nu există"))?),
    };
    let name: String = field(f, "name").chars().take(60).collect();
    if name.is_empty() {
        return Err(bad("Scrie numele televizorului"));
    }
    let chosen = |kind: &str, list: &[(&str, &str)]| {
        list.iter().filter(|c| f.contains_key(&format!("{kind}.{}", c.0))).map(|c| c.0.to_string()).collect()
    };
    let profile = tv::Profile {
        video: chosen("video", tv::VIDEO),
        height: number(f, "height", 1..=9999)?.unwrap_or(0),
        hdr: f.contains_key("hdr"),
        dolby_vision: f.contains_key("dolby_vision"),
        audio: chosen("audio", tv::AUDIO),
        channels: number(f, "channels", 1..=9)?.unwrap_or(0),
        video_command: field(f, "video_command").into(),
        audio_command: field(f, "audio_command").into(),
    };
    let wrong = |e: anyhow::Error| bad(format!("{e:#}"));
    profile.validate().map_err(wrong)?;
    {
        // Două salvări deodată ar folosi același dosar.
        static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        std::fs::create_dir_all(&app.cfg.work).context("Nu pot crea dosarul de lucru")?;
        let dir = JobDir::new(&app.cfg, "proba")?;
        media::test_commands(&profile, &dir.0).map_err(wrong)?;
    }
    if !app.db.save_tv(id, &name, &profile)? {
        return Err(bad("Numele e folosit deja de alt televizor sau televizorul a fost șters"));
    }
    Ok(json!({"url": "/setari/televizoare"}))
}

fn tv_action(app: &App, id: i64, action: &str) -> Reply<Value> {
    match action {
        "use" if app.db.use_tv(id)? => Ok(json!({"message": "Următoarele titluri se pregătesc pentru acest televizor"})),
        "delete" if app.db.delete_tv(id)? => Ok(json!({"message": "Șters"})),
        "use" | "delete" => Err(missing("Televizorul nu există sau e folosit acum")),
        _ => Err(missing("Acțiune necunoscută")),
    }
}

// --- Rute -------------------------------------------------------------------------

async fn upload(State(app): State<Shared>, mut form: Multipart) -> Reply<Json<Value>> {
    let (mut fields, mut file) = (Fields::new(), None);
    let broken = |_| bad("Formular invalid sau prea mare");
    while let Some(part) = form.next_field().await.map_err(broken)? {
        let name = part.name().unwrap_or_default().to_string();
        if name == "file" {
            let chosen = part.file_name().is_some_and(|n| !n.is_empty());
            let data = part.bytes().await.map_err(broken)?;
            file = chosen.then(|| data.to_vec());
        } else {
            fields.insert(name, part.text().await.map_err(broken)?);
        }
    }
    blocking(move || add(&app, &fields, file)).await.map(Json)
}

/// Antetul propriu nu poate fi trimis de alt site fără CORS, deci oprește cererile falsificate.
pub async fn guard(request: Request, next: Next) -> Response {
    let read_only = matches!(*request.method(), Method::GET | Method::HEAD);
    if !read_only && request.headers().get("x-boxtv").is_none_or(|v| v != "1") {
        return Failure(StatusCode::FORBIDDEN, "Cerere respinsă".into()).into_response();
    }
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    for (name, value) in [
        (header::CONTENT_SECURITY_POLICY,
         "default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; frame-ancestors 'none'"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "same-origin"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    headers.entry(header::CACHE_CONTROL).or_insert(HeaderValue::from_static("no-cache"));
    response
}

// --- Redarea ----------------------------------------------------------------------

/// Copia gata de redat; calea vine din bază, nu din adresă.
fn film(app: &App, id: i64) -> Reply<(Media, std::path::PathBuf)> {
    let m = app.db.get(id)?.filter(|m| m.state == "ready").ok_or_else(|| missing("Filmul nu e gata de redat"))?;
    let path = library::resolve(&app.cfg, m.target.as_deref().unwrap_or_default())?;
    if path.is_file() { Ok((m, path)) } else { Err(missing("Filmul nu mai e pe disc")) }
}

/// Playerul din browser, pe tot ecranul.
fn play_page(app: &App, id: i64) -> Reply<Html<String>> {
    let (m, path) = film(app, id)?;
    let info = media::probe(&path)?;
    let next = app.db.list(
        "WHERE kind='serial' AND title=?1 AND state='ready' AND (season,episode)>(?2,?3) ORDER BY season,episode LIMIT 1",
        params![m.title, m.season, m.episode],
    )?.pop().filter(|_| m.kind == "serial");
    let back = if m.kind == "serial" { format!("/serial/{}", encode(&m.title)) } else { "/".into() };
    bare_page("play.html", context! {
        id, back, title => names::label(&m), detail => m.ep_title, size => m.target_size, kind => info.browser_type(), tracks => Serde(info.tracks()),
        dolby_vision => info.picture().is_some_and(|p| p.2 == media::Color::DolbyVision),
        next => next.map(|n| context! { id => n.id, title => names::label(&n) }),
    })
}

fn encode(text: &str) -> String {
    text.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { char::from(b).to_string() } else { format!("%{b:02X}") }).collect()
}

async fn play_video(State(app): State<Shared>, Path(id): Path<i64>, request: Request) -> Reply<Response> {
    let (_, path) = blocking(move || film(&app, id)).await?;
    let Ok(response) = ServeFile::new(path).with_buf_chunk_size(256 << 10).oneshot(request).await;
    let mut response = response.map(axum::body::Body::new);
    // nginx ar copia altfel filmul pe disc înainte să-l trimită.
    response.headers_mut().insert("x-accel-buffering", HeaderValue::from_static("no"));
    Ok(response)
}

async fn play_subtitle(State(app): State<Shared>, Path((id, number)): Path<(i64, usize)>) -> Reply<Response> {
    let text = blocking(move || Ok(media::web_subtitle(&film(&app, id)?.1, number)?)).await?;
    Ok(([(header::CONTENT_TYPE, "text/vtt; charset=utf-8"), (header::CACHE_CONTROL, "private, max-age=86400")], text).into_response())
}

/// Pentru VLC și alte playere din casă: ele iau filmul de la serverul DLNA, care nu cere parolă.
fn playlist(app: &App, id: i64, host: &str) -> Reply<Response> {
    let (m, path) = film(app, id)?;
    let name = host.rsplit_once(':').map_or(host, |h| h.0);
    let name = if name.parse::<std::net::Ipv4Addr>().is_ok() { name } else { "127.0.0.1" };
    let ext = path.extension().unwrap_or_default().to_string_lossy().into_owned();
    let text = format!("#EXTM3U\n#EXTINF:{},{}\nhttp://{name}:{}/MediaItems/m{id}.{ext}\n", m.duration, names::label(&m).replace(['\n', '\r'], " "), app.dlna.port());
    Ok(([(header::CONTENT_TYPE, "audio/x-mpegurl"), (header::CONTENT_DISPOSITION, "attachment; filename=\"film.m3u\"")], text).into_response())
}

fn player_action(app: &App, id: &str, action: &str, f: &Fields) -> Reply<Value> {
    Ok(match (action, f.get("media")) {
        ("play", Some(media)) => {
            let media = media.parse().map_err(|_| bad("Film necunoscut"))?;
            let (m, _) = film(app, media)?;
            let name = app.players.start(id, media)?;
            json!({"message": format!("{} pornește pe {name}", names::label(&m))})
        }
        ("forget", _) => {
            app.players.forget(id)?;
            json!({})
        }
        _ => {
            app.players.command(id, action)?;
            json!({})
        }
    })
}

async fn still(State(app): State<Shared>, Path((hash, index)): Path<(String, i64)>) -> Reply<Response> {
    let image = blocking(move || {
        // Calea se construiește din rândul găsit în bază, nu din adresă.
        let rows = app.db.list("WHERE hash=?1 AND file_index=?2", params![hash, index])?;
        let row = rows.first().ok_or_else(|| missing("Imaginea nu există"))?;
        std::fs::read(stills::path(&app.cfg, row)).map_err(|_| missing("Imaginea nu există"))
    })
    .await?;
    Ok(([(header::CONTENT_TYPE, "image/jpeg"), (header::CACHE_CONTROL, "private, max-age=86400")], image).into_response())
}

pub async fn asset(uri: Uri) -> Response {
    let (kind, body): (_, &'static [u8]) = match uri.path() {
        "/static/app.js" => ("text/javascript; charset=utf-8", JS.as_bytes()),
        "/static/style.css" => ("text/css; charset=utf-8", CSS.as_bytes()),
        "/static/waiting.jpg" => ("image/jpeg", include_bytes!("assets/waiting.jpg")),
        "/static/icon.svg" => ("image/svg+xml", include_bytes!("assets/icon.svg")),
        "/static/onest-latin.woff2" => ("font/woff2", include_bytes!("assets/onest-latin.woff2")),
        "/static/onest-latin-ext.woff2" => ("font/woff2", include_bytes!("assets/onest-latin-ext.woff2")),
        _ => return missing("Pagina nu există").into_response(),
    };
    ([(header::CONTENT_TYPE, kind), (header::CACHE_CONTROL, "public, max-age=604800")], body).into_response()
}

fn vpn_action(app: &App, action: &str, f: &Fields) -> Reply<Value> {
    let vpn = app.vpn.as_deref().ok_or_else(|| missing("VPN-ul nu e disponibil aici"))?;
    match action {
        "file" => {
            let text = field(f, "file");
            if text.is_empty() {
                return Err(bad("Alege fișierul .conf"));
            }
            vpn.save(field(f, "name"), text).map_err(|e| bad(format!("{e:#}")))?;
            Ok(json!({"reload": true}))
        }
        "on" => {
            let on = field(f, "value") == "1";
            vpn.switch(on)?;
            Ok(json!({"message": if on { "VPN-ul pornește" } else { "VPN-ul se oprește" }}))
        }
        "check" => { vpn.check()?; Ok(json!({})) }
        "delete" => { vpn.delete()?; Ok(json!({"url": "/setari/securitate"})) }
        _ => Err(missing("Comandă necunoscută")),
    }
}

pub fn router(app: Shared) -> Router {
    let action = |State(app): State<Shared>, Path((hash, action)): Path<(String, String)>, Form(f): Form<Fields>| {
        async move { blocking(move || torrent_action(&app, &hash, &action, &f)).await.map(Json) }
    };
    let title_action = |State(app): State<Shared>, Path((id, action)): Path<(i64, String)>, Form(f): Form<Fields>| {
        async move { blocking(move || media_action(&app, id, &action, &f)).await.map(Json) }
    };
    Router::new()
        .route("/", get(|app: Visit| blocking(move || home(&app))))
        .route("/adauga", get(|app: Visit| {
            blocking(move || page(&app, "add.html", "/adauga", "", context! { delete_original => app.db.delete_original()? }))
        }))
        .route("/setari", get(|app: Visit| {
            blocking(move || page(&app, "settings_general.html", "/setari", "", context! { delete_original => app.db.delete_original()? }))
        }))
        .route("/setari/televizoare", get(|app: Visit| blocking(move || tvs(&app))))
        .route("/setari/televizoare/{id}", get(|app: Visit, Path(id): Path<String>| {
            blocking(move || tv_page(&app, &id))
        }))
        .route("/setari/securitate", get(|app: Visit| {
            blocking(move || {
                let vpn = app.vpn.as_deref().map(Vpn::state).transpose()?;
                page(&app, "settings_security.html", "/setari/securitate", "", context! { profiles => Serde(app.db.profiles()?), vpn => Serde(vpn) })
            })
        }))
        .route("/setari/securitate/{id}", get(|app: Visit, Path(id): Path<String>| blocking(move || profile_page(&app, &id))))
        .route("/api/profile/{id}", post(|app: Visit, Path(id): Path<String>, Form(f): Form<Fields>| {
            blocking(move || {
                let cookie = if id == "nou" { app.auth.create(&f)? } else { app.auth.describe(number_id(&id)?, &f)?; None };
                Ok((cookie.map(AppendHeaders), Json(json!({"url": "/setari/securitate"}))))
            })
        }))
        .route("/api/profile/{id}/password", post(|app: Visit, Path(id): Path<String>, Form(f): Form<Fields>| {
            blocking(move || {
                let cookie = app.auth.change(app.name(), number_id(&id)?, &f)?;
                Ok((cookie.map(AppendHeaders), Json(json!({"message": "Parola a fost schimbată"}))))
            })
        }))
        .route("/api/profile/{id}/delete", post(|app: Visit, Path(id): Path<String>| {
            blocking(move || { app.auth.delete(app.name(), number_id(&id)?)?; Ok(Json(json!({"url": "/setari/securitate"}))) })
        }))
        .route("/api/settings/logout", post(|State(app): State<Shared>, headers: HeaderMap| {
            blocking(move || Ok((app.auth.forget(&headers)?, Json(json!({"reload": true})))))
        }))
        .route("/api/vpn/{action}", post(|State(app): State<Shared>, Path(action): Path<String>, Form(f): Form<Fields>| {
            blocking(move || vpn_action(&app, &action, &f).map(Json))
        }))
        .route("/api/settings/original", post(|State(app): State<Shared>, Form(f): Form<Fields>| {
            blocking(move || { app.db.set_delete_original(field(&f, "value") == "1")?; Ok(Json(json!({}))) })
        }))
        .route("/api/tv/{id}", post(|State(app): State<Shared>, Path(id): Path<String>, Form(f): Form<Fields>| {
            blocking(move || save_tv(&app, &id, &f).map(Json))
        }))
        .route("/api/tv/{id}/{action}", post(|State(app): State<Shared>, Path((id, action)): Path<(i64, String)>| {
            blocking(move || tv_action(&app, id, &action).map(Json))
        }))
        .route("/pregatire", get(|State(app): State<Shared>| blocking(move || crate::setup::external(&app))))
        .route("/biblioteca", get(|| async { Redirect::permanent("/") }))
        .route("/serial/{title}", get(|app: Visit, Path(title): Path<String>| {
            blocking(move || series(&app, &title))
        }))
        .route("/torrent/{hash}", get(|app: Visit, Path(hash): Path<String>| {
            blocking(move || torrent(&app, &hash))
        }))
        .route("/still/{hash}/{index}", get(still))
        .route("/reda/{id}", get(|State(app): State<Shared>, Path(id): Path<i64>| blocking(move || play_page(&app, id))))
        .route("/reda/{id}/video", get(play_video))
        .route("/reda/{id}/subtitrare/{number}", get(play_subtitle))
        .route("/reda/{id}/film.m3u", get(|State(app): State<Shared>, Path(id): Path<i64>, headers: HeaderMap| {
            blocking(move || playlist(&app, id, headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or_default()))
        }))
        .route("/api/players", get(|State(app): State<Shared>| blocking(move || Ok(Json(app.players.states())))))
        .route("/api/players/search", post(|State(app): State<Shared>| {
            blocking(move || { app.players.search()?; Ok(Json(app.players.states())) })
        }))
        .route("/api/players/{id}/{action}", post(|State(app): State<Shared>, Path((id, action)): Path<(String, String)>, Form(f): Form<Fields>| {
            blocking(move || player_action(&app, &id, &action, &f).map(Json))
        }))
        .route("/api/add", post(upload))
        .route("/api/torrent/{hash}/{action}", post(action))
        .route("/api/media/{id}/{action}", post(title_action))
        .fallback(asset)
        .layer(DefaultBodyLimit::max(MAX_TORRENT + (1 << 20)))
        .layer(middleware::from_fn(guard))
        .with_state(app)
}

pub fn main(app: App) -> Result<()> {
    tokio::runtime::Runtime::new()?.block_on(async {
        let listener = tokio::net::TcpListener::bind(&app.cfg.listen).await?;
        println!("BoxTV ascultă pe http://{}", app.cfg.listen);
        let service = auth::protect(app.auth.clone(), router(Arc::new(app))).into_make_service_with_connect_info::<std::net::SocketAddr>();
        axum::serve(listener, service).await?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatting() {
        assert_eq!(size(9628247231.0), "9,0 GiB");
        assert_eq!(size(512.0), "512 B");
        assert_eq!([1, 10, 20, 101, 120].map(episodes), ["1 episod", "10 episoade", "20 de episoade", "101 episoade", "120 de episoade"]);
        assert_eq!((eta(-1), eta(20), eta(7500)), ("".into(), "1 min".into(), "2 h 05 min".into()));
    }

    #[test]
    fn magnets() {
        let hash = "a".repeat(40);
        assert!(MAGNET.is_match(&format!("magnet:?xt=urn:btih:{hash}&tr=x")));
        assert!(MAGNET.is_match(&format!("magnet:?dn=x&xt=urn:btih:{hash}")));
        for bad in ["http://x", "magnet:?dn=x", "magnet:?xt=urn:btih:abc"] {
            assert!(!MAGNET.is_match(bad));
        }
    }
}
