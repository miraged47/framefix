//! Tüm video boyunca hareket grafiği: her kare çifti için adım oranı ve tespitler.

use super::theme::*;
use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Rect, Sense, Shape, Stroke};
use framefix::report::timecode;
use framefix::{Analysis, Event};

const RMAX: f32 = 3.5;

/// Grafikteki tıklama
pub enum Click {
    /// Bir tespitin işaretine tıklandı
    Event(usize),
    /// Boş bir noktaya tıklandı (kare numarası)
    Frame(usize),
    /// Boş bir noktaya çift tıklandı
    DoubleFrame(usize),
}

/// Olay işaretinin yatay konumu (kare cinsinden)
fn marker_x(e: &Event) -> f32 {
    match e.manual_range() {
        Some((a, b)) => (a + b) as f32 * 0.5,
        None => e.frame as f32 - 0.5,
    }
}

/// Grafiği çizer. `pick`: elle ara kare penceresinde seçili aralık (gösterim için)
pub fn timeline(
    ui: &mut egui::Ui,
    a: &Analysis,
    events: &[Event],
    selected: Option<usize>,
    height: f32,
    pick: Option<(usize, usize)>,
) -> Option<Click> {
    let width = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 8, CARD);

    let plot = Rect::from_min_max(pos2(rect.left() + 40.0, rect.top() + 12.0), pos2(rect.right() - 14.0, rect.bottom() - 24.0));
    let n = a.frame_count.max(2);
    let fps = a.info.fps();
    let xf = |f: f32| plot.left() + f / (n - 1) as f32 * plot.width();
    let yr = |r: f32| plot.bottom() - (r.clamp(0.0, RMAX) / RMAX) * plot.height();
    let small = FontId::proportional(11.0);

    // yatay kılavuz çizgileri
    for (r, label) in [(0.0, "0×"), (1.0, "1×"), (2.0, "2×"), (3.0, "3×")] {
        let y = yr(r);
        let c = if r == 1.0 { dim(TEXT_FAINT, 0.55) } else { dim(TEXT_FAINT, 0.22) };
        painter.hline(plot.x_range(), y, Stroke::new(1.0, c));
        painter.text(pos2(plot.left() - 8.0, y), Align2::RIGHT_CENTER, label, small.clone(), TEXT_FAINT);
    }

    // zaman ekseni
    let dur = n as f64 / fps;
    let px_per_sec = plot.width() as f64 / dur.max(1e-3);
    let steps = [0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0];
    let step = steps.iter().copied().find(|s| s * px_per_sec >= 72.0).unwrap_or(600.0);
    let mut t = 0.0;
    while t <= dur + 1e-6 {
        let x = xf((t * fps) as f32);
        painter.vline(x, plot.bottom()..=plot.bottom() + 4.0, Stroke::new(1.0, TEXT_FAINT));
        let s = t as u64;
        let label = if step < 1.0 {
            format!("{}:{:02}.{:02}", s / 60, s % 60, ((t - s as f64) * 100.0).round() as u64)
        } else {
            format!("{}:{:02}", s / 60, s % 60)
        };
        painter.text(pos2(x, plot.bottom() + 6.0), Align2::CENTER_TOP, label, small.clone(), TEXT_FAINT);
        t += step;
    }

    // sahne kesmeleri
    for (k, m) in a.metrics.iter().enumerate() {
        if m.cut {
            let x = xf(k as f32 + 0.5);
            for s in Shape::dashed_line(&[pos2(x, plot.top()), pos2(x, plot.bottom())], Stroke::new(1.0, CUT), 4.0, 4.0) {
                painter.add(s);
            }
        }
    }

    // oran eğrisi
    let mut seg: Vec<egui::Pos2> = Vec::new();
    let flush = |seg: &mut Vec<egui::Pos2>| {
        if seg.len() >= 2 {
            painter.add(Shape::line(std::mem::take(seg), Stroke::new(1.4, dim(TEXT_DIM, 0.85))));
        }
        seg.clear();
    };
    for (k, m) in a.metrics.iter().enumerate() {
        if !m.valid || m.cut {
            flush(&mut seg);
            continue;
        }
        seg.push(pos2(xf(k as f32 + 0.5), yr(m.ratio)));
    }
    flush(&mut seg);

    // elle ara kare penceresindeki seçim
    if let Some((pa, pb)) = pick {
        let r = Rect::from_min_max(pos2(xf(pa as f32) - 2.0, plot.top()), pos2(xf(pb as f32) + 2.0, plot.bottom()));
        painter.rect_filled(r, 2, dim(MANUAL, 0.16));
        for x in [xf(pa as f32), xf(pb as f32)] {
            painter.vline(x, plot.y_range(), Stroke::new(1.5, MANUAL));
        }
        painter.text(pos2(xf(pa as f32), plot.top() - 1.0), Align2::CENTER_BOTTOM, "A", FontId::proportional(10.5), MANUAL);
        painter.text(pos2(xf(pb as f32), plot.top() - 1.0), Align2::CENTER_BOTTOM, "B", FontId::proportional(10.5), MANUAL);
    }

    // tespitler
    for e in events {
        let x = xf(marker_x(e));
        if let Some((ma, mb)) = e.manual_range() {
            let r = Rect::from_min_max(pos2(xf(ma as f32), plot.top()), pos2(xf(mb as f32), plot.bottom()));
            painter.rect_filled(r, 2, dim(MANUAL, if e.enabled { 0.12 } else { 0.05 }));
        }
        let c = kind_color(e.kind);
        let y = yr(e.ratio);
        let is_sel = selected == Some(e.id);
        if is_sel {
            painter.rect_filled(Rect::from_min_max(pos2(x - 6.0, plot.top()), pos2(x + 6.0, plot.bottom())), 3, dim(c, 0.18));
        }
        if e.enabled {
            painter.vline(x, plot.y_range(), Stroke::new(if is_sel { 2.0 } else { 1.4 }, dim(c, 0.55)));
            painter.circle_filled(pos2(x, y), if is_sel { 6.5 } else { 5.0 }, c);
        } else {
            for s in Shape::dashed_line(&[pos2(x, plot.top()), pos2(x, plot.bottom())], Stroke::new(1.0, dim(c, 0.35)), 3.0, 3.0) {
                painter.add(s);
            }
            painter.circle_stroke(pos2(x, y), if is_sel { 6.5 } else { 5.0 }, Stroke::new(1.5, dim(c, 0.7)));
        }
        if is_sel {
            painter.circle_stroke(pos2(x, y), 9.0, Stroke::new(1.5, Color32::WHITE));
        }
    }

    // fareyle üzerine gelme
    let mut clicked = None;
    if let Some(pos) = resp.hover_pos() {
        if plot.expand2(vec2(6.0, 10.0)).contains(pos) {
            let f = (((pos.x - plot.left()) / plot.width()) * (n - 1) as f32).round().clamp(0.0, (n - 1) as f32) as usize;
            let near = events
                .iter()
                .map(|e| (e, (xf(marker_x(e)) - pos.x).abs()))
                .filter(|(_, d)| *d <= 8.0)
                .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap());
            let x = xf(f as f32);
            painter.vline(x, plot.y_range(), Stroke::new(1.0, dim(TEXT, 0.25)));
            let pair = f.min(a.metrics.len().saturating_sub(1));
            let ratio = a.metrics.get(pair).map(|m| m.ratio).unwrap_or(1.0);
            let txt = match near {
                Some((e, _)) => format!(
                    "#{} {} · kare {} · {}",
                    e.id,
                    e.kind.label(),
                    framefix::report::frame_num_text(e),
                    timecode(e.frame, fps)
                ),
                None if pick.is_some() => format!("kare {} · {} · adım {:.2}× · tıkla: A karesi yap", f, timecode(f, fps), ratio),
                None => format!("kare {} · {} · adım {:.2}× · çift tık: elle ara kare", f, timecode(f, fps), ratio),
            };
            let galley = painter.layout_no_wrap(txt, FontId::proportional(12.0), TEXT);
            let w = galley.size().x + 14.0;
            let bx = (pos.x + 12.0).min(rect.right() - w - 4.0);
            let r = Rect::from_min_size(pos2(bx, rect.top() + 6.0), vec2(w, 20.0));
            painter.rect_filled(r, 5, Color32::from_rgba_unmultiplied(10, 12, 16, 235));
            painter.galley(pos2(r.left() + 7.0, r.top() + 3.0), galley, TEXT);
            if near.is_some() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if resp.double_clicked() && near.is_none() {
                clicked = Some(Click::DoubleFrame(f));
            } else if resp.clicked() {
                clicked = Some(match near {
                    Some((e, _)) => Click::Event(e.id),
                    None => Click::Frame(f),
                });
            }
        }
    }
    clicked
}
