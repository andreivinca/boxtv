//! Profilurile de televizor: ce formate redă fiecare și cu ce comenzi convertim restul.
use std::sync::LazyLock;

use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde::{Deserialize, Serialize};

/// (numele din FFprobe, numele afișat). Toate pot sta într-un MP4.
pub const VIDEO: &[(&str, &str)] = &[
    ("h264", "H.264"),
    ("hevc", "HEVC (H.265)"),
    ("av1", "AV1"),
    ("vp9", "VP9"),
    ("mpeg2video", "MPEG-2"),
    ("mpeg4", "MPEG-4 (DivX, Xvid)"),
];
pub const AUDIO: &[(&str, &str)] = &[
    ("aac", "AAC"),
    ("mp3", "MP3"),
    ("ac3", "Dolby Digital (AC-3)"),
    ("eac3", "Dolby Digital Plus (E-AC-3)"),
    ("dts", "DTS"),
];
/// Înălțimea maximă și lățimea ei.
pub const SIZES: &[(i64, i64, &str)] = &[(2160, 3840, "4K (2160p)"), (1080, 1920, "Full HD (1080p)"), (720, 1280, "HD (720p)")];

pub const H264: &str = "-c:v libx264 -preset veryfast -crf 20 -pix_fmt yuv420p";
pub const AAC: &str = "-c:a aac -aac_coder fast -b:a 192k";
pub const VIDEO_COMMANDS: &[(&str, &str)] = &[
    ("Fără conversie", ""),
    ("H.264", H264),
    ("HEVC", "-c:v libx265 -preset fast -crf 22"),
    ("H.264 cu NVIDIA", "-c:v h264_nvenc -cq 21 -pix_fmt yuv420p"),
    ("H.264 cu Intel/AMD", "-vaapi_device /dev/dri/renderD128 -vf format=nv12,hwupload -c:v h264_vaapi -qp 21"),
];
pub const AUDIO_COMMANDS: &[(&str, &str)] =
    &[("AAC", AAC), ("Dolby Digital", "-c:a ac3 -b:a 640k"), ("Dolby Digital Plus", "-c:a eac3 -b:a 640k")];

pub fn name(list: &[(&str, &str)], code: &str) -> String {
    list.iter().find(|f| f.0 == code).map_or_else(|| code.to_uppercase(), |f| f.1.into())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub video: Vec<String>,
    pub height: i64,
    pub hdr: bool,
    /// Păstrează profilul 5, care nu are strat HDR10. La celelalte redăm stratul compatibil.
    pub dolby_vision: bool,
    pub audio: Vec<String>,
    /// 2 sau 6.
    pub channels: i64,
    /// Opțiunile FFmpeg pentru imaginile neacceptate; gol înseamnă că nu le convertim.
    pub video_command: String,
    pub audio_command: String,
}

/// Ce redau de obicei televizoarele 4K.
impl Default for Profile {
    fn default() -> Self {
        Self {
            video: vec!["h264".into(), "hevc".into()],
            height: 2160,
            hdr: true,
            dolby_vision: false,
            audio: vec!["aac".into()],
            channels: 2,
            video_command: String::new(),
            audio_command: AAC.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Tv {
    pub id: i64,
    pub name: String,
    pub active: bool,
    #[serde(flatten)]
    pub profile: Profile,
}

/// Profilurile cu care pornește o bază nouă; primul este cel testat.
pub fn presets() -> [(&'static str, Profile); 3] {
    [
        ("Philips 4K", Profile { dolby_vision: true, ..Default::default() }),
        ("Televizor 4K", Profile::default()),
        (
            "Televizor Full HD",
            Profile { video: vec!["h264".into()], height: 1080, hdr: false, video_command: H264.into(), ..Default::default() },
        ),
    ]
}

/// Opțiunile dintr-o comandă, fără shell. Căile sunt interzise: FFmpeg rulează în dosarul temporar
/// al lucrării, deci o comandă nu poate citi sau scrie fișiere din afara lui.
pub fn parse(command: &str, codec: &str) -> Result<Vec<String>> {
    static ALLOWED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"/dev/dri/renderD\d+|\d+/\d+").unwrap());
    ensure!(command.len() <= 1000, "Comanda e prea lungă");
    let args: Vec<String> = command.split_whitespace().map(Into::into).collect();
    for (i, arg) in args.iter().enumerate() {
        ensure!(!ALLOWED.replace_all(arg, "").contains('/'), "Comanda nu poate conține căi: {arg}");
        ensure!(!arg.contains(['"', '\'']), "Scrie comanda fără ghilimele: {arg}");
        ensure!(arg.starts_with('-') || i > 0 && args[i - 1].starts_with('-'), "Scrie doar opțiuni FFmpeg, fără fișiere: {arg}");
        ensure!(arg != "-i", "Fișierul sursă îl adaugă BoxTV");
    }
    match option(&args, codec) {
        None => bail!("Din comandă lipsește codecul: {codec}"),
        Some("copy") => bail!("{codec} copy nu convertește nimic"),
        Some(_) => Ok(args),
    }
}

pub fn option<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(String::as_str)
}

impl Profile {
    /// Verifică ce a completat utilizatorul, fără să pornească FFmpeg.
    pub fn validate(&self) -> Result<()> {
        ensure!(!self.video.is_empty(), "Alege cel puțin un format video");
        ensure!(!self.audio.is_empty(), "Alege cel puțin un format audio");
        ensure!(SIZES.iter().any(|s| s.0 == self.height), "Rezoluție necunoscută");
        ensure!(matches!(self.channels, 2 | 6), "Număr de canale necunoscut");
        if !self.video_command.is_empty() {
            parse(&self.video_command, "-c:v").context("Conversia imaginii")?;
        }
        parse(&self.audio_command, "-c:a").context("Conversia sunetului")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands() {
        for (_, c) in VIDEO_COMMANDS.iter().filter(|c| !c.1.is_empty()) {
            parse(c, "-c:v").unwrap();
        }
        for (_, c) in AUDIO_COMMANDS {
            parse(c, "-c:a").unwrap();
        }
        parse("-c:v libx264 -r 24000/1001", "-c:v").unwrap();
        for bad in [
            "", "-crf 20", "-c:v", "-c:v copy", "-c:v libx264 /tmp/x.mp4", "-c:v libx264 out.mp4", "-c:v libx264 -i x",
            "-c:v libx264 -passlogfile /etc/x", "-c:v libx264 -vf movie=../x", "-c:v libx264 -vf 'scale=1:1'",
        ] {
            assert!(parse(bad, "-c:v").is_err(), "{bad}");
        }
    }

    #[test]
    fn presets_are_valid() {
        for (_, p) in presets() {
            p.validate().unwrap();
        }
        assert!(Profile { video: vec![], ..Default::default() }.validate().is_err());
        assert!(Profile { audio_command: String::new(), ..Default::default() }.validate().is_err());
    }
}
