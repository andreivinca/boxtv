mod config;
mod db;
mod dlna;
mod imdb;
mod library;
mod media;
mod names;
mod stills;
mod transmission;
mod web;
mod worker;

use anyhow::{Result, bail};

pub struct App {
    cfg: config::Config,
    db: db::Db,
    transmission: transmission::Transmission,
    dlna: dlna::Dlna,
}

impl App {
    fn new(cfg: config::Config) -> Result<Self> {
        Ok(Self {
            db: db::Db::open(&cfg.db)?,
            transmission: transmission::Transmission::new(&cfg.rpc_url),
            dlna: dlna::Dlna::new(&cfg.dlna_url),
            cfg,
        })
    }
}

fn main() -> Result<()> {
    let command = std::env::args().nth(1).unwrap_or_default();
    if !matches!(command.as_str(), "web" | "worker") {
        bail!("Folosire: boxtv web | worker");
    }
    let app = App::new(config::Config::load()?)?;
    if command == "web" { web::main(app) } else { worker::main(&app) }
}
