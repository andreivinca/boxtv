//! Configurare din variabile de mediu; valorile implicite sunt cele de pe boxdev.
use std::env;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

pub const GIB: i64 = 1 << 30;
pub const WARN_FREE: i64 = 30 * GIB;
/// Porturile programelor pornite de BoxTV; diferă de cele obișnuite, ca să nu se bată cu servicii existente.
pub const RPC_PORT: u16 = 8791;
pub const DLNA_PORT: u16 = 8792;

#[derive(Clone)]
pub struct Config {
    pub downloads: PathBuf,
    pub complete: PathBuf,
    pub incomplete: PathBuf,
    pub library: PathBuf,
    pub work: PathBuf,
    pub db: PathBuf,
    /// Cât timp automatizarea veche e activă, workerul nu convertește nimic.
    pub legacy_units: Vec<String>,
    pub rpc_url: String,
    /// Dosarul `downloads` așa cum îl vede Transmission în container.
    pub rpc_root: PathBuf,
    pub dlna_url: String,
    pub listen: String,
    pub margin: i64,
    /// De unde luăm fișierele IMDb; gol înseamnă fără note.
    pub imdb_url: String,
}

fn var(name: &str, default: &str) -> String {
    env::var(name).unwrap_or_else(|_| default.into())
}

impl Config {
    pub fn load() -> Result<Self> {
        let home = PathBuf::from(env::var("HOME").context("HOME lipsește")?);
        let path = |name: &str, default: PathBuf| env::var(name).map_or(default, PathBuf::from);
        let media = path("BOXTV_MEDIA", home.join("media"));
        let mut cfg = Self::at(&media.canonicalize().with_context(|| format!("Nu găsesc {}", media.display()))?);
        cfg.db = path("BOXTV_DB", home.join(".local/state/boxtv/boxtv.db"));
        cfg.legacy_units = var("BOXTV_LEGACY_UNITS", "philips-tv.timer philips-tv.service")
            .split_whitespace()
            .map(Into::into)
            .collect();
        cfg.rpc_url = var("BOXTV_RPC", &cfg.rpc_url);
        cfg.rpc_root = var("BOXTV_RPC_ROOT", "/downloads").into();
        cfg.dlna_url = var("BOXTV_DLNA", &cfg.dlna_url).trim_end_matches('/').into();
        cfg.listen = var("BOXTV_LISTEN", &cfg.listen);
        cfg.common()
    }

    fn common(mut self) -> Result<Self> {
        self.margin = var("BOXTV_MARGIN_GIB", "20").parse::<i64>().context("BOXTV_MARGIN_GIB invalid")? * GIB;
        self.imdb_url = var("BOXTV_IMDB", &self.imdb_url);
        Ok(self)
    }

    /// Instalarea simplă: `folder` conține `TV`, iar restul stă în dosare ascunse de pe același disc.
    pub fn standalone(folder: &Path, data: &Path) -> Result<Self> {
        let downloads = folder.join(".descarcari");
        Self {
            complete: downloads.join("complete"),
            incomplete: downloads.join("incomplete"),
            library: folder.join("TV"),
            rpc_root: downloads.clone(),
            downloads,
            work: folder.join(".lucru"),
            db: data.join("boxtv.db"),
            rpc_url: format!("http://127.0.0.1:{RPC_PORT}/transmission/rpc"),
            dlna_url: format!("http://127.0.0.1:{DLNA_PORT}"),
            ..Self::at(folder)
        }
        .common()
    }

    pub fn at(media: &Path) -> Self {
        let downloads = media.join("downloads");
        Self {
            complete: downloads.join("complete"),
            incomplete: downloads.join("incomplete"),
            library: downloads.join("complete/TV"),
            downloads,
            work: media.join("tv-work"),
            db: media.join("boxtv.db"),
            legacy_units: vec![],
            rpc_url: "http://127.0.0.1:9091/transmission/rpc".into(),
            rpc_root: "/downloads".into(),
            dlna_url: "http://127.0.0.1:8200".into(),
            listen: "127.0.0.1:8790".into(),
            margin: 20 * GIB,
            imdb_url: "https://datasets.imdbws.com".into(),
        }
    }
}
