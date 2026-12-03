//! Uygulama içi güncelleme: yeni sürüm bildirimi, güncelleme penceresi, indirme ilerlemesi.

use super::theme::*;
use eframe::egui::{self, vec2, Color32, Frame, Margin, RichText, Stroke};
use framefix::update::{self, CheckError, UpdateInfo};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

/// Açıkken kaç saatte bir yeni sürüme bakılır
const CHECK_EVERY: Duration = Duration::from_secs(6 * 3600);

enum State {
    Idle,
    Checking { rx: mpsc::Receiver<Result<Option<UpdateInfo>, CheckError>>, manual: bool },
    Available(UpdateInfo),
    Downloading { info: UpdateInfo, done: Arc<AtomicU64>, cancel: Arc<AtomicBool>, rx: mpsc::Receiver<anyhow::Result<PathBuf>> },
    Failed { info: UpdateInfo, msg: String },
    /// Kuruldu; uygulama yeniden açılacak
    Installed(PathBuf),
}

pub struct Updater {
    state: State,
    last_check: Option<Instant>,
    /// Güncelleme penceresi açık mı
    open: bool,
    /// Elle denetimin sonucu ("güncelsiniz" ya da hata), pencerede gösterilir
    info_msg: Option<(String, bool)>,
}

impl Updater {
    pub fn new() -> Self {
        Updater { state: State::Idle, last_check: None, open: false, info_msg: None }
    }

    pub fn enabled(&self) -> bool {
        update::enabled()
    }

    fn start_check(&mut self, manual: bool) {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(update::check());
        });
        self.last_check = Some(Instant::now());
        self.state = State::Checking { rx, manual };
    }

    /// Elle denetim (hesap menüsünden)
    pub fn check_now(&mut self) {
        if !self.enabled() {
            return;
        }
        match self.state {
            State::Idle | State::Failed { .. } | State::Available(_) => {
                self.info_msg = None;
                self.open = true;
                self.start_check(true);
            }
            _ => self.open = true,
        }
    }

    /// Her karede çağrılır: zamanı gelince denetler, arka plandaki işlerin sonucunu alır
    pub fn tick(&mut self, ctx: &egui::Context) {
        if !self.enabled() {
            return;
        }
        if matches!(self.state, State::Idle) && self.last_check.map(|t| t.elapsed() >= CHECK_EVERY).unwrap_or(true) {
            self.start_check(false);
        }
        let next = match &mut self.state {
            State::Checking { rx, manual } => match rx.try_recv() {
                Ok(Ok(Some(info))) => Some(State::Available(info)),
                Ok(Ok(None)) => {
                    if *manual {
                        self.info_msg = Some((format!("FrameFix güncel (sürüm {}).", update::current_version()), false));
                    }
                    Some(State::Idle)
                }
                Ok(Err(e)) => {
                    // otomatik denetimin hatası sessizce geçilir (ör. internet yok)
                    if *manual {
                        self.info_msg = Some((e.to_string(), true));
                    }
                    Some(State::Idle)
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(300));
                    None
                }
                Err(_) => Some(State::Idle),
            },
            State::Downloading { info, rx, .. } => match rx.try_recv() {
                Ok(Ok(bundle)) => Some(State::Installed(bundle)),
                Ok(Err(e)) => Some(State::Failed { info: info.clone(), msg: e.to_string() }),
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(150));
                    None
                }
                Err(_) => Some(State::Failed { info: info.clone(), msg: "Güncelleme yarıda kaldı".into() }),
            },
            _ => None,
        };
        if let Some(n) = next {
            self.state = n;
        }
        if let State::Installed(bundle) = &self.state {
            update::relaunch(bundle);
        }
        // boşta da zamanında denetlensin
        ctx.request_repaint_after(Duration::from_secs(600));
    }

    /// Üst çubuktaki "yeni sürüm" düğmesi (yalnızca yeni sürüm varken)
    pub fn badge(&mut self, ui: &mut egui::Ui) {
        let label = match &self.state {
            State::Available(i) | State::Failed { info: i, .. } => format!("⬆ Yeni sürüm {}", i.version),
            State::Downloading { .. } => "⬆ Güncelleniyor…".to_string(),
            _ => return,
        };
        let b = egui::Button::new(RichText::new(label).strong().color(OK))
            .fill(dim(OK, 0.14))
            .stroke(Stroke::new(1.0, dim(OK, 0.6)));
        if ui.add(b).on_hover_text("Yeni sürümün notlarını görüp güncelleyin").clicked() {
            self.open = true;
        }
        ui.add_space(4.0);
    }

    /// Güncelleme penceresi. `busy`: analiz ya da kayıt sürüyor (güncelleme o sırada başlatılmaz)
    pub fn window(&mut self, ctx: &egui::Context, busy: bool) {
        if !self.open {
            return;
        }
        let mut open = self.open;
        let mut action: Option<Action> = None;
        egui::Window::new("Güncelleme")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(460.0)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_width(460.0);
                match &self.state {
                    State::Idle => {
                        if let Some((m, err)) = &self.info_msg {
                            ui.label(RichText::new(m).color(if *err { DROP } else { TEXT }));
                        } else {
                            ui.label(format!("Sürüm {}", update::current_version()));
                        }
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            if ui.button("Yeniden denetle").clicked() {
                                action = Some(Action::Check);
                            }
                            if ui.button("Kapat").clicked() {
                                action = Some(Action::Close);
                            }
                        });
                    }
                    State::Checking { .. } => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(RichText::new("Yeni sürüm denetleniyor…").color(TEXT_DIM));
                        });
                    }
                    State::Available(info) | State::Failed { info, .. } => {
                        ui.label(
                            RichText::new(format!("FrameFix {} hazır", info.version)).size(17.0).strong(),
                        );
                        ui.label(
                            RichText::new(format!(
                                "Şu anki sürüm {} · indirme {}",
                                update::current_version(),
                                fmt_mb(info.size)
                            ))
                            .color(TEXT_DIM),
                        );
                        ui.add_space(8.0);
                        notes(ui, &info.notes);
                        if let State::Failed { msg, info } = &self.state {
                            ui.add_space(8.0);
                            Frame::new()
                                .fill(dim(DROP, 0.12))
                                .stroke(Stroke::new(1.0, dim(DROP, 0.5)))
                                .corner_radius(8.0)
                                .inner_margin(Margin::symmetric(12, 8))
                                .show(ui, |ui| {
                                    ui.label(RichText::new(msg).color(DROP));
                                    if let Some(z) = update::downloaded(info) {
                                        if ui.small_button("İndirileni Finder'da göster").clicked() {
                                            update::reveal(&z);
                                        }
                                    }
                                });
                        }
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new("Güncelleme bitince FrameFix kendiliğinden yeniden açılır; açık videolar listeden kalkar.")
                                .size(12.0)
                                .color(TEXT_FAINT),
                        );
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            let b = egui::Button::new(RichText::new("Şimdi güncelle").strong().color(Color32::WHITE))
                                .fill(ACCENT)
                                .min_size(vec2(150.0, 30.0));
                            if ui
                                .add_enabled(!busy, b)
                                .on_disabled_hover_text("Süren analiz ya da kayıt bitince güncelleyebilirsiniz.")
                                .clicked()
                            {
                                action = Some(Action::Install);
                            }
                            if ui.button("Sonra").clicked() {
                                action = Some(Action::Close);
                            }
                        });
                    }
                    State::Downloading { info, done, .. } => {
                        let d = done.load(Ordering::Relaxed);
                        let frac = if info.size > 0 { (d as f32 / info.size as f32).min(1.0) } else { 0.0 };
                        ui.label(RichText::new(format!("FrameFix {} indiriliyor", info.version)).strong());
                        ui.add_space(6.0);
                        if d >= info.size && info.size > 0 {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(RichText::new("Kuruluyor…").color(TEXT_DIM));
                            });
                        } else {
                            ui.add(
                                egui::ProgressBar::new(frac)
                                    .text(format!("{} / {}", fmt_mb(d), fmt_mb(info.size)))
                                    .fill(ACCENT),
                            );
                            ui.add_space(8.0);
                            if ui.button("İptal").clicked() {
                                action = Some(Action::Cancel);
                            }
                        }
                    }
                    State::Installed(_) => {
                        ui.label("Yeniden açılıyor…");
                    }
                }
            });
        if !open {
            action = Some(match self.state {
                State::Downloading { .. } => Action::Hide,
                _ => Action::Close,
            });
        }
        match action {
            Some(Action::Check) => {
                self.info_msg = None;
                self.start_check(true);
            }
            Some(Action::Close) => {
                self.open = false;
                self.info_msg = None;
            }
            Some(Action::Hide) => self.open = false,
            Some(Action::Install) => self.begin_install(ctx),
            Some(Action::Cancel) => {
                if let State::Downloading { cancel, .. } = &self.state {
                    cancel.store(true, Ordering::Relaxed);
                }
            }
            None => {}
        }
    }

    fn begin_install(&mut self, ctx: &egui::Context) {
        let info = match &self.state {
            State::Available(i) | State::Failed { info: i, .. } => i.clone(),
            _ => return,
        };
        let done = Arc::new(AtomicU64::new(0));
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let (d2, c2, i2, ctx2) = (done.clone(), cancel.clone(), info.clone(), ctx.clone());
        std::thread::spawn(move || {
            let r = update::download(&i2, &d2, &c2).and_then(|zip| update::install(&zip, &i2.version));
            let _ = tx.send(r);
            ctx2.request_repaint();
        });
        self.state = State::Downloading { info, done, cancel, rx };
    }
}

enum Action {
    Check,
    Close,
    Hide,
    Install,
    Cancel,
}

fn notes(ui: &mut egui::Ui, text: &str) {
    if text.is_empty() {
        return;
    }
    Frame::new()
        .fill(dim(BORDER, 0.35))
        .corner_radius(8.0)
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            egui::ScrollArea::vertical().max_height(220.0).auto_shrink([false, true]).show(ui, |ui| {
                for line in text.lines() {
                    let l = line.trim_end();
                    if let Some(h) = l.strip_prefix("## ").or_else(|| l.strip_prefix("# ")) {
                        ui.label(RichText::new(h).strong());
                    } else if let Some(b) = l.strip_prefix("- ").or_else(|| l.strip_prefix("* ")) {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("•").color(TEXT_DIM));
                            ui.label(b.replace("**", ""));
                        });
                    } else if l.is_empty() {
                        ui.add_space(4.0);
                    } else {
                        ui.label(l.replace("**", ""));
                    }
                }
            });
        });
}

fn fmt_mb(b: u64) -> String {
    format!("{:.1} MB", b as f64 / 1_048_576.0)
}
