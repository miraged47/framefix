//! Düzeltme planı: "içerik zaman çizgisi" modeli.
//!
//! Her kaynak kareye bir içerik konumu c(j) atanır. Normalde ardışık kareler
//! arasında adım 1'dir; etkin bir çift kare olayında adım 0, k karelik atlamada
//! k+1 olur. Çıktı, bu çizginin tamsayı konumlarından örneklenir:
//!  - aynı konumdaki ikinci kare (kopya) düşer,
//!  - boş kalan konumlar için ara kare üretilir,
//!  - kopya + sıçrama birlikteyse kopya ara kareyle değiştirilmiş olur.
//! "Yumuşat" seçilen olaylarda, çevredeki pencere içinde çıktı kare sayısı
//! korunur ve konumlar pencereye eşit aralıkla yayılır.
//!
//! **Süreyi koru** modunda çıktı kare sayısı kaynakla aynıdır:
//!  - Süreyi değiştiren olaylar (çift kare −1, atlama +1, …) yakın komşularıyla
//!    dengelenebiliyorsa (ör. çift kareden birkaç kare sonra gelen atlama) oldukları
//!    gibi uygulanır: kopya atılır, aradaki kareler bir kare kayar, atlamaya tek bir
//!    ara kare eklenir. Toplam değişim sıfırdır.
//!  - Dengelenemeyen olaylar, çevresindeki kısa bir pencereye yayılır (hareket o
//!    pencerede biraz yavaşlar ya da hızlanır).

use crate::analyze::{Event, EventKind, FixAction};
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub enum OutFrame {
    /// Kaynak kare olduğu gibi
    Src(usize),
    /// a ile b kaynak kareleri arasında t (0..1) anında üretilen ara kare
    Interp { a: usize, b: usize, t: f32 },
}

impl OutFrame {
    pub fn min_src(&self) -> usize {
        match *self {
            OutFrame::Src(j) => j,
            OutFrame::Interp { a, .. } => a,
        }
    }
    pub fn max_src(&self) -> usize {
        match *self {
            OutFrame::Src(j) => j,
            OutFrame::Interp { b, .. } => b,
        }
    }
    pub fn is_interp(&self) -> bool {
        matches!(self, OutFrame::Interp { .. })
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct SmoothWindow {
    /// Pencerenin ilk ve son kaynak karesi (dahil)
    pub start: usize,
    pub end: usize,
    pub event_ids: Vec<usize>,
}

/// Süreyi koru modunda birbirini dengeleyen olaylar (ör. çift kare + yakındaki atlama)
#[derive(Clone, Debug, Serialize)]
pub struct BalancedGroup {
    /// Grubun ilk ve son kaynak karesi (dahil)
    pub start: usize,
    pub end: usize,
    pub event_ids: Vec<usize>,
}

/// Plan seçenekleri
#[derive(Clone, Copy, Debug)]
pub struct PlanOptions {
    /// Yumuşatma penceresinin olayın iki yanındaki en az kare sayısı
    pub smooth_half: usize,
    /// Süreyi koru: çıktı kare sayısı kaynakla aynı kalır
    pub keep_duration: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Plan {
    pub source_count: usize,
    pub frames: Vec<OutFrame>,
    pub windows: Vec<SmoothWindow>,
    /// Kaynak karelerin içerik konumları
    pub content: Vec<u32>,
    /// Sahne kesmesi olan çiftler (sıralı)
    pub cut_pairs: Vec<usize>,
    /// Süreyi koru modunda üretildi
    #[serde(default)]
    pub keep_duration: bool,
    /// Süreyi koru modunda birbirini dengeleyen olay grupları
    #[serde(default)]
    pub groups: Vec<BalancedGroup>,
}

impl Plan {
    pub fn output_count(&self) -> usize {
        self.frames.len()
    }
    pub fn net_change(&self) -> i64 {
        self.frames.len() as i64 - self.source_count as i64
    }
    pub fn interp_count(&self) -> usize {
        self.frames.iter().filter(|f| f.is_interp()).count()
    }
    /// Kaynak aralığına [lo, hi] tamamen düşen çıktı karelerinin indeks aralığı
    pub fn output_range_for(&self, lo: usize, hi: usize) -> std::ops::Range<usize> {
        let s = self.frames.partition_point(|f| f.min_src() < lo);
        let e = self.frames.partition_point(|f| f.max_src() <= hi);
        s..e.max(s)
    }
    fn is_cut(&self, pair: usize) -> bool {
        self.cut_pairs.binary_search(&pair).is_ok()
    }

    /// a ile b arası ara kare için komşu kareler: (a-1, oran), (b+1, oran).
    /// Oran = içerik adımı(a→b) / komşu çiftin içerik adımı.
    pub fn neighbors_for(&self, a: usize, b: usize) -> (Option<(usize, f32)>, Option<(usize, f32)>) {
        let c = &self.content;
        if b >= c.len() || a >= b {
            return (None, None);
        }
        let step = c[b] as f32 - c[a] as f32;
        if step <= 0.0 {
            return (None, None);
        }
        let prev = if a >= 1 && !self.is_cut(a - 1) && c[a] > c[a - 1] {
            Some((a - 1, step / (c[a] - c[a - 1]) as f32))
        } else {
            None
        };
        let next = if b + 1 < c.len() && !self.is_cut(b) && c[b + 1] > c[b] {
            Some((b + 1, step / (c[b + 1] - c[b]) as f32))
        } else {
            None
        };
        (prev, next)
    }

    /// Bir olayın kapsadığı yumuşatma penceresi (varsa)
    pub fn window_of(&self, event_id: usize) -> Option<&SmoothWindow> {
        self.windows.iter().find(|w| w.event_ids.contains(&event_id))
    }

    /// Süreyi koru modunda olayın dengelendiği grup (varsa)
    pub fn group_of(&self, event_id: usize) -> Option<&BalancedGroup> {
        self.groups.iter().find(|g| g.event_ids.contains(&event_id))
    }

    /// Penceredeki hareket hızı değişimi (ör. -0.11: %11 yavaş, +0.11: %11 hızlı)
    pub fn window_rate(&self, w: &SmoothWindow) -> f64 {
        if w.end <= w.start || w.end >= self.content.len() {
            return 0.0;
        }
        let span = (w.end - w.start) as f64;
        (self.content[w.end] as f64 - self.content[w.start] as f64 - span) / span
    }

    /// Çıktı, kaynakla aynı sayıda kare mi (süre aynı)
    pub fn duration_kept(&self) -> bool {
        self.frames.len() == self.source_count
    }
}

/// Olayların etkin olanlarından çıktı planını üretir.
/// `cut_pairs`: sahne kesmesi olan çift indeksleri (pencereler kesmeyi aşmaz)
pub fn build_plan(n: usize, events: &[Event], cut_pairs: &[usize], smooth_half: usize) -> Plan {
    build_plan_opts(n, events, cut_pairs, PlanOptions { smooth_half, keep_duration: false })
}

/// Süreyi koru modunda iki olay arasındaki en büyük boşluk (kare)
const PAIR_GAP: usize = 8;
/// Süreyi koru modunda bir grubun en büyük uzunluğu (kare)
const PAIR_SPAN: usize = 12;
/// Grup içinde görüntünün kaynağa göre en fazla kayması (kare)
const PAIR_MAX_SHIFT: i64 = 2;
/// Yumuşatma penceresinde hedeflenen en büyük hız değişimi
const KEEP_MAX_RATE: f64 = 0.12;

/// Olayın süreye etkisi (kare): çift kare −1, atlama +1 …
pub fn net_delta(e: &Event) -> i64 {
    e.pairs.iter().map(|&(_, s)| s as i64 - 1).sum()
}

pub fn build_plan_opts(n: usize, events: &[Event], cut_pairs: &[usize], opts: PlanOptions) -> Plan {
    if n == 0 {
        return Plan { keep_duration: opts.keep_duration, ..Default::default() };
    }
    let c = content_positions(n, events);
    let mut cuts = cut_pairs.to_vec();
    cuts.sort_unstable();
    if !opts.keep_duration {
        let windows = legacy_windows(n, events, &cuts, opts.smooth_half);
        let frames = frames_from(&c, &windows, n);
        return Plan { source_count: n, frames, windows, content: c, cut_pairs: cuts, keep_duration: false, groups: vec![] };
    }
    for allow_groups in [true, false] {
        let (windows, groups) = keep_windows(n, events, &cuts, opts.smooth_half, allow_groups);
        let frames = frames_from(&c, &windows, n);
        let plan = Plan { source_count: n, frames, windows, content: c.clone(), cut_pairs: cuts.clone(), keep_duration: true, groups };
        if plan.duration_kept() || !allow_groups {
            return plan;
        }
    }
    unreachable!()
}

/// Kaynak karelerin içerik konumları
fn content_positions(n: usize, events: &[Event]) -> Vec<u32> {
    let mut steps = vec![1u32; n.saturating_sub(1)];
    // Elle eklenenler en son uygulanır: aynı çiftlere dokunan otomatik tespitin önüne geçer
    let manual_last = events.iter().filter(|e| e.enabled && e.kind != EventKind::Manual).chain(
        events.iter().filter(|e| e.enabled && e.kind == EventKind::Manual),
    );
    for e in manual_last {
        for &(k, s) in &e.pairs {
            if k < steps.len() {
                steps[k] = s;
            }
        }
    }
    let mut c = vec![0u32; n];
    for j in 1..n {
        c[j] = c[j - 1] + steps[j - 1];
    }
    c
}

fn merge_windows(mut wins: Vec<SmoothWindow>) -> Vec<SmoothWindow> {
    wins.sort_by_key(|w| w.start);
    let mut merged: Vec<SmoothWindow> = Vec::new();
    for w in wins {
        if let Some(last) = merged.last_mut() {
            if w.start <= last.end {
                last.end = last.end.max(w.end);
                last.event_ids.extend(w.event_ids);
                continue;
            }
        }
        merged.push(w);
    }
    merged
}

/// "Yumuşat" seçilen olayların pencereleri (süre serbest mod)
fn legacy_windows(n: usize, events: &[Event], cut_pairs: &[usize], smooth_half: usize) -> Vec<SmoothWindow> {
    let mut wins: Vec<SmoothWindow> = Vec::new();
    for e in events.iter().filter(|e| e.enabled && e.action == FixAction::Smooth) {
        let fp = e.first_pair();
        let lp = e.last_pair();
        let mut lo = fp.saturating_sub(smooth_half);
        let mut hi = (lp + 1 + smooth_half).min(n - 1);
        for &k in cut_pairs {
            if k < fp && k + 1 > lo {
                lo = k + 1;
            }
            if k > lp && k < hi {
                hi = k;
            }
        }
        if hi > lo {
            wins.push(SmoothWindow { start: lo, end: hi, event_ids: vec![e.id] });
        }
    }
    merge_windows(wins)
}

/// Kaynak kareler [fp, lp+1] aralığını içeren sahnenin sınırları
fn shot_bounds(n: usize, fp: usize, lp: usize, cuts: &[usize]) -> (usize, usize) {
    let mut lo = 0;
    let mut hi = n - 1;
    for &k in cuts {
        if k < fp {
            lo = lo.max(k + 1);
        }
        if k > lp {
            hi = hi.min(k);
        }
    }
    (lo, hi)
}

/// Süreyi koru: |delta| karelik hatayı yayacak pencere
fn keep_window(n: usize, fp: usize, lp: usize, delta_abs: i64, half: usize, cuts: &[usize]) -> Option<(usize, usize)> {
    let (slo, shi) = shot_bounds(n, fp, lp, cuts);
    let core = lp + 2 - fp; // fp..=lp+1
    let need = ((delta_abs as f64 / KEEP_MAX_RATE).ceil() as usize + 1).max(core + 2 * half);
    let extra = need.saturating_sub(core);
    let left = extra / 2;
    let right = extra - left;
    let mut lo = fp.saturating_sub(left).max(slo);
    let mut hi = (lp + 1 + right).min(shi);
    // bir yan sahne sınırına dayandıysa eksik kalan diğer yana eklenir
    let short = need.saturating_sub(hi + 1 - lo);
    if short > 0 {
        if lo == slo {
            hi = (hi + short).min(shi);
        } else {
            lo = lo.saturating_sub(short).max(slo);
        }
    }
    (hi > lo).then_some((lo, hi))
}

/// Süreyi koru: dengelenen gruplar ve yumuşatma pencereleri
fn keep_windows(n: usize, events: &[Event], cuts: &[usize], half: usize, allow_groups: bool) -> (Vec<SmoothWindow>, Vec<BalancedGroup>) {
    let cut_between = |a: usize, b: usize| cuts.iter().any(|&k| k >= a && k < b);
    let mut smooth: Vec<&Event> = events.iter().filter(|e| e.enabled && e.action == FixAction::Smooth).collect();
    let mut cands: Vec<&Event> = events
        .iter()
        .filter(|e| e.enabled && e.action != FixAction::Smooth && net_delta(e) != 0)
        .collect();
    cands.sort_by_key(|e| (e.first_pair(), e.id));

    let mut groups: Vec<BalancedGroup> = Vec::new();
    let mut i = 0;
    while i < cands.len() {
        let mut ok = false;
        let mut j = i;
        if allow_groups {
            let start = cands[i].first_pair();
            let mut cum = net_delta(cands[i]);
            while j + 1 < cands.len() {
                let (a, b) = (cands[j], cands[j + 1]);
                if b.first_pair() < a.last_pair()
                    || b.first_pair() - a.last_pair() > PAIR_GAP
                    || b.last_pair() + 1 - start > PAIR_SPAN
                    || cut_between(a.last_pair() + 1, b.first_pair())
                {
                    break;
                }
                let c2 = cum + net_delta(b);
                if c2.abs() > PAIR_MAX_SHIFT {
                    break;
                }
                cum = c2;
                j += 1;
                if cum == 0 {
                    ok = true;
                    break;
                }
            }
        }
        if ok {
            groups.push(BalancedGroup {
                start: cands[i].first_pair(),
                end: cands[i..=j].iter().map(|e| e.last_pair()).max().unwrap_or(0) + 1,
                event_ids: cands[i..=j].iter().map(|e| e.id).collect(),
            });
            i = j + 1;
        } else {
            smooth.push(cands[i]);
            i += 1;
        }
    }

    let mut wins: Vec<SmoothWindow> = Vec::new();
    for e in smooth {
        let d = net_delta(e).abs().max(1);
        if let Some((lo, hi)) = keep_window(n, e.first_pair(), e.last_pair(), d, half, cuts) {
            wins.push(SmoothWindow { start: lo, end: hi, event_ids: vec![e.id] });
        }
    }
    // Bir pencereye değen grup pencerenin içine alınır (yarım kalan grup süreyi bozar)
    let mut wins = merge_windows(wins);
    loop {
        let mut changed = false;
        let mut keep = Vec::new();
        for g in groups.drain(..) {
            if let Some(w) = wins.iter_mut().find(|w| w.start <= g.end && g.start <= w.end) {
                w.start = w.start.min(g.start);
                w.end = w.end.max(g.end);
                w.event_ids.extend(g.event_ids);
                changed = true;
            } else {
                keep.push(g);
            }
        }
        groups = keep;
        wins = merge_windows(wins);
        if !changed {
            break;
        }
    }
    for w in &mut wins {
        w.event_ids.sort_unstable();
    }
    (wins, groups)
}

/// İçerik konumları ve pencerelerden çıktı kareleri
fn frames_from(c: &[u32], merged: &[SmoothWindow], n: usize) -> Vec<OutFrame> {
    let total = c[n - 1] as i64;
    let mut pos: Vec<f64> = Vec::with_capacity(n + 8);
    let mut next_int: i64 = 0;
    for w in merged {
        let cs = c[w.start] as i64;
        let ce = c[w.end] as i64;
        while next_int < cs {
            pos.push(next_int as f64);
            next_int += 1;
        }
        let cnt = w.end - w.start + 1;
        for i in 0..cnt {
            let f = if cnt > 1 { i as f64 / (cnt - 1) as f64 } else { 0.0 };
            pos.push(cs as f64 + f * (ce - cs) as f64);
        }
        next_int = ce + 1;
    }
    while next_int <= total {
        pos.push(next_int as f64);
        next_int += 1;
    }

    // Konum -> kaynak kare / ara kare
    let eps = 1e-6;
    let mut frames = Vec::with_capacity(pos.len());
    for &p in &pos {
        let lo = c.partition_point(|&x| (x as f64) < p - eps);
        if lo < n && ((c[lo] as f64) - p).abs() < eps {
            frames.push(OutFrame::Src(lo));
            continue;
        }
        if lo == 0 || lo >= n {
            frames.push(OutFrame::Src(lo.min(n - 1)));
            continue;
        }
        let b = lo;
        let a_val = c[lo - 1];
        let a = c.partition_point(|&x| x < a_val);
        let t = ((p - a_val as f64) / (c[b] as f64 - a_val as f64)) as f32;
        frames.push(OutFrame::Interp { a, b, t: t.clamp(0.0, 1.0) });
    }
    frames
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(id: usize, kind: EventKind, pairs: Vec<(usize, u32)>, action: FixAction) -> Event {
        Event {
            id,
            kind,
            frame: pairs[0].0 + 1,
            pairs,
            dup_count: 1,
            missing: 1,
            ratio: 0.0,
            confidence: 0.9,
            enabled: true,
            action,
            period: None,
        }
    }

    #[test]
    fn drop_duplicate() {
        let e = ev(1, EventKind::Duplicate, vec![(3, 0)], FixAction::Drop);
        let p = build_plan(8, &[e], &[], 4);
        assert_eq!(p.output_count(), 7);
        assert!(!p.frames.contains(&OutFrame::Src(4)));
    }

    #[test]
    fn insert_skip() {
        let e = ev(1, EventKind::Skip, vec![(3, 2)], FixAction::Insert);
        let p = build_plan(8, &[e], &[], 4);
        assert_eq!(p.output_count(), 9);
        assert_eq!(p.frames[4], OutFrame::Interp { a: 3, b: 4, t: 0.5 });
        assert_eq!(p.frames[5], OutFrame::Src(4));
    }

    #[test]
    fn substitution_replaces() {
        // kare 4 = kare 3'ün kopyası, 4->5 iki adım
        let e = ev(1, EventKind::Substitution, vec![(3, 0), (4, 2)], FixAction::Replace);
        let p = build_plan(8, &[e], &[], 4);
        assert_eq!(p.output_count(), 8);
        assert_eq!(p.frames[4], OutFrame::Interp { a: 3, b: 5, t: 0.5 });
    }

    #[test]
    fn smooth_keeps_count() {
        let e = ev(1, EventKind::Skip, vec![(10, 2)], FixAction::Smooth);
        let p = build_plan(30, &[e], &[], 4);
        assert_eq!(p.output_count(), 30);
        assert_eq!(p.frames[6], OutFrame::Src(6));
        assert_eq!(p.frames[15], OutFrame::Src(15));
        assert!(p.frames[7..15].iter().all(|f| f.is_interp()));
        // monoton
        for w in p.frames.windows(2) {
            assert!(w[0].min_src() <= w[1].min_src());
        }
    }

    #[test]
    fn disabled_is_identity() {
        let mut e = ev(1, EventKind::Skip, vec![(3, 2)], FixAction::Insert);
        e.enabled = false;
        let p = build_plan(8, &[e], &[], 4);
        assert_eq!(p.frames, (0..8).map(OutFrame::Src).collect::<Vec<_>>());
    }

    #[test]
    fn manual_insert_between_consecutive() {
        let e = Event::manual(1, 5, 6, 2, 3.0);
        let p = build_plan(12, &[e], &[], 4);
        assert_eq!(p.frames.len(), 14);
        assert_eq!(p.frames[5], OutFrame::Src(5));
        assert!(matches!(p.frames[6], OutFrame::Interp { a: 5, b: 6, .. }));
        assert!(matches!(p.frames[7], OutFrame::Interp { a: 5, b: 6, .. }));
        assert_eq!(p.frames[8], OutFrame::Src(6));
        if let OutFrame::Interp { t, .. } = p.frames[6] {
            assert!((t - 1.0 / 3.0).abs() < 1e-4);
        }
    }

    #[test]
    fn manual_replace_interior() {
        // 4 ile 8 arası: aradaki 5,6,7 atılır, yerine 3 yeni kare (süre değişmez)
        let e = Event::manual(1, 4, 8, 3, 1.0);
        let p = build_plan(12, &[e], &[], 4);
        assert_eq!(p.frames.len(), 12);
        assert_eq!(p.frames[4], OutFrame::Src(4));
        for i in 5..8 {
            assert!(matches!(p.frames[i], OutFrame::Interp { a: 4, b: 8, .. }), "{:?}", p.frames[i]);
        }
        assert_eq!(p.frames[8], OutFrame::Src(8));
        assert!(!p.frames.contains(&OutFrame::Src(6)));
        // komşular a-1 ve b+1, oran = 4 (içerik adımı 4)
        let (pv, nx) = p.neighbors_for(4, 8);
        assert_eq!(pv, Some((3, 4.0)));
        assert_eq!(nx, Some((9, 4.0)));
    }

    #[test]
    fn manual_overrides_auto() {
        let auto = ev(1, EventKind::Skip, vec![(5, 2)], FixAction::Insert);
        let m = Event::manual(2, 5, 6, 3, 2.0);
        let p = build_plan(12, &[m, auto], &[], 4);
        assert_eq!(p.frames.len(), 15);
    }

    #[test]
    fn merge_disables_overlapping() {
        let auto = vec![ev(1, EventKind::Skip, vec![(5, 2)], FixAction::Insert), ev(2, EventKind::Skip, vec![(9, 2)], FixAction::Insert)];
        let m = Event::manual(0, 4, 7, 2, 1.0);
        let (all, off) = crate::analyze::merge_events(auto, &[m]);
        assert_eq!(all.len(), 3);
        assert_eq!(all.iter().map(|e| e.id).collect::<Vec<_>>(), vec![1, 2, 3]);
        // kareye göre sıralı: elle (4), atlama (6), atlama (10)
        assert_eq!(all[0].kind, EventKind::Manual);
        assert_eq!(off, vec![2]);
        assert!(!all[1].enabled && all[2].enabled && all[0].enabled);
    }

    // ---------------------------------------------------------------- süreyi koru

    fn keep(n: usize, events: &[Event], cuts: &[usize]) -> Plan {
        build_plan_opts(n, events, cuts, PlanOptions { smooth_half: 4, keep_duration: true })
    }

    fn assert_monotonic(p: &Plan) {
        for w in p.frames.windows(2) {
            assert!(w[0].min_src() <= w[1].min_src(), "{:?}", p.frames);
        }
    }

    /// Çıktı karesinin kaynaktaki karşılığı (kaynak kare cinsinden, içerik konumundan)
    fn src_time(f: &OutFrame) -> f64 {
        match *f {
            OutFrame::Src(j) => j as f64,
            OutFrame::Interp { a, b, t } => a as f64 + t as f64 * (b - a) as f64,
        }
    }

    #[test]
    fn keep_isolated_dup_is_smoothed() {
        let e = ev(1, EventKind::Duplicate, vec![(20, 0)], FixAction::Drop);
        let p = keep(60, &[e], &[]);
        assert_eq!(p.output_count(), 60);
        assert!(p.groups.is_empty());
        let w = p.window_of(1).expect("pencere");
        assert!(w.end - w.start + 1 >= 10, "{:?}", w);
        assert!(p.window_rate(w) < -0.05 && p.window_rate(w) >= -0.12);
        assert_monotonic(&p);
        // pencere dışında kareler kaynakla aynı yerde
        for i in (0..w.start).chain(w.end + 1..60) {
            assert_eq!(p.frames[i], OutFrame::Src(i));
        }
        // pencere içinde görüntü kaynağa göre en fazla ~yarım kare kayar
        for i in w.start..=w.end {
            assert!((src_time(&p.frames[i]) - i as f64).abs() <= 0.6, "{i} {:?}", p.frames[i]);
        }
    }

    #[test]
    fn keep_dup_then_skip_is_paired() {
        // kare 31 = kare 30'un kopyası; 32 -> 33 iki adım: arası bir kare geride
        let d = ev(1, EventKind::Duplicate, vec![(30, 0)], FixAction::Drop);
        let s = ev(2, EventKind::Skip, vec![(32, 2)], FixAction::Insert);
        let p = keep(60, &[d, s], &[]);
        assert_eq!(p.output_count(), 60);
        assert!(p.windows.is_empty());
        assert_eq!(p.groups.len(), 1);
        assert_eq!(p.interp_count(), 1);
        assert_eq!(p.frames[30], OutFrame::Src(30));
        assert_eq!(p.frames[31], OutFrame::Src(32));
        assert_eq!(p.frames[32], OutFrame::Interp { a: 32, b: 33, t: 0.5 });
        assert_eq!(p.frames[33], OutFrame::Src(33));
        assert!(p.group_of(1).is_some() && p.group_of(2).is_some());
    }

    #[test]
    fn keep_substitution_unchanged() {
        let e = ev(1, EventKind::Substitution, vec![(3, 0), (4, 2)], FixAction::Replace);
        let p = keep(20, &[e], &[]);
        assert_eq!(p.output_count(), 20);
        assert_eq!(p.interp_count(), 1);
        assert_eq!(p.frames[4], OutFrame::Interp { a: 3, b: 5, t: 0.5 });
    }

    #[test]
    fn keep_near_cut_and_edges() {
        // kesme 9->10; çift kare 11'de: pencere sola geçemez, sağa uzar
        let e = ev(1, EventKind::Duplicate, vec![(10, 0)], FixAction::Drop);
        let p = keep(40, &[e], &[9]);
        assert_eq!(p.output_count(), 40);
        let w = p.window_of(1).unwrap();
        assert!(w.start >= 10 && w.end - w.start + 1 >= 10, "{:?}", w);
        // başta ve sonda
        let a = ev(1, EventKind::Skip, vec![(0, 2)], FixAction::Insert);
        let b = ev(2, EventKind::Duplicate, vec![(38, 0)], FixAction::Drop);
        let p = keep(40, &[a, b], &[]);
        assert_eq!(p.output_count(), 40);
        assert_monotonic(&p);
    }

    #[test]
    fn keep_pulldown_cadence_is_uniform() {
        // her 4 karede bir tekrar, sıçrama yok (ör. 18 -> 24 fps): tek pencere, eşit adımlar
        let evs: Vec<Event> = (0..12).map(|i| ev(i + 1, EventKind::Duplicate, vec![(10 + 4 * i, 0)], FixAction::Drop)).collect();
        let p = keep(80, &evs, &[]);
        assert_eq!(p.output_count(), 80);
        assert_eq!(p.windows.len(), 1);
        assert_monotonic(&p);
    }

    #[test]
    fn keep_group_touching_window_is_absorbed() {
        let iso = ev(1, EventKind::Duplicate, vec![(20, 0)], FixAction::Drop);
        let d = ev(2, EventKind::Duplicate, vec![(25, 0)], FixAction::Drop);
        let s = ev(3, EventKind::Skip, vec![(27, 2)], FixAction::Insert);
        // 20'deki tekrar 25/27 çiftinden ayrı kalsa bile toplam korunur
        let p = keep(60, &[iso, d, s], &[]);
        assert_eq!(p.output_count(), 60);
        assert_monotonic(&p);
    }

    #[test]
    fn keep_manual_and_far_pairs() {
        let m = Event::manual(1, 20, 21, 2, 3.0); // +2 kare
        let p = keep(80, &[m], &[]);
        assert_eq!(p.output_count(), 80);
        let w = p.window_of(1).unwrap();
        assert!(w.end - w.start + 1 >= 17, "{:?}", w);
        // çok uzak çift kare + atlama: ayrı ayrı yayılır
        let d = ev(1, EventKind::Duplicate, vec![(10, 0)], FixAction::Drop);
        let s = ev(2, EventKind::Skip, vec![(50, 2)], FixAction::Insert);
        let p = keep(80, &[d, s], &[]);
        assert_eq!(p.output_count(), 80);
        assert!(p.groups.is_empty());
        assert_eq!(p.windows.len(), 2);
    }

    #[test]
    fn keep_user_smooth_still_works() {
        let e = ev(1, EventKind::Skip, vec![(10, 2)], FixAction::Smooth);
        let p = keep(40, &[e], &[]);
        assert_eq!(p.output_count(), 40);
        assert!(p.window_of(1).is_some());
    }
}
