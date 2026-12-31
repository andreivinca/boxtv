use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Params, Row, params};
use serde::Serialize;

const SCHEMA: &str = "
PRAGMA journal_mode=WAL;
CREATE TABLE IF NOT EXISTS torrents (
    hash TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    sub_lang TEXT NOT NULL DEFAULT 'eng',
    start_episode INTEGER,               -- numărul cerut la adăugare, până apar fișierele
    start_index INTEGER,                 -- fișierul de la care începem
    auto_priority INTEGER NOT NULL DEFAULT 1,
    auto_index INTEGER,                  -- ultimul fișier promovat
    auto_set INTEGER NOT NULL DEFAULT 0  -- 1 dacă prioritatea lui am pus-o noi
);
CREATE TABLE IF NOT EXISTS media (
    id INTEGER PRIMARY KEY,
    hash TEXT NOT NULL,
    file_index INTEGER NOT NULL,
    rel_path TEXT NOT NULL,
    size INTEGER NOT NULL,
    kind TEXT NOT NULL,                  -- film | serial
    title TEXT NOT NULL,
    year INTEGER,
    season INTEGER NOT NULL DEFAULT 0,
    episode INTEGER NOT NULL DEFAULT 0,
    episode_end INTEGER,
    ep_title TEXT NOT NULL DEFAULT '',
    state TEXT NOT NULL DEFAULT 'new',   -- new waiting preparing indexing ready attention deleted
    requested INTEGER NOT NULL DEFAULT 0,-- cerut explicit de utilizator
    progress REAL NOT NULL DEFAULT 0,
    note TEXT NOT NULL DEFAULT '',       -- cauza erorii sau a așteptării
    warning TEXT NOT NULL DEFAULT '',
    sub_used TEXT NOT NULL DEFAULT '',
    target TEXT,                         -- relativ la biblioteca TV
    target_size INTEGER NOT NULL DEFAULT 0,
    direct INTEGER NOT NULL DEFAULT 0,   -- legătură către original, fără copie
    tv_path TEXT NOT NULL DEFAULT '',
    updated_at INTEGER NOT NULL DEFAULT 0,
    UNIQUE (hash, file_index)
);
CREATE TABLE IF NOT EXISTS imdb (
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    year INTEGER NOT NULL,               -- 0 dacă nu se știe
    season INTEGER NOT NULL,             -- -1 pentru întregul titlu
    episode INTEGER NOT NULL,
    id TEXT NOT NULL DEFAULT '',         -- identificatorul IMDb; gol dacă nu a fost găsit
    rating REAL,
    votes INTEGER NOT NULL DEFAULT 0,
    refresh INTEGER NOT NULL DEFAULT 0,  -- cerută din nou din interfață
    at INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (kind, title, year, season, episode)
);
CREATE TABLE IF NOT EXISTS status (key TEXT PRIMARY KEY, value TEXT NOT NULL, at INTEGER NOT NULL);
";

#[derive(Debug, Clone, Default, Serialize)]
pub struct Media {
    pub id: i64,
    pub hash: String,
    pub file_index: i64,
    pub rel_path: String,
    pub size: i64,
    pub kind: String,
    pub title: String,
    pub year: Option<i64>,
    pub season: i64,
    pub episode: i64,
    pub episode_end: Option<i64>,
    pub ep_title: String,
    pub state: String,
    pub requested: bool,
    pub progress: f64,
    pub note: String,
    pub warning: String,
    pub sub_used: String,
    /// Câte subtitrări sunt în copia TV.
    pub sub_count: i64,
    /// Limbile lor, câte una pe linie (vezi `media::describe`).
    pub subs: String,
    /// Durata în secunde; 0 cât timp fișierul nu a fost citit.
    pub duration: i64,
    /// Nota IMDb a filmului sau a episodului.
    pub imdb: Option<f64>,
    /// Originalul a fost șters după conversie.
    pub original_gone: bool,
    pub target: Option<String>,
    pub target_size: i64,
    pub direct: bool,
    pub tv_path: String,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Settings {
    pub hash: String,
    pub name: String,
    pub sub_lang: String,
    pub start_episode: Option<i64>,
    pub start_index: Option<i64>,
    pub auto_priority: bool,
    pub auto_index: Option<i64>,
    pub auto_set: bool,
    /// Șterge torrentul și originalele după ce toate copiile TV sunt gata.
    pub delete_original: bool,
}

fn media_row(r: &Row) -> rusqlite::Result<Media> {
    Ok(Media {
        id: r.get("id")?,
        hash: r.get("hash")?,
        file_index: r.get("file_index")?,
        rel_path: r.get("rel_path")?,
        size: r.get("size")?,
        kind: r.get("kind")?,
        title: r.get("title")?,
        year: r.get("year")?,
        season: r.get("season")?,
        episode: r.get("episode")?,
        episode_end: r.get("episode_end")?,
        ep_title: r.get("ep_title")?,
        state: r.get("state")?,
        requested: r.get("requested")?,
        progress: r.get("progress")?,
        note: r.get("note")?,
        warning: r.get("warning")?,
        sub_used: r.get("sub_used")?,
        sub_count: r.get("sub_count")?,
        subs: r.get("subs")?,
        duration: r.get("duration")?,
        imdb: r.get("imdb")?,
        original_gone: r.get("original_gone")?,
        target: r.get("target")?,
        target_size: r.get("target_size")?,
        direct: r.get("direct")?,
        tv_path: r.get("tv_path")?,
        updated_at: r.get("updated_at")?,
    })
}

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64
}

/// Web și worker sunt procese separate; fiecare operație își deschide conexiunea.
#[derive(Clone)]
pub struct Db(PathBuf);

impl Db {
    pub fn open(path: &std::path::Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let db = Self(path.into());
        // Trecerea la WAL nu așteaptă busy_timeout, iar web și worker pornesc simultan.
        let init = std::fs::File::create(path.with_extension("init.lock"))?;
        init.lock()?;
        let con = db.connect()?;
        con.execute_batch(SCHEMA)?;
        for (table, column, kind) in [
            ("media", "sub_count", "INTEGER NOT NULL DEFAULT 0"),
            ("media", "original_gone", "INTEGER NOT NULL DEFAULT 0"),
            ("media", "subs", "TEXT NOT NULL DEFAULT ''"),
            ("media", "duration", "INTEGER NOT NULL DEFAULT 0"),
            ("torrents", "delete_original", "INTEGER NOT NULL DEFAULT 1"),
        ] {
            if con.prepare(&format!("SELECT {column} FROM {table}")).is_err() {
                con.execute(&format!("ALTER TABLE {table} ADD COLUMN {column} {kind}"), [])?;
            }
        }
        Ok(db)
    }

    fn connect(&self) -> Result<Connection> {
        let con = Connection::open(&self.0)?;
        con.busy_timeout(Duration::from_secs(15))?;
        Ok(con)
    }

    /// Întoarce numărul de rânduri schimbate.
    pub fn run(&self, sql: &str, args: impl Params) -> Result<usize> {
        Ok(self.connect()?.execute(sql, args)?)
    }

    pub fn list(&self, filter: &str, args: impl Params) -> Result<Vec<Media>> {
        let con = self.connect()?;
        let mut query = con.prepare(&format!(
            "SELECT *, (SELECT rating FROM imdb i WHERE i.kind=media.kind AND i.title=media.title
                AND i.year=CASE media.kind WHEN 'film' THEN ifnull(media.year,0) ELSE 0 END
                AND i.season=CASE media.kind WHEN 'film' THEN -1 ELSE media.season END
                AND i.episode=CASE media.kind WHEN 'film' THEN -1 ELSE media.episode END) AS imdb
             FROM media {filter}"
        ))?;
        let rows = query.query_map(args, media_row)?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// Tot ce știm despre note: (tip, titlu, an, sezon, episod, identificator, cerută din nou).
    #[allow(clippy::type_complexity)]
    pub fn ratings(&self) -> Result<Vec<(String, String, i64, i64, i64, String, bool)>> {
        let con = self.connect()?;
        let mut query = con.prepare("SELECT kind,title,year,season,episode,id,refresh FROM imdb")?;
        let rows = query.query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Nota fiecărui serial, după titlu.
    pub fn show_ratings(&self) -> Result<HashMap<String, f64>> {
        let con = self.connect()?;
        let mut query = con.prepare("SELECT title,rating FROM imdb WHERE kind='serial' AND season=-1 AND rating IS NOT NULL")?;
        let rows = query.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Cere din nou nota titlului, cu toate episoadele lui. Fals dacă prima căutare încă nu s-a încheiat.
    pub fn refresh_rating(&self, id: i64) -> Result<bool> {
        let changed = self.run(
            "UPDATE imdb SET refresh=1 WHERE EXISTS (SELECT 1 FROM media m WHERE m.id=?1 AND m.kind=imdb.kind
             AND m.title=imdb.title AND (m.kind='serial' OR ifnull(m.year,0)=imdb.year))",
            [id],
        )?;
        Ok(changed > 0)
    }

    pub fn of_torrent(&self, hash: &str) -> Result<Vec<Media>> {
        self.list("WHERE hash=?1", [hash])
    }

    pub fn get(&self, id: i64) -> Result<Option<Media>> {
        Ok(self.list("WHERE id=?1", [id])?.pop())
    }

    pub fn count(&self, state: &str) -> Result<i64> {
        Ok(self.connect()?.query_row("SELECT count(*) FROM media WHERE state=?1", [state], |r| r.get(0))?)
    }

    pub fn insert(&self, m: &Media) -> Result<()> {
        self.run(
            "INSERT INTO media(hash,file_index,rel_path,size,kind,title,year,season,episode,episode_end,
             ep_title,state,note,sub_used,target,target_size,updated_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)",
            params![
                m.hash, m.file_index, m.rel_path, m.size, m.kind, m.title, m.year, m.season, m.episode,
                m.episode_end, m.ep_title, m.state, m.note, m.sub_used, m.target, m.target_size, now()
            ],
        )?;
        Ok(())
    }

    /// Schimbă starea și nota, doar dacă starea curentă e cea așteptată.
    pub fn transition(&self, id: i64, from: &str, to: &str, note: &str) -> Result<bool> {
        let changed = self.run(
            "UPDATE media SET state=?3, note=?4, updated_at=CASE WHEN state=?3 THEN updated_at ELSE ?5 END
             WHERE id=?1 AND state=?2",
            params![id, from, to, note, now()],
        )?;
        Ok(changed == 1)
    }

    pub fn clear_copy(&self, id: i64, state: &str, note: &str) -> Result<()> {
        self.run(
            "UPDATE media SET state=?2, note=?3, target=NULL, target_size=0, direct=0, tv_path='', warning='',
             requested=0, progress=0, updated_at=?4 WHERE id=?1",
            params![id, state, note, now()],
        )?;
        Ok(())
    }

    pub fn save_title(&self, m: &Media) -> Result<()> {
        self.run(
            "UPDATE media SET kind=?2,title=?3,year=?4,season=?5,episode=?6,episode_end=?7,ep_title=?8 WHERE id=?1",
            params![m.id, m.kind, m.title, m.year, m.season, m.episode, m.episode_end, m.ep_title],
        )?;
        Ok(())
    }

    pub fn settings(&self, hash: &str) -> Result<Option<Settings>> {
        Ok(self
            .connect()?
            .query_row("SELECT * FROM torrents WHERE hash=?1", [hash], |r| {
                Ok(Settings {
                    hash: r.get("hash")?,
                    name: r.get("name")?,
                    sub_lang: r.get("sub_lang")?,
                    start_episode: r.get("start_episode")?,
                    start_index: r.get("start_index")?,
                    auto_priority: r.get("auto_priority")?,
                    auto_index: r.get("auto_index")?,
                    auto_set: r.get("auto_set")?,
                    delete_original: r.get("delete_original")?,
                })
            })
            .optional()?)
    }

    pub fn ensure_torrent(&self, hash: &str, name: &str) -> Result<Settings> {
        self.run(
            "INSERT INTO torrents(hash,name) VALUES(?1,?2)
             ON CONFLICT(hash) DO UPDATE SET name=excluded.name WHERE name<>excluded.name",
            [hash, name],
        )?;
        Ok(self.settings(hash)?.unwrap_or_default())
    }

    pub fn set_status(&self, key: &str, value: &str) -> Result<()> {
        self.run(
            "INSERT INTO status VALUES(?1,?2,?3)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value, at=excluded.at",
            params![key, value, now()],
        )?;
        Ok(())
    }

    pub fn status(&self, key: &str) -> Result<Option<(String, i64)>> {
        Ok(self
            .connect()?
            .query_row("SELECT value, at FROM status WHERE key=?1", [key], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?)
    }
}
