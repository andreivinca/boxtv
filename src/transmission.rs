use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const STOPPED: i64 = 0;
pub const DOWNLOADING: i64 = 4;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct File {
    pub name: String,
    pub length: i64,
    #[serde(rename(deserialize = "bytesCompleted"))]
    pub done: i64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Stat {
    pub priority: i64,
    pub wanted: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all(deserialize = "camelCase"))]
pub struct Torrent {
    #[serde(rename(deserialize = "hashString"))]
    pub hash: String,
    pub name: String,
    pub status: i64,
    pub percent_done: f64,
    pub left_until_done: i64,
    pub rate_download: i64,
    pub eta: i64,
    pub error: i64,
    pub error_string: String,
    pub download_dir: String,
    pub files: Vec<File>,
    pub file_stats: Vec<Stat>,
    pub size_when_done: i64,
    pub metadata_percent_complete: f64,
    pub added_date: i64,
    pub peers_sending_to_us: i64,
}

impl Torrent {
    pub fn has_metadata(&self) -> bool {
        self.metadata_percent_complete >= 1.0
    }
    pub fn checking(&self) -> bool {
        matches!(self.status, 1 | 2)
    }
    /// Fișier selectat, dar incomplet.
    pub fn missing(&self, index: i64) -> bool {
        self.at(index).is_some_and(|(f, s)| s.wanted && f.done < f.length)
    }
    pub fn at(&self, index: i64) -> Option<(&File, &Stat)> {
        let i = usize::try_from(index).ok()?;
        Some((self.files.get(i)?, self.file_stats.get(i)?))
    }
}

const FIELDS: &[&str] = &[
    "hashString", "name", "status", "percentDone", "leftUntilDone", "rateDownload", "eta", "error", "errorString",
    "downloadDir", "files", "fileStats", "sizeWhenDone", "metadataPercentComplete", "addedDate", "peersSendingToUs",
];

pub struct Transmission {
    url: String,
    agent: ureq::Agent,
    session: Mutex<String>,
}

pub struct Added {
    pub hash: String,
    pub name: String,
    pub duplicate: bool,
}

impl Transmission {
    pub fn new(url: &str) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(20)))
            .http_status_as_error(false)
            .proxy(None)
            .build()
            .into();
        Self { url: url.into(), agent, session: Mutex::default() }
    }

    /// Mesajele de eroare nu conțin argumentele: pot avea magnet sau chei de tracker.
    fn call(&self, method: &str, arguments: Value) -> Result<Value> {
        let body = json!({"method": method, "arguments": arguments}).to_string();
        for attempt in 0..2 {
            let session = self.session.lock().unwrap().clone();
            let Ok(mut reply) = self
                .agent
                .post(&self.url)
                .header("Content-Type", "application/json")
                .header("X-Transmission-Session-Id", session)
                .send(&body)
            else {
                bail!("Transmission nu răspunde");
            };
            if reply.status() == 409 && attempt == 0 {
                let id = reply.headers().get("X-Transmission-Session-Id").and_then(|v| v.to_str().ok());
                *self.session.lock().unwrap() = id.unwrap_or_default().into();
                continue;
            }
            if reply.status() != 200 {
                bail!("Transmission a răspuns cu HTTP {}", reply.status().as_u16());
            }
            let text = reply.body_mut().with_config().limit(256 << 20).read_to_string();
            let mut data: Value = text
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok())
                .context("Răspuns neinteligibil de la Transmission")?;
            if data["result"] != "success" {
                bail!("Transmission: {}", data["result"].as_str().unwrap_or("eroare necunoscută"));
            }
            return Ok(data["arguments"].take());
        }
        bail!("Transmission a refuzat sesiunea")
    }

    pub fn torrents(&self) -> Result<Vec<Torrent>> {
        self.fetch(json!({"fields": FIELDS}))
    }

    pub fn torrent(&self, hash: &str) -> Result<Option<Torrent>> {
        Ok(self.fetch(json!({"fields": FIELDS, "ids": [hash]}))?.pop())
    }

    fn fetch(&self, arguments: Value) -> Result<Vec<Torrent>> {
        let mut reply = self.call("torrent-get", arguments)?;
        serde_json::from_value(reply["torrents"].take()).context("Format neașteptat de la Transmission")
    }

    pub fn add_magnet(&self, magnet: &str) -> Result<Added> {
        self.add(json!({"filename": magnet}))
    }

    pub fn add_file(&self, data: &[u8]) -> Result<Added> {
        self.add(json!({"metainfo": STANDARD.encode(data)}))
    }

    fn add(&self, arguments: Value) -> Result<Added> {
        let reply = self.call("torrent-add", arguments)?;
        let duplicate = reply.get("torrent-duplicate");
        let info = duplicate.or(reply.get("torrent-added")).context("Transmission nu a confirmat adăugarea")?;
        let text = |key: &str| info[key].as_str().unwrap_or_default().to_string();
        Ok(Added { hash: text("hashString"), name: text("name"), duplicate: duplicate.is_some() })
    }

    pub fn set_priority(&self, hash: &str, high: Option<i64>, normal: Option<i64>) -> Result<()> {
        // O listă goală ar însemna „toate fișierele”, deci trimitem doar ce se schimbă.
        let mut arguments = json!({"ids": [hash]});
        if let Some(i) = high {
            arguments["priority-high"] = json!([i]);
        }
        if let Some(i) = normal {
            arguments["priority-normal"] = json!([i]);
        }
        if high.or(normal).is_some() {
            self.call("torrent-set", arguments)?;
        }
        Ok(())
    }

    /// Scoate torrentul și îi șterge fișierele descărcate.
    pub fn remove(&self, hash: &str) -> Result<()> {
        self.call("torrent-remove", json!({"ids": [hash], "delete-local-data": true}))?;
        Ok(())
    }

    pub fn run(&self, hash: &str, start: bool) -> Result<()> {
        self.call(if start { "torrent-start" } else { "torrent-stop" }, json!({"ids": [hash]}))?;
        Ok(())
    }
}
