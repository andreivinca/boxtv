//! FFprobe și FFmpeg: alegerea pistelor, conversia și verificarea.
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::Stdio;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::managed;
use crate::tv::{self, Profile};

#[derive(Serialize)]
pub struct Language {
    pub code: &'static str,
    pub name: &'static str,
    #[serde(skip)]
    tags: &'static [&'static str],
}

const fn lang(code: &'static str, name: &'static str, tags: &'static [&'static str]) -> Language {
    Language { code, name, tags }
}

pub const LANGUAGES: &[Language] = &[
    lang("eng", "Engleză", &["eng", "en"]),
    lang("rum", "Română", &["rum", "ron", "ro"]),
    lang("fre", "Franceză", &["fre", "fra", "fr"]),
    lang("ger", "Germană", &["ger", "deu", "de"]),
    lang("spa", "Spaniolă", &["spa", "es"]),
    lang("ita", "Italiană", &["ita", "it"]),
    lang("hun", "Maghiară", &["hun", "hu"]),
    lang("none", "Fără subtitrare", &[]),
];

pub fn language(code: &str) -> Option<&'static Language> {
    LANGUAGES.iter().find(|l| l.code == code)
}

/// Numele românești ale limbilor, după codurile ISO 639 din fișiere.
const NAMES: &[(&[&str], &str)] = &[
    (&["eng", "en"], "Engleză"),
    (&["rum", "ron", "ro"], "Română"),
    (&["fre", "fra", "fr"], "Franceză"),
    (&["ger", "deu", "de"], "Germană"),
    (&["spa", "es"], "Spaniolă"),
    (&["ita", "it"], "Italiană"),
    (&["hun", "hu"], "Maghiară"),
    (&["ara", "ar"], "Arabă"),
    (&["bul", "bg"], "Bulgară"),
    (&["chi", "zho", "zh"], "Chineză"),
    (&["yue"], "Cantoneză"),
    (&["cze", "ces", "cs"], "Cehă"),
    (&["dan", "da"], "Daneză"),
    (&["gre", "ell", "el"], "Greacă"),
    (&["est", "et"], "Estonă"),
    (&["fin", "fi"], "Finlandeză"),
    (&["heb", "he"], "Ebraică"),
    (&["hin", "hi"], "Hindi"),
    (&["hrv", "hr"], "Croată"),
    (&["srp", "sr"], "Sârbă"),
    (&["bos", "bs"], "Bosniacă"),
    (&["mac", "mkd", "mk"], "Macedoneană"),
    (&["alb", "sqi", "sq"], "Albaneză"),
    (&["ind", "id"], "Indoneziană"),
    (&["ice", "isl", "is"], "Islandeză"),
    (&["jpn", "ja"], "Japoneză"),
    (&["kor", "ko"], "Coreeană"),
    (&["lit", "lt"], "Lituaniană"),
    (&["lav", "lv"], "Letonă"),
    (&["may", "msa", "ms"], "Malaeză"),
    (&["dut", "nld", "nl"], "Neerlandeză"),
    (&["nor", "nob", "nno", "no", "nb", "nn"], "Norvegiană"),
    (&["pol", "pl"], "Poloneză"),
    (&["por", "pt"], "Portugheză"),
    (&["rus", "ru"], "Rusă"),
    (&["slo", "slk", "sk"], "Slovacă"),
    (&["slv", "sl"], "Slovenă"),
    (&["swe", "sv"], "Suedeză"),
    (&["tam", "ta"], "Tamilă"),
    (&["tel", "te"], "Telugu"),
    (&["mal", "ml"], "Malayalam"),
    (&["kan", "kn"], "Kannada"),
    (&["ben", "bn"], "Bengaleză"),
    (&["tha", "th"], "Thailandeză"),
    (&["tur", "tr"], "Turcă"),
    (&["ukr", "uk"], "Ucraineană"),
    (&["vie", "vi"], "Vietnameză"),
    (&["per", "fas", "fa"], "Persană"),
    (&["urd", "ur"], "Urdu"),
    (&["fil", "tl"], "Filipineză"),
    (&["cat", "ca"], "Catalană"),
    (&["baq", "eus", "eu"], "Bască"),
    (&["glg", "gl"], "Galiciană"),
    (&["geo", "kat", "ka"], "Georgiană"),
    (&["arm", "hye", "hy"], "Armeană"),
    (&["aze", "az"], "Azeră"),
    (&["kaz", "kk"], "Kazahă"),
];

pub fn language_name(code: &str) -> String {
    match NAMES.iter().find(|(codes, _)| codes.contains(&code)) {
        Some((_, name)) => (*name).into(),
        None if matches!(code, "" | "und") => "Limbă nespecificată".into(),
        None => code.into(),
    }
}

/// Precizarea unei piste („SDH”, „Chinese (Simplified)”), pe scurt și în română.
fn variant(title: &str) -> String {
    let short = title.rsplit_once('(').map_or(title, |(_, v)| v.trim_end_matches(')')).trim();
    let known = [
        ("Simplified", "simplificată"), ("Traditional", "tradițională"), ("Latin America", "America Latină"),
        ("Latin American", "America Latină"), ("Spain", "Spania"), ("European", "europeană"), ("France", "Franța"),
        ("Brazil", "Brazilia"), ("Brazilian", "Brazilia"), ("Portugal", "Portugalia"), ("Forced", "forțată"),
    ];
    let text = known.iter().find(|(en, _)| en.eq_ignore_ascii_case(short)).map_or(short, |(_, ro)| ro);
    if title.starts_with("Cantonese") { format!("cantoneză {text}").trim_end_matches(" Cantonese").into() } else { text.into() }
}

/// Lista păstrată în bază: câte o linie „cod|titlul pistei”, în ordinea din fișier.
pub fn describe<'a>(subs: impl IntoIterator<Item = &'a Stream>) -> String {
    let line = |s: &Stream| {
        let title = ["title", "name"].iter().find_map(|k| s.tags.get(*k)).map_or("", |t| t.trim());
        let title = if title.is_empty() && s.sdh() { "SDH" } else { title };
        format!("{}|{}", s.lang(), title.replace(['\n', '|'], " "))
    };
    subs.into_iter().map(line).collect::<Vec<_>>().join("\n")
}

/// Subtitrările text și durata unei copii deja publicate.
pub fn describe_file(path: &Path) -> Result<(String, i64)> {
    let info = probe(path)?;
    Ok((describe(info.of("subtitle").filter(|s| s.text())), info.duration()?.round() as i64))
}

/// Limbile din listă cu precizările lor: întâi cea implicită, engleza și româna, apoi alfabetic.
pub fn sub_groups(list: &str) -> Vec<(String, String)> {
    let mut groups: Vec<(String, Vec<String>)> = vec![];
    for line in list.lines() {
        let (code, title) = line.split_once('|').unwrap_or((line, ""));
        let name = language_name(code);
        let detail = variant(title);
        // Un titlu care doar repetă limba nu spune nimic în plus.
        let plain = detail.eq_ignore_ascii_case(&name) || (!title.contains('(') && title != "SDH" && detail == title && title.split_whitespace().count() == 1);
        let at = groups.iter().position(|g| g.0 == name).unwrap_or_else(|| { groups.push((name, vec![])); groups.len() - 1 });
        if !detail.is_empty() && !plain && !groups[at].1.contains(&detail) {
            groups[at].1.push(detail);
        }
    }
    let first = groups.first().map(|g| g.0.clone());
    let sort = |n: &str| n.to_lowercase().replace(['ă', 'â'], "a").replace('î', "i").replace('ș', "s").replace('ț', "t");
    groups.sort_by_cached_key(|g| (Some(&g.0) != first.as_ref(), g.0 != "Engleză", g.0 != "Română", sort(&g.0)));
    groups.into_iter().map(|(name, details)| (name, details.join(", "))).collect()
}

const TEXT_SUBS: &[&str] = &["subrip", "ass", "ssa", "webvtt", "mov_text"];

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Stream {
    pub index: i64,
    pub codec_type: String,
    pub codec_name: String,
    pub codec_tag_string: String,
    pub pix_fmt: String,
    pub width: usize,
    pub height: usize,
    pub color_transfer: String,
    pub channels: i64,
    pub sample_rate: String,
    pub disposition: HashMap<String, i64>,
    pub tags: HashMap<String, String>,
    pub side_data_list: Vec<serde_json::Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Format {
    pub duration: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Info {
    pub streams: Vec<Stream>,
    pub format: Format,
}

impl Stream {
    fn flag(&self, name: &str) -> bool {
        self.disposition.get(name).is_some_and(|v| *v != 0)
    }
    fn lang(&self) -> String {
        self.tags.get("language").map_or("und".into(), |l| l.to_lowercase())
    }
    fn is(&self, language: &Language) -> bool {
        language.tags.contains(&self.lang().as_str())
    }
    fn sdh(&self) -> bool {
        self.flag("hearing_impaired") || self.tags.get("title").is_some_and(|t| t.to_lowercase().contains("sdh"))
    }
    fn text(&self) -> bool {
        TEXT_SUBS.contains(&self.codec_name.as_str())
    }
    fn dolby_vision(&self) -> Option<&serde_json::Value> {
        self.side_data_list.iter().find(|d| d.get("dv_profile").is_some())
    }
    /// Profilul 5 nu are strat HDR10, deci imaginea e corectă doar dacă păstrăm Dolby Vision.
    /// Testat pe Philips în MP4 cu eticheta `dvh1`; ca MKV nu pornește.
    fn needs_dolby_vision(&self) -> bool {
        self.codec_name == "hevc" && self.dolby_vision().is_some_and(|d| d["dv_profile"] == 5)
    }
    fn hdr(&self) -> bool {
        matches!(self.color_transfer.as_str(), "smpte2084" | "arib-std-b67")
    }
    /// Puțin peste limită sunt și filmele obișnuite, de exemplu 1920×1088 sau 4096×2160.
    fn larger_than(&self, height: i64) -> bool {
        let width = tv::SIZES.iter().find(|s| s.0 == height).map_or(i64::MAX, |s| s.1);
        self.width as i64 * 100 > width * 107 || self.height as i64 * 100 > height * 102
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Color {
    Sdr,
    Hdr,
    DolbyVision,
}

/// O subtitrare text din copia TV: a câta e, codul limbii și numele afișat.
#[derive(Debug, Clone, Serialize)]
pub struct Track {
    pub number: usize,
    pub lang: String,
    pub label: String,
}

impl Info {
    /// Tipul pe care îl întrebăm browserul dacă îl poate reda; gol dacă niciunul nu poate.
    pub fn browser_type(&self) -> String {
        let Some(v) = self.of("video").find(|s| !s.flag("attached_pic")) else { return String::new() };
        let ten = v.pix_fmt.contains("10");
        let video = match v.codec_name.as_str() {
            _ if v.needs_dolby_vision() => "dvh1.05.06",
            "h264" => "avc1.640033",
            "hevc" if ten => "hvc1.2.4.L153.B0",
            "hevc" => "hvc1.1.6.L153.B0",
            "av1" if ten => "av01.0.12M.10",
            "av1" => "av01.0.12M.08",
            "vp9" if ten => "vp09.02.51.10",
            "vp9" => "vp09.00.51.08",
            _ => return String::new(),
        };
        let audio = match self.of("audio").next().map(|a| a.codec_name.as_str()) {
            None => "",
            Some("aac") => ", mp4a.40.2",
            Some("mp3") => ", mp4a.6B",
            Some("ac3") => ", ac-3",
            Some("eac3") => ", ec-3",
            Some(_) => return String::new(),
        };
        format!("video/mp4; codecs=\"{video}{audio}\"")
    }

    pub fn tracks(&self) -> Vec<Track> {
        self.of("subtitle").enumerate().filter(|(_, s)| s.text()).map(|(number, s)| {
            let (lang, title) = (s.lang(), ["title", "name"].iter().find_map(|k| s.tags.get(*k)).map_or("", |t| t.trim()));
            let (name, detail) = (language_name(&lang), variant(title));
            let label = if detail.is_empty() || detail.eq_ignore_ascii_case(&name) { name } else { format!("{name} ({detail})") };
            Track { number, lang, label }
        }).collect()
    }
}

/// Subtitrarea cu numărul dat, în formatul cerut de browser.
pub fn web_subtitle(path: &Path, number: usize) -> Result<Vec<u8>> {
    let done = managed::command("ffmpeg")?
        .args(["-nostdin", "-v", "error", "-protocol_whitelist", "file,pipe", "-i"])
        .arg(path)
        .args(["-map", &format!("0:s:{number}"), "-f", "webvtt", "pipe:1"])
        .output()?;
    ensure!(done.status.success() && done.stdout.starts_with(b"WEBVTT"), "Subtitrarea nu poate fi citită");
    Ok(done.stdout)
}

/// Ce îi spunem televizorului despre un film.
#[derive(Debug, Clone, Default)]
pub struct Details {
    pub seconds: f64,
    pub width: usize,
    pub height: usize,
    pub rate: i64,
    pub channels: i64,
}

impl Info {
    pub fn details(&self) -> Details {
        let (width, height, _) = self.picture().unwrap_or((0, 0, Color::Sdr));
        let audio = self.of("audio").next().cloned().unwrap_or_default();
        Details { seconds: self.duration().unwrap_or(0.0), width, height, rate: audio.sample_rate.parse().unwrap_or(0), channels: audio.channels }
    }
    /// (lățime, înălțime, culoare) pentru pista video.
    pub fn picture(&self) -> Option<(usize, usize, Color)> {
        let v = self.of("video").find(|s| !s.flag("attached_pic") && s.width > 0 && s.height > 0)?;
        let color = match v.color_transfer.as_str() {
            _ if v.needs_dolby_vision() => Color::DolbyVision,
            "smpte2084" => Color::Hdr,
            _ => Color::Sdr,
        };
        Some((v.width, v.height, color))
    }
    pub fn duration(&self) -> Result<f64> {
        self.format.duration.parse().ok().filter(|d| *d > 0.0).context("Durata fișierului nu poate fi citită")
    }
    fn of<'a>(&'a self, kind: &'a str) -> impl Iterator<Item = &'a Stream> {
        self.streams.iter().filter(move |s| s.codec_type == kind)
    }
}

fn last_line(text: &str) -> String {
    text.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("eroare necunoscută").chars().take(300).collect()
}

/// La FFmpeg prima eroare e cauza; următoarele sunt doar urmări.
fn first_line(text: &str) -> String {
    text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("eroare necunoscută").chars().take(300).collect()
}

pub fn probe(path: &Path) -> Result<Info> {
    let done = managed::command("ffprobe")?
        .args(["-v", "error", "-protocol_whitelist", "file", "-show_streams", "-show_format", "-of", "json"])
        .arg(path)
        .output()
        .context("FFprobe nu poate fi pornit")?;
    ensure!(
        done.status.success(),
        "FFprobe nu poate citi fișierul: {}",
        last_line(&String::from_utf8_lossy(&done.stderr))
    );
    serde_json::from_slice(&done.stdout).context("Răspuns neinteligibil de la FFprobe")
}

#[derive(Debug)]
pub struct Choice<'a> {
    pub video: &'a Stream,
    pub audio: &'a Stream,
    pub subs: Vec<&'a Stream>,
    pub sub_used: String,
    pub warning: String,
    /// Opțiunile de conversie; `None` înseamnă că pista se copiază neschimbată.
    pub video_args: Option<Vec<String>>,
    pub audio_args: Option<Vec<String>>,
}

/// De ce televizorul nu poate reda imaginea așa cum este; gol dacă poate.
fn refused(v: &Stream, tv: &Profile) -> String {
    let codec = tv::name(tv::VIDEO, &v.codec_name);
    if !tv.video.contains(&v.codec_name) {
        format!("Televizorul nu acceptă {codec}")
    } else if v.codec_name == "h264" && !matches!(v.pix_fmt.as_str(), "yuv420p" | "yuvj420p") {
        format!("H.264 {}: televizoarele redau de obicei doar 8 biți 4:2:0", v.pix_fmt)
    } else if v.larger_than(tv.height) {
        format!("Imaginea de {}×{} depășește rezoluția televizorului", v.width, v.height)
    } else if v.hdr() && !tv.hdr && !v.needs_dolby_vision() {
        "Televizorul nu acceptă HDR".into()
    } else {
        String::new()
    }
}

/// Opțiunile video complete: comanda din profil, plus micșorarea și trecerea la SDR când sunt necesare.
fn video_arguments(v: &Stream, tv: &Profile) -> Result<Vec<String>> {
    let mut args = tv::parse(&tv.video_command, "-c:v")?;
    let encoder = tv::option(&args, "-c:v").unwrap_or_default().to_string();
    let mut filters = vec![];
    if v.larger_than(tv.height) {
        let (height, width, _) = tv::SIZES.iter().find(|s| s.0 == tv.height).context("Rezoluție necunoscută")?;
        filters.push(format!("scale=w={width}:h={height}:force_original_aspect_ratio=decrease:force_divisible_by=2"));
    }
    // H.264 pe 8 biți nu poate păstra HDR, chiar dacă televizorul îl acceptă.
    if v.hdr() && (!tv.hdr || encoder.contains("264")) {
        filters.push(format!(
            "zscale=tin={}:pin=bt2020:min=bt2020nc:t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,\
             tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv,format=yuv420p,\
             sidedata=mode=delete:type=MASTERING_DISPLAY_METADATA,sidedata=mode=delete:type=CONTENT_LIGHT_LEVEL",
            v.color_transfer
        ));
    }
    // FFmpeg folosește doar ultimul -vf, deci le unim; ale utilizatorului pot muta imaginea pe placa video.
    while let Some(i) = args.iter().position(|a| a == "-vf" || a == "-filter:v") {
        args.remove(i);
        if i < args.len() {
            filters.push(args.remove(i));
        }
    }
    if !filters.is_empty() {
        args.extend(["-vf".into(), filters.join(",")]);
    }
    if encoder.contains("265") || encoder.contains("hevc") {
        args.extend(["-tag:v", "hvc1"].map(String::from));
    }
    if matches!(encoder.as_str(), "libx265" | "libsvtav1") {
        args.extend(["-dolbyvision", "0"].map(String::from));
    }
    Ok(args)
}

fn audio_arguments(a: &Stream, tv: &Profile) -> Result<Vec<String>> {
    let mut args = tv::parse(&tv.audio_command, "-c:a")?;
    args.extend(["-ac".into(), if a.channels >= 6 { tv.channels } else { 2 }.to_string()]);
    Ok(args)
}

/// Alege pistele și ce trebuie convertit pentru televizor sau explică de ce nu se poate.
pub fn choose<'a>(info: &'a Info, wanted: &str, tv: &Profile) -> Result<Choice<'a>> {
    let video = info.of("video").find(|s| !s.flag("attached_pic")).context("Fișierul nu are pistă video")?;
    let reason = refused(video, tv);
    if let Some(dv) = video.dolby_vision() {
        if video.needs_dolby_vision() {
            // Fără strat HDR10, orice conversie ar strica culorile.
            ensure!(tv.dolby_vision, "Dolby Vision profil 5: merge doar pe un televizor cu Dolby Vision și nu poate fi convertit");
            ensure!(reason.is_empty(), "{reason}, iar Dolby Vision profil 5 nu poate fi convertit");
        } else if !matches!(dv["dv_bl_signal_compatibility_id"].as_i64(), Some(1 | 2 | 4)) {
            bail!("Dolby Vision profil {} fără strat HDR10/SDR compatibil: nu poate fi convertit", dv["dv_profile"]);
        }
    }
    let video_args = if reason.is_empty() {
        None
    } else if tv.video_command.is_empty() {
        bail!("{reason}. Conversia imaginii e oprită; o poți porni din Setări → Televizoare.");
    } else {
        Some(video_arguments(video, tv)?)
    };
    let english = &LANGUAGES[0];
    let audio = info
        .of("audio")
        .min_by_key(|s| (s.flag("comment"), !s.is(english), !s.flag("default")))
        .context("Fișierul nu are pistă audio")?;
    let plays = tv.audio.contains(&audio.codec_name) && (1..=tv.channels).contains(&audio.channels);
    let audio_args = if plays { None } else { Some(audio_arguments(audio, tv)?) };
    let mut choice =
        Choice { video, audio, subs: vec![], sub_used: String::new(), warning: String::new(), video_args, audio_args };
    let wanted = language(wanted).unwrap_or(english);
    if wanted.code == "none" {
        return Ok(choice);
    }
    // Toate subtitrările text intră în MP4; prima este cea implicită și devine și fișierul .srt.
    let romanian = &LANGUAGES[1];
    choice.subs = info.of("subtitle").filter(|s| s.text()).collect();
    choice.subs.sort_by_key(|s| (s.flag("forced"), !s.is(wanted), !s.is(english), !s.is(romanian), s.sdh(), s.index));
    let first = choice.subs.first();
    if !first.is_some_and(|s| s.is(wanted) && !s.flag("forced")) {
        choice.warning = format!("Nu există subtitrare text în {}", wanted.name.to_lowercase());
        if info.of("subtitle").any(|s| s.is(wanted) && !s.text()) {
            choice.warning += " (există doar ca imagine)";
        }
    }
    if let Some(s) = first {
        choice.sub_used = LANGUAGES.iter().find(|l| s.is(l)).map_or(s.lang(), |l| l.code.into());
        if !choice.warning.is_empty() {
            let name = language(&choice.sub_used).map_or(choice.sub_used.clone(), |l| l.name.to_lowercase());
            choice.warning += &format!("; implicită este {name}");
        }
    }
    Ok(choice)
}

/// MP4 deja compatibil: publicăm o legătură către original, fără copie.
pub fn can_link(path: &Path, info: &Info, c: &Choice) -> bool {
    let ext = path.extension().unwrap_or_default().to_string_lossy().to_lowercase();
    matches!(ext.as_str(), "mp4" | "m4v")
        && c.video.dolby_vision().is_none()
        && info.of("audio").next().is_some_and(|first| first.index == c.audio.index)
        && c.video_args.is_none()
        && c.audio_args.is_none()
        && (c.video.codec_name != "hevc" || c.video.codec_tag_string == "hvc1")
}

/// `video_out` None înseamnă doar extragerea subtitrării.
pub fn arguments(source: &Path, seconds: f64, c: &Choice, video_out: Option<&Path>, srt: &Path) -> Vec<OsString> {
    let mut a: Vec<OsString> = Vec::new();
    let mut add = |items: &[&str]| a.extend(items.iter().map(OsString::from));
    add(&["-nostdin", "-y", "-v", "error", "-xerror", "-progress", "pipe:1", "-nostats"]);
    add(&["-protocol_whitelist", "file", "-i"]);
    a.push(source.into());
    let mut add = |items: &[&str]| a.extend(items.iter().map(OsString::from));
    if let Some(out) = video_out {
        for s in [c.video, c.audio].iter().chain(&c.subs) {
            add(&["-map", &format!("0:{}", s.index)]);
        }
        add(&["-map_metadata", "-1", "-map_chapters", "-1"]);
        add(&["-metadata:s:a:0", &format!("language={}", c.audio.lang())]);
        for (args, copy) in [(&c.video_args, "-c:v"), (&c.audio_args, "-c:a")] {
            match args {
                Some(args) => add(&args.iter().map(String::as_str).collect::<Vec<_>>()),
                None => add(&[copy, "copy"]),
            }
        }
        if c.video_args.is_some() {
            // Eticheta și metadatele vin odată cu opțiunile de conversie.
        } else if c.video.needs_dolby_vision() {
            add(&["-strict", "unofficial", "-tag:v", "dvh1"]);
        } else if c.video.codec_name == "hevc" {
            add(&["-bsf:v", "dovi_rpu=strip=1", "-tag:v", "hvc1"]);
        } else if c.video.dolby_vision().is_some() {
            add(&["-bsf:v", "dovi_rpu=strip=1"]);
        }
        for (i, sub) in c.subs.iter().enumerate() {
            add(&["-c:s", "mov_text", &format!("-metadata:s:s:{i}"), &format!("language={}", sub.lang())]);
            add(&[&format!("-disposition:s:{i}"), if i == 0 { "default" } else { "0" }]);
            if let Some(title) = sub.tags.get("title") {
                add(&[&format!("-metadata:s:s:{i}"), &format!("title={title}")]);
                add(&[&format!("-metadata:s:s:{i}"), &format!("handler_name={title}")]);
            }
        }
        if !c.subs.is_empty() {
            // Două replici cu același start ar opri conversia (-xerror); le decalăm cu 1 ms.
            add(&["-bsf:s", "setts=ts='if(eq(N,0),TS,max(TS,PREV_OUTDTS+0.001/TB))'"]);
        }
        // Rezervăm locul indexului la începutul fișierului, ca playerul să pornească imediat.
        let index = ((seconds * 3000.0) as i64).max(8 << 20) + ((c.subs.len() as i64) << 18);
        add(&["-moov_size", &index.to_string()]);
        a.push(out.into());
    }
    if let Some(sub) = c.subs.first() {
        a.extend(["-map", &format!("0:{}", sub.index), "-map_metadata", "-1", "-c:s", "srt"].map(OsString::from));
        a.push(srt.into());
    }
    a
}

#[derive(Debug)]
pub struct Interrupted;
impl std::fmt::Display for Interrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Întrerupt")
    }
}
impl std::error::Error for Interrupted {}

pub fn convert(
    args: &[OsString], seconds: f64, dir: &Path, mut progress: impl FnMut(f64), stopping: impl Fn() -> bool,
) -> Result<()> {
    let log = &dir.join("log");
    let mut child = managed::ffmpeg_for(args)?
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(File::create(log)?)
        .spawn()
        .context("FFmpeg nu poate fi pornit")?;
    let output = child.stdout.take().context("FFmpeg fără ieșire")?;
    for line in BufReader::new(output).lines().map_while(Result::ok) {
        if stopping() {
            let _ = child.kill();
            let _ = child.wait();
            bail!(Interrupted);
        }
        if let Some(us) = line.strip_prefix("out_time_us=").and_then(|v| v.trim().parse::<f64>().ok()) {
            progress((us / 1e6 / seconds).clamp(0.0, 1.0));
        }
    }
    // La oprirea serviciului, systemd trimite semnalul și către FFmpeg.
    let status = child.wait()?;
    if stopping() {
        bail!(Interrupted);
    }
    ensure!(status.success(), "FFmpeg a eșuat: {}", first_line(&fs::read_to_string(log).unwrap_or_default()));
    Ok(())
}

/// O secundă de imagine 4K HDR redusă, cu sunet 5.1, trecută prin comenzile profilului.
pub fn test_commands(tv: &Profile, dir: &Path) -> Result<()> {
    let out = dir.join("proba.mp4");
    let run = |args: &[String], inputs: &[&str]| -> Result<Info> {
        let mut all: Vec<OsString> = ["-nostdin", "-y", "-v", "error", "-xerror", "-progress", "pipe:1", "-nostats", "-f", "lavfi", "-i"].map(OsString::from).into();
        all.extend(inputs.iter().chain(&["-t", "1"]).map(OsString::from));
        all.extend(args.iter().map(OsString::from));
        all.push(out.clone().into());
        convert(&all, 1.0, dir, |_| {}, || false)?;
        probe(&out)
    };
    if !tv.video_command.is_empty() {
        // Sursa e mereu HDR, ca să verificăm și trecerea la SDR.
        let source = Stream { color_transfer: "smpte2084".into(), width: 1280, height: 720, ..Default::default() };
        let input = "testsrc2=s=1280x720:r=24,format=yuv420p10le,setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc";
        let result = run(&video_arguments(&source, tv)?, &[input]).context("Conversia imaginii")?;
        let codec = &result.of("video").next().context("Conversia imaginii nu a produs nicio imagine")?.codec_name;
        ensure!(tv.video.contains(codec), "Comanda produce {}, format nebifat la imagine", tv::name(tv::VIDEO, codec));
    }
    let source = Stream { channels: 6, ..Default::default() };
    let result = run(&audio_arguments(&source, tv)?, &["anullsrc=r=48000:cl=5.1"]).context("Conversia sunetului")?;
    let codec = &result.of("audio").next().context("Conversia sunetului nu a produs niciun sunet")?.codec_name;
    ensure!(tv.audio.contains(codec), "Comanda produce {}, format nebifat la sunet", tv::name(tv::AUDIO, codec));
    Ok(())
}

pub fn verify(seconds: f64, out: &Path, c: &Choice) -> Result<()> {
    let result = probe(out)?;
    ensure!((result.duration()? - seconds).abs() <= 3.0, "Verificare eșuată: durata copiei diferă de original");
    let video = result.of("video").next();
    ensure!(
        video.is_some_and(|v| c.video_args.is_some() || v.codec_name == c.video.codec_name) && result.of("audio").next().is_some(),
        "Verificare eșuată: lipsește pista video sau audio"
    );
    ensure!(result.of("subtitle").count() == c.subs.len(), "Verificare eșuată: lipsesc subtitrări");
    if c.video.needs_dolby_vision() {
        let kept = video.is_some_and(|v| v.needs_dolby_vision() && v.codec_tag_string == "dvh1");
        ensure!(kept, "Verificare eșuată: s-au pierdut metadatele Dolby Vision");
    } else {
        ensure!(video.and_then(Stream::dolby_vision).is_none(), "Verificare eșuată: au rămas metadate Dolby Vision");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn info(streams: serde_json::Value) -> Info {
        serde_json::from_value(json!({"streams": streams, "format": {"duration": "10"}})).unwrap()
    }

    #[test]
    fn subtitle_choice() {
        let tv = Profile::default();
        let video = json!({"index": 0, "codec_type": "video", "codec_name": "hevc"});
        let audio = json!({"index": 1, "codec_type": "audio", "codec_name": "eac3"});
        let sub = |index: i64, codec: &str, lang: &str, sdh: i64| {
            json!({"index": index, "codec_type": "subtitle", "codec_name": codec, "tags": {"language": lang},
                   "disposition": {"hearing_impaired": sdh}})
        };
        let all = info(json!([video, audio, sub(2, "subrip", "eng", 1), sub(3, "subrip", "eng", 0),
                              sub(4, "hdmv_pgs_subtitle", "rum", 0)]));
        assert_eq!(choose(&all, "eng", &tv).unwrap().subs.iter().map(|s| s.index).collect::<Vec<_>>(), [3, 2]);
        let ro = choose(&all, "rum", &tv).unwrap();
        assert_eq!((ro.subs[0].index, ro.sub_used.as_str()), (3, "eng"));
        assert!(ro.warning.contains("imagine"));
        let none = choose(&all, "none", &tv).unwrap();
        assert!(none.subs.is_empty() && none.warning.is_empty());
        let only_sdh = info(json!([video, audio, sub(2, "subrip", "eng", 1)]));
        assert_eq!(choose(&only_sdh, "eng", &tv).unwrap().subs[0].index, 2);
        assert!(!choose(&info(json!([video, audio])), "eng", &tv).unwrap().warning.is_empty());
    }

    #[test]
    fn incompatible_sources() {
        let tv = Profile { dolby_vision: true, ..Default::default() };
        let audio = json!({"index": 1, "codec_type": "audio", "codec_name": "aac"});
        let dv = |profile: i64, id: i64| json!({"codec_type": "video", "codec_name": "hevc",
            "side_data_list": [{"dv_profile": profile, "dv_bl_signal_compatibility_id": id}]});
        assert!(choose(&info(json!([dv(8, 0), audio])), "eng", &tv).is_err());
        for (profile, id, tag, other) in [(5, 0, "dvh1", "hvc1"), (8, 1, "hvc1", "dvh1")] {
            let info = info(json!([dv(profile, id), audio]));
            let choice = choose(&info, "none", &tv).unwrap();
            let args = arguments(Path::new("/a"), 10.0, &choice, Some(Path::new("/b")), Path::new("/c"));
            assert!(args.contains(&tag.into()) && !args.contains(&other.into()));
            assert_eq!(args.contains(&"dovi_rpu=strip=1".into()), profile == 8);
        }
        for (codec, pix) in [("av1", "yuv420p"), ("h264", "yuv420p10le")] {
            let video = json!({"codec_type": "video", "codec_name": codec, "pix_fmt": pix});
            assert!(choose(&info(json!([video, audio])), "eng", &tv).is_err());
        }
    }

    #[test]
    fn profile_decides_what_is_converted() {
        let source = |codec: &str, h: usize, transfer: &str, audio: &str, channels: i64| {
            info(json!([{"index": 0, "codec_type": "video", "codec_name": codec, "pix_fmt": "yuv420p", "width": h * 16 / 9, "height": h,
                         "color_transfer": transfer}, {"index": 1, "codec_type": "audio", "codec_name": audio, "channels": channels}]))
        };
        let [_, (_, uhd), (_, hd)] = tv::presets();
        let args = |i: &Info, tv: &Profile| {
            let c = choose(i, "none", tv).unwrap();
            (c.video_args.map(|a| a.join(" ")), c.audio_args.map(|a| a.join(" ")))
        };
        assert_eq!(args(&source("hevc", 2160, "smpte2084", "aac", 2), &uhd), (None, None));
        assert_eq!(args(&source("hevc", 2160, "smpte2084", "eac3", 6), &uhd), (None, Some(format!("{} -ac 2", tv::AAC))));
        assert_eq!(args(&source("h264", 1088, "bt709", "aac", 6), &hd).0, None);
        let (video, _) = args(&source("hevc", 2160, "smpte2084", "aac", 2), &hd);
        let video = video.unwrap();
        assert!(video.contains("-c:v libx264") && video.contains("scale=w=1920:h=1080") && video.contains("tonemap"), "{video}");
        assert!(!args(&source("hevc", 1080, "bt709", "aac", 2), &hd).0.unwrap().contains("-vf"));
        // Filtrele utilizatorului vin după ale noastre, într-un singur -vf.
        let vaapi = Profile { video_command: tv::VIDEO_COMMANDS[4].1.into(), ..hd.clone() };
        let video = args(&source("h264", 2160, "bt709", "aac", 2), &vaapi).0.unwrap();
        assert!(video.matches("-vf").count() == 1 && video.contains("force_divisible_by=2,format=nv12,hwupload"), "{video}");
        let surround = Profile { audio: vec!["ac3".into()], channels: 6, audio_command: tv::AUDIO_COMMANDS[1].1.into(), ..uhd.clone() };
        assert_eq!(args(&source("h264", 1080, "", "ac3", 6), &surround).1, None);
        assert!(args(&source("h264", 1080, "", "dts", 8), &surround).1.unwrap().ends_with("-ac 6"));
        let off = choose(&source("av1", 1080, "", "aac", 2), "none", &uhd).unwrap_err().to_string();
        assert!(off.contains("AV1") && off.contains("Setări"), "{off}");
        // Dolby Vision profil 5 nu se convertește niciodată.
        let dv = info(json!([{"codec_type": "video", "codec_name": "hevc", "side_data_list": [{"dv_profile": 5}]},
                             {"codec_type": "audio", "codec_name": "aac"}]));
        assert!(choose(&dv, "none", &uhd).is_err() && choose(&dv, "none", &Profile { dolby_vision: true, ..hd }).is_err());
    }

    #[test]
    fn subtitle_list() {
        let list = "eng|\neng|SDH\nara|\nchi|Chinese (Simplified)\nchi|Cantonese (Traditional)\npor|Portuguese\npor|Portuguese (Brazil)\nron|\nxyz|";
        let got = sub_groups(list);
        let want = [("Engleză", "SDH"), ("Română", ""), ("Arabă", ""), ("Chineză", "simplificată, cantoneză tradițională"),
                    ("Portugheză", "Brazilia"), ("xyz", "")];
        assert_eq!(got.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect::<Vec<_>>(), want);
        assert!(sub_groups("").is_empty());
    }
}
