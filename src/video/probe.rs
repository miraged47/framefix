//! Video bilgisi okuma: ffprobe varsa onunla, yoksa `ffmpeg -i` çıktısından.

use super::tools::tools;
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioStream {
    pub index: usize,
    pub codec: String,
    pub channels: u32,
    pub sample_rate: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoInfo {
    pub path: PathBuf,
    /// Döndürme (rotation) uygulandıktan sonraki boyutlar
    pub width: usize,
    pub height: usize,
    pub codec: String,
    pub src_pix_fmt: String,
    /// Ham kareleri okurken kullandığımız düzlemsel YUV biçimi
    pub work_pix_fmt: String,
    pub bit_depth: u8,
    pub chroma_sx: u8,
    pub chroma_sy: u8,
    pub fps_num: u32,
    pub fps_den: u32,
    pub duration: f64,
    pub frame_count_estimate: usize,
    pub bit_rate: Option<u64>,
    pub color_range: Option<String>,
    pub color_space: Option<String>,
    pub color_transfer: Option<String>,
    pub color_primaries: Option<String>,
    pub rotation: i32,
    pub audio: Vec<AudioStream>,
    /// Başlangıç zaman kodu (ör. 01:00:10:00), varsa
    #[serde(default)]
    pub timecode: Option<String>,
}

impl VideoInfo {
    pub fn fps(&self) -> f64 {
        self.fps_num as f64 / self.fps_den.max(1) as f64
    }
    pub fn file_name(&self) -> String {
        self.path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default()
    }
    pub fn chroma_w(&self) -> usize {
        (self.width + (1 << self.chroma_sx) - 1) >> self.chroma_sx
    }
    pub fn chroma_h(&self) -> usize {
        (self.height + (1 << self.chroma_sy) - 1) >> self.chroma_sy
    }
    pub fn bytes_per_sample(&self) -> usize {
        if self.bit_depth > 8 {
            2
        } else {
            1
        }
    }
    pub fn raw_frame_bytes(&self) -> usize {
        (self.width * self.height + 2 * self.chroma_w() * self.chroma_h()) * self.bytes_per_sample()
    }
    pub fn full_range(&self) -> bool {
        self.color_range.as_deref() == Some("pc") || self.work_pix_fmt.starts_with("yuvj")
    }
    /// YUV<->RGB dönüşümünde kullanılacak matris
    pub fn is_bt601(&self) -> bool {
        match self.color_space.as_deref() {
            Some("smpte170m") | Some("bt470bg") | Some("fcc") => true,
            Some(_) => false,
            None => self.height < 720,
        }
    }
}

fn parse_rational(s: &str) -> Option<(u32, u32)> {
    let mut it = s.split('/');
    let n: f64 = it.next()?.trim().parse().ok()?;
    let d: f64 = it.next().unwrap_or("1").trim().parse().ok()?;
    if n <= 0.0 || d <= 0.0 {
        return None;
    }
    Some((n as u32, d as u32))
}

fn known_tag(v: Option<&Value>) -> Option<String> {
    let s = v?.as_str()?;
    if s.is_empty() || s == "unknown" || s == "unspecified" || s == "reserved" {
        None
    } else {
        Some(s.to_string())
    }
}

/// Kaynak piksel biçimine en yakın, desteklediğimiz düzlemsel YUV biçimini seçer.
/// Dönüş: (biçim adı, bit derinliği, yatay kroma kaydırma, dikey kroma kaydırma)
pub fn work_format(src: &str) -> (String, u8, u8, u8) {
    const KNOWN: &[(&str, u8, u8, u8)] = &[
        ("yuv420p", 8, 1, 1),
        ("yuvj420p", 8, 1, 1),
        ("yuv422p", 8, 1, 0),
        ("yuvj422p", 8, 1, 0),
        ("yuv444p", 8, 0, 0),
        ("yuvj444p", 8, 0, 0),
        ("yuv420p10le", 10, 1, 1),
        ("yuv422p10le", 10, 1, 0),
        ("yuv444p10le", 10, 0, 0),
        ("yuv420p12le", 12, 1, 1),
        ("yuv422p12le", 12, 1, 0),
        ("yuv444p12le", 12, 0, 0),
    ];
    if let Some(k) = KNOWN.iter().find(|k| k.0 == src) {
        return (k.0.to_string(), k.1, k.2, k.3);
    }
    let high = src.contains("10") || src.contains("12") || src.contains("16") || src.contains("p010");
    let (cs, sx, sy) = if src.contains("444") || src.starts_with("rgb") || src.starts_with("gbr") || src.starts_with("bgr") {
        ("444", 0, 0)
    } else if src.contains("422") {
        ("422", 1, 0)
    } else {
        ("420", 1, 1)
    };
    if high {
        (format!("yuv{cs}p10le"), 10, sx, sy)
    } else {
        (format!("yuv{cs}p"), 8, sx, sy)
    }
}

pub fn probe(path: &Path) -> Result<VideoInfo> {
    let t = tools()?;
    if !path.exists() {
        bail!("Dosya bulunamadı: {}", path.display());
    }
    let json: Value = match &t.ffprobe {
        Some(ffprobe) => {
            let out = Command::new(ffprobe)
                .args(["-v", "error", "-show_streams", "-show_format", "-of", "json"])
                .arg(path)
                .output()
                .context("ffprobe çalıştırılamadı")?;
            if !out.status.success() {
                bail!(
                    "ffprobe dosyayı okuyamadı: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            serde_json::from_slice(&out.stdout).context("ffprobe çıktısı okunamadı")?
        }
        None => {
            let out = Command::new(&t.ffmpeg)
                .args(["-nostdin", "-hide_banner", "-i"])
                .arg(path)
                .output()
                .context("ffmpeg çalıştırılamadı")?;
            let text = String::from_utf8_lossy(&out.stderr);
            parse_ffmpeg_info(&text).ok_or_else(|| {
                let last = text.lines().last().unwrap_or("").trim().to_string();
                anyhow!("Dosya okunamadı: {last}")
            })?
        }
    };
    let streams = json["streams"].as_array().cloned().unwrap_or_default();
    let v = streams
        .iter()
        .find(|s| {
            s["codec_type"] == "video"
                && s["disposition"]["attached_pic"].as_i64().unwrap_or(0) == 0
        })
        .ok_or_else(|| anyhow!("Dosyada video akışı yok"))?;

    let mut width = v["width"].as_u64().unwrap_or(0) as usize;
    let mut height = v["height"].as_u64().unwrap_or(0) as usize;
    if width == 0 || height == 0 {
        bail!("Video boyutu okunamadı");
    }

    // Döndürme bilgisi (telefon videoları); ffmpeg kod çözerken otomatik döndürür.
    let mut rotation = 0i32;
    if let Some(sd) = v["side_data_list"].as_array() {
        for d in sd {
            if let Some(r) = d["rotation"].as_f64() {
                rotation = r.round() as i32;
            }
        }
    }
    if rotation == 0 {
        if let Some(r) = v["tags"]["rotate"].as_str().and_then(|s| s.parse::<i32>().ok()) {
            rotation = r;
        }
    }
    if rotation.rem_euclid(180) == 90 {
        std::mem::swap(&mut width, &mut height);
    }

    let r = v["r_frame_rate"].as_str().and_then(parse_rational);
    let a = v["avg_frame_rate"].as_str().and_then(parse_rational);
    let (fps_num, fps_den) = match (r, a) {
        (Some(r), Some(a)) => {
            let rf = r.0 as f64 / r.1 as f64;
            let af = a.0 as f64 / a.1 as f64;
            if rf <= 121.0 && (rf - af).abs() / af.max(1e-6) < 0.02 {
                r
            } else {
                a
            }
        }
        (Some(r), None) => r,
        (None, Some(a)) => a,
        (None, None) => (24, 1),
    };

    let src_pix_fmt = v["pix_fmt"].as_str().unwrap_or("yuv420p").to_string();
    let (work_pix_fmt, bit_depth, chroma_sx, chroma_sy) = work_format(&src_pix_fmt);

    let duration = v["duration"]
        .as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .or_else(|| json["format"]["duration"].as_str().and_then(|s| s.parse().ok()))
        .unwrap_or(0.0);
    let fps = fps_num as f64 / fps_den as f64;
    let frame_count_estimate = v["nb_frames"]
        .as_str()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or_else(|| (duration * fps).round().max(1.0) as usize);

    let bit_rate = v["bit_rate"]
        .as_str()
        .and_then(|s| s.parse::<u64>().ok())
        .or_else(|| json["format"]["bit_rate"].as_str().and_then(|s| s.parse().ok()));

    let audio = streams
        .iter()
        .filter(|s| s["codec_type"] == "audio")
        .map(|s| AudioStream {
            index: s["index"].as_u64().unwrap_or(0) as usize,
            codec: s["codec_name"].as_str().unwrap_or("").to_string(),
            channels: s["channels"].as_u64().unwrap_or(2) as u32,
            sample_rate: s["sample_rate"]
                .as_str()
                .and_then(|x| x.parse().ok())
                .unwrap_or(48000),
        })
        .collect();

    // Zaman kodu: video akışında, tmcd izinde ya da dosya genelinde
    let timecode = std::iter::once(v)
        .chain(streams.iter())
        .map(|s| &s["tags"]["timecode"])
        .chain(std::iter::once(&json["format"]["tags"]["timecode"]))
        .find_map(|t| t.as_str().map(|x| x.trim().to_string()))
        .filter(|t| valid_timecode(t));

    let mut color_range = known_tag(v.get("color_range"));
    if src_pix_fmt.starts_with("yuvj") && color_range.is_none() {
        color_range = Some("pc".into());
    }

    Ok(VideoInfo {
        path: path.to_path_buf(),
        width,
        height,
        codec: v["codec_name"].as_str().unwrap_or("?").to_string(),
        src_pix_fmt,
        work_pix_fmt,
        bit_depth,
        chroma_sx,
        chroma_sy,
        fps_num,
        fps_den,
        duration,
        frame_count_estimate,
        bit_rate,
        color_range,
        color_space: known_tag(v.get("color_space")),
        color_transfer: known_tag(v.get("color_transfer")),
        color_primaries: known_tag(v.get("color_primaries")),
        rotation,
        audio,
        timecode,
    })
}

/// "HH:MM:SS:FF" ya da düşürmeli "HH:MM:SS;FF"
fn valid_timecode(t: &str) -> bool {
    let b = t.as_bytes();
    b.len() == 11
        && [2, 5].iter().all(|&i| b[i] == b':')
        && (b[8] == b':' || b[8] == b';' || b[8] == b'.')
        && [0, 1, 3, 4, 6, 7, 9, 10].iter().all(|&i| b[i].is_ascii_digit())
}

/// Parantez içindeki virgüllere dokunmadan virgülle böl
fn split_top(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    for ch in s.chars() {
        match ch {
            '(' | '[' => {
                depth += 1;
                cur.push(ch)
            }
            ')' | ']' => {
                depth -= 1;
                cur.push(ch)
            }
            ',' if depth == 0 => {
                out.push(cur.trim().to_string());
                cur.clear();
            }
            _ => cur.push(ch),
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

/// Ondalık kare hızını kesirli gösterime çevirir (23.98 -> 24000/1001)
pub fn fps_rational(f: f64) -> String {
    for base in [24.0, 30.0, 48.0, 60.0, 120.0, 240.0] {
        let ntsc = base * 1000.0 / 1001.0;
        if (f - ntsc).abs() < 0.006 * base / 24.0 {
            return format!("{}/1001", (base * 1000.0) as u64);
        }
    }
    if (f - f.round()).abs() < 1e-3 {
        return format!("{}/1", f.round() as u64);
    }
    format!("{}/1000", (f * 1000.0).round() as u64)
}

fn parse_hms(s: &str) -> Option<f64> {
    let mut it = s.trim().split(':');
    let h: f64 = it.next()?.parse().ok()?;
    let m: f64 = it.next()?.parse().ok()?;
    let sec: f64 = it.next()?.parse().ok()?;
    Some(h * 3600.0 + m * 60.0 + sec)
}

fn rate_value(item: &str, unit: &str) -> Option<f64> {
    let v = item.strip_suffix(unit)?.trim();
    if let Some(k) = v.strip_suffix('k') {
        return k.parse::<f64>().ok().map(|x| x * 1000.0);
    }
    v.parse().ok()
}

/// `ffmpeg -i` çıktısını ffprobe JSON'una benzer bir yapıya çevirir.
pub fn parse_ffmpeg_info(text: &str) -> Option<Value> {
    use serde_json::json;
    let mut streams: Vec<Value> = Vec::new();
    let mut fmt_duration: Option<f64> = None;
    let mut fmt_bitrate: Option<u64> = None;
    let mut fmt_timecode: Option<String> = None;
    let mut in_input0 = false;
    let mut last_video: Option<usize> = None;
    let mut cur_stream: Option<usize> = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with("Input #") {
            in_input0 = line.starts_with("Input #0");
            continue;
        }
        if line.starts_with("Output #") {
            in_input0 = false;
        }
        if !in_input0 {
            continue;
        }
        if let Some(rest) = line.strip_prefix("Duration:") {
            for part in rest.split(',') {
                let part = part.trim();
                if let Some(v) = part.strip_prefix("bitrate:") {
                    let v = v.trim().trim_end_matches("kb/s").trim();
                    fmt_bitrate = v.parse::<u64>().ok().map(|k| k * 1000);
                } else if !part.contains(':') || part.matches(':').count() == 2 {
                    if fmt_duration.is_none() {
                        fmt_duration = parse_hms(part);
                    }
                }
            }
            continue;
        }
        if line.starts_with("displaymatrix:") || line.contains("rotation of") {
            if let (Some(i), Some(vi)) = (line.find("rotation of"), last_video.filter(|v| Some(*v) == cur_stream)) {
                let r = line[i + 11..].trim().split_whitespace().next().unwrap_or("0");
                if let Ok(deg) = r.parse::<f64>() {
                    streams[vi]["side_data_list"] = json!([{ "rotation": deg.round() as i64 }]);
                }
            }
            continue;
        }
        if let Some(v) = line.strip_prefix("timecode") {
            if let Some(v) = v.trim_start().strip_prefix(':') {
                if fmt_timecode.is_none() {
                    fmt_timecode = Some(v.trim().to_string());
                }
            }
            continue;
        }
        let Some(rest) = line.strip_prefix("Stream #0:") else { continue };
        let idx: usize = rest
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .parse()
            .ok()?;
        let Some(colon) = rest.find(": ") else { continue };
        let body = &rest[colon + 2..];
        let (kind, desc) = match body.split_once(": ") {
            Some(x) => x,
            None => continue,
        };
        let items = split_top(desc);
        let codec = items.first().and_then(|s| s.split_whitespace().next()).unwrap_or("").to_string();
        match kind {
            "Video" => {
                let attached = desc.contains("(attached pic)");
                let mut v = json!({
                    "index": idx, "codec_type": "video", "codec_name": codec,
                    "disposition": { "attached_pic": if attached { 1 } else { 0 } },
                });
                let mut fps: Option<f64> = None;
                let mut tbr: Option<f64> = None;
                for (i, it) in items.iter().enumerate().skip(1) {
                    let first = it.split_whitespace().next().unwrap_or("");
                    if let Some((w, h)) = first.split_once('x') {
                        if let (Ok(w), Ok(h)) = (w.parse::<u64>(), h.parse::<u64>()) {
                            v["width"] = json!(w);
                            v["height"] = json!(h);
                            continue;
                        }
                    }
                    if let Some(x) = rate_value(it, " fps") {
                        fps = Some(x);
                    } else if let Some(x) = rate_value(it, " tbr") {
                        tbr = Some(x);
                    } else if let Some(x) = rate_value(it, " kb/s") {
                        v["bit_rate"] = json!(((x * 1000.0) as u64).to_string());
                    } else if i == 1 {
                        // piksel biçimi ve renk bilgisi: yuv420p(tv, bt709, progressive)
                        let (pf, extra) = match it.find('(') {
                            Some(p) => (&it[..p], it[p + 1..].trim_end_matches(')')),
                            None => (it.as_str(), ""),
                        };
                        v["pix_fmt"] = json!(pf.trim());
                        for tok in extra.split(',').map(|t| t.trim()) {
                            match tok {
                                "tv" | "pc" => v["color_range"] = json!(tok),
                                "progressive" | "top first" | "bottom first" | "top coded first (swapped)"
                                | "bottom coded first (swapped)" | "" => {}
                                t if t.contains('/') => {
                                    let p: Vec<&str> = t.split('/').collect();
                                    if p.len() == 3 {
                                        v["color_space"] = json!(p[0]);
                                        v["color_primaries"] = json!(p[1]);
                                        v["color_transfer"] = json!(p[2]);
                                    }
                                }
                                t if t.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') => {
                                    v["color_space"] = json!(t);
                                    v["color_primaries"] = json!(t);
                                    v["color_transfer"] = json!(t);
                                }
                                _ => {}
                            }
                        }
                    }
                }
                if let Some(f) = fps.or(tbr) {
                    let r = fps_rational(f);
                    v["r_frame_rate"] = json!(fps_rational(tbr.unwrap_or(f)));
                    v["avg_frame_rate"] = json!(r);
                }
                if !attached && last_video.is_none() {
                    last_video = Some(streams.len());
                }
                cur_stream = Some(streams.len());
                streams.push(v);
            }
            "Audio" => {
                let mut a = json!({ "index": idx, "codec_type": "audio", "codec_name": codec });
                for it in items.iter().skip(1) {
                    if let Some(hz) = it.strip_suffix(" Hz") {
                        a["sample_rate"] = json!(hz.trim());
                    } else {
                        let ch = match it.as_str() {
                            "mono" => Some(1),
                            "stereo" => Some(2),
                            "2.1" | "3.0" => Some(3),
                            "quad" | "4.0" => Some(4),
                            "5.0" | "5.0(side)" => Some(5),
                            "5.1" | "5.1(side)" => Some(6),
                            "6.1" => Some(7),
                            "7.1" | "7.1(wide)" => Some(8),
                            s if s.ends_with(" channels") => s.split_whitespace().next().and_then(|n| n.parse().ok()),
                            _ => None,
                        };
                        if let Some(c) = ch {
                            a["channels"] = json!(c);
                        }
                    }
                }
                cur_stream = Some(streams.len());
                streams.push(a);
            }
            _ => cur_stream = None,
        }
    }
    let vi = last_video?;
    if let Some(d) = fmt_duration {
        streams[vi]["duration"] = json!(format!("{d:.6}"));
    }
    let mut fmt = json!({});
    if let Some(d) = fmt_duration {
        fmt["duration"] = json!(format!("{d:.6}"));
    }
    if let Some(b) = fmt_bitrate {
        fmt["bit_rate"] = json!(b.to_string());
    }
    if let Some(t) = fmt_timecode {
        fmt["tags"] = json!({ "timecode": t });
    }
    Some(json!({ "streams": streams, "format": fmt }))
}
