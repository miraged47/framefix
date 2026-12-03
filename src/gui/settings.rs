//! Kullanıcı ayarlarının diske kaydedilmesi.

use framefix::video::Codec;
use framefix::Sensitivity;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Settings {
    pub codec: Codec,
    pub sensitivity: Sensitivity,
    pub ffmpeg_dir: Option<PathBuf>,
    pub rife_exe: Option<PathBuf>,
    /// Harici rife-ncnn-vulkan kullan
    pub use_rife: bool,
    /// Gömülü RIFE'yi kapat, yalnızca optik akış
    pub flow_only: bool,
    pub last_dir: Option<PathBuf>,
    /// Kayıpsız dışa aktarma: dokunulmayan kareler kaynaktan aynen
    pub lossless: bool,
    /// Toplu dışa aktarmada kayıt klasörü (yoksa her videonun kendi klasörü)
    pub out_dir: Option<PathBuf>,
    /// Kayıttan sonra rapor dosyası (.txt + .json) yaz; toplu kayıtta tek rapor
    pub write_report: bool,
    /// Kare atılan/eklenen noktalarda sesi de kısalt/uzat (dudak senkronu)
    pub audio_sync: bool,
    /// Süreyi koru: çıktı kaynakla aynı sayıda kare, ses ve timecode olduğu gibi
    pub keep_duration: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            codec: Codec::ProRes422HQ,
            sensitivity: Sensitivity::Normal,
            ffmpeg_dir: None,
            rife_exe: None,
            use_rife: false,
            flow_only: false,
            last_dir: None,
            lossless: true,
            out_dir: None,
            write_report: false,
            audio_sync: true,
            keep_duration: true,
        }
    }
}

fn config_path() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let dir = if cfg!(target_os = "macos") {
        home.join("Library/Application Support/FrameFix")
    } else {
        home.join(".config/framefix")
    };
    Some(dir.join("settings.json"))
}

impl Settings {
    pub fn load() -> Settings {
        config_path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        if let Some(p) = config_path() {
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            if let Ok(s) = serde_json::to_vec_pretty(self) {
                let _ = std::fs::write(p, s);
            }
        }
    }
}
