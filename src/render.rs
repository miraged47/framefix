//! Planı uygulayıp çıktı videosunu üretme ve olay önizlemeleri.

use crate::analyze::{Analysis, Event, Progress};
use crate::interp::{Backend, Interpolator, Neighbors};
use crate::audio::{AudioSyncInfo, EditedAudio, TimeMap};
use crate::lossless::{self, LosslessStats};
use crate::plan::{OutFrame, Plan};
use crate::report;
use crate::video::decode::FrameReader;
use crate::video::encode::Encoder;
use crate::video::source::read_window;
use crate::video::{Codec, ColorMatrix, Frame, VideoInfo};
use anyhow::{anyhow, bail, Result};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

pub fn color_matrix(info: &VideoInfo) -> ColorMatrix {
    ColorMatrix::new(info.is_bt601(), info.full_range())
}

#[derive(Clone, Debug)]
pub struct RenderSettings {
    pub output: PathBuf,
    /// Yeniden kodlamada kullanılacak codec (kayıpsız modda yalnızca yedek)
    pub codec: Codec,
    pub backend: Backend,
    pub write_report: bool,
    /// Dokunulmayan kareleri kaynaktan bayt bayt kopyala
    pub lossless: bool,
    /// Kare atılan/eklenen noktalarda sesi de kısalt/uzat (dudak senkronu)
    pub audio_sync: bool,
}

#[derive(Clone, Debug)]
pub struct RenderResult {
    pub output: PathBuf,
    pub frames_out: usize,
    pub interpolated: usize,
    pub elapsed_sec: f64,
    pub warnings: Vec<String>,
    pub report_paths: Option<(PathBuf, PathBuf)>,
    /// Kayıpsız modda kopyalanan / yeniden kodlanan kare bilgisi
    pub lossless: Option<LosslessStats>,
    /// Yeniden kodlama yapıldıysa kullanılan codec
    pub codec: Option<Codec>,
    /// Ses görüntüye göre yeniden zamanlandıysa özeti
    pub audio_sync: Option<AudioSyncInfo>,
    /// Süreyi koru modunun özeti
    pub duration_note: Option<String>,
}

pub fn default_output_path(input: &Path, codec: Codec) -> PathBuf {
    let dir = input.parent().map(|d| d.to_path_buf()).unwrap_or_default();
    let stem = input.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "video".into());
    dir.join(format!("{stem}_framefix.{}", codec.extension()))
}

/// Kayıpsız modun yazacağı uzantı: kaynak MP4/MOV ise kaynağınki, değilse yedek codec'inki
pub fn output_extension(input: &Path, codec: Codec, lossless: bool) -> String {
    let ext = input.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if lossless && matches!(ext.as_str(), "mp4" | "mov" | "m4v") {
        ext
    } else {
        codec.extension().to_string()
    }
}

/// Kayıpsız mod kullanılamazsa yeniden kodlamada kullanılacak codec: çıktı
/// uzantısına uyan ve kaynağa en yakın olan
pub fn fallback_codec(info: &VideoInfo, output: &Path, preferred: Codec) -> Codec {
    let ext = output.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let prores = matches!(preferred, Codec::ProRes422HQ | Codec::ProRes422);
    if ext == "mov" {
        if prores || info.codec == "prores" {
            if prores { preferred } else { Codec::ProRes422HQ }
        } else if info.codec == "hevc" {
            Codec::Hevc
        } else if info.codec == "h264" {
            Codec::H264
        } else {
            Codec::ProRes422HQ
        }
    } else if !prores {
        preferred
    } else if info.codec == "hevc" {
        Codec::Hevc
    } else {
        Codec::H264
    }
}

pub fn render(a: &Analysis, plan: &Plan, s: &RenderSettings, prog: &Progress) -> Result<RenderResult> {
    let t0 = std::time::Instant::now();
    if let (Ok(i), Ok(o)) = (a.info.path.canonicalize(), s.output.canonicalize()) {
        if i == o {
            bail!("Çıktı dosyası kaynak dosyayla aynı olamaz");
        }
    }
    if plan.frames.is_empty() {
        bail!("Boş plan");
    }
    if let Some(dir) = s.output.parent() {
        if !dir.as_os_str().is_empty() && !dir.exists() {
            std::fs::create_dir_all(dir).map_err(|e| anyhow!("Çıktı klasörü oluşturulamadı: {e}"))?;
        }
    }
    let interp = Interpolator::new(s.backend.clone(), color_matrix(&a.info));
    let mut notes: Vec<String> = Vec::new();
    // dudak senkronu: kare atılan/eklenen noktalarda ses de kısaltılıp uzatılır
    let audio_tmp = lossless::TempDir::new()?;
    let mut audio_info = None;
    // Süreyi koru: kare sayısı aynı, kayma en fazla bir kare ve kısa süreli; ses
    // olduğu gibi (bayt bayt) kopyalanır
    let keep = plan.keep_duration && plan.duration_kept();
    let edited: Option<Vec<EditedAudio>> = match TimeMap::from_plan(plan, a.info.fps()) {
        Some(map) if s.audio_sync && !keep && !a.info.audio.is_empty() => {
            (prog.cb)(0.0, "Ses görüntüye göre senkronlanıyor…");
            match crate::audio::retime_audio(&a.info, &map, &audio_tmp.0) {
                Ok(v) => {
                    audio_info = Some(map.info());
                    Some(v)
                }
                Err(e) => {
                    notes.push(format!("Ses senkronlanamadı ({e:#}); ses olduğu gibi kopyalandı."));
                    None
                }
            }
        }
        _ => None,
    };
    let mut lossless_stats = None;
    let mut used_codec = None;
    let mut interpolated = 0usize;
    if s.lossless {
        match lossless::render_lossless(a, plan, &interp, &s.output, edited.as_deref(), prog) {
            Ok((st, n)) => {
                lossless_stats = Some(st);
                interpolated = n;
            }
            Err(e) => {
                let msg = format!("{e:#}");
                if msg.contains("İptal") || prog.cancel.load(Ordering::Relaxed) {
                    let _ = std::fs::remove_file(&s.output);
                    bail!("İptal edildi");
                }
                let codec = fallback_codec(&a.info, &s.output, s.codec);
                notes.push(format!(
                    "Kayıpsız mod bu videoda kullanılamadı ({msg}). Video {} ile yeniden kodlandı.",
                    codec.short()
                ));
            }
        }
    }
    if lossless_stats.is_none() {
        let codec = if s.lossless { fallback_codec(&a.info, &s.output, s.codec) } else { s.codec };
        used_codec = Some(codec);
        interpolated = encode_all(a, plan, &s.output, codec, &interp, edited.as_deref(), prog)?;
    }
    let n_out = plan.frames.len();

    let mut warnings = notes;
    warnings.extend(interp.warnings.lock().unwrap().iter().cloned());
    {
        let log = interp.fallback_log.lock().unwrap();
        let weak: Vec<f32> = log.iter().copied().filter(|&f| f > 0.12).collect();
        let hybrid = s.backend == Backend::BuiltIn && crate::rife::shared().is_some();
        // Hibrit modda bu bölgeler zaten gömülü modelle dolduruluyor; uyarı yalnızca
        // yalnız-akış modunda (yumuşak geçişe düşüldüğünde) gösterilir.
        if !weak.is_empty() && !hybrid {
            let worst = weak.iter().copied().fold(0.0f32, f32::max);
            warnings.push(format!(
                "{} ara karede hareket tahmini bazı bölgelerde zayıftı (en kötü karede alanın %{:.0} kadarı); \
                 bu bölgeler kırık parça yerine yumuşak geçişle dolduruldu. Hibrit (RIFE) modu bu bölgelerde daha temiz sonuç verir.",
                weak.len(),
                worst * 100.0
            ));
        }
    }
    let report_paths = if s.write_report {
        report::write_reports(a, plan, &s.output, &warnings, lossless_stats.as_ref(), audio_info.as_ref()).ok()
    } else {
        None
    };
    (prog.cb)(1.0, "Bitti");
    Ok(RenderResult {
        output: s.output.clone(),
        frames_out: n_out,
        interpolated,
        elapsed_sec: t0.elapsed().as_secs_f64(),
        warnings,
        report_paths,
        lossless: lossless_stats,
        codec: used_codec,
        audio_sync: audio_info,
        duration_note: report::keep_line(plan),
    })
}

/// Tüm videoyu seçilen codec ile yeniden kodlar. Dönüş: üretilen ara kare sayısı
fn encode_all(
    a: &Analysis,
    plan: &Plan,
    output: &Path,
    codec: Codec,
    interp: &Interpolator,
    edited: Option<&[EditedAudio]>,
    prog: &Progress,
) -> Result<usize> {
    let mut reader = FrameReader::open(&a.info, None, None)?;
    let mut enc = Encoder::open(&a.info, output, codec, edited)?;

    let n_out = plan.frames.len();
    let mut suffix_min = vec![usize::MAX; n_out + 1];
    for i in (0..n_out).rev() {
        suffix_min[i] = suffix_min[i + 1].min(plan.frames[i].min_src());
    }

    let mut buf: VecDeque<(usize, Frame)> = VecDeque::new();
    let mut next_src = 0usize;
    let mut interpolated = 0usize;
    (prog.cb)(0.0, "Dışa aktarılıyor…");

    let result: Result<()> = (|| {
        let n_src = plan.source_count;
        for (i, of) in plan.frames.iter().enumerate() {
            if prog.cancel.load(Ordering::Relaxed) {
                bail!("İptal edildi");
            }
            // ara kare için bir sonraki kare de komşu olarak gerekebilir
            let need = if of.is_interp() { (of.max_src() + 1).min(n_src - 1) } else { of.max_src() };
            while next_src <= need {
                let f = match reader.next_frame()? {
                    Some(f) => f,
                    None => return Err(reader.short_error(next_src, n_src)),
                };
                buf.push_back((next_src, f));
                next_src += 1;
            }
            let get = |j: usize| -> Option<&Frame> {
                let base = buf.front()?.0;
                buf.get(j.checked_sub(base)?).map(|x| &x.1)
            };
            match *of {
                OutFrame::Src(j) => enc.write(get(j).ok_or_else(|| anyhow!("kare {j} tamponda yok"))?)?,
                OutFrame::Interp { a: ja, b: jb, t } => {
                    let (pv, nx) = plan.neighbors_for(ja, jb);
                    let nb = Neighbors {
                        prev: pv.and_then(|(j, r)| get(j).map(|f| (f, j, r))),
                        next: nx.and_then(|(j, r)| get(j).map(|f| (f, j, r))),
                    };
                    let fa = get(ja).ok_or_else(|| anyhow!("kare {ja} tamponda yok"))?;
                    let fb = get(jb).ok_or_else(|| anyhow!("kare {jb} tamponda yok"))?;
                    let f = interp.interpolate(fa, fb, (ja, jb), t, &nb)?;
                    enc.write(&f)?;
                    interpolated += 1;
                }
            }
            // a-1 komşusu için bir kare fazla tut
            let keep_from = suffix_min[i + 1].saturating_sub(1);
            while let Some((j, _)) = buf.front() {
                if *j < keep_from {
                    buf.pop_front();
                } else {
                    break;
                }
            }
            if i % 4 == 0 || i + 1 == n_out {
                (prog.cb)(
                    (i + 1) as f32 / n_out as f32 * 0.995,
                    &format!("Dışa aktarılıyor… {}/{} kare", i + 1, n_out),
                );
            }
        }
        Ok(())
    })();

    drop(reader);
    if let Err(e) = result {
        enc.abort();
        let _ = std::fs::remove_file(output);
        return Err(e);
    }
    (prog.cb)(0.997, "Dosya kapatılıyor…");
    enc.finish()?;

    Ok(interpolated)
}

/// Bir olay için "önce" ve "sonra" kare dizileri
pub struct EventPreview {
    pub event_id: usize,
    /// (kaynak indeks, kare)
    pub before: Vec<(usize, Frame)>,
    /// (plan girdisi, kare, ara karede yumuşak geçiş kullanılan alan oranı)
    pub after: Vec<(OutFrame, Frame, f32)>,
}

pub fn preview_range(a: &Analysis, plan: &Plan, e: &Event, margin: usize) -> (usize, usize) {
    let n = a.frame_count;
    let mut lo = e.first_pair().saturating_sub(margin);
    let mut hi = (e.last_pair() + 1 + margin).min(n - 1);
    if let Some(w) = plan.window_of(e.id) {
        lo = lo.min(w.start.saturating_sub(1));
        hi = hi.max((w.end + 1).min(n - 1));
    }
    (lo, hi)
}

pub fn preview_event(a: &Analysis, plan: &Plan, e: &Event, margin: usize, interp: &Interpolator) -> Result<EventPreview> {
    let (lo, hi) = preview_range(a, plan, e, margin);
    // komşu kareler için her iki yandan bir kare fazla oku
    let rlo = lo.saturating_sub(1);
    let rhi = (hi + 1).min(a.frame_count - 1);
    let frames = read_window(&a.info, &a.pts, &a.thumbs, rlo, rhi - rlo + 1)?;
    let before: Vec<(usize, Frame)> = frames
        .iter()
        .cloned()
        .enumerate()
        .map(|(i, f)| (rlo + i, f))
        .filter(|(j, _)| *j >= lo && *j <= hi)
        .collect();
    let get = |j: usize| -> Option<&Frame> { frames.get(j.checked_sub(rlo)?) };
    let mut after = Vec::new();
    for of in &plan.frames[plan.output_range_for(lo, hi)] {
        match *of {
            OutFrame::Src(j) => {
                if let Some(f) = get(j) {
                    after.push((*of, f.clone(), 0.0));
                }
            }
            OutFrame::Interp { a: ja, b: jb, t } => {
                if let (Some(fa), Some(fb)) = (get(ja), get(jb)) {
                    let (pv, nx) = plan.neighbors_for(ja, jb);
                    let nb = Neighbors {
                        prev: pv.and_then(|(j, r)| get(j).map(|f| (f, j, r))),
                        next: nx.and_then(|(j, r)| get(j).map(|f| (f, j, r))),
                    };
                    let f = interp.interpolate(fa, fb, (ja, jb), t, &nb)?;
                    let fb_frac = *interp.last_fallback.lock().unwrap();
                    after.push((*of, f, fb_frac));
                }
            }
        }
    }
    Ok(EventPreview { event_id: e.id, before, after })
}
