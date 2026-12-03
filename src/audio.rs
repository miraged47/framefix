//! Sesin görüntüyle birlikte düzeltilmesi (dudak senkronu).
//!
//! Kare atılınca ya da eklenince görüntü o noktadan sonra bir kare kayar. Ses
//! olduğu gibi kalırsa kayma birikir ve dudak senkronu bozulur. Burada ses de
//! aynı noktalarda, aynı miktarda kısaltılır ya da uzatılır:
//!
//!  - Plandaki her çıktı karesinin kaynakta hangi ana denk geldiği bulunur
//!    (`TimeMap`). Kaynakla çıktı arasındaki kayma yalnızca düzeltme
//!    noktalarında değişir.
//!  - Kayma, her noktada tek seferde değil, noktanın çevresindeki kısa bir
//!    pencereye (~0,8 sn) yayılır. Pencerede ses en fazla %6 hızlanır ya da
//!    yavaşlar; senkron hatası pencere içinde bir kareden azdır (ölçülen en fazla
//!    ~37 ms). Pencere dışındaki ses değiştirilmeden kopyalanır.
//!  - Hız değişimi WSOLA ile yapılır: ses kısa parçalara bölünüp, dalga biçimi
//!    en iyi örtüşecek şekilde kaydırılarak üst üste bindirilir. Böylece perde
//!    (pitch) değişmez, tıklama oluşmaz.

use crate::plan::{OutFrame, Plan};
use crate::video::tools::tools;
use crate::video::VideoInfo;
use anyhow::{anyhow, bail, Context, Result};
use serde::Serialize;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Kaymanın yayıldığı en kısa pencere (saniye)
const RAMP_SEC: f64 = 0.8;
/// Penceredeki en büyük hız değişimi (daha büyük kaymalar için pencere uzar)
const MAX_RATE_DEV: f64 = 0.06;

/// Çıktı zamanından kaynak zamanına eşleme. Kayma (kaynak kare − çıktı kare)
/// düzeltme noktalarında doğrusal rampalarla değişir.
#[derive(Clone, Debug)]
pub struct TimeMap {
    pub fps: f64,
    /// ilk çıktı karesindeki kayma (kare)
    base: f64,
    /// (rampa merkezi — çıktı karesi, kayma değişimi — kare, rampa genişliği — kare)
    events: Vec<(f64, f64, f64)>,
    /// son kayma (kare)
    pub end_drift: f64,
    /// en büyük |kayma| (kare)
    pub max_drift: f64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct AudioSyncInfo {
    /// sesin kısaltıldığı / uzatıldığı nokta sayısı
    pub points: usize,
    /// ses süresindeki toplam değişim (ms; eksi = kısaldı)
    pub total_ms: f64,
    /// pencerelerdeki en büyük hız değişimi (%)
    pub max_rate_pct: f64,
}

impl TimeMap {
    /// Plandan eşleme; ses değişikliği gerekmiyorsa None
    pub fn from_plan(plan: &Plan, fps: f64) -> Option<TimeMap> {
        let pos: Vec<f64> = plan
            .frames
            .iter()
            .map(|f| match *f {
                OutFrame::Src(j) => j as f64,
                OutFrame::Interp { a, b, t } => a as f64 + t as f64 * (b as f64 - a as f64),
            })
            .collect();
        if pos.is_empty() {
            return None;
        }
        let d: Vec<f64> = pos.iter().enumerate().map(|(i, p)| p - i as f64).collect();
        let max_drift = d.iter().fold(0.0f64, |m, x| m.max(x.abs()));
        // yalnızca kare değiştirme gibi süreyi etkilemeyen düzeltmelerde sese dokunulmaz
        if max_drift < 0.75 {
            return None;
        }
        let k_min = (RAMP_SEC * fps).max(4.0);
        let steps: Vec<(f64, f64)> = (0..d.len().saturating_sub(1))
            .filter_map(|i| {
                let delta = d[i + 1] - d[i];
                (delta.abs() > 1e-6).then_some((i as f64 + 0.5, delta))
            })
            .collect();
        // aynı düzeltmeye ait adımlar (ör. iki ara karenin üç adımı) birlikte ele alınır:
        // pencere, grubun toplam kaymasına göre seçilir ki hız değişimi sınırı aşılmasın
        let mut events = Vec::new();
        let mut g = 0;
        while g < steps.len() {
            let mut e = g + 1;
            while e < steps.len() && steps[e].0 - steps[e - 1].0 <= 2.0 {
                e += 1;
            }
            let mut cum = 0.0f64;
            let mut amp = 0.0f64;
            for s in &steps[g..e] {
                cum += s.1;
                amp = amp.max(cum.abs());
            }
            let width = k_min.max(amp / MAX_RATE_DEV);
            for s in &steps[g..e] {
                events.push((s.0, s.1, width));
            }
            g = e;
        }
        Some(TimeMap { fps, base: d[0], events, end_drift: *d.last().unwrap(), max_drift })
    }

    /// Yumuşatılmış kayma (kare), çıktı karesi konumunda
    pub fn drift(&self, x: f64) -> f64 {
        let mut v = self.base;
        for &(c, delta, w) in &self.events {
            let u = ((x - c) / w + 0.5).clamp(0.0, 1.0);
            v += delta * u;
        }
        v
    }

    /// Çıktı zamanı (sn) → kaynak zamanı (sn)
    pub fn source_time(&self, t: f64) -> f64 {
        t + self.drift(t * self.fps) / self.fps
    }

    pub fn info(&self) -> AudioSyncInfo {
        // aynı düzeltmeye ait adımlar (ör. ara karenin iki yarım adımı) tek nokta sayılır
        let mut points = 0;
        let mut last = f64::MIN;
        for &(c, _, _) in &self.events {
            if c - last > 2.0 {
                points += 1;
            }
            last = c;
        }
        // gerçek hız değişimi: yumuşatılmış kaymanın eğimi (üst üste binen rampalar dahil)
        let lo = self.events.iter().map(|e| e.0 - e.2).fold(f64::MAX, f64::min);
        let hi = self.events.iter().map(|e| e.0 + e.2).fold(f64::MIN, f64::max);
        let mut max_rate = 0.0f64;
        let mut x = lo;
        while x <= hi {
            max_rate = max_rate.max((self.drift(x + 0.5) - self.drift(x - 0.5)).abs());
            x += 0.25;
        }
        AudioSyncInfo { points, total_ms: -self.end_drift / self.fps * 1000.0, max_rate_pct: max_rate * 100.0 }
    }
}

/// WSOLA ile değişken hızda zaman esnetme.
/// `input`: iç içe (interleaved) örnekler, `src_pos(o)`: çıktı örneği `o`'nun
/// kaynaktaki (kesirli) örnek konumu. Hızın 1 olduğu yerlerde çıktı girişin aynısıdır.
pub fn wsola(input: &[f32], ch: usize, sr: u32, out_len: usize, src_pos: &dyn Fn(f64) -> f64) -> Vec<f32> {
    let n_in = input.len() / ch;
    let mut l = ((0.030 * sr as f64) as usize).max(64);
    l += l % 2;
    let h = l / 2;
    let tol = ((0.012 * sr as f64) as i64).max(8);
    // periyodik Hann: yarım örtüşmeyle toplamı tam 1
    let win: Vec<f32> = (0..l).map(|n| (0.5 - 0.5 * (2.0 * std::f64::consts::PI * n as f64 / l as f64).cos()) as f32).collect();
    let mono: Vec<f32> = (0..n_in).map(|i| input[i * ch..i * ch + ch].iter().sum::<f32>() / ch as f32).collect();
    let mget = |i: i64| -> f32 {
        if i >= 0 && (i as usize) < n_in {
            mono[i as usize]
        } else {
            0.0
        }
    };
    let mut out = vec![0f32; (out_len + l) * ch];
    let mut prev: Option<i64> = None;
    let mut o: i64 = -(h as i64);
    while o < out_len as i64 {
        let ideal = src_pos(o as f64).round() as i64;
        // hızın 1 olduğu yerde parça tam yerinden alınır (çıktı = giriş)
        let of = o as f64;
        let identity = (src_pos(of + l as f64) - src_pos(of) - l as f64).abs() < 0.5 && (src_pos(of) - src_pos(of - h as f64) - h as f64).abs() < 0.5;
        let pos = match prev {
            None => ideal,
            _ if identity => ideal,
            Some(p) => {
                let natural = p + h as i64;
                if natural == ideal {
                    natural
                } else {
                    // doğal devamına (önceki parçanın ardından gelen) en çok benzeyen parça
                    let mut best = ideal;
                    let mut best_score = f64::MIN;
                    let step = if l > 512 { 2 } else { 1 };
                    let score = |cand: i64| -> f64 {
                        let mut dot = 0.0f64;
                        let mut e = 0.0f64;
                        let mut i = 0;
                        while i < l {
                            let a = mget(cand + i as i64) as f64;
                            dot += a * mget(natural + i as i64) as f64;
                            e += a * a;
                            i += step;
                        }
                        dot / (e + 1e-9).sqrt()
                    };
                    let mut dlt = -tol;
                    while dlt <= tol {
                        let s = score(ideal + dlt);
                        if s > best_score {
                            best_score = s;
                            best = ideal + dlt;
                        }
                        dlt += 4;
                    }
                    // ince arama
                    let c = best;
                    for dd in -4..=4 {
                        let s = score(c + dd);
                        if s > best_score {
                            best_score = s;
                            best = c + dd;
                        }
                    }
                    best
                }
            }
        };
        for (n, &w) in win.iter().enumerate() {
            let oi = o + n as i64;
            if oi < 0 || oi as usize >= out_len {
                continue;
            }
            let si = pos + n as i64;
            if si < 0 || si as usize >= n_in {
                continue;
            }
            let (oi, si) = (oi as usize, si as usize);
            for c in 0..ch {
                out[oi * ch + c] += input[si * ch + c] * w;
            }
        }
        prev = Some(pos);
        o += h as i64;
    }
    out.truncate(out_len * ch);
    out
}

/// Düzenlenmiş bir ses akışı (ham f32, iç içe)
#[derive(Clone, Debug)]
pub struct EditedAudio {
    pub path: PathBuf,
    pub channels: u32,
    pub sample_rate: u32,
    /// kaynaktaki codec (yeniden kodlamada aynısı seçilir)
    pub src_codec: String,
}

/// Kaynağın `k`. ses akışını ham f32 olarak çözer
fn decode_audio(info: &VideoInfo, k: usize, ch: u32, sr: u32) -> Result<Vec<f32>> {
    let t = tools()?;
    let mut child = Command::new(&t.ffmpeg)
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(&info.path)
        .args(["-map", &format!("0:a:{k}"), "-vn", "-sn", "-dn", "-ac", &ch.to_string(), "-ar", &sr.to_string()])
        .args(["-f", "f32le", "-acodec", "pcm_f32le", "pipe:1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("ffmpeg (ses çözme) başlatılamadı")?;
    let mut bytes = Vec::new();
    BufReader::new(child.stdout.take().unwrap()).read_to_end(&mut bytes)?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!("ses çözülemedi: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect())
}

/// Kaynağın tüm ses akışlarını eşlemeye göre yeniden zamanlar; ham dosyaları `dir`'e yazar
pub fn retime_audio(info: &VideoInfo, map: &TimeMap, dir: &Path) -> Result<Vec<EditedAudio>> {
    let mut out = Vec::new();
    for (k, a) in info.audio.iter().enumerate() {
        let ch = a.channels.max(1);
        let sr = a.sample_rate.max(8000);
        let input = decode_audio(info, k, ch, sr)?;
        let n_in = input.len() / ch as usize;
        let srf = sr as f64;
        // çıktı uzunluğu: kaynağın sonu, eşlemenin sonundaki kaymayla
        let out_len = ((n_in as f64) - map.end_drift / map.fps * srf).max(0.0).round() as usize;
        let src_pos = |o: f64| -> f64 { map.source_time(o / srf) * srf };
        let pcm = wsola(&input, ch as usize, sr, out_len, &src_pos);
        let path = dir.join(format!("audio{k}.f32"));
        let mut w = BufWriter::new(std::fs::File::create(&path).context("ses dosyası yazılamadı")?);
        for s in &pcm {
            w.write_all(&s.to_le_bytes())?;
        }
        w.flush()?;
        out.push(EditedAudio { path, channels: ch, sample_rate: sr, src_codec: a.codec.clone() });
    }
    if out.is_empty() {
        return Err(anyhow!("ses akışı yok"));
    }
    Ok(out)
}

/// Düzenlenmiş ses için kodlayıcı ayarları: kaynakla aynı biçim (PCM kayıpsız kalır)
pub fn edited_codec_args(e: &EditedAudio, mov: bool) -> Vec<String> {
    let s = |x: &str| x.to_string();
    let c = e.src_codec.as_str();
    let aac = || vec![s("aac"), s("-b:a"), format!("{}k", (e.channels.min(2) * 160).max(192))];
    let mut v = match c {
        _ if c.starts_with("pcm_") && mov => vec![s(c)],
        "alac" => vec![s("alac")],
        "flac" if !mov => vec![s("flac")],
        "aac" | "mp3" | "opus" | "vorbis" | "ac3" | "eac3" => aac(),
        _ if mov => vec![s("pcm_s24le")],
        _ => aac(),
    };
    v.insert(0, s("-c:a"));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_is_exact() {
        let sr = 48000;
        let input: Vec<f32> = (0..sr * 2).map(|i| ((i as f32) * 0.01).sin() * 0.5).collect();
        let out = wsola(&input, 1, sr as u32, input.len(), &|o| o);
        let err = input.iter().zip(&out).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(err < 1e-5, "{err}");
    }

    #[test]
    fn ramp_keeps_pitch_and_length() {
        // 440 Hz ton; ortada 40 ms kısaltılır
        let sr = 48000u32;
        let n = sr as usize * 3;
        let input: Vec<f32> = (0..n).map(|i| (2.0 * std::f32::consts::PI * 440.0 * i as f32 / sr as f32).sin() * 0.5).collect();
        let cut = 0.04 * sr as f64;
        let out_len = n - cut as usize;
        let mid = 1.5 * sr as f64;
        let w = 0.8 * sr as f64;
        let pos = move |o: f64| o + cut * ((o - mid) / w + 0.5).clamp(0.0, 1.0);
        let out = wsola(&input, 1, sr, out_len, &pos);
        assert_eq!(out.len(), out_len);
        // perde: sıfır geçişleri saniyede ~880
        let s = &out[(1.3 * sr as f64) as usize..(1.7 * sr as f64) as usize];
        let zc = s.windows(2).filter(|w| (w[0] < 0.0) != (w[1] < 0.0)).count() as f64 / 0.4;
        assert!((zc - 880.0).abs() < 25.0, "{zc}");
        // genlik korunur (tıklama/ezilme yok)
        let peak = s.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        assert!(peak > 0.45 && peak < 0.56, "{peak}");
    }

    #[test]
    fn map_from_plan() {
        // 0..9, kare 5 atılmış: 0,1,2,3,4,6,7,8,9
        let frames: Vec<OutFrame> = (0..10).filter(|&j| j != 5).map(OutFrame::Src).collect();
        let plan = Plan { source_count: 10, frames, ..Default::default() };
        let m = TimeMap::from_plan(&plan, 24.0).unwrap();
        assert!((m.end_drift - 1.0).abs() < 1e-9);
        assert!(m.drift(0.0).abs() < 0.5);
        assert!((m.drift(100.0) - 1.0).abs() < 1e-9);
        // yalnızca değiştirme: ses değişmez
        let frames: Vec<OutFrame> = (0..10).map(|j| if j == 5 { OutFrame::Interp { a: 4, b: 6, t: 0.5 } } else { OutFrame::Src(j) }).collect();
        let plan = Plan { source_count: 10, frames, ..Default::default() };
        assert!(TimeMap::from_plan(&plan, 24.0).is_none());
    }
}
