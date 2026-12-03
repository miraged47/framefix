//! Tespit ve düzeltme açıklamaları, rapor dosyaları.

use crate::analyze::{Analysis, Event, EventKind, FixAction};
use crate::audio::AudioSyncInfo;
use crate::lossless::LosslessStats;
use crate::plan::Plan;
use crate::video::VideoInfo;
use serde::Serialize;
use std::fmt::Write as _;
use std::path::Path;

/// Kare numarasını SMPTE benzeri zaman koduna çevirir (HH:MM:SS:FF, düşürmesiz)
pub fn timecode(frame: usize, fps: f64) -> String {
    let nominal = fps.round().max(1.0) as usize;
    let ff = frame % nominal;
    let total_s = frame / nominal;
    let s = total_s % 60;
    let m = (total_s / 60) % 60;
    let h = total_s / 3600;
    format!("{h:02}:{m:02}:{s:02}:{ff:02}")
}

pub fn seconds(frame: usize, fps: f64) -> f64 {
    frame as f64 / fps.max(1e-6)
}

/// Olayın kare numarası: "40" ya da elle eklenende "40–41"
pub fn frame_num_text(e: &Event) -> String {
    match e.manual_range() {
        Some((a, b)) => format!("{a}–{b}"),
        None => e.frame.to_string(),
    }
}

/// Olayın kare etiketi: "Kare 40" ya da elle eklenende "Kare 40–41"
pub fn frames_text(e: &Event) -> String {
    format!("Kare {}", frame_num_text(e))
}

/// Tespitin kısa açıklaması
pub fn describe_detection(e: &Event) -> String {
    let base = describe_detection_base(e);
    match e.period {
        Some(p) if p < 12.0 => format!("{base} Videoda her {p:.0} karede bir tekrarlanan desene uyuyor."),
        Some(p) => format!("{base} Videodaki ~{p:.0} karelik tekrar desenine uyuyor."),
        None => base,
    }
}

fn describe_detection_base(e: &Event) -> String {
    let f = e.frame;
    match e.kind {
        EventKind::Duplicate => {
            if e.dup_count <= 1 {
                format!("Kare {f}, bir önceki karenin (kare {}) neredeyse birebir kopyası; hareket bir kare duruyor.", f - 1)
            } else {
                format!(
                    "Kare {f}–{} önceki karenin kopyası; hareket {} kare duruyor.",
                    f + e.dup_count as usize - 1,
                    e.dup_count
                )
            }
        }
        EventKind::Skip => format!(
            "Kare {} → {f} geçişinde hareket normalin {:.1} katı; {} kare eksik görünüyor.",
            f - 1,
            e.ratio.max(0.0),
            e.missing
        ),
        EventKind::Substitution if e.ratio >= 1.3 || e.period.map(|p| p >= 12.0).unwrap_or(true) => format!(
            "Kare {f} bir önceki karenin tekrarı, ardından {:.1} katlık sıçrama var: doğru kare yerine eski kare kullanılmış.",
            e.ratio.max(0.0)
        ),
        EventKind::Substitution => format!(
            "Kare {f} bir önceki karenin tekrarı. Hareket burada çok az olduğu için sıçrama ölçülemiyor, ama videonun düzenli eksik kare desenine göre doğru kare yerine eski kare kullanılmış."
        ),
        EventKind::Manual => {
            let (a, b) = e.frame_span();
            if b == a + 1 {
                format!("Elle seçildi: kare {a} → {b} geçişi (ölçülen hareket normalin {:.1} katı).", e.ratio.max(0.0))
            } else if b == a + 2 {
                format!("Elle seçildi: kare {a} ile {b} arası; aradaki kare {} yeniden üretilecek.", a + 1)
            } else {
                format!("Elle seçildi: kare {a} ile {b} arası; aradaki {} kare ({}–{}) yeniden üretilecek.", b - a - 1, a + 1, b - 1)
            }
        }
    }
}

/// Uygulanacak (veya uygulanan) düzeltmenin açıklaması
pub fn describe_fix(e: &Event, plan: Option<&Plan>) -> String {
    if !e.enabled {
        return "Devre dışı — bu nokta olduğu gibi bırakılacak.".into();
    }
    if let Some(t) = plan.filter(|p| p.keep_duration).and_then(|p| describe_keep(e, p)) {
        return t;
    }
    let f = e.frame;
    match (e.kind, e.action) {
        (EventKind::Duplicate, FixAction::Drop) => {
            if e.dup_count <= 1 {
                format!("Kare {f} atılır (süre 1 kare kısalır).")
            } else {
                format!("Kare {f}–{} atılır (süre {} kare kısalır).", f + e.dup_count as usize - 1, e.dup_count)
            }
        }
        (EventKind::Skip, FixAction::Insert) => {
            if e.missing <= 1 {
                format!("Kare {} ile {f} arasına 1 ara kare üretilir (süre 1 kare uzar).", f - 1)
            } else {
                format!(
                    "Kare {} ile {f} arasına {} ara kare üretilir (süre {} kare uzar).",
                    f - 1,
                    e.missing,
                    e.missing
                )
            }
        }
        (EventKind::Manual, FixAction::Insert) => {
            let (a, b) = e.frame_span();
            let n = e.missing;
            let k = (b - a - 1) as i64;
            let extra = n as i64 - k;
            let tail = match extra {
                0 => "süre değişmez".to_string(),
                x if x > 0 => format!("süre {x} kare uzar"),
                x => format!("süre {} kare kısalır", -x),
            };
            if k == 0 {
                format!("Kare {a} ile {b} arasına {n} ara kare üretilir ({tail}).")
            } else if k == 1 {
                format!("Kare {} çıkarılır; kare {a} ile {b} arasından {n} yeni kare üretilir ({tail}).", a + 1)
            } else {
                format!("Kare {}–{} çıkarılır; kare {a} ile {b} arasından {n} yeni kare üretilir ({tail}).", a + 1, b - 1)
            }
        }
        (EventKind::Substitution, _) => {
            let extra = e.missing as i64 - e.dup_count as i64;
            let tail = match extra {
                0 => "süre değişmez".to_string(),
                x if x > 0 => format!("süre {x} kare uzar"),
                x => format!("süre {} kare kısalır", -x),
            };
            if e.dup_count <= 1 {
                format!("Kopya kare {f}, komşu karelerden üretilen ara kareyle değiştirilir ({tail}).")
            } else {
                format!(
                    "Kopya kareler {f}–{}, ara karelerle değiştirilir ({tail}).",
                    f + e.dup_count as usize - 1
                )
            }
        }
        (_, FixAction::Smooth) => {
            let win = plan.and_then(|p| p.window_of(e.id));
            match win {
                Some(w) => format!(
                    "Kare {}–{} arası yeniden zamanlanır: hata {} kareye yayılır, {} ara kare üretilir, süre korunur.",
                    w.start,
                    w.end,
                    w.end - w.start + 1,
                    plan.map(|p| {
                        let r = p.output_range_for(w.start, w.end);
                        p.frames[r].iter().filter(|f| f.is_interp()).count()
                    })
                    .unwrap_or(0)
                ),
                None => "Çevredeki karelere yayılarak yumuşatılır (süre korunur).".into(),
            }
        }
        (_, a) => format!("{}", a.label()),
    }
}

/// Süreyi koru modunda düzeltmenin açıklaması (dengelenen ya da yayılan olaylar)
fn describe_keep(e: &Event, p: &Plan) -> Option<String> {
    let f = e.frame;
    if let Some(g) = p.group_of(e.id) {
        let between = if g.end > g.start + 1 { format!(" Aradaki kareler bir kare kayar (kare {}–{}).", g.start, g.end) } else { String::new() };
        return Some(match e.kind {
            EventKind::Duplicate => format!(
                "Kare {f} atılır; hemen sonraki kare atlamasına üretilen ara kare bunu dengeler, süre değişmez.{between}"
            ),
            EventKind::Skip => format!(
                "Kare {} ile {f} arasına 1 ara kare üretilir; az önceki fazla kare atıldığı için süre değişmez.{between}",
                f - 1
            ),
            _ => format!("Yakındaki diğer düzeltmeyle dengelenir, süre değişmez.{between}"),
        });
    }
    if e.action == FixAction::Smooth || e.kind == EventKind::Substitution && crate::plan::net_delta(e) == 0 {
        return None;
    }
    let w = p.window_of(e.id)?;
    let rate = p.window_rate(w);
    let r = p.output_range_for(w.start, w.end);
    let k = p.frames[r].iter().filter(|f| f.is_interp()).count();
    let dir = if rate < 0.0 { "yavaşlar" } else { "hızlanır" };
    Some(format!(
        "Süreyi korumak için kare {}–{} arası yeniden zamanlanır: hata {} kareye yayılır, hareket bu kısa bölgede %{:.0} {dir}; {k} ara kare üretilir, süre değişmez.",
        w.start,
        w.end,
        w.end - w.start + 1,
        rate.abs() * 100.0
    ))
}

#[derive(Serialize)]
struct JsonEvent<'a> {
    #[serde(flatten)]
    event: &'a Event,
    timecode: String,
    time_sec: f64,
    detection: String,
    fix: String,
}

#[derive(Serialize)]
struct JsonReport<'a> {
    app: &'static str,
    version: &'static str,
    source: &'a VideoInfo,
    source_frames: usize,
    output: Option<String>,
    output_frames: usize,
    net_frame_change: i64,
    interpolated_frames: usize,
    keep_duration: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_note: Option<String>,
    sensitivity: String,
    analysis_seconds: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    lossless: Option<&'a LosslessStats>,
    #[serde(skip_serializing_if = "Option::is_none")]
    audio_sync: Option<&'a AudioSyncInfo>,
    events: Vec<JsonEvent<'a>>,
    warnings: Vec<String>,
}

pub struct Summary {
    pub duplicates: usize,
    pub skips: usize,
    pub substitutions: usize,
    pub manual: usize,
    pub disabled: usize,
}

pub fn summary(events: &[Event]) -> Summary {
    Summary {
        duplicates: events.iter().filter(|e| e.kind == EventKind::Duplicate).count(),
        skips: events.iter().filter(|e| e.kind == EventKind::Skip).count(),
        substitutions: events.iter().filter(|e| e.kind == EventKind::Substitution).count(),
        manual: events.iter().filter(|e| e.kind == EventKind::Manual).count(),
        disabled: events.iter().filter(|e| !e.enabled).count(),
    }
}

pub fn summary_line(events: &[Event]) -> String {
    let s = summary(events);
    let mut parts = Vec::new();
    if s.skips > 0 {
        parts.push(format!("{} kare atlama", s.skips));
    }
    if s.duplicates > 0 {
        parts.push(format!("{} çift kare", s.duplicates));
    }
    if s.substitutions > 0 {
        parts.push(format!("{} kare değişimi", s.substitutions));
    }
    let mut line = if parts.is_empty() { "Sorun tespit edilmedi".to_string() } else { parts.join(", ") + " tespit edildi" };
    if s.manual > 0 {
        let _ = write!(line, "{}{} elle ara kare eklendi", if parts.is_empty() { "; " } else { ", " }, s.manual);
    }
    if s.disabled > 0 {
        let _ = write!(line, " ({} tanesi devre dışı)", s.disabled);
    }
    line + "."
}

/// Ses senkronunun tek satırlık özeti
pub fn audio_line(a: &AudioSyncInfo) -> String {
    let dir = if a.total_ms < 0.0 { "kısaldı" } else { "uzadı" };
    format!(
        "Ses görüntüyle senkron tutuldu: {} noktada pitch korunarak ayarlandı, toplam {:.0} ms {dir} (en fazla %{:.0} hız değişimi, kısa pencerelerde).",
        a.points,
        a.total_ms.abs(),
        a.max_rate_pct
    )
}

/// Süreyi koru modunun tek satırlık özeti
pub fn keep_line(plan: &Plan) -> Option<String> {
    if !plan.keep_duration {
        return None;
    }
    if !plan.duration_kept() {
        return Some(format!(
            "Süreyi koru açıktı ama bazı düzeltmeler için yer bulunamadı (ör. sahne kesmesine çok yakın); süre {:+} kare değişti.",
            plan.net_change()
        ));
    }
    let mut s = format!(
        "Süre korundu: çıktı {} kare, kaynakla aynı; ses ve zaman kodu olduğu gibi kopyalandı.",
        plan.output_count()
    );
    if !plan.groups.is_empty() {
        let _ = write!(s, " {} noktada çift kare ile yakındaki kare atlaması birbirini dengeledi.", plan.groups.len());
    }
    if !plan.windows.is_empty() {
        let worst = plan.windows.iter().map(|w| plan.window_rate(w).abs()).fold(0.0f64, f64::max);
        let _ = write!(
            s,
            " {} noktada hata kısa bir bölgeye yayıldı (en fazla %{:.0} hız değişimi).",
            plan.windows.len(),
            worst * 100.0
        );
    }
    Some(s)
}

/// Kayıpsız dışa aktarmanın tek satırlık özeti
pub fn lossless_line(l: &LosslessStats) -> String {
    let mut parts = vec![format!("{} kare kaynakla birebir aynı", l.copied)];
    if l.inserted > 0 {
        parts.push(format!("{} ara kare akışa eklendi", l.inserted));
    }
    if l.dropped > 0 {
        parts.push(format!("{} fazla kare çıkarıldı", l.dropped));
    }
    if l.reencoded > 0 {
        parts.push(format!("{} kare {} bölümde yeniden kodlandı", l.reencoded, l.segments));
    }
    let pct = if l.size_in > 0 { (l.size_out as f64 / l.size_in as f64 - 1.0) * 100.0 } else { 0.0 };
    format!(
        "Kayıpsız ({}): {}; kare kare doğrulandı. Boyut {:.1} MB → {:.1} MB ({pct:+.1}%).",
        l.codec,
        parts.join(", "),
        l.size_in as f64 / 1e6,
        l.size_out as f64 / 1e6
    )
}

pub fn text_report(
    a: &Analysis,
    plan: &Plan,
    output: Option<&Path>,
    warnings: &[String],
    lossless: Option<&LosslessStats>,
    audio: Option<&AudioSyncInfo>,
) -> String {
    let fps = a.info.fps();
    let mut s = String::new();
    let _ = writeln!(s, "FrameFix raporu");
    let _ = writeln!(s, "===============");
    let _ = writeln!(s, "Kaynak : {}", a.info.path.display());
    let _ = writeln!(
        s,
        "         {}x{}, {:.3} fps, {} kare ({:.2} sn), {} / {}",
        a.info.width,
        a.info.height,
        fps,
        a.frame_count,
        seconds(a.frame_count, fps),
        a.info.codec,
        a.info.src_pix_fmt
    );
    if let Some(o) = output {
        let _ = writeln!(s, "Çıktı  : {}", o.display());
    }
    let net = plan.net_change();
    let _ = writeln!(
        s,
        "         {} kare ({:+} kare, {:+.0} ms), {} ara kare üretildi",
        plan.output_count(),
        net,
        net as f64 / fps * 1000.0,
        plan.interp_count()
    );
    if let Some(k) = keep_line(plan) {
        let _ = writeln!(s, "         {k}");
    }
    if let Some(l) = lossless {
        let _ = writeln!(s, "         {}", lossless_line(l));
    }
    if let Some(au) = audio {
        let _ = writeln!(s, "         {}", audio_line(au));
    }
    let _ = writeln!(s, "Hassasiyet: {}", a.config.sensitivity.label());
    let _ = writeln!(s);
    let _ = writeln!(s, "{}", summary_line(&a.events));
    let _ = writeln!(s);
    for e in &a.events {
        let _ = writeln!(
            s,
            "#{:<3} {:<14} kare {:>5}  {}  güven %{:>3}  oran {:.2}{}",
            e.id,
            e.kind.label(),
            frame_num_text(e),
            timecode(e.frame, fps),
            (e.confidence * 100.0).round() as i32,
            e.ratio.max(0.0),
            if e.enabled { "" } else { "  [DEVRE DIŞI]" }
        );
        let _ = writeln!(s, "      Tespit : {}", describe_detection(e));
        let _ = writeln!(s, "      İşlem  : {}", describe_fix(e, Some(plan)));
    }
    if !warnings.is_empty() {
        let _ = writeln!(s);
        let _ = writeln!(s, "Uyarılar:");
        for w in warnings {
            let _ = writeln!(s, "  - {w}");
        }
    }
    s
}

pub fn json_report(
    a: &Analysis,
    plan: &Plan,
    output: Option<&Path>,
    warnings: &[String],
    lossless: Option<&LosslessStats>,
    audio: Option<&AudioSyncInfo>,
) -> String {
    let fps = a.info.fps();
    let events = a
        .events
        .iter()
        .map(|e| JsonEvent {
            event: e,
            timecode: timecode(e.frame, fps),
            time_sec: seconds(e.frame, fps),
            detection: describe_detection(e),
            fix: describe_fix(e, Some(plan)),
        })
        .collect();
    let r = JsonReport {
        app: "FrameFix",
        version: env!("CARGO_PKG_VERSION"),
        source: &a.info,
        source_frames: a.frame_count,
        output: output.map(|p| p.display().to_string()),
        output_frames: plan.output_count(),
        net_frame_change: plan.net_change(),
        interpolated_frames: plan.interp_count(),
        keep_duration: plan.keep_duration,
        duration_note: keep_line(plan),
        sensitivity: format!("{:?}", a.config.sensitivity),
        analysis_seconds: a.elapsed_sec,
        lossless,
        audio_sync: audio,
        events,
        warnings: warnings.to_vec(),
    };
    serde_json::to_string_pretty(&r).unwrap_or_default()
}

/// Çıktı videosunun yanına `<ad>.framefix.txt` ve `.json` yazar
pub fn write_reports(
    a: &Analysis,
    plan: &Plan,
    output: &Path,
    warnings: &[String],
    lossless: Option<&LosslessStats>,
    audio: Option<&AudioSyncInfo>,
) -> std::io::Result<(std::path::PathBuf, std::path::PathBuf)> {
    let dir = output.parent().map(|d| d.to_path_buf()).unwrap_or_default();
    let stem = output.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "cikti".into());
    let txt = dir.join(format!("{stem}.framefix.txt"));
    let json = dir.join(format!("{stem}.framefix.json"));
    std::fs::write(&txt, text_report(a, plan, Some(output), warnings, lossless, audio))?;
    std::fs::write(&json, json_report(a, plan, Some(output), warnings, lossless, audio))?;
    Ok((txt, json))
}

/// Toplu dışa aktarmadaki bir video
pub struct BatchItem<'a> {
    pub a: &'a Analysis,
    pub plan: &'a Plan,
    pub output: &'a Path,
    pub warnings: &'a [String],
    pub lossless: Option<&'a LosslessStats>,
    pub audio: Option<&'a AudioSyncInfo>,
}

/// Yerel tarih ve saat ("2026-11-17 17:25"); alınamazsa Unix zamanı
fn local_stamp() -> String {
    std::process::Command::new("date")
        .arg("+%Y-%m-%d %H:%M")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0).to_string()
        })
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
}

/// Toplu dışa aktarmanın tek raporu: `dir` içine
/// `FrameFix_toplu_rapor_<tarih>.txt` ve `.json`
pub fn write_batch_report(
    items: &[BatchItem],
    failed: &[(std::path::PathBuf, String)],
    dir: &Path,
) -> std::io::Result<(std::path::PathBuf, std::path::PathBuf)> {
    let stamp = local_stamp();
    let file_stamp = stamp.replace(' ', "_").replace(':', "-");
    let mut base = format!("FrameFix_toplu_rapor_{file_stamp}");
    let mut k = 2;
    while dir.join(format!("{base}.txt")).exists() || dir.join(format!("{base}.json")).exists() {
        base = format!("FrameFix_toplu_rapor_{file_stamp}_{k}");
        k += 1;
    }
    let txt = dir.join(format!("{base}.txt"));
    let json = dir.join(format!("{base}.json"));

    let mut s = String::new();
    let _ = writeln!(s, "FrameFix toplu dışa aktarma raporu");
    let _ = writeln!(s, "==================================");
    let _ = writeln!(s, "Tarih : {stamp}");
    let _ = writeln!(s, "Video : {} kaydedildi{}", items.len(), if failed.is_empty() { String::new() } else { format!(", {} kaydedilemedi", failed.len()) });
    let _ = writeln!(s);
    let _ = writeln!(s, "Özet");
    let _ = writeln!(s, "----");
    for (i, it) in items.iter().enumerate() {
        let fps = it.a.info.fps();
        let net = it.plan.net_change();
        let _ = writeln!(s, "{:>2}. {} → {}", i + 1, file_name(&it.a.info.path), it.output.display());
        let _ = writeln!(
            s,
            "    {} Çıktı {} kare ({:+} kare, {:+.0} ms), {} ara kare.",
            summary_line(&it.a.events),
            it.plan.output_count(),
            net,
            net as f64 / fps * 1000.0,
            it.plan.interp_count()
        );
        if let Some(k) = keep_line(it.plan) {
            let _ = writeln!(s, "    {k}");
        }
        if let Some(l) = it.lossless {
            let _ = writeln!(s, "    {}", lossless_line(l));
        }
        if let Some(au) = it.audio {
            let _ = writeln!(s, "    {}", audio_line(au));
        }
        for w in it.warnings {
            let _ = writeln!(s, "    Uyarı: {w}");
        }
    }
    if !failed.is_empty() {
        let _ = writeln!(s);
        let _ = writeln!(s, "Kaydedilemeyenler");
        let _ = writeln!(s, "-----------------");
        for (p, e) in failed {
            let _ = writeln!(s, " - {}: {e}", p.display());
        }
    }
    for (i, it) in items.iter().enumerate() {
        let _ = writeln!(s);
        let _ = writeln!(s, "{}", "─".repeat(72));
        let _ = writeln!(s, "[{}/{}] {}", i + 1, items.len(), file_name(&it.a.info.path));
        let _ = writeln!(s, "{}", "─".repeat(72));
        s.push_str(&text_report(it.a, it.plan, Some(it.output), it.warnings, it.lossless, it.audio));
    }
    std::fs::write(&txt, s)?;

    let videos: Vec<serde_json::Value> = items
        .iter()
        .map(|it| serde_json::from_str(&json_report(it.a, it.plan, Some(it.output), it.warnings, it.lossless, it.audio)).unwrap_or(serde_json::Value::Null))
        .collect();
    let failed_json: Vec<serde_json::Value> = failed
        .iter()
        .map(|(p, e)| serde_json::json!({ "source": p.display().to_string(), "error": e }))
        .collect();
    let doc = serde_json::json!({
        "app": "FrameFix",
        "version": env!("CARGO_PKG_VERSION"),
        "created": stamp,
        "videos": videos,
        "failed": failed_json,
    });
    std::fs::write(&json, serde_json::to_string_pretty(&doc).unwrap_or_default())?;
    Ok((txt, json))
}
