use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, Params, Row, params};
use serde::Serialize;

use crate::avatars::AVATARS;
use crate::tv::{self, Profile, Tv};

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
CREATE TABLE IF NOT EXISTS tvs (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    active INTEGER NOT NULL DEFAULT 0,   -- unul singur, niciodată șters
    profile TEXT NOT NULL                -- JSON, vezi tv::Profile
);
CREATE TABLE IF NOT EXISTS users (
    name TEXT PRIMARY KEY,               -- gol: parola comună, valabilă cu orice nume
    password TEXT NOT NULL               -- rezumat, vezi auth.rs
);
CREATE TABLE IF NOT EXISTS sessions (
    token TEXT PRIMARY KEY,              -- rezumatul celui din cookie
    user TEXT NOT NULL,
    at INTEGER NOT NULL                  -- ultima folosire, cu precizie de o zi
);
CREATE TABLE IF NOT EXISTS options (key TEXT PRIMARY KEY, value TEXT NOT NULL);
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

/// Cine folosește BoxTV.
#[derive(Debug, Clone, Serialize)]
pub struct Person {
    pub id: i64,
    pub name: String,
    pub avatar: String,
}

/// Fiecare profil fără avatar îl primește pe primul nefolosit.
fn fill_avatars(con: &Connection) -> Result<()> {
    let list = |sql: &str| -> Result<Vec<String>> {
        Ok(con.prepare(sql)?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
    };
    for user in list("SELECT name FROM users WHERE avatar='' ORDER BY rowid")? {
        let used = list("SELECT avatar FROM users")?;
        let free = AVATARS.iter().find(|a| !used.iter().any(|u| u == a.0)).unwrap_or(&AVATARS[0]);
        con.execute("UPDATE users SET avatar=?2 WHERE name=?1", [&user, free.0])?;
    }
    Ok(())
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
            ("users", "avatar", "TEXT NOT NULL DEFAULT ''"),
        ] {
            if con.prepare(&format!("SELECT {column} FROM {table}")).is_err() {
                con.execute(&format!("ALTER TABLE {table} ADD COLUMN {column} {kind}"), [])?;
            }
        }
        fill_avatars(&con)?;
        if con.query_row("SELECT count(*) FROM tvs", [], |r| r.get::<_, i64>(0))? == 0 {
            // Instalările existente au pregătit până acum pentru Philips.
            let used: bool = con.query_row("SELECT EXISTS (SELECT 1 FROM media) OR EXISTS (SELECT 1 FROM torrents)", [], |r| r.get(0))?;
            let transaction = con.unchecked_transaction()?;
            for (i, (name, profile)) in tv::presets().iter().enumerate() {
                let active = i == usize::from(!used);
                con.execute("INSERT INTO tvs(name,active,profile) VALUES(?1,?2,?3)", params![name, active, serde_json::to_string(profile)?])?;
            }
            transaction.commit()?;
        }
        Ok(db)
    }

    pub fn tvs(&self) -> Result<Vec<Tv>> {
        let con = self.connect()?;
        let mut query = con.prepare("SELECT id,name,active,profile FROM tvs ORDER BY name COLLATE NOCASE")?;
        let rows = query.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, String>(3)?)))?;
        rows.map(|r| {
            let (id, name, active, profile) = r?;
            Ok(Tv { id, name, active, profile: serde_json::from_str(&profile)? })
        })
        .collect()
    }

    /// Televizorul pentru care pregătim acum.
    pub fn active_tv(&self) -> Result<Tv> {
        self.tvs()?.into_iter().find(|t| t.active).context("Niciun televizor nu e ales în Setări")
    }

    /// Fals dacă numele e folosit de alt televizor sau dacă cel modificat nu mai există.
    pub fn save_tv(&self, id: Option<i64>, name: &str, profile: &Profile) -> Result<bool> {
        let profile = serde_json::to_string(profile)?;
        let changed = match id {
            Some(id) => self.run("UPDATE OR IGNORE tvs SET name=?2, profile=?3 WHERE id=?1", params![id, name, profile])?,
            None => self.run("INSERT OR IGNORE INTO tvs(name,profile) VALUES(?1,?2)", [name, &profile])?,
        };
        Ok(changed == 1)
    }

    pub fn use_tv(&self, id: i64) -> Result<bool> {
        Ok(self.run("UPDATE tvs SET active=(id=?1) WHERE EXISTS (SELECT 1 FROM tvs WHERE id=?1)", [id])? > 0)
    }

    /// Cel folosit acum nu poate fi șters.
    pub fn delete_tv(&self, id: i64) -> Result<bool> {
        Ok(self.run("DELETE FROM tvs WHERE id=?1 AND NOT active", [id])? == 1)
    }

    /// (nume, rezumatul parolei)
    pub fn users(&self) -> Result<Vec<(String, String)>> {
        let con = self.connect()?;
        let mut query = con.prepare("SELECT name,password FROM users")?;
        let rows = query.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn set_password(&self, user: &str, hash: &str) -> Result<()> {
        let con = self.connect()?;
        con.execute("INSERT INTO users(name,password) VALUES(?1,?2) ON CONFLICT(name) DO UPDATE SET password=excluded.password", [user, hash])?;
        fill_avatars(&con)
    }

    pub fn profiles(&self) -> Result<Vec<Person>> {
        let con = self.connect()?;
        let mut query = con.prepare("SELECT rowid,name,avatar FROM users ORDER BY rowid")?;
        let rows = query.query_map([], |r| Ok(Person { id: r.get(0)?, name: r.get(1)?, avatar: r.get(2)? }))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Conectările profilului îl urmează sub numele nou.
    pub fn save_profile(&self, id: i64, name: &str, avatar: &str) -> Result<()> {
        let mut con = self.connect()?;
        let change = con.transaction()?;
        change.execute("UPDATE sessions SET user=?2 WHERE user=(SELECT name FROM users WHERE rowid=?1)", params![id, name])?;
        change.execute("UPDATE users SET name=?2, avatar=?3 WHERE rowid=?1", params![id, name, avatar])?;
        Ok(change.commit()?)
    }

    pub fn delete_profile(&self, id: i64) -> Result<()> {
        let mut con = self.connect()?;
        let change = con.transaction()?;
        change.execute("DELETE FROM sessions WHERE user=(SELECT name FROM users WHERE rowid=?1)", [id])?;
        change.execute("DELETE FROM users WHERE rowid=?1", [id])?;
        Ok(change.commit()?)
    }

    pub fn forget_passwords(&self) -> Result<()> {
        self.run("DELETE FROM users", [])?;
        self.run("DELETE FROM sessions", [])?;
        Ok(())
    }

    /// (utilizatorul, ultima folosire)
    pub fn session(&self, token: &str) -> Result<Option<(String, i64)>> {
        let query = "SELECT user, at FROM sessions WHERE token=?1";
        Ok(self.connect()?.query_row(query, [token], |r| Ok((r.get(0)?, r.get(1)?))).optional()?)
    }

    pub fn save_session(&self, token: &str, user: &str) -> Result<()> {
        self.run("INSERT OR REPLACE INTO sessions(token,user,at) VALUES(?1,?2,?3)", params![token, user, now()])?;
        Ok(())
    }

    pub fn delete_session(&self, token: &str) -> Result<()> {
        self.run("DELETE FROM sessions WHERE token=?1", [token])?;
        Ok(())
    }

    /// Șterge conectările utilizatorului și pe cele expirate ale tuturor.
    pub fn delete_sessions(&self, user: &str, expired: i64) -> Result<()> {
        self.run("DELETE FROM sessions WHERE user=?1 OR at<?2", params![user, expired])?;
        Ok(())
    }

    /// Ce facem cu originalele torrentelor noi.
    pub fn delete_original(&self) -> Result<bool> {
        let value: Option<String> = self
            .connect()?
            .query_row("SELECT value FROM options WHERE key='delete_original'", [], |r| r.get(0))
            .optional()?;
        Ok(value.is_none_or(|v| v != "0"))
    }

    pub fn set_delete_original(&self, delete: bool) -> Result<()> {
        self.run("INSERT OR REPLACE INTO options VALUES('delete_original',?1)", [if delete { "1" } else { "0" }])?;
        Ok(())
    }

    pub fn option(&self, key: &str) -> Result<Option<String>> {
        Ok(self.connect()?.query_row("SELECT value FROM options WHERE key=?1", [key], |r| r.get(0)).optional()?)
    }

    pub fn set_option(&self, key: &str, value: &str) -> Result<()> {
        self.run("INSERT OR REPLACE INTO options VALUES(?1,?2)", [key, value])?;
        Ok(())
    }

    pub fn random_id(&self) -> Result<String> {
        let hex: String = self.connect()?.query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))?;
        Ok(format!("{}-{}-4{}-a{}-{}", &hex[..8], &hex[8..12], &hex[13..16], &hex[17..20], &hex[20..]))
    }

    /// Același la fiecare pornire, ca televizorul să recunoască serverul.
    pub fn dlna_id(&self) -> Result<String> {
        self.run("INSERT OR IGNORE INTO options VALUES('dlna_id',?1)", [self.random_id()?])?;
        Ok(self.connect()?.query_row("SELECT value FROM options WHERE key='dlna_id'", [], |r| r.get(0))?)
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
            "INSERT INTO torrents(hash,name,delete_original)
             VALUES(?1,?2,ifnull((SELECT value FROM options WHERE key='delete_original'),1))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tvs_and_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.db");
        let db = Db::open(&path).unwrap();
        // O instalare nouă nu presupune Dolby Vision.
        assert!(!db.active_tv().unwrap().profile.dolby_vision && db.tvs().unwrap().len() == 3);
        let hd = db.tvs().unwrap().into_iter().find(|t| t.profile.height == 1080).unwrap();
        assert!(!db.save_tv(None, &hd.name, &hd.profile).unwrap());
        assert!(db.save_tv(None, "Dormitor", &hd.profile).unwrap());
        assert!(!db.use_tv(99).unwrap() && db.use_tv(hd.id).unwrap() && !db.delete_tv(hd.id).unwrap());
        assert_eq!(db.tvs().unwrap().iter().filter(|t| t.active).count(), 1);
        assert_eq!(Db::open(&path).unwrap().active_tv().unwrap().id, hd.id);

        assert!(db.delete_original().unwrap() && db.ensure_torrent("a", "a").unwrap().delete_original);
        db.set_delete_original(false).unwrap();
        assert!(!db.ensure_torrent("b", "b").unwrap().delete_original);
        assert!(db.ensure_torrent("a", "a").unwrap().delete_original);
    }

    #[test]
    fn existing_installs_keep_their_tv() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.db");
        let db = Db::open(&path).unwrap();
        db.ensure_torrent("a", "a").unwrap();
        db.run("DROP TABLE tvs", []).unwrap();
        assert!(Db::open(&path).unwrap().active_tv().unwrap().profile.dolby_vision);
    }
}
