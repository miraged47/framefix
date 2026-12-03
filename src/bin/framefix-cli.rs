//! FrameFix komut satırı aracı (toplu iş ve test için).

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use framefix::interp::{find_rife, Backend, Interpolator};
use framefix::render::{color_matrix, default_output_path, preview_event, render, RenderSettings};
use framefix::report::{self, timecode};
use framefix::video::source::read_window;
use framefix::video::Codec;
use framefix::{analyze, plan_with, Analysis, AnalysisConfig, FixAction, Plan, Progress, Sensitivity};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

#[derive(Parser)]
#[command(name = "framefix-cli", version, about = "AI videolarında çift kare / kare atlama düzeltici")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(clap::Args, Clone)]
struct AnalyzeOpts {
    /// Hassasiyet: low | normal | high
    #[arg(long, default_value = "normal")]
    sensitivity: String,
    /// Analiz çözünürlüğü (uzun kenar, piksel)
    #[arg(long, default_value_t = 384)]
    analysis_size: usize,
    /// Süre: keep = süreyi koru (kare sayısı, timecode ve ses kaynakla aynı; çift kare ile
    /// yakındaki atlama birbirini dengeler, dengelenemeyen hata kısa bir bölgeye yayılır) |
    /// free = kare at/ekle (süre değişebilir; ses --audio-asis verilmezse senkronlanır)
    #[arg(long, default_value = "keep")]
    duration: String,
}

impl AnalyzeOpts {
    fn keep_duration(&self) -> bool {
        !matches!(self.duration.to_ascii_lowercase().as_str(), "free" | "serbest" | "change")
    }
}

#[derive(Subcommand)]
enum Cmd {
    /// Şirket Google hesabıyla giriş yapar (tarayıcı açılır)
    Login,
    /// Oturumu kapatır
    Logout,
    /// Yeni sürüm var mı bakar; --install ile indirip kurar (macOS)
    Update {
        #[arg(long)]
        install: bool,
    },
    /// Videoyu analiz edip tespitleri listeler
    Analyze {
        input: PathBuf,
        #[command(flatten)]
        opts: AnalyzeOpts,
        /// Raporu JSON olarak yaz
        #[arg(long)]
        json: Option<PathBuf>,
        /// Kare çifti ölçümlerini CSV olarak yaz
        #[arg(long)]
        metrics: Option<PathBuf>,
    },
    /// Analiz + düzeltme + dışa aktarma
    Fix {
        input: PathBuf,
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// prores | prores422 | h264 | hevc
        #[arg(long, default_value = "prores")]
        codec: String,
        #[command(flatten)]
        opts: AnalyzeOpts,
        /// Devre dışı bırakılacak tespit numaraları (ör. 2,5)
        #[arg(long, value_delimiter = ',')]
        disable: Vec<usize>,
        /// Zorla etkinleştirilecek tespit numaraları
        #[arg(long, value_delimiter = ',')]
        enable: Vec<usize>,
        /// Eylem değiştir: ID=drop|insert|replace|smooth (ör. 3=smooth)
        #[arg(long)]
        action: Vec<String>,
        /// Ara kare yöntemi: builtin (akış + gömülü RIFE) | flow (yalnız akış) | rife (harici) | <rife-ncnn-vulkan yolu>
        #[arg(long, default_value = "builtin")]
        interp: String,
        /// Elle ara kare: A-B[:N] — A ile B karesi arasına N yeni kare üret (ör. 40-41 ya da 40-44:3).
        /// N verilmezse: ardışık karelerde hareketten önerilen sayı, değilse aradaki kare sayısı.
        #[arg(long, value_delimiter = ',')]
        manual: Vec<String>,
        /// Kayıttan sonra videonun yanına rapor yaz (<ad>.framefix.txt ve .json)
        #[arg(long)]
        report: bool,
        /// (eski seçenek; rapor artık varsayılan olarak yazılmaz)
        #[arg(long, hide = true)]
        no_report: bool,
        /// Kayıpsız: dokunulmayan kareleri kaynaktan bayt bayt kopyala, yalnızca değişen
        /// bölümleri kaynakla aynı codec ile yeniden kodla (MP4/MOV; H.264, HEVC, ProRes).
        /// Desteklenmeyen dosyalarda --codec ile yeniden kodlanır.
        #[arg(long)]
        lossless: bool,
        /// Sesi olduğu gibi bırak (varsayılan: kare atılan/eklenen noktalarda ses de
        /// pitch'i korunarak kısaltılıp uzatılır, dudak senkronu bozulmaz)
        #[arg(long)]
        audio_asis: bool,
    },
    /// Bir tespitin önce/sonra karelerini PNG olarak yazar
    Preview {
        input: PathBuf,
        #[arg(long)]
        event: usize,
        #[arg(long)]
        out: PathBuf,
        #[command(flatten)]
        opts: AnalyzeOpts,
    },
    /// Çıktı planını JSON olarak yazar: her çıktı karesinin kaynak konumu (geliştirme)
    #[command(hide = true)]
    PlanJson {
        input: PathBuf,
        #[command(flatten)]
        opts: AnalyzeOpts,
    },
    /// Kayıpsız mod planını ve kaynak resim bilgisini yazar (geliştirme)
    #[command(hide = true)]
    LlDebug {
        input: PathBuf,
        #[command(flatten)]
        opts: AnalyzeOpts,
    },
    /// Akış alanını ham dosyaya yazar (geliştirme): w,h (u32) + u[] + v[] (f32)
    #[command(hide = true)]
    DumpFlow {
        input: PathBuf,
        a: usize,
        b: usize,
        out: PathBuf,
        #[arg(long, default_value_t = 1280)]
        dim: usize,
        /// Analiz parametreleriyle
        #[arg(long)]
        analysis: bool,
    },
    /// Gerçek videoda ara kare testi (geliştirme): kareleri çıkarıp yeniden üretir
    #[command(hide = true)]
    BenchReal {
        input: PathBuf,
        /// A→B arası içerik adımı (2 = bir eksik kare)
        #[arg(long, default_value_t = 2)]
        gap: usize,
        #[arg(long, default_value_t = 4)]
        every: usize,
        #[arg(long)]
        save: Option<PathBuf>,
        #[arg(long, default_value_t = 6)]
        worst: usize,
        #[arg(long)]
        max_frames: Option<usize>,
        /// Yalnızca bu A karelerini test et (ör. 37,52)
        #[arg(long, value_delimiter = ',')]
        only: Vec<usize>,
    },
    /// Ara kare kalitesi ölçümü (geliştirme): her vaka "a,b,t,gerçek.png"
    #[command(hide = true)]
    BenchInterp {
        input: PathBuf,
        cases: Vec<String>,
        #[arg(long)]
        save: Option<PathBuf>,
    },
    /// RIFE ağını iki PNG üzerinde çalıştırır (geliştirme): birleşik görüntü + akış dökümü
    #[command(hide = true)]
    RifeTest {
        a: PathBuf,
        b: PathBuf,
        out: PathBuf,
        #[arg(long)]
        dump: Option<PathBuf>,
        #[arg(long, default_value_t = 0.5)]
        t: f32,
    },
    /// Video bilgisini JSON olarak yazar (geliştirme)
    #[command(hide = true)]
    ProbeInfo { input: PathBuf },
    /// Atlamalı okuma doğruluk testi (geliştirme)
    #[command(hide = true)]
    CheckSeek { input: PathBuf },
    /// Belirli kareleri PNG olarak yazar (hata ayıklama)
    Frames {
        input: PathBuf,
        #[arg(long)]
        start: usize,
        #[arg(long, default_value_t = 1)]
        count: usize,
        #[arg(long)]
        out: PathBuf,
    },
}

fn run_analysis(input: &PathBuf, o: &AnalyzeOpts, quiet: bool) -> Result<Analysis> {
    let sens = Sensitivity::from_name(&o.sensitivity).context("geçersiz hassasiyet")?;
    let cfg = AnalysisConfig { max_dim: o.analysis_size, sensitivity: sens };
    let cancel = AtomicBool::new(false);
    let cb = |f: f32, msg: &str| {
        if !quiet {
            eprint!("\r[{:>3}%] {:<48}", (f * 100.0) as i32, msg);
            let _ = std::io::stderr().flush();
        }
    };
    let a = analyze(input, &cfg, &Progress { cb: &cb, cancel: &cancel })?;
    if !quiet {
        eprintln!();
    }
    Ok(a)
}

fn plan_of(a: &Analysis, opts: &AnalyzeOpts) -> Plan {
    plan_with(a, &a.events, opts.keep_duration())
}

fn print_events(a: &Analysis, plan: &Plan) {
    let fps = a.info.fps();
    println!(
        "{}: {}x{} {:.3} fps, {} kare — analiz {:.1} sn",
        a.info.file_name(),
        a.info.width,
        a.info.height,
        fps,
        a.frame_count,
        a.elapsed_sec
    );
    println!("{}", report::summary_line(&a.events));
    for e in &a.events {
        println!(
            "#{:<3} {:<14} kare {:>5} {} güven %{:>3} oran {:.2} {}",
            e.id,
            e.kind.label(),
            report::frame_num_text(e),
            timecode(e.frame, fps),
            (e.confidence * 100.0) as i32,
            e.ratio.max(0.0),
            if e.enabled { "" } else { "[kapalı]" }
        );
        println!("      {}", report::describe_detection(e));
        println!("      → {}", report::describe_fix(e, Some(plan)));
    }
    println!(
        "Çıktı: {} kare (net {:+}), {} ara kare{}",
        plan.output_count(),
        plan.net_change(),
        plan.interp_count(),
        if plan.keep_duration && plan.duration_kept() { " — süre korunuyor" } else { "" }
    );
}

fn backend_from(s: &str) -> Result<Backend> {
    Ok(match s {
        "builtin" | "yerlesik" | "hybrid" | "hibrit" => Backend::BuiltIn,
        "flow" | "akis" => Backend::FlowOnly,
        "rife" => find_rife().context("rife-ncnn-vulkan bulunamadı")?,
        path => {
            let exe = PathBuf::from(path);
            if !exe.is_file() {
                bail!("Bulunamadı: {path}");
            }
            Backend::Rife { model: framefix::interp::rife_model_dir(&exe), exe }
        }
    })
}

fn update_cmd(install: bool) -> Result<()> {
    use framefix::update;
    if !update::enabled() {
        println!("Bu derlemede güncelleme kapalı.");
        return Ok(());
    }
    let Some(info) = update::check().map_err(|e| anyhow::anyhow!("{e}"))? else {
        println!("FrameFix güncel (sürüm {}).", update::current_version());
        return Ok(());
    };
    println!("Yeni sürüm: {} (şu an {}) · {} · {:.1} MB", info.version, update::current_version(), info.zip_name, info.size as f64 / 1_048_576.0);
    if !info.notes.is_empty() {
        println!("\n{}\n", info.notes);
    }
    if !install {
        println!("Kurmak için: framefix-cli update --install");
        return Ok(());
    }
    let done = std::sync::atomic::AtomicU64::new(0);
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let zip = update::download(&info, &done, &cancel)?;
    println!("İndirildi ve doğrulandı: {}", zip.display());
    let bundle = update::install(&zip, &info.version)?;
    println!("Kuruldu: {}", bundle.display());
    Ok(())
}

/// Şirket hesabıyla giriş denetimi (uygulamadaki girişle aynı oturum kullanılır)
fn require_login() -> Result<()> {
    match framefix::auth::check() {
        framefix::auth::Status::Disabled => Ok(()),
        framefix::auth::Status::Ok { session, offline_days } => {
            if let Some(d) = offline_days {
                eprintln!("Not: çevrimdışı, oturum {d} gündür doğrulanamadı ({})", session.email);
            }
            Ok(())
        }
        framefix::auth::Status::NeedLogin(msg) => {
            if let Some(m) = msg {
                eprintln!("{m}");
            }
            anyhow::bail!(
                "Giriş gerekli: FrameFix uygulamasını açıp şirket hesabınızla giriş yapın ya da `framefix-cli login` çalıştırın."
            )
        }
    }
}

fn open_browser(url: &str) -> Result<()> {
    eprintln!("Tarayıcıda Google girişi açılıyor. Açılmazsa bu adresi tarayıcıya yapıştırın:\n{url}\n");
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("/usr/bin/open").arg(url).status();
    #[cfg(not(target_os = "macos"))]
    let _ = std::process::Command::new("xdg-open").arg(url).stderr(std::process::Stdio::null()).status();
    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match &cli.cmd {
        Cmd::Login => {
            if framefix::auth::config().is_none() {
                println!("Bu derlemede giriş kapalı.");
                return Ok(());
            }
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let s = framefix::auth::login(&open_browser, &cancel)?;
            println!("Giriş yapıldı: {}", s.email);
            return Ok(());
        }
        Cmd::Logout => {
            framefix::auth::logout();
            println!("Oturum kapatıldı.");
            return Ok(());
        }
        Cmd::Update { install } => return update_cmd(*install),
        _ => require_login()?,
    }
    match cli.cmd {
        Cmd::Login | Cmd::Logout | Cmd::Update { .. } => {}
        Cmd::Analyze { input, opts, json, metrics } => {
            let a = run_analysis(&input, &opts, false)?;
            let plan = plan_of(&a, &opts);
            print_events(&a, &plan);
            if let Some(j) = json {
                std::fs::write(&j, report::json_report(&a, &plan, None, &[], None, None))?;
            }
            if let Some(m) = metrics {
                let mut s = String::from("pair,ratio,ref_mag,fit,mad,mad_ratio,residual,stability,cut,valid\n");
                for (i, p) in a.metrics.iter().enumerate() {
                    s += &format!(
                        "{i},{:.4},{:.4},{:.4},{:.3},{:.4},{:.3},{:.4},{},{}\n",
                        p.ratio, p.ref_mag, p.fit, p.mad, p.mad_ratio, p.residual, p.stability, p.cut as u8, p.valid as u8
                    );
                }
                std::fs::write(&m, s)?;
            }
        }
        Cmd::Fix { input, output, codec, opts, disable, enable, action, interp, manual, report: want_report, no_report, lossless, audio_asis } => {
            let codec = Codec::from_name(&codec).context("geçersiz kodek")?;
            let mut a = run_analysis(&input, &opts, false)?;
            // numaralar (--disable/--action) otomatik tespitlere göredir; elle eklenenler sonra birleşir
            let mut manual_events = Vec::new();
            for spec in &manual {
                let (range, n) = match spec.split_once(':') {
                    Some((r, n)) => (r, Some(n.trim().parse::<u32>().context("N sayı olmalı")?)),
                    None => (spec.as_str(), None),
                };
                let (fa, fb) = range.split_once('-').context("biçim: A-B[:N]")?;
                let (fa, fb): (usize, usize) = (fa.trim().parse()?, fb.trim().parse()?);
                let n = n.unwrap_or_else(|| framefix::analyze::suggest_manual_count(&a.metrics, fa, fb));
                framefix::analyze::validate_manual(a.frame_count, &a.cut_pairs(), fa, fb, n).map_err(|e| anyhow::anyhow!("--manual {spec}: {e}"))?;
                manual_events.push(framefix::Event::manual(0, fa, fb, n, framefix::analyze::manual_ratio(&a.metrics, fa, fb)));
            }
            for e in a.events.iter_mut() {
                if disable.contains(&e.id) {
                    e.enabled = false;
                }
                if enable.contains(&e.id) {
                    e.enabled = true;
                }
            }
            for spec in &action {
                let (id, act) = spec.split_once('=').context("eylem biçimi: ID=eylem")?;
                let id: usize = id.trim().parse()?;
                let act = FixAction::from_name(act.trim()).context("geçersiz eylem")?;
                if let Some(e) = a.events.iter_mut().find(|e| e.id == id) {
                    if !e.allowed_actions().contains(&act) {
                        bail!("#{id} için '{}' uygun değil", act.label());
                    }
                    e.action = act;
                }
            }
            if !manual_events.is_empty() {
                let (all, off) = framefix::analyze::merge_events(std::mem::take(&mut a.events), &manual_events);
                a.events = all;
                for id in off {
                    eprintln!("Not: #{id} elle eklenen aralıkla çakıştığı için kapatıldı.");
                }
            }
            let plan = plan_of(&a, &opts);
            print_events(&a, &plan);
            let out = output.unwrap_or_else(|| {
                default_output_path(&input, codec).with_extension(framefix::render::output_extension(&input, codec, lossless))
            });
            if lossless {
                match framefix::lossless::inspect(&a.info, a.frame_count) {
                    Ok(l) => {
                        let (c, i, e) = framefix::lossless::estimate(&l, &plan);
                        eprintln!(
                            "Kayıpsız ({}, {} anahtar kare): {c} kare kaynaktan aynen, {i} ara kare akışa eklenecek, {e} kare yeniden kodlanacak",
                            l.kind.label(),
                            l.keyframes()
                        );
                        if let Some(why) = l.frame_level_issue() {
                            eprintln!("  (kare düzeyinde ekleme kullanılamıyor: {why})");
                        }
                    }
                    Err(e) => eprintln!("Kayıpsız mod kullanılamayacak: {e:#}"),
                }
            }
            let settings = RenderSettings { output: out.clone(), codec, backend: backend_from(&interp)?, write_report: want_report && !no_report, lossless, audio_sync: !audio_asis };
            let cancel = AtomicBool::new(false);
            let cb = |f: f32, msg: &str| {
                eprint!("\r[{:>3}%] {:<48}", (f * 100.0) as i32, msg);
                let _ = std::io::stderr().flush();
            };
            let r = render(&a, &plan, &settings, &Progress { cb: &cb, cancel: &cancel })?;
            eprintln!();
            println!(
                "Yazıldı: {} ({} kare, {} ara kare, {:.1} sn)",
                r.output.display(),
                r.frames_out,
                r.interpolated,
                r.elapsed_sec
            );
            if let Some(l) = &r.lossless {
                println!(
                    "Kayıpsız ({}): {} kare kaynakla birebir aynı, {} ara kare eklendi, {} fazla kare çıkarıldı, \
                     {} kare {} bölümde yeniden kodlandı; kare kare doğrulandı. Boyut {:.2} MB → {:.2} MB",
                    l.codec,
                    l.copied,
                    l.inserted,
                    l.dropped,
                    l.reencoded,
                    l.segments,
                    l.size_in as f64 / 1e6,
                    l.size_out as f64 / 1e6
                );
            }
            if let Some(k) = report::keep_line(&plan) {
                println!("{k}");
            }
            if let Some(au) = &r.audio_sync {
                println!("{}", report::audio_line(au));
            }
            for w in &r.warnings {
                println!("Uyarı: {w}");
            }
            if let Some((t, j)) = &r.report_paths {
                println!("Rapor: {} , {}", t.display(), j.display());
            }
        }
        Cmd::Preview { input, event, out, opts } => {
            let a = run_analysis(&input, &opts, true)?;
            let plan = plan_of(&a, &opts);
            let e = a.events.iter().find(|e| e.id == event).context("tespit bulunamadı")?;
            let interp = Interpolator::new(Backend::BuiltIn, color_matrix(&a.info));
            let p = preview_event(&a, &plan, e, 4, &interp)?;
            std::fs::create_dir_all(&out)?;
            let m = color_matrix(&a.info);
            for (j, f) in &p.before {
                let (w, h, rgba) = f.to_rgba_preview(4096, 4096, &m);
                framefix::interp::write_png_rgba(&out.join(format!("before_{j:05}.png")), w, h, &rgba)?;
            }
            for (i, (of, f, _)) in p.after.iter().enumerate() {
                let tag = match of {
                    framefix::OutFrame::Src(j) => format!("src{j:05}"),
                    framefix::OutFrame::Interp { a, b, t } => format!("int{a:05}_{b:05}_{:.2}", t),
                };
                let (w, h, rgba) = f.to_rgba_preview(4096, 4096, &m);
                framefix::interp::write_png_rgba(&out.join(format!("after_{i:03}_{tag}.png")), w, h, &rgba)?;
            }
            println!("{} önce, {} sonra karesi yazıldı: {}", p.before.len(), p.after.len(), out.display());
        }
        Cmd::PlanJson { input, opts } => {
            let a = run_analysis(&input, &opts, true)?;
            let plan = plan_of(&a, &opts);
            let pos: Vec<f64> = plan
                .frames
                .iter()
                .map(|f| match *f {
                    framefix::OutFrame::Src(j) => j as f64,
                    framefix::OutFrame::Interp { a, b, t } => a as f64 + t as f64 * (b as f64 - a as f64),
                })
                .collect();
            println!("{}", serde_json::json!({ "fps": a.info.fps(), "source_frames": a.frame_count, "pos": pos }));
        }
        Cmd::LlDebug { input, opts } => {
            let a = run_analysis(&input, &opts, true)?;
            let plan = plan_of(&a, &opts);
            let l = framefix::lossless::inspect(&a.info, a.frame_count)?;
            framefix::lossless::debug_dump(&l, &plan);
        }
        Cmd::DumpFlow { input, a, b, out, dim, analysis } => {
            let info = framefix::video::probe(&input)?;
            let mut rd = framefix::video::decode::FrameReader::open(&info, None, Some(a.max(b) + 1))?;
            let mut frames = Vec::new();
            while let Some(f) = rd.next_frame()? {
                frames.push(f);
            }
            let la = frames[a].luma_image(dim);
            let lb = frames[b].luma_image(dim);
            let t0 = std::time::Instant::now();
            let prm = if analysis { framefix::analyze::analysis_dis_params() } else { framefix::interp::interp_dis_params() };
            let f = framefix::flow::compute_flow(&la, &lb, &prm, None);
            eprintln!("akış {:.2} sn", t0.elapsed().as_secs_f64());
            let mut buf = Vec::new();
            buf.extend((f.w as u32).to_le_bytes());
            buf.extend((f.h as u32).to_le_bytes());
            for v in f.u.iter().chain(f.v.iter()) {
                buf.extend(v.to_le_bytes());
            }
            std::fs::write(out, buf)?;
        }
        Cmd::RifeTest { a, b, out, dump, t } => {
            let model = framefix::rife::find_model().ok_or_else(|| anyhow::anyhow!("model bulunamadı"))?;
            eprintln!("model: {}", model.display());
            let t0 = std::time::Instant::now();
            let net = framefix::rife::Rife::load(&model)?;
            eprintln!("model yüklendi {:.2} sn", t0.elapsed().as_secs_f64());
            let load = |p: &PathBuf| -> Result<framefix::rife::Tensor> {
                let (w, h, rgb) = framefix::interp::read_png_rgb(p)?;
                let (pw, ph) = ((w + 127) / 128 * 128, (h + 127) / 128 * 128);
                let mut t = framefix::rife::Tensor::zeros(3, ph, pw);
                for y in 0..h {
                    for x in 0..w {
                        for c in 0..3 {
                            t.d[c * ph * pw + y * pw + x] = rgb[(y * w + x) * 3 + c] as f32 / 255.0;
                        }
                    }
                }
                Ok(t)
            };
            let (w, h, _) = framefix::interp::read_png_rgb(&a)?;
            let (ta, tb) = (load(&a)?, load(&b)?);
            let t1 = std::time::Instant::now();
            let o = net.infer(&ta, &tb, t)?;
            eprintln!("çıkarım {:.2} sn", t1.elapsed().as_secs_f64());
            let m = framefix::rife::Rife::merge_rgb(&ta, &tb, &o);
            let mut rgb = vec![0u8; w * h * 3];
            for y in 0..h {
                for x in 0..w {
                    for c in 0..3 {
                        rgb[(y * w + x) * 3 + c] = (m.d[c * m.h * m.w + y * m.w + x].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                    }
                }
            }
            framefix::interp::write_png(&out, w, h, &rgb)?;
            if let Some(d) = dump {
                std::fs::create_dir_all(&d)?;
                let mut buf = Vec::new();
                for v in o.flow.d.iter().chain(o.mask.d.iter()) {
                    buf.extend(v.to_le_bytes());
                }
                std::fs::write(d.join(format!("flowmask_{}x{}.f32", o.flow.w, o.flow.h)), buf)?;
            }
        }
        Cmd::BenchReal { input, gap, every, save, worst, max_frames, only } => bench_real(&input, gap, every, save, worst, max_frames, &only)?,
        Cmd::BenchInterp { input, cases, save } => {
            let info = framefix::video::probe(&input)?;
            let mut parsed = Vec::new();
            let mut maxi = 0;
            for c in &cases {
                let v: Vec<&str> = c.split(',').collect();
                let (a, b, t): (usize, usize, f32) = (v[0].parse()?, v[1].parse()?, v[2].parse()?);
                maxi = maxi.max(b + 1);
                let step: f32 = v.get(4).and_then(|x| x.parse().ok()).unwrap_or(2.0);
                parsed.push((a, b, t, PathBuf::from(v[3]), step));
            }
            let mut rd = framefix::video::decode::FrameReader::open(&info, None, Some(maxi + 1))?;
            let mut frames = Vec::new();
            while let Some(f) = rd.next_frame()? {
                frames.push(f);
            }
            let m = color_matrix(&info);
            let interp = Interpolator::new(Backend::BuiltIn, m);
            let mut tot = 0.0;
            for (i, (a, b, t, truth, step)) in parsed.iter().enumerate() {
                let t0 = std::time::Instant::now();
                // test videolarında komşu çiftler normal adımlı kabul edilir
                let step = *step;
                let nb = framefix::interp::Neighbors {
                    prev: if *a > 0 { Some((&frames[*a - 1], *a - 1, step)) } else { None },
                    next: frames.get(*b + 1).map(|f| (f, *b + 1, step)),
                };
                let f = interp.interpolate(&frames[*a], &frames[*b], (*a, *b), *t, &nb)?;
                let el = t0.elapsed().as_secs_f64();
                let (tw, th, rgb) = framefix::interp::read_png_rgb(truth)?;
                assert_eq!((tw, th), (info.width, info.height));
                let tf = framefix::video::Frame::from_rgb8(f.fmt, &rgb, &m);
                let p = f.psnr_luma(&tf);
                tot += p;
                println!("{a}->{b} t={t:.2}: {p:.2} dB ({el:.2} sn)");
                if let Some(dir) = &save {
                    std::fs::create_dir_all(dir)?;
                    let (w, h, rgba) = f.to_rgba_preview(4096, 4096, &m);
                    framefix::interp::write_png_rgba(&dir.join(format!("case{i}.png")), w, h, &rgba)?;
                }
            }
            println!("ortalama: {:.2} dB", tot / parsed.len() as f64);
        }
        Cmd::ProbeInfo { input } => {
            let info = framefix::video::probe(&input)?;
            println!("{}", serde_json::to_string(&info)?);
        }
        Cmd::CheckSeek { input } => {
            let opts = AnalyzeOpts { sensitivity: "normal".into(), analysis_size: 384, duration: "keep".into() };
            let a = run_analysis(&input, &opts, true)?;
            let mut rd = framefix::video::decode::FrameReader::open(&a.info, None, None)?;
            let mut all = Vec::new();
            while let Some(f) = rd.next_frame()? {
                all.push(f);
            }
            println!("sıralı okuma: {} kare, analiz: {} kare, pts: {}", all.len(), a.frame_count, a.pts.len());
            let n = all.len();
            let mut bad = 0;
            for &start in &[0usize, 1, 5, n / 3, n / 2, n - 8, n - 3] {
                let w = read_window(&a.info, &a.pts, &a.thumbs, start, 5)?;
                for (i, f) in w.iter().enumerate() {
                    let p = f.psnr_luma(&all[start + i]);
                    if p < 90.0 {
                        bad += 1;
                        println!("  HATA start={start} i={i} psnr={p:.1}");
                    }
                }
            }
            println!("atlamalı okuma: {}", if bad == 0 { "TAMAM" } else { "HATALI" });
        }
        Cmd::Frames { input, start, count, out } => {
            let opts = AnalyzeOpts { sensitivity: "normal".into(), analysis_size: 384, duration: "keep".into() };
            let a = run_analysis(&input, &opts, true)?;
            let frames = read_window(&a.info, &a.pts, &a.thumbs, start, count)?;
            std::fs::create_dir_all(&out)?;
            let m = color_matrix(&a.info);
            for (i, f) in frames.iter().enumerate() {
                let (w, h, rgba) = f.to_rgba_preview(4096, 4096, &m);
                framefix::interp::write_png_rgba(&out.join(format!("frame_{:05}.png", start + i)), w, h, &rgba)?;
            }
        }
    }
    Ok(())
}

struct Score {
    a: usize,
    k: usize,
    psnr: f64,
    gross: f64,
    block99: f64,
    block_max: f64,
}

/// Parlaklık hatası ölçüleri: PSNR, büyük hata oranı (>30/255), 16x16 blok MAE'nin %99'u ve en kötüsü
fn luma_scores(out: &framefix::video::Frame, truth: &framefix::video::Frame) -> (f64, f64, f64, f64) {
    let (w, h) = (out.fmt.width, out.fmt.height);
    let sc = 255.0 / out.fmt.max_value() as f64;
    let mut se = 0f64;
    let mut gross = 0usize;
    let bs = 16;
    let (bw, bh) = (w.div_ceil(bs), h.div_ceil(bs));
    let mut blocks = vec![(0f64, 0usize); bw * bh];
    for y in 0..h {
        for x in 0..w {
            let d = (out.planes[0][y * w + x] as f64 - truth.planes[0][y * w + x] as f64).abs() * sc;
            se += d * d;
            if d > 30.0 {
                gross += 1;
            }
            let b = &mut blocks[(y / bs) * bw + x / bs];
            b.0 += d;
            b.1 += 1;
        }
    }
    let mse = se / (w * h) as f64;
    let psnr = if mse < 1e-9 { 99.0 } else { 10.0 * (255.0f64 * 255.0 / mse).log10() };
    let mut bm: Vec<f64> = blocks.iter().map(|b| b.0 / b.1.max(1) as f64).collect();
    bm.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let p99 = bm[((bm.len() as f64 * 0.99) as usize).min(bm.len() - 1)];
    (psnr, gross as f64 / (w * h) as f64 * 100.0, p99, *bm.last().unwrap())
}

fn bench_real(input: &PathBuf, gap: usize, every: usize, save: Option<PathBuf>, worst: usize, max_frames: Option<usize>, only: &[usize]) -> Result<()> {
    use framefix::interp::Neighbors;
    let info = framefix::video::probe(input)?;
    let mut rd = framefix::video::decode::FrameReader::open(&info, None, max_frames)?;
    let mut frames = Vec::new();
    while let Some(f) = rd.next_frame()? {
        frames.push(f);
    }
    let n = frames.len();
    // sahne kesmesi: küçük önizlemeler arası ortalama fark
    let th: Vec<framefix::flow::ImageF> = frames.iter().map(|f| f.luma_image(64)).collect();
    let diff = |i: usize| -> f32 {
        th[i].data.iter().zip(&th[i + 1].data).map(|(a, b)| (a - b).abs()).sum::<f32>() / th[i].data.len() as f32 * 255.0
    };
    let m = color_matrix(&info);
    let variant = "ara kare";
    let mut scores: Vec<Score> = Vec::new();
    let mut a = 1;
    let t0 = std::time::Instant::now();
    while a + gap + 1 < n {
        let test = if only.is_empty() { true } else { only.contains(&a) };
        let cut = (a - 1..a + gap + 1).any(|i| diff(i) > 22.0);
        if test && !cut {
            let interp = Interpolator::new(Backend::BuiltIn, m);
            let b = a + gap;
            let nb = Neighbors {
                prev: Some((&frames[a - 1], a - 1, gap as f32)),
                next: Some((&frames[b + 1], b + 1, gap as f32)),
            };
            for k in 1..gap {
                let t = k as f32 / gap as f32;
                let out = interp.interpolate(&frames[a], &frames[b], (a, b), t, &nb)?;
                let (psnr, gross, block99, block_max) = luma_scores(&out, &frames[a + k]);
                scores.push(Score { a, k, psnr, gross, block99, block_max });
                if let Some(dir) = &save {
                    std::fs::create_dir_all(dir)?;
                    let (w, h, o) = out.to_rgba_preview(4096, 4096, &m);
                    let (_, _, tr) = frames[a + k].to_rgba_preview(4096, 4096, &m);
                    framefix::interp::write_png_rgba(&dir.join(format!("a{a:04}_k{k}_out.png")), w, h, &o)?;
                    framefix::interp::write_png_rgba(&dir.join(format!("a{a:04}_k{k}_truth.png")), w, h, &tr)?;
                }
            }
        }
        a += if only.is_empty() { every } else { 1 };
    }
    let el = t0.elapsed().as_secs_f64();
    let cnt = scores.len().max(1) as f64;
    let mean = |f: &dyn Fn(&Score) -> f64| scores.iter().map(f).sum::<f64>() / cnt;
    println!(
        "[{variant}] {} vaka, {:.2} sn/kare | PSNR ort {:.2} dB | büyük hata %{:.3} | blok99 {:.2} | en kötü blok ort {:.1}",
        scores.len(),
        el / cnt,
        mean(&|s| s.psnr),
        mean(&|s| s.gross),
        mean(&|s| s.block99),
        mean(&|s| s.block_max)
    );
    let mut sorted: Vec<&Score> = scores.iter().collect();
    sorted.sort_by(|x, y| y.block99.partial_cmp(&x.block99).unwrap());
    for s in sorted.iter().take(worst) {
        println!("   en kötü: A={} k={} PSNR {:.2} büyük %{:.2} blok99 {:.1} maks {:.1}", s.a, s.k, s.psnr, s.gross, s.block99, s.block_max);
    }
    Ok(())
}
