//! Giriş kapısı: şirket Google hesabıyla giriş yapılmadan uygulama açılmaz.

use super::theme::*;
use eframe::egui::{self, vec2, Align, Color32, Frame, Layout, Margin, RichText, Stroke};
use framefix::auth::{self, Session, Status};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

/// Uygulama açıkken oturum ne sıklıkla yeniden denetlenir (saatte bir)
fn recheck_every() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(s) = std::env::var("FRAMEFIX_TEST_RECHECK_SECS").ok().and_then(|v| v.parse().ok()) {
        return Duration::from_secs(s);
    }
    Duration::from_secs(3600)
}

pub enum Gate {
    /// Bu derlemede giriş kapalı
    Disabled,
    /// Kayıtlı oturum Google'a soruluyor
    Checking(mpsc::Receiver<Status>),
    /// Giriş bekleniyor (önceki denemenin hatası, varsa)
    NeedLogin(Option<String>),
    /// Tarayıcıda giriş sürüyor
    LoggingIn { rx: mpsc::Receiver<anyhow::Result<Session>>, cancel: Arc<AtomicBool> },
    /// Giriş yapıldı
    Ready(Active),
}

/// Açık oturum
pub struct Active {
    session: Session,
    offline_days: Option<u64>,
    /// Son denetim
    checked: Instant,
    /// Süren yeniden denetim
    recheck: Option<mpsc::Receiver<Status>>,
    /// Oturum geçersiz çıktı ama analiz/kayıt sürüyor: bitince kilitlenir
    lock: Option<Option<String>>,
}

impl Active {
    fn new(session: Session, offline_days: Option<u64>) -> Self {
        Active { session, offline_days, checked: Instant::now(), recheck: None, lock: None }
    }
}

impl Gate {
    /// Açılışta: giriş açıksa kayıtlı oturum arka planda denetlenir
    pub fn start() -> Self {
        if auth::config().is_none() {
            return Gate::Disabled;
        }
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(auth::check());
        });
        Gate::Checking(rx)
    }

    pub fn ready(&self) -> bool {
        matches!(self, Gate::Disabled | Gate::Ready(_))
    }

    pub fn session(&self) -> Option<(&Session, Option<u64>)> {
        match self {
            Gate::Ready(a) => Some((&a.session, a.offline_days)),
            _ => None,
        }
    }

    pub fn poll(&mut self) {
        let next = match self {
            Gate::Checking(rx) => match rx.try_recv() {
                Ok(Status::Disabled) => Some(Gate::Disabled),
                Ok(Status::Ok { session, offline_days }) => Some(Gate::Ready(Active::new(session, offline_days))),
                Ok(Status::NeedLogin(msg)) => Some(Gate::NeedLogin(msg)),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(_) => Some(Gate::NeedLogin(Some("Oturum denetlenemedi".into()))),
            },
            Gate::LoggingIn { rx, .. } => match rx.try_recv() {
                Ok(Ok(session)) => Some(Gate::Ready(Active::new(session, None))),
                Ok(Err(e)) => Some(Gate::NeedLogin(Some(e.to_string()))),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(_) => Some(Gate::NeedLogin(Some("Giriş yarıda kaldı".into()))),
            },
            _ => None,
        };
        if let Some(n) = next {
            *self = n;
        }
    }

    /// Uygulama açıkken saatte bir oturumu yeniden denetler. Hesap kapatılmış ya da izni
    /// kaldırılmışsa uygulama kilitlenir; analiz ya da kayıt sürüyorsa (`busy`) önce o biter.
    pub fn tick(&mut self, ctx: &egui::Context, busy: bool) {
        let Gate::Ready(a) = self else { return };
        if a.recheck.is_none() && a.lock.is_none() && a.checked.elapsed() >= recheck_every() {
            let (tx, rx) = mpsc::channel();
            let ctx2 = ctx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(auth::check());
                ctx2.request_repaint();
            });
            a.recheck = Some(rx);
        }
        if let Some(rx) = &a.recheck {
            match rx.try_recv() {
                Ok(Status::Ok { session, offline_days }) => {
                    a.session = session;
                    a.offline_days = offline_days;
                    a.checked = Instant::now();
                    a.recheck = None;
                }
                Ok(Status::NeedLogin(msg)) => {
                    a.recheck = None;
                    a.lock = Some(msg);
                }
                Ok(Status::Disabled) | Err(mpsc::TryRecvError::Disconnected) => {
                    a.checked = Instant::now();
                    a.recheck = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if a.lock.is_some() && !busy {
            let msg = a.lock.take().flatten();
            *self = Gate::NeedLogin(msg);
            return;
        }
        // boşta da zamanında denetlensin
        ctx.request_repaint_after(Duration::from_secs(60));
    }

    /// Oturum geçersiz çıktı, süren iş bitince kilitlenecek
    pub fn lock_pending(&self) -> bool {
        matches!(self, Gate::Ready(a) if a.lock.is_some())
    }

    fn begin_login(&mut self) {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let c2 = cancel.clone();
        std::thread::spawn(move || {
            let r = auth::login(&open_in_browser, &c2);
            let _ = tx.send(r);
        });
        *self = Gate::LoggingIn { rx, cancel };
    }

    /// Oturumu kapatır (belirteç arka planda iptal edilir)
    pub fn logout(&mut self) {
        std::thread::spawn(auth::logout);
        *self = Gate::NeedLogin(None);
    }

    /// Giriş ekranı
    pub fn ui(&mut self, ui: &mut egui::Ui, logo: &mut Option<egui::TextureHandle>) {
        if matches!(self, Gate::Checking(_) | Gate::LoggingIn { .. }) {
            ui.ctx().request_repaint_after(Duration::from_millis(150));
        }
        let domains = auth::config().map(|c| c.domains_text()).unwrap_or_default();
        let avail = ui.available_rect_before_wrap();
        let w = 460.0f32.min(avail.width() - 40.0);
        let mut action: Option<bool> = None; // Some(true): giriş, Some(false): iptal
        {
            ui.with_layout(Layout::top_down(Align::Center), |ui| {
                ui.add_space((avail.height() * 0.5 - 190.0).max(20.0));
                Frame::new()
                    .fill(CARD)
                    .stroke(Stroke::new(1.0, BORDER))
                    .corner_radius(14.0)
                    .inner_margin(Margin::symmetric(32, 28))
                    .show(ui, |ui| {
                        ui.set_width(w);
                        ui.vertical_centered(|ui| {
                            logo_big(ui, logo);
                            ui.add_space(10.0);
                            ui.label(RichText::new("FrameFix").size(24.0).strong());
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new("Bu uygulama yalnızca şirket içi kullanım içindir.")
                                    .color(TEXT_DIM),
                            );
                            ui.label(
                                RichText::new(format!("Devam etmek için {domains} uzantılı şirket Google hesabınızla giriş yapın."))
                                    .color(TEXT_DIM),
                            );
                            ui.add_space(18.0);
                            match self {
                                Gate::Checking(_) => {
                                    ui.horizontal(|ui| {
                                        ui.add_space((w - 170.0).max(0.0) / 2.0);
                                        ui.spinner();
                                        ui.label(RichText::new("Oturum doğrulanıyor…").color(TEXT_DIM));
                                    });
                                }
                                Gate::LoggingIn { .. } => {
                                    ui.horizontal(|ui| {
                                        ui.add_space((w - 260.0).max(0.0) / 2.0);
                                        ui.spinner();
                                        ui.label(RichText::new("Tarayıcıda giriş bekleniyor…").color(TEXT_DIM));
                                    });
                                    ui.add_space(6.0);
                                    ui.label(
                                        RichText::new("Tarayıcıda açılan Google sayfasında şirket hesabınızı seçin.")
                                            .size(12.0)
                                            .color(TEXT_FAINT),
                                    );
                                    ui.add_space(10.0);
                                    if ui.button("İptal").clicked() {
                                        action = Some(false);
                                    }
                                }
                                Gate::NeedLogin(msg) => {
                                    if let Some(m) = msg {
                                        Frame::new()
                                            .fill(dim(DROP, 0.12))
                                            .stroke(Stroke::new(1.0, dim(DROP, 0.5)))
                                            .corner_radius(8.0)
                                            .inner_margin(Margin::symmetric(12, 8))
                                            .show(ui, |ui| {
                                                ui.label(RichText::new(m.as_str()).color(DROP));
                                            });
                                        ui.add_space(14.0);
                                    }
                                    let b = egui::Button::new(
                                        RichText::new("Google ile giriş yap").strong().size(15.0).color(Color32::WHITE),
                                    )
                                    .fill(ACCENT)
                                    .min_size(vec2(220.0, 38.0));
                                    if ui.add(b).clicked() {
                                        action = Some(true);
                                    }
                                }
                                _ => {}
                            }
                        });
                    });
            });
        }
        match action {
            Some(true) => self.begin_login(),
            Some(false) => {
                if let Gate::LoggingIn { cancel, .. } = self {
                    cancel.store(true, Ordering::Relaxed);
                }
            }
            None => {}
        }
    }
}

fn logo_big(ui: &mut egui::Ui, cache: &mut Option<egui::TextureHandle>) {
    if cache.is_none() {
        if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../../assets/icon_128.png")) {
            let img = egui::ColorImage::from_rgba_unmultiplied([icon.width as usize, icon.height as usize], &icon.rgba);
            *cache = Some(ui.ctx().load_texture("framefix-logo", img, egui::TextureOptions::LINEAR));
        }
    }
    if let Some(t) = cache {
        ui.add(egui::Image::new((t.id(), vec2(64.0, 64.0))));
    }
}

/// Adresi varsayılan tarayıcıda açar
fn open_in_browser(url: &str) -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    let mut cmd = std::process::Command::new("/usr/bin/open");
    #[cfg(not(target_os = "macos"))]
    let mut cmd = std::process::Command::new("xdg-open");
    let st = cmd.arg(url).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status()?;
    if !st.success() {
        anyhow::bail!("Tarayıcı açılamadı");
    }
    Ok(())
}
