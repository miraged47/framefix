//! ffmpeg ile kare okuma (analiz için küçük gri kareler ve tam çözünürlüklü YUV kareler).

use super::frame::{Frame, FrameFormat};
use super::probe::VideoInfo;
use super::tools::{tools, FfTools};
use anyhow::{bail, Context, Result};
use std::io::{BufRead, BufReader, Read};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// ffmpeg'in kendi başına kare çoğaltmasını / atmasını kapatan argümanlar.
/// Bu olmadan ffmpeg sabit kare hızı tutturmak için kare çoğaltabilir ve
/// tespiti bozar.
pub fn passthrough_args(t: &FfTools) -> Vec<&'static str> {
    // ffmpeg 5.1+ `-fps_mode` kullanır; daha eskiler `-vsync`.
    let major = t
        .version
        .split_whitespace()
        .nth(2)
        .and_then(|v| v.split(['.', '-']).next())
        .and_then(|v| v.parse::<u32>().ok());
    match major {
        Some(m) if m < 5 => vec!["-vsync", "passthrough"],
        _ => vec!["-fps_mode", "passthrough"],
    }
}

/// Kaynak videodan kare okurken `-i`'den önce verilecek argümanlar: kareler,
/// kapsayıcının "temiz alan" (clap) kutusuna göre değil codec'in kendi boyutunda
/// çözülür. (ffmpeg 7.1 bu kutuyu da uygulayıp ör. 1920x818 videoyu 1920x816
/// verebiliyor; ham kare boyutu tutmayınca kareler kayar.)
pub fn input_args(t: &FfTools) -> Vec<&'static str> {
    if t.apply_cropping {
        vec!["-apply_cropping", "codec"]
    } else {
        vec![]
    }
}

pub fn frame_format(info: &VideoInfo) -> FrameFormat {
    FrameFormat {
        width: info.width,
        height: info.height,
        chroma_sx: info.chroma_sx,
        chroma_sy: info.chroma_sy,
        bit_depth: info.bit_depth,
    }
}

fn spawn_stderr_collector(child: &mut Child) -> (Arc<Mutex<String>>, Option<JoinHandle<()>>) {
    let buf = Arc::new(Mutex::new(String::new()));
    let handle = child.stderr.take().map(|stderr| {
        let b = buf.clone();
        std::thread::spawn(move || {
            let mut r = BufReader::new(stderr);
            let mut line = String::new();
            while let Ok(n) = r.read_line(&mut line) {
                if n == 0 {
                    break;
                }
                let mut g = b.lock().unwrap();
                if g.len() < 64 * 1024 {
                    g.push_str(&line);
                }
                line.clear();
            }
        })
    });
    (buf, handle)
}

/// Tam çözünürlüklü YUV kare okuyucu.
pub struct FrameReader {
    child: Child,
    stdout: BufReader<ChildStdout>,
    fmt: FrameFormat,
    buf: Vec<u8>,
    stderr: Arc<Mutex<String>>,
    _stderr_thread: Option<JoinHandle<()>>,
    pub frames_read: usize,
}

impl FrameReader {
    /// `seek`: saniye cinsinden başlangıç (dosya başına göre), `max_frames`: okunacak en fazla kare
    pub fn open(info: &VideoInfo, seek: Option<f64>, max_frames: Option<usize>) -> Result<Self> {
        let t = tools()?;
        let fmt = frame_format(info);
        let mut cmd = Command::new(&t.ffmpeg);
        cmd.args(["-nostdin", "-hide_banner", "-loglevel", "error"]);
        if let Some(s) = seek {
            if s > 0.0 {
                cmd.args(["-ss", &format!("{s:.6}")]);
            }
        }
        cmd.args(input_args(&t));
        cmd.arg("-i").arg(&info.path);
        cmd.args(["-map", "0:v:0", "-an", "-sn", "-dn"]);
        cmd.args(passthrough_args(&t));
        if let Some(n) = max_frames {
            cmd.args(["-frames:v", &n.to_string()]);
        }
        cmd.args(["-pix_fmt", &info.work_pix_fmt, "-f", "rawvideo", "pipe:1"]);
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().context("ffmpeg (kod çözme) başlatılamadı")?;
        let stdout = BufReader::with_capacity(fmt.raw_bytes().max(1 << 16), child.stdout.take().unwrap());
        let (stderr, th) = spawn_stderr_collector(&mut child);
        Ok(FrameReader {
            child,
            stdout,
            fmt,
            buf: vec![0u8; fmt.raw_bytes()],
            stderr,
            _stderr_thread: th,
            frames_read: 0,
        })
    }

    pub fn format(&self) -> FrameFormat {
        self.fmt
    }

    /// Video beklenenden önce bittiğinde gösterilecek açıklama (ffmpeg'in son mesajlarıyla)
    pub fn short_error(&self, read: usize, need: usize) -> anyhow::Error {
        let tail = self.stderr.lock().unwrap();
        let last: Vec<&str> = tail.lines().rev().take(3).collect();
        let mut msg = format!(
            "Video beklenenden kısa: ffmpeg {read} kare verdi, analizde sayılan {need} kare gerekiyordu"
        );
        if !last.is_empty() {
            msg += &format!(" (ffmpeg: {})", last.into_iter().rev().collect::<Vec<_>>().join(" | "));
        }
        anyhow::anyhow!(msg)
    }

    /// Bir kareyi dönüştürmeden atlar (kare yoksa false)
    pub fn skip_frame(&mut self) -> Result<bool> {
        if read_full(&mut self.stdout, &mut self.buf)? {
            self.frames_read += 1;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub fn next_frame(&mut self) -> Result<Option<Frame>> {
        match read_full(&mut self.stdout, &mut self.buf)? {
            true => {
                self.frames_read += 1;
                Ok(Some(Frame::from_raw(self.fmt, &self.buf)))
            }
            false => {
                let status = self.child.wait()?;
                if !status.success() && self.frames_read == 0 {
                    bail!(
                        "ffmpeg kareleri çözemedi: {}",
                        self.stderr.lock().unwrap().trim()
                    );
                }
                Ok(None)
            }
        }
    }
}

impl Drop for FrameReader {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Tamponu doldurur; dosya sonunda false döner (kısmi kare de dosya sonu sayılır).
fn read_full<R: Read>(r: &mut R, buf: &mut [u8]) -> Result<bool> {
    let mut off = 0;
    while off < buf.len() {
        let n = r.read(&mut buf[off..])?;
        if n == 0 {
            if off > 0 {
                bail!(
                    "ffmpeg'in verdiği kare boyutu videonun bildirdiği boyutla tutmuyor \
                     (son karede {off} / {} bayt geldi). Kareler yanlış hizalanacağı için işlem durduruldu.",
                    buf.len()
                );
            }
            return Ok(false);
        }
        off += n;
    }
    Ok(true)
}

/// Analiz için küçültülmüş gri kare okuyucu. Her karenin sunum zamanını
/// (showinfo filtresiyle) da toplar; bu zamanlar sonradan karelere hızlı
/// atlamak (seek) için kullanılır.
pub struct AnalysisReader {
    child: Child,
    stdout: BufReader<ChildStdout>,
    pub width: usize,
    pub height: usize,
    buf: Vec<u8>,
    pts: Arc<Mutex<Vec<f64>>>,
    stderr_tail: Arc<Mutex<String>>,
    stderr_thread: Option<JoinHandle<()>>,
    pub frames_read: usize,
}

pub fn analysis_dims(info: &VideoInfo, max_dim: usize) -> (usize, usize) {
    let long = info.width.max(info.height);
    if long <= max_dim {
        return (info.width, info.height);
    }
    let f = max_dim as f64 / long as f64;
    let w = ((info.width as f64 * f).round() as usize).max(16);
    let h = ((info.height as f64 * f).round() as usize).max(16);
    (w, h)
}

impl AnalysisReader {
    pub fn open(info: &VideoInfo, max_dim: usize) -> Result<Self> {
        let t = tools()?;
        let (w, h) = analysis_dims(info, max_dim);
        let mut cmd = Command::new(&t.ffmpeg);
        cmd.args(["-nostdin", "-hide_banner", "-loglevel", "info"]);
        cmd.args(input_args(&t));
        cmd.arg("-i").arg(&info.path);
        cmd.args(["-map", "0:v:0", "-an", "-sn", "-dn"]);
        cmd.args(passthrough_args(&t));
        cmd.args([
            "-vf",
            &format!("scale={w}:{h}:flags=area,format=gray,showinfo"),
            "-pix_fmt",
            "gray",
            "-f",
            "rawvideo",
            "pipe:1",
        ]);
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().context("ffmpeg (analiz) başlatılamadı")?;
        let stdout = BufReader::with_capacity(1 << 20, child.stdout.take().unwrap());
        let pts = Arc::new(Mutex::new(Vec::new()));
        let tail = Arc::new(Mutex::new(String::new()));
        let stderr = child.stderr.take().unwrap();
        let (p2, t2) = (pts.clone(), tail.clone());
        let th = std::thread::spawn(move || {
            let mut r = BufReader::new(stderr);
            let mut line = String::new();
            while let Ok(n) = r.read_line(&mut line) {
                if n == 0 {
                    break;
                }
                if line.contains("showinfo") && line.contains(" n:") {
                    if let Some(i) = line.find("pts_time:") {
                        let rest = &line[i + 9..];
                        let tok = rest.split_whitespace().next().unwrap_or("");
                        let v = tok.parse::<f64>().unwrap_or(f64::NAN);
                        p2.lock().unwrap().push(v);
                    }
                } else if !line.contains("showinfo") {
                    let mut g = t2.lock().unwrap();
                    g.push_str(&line);
                    if g.len() > 16 * 1024 {
                        let cut = g.len() - 8 * 1024;
                        *g = g[cut..].to_string();
                    }
                }
                line.clear();
            }
        });
        Ok(AnalysisReader {
            child,
            stdout,
            width: w,
            height: h,
            buf: vec![0u8; w * h],
            pts,
            stderr_tail: tail,
            stderr_thread: Some(th),
            frames_read: 0,
        })
    }

    /// Bir sonraki gri kare (w*h bayt)
    pub fn next_frame(&mut self) -> Result<Option<Vec<u8>>> {
        if read_full(&mut self.stdout, &mut self.buf)? {
            self.frames_read += 1;
            Ok(Some(self.buf.clone()))
        } else {
            let status = self.child.wait()?;
            if !status.success() && self.frames_read == 0 {
                bail!(
                    "ffmpeg videoyu çözemedi: {}",
                    self.stderr_tail.lock().unwrap().trim()
                );
            }
            Ok(None)
        }
    }

    /// Okuma bittikten sonra kare zamanlarını döndürür.
    pub fn finish(mut self) -> Vec<f64> {
        let _ = self.child.wait();
        if let Some(t) = self.stderr_thread.take() {
            let _ = t.join();
        }
        let v = self.pts.lock().unwrap().clone();
        v
    }

    pub fn kill(&mut self) {
        let _ = self.child.kill();
    }
}

impl Drop for AnalysisReader {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
