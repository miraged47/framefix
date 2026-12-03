//! Videonun belirli bir kare aralığını tam çözünürlükte okuma.
//!
//! Zaman damgasıyla atlama (seek) bazı dosyalarda bir-iki kare kayabildiği için,
//! okunan kareler analiz sırasında saklanan küçük önizlemelerle (thumbnail)
//! karşılaştırılıp gerçek kare numarası doğrulanır.

use super::decode::FrameReader;
use super::frame::Frame;
use super::probe::VideoInfo;
use crate::flow::ImageF;
use anyhow::{bail, Result};

pub const THUMB_MAX: usize = 64;

#[derive(Clone, Default)]
pub struct Thumbs {
    pub w: usize,
    pub h: usize,
    pub data: Vec<Vec<u8>>,
}

impl Thumbs {
    pub fn dims_for(w: usize, h: usize) -> (usize, usize) {
        let long = w.max(h) as f32;
        let f = THUMB_MAX as f32 / long;
        (((w as f32 * f).round() as usize).max(4), ((h as f32 * f).round() as usize).max(4))
    }
    pub fn make(&self, img: &ImageF) -> Vec<u8> {
        let small = img.resize_area(self.w, self.h);
        small.data.iter().map(|v| (v * 255.0).round().clamp(0.0, 255.0) as u8).collect()
    }
    pub fn len(&self) -> usize {
        self.data.len()
    }
}

fn thumb_dist(a: &[u8], b: &[u8]) -> f32 {
    let n = a.len().min(b.len()).max(1) as f32;
    let ma = a.iter().map(|&v| v as f32).sum::<f32>() / n;
    let mb = b.iter().map(|&v| v as f32).sum::<f32>() / n;
    a.iter()
        .zip(b)
        .map(|(&x, &y)| ((x as f32 - ma) - (y as f32 - mb)).abs())
        .sum::<f32>()
        / n
}

/// `pts`: analiz sırasında toplanan kare zamanları (sn), `thumbs`: kare önizlemeleri
pub fn read_window(
    info: &VideoInfo,
    pts: &[f64],
    thumbs: &Thumbs,
    start: usize,
    count: usize,
) -> Result<Vec<Frame>> {
    let n = thumbs.len();
    if n == 0 {
        bail!("Önce analiz yapılmalı");
    }
    let start = start.min(n - 1);
    let end = (start + count).min(n);
    let margin = 3usize;
    let s0 = start.saturating_sub(margin);

    let seek = if s0 == 0 || pts.len() < n || pts[s0].is_nan() || pts[s0 - 1].is_nan() {
        None
    } else {
        Some(((pts[s0 - 1] + pts[s0]) * 0.5 - pts[0]).max(0.0))
    };

    if let Some(t) = seek {
        let want = end - s0 + 2 * margin + 2;
        let mut rd = FrameReader::open(info, Some(t), Some(want))?;
        let mut frames = Vec::new();
        while let Some(f) = rd.next_frame()? {
            frames.push(f);
        }
        if !frames.is_empty() {
            let ft: Vec<Vec<u8>> = frames.iter().map(|f| thumbs.make(&f.luma_image(256))).collect();
            let mut best = (f32::MAX, 0i64);
            for o in -5i64..=5 {
                let mut cost = 0f32;
                let mut cnt = 0;
                for (i, t) in ft.iter().enumerate() {
                    let idx = s0 as i64 + o + i as i64;
                    if idx < 0 || idx >= n as i64 {
                        continue;
                    }
                    cost += thumb_dist(t, &thumbs.data[idx as usize]);
                    cnt += 1;
                }
                if cnt >= ft.len().min(3) && cnt > 0 {
                    let c = cost / cnt as f32;
                    // eşitlikte 0'a yakın kaymayı tercih et
                    if c < best.0 - 1e-3 || ((c - best.0).abs() <= 1e-3 && o.abs() < best.1.abs()) {
                        best = (c, o);
                    }
                }
            }
            let (cost, o) = best;
            if std::env::var("FF_DEBUG").is_ok() {
                eprintln!("read_window: seek={t:.3} pts0={:.3} okunan={} en iyi kayma={o} maliyet={cost:.2}", pts[0], frames.len());
            }
            if cost < 6.0 {
                let first_idx = s0 as i64 + o;
                let a = start as i64 - first_idx;
                let b = end as i64 - first_idx;
                if a >= 0 && b <= frames.len() as i64 {
                    return Ok(frames.drain(a as usize..b as usize).collect());
                }
            }
        }
    }

    if std::env::var("FF_DEBUG").is_ok() {
        eprintln!("read_window: sıralı okumaya geçildi (start={start})");
    }
    // Güvenli yol: baştan sırayla oku
    let mut rd = FrameReader::open(info, None, Some(end))?;
    let mut out = Vec::with_capacity(end - start);
    let mut idx = 0;
    while let Some(f) = rd.next_frame()? {
        if idx >= start {
            out.push(f);
        }
        idx += 1;
        if idx >= end {
            break;
        }
    }
    if out.is_empty() {
        bail!("Kareler okunamadı ({start}..{end})");
    }
    Ok(out)
}
