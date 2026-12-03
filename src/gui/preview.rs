//! Olay önizlemeleri: "önce" ve "sonra" kare dizileri.

use anyhow::Result;
use eframe::egui;
use framefix::interp::{Backend, Interpolator};
use framefix::render::{color_matrix, preview_event};
use framefix::{Analysis, Event, EventKind, FixAction, OutFrame, Plan};
use std::collections::HashSet;
use std::hash::{Hash, Hasher};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tag {
    Normal,
    /// Sorunlu kare (tespit edilen)
    Problem,
    /// Çıktıda yer almayacak (atıldı)
    Dropped,
    /// Ara kareyle değiştirildi
    Replaced,
    /// Yumuşatma penceresinde yeniden üretildi
    Retimed,
    /// Yeni üretilen ara kare
    Interpolated,
    /// Elle ara kare için seçilen kare (A ya da B)
    Selected,
}

impl Tag {
    pub fn badge(&self) -> Option<&'static str> {
        match self {
            Tag::Normal => None,
            Tag::Problem => Some("SORUNLU"),
            Tag::Dropped => Some("ATILDI"),
            Tag::Replaced => Some("DEĞİŞTİ"),
            Tag::Retimed => Some("YENİDEN"),
            Tag::Interpolated => Some("YENİ"),
            Tag::Selected => Some("SEÇİLEN"),
        }
    }
}

pub struct PFrame {
    /// Kaynak kare indeksi (ara karelerde yok)
    pub src: Option<usize>,
    pub label: String,
    pub detail: String,
    pub tag: Tag,
    pub size: [usize; 2],
    pub rgba: Vec<u8>,
}

pub struct PreviewData {
    pub key: u64,
    pub before: Vec<PFrame>,
    pub after: Vec<PFrame>,
    pub focus_before: usize,
    pub focus_after: usize,
}

pub struct TexFrame {
    pub src: Option<usize>,
    pub label: String,
    pub detail: String,
    pub tag: Tag,
    pub tex: egui::TextureHandle,
    pub aspect: f32,
}

pub struct PreviewTex {
    pub before: Vec<TexFrame>,
    pub after: Vec<TexFrame>,
    pub focus_before: usize,
    pub focus_after: usize,
}

/// Önizlemenin geçerliliği: olay + o bölgedeki plan + yöntem değişirse yeniden üretilir
pub fn preview_key(a: &Analysis, plan: &Plan, e: &Event, backend: &Backend) -> u64 {
    let (lo, hi) = framefix::render::preview_range(a, plan, e, 4);
    let r = plan.output_range_for(lo, hi);
    let mut h = std::collections::hash_map::DefaultHasher::new();
    e.id.hash(&mut h);
    e.enabled.hash(&mut h);
    format!("{:?}", e.action).hash(&mut h);
    lo.hash(&mut h);
    hi.hash(&mut h);
    format!("{:?}", &plan.frames[r]).hash(&mut h);
    format!("{:?}", backend).hash(&mut h);
    h.finish()
}

fn problem_frames(e: &Event) -> HashSet<usize> {
    let mut s = HashSet::new();
    match e.kind {
        EventKind::Skip => {
            s.insert(e.frame.saturating_sub(1));
            s.insert(e.frame);
        }
        EventKind::Duplicate | EventKind::Substitution => {
            for k in 0..e.dup_count.max(1) as usize {
                s.insert(e.frame + k);
            }
        }
        EventKind::Manual => {
            let (a, b) = e.frame_span();
            s.extend(a..=b);
        }
    }
    s
}

pub fn build_preview(a: &Analysis, plan: &Plan, e: &Event, backend: Backend, key: u64) -> Result<PreviewData> {
    let m = color_matrix(&a.info);
    let hybrid = backend == Backend::BuiltIn && framefix::rife::shared().is_some();
    let interp = Interpolator::new(backend, m);
    let p = preview_event(a, plan, e, 4, &interp)?;
    let used: HashSet<usize> = p
        .after
        .iter()
        .filter_map(|(of, _, _)| if let OutFrame::Src(j) = of { Some(*j) } else { None })
        .collect();
    let problem = problem_frames(e);
    let manual = e.manual_range();
    let is_end = |j: usize| manual.map(|(a, b)| j == a || j == b).unwrap_or(false);
    let window = plan.window_of(e.id).cloned();
    let (max_w, max_h) = (1280, 720);

    let mut before = Vec::new();
    let mut focus_before = 0;
    for (i, (j, f)) in p.before.iter().enumerate() {
        let in_window = window.as_ref().map(|w| *j >= w.start && *j <= w.end).unwrap_or(false);
        let tag = if is_end(*j) {
            Tag::Selected
        } else if !used.contains(j) {
            if in_window {
                Tag::Retimed
            } else if matches!(e.kind, EventKind::Substitution | EventKind::Manual) && problem.contains(j) {
                Tag::Replaced
            } else {
                Tag::Dropped
            }
        } else if problem.contains(j) {
            Tag::Problem
        } else {
            Tag::Normal
        };
        if *j == e.frame {
            focus_before = i;
        }
        let (w, h, rgba) = f.to_rgba_preview(max_w, max_h, &m);
        before.push(PFrame {
            src: Some(*j),
            label: format!("{j}"),
            detail: format!("kaynak kare {j}"),
            tag,
            size: [w, h],
            rgba,
        });
    }

    let mut after = Vec::new();
    let mut focus_after = None;
    for (i, (of, f, fb)) in p.after.iter().enumerate() {
        let src = if let OutFrame::Src(j) = *of { Some(j) } else { None };
        let (label, detail, tag) = match *of {
            OutFrame::Src(j) => {
                let tag = if is_end(j) {
                    Tag::Selected
                } else if problem.contains(&j) && !(e.enabled && e.action != FixAction::Smooth) {
                    Tag::Problem
                } else {
                    Tag::Normal
                };
                if j == e.frame && focus_after.is_none() && manual.is_none() {
                    focus_after = Some(i);
                }
                (format!("{j}"), format!("kaynak kare {j}"), tag)
            }
            OutFrame::Interp { a: ja, b: jb, t } => {
                if focus_after.is_none() {
                    focus_after = Some(i);
                }
                let soft = if *fb >= 0.02 {
                    if hybrid {
                        format!(" · %{:.0} alanda RIFE", fb * 100.0)
                    } else {
                        format!(" · %{:.0} alanda yumuşak geçiş", fb * 100.0)
                    }
                } else {
                    String::new()
                };
                (format!("{ja}→{jb}"), format!("ara kare: {ja} ile {jb} arası, t = {t:.2}{soft}"), Tag::Interpolated)
            }
        };
        let (w, h, rgba) = f.to_rgba_preview(max_w, max_h, &m);
        after.push(PFrame { src, label, detail, tag, size: [w, h], rgba });
    }
    Ok(PreviewData {
        key,
        before,
        after,
        focus_before,
        focus_after: focus_after.unwrap_or(focus_before),
    })
}

pub fn to_textures(ctx: &egui::Context, d: PreviewData) -> PreviewTex {
    let opts = egui::TextureOptions { mipmap_mode: Some(egui::TextureFilter::Linear), ..egui::TextureOptions::LINEAR };
    let conv = |v: Vec<PFrame>, prefix: &str| -> Vec<TexFrame> {
        v.into_iter()
            .enumerate()
            .map(|(i, f)| {
                let img = egui::ColorImage::from_rgba_unmultiplied(f.size, &f.rgba);
                TexFrame {
                    src: f.src,
                    label: f.label,
                    detail: f.detail,
                    tag: f.tag,
                    aspect: f.size[0] as f32 / f.size[1].max(1) as f32,
                    tex: ctx.load_texture(format!("{prefix}{}-{i}", d.key), img, opts),
                }
            })
            .collect()
    };
    PreviewTex {
        before: conv(d.before, "b"),
        after: conv(d.after, "a"),
        focus_before: d.focus_before,
        focus_after: d.focus_after,
    }
}
