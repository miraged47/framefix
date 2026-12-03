//! FrameFix masaüstü arayüzü (egui / eframe).

mod dialogs;
mod gate;
mod updater;
mod preview;
mod settings;
mod theme;
mod timeline;

use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, CornerRadius, FontId, Frame, Key, Layout, Margin, Rect, RichText, Sense,
    Stroke, StrokeKind,
};
use framefix::analyze::{classify, manual_ratio, merge_events, suggest_manual_count, validate_manual, MANUAL_MAX_GAP, MANUAL_MAX_NEW};
use framefix::interp::{find_rife, rife_model_dir, Backend};
use framefix::render::{default_output_path, output_extension, render, RenderResult, RenderSettings};
use framefix::report::{self, describe_detection, describe_fix, frames_text, timecode};
use framefix::video::tools::{self as fftools, FfTools};
use framefix::video::Codec;
use framefix::{analyze, Analysis, AnalysisConfig, Event, EventKind, Plan, Progress, Sensitivity};
use preview::{PreviewData, PreviewTex, Tag, TexFrame};
use settings::Settings;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use theme::*;

const VIDEO_EXTS: &[&str] = &["mp4", "mov", "m4v", "mkv", "webm", "avi", "mxf", "ts", "mts", "m2ts"];

enum Msg {
    /// (kaynak, sonuç)
    Analysis(u64, Result<Analysis, String>),
    Export(u64, Result<RenderResult, String>),
    Preview(u64, Result<PreviewData, String>),
    /// (video kuşağı, kare, RGBA küçük görüntü) — elle ara kare penceresi için
    FrameThumb(u64, usize, Result<([usize; 2], Vec<u8>), String>),
    /// Kaynaklar şeridi için küçük görüntü
    SourceThumb(u64, Result<([usize; 2], Vec<u8>), String>),
    /// Kayıpsız mod tahmini: (kaynak, plan sürümü, (aynen, eklenen, yeniden kodlanan) ya da neden)
    Lossless(u64, u64, Result<(usize, usize, usize), String>),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SrcStatus {
    /// analiz sırasında bekliyor
    Waiting,
    Analyzing,
    Ready,
    Failed,
}

#[derive(Clone)]
enum ExportState {
    Idle,
    /// dışa aktarma kuyruğunda; çıktı yolu (yoksa başlarken belirlenir)
    Queued(Option<PathBuf>),
    Running,
    Done(Box<RenderResult>),
    Failed(String),
}

/// Kuyruktaki bir video ve onun inceleme durumu
struct Source {
    id: u64,
    path: PathBuf,
    status: SrcStatus,
    error: Option<String>,
    analysis: Option<Arc<Analysis>>,
    events: Vec<Event>,
    plan: Option<Plan>,
    plan_ver: u64,
    selected: Option<usize>,
    sensitivity: Sensitivity,
    /// kullanıcı tespitlerde değişiklik yaptı (elle mod)
    edited: bool,
    /// dışa aktarmaya dahil
    included: bool,
    export: ExportState,
    /// son dışa aktarmadan sonra değişti mi
    changed_since_export: bool,
    /// dışa aktarılan düzeltmeler (sonuç penceresi için)
    snapshot: Option<(Vec<Event>, Option<Plan>)>,
    thumb: Option<egui::TextureHandle>,
    thumb_requested: bool,
    /// kayıpsız tahmin: (plan sürümü, sonuç)
    lossless: Option<(u64, Result<(usize, usize, usize), String>)>,
}

impl Source {
    fn name(&self) -> String {
        file_name(&self.path)
    }
    fn exporting(&self) -> bool {
        matches!(self.export, ExportState::Queued(_) | ExportState::Running)
    }
}

/// Elle ara kare penceresinin durumu
struct ManualDlg {
    a: usize,
    b: usize,
    n: u32,
    /// Kullanıcı sayıyı kendisi değiştirdi mi (değiştirmediyse öneri izlenir)
    n_touched: bool,
    /// Düzenlenen elle olayın aralığı (yeni eklemede yok)
    editing: Option<(usize, usize)>,
}

/// Önizleme şeridindeki kareye yapılan işlem
enum StripAct {
    Click(usize),
    PickA(usize),
    PickB(usize),
}

struct Job {
    /// hangi kaynak için
    src: u64,
    progress: Arc<Mutex<(f32, String)>>,
    cancel: Arc<AtomicBool>,
    started: std::time::Instant,
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum ViewMode {
    Before,
    After,
    Side,
}

#[derive(Default)]
struct PreviewState {
    cache: Vec<(u64, PreviewTex)>,
    pending: Option<u64>,
    queued: Option<(u64, usize)>,
    errors: HashMap<u64, String>,
}

impl PreviewState {
    fn get(&self, key: u64) -> Option<&PreviewTex> {
        self.cache.iter().find(|(k, _)| *k == key).map(|(_, p)| p)
    }
    fn clear(&mut self) {
        self.cache.clear();
        self.queued = None;
        self.errors.clear();
    }
}

struct Playback {
    playing: bool,
    speed: f32,
    idx: usize,
    acc: f64,
    last_time: Option<f64>,
    shown_key: Option<u64>,
}

pub struct FrameFixApp {
    /// Şirket hesabıyla giriş (yapılmadan uygulama açılmaz)
    gate: gate::Gate,
    /// Uygulama içi güncelleme
    updater: updater::Updater,
    /// Girişten önce açılmak istenen video (girişten sonra eklenir)
    pending_initial: Option<PathBuf>,
    logo_tex: Option<egui::TextureHandle>,
    manual_dlg: Option<ManualDlg>,
    /// Elle ara kare penceresi için kare görüntüleri (kare → doku, en-boy oranı)
    frame_thumbs: HashMap<usize, (egui::TextureHandle, f32)>,
    thumb_pending: HashSet<usize>,
    /// Her video açılışında artar; eski iş parçacıklarından gelen sonuçlar yok sayılır
    video_gen: u64,
    /// Önizlemede o an gösterilen kaynak kare (elle ara kare için başlangıç önerisi)
    shown_src: Option<usize>,
    /// Bilgi mesajı (hata değil)
    notice: Option<String>,
    /// Açık dosya penceresi (macOS'ta olay döngüsünü bloklamayan sayfa)
    dialog: Option<dialogs::Pending>,
    settings: Settings,
    tools: Result<FfTools, String>,
    rife: Option<Backend>,
    tx: mpsc::Sender<Msg>,
    rx: mpsc::Receiver<Msg>,
    /// kuyruktaki videolar (alt şerit)
    sources: Vec<Source>,
    /// incelenen kaynak (aşağıdaki çalışma alanları onundur)
    cur: Option<u64>,
    next_src_id: u64,
    /// çalışan analiz ve dışa aktarma (her biri en fazla bir tane)
    analysis_job: Option<Job>,
    export_job: Option<Job>,
    /// bu toplu dışa aktarmada sıraya giren kaynaklar
    batch: Vec<u64>,
    /// toplu dışa aktarma bitti: özet penceresi
    batch_done: Option<Vec<u64>>,
    /// Kaynaklar şeridi daraltıldı mı
    sources_collapsed: bool,
    /// son toplu dışa aktarmanın raporu (txt, json)
    batch_report: Option<(PathBuf, PathBuf)>,
    plan_ver: u64,
    lossless_pending: HashSet<(u64, u64)>,
    input: Option<PathBuf>,
    analysis: Option<Arc<Analysis>>,
    events: Vec<Event>,
    plan: Option<Plan>,
    selected: Option<usize>,
    error: Option<String>,
    preview: PreviewState,
    view_mode: ViewMode,
    pb: Playback,
    card_rects: HashMap<usize, Rect>,
    export_done: Option<RenderResult>,
    /// Dışa aktarılan düzeltmeler (sonradan yapılan değişiklikler sonuç penceresini etkilemesin)
    export_snapshot: Option<(Vec<Event>, Option<Plan>)>,
    show_settings: bool,
    show_report: Option<String>,
    scroll_to_selected: bool,
    title: String,
}

impl FrameFixApp {
    pub fn new(cc: &eframe::CreationContext<'_>, initial: Option<PathBuf>) -> Self {
        theme::apply(&cc.egui_ctx);
        let settings = Settings::load();
        if let Some(d) = &settings.ffmpeg_dir {
            fftools::set_override_dir(Some(d.clone()));
        }
        let tools = fftools::tools().map_err(|e| e.to_string());
        let rife = settings
            .rife_exe
            .clone()
            .filter(|p| p.is_file())
            .map(|exe| Backend::Rife { model: rife_model_dir(&exe), exe })
            .or_else(find_rife);
        let (tx, rx) = mpsc::channel();
        let gate = gate::Gate::start();
        let mut app = FrameFixApp {
            gate,
            updater: updater::Updater::new(),
            pending_initial: None,
            logo_tex: None,
            manual_dlg: None,
            frame_thumbs: HashMap::new(),
            thumb_pending: HashSet::new(),
            video_gen: 0,
            shown_src: None,
            notice: None,
            dialog: None,
            settings,
            tools,
            rife,
            tx,
            rx,
            sources: Vec::new(),
            cur: None,
            next_src_id: 1,
            analysis_job: None,
            export_job: None,
            batch: Vec::new(),
            batch_done: None,
            sources_collapsed: false,
            batch_report: None,
            plan_ver: 0,
            lossless_pending: HashSet::new(),
            input: None,
            analysis: None,
            events: Vec::new(),
            plan: None,
            selected: None,
            error: None,
            preview: PreviewState::default(),
            view_mode: ViewMode::After,
            pb: Playback { playing: false, speed: 1.0, idx: 0, acc: 0.0, last_time: None, shown_key: None },
            card_rects: HashMap::new(),
            export_done: None,
            export_snapshot: None,
            show_settings: false,
            show_report: None,
            scroll_to_selected: false,
            title: String::new(),
        };
        if let Some(p) = initial {
            if app.gate.ready() {
                app.add_sources(&cc.egui_ctx, vec![p]);
            } else {
                app.pending_initial = Some(p);
            }
        }
        app
    }

    fn backend(&self) -> Backend {
        match (&self.rife, self.settings.use_rife) {
            (Some(r), true) => r.clone(),
            _ if self.settings.flow_only => Backend::FlowOnly,
            _ => Backend::BuiltIn,
        }
    }

    // ------------------------------------------------------- kaynak kuyruğu

    fn src(&self, id: u64) -> Option<&Source> {
        self.sources.iter().find(|s| s.id == id)
    }
    fn src_mut(&mut self, id: u64) -> Option<&mut Source> {
        self.sources.iter_mut().find(|s| s.id == id)
    }
    fn cur_src(&self) -> Option<&Source> {
        self.cur.and_then(|id| self.src(id))
    }

    /// İncelenen kaynağın çalışma alanlarını kaynağa geri yazar
    fn stash(&mut self) {
        let Some(id) = self.cur else { return };
        let (events, plan, sel, ver) = (self.events.clone(), self.plan.clone(), self.selected, self.plan_ver);
        if let Some(s) = self.src_mut(id) {
            if s.status == SrcStatus::Ready {
                s.events = events;
                s.plan = plan;
                s.selected = sel;
                s.plan_ver = ver;
            }
        }
    }

    /// Bir kaynağı incelemeye açar
    fn switch_to(&mut self, id: u64) {
        if self.cur == Some(id) {
            return;
        }
        self.stash();
        self.cur = Some(id);
        self.load_current();
    }

    /// Çalışma alanlarını incelenen kaynaktan doldurur
    fn load_current(&mut self) {
        let (input, analysis, events, plan, sel, ver) = match self.cur_src() {
            Some(s) => (Some(s.path.clone()), s.analysis.clone(), s.events.clone(), s.plan.clone(), s.selected, s.plan_ver),
            None => (None, None, Vec::new(), None, None, 0),
        };
        self.input = input;
        self.analysis = analysis;
        self.events = events;
        self.plan = plan;
        self.selected = sel;
        self.plan_ver = ver;
        self.preview.clear();
        self.preview.pending = None;
        self.card_rects.clear();
        self.manual_dlg = None;
        self.frame_thumbs.clear();
        self.thumb_pending.clear();
        self.shown_src = None;
        self.notice = None;
        self.video_gen += 1;
        self.pb.shown_key = None;
        self.pb.playing = false;
        self.scroll_to_selected = true;
    }

    /// Videoları kuyruğa ekler (klasör bırakılırsa içindeki videolar)
    fn add_sources(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>) {
        if let Err(e) = &self.tools {
            self.error = Some(e.clone());
            return;
        }
        let mut files = Vec::new();
        for p in paths {
            if p.is_dir() {
                let mut v: Vec<PathBuf> = std::fs::read_dir(&p)
                    .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.path())).collect())
                    .unwrap_or_default();
                v.retain(|f| {
                    f.is_file()
                        && f.extension().map(|e| VIDEO_EXTS.contains(&e.to_string_lossy().to_ascii_lowercase().as_str())).unwrap_or(false)
                        && !f.file_stem().map(|s| s.to_string_lossy().contains("_framefix")).unwrap_or(false)
                });
                v.sort();
                if v.is_empty() {
                    self.error = Some(format!("{} klasöründe video bulunamadı.", file_name(&p)));
                }
                files.extend(v);
            } else if p.is_file() {
                files.push(p);
            } else {
                self.error = Some(format!("Dosya bulunamadı: {}", p.display()));
            }
        }
        let mut first_new = None;
        for f in files {
            let canon = f.canonicalize().unwrap_or(f.clone());
            if let Some(ex) = self.sources.iter().find(|s| s.path.canonicalize().unwrap_or(s.path.clone()) == canon) {
                first_new.get_or_insert(ex.id);
                continue;
            }
            if let Some(d) = f.parent() {
                self.settings.last_dir = Some(d.to_path_buf());
            }
            let id = self.next_src_id;
            self.next_src_id += 1;
            self.sources.push(Source {
                id,
                path: f,
                status: SrcStatus::Waiting,
                error: None,
                analysis: None,
                events: Vec::new(),
                plan: None,
                plan_ver: 0,
                selected: None,
                sensitivity: self.settings.sensitivity,
                edited: false,
                included: true,
                export: ExportState::Idle,
                changed_since_export: false,
                snapshot: None,
                thumb: None,
                thumb_requested: false,
                lossless: None,
            });
            first_new.get_or_insert(id);
        }
        self.settings.save();
        if let Some(id) = first_new {
            if self.cur.is_none() || self.sources.len() == 1 {
                self.switch_to(id);
            }
        }
        self.pump(ctx);
    }

    /// Kuyruktaki işleri başlatır: sıradaki analiz ve sıradaki dışa aktarma
    fn pump(&mut self, ctx: &egui::Context) {
        if self.analysis_job.is_none() {
            // önce incelenen kaynak, sonra eklenme sırası
            let next = self
                .cur_src()
                .filter(|s| s.status == SrcStatus::Waiting)
                .map(|s| s.id)
                .or_else(|| self.sources.iter().find(|s| s.status == SrcStatus::Waiting).map(|s| s.id));
            if let Some(id) = next {
                self.start_analysis(ctx, id);
            }
        }
        // analizi başarısız olan kaynak dışa aktarılamaz
        for s in self.sources.iter_mut() {
            if matches!(s.export, ExportState::Queued(_)) && s.status == SrcStatus::Failed {
                s.export = ExportState::Failed(s.error.clone().unwrap_or_else(|| "Analiz başarısız".into()));
            }
        }
        if self.export_job.is_none() {
            let next = self.sources.iter().find(|s| matches!(s.export, ExportState::Queued(_)) && s.status == SrcStatus::Ready).map(|s| s.id);
            if let Some(id) = next {
                self.start_export_job(ctx, id);
            } else if !self.batch.is_empty() && !self.sources.iter().any(|s| s.exporting()) {
                // toplu dışa aktarma bitti
                let batch = std::mem::take(&mut self.batch);
                let report = if self.settings.write_report { self.write_reports(&batch) } else { None };
                if batch.len() > 1 {
                    self.batch_done = Some(batch);
                    self.batch_report = report;
                } else {
                    let done = batch.first().and_then(|id| self.src(*id)).and_then(|s| match &s.export {
                        ExportState::Done(r) => Some(((**r).clone(), s.snapshot.clone())),
                        _ => None,
                    });
                    if let Some((mut r, snap)) = done {
                        r.report_paths = report;
                        self.export_done = Some(r);
                        self.export_snapshot = snap;
                    }
                }
            }
        }
    }

    /// Biten dışa aktarmanın raporu: tek video için videonun yanına, toplu kayıtta
    /// tüm videolar için tek bir rapor (kayıt klasörüne)
    fn write_reports(&mut self, batch: &[u64]) -> Option<(PathBuf, PathBuf)> {
        struct Done {
            a: Analysis,
            plan: Plan,
            res: RenderResult,
        }
        let mut done: Vec<Done> = Vec::new();
        let mut failed: Vec<(PathBuf, String)> = Vec::new();
        for id in batch {
            let Some(s) = self.src(*id) else { continue };
            match &s.export {
                ExportState::Done(r) => {
                    let (Some(a), Some((events, Some(plan)))) = (&s.analysis, &s.snapshot) else { continue };
                    let mut a2 = (**a).clone();
                    a2.events = events.clone();
                    a2.config.sensitivity = s.sensitivity;
                    done.push(Done { a: a2, plan: plan.clone(), res: (**r).clone() });
                }
                ExportState::Failed(e) => failed.push((s.path.clone(), e.clone())),
                _ => {}
            }
        }
        let res = if batch.len() == 1 {
            let d = done.first()?;
            report::write_reports(&d.a, &d.plan, &d.res.output, &d.res.warnings, d.res.lossless.as_ref(), d.res.audio_sync.as_ref())
        } else {
            if done.is_empty() && failed.is_empty() {
                return None;
            }
            // kayıt klasörü; seçilmediyse çıktıların ortak klasörü ya da ilkinin klasörü
            let dirs: Vec<PathBuf> = done.iter().filter_map(|d| d.res.output.parent().map(|p| p.to_path_buf())).collect();
            let dir = self
                .settings
                .out_dir
                .clone()
                .or_else(|| dirs.first().filter(|f| dirs.iter().all(|d| d == *f)).cloned())
                .or_else(|| dirs.first().cloned())
                .or_else(|| self.settings.last_dir.clone())?;
            let items: Vec<report::BatchItem> = done
                .iter()
                .map(|d| report::BatchItem {
                    a: &d.a,
                    plan: &d.plan,
                    output: &d.res.output,
                    warnings: &d.res.warnings,
                    lossless: d.res.lossless.as_ref(),
                    audio: d.res.audio_sync.as_ref(),
                })
                .collect();
            report::write_batch_report(&items, &failed, &dir)
        };
        match res {
            Ok(p) => Some(p),
            Err(e) => {
                self.error = Some(format!("Rapor yazılamadı: {e}"));
                None
            }
        }
    }

    fn start_analysis(&mut self, ctx: &egui::Context, id: u64) {
        let Some(s) = self.src_mut(id) else { return };
        s.status = SrcStatus::Analyzing;
        s.error = None;
        let path = s.path.clone();
        let cfg = AnalysisConfig { max_dim: 384, sensitivity: s.sensitivity };
        let progress = Arc::new(Mutex::new((0.0f32, "Başlatılıyor…".to_string())));
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, ctx2, p2, c2) = (self.tx.clone(), ctx.clone(), progress.clone(), cancel.clone());
        std::thread::spawn(move || {
            let cb = |f: f32, m: &str| {
                *p2.lock().unwrap() = (f, m.to_string());
                ctx2.request_repaint();
            };
            let r = analyze(&path, &cfg, &Progress { cb: &cb, cancel: &c2 }).map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::Analysis(id, r));
            ctx2.request_repaint();
        });
        self.analysis_job = Some(Job { src: id, progress, cancel, started: std::time::Instant::now() });
    }

    /// Kaynağın dışa aktarma yolu: seçilen klasör ya da kaynağın klasörü; var olan dosyanın üzerine yazılmaz
    fn batch_output(&self, s: &Source) -> PathBuf {
        let codec = self.settings.codec;
        let ext = output_extension(&s.path, codec, self.settings.lossless);
        let mut base = default_output_path(&s.path, codec).with_extension(&ext);
        if let Some(d) = &self.settings.out_dir {
            if let Some(n) = base.file_name() {
                base = d.join(n);
            }
        }
        let busy: Vec<PathBuf> = self
            .sources
            .iter()
            .filter_map(|x| match &x.export {
                ExportState::Queued(Some(p)) => Some(p.clone()),
                _ => None,
            })
            .collect();
        let stem = base.file_stem().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
        let mut out = base.clone();
        let mut k = 2;
        while out.exists() || busy.contains(&out) {
            out = base.with_file_name(format!("{stem}_{k}.{ext}"));
            k += 1;
        }
        out
    }

    fn start_export_job(&mut self, ctx: &egui::Context, id: u64) {
        if self.cur == Some(id) {
            self.stash();
        }
        let out = match self.src(id).map(|s| &s.export) {
            Some(ExportState::Queued(Some(p))) => p.clone(),
            Some(ExportState::Queued(None)) => {
                let s = self.src(id).unwrap();
                self.batch_output(s)
            }
            _ => return,
        };
        let backend = self.backend();
        let codec = self.settings.codec;
        let lossless = self.settings.lossless;
        let audio_sync = self.settings.audio_sync;
        let Some(s) = self.src_mut(id) else { return };
        let (Some(a), Some(plan)) = (s.analysis.clone(), s.plan.clone()) else {
            s.export = ExportState::Failed("Analiz yok".into());
            return;
        };
        let mut a2 = (*a).clone();
        a2.events = s.events.clone();
        a2.config.sensitivity = s.sensitivity;
        s.snapshot = Some((s.events.clone(), s.plan.clone()));
        s.export = ExportState::Running;
        s.changed_since_export = false;
        // rapor, kuyruk bitince arayüz tarafından yazılır (toplu kayıtta tek rapor)
        let rs = RenderSettings { output: out, codec, backend, write_report: false, lossless, audio_sync };
        let progress = Arc::new(Mutex::new((0.0f32, "Hazırlanıyor…".to_string())));
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, ctx2, p2, c2) = (self.tx.clone(), ctx.clone(), progress.clone(), cancel.clone());
        std::thread::spawn(move || {
            let cb = |f: f32, m: &str| {
                *p2.lock().unwrap() = (f, m.to_string());
                ctx2.request_repaint();
            };
            let r = render(&a2, &plan, &rs, &Progress { cb: &cb, cancel: &c2 }).map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::Export(id, r));
            ctx2.request_repaint();
        });
        self.export_job = Some(Job { src: id, progress, cancel, started: std::time::Instant::now() });
    }

    /// Bir kaynağı dışa aktarma kuyruğuna koyar
    fn queue_export(&mut self, ctx: &egui::Context, id: u64, out: Option<PathBuf>) {
        if let Some(s) = self.src_mut(id) {
            if s.exporting() {
                return;
            }
            s.export = ExportState::Queued(out);
            if !self.batch.contains(&id) {
                self.batch.push(id);
            }
        }
        self.export_done = None;
        self.batch_done = None;
        self.pump(ctx);
    }

    /// Dahil edilen tüm kaynakları sıraya koyar (daha önce aynen dışa aktarılanlar hariç)
    fn export_all(&mut self, ctx: &egui::Context) {
        self.stash();
        let ids: Vec<u64> = self
            .sources
            .iter()
            .filter(|s| s.included && s.status != SrcStatus::Failed && !s.exporting())
            .filter(|s| !matches!(s.export, ExportState::Done(_)) || s.changed_since_export)
            .map(|s| s.id)
            .collect();
        for id in ids {
            self.queue_export(ctx, id, None);
        }
    }

    fn pending_export_count(&self) -> usize {
        self.sources
            .iter()
            .filter(|s| s.included && s.status != SrcStatus::Failed && !s.exporting())
            .filter(|s| !matches!(s.export, ExportState::Done(_)) || s.changed_since_export)
            .count()
    }

    fn remove_source(&mut self, ctx: &egui::Context, id: u64) {
        if let Some(j) = &self.analysis_job {
            if j.src == id {
                j.cancel.store(true, Ordering::Relaxed);
            }
        }
        if let Some(j) = &self.export_job {
            if j.src == id {
                j.cancel.store(true, Ordering::Relaxed);
            }
        }
        let pos = self.sources.iter().position(|s| s.id == id);
        self.sources.retain(|s| s.id != id);
        self.batch.retain(|x| *x != id);
        if self.cur == Some(id) {
            self.cur = None;
            let next = pos.and_then(|p| self.sources.get(p.min(self.sources.len().saturating_sub(1)))).map(|s| s.id);
            match next {
                Some(n) => {
                    self.cur = Some(n);
                    self.load_current();
                }
                None => self.load_current(),
            }
        }
        self.pump(ctx);
    }

    /// Kaynağı otomatik moda döndürür: tespitler seçili hassasiyetle yeniden hesaplanır
    fn reset_auto(&mut self, id: u64) {
        if self.cur == Some(id) {
            self.stash();
        }
        let sens = self.settings.sensitivity;
        let keep = self.settings.keep_duration;
        if let Some(s) = self.src_mut(id) {
            s.sensitivity = sens;
            s.edited = false;
            if let Some(a) = s.analysis.clone() {
                s.events = classify(&a.pairs, &sens.thresholds()).1;
                s.plan = Some(framefix::plan_with(&a, &s.events, keep));
                s.plan_ver += 1;
                s.selected = s.events.first().map(|e| e.id);
                s.changed_since_export = true;
            }
        }
        if self.cur == Some(id) {
            self.load_current();
        }
    }

    fn rebuild_plan(&mut self) {
        if let Some(a) = &self.analysis {
            self.plan = Some(framefix::plan_with(a, &self.events, self.settings.keep_duration));
            self.plan_ver += 1;
        }
        if let Some(id) = self.cur {
            if let Some(s) = self.src_mut(id) {
                s.changed_since_export = true;
            }
        }
    }

    /// Kullanıcı tespitlerde değişiklik yaptı: kaynak elle moda geçer
    fn user_edit(&mut self) {
        self.rebuild_plan();
        if let Some(id) = self.cur {
            if let Some(s) = self.src_mut(id) {
                s.edited = true;
            }
        }
    }

    /// Süreyi koru açılıp kapanınca bütün kaynakların planı yeniden kurulur
    fn set_keep_duration(&mut self, keep: bool) {
        if self.settings.keep_duration == keep {
            return;
        }
        self.settings.keep_duration = keep;
        self.settings.save();
        self.stash();
        let cur = self.cur;
        for src in self.sources.iter_mut() {
            if src.exporting() {
                continue;
            }
            if let Some(a) = src.analysis.clone() {
                src.plan = Some(framefix::plan_with(&a, &src.events, keep));
                src.plan_ver += 1;
                src.changed_since_export = true;
            }
        }
        if cur.is_some() {
            self.load_current();
        }
    }

    /// Hassasiyet: incelenen kaynağa ve otomatik moddaki tüm kaynaklara uygulanır
    fn set_sensitivity(&mut self, s: Sensitivity) {
        if self.settings.sensitivity == s && self.cur_src().map(|c| c.sensitivity == s).unwrap_or(true) {
            return;
        }
        self.settings.sensitivity = s;
        self.settings.save();
        self.stash();
        let cur = self.cur;
        let keep = self.settings.keep_duration;
        for src in self.sources.iter_mut() {
            if (src.edited && Some(src.id) != cur) || src.exporting() {
                continue;
            }
            src.sensitivity = s;
            if let Some(a) = src.analysis.clone() {
                let (_, ev) = classify(&a.pairs, &s.thresholds());
                // elle eklenenler hassasiyetten bağımsızdır, korunur
                let manual: Vec<Event> = src.events.iter().filter(|e| e.kind == EventKind::Manual).cloned().collect();
                src.events = merge_events(ev, &manual).0;
                src.selected = src.events.first().map(|e| e.id);
                src.plan = Some(framefix::plan_with(&a, &src.events, keep));
                src.plan_ver += 1;
                src.changed_since_export = true;
            }
        }
        if cur.is_some() {
            self.load_current();
        }
    }

    /// Kaydetme penceresini açar; seçim yapılınca incelenen video sıraya girer
    fn start_export(&mut self) {
        let (Some(_), Some(_), Some(s)) = (&self.analysis, &self.plan, self.cur_src()) else { return };
        if self.dialog.is_some() || s.exporting() {
            return;
        }
        let codec = self.settings.codec;
        let ext = output_extension(&s.path, codec, self.settings.lossless);
        let def = self.batch_output(s);
        let label = if self.settings.lossless { "Video".to_string() } else { codec.short().to_string() };
        self.dialog = Some(dialogs::save_export(&def, &label, &ext));
    }

    fn begin_export(&mut self, ctx: &egui::Context, mut out: PathBuf) {
        let Some(s) = self.cur_src() else { return };
        let id = s.id;
        let ext = output_extension(&s.path, self.settings.codec, self.settings.lossless);
        if out.extension().is_none() {
            out.set_extension(&ext);
        }
        if out.canonicalize().ok() == s.path.canonicalize().ok() && out.exists() {
            self.error = Some("Çıktı dosyası kaynak dosyanın üzerine yazılamaz.".into());
            return;
        }
        self.stash();
        self.queue_export(ctx, id, Some(out));
    }

    /// Video ekleme penceresini açar
    fn ask_video(&mut self) {
        if self.dialog.is_none() {
            self.dialog = Some(dialogs::open_video(VIDEO_EXTS, self.settings.last_dir.as_deref()));
        }
    }

    /// Açık dosya penceresini yoklar; kapandıysa sonucu uygular
    fn poll_dialog(&mut self, ctx: &egui::Context) {
        let Some(d) = self.dialog.as_mut() else { return };
        let Some(res) = d.poll(ctx) else { return };
        let purpose = d.purpose;
        self.dialog = None;
        let Some(paths) = res else { return };
        let Some(path) = paths.first().cloned() else { return };
        match purpose {
            dialogs::Purpose::OpenVideo => self.add_sources(ctx, paths),
            dialogs::Purpose::SaveExport => self.begin_export(ctx, path),
            dialogs::Purpose::OutDir => {
                self.settings.out_dir = Some(path);
                self.settings.save();
            }
            dialogs::Purpose::FfmpegDir => {
                fftools::set_override_dir(Some(path.clone()));
                self.tools = fftools::tools().map_err(|e| e.to_string());
                if self.tools.is_ok() {
                    self.settings.ffmpeg_dir = Some(path);
                    self.settings.save();
                }
            }
            dialogs::Purpose::RifeExe => {
                self.rife = Some(Backend::Rife { model: rife_model_dir(&path), exe: path.clone() });
                self.settings.rife_exe = Some(path);
                self.settings.use_rife = true;
                self.settings.save();
                self.preview.clear();
            }
        }
    }

    /// Kaynak şeridi için küçük görüntü
    fn request_source_thumb(&mut self, ctx: &egui::Context, id: u64) {
        let Some(s) = self.src_mut(id) else { return };
        if s.thumb_requested || s.thumb.is_some() {
            return;
        }
        let Some(a) = s.analysis.clone() else { return };
        s.thumb_requested = true;
        let (tx, ctx2) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let j = (a.frame_count / 3).min(a.frame_count.saturating_sub(1));
            let r = framefix::video::source::read_window(&a.info, &a.pts, &a.thumbs, j, 1)
                .map_err(|e| format!("{e:#}"))
                .and_then(|v| v.into_iter().next().ok_or_else(|| "kare okunamadı".to_string()))
                .map(|f| {
                    let (w, h, rgba) = f.to_rgba_preview(320, 180, &framefix::render::color_matrix(&a.info));
                    ([w, h], rgba)
                });
            let _ = tx.send(Msg::SourceThumb(id, r));
            ctx2.request_repaint();
        });
    }

    /// Kayıpsız modda incelenen video için kopyalanacak / eklenecek kare tahmini
    fn request_lossless_estimate(&mut self, id: u64) {
        if !self.settings.lossless || self.cur != Some(id) {
            return;
        }
        let ver = self.plan_ver;
        let Some(s) = self.src(id) else { return };
        if s.lossless.as_ref().map(|x| x.0 == ver).unwrap_or(false) || self.lossless_pending.contains(&(id, ver)) {
            return;
        }
        let (Some(a), Some(plan)) = (self.analysis.clone(), self.plan.clone()) else { return };
        self.lossless_pending.insert((id, ver));
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = framefix::lossless::inspect(&a.info, a.frame_count)
                .map(|l| framefix::lossless::estimate(&l, &plan))
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::Lossless(id, ver, r));
        });
    }

    // ------------------------------------------------------- elle ara kare

    /// Elle ara kare penceresini açar (A = `a`, B = A+1). Açıksa yalnızca A'yı taşır.
    fn open_manual(&mut self, a: usize) {
        let Some(an) = &self.analysis else { return };
        let nf = an.frame_count;
        if nf < 2 {
            return;
        }
        let a = a.min(nf - 2);
        if let Some(d) = &mut self.manual_dlg {
            set_manual_a(d, a, nf);
            return;
        }
        self.manual_dlg = Some(ManualDlg { a, b: a + 1, n: suggest_manual_count(&an.metrics, a, a + 1), n_touched: false, editing: None });
    }

    /// Önizleme şeridinden B seçimi
    fn pick_manual_b(&mut self, b: usize) {
        let Some(an) = &self.analysis else { return };
        let nf = an.frame_count;
        if b == 0 || b >= nf {
            return;
        }
        match &mut self.manual_dlg {
            Some(d) if b > d.a && b - d.a <= MANUAL_MAX_GAP => d.b = b,
            Some(d) => {
                d.a = b - 1;
                d.b = b;
            }
            None => self.open_manual(b - 1),
        }
    }

    /// Kare görüntüsünü arka planda okur (en fazla iki istek aynı anda)
    fn request_thumb(&mut self, ctx: &egui::Context, j: usize) {
        if self.frame_thumbs.contains_key(&j) || self.thumb_pending.contains(&j) || self.thumb_pending.len() >= 2 {
            return;
        }
        let Some(a) = self.analysis.clone() else { return };
        if j >= a.frame_count {
            return;
        }
        self.thumb_pending.insert(j);
        let (tx, ctx2, gen) = (self.tx.clone(), ctx.clone(), self.video_gen);
        std::thread::spawn(move || {
            let r = framefix::video::source::read_window(&a.info, &a.pts, &a.thumbs, j, 1)
                .map_err(|e| format!("{e:#}"))
                .and_then(|v| v.into_iter().next().ok_or_else(|| "kare okunamadı".to_string()))
                .map(|f| {
                    let (w, h, rgba) = f.to_rgba_preview(640, 360, &framefix::render::color_matrix(&a.info));
                    ([w, h], rgba)
                });
            let _ = tx.send(Msg::FrameThumb(gen, j, r));
            ctx2.request_repaint();
        });
    }

    /// Elle ara kareyi ekler (ya da düzenleneni değiştirir) ve önizlemeye geçer
    fn apply_manual(&mut self, d: &ManualDlg) {
        let Some(an) = self.analysis.clone() else { return };
        let new = Event::manual(0, d.a, d.b, d.n, manual_ratio(&an.metrics, d.a, d.b));
        let mut manual: Vec<Event> = self
            .events
            .iter()
            .filter(|e| e.kind == EventKind::Manual && Some(e.frame_span()) != d.editing)
            .cloned()
            .collect();
        manual.push(new);
        let auto: Vec<Event> = self.events.iter().filter(|e| e.kind != EventKind::Manual).cloned().collect();
        let (all, off) = merge_events(auto, &manual);
        self.events = all;
        let off: Vec<String> = off
            .iter()
            .filter_map(|id| self.events.iter().find(|e| e.id == *id))
            .filter(|e| spans_overlap(e.frame_span(), (d.a, d.b)))
            .map(|e| format!("#{} {}", e.id, e.kind.label()))
            .collect();
        self.notice = (!off.is_empty()).then(|| format!("Elle eklenen aralıkla çakışan tespit kapatıldı: {}.", off.join(", ")));
        self.selected = self.events.iter().find(|e| e.manual_range() == Some((d.a, d.b))).map(|e| e.id);
        self.pb.shown_key = None;
        self.pb.playing = false;
        self.card_rects.clear();
        self.scroll_to_selected = true;
        self.view_mode = ViewMode::After;
        self.user_edit();
    }

    fn remove_manual(&mut self, id: usize) {
        let manual: Vec<Event> = self.events.iter().filter(|e| e.kind == EventKind::Manual && e.id != id).cloned().collect();
        let auto: Vec<Event> = self.events.iter().filter(|e| e.kind != EventKind::Manual).cloned().collect();
        self.events = merge_events(auto, &manual).0;
        self.selected = self.events.first().map(|e| e.id);
        self.pb.shown_key = None;
        self.card_rects.clear();
        self.user_edit();
    }

    fn manual_window(&mut self, ctx: &egui::Context) {
        let Some(an) = self.analysis.clone() else {
            self.manual_dlg = None;
            return;
        };
        let Some(mut d) = self.manual_dlg.take() else { return };
        let nf = an.frame_count;
        if nf < 2 {
            return;
        }
        let fps = an.info.fps();
        let cuts = an.cut_pairs();
        self.request_thumb(ctx, d.a);
        self.request_thumb(ctx, d.b);
        let mut open = true;
        let mut apply = false;
        let mut cancel = false;
        let title = if d.editing.is_some() { "Elle ara kare — düzenle" } else { "Elle ara kare üret" };
        egui::Window::new(RichText::new(title).strong())
            .id(egui::Id::unique("framefix-manual-window"))
            .collapsible(false)
            .resizable(false)
            .default_width(640.0)
            .default_pos(ctx.content_rect().center() - vec2(320.0, 260.0))
            .open(&mut open)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new("Uygulamanın bulamadığı bir takılma için iki kare seçin; aralarına yeni kare üretilir. Aradaki kareler (varsa) çıkarılıp yeniden üretilir.")
                        .color(TEXT_DIM),
                );
                ui.add_space(8.0);
                // A ve B kareleri
                ui.horizontal(|ui| {
                    for (lbl, j) in [("A", d.a), ("B", d.b)] {
                        let (r, _) = ui.allocate_exact_size(vec2(300.0, 169.0), Sense::hover());
                        let p = ui.painter_at(r);
                        p.rect_filled(r, 6.0, Color32::from_rgb(8, 9, 12));
                        match self.frame_thumbs.get(&j) {
                            Some((tex, aspect)) => {
                                let mut w = r.width();
                                let mut h = w / aspect;
                                if h > r.height() {
                                    h = r.height();
                                    w = h * aspect;
                                }
                                let ir = Rect::from_center_size(r.center(), vec2(w, h));
                                p.image(tex.id(), ir, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                            }
                            None => {
                                p.text(r.center(), Align2::CENTER_CENTER, "kare okunuyor…", FontId::proportional(12.0), TEXT_FAINT);
                                ui.ctx().request_repaint_after(std::time::Duration::from_millis(150));
                            }
                        }
                        p.rect_stroke(r, 6.0, Stroke::new(1.5, MANUAL), StrokeKind::Inside);
                        badge(&p, r.min + vec2(6.0, 6.0), &format!("{lbl} · kare {j} · {}", timecode(j, fps)), dim(MANUAL, 0.9), false);
                    }
                });
                ui.add_space(8.0);
                // kare seçimi
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Kare A").strong());
                    let mut av = d.a;
                    if ui.small_button("◀").clicked() {
                        av = av.saturating_sub(1);
                    }
                    ui.add(egui::DragValue::new(&mut av).range(0..=nf - 2).speed(0.15));
                    if ui.small_button("▶").clicked() {
                        av = (av + 1).min(nf - 2);
                    }
                    if av != d.a {
                        set_manual_a(&mut d, av, nf);
                    }
                    ui.add_space(24.0);
                    ui.label(RichText::new("Kare B").strong());
                    let bmax = (d.a + MANUAL_MAX_GAP).min(nf - 1);
                    let mut bv = d.b;
                    if ui.small_button("◀").clicked() {
                        bv = bv.saturating_sub(1).max(d.a + 1);
                    }
                    ui.add(egui::DragValue::new(&mut bv).range(d.a + 1..=bmax).speed(0.15));
                    if ui.small_button("▶").clicked() {
                        bv = (bv + 1).min(bmax);
                    }
                    d.b = bv.clamp(d.a + 1, bmax);
                });
                let sug = suggest_manual_count(&an.metrics, d.a, d.b);
                if !d.n_touched {
                    d.n = sug;
                }
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Üretilecek yeni kare").strong());
                    let mut nv = d.n;
                    if ui.add(egui::DragValue::new(&mut nv).range(1..=MANUAL_MAX_NEW).speed(0.1)).changed() {
                        d.n = nv;
                        d.n_touched = true;
                    }
                    if d.n_touched && d.n != sug && ui.small_button(format!("öneriye dön ({sug})")).clicked() {
                        d.n_touched = false;
                        d.n = sug;
                    }
                });
                ui.add_space(6.0);
                // ne olacak
                let k = d.b - d.a - 1;
                let what = if k == 0 {
                    format!("Kare {} ile {} arasına {} yeni kare üretilir.", d.a, d.b, d.n)
                } else if k == 1 {
                    format!("Aradaki kare {} çıkarılır; kare {} ile {} arasından {} yeni kare üretilir.", d.a + 1, d.a, d.b, d.n)
                } else {
                    format!("Aradaki {} kare ({}–{}) çıkarılır; kare {} ile {} arasından {} yeni kare üretilir.", k, d.a + 1, d.b - 1, d.a, d.b, d.n)
                };
                ui.label(RichText::new(what).color(NEW));
                let extra = d.n as i64 - k as i64;
                let dur = match extra {
                    0 => "Süre değişmez.".to_string(),
                    x if x > 0 => format!("Süre {x} kare uzar (+{:.0} ms). Süreyi korumak için ekledikten sonra eylemi 'Yumuşat' yapabilirsiniz.", x as f64 / fps * 1000.0),
                    x => format!("Süre {} kare kısalır ({:.0} ms).", -x, x as f64 / fps * 1000.0),
                };
                ui.label(RichText::new(dur).color(TEXT_DIM).size(12.5));
                // ölçülen hareket
                if k == 0 {
                    if let Some(m) = an.metrics.get(d.a).filter(|m| m.valid && !m.cut) {
                        let hint = if m.ratio >= 1.4 {
                            format!(" → yaklaşık {} kare eksik görünüyor", (m.ratio.round() as i64 - 1).max(1))
                        } else if m.ratio < 0.4 {
                            " → hareket neredeyse duruyor (çift kare olabilir)".to_string()
                        } else {
                            " → ölçüme göre normal; gözünüze takılıyorsa yine de ekleyebilirsiniz".to_string()
                        };
                        ui.label(RichText::new(format!("Bu geçişte ölçülen hareket normalin {:.1} katı{hint}.", m.ratio)).color(TEXT_DIM).size(12.5));
                    }
                } else {
                    let sum = manual_ratio(&an.metrics, d.a, d.b);
                    ui.label(
                        RichText::new(format!("A ile B arasındaki toplam hareket, normal {} kare adımına karşılık {:.1}.", k + 1, sum))
                            .color(TEXT_DIM)
                            .size(12.5),
                    );
                }
                // denetim
                let mut err = validate_manual(nf, &cuts, d.a, d.b, d.n).err();
                if err.is_none() {
                    if let Some(o) = self
                        .events
                        .iter()
                        .find(|e| e.kind == EventKind::Manual && Some(e.frame_span()) != d.editing && spans_overlap(e.frame_span(), (d.a, d.b)))
                    {
                        err = Some(format!("Bu aralık #{} elle ara kare ({}) ile çakışıyor; önce onu kaldırın ya da düzenleyin.", o.id, frames_text(o)));
                    }
                }
                let overlap_auto: Vec<String> = self
                    .events
                    .iter()
                    .filter(|e| e.kind != EventKind::Manual && e.enabled && spans_overlap(e.frame_span(), (d.a, d.b)))
                    .map(|e| format!("#{} {}", e.id, e.kind.label()))
                    .collect();
                if !overlap_auto.is_empty() {
                    ui.colored_label(WARN, format!("Çakışan tespit kapatılacak: {}.", overlap_auto.join(", ")));
                }
                if d.b - d.a > 3 {
                    ui.colored_label(WARN, "Birbirinden uzak kareler arasında üretilen kareler daha yumuşak olabilir; ekledikten sonra önizlemeden kontrol edin.");
                }
                if let Some(e) = &err {
                    ui.colored_label(DROP, e);
                }
                ui.add_space(4.0);
                ui.label(
                    RichText::new("İpucu: üstteki grafikte bir noktaya tıklayarak A karesini seçebilir, önizleme şeridinde bir kareye sağ tıklayarak A ya da B yapabilirsiniz.")
                        .color(TEXT_FAINT)
                        .size(11.5),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let lbl = if d.editing.is_some() { "Değişikliği uygula" } else { "Ekle ve önizle" };
                    let btn = egui::Button::new(RichText::new(lbl).strong().color(Color32::WHITE)).fill(ACCENT).min_size(vec2(150.0, 28.0));
                    if ui.add_enabled(err.is_none(), btn).clicked() {
                        apply = true;
                    }
                    if ui.button("Vazgeç").clicked() {
                        cancel = true;
                    }
                });
            });
        if apply {
            self.apply_manual(&d);
        } else if open && !cancel {
            self.manual_dlg = Some(d);
        }
    }

    fn request_preview(&mut self, ctx: &egui::Context) {
        let (Some(a), Some(plan), Some(sel)) = (&self.analysis, &self.plan, self.selected) else { return };
        let Some(e) = self.events.iter().find(|e| e.id == sel) else { return };
        let backend = self.backend();
        let key = preview::preview_key(a, plan, e, &backend);
        if self.preview.get(key).is_some() || self.preview.errors.contains_key(&key) || self.preview.pending == Some(key) {
            return;
        }
        if self.preview.pending.is_some() {
            self.preview.queued = Some((key, sel));
            return;
        }
        self.preview.pending = Some(key);
        let (a, plan, e, tx, ctx2) = (a.clone(), plan.clone(), e.clone(), self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let r = preview::build_preview(&a, &plan, &e, backend, key).map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::Preview(key, r));
            ctx2.request_repaint();
        });
    }

    fn poll(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Analysis(id, r) => {
                    if self.analysis_job.as_ref().map(|j| j.src == id).unwrap_or(false) {
                        self.analysis_job = None;
                    }
                    let keep = self.settings.keep_duration;
                    let Some(src) = self.src_mut(id) else { continue };
                    match r {
                        Ok(a) => {
                            let mut events = a.events.clone();
                            if a.config.sensitivity != src.sensitivity {
                                events = classify(&a.pairs, &src.sensitivity.thresholds()).1;
                            }
                            src.plan = Some(framefix::plan_with(&a, &events, keep));
                            src.plan_ver += 1;
                            src.selected = events.first().map(|e| e.id);
                            src.events = events;
                            src.analysis = Some(Arc::new(a));
                            src.status = SrcStatus::Ready;
                        }
                        Err(e) => {
                            src.status = SrcStatus::Failed;
                            src.error = Some(if e.contains("İptal") { "Analiz iptal edildi".into() } else { e });
                        }
                    }
                    if self.cur == Some(id) {
                        self.load_current();
                    }
                    self.request_source_thumb(ctx, id);
                    self.pump(ctx);
                }
                Msg::Export(id, r) => {
                    if self.export_job.as_ref().map(|j| j.src == id).unwrap_or(false) {
                        self.export_job = None;
                    }
                    let single = self.batch.len() <= 1;
                    let mut err = None;
                    if let Some(src) = self.src_mut(id) {
                        src.export = match r {
                            Ok(res) => ExportState::Done(Box::new(res)),
                            Err(e) if e.contains("İptal") => ExportState::Idle,
                            Err(e) => ExportState::Failed(e),
                        };
                        if let ExportState::Failed(e) = &src.export {
                            if single {
                                err = Some(format!("Dışa aktarma başarısız ({}): {e}", file_name(&src.path)));
                            }
                        }
                    }
                    if err.is_some() {
                        self.error = err;
                    }
                    self.pump(ctx);
                }
                Msg::SourceThumb(id, r) => {
                    if let (Some(src), Ok((size, rgba))) = (self.sources.iter_mut().find(|s| s.id == id), r) {
                        let img = egui::ColorImage::from_rgba_unmultiplied(size, &rgba);
                        src.thumb = Some(ctx.load_texture(format!("ff-src-{id}"), img, egui::TextureOptions::LINEAR));
                    }
                }
                Msg::Lossless(id, ver, r) => {
                    self.lossless_pending.remove(&(id, ver));
                    if let Some(src) = self.src_mut(id) {
                        src.lossless = Some((ver, r));
                    }
                }
                Msg::FrameThumb(gen, j, r) => {
                    if gen != self.video_gen {
                        continue;
                    }
                    self.thumb_pending.remove(&j);
                    if let Ok((size, rgba)) = r {
                        let img = egui::ColorImage::from_rgba_unmultiplied(size, &rgba);
                        let tex = ctx.load_texture(format!("ff-thumb-{gen}-{j}"), img, egui::TextureOptions::LINEAR);
                        if self.frame_thumbs.len() > 40 {
                            self.frame_thumbs.clear();
                        }
                        self.frame_thumbs.insert(j, (tex, size[0] as f32 / size[1].max(1) as f32));
                    }
                }
                Msg::Preview(key, r) => {
                    if self.preview.pending == Some(key) {
                        self.preview.pending = None;
                    }
                    match r {
                        Ok(d) => {
                            let tex = preview::to_textures(ctx, d);
                            self.preview.cache.push((key, tex));
                            if self.preview.cache.len() > 5 {
                                self.preview.cache.remove(0);
                            }
                        }
                        Err(e) => {
                            self.preview.errors.insert(key, e);
                        }
                    }
                }
            }
        }
    }

    // --------------------------------------------------------------- arayüz

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            logo(ui, &mut self.logo_tex);
            ui.label(RichText::new("FrameFix").size(18.0).strong());
            ui.add_space(14.0);
            if let (Some(p), Some(a)) = (&self.input, &self.analysis) {
                ui.separator();
                ui.label(RichText::new(file_name(p)).strong());
                ui.label(
                    RichText::new(format!(
                        "{}×{} · {} fps · {} kare · {}",
                        a.info.width,
                        a.info.height,
                        fmt_fps(a.info.fps()),
                        a.frame_count,
                        fmt_dur(a.frame_count as f64 / a.info.fps())
                    ))
                    .color(TEXT_DIM),
                );
            } else if let Some(p) = &self.input {
                ui.separator();
                ui.label(RichText::new(file_name(p)).strong());
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some((s, offline)) = self.gate.session() {
                    let email = s.email.clone();
                    let name = s.name.clone();
                    let busy = self.analysis_job.is_some() || self.export_job.is_some();
                    let mut logout = false;
                    let mut check_updates = false;
                    let up_enabled = self.updater.enabled();
                    ui.menu_button(RichText::new(format!("👤 {}", email.split('@').next().unwrap_or(&email))).color(TEXT_DIM), |ui| {
                        if let Some(n) = &name {
                            ui.label(RichText::new(n).strong());
                        }
                        ui.label(RichText::new(&email).color(TEXT_DIM));
                        if let Some(d) = offline {
                            ui.label(
                                RichText::new(format!(
                                    "Çevrimdışı: oturum {d} gündür doğrulanamadı ({} günü geçerse giriş istenir)",
                                    framefix::auth::OFFLINE_GRACE_DAYS
                                ))
                                .size(12.0)
                                .color(WARN),
                            );
                        }
                        ui.separator();
                        ui.label(RichText::new(format!("FrameFix {}", env!("CARGO_PKG_VERSION"))).size(12.0).color(TEXT_FAINT));
                        if up_enabled && ui.button("Güncellemeleri denetle").clicked() {
                            check_updates = true;
                            ui.close();
                        }
                        if ui
                            .add_enabled(!busy, egui::Button::new("Çıkış yap"))
                            .on_disabled_hover_text("Önce süren analiz ya da kaydın bitmesini bekleyin.")
                            .clicked()
                        {
                            logout = true;
                            ui.close();
                        }
                    });
                    if logout {
                        self.gate.logout();
                    }
                    if check_updates {
                        self.updater.check_now();
                    }
                    ui.add_space(4.0);
                }
                if self.gate.lock_pending() {
                    ui.label(RichText::new("⚠ Oturum sona erdi").color(WARN)).on_hover_text(
                        "Şirket hesabınız doğrulanamadı. Süren analiz ya da kayıt bitince FrameFix yeniden giriş isteyecek.",
                    );
                    ui.add_space(4.0);
                }
                self.updater.badge(ui);
                if ui.button("⚙ Ayarlar").clicked() {
                    self.show_settings = true;
                }
                let open = ui
                    .add_enabled(self.dialog.is_none(), egui::Button::new(RichText::new("Video Ekle…").strong()).fill(ACCENT))
                    .on_hover_text("Bir ya da birden çok video seçin; alttaki Kaynaklar şeridine eklenir. Dosyaları ya da bir klasörü pencereye sürükleyip bırakabilirsiniz.");
                if open.clicked() {
                    self.ask_video();
                }
                ui.add_space(6.0);
                let cur_sens = self.cur_src().map(|c| c.sensitivity).unwrap_or(self.settings.sensitivity);
                let mut s = cur_sens;
                egui::ComboBox::from_id_salt("sens")
                    .width(190.0)
                    .selected_text(s.label())
                    .show_ui(ui, |ui| {
                        for v in Sensitivity::ALL {
                            ui.selectable_value(&mut s, v, v.label());
                        }
                    })
                    .response
                    .on_hover_text(
                        "Hassasiyeti değiştirmek tespitleri anında yeniden hesaplar (video yeniden okunmaz). \
                         Açık videoya ve otomatik moddaki tüm kaynaklara uygulanır; elle düzenlediğiniz videolar korunur.",
                    );
                ui.label(RichText::new("Hassasiyet").color(TEXT_DIM));
                if s != cur_sens {
                    self.set_sensitivity(s);
                }
            });
        });
    }

    fn empty_state(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
        let avail = ui.available_rect_before_wrap();
        let size = vec2(560.0f32.min(avail.width() - 40.0), 330.0);
        let rect = Rect::from_center_size(avail.center() - vec2(0.0, 30.0), size);
        let painter = ui.painter();
        painter.rect_filled(rect, 14.0, if hovering { dim(ACCENT, 0.12) } else { CARD });
        for s in egui::Shape::dashed_line(
            &[rect.left_top(), rect.right_top(), rect.right_bottom(), rect.left_bottom(), rect.left_top()],
            Stroke::new(1.5, if hovering { ACCENT } else { BORDER }),
            8.0,
            6.0,
        ) {
            painter.add(s);
        }
        // simge: iki film karesi
        let c = rect.center_top() + vec2(0.0, 70.0);
        for (dx, col) in [(-22.0, dim(DUP, 0.9)), (6.0, dim(SKIP, 0.9))] {
            let r = Rect::from_center_size(c + vec2(dx, 0.0), vec2(46.0, 34.0));
            painter.rect_filled(r, 5.0, dim(col, 0.18));
            painter.rect_stroke(r, 5.0, Stroke::new(2.0, col), StrokeKind::Inside);
        }
        painter.text(c + vec2(0.0, 52.0), Align2::CENTER_CENTER, "Videoları buraya sürükleyip bırakın", FontId::proportional(20.0), TEXT);
        painter.text(
            c + vec2(0.0, 80.0),
            Align2::CENTER_CENTER,
            "Birden çok video ya da bir klasör bırakabilirsiniz; hepsi sırayla analiz edilir.",
            FontId::proportional(13.0),
            TEXT_DIM,
        );
        let btn_rect = Rect::from_center_size(c + vec2(0.0, 128.0), vec2(170.0, 36.0));
        let resp = ui.add_enabled_ui(self.dialog.is_none(), |ui| {
            ui.put(btn_rect, egui::Button::new(RichText::new("Video ekle…").size(15.0).strong()).fill(ACCENT))
        });
        if resp.inner.clicked() {
            self.ask_video();
        }
        ui.painter().text(
            rect.center_bottom() - vec2(0.0, 22.0),
            Align2::CENTER_CENTER,
            "MP4 · MOV · MKV · WEBM · ProRes · H.264 · HEVC",
            FontId::proportional(11.5),
            TEXT_FAINT,
        );
        // ffmpeg durumu
        let st_rect = Rect::from_center_size(rect.center_bottom() + vec2(0.0, 40.0), vec2(size.x, 30.0));
        match &self.tools {
            Ok(t) => {
                let v = t.version.split_whitespace().nth(2).unwrap_or("").to_string();
                ui.painter().text(
                    st_rect.center(),
                    Align2::CENTER_CENTER,
                    format!("✔ ffmpeg {v} hazır"),
                    FontId::proportional(12.0),
                    dim(OK, 0.85),
                );
            }
            Err(e) => {
                let r = Rect::from_center_size(rect.center_bottom() + vec2(0.0, 62.0), vec2(size.x, 74.0));
                ui.painter().rect_filled(r, 8.0, dim(DROP, 0.14));
                ui.painter().text(r.center_top() + vec2(0.0, 18.0), Align2::CENTER_CENTER, e, FontId::proportional(12.5), DROP);
                let b = ui.put(Rect::from_center_size(r.center_bottom() - vec2(0.0, 20.0), vec2(180.0, 26.0)), egui::Button::new("ffmpeg klasörü seç…"));
                if b.clicked() {
                    self.pick_ffmpeg_dir();
                }
            }
        }
    }

    fn pick_ffmpeg_dir(&mut self) {
        if self.dialog.is_none() {
            self.dialog = Some(dialogs::ffmpeg_dir());
        }
    }

    /// İncelenen kaynak henüz hazır değilken orta alan: analiz ilerlemesi, sıra ya da hata
    fn source_state(&mut self, ui: &mut egui::Ui) {
        let Some(src) = self.cur_src() else { return };
        let (id, status, name, err) = (src.id, src.status, src.name(), src.error.clone());
        let avail = ui.available_rect_before_wrap();
        let rect = Rect::from_center_size(avail.center() - vec2(0.0, 30.0), vec2(520.0f32.min(avail.width() - 40.0), 200.0));
        ui.painter().rect_filled(rect, 14.0, CARD);
        let inner = rect.shrink(28.0);
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(Layout::top_down(Align::Center)));
        match status {
            SrcStatus::Analyzing => {
                let Some(job) = self.analysis_job.as_ref().filter(|j| j.src == id) else { return };
                let (f, msg) = job.progress.lock().unwrap().clone();
                child.label(RichText::new("Video analiz ediliyor").size(18.0).strong());
                child.label(RichText::new(name).color(TEXT_DIM));
                child.add_space(14.0);
                child.add(egui::ProgressBar::new(f).desired_width(inner.width()).fill(ACCENT).corner_radius(4.0));
                child.add_space(6.0);
                let el = job.started.elapsed().as_secs_f32();
                let eta = if f > 0.05 { format!(" · kalan ~{}", fmt_dur((el / f - el) as f64)) } else { String::new() };
                child.label(RichText::new(format!("{msg}{eta}")).color(TEXT_DIM).size(12.5));
                child.add_space(10.0);
                if child.button("İptal").clicked() {
                    job.cancel.store(true, Ordering::Relaxed);
                }
            }
            SrcStatus::Waiting => {
                child.label(RichText::new("Analiz sırası bekleniyor").size(18.0).strong());
                child.label(RichText::new(name).color(TEXT_DIM));
                child.add_space(12.0);
                child.label(
                    RichText::new("Videolar sırayla analiz edilir; bu video sıradakilerden biri. Bu arada analizi biten başka bir videoyu inceleyebilirsiniz.")
                        .color(TEXT_DIM)
                        .size(12.5),
                );
            }
            SrcStatus::Failed => {
                let cancelled = err.as_deref() == Some("Analiz iptal edildi");
                if cancelled {
                    child.label(RichText::new("Analiz iptal edildi").size(18.0).strong());
                    child.label(RichText::new(name).color(TEXT_DIM));
                    child.add_space(10.0);
                    child.label(RichText::new("Bu video dışa aktarılmaz. İsterseniz yeniden analiz ettirebilirsiniz.").color(TEXT_DIM).size(12.5));
                } else {
                    child.label(RichText::new("Bu video analiz edilemedi").size(18.0).strong().color(DROP));
                    child.label(RichText::new(name).color(TEXT_DIM));
                    child.add_space(10.0);
                    child.label(RichText::new(err.unwrap_or_default()).color(TEXT_DIM).size(12.5));
                }
                child.add_space(10.0);
                let mut retry = false;
                let mut remove = false;
                child.horizontal(|ui| {
                    retry = ui.button(if cancelled { "Yeniden analiz et" } else { "Yeniden dene" }).clicked();
                    remove = ui.button("Kaynaklardan kaldır").clicked();
                });
                let ctx = ui.ctx().clone();
                if retry {
                    if let Some(s) = self.src_mut(id) {
                        s.status = SrcStatus::Waiting;
                        s.error = None;
                    }
                    self.pump(&ctx);
                }
                if remove {
                    self.remove_source(&ctx, id);
                }
            }
            SrcStatus::Ready => {}
        }
    }

    fn summary_row(&mut self, ui: &mut egui::Ui) {
        let Some(a) = &self.analysis else { return };
        let s = report::summary(&self.events);
        ui.horizontal(|ui| {
            stat_chip(ui, s.skips, "kare atlama", SKIP);
            stat_chip(ui, s.duplicates, "çift kare", DUP);
            stat_chip(ui, s.substitutions, "kare değişimi", SUB);
            if s.manual > 0 {
                stat_chip(ui, s.manual, "elle ara kare", MANUAL);
            }
            // Yapay zekâ videolarında hatalar çoğu zaman sabit aralıkla tekrar eder
            let periods: Vec<f32> = self.events.iter().filter_map(|e| e.period).collect();
            if !periods.is_empty() {
                let mut ps = periods.clone();
                ps.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                let p = ps[ps.len() / 2];
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.add_space(10.0);
                    pill(ui, &format!("Düzenli desen: ~{p:.0} karede bir"), ACCENT);
                })
                .response
                .on_hover_text(format!(
                    "Hatalar videoda yaklaşık her {p:.0} karede bir ({:.2} sn) tekrarlıyor; bu, yapay zekâ \
                     üretiminin parça sınırlarında tipiktir. Desenin beklediği noktalardaki zayıf adaylar \
                     da bu yüzden daha güvenle işaretlendi.",
                    p as f64 / a.info.fps()
                ));
            }
            if let Some(plan) = &self.plan {
                ui.add_space(10.0);
                let net = plan.net_change();
                let fps = a.info.fps();
                let active = self.events.iter().filter(|e| e.enabled).count();
                ui.label(RichText::new(format!("{}/{} düzeltme etkin", active, self.events.len())).color(TEXT_DIM));
                ui.label(RichText::new("·").color(TEXT_FAINT));
                if plan.keep_duration && net == 0 {
                    ui.label(RichText::new(format!("Süre korunuyor: {} kare", plan.output_count())).color(OK)).on_hover_text(
                        "Süreyi koru açık: çıktı kaynakla aynı sayıda kare. Ses ve timecode olduğu gibi kalır, \
                         dudak senkronu bozulmaz. Çift kare ile yakınındaki kare atlaması birbirini dengeler; \
                         dengelenemeyen hatalar çevresindeki kısa bir bölgeye yayılır.",
                    );
                } else {
                    ui.label(
                        RichText::new(format!(
                            "Çıktı {} kare ({:+} kare, {:+.0} ms)",
                            plan.output_count(),
                            net,
                            net as f64 / fps * 1000.0
                        ))
                        .color(if net == 0 { TEXT_DIM } else { WARN }),
                    )
                    .on_hover_text(if plan.keep_duration {
                        "Süreyi koru açık ama bazı düzeltmeler için yer yok (ör. sahne kesmesine çok yakın). Süre bu kadar değişecek."
                    } else {
                        "Kare atma süreyi kısaltır, ara kare ekleme uzatır. 'Ses senkronu' açıkken ses de aynı noktalarda kısaltılıp uzatılır, dudak senkronu korunur. Süreyi aynı tutmak için 'Süreyi koru'yu açın."
                    });
                }
                ui.label(RichText::new("·").color(TEXT_FAINT));
                ui.label(RichText::new(format!("{} ara kare üretilecek", plan.interp_count())).color(TEXT_DIM));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(format!("analiz {:.1} sn", a.elapsed_sec)).color(TEXT_FAINT).size(12.0));
            });
        });
    }

    fn event_list(&mut self, ui: &mut egui::Ui) {
        let Some(a) = self.analysis.clone() else { return };
        let fps = a.info.fps();
        let mut open_manual = false;
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("Tespitler ({})", self.events.len())).size(16.0).strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(egui::Button::new(RichText::new("+ Elle ara kare").color(MANUAL)).small())
                    .on_hover_text("Uygulamanın bulamadığı bir takılma için iki kare seçip arasına kare üretin.")
                    .clicked()
                {
                    open_manual = true;
                }
                if self.events.is_empty() {
                    return;
                }
                if ui.small_button("Tümünü kapat").clicked() {
                    self.events.iter_mut().for_each(|e| e.enabled = false);
                    self.user_edit();
                }
                if ui.small_button("Tümünü aç").clicked() {
                    self.events.iter_mut().for_each(|e| e.enabled = true);
                    self.user_edit();
                }
            });
        });
        ui.add_space(4.0);
        if open_manual {
            let start = self.shown_src.or_else(|| self.selected.and_then(|s| self.events.iter().find(|e| e.id == s)).map(|e| e.frame_span().0)).unwrap_or(0);
            self.open_manual(start);
        }
        if self.events.is_empty() {
            ui.add_space(30.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("✔ Sorun bulunamadı").size(17.0).color(OK));
                ui.add_space(6.0);
                ui.label(
                    RichText::new("Bu videoda çift kare ya da kare atlama tespit edilmedi. Şüpheli bir an varsa hassasiyeti 'Yüksek' yapıp tekrar bakın.")
                        .color(TEXT_DIM),
                );
                ui.add_space(6.0);
                ui.label(
                    RichText::new("Gözünüze takılan bir an varsa '+ Elle ara kare' ile iki kare seçip arasına kare üretebilirsiniz (ya da grafikte o noktaya çift tıklayın).")
                        .color(TEXT_DIM),
                );
            });
            return;
        }
        let mut changed = false;
        let mut new_sel = None;
        let mut edit_req: Option<(usize, usize, u32)> = None;
        let mut remove_req: Option<usize> = None;
        let selected = self.selected;
        let plan = self.plan.clone();
        let keep = self.settings.keep_duration;
        let rects = &mut self.card_rects;
        let scroll = std::mem::take(&mut self.scroll_to_selected);
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for e in self.events.iter_mut() {
                let is_sel = selected == Some(e.id);
                let col = kind_color(e.kind);
                let id = egui::Id::unique(("framefix-card", e.id));
                // Tıklama alanı çocuk widget'lardan önce kaydedilir ki onay kutusu/menü çalışsın
                let click = rects.get(&e.id).map(|r| ui.interact(*r, id, Sense::click()));
                let hovered = click.as_ref().map(|c| c.hovered()).unwrap_or(false);
                let frame = Frame::new()
                    .fill(if is_sel { CARD_HI } else if hovered { Color32::from_rgb(0x1F, 0x24, 0x2D) } else { CARD })
                    .corner_radius(8.0)
                    .inner_margin(Margin::symmetric(12, 10))
                    .stroke(Stroke::new(1.0, if is_sel { col } else { BORDER }));
                let resp = frame.show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        if ui.checkbox(&mut e.enabled, "").on_hover_text("Bu düzeltmeyi uygula / uygulama").changed() {
                            changed = true;
                        }
                        pill(ui, e.kind.label(), col);
                        ui.label(RichText::new(frames_text(e)).strong());
                        ui.label(RichText::new(timecode(e.frame, fps)).color(TEXT_DIM).size(12.0));
                        if e.kind != EventKind::Manual {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                confidence_badge(ui, e.confidence);
                            });
                        }
                    });
                    ui.label(RichText::new(describe_detection(e)).color(TEXT_DIM).size(12.5));
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Düzeltme:").color(TEXT_FAINT).size(12.5));
                        let allowed = e.allowed_actions();
                        if allowed.len() > 1 {
                            ui.add_enabled_ui(e.enabled, |ui| {
                                egui::ComboBox::from_id_salt(("act", e.id))
                                    .width(190.0)
                                    .selected_text(e.action.label_for(keep))
                                    .show_ui(ui, |ui| {
                                        for &act in allowed {
                                            if ui.selectable_value(&mut e.action, act, act.label_for(keep)).changed() {
                                                changed = true;
                                            }
                                        }
                                    });
                            });
                        } else {
                            ui.label(RichText::new(e.action.label_for(keep)).size(12.5));
                        }
                        if let Some((ma, mb)) = e.manual_range() {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.small_button("Kaldır").on_hover_text("Bu elle ara kareyi sil").clicked() {
                                    remove_req = Some(e.id);
                                }
                                if ui.small_button("Düzenle").on_hover_text("Kareleri ya da üretilecek kare sayısını değiştir").clicked() {
                                    edit_req = Some((ma, mb, e.missing));
                                }
                            });
                        }
                    });
                    let fix = describe_fix(e, plan.as_ref());
                    ui.label(RichText::new(fix).color(if e.enabled { dim(NEW, 0.9) } else { TEXT_FAINT }).size(12.0));
                });
                rects.insert(e.id, resp.response.rect);
                if is_sel && scroll {
                    ui.scroll_to_rect(resp.response.rect, Some(Align::Center));
                }
                if let Some(c) = click {
                    if c.clicked() {
                        new_sel = Some(e.id);
                    }
                    if c.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                }
                ui.add_space(6.0);
            }
        });
        if let Some(s) = new_sel {
            self.select(s);
        }
        if changed {
            self.user_edit();
        }
        if let Some(id) = remove_req {
            self.remove_manual(id);
        } else if let Some((ma, mb, n)) = edit_req {
            self.manual_dlg = Some(ManualDlg { a: ma, b: mb, n, n_touched: true, editing: Some((ma, mb)) });
        }
    }

    fn select(&mut self, id: usize) {
        if self.selected != Some(id) {
            self.selected = Some(id);
            self.pb.shown_key = None;
        }
    }

    fn preview_panel(&mut self, ui: &mut egui::Ui) {
        let (Some(a), Some(plan), Some(sel)) = (self.analysis.clone(), self.plan.clone(), self.selected) else {
            if self.analysis.is_some() && self.events.is_empty() {
                ui.centered_and_justified(|ui| {
                    ui.label(RichText::new("Önizlenecek bir tespit yok.").color(TEXT_FAINT));
                });
            }
            return;
        };
        let Some(e) = self.events.iter().find(|e| e.id == sel).cloned() else { return };
        let fps = a.info.fps();
        let col = kind_color(e.kind);
        ui.horizontal(|ui| {
            pill(ui, &format!("#{}", e.id), col);
            ui.label(RichText::new(format!("{} — {}", e.kind.label(), frames_text(&e))).size(17.0).strong());
            ui.label(RichText::new(timecode(e.frame, fps)).color(TEXT_DIM));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let mut en = e.enabled;
                let label = if en { "Düzeltme etkin" } else { "Devre dışı" };
                if ui.toggle_value(&mut en, label).on_hover_text("Kısayol: E").changed() {
                    if let Some(ev) = self.events.iter_mut().find(|x| x.id == sel) {
                        ev.enabled = en;
                    }
                    self.user_edit();
                }
            });
        });
        ui.label(RichText::new(describe_detection(&e)).color(TEXT_DIM));
        ui.label(RichText::new(format!("→ {}", describe_fix(&e, Some(&plan)))).color(if e.enabled { NEW } else { TEXT_FAINT }));
        ui.add_space(6.0);

        let backend = self.backend();
        let key = preview::preview_key(&a, &plan, &e, &backend);
        let ctx = ui.ctx().clone();
        self.request_preview(&ctx);
        if let Some(err) = self.preview.errors.get(&key) {
            ui.colored_label(DROP, format!("Önizleme oluşturulamadı: {err}"));
            return;
        }
        let Some(pv) = self.preview.get(key) else {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| {
                ui.add(egui::Spinner::new().size(28.0));
                ui.add_space(8.0);
                ui.label(RichText::new("Önizleme hazırlanıyor…").color(TEXT_DIM));
                ui.label(RichText::new("Kareler okunuyor ve ara kareler üretiliyor.").color(TEXT_FAINT).size(12.0));
            });
            return;
        };

        // oynatma durumu
        if self.pb.shown_key != Some(key) {
            self.pb.shown_key = Some(key);
            self.pb.idx = match self.view_mode {
                ViewMode::Before => pv.focus_before,
                _ => pv.focus_after,
            };
            self.pb.acc = 0.0;
        }
        let seq_len = match self.view_mode {
            ViewMode::Before => pv.before.len(),
            ViewMode::After => pv.after.len(),
            ViewMode::Side => pv.before.len().max(pv.after.len()),
        }
        .max(1);
        let now = ui.input(|i| i.time);
        if self.pb.playing {
            let dt = self.pb.last_time.map(|t| now - t).unwrap_or(0.0).min(0.25);
            self.pb.acc += dt * fps * self.pb.speed as f64;
            while self.pb.acc >= 1.0 {
                self.pb.acc -= 1.0;
                self.pb.idx = (self.pb.idx + 1) % seq_len;
            }
            ui.ctx().request_repaint();
        }
        self.pb.last_time = Some(now);
        self.pb.idx = self.pb.idx.min(seq_len - 1);

        // kontrol çubuğu
        ui.horizontal(|ui| {
            let mut vm = self.view_mode;
            segmented(ui, &mut vm, &[(ViewMode::Before, "Önce (orijinal)"), (ViewMode::After, "Sonra (düzeltilmiş)"), (ViewMode::Side, "Yan yana")]);
            if vm != self.view_mode {
                // aynı ana karşılık gelen kareye geç
                self.pb.idx = match vm {
                    ViewMode::Before => pv.focus_before,
                    _ => pv.focus_after,
                };
                self.view_mode = vm;
            }
            ui.add_space(12.0);
            let play_lbl = if self.pb.playing { "❚❚ Durdur" } else { "▶ Oynat" };
            if ui.add(egui::Button::new(RichText::new(play_lbl).strong()).min_size(vec2(96.0, 26.0))).on_hover_text("Kısayol: Boşluk").clicked() {
                self.pb.playing = !self.pb.playing;
            }
            if ui.button("◀").on_hover_text("Önceki kare (←)").clicked() {
                self.pb.playing = false;
                self.pb.idx = (self.pb.idx + seq_len - 1) % seq_len;
            }
            if ui.button("▶").on_hover_text("Sonraki kare (→)").clicked() {
                self.pb.playing = false;
                self.pb.idx = (self.pb.idx + 1) % seq_len;
            }
            ui.add_space(8.0);
            ui.label(RichText::new("Hız").color(TEXT_DIM));
            for (v, l) in [(1.0f32, "1×"), (0.5, "½×"), (0.25, "¼×")] {
                if ui.selectable_label((self.pb.speed - v).abs() < 1e-3, l).clicked() {
                    self.pb.speed = v;
                }
            }
        });
        ui.add_space(6.0);

        // ana görüntüleyici: film şeritlerine ve ipucu satırına yer bırak
        let avail = ui.available_size();
        // kısa pencerede film şeritleri küçülür ki ikisi de görünsün
        let strip_h = if avail.y < 620.0 { 44.0 } else { 58.0 };
        let strips_total = 2.0 * strip_h + 160.0;
        let view_h = (avail.y - strips_total).max(120.0);
        let (view_rect, _) = ui.allocate_exact_size(vec2(avail.x, view_h), Sense::hover());
        let painter = ui.painter_at(view_rect);
        painter.rect_filled(view_rect, 8.0, Color32::from_rgb(8, 9, 12));
        let idx = self.pb.idx;
        match self.view_mode {
            ViewMode::Before => {
                if let Some(f) = pv.before.get(idx) {
                    draw_frame(&painter, view_rect.shrink(6.0), f, "ÖNCE");
                }
            }
            ViewMode::After => {
                if let Some(f) = pv.after.get(idx) {
                    draw_frame(&painter, view_rect.shrink(6.0), f, "SONRA");
                }
            }
            ViewMode::Side => {
                let half = view_rect.width() / 2.0;
                let l = Rect::from_min_size(view_rect.min, vec2(half, view_rect.height())).shrink(6.0);
                let r = Rect::from_min_size(view_rect.min + vec2(half, 0.0), vec2(half, view_rect.height())).shrink(6.0);
                if let Some(f) = pv.before.get(idx.min(pv.before.len().saturating_sub(1))) {
                    draw_frame(&painter, l, f, "ÖNCE");
                }
                if let Some(f) = pv.after.get(idx.min(pv.after.len().saturating_sub(1))) {
                    draw_frame(&painter, r, f, "SONRA");
                }
            }
        }
        // gösterilen karenin açıklaması (ara karede yumuşak geçiş oranı dahil)
        let shown: Option<&TexFrame> = match self.view_mode {
            ViewMode::Before => pv.before.get(idx),
            _ => pv.after.get(idx.min(pv.after.len().saturating_sub(1))),
        };
        self.shown_src = shown.and_then(|f| f.src);
        if let Some(f) = shown {
            let col = if f.tag == Tag::Interpolated { NEW } else { TEXT_DIM };
            ui.label(RichText::new(format!("Gösterilen: {}", f.detail)).color(col).size(12.5));
        }
        ui.add_space(4.0);
        let cur_b = matches!(self.view_mode, ViewMode::Before | ViewMode::Side).then_some(idx.min(pv.before.len().saturating_sub(1)));
        let cur_a = matches!(self.view_mode, ViewMode::After | ViewMode::Side).then_some(idx.min(pv.after.len().saturating_sub(1)));
        let mut clicked: Option<(bool, usize)> = None;
        let mut pick: Option<StripAct> = None;
        ui.label(RichText::new(format!("Önce — orijinal kareler ({})", pv.before.len())).color(TEXT_DIM).size(12.5));
        match filmstrip(ui, "strip_b", &pv.before, cur_b, strip_h) {
            Some(StripAct::Click(i)) => clicked = Some((true, i)),
            Some(p) => pick = Some(p),
            None => {}
        }
        ui.label(RichText::new(format!("Sonra — çıktıya gidecek kareler ({})", pv.after.len())).color(TEXT_DIM).size(12.5));
        match filmstrip(ui, "strip_a", &pv.after, cur_a, strip_h) {
            Some(StripAct::Click(i)) => clicked = Some((false, i)),
            Some(p) => pick = Some(p),
            None => {}
        }
        match pick {
            Some(StripAct::PickA(j)) => self.open_manual(j),
            Some(StripAct::PickB(j)) => self.pick_manual_b(j),
            _ => {}
        }
        if let Some((before, i)) = clicked {
            self.pb.playing = false;
            self.pb.idx = i;
            if self.view_mode != ViewMode::Side {
                self.view_mode = if before { ViewMode::Before } else { ViewMode::After };
            }
        }
        ui.label(RichText::new("Boşluk: oynat/durdur · ←/→: kare · ↑/↓: önceki/sonraki tespit · E: aç/kapat").color(TEXT_FAINT).size(11.5));
    }

    fn export_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Çıktı").color(TEXT_DIM));
            // 0: kayıpsız, 1..: yeniden kodlama codec'leri
            const LOSSLESS: &str = "Kayıpsız — kaynakla aynı codec (önerilen)";
            let cur_label = if self.settings.lossless { LOSSLESS } else { self.settings.codec.label() };
            let mut pick: Option<Option<Codec>> = None;
            egui::ComboBox::from_id_salt("codec").width(300.0).selected_text(cur_label).show_ui(ui, |ui| {
                if ui
                    .selectable_label(self.settings.lossless, LOSSLESS)
                    .on_hover_text(
                        "Dokunulmayan kareler kaynaktan bayt bayt kopyalanır; yalnızca eklenen ya da değişen kareler yeni. \\
                         Renk ve kalite birebir korunur, dosya boyutu yalnızca eklenen kareler kadar artar. \\
                         MP4/MOV içindeki H.264, HEVC ve ProRes desteklenir; desteklenmeyen dosyalar aşağıdaki codec ile yeniden kodlanır.",
                    )
                    .clicked()
                {
                    pick = Some(None);
                }
                ui.separator();
                for c in Codec::ALL {
                    if ui.selectable_label(!self.settings.lossless && self.settings.codec == c, c.label()).clicked() {
                        pick = Some(Some(c));
                    }
                }
            });
            match pick {
                Some(None) => {
                    self.settings.lossless = true;
                    self.settings.save();
                }
                Some(Some(c)) => {
                    self.settings.lossless = false;
                    self.settings.codec = c;
                    self.settings.save();
                }
                None => {}
            }
            ui.add_space(8.0);
            ui.label(RichText::new("Ara kare").color(TEXT_DIM));
            // 0: hibrit (akış + gömülü RIFE), 1: yalnız akış, 2: harici rife-ncnn-vulkan
            let embedded = framefix::rife::find_model().is_some();
            let cur = if self.settings.use_rife && self.rife.is_some() {
                2
            } else if self.settings.flow_only || !embedded {
                1
            } else {
                0
            };
            let labels = ["Hibrit: optik akış + RIFE 4.26", "Yalnızca optik akış", "Harici rife-ncnn-vulkan"];
            let mut sel = cur;
            egui::ComboBox::from_id_salt("interp").width(220.0).selected_text(labels[sel]).show_ui(ui, |ui| {
                ui.add_enabled_ui(embedded, |ui| {
                    ui.selectable_value(&mut sel, 0, labels[0])
                        .on_hover_text("Önerilen. Hareketin net olduğu yerde optik akış, örtülme ve hızlı bulanık ön planda gömülü yapay zekâ modeli (RIFE 4.26) kullanılır.")
                        .on_disabled_hover_text("Gömülü model dosyası bulunamadı.");
                });
                ui.selectable_value(&mut sel, 1, labels[1]).on_hover_text("Daha hızlı; zor örtülmelerde yumuşak geçişe düşer.");
                ui.add_enabled_ui(self.rife.is_some(), |ui| {
                    ui.selectable_value(&mut sel, 2, labels[2])
                        .on_disabled_hover_text("rife-ncnn-vulkan bulunamadı — Ayarlar'dan seçebilirsiniz.");
                });
            });
            if sel != cur {
                self.settings.use_rife = sel == 2;
                self.settings.flow_only = sel == 1;
                self.settings.save();
            }
            // kayıpsız tahmini (incelenen video)
            if self.settings.lossless {
                if let Some(id) = self.cur.filter(|_| self.analysis.is_some()) {
                    self.request_lossless_estimate(id);
                    let ver = self.plan_ver;
                    ui.add_space(8.0);
                    match self.src(id).and_then(|s| s.lossless.as_ref()).filter(|x| x.0 == ver).map(|x| &x.1) {
                        Some(Ok((c, i, e))) => {
                            let txt = if *e == 0 {
                                format!("✔ {c} kare aynen · {i} yeni")
                            } else {
                                format!("{c} aynen · {i} yeni · {e} kodlanacak")
                            };
                            ui.label(RichText::new(txt).color(if *e == 0 { OK } else { WARN }).size(12.5)).on_hover_text(
                                "Kayıpsız modda bu videonun karelerinin kaçının kaynaktan aynen geleceği. Eklenen ara kareler akışa \\
                                 ayrı kare olarak girer; komşu kareler değişmez. Kare düzeyinde eklenemeyen değişiklikler (ör. başka \\
                                 karelerin dayandığı bir karenin çıkarılması) bulunduğu bölümün yeniden kodlanmasını gerektirir.",
                            );
                        }
                        Some(Err(e)) => {
                            ui.label(RichText::new("Kayıpsız kullanılamaz").color(WARN).size(12.5)).on_hover_text(format!(
                                "{e}. Bu video {} ile yeniden kodlanacak.",
                                framefix::render::fallback_codec(
                                    &self.analysis.as_ref().unwrap().info,
                                    &self.input.clone().unwrap_or_default().with_extension(self.settings.codec.extension()),
                                    self.settings.codec
                                )
                                .short()
                            ));
                        }
                        None => {
                            ui.add(egui::Spinner::new().size(12.0));
                        }
                    }
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let cur_busy = self.cur_src().map(|s| s.exporting()).unwrap_or(false);
                let btn = egui::Button::new(RichText::new("Bu videoyu kaydet…").size(14.5).strong().color(Color32::WHITE))
                    .fill(ACCENT)
                    .min_size(vec2(190.0, 32.0));
                if ui
                    .add_enabled(self.plan.is_some() && self.dialog.is_none() && !cur_busy, btn)
                    .on_hover_text("İncelediğiniz videoyu, seçtiğiniz yere kaydeder (dışa aktarma kuyruğuna girer).")
                    .clicked()
                {
                    self.start_export();
                }
                let mut keep = self.settings.keep_duration;
                if ui
                    .checkbox(&mut keep, RichText::new("Süreyi koru").strong())
                    .on_hover_text(
                        "Açıksa çıktı kaynakla aynı sayıda kare olur: süre, timecode ve ses birebir aynı kalır, dudak senkronu bozulmaz.\n\n\
                         • Kare değişimi: kopya kare ara kareyle değiştirilir.\n\
                         • Çift kare + birkaç kare sonra gelen atlama: kopya atılır, aradaki kareler bir kare kayar, atlamaya tek ara kare eklenir.\n\
                         • Dengelenemeyen çift kare ya da atlama: hata çevresindeki ~10 kareye yayılır (hareket o kısa bölgede ~%11 yavaşlar ya da hızlanır).\n\n\
                         Kapalıysa kare atılır/eklenir ve süre değişir.",
                    )
                    .changed()
                {
                    self.set_keep_duration(keep);
                }
                ui.add_space(4.0);
                let mut sync = self.settings.audio_sync;
                let keep_on = self.settings.keep_duration;
                if ui
                    .add_enabled(!keep_on, egui::Checkbox::new(&mut sync, "Ses senkronu"))
                    .on_hover_text(
                        "Açıksa kare atılan ya da eklenen her noktada ses de o kadar kısaltılır ya da uzatılır; \
                         dudak senkronu bozulmaz. Değişiklik noktanın çevresindeki ~0,8 sn'ye yayılır, sesin perdesi değişmez; \
                         geri kalan ses birebir aynıdır. Süreyi etkilemeyen düzeltmelerde (kare değiştirme, yumuşatma) sese dokunulmaz. \
                         Kapalıysa ses olduğu gibi kopyalanır.",
                    )
                    .on_disabled_hover_text("'Süreyi koru' açıkken süre değişmediği için ses olduğu gibi (bayt bayt) kopyalanır; senkron zaten korunur.")
                    .changed()
                {
                    self.settings.audio_sync = sync;
                    self.settings.save();
                }
                ui.add_space(4.0);
                let mut rep = self.settings.write_report;
                if ui
                    .checkbox(&mut rep, "Rapor")
                    .on_hover_text(
                        "Açıksa kayıt bittikten sonra rapor dosyaları (.txt ve .json) yazılır: tek videoda videonun yanına, \
                         toplu dışa aktarmada bütün videolar için tek bir rapor (kayıt klasörüne). Kapalıysa rapor yazılmaz.",
                    )
                    .changed()
                {
                    self.settings.write_report = rep;
                    self.settings.save();
                }
                ui.add_space(4.0);
                if let Some(job) = &self.export_job {
                    let (f, msg) = job.progress.lock().unwrap().clone();
                    let name = self.src(job.src).map(|s| s.name()).unwrap_or_default();
                    let left = self.sources.iter().filter(|s| matches!(s.export, ExportState::Queued(_))).count();
                    if ui.button("İptal").on_hover_text("Bu videonun dışa aktarmasını durdurur; kuyruktaki diğerleri devam eder.").clicked() {
                        job.cancel.store(true, Ordering::Relaxed);
                    }
                    let extra = if left > 0 { format!(" (+{left} sırada)") } else { String::new() };
                    ui.add(
                        egui::ProgressBar::new(f)
                            .desired_width(300.0)
                            .fill(ACCENT)
                            .text(RichText::new(format!("{name}{extra}: {msg}")).size(11.5)),
                    );
                }
            });
        });
    }

    /// Alttaki Kaynaklar şeridi: kuyruktaki videolar
    fn sources_strip(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let n_pending = self.pending_export_count();
        ui.horizontal(|ui| {
            let arrow = if self.sources_collapsed { "▸" } else { "▾" };
            if ui
                .add(egui::Button::new(RichText::new(format!("{arrow} Kaynaklar ({})", self.sources.len())).strong().size(14.5)).frame(false))
                .on_hover_text(if self.sources_collapsed { "Şeridi aç" } else { "Şeridi daralt (önizlemeye yer açar)" })
                .clicked()
            {
                self.sources_collapsed = !self.sources_collapsed;
            }
            if ui.add_enabled(self.dialog.is_none(), egui::Button::new("+ Ekle").small()).on_hover_text("Video ekle (birden çok seçebilirsiniz)").clicked() {
                self.ask_video();
            }
            ui.add_space(10.0);
            let auto = self.sources.iter().filter(|s| !s.edited).count();
            let manual = self.sources.len() - auto;
            ui.label(RichText::new(format!("{auto} otomatik · {manual} elle düzenlendi")).color(TEXT_FAINT).size(12.0)).on_hover_text(
                "Otomatik moddaki videolar üstteki hassasiyetle bulunan tespitlerle dışa aktarılır; incelemeniz gerekmez. \\
                 Bir videoda tespitleri değiştirdiğiniz anda o video 'elle' moda geçer ve değişiklikleriniz korunur.",
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let btn = egui::Button::new(RichText::new(format!("Tümünü dışa aktar ({n_pending})")).strong().color(Color32::WHITE))
                    .fill(if n_pending > 0 { ACCENT } else { CARD_HI })
                    .min_size(vec2(170.0, 26.0));
                if ui
                    .add_enabled(n_pending > 0, btn)
                    .on_hover_text("Dahil edilen tüm videoları sırayla kaydeder. Analizi sürenler bitince sıraya girer.")
                    .clicked()
                {
                    self.export_all(&ctx);
                }
                ui.add_space(6.0);
                let place = match &self.settings.out_dir {
                    Some(d) => format!("📁 {}", file_name(d)),
                    None => "Her videonun kendi klasörü".to_string(),
                };
                let mut choose = false;
                let mut reset = false;
                egui::ComboBox::from_id_salt("outdir").width(200.0).selected_text(place).show_ui(ui, |ui| {
                    if ui.selectable_label(self.settings.out_dir.is_none(), "Her videonun kendi klasörü").clicked() {
                        reset = true;
                    }
                    if let Some(d) = &self.settings.out_dir {
                        let _ = ui.selectable_label(true, d.display().to_string());
                    }
                    if ui.selectable_label(false, "Klasör seç…").clicked() {
                        choose = true;
                    }
                });
                ui.label(RichText::new("Kayıt yeri").color(TEXT_DIM));
                if reset {
                    self.settings.out_dir = None;
                    self.settings.save();
                }
                if choose && self.dialog.is_none() {
                    self.dialog = Some(dialogs::out_dir(self.settings.out_dir.as_deref().or(self.settings.last_dir.as_deref())));
                }
            });
        });
        if self.sources_collapsed {
            return;
        }
        ui.add_space(4.0);
        let mut act: Option<(u64, &'static str)> = None;
        egui::ScrollArea::horizontal().id_salt("sources-scroll").auto_shrink([false, true]).show(ui, |ui| {
            ui.horizontal(|ui| {
                for s in &self.sources {
                    let is_cur = self.cur == Some(s.id);
                    let ana = self.analysis_job.as_ref().filter(|j| j.src == s.id).map(|j| j.progress.lock().unwrap().0);
                    let exp = self.export_job.as_ref().filter(|j| j.src == s.id).map(|j| j.progress.lock().unwrap().0);
                    if let Some(a) = source_card(ui, s, is_cur, ana, exp) {
                        act = Some((s.id, a));
                    }
                    ui.add_space(4.0);
                }
            });
        });
        if let Some((id, a)) = act {
            match a {
                "open" => self.switch_to(id),
                "toggle" => {
                    if let Some(s) = self.src_mut(id) {
                        s.included = !s.included;
                    }
                }
                "remove" => self.remove_source(&ctx, id),
                "auto" => self.reset_auto(id),
                "export" => {
                    self.stash();
                    self.queue_export(&ctx, id, None);
                }
                "cancel" => {
                    if let Some(j) = self.export_job.as_ref().filter(|j| j.src == id) {
                        j.cancel.store(true, Ordering::Relaxed);
                    } else if let Some(s) = self.src_mut(id) {
                        if matches!(s.export, ExportState::Queued(_)) {
                            s.export = ExportState::Idle;
                        }
                    }
                    self.batch.retain(|x| *x != id);
                }
                "reveal" => {
                    if let Some(ExportState::Done(r)) = self.src(id).map(|s| &s.export) {
                        reveal(&r.output);
                    }
                }
                _ => {}
            }
        }
    }

    fn export_done_window(&mut self, ctx: &egui::Context) {
        let Some(res) = self.export_done.clone() else { return };
        let mut open = true;
        let fps = self.analysis.as_ref().map(|a| a.info.fps()).unwrap_or(24.0);
        egui::Window::new(RichText::new("✔ Dışa aktarma tamamlandı").strong())
            .id(egui::Id::unique("framefix-export-done"))
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .default_width(560.0)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.label(RichText::new(file_name(&res.output)).strong().size(15.0));
                ui.label(RichText::new(res.output.parent().map(|p| p.display().to_string()).unwrap_or_default()).color(TEXT_FAINT).size(12.0));
                ui.add_space(6.0);
                let src = self.analysis.as_ref().map(|a| a.frame_count).unwrap_or(0);
                ui.label(format!(
                    "{} kare yazıldı ({:+} kare), {} ara kare üretildi, süre {:.1} sn.",
                    res.frames_out,
                    res.frames_out as i64 - src as i64,
                    res.interpolated,
                    res.elapsed_sec
                ));
                result_codec_lines(ui, &res);
                ui.add_space(8.0);
                ui.label(RichText::new("Yapılan işlemler").strong());
                let (events, plan) = self.export_snapshot.clone().unwrap_or_else(|| (self.events.clone(), self.plan.clone()));
                egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                    for e in &events {
                        ui.horizontal_wrapped(|ui| {
                            pill(ui, e.kind.label(), if e.enabled { kind_color(e.kind) } else { TEXT_FAINT });
                            ui.label(RichText::new(format!("{} ({})", frames_text(e), timecode(e.frame, fps))).strong());
                        });
                        ui.label(
                            RichText::new(describe_fix(e, plan.as_ref()))
                                .color(if e.enabled { TEXT_DIM } else { TEXT_FAINT })
                                .size(12.5),
                        );
                        ui.add_space(4.0);
                    }
                    if events.is_empty() {
                        ui.label(RichText::new("Düzeltme gerekmedi; video yeniden kodlandı.").color(TEXT_DIM));
                    }
                });
                for w in &res.warnings {
                    ui.colored_label(WARN, w);
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button(if cfg!(target_os = "macos") { "Finder'da göster" } else { "Klasörü aç" }).clicked() {
                        reveal(&res.output);
                    }
                    if let Some((txt, _)) = &res.report_paths {
                        if ui.button("Raporu göster").clicked() {
                            self.show_report = std::fs::read_to_string(txt).ok();
                        }
                    }
                });
            });
        if !open {
            self.export_done = None;
        }
    }

    /// Toplu dışa aktarmanın özeti
    fn batch_window(&mut self, ctx: &egui::Context) {
        let Some(ids) = self.batch_done.clone() else { return };
        let mut open = true;
        let mut show: Option<PathBuf> = None;
        let mut open_report: Option<String> = None;
        egui::Window::new(RichText::new("Toplu dışa aktarma tamamlandı").strong())
            .id(egui::Id::unique("framefix-batch-done"))
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .default_width(620.0)
            .open(&mut open)
            .show(ctx, |ui| {
                let ok = ids.iter().filter(|id| matches!(self.src(**id).map(|s| &s.export), Some(ExportState::Done(_)))).count();
                ui.label(RichText::new(format!("{ok}/{} video kaydedildi.", ids.len())).size(15.0));
                if let Some((txt, _)) = &self.batch_report {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("Rapor: {} (+ .json)", file_name(txt))).color(TEXT_DIM).size(12.5));
                        if ui.small_button("Raporu göster").clicked() {
                            open_report = std::fs::read_to_string(txt).ok();
                        }
                        if ui.small_button(if cfg!(target_os = "macos") { "Finder'da göster" } else { "Klasörü aç" }).clicked() {
                            show = Some(txt.clone());
                        }
                    });
                }
                ui.add_space(6.0);
                egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                    for id in &ids {
                        let Some(s) = self.src(*id) else { continue };
                        ui.horizontal(|ui| match &s.export {
                            ExportState::Done(r) => {
                                ui.label(RichText::new("✔").color(OK));
                                ui.label(RichText::new(s.name()).strong());
                                ui.label(RichText::new(format!("→ {}", file_name(&r.output))).color(TEXT_DIM));
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui.small_button("Göster").clicked() {
                                        show = Some(r.output.clone());
                                    }
                                });
                            }
                            ExportState::Failed(e) => {
                                ui.label(RichText::new("✖").color(DROP));
                                ui.label(RichText::new(s.name()).strong());
                                ui.label(RichText::new(e).color(DROP).size(12.0));
                            }
                            _ => {
                                ui.label(RichText::new("–").color(TEXT_FAINT));
                                ui.label(RichText::new(s.name()).strong());
                                ui.label(RichText::new("iptal edildi").color(TEXT_FAINT));
                            }
                        });
                        if let ExportState::Done(r) = &s.export {
                            ui.indent(("bi", *id), |ui| {
                                ui.label(
                                    RichText::new(format!("{} düzeltme, {} ara kare.", s.snapshot.as_ref().map(|x| x.0.iter().filter(|e| e.enabled).count()).unwrap_or(0), r.interpolated))
                                        .color(TEXT_DIM)
                                        .size(12.0),
                                );
                                result_codec_lines(ui, r);
                            });
                        }
                        ui.add_space(4.0);
                    }
                });
            });
        if let Some(p) = show {
            reveal(&p);
        }
        if open_report.is_some() {
            self.show_report = open_report;
        }
        if !open {
            self.batch_done = None;
        }
    }

    fn report_window(&mut self, ctx: &egui::Context) {
        let Some(text) = self.show_report.clone() else { return };
        let mut open = true;
        egui::Window::new("Rapor").default_size([720.0, 520.0]).open(&mut open).show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.add(egui::Label::new(RichText::new(text).monospace().size(12.5)).selectable(true));
            });
        });
        if !open {
            self.show_report = None;
        }
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            return;
        }
        let mut open = true;
        egui::Window::new("Ayarlar")
            .collapsible(false)
            .resizable(false)
            .default_width(560.0)
            .anchor(Align2::CENTER_TOP, [0.0, 90.0])
            .open(&mut open)
            .show(ctx, |ui| {
            ui.label(RichText::new("ffmpeg").strong());
            match &self.tools {
                Ok(t) => {
                    ui.label(RichText::new(format!("✔ {}", t.version)).color(OK).size(12.5));
                    ui.label(RichText::new(t.ffmpeg.display().to_string()).color(TEXT_FAINT).size(12.0));
                }
                Err(e) => {
                    ui.colored_label(DROP, e);
                }
            }
            ui.horizontal(|ui| {
                if ui.button("ffmpeg klasörü seç…").clicked() {
                    self.pick_ffmpeg_dir();
                }
                if self.settings.ffmpeg_dir.is_some() && ui.button("Otomatik bul").clicked() {
                    self.settings.ffmpeg_dir = None;
                    self.settings.save();
                    fftools::set_override_dir(None);
                    self.tools = fftools::tools().map_err(|e| e.to_string());
                }
            });
            ui.add_space(10.0);
            ui.separator();
            ui.label(RichText::new("Yapay zekâ ile ara kare (RIFE 4.26)").strong());
            ui.label(
                RichText::new(match framefix::rife::find_model() {
                    Some(_) => "✔ Uygulamaya gömülü; ek kurulum gerekmez. Alt çubuktaki \"Ara kare\" menüsünde varsayılan \"Hibrit\" seçeneği bunu kullanır.",
                    None => "Gömülü model dosyası bulunamadı (Resources/models/rife426.ffm). Yalnızca optik akış kullanılabilir.",
                })
                .color(TEXT_DIM)
                .size(12.5),
            );
            ui.add_space(6.0);
            ui.label(RichText::new("Harici rife-ncnn-vulkan (isteğe bağlı, gelişmiş)").strong());
            match &self.rife {
                Some(Backend::Rife { exe, model }) => {
                    ui.label(RichText::new(format!("✔ {}", exe.display())).color(OK).size(12.5));
                    ui.label(
                        RichText::new(match model {
                            Some(m) => format!("Model: {}", file_name(m)),
                            None => "rife-v4 modeli bulunamadı: yalnızca tam ortadaki ara kareler RIFE ile üretilebilir.".into(),
                        })
                        .color(TEXT_FAINT)
                        .size(12.0),
                    );
                }
                _ => {
                    ui.label(
                        RichText::new("Seçilmedi. Gerekli değil; yalnızca kendi rife-ncnn-vulkan kurulumunuzu denemek isterseniz aşağıdan seçin.")
                            .color(TEXT_DIM)
                            .size(12.5),
                    );
                }
            }
            if ui.add_enabled(self.dialog.is_none(), egui::Button::new("rife-ncnn-vulkan dosyasını seç…")).clicked() {
                self.dialog = Some(dialogs::rife_exe());
            }
            ui.add_space(10.0);
            ui.separator();
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("FrameFix {}", env!("CARGO_PKG_VERSION"))).color(TEXT_FAINT).size(12.0));
                if self.updater.enabled() && ui.small_button("Güncellemeleri denetle").clicked() {
                    self.updater.check_now();
                }
            });
        });
        if !open {
            self.show_settings = false;
        }
    }

    fn keyboard(&mut self, ctx: &egui::Context) {
        if self.analysis.is_none() || ctx.memory(|m| m.focused().is_some()) {
            return;
        }
        let (space, up, down, left, right, e_key) = ctx.input(|i| {
            (
                i.key_pressed(Key::Space),
                i.key_pressed(Key::ArrowUp),
                i.key_pressed(Key::ArrowDown),
                i.key_pressed(Key::ArrowLeft),
                i.key_pressed(Key::ArrowRight),
                i.key_pressed(Key::E),
            )
        });
        if space {
            self.pb.playing = !self.pb.playing;
        }
        if left {
            self.pb.playing = false;
            self.pb.idx = self.pb.idx.saturating_sub(1);
        }
        if right {
            self.pb.playing = false;
            self.pb.idx += 1;
        }
        if up || down {
            if let Some(pos) = self.selected.and_then(|s| self.events.iter().position(|e| e.id == s)) {
                let np = if up { pos.saturating_sub(1) } else { (pos + 1).min(self.events.len().saturating_sub(1)) };
                let id = self.events[np].id;
                self.select(id);
                self.scroll_to_selected = true;
            }
        }
        if e_key {
            if let Some(s) = self.selected {
                if let Some(ev) = self.events.iter_mut().find(|e| e.id == s) {
                    ev.enabled = !ev.enabled;
                }
                self.user_edit();
            }
        }
    }
}

impl eframe::App for FrameFixApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let busy = self.analysis_job.is_some() || self.export_job.is_some();
        // açıkken saatte bir oturum denetimi (hesap kapatılmışsa süren iş bitince kilitlenir)
        self.gate.tick(&ctx, busy);
        // şirket hesabıyla giriş yapılmadan uygulama açılmaz
        if !self.gate.ready() {
            self.gate.poll();
            if !self.gate.ready() {
                egui::CentralPanel::default()
                    .frame(Frame::new().fill(BG))
                    .show(ui, |ui| self.gate.ui(ui, &mut self.logo_tex));
                return;
            }
        }
        if let Some(p) = self.pending_initial.take() {
            self.add_sources(&ctx, vec![p]);
        }
        self.updater.tick(&ctx);
        self.poll(&ctx);

        self.poll_dialog(&ctx);

        // sürükle-bırak (birden çok dosya ya da klasör)
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()).collect());
        if !dropped.is_empty() {
            self.add_sources(&ctx, dropped);
        }

        let title = match &self.input {
            Some(p) if self.sources.len() > 1 => format!("FrameFix — {} ({} video)", file_name(p), self.sources.len()),
            Some(p) => format!("FrameFix — {}", file_name(p)),
            None => "FrameFix".to_string(),
        };
        if title != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }

        self.keyboard(&ctx);
        // şeritteki sayılar için incelenen kaynağı güncel tut
        self.stash();

        egui::Panel::top("top")
            .frame(Frame::new().fill(PANEL).inner_margin(Margin::symmetric(16, 10)))
            .show(ui, |ui| self.top_bar(ui));

        if !self.sources.is_empty() {
            egui::Panel::bottom("bottom")
                .frame(Frame::new().fill(PANEL).inner_margin(Margin::symmetric(16, 10)))
                .show(ui, |ui| self.export_bar(ui));
            egui::Panel::bottom("sources")
                .frame(Frame::new().fill(Color32::from_rgb(0x12, 0x15, 0x1B)).inner_margin(Margin { left: 16, right: 16, top: 8, bottom: 8 }))
                .show(ui, |ui| self.sources_strip(ui));
        }

        egui::CentralPanel::default()
            .frame(Frame::new().fill(BG).inner_margin(Margin::symmetric(16, 12)))
            .show(ui, |ui| {
                if let Some(err) = self.error.clone() {
                    Frame::new()
                        .fill(dim(DROP, 0.14))
                        .stroke(Stroke::new(1.0, dim(DROP, 0.6)))
                        .corner_radius(8.0)
                        .inner_margin(Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(err).color(DROP));
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui.small_button("Kapat").clicked() {
                                        self.error = None;
                                    }
                                });
                            });
                        });
                    ui.add_space(8.0);
                }
                if let Some(msg) = self.notice.clone() {
                    Frame::new()
                        .fill(dim(ACCENT, 0.12))
                        .stroke(Stroke::new(1.0, dim(ACCENT, 0.5)))
                        .corner_radius(8.0)
                        .inner_margin(Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(msg).color(TEXT));
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui.small_button("Kapat").clicked() {
                                        self.notice = None;
                                    }
                                });
                            });
                        });
                    ui.add_space(8.0);
                }
                if self.cur_src().map(|s| s.status != SrcStatus::Ready).unwrap_or(false) {
                    self.source_state(ui);
                } else if self.analysis.is_none() {
                    self.empty_state(ui);
                } else {
                    self.summary_row(ui);
                    ui.add_space(6.0);
                    let a = self.analysis.clone().unwrap();
                    let pick = self.manual_dlg.as_ref().map(|d| (d.a, d.b));
                    match timeline::timeline(ui, &a, &self.events, self.selected, 104.0, pick) {
                        Some(timeline::Click::Event(id)) => {
                            self.select(id);
                            self.scroll_to_selected = true;
                        }
                        Some(timeline::Click::Frame(f)) => {
                            if let Some(d) = &mut self.manual_dlg {
                                set_manual_a(d, f, a.frame_count);
                            }
                        }
                        Some(timeline::Click::DoubleFrame(f)) => self.open_manual(f),
                        None => {}
                    }
                    ui.add_space(8.0);
                    egui::Panel::left("events")
                        .resizable(true)
                        .default_size(430.0)
                        .size_range(340.0..=640.0)
                        .frame(Frame::new().inner_margin(Margin { left: 0, right: 12, top: 0, bottom: 0 }))
                        .show(ui, |ui| self.event_list(ui));
                    egui::CentralPanel::default()
                        .frame(Frame::new().inner_margin(Margin { left: 12, right: 0, top: 0, bottom: 0 }))
                        .show(ui, |ui| self.preview_panel(ui));
                }
            });

        self.manual_window(&ctx);
        self.export_done_window(&ctx);
        self.batch_window(&ctx);
        self.report_window(&ctx);
        self.settings_window(&ctx);
        let busy = self.analysis_job.is_some() || self.export_job.is_some();
        self.updater.window(&ctx, busy);

        // kuyruktaki önizleme (bir önceki bittiyse)
        if self.preview.pending.is_none() && self.preview.queued.is_some() {
            self.preview.queued = None;
            self.request_preview(&ctx);
        }
        if self.analysis_job.is_some() || self.export_job.is_some() || self.preview.pending.is_some() || !self.lossless_pending.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
        }
    }
}

// ------------------------------------------------------------- yardımcılar

/// Sonuç penceresinde kayıpsız / codec bilgisi
fn result_codec_lines(ui: &mut egui::Ui, res: &RenderResult) {
    if let Some(k) = &res.duration_note {
        ui.label(RichText::new(k).color(OK).size(12.5));
    }
    if let Some(l) = &res.lossless {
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
        ui.label(RichText::new(format!("Kayıpsız ({}): {}.", l.codec, parts.join(", "))).color(OK).size(12.5));
        let pct = if l.size_in > 0 { (l.size_out as f64 / l.size_in as f64 - 1.0) * 100.0 } else { 0.0 };
        ui.label(
            RichText::new(format!(
                "Çıktı kare kare doğrulandı. Boyut {:.1} MB → {:.1} MB ({pct:+.1}%).",
                l.size_in as f64 / 1e6,
                l.size_out as f64 / 1e6
            ))
            .color(TEXT_DIM)
            .size(12.0),
        );
    } else if let Some(c) = res.codec {
        ui.label(RichText::new(format!("Video {} ile yeniden kodlandı.", c.short())).color(TEXT_DIM).size(12.5));
    }
    if let Some(a) = &res.audio_sync {
        ui.label(RichText::new(report::audio_line(a)).color(TEXT_DIM).size(12.0));
    }
}

fn source_status(s: &Source, ana: Option<f32>, exp: Option<f32>) -> (String, Color32) {
    match s.status {
        SrcStatus::Waiting => ("Sırada".into(), Color32::from_rgb(0x4A, 0x52, 0x60)),
        SrcStatus::Analyzing => (format!("Analiz %{:.0}", ana.unwrap_or(0.0) * 100.0), ACCENT),
        SrcStatus::Failed if s.error.as_deref() == Some("Analiz iptal edildi") => ("İptal".into(), Color32::from_rgb(0x4A, 0x52, 0x60)),
        SrcStatus::Failed => ("Hata".into(), DROP),
        SrcStatus::Ready => match &s.export {
            ExportState::Queued(_) => ("Kuyrukta".into(), WARN),
            ExportState::Running => (format!("Kaydediliyor %{:.0}", exp.unwrap_or(0.0) * 100.0), ACCENT),
            ExportState::Done(_) if !s.changed_since_export => ("✔ Kaydedildi".into(), dim(OK, 0.85)),
            ExportState::Failed(_) => ("Kayıt hatası".into(), DROP),
            _ => {
                let n = s.events.iter().filter(|e| e.enabled).count();
                if n == 0 {
                    ("Sorun yok".into(), dim(OK, 0.85))
                } else {
                    (format!("{n} düzeltme"), Color32::from_rgb(0x3C, 0x48, 0x5C))
                }
            }
        },
    }
}

/// Kaynaklar şeridindeki kart; istenen işlemi döndürür
fn source_card(ui: &mut egui::Ui, s: &Source, is_cur: bool, ana: Option<f32>, exp: Option<f32>) -> Option<&'static str> {
    let thumb = vec2(128.0, 72.0);
    let size = vec2(thumb.x + 12.0, thumb.y + 31.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let p = ui.painter_at(rect.expand(2.0));
    let hovered = resp.hovered();
    p.rect_filled(rect, 8.0, if is_cur { CARD_HI } else if hovered { Color32::from_rgb(0x1F, 0x24, 0x2D) } else { CARD });
    p.rect_stroke(rect, 8.0, Stroke::new(if is_cur { 2.0 } else { 1.0 }, if is_cur { ACCENT } else { BORDER }), StrokeKind::Inside);
    let tr = Rect::from_min_size(rect.min + vec2(6.0, 6.0), thumb);
    p.rect_filled(tr, 5.0, Color32::from_rgb(8, 9, 12));
    match &s.thumb {
        Some(t) => {
            let ts = t.size_vec2();
            let aspect = ts.x / ts.y.max(1.0);
            let mut w = tr.width();
            let mut h = w / aspect;
            if h > tr.height() {
                h = tr.height();
                w = h * aspect;
            }
            p.image(t.id(), Rect::from_center_size(tr.center(), vec2(w, h)), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
        None => {
            for (dx, col) in [(-10.0, dim(DUP, 0.7)), (4.0, dim(SKIP, 0.7))] {
                let r = Rect::from_center_size(tr.center() + vec2(dx, 0.0), vec2(22.0, 16.0));
                p.rect_stroke(r, 3.0, Stroke::new(1.5, col), StrokeKind::Inside);
            }
        }
    }
    if !s.included {
        p.rect_filled(tr, 5.0, Color32::from_black_alpha(150));
    }
    let (txt, col) = source_status(s, ana, exp);
    badge(&p, tr.min + vec2(4.0, 4.0), &txt, col, false);
    if s.status == SrcStatus::Ready {
        let (m, mc) = if s.edited { ("ELLE", MANUAL) } else { ("OTO", Color32::from_rgb(0x8A, 0x94, 0xA6)) };
        badge(&p, pos2(tr.min.x + 4.0, tr.max.y - 19.0), m, mc, false);
    }
    // dışa aktarmaya dahil kutusu
    let cb = Rect::from_min_size(pos2(tr.max.x - 21.0, tr.min.y + 5.0), vec2(16.0, 16.0));
    p.rect_filled(cb, 3.0, if s.included { ACCENT } else { Color32::from_black_alpha(170) });
    p.rect_stroke(cb, 3.0, Stroke::new(1.0, Color32::from_white_alpha(170)), StrokeKind::Inside);
    if s.included {
        p.text(cb.center(), Align2::CENTER_CENTER, "✔", FontId::proportional(11.0), Color32::WHITE);
    }
    if let Some(f) = exp.or(ana) {
        let bar = Rect::from_min_size(pos2(tr.min.x, tr.max.y - 3.0), vec2(tr.width() * f.clamp(0.0, 1.0), 3.0));
        p.rect_filled(bar, 1.0, ACCENT);
    }
    let mut name = s.name();
    if name.chars().count() > 20 {
        name = name.chars().take(19).collect::<String>() + "…";
    }
    p.text(pos2(rect.min.x + 7.0, tr.max.y + 6.0), Align2::LEFT_TOP, name, FontId::proportional(11.5), if s.included { Color32::from_rgb(0xE6, 0xE9, 0xEF) } else { TEXT_FAINT });
    let mut act = None;
    if resp.clicked() {
        act = Some(match resp.interact_pointer_pos() {
            Some(pos) if cb.expand(4.0).contains(pos) => "toggle",
            _ => "open",
        });
    }
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let detail = match (&s.export, &s.error) {
        (ExportState::Done(r), _) => format!("Kaydedildi: {}", r.output.display()),
        (ExportState::Failed(e), _) => format!("Kayıt hatası: {e}"),
        (_, Some(e)) => e.clone(),
        _ => String::new(),
    };
    let tip = format!(
        "{}\n{}{}\nSağ tık: diğer işlemler",
        s.path.display(),
        if s.edited { "Elle düzenlendi — değişiklikleriniz korunur." } else { "Otomatik mod — seçili hassasiyetle bulunan tespitler uygulanır." },
        if detail.is_empty() { String::new() } else { format!("\n{detail}") }
    );
    let resp = resp.on_hover_text(tip);
    resp.context_menu(|ui| {
        if ui.button("İncele").clicked() {
            act = Some("open");
        }
        if s.status == SrcStatus::Ready && !s.exporting() && ui.button("Bu videoyu dışa aktar").clicked() {
            act = Some("export");
        }
        if s.exporting() && ui.button("Dışa aktarmayı iptal et").clicked() {
            act = Some("cancel");
        }
        if s.edited && ui.button("Otomatik moda döndür").on_hover_text("Elle yaptığınız değişiklikleri bırakır; tespitler seçili hassasiyetle yeniden hesaplanır.").clicked() {
            act = Some("auto");
        }
        if ui.button(if s.included { "Toplu dışa aktarmadan çıkar" } else { "Toplu dışa aktarmaya dahil et" }).clicked() {
            act = Some("toggle");
        }
        if matches!(s.export, ExportState::Done(_)) && ui.button(if cfg!(target_os = "macos") { "Kaydedilen dosyayı Finder'da göster" } else { "Kaydedilen dosyayı göster" }).clicked() {
            act = Some("reveal");
        }
        ui.separator();
        if ui.button("Kaynaklardan kaldır").clicked() {
            act = Some("remove");
        }
    });
    act
}

fn spans_overlap(x: (usize, usize), y: (usize, usize)) -> bool {
    x.0 < y.1 && y.0 < x.1
}

/// Elle ara kare penceresinde A'yı taşır; A–B uzaklığı mümkünse korunur
fn set_manual_a(d: &mut ManualDlg, a: usize, frame_count: usize) {
    let a = a.min(frame_count.saturating_sub(2));
    let gap = (d.b - d.a).clamp(1, MANUAL_MAX_GAP);
    d.a = a;
    d.b = (a + gap).min(frame_count - 1).max(a + 1);
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
}

fn fmt_fps(f: f64) -> String {
    if (f - f.round()).abs() < 0.01 {
        format!("{}", f.round() as i64)
    } else {
        format!("{f:.3}")
    }
}

fn fmt_dur(s: f64) -> String {
    let s = s.max(0.0);
    if s < 60.0 {
        format!("{:.1} sn", s)
    } else {
        format!("{}:{:02} dk", (s / 60.0) as u64, (s % 60.0) as u64)
    }
}

fn reveal(p: &Path) {
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg("-R").arg(p).spawn();
    }
    #[cfg(not(target_os = "macos"))]
    {
        if let Some(d) = p.parent() {
            let _ = std::process::Command::new("xdg-open").arg(d).spawn();
        }
    }
}

/// Uygulama ikonu (ilk çağrıda doku olarak yüklenir, `cache` içinde saklanır)
fn logo(ui: &mut egui::Ui, cache: &mut Option<egui::TextureHandle>) {
    if cache.is_none() {
        if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../../assets/icon_128.png")) {
            let img = egui::ColorImage::from_rgba_unmultiplied([icon.width as usize, icon.height as usize], &icon.rgba);
            *cache = Some(ui.ctx().load_texture("framefix-logo", img, egui::TextureOptions::LINEAR));
        }
    }
    let (r, _) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::hover());
    if let Some(t) = cache {
        ui.painter().image(t.id(), r, Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
    }
}

fn pill(ui: &mut egui::Ui, text: &str, col: Color32) {
    let galley = ui.painter().layout_no_wrap(text.to_string(), FontId::proportional(12.0), col);
    let size = galley.size() + vec2(14.0, 6.0);
    let (r, _) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(r, CornerRadius::same(10), dim(col, 0.16));
    ui.painter().rect_stroke(r, CornerRadius::same(10), Stroke::new(1.0, dim(col, 0.55)), StrokeKind::Inside);
    ui.painter().galley(r.min + vec2(7.0, 3.0), galley, col);
}

fn stat_chip(ui: &mut egui::Ui, n: usize, label: &str, col: Color32) {
    let c = if n == 0 { TEXT_FAINT } else { col };
    Frame::new()
        .fill(if n == 0 { CARD } else { dim(col, 0.12) })
        .stroke(Stroke::new(1.0, if n == 0 { BORDER } else { dim(col, 0.5) }))
        .corner_radius(8.0)
        .inner_margin(Margin::symmetric(12, 6))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(n.to_string()).size(18.0).strong().color(c));
                ui.label(RichText::new(label).color(if n == 0 { TEXT_FAINT } else { TEXT }));
            });
        });
}

fn confidence_badge(ui: &mut egui::Ui, c: f32) {
    let pct = (c * 100.0).round() as i32;
    let col = if c >= 0.75 {
        OK
    } else if c >= 0.5 {
        WARN
    } else {
        TEXT_FAINT
    };
    ui.label(RichText::new(format!("%{pct}")).color(col).size(12.5).strong())
        .on_hover_text("Tespit güveni. Düşük güvenli tespitler varsayılan olarak kapalı gelir.");
    let (r, _) = ui.allocate_exact_size(vec2(40.0, 5.0), Sense::hover());
    ui.painter().rect_filled(r, 2.0, BORDER);
    ui.painter().rect_filled(Rect::from_min_size(r.min, vec2(r.width() * c.clamp(0.0, 1.0), r.height())), 2.0, col);
}

fn segmented<T: PartialEq + Copy>(ui: &mut egui::Ui, v: &mut T, opts: &[(T, &str)]) {
    Frame::new().fill(CARD).corner_radius(7.0).inner_margin(Margin::same(2)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            for (val, label) in opts {
                let sel = *v == *val;
                let b = egui::Button::new(RichText::new(*label).color(if sel { Color32::WHITE } else { TEXT_DIM }))
                    .fill(if sel { dim(ACCENT, 0.85) } else { Color32::TRANSPARENT })
                    .corner_radius(5.0);
                if ui.add(b).clicked() {
                    *v = *val;
                }
            }
        });
    });
}

fn tag_color(t: Tag) -> Color32 {
    match t {
        Tag::Normal => BORDER,
        Tag::Problem => SKIP,
        Tag::Dropped => DROP,
        Tag::Replaced => SUB,
        Tag::Retimed => DUP,
        Tag::Interpolated => NEW,
        Tag::Selected => MANUAL,
    }
}

fn badge(painter: &egui::Painter, at: egui::Pos2, text: &str, col: Color32, anchor_right: bool) {
    let galley = painter.layout_no_wrap(text.to_string(), FontId::proportional(11.5), Color32::WHITE);
    let size = galley.size() + vec2(10.0, 4.0);
    let min = if anchor_right { at - vec2(size.x, 0.0) } else { at };
    let r = Rect::from_min_size(min, size);
    painter.rect_filled(r, 4.0, col);
    painter.galley(r.min + vec2(5.0, 2.0), galley, Color32::WHITE);
}

fn draw_frame(painter: &egui::Painter, area: Rect, f: &TexFrame, caption: &str) {
    let mut w = area.width();
    let mut h = w / f.aspect;
    if h > area.height() {
        h = area.height();
        w = h * f.aspect;
    }
    let r = Rect::from_center_size(area.center(), vec2(w, h));
    painter.image(f.tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    if f.tag != Tag::Normal {
        painter.rect_stroke(r, 2.0, Stroke::new(3.0, tag_color(f.tag)), StrokeKind::Inside);
    }
    // Durum rozeti üstte sağda; açıklama altta solda (sığmazsa kısaltılır)
    if let Some(b) = f.tag.badge() {
        badge(painter, pos2(r.right() - 8.0, r.top() + 8.0), b, tag_color(f.tag), true);
    }
    let bg = Color32::from_rgba_unmultiplied(0, 0, 0, 190);
    let full = format!("{caption} · {}", f.detail);
    let fits = |t: &str| painter.layout_no_wrap(t.to_string(), FontId::proportional(11.5), Color32::WHITE).size().x + 26.0 <= r.width();
    let text = if fits(&full) { full } else { format!("{caption} · {}", f.label) };
    badge(painter, pos2(r.left() + 8.0, r.bottom() - 26.0), &text, bg, false);
}

fn filmstrip(ui: &mut egui::Ui, id: &str, frames: &[TexFrame], current: Option<usize>, h: f32) -> Option<StripAct> {
    let mut clicked = None;
    egui::ScrollArea::horizontal().id_salt(id).auto_shrink([false, true]).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for (i, f) in frames.iter().enumerate() {
                let w = h * f.aspect;
                let (r, resp) = ui.allocate_exact_size(vec2(w, h + 18.0), Sense::click());
                let img = Rect::from_min_size(r.min, vec2(w, h));
                let p = ui.painter();
                p.image(f.tex.id(), img, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                if f.tag == Tag::Dropped {
                    p.rect_filled(img, 0.0, Color32::from_rgba_unmultiplied(0, 0, 0, 120));
                    p.line_segment([img.left_bottom(), img.right_top()], Stroke::new(2.0, DROP));
                }
                if f.tag != Tag::Normal {
                    p.rect_stroke(img, 2.0, Stroke::new(2.0, tag_color(f.tag)), StrokeKind::Inside);
                    if let Some(b) = f.tag.badge() {
                        badge(p, img.min + vec2(3.0, 3.0), b, tag_color(f.tag), false);
                    }
                }
                if current == Some(i) {
                    p.rect_stroke(img.expand(2.0), 3.0, Stroke::new(2.0, Color32::WHITE), StrokeKind::Outside);
                }
                p.text(
                    pos2(img.center().x, img.bottom() + 3.0),
                    Align2::CENTER_TOP,
                    &f.label,
                    FontId::proportional(11.5),
                    if f.tag == Tag::Normal { TEXT_DIM } else { tag_color(f.tag) },
                );
                if resp.clicked() {
                    clicked = Some(StripAct::Click(i));
                }
                if let Some(j) = f.src {
                    resp.context_menu(|ui| {
                        ui.label(RichText::new(format!("Kare {j}")).color(TEXT_DIM));
                        if ui.button("Elle ara kare: A karesi yap").clicked() {
                            clicked = Some(StripAct::PickA(j));
                            ui.close();
                        }
                        if ui.button("Elle ara kare: B karesi yap").clicked() {
                            clicked = Some(StripAct::PickB(j));
                            ui.close();
                        }
                    });
                }
                resp.on_hover_text(format!("{}{}", f.detail, if f.src.is_some() { " · sağ tık: elle ara kare" } else { "" }));
            }
        });
    });
    clicked
}
