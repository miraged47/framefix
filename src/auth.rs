//! Şirket Google hesabıyla giriş.
//!
//! FrameFix yalnızca şirket içinde kullanılsın diye uygulama açılırken şirketin
//! Google hesabıyla giriş ister. Giriş, Google'ın masaüstü uygulamaları için önerdiği
//! yolla yapılır: tarayıcıda Google'ın kendi giriş sayfası açılır, sonuç uygulamanın
//! bilgisayarda kısa süreliğine dinlediği yerel bir adrese (127.0.0.1) döner (PKCE ile).
//!
//! - Yalnızca derlemede verilen alan adlarındaki (ör. şirket.com) Google Workspace
//!   hesapları kabul edilir: kimlik belgesindeki `hd` ve e-posta alan adı denetlenir.
//!   Google tarafında "Internal" kitle seçildiyse şirket dışı hesaplar zaten Google'ın
//!   ekranında reddedilir; bu denetim ikinci kattır.
//! - Oturum (yenileme belirteci) macOS Anahtar Zinciri'nde saklanır. Her açılışta
//!   Google'a sorulur: hesap kapatıldıysa ya da izin kaldırıldıysa uygulama kilitlenir.
//!   İnternet yoksa son başarılı doğrulamadan sonra [`OFFLINE_GRACE_DAYS`] gün açılır.
//! - Bağlantılar uygulamaya gömülü kök sertifikalarla (webpki-roots) doğrulanır;
//!   bilgisayara sonradan eklenen bir sertifikayla araya girilemez.
//!
//! İstemci kimliği ve alan adları derleme anında ortam değişkenleriyle verilir:
//! `FRAMEFIX_GOOGLE_CLIENT_ID`, `FRAMEFIX_GOOGLE_CLIENT_SECRET`, `FRAMEFIX_ALLOWED_DOMAINS`
//! (virgülle ayrılmış). Verilmezse giriş kapalıdır (geliştirme derlemesi).

use anyhow::{anyhow, bail, Context, Result};
use base64::engine::general_purpose::{URL_SAFE_NO_PAD, STANDARD};
use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// İnternet yokken son başarılı doğrulamadan sonra kaç gün açılabilir
pub const OFFLINE_GRACE_DAYS: u64 = 7;
/// Tarayıcıda girişin tamamlanması için beklenen en uzun süre
const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);

const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const REVOKE_URL: &str = "https://oauth2.googleapis.com/revoke";

/// Derlemede verilen giriş ayarları
#[derive(Clone, Debug)]
pub struct Config {
    pub client_id: String,
    pub client_secret: Option<String>,
    /// İzin verilen alan adları (küçük harf)
    pub domains: Vec<String>,
    auth_url: String,
    token_url: String,
}

impl Config {
    /// Kabul edilen alan adları, kullanıcıya gösterilecek biçimde ("@a.com, @b.com")
    pub fn domains_text(&self) -> String {
        self.domains.iter().map(|d| format!("@{d}")).collect::<Vec<_>>().join(", ")
    }
}

/// Giriş açık mı (derlemede istemci kimliği ve alan adı verildi mi)
pub fn config() -> Option<Config> {
    let id = option_env!("FRAMEFIX_GOOGLE_CLIENT_ID").map(str::trim).filter(|s| !s.is_empty())?;
    let domains: Vec<String> = option_env!("FRAMEFIX_ALLOWED_DOMAINS")
        .unwrap_or("")
        .split(',')
        .map(|d| d.trim().trim_start_matches('@').to_ascii_lowercase())
        .filter(|d| !d.is_empty())
        .collect();
    if domains.is_empty() {
        return None;
    }
    let secret = option_env!("FRAMEFIX_GOOGLE_CLIENT_SECRET").map(str::trim).filter(|s| !s.is_empty());
    // Test sunucusu yalnızca geliştirme derlemelerinde kullanılabilir; dağıtılan
    // derlemede adresler sabittir (aksi hâlde sahte bir sunucuyla giriş atlanabilirdi).
    #[cfg(debug_assertions)]
    let (auth_url, token_url) = (
        std::env::var("FRAMEFIX_TEST_AUTH_URL").unwrap_or_else(|_| AUTH_URL.into()),
        std::env::var("FRAMEFIX_TEST_TOKEN_URL").unwrap_or_else(|_| TOKEN_URL.into()),
    );
    #[cfg(not(debug_assertions))]
    let (auth_url, token_url) = (AUTH_URL.to_string(), TOKEN_URL.to_string());
    Some(Config {
        client_id: id.to_string(),
        client_secret: secret.map(str::to_string),
        domains,
        auth_url,
        token_url,
    })
}

/// Kayıtlı oturum
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Session {
    pub email: String,
    #[serde(default)]
    pub name: Option<String>,
    refresh_token: String,
    /// Google'ın oturumu son doğruladığı an (unix saniye)
    last_ok: u64,
}

/// Açılıştaki denetimin sonucu
#[derive(Clone, Debug)]
pub enum Status {
    /// Giriş açık değil (geliştirme derlemesi)
    Disabled,
    /// Oturum geçerli. `offline`: internet yok, son doğrulamadan beri gün sayısı
    Ok { session: Session, offline_days: Option<u64> },
    /// Giriş gerekiyor (neden, varsa)
    NeedLogin(Option<String>),
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Açılışta oturumu denetler: kayıtlı oturum Google'a sorulur.
pub fn check() -> Status {
    let Some(cfg) = config() else { return Status::Disabled };
    let Some(mut s) = store::load() else { return Status::NeedLogin(None) };
    match refresh(&cfg, &s.refresh_token) {
        Ok(claims) => {
            if let Some(c) = claims {
                if let Err(e) = check_claims(&cfg, &c) {
                    store::delete();
                    return Status::NeedLogin(Some(e.to_string()));
                }
                s.email = c.email.unwrap_or(s.email);
                s.name = c.name.or(s.name);
            }
            s.last_ok = now();
            let _ = store::save(&s);
            Status::Ok { session: s, offline_days: None }
        }
        Err(RefreshError::Rejected(_)) => {
            store::delete();
            Status::NeedLogin(Some(
                "Oturumunuz artık geçerli değil: hesap kapatılmış, şifresi değişmiş ya da izni kaldırılmış olabilir. \
                 Şirket hesabınızla yeniden giriş yapın."
                    .into(),
            ))
        }
        Err(RefreshError::Network(_)) => {
            let days = now().saturating_sub(s.last_ok) / 86_400;
            if days < OFFLINE_GRACE_DAYS {
                Status::Ok { session: s, offline_days: Some(days) }
            } else {
                Status::NeedLogin(Some(format!(
                    "Oturum {days} gündür doğrulanamadı çünkü Google'a bağlanılamadı. İnternete bağlanıp yeniden deneyin."
                )))
            }
        }
    }
}

/// Oturumu kapatır: belirteç Google'da iptal edilir ve silinir
pub fn logout() {
    if let Some(s) = store::load() {
        let _ = agent()
            .post(REVOKE_URL)
            .send_form(&[("token", s.refresh_token.as_str())]);
    }
    store::delete();
}

// ------------------------------------------------------------------ giriş

/// Tarayıcıda giriş yapar. `open`: tarayıcıda açılacak adres. `cancel` ayarlanırsa
/// bekleme biter. Başarılıysa oturum kaydedilir.
pub fn login(open: &dyn Fn(&str) -> Result<()>, cancel: &AtomicBool) -> Result<Session> {
    let cfg = config().ok_or_else(|| anyhow!("Bu derlemede giriş kapalı"))?;
    let listener = TcpListener::bind("127.0.0.1:0").context("Giriş için yerel bağlantı açılamadı")?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let redirect = format!("http://127.0.0.1:{port}");
    let verifier = random_token(48);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let state = random_token(24);
    let mut q = vec![
        ("client_id", cfg.client_id.as_str()),
        ("redirect_uri", redirect.as_str()),
        ("response_type", "code"),
        ("scope", "openid email profile"),
        ("code_challenge", challenge.as_str()),
        ("code_challenge_method", "S256"),
        ("state", state.as_str()),
        ("prompt", "select_account"),
    ];
    if cfg.domains.len() == 1 {
        // yalnızca Google'ın hesap seçicisine ipucu; asıl denetim belgede
        q.push(("hd", cfg.domains[0].as_str()));
    }
    let url = format!("{}?{}", cfg.auth_url, form_encode(&q));
    open(&url)?;

    let started = Instant::now();
    let (code, mut browser) = loop {
        if cancel.load(Ordering::Relaxed) {
            bail!("Giriş iptal edildi");
        }
        if started.elapsed() > LOGIN_TIMEOUT {
            bail!("Giriş zaman aşımına uğradı (5 dakika). Yeniden deneyin.");
        }
        match listener.accept() {
            Ok((stream, _)) => match handle_redirect(stream, &state)? {
                Some(c) => break c,
                None => continue,
            },
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(e.into()),
        }
    };
    // Sonuç tarayıcıdaki sekmede de gösterilir (hesap reddedildiyse orada da yazsın)
    let result = finish_login(&cfg, &code, &redirect, &verifier);
    let _ = match &result {
        Ok(s) => respond(
            &mut browser,
            200,
            &page("Giriş tamamlandı", &format!("{} olarak giriş yapıldı. Bu sekmeyi kapatıp FrameFix'e dönebilirsiniz.", s.email)),
        ),
        Err(e) => respond(&mut browser, 200, &page("Giriş yapılamadı", &e.to_string())),
    };
    result
}

fn finish_login(cfg: &Config, code: &str, redirect: &str, verifier: &str) -> Result<Session> {

    let mut form = vec![
        ("code", code),
        ("client_id", cfg.client_id.as_str()),
        ("redirect_uri", redirect),
        ("grant_type", "authorization_code"),
        ("code_verifier", verifier),
    ];
    if let Some(sec) = &cfg.client_secret {
        form.push(("client_secret", sec.as_str()));
    }
    let resp = post_form(&cfg.token_url, &form).map_err(|e| match e {
        RefreshError::Rejected(m) => anyhow!("Google girişi kabul etmedi: {m}"),
        RefreshError::Network(m) => anyhow!("Google'a bağlanılamadı: {m}"),
    })?;
    let id_token = resp["id_token"].as_str().ok_or_else(|| anyhow!("Google kimlik belgesi göndermedi"))?;
    let refresh_token = resp["refresh_token"]
        .as_str()
        .ok_or_else(|| anyhow!("Google kalıcı oturum belgesi göndermedi"))?
        .to_string();
    let claims = decode_claims(id_token)?;
    check_claims(cfg, &claims)?;
    let s = Session {
        email: claims.email.clone().unwrap_or_default(),
        name: claims.name.clone(),
        refresh_token,
        last_ok: now(),
    };
    store::save(&s).context("Oturum Anahtar Zinciri'ne kaydedilemedi")?;
    Ok(s)
}

/// Tarayıcının yerel adrese dönüşünü işler. Kod geldiyse kodu ve yanıt verilecek
/// bağlantıyı döndürür; ilgisiz istekte (ör. favicon) None.
fn handle_redirect(stream: TcpStream, state: &str) -> Result<Option<(String, TcpStream)>> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
    let query = path.split_once('?').map(|(_, q)| q).unwrap_or("");
    let params: Vec<(String, String)> = query
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.to_string(), url_decode(v)))
        .collect();
    let get = |k: &str| params.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone());
    let mut out = stream;
    if get("state").is_none() && get("code").is_none() && get("error").is_none() {
        // ör. /favicon.ico
        let _ = respond(&mut out, 404, "");
        return Ok(None);
    }
    if get("state").as_deref() != Some(state) {
        let _ = respond(&mut out, 400, &page("Giriş doğrulanamadı", "Bu sekmeyi kapatıp FrameFix'ten yeniden deneyin."));
        bail!("Giriş yanıtı doğrulanamadı (durum uyuşmuyor). Yeniden deneyin.");
    }
    if let Some(err) = get("error") {
        let msg = match err.as_str() {
            "access_denied" => "Giriş iptal edildi ya da izin verilmedi.".to_string(),
            "org_internal" | "admin_policy_enforced" => {
                "Bu hesap şirket hesabı değil ya da şirket yöneticisi izin vermiyor.".to_string()
            }
            e => format!("Google girişi tamamlanmadı ({e})."),
        };
        let _ = respond(&mut out, 200, &page("Giriş tamamlanmadı", &msg));
        bail!("{msg}");
    }
    let code = get("code").ok_or_else(|| anyhow!("Google giriş kodu göndermedi"))?;
    Ok(Some((code, out)))
}

fn page(title: &str, msg: &str) -> String {
    format!(
        "<!doctype html><html lang=\"tr\"><head><meta charset=\"utf-8\"><title>FrameFix</title>\
         <style>body{{font-family:-apple-system,system-ui,sans-serif;background:#0f1216;color:#e6e8eb;\
         display:flex;align-items:center;justify-content:center;height:100vh;margin:0}}\
         div{{background:#181c22;border:1px solid #2a3038;border-radius:14px;padding:32px 40px;max-width:460px}}\
         h1{{font-size:20px;margin:0 0 10px}}p{{color:#9aa3ad;margin:0;line-height:1.5}}</style></head>\
         <body><div><h1>{}</h1><p>{}</p></div></body></html>",
        html_escape(title),
        html_escape(msg)
    )
}

fn respond(out: &mut TcpStream, code: u16, body: &str) -> std::io::Result<()> {
    let reason = match code {
        200 => "OK",
        400 => "Bad Request",
        _ => "Not Found",
    };
    write!(
        out,
        "HTTP/1.1 {code} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    out.flush()
}

// ------------------------------------------------------------------ belgeler

#[derive(Clone, Debug, Default, Deserialize)]
struct Claims {
    iss: Option<String>,
    aud: Option<serde_json::Value>,
    exp: Option<u64>,
    email: Option<String>,
    email_verified: Option<serde_json::Value>,
    hd: Option<String>,
    name: Option<String>,
}

/// Kimlik belgesinin içeriği. İmza ayrıca doğrulanmaz: belge doğrudan Google'ın
/// belgelendirme adresinden, gömülü kök sertifikalarla doğrulanan bağlantıyla alınır
/// (OpenID Connect bu durumda imza denetimini gerektirmez).
fn decode_claims(jwt: &str) -> Result<Claims> {
    let payload = jwt.split('.').nth(1).ok_or_else(|| anyhow!("Kimlik belgesi bozuk"))?;
    let bytes = URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .or_else(|_| STANDARD.decode(payload))
        .context("Kimlik belgesi okunamadı")?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn check_claims(cfg: &Config, c: &Claims) -> Result<()> {
    let iss_ok = matches!(c.iss.as_deref(), Some("accounts.google.com" | "https://accounts.google.com"));
    let aud_ok = match &c.aud {
        Some(serde_json::Value::String(a)) => a == &cfg.client_id,
        Some(serde_json::Value::Array(v)) => v.iter().any(|a| a.as_str() == Some(cfg.client_id.as_str())),
        _ => false,
    };
    if !iss_ok || !aud_ok {
        bail!("Kimlik belgesi bu uygulama için değil");
    }
    if c.exp.map(|e| e + 300 < now()).unwrap_or(true) {
        bail!("Kimlik belgesinin süresi dolmuş (bilgisayarın saati doğru mu?)");
    }
    let verified = matches!(&c.email_verified, Some(serde_json::Value::Bool(true)))
        || matches!(&c.email_verified, Some(serde_json::Value::String(s)) if s == "true");
    let email = c.email.clone().unwrap_or_default().to_ascii_lowercase();
    let email_domain = email.rsplit_once('@').map(|(_, d)| d.to_string()).unwrap_or_default();
    let hd = c.hd.clone().unwrap_or_default().to_ascii_lowercase();
    if !verified || !cfg.domains.contains(&hd) || !cfg.domains.contains(&email_domain) {
        let who = if email.is_empty() { "Bu hesap".to_string() } else { email };
        bail!(
            "{who} bir şirket hesabı değil. FrameFix yalnızca {} uzantılı şirket hesaplarıyla açılır.",
            cfg.domains_text()
        );
    }
    Ok(())
}

// ------------------------------------------------------------------ Google bağlantısı

enum RefreshError {
    /// Google oturumu reddetti (hesap kapatıldı, izin kaldırıldı…)
    Rejected(String),
    /// Bağlantı kurulamadı
    Network(String),
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(8))
        .timeout(Duration::from_secs(20))
        .build()
}

fn post_form(url: &str, form: &[(&str, &str)]) -> std::result::Result<serde_json::Value, RefreshError> {
    match agent().post(url).send_form(form) {
        Ok(r) => r
            .into_string()
            .map_err(|e| RefreshError::Network(e.to_string()))
            .and_then(|t| serde_json::from_str(&t).map_err(|e| RefreshError::Network(e.to_string()))),
        Err(ureq::Error::Status(code, r)) => {
            let v: serde_json::Value = r.into_string().ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
            let err = v["error"].as_str().unwrap_or("").to_string();
            let desc = v["error_description"].as_str().unwrap_or("").to_string();
            if code >= 500 {
                Err(RefreshError::Network(format!("Google geçici hata {code}")))
            } else {
                Err(RefreshError::Rejected(if desc.is_empty() { err } else { format!("{err}: {desc}") }))
            }
        }
        Err(e) => Err(RefreshError::Network(e.to_string())),
    }
}

/// Yenileme belirteciyle oturumu Google'a sorar; gelen kimlik belgesini döndürür (varsa)
fn refresh(cfg: &Config, token: &str) -> std::result::Result<Option<Claims>, RefreshError> {
    let mut form = vec![
        ("client_id", cfg.client_id.as_str()),
        ("grant_type", "refresh_token"),
        ("refresh_token", token),
    ];
    if let Some(sec) = &cfg.client_secret {
        form.push(("client_secret", sec.as_str()));
    }
    let v = post_form(&cfg.token_url, &form)?;
    match v["id_token"].as_str() {
        Some(t) => decode_claims(t).map(Some).map_err(|e| RefreshError::Rejected(e.to_string())),
        None => Ok(None),
    }
}

// ------------------------------------------------------------------ yardımcılar

fn random_token(n: usize) -> String {
    let mut b = vec![0u8; n];
    if getrandom::fill(&mut b).is_err() {
        // olası değil; yine de tahmin edilemez bir değer
        let t = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        b = Sha256::digest(format!("{t}{:p}", &b).as_bytes()).to_vec();
    }
    URL_SAFE_NO_PAD.encode(b)
}

fn form_encode(q: &[(&str, &str)]) -> String {
    q.iter().map(|(k, v)| format!("{}={}", url_encode(k), url_encode(v))).collect::<Vec<_>>().join("&")
}

fn url_encode(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => o.push(b as char),
            _ => o.push_str(&format!("%{b:02X}")),
        }
    }
    o
}

fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                match u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16) {
                    Ok(v) => {
                        out.push(v);
                        i += 2;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

// ------------------------------------------------------------------ saklama

/// Oturumun saklandığı yer: macOS'ta Anahtar Zinciri, diğerlerinde kullanıcı klasörü
mod store {
    use super::Session;

    #[cfg(target_os = "macos")]
    const SERVICE: &str = "com.framefix.auth";
    #[cfg(target_os = "macos")]
    const ACCOUNT: &str = "FrameFix";

    #[cfg(target_os = "macos")]
    pub fn load() -> Option<Session> {
        let out = std::process::Command::new("/usr/bin/security")
            .args(["find-generic-password", "-s", SERVICE, "-a", ACCOUNT, "-w"])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let hex = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let bytes = from_hex(&hex)?;
        serde_json::from_slice(&bytes).ok()
    }

    #[cfg(target_os = "macos")]
    pub fn save(s: &Session) -> anyhow::Result<()> {
        use std::io::Write;
        // belirteç komut satırında görünmesin: komut, security'nin standart girişinden verilir
        let hex = to_hex(&serde_json::to_vec(s)?);
        let mut child = std::process::Command::new("/usr/bin/security")
            .arg("-i")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()?;
        {
            let stdin = child.stdin.as_mut().ok_or_else(|| anyhow::anyhow!("security açılamadı"))?;
            writeln!(stdin, "add-generic-password -U -s {SERVICE} -a {ACCOUNT} -l FrameFix -w {hex}")?;
        }
        drop(child.stdin.take());
        let out = child.wait_with_output()?;
        if !out.status.success() {
            anyhow::bail!("security: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        // kayıt gerçekten okunabiliyor mu
        if load().is_none() {
            anyhow::bail!("Anahtar Zinciri'ne yazılan oturum geri okunamadı");
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    pub fn delete() {
        let _ = std::process::Command::new("/usr/bin/security")
            .args(["delete-generic-password", "-s", SERVICE, "-a", ACCOUNT])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }

    #[cfg(not(target_os = "macos"))]
    fn path() -> Option<std::path::PathBuf> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")))?;
        Some(base.join("framefix").join("session"))
    }

    #[cfg(not(target_os = "macos"))]
    pub fn load() -> Option<Session> {
        let hex = std::fs::read_to_string(path()?).ok()?;
        serde_json::from_slice(&from_hex(hex.trim())?).ok()
    }

    #[cfg(not(target_os = "macos"))]
    pub fn save(s: &Session) -> anyhow::Result<()> {
        let p = path().ok_or_else(|| anyhow::anyhow!("kullanıcı klasörü yok"))?;
        std::fs::create_dir_all(p.parent().unwrap())?;
        std::fs::write(&p, to_hex(&serde_json::to_vec(s)?))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    pub fn delete() {
        if let Some(p) = path() {
            let _ = std::fs::remove_file(p);
        }
    }

    fn to_hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    fn from_hex(s: &str) -> Option<Vec<u8>> {
        if s.len() % 2 != 0 {
            return None;
        }
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        Config {
            client_id: "id-123".into(),
            client_secret: None,
            domains: vec!["sirket.com".into()],
            auth_url: String::new(),
            token_url: String::new(),
        }
    }

    fn claims(email: &str, hd: Option<&str>) -> Claims {
        Claims {
            iss: Some("https://accounts.google.com".into()),
            aud: Some(serde_json::json!("id-123")),
            exp: Some(now() + 3600),
            email: Some(email.into()),
            email_verified: Some(serde_json::json!(true)),
            hd: hd.map(str::to_string),
            name: None,
        }
    }

    #[test]
    fn only_company_accounts() {
        let c = cfg();
        assert!(check_claims(&c, &claims("ali@sirket.com", Some("sirket.com"))).is_ok());
        assert!(check_claims(&c, &claims("Ali@Sirket.com", Some("SIRKET.com"))).is_ok());
        // kişisel gmail: hd yok
        assert!(check_claims(&c, &claims("ali@gmail.com", None)).is_err());
        // başka şirketin Workspace hesabı
        assert!(check_claims(&c, &claims("ali@baska.com", Some("baska.com"))).is_err());
        // hd şirket ama e-posta başka alan adı (takma ad) — reddedilir
        assert!(check_claims(&c, &claims("ali@baska.com", Some("sirket.com"))).is_err());
        // başka uygulamanın belgesi
        let mut x = claims("ali@sirket.com", Some("sirket.com"));
        x.aud = Some(serde_json::json!("baska-id"));
        assert!(check_claims(&c, &x).is_err());
        // doğrulanmamış e-posta
        let mut x = claims("ali@sirket.com", Some("sirket.com"));
        x.email_verified = Some(serde_json::json!(false));
        assert!(check_claims(&c, &x).is_err());
    }

    #[test]
    fn jwt_and_url_helpers() {
        let body = URL_SAFE_NO_PAD.encode(br#"{"email":"a@sirket.com","hd":"sirket.com"}"#);
        let c = decode_claims(&format!("x.{body}.y")).unwrap();
        assert_eq!(c.hd.as_deref(), Some("sirket.com"));
        assert_eq!(url_decode("4%2F0Ab%20x+y"), "4/0Ab x y");
        assert_eq!(url_encode("http://127.0.0.1:5/"), "http%3A%2F%2F127.0.0.1%3A5%2F");
        assert_eq!(random_token(32).len(), 43);
    }
}
