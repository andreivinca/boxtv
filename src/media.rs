//! FFprobe și FFmpeg: alegerea pistelor, conversia și verificarea.
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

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
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Color {
    Sdr,
    Hdr,
    DolbyVision,
}

impl Info {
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
    let done = Command::new("ffprobe")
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
}

/// Alege pistele sau explică de ce sursa ar cere o recodare video.
pub fn choose<'a>(info: &'a Info, wanted: &str) -> Result<Choice<'a>> {
    let video = info.of("video").find(|s| !s.flag("attached_pic")).context("Fișierul nu are pistă video")?;
    match video.codec_name.as_str() {
        "h264" if !matches!(video.pix_fmt.as_str(), "yuv420p" | "yuvj420p") => {
            bail!("H.264 {}: televizoarele redau de obicei doar 8 biți 4:2:0, deci ar fi nevoie de recodare", video.pix_fmt)
        }
        "h264" | "hevc" => {}
        other => bail!("Codec video {other}: ar fi nevoie de recodare, pe care BoxTV nu o face"),
    }
    if let Some(dv) = video.dolby_vision()
        && !video.needs_dolby_vision()
        && !matches!(dv["dv_bl_signal_compatibility_id"].as_i64(), Some(1 | 2 | 4))
    {
        bail!("Dolby Vision profil {} fără strat HDR10/SDR compatibil: ar fi nevoie de recodare", dv["dv_profile"]);
    }
    let english = &LANGUAGES[0];
    let audio = info
        .of("audio")
        .min_by_key(|s| (s.flag("comment"), !s.is(english), !s.flag("default")))
        .context("Fișierul nu are pistă audio")?;
    let mut choice = Choice { video, audio, subs: vec![], sub_used: String::new(), warning: String::new() };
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
        && c.audio.codec_name == "aac"
        && (1..=2).contains(&c.audio.channels)
        && (c.video.codec_name == "h264" || c.video.codec_tag_string == "hvc1")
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
        add(&["-map_metadata", "-1", "-map_chapters", "-1", "-c:v", "copy", "-c:a", "aac", "-ac", "2"]);
        add(&["-aac_coder", "fast", "-b:a", "192k", "-metadata:s:a:0", &format!("language={}", c.audio.lang())]);
        if c.video.needs_dolby_vision() {
            add(&["-strict", "unofficial", "-tag:v", "dvh1"]);
        } else if c.video.codec_name == "hevc" {
            add(&["-bsf:v", "dovi_rpu=strip=1", "-tag:v", "hvc1"]);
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
    args: &[OsString], seconds: f64, log: &Path, mut progress: impl FnMut(f64), stopping: impl Fn() -> bool,
) -> Result<()> {
    let mut child = Command::new("ffmpeg")
        .args(args)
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

pub fn verify(seconds: f64, out: &Path, c: &Choice) -> Result<()> {
    let result = probe(out)?;
    ensure!((result.duration()? - seconds).abs() <= 3.0, "Verificare eșuată: durata copiei diferă de original");
    let video = result.of("video").next();
    ensure!(
        video.is_some_and(|v| v.codec_name == c.video.codec_name) && result.of("audio").next().is_some(),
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
        let video = json!({"index": 0, "codec_type": "video", "codec_name": "hevc"});
        let audio = json!({"index": 1, "codec_type": "audio", "codec_name": "eac3"});
        let sub = |index: i64, codec: &str, lang: &str, sdh: i64| {
            json!({"index": index, "codec_type": "subtitle", "codec_name": codec, "tags": {"language": lang},
                   "disposition": {"hearing_impaired": sdh}})
        };
        let all = info(json!([video, audio, sub(2, "subrip", "eng", 1), sub(3, "subrip", "eng", 0),
                              sub(4, "hdmv_pgs_subtitle", "rum", 0)]));
        assert_eq!(choose(&all, "eng").unwrap().subs.iter().map(|s| s.index).collect::<Vec<_>>(), [3, 2]);
        let ro = choose(&all, "rum").unwrap();
        assert_eq!((ro.subs[0].index, ro.sub_used.as_str()), (3, "eng"));
        assert!(ro.warning.contains("imagine"));
        let none = choose(&all, "none").unwrap();
        assert!(none.subs.is_empty() && none.warning.is_empty());
        let only_sdh = info(json!([video, audio, sub(2, "subrip", "eng", 1)]));
        assert_eq!(choose(&only_sdh, "eng").unwrap().subs[0].index, 2);
        assert!(!choose(&info(json!([video, audio])), "eng").unwrap().warning.is_empty());
    }

    #[test]
    fn incompatible_sources() {
        let audio = json!({"index": 1, "codec_type": "audio", "codec_name": "aac"});
        let dv = |profile: i64, id: i64| json!({"codec_type": "video", "codec_name": "hevc",
            "side_data_list": [{"dv_profile": profile, "dv_bl_signal_compatibility_id": id}]});
        assert!(choose(&info(json!([dv(8, 0), audio])), "eng").is_err());
        for (profile, id, tag, other) in [(5, 0, "dvh1", "hvc1"), (8, 1, "hvc1", "dvh1")] {
            let info = info(json!([dv(profile, id), audio]));
            let choice = choose(&info, "none").unwrap();
            let args = arguments(Path::new("/a"), 10.0, &choice, Some(Path::new("/b")), Path::new("/c"));
            assert!(args.contains(&tag.into()) && !args.contains(&other.into()));
            assert_eq!(args.contains(&"dovi_rpu=strip=1".into()), profile == 8);
        }
        for (codec, pix) in [("av1", "yuv420p"), ("h264", "yuv420p10le")] {
            let video = json!({"codec_type": "video", "codec_name": codec, "pix_fmt": pix});
            assert!(choose(&info(json!([video, audio])), "eng").is_err());
        }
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
