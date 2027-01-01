//! Cadre din filme pentru interfață, extrase local din copia TV.
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, Result, ensure};

use crate::config::Config;
use crate::db::Media;
use crate::managed;
use crate::media::{self, Color};

const WIDTH: usize = 960;

pub fn path(cfg: &Config, m: &Media) -> PathBuf {
    cfg.db.with_file_name("stills").join(format!("{}-{}.jpg", m.hash, m.file_index))
}

type Matrix = [[f32; 3]; 3];
/// ICtCp/IPT-PQ-c2 (Dolby Vision profil 5) → L'M'S'.
const IPT_LMS: Matrix = [[1.0, 0.0975689, 0.205226], [1.0, -0.113876, 0.133217], [1.0, 0.0326151, -0.676887]];
const LMS_BT2020: Matrix =
    [[3.0644188, -2.1659768, 0.1015582], [-0.6561211, 1.7855412, -0.1294375], [0.0173632, -0.0472515, 1.0300425]];
const YCC_BT2020: Matrix = [[1.0, 0.0, 1.4746], [1.0, -0.16455, -0.57135], [1.0, 1.8814, 0.0]];
const BT2020_BT709: Matrix =
    [[1.6605, -0.5876, -0.0728], [-0.1246, 1.1329, -0.0083], [-0.0182, -0.1006, 1.1187]];

fn apply(m: &Matrix, v: [f32; 3]) -> [f32; 3] {
    m.map(|row| row[0] * v[0] + row[1] * v[1] + row[2] * v[2])
}

/// PQ → lumină liniară, unde 1.0 este albul de referință (203 cd/m²).
fn pq(v: f32) -> f32 {
    let e = v.clamp(0.0, 1.0).powf(1.0 / 78.84375);
    ((e - 0.8359375).max(0.0) / (18.851563 - 18.6875 * e)).powf(1.0 / 0.15930176) * (10000.0 / 203.0)
}

/// Planuri YUV 4:4:4 pe 10 biți → RGB sRGB pe 8 biți.
fn to_srgb(raw: &[u8], color: Color) -> Vec<u8> {
    let samples: Vec<f32> = raw.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]]) as f32).collect();
    let n = samples.len() / 3;
    let mut pixels: Vec<[f32; 3]> = (0..n)
        .map(|i| {
            let [y, u, v] = [samples[i], samples[n + i], samples[2 * n + i]];
            let linear = if color == Color::DolbyVision {
                let ipt = [y / 1023.0, u / 1023.0 - 0.5, v / 1023.0 - 0.5];
                apply(&LMS_BT2020, apply(&IPT_LMS, ipt).map(pq))
            } else {
                let ycc = [(y - 64.0) / 876.0, (u - 512.0) / 896.0, (v - 512.0) / 896.0];
                apply(&YCC_BT2020, ycc).map(pq)
            };
            apply(&BT2020_BT709, linear).map(|c| c.max(0.0))
        })
        .collect();
    let peak = |p: &[f32; 3]| p[0].max(p[1]).max(p[2]);
    // Scenele întunecate se văd greu într-o miniatură, deci ridicăm moderat expunerea.
    let mut peaks: Vec<f32> = pixels.iter().map(peak).collect();
    peaks.sort_by(f32::total_cmp);
    let bright = peaks.get(n * 97 / 100).copied().unwrap_or(1.0);
    let gain = (0.75 / bright.max(1e-4)).clamp(1.0, 4.0);
    let knee = 0.6;
    for p in &mut pixels {
        let m = peak(p) * gain;
        let mapped = if m > knee { knee + (1.0 - knee) * (1.0 - (-(m - knee) / (1.0 - knee)).exp()) } else { m };
        let scale = gain * mapped / m.max(1e-6);
        *p = p.map(|c| c * scale);
    }
    let encode = |c: f32| if c <= 0.0031308 { 12.92 * c } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
    pixels.iter().flatten().map(|c| (encode(*c).clamp(0.0, 1.0) * 255.0) as u8).collect()
}

pub fn create(video: &Path, out: &Path) -> Result<()> {
    let info = media::probe(video)?;
    let (w, h, color) = info.picture().context("Fără imagine")?;
    let height = (WIDTH * h / w).max(2) / 2 * 2;
    let hdr = color != Color::Sdr;
    let format = if hdr { "yuv444p10le" } else { "rgb24" };
    // După generic, dar destul de devreme ca să nu dezvăluie finalul.
    let shot = managed::command("ffmpeg")?
        .args(["-nostdin", "-v", "error", "-protocol_whitelist", "file", "-ss"])
        .arg(format!("{:.1}", info.duration()? * 0.15))
        .arg("-i")
        .arg(video)
        .args(["-map", "0:v:0", "-frames:v", "1", "-vf"])
        .arg(format!("thumbnail=48,scale={WIDTH}:{height},format={format}"))
        .args(["-f", "rawvideo", "pipe:1"])
        .output()?;
    ensure!(shot.stdout.len() == WIDTH * height * if hdr { 6 } else { 3 }, "Cadrul nu poate fi citit");
    let rgb = if hdr { to_srgb(&shot.stdout, color) } else { shot.stdout };

    fs::create_dir_all(out.parent().context("Cale invalidă")?)?;
    let tmp = out.with_extension("tmp.jpg");
    let mut encoder = managed::command("ffmpeg")?
        .args(["-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgb24", "-s", &format!("{WIDTH}x{height}")])
        .args(["-i", "pipe:0", "-frames:v", "1", "-update", "1", "-q:v", "4"])
        .arg(&tmp)
        .stdin(Stdio::piped())
        .spawn()?;
    let sent = encoder.stdin.take().context("FFmpeg fără intrare")?.write_all(&rgb);
    ensure!(encoder.wait()?.success() && sent.is_ok(), "Cadrul nu poate fi salvat");
    fs::rename(tmp, out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(y: u16, u: u16, v: u16, color: Color) -> Vec<u8> {
        to_srgb(&[y, u, v].map(u16::to_le_bytes).concat(), color)
    }

    #[test]
    fn colours() {
        // Fără crominanță rezultă gri; albul de referință (PQ 0,58) e luminos, negrul rămâne negru.
        for (color, white, black, mid) in [(Color::Hdr, 572, 64, 512), (Color::DolbyVision, 594, 0, 512)] {
            let p = pixel(white, mid, mid, color);
            assert!(p[0] > 190 && p.iter().all(|c| c.abs_diff(p[0]) <= 3), "{p:?}");
            assert!(pixel(black, mid, mid, color).iter().all(|c| *c <= 2));
        }
        let red = pixel(400, 450, 650, Color::Hdr);
        assert!(red[0] > red[1] && red[0] > red[2], "{red:?}");
    }
}
