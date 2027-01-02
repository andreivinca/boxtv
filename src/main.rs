mod auth;
mod avatars;
mod config;
mod db;
mod dlna;
mod imdb;
mod library;
mod managed;
mod media;
mod names;
mod players;
mod setup;
mod ssdp;
mod stills;
mod transmission;
mod tunnel;
mod tv;
mod vpn;
mod web;
mod worker;

use anyhow::{Result, bail};

pub struct App {
    cfg: config::Config,
    db: db::Db,
    auth: std::sync::Arc<auth::Auth>,
    transmission: transmission::Transmission,
    dlna: std::sync::Arc<dlna::Dlna>,
    players: std::sync::Arc<players::Players>,
    /// Lipsește când Transmission e administrat din afară.
    vpn: Option<std::sync::Arc<vpn::Vpn>>,
}

impl App {
    fn new(cfg: config::Config, vpn: Option<std::sync::Arc<vpn::Vpn>>) -> Result<Self> {
        let db = db::Db::open(&cfg.db)?;
        let dlna = std::sync::Arc::new(dlna::Dlna::new(&cfg, &db)?);
        Ok(Self {
            players: std::sync::Arc::new(players::Players::new(&db, &dlna, &cfg.players)),
            auth: std::sync::Arc::new(auth::Auth::new(db.clone())?),
            dlna,
            vpn,
            db,
            transmission: transmission::Transmission::new(&cfg.rpc_url),
            cfg,
        })
    }
}

fn main() -> Result<()> {
    let command = std::env::args().nth(1).unwrap_or_default();
    match command.as_str() {
        "" => return setup::main(),
        "parola" => return setup::forget_password(),
        "web" | "worker" => {}
        _ => bail!("Folosire: boxtv (tot ce trebuie, cu pagina de pregătire), boxtv parola (o șterge pe cea uitată) sau boxtv web | worker (servicii separate)"),
    }
    let app = App::new(config::Config::load()?, None)?;
    if command == "web" { web::main(app) } else { worker::main(&app) }
}
