//! Düzeltilmiş kareleri ffmpeg'e aktarıp kodlama ve orijinal sesi ekleme.

use super::frame::Frame;
use super::probe::VideoInfo;
use super::tools::{tools, FfTools};
use crate::audio::{edited_codec_args, EditedAudio};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Codec {
    ProRes422HQ,
    ProRes422,
    H264,
    Hevc,
}

impl Codec {
    pub const ALL: [Codec; 4] = [Codec::ProRes422HQ, Codec::ProRes422, Codec::H264, Codec::Hevc];

    pub fn label(&self) -> &'static str {
        match self {
            Codec::ProRes422HQ => "ProRes 422 HQ (.mov) — kurgu için önerilen",
            Codec::ProRes422 => "ProRes 422 (.mov)",
            Codec::H264 => "H.264 yüksek kalite (.mp4)",
            Codec::Hevc => "HEVC / H.265 yüksek kalite (.mp4)",
        }
    }
    pub fn short(&self) -> &'static str {
        match self {
            Codec::ProRes422HQ => "ProRes 422 HQ",
            Codec::ProRes422 => "ProRes 422",
            Codec::H264 => "H.264",
            Codec::Hevc => "HEVC",
        }
    }
    pub fn extension(&self) -> &'static str {
        match self {
            Codec::ProRes422HQ | Codec::ProRes422 => "mov",
            Codec::H264 | Codec::Hevc => "mp4",
        }
    }
    pub fn from_name(s: &str) -> Option<Codec> {
        match s.to_ascii_lowercase().as_str() {
            "prores" | "prores_hq" | "proreshq" | "prores422hq" => Some(Codec::ProRes422HQ),
            "prores422" | "prores_std" => Some(Codec::ProRes422),
            "h264" | "x264" | "avc" => Some(Codec::H264),
            "hevc" | "h265" | "x265" => Some(Codec::Hevc),
            _ => None,
        }
    }
}

fn video_args(t: &FfTools, info: &VideoInfo, codec: Codec) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    let s = |x: &str| x.to_string();
    // Donanım kodlayıcılar için hedef bit hızı (yalnızca yazılım kodlayıcı yoksa)
    let px_rate = info.width as f64 * info.height as f64 * info.fps();
    let src_br = info.bit_rate.unwrap_or(0) as f64;
    match codec {
        Codec::ProRes422HQ | Codec::ProRes422 => {
            let profile = if codec == Codec::ProRes422HQ { "3" } else { "2" };
            if t.has_encoder("prores_ks") {
                a.extend([s("-c:v"), s("prores_ks"), s("-profile:v"), s(profile), s("-vendor"), s("apl0")]);
            } else {
                a.extend([s("-c:v"), s("prores"), s("-profile:v"), s(profile)]);
            }
            a.extend([s("-pix_fmt"), s("yuv422p10le")]);
        }
        Codec::H264 => {
            if t.has_encoder("libx264") {
                a.extend([
                    s("-c:v"), s("libx264"), s("-preset"), s("slow"), s("-crf"), s("15"),
                    s("-pix_fmt"), s("yuv420p"), s("-profile:v"), s("high"),
                ]);
            } else {
                let br = (px_rate * 0.30).max(src_br * 2.5).max(8e6);
                a.extend([
                    s("-c:v"), s("h264_videotoolbox"), s("-b:v"), format!("{}", br as u64),
                    s("-pix_fmt"), s("yuv420p"), s("-profile:v"), s("high"),
                ]);
            }
        }
        Codec::Hevc => {
            let pf = if info.bit_depth > 8 { "yuv420p10le" } else { "yuv420p" };
            if t.has_encoder("libx265") {
                a.extend([
                    s("-c:v"), s("libx265"), s("-preset"), s("medium"), s("-crf"), s("16"),
                    s("-pix_fmt"), s(pf), s("-x265-params"), s("log-level=error"),
                ]);
            } else {
                let br = (px_rate * 0.20).max(src_br * 2.0).max(6e6);
                a.extend([s("-c:v"), s("hevc_videotoolbox"), s("-b:v"), format!("{}", br as u64), s("-pix_fmt"), s(pf)]);
            }
            a.extend([s("-tag:v"), s("hvc1")]);
        }
    }
    // Renk etiketlerini koru
    a.extend(color_args(info));
    a
}

/// Kaynağın renk etiketlerini çıktıya taşıyan argümanlar
pub fn color_args(info: &VideoInfo) -> Vec<String> {
    let mut a = Vec::new();
    let s = |x: &str| x.to_string();
    if let Some(v) = &info.color_range {
        a.extend([s("-color_range"), v.clone()]);
    }
    if let Some(v) = &info.color_space {
        a.extend([s("-colorspace"), v.clone()]);
    }
    if let Some(v) = &info.color_transfer {
        a.extend([s("-color_trc"), v.clone()]);
    }
    if let Some(v) = &info.color_primaries {
        a.extend([s("-color_primaries"), v.clone()]);
    }
    a
}

fn audio_args(info: &VideoInfo, mov: bool) -> Vec<String> {
    if info.audio.is_empty() {
        return vec![];
    }
    let copy_ok: &[&str] = if mov {
        &["aac", "alac", "mp3", "ac3", "pcm_s16le", "pcm_s24le", "pcm_s32le", "pcm_f32le", "pcm_s16be", "pcm_s24be"]
    } else {
        &["aac", "mp3", "alac", "ac3", "eac3", "opus", "flac"]
    };
    let all_copy = info.audio.iter().all(|a| copy_ok.contains(&a.codec.as_str()));
    let mut v = vec!["-map".to_string(), "1:a?".to_string()];
    if all_copy {
        v.extend(["-c:a".into(), "copy".into()]);
    } else if mov {
        v.extend(["-c:a".into(), "pcm_s24le".into()]);
    } else {
        v.extend(["-c:a".into(), "aac".into(), "-b:a".into(), "320k".into()]);
    }
    v
}

pub struct Encoder {
    child: Child,
    stdin: Option<BufWriter<ChildStdin>>,
    raw: Vec<u8>,
    stderr: Arc<Mutex<String>>,
    stderr_thread: Option<JoinHandle<()>>,
    pub frames_written: usize,
}

impl Encoder {
    /// `edited`: dudak senkronu için yeniden zamanlanmış ses (yoksa kaynağın sesi aynen)
    pub fn open(info: &VideoInfo, output: &Path, codec: Codec, edited: Option<&[EditedAudio]>) -> Result<Self> {
        let t = tools()?;
        let ext = output
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let mov = ext == "mov" || matches!(codec, Codec::ProRes422HQ | Codec::ProRes422);
        Self::spawn(&t, info, output, video_args(&t, info, codec), true, mov, edited)
    }

    /// Kayıpsız dışa aktarmanın yeniden kodlanan parçaları için: sessiz, verilen
    /// kodlayıcı ayarlarıyla
    pub fn open_segment(info: &VideoInfo, output: &Path, vargs: Vec<String>, mov: bool) -> Result<Self> {
        let t = tools()?;
        Self::spawn(&t, info, output, vargs, false, mov, None)
    }

    /// Ham (f32) sesi verilen biçimde bir ses dosyasına kodlar (kayıpsız modda ses izi için)
    pub fn encode_audio_file(e: &EditedAudio, output: &Path, mov: bool) -> Result<()> {
        let t = tools()?;
        let out = Command::new(&t.ffmpeg)
            .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
            .args(["-f", "f32le", "-ar", &e.sample_rate.to_string(), "-ac", &e.channels.to_string(), "-i"])
            .arg(&e.path)
            .args(["-map", "0:a"])
            .args(edited_codec_args(e, mov))
            .args(["-f", if mov { "mov" } else { "mp4" }])
            .arg(output)
            .stdin(Stdio::null())
            .output()
            .context("ffmpeg (ses kodlama) başlatılamadı")?;
        if !out.status.success() {
            bail!("ses kodlanamadı: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(())
    }

    fn spawn(
        t: &FfTools,
        info: &VideoInfo,
        output: &Path,
        vargs: Vec<String>,
        with_audio: bool,
        mov: bool,
        edited: Option<&[EditedAudio]>,
    ) -> Result<Self> {
        let with_audio = with_audio && !info.audio.is_empty();
        let mut cmd = Command::new(&t.ffmpeg);
        cmd.args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"]);
        cmd.args([
            "-f", "rawvideo",
            "-pix_fmt", &info.work_pix_fmt,
            "-s", &format!("{}x{}", info.width, info.height),
            "-framerate", &format!("{}/{}", info.fps_num, info.fps_den),
        ]);
        // Ham karelere kaynağın renk bilgisi (aralık, matris, aktarım, renk uzayı) girişte de
        // verilir. Verilmezse ffmpeg 7.1+ etiketsiz girişi çıkıştaki etikete (ör. BT.709)
        // "dönüştürür": parlaklık birkaç seviye kayar ve kopyalanan karelerle yeniden
        // kodlananlar arasında titreme olur.
        cmd.args(color_args(info));
        cmd.args(["-i", "pipe:0"]);
        if with_audio {
            cmd.arg("-i").arg(&info.path);
        }
        let edited = edited.filter(|e| with_audio && !e.is_empty());
        if let Some(ed) = edited {
            for e in ed {
                cmd.args(["-f", "f32le", "-ar", &e.sample_rate.to_string(), "-ac", &e.channels.to_string(), "-i"]);
                cmd.arg(&e.path);
            }
        }
        cmd.args(["-map", "0:v:0"]);
        cmd.args(vargs);
        // kaynağın başlangıç zaman kodu korunur (MOV/MP4'e tmcd izi yazılır)
        if let Some(tc) = &info.timecode {
            cmd.args(["-timecode", tc]);
        }
        if with_audio {
            match edited {
                Some(ed) => {
                    for (k, e) in ed.iter().enumerate() {
                        cmd.args(["-map", &format!("{}:a:0", k + 2)]);
                        let mut a = edited_codec_args(e, mov);
                        a[0] = format!("-c:a:{k}");
                        if a.len() > 2 && a[2] == "-b:a" {
                            a[2] = format!("-b:a:{k}");
                        }
                        cmd.args(a);
                        // dil gibi akış bilgileri kaynaktan
                        cmd.args([format!("-map_metadata:s:a:{k}"), format!("1:s:a:{k}")]);
                    }
                }
                None => {
                    cmd.args(audio_args(info, mov));
                }
            }
            cmd.args(["-map_metadata", "1"]);
            cmd.args(["-movflags", "+faststart"]);
        } else {
            cmd.arg("-an");
        }
        if mov {
            cmd.args(["-f", "mov"]);
        } else {
            cmd.args(["-f", "mp4"]);
        }
        cmd.arg(output);
        cmd.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
        let mut child = cmd.spawn().context("ffmpeg (kodlama) başlatılamadı")?;
        let stdin = BufWriter::with_capacity(1 << 20, child.stdin.take().unwrap());
        let buf = Arc::new(Mutex::new(String::new()));
        let stderr = child.stderr.take().unwrap();
        let b2 = buf.clone();
        let th = std::thread::spawn(move || {
            let mut r = BufReader::new(stderr);
            let mut line = String::new();
            while let Ok(n) = r.read_line(&mut line) {
                if n == 0 {
                    break;
                }
                let mut g = b2.lock().unwrap();
                if g.len() < 32 * 1024 {
                    g.push_str(&line);
                }
                line.clear();
            }
        });
        Ok(Encoder {
            child,
            stdin: Some(stdin),
            raw: Vec::new(),
            stderr: buf,
            stderr_thread: Some(th),
            frames_written: 0,
        })
    }

    pub fn write(&mut self, f: &Frame) -> Result<()> {
        f.write_raw(&mut self.raw);
        let w = self.stdin.as_mut().expect("kodlayıcı kapalı");
        if let Err(e) = w.write_all(&self.raw) {
            let msg = self.wait_error();
            bail!("Kodlayıcı hatası: {e}. {msg}");
        }
        self.frames_written += 1;
        Ok(())
    }

    fn wait_error(&mut self) -> String {
        self.stdin.take();
        let _ = self.child.wait();
        if let Some(t) = self.stderr_thread.take() {
            let _ = t.join();
        }
        self.stderr.lock().unwrap().trim().to_string()
    }

    pub fn finish(mut self) -> Result<()> {
        if let Some(mut w) = self.stdin.take() {
            w.flush().ok();
        }
        let status = self.child.wait()?;
        if let Some(t) = self.stderr_thread.take() {
            let _ = t.join();
        }
        if !status.success() {
            bail!("ffmpeg kodlama başarısız: {}", self.stderr.lock().unwrap().trim());
        }
        Ok(())
    }

    pub fn abort(mut self) {
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        if self.stdin.is_some() {
            self.stdin.take();
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}
