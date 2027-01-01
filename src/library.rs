//! Operații pe fișiere în biblioteca TV. Originalele nu sunt atinse niciodată aici.
use std::ffi::CString;
use std::fs::{self, File};
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use rusqlite::params;

use crate::db::{Db, Media, now};
use crate::transmission::Torrent;
use crate::{config::Config, names};

pub fn has_copy(m: &Media) -> bool {
    m.target.is_some() && matches!(m.state.as_str(), "indexing" | "ready" | "attention")
}

/// Web și worker nu publică, mută sau șterg în același timp. Se eliberează la drop.
pub fn lock(cfg: &Config) -> Result<File> {
    fs::create_dir_all(&cfg.work)?;
    let file = File::create(cfg.work.join("boxtv-library.lock"))?;
    file.lock()?;
    Ok(file)
}

pub fn resolve(cfg: &Config, target: &str) -> Result<PathBuf> {
    ensure!(names::is_relative(target), "Cale invalidă în bibliotecă");
    fs::create_dir_all(&cfg.library)?;
    let path = cfg.library.join(target);
    // Un symlink din bibliotecă nu trebuie să ne scoată în afara ei.
    let existing = path.ancestors().find(|p| p.exists()).unwrap_or(&cfg.library).canonicalize()?;
    ensure!(existing.starts_with(&cfg.library), "Cale invalidă în bibliotecă");
    Ok(path)
}

pub fn srt(video: &Path) -> PathBuf {
    video.with_extension("srt")
}

/// Titlul scris de versiunile vechi lângă film; acum îl trimite direct serverul DLNA.
fn nfo(video: &Path) -> PathBuf {
    video.with_extension("nfo")
}

/// Dosarele în care pot fi fișierele torrentului. În `incomplete` sunt descărcările începute cu BoxTV 0.0.2 sau mai vechi.
fn roots(cfg: &Config, t: &Torrent) -> Vec<PathBuf> {
    let own = Path::new(&t.download_dir).strip_prefix(&cfg.rpc_root).ok().map(|p| cfg.downloads.join(p));
    own.into_iter().chain([cfg.downloads.clone(), cfg.downloads.join("incomplete")]).collect()
}

/// Fișierul original complet; cât se descarcă, numele lui se termină în `.part`.
pub fn source(cfg: &Config, t: &Torrent, rel: &str, size: i64) -> Option<PathBuf> {
    if !names::is_relative(rel) {
        return None;
    }
    roots(cfg, t).iter().map(|root| root.join(rel)).find(|p| {
        p.canonicalize().is_ok_and(|real| real == *p)
            && p.starts_with(&cfg.downloads)
            && !p.starts_with(&cfg.library)
            && p.metadata().is_ok_and(|m| m.is_file() && m.len() as i64 == size)
    })
}

/// Publică subtitrarea, apoi video. `hard_link` nu suprascrie niciodată un fișier existent.
pub fn place(cfg: &Config, video: &Path, subtitle: Option<&Path>, target: &str) -> Result<()> {
    let path = resolve(cfg, target)?;
    if path.exists() || srt(&path).exists() {
        bail!("Există deja un fișier la {target}. Corectează titlul sau mută fișierul existent.");
    }
    fs::create_dir_all(path.parent().context("Cale invalidă")?)?;
    if let Some(s) = subtitle {
        fs::hard_link(s, srt(&path)).context("Nu pot publica subtitrarea")?;
    }
    if let Err(e) = fs::hard_link(video, &path) {
        if subtitle.is_some() {
            fs::remove_file(srt(&path))?;
        }
        return Err(e).context("Nu pot publica fișierul video");
    }
    Ok(())
}

fn unlink(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e).context("Nu pot șterge copia"),
        _ => Ok(()),
    }
}

fn remove(cfg: &Config, target: &str) -> Result<()> {
    let path = resolve(cfg, target)?;
    unlink(&path)?;
    unlink(&srt(&path))?;
    unlink(&nfo(&path))?;
    // remove_dir șterge doar dosare goale.
    for dir in path.ancestors().skip(1).take_while(|d| *d != cfg.library) {
        if fs::remove_dir(dir).is_err() {
            break;
        }
    }
    Ok(())
}

pub fn delete_copy(cfg: &Config, db: &Db, id: i64) -> Result<()> {
    let _lock = lock(cfg)?;
    let m = db.get(id)?.filter(has_copy).context("Titlul nu are o copie pentru TV")?;
    remove(cfg, m.target.as_deref().unwrap_or_default())?;
    db.clear_copy(id, "deleted", "")
}

/// Mută copia publicată la calea care corespunde titlului curent.
pub fn relocate(cfg: &Config, db: &Db, id: i64) -> Result<()> {
    let _lock = lock(cfg)?;
    let Some(m) = db.get(id)?.filter(has_copy) else { return Ok(()) };
    let (old, new) = (m.target.clone().unwrap_or_default(), names::target(&m));
    if old == new {
        return Ok(());
    }
    let path = resolve(cfg, &old)?;
    ensure!(path.is_file(), "Copia TV nu mai există pe disc");
    let subtitle = srt(&path);
    ensure!(!resolve(cfg, &new)?.exists(), "Există deja un fișier la {new}. Corectează titlul sau mută fișierul existent.");
    place(cfg, &path, subtitle.is_file().then_some(subtitle.as_path()), &new)?;
    db.run(
        "UPDATE media SET target=?2, state='indexing', tv_path='', note='', updated_at=?3 WHERE id=?1",
        params![id, new, now()],
    )?;
    remove(cfg, &old)
}

/// Octeți care mai trebuie alocați pentru descărcări; fișierele `.part` pot fi rarefiate.
pub fn pending(cfg: &Config, torrents: &[Torrent]) -> i64 {
    let allocated = |roots: &[PathBuf], name: &str| {
        roots
            .iter()
            .flat_map(|root| [root.join(format!("{name}.part")), root.join(name)])
            .find_map(|p| p.metadata().ok())
            .map_or(0, |m| m.blocks() as i64 * 512)
    };
    torrents
        .iter()
        .map(|t| {
            let roots = roots(cfg, t);
            let missing = t.files.iter().zip(&t.file_stats).filter(|(f, s)| s.wanted && f.done < f.length);
            missing.map(|(f, _)| (f.length - allocated(&roots, &f.name)).max(0)).sum::<i64>()
        })
        .sum()
}

/// (liber, total) în octeți.
pub fn disk(path: &Path) -> Result<(i64, i64)> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: calea e un CString valid, iar structura aparține acestui cadru.
    if unsafe { libc::statvfs(path.as_ptr(), &mut s) } != 0 {
        return Err(std::io::Error::last_os_error()).context("Nu pot citi spațiul liber");
    }
    Ok(((s.f_bavail * s.f_frsize) as i64, (s.f_blocks * s.f_frsize) as i64))
}
