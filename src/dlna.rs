//! Serverul DLNA: televizorul vede biblioteca pe dosare și cere filmele pe bucăți.
//! Răspunsurile le urmează pe cele ale ReadyMedia, cu care a fost testat televizorul.
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::fmt::Write as _;
use std::hash::{Hash, Hasher};
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, ensure};
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use hyper_util::rt::{TokioIo, TokioTimer};
use roxmltree::Document;
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use tower_http::services::ServeFile;

use crate::config::Config;
use crate::db::Db;
use crate::worker::{pause, stopping};
use crate::{library, media, names, ssdp};

const SERVER: &str = concat!("Linux DLNADOC/1.50 UPnP/1.0 BoxTV/", env!("CARGO_PKG_VERSION"));
const CONTENT: &str = "urn:schemas-upnp-org:service:ContentDirectory:1";
const CONNECTION: &str = "urn:schemas-upnp-org:service:ConnectionManager:1";
const FEATURES: &str = "DLNA.ORG_OP=01;DLNA.ORG_CI=0;DLNA.ORG_FLAGS=01700000000000000000000000000000";
const SOURCES: &str = "http-get:*:video/mp4:*,http-get:*:video/x-matroska:*,http-get:*:video/mpeg:*,http-get:*:video/avi:*,http-get:*:text/srt:*";
const MAX_CONNECTIONS: usize = 64;
const MAX_SUBSCRIPTIONS: usize = 32;
const SUBSCRIBED: Duration = Duration::from_secs(300);

#[derive(Debug, Clone)]
enum Kind {
    Folder { children: usize },
    Film { path: PathBuf, size: u64, modified: SystemTime },
}

/// Un dosar sau un film, așa cum îl vede televizorul.
#[derive(Debug, Clone)]
struct Entry {
    id: String,
    parent: String,
    title: String,
    kind: Kind,
}

struct Subscription {
    id: String,
    to: SocketAddr,
    path: String,
    service: &'static str,
    count: u32,
    until: Instant,
}

pub struct Dlna {
    db: Db,
    library: PathBuf,
    listen: String,
    pub name: String,
    uuid: String,
    /// Durata și rezoluția, citite o singură dată pentru fiecare fișier.
    details: Mutex<HashMap<PathBuf, (u64, SystemTime, media::Details)>>,
    /// Rezumatul catalogului și numărul care crește la fiecare schimbare.
    version: Mutex<(u64, u32)>,
    subscriptions: Mutex<Vec<Subscription>>,
    error: Mutex<String>,
    /// Cine ce film cere acum: fișierul, câte conexiuni și când s-a închis ultima.
    watching: Mutex<HashMap<IpAddr, (String, usize, Instant)>>,
}

fn escape(text: &str) -> String {
    let text: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn mime(path: &Path) -> &'static str {
    match path.extension().unwrap_or_default().to_string_lossy().to_lowercase().as_str() {
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "avi" => "video/avi",
        "ts" | "m2ts" => "video/mpeg",
        "mov" => "video/quicktime",
        "wmv" => "video/x-ms-wmv",
        _ => "video/mp4",
    }
}

/// Data locală nu contează pentru televizor; o dăm în UTC.
fn date(time: SystemTime) -> String {
    let seconds = time.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    // Zile → an, lună, zi (algoritmul lui Howard Hinnant).
    let (days, clock) = (seconds / 86400 + 719_468, seconds % 86400);
    let era = days / 146_097;
    let day = days % 146_097;
    let year = (day - day / 1460 + day / 36524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let (d, m) = (day - (153 * month + 2) / 5 + 1, if month < 10 { month + 3 } else { month - 9 });
    let y = year + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}", clock / 3600, clock / 60 % 60, clock % 60)
}

impl Dlna {
    pub fn new(cfg: &Config, db: &Db) -> Result<Self> {
        let start = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(1, |d| d.as_secs() as u32);
        Ok(Self {
            db: db.clone(), library: cfg.library.clone(), listen: cfg.dlna_listen.clone(), name: cfg.dlna_name.clone(), uuid: format!("uuid:{}", db.dlna_id()?),
            details: Mutex::default(), version: Mutex::new((0, start)), subscriptions: Mutex::default(), error: Mutex::default(), watching: Mutex::default(),
        })
    }

    /// Gol cât timp serverul merge.
    pub fn error(&self) -> String {
        self.error.lock().unwrap().clone()
    }

    pub fn port(&self) -> &str {
        self.listen.rsplit(':').next().unwrap_or_default()
    }

    /// Adresa și descrierea unui film, pentru un televizor căruia îi spunem noi ce să redea.
    pub fn cast(&self, media: i64, base: &str) -> Result<(String, String)> {
        let id = format!("m{media}");
        let all = self.entries()?;
        let entry = all.iter().find(|e| e.id == id).context("Filmul nu e în biblioteca pentru televizor")?;
        let Kind::Film { path, size, modified } = &entry.kind else { unreachable!("id-ul unui film") };
        if self.details(path, *size, *modified).is_none() {
            let details = media::probe(path)?.details();
            self.details.lock().unwrap().insert(path.clone(), (*size, *modified, details));
        }
        let ext = path.extension().unwrap_or_default().to_string_lossy();
        Ok((format!("{base}/MediaItems/{id}.{ext}"), self.didl(&[entry], base)))
    }

    /// Filmele cerute acum, după adresa televizorului. Între două bucăți pot trece câteva secunde.
    pub fn watching(&self) -> std::collections::BTreeMap<IpAddr, String> {
        let mut all = self.watching.lock().unwrap();
        all.retain(|_, (_, open, closed)| *open > 0 || closed.elapsed() < Duration::from_secs(15));
        all.iter().map(|(ip, (file, ..))| (*ip, file.clone())).collect()
    }

    fn watch(&self, ip: IpAddr, file: &str, open: bool) {
        let mut all = self.watching.lock().unwrap();
        let w = all.entry(ip).or_insert_with(|| (String::new(), 0, Instant::now()));
        if open {
            (w.0, w.1) = (file.into(), w.1 + 1);
        } else {
            (w.1, w.2) = (w.1.saturating_sub(1), Instant::now());
        }
    }

    // --- Catalogul ----------------------------------------------------------------

    /// Toată biblioteca, citită de pe disc; titlurile vin din baza de date, deci nota IMDb apare imediat.
    fn entries(&self) -> Result<Vec<Entry>> {
        let rows = self.db.list("WHERE target IS NOT NULL", [])?;
        let known: HashMap<&str, _> = rows.iter().filter_map(|m| Some((m.target.as_deref()?, m))).collect();
        let mut all = vec![];
        let children = self.folder(&self.library, "", "0", 0, &known, &mut all);
        all.insert(0, Entry { id: "0".into(), parent: "-1".into(), title: self.name.clone(), kind: Kind::Folder { children } });
        Ok(all)
    }

    fn folder(&self, dir: &Path, relative: &str, id: &str, depth: usize, known: &HashMap<&str, &crate::db::Media>, all: &mut Vec<Entry>) -> usize {
        let mut names: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| {
            // `file_type` nu urmează legăturile simbolice, deci nu ieșim din bibliotecă.
            Some((e.file_name().into_string().ok()?, e.file_type().ok()?, e))
        }).filter(|(name, ..)| !name.starts_with('.')).collect();
        names.sort_by_cached_key(|(name, ..)| (name.to_lowercase(), name.clone()));
        let mut count = 0;
        for (name, kind, entry) in names {
            let path = if relative.is_empty() { name.clone() } else { format!("{relative}/{name}") };
            let hash = Sha256::digest(path.as_bytes()).iter().take(8).fold(String::new(), |s, b| s + &format!("{b:02x}"));
            if kind.is_dir() && depth < 12 {
                let (at, own) = (all.len(), format!("d{hash}"));
                let children = self.folder(&entry.path(), &path, &own, depth + 1, known, all);
                // Dosarele goale nu ajută pe nimeni.
                if children > 0 {
                    all.insert(at, Entry { id: own, parent: id.into(), title: name, kind: Kind::Folder { children } });
                    count += 1;
                }
            } else if kind.is_file() && names::is_video(&name) {
                let Ok(meta) = entry.metadata() else { continue };
                let row = known.get(path.as_str());
                // Cu numărul din bază, filmul pornit continuă și dacă îi corectăm titlul, deci și calea.
                let own = row.map_or(format!("f{hash}"), |m| format!("m{}", m.id));
                let title = row.map_or_else(|| Path::new(&name).file_stem().unwrap_or_default().to_string_lossy().into(), |m| names::tv_title(m));
                let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                all.push(Entry { id: own, parent: id.into(), title, kind: Kind::Film { path: entry.path(), size: meta.len(), modified } });
                count += 1;
            }
        }
        count
    }

    fn details(&self, path: &Path, size: u64, modified: SystemTime) -> Option<media::Details> {
        self.details.lock().unwrap().get(path).filter(|d| (d.0, d.1) == (size, modified)).map(|d| d.2.clone())
    }

    /// Citește detaliile fișierelor noi și anunță televizorul dacă s-a schimbat ceva.
    pub fn refresh(&self) -> Result<()> {
        for e in self.entries()? {
            let Kind::Film { path, size, modified } = e.kind else { continue };
            if stopping() {
                return Ok(());
            }
            if self.details(&path, size, modified).is_none() {
                // Un fișier necitibil rămâne în listă, dar fără detalii.
                let details = media::probe(&path).map(|i| i.details()).unwrap_or_default();
                self.details.lock().unwrap().insert(path, (size, modified, details));
            }
        }
        self.details.lock().unwrap().retain(|path, _| path.exists());
        self.version();
        Ok(())
    }

    fn version(&self) -> u32 {
        let mut hash = DefaultHasher::new();
        for e in self.entries().unwrap_or_default() {
            (&e.id, &e.parent, &e.title).hash(&mut hash);
            if let Kind::Film { size, modified, .. } = e.kind {
                (size, modified).hash(&mut hash);
            }
        }
        let (id, changed) = {
            let mut version = self.version.lock().unwrap();
            let changed = version.0 != hash.finish();
            if changed {
                *version = (hash.finish(), version.1.wrapping_add(1));
            }
            (version.1, changed)
        };
        if changed {
            self.notify_all(id);
        }
        id
    }

    fn didl(&self, entries: &[&Entry], base: &str) -> String {
        let mut x = String::from(
            r#"<DIDL-Lite xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:upnp="urn:schemas-upnp-org:metadata-1-0/upnp/" xmlns="urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/" xmlns:dlna="urn:schemas-dlna-org:metadata-1-0/">"#,
        );
        for e in entries {
            let (id, parent, title) = (&e.id, &e.parent, escape(&e.title));
            // Scrierea într-un String nu poate eșua.
            let _ = match &e.kind {
                Kind::Folder { children } => write!(
                    x,
                    r#"<container id="{id}" parentID="{parent}" restricted="1" searchable="1" childCount="{children}"><dc:title>{title}</dc:title><upnp:class>object.container.storageFolder</upnp:class><upnp:storageUsed>-1</upnp:storageUsed></container>"#
                ),
                Kind::Film { path, size, modified } => {
                    let d = self.details(path, *size, *modified).unwrap_or_default();
                    let ms = (d.seconds * 1000.0) as u64;
                    let mut extra = String::new();
                    if ms > 0 {
                        let s = ms / 1000;
                        let _ = write!(extra, r#" duration="{}:{:02}:{:02}.{:03}" bitrate="{}""#, s / 3600, s / 60 % 60, s % 60, ms % 1000, (*size as f64 / d.seconds) as u64);
                    }
                    if d.rate > 0 {
                        let _ = write!(extra, r#" sampleFrequency="{}" nrAudioChannels="{}""#, d.rate, d.channels);
                    }
                    if d.width > 0 {
                        let _ = write!(extra, r#" resolution="{}x{}""#, d.width, d.height);
                    }
                    let (kind, date) = (mime(path), date(*modified));
                    let ext = path.extension().unwrap_or_default().to_string_lossy();
                    let _ = write!(
                        x,
                        r#"<item id="{id}" parentID="{parent}" restricted="1"><dc:title>{title}</dc:title><upnp:class>object.item.videoItem</upnp:class><dc:date>{date}</dc:date><res size="{size}"{extra} protocolInfo="http-get:*:{kind}:*">{base}/MediaItems/{id}.{ext}</res>"#
                    );
                    if library::srt(path).is_file() {
                        let _ = write!(x, r#"<res protocolInfo="http-get:*:text/srt:*">{base}/Captions/{id}.srt</res>"#);
                    }
                    write!(x, "</item>")
                }
            };
        }
        x + "</DIDL-Lite>"
    }

    /// Ce vede televizorul sub `id`; folosit de Browse și de Search.
    fn listing(&self, args: &HashMap<String, String>, search: bool, base: &str) -> Result<String, Fault> {
        let get = |name: &str| args.get(name).map_or("", String::as_str);
        let number = |name: &str| if get(name).is_empty() { Ok(0) } else { get(name).trim().parse::<usize>().map_err(|_| Fault(402, "Invalid Args")) };
        let id = match get(if search { "ContainerID" } else { "ObjectID" }) {
            // Rădăcina „pe dosare” din ReadyMedia, pe care unele televizoare o țin minte.
            "" | "64" => "0",
            id => id,
        };
        let (start, count) = (number("StartingIndex")?, number("RequestedCount")?);
        let all = self.entries().map_err(|_| Fault(501, "Action Failed"))?;
        let own = all.iter().find(|e| e.id == id).ok_or(Fault(701, "No such object"))?;
        let found: Vec<&Entry> = if search {
            let criteria = get("SearchCriteria");
            let videos = criteria.trim().is_empty() || criteria.trim() == "*" || criteria.contains("videoItem") || criteria.contains("\"object.item\"");
            let parents: HashMap<&str, &str> = all.iter().map(|e| (e.id.as_str(), e.parent.as_str())).collect();
            let inside = |e: &Entry| std::iter::successors(Some(e.parent.as_str()), |p| parents.get(p).copied()).any(|p| p == id);
            all.iter().filter(|e| videos && matches!(e.kind, Kind::Film { .. }) && inside(e)).collect()
        } else {
            match get("BrowseFlag") {
                "BrowseMetadata" => vec![own],
                "BrowseDirectChildren" => all.iter().filter(|e| e.parent == id).collect(),
                _ => return Err(Fault(402, "Invalid Args")),
            }
        };
        let page: Vec<&Entry> = found.iter().copied().skip(start).take(if count == 0 { usize::MAX } else { count }).collect();
        Ok(format!(
            "<Result>{}</Result><NumberReturned>{}</NumberReturned><TotalMatches>{}</TotalMatches><UpdateID>{}</UpdateID>",
            escape(&self.didl(&page, base)), page.len(), found.len(), self.version()
        ))
    }

    fn action(&self, service: &str, name: &str, args: &HashMap<String, String>, base: &str) -> Result<String, Fault> {
        Ok(match (service, name) {
            (CONTENT, "Browse") => self.listing(args, false, base)?,
            (CONTENT, "Search") => self.listing(args, true, base)?,
            (CONTENT, "GetSystemUpdateID") => format!("<Id>{}</Id>", self.version()),
            (CONTENT, "GetSearchCapabilities") => "<SearchCaps>upnp:class</SearchCaps>".into(),
            (CONTENT, "GetSortCapabilities") => "<SortCaps></SortCaps>".into(),
            (CONNECTION, "GetProtocolInfo") => format!("<Source>{SOURCES}</Source><Sink></Sink>"),
            (CONNECTION, "GetCurrentConnectionIDs") => "<ConnectionIDs>0</ConnectionIDs>".into(),
            (CONNECTION, "GetCurrentConnectionInfo") => "<RcsID>-1</RcsID><AVTransportID>-1</AVTransportID><ProtocolInfo></ProtocolInfo>\
                <PeerConnectionManager></PeerConnectionManager><PeerConnectionID>-1</PeerConnectionID><Direction>Output</Direction><Status>Unknown</Status>".into(),
            _ => return Err(Fault(401, "Invalid Action")),
        })
    }

    // --- HTTP ---------------------------------------------------------------------

    fn control(&self, service: &'static str, headers: &HeaderMap, body: &str, base: &str) -> Response {
        let answer = soap(headers, body).ok_or(Fault(401, "Invalid Action")).and_then(|(name, args)| {
            let result = self.action(service, &name, &args, base)?;
            Ok(format!(r#"<u:{name}Response xmlns:u="{service}">{result}</u:{name}Response>"#))
        });
        let (status, inner) = match answer {
            Ok(inner) => (StatusCode::OK, inner),
            Err(Fault(code, text)) => (StatusCode::INTERNAL_SERVER_ERROR, format!(
                r#"<s:Fault><faultcode>s:Client</faultcode><faultstring>UPnPError</faultstring><detail><UPnPError xmlns="urn:schemas-upnp-org:control-1-0"><errorCode>{code}</errorCode><errorDescription>{text}</errorDescription></UPnPError></detail></s:Fault>"#
            )),
        };
        xml(status, format!(
            r#"<?xml version="1.0" encoding="utf-8"?><s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/"><s:Body>{inner}</s:Body></s:Envelope>"#
        ))
    }

    fn description(&self) -> String {
        let service = |kind: &str, name: &str, path: &str| format!(
            "<service><serviceType>{kind}</serviceType><serviceId>urn:upnp-org:serviceId:{name}</serviceId><controlURL>/ctl/{path}</controlURL><eventSubURL>/evt/{path}</eventSubURL><SCPDURL>/{path}.xml</SCPDURL></service>"
        );
        format!(
            r#"<?xml version="1.0"?><root xmlns="urn:schemas-upnp-org:device-1-0"><specVersion><major>1</major><minor>0</minor></specVersion><device><deviceType>urn:schemas-upnp-org:device:MediaServer:1</deviceType><friendlyName>{}</friendlyName><manufacturer>BoxTV</manufacturer><manufacturerURL>https://github.com/andreivinca/boxtv</manufacturerURL><modelDescription>BoxTV</modelDescription><modelName>BoxTV</modelName><modelNumber>{}</modelNumber><serialNumber>1</serialNumber><UDN>{}</UDN><dlna:X_DLNADOC xmlns:dlna="urn:schemas-dlna-org:device-1-0">DMS-1.50</dlna:X_DLNADOC><serviceList>{}{}</serviceList></device></root>"#,
            escape(&self.name), env!("CARGO_PKG_VERSION"), self.uuid, service(CONTENT, "ContentDirectory", "ContentDir"), service(CONNECTION, "ConnectionManager", "ConnectionMgr")
        )
    }

    fn path_of(&self, file: &str) -> Option<PathBuf> {
        let id = file.split('.').next()?;
        self.entries().ok()?.into_iter().find(|e| e.id == id).and_then(|e| match e.kind {
            Kind::Film { path, .. } => Some(path),
            Kind::Folder { .. } => None,
        })
    }

    async fn answer(self: Arc<Self>, request: Request, local: SocketAddr, peer: SocketAddr) -> Response {
        let base = format!("http://{local}");
        let (method, path) = (request.method().clone(), request.uri().path().to_string());
        let reading = matches!(method, Method::GET | Method::HEAD);
        // Un site străin nu poate citi biblioteca prin browserul cuiva: numele lui nu e o adresă IP.
        let host = request.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or_default();
        let named = host.rsplit_once(':').map_or(host, |h| h.0);
        if !named.is_empty() && named != "localhost" && named.trim_matches(['[', ']']).parse::<IpAddr>().is_err() {
            return StatusCode::BAD_REQUEST.into_response();
        }
        match path.as_str() {
            "/rootDesc.xml" if reading => xml(StatusCode::OK, self.description()),
            "/ContentDir.xml" if reading => xml(StatusCode::OK, scpd(CONTENT)),
            "/ConnectionMgr.xml" if reading => xml(StatusCode::OK, scpd(CONNECTION)),
            "/ctl/ContentDir" | "/ctl/ConnectionMgr" if method == Method::POST => {
                let service = if path == "/ctl/ContentDir" { CONTENT } else { CONNECTION };
                let (parts, body) = request.into_parts();
                let Ok(body) = to_bytes(body, 64 << 10).await else { return StatusCode::PAYLOAD_TOO_LARGE.into_response() };
                let work = move || self.control(service, &parts.headers, &String::from_utf8_lossy(&body), &base);
                tokio::task::spawn_blocking(work).await.unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
            }
            "/evt/ContentDir" | "/evt/ConnectionMgr" => {
                let service = if path == "/evt/ContentDir" { CONTENT } else { CONNECTION };
                self.subscription(service, method.as_str(), request.headers(), peer)
            }
            _ if reading => match path.strip_prefix("/MediaItems/").map(|f| (f, false)).or(path.strip_prefix("/Captions/").map(|f| (f, true))) {
                Some((file, caption)) => {
                    let (me, file) = (self.clone(), file.to_string());
                    let video = tokio::task::spawn_blocking(move || me.path_of(&file)).await.ok().flatten();
                    match video {
                        Some(video) => send(video, caption, request, &base).await,
                        None => StatusCode::NOT_FOUND.into_response(),
                    }
                }
                None => StatusCode::NOT_FOUND.into_response(),
            },
            _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
        }
    }

    /// Pornește serverul și îl repornește dacă se oprește; se întoarce la oprirea BoxTV.
    pub fn run(self: &Arc<Self>) {
        while !stopping() {
            let result = self.serve();
            if let Err(e) = result {
                let text = format!("{e:#}");
                eprintln!("DLNA: {text}");
                *self.error.lock().unwrap() = text;
                pause(5);
            }
        }
    }

    fn serve(self: &Arc<Self>) -> Result<()> {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
        let listener = runtime
            .block_on(tokio::net::TcpListener::bind(&self.listen))
            .with_context(|| format!("Portul {} pentru televizor e ocupat", self.listen))?;
        let address = listener.local_addr()?;
        self.error.lock().unwrap().clear();
        let me = self.clone();
        runtime.spawn(async move {
            let places = Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS));
            loop {
                let Ok(place) = places.clone().acquire_owned().await else { return };
                let Ok((stream, peer)) = listener.accept().await else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                let (me, Ok(local)) = (me.clone(), stream.local_addr()) else { continue };
                if !ssdp::is_local(peer.ip()) {
                    continue;
                }
                tokio::spawn(async move {
                    // Conexiunea duce un singur răspuns, deci ține cât se citește filmul.
                    let (owner, watched) = (me.clone(), Arc::new(Mutex::new(false)));
                    let mark = watched.clone();
                    let service = hyper::service::service_fn(move |request: hyper::Request<hyper::body::Incoming>| {
                        let (me, mark) = (me.clone(), mark.clone());
                        async move {
                            let film = request.uri().path().strip_prefix("/MediaItems/").filter(|_| request.method() == Method::GET && !peer.ip().is_loopback()).map(String::from);
                            let mut response = me.clone().answer(request.map(Body::new), local, peer).await;
                            if let Some(film) = film.filter(|_| response.status().is_success()) && !std::mem::replace(&mut *mark.lock().unwrap(), true) {
                                me.watch(peer.ip(), &film, true);
                            }
                            let headers = response.headers_mut();
                            headers.insert("server", HeaderValue::from_static(SERVER));
                            headers.insert("ext", HeaderValue::from_static(""));
                            headers.insert(header::CONNECTION, HeaderValue::from_static("close"));
                            Ok::<_, std::convert::Infallible>(response)
                        }
                    });
                    // Unele televizoare caută antetele exact cu majuscule.
                    let _ = hyper::server::conn::http1::Builder::new()
                        .timer(TokioTimer::new())
                        .header_read_timeout(Duration::from_secs(20))
                        .title_case_headers(true)
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                    if *watched.lock().unwrap() {
                        owner.watch(peer.ip(), "", false);
                    }
                    drop(place);
                });
            }
        });
        // Descoperirea ține serverul pornit; dacă ea cade, repornim tot.
        let result = if address.ip().is_loopback() {
            // Ascultă doar acest calculator, deci nu are rost să-l anunțăm televizorului.
            while !stopping() {
                pause(5);
            }
            Ok(())
        } else {
            ssdp::run(&self.uuid, SERVER, address.port())
        };
        runtime.shutdown_background();
        result
    }

    /// Verifică exact ce face televizorul: găsește titlul și cere începutul fișierului.
    pub fn serves(&self, id: i64) -> Result<()> {
        ensure!(self.error().is_empty(), "{}", self.error());
        let port = self.port();
        let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(10))).proxy(None).build().into();
        let mut reply = agent.get(format!("http://127.0.0.1:{port}/MediaItems/m{id}.mp4")).header("Range", "bytes=0-1023").call()?;
        let begin = reply.body_mut().with_config().limit(4096).read_to_vec()?;
        ensure!(reply.status() == 206 && !begin.is_empty() && begin.len() <= 1024, "Filmul nu poate fi trimis pe bucăți");
        Ok(())
    }

    // --- Anunțuri către televizor ---------------------------------------------------

    fn subscription(self: &Arc<Self>, service: &'static str, method: &str, headers: &HeaderMap, peer: SocketAddr) -> Response {
        let get = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or_default().trim();
        let mut all = self.subscriptions.lock().unwrap();
        all.retain(|s| s.until > Instant::now());
        let known = all.iter().position(|s| s.id == get("sid") && s.to.ip() == peer.ip());
        let id = match (method, known) {
            ("UNSUBSCRIBE", Some(i)) => {
                all.remove(i);
                return StatusCode::OK.into_response();
            }
            ("SUBSCRIBE", Some(i)) => {
                all[i].until = Instant::now() + SUBSCRIBED;
                all[i].id.clone()
            }
            ("SUBSCRIBE", None) if get("sid").is_empty() && get("nt") == "upnp:event" => {
                // Trimitem doar celui care a cerut, altfel am putea fi puși să contactăm pe oricine.
                let Some((to, path)) = callback(get("callback"), peer) else { return StatusCode::PRECONDITION_FAILED.into_response() };
                if all.len() >= MAX_SUBSCRIPTIONS {
                    return StatusCode::SERVICE_UNAVAILABLE.into_response();
                }
                let Ok(id) = self.db.random_id() else { return StatusCode::INTERNAL_SERVER_ERROR.into_response() };
                let id = format!("uuid:{id}");
                all.push(Subscription { id: id.clone(), to, path, service, count: 0, until: Instant::now() + SUBSCRIBED });
                let (me, first) = (self.clone(), id.clone());
                std::thread::spawn(move || {
                    // Primul anunț trebuie să ajungă după răspuns.
                    std::thread::sleep(Duration::from_millis(300));
                    let version = me.version.lock().unwrap().1;
                    me.notify(version, |s| s.id == first);
                });
                id
            }
            ("SUBSCRIBE" | "UNSUBSCRIBE", _) => return StatusCode::PRECONDITION_FAILED.into_response(),
            _ => return StatusCode::METHOD_NOT_ALLOWED.into_response(),
        };
        ([("sid", id), ("timeout", format!("Second-{}", SUBSCRIBED.as_secs()))], ()).into_response()
    }

    fn notify_all(&self, version: u32) {
        self.notify(version, |s| s.service == CONTENT);
    }

    fn notify(&self, version: u32, which: impl Fn(&Subscription) -> bool) {
        let mut messages = vec![];
        for s in self.subscriptions.lock().unwrap().iter_mut().filter(|s| which(s) && s.until > Instant::now()) {
            let values = if s.service == CONTENT {
                format!("<e:property><SystemUpdateID>{version}</SystemUpdateID></e:property><e:property><TransferIDs></TransferIDs></e:property>")
            } else {
                format!("<e:property><SourceProtocolInfo>{SOURCES}</SourceProtocolInfo></e:property><e:property><SinkProtocolInfo></SinkProtocolInfo></e:property><e:property><CurrentConnectionIDs>0</CurrentConnectionIDs></e:property>")
            };
            let body = format!(r#"<?xml version="1.0"?><e:propertyset xmlns:e="urn:schemas-upnp-org:event-1-0">{values}</e:propertyset>"#);
            messages.push((s.to, format!(
                "NOTIFY {} HTTP/1.1\r\nHost: {}\r\nContent-Type: text/xml; charset=\"utf-8\"\r\nContent-Length: {}\r\nNT: upnp:event\r\nNTS: upnp:propchange\r\nSID: {}\r\nSEQ: {}\r\nConnection: close\r\n\r\n{body}",
                s.path, s.to, body.len(), s.id, s.count
            )));
            s.count = s.count.wrapping_add(1).max(1);
        }
        if messages.is_empty() {
            return;
        }
        std::thread::spawn(move || {
            for (to, text) in messages {
                let wait = Duration::from_secs(3);
                let Ok(mut stream) = TcpStream::connect_timeout(&to, wait) else { continue };
                let _ = (stream.set_read_timeout(Some(wait)), stream.set_write_timeout(Some(wait)));
                let _ = stream.write_all(text.as_bytes());
                let _ = stream.read(&mut [0; 256]);
            }
        });
    }
}

/// Codul și textul unei erori UPnP.
#[derive(Debug)]
struct Fault(u16, &'static str);

fn xml(status: StatusCode, text: String) -> Response {
    (status, [(header::CONTENT_TYPE, "text/xml; charset=\"utf-8\"")], text).into_response()
}

/// Numele acțiunii și argumentele ei.
fn soap(headers: &HeaderMap, body: &str) -> Option<(String, HashMap<String, String>)> {
    let document = Document::parse(body.trim_start_matches('\u{feff}').trim()).ok()?;
    let call = document.descendants().find(|n| n.tag_name().name() == "Body")?.children().find(|n| n.is_element())?;
    let args = call.children().filter(|n| n.is_element()).map(|n| (n.tag_name().name().into(), n.text().unwrap_or_default().into())).collect();
    let named = headers.get("soapaction").and_then(|v| v.to_str().ok()).and_then(|v| v.trim_matches(['"', ' ']).rsplit_once('#'));
    let name = call.tag_name().name();
    // Antetul și corpul trebuie să ceară același lucru.
    named.is_none_or(|(_, n)| n == name).then(|| (name.into(), args))
}

/// Adresa pentru anunțuri, doar dacă e chiar a celui care întreabă.
fn callback(text: &str, peer: SocketAddr) -> Option<(SocketAddr, String)> {
    let url = text.strip_prefix('<')?.split('>').next()?.strip_prefix("http://")?;
    let (host, path) = url.split_once('/').unwrap_or((url, ""));
    let to: SocketAddr = host.parse().or_else(|_| format!("{host}:80").parse()).ok()?;
    let clean = path.chars().all(|c| c.is_ascii_graphic());
    (to.ip() == peer.ip() && clean).then(|| (to, format!("/{path}")))
}

async fn send(video: PathBuf, caption: bool, request: Request, base: &str) -> Response {
    let (captions, id) = (library::srt(&video), request.uri().path().rsplit('/').next().unwrap_or_default());
    let caption_url = (!caption && request.headers().contains_key("getcaptioninfo.sec") && captions.is_file())
        .then(|| format!("{base}/Captions/{}.srt", id.split('.').next().unwrap_or_default()));
    let (path, kind) = if caption { (captions, "smi/caption") } else { let kind = mime(&video); (video, kind) };
    let Ok(response) = ServeFile::new(path).with_buf_chunk_size(256 << 10).oneshot(request).await;
    let mut response = response.map(Body::new);
    if !response.status().is_success() {
        return response;
    }
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
    headers.insert("transfermode.dlna.org", HeaderValue::from_static(if caption { "Interactive" } else { "Streaming" }));
    headers.insert("realtimeinfo.dlna.org", HeaderValue::from_static("DLNA.ORG_TLAG=*"));
    if !caption {
        headers.insert("contentfeatures.dlna.org", HeaderValue::from_static(FEATURES));
    }
    if let Some(url) = caption_url.and_then(|u| HeaderValue::from_str(&u).ok()) {
        headers.insert("captioninfo.sec", url);
    }
    response
}

/// Descrierea unui serviciu: acțiunile (`>` intrare, `<` ieșire, apoi variabila) și variabilele (`!` anunțate).
fn scpd(service: &str) -> String {
    const LIST: &str = ">Filter:Filter >StartingIndex:Index >RequestedCount:Count >SortCriteria:SortCriteria <Result:Result <NumberReturned:Count <TotalMatches:Count <UpdateID:UpdateID";
    let (actions, variables): (Vec<(&str, String)>, &[(&str, &str)]) = if service == CONTENT {
        (vec![
            ("GetSearchCapabilities", "<SearchCaps=SearchCapabilities".into()), ("GetSortCapabilities", "<SortCaps=SortCapabilities".into()),
            ("GetSystemUpdateID", "<Id=SystemUpdateID".into()), ("Browse", format!(">ObjectID:ObjectID >BrowseFlag:BrowseFlag {LIST}")),
            ("Search", format!(">ContainerID:ObjectID >SearchCriteria:SearchCriteria {LIST}")),
        ], &[
            ("!TransferIDs", "string"), ("!SystemUpdateID", "ui4"), ("SearchCapabilities", "string"), ("SortCapabilities", "string"),
            (":ObjectID", "string"), (":Result", "string"), (":SearchCriteria", "string"), (":BrowseFlag", "string BrowseMetadata BrowseDirectChildren"),
            (":Filter", "string"), (":SortCriteria", "string"), (":Index", "ui4"), (":Count", "ui4"), (":UpdateID", "ui4"),
        ])
    } else {
        (vec![
            ("GetProtocolInfo", "<Source=SourceProtocolInfo <Sink=SinkProtocolInfo".into()), ("GetCurrentConnectionIDs", "<ConnectionIDs=CurrentConnectionIDs".into()),
            ("GetCurrentConnectionInfo", ">ConnectionID:ConnectionID <RcsID:RcsID <AVTransportID:AVTransportID <ProtocolInfo:ProtocolInfo <PeerConnectionManager:ConnectionManager <PeerConnectionID:ConnectionID <Direction:Direction <Status:ConnectionStatus".into()),
        ], &[
            ("!SourceProtocolInfo", "string"), ("!SinkProtocolInfo", "string"), ("!CurrentConnectionIDs", "string"),
            (":ConnectionStatus", "string OK ContentFormatMismatch InsufficientBandwidth UnreliableChannel Unknown"), (":ConnectionManager", "string"),
            (":Direction", "string Input Output"), (":ProtocolInfo", "string"), (":ConnectionID", "i4"), (":AVTransportID", "i4"), (":RcsID", "i4"),
        ])
    };
    let mut x = String::from(r#"<?xml version="1.0"?><scpd xmlns="urn:schemas-upnp-org:service-1-0"><specVersion><major>1</major><minor>0</minor></specVersion><actionList>"#);
    for (name, args) in actions {
        let _ = write!(x, "<action><name>{name}</name><argumentList>");
        for a in args.split(' ') {
            let (way, a) = if let Some(a) = a.strip_prefix('>') { ("in", a) } else { ("out", &a[1..]) };
            let (name, variable) = a.split_once('=').map(|(n, v)| (n, v.to_string())).or(a.split_once(':').map(|(n, v)| (n, format!("A_ARG_TYPE_{v}")))).unwrap_or_default();
            let _ = write!(x, "<argument><name>{name}</name><direction>{way}</direction><relatedStateVariable>{variable}</relatedStateVariable></argument>");
        }
        x += "</argumentList></action>";
    }
    x += "</actionList><serviceStateTable>";
    for (name, kind) in variables {
        let events = if name.starts_with('!') { "yes" } else { "no" };
        let name = name.trim_start_matches('!').replace(':', "A_ARG_TYPE_");
        let mut parts = kind.split(' ');
        let _ = write!(x, r#"<stateVariable sendEvents="{events}"><name>{name}</name><dataType>{}</dataType>"#, parts.next().unwrap_or_default());
        let allowed: String = parts.map(|v| format!("<allowedValue>{v}</allowedValue>")).collect();
        if !allowed.is_empty() {
            let _ = write!(x, "<allowedValueList>{allowed}</allowedValueList>");
        }
        x += "</stateVariable>";
    }
    x + "</serviceStateTable></scpd>"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Media;

    fn server() -> (tempfile::TempDir, Arc<Dlna>) {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::at(&dir.path().canonicalize().unwrap());
        let db = Db::open(&cfg.db).unwrap();
        let season = cfg.library.join("Seriale/Show <&> Co/Sezonul 01");
        std::fs::create_dir_all(&season).unwrap();
        std::fs::create_dir_all(cfg.library.join("Gol")).unwrap();
        std::fs::create_dir_all(cfg.library.join("Filme")).unwrap();
        for (name, text) in [("E01.mp4", "0123456789"), ("E01.srt", "sub"), ("E02.mp4", "x"), ("note.txt", "x"), (".ascuns.mp4", "x")] {
            std::fs::write(season.join(name), text).unwrap();
        }
        std::fs::write(cfg.library.join("Filme/Pus de mână.mkv"), "y").unwrap();
        std::os::unix::fs::symlink(dir.path(), cfg.library.join("Afară")).unwrap();
        db.insert(&Media {
            hash: "h".into(), kind: "serial".into(), title: "Show <&> Co".into(), season: 1, episode: 1, state: "ready".into(),
            target: Some("Seriale/Show <&> Co/Sezonul 01/E01.mp4".into()), ..Default::default()
        }).unwrap();
        (dir, Arc::new(Dlna::new(&cfg, &db).unwrap()))
    }

    fn args(list: &[(&str, &str)]) -> HashMap<String, String> {
        list.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    /// (id, titlu) pentru ce vede televizorul într-un dosar.
    fn browse(d: &Dlna, id: &str) -> Vec<(String, String)> {
        let reply = d.listing(&args(&[("ObjectID", id), ("BrowseFlag", "BrowseDirectChildren")]), false, "http://1.2.3.4:5").unwrap();
        let reply = format!("<r>{reply}</r>");
        let text = Document::parse(&reply).unwrap().descendants().find(|n| n.has_tag_name("Result")).unwrap().text().unwrap().to_string();
        let didl = Document::parse(&text).unwrap();
        didl.root_element().children().map(|n| {
            (n.attribute("id").unwrap().into(), n.children().find(|c| c.tag_name().name() == "title").unwrap().text().unwrap().into())
        }).collect()
    }

    #[test]
    fn folders_as_on_tv() {
        let (_dir, d) = server();
        let titles = |v: &[(String, String)]| v.iter().map(|x| x.1.clone()).collect::<Vec<_>>();
        let root = browse(&d, "0");
        assert_eq!(titles(&root), ["Filme", "Seriale"]);
        assert_eq!(titles(&browse(&d, "64")), ["Filme", "Seriale"]);
        let shows = browse(&d, &root[1].0);
        assert_eq!(titles(&shows), ["Show <&> Co"]);
        let season = browse(&d, &browse(&d, &shows[0].0)[0].0);
        assert_eq!(titles(&season), ["Show <&> Co S01E01", "E02"]);
        assert!(season[0].0.starts_with('m') && season[1].0.starts_with('f'));
        let reply = |list: &[(&str, &str)], search| d.listing(&args(list), search, "http://1.2.3.4:5");
        assert!(reply(&[("ContainerID", "0"), ("SearchCriteria", "upnp:class derivedfrom \"object.item.videoItem\"")], true).unwrap().contains("<TotalMatches>3<"));
        assert!(reply(&[("ContainerID", "0"), ("SearchCriteria", "upnp:class derivedfrom \"object.item.audioItem\"")], true).unwrap().contains("<TotalMatches>0<"));
        let page = reply(&[("ObjectID", "0"), ("BrowseFlag", "BrowseDirectChildren"), ("StartingIndex", "1"), ("RequestedCount", "1")], false).unwrap();
        assert!(page.contains("<NumberReturned>1<") && page.contains("<TotalMatches>2<") && page.contains("Seriale") && !page.contains("Filme"));
        assert_eq!(reply(&[("ObjectID", "nimic"), ("BrowseFlag", "BrowseMetadata")], false).unwrap_err().0, 701);
        assert_eq!(reply(&[("ObjectID", "0"), ("BrowseFlag", "x")], false).unwrap_err().0, 402);
    }

    #[test]
    fn version_grows_only_when_something_changes() {
        let (_dir, d) = server();
        let first = d.version();
        assert_eq!(d.version(), first);
        std::fs::remove_file(d.library.join("Filme/Pus de mână.mkv")).unwrap();
        assert_eq!(d.version(), first + 1);
    }

    #[test]
    fn films_in_pieces() {
        let (_dir, d) = server();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let local: SocketAddr = "192.168.1.2:8792".parse().unwrap();
        let ask = |path: &str, headers: &[(&str, &str)]| {
            let mut r = Request::builder().uri(path);
            for (k, v) in headers {
                r = r.header(*k, *v);
            }
            runtime.block_on(async {
                let reply = d.clone().answer(r.body(Body::empty()).unwrap(), local, local).await;
                let (parts, body) = reply.into_parts();
                (parts.status.as_u16(), parts.headers, String::from_utf8(to_bytes(body, 9999).await.unwrap().to_vec()).unwrap())
            })
        };
        let (status, headers, body) = ask("/MediaItems/m1.mp4", &[("range", "bytes=2-4"), ("getcaptioninfo.sec", "1"), ("host", "192.168.1.2:8792")]);
        assert_eq!((status, body.as_str()), (206, "234"));
        assert_eq!(headers["content-range"], "bytes 2-4/10");
        assert_eq!((&headers["content-type"], &headers["contentfeatures.dlna.org"]), (&HeaderValue::from_static("video/mp4"), &HeaderValue::from_static(FEATURES)));
        assert_eq!(headers["captioninfo.sec"], "http://192.168.1.2:8792/Captions/m1.srt");
        assert_eq!(ask("/MediaItems/m1.mp4", &[]).2, "0123456789");
        assert_eq!(ask("/MediaItems/m1.mp4", &[("range", "bytes=50-")]).0, 416);
        assert_eq!(ask("/Captions/m1.srt", &[]).2, "sub");
        assert_eq!(ask("/MediaItems/../../boxtv.db", &[]).0, 404);
        assert_eq!(ask("/rootDesc.xml", &[("host", "rau.example")]).0, 400);
        for path in ["/rootDesc.xml", "/ContentDir.xml", "/ConnectionMgr.xml"] {
            Document::parse(&ask(path, &[]).2).unwrap();
        }
    }

    #[test]
    fn announces_only_who_asked() {
        let peer = "192.168.1.149:4000".parse().unwrap();
        assert_eq!(callback("<http://192.168.1.149:49152/evt?x=1>", peer), Some(("192.168.1.149:49152".parse().unwrap(), "/evt?x=1".into())));
        for bad in ["<http://192.168.1.1:80/>", "<http://rau.example/>", "http://192.168.1.149/", "<http://192.168.1.149/a b>", ""] {
            assert!(callback(bad, peer).is_none(), "{bad}");
        }
    }

    #[test]
    fn dates() {
        let at = |s| date(SystemTime::UNIX_EPOCH + Duration::from_secs(s));
        assert_eq!((at(0), at(951_782_399), at(1_798_761_600)), ("1970-01-01T00:00:00".into(), "2000-02-28T23:59:59".into(), "2027-01-01T00:00:00".into()));
    }
}
