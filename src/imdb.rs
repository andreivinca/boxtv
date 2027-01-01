//! Notele IMDb, din fișierele publice pentru uz personal. Căutarea se face local: titlurile nu pleacă nicăieri.
//! Fișierele se citesc din mers și nu se păstrează pe disc.
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::sync::mpsc::{Receiver, RecvTimeoutError, sync_channel};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use flate2::read::MultiGzDecoder;
use rusqlite::params;

use crate::db::{Db, now};

/// Sezonul și episodul cu care ținem nota întregului titlu.
pub const WHOLE: (i64, i64) = (-1, -1);

/// Titlul căutat; anul e 0 dacă nu se știe.
type Title = (String, String, i64);
type Episode = (i64, i64);

#[derive(Debug, Clone)]
struct Saved {
    id: String,
    refresh: bool,
}

/// Bucățile descărcate de un fir separat, ca oprirea și conexiunile blocate să nu țină pe loc procesarea.
struct Download {
    parts: Receiver<io::Result<Vec<u8>>>,
    part: io::Cursor<Vec<u8>>,
    stop: fn() -> bool,
}

impl Read for Download {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let mut waited = 0;
        loop {
            let n = self.part.read(out)?;
            if n > 0 || out.is_empty() {
                return Ok(n);
            }
            match self.parts.recv_timeout(Duration::from_secs(1)) {
                Ok(part) => self.part = io::Cursor::new(part?),
                Err(RecvTimeoutError::Disconnected) => return Ok(0),
                Err(RecvTimeoutError::Timeout) if (self.stop)() => return Err(io::Error::other("Oprit")),
                Err(RecvTimeoutError::Timeout) if waited >= 60 => return Err(io::ErrorKind::TimedOut.into()),
                Err(RecvTimeoutError::Timeout) => waited += 1,
            }
        }
    }
}

fn open(url: &str) -> Result<Box<dyn Read + Send>> {
    if let Some(path) = url.strip_prefix("file://") {
        return Ok(Box::new(File::open(path)?));
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_recv_body(Some(Duration::from_secs(3600)))
        .build()
        .into();
    Ok(Box::new(agent.get(url).call()?.into_body().into_reader()))
}

fn download(url: String, stop: fn() -> bool) -> Download {
    let (send, parts) = sync_channel(8);
    thread::spawn(move || {
        let mut body = match open(&url) {
            Ok(body) => body,
            Err(e) => return drop(send.send(Err(io::Error::other(format!("{e:#}"))))),
        };
        loop {
            let mut part = vec![0; 1 << 16];
            let read = body.read(&mut part);
            let more = matches!(read, Ok(n) if n > 0);
            // Se oprește la sfârșit, la eroare sau când nu mai ascultă nimeni.
            let sent = match read {
                Ok(0) => return,
                Ok(n) => {
                    part.truncate(n);
                    send.send(Ok(part))
                }
                Err(e) => send.send(Err(e)),
            };
            if !more || sent.is_err() {
                return;
            }
        }
    });
    Download { parts, part: io::Cursor::default(), stop }
}

/// Trece prin rândurile unui fișier, împărțite pe coloane.
fn scan(base: &str, file: &str, stop: fn() -> bool, mut row: impl FnMut(&[&str])) -> Result<()> {
    let url = format!("{}/title.{file}.tsv.gz", base.trim_end_matches('/'));
    let mut reader = BufReader::with_capacity(1 << 18, MultiGzDecoder::new(download(url, stop)));
    let (mut line, mut n) = (String::new(), 0u64);
    while reader.read_line(&mut line).with_context(|| format!("Fișierul title.{file} de la IMDb nu a putut fi descărcat"))? > 0 {
        n += 1;
        if n % 4096 == 0 && stop() {
            bail!("Oprit");
        }
        if n > 1 {
            row(&line.trim_end_matches('\n').split('\t').collect::<Vec<_>>());
        }
        line.clear();
    }
    ensure!(n > 1, "Fișierul title.{file} de la IMDb este gol");
    Ok(())
}

/// Forma comparabilă a unui titlu: numele de fișiere pierd punctuația și de obicei diacriticele.
fn plain(title: &str) -> String {
    let mut out = String::with_capacity(title.len());
    for c in title.chars().flat_map(char::to_lowercase) {
        match c {
            '&' => out.push_str("and"),
            'à'..='å' | 'ă' | 'ā' | 'ą' => out.push('a'),
            'è'..='ë' | 'ē' | 'ę' | 'ě' => out.push('e'),
            'ì'..='ï' | 'ī' => out.push('i'),
            'ò'..='ö' | 'ø' | 'ō' | 'ő' => out.push('o'),
            'ù'..='ü' | 'ū' | 'ů' | 'ű' => out.push('u'),
            'ç' | 'ć' | 'č' => out.push('c'),
            'ñ' | 'ń' | 'ň' => out.push('n'),
            'ș' | 'ş' | 'š' | 'ś' => out.push('s'),
            'ț' | 'ţ' | 'ť' => out.push('t'),
            'ž' | 'ź' | 'ż' => out.push('z'),
            'ý' => out.push('y'),
            'ł' => out.push('l'),
            'æ' => out.push_str("ae"),
            'ß' => out.push_str("ss"),
            c if c.is_alphanumeric() => out.push(c),
            _ => {}
        }
    }
    out
}

fn same_kind(kind: &str, imdb: &str) -> bool {
    match kind {
        "serial" => matches!(imdb, "tvSeries" | "tvMiniSeries"),
        _ => matches!(imdb, "movie" | "tvMovie" | "video" | "tvSpecial" | "short" | "tvShort"),
    }
}

/// Titlurile din bibliotecă, fiecare cu episoadele lui și cu titlul însuși.
fn wanted(db: &Db) -> Result<HashMap<Title, HashSet<Episode>>> {
    let mut all: HashMap<Title, HashSet<Episode>> = HashMap::new();
    for m in db.list("WHERE state<>'deleted'", [])? {
        let film = m.kind == "film";
        let parts = all.entry((m.kind, m.title, if film { m.year.unwrap_or(0) } else { 0 })).or_default();
        parts.insert(WHOLE);
        if !film {
            parts.insert((m.season, m.episode));
        }
    }
    Ok(all)
}

/// Caută notele care lipsesc sau au fost cerute din nou. Fără nimic de făcut, nu descarcă nimic.
pub fn update(db: &Db, base: &str, stop: fn() -> bool) -> Result<()> {
    let wanted = wanted(db)?;
    let mut saved: HashMap<(Title, Episode), Saved> = HashMap::new();
    for (kind, title, year, season, episode, id, refresh) in db.ratings()? {
        saved.insert(((kind, title, year), (season, episode)), Saved { id, refresh });
    }
    let get = |t: &Title, e: Episode| saved.get(&(t.clone(), e));
    // Titlurile la care avem de lucru.
    let work: Vec<(&Title, &HashSet<Episode>)> =
        wanted.iter().filter(|(t, parts)| parts.iter().any(|e| get(t, *e).is_none_or(|s| s.refresh))).collect();
    if work.is_empty() {
        return Ok(());
    }

    // 1. Identificatorul titlului: cel știut sau toți candidații cu același nume.
    let mut candidates: HashMap<&Title, Vec<(String, i64)>> = HashMap::new();
    let mut search: HashMap<String, Vec<&Title>> = HashMap::new();
    for (t, _) in &work {
        match get(t, WHOLE).filter(|s| !s.id.is_empty()) {
            Some(s) => { candidates.insert(t, vec![(s.id.clone(), 0)]); }
            None => search.entry(plain(&t.1)).or_default().push(t),
        }
    }
    if !search.is_empty() {
        scan(base, "basics", stop, |c| {
            let [id, kind, primary, original, _, start, ..] = c else { return };
            if !same_kind("serial", kind) && !same_kind("film", kind) {
                return;
            }
            let (a, b) = (plain(primary), plain(original));
            let hits = search.get(&a).into_iter().chain(search.get(&b).filter(|_| a != b)).flatten();
            let start: i64 = start.parse().unwrap_or(0);
            for t in hits.filter(|t| same_kind(&t.0, kind)) {
                // Anul din numele torrentului poate diferi cu unu de cel de pe IMDb.
                let off = if t.2 == 0 { 0 } else { (start - t.2).abs() };
                if off <= 1 {
                    candidates.entry(t).or_default().push((id.to_string(), off));
                }
            }
        })?;
    }

    // 2. Episoadele serialelor candidate, dacă ne lipsește vreunul.
    let mut shows: HashMap<&str, Vec<&HashSet<Episode>>> = HashMap::new();
    for (t, parts) in &work {
        if t.0 == "serial" && parts.iter().any(|e| get(t, *e).is_none_or(|s| s.id.is_empty())) {
            for (id, _) in candidates.get(t).into_iter().flatten() {
                shows.entry(id).or_default().push(parts);
            }
        }
    }
    let mut episodes: HashMap<(String, Episode), String> = HashMap::new();
    if !shows.is_empty() {
        scan(base, "episode", stop, |c| {
            let [id, parent, season, episode] = c else { return };
            let Some(parts) = shows.get(parent) else { return };
            let (Ok(s), Ok(e)) = (season.parse(), episode.parse()) else { return };
            if parts.iter().any(|p| p.contains(&(s, e))) {
                episodes.insert((parent.to_string(), (s, e)), id.to_string());
            }
        })?;
    }

    // 3. Notele tuturor identificatorilor găsiți.
    let mut notes: HashMap<String, Option<(f64, i64)>> = HashMap::new();
    let known = work.iter().flat_map(|(t, parts)| parts.iter().filter_map(|e| get(t, *e))).map(|s| s.id.clone());
    for id in candidates.values().flatten().map(|c| c.0.clone()).chain(episodes.values().cloned()).chain(known) {
        notes.insert(id, None);
    }
    scan(base, "ratings", stop, |c| {
        if let [id, rating, votes] = c
            && let Some(slot) = notes.get_mut(*id)
        {
            *slot = rating.parse().ok().zip(votes.parse().ok());
        }
    })?;

    for (t, parts) in work {
        let votes = |id: &str| notes.get(id).copied().flatten().map_or(0, |n| n.1);
        // Întâi anul exact, apoi titlul cu cele mai multe voturi.
        let best = candidates.get(t).into_iter().flatten().max_by_key(|(id, off)| (-off, votes(id))).map(|c| c.0.clone());
        for e in parts {
            let old = get(t, *e).map(|s| s.id.clone()).filter(|id| !id.is_empty());
            let id = if *e == WHOLE { best.clone() } else { old.or_else(|| episodes.get(&(best.clone()?, *e)).cloned()) };
            let id = id.unwrap_or_default();
            let note = notes.get(&id).copied().flatten();
            db.run(
                "INSERT OR REPLACE INTO imdb(kind,title,year,season,episode,id,rating,votes,refresh,at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,0,?9)",
                params![t.0, t.1, t.2, e.0, e.1, id, note.map(|n| n.0), note.map_or(0, |n| n.1), now()],
            )?;
        }
        println!("Nota IMDb pentru {}: {}", t.1, best.as_deref().unwrap_or("titlul nu a fost găsit"));
    }
    // Notele titlurilor scoase sau redenumite.
    for ((t, e), _) in saved.iter().filter(|((t, e), _)| !wanted.get(t).is_some_and(|p| p.contains(e))) {
        db.run("DELETE FROM imdb WHERE kind=?1 AND title=?2 AND year=?3 AND season=?4 AND episode=?5", params![t.0, t.1, t.2, e.0, e.1])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Media;
    use std::io::Write;

    fn gz(dir: &std::path::Path, file: &str, rows: &[&str]) {
        let out = std::fs::File::create(dir.join(format!("title.{file}.tsv.gz"))).unwrap();
        let mut out = flate2::write::GzEncoder::new(out, flate2::Compression::fast());
        out.write_all(format!("antet\n{}\n", rows.join("\n")).as_bytes()).unwrap();
        out.finish().unwrap();
    }

    #[test]
    fn plain_titles() {
        assert_eq!(plain("Spider-Man: No Way Home"), plain("Spider Man No Way Home"));
        assert_eq!(plain("Amélie & Co."), plain("Amelie and Co"));
    }

    #[test]
    fn finds_ratings_once_and_on_request() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("x.db")).unwrap();
        let add = |i, kind: &str, title: &str, year, episode| {
            let m = Media { hash: "h".into(), file_index: i, kind: kind.into(), title: title.into(), year, season: i64::from(kind == "serial"),
                            episode, state: "new".into(), ..Default::default() };
            db.insert(&m).unwrap();
        };
        add(0, "serial", "Show", None, 1);
        add(1, "serial", "Show", None, 2);
        add(2, "film", "Some Movie", Some(2020), 0);
        add(3, "film", "Necunoscut", None, 0);
        gz(dir.path(), "basics", &[
            "tt1\ttvSeries\tShow\tShow\t0\t1990\t\\N\t\\N\tDrama", "tt2\ttvSeries\tShow\tShow\t0\t2020\t\\N\t\\N\tDrama",
            "tt3\tmovie\tShow\tShow\t0\t2020\t\\N\t\\N\tDrama", "tt4\tmovie\tSome Movie\tX\t0\t2020\t\\N\t\\N\tDrama",
            "tt5\tmovie\tY\tSome: Movie\t0\t2021\t\\N\t\\N\tDrama", "tt6\tmovie\tSome Movie\tX\t0\t1980\t\\N\t\\N\tDrama",
        ]);
        gz(dir.path(), "episode", &["tt11\ttt1\t1\t1", "tt21\ttt2\t1\t1", "tt23\ttt2\t1\t3"]);
        let ratings = |x: &str| gz(dir.path(), "ratings", &["tt1\t5.0\t10", "tt2\t8.1\t900", "tt3\t2.0\t9999", &format!("tt21\t{x}\t50"), "tt4\t7.0\t5", "tt5\t9.0\t500", "tt6\t9.9\t9000"]);
        ratings("8.5");
        let base = format!("file://{}", dir.path().display());
        update(&db, &base, || false).unwrap();
        let seen = || db.list("ORDER BY file_index", []).unwrap().iter().map(|m| m.imdb).collect::<Vec<_>>();
        assert_eq!(seen(), [Some(8.5), None, Some(7.0), None]);
        assert_eq!(db.show_ratings().unwrap()["Show"], 8.1);

        // A doua oară nu mai citește nimic, nici pentru titlurile negăsite.
        ratings("9.5");
        update(&db, "file:///nimic", || false).unwrap();
        assert_eq!(seen()[0], Some(8.5));
        // La cerere se citesc doar notele; titlul e deja identificat.
        std::fs::remove_file(dir.path().join("title.basics.tsv.gz")).unwrap();
        let id = db.list("WHERE file_index=0", []).unwrap()[0].id;
        assert!(db.refresh_rating(id).unwrap());
        assert!(update(&db, "file:///nimic", || false).is_err());
        assert_eq!(seen()[0], Some(8.5));
        update(&db, &base, || false).unwrap();
        assert_eq!(seen()[0], Some(9.5));
    }
}
