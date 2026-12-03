//! Analiz: her ardışık kare çifti için hareket ölçümü ve sorun tespiti.
//!
//! Temel fikir: düzgün hareket eden bir çekimde her kare çiftinin hareket alanı
//! komşu çiftlerinkine çok benzer. Bir çiftin hareketini komşuların medyan
//! hareket alanına izdüşürerek "adım oranı" r buluruz:
//!   r ≈ 1  normal,   r ≈ 0  çift kare (hareket durmuş),
//!   r ≈ 2  bir kare atlanmış,   r ≈ 3  iki kare atlanmış.

use crate::flow::{compute_flow, DisParams, ImageF};
use crate::video::decode::AnalysisReader;
use crate::video::source::Thumbs;
use crate::video::{probe, VideoInfo};
use anyhow::{bail, Result};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Sensitivity {
    Low,
    Normal,
    High,
}

impl Sensitivity {
    pub const ALL: [Sensitivity; 3] = [Sensitivity::Low, Sensitivity::Normal, Sensitivity::High];
    pub fn label(&self) -> &'static str {
        match self {
            Sensitivity::Low => "Düşük (yalnızca belirgin)",
            Sensitivity::Normal => "Normal",
            Sensitivity::High => "Yüksek (daha çok aday)",
        }
    }
    pub fn from_name(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "low" | "dusuk" | "düşük" => Some(Sensitivity::Low),
            "normal" => Some(Sensitivity::Normal),
            "high" | "yuksek" | "yüksek" => Some(Sensitivity::High),
            _ => None,
        }
    }
    pub fn thresholds(&self) -> Thresholds {
        let base = Thresholds {
            min_motion: 0.3,
            dup_ratio: 0.30,
            dup_mad_ratio: 0.28,
            skip_lo: 1.55,
            skip_hi: 3.6,
            fit_max: 0.6,
            enable_conf: 0.5,
            show_conf: 0.18,
        };
        match self {
            Sensitivity::Normal => base,
            Sensitivity::Low => Thresholds {
                min_motion: 0.5,
                dup_ratio: 0.22,
                dup_mad_ratio: 0.2,
                skip_lo: 1.7,
                fit_max: 0.45,
                enable_conf: 0.6,
                show_conf: 0.35,
                ..base
            },
            Sensitivity::High => Thresholds {
                min_motion: 0.2,
                dup_ratio: 0.4,
                dup_mad_ratio: 0.38,
                skip_lo: 1.42,
                fit_max: 0.8,
                enable_conf: 0.45,
                show_conf: 0.1,
                ..base
            },
        }
    }
}

impl Thresholds {
    /// Düzenli hata deseninin beklediği noktalarda kullanılan gevşek eşikler
    pub fn relaxed(&self) -> Thresholds {
        Thresholds {
            min_motion: self.min_motion * 0.5,
            dup_ratio: (self.dup_ratio * 1.3).min(0.5),
            dup_mad_ratio: (self.dup_mad_ratio * 1.3).min(0.45),
            skip_lo: (self.skip_lo - 0.2).max(1.3),
            fit_max: (self.fit_max + 0.2).min(0.85),
            ..*self
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Thresholds {
    /// Analiz çözünürlüğünde beklenen en düşük hareket (piksel/kare)
    pub min_motion: f32,
    pub dup_ratio: f32,
    pub dup_mad_ratio: f32,
    pub skip_lo: f32,
    pub skip_hi: f32,
    pub fit_max: f32,
    /// Bu güvenin üstündeki tespitler varsayılan olarak etkin gelir
    pub enable_conf: f32,
    /// Bu güvenin altındaki adaylar hiç gösterilmez
    pub show_conf: f32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AnalysisConfig {
    pub max_dim: usize,
    pub sensitivity: Sensitivity,
}

impl Default for AnalysisConfig {
    fn default() -> Self {
        AnalysisConfig { max_dim: 384, sensitivity: Sensitivity::Normal }
    }
}

/// Bir kare çifti için ham ölçümler
#[derive(Clone, Debug)]
pub struct PairData {
    /// Ortalama mutlak fark (0..255)
    pub mad: f32,
    /// Hareket telafisinden sonra kalan fark (0..255)
    pub residual: f32,
    /// Ağırlıklı RMS hareket büyüklüğü (analiz pikseli)
    pub mag: f32,
    /// Hücre başına (u, v, ağırlık)
    pub grid: Vec<[f32; 3]>,
}

/// Bir kare çifti için sınıflandırma ölçütleri (grafik ve rapor için)
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct PairMetrics {
    pub ratio: f32,
    pub ref_mag: f32,
    pub fit: f32,
    pub mad: f32,
    pub mad_ratio: f32,
    pub residual: f32,
    pub stability: f32,
    pub cut: bool,
    pub valid: bool,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum EventKind {
    /// Aynı kare art arda gelmiş (hareket duruyor)
    Duplicate,
    /// Hareket bir adımda 2 (veya 3) kare ilerliyor
    Skip,
    /// Kopya kare + sıçrama: doğru kare yerine önceki kare tekrar edilmiş
    Substitution,
    /// Kullanıcının elle seçtiği iki kare arasına ara kare üretimi
    Manual,
}

impl EventKind {
    pub fn label(&self) -> &'static str {
        match self {
            EventKind::Duplicate => "Çift kare",
            EventKind::Skip => "Kare atlama",
            EventKind::Substitution => "Kare değişimi",
            EventKind::Manual => "Elle ara kare",
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum FixAction {
    /// Fazla kareyi at (süre kısalır)
    Drop,
    /// Eksik kareyi ara kare üreterek ekle (süre uzar)
    Insert,
    /// Kopya kareyi ara kareyle değiştir (süre değişmez)
    Replace,
    /// Hatayı çevredeki karelere yay, süreyi koru
    Smooth,
}

impl FixAction {
    pub fn label(&self) -> &'static str {
        match self {
            FixAction::Drop => "Fazla kareyi at",
            FixAction::Insert => "Ara kare üret ve ekle",
            FixAction::Replace => "Ara kareyle değiştir",
            FixAction::Smooth => "Yumuşat (süre korunur)",
        }
    }
    /// Süreyi koru modunda at/ekle seçenekleri otomatik dengelenir ya da yayılır
    pub fn label_for(&self, keep_duration: bool) -> &'static str {
        match (self, keep_duration) {
            (FixAction::Drop | FixAction::Insert, true) => "Otomatik (süre korunur)",
            (FixAction::Smooth, true) => "Her zaman yay (yumuşat)",
            _ => self.label(),
        }
    }
    pub fn from_name(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "drop" => Some(FixAction::Drop),
            "insert" => Some(FixAction::Insert),
            "replace" => Some(FixAction::Replace),
            "smooth" => Some(FixAction::Smooth),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Event {
    pub id: usize,
    pub kind: EventKind,
    /// Sorunlu karenin indeksi (0 tabanlı). Çift karede kopya kare; atlamada sıçramadan sonraki kare.
    pub frame: usize,
    /// (çift indeksi, düzeltildiğinde içerik adımı). Çift k = kare k -> k+1.
    pub pairs: Vec<(usize, u32)>,
    /// Kopya kare sayısı (çift kare / kare değişimi)
    pub dup_count: u32,
    /// Eksik kare sayısı (atlama / kare değişimi)
    pub missing: u32,
    pub ratio: f32,
    pub confidence: f32,
    pub enabled: bool,
    pub action: FixAction,
    /// Videoda düzenli aralıklarla tekrarlayan hata deseni (kare cinsinden periyot);
    /// bu olay desenin beklediği yere düşüyorsa dolu
    #[serde(default)]
    pub period: Option<f32>,
}

impl Event {
    pub fn allowed_actions(&self) -> &'static [FixAction] {
        match self.kind {
            EventKind::Duplicate => &[FixAction::Drop, FixAction::Smooth],
            EventKind::Skip => &[FixAction::Insert, FixAction::Smooth],
            EventKind::Substitution => &[FixAction::Replace],
            EventKind::Manual => &[FixAction::Insert, FixAction::Smooth],
        }
    }

    /// Elle eklenen ara kare: `a` ile `b` (a < b) kaynak kareleri arasına `n` yeni kare.
    /// Aradaki kareler (b > a+1 ise) çıktıdan çıkarılır ve yerlerine üretilen kareler gelir.
    /// İçerik modelinde: a→…→b-1 adımları 0, b-1→b adımı n+1.
    pub fn manual(id: usize, a: usize, b: usize, n: u32, ratio: f32) -> Event {
        assert!(b > a && n >= 1);
        let mut pairs: Vec<(usize, u32)> = (a..b - 1).map(|k| (k, 0)).collect();
        pairs.push((b - 1, n + 1));
        Event {
            id,
            kind: EventKind::Manual,
            frame: a,
            pairs,
            dup_count: (b - a - 1) as u32,
            missing: n,
            ratio,
            confidence: 1.0,
            enabled: true,
            action: FixAction::Insert,
            period: None,
        }
    }

    /// Elle eklenen olayın kare aralığı (a, b)
    pub fn manual_range(&self) -> Option<(usize, usize)> {
        (self.kind == EventKind::Manual).then(|| (self.first_pair(), self.last_pair() + 1))
    }

    /// Olayın kapsadığı kaynak kare aralığı (dahil)
    pub fn frame_span(&self) -> (usize, usize) {
        (self.first_pair(), self.last_pair() + 1)
    }
    pub fn first_pair(&self) -> usize {
        self.pairs.iter().map(|p| p.0).min().unwrap_or(0)
    }
    pub fn last_pair(&self) -> usize {
        self.pairs.iter().map(|p| p.0).max().unwrap_or(0)
    }
}

/// Elle ara kare: seçilen iki kare arasındaki en büyük uzaklık (B − A)
pub const MANUAL_MAX_GAP: usize = 10;
/// Elle ara kare: en fazla üretilecek kare sayısı
pub const MANUAL_MAX_NEW: u32 = 10;

/// Elle seçilen aralığı denetler. `cut_pairs`: sahne kesmesi olan çiftler
pub fn validate_manual(frame_count: usize, cut_pairs: &[usize], a: usize, b: usize, n: u32) -> Result<(), String> {
    if b <= a {
        return Err("B karesi A'dan sonra olmalı.".into());
    }
    if b >= frame_count {
        return Err(format!("Videoda {frame_count} kare var; son kare {}.", frame_count.saturating_sub(1)));
    }
    if b - a > MANUAL_MAX_GAP {
        return Err(format!("A ile B arası en fazla {MANUAL_MAX_GAP} kare olabilir; daha uzak kareler arasında hareket güvenilir kestirilemez."));
    }
    if n == 0 || n > MANUAL_MAX_NEW {
        return Err(format!("Üretilecek kare sayısı 1–{MANUAL_MAX_NEW} arasında olmalı."));
    }
    if let Some(k) = cut_pairs.iter().find(|&&k| k >= a && k < b) {
        return Err(format!("Kare {k} ile {} arasında sahne kesmesi var; ara kare kesmenin iki yanı arasında üretilemez.", k + 1));
    }
    Ok(())
}

/// Seçilen tek bir geçiş için önerilen yeni kare sayısı (hareket oranından)
pub fn suggest_manual_count(metrics: &[PairMetrics], a: usize, b: usize) -> u32 {
    if b != a + 1 {
        return (b - a - 1).max(1) as u32;
    }
    match metrics.get(a) {
        Some(m) if m.valid && !m.cut && m.ratio >= 1.4 => ((m.ratio.round() as u32).saturating_sub(1)).clamp(1, 3),
        _ => 1,
    }
}

/// Seçilen aralıktaki toplam hareket, normal bir kare adımı cinsinden (gösterim için)
pub fn manual_ratio(metrics: &[PairMetrics], a: usize, b: usize) -> f32 {
    let v: Vec<f32> = (a..b).filter_map(|k| metrics.get(k)).filter(|m| m.valid && !m.cut).map(|m| m.ratio).collect();
    if v.is_empty() {
        1.0
    } else {
        v.iter().sum::<f32>()
    }
}

/// Otomatik tespitlerle elle eklenenleri birleştirir: kareye göre sıralar ve 1'den
/// başlayarak yeniden numaralandırır. Elle eklenen aralıkla çakışan otomatik
/// tespitler kapatılır (iki düzeltme aynı kareleri değiştirmesin); kapatılanların
/// yeni numaraları döndürülür.
pub fn merge_events(auto: Vec<Event>, manual: &[Event]) -> (Vec<Event>, Vec<usize>) {
    let mut all: Vec<(Event, bool)> = auto.into_iter().map(|e| (e, false)).collect();
    for m in manual {
        let (ma, mb) = m.frame_span();
        for (e, turned_off) in all.iter_mut() {
            let (ea, eb) = e.frame_span();
            if e.enabled && m.enabled && ea < mb && ma < eb {
                e.enabled = false;
                *turned_off = true;
            }
        }
        all.push((m.clone(), false));
    }
    all.sort_by_key(|(e, _)| (e.frame, e.kind == EventKind::Manual));
    let mut off = Vec::new();
    for (i, (e, t)) in all.iter_mut().enumerate() {
        e.id = i + 1;
        if *t {
            off.push(e.id);
        }
    }
    (all.into_iter().map(|(e, _)| e).collect(), off)
}

#[derive(Clone)]
pub struct Analysis {
    pub info: VideoInfo,
    pub config: AnalysisConfig,
    pub frame_count: usize,
    pub pts: Vec<f64>,
    pub analysis_w: usize,
    pub analysis_h: usize,
    pub thumbs: Thumbs,
    pub pairs: Vec<PairData>,
    pub metrics: Vec<PairMetrics>,
    pub events: Vec<Event>,
    pub elapsed_sec: f64,
}

impl Analysis {
    /// Videoyu yeniden okumadan farklı hassasiyetle yeniden sınıflandırır
    pub fn reclassify(&mut self, sensitivity: Sensitivity) {
        self.config.sensitivity = sensitivity;
        let (m, e) = classify(&self.pairs, &sensitivity.thresholds());
        self.metrics = m;
        self.events = e;
    }

    /// Sahne kesmesi olan çiftlerin indeksleri
    pub fn cut_pairs(&self) -> Vec<usize> {
        self.metrics.iter().enumerate().filter(|(_, m)| m.cut).map(|(i, _)| i).collect()
    }
}

const GRID_LONG: usize = 24;
const TEX0: f32 = 4e-5;
const RES0: f32 = 0.035;

fn grid_dims(w: usize, h: usize) -> (usize, usize, f32) {
    let cs = (w.max(h) as f32 / GRID_LONG as f32).max(4.0);
    let gw = ((w as f32 / cs).ceil() as usize).max(1);
    let gh = ((h as f32 / cs).ceil() as usize).max(1);
    (gw, gh, cs)
}

pub fn analysis_dis_params() -> DisParams {
    DisParams { iters: 12, ..DisParams::default() }
}

/// Tek bir kare çifti için ölçümler
pub fn pair_data(a: &ImageF, b: &ImageF, dis: &DisParams) -> PairData {
    let flow = compute_flow(a, b, dis, None);
    let (w, h) = (a.w, a.h);
    let (gw, gh, cs) = grid_dims(w, h);
    let (gx, gy) = a.gradients();
    let ncell = gw * gh;
    // hücre biriktiricileri: su, sv, n, jxx, jxy, jyy, sres
    let rows: Vec<Vec<[f64; 7]>> = (0..h)
        .into_par_iter()
        .map(|y| {
            let mut acc = vec![[0f64; 7]; gw];
            for x in 0..w {
                let i = y * w + x;
                let (u, v) = (flow.u[i], flow.v[i]);
                let res = (b.sample(x as f32 + u, y as f32 + v) - a.data[i]).abs();
                let cx = ((x as f32 / cs) as usize).min(gw - 1);
                let c = &mut acc[cx];
                let (ix, iy) = (gx.data[i], gy.data[i]);
                c[0] += u as f64;
                c[1] += v as f64;
                c[2] += 1.0;
                c[3] += (ix * ix) as f64;
                c[4] += (ix * iy) as f64;
                c[5] += (iy * iy) as f64;
                c[6] += res as f64;
            }
            acc
        })
        .collect();
    let mut cells = vec![[0f64; 7]; ncell];
    let mut tot_res = 0f64;
    for (y, row) in rows.iter().enumerate() {
        let cy = ((y as f32 / cs) as usize).min(gh - 1);
        for (cx, c) in row.iter().enumerate() {
            let d = &mut cells[cy * gw + cx];
            for k in 0..7 {
                d[k] += c[k];
            }
            tot_res += c[6];
        }
    }
    let mad = a
        .data
        .par_iter()
        .zip(b.data.par_iter())
        .map(|(x, y)| (x - y).abs() as f64)
        .sum::<f64>()
        / (w * h) as f64;

    let mut grid = Vec::with_capacity(ncell);
    let mut sw = 0f64;
    let mut sm = 0f64;
    for c in &cells {
        let n = c[2].max(1.0);
        let (u, v) = (c[0] / n, c[1] / n);
        let (jxx, jxy, jyy) = (c[3] / n, c[4] / n, c[5] / n);
        let tr = jxx + jyy;
        let det = jxx * jyy - jxy * jxy;
        let lmin = (0.5 * (tr - (tr * tr - 4.0 * det).max(0.0).sqrt())).max(0.0) as f32;
        let res = (c[6] / n) as f32;
        let wt = (lmin / (lmin + TEX0)) / (1.0 + (res / RES0).powi(2));
        grid.push([u as f32, v as f32, wt]);
        sw += wt as f64;
        sm += wt as f64 * (u * u + v * v);
    }
    PairData {
        mad: (mad * 255.0) as f32,
        residual: (tot_res / (w * h) as f64 * 255.0) as f32,
        mag: if sw > 0.0 { (sm / sw).sqrt() as f32 } else { 0.0 },
        grid,
    }
}

fn median(v: &mut [f32]) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_unstable_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        0.5 * (v[n / 2 - 1] + v[n / 2])
    }
}

/// Bir çifti komşularına göre değerlendir
struct RefResult {
    ratio: f32,
    ref_mag: f32,
    fit: f32,
}

fn compare_to_ref(p: &PairData, neigh: &[&PairData]) -> RefResult {
    let ncell = p.grid.len();
    let mut su = Vec::with_capacity(neigh.len());
    let mut sv = Vec::with_capacity(neigh.len());
    let mut swt = Vec::with_capacity(neigh.len());
    let mut sd = Vec::with_capacity(neigh.len());
    let mut num = 0f64;
    let mut den = 0f64;
    let mut wsum = 0f64;
    let mut refs = Vec::with_capacity(ncell);
    for c in 0..ncell {
        su.clear();
        sv.clear();
        swt.clear();
        sd.clear();
        for q in neigh {
            let g = q.grid[c];
            su.push(g[0]);
            sv.push(g[1]);
            swt.push(g[2]);
        }
        let ru = median(&mut su);
        let rv = median(&mut sv);
        let rw = median(&mut swt);
        // Komşular bu hücrede kendi aralarında tutarlı mı? (ör. çerçeveden çıkan nesne,
        // tekrarlı desen) Tutarsız hücrenin referansı güvenilmez, bilgi taşımaz.
        for q in neigh {
            let g = q.grid[c];
            sd.push(((g[0] - ru).powi(2) + (g[1] - rv).powi(2)).sqrt());
        }
        let spread = median(&mut sd);
        let rm = (ru * ru + rv * rv).sqrt();
        let cons = 1.0 / (1.0 + (spread / (0.2 * rm + 0.3)).powi(2));
        let g = p.grid[c];
        let w = ((g[2] * rw).max(0.0).sqrt() * cons) as f64;
        num += w * (g[0] * ru + g[1] * rv) as f64;
        let rr = (ru * ru + rv * rv) as f64;
        den += w * rr;
        wsum += w;
        refs.push((ru, rv, w));
    }
    if den <= 1e-9 || wsum <= 1e-9 {
        return RefResult { ratio: 1.0, ref_mag: 0.0, fit: 1.0 };
    }
    let ref_mag = (den / wsum).sqrt() as f32;
    let tol = |rm: f32| 0.25 * rm + 0.35 * ref_mag.min(1.0).max(0.2);
    let dist = |c: usize, r: f32, ru: f32, rv: f32| -> f32 {
        let g = p.grid[c];
        ((g[0] - r * ru).powi(2) + (g[1] - r * rv).powi(2)).sqrt()
    };
    // Hücrenin önemi: hareketsiz hücreler orana bilgi taşımaz; hareketliler daha çok sayılır
    let importance = |rm: f32, w: f64| w * (0.15 + (rm / ref_mag.max(1e-3)).min(2.0)) as f64;
    // Belirli bir oranı destekleyen (onunla uyuşan) hücrelerin ağırlıklı payı
    let support = |r: f32| -> f64 {
        let mut inl = 0f64;
        let mut tot = 0f64;
        for (c, &(ru, rv, w)) in refs.iter().enumerate() {
            let rm = (ru * ru + rv * rv).sqrt();
            let imp = importance(rm, w);
            tot += imp;
            if dist(c, r, ru, rv) <= tol(rm * r.abs().max(1.0)) {
                inl += imp;
            }
        }
        if tot > 0.0 {
            inl / tot
        } else {
            0.0
        }
    };

    // Aday oranlar: en küçük kareler, hücre oranlarının ağırlıklı medyanı ve tam sayılar.
    // En çok hücrenin desteklediği aday seçilir (çok katmanlı/aykırı sahnelerde
    // ortalamanın iki kipin arasına düşmesini önler).
    let r_ls = (num / den) as f32;
    let mut cell_r: Vec<(f32, f64)> = Vec::new();
    for (c, &(ru, rv, w)) in refs.iter().enumerate() {
        let rr = ru * ru + rv * rv;
        let rm = rr.sqrt();
        if rm > 0.25 * ref_mag && w > 0.0 {
            let g = p.grid[c];
            cell_r.push(((g[0] * ru + g[1] * rv) / rr, w * rr as f64));
        }
    }
    let r_wmed = if cell_r.is_empty() {
        r_ls
    } else {
        cell_r.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        let half = cell_r.iter().map(|x| x.1).sum::<f64>() * 0.5;
        let mut acc = 0f64;
        let mut m = cell_r[cell_r.len() - 1].0;
        for &(r, w) in &cell_r {
            acc += w;
            if acc >= half {
                m = r;
                break;
            }
        }
        m
    };
    let mut best = r_ls;
    let mut best_s = support(r_ls);
    for cand in [r_wmed, 0.0, 1.0, 2.0, 3.0] {
        let s_ = support(cand);
        if s_ > best_s + 0.02 {
            best = cand;
            best_s = s_;
        }
    }
    // Seçilen kipten başlayarak sağlam (IRLS) iyileştirme; aykırı hücrelerin etkisi
    // uzaklıkla birlikte söner
    let mut r = best;
    for _ in 0..6 {
        let mut nn = 0f64;
        let mut dd = 0f64;
        for (c, &(ru, rv, w)) in refs.iter().enumerate() {
            let rm = (ru * ru + rv * rv).sqrt();
            let d = dist(c, r, ru, rv);
            let s_ = tol(rm * r.abs().max(1.0));
            let hub = if d <= s_ { 1.0 } else { (s_ / d).powi(2) };
            let ww = w * hub as f64;
            let g = p.grid[c];
            nn += ww * (g[0] * ru + g[1] * rv) as f64;
            dd += ww * (ru * ru + rv * rv) as f64;
        }
        if dd > 1e-9 {
            r = (nn / dd) as f32;
        }
    }
    let fit = (1.0 - support(r)) as f32;
    RefResult { ratio: r, ref_mag, fit }
}

/// Aynı çekim içindeki en yakın uygun komşular (her yandan en fazla `per_side`)
fn neighbors(k: usize, seg: &[i64], ok: &dyn Fn(usize) -> bool, per_side: usize, max_dist: usize) -> Vec<usize> {
    let n = seg.len();
    let mut out = Vec::new();
    let s = seg[k];
    let mut cnt = 0;
    let mut d = 1;
    while cnt < per_side && d <= max_dist && k >= d {
        let j = k - d;
        if seg[j] != s {
            break;
        }
        if ok(j) {
            out.push(j);
            cnt += 1;
        }
        d += 1;
    }
    cnt = 0;
    d = 1;
    while cnt < per_side && d <= max_dist && k + d < n {
        let j = k + d;
        if seg[j] != s {
            break;
        }
        if ok(j) {
            out.push(j);
            cnt += 1;
        }
        d += 1;
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Label {
    None,
    Dup(f32),
    Skip(u32, f32),
}

fn sat(x: f32) -> f32 {
    x.clamp(0.0, 1.0)
}

#[derive(Clone, Default)]
struct PairEval {
    m: PairMetrics,
    med_mad: f32,
    noise: f32,
}

/// Tek bir çiftin etiketi (ölçümlerden, verilen eşiklerle)
fn label_pair(e: &PairEval, th: &Thresholds) -> Label {
    let m = &e.m;
    if !m.valid || m.cut {
        return Label::None;
    }
    let (ratio, fit, ref_mag, mad_ratio, stability) = (m.ratio, m.fit, m.ref_mag, m.mad_ratio, m.stability);
    let (med_mad, noise, mad) = (e.med_mad, e.noise, m.mad);
    let moving = ref_mag >= th.min_motion;
    let c_mot = 0.6 + 0.4 * sat((ref_mag - th.min_motion) / th.min_motion.max(1e-3));
    let c_stab = 0.35 + 0.65 * (-(stability / 0.25).powi(2)).exp();

    // Çift kare (a): kare birebir aynı — fark gürültü tabanının da altında
    let identical = mad < 0.5 * noise && mad_ratio < 0.35 && med_mad >= 0.12;
    // Çift kare (b): yeniden üretilmiş ama hareket durmuş
    let stalled = moving && ratio < th.dup_ratio && mad_ratio < 0.8;
    let dup_mad = mad_ratio < th.dup_mad_ratio && med_mad >= 0.8;
    if identical || stalled || dup_mad {
        let ci = if identical {
            0.75 + 0.24 * sat((0.5 * noise - mad) / (0.5 * noise)) * sat((0.35 - mad_ratio) / 0.25)
        } else {
            0.0
        };
        let cm = if moving {
            sat(1.0 - ratio.max(0.0) / (th.dup_ratio * 1.4)) * (0.3 + 0.7 * sat((0.85 - mad_ratio) / 0.6)) * c_mot * c_stab
        } else {
            0.0
        };
        let cmad = sat((th.dup_mad_ratio * 1.3 - mad_ratio) / th.dup_mad_ratio) * sat((med_mad - 0.8) / 1.5 + 0.3) * c_stab;
        let conf = ci.max(cm).max(cmad);
        return Label::Dup(conf.min(0.99));
    }
    // Kare atlama
    // Kare farkı da komşulara göre belirgin sıçradıysa (hareket ikiye katlanınca beklenen),
    // birden çok bağımsız hareket içeren sahnelerde zayıf uyum (fit) affedilir.
    let mad_jump = sat((mad_ratio - 1.3) / 0.3);
    let fit_ok = fit < th.fit_max || (mad_jump > 0.3 && fit < 0.85);
    if moving && ratio >= th.skip_lo && ratio <= th.skip_hi && fit_ok {
        let k_int = ratio.round().clamp(2.0, 3.0);
        let d = (ratio - k_int).abs();
        let c_int = sat(1.0 - (d / 0.75).powi(2));
        let c_fit = sat((1.0 - fit - 0.3) / 0.45).max(0.8 * mad_jump);
        let c_mad = 0.5 + 0.5 * sat((mad_ratio - 1.05) / 0.45);
        // Yerel düzensizliğe göre ne kadar olağandışı? (titrek çekimlerde yanlış alarmı önler)
        let sigma_loc = (1.4826 * stability).max(0.04);
        let z = (ratio - 1.0) / sigma_loc;
        let c_z = sat((z - 2.5) / 4.5);
        let conf = c_int * c_fit * c_mad * c_mot * c_z;
        return Label::Skip(k_int as u32 - 1, conf.min(0.99));
    }
    Label::None
}

/// Düzenli desen için en kısa periyot (kare). Daha kısa aralıklarda rastgele dağılmış
/// olaylar da kolayca bir desene "uyar".
const MIN_PERIOD: f32 = 12.0;

/// Konumlardan düzenli bir periyot bulur: (periyot, faz, uyan olay sayısı)
pub(crate) fn find_period(pos: &[f32]) -> Option<(f32, f32, usize)> {
    let mut pos = pos.to_vec();
    pos.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    if pos.len() < 3 {
        return None;
    }
    // (periyot, faz, uyan, hata, puan)
    let mut best: Option<(f32, f32, usize, f32, f32)> = None;
    for w in pos.windows(2) {
        let d = w[1] - w[0];
        for div in 1..=3 {
            let p0 = d / div as f32;
            if p0 < MIN_PERIOD {
                continue;
            }
            for &anchor in &pos {
                let (mut per, mut phase) = (p0, anchor);
                let mut inl = 0usize;
                let mut err = f32::MAX;
                let mut slots = 1i64;
                for _ in 0..3 {
                    // en küçük kareler: x = phase + per * n
                    let (mut sn, mut sx, mut snn, mut snx, mut c) = (0f64, 0f64, 0f64, 0f64, 0f64);
                    let mut e2 = 0f64;
                    let (mut nmin, mut nmax) = (i64::MAX, i64::MIN);
                    for &x in &pos {
                        let nf = ((x - phase) / per).round();
                        let r = x - (phase + per * nf);
                        if r.abs() <= 1.5 {
                            sn += nf as f64;
                            sx += x as f64;
                            snn += (nf * nf) as f64;
                            snx += (nf * x) as f64;
                            c += 1.0;
                            e2 += (r * r) as f64;
                            nmin = nmin.min(nf as i64);
                            nmax = nmax.max(nf as i64);
                        }
                    }
                    inl = c as usize;
                    err = if c > 0.0 { (e2 / c).sqrt() as f32 } else { f32::MAX };
                    slots = if c > 0.0 { nmax - nmin + 1 } else { 1 };
                    let det = c * snn - sn * sn;
                    if c >= 2.0 && det.abs() > 1e-6 {
                        let pn = ((c * snx - sn * sx) / det) as f32;
                        let ph = ((sx - pn as f64 * sn) / c) as f32;
                        if pn >= MIN_PERIOD {
                            per = pn;
                            phase = ph;
                        }
                    }
                }
                // Puan: uyan olay sayısı × desenin doluluğu (yarım periyot gibi alt katlar
                // boş yuvalarla cezalandırılır)
                let fill = inl as f32 / slots.max(1) as f32;
                let score = inl as f32 * fill;
                let better = match best {
                    None => true,
                    Some((_, _, _, be, bs)) => score > bs + 1e-3 || ((score - bs).abs() <= 1e-3 && err < be),
                };
                if better {
                    best = Some((per, phase, inl, err, score));
                }
            }
        }
    }
    let (per, phase, inl, err, score) = best?;
    let fill = score / inl.max(1) as f32;
    if inl >= 3 && inl as f32 >= 0.6 * pos.len() as f32 && fill >= 0.5 && err <= 1.0 {
        Some((per, phase, inl))
    } else {
        None
    }
}

fn apply_periodic_prior(evals: &[PairEval], th: &Thresholds, labels: &mut [Label], periodic: &mut [Option<f32>]) {
    let n = labels.len();
    let relaxed = th.relaxed();
    for want_skip in [true, false] {
        let hits: Vec<usize> = labels
            .iter()
            .enumerate()
            .filter_map(|(k, l)| match *l {
                Label::Skip(_, c) if want_skip && c >= th.enable_conf => Some(k),
                Label::Dup(c) if !want_skip && c >= th.enable_conf => Some(k),
                _ => None,
            })
            .collect();
        // art arda gelen çiftler tek olay sayılır
        let mut strong: Vec<f32> = Vec::new();
        for (i, &k) in hits.iter().enumerate() {
            if i == 0 || hits[i - 1] + 1 != k {
                strong.push(k as f32);
            }
        }
        let Some((per, phase, inl)) = find_period(&strong) else { continue };
        if std::env::var("FF_DEBUG").is_ok() {
            eprintln!("periyot ({}): {per:.2} faz {phase:.2} uyan {inl}/{} {:?}", if want_skip { "atlama" } else { "çift" }, strong.len(), strong);
        }
        // Desenin gücü: kaç olay uyuyor ve hepsi mi uyuyor
        let strength = (inl as f32 / strong.len() as f32) * sat((inl as f32 - 2.0) / 3.0);
        let n0 = (-phase / per).floor() as i64 - 1;
        let n1 = ((n as f32 - phase) / per).ceil() as i64 + 1;
        for nn in n0..=n1 {
            let x = phase + per * nn as f32;
            let lo = (x - 1.6).ceil().max(0.0) as usize;
            let hi = (x + 1.6).floor().min(n as f32 - 1.0);
            if hi < 0.0 || lo as f32 > hi {
                continue;
            }
            let hi = hi as usize;
            // Bu noktada aynı türden en iyi aday (normal ya da gevşek eşiklerle)
            let mut best: Option<(usize, Label, f32)> = None;
            for k in lo..=hi {
                let cand = match (labels[k], want_skip) {
                    (Label::Skip(..), true) | (Label::Dup(_), false) => labels[k],
                    (Label::None, _) => label_pair(&evals[k], &relaxed),
                    _ => Label::None,
                };
                let c = match (cand, want_skip) {
                    (Label::Skip(_, c), true) => c,
                    (Label::Dup(c), false) => c,
                    _ => continue,
                };
                if best.map(|b| c > b.2).unwrap_or(true) {
                    best = Some((k, cand, c));
                }
            }
            let Some((k, cand, c)) = best else { continue };
            // kanıt hiç yoksa uydurma: gevşek eşikte bile çok zayıfsa dokunma
            if c < 0.12 {
                continue;
            }
            let boosted = (1.0 - (1.0 - c) * (1.0 - 0.5 * strength)).min(0.99);
            labels[k] = match cand {
                Label::Skip(m, _) => Label::Skip(m, boosted.max(c)),
                Label::Dup(_) => Label::Dup(boosted.max(c)),
                Label::None => Label::None,
            };
            periodic[k] = Some(per);
        }
    }
}

/// Kadans takibinde bir çiftin "tekrar" benzerliği (küçük = daha çok tekrar).
/// Gevşek eşik: hareket komşulara göre çok az ve kare farkı belirgin düşük.
fn cadence_dup_score(e: &PairEval, l: Label) -> Option<f32> {
    let m = &e.m;
    if !m.valid || m.cut {
        return None;
    }
    if matches!(l, Label::Dup(_)) {
        return Some(m.ratio.abs() * 0.5 + 0.25 * m.mad_ratio);
    }
    if matches!(l, Label::Skip(..)) {
        return None;
    }
    (m.ratio.abs() < 0.56 && m.mad_ratio < 0.8).then(|| m.ratio.abs() + 0.5 * m.mad_ratio)
}

/// Kısa periyotlu kadans: bazı videolarda (ör. üretimin 4 karelik parçalarında) her
/// P karede bir kare eksik ve yerinde bir önceki kare tekrar edilmiştir; hemen ardından
/// (ya da birkaç kare sonra) hareket iki kat sıçrar. Hareket küçük olduğunda tek tek
/// tespitler zayıf kalır; güçlü tespitlerden kadans bulunursa:
///  - kadansın her yuvasındaki tekrar (gevşek eşikle) işaretlenir,
///  - tekrarların çoğunun ardından sıçrama varsa her tekrara sıçraması eşlenir
///    (kare değişimi ya da tekrar + kısa süre sonra atlama: süre değişmez).
fn apply_cadence(evals: &[PairEval], seg: &[i64], th: &Thresholds, labels: &mut [Label], periodic: &mut [Option<f32>]) {
    let n = labels.len();
    let strong: Vec<usize> = labels
        .iter()
        .enumerate()
        .filter_map(|(k, l)| match *l {
            Label::Dup(c) if c >= th.show_conf => Some(k),
            _ => None,
        })
        .collect();
    if strong.len() < 5 {
        return;
    }
    // periyot: ardışık güçlü tekrarlar arasında tam P olanların sayısı en çok olan
    let mut best: Option<(usize, usize)> = None;
    for p in 2..=8usize {
        let adj = strong.windows(2).filter(|w| w[1] - w[0] == p).count();
        if best.map(|b| adj > b.1).unwrap_or(true) {
            best = Some((p, adj));
        }
    }
    let Some((p, adj)) = best else { return };
    if adj < 4 || (adj as f32) < 0.5 * (strong.len() - 1) as f32 {
        return;
    }
    let debug = std::env::var("FF_DEBUG").is_ok();
    // tohumlar: kadansa uyan güçlü tekrarlar
    let seeds: Vec<usize> = strong
        .iter()
        .copied()
        .filter(|&k| strong.binary_search(&(k + p)).is_ok() || (k >= p && strong.binary_search(&(k - p)).is_ok()))
        .collect();
    let pick = |h: usize, fwd: bool, mult: usize, labels: &[Label]| -> Option<usize> {
        let mut bestc: Option<(usize, f32)> = None;
        for off in [0i64, -1, 1] {
            let d = (mult * p) as i64 + off;
            let k = if fwd { h as i64 + d } else { h as i64 - d };
            if k < 0 || k as usize >= n {
                continue;
            }
            let k = k as usize;
            if seg[k] != seg[h] {
                continue;
            }
            if let Some(sc) = cadence_dup_score(&evals[k], labels[k]) {
                let sc = sc + 0.05 * off.unsigned_abs() as f32;
                if bestc.map(|b| sc < b.1).unwrap_or(true) {
                    bestc = Some((k, sc));
                }
            }
        }
        bestc.map(|b| b.0)
    };
    let mut cad = vec![false; n];
    for &s0 in &seeds {
        if cad[s0] {
            continue;
        }
        cad[s0] = true;
        for fwd in [true, false] {
            let mut h = s0;
            loop {
                let next = pick(h, fwd, 1, labels).or_else(|| pick(h, fwd, 2, labels));
                match next {
                    Some(k) if !cad[k] => {
                        cad[k] = true;
                        h = k;
                    }
                    _ => break,
                }
            }
        }
    }
    let slots: Vec<usize> = (0..n).filter(|&k| cad[k]).collect();
    if slots.len() < 5 {
        return;
    }
    // kadans yuvasına bitişik zayıf "tekrar"lar (doğal yavaşlama) kadansı bölmesin
    for &s in &slots {
        for k in [s.wrapping_sub(2), s.wrapping_sub(1), s + 1, s + 2] {
            if k < n && !cad[k] {
                if let Label::Dup(c) = labels[k] {
                    if c < th.enable_conf {
                        labels[k] = Label::None;
                    }
                }
            }
        }
    }
    // her tekrarın sıçraması: sonraki yuvaya kadar en büyük hareket oranı. Belirgin
    // sıçramaların tekrara göre en sık konumu (çoğunlukla hemen sonrası) önceliklidir.
    let usable = |k: usize, s: usize, labels: &[Label]| {
        let m = &evals[k].m;
        m.valid && !m.cut && seg[k] == seg[s] && !matches!(labels[k], Label::Dup(_))
    };
    let mut off_count = vec![0usize; p.max(2)];
    for (i, &s) in slots.iter().enumerate() {
        let lim = slots.get(i + 1).copied().unwrap_or(n).min(s + p);
        for k in s + 1..lim {
            if usable(k, s, labels) && evals[k].m.ratio >= 1.6 && evals[k].m.mad_ratio >= 1.1 {
                off_count[k - s] += 1;
            }
        }
    }
    let mode_off = (1..off_count.len()).max_by_key(|&o| (off_count[o], std::cmp::Reverse(o))).unwrap_or(1);
    let mut jumps: Vec<Option<usize>> = Vec::with_capacity(slots.len());
    for (i, &s) in slots.iter().enumerate() {
        let lim = slots.get(i + 1).copied().unwrap_or(n).min(s + p);
        let km = s + mode_off;
        if km < lim && usable(km, s, labels) && evals[km].m.ratio >= 1.2 && evals[km].m.mad_ratio >= 0.9 {
            jumps.push(Some(km));
            continue;
        }
        let mut bj: Option<(usize, f32)> = None;
        for k in s + 1..lim {
            let m = &evals[k].m;
            if !usable(k, s, labels) {
                continue;
            }
            if m.ratio >= 1.35 && m.mad_ratio >= 0.9 && bj.map(|b| m.ratio > b.1).unwrap_or(true) {
                bj = Some((k, m.ratio));
            }
        }
        jumps.push(bj.map(|b| b.0));
    }
    let with_jump = jumps.iter().filter(|j| j.is_some()).count();
    let dropout = with_jump as f32 >= 0.5 * slots.len() as f32;
    if debug {
        eprintln!(
            "kadans: periyot {p}, {} yuva, {} sıçramalı, sıçrama tekrardan {mode_off} sonra ({})",
            slots.len(),
            with_jump,
            if dropout { "eksik kare kadansı" } else { "tekrar kadansı" }
        );
    }
    let conf = th.enable_conf.max(0.7);
    for (i, &s) in slots.iter().enumerate() {
        labels[s] = match labels[s] {
            Label::Dup(c) => Label::Dup(c.max(conf)),
            _ => Label::Dup(conf),
        };
        periodic[s] = Some(p as f32);
        if !dropout {
            continue;
        }
        // sıçrama bulunamadıysa kadansın gereği en sık konum
        let j = jumps[i].or_else(|| {
            let k = s + mode_off;
            (k < n && usable(k, s, labels)).then_some(k)
        });
        if let Some(j) = j {
            let c = match labels[j] {
                Label::Skip(_, c) => c.max(conf),
                _ => conf,
            };
            labels[j] = Label::Skip(1, c);
            periodic[j] = Some(p as f32);
        }
    }
}

/// Ölçümlerden olayları çıkarır
pub fn classify(pairs: &[PairData], th: &Thresholds) -> (Vec<PairMetrics>, Vec<Event>) {
    let n = pairs.len();
    let mut metrics = vec![PairMetrics::default(); n];
    if n == 0 {
        return (metrics, vec![]);
    }

    // 1) Sahne kesmeleri
    let mut cut = vec![false; n];
    for k in 0..n {
        let lo = k.saturating_sub(5);
        let hi = (k + 5).min(n - 1);
        let mut rs: Vec<f32> = (lo..=hi).filter(|&j| j != k).map(|j| pairs[j].residual).collect();
        let mut ms: Vec<f32> = (lo..=hi).filter(|&j| j != k).map(|j| pairs[j].mad).collect();
        let mr = median(&mut rs);
        let mm = median(&mut ms);
        let p = &pairs[k];
        cut[k] = (p.residual > (4.0 * mr).max(9.0) && p.mad > 2.5 * mm.max(0.5)) || p.residual > 30.0;
    }
    let mut seg = vec![0i64; n];
    let mut s = 0i64;
    for k in 0..n {
        if cut[k] {
            seg[k] = -1 - k as i64; // kesme çiftleri kendi başına
            s += 1;
        } else {
            seg[k] = s;
        }
    }

    // 2) Birinci geçiş: tüm komşularla
    let r1: Vec<f32> = (0..n)
        .into_par_iter()
        .map(|k| {
            if cut[k] {
                return 1.0;
            }
            let nb = neighbors(k, &seg, &|j| !cut[j], 3, 3);
            if nb.len() < 2 {
                return 1.0;
            }
            let refs: Vec<&PairData> = nb.iter().map(|&j| &pairs[j]).collect();
            compare_to_ref(&pairs[k], &refs).ratio
        })
        .collect();
    let mad_ratio1: Vec<f32> = (0..n)
        .map(|k| {
            let nb = neighbors(k, &seg, &|j| !cut[j], 3, 3);
            let mut ms: Vec<f32> = nb.iter().map(|&j| pairs[j].mad).collect();
            let m = median(&mut ms);
            if m > 1e-3 {
                pairs[k].mad / m
            } else {
                1.0
            }
        })
        .collect();
    let flagged: Vec<bool> = (0..n)
        .map(|k| cut[k] || r1[k] < 0.55 || r1[k] > 1.45 || mad_ratio1[k] < 0.4)
        .collect();

    // 3) İkinci geçiş: aykırı komşular dışarıda
    let evals: Vec<PairEval> = (0..n)
        .into_par_iter()
        .map(|k| {
            let p = &pairs[k];
            let mut m = PairMetrics {
                ratio: 1.0,
                mad: p.mad,
                residual: p.residual,
                cut: cut[k],
                ..Default::default()
            };
            let none = |m: PairMetrics| PairEval { m, ..Default::default() };
            if cut[k] {
                return none(m);
            }
            let mut nb = neighbors(k, &seg, &|j| !flagged[j], 3, 8);
            if nb.len() < 2 {
                nb = neighbors(k, &seg, &|j| !cut[j], 3, 3);
            }
            if nb.len() < 2 {
                return none(m);
            }
            let refs: Vec<&PairData> = nb.iter().map(|&j| &pairs[j]).collect();
            let rr = compare_to_ref(p, &refs);
            if std::env::var("FF_DEBUG_PAIR").ok().and_then(|v| v.parse::<usize>().ok()) == Some(k) {
                eprintln!("pair {k} nb {:?} ratio {} fit {} refmag {}", nb, rr.ratio, rr.fit, rr.ref_mag);
                for (c, g) in p.grid.iter().enumerate() {
                    let mut su: Vec<f32> = refs.iter().map(|q| q.grid[c][0]).collect();
                    let mut sv: Vec<f32> = refs.iter().map(|q| q.grid[c][1]).collect();
                    let mut sw: Vec<f32> = refs.iter().map(|q| q.grid[c][2]).collect();
                    eprintln!("C {c} {} {} {} {} {} {}", g[0], g[1], g[2], median(&mut su), median(&mut sv), median(&mut sw));
                }
            }
            let mut ms: Vec<f32> = nb.iter().map(|&j| pairs[j].mad).collect();
            let med_mad = median(&mut ms);
            let mad_ratio = if med_mad > 1e-3 { p.mad / med_mad } else { 1.0 };
            let mut dev: Vec<f32> = nb.iter().map(|&j| (r1[j] - 1.0).abs()).collect();
            let stability = median(&mut dev);
            // Gürültü tabanı: komşu çiftlerde hareket telafisinden sonra kalan fark
            let mut rs: Vec<f32> = nb.iter().map(|&j| pairs[j].residual).collect();
            let noise = median(&mut rs).max(0.02);
            m.ratio = rr.ratio;
            m.ref_mag = rr.ref_mag;
            m.fit = rr.fit;
            m.mad_ratio = mad_ratio;
            m.stability = stability;
            m.valid = true;
            PairEval { m, med_mad, noise }
        })
        .collect();

    let mut labels: Vec<Label> = evals.iter().map(|e| label_pair(e, th)).collect();
    for (k, e) in evals.iter().enumerate() {
        metrics[k] = e.m.clone();
    }
    if std::env::var("FF_DEBUG_METRICS").is_ok() {
        for (k, e) in evals.iter().enumerate() {
            eprintln!(
                "M {k:4} mad {:.3} med {:.3} madr {:.2} ratio {:.2} refmag {:.3} fit {:.2} noise {:.3} {:?}",
                e.m.mad, e.med_mad, e.m.mad_ratio, e.m.ratio, e.m.ref_mag, e.m.fit, e.noise, labels[k]
            );
        }
    }

    // 3b) Düzenli hata deseni: yapay zekâ videolarında hatalar çoğu zaman üretim
    // parçalarının sınırında, sabit aralıklarla tekrar eder. Güçlü tespitlerden bir
    // periyot bulunursa desenin beklediği noktalardaki zayıf adaylar güçlendirilir.
    let mut periodic = vec![None::<f32>; n];
    apply_periodic_prior(&evals, th, &mut labels, &mut periodic);
    // 3c) Kısa periyotlu kadans (ör. her 4 karede bir eksik kare)
    apply_cadence(&evals, &seg, th, &mut labels, &mut periodic);

    // 4) Olayları oluştur
    let mut events: Vec<Event> = Vec::new();
    let mut used = vec![false; n];
    let mut k = 0;
    while k < n {
        match labels[k] {
            Label::Dup(_) if !used[k] => {
                let mut end = k;
                let mut cmin = f32::MAX;
                while end < n {
                    if let Label::Dup(c) = labels[end] {
                        cmin = cmin.min(c);
                        end += 1;
                    } else {
                        break;
                    }
                }
                let run = (k..end).collect::<Vec<_>>();
                let ndup = run.len() as u32;
                for &j in &run {
                    used[j] = true;
                }
                // Hemen sonrası ya da öncesi sıçrama mı?
                let after = if end < n { Some(end) } else { None };
                let before = if k > 0 { Some(k - 1) } else { None };
                let mut sub: Option<(usize, u32, f32)> = None;
                for cand in [after, before].into_iter().flatten() {
                    if used[cand] {
                        continue;
                    }
                    if let Label::Skip(miss, c) = labels[cand] {
                        if c >= th.show_conf {
                            sub = Some((cand, miss, c));
                            break;
                        }
                    }
                }
                let mut pairs_v: Vec<(usize, u32)> = run.iter().map(|&j| (j, 0)).collect();
                if let Some((j, miss, c)) = sub {
                    used[j] = true;
                    pairs_v.push((j, miss + 1));
                    pairs_v.sort();
                    events.push(Event {
                        id: 0,
                        kind: EventKind::Substitution,
                        frame: k + 1,
                        pairs: pairs_v,
                        dup_count: ndup,
                        missing: miss,
                        ratio: metrics[j].ratio,
                        confidence: cmin.max(0.5 * (cmin + c)).min(0.99),
                        enabled: false,
                        action: FixAction::Replace,
                        period: periodic[j].or(periodic[k]),
                    });
                } else {
                    events.push(Event {
                        id: 0,
                        kind: EventKind::Duplicate,
                        frame: k + 1,
                        pairs: pairs_v,
                        dup_count: ndup,
                        missing: 0,
                        ratio: metrics[k].ratio,
                        confidence: cmin,
                        enabled: false,
                        action: FixAction::Drop,
                        period: periodic[k],
                    });
                }
                k = end;
            }
            Label::Skip(miss, c) if !used[k] => {
                // Hemen ardından çift kare geliyorsa bir sonraki turda birleşir
                if k + 1 < n && matches!(labels[k + 1], Label::Dup(_)) && c >= th.show_conf {
                    k += 1;
                    continue;
                }
                used[k] = true;
                events.push(Event {
                    id: 0,
                    kind: EventKind::Skip,
                    frame: k + 1,
                    pairs: vec![(k, miss + 1)],
                    dup_count: 0,
                    missing: miss,
                    ratio: metrics[k].ratio,
                    confidence: c,
                    enabled: false,
                    action: FixAction::Insert,
                    period: periodic[k],
                });
                k += 1;
            }
            _ => k += 1,
        }
    }
    events.retain(|e| e.confidence >= th.show_conf);
    events.sort_by_key(|e| e.frame);
    for (i, e) in events.iter_mut().enumerate() {
        e.id = i + 1;
        e.enabled = e.confidence >= th.enable_conf;
    }
    (metrics, events)
}

pub struct Progress<'a> {
    pub cb: &'a (dyn Fn(f32, &str) + Sync),
    pub cancel: &'a AtomicBool,
}

/// Tüm analiz: videoyu okur, ölçer, sınıflandırır.
pub fn analyze(path: &Path, config: &AnalysisConfig, prog: &Progress) -> Result<Analysis> {
    let t0 = std::time::Instant::now();
    let info = probe(path)?;
    let mut reader = AnalysisReader::open(&info, config.max_dim)?;
    let (aw, ah) = (reader.width, reader.height);
    let (tw, th) = Thumbs::dims_for(aw, ah);
    let mut thumbs = Thumbs { w: tw, h: th, data: Vec::new() };
    let dis = analysis_dis_params();
    let batch = (rayon::current_num_threads() * 2).max(8);
    let mut frames: Vec<ImageF> = Vec::with_capacity(batch + 1);
    let mut pairs: Vec<PairData> = Vec::new();
    let est = info.frame_count_estimate.max(1);
    (prog.cb)(0.0, "Kareler okunuyor…");

    let process = |frames: &[ImageF], pairs: &mut Vec<PairData>| {
        let res: Vec<PairData> = (0..frames.len().saturating_sub(1))
            .into_par_iter()
            .map(|i| pair_data(&frames[i], &frames[i + 1], &dis))
            .collect();
        pairs.extend(res);
    };

    let mut count = 0usize;
    loop {
        if prog.cancel.load(Ordering::Relaxed) {
            reader.kill();
            bail!("İptal edildi");
        }
        let Some(raw) = reader.next_frame()? else { break };
        let img = ImageF::from_u8(aw, ah, &raw);
        thumbs.data.push(thumbs.make(&img));
        frames.push(img);
        count += 1;
        if frames.len() == batch + 1 {
            process(&frames, &mut pairs);
            let last = frames.pop().unwrap();
            frames.clear();
            frames.push(last);
            let f = (count as f32 / est as f32).min(0.99);
            (prog.cb)(f * 0.97, &format!("Hareket ölçülüyor… {count} kare"));
        }
    }
    if frames.len() > 1 {
        process(&frames, &mut pairs);
    }
    let pts = reader.finish();
    if count < 3 {
        bail!("Video çok kısa ({count} kare)");
    }
    (prog.cb)(0.98, "Sorunlar sınıflandırılıyor…");
    let th_ = config.sensitivity.thresholds();
    let (metrics, events) = classify(&pairs, &th_);
    (prog.cb)(1.0, "Analiz tamamlandı");
    Ok(Analysis {
        info,
        config: config.clone(),
        frame_count: count,
        pts,
        analysis_w: aw,
        analysis_h: ah,
        thumbs,
        pairs,
        metrics,
        events,
        elapsed_sec: t0.elapsed().as_secs_f64(),
    })
}

#[cfg(test)]
mod tests {
    use super::find_period;

    #[test]
    fn period_regular() {
        let (p, _, inl) = find_period(&[8.0, 29.0, 49.0, 69.0, 90.0]).unwrap();
        assert!((p - 20.4).abs() < 0.3, "{p}");
        assert_eq!(inl, 5);
        // bir olay eksik, biri yerinde değil
        let (p, _, inl) = find_period(&[23.0, 47.0, 95.0, 119.0, 143.0, 60.0]).unwrap();
        assert!((p - 24.0).abs() < 0.2, "{p}");
        assert_eq!(inl, 5);
    }

    #[test]
    fn period_rejects_random() {
        assert!(find_period(&[23.0, 32.0, 63.0, 87.0, 109.0, 112.0, 118.0]).is_none());
        assert!(find_period(&[10.0, 40.0]).is_none());
    }
}
