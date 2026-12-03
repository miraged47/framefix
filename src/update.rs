//! Uygulama içi güncelleme.
//!
//! Yeni sürümler gizli bir GitHub deposunun (`framefix-releases`) "Releases"
//! bölümünde durur. Uygulama, yalnızca o depoyu okuyabilen bir anahtarla son sürüme
//! bakar; daha yeniyse indirir, SHA-256 ile doğrular, kendi yerine kurar ve yeniden açılır.
//! Kaynak kod ayrı bir depodadır; anahtar ona erişemez.
//!
//! Bir sürümde beklenen dosyalar:
//! - `FrameFix-<sürüm>-mac.zip`: içinde `FrameFix.app`
//! - `FrameFix-<sürüm>-mac.zip.sha256`: zip'in SHA-256 özeti (onaltılık)
//!
//! Depo ve anahtar derleme anında verilir: `FRAMEFIX_UPDATE_REPO` (varsayılan
//! `miraged47/framefix-releases`), `FRAMEFIX_UPDATE_TOKEN`. Anahtar yoksa güncelleme kapalıdır.

use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

const API: &str = "https://api.github.com";

fn api_base() -> String {
    // Test sunucusu yalnızca geliştirme derlemelerinde; dağıtılan derlemede adres sabittir
    #[cfg(debug_assertions)]
    if let Ok(u) = std::env::var("FRAMEFIX_TEST_GITHUB_API") {
        return u;
    }
    API.to_string()
}

fn token() -> Option<&'static str> {
    option_env!("FRAMEFIX_UPDATE_TOKEN").map(str::trim).filter(|s| !s.is_empty())
}

fn repo() -> &'static str {
    option_env!("FRAMEFIX_UPDATE_REPO").map(str::trim).filter(|s| !s.is_empty()).unwrap_or("miraged47/framefix-releases")
}

/// Bu derlemede güncelleme açık mı
pub fn enabled() -> bool {
    token().is_some()
}

pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Bulunan yeni sürüm
#[derive(Clone, Debug)]
pub struct UpdateInfo {
    pub version: String,
    /// Sürüm notları (GitHub'daki açıklama)
    pub notes: String,
    pub zip_name: String,
    asset_id: u64,
    pub size: u64,
    sha256: String,
}

/// Güncelleme kontrolünün hatası
#[derive(Debug)]
pub enum CheckError {
    /// Anahtarın süresi dolmuş ya da geçersiz (yeni derleme gerekir)
    Token,
    /// Bağlantı ya da GitHub hatası
    Other(String),
}

impl std::fmt::Display for CheckError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CheckError::Token => write!(
                f,
                "Güncelleme anahtarının süresi dolmuş ya da geçersiz; yeni sürümler görülemiyor. Uygulamanın yeni bir derlemesi gerekiyor."
            ),
            CheckError::Other(m) => write!(f, "{m}"),
        }
    }
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    id: u64,
    name: String,
    size: u64,
}

fn agent(redirects: u32) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(60))
        .redirects(redirects)
        .user_agent(&format!("FrameFix/{}", current_version()))
        .build()
}

fn api_get(path: &str, accept: &str) -> std::result::Result<ureq::Response, CheckError> {
    let tok = token().ok_or_else(|| CheckError::Other("Bu derlemede güncelleme kapalı".into()))?;
    // GitHub dosya indirirken başka bir adrese yönlendirir; anahtar oraya gönderilmesin
    // diye yönlendirme elle izlenir (bkz. download)
    let r = agent(0)
        .get(&format!("{}{path}", api_base()))
        .set("Authorization", &format!("Bearer {tok}"))
        .set("Accept", accept)
        .set("X-GitHub-Api-Version", "2022-11-28")
        .call();
    match r {
        Ok(r) => Ok(r),
        Err(ureq::Error::Status(401, _)) | Err(ureq::Error::Status(403, _)) => Err(CheckError::Token),
        Err(ureq::Error::Status(code, r)) => Err(CheckError::Other(format!(
            "GitHub {code}: {}",
            r.into_string().unwrap_or_default().chars().take(200).collect::<String>()
        ))),
        Err(e) => Err(CheckError::Other(format!("GitHub'a bağlanılamadı: {e}"))),
    }
}

/// "1.10.2" > "1.9.0"
pub fn is_newer(candidate: &str, current: &str) -> bool {
    let parse = |s: &str| -> Vec<u64> {
        s.trim().trim_start_matches(['v', 'V']).split(['.', '-']).map(|p| p.parse().unwrap_or(0)).collect()
    };
    let (a, b) = (parse(candidate), parse(current));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (a.get(i).copied().unwrap_or(0), b.get(i).copied().unwrap_or(0));
        if x != y {
            return x > y;
        }
    }
    false
}

/// Son sürüme bakar; bu sürümden yeniyse bilgisini döndürür
pub fn check() -> std::result::Result<Option<UpdateInfo>, CheckError> {
    let r = match api_get(&format!("/repos/{}/releases/latest", repo()), "application/vnd.github+json") {
        Ok(r) => r,
        // henüz yayımlanmış sürüm yok
        Err(CheckError::Other(m)) if m.starts_with("GitHub 404") => return Ok(None),
        Err(e) => return Err(e),
    };
    let rel: Release = r
        .into_string()
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .ok_or_else(|| CheckError::Other("GitHub yanıtı okunamadı".into()))?;
    let version = rel.tag_name.trim_start_matches(['v', 'V']).to_string();
    if rel.draft || rel.prerelease || !is_newer(&version, current_version()) {
        return Ok(None);
    }
    let zip = rel
        .assets
        .iter()
        .find(|a| a.name.ends_with("-mac.zip"))
        .ok_or_else(|| CheckError::Other(format!("{version} sürümünde kurulum dosyası yok")))?;
    let sum = rel
        .assets
        .iter()
        .find(|a| a.name == format!("{}.sha256", zip.name))
        .ok_or_else(|| CheckError::Other(format!("{version} sürümünde doğrulama dosyası yok")))?;
    let text = fetch_asset(sum.id, 4096).map_err(|e| CheckError::Other(e.to_string()))?;
    let sha256 = String::from_utf8_lossy(&text)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(CheckError::Other("Doğrulama dosyası bozuk".into()));
    }
    Ok(Some(UpdateInfo {
        version,
        notes: rel.body.unwrap_or_default().trim().to_string(),
        zip_name: zip.name.clone(),
        asset_id: zip.id,
        size: zip.size,
        sha256,
    }))
}

/// Sürüm dosyasının indirme bağlantısı (GitHub'ın yönlendirdiği, anahtarsız geçici adres)
fn asset_stream(id: u64) -> Result<Box<dyn Read + Send + Sync>> {
    let r = api_get(&format!("/repos/{}/releases/assets/{id}", repo()), "application/octet-stream")
        .map_err(|e| anyhow!("{e}"))?;
    if (300..400).contains(&r.status()) {
        let loc = r.header("Location").ok_or_else(|| anyhow!("GitHub indirme adresi vermedi"))?.to_string();
        let r2 = agent(5).get(&loc).call().context("Dosya indirilemedi")?;
        Ok(Box::new(r2.into_reader()))
    } else {
        Ok(Box::new(r.into_reader()))
    }
}

fn fetch_asset(id: u64, max: u64) -> Result<Vec<u8>> {
    let mut v = Vec::new();
    asset_stream(id)?.take(max).read_to_end(&mut v)?;
    Ok(v)
}

/// Güncellemelerin indirildiği klasör
pub fn cache_dir() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    if cfg!(target_os = "macos") {
        home.join("Library/Caches/FrameFix/updates")
    } else {
        home.join(".cache/framefix/updates")
    }
}

/// Zip'i indirir ve SHA-256'sını doğrular. `done`: indirilen bayt (ilerleme için)
pub fn download(info: &UpdateInfo, done: &AtomicU64, cancel: &AtomicBool) -> Result<PathBuf> {
    let dir = cache_dir();
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(&info.zip_name);
    // daha önce indirilmiş ve sağlamsa yeniden indirilmez
    if path.is_file() {
        if file_sha256(&path).ok().as_deref() == Some(info.sha256.as_str()) {
            done.store(info.size, Ordering::Relaxed);
            return Ok(path);
        }
        let _ = std::fs::remove_file(&path);
    }
    let part = dir.join(format!("{}.part", info.zip_name));
    let mut reader = asset_stream(info.asset_id)?;
    let mut f = std::fs::File::create(&part)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        if cancel.load(Ordering::Relaxed) {
            drop(f);
            let _ = std::fs::remove_file(&part);
            bail!("İndirme iptal edildi");
        }
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        f.write_all(&buf[..n])?;
        done.fetch_add(n as u64, Ordering::Relaxed);
    }
    f.sync_all()?;
    drop(f);
    let got: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if got != info.sha256 {
        let _ = std::fs::remove_file(&part);
        bail!("İndirilen dosya doğrulanamadı (bozuk ya da eksik indi). Yeniden deneyin.");
    }
    std::fs::rename(&part, &path)?;
    Ok(path)
}

fn file_sha256(p: &Path) -> Result<String> {
    let mut f = std::fs::File::open(p)?;
    let mut h = Sha256::new();
    std::io::copy(&mut f, &mut h)?;
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Çalışan uygulamanın paketi (…/FrameFix.app)
pub fn running_bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let bundle = exe.parent()?.parent()?.parent()?.to_path_buf();
    (bundle.extension().map(|e| e == "app").unwrap_or(false) && bundle.join("Contents/Info.plist").exists())
        .then_some(bundle)
}

/// İndirilen zip'teki uygulamayı çalışan uygulamanın yerine kurar; kurulan paketi döndürür.
/// Her şey uygulamanın bulunduğu klasörde (ör. /Applications) yapılır: zip oradaki gizli bir
/// klasöre açılır, eski paket kenara alınıp yenisi yerine konur. Bir adım olmazsa eskisi geri konur.
#[cfg(target_os = "macos")]
pub fn install(zip: &Path, version: &str) -> Result<PathBuf> {
    use std::process::Command;
    let target = running_bundle().ok_or_else(|| anyhow!("Uygulama bir .app paketi içinden çalışmıyor; elle kurun"))?;
    let parent = target.parent().ok_or_else(|| anyhow!("Uygulama klasörü bulunamadı"))?.to_path_buf();
    let stage = parent.join(format!(".FrameFix-guncelleme-{version}"));
    let _ = std::fs::remove_dir_all(&stage);
    // Klasöre yazılamıyorsa hiçbir şeye dokunmadan durulur
    std::fs::create_dir(&stage).map_err(|e| {
        anyhow!(
            "{} klasörüne yazma izniniz yok ({}). İndirilen güncellemeyi elle kurabilirsiniz: zip'i açıp FrameFix'i Uygulamalar klasörüne sürükleyin.",
            parent.display(),
            e.kind()
        )
    })?;
    let r = (|| -> Result<()> {
        let st = Command::new("/usr/bin/ditto").args(["-x", "-k"]).arg(zip).arg(&stage).status()?;
        if !st.success() {
            bail!("Güncelleme dosyası açılamadı");
        }
        let new_app = stage.join("FrameFix.app");
        if !new_app.join("Contents/MacOS/framefix").exists() {
            bail!("Güncelleme dosyasında FrameFix.app yok");
        }
        // Paketteki sürüm beklenen sürüm mü
        let out = Command::new("/usr/libexec/PlistBuddy")
            .args(["-c", "Print :CFBundleShortVersionString"])
            .arg(new_app.join("Contents/Info.plist"))
            .output()?;
        let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if v != version {
            bail!("Güncelleme dosyasındaki sürüm ({v}) beklenen sürüm ({version}) değil");
        }
        // Uygulamanın kendi indirdiği dosyada karantina işareti olmaz; yine de temizlenir
        let _ = Command::new("/usr/bin/xattr").args(["-dr", "com.apple.quarantine"]).arg(&new_app).status();
        swap_bundle(&new_app, &target)
    })();
    let _ = std::fs::remove_dir_all(&stage);
    r?;
    let _ = std::fs::remove_file(zip);
    Ok(target)
}

/// `target` paketini `new_app` ile değiştirir (ikisi aynı birimde olmalı). Olmazsa eskisi geri konur.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn swap_bundle(new_app: &Path, target: &Path) -> Result<()> {
    let name = target.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let old = target.with_file_name(format!(".{name}-eski"));
    let _ = std::fs::remove_dir_all(&old);
    std::fs::rename(target, &old).map_err(|e| anyhow!("Eski sürüm kenara alınamadı: {e}"))?;
    if let Err(e) = std::fs::rename(new_app, target) {
        let _ = std::fs::rename(&old, target);
        bail!("Yeni sürüm yerine konamadı: {e}");
    }
    // Çalışan eski sürüm silinse de süreç sonuna kadar çalışır
    let _ = std::fs::remove_dir_all(&old);
    Ok(())
}

/// Bu sürümün daha önce indirilmiş (doğrulanmış) zip'i
pub fn downloaded(info: &UpdateInfo) -> Option<PathBuf> {
    let p = cache_dir().join(&info.zip_name);
    p.is_file().then_some(p)
}

/// Dosyayı Finder'da gösterir
pub fn reveal(p: &Path) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("/usr/bin/open").arg("-R").arg(p).status();
    #[cfg(not(target_os = "macos"))]
    let _ = std::process::Command::new("xdg-open").arg(p.parent().unwrap_or(p)).status();
}

#[cfg(not(target_os = "macos"))]
pub fn install(_zip: &Path, _version: &str) -> Result<PathBuf> {
    bail!("Uygulama içi kurulum yalnızca macOS'ta")
}

/// Uygulamayı yeniden açar ve bu süreci bitirir
pub fn relaunch(bundle: &Path) -> ! {
    let b = bundle.display().to_string().replace('\'', "'\\''");
    let _ = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(format!("sleep 1; /usr/bin/open -n '{b}'"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    std::process::exit(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert!(is_newer("1.7.0", "1.6.0"));
        assert!(is_newer("v1.10.0", "1.9.9"));
        assert!(is_newer("2.0", "1.99.99"));
        assert!(!is_newer("1.6.0", "1.6.0"));
        assert!(!is_newer("1.5.9", "1.6.0"));
        assert!(is_newer("1.6.1", "1.6"));
    }

    #[test]
    fn swap() {
        let d = std::env::temp_dir().join(format!("ff-swap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let target = d.join("FrameFix.app");
        let new_app = d.join(".stage/FrameFix.app");
        std::fs::create_dir_all(target.join("Contents")).unwrap();
        std::fs::create_dir_all(new_app.join("Contents")).unwrap();
        std::fs::write(target.join("Contents/v"), "old").unwrap();
        std::fs::write(new_app.join("Contents/v"), "new").unwrap();
        swap_bundle(&new_app, &target).unwrap();
        assert_eq!(std::fs::read_to_string(target.join("Contents/v")).unwrap(), "new");
        assert!(!d.join(".FrameFix.app-eski").exists());
        // yeni paket yoksa eskisi yerinde kalır
        assert!(swap_bundle(&d.join("yok.app"), &target).is_err());
        assert_eq!(std::fs::read_to_string(target.join("Contents/v")).unwrap(), "new");
        let _ = std::fs::remove_dir_all(&d);
    }
}
