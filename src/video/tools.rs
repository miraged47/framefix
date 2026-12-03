//! ffmpeg / ffprobe ikililerini bulma.
//!
//! Finder'dan açılan macOS uygulamaları kabuğun PATH'ini devralmaz, bu yüzden
//! Homebrew'un yaygın kurulum yerlerini de tek tek kontrol ediyoruz.

use anyhow::{anyhow, Result};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{OnceLock, RwLock};

#[derive(Debug, Clone)]
pub struct FfTools {
    pub ffmpeg: PathBuf,
    /// ffprobe isteğe bağlı: yoksa video bilgisi ffmpeg çıktısından okunur
    pub ffprobe: Option<PathBuf>,
    /// `ffmpeg -encoders` çıktısında bulunan kodlayıcılar (ör. "libx264", "prores_ks")
    pub encoders: Vec<String>,
    pub version: String,
    /// ffmpeg 7.1+ `-apply_cropping` seçeneğini tanıyor
    #[doc(hidden)]
    pub apply_cropping: bool,
}

impl FfTools {
    pub fn has_encoder(&self, name: &str) -> bool {
        self.encoders.iter().any(|e| e == name)
    }
}

static TOOLS: OnceLock<RwLock<Option<FfTools>>> = OnceLock::new();
static OVERRIDE_DIR: OnceLock<RwLock<Option<PathBuf>>> = OnceLock::new();

fn tools_cell() -> &'static RwLock<Option<FfTools>> {
    TOOLS.get_or_init(|| RwLock::new(None))
}

/// Kullanıcının ayarlardan seçtiği ffmpeg klasörü (ffmpeg ve ffprobe aynı klasörde olmalı).
pub fn set_override_dir(dir: Option<PathBuf>) {
    let cell = OVERRIDE_DIR.get_or_init(|| RwLock::new(None));
    *cell.write().unwrap() = dir;
    *tools_cell().write().unwrap() = None;
}

fn override_dir() -> Option<PathBuf> {
    OVERRIDE_DIR
        .get_or_init(|| RwLock::new(None))
        .read()
        .unwrap()
        .clone()
}

/// Bir ikiliyi aramak için aday klasörler (öncelik sırasıyla).
pub fn candidate_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(d) = override_dir() {
        dirs.push(d);
    }
    if let Ok(d) = std::env::var("FRAMEFIX_FFMPEG_DIR") {
        dirs.push(PathBuf::from(d));
    }
    // .app paketinin içine gömülü ffmpeg: Contents/MacOS/framefix -> Contents/Resources/bin
    if let Ok(exe) = std::env::current_exe() {
        let exe = exe.canonicalize().unwrap_or(exe);
        if let Some(dir) = exe.parent() {
            dirs.push(dir.join("../Resources/bin"));
            dirs.push(dir.to_path_buf());
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    for d in [
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/opt/local/bin",
        "/usr/bin",
        "/snap/bin",
    ] {
        dirs.push(PathBuf::from(d));
    }
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        dirs.push(home.join("bin"));
        dirs.push(home.join(".local/bin"));
        dirs.push(home.join("Applications"));
    }
    dirs
}

pub fn find_binary(name: &str) -> Option<PathBuf> {
    for dir in candidate_dirs() {
        let p = dir.join(name);
        if is_executable(&p) {
            return Some(p.canonicalize().unwrap_or(p));
        }
    }
    None
}

fn is_executable(p: &Path) -> bool {
    match std::fs::metadata(p) {
        Ok(m) => {
            if !m.is_file() {
                return false;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                m.permissions().mode() & 0o111 != 0
            }
            #[cfg(not(unix))]
            {
                true
            }
        }
        Err(_) => false,
    }
}

/// İkili gerçekten çalışıyor mu? (macOS'ta karantina/Gatekeeper engelleyebilir)
fn runs(p: &Path) -> Option<String> {
    let out = Command::new(p).args(["-hide_banner", "-version"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).lines().next().unwrap_or("").to_string())
}

fn detect() -> Result<FfTools> {
    // Çalışan ilk ffmpeg'i seç (bulunup çalışmayanları atla)
    let mut found_but_blocked: Option<PathBuf> = None;
    let mut chosen: Option<(PathBuf, String)> = None;
    for dir in candidate_dirs() {
        let p = dir.join("ffmpeg");
        if !is_executable(&p) {
            continue;
        }
        let p = p.canonicalize().unwrap_or(p);
        match runs(&p) {
            Some(v) => {
                chosen = Some((p, v));
                break;
            }
            None => {
                found_but_blocked.get_or_insert(p);
            }
        }
    }
    let (ffmpeg, version) = match chosen {
        Some(c) => c,
        None => {
            return Err(match found_but_blocked {
                Some(p) => anyhow!(
                    "ffmpeg bulundu ama çalıştırılamadı ({}). macOS engellemiş olabilir: Terminal'de \
                     `xattr -cr /Applications/FrameFix.app` çalıştırıp uygulamayı yeniden açın.",
                    p.display()
                ),
                None => anyhow!(
                    "ffmpeg bulunamadı. Terminalde `brew install ffmpeg` ile kurun \
                     ya da Ayarlar'dan ffmpeg klasörünü seçin."
                ),
            })
        }
    };
    // ffprobe: önce ffmpeg ile aynı klasörde, sonra diğer yerlerde
    let mut ffprobe = ffmpeg
        .parent()
        .map(|d| d.join("ffprobe"))
        .filter(|p| is_executable(p) && runs(p).is_some());
    if ffprobe.is_none() {
        ffprobe = candidate_dirs()
            .into_iter()
            .map(|d| d.join("ffprobe"))
            .find(|p| is_executable(p) && runs(p).is_some());
    }
    if std::env::var_os("FRAMEFIX_NO_FFPROBE").is_some() {
        ffprobe = None;
    }

    let out = Command::new(&ffmpeg)
        .args(["-hide_banner", "-encoders"])
        .output()
        .map_err(|e| anyhow!("ffmpeg çalıştırılamadı: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut encoders = Vec::new();
    for line in text.lines() {
        let line = line.trim_start();
        // " V....D libx264  ..." biçimi
        let mut parts = line.split_whitespace();
        if let (Some(flags), Some(name)) = (parts.next(), parts.next()) {
            if flags.len() == 6 && (flags.starts_with('V') || flags.starts_with('A')) {
                encoders.push(name.to_string());
            }
        }
    }
    // ffmpeg 7.1+ kapsayıcıdaki "temiz alan" (clap) kırpmasını da uygular: kareler
    // videonun bildirdiği boyuttan küçük çıkabilir. Seçenek varsa yalnızca codec'in
    // kendi kırpması kullanılır (eski sürümlerle ve kaynak akışla aynı boyut).
    let apply_cropping = Command::new(&ffmpeg)
        .args(["-hide_banner", "-h", "full"])
        .output()
        // komut satırı seçeneği satır başında yazılır; girintili olan, eski sürümlerde de
        // bulunan aynı adlı codec ayarıdır (yalnızca açık/kapalı alır)
        .map(|o| String::from_utf8_lossy(&o.stdout).lines().any(|l| l.starts_with("-apply_cropping")))
        .unwrap_or(false);
    Ok(FfTools { ffmpeg, ffprobe, encoders, version, apply_cropping })
}

/// ffmpeg araçlarını döndürür (ilk çağrıda arar, sonra önbellekten verir).
pub fn tools() -> Result<FfTools> {
    if let Some(t) = tools_cell().read().unwrap().as_ref() {
        return Ok(t.clone());
    }
    let t = detect()?;
    *tools_cell().write().unwrap() = Some(t.clone());
    Ok(t)
}
