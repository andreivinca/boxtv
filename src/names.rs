//! Din numele de release în titlu, sezon, episod și calea din bibliotecă.
use std::path::{Component, Path};
use std::sync::LazyLock;

use regex::Regex;

use crate::db::Media;

const VIDEO: &[&str] = &["mkv", "mp4", "m4v", "avi", "ts", "m2ts", "mov", "webm", "wmv"];

macro_rules! re {
    ($name:ident, $pattern:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($pattern).unwrap());
    };
}
re!(EPISODE, r"(?i)^(.*?)(?:^|[^a-z0-9])S(\d{1,2})[\s._-]?E(\d{1,3})(?:-?E(\d{1,3})|-(\d{2})(?:[\s._]|$))?(.*)$");
re!(EPISODE_X, r"(?i)^(.*?)[\s._\-\[(]+(\d{1,2})x(\d{2,3})([^a-z0-9].*)?$");
re!(
    QUALITY,
    r"(?i)(?:^|[\s._\-\[(])(?:repack\d?|proper|internal|limited|extended|unrated|remastered|2160p|1080[pi]|720p|576p|480p|4k|uhd|web[\s._-](?:x|h[\s.]?)26[45]|web[-.]?dl|web-?rip|blu-?ray|bdrip|brrip|hdtv|dvdrip|remux|hdr\d*|dovi|dv|x26[45]|h[\s.]?26[45]|hevc|avc|av1|xvid|amzn|nf|atvp|dsnp|hmax|multi)(?:$|[\s._\-\])])"
);
re!(SEASON_PACK, r"(?i)[\s._-]+(?:S\d{1,2}|season|sezonul)(?:[^a-z]|e\d|$)");
re!(SAMPLE, r"(?i)\bsample\b");
re!(DIGITS, r"\d+");

/// Cale relativă fără `..`; numele vin din torrente, deci nu sunt de încredere.
pub fn is_relative(path: &str) -> bool {
    !path.is_empty() && Path::new(path).components().all(|c| matches!(c, Component::Normal(_)))
}

fn stem(path: &str) -> String {
    Path::new(path).file_stem().unwrap_or_default().to_string_lossy().into()
}

pub fn is_video(path: &str) -> bool {
    let ext = Path::new(path).extension().unwrap_or_default().to_string_lossy().to_lowercase();
    is_relative(path)
        && VIDEO.contains(&ext.as_str())
        && !SAMPLE.is_match(&stem(path))
        && !path.split('/').any(|p| p.eq_ignore_ascii_case("sample"))
}

fn squeeze(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clean(text: &str) -> String {
    let text = if text.trim().contains(' ') { text.into() } else { text.replace('.', " ") };
    squeeze(&text.replace('_', " ")).trim_matches(|c| " -–.[](){}".contains(c)).into()
}

fn before_quality(text: &str) -> &str {
    QUALITY.find(text).map_or(text, |m| &text[..m.start()])
}

fn title_year(text: &str) -> (String, Option<i64>) {
    let text = before_quality(text);
    let edge = |c: Option<char>| c.is_none_or(|c| c.is_whitespace() || "._()[]".contains(c));
    // Un an la început face parte din titlu (ex. „1917”).
    let year = DIGITS
        .find_iter(text)
        .filter(|m| m.len() == 4 && (m.as_str().starts_with("19") || m.as_str().starts_with("20")))
        .filter(|m| edge(text[..m.start()].chars().last()) && edge(text[m.end()..].chars().next()))
        .filter(|m| !clean(&text[..m.start()]).is_empty())
        .last();
    match year {
        Some(m) => (clean(&text[..m.start()]), m.as_str().parse().ok()),
        None => (clean(text), None),
    }
}

/// Completează doar câmpurile care descriu titlul.
pub fn parse(path: &str, torrent: &str) -> Media {
    let stem = stem(path);
    let number = |m: Option<regex::Match>| m.and_then(|m| m.as_str().parse::<i64>().ok());
    let unknown = |t: String| if t.is_empty() { "Necunoscut".to_string() } else { t };
    let found = EPISODE
        .captures(&stem)
        .filter(|c| c.get(5).is_some() || !c[6].starts_with(|x: char| x.is_ascii_digit()))
        .map(|c| (c[1].to_string(), number(c.get(2)), number(c.get(3)), number(c.get(4).or(c.get(5))), c[6].to_string()))
        .or_else(|| {
            let c = EPISODE_X.captures(&stem)?;
            let rest = c.get(4).map_or("", |m| m.as_str()).to_string();
            Some((c[1].to_string(), number(c.get(2)), number(c.get(3)), None, rest))
        });
    if let Some((before, season, episode, episode_end, rest)) = found {
        let (mut title, mut year) = title_year(&before);
        if title.is_empty() {
            (title, year) = title_year(SEASON_PACK.split(torrent).next().unwrap_or(""));
        }
        return Media {
            kind: "serial".into(),
            title: unknown(title),
            year,
            season: season.unwrap_or(0),
            episode: episode.unwrap_or(0),
            episode_end,
            ep_title: clean(before_quality(&rest)),
            ..Default::default()
        };
    }
    let (title, year) = title_year(&stem);
    let title = if title.is_empty() { clean(&stem) } else { title };
    Media { kind: "film".into(), title: unknown(title), year, ..Default::default() }
}

/// Un singur segment de cale, sigur și pe discurile folosite de Windows.
fn safe(text: &str, limit: usize) -> String {
    let text: String =
        text.chars().map(|c| if c.is_control() || "/\\:*?\"<>|".contains(c) { ' ' } else { c }).collect();
    let text = squeeze(&text);
    let text = text.trim_matches([' ', '.']);
    let text = text[..text.floor_char_boundary(limit)].trim_end_matches([' ', '.']);
    if text.is_empty() { "Necunoscut".into() } else { text.into() }
}

fn year(m: &Media) -> String {
    m.year.map_or(String::new(), |y| format!(" ({y})"))
}

pub fn code(m: &Media) -> String {
    format!("E{:02}", m.episode) + &m.episode_end.map_or(String::new(), |e| format!("-E{e:02}"))
}

pub fn label(m: &Media) -> String {
    if m.kind == "film" { m.title.clone() + &year(m) } else { format!("{} S{:02}{}", m.title, m.season, code(m)) }
}

/// Titlul afișat de televizor: „Silo S01E02 - Holstons Pick · IMDb 8,1”.
pub fn tv_title(m: &Media) -> String {
    let mut text = label(m);
    if m.kind != "film" && !m.ep_title.trim().is_empty() {
        text += &format!(" - {}", m.ep_title.trim());
    }
    if let Some(rating) = m.imdb {
        text += &format!(" · IMDb {rating:.1}").replace('.', ",");
    }
    text
}

/// Calea MP4 relativă la bibliotecă.
pub fn target(m: &Media) -> String {
    let title = safe(&m.title, 120) + &year(m);
    if m.kind == "film" {
        return format!("Filme/{title}/{title}.mp4");
    }
    let name = if m.ep_title.trim().is_empty() { code(m) } else { format!("{} - {}", code(m), safe(&m.ep_title, 150)) };
    format!("Seriale/{title}/Sezonul {:02}/{name}.mp4", m.season)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_names() {
        for (name, expected) in [
            ("Silo.S03E01.Who.Are.You.REPACK.2160p.ATVP.WEB-DL.mkv", "Seriale/Silo/Sezonul 03/E01 - Who Are You.mp4"),
            ("Silo.S03E02.It’s.All.Good.REPACK.2160p.mkv", "Seriale/Silo/Sezonul 03/E02 - It’s All Good.mp4"),
            ("Silo.S03E03.A.Dark.Web.REPACK.2160p.WEB-DL.mkv", "Seriale/Silo/Sezonul 03/E03 - A Dark Web.mp4"),
            ("Show.S01E02.WEB.x264.mkv", "Seriale/Show/Sezonul 01/E02.mp4"),
            ("Show_S01E02_720p.mkv", "Seriale/Show/Sezonul 01/E02.mp4"),
            ("Show.S01E02-720p.mkv", "Seriale/Show/Sezonul 01/E02.mp4"),
            ("Show.S01E01E02.Pilot.1080p.mkv", "Seriale/Show/Sezonul 01/E01-E02 - Pilot.mp4"),
            ("Show.S01E01-02.1080p.mkv", "Seriale/Show/Sezonul 01/E01-E02.mp4"),
            ("Show 1x03 Name.mkv", "Seriale/Show/Sezonul 01/E03 - Name.mp4"),
            ("Doctor.Who.2005.S01E02.mkv", "Seriale/Doctor Who (2005)/Sezonul 01/E02.mp4"),
            ("Blade.Runner.2049.2017.2160p.UHD.mkv", "Filme/Blade Runner 2049 (2017)/Blade Runner 2049 (2017).mp4"),
            ("1917.2019.1080p.mkv", "Filme/1917 (2019)/1917 (2019).mp4"),
            ("Movie (1999) [1080p].mkv", "Filme/Movie (1999)/Movie (1999).mp4"),
        ] {
            assert_eq!(target(&parse(name, name)), expected);
        }
        assert_eq!(parse("Dir/S02E05.mkv", "My.Show.S02.1080p").title, "My Show");
    }

    #[test]
    fn titles_on_tv() {
        let show = Media { imdb: Some(8.1), ..parse("Silo.S01E02.Holstons.Pick.2160p.mkv", "") };
        assert_eq!(tv_title(&show), "Silo S01E02 - Holstons Pick · IMDb 8,1");
        assert_eq!(tv_title(&parse("Show.S01E02.mkv", "")), "Show S01E02");
        assert_eq!(tv_title(&Media { imdb: Some(7.0), ..parse("Dr. No (1962).mkv", "") }), "Dr. No (1962) · IMDb 7,0");
    }

    #[test]
    fn hostile_names() {
        let m = Media { title: "../../etc/pass\0wd".into(), ..parse("a.mkv", "a") };
        assert!(is_relative(&target(&m)));
        for bad in ["../x.mkv", "/x.mkv", "Sample/x.mkv", "x-sample.mkv", "x.mkv.part", "a/../x.mkv"] {
            assert!(!is_video(bad), "{bad}");
        }
        assert!(is_video("A/b.MKV"));
    }
}
