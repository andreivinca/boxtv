//! Televizoarele din rețea care primesc comenzi: redare, pauză, stop (rolul „controller” din DLNA).
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use roxmltree::Document;
use serde::{Deserialize, Serialize};

use crate::db::Db;
use crate::{dlna::Dlna, names, ssdp};

const RENDERER: &str = "urn:schemas-upnp-org:device:MediaRenderer:1";
/// Cât timp o pagină deschisă nu repetă căutarea.
const SEARCH_EVERY: Duration = Duration::from_secs(60);

/// Ce ținem minte despre un televizor, ca să-l arătăm și când e stins.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Player {
    id: String,
    name: String,
    ip: Ipv4Addr,
    /// Serviciul AVTransport: tipul și adresa pentru comenzi.
    service: String,
    control: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct State {
    id: String,
    name: String,
    online: bool,
    /// play, pause, busy, menu (pornit din meniul televizorului) sau gol.
    state: &'static str,
    title: String,
    position: u64,
    duration: u64,
}

pub struct Players {
    db: Db,
    dlna: Arc<Dlna>,
    /// Adrese date de utilizator; cu ele nu mai căutăm în rețea.
    fixed: Vec<String>,
    searched: Mutex<Option<Instant>>,
    /// Ultimele stări, ca mai multe pagini deschise să nu întrebe televizorul de mai multe ori.
    states: Mutex<Option<(Instant, Vec<State>)>>,
    agent: ureq::Agent,
}

fn text(node: roxmltree::Node, name: &str) -> String {
    node.descendants().find(|n| n.tag_name().name() == name).and_then(|n| n.text()).unwrap_or_default().trim().into()
}

/// „1:02:03” sau „0:02:03.500” în secunde; „NOT_IMPLEMENTED” devine 0.
fn seconds(time: &str) -> u64 {
    let parts: Option<Vec<u64>> = time.split('.').next().unwrap_or_default().split(':').map(|p| p.parse().ok()).collect();
    parts.filter(|p| p.len() == 3).map_or(0, |p| p[0] * 3600 + p[1] * 60 + p[2])
}

/// Adresa completă a comenzilor, doar dacă e pe același aparat.
fn absolute(location: &str, base: &str, path: &str) -> Option<String> {
    let host = |url: &str| url.strip_prefix("http://")?.split('/').next()?.split(':').next().map(String::from);
    let root = |url: &str| url.strip_prefix("http://").map(|r| format!("http://{}", r.split('/').next().unwrap_or_default()));
    let url = if path.starts_with("http://") { path.into() } else {
        let base = if base.is_empty() { location } else { base };
        format!("{}/{}", root(base)?, path.trim_start_matches('/'))
    };
    (host(&url)? == host(location)?).then_some(url)
}

fn describe(xml: &str, location: &str, ip: Ipv4Addr) -> Option<Player> {
    let doc = Document::parse(xml).ok()?;
    let device = doc.descendants().find(|n| n.tag_name().name() == "device" && text(*n, "deviceType").starts_with("urn:schemas-upnp-org:device:MediaRenderer:"))?;
    let service = device.descendants().find(|n| n.tag_name().name() == "service" && text(*n, "serviceType").starts_with("urn:schemas-upnp-org:service:AVTransport:"))?;
    // Unele își pun adresa în nume: „PH Living(192.168.1.149)”.
    let name = text(device, "friendlyName").replace(&format!("({ip})"), "").trim().chars().take(60).collect::<String>();
    Some(Player {
        id: text(device, "UDN").trim_start_matches("uuid:").chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(64).collect(),
        name: if name.is_empty() { format!("Televizor {ip}") } else { name },
        ip,
        service: text(service, "serviceType"),
        control: absolute(location, &text(doc.root(), "URLBase"), &text(service, "controlURL"))?,
    }).filter(|p| !p.id.is_empty())
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Codul UPnP al unui refuz; 701 înseamnă „nu acum”.
#[derive(Debug)]
struct Refused(String);
impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Televizorul a refuzat comanda (cod {})", self.0)
    }
}
impl std::error::Error for Refused {}

impl Players {
    pub fn new(db: &Db, dlna: &Arc<Dlna>, fixed: &str) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_millis(1500)))
            .timeout_global(Some(Duration::from_secs(8)))
            .http_status_as_error(false)
            .max_redirects(0)
            .proxy(None)
            .build()
            .into();
        Self {
            db: db.clone(), dlna: dlna.clone(), agent, searched: Mutex::default(), states: Mutex::default(),
            fixed: fixed.split_whitespace().map(Into::into).collect(),
        }
    }

    fn known(&self) -> Vec<Player> {
        self.db.option("players").ok().flatten().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    fn player(&self, id: &str) -> Result<Player> {
        self.known().into_iter().find(|p| p.id == id).context("Televizorul nu mai e în listă. Caută din nou.")
    }

    /// Caută televizoarele pornite acum; durează circa trei secunde.
    pub fn search(&self) -> Result<()> {
        *self.searched.lock().unwrap() = Some(Instant::now());
        let found: Vec<(Ipv4Addr, String)> = if self.fixed.is_empty() {
            ssdp::search(RENDERER, Duration::from_secs(3))?
        } else {
            let ip = |url: &str| url.strip_prefix("http://")?.split(['/', ':']).next()?.parse().ok();
            self.fixed.iter().filter_map(|u| Some((ip(u)?, u.clone()))).collect()
        };
        let mut known = self.known();
        let before = known.clone();
        for (ip, location) in found {
            let read = || self.agent.get(&location).call().ok()?.body_mut().with_config().limit(256 << 10).read_to_string().ok();
            let Some(player) = read().and_then(|xml| describe(&xml, &location, ip)) else { continue };
            match known.iter_mut().find(|p| p.id == player.id) {
                Some(old) => *old = player,
                None => known.push(player),
            }
        }
        if known != before {
            self.db.set_option("players", &serde_json::to_string(&known)?)?;
        }
        *self.states.lock().unwrap() = None;
        Ok(())
    }

    fn call(&self, p: &Player, action: &str, args: &str) -> Result<String> {
        let body = format!(
            r#"<?xml version="1.0" encoding="utf-8"?><s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/"><s:Body><u:{action} xmlns:u="{0}"><InstanceID>0</InstanceID>{args}</u:{action}></s:Body></s:Envelope>"#,
            p.service
        );
        let mut reply = self.agent.post(&p.control)
            .header("Content-Type", "text/xml; charset=\"utf-8\"")
            .header("SOAPAction", format!("\"{}#{action}\"", p.service))
            .send(&body).with_context(|| format!("{} nu răspunde", p.name))?;
        let text_reply = reply.body_mut().with_config().limit(256 << 10).read_to_string()?;
        if !reply.status().is_success() {
            let code = Document::parse(&text_reply).map_or(String::new(), |d| text(d.root(), "errorCode"));
            bail!(Refused(if code.is_empty() { reply.status().as_u16().to_string() } else { code }));
        }
        Ok(text_reply)
    }

    fn transport(&self, p: &Player) -> Result<String> {
        Ok(text(Document::parse(&self.call(p, "GetTransportInfo", "")?)?.root(), "CurrentTransportState"))
    }

    fn state(&self, p: &Player, watching: &HashMap<IpAddr, String>) -> State {
        let mut s = State { id: p.id.clone(), name: p.name.clone(), ..Default::default() };
        let Ok(transport) = self.transport(p) else { return s };
        s.online = true;
        s.state = match transport.as_str() {
            "PLAYING" => "play",
            "PAUSED_PLAYBACK" => "pause",
            "TRANSITIONING" => "busy",
            _ => "",
        };
        let title = |file: &str| -> Option<String> {
            let id = file.split('.').next()?.strip_prefix('m')?.parse().ok()?;
            self.db.get(id).ok()?.map(|m| names::label(&m))
        };
        if s.state.is_empty() {
            // Filmele pornite cu telecomanda nu apar la comenzi, dar vedem că televizorul le cere de la noi.
            if let Some(file) = watching.get(&IpAddr::V4(p.ip)) {
                (s.state, s.title) = ("menu", title(file).unwrap_or_default());
            }
            return s;
        }
        if let Ok(reply) = self.call(p, "GetPositionInfo", "") && let Ok(doc) = Document::parse(&reply) {
            let get = |name: &str| text(doc.root(), name);
            (s.position, s.duration) = (seconds(&get("RelTime")), seconds(&get("TrackDuration")));
            s.title = get("TrackURI").split_once("/MediaItems/").and_then(|(_, f)| title(f))
                .or_else(|| Document::parse(&get("TrackMetaData")).ok().map(|d| text(d.root(), "title"))).unwrap_or_default();
        }
        s
    }

    /// Toate televizoarele știute, cu starea de acum. Cele stinse rămân în listă.
    pub fn states(self: &Arc<Self>) -> Vec<State> {
        let old = self.searched.lock().unwrap().is_none_or(|t| t.elapsed() > SEARCH_EVERY);
        if old {
            *self.searched.lock().unwrap() = Some(Instant::now());
            let me = self.clone();
            thread::spawn(move || {
                if let Err(e) = me.search() {
                    eprintln!("Căutarea televizoarelor: {e:#}");
                }
            });
        }
        let mut cached = self.states.lock().unwrap();
        if let Some((at, states)) = &*cached && at.elapsed() < Duration::from_millis(1500) {
            return states.clone();
        }
        let watching: HashMap<IpAddr, String> = self.db.status("watching").ok().flatten().and_then(|(t, _)| serde_json::from_str(&t).ok()).unwrap_or_default();
        let known = self.known();
        let mut states: Vec<State> = thread::scope(|scope| {
            let jobs: Vec<_> = known.iter().map(|p| scope.spawn(|| self.state(p, &watching))).collect();
            jobs.into_iter().filter_map(|j| j.join().ok()).collect()
        });
        states.sort_by_key(|s| (!s.online, s.name.to_lowercase()));
        *cached = Some((Instant::now(), states.clone()));
        states
    }

    /// Pornește un film pe televizor.
    pub fn start(&self, id: &str, media: i64) -> Result<String> {
        let p = self.player(id)?;
        let ours = if p.ip.is_loopback() { p.ip } else { ssdp::address_for(p.ip).context("Televizorul nu e în aceeași rețea")? };
        let (url, about) = self.dlna.cast(media, &format!("http://{ours}:{}", self.dlna.port()))?;
        let state = self.transport(&p)?;
        if !matches!(state.as_str(), "STOPPED" | "NO_MEDIA_PRESENT") {
            let _ = self.call(&p, "Stop", "");
        }
        let load = format!("<CurrentURI>{}</CurrentURI><CurrentURIMetaData>{}</CurrentURIMetaData>", escape(&url), escape(&about));
        self.patient(|| self.call(&p, "SetAVTransportURI", &load))?;
        self.patient(|| self.call(&p, "Play", "<Speed>1</Speed>"))?;
        *self.states.lock().unwrap() = None;
        Ok(p.name)
    }

    /// Un televizor care tocmai schimbă filmul refuză pe moment comenzile (701).
    fn patient(&self, mut command: impl FnMut() -> Result<String>) -> Result<String> {
        for _ in 0..6 {
            match command() {
                Err(e) if e.downcast_ref::<Refused>().is_some_and(|r| r.0 == "701") => thread::sleep(Duration::from_millis(500)),
                result => return result,
            }
        }
        command()
    }

    pub fn command(&self, id: &str, action: &str) -> Result<()> {
        let p = self.player(id)?;
        let (action, args) = match action {
            "play" => ("Play", "<Speed>1</Speed>"),
            "pause" => ("Pause", ""),
            "stop" => ("Stop", ""),
            _ => bail!("Comandă necunoscută"),
        };
        self.call(&p, action, args)?;
        *self.states.lock().unwrap() = None;
        Ok(())
    }

    /// Scoate din listă un televizor pe care nu-l mai ai.
    pub fn forget(&self, id: &str) -> Result<()> {
        let mut known = self.known();
        let before = known.len();
        known.retain(|p| p.id != id);
        ensure!(known.len() < before, "Televizorul nu e în listă");
        *self.states.lock().unwrap() = None;
        self.db.set_option("players", &serde_json::to_string(&known)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = r#"<?xml version="1.0"?><root xmlns="urn:schemas-upnp-org:device-1-0"><device><deviceType>urn:schemas-upnp-org:device:MediaRenderer:1</deviceType>
        <friendlyName>PH Living(192.168.1.149)</friendlyName><UDN>uuid:ab-1</UDN><serviceList><service><serviceType>urn:schemas-upnp-org:service:RenderingControl:1</serviceType><controlURL>/rcr_control</controlURL></service>
        <service><serviceType>urn:schemas-upnp-org:service:AVTransport:1</serviceType><controlURL>/avt_control</controlURL></service></serviceList></device></root>"#;

    #[test]
    fn reads_the_description() {
        let ip = "192.168.1.149".parse().unwrap();
        let p = describe(XML, "http://192.168.1.149:49152/description.xml", ip).unwrap();
        assert_eq!((p.name.as_str(), p.id.as_str(), p.control.as_str()), ("PH Living", "ab-1", "http://192.168.1.149:49152/avt_control"));
        let elsewhere = XML.replace("/avt_control", "http://rau.example/x");
        assert!(describe(&elsewhere, "http://192.168.1.149:49152/description.xml", ip).is_none());
        assert!(describe(&XML.replace("MediaRenderer", "MediaServer"), "http://192.168.1.149/", ip).is_none() && describe("x", "http://192.168.1.149/", ip).is_none());
    }

    #[test]
    fn times() {
        assert_eq!((seconds("1:02:03"), seconds("0:00:09.500"), seconds("NOT_IMPLEMENTED"), seconds("")), (3723, 9, 0, 0));
    }
}
