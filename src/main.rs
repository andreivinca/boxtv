mod config;
mod db;
mod dlna;
mod imdb;
mod library;
mod managed;
mod media;
mod names;
mod setup;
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
    match command.as_str() {
        "" => return setup::main(),
        "web" | "worker" => {}
        _ => bail!("Folosire: boxtv (tot ce trebuie, cu pagina de pregătire) sau boxtv web | worker (servicii separate)"),
    }
    let app = App::new(config::Config::load()?)?;
    if command == "web" { web::main(app) } else { worker::main(&app) }
}
