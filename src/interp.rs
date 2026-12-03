//! Ara kare üretimi.
//!
//! Yerleşik yöntem: iki kare arasında çift yönlü optik akış (DIS), ara zamana
//! sabit-nokta yinelemesiyle geri-akış, ileri-geri tutarlılıktan örtülme
//! (occlusion) ağırlıkları ve her YUV düzleminde bikübik örneklemeyle harmanlama.
//!
//! İsteğe bağlı: `rife-ncnn-vulkan` kuruluysa yapay zekâ tabanlı RIFE modeli.

use crate::flow::{compute_flow, consistency_error, DisParams, FlowField, ImageF};
use crate::video::{ColorMatrix, Frame};
use anyhow::{anyhow, bail, Context, Result};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum Backend {
    /// Optik akış + belirsiz bölgelerde gömülü RIFE 4.26 (model yoksa yalnız akış)
    BuiltIn,
    /// Yalnızca optik akış (karşılaştırma / hız için)
    FlowOnly,
    /// Harici rife-ncnn-vulkan programı
    Rife { exe: PathBuf, model: Option<PathBuf> },
}

impl Backend {
    pub fn label(&self) -> String {
        match self {
            Backend::BuiltIn => {
                if crate::rife::find_model().is_some() {
                    "Hibrit: optik akış + RIFE 4.26".into()
                } else {
                    "Yerleşik optik akış".into()
                }
            }
            Backend::FlowOnly => "Yalnızca optik akış".into(),
            Backend::Rife { .. } => "Harici rife-ncnn-vulkan".into(),
        }
    }
}

/// Sistemde kurulu rife-ncnn-vulkan'ı arar
pub fn find_rife() -> Option<Backend> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(p) = crate::video::tools::find_binary("rife-ncnn-vulkan") {
        candidates.push(p);
    }
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        roots.push(home.join("Applications"));
        roots.push(home.join("Downloads"));
        roots.push(home.join("rife"));
        roots.push(home.clone());
    }
    roots.push(PathBuf::from("/Applications"));
    roots.push(PathBuf::from("/opt"));
    for r in roots {
        if let Ok(rd) = std::fs::read_dir(&r) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_lowercase();
                if name.starts_with("rife-ncnn-vulkan") && e.path().is_dir() {
                    let exe = e.path().join("rife-ncnn-vulkan");
                    if exe.is_file() {
                        candidates.push(exe);
                    }
                }
            }
        }
    }
    let exe = candidates.into_iter().next()?;
    Some(Backend::Rife { model: rife_model_dir(&exe), exe })
}

/// İsteğe bağlı zaman adımını destekleyen v4 modellerinden en yenisini seçer
pub fn rife_model_dir(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    let mut best: Option<(String, PathBuf)> = None;
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with("rife-v4") && e.path().is_dir() {
            if best.as_ref().map(|b| name > b.0).unwrap_or(true) {
                best = Some((name, e.path()));
            }
        }
    }
    best.map(|b| b.1)
}

/// Bir kare çifti için hesaplanmış, ara kare üretimine hazır akış verileri
struct FlowPair {
    key: (usize, usize, Option<usize>, Option<usize>),
    f01: FlowField,
    f10: FlowField,
    /// Derinlik vekili: baskın hareketten sapma (büyük = kameraya yakın)
    z01: Vec<f32>,
    z10: Vec<f32>,
    /// Akış güvenilirliği: ileri-geri tutarlılık × fotometrik eşleşme (0..1)
    rel01: Vec<f32>,
    rel10: Vec<f32>,
    /// Akış çözünürlüğünde parlaklık görüntüleri
    la: ImageF,
    lb: ImageF,
    /// Komşu kareler (a-1, b+1) ve adım oranları — yörünge denetimi için
    lp: Option<(ImageF, f32)>,
    ln: Option<(ImageF, f32)>,
}

/// Ara kare üretiminde kullanılabilecek komşu kareler (a-1 ve b+1).
/// Hareketin düzgün olduğu varsayımıyla, doğrudan akışın güvenilmez olduğu
/// yerlerde (örtülme, kadraja giren nesneler) komşu çiftin hızından tahmin yapılır.
#[derive(Default, Clone, Copy)]
pub struct Neighbors<'a> {
    /// (a-1 karesi, indeksi, adım oranı = adım(a→b) / adım(a-1→a))
    pub prev: Option<(&'a Frame, usize, f32)>,
    /// (b+1 karesi, indeksi, adım oranı = adım(a→b) / adım(b→b+1))
    pub next: Option<(&'a Frame, usize, f32)>,
}

pub struct Interpolator {
    pub backend: Backend,
    pub flow_max_dim: usize,
    pub matrix: ColorMatrix,
    cache: Mutex<Option<Arc<FlowPair>>>,
    pub warnings: Mutex<Vec<String>>,
    /// Son üretilen ara karede yedek (yumuşak geçiş) kullanılan alan oranı
    pub last_fallback: Mutex<f32>,
    /// Tüm ara karelerin yedek oranları (dışa aktarma özeti için)
    pub fallback_log: Mutex<Vec<f32>>,
}

pub fn interp_dis_params() -> DisParams {
    DisParams {
        patch: 8,
        stride: 3,
        iters: 16,
        coarse_search: 8,
        var_iters: 4,
        ..DisParams::default()
    }
}

/// Geliştirme: FF_DUMP klasörüne ham f32 harita yazar (w, h başlıklı)
fn dump(name: &str, w: usize, h: usize, data: &[f32]) {
    if let Ok(dir) = std::env::var("FF_DUMP") {
        let mut buf = Vec::with_capacity(8 + data.len() * 4);
        buf.extend((w as u32).to_le_bytes());
        buf.extend((h as u32).to_le_bytes());
        for v in data {
            buf.extend(v.to_le_bytes());
        }
        let _ = std::fs::write(std::path::Path::new(&dir).join(format!("{name}.f32")), buf);
    }
}

fn conf_from_err(e: &[f32], sigma: f32) -> Vec<f32> {
    e.iter().map(|&x| (-(x / sigma).powi(2)).exp()).collect()
}

/// Sabit hız yörüngesi: kaynak karedeki bir nokta f kadar kayarak hedefe varıyorsa,
/// kaynaktan önceki karede -f·k_önce, hedeften sonraki karede f·(1+k_sonra) kadar
/// kaymış olmalıdır.
struct Trajectory<'a> {
    src: &'a ImageF,
    dst: &'a ImageF,
    before: Option<(&'a ImageF, f32)>,
    after: Option<(&'a ImageF, f32)>,
}

/// Akış alanlarındaki baskın hareketler (kaba 2B histogramın tepeleri)
fn flow_modes(fields: &[&FlowField], k: usize) -> Vec<(f32, f32)> {
    use std::collections::HashMap;
    const BIN: f32 = 2.0;
    let mut hist: HashMap<(i32, i32), (f32, f32, f32)> = HashMap::new();
    let mut total = 0f32;
    for f in fields {
        for i in (0..f.u.len()).step_by(3) {
            let (u, v) = (f.u[i], f.v[i]);
            if !u.is_finite() || !v.is_finite() {
                continue;
            }
            let e = hist.entry(((u / BIN).round() as i32, (v / BIN).round() as i32)).or_insert((0.0, 0.0, 0.0));
            e.0 += 1.0;
            e.1 += u;
            e.2 += v;
            total += 1.0;
        }
    }
    let mut peaks: Vec<(f32, f32, f32)> = hist
        .keys()
        .map(|&(bx, by)| {
            let (mut c, mut su, mut sv) = (0f32, 0f32, 0f32);
            for dy in -1..=1 {
                for dx in -1..=1 {
                    if let Some(e) = hist.get(&(bx + dx, by + dy)) {
                        c += e.0;
                        su += e.1;
                        sv += e.2;
                    }
                }
            }
            (c, su / c.max(1.0), sv / c.max(1.0))
        })
        .collect();
    peaks.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut out: Vec<(f32, f32)> = Vec::new();
    for (c, u, v) in peaks {
        if out.len() >= k || c < 0.004 * total {
            break;
        }
        if out.iter().all(|&(a, b)| ((a - u).powi(2) + (b - v).powi(2)).sqrt() > 2.5 * BIN) {
            out.push((u, v));
        }
    }
    out
}

/// Her piksel için, yerel pencerede toplanmış yörünge maliyeti en düşük adayı seçer.
/// Adaylar: verilen akış alanları + bunların baskın (sabit) hareketleri.
fn select_by_trajectory(cands: &[&FlowField], tr: &Trajectory, rs: f32, tag: &str) -> FlowField {
    let (w, h) = (tr.src.w, tr.src.h);
    let n = w * h;
    let modes = flow_modes(cands, 6);
    // kesik ceza: örtülme / çerçeve dışı bölgeler maliyeti domine etmesin
    let cost_at = |i: usize, u: f32, v: f32| -> f32 { traj_cost_at(tr, (i % w) as f32, (i / w) as f32, tr.src.data[i], u, v, 1.0) };
    // İki ölçekli toplama: küçük pencere hareket sınırlarını korur, büyük pencere
    // tekrarlı desende bölgesel "oylama" yapar
    let r = (3.0 * rs).round().max(2.0) as usize;
    let rl = (16.0 * rs).round().max(8.0) as usize;
    // Bilgi ağırlığı: iki yönde de doku olan (köşe benzeri) pikseller hareketi belirler;
    // tek yönlü kenar ve düz bölgeler (açıklık sorunu) her hareketle eşleşir, oylamada
    // az sayılır. Böylece düz bant komşu desenli bölgenin hareketini devralır.
    let info: Vec<f32> = {
        let (gx, gy) = tr.src.gradients();
        let jxx: Vec<f32> = gx.data.iter().map(|g| g * g).collect();
        let jxy: Vec<f32> = gx.data.iter().zip(&gy.data).map(|(a, b)| a * b).collect();
        let jyy: Vec<f32> = gy.data.iter().map(|g| g * g).collect();
        let (jxx, jxy, jyy) = (
            crate::flow::ops::box_blur(&jxx, w, h, 2),
            crate::flow::ops::box_blur(&jxy, w, h, 2),
            crate::flow::ops::box_blur(&jyy, w, h, 2),
        );
        (0..n)
            .map(|i| {
                let tr_ = jxx[i] + jyy[i];
                let det = jxx[i] * jyy[i] - jxy[i] * jxy[i];
                let lmin = (0.5 * (tr_ - (tr_ * tr_ - 4.0 * det).max(0.0).sqrt())).max(0.0);
                lmin / (lmin + 2e-5) + 0.03
            })
            .collect()
    };
    let info_s = crate::flow::ops::box_blur(&info, w, h, r);
    let info_l = crate::flow::ops::box_blur(&info, w, h, rl);
    if std::env::var("FF_DUMP").is_ok() {
        dump("info", w, h, &info);
    }
    let mut best_c = vec![f32::MAX; n];
    let mut out = FlowField::zeros(w, h);
    // önce alan adayları (ilki — doğrudan akış — küçük bir öncelik alır), sonra sabit hareketler
    let nf = cands.len();
    for ci in 0..nf + modes.len() {
        let mut c = vec![0f32; n];
        c.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            for x in 0..w {
                let i = y * w + x;
                let (u, v) = if ci < nf { (cands[ci].u[i], cands[ci].v[i]) } else { modes[ci - nf] };
                row[x] = cost_at(i, u, v);
            }
        });
        let cw: Vec<f32> = c.iter().zip(&info).map(|(a, b)| a * b).collect();
        let cs = crate::flow::ops::box_blur(&cw, w, h, r);
        let cl = crate::flow::ops::box_blur(&cw, w, h, rl);
        let c: Vec<f32> = (0..n).map(|i| 0.5 * (cs[i] / info_s[i] + cl[i] / info_l[i])).collect();
        if std::env::var("FF_DUMP").is_ok() {
            dump(&format!("tc{tag}_{ci}"), w, h, &c);
            if ci < nf {
                dump(&format!("tu{tag}_{ci}"), w, h, &cands[ci].u);
                dump(&format!("tv{tag}_{ci}"), w, h, &cands[ci].v);
            } else {
                eprintln!("mod {tag} {ci}: {:?}", modes[ci - nf]);
            }
        }
        let bias = if ci == 0 { 0.0 } else if ci < nf { 0.002 } else { 0.004 };
        for i in 0..n {
            let ci_ = c[i] + bias;
            if ci_ < best_c[i] {
                best_c[i] = ci_;
                let (u, v) = if ci < nf { (cands[ci].u[i], cands[ci].v[i]) } else { modes[ci - nf] };
                out.u[i] = u;
                out.v[i] = v;
            }
        }
    }
    // seçimden kalan küçük kırıntıları temizle, sonra yerel olarak incelt
    let mut out = out.median3();
    crate::flow::dis::variational_refine(tr.src, tr.dst, &mut out, 4);
    out
}

/// Komşu kare çiftinden "önsel" akış: hız * oran
fn prior_flow(cur: &ImageF, other: &ImageF, ratio: f32, fw: usize, fh: usize) -> (FlowField, Vec<f32>) {
    let p = interp_dis_params();
    let g = compute_flow(cur, other, &p, None);
    // fotometrik kontrol
    let (w, h) = (g.w, g.h);
    let mut res = ImageF::new(w, h);
    res.data.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            let i = y * w + x;
            row[x] = (other.sample(x as f32 + g.u[i], y as f32 + g.v[i]) - cur.data[i]).abs();
        }
    });
    let g = g.resize(fw, fh);
    let res = res.resize_bilinear(fw, fh);
    let pf = FlowField {
        w: fw,
        h: fh,
        u: g.u.iter().map(|v| -v * ratio).collect(),
        v: g.v.iter().map(|v| -v * ratio).collect(),
    };
    let conf = res.data.iter().map(|&r| 0.9 * (-(r / 0.045).powi(2)).exp()).collect();
    (pf, conf)
}

fn median_of(v: &[f32]) -> f32 {
    let mut s: Vec<f32> = v.iter().step_by(7).copied().collect();
    if s.is_empty() {
        return 0.0;
    }
    s.sort_unstable_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    s[s.len() / 2]
}

/// Gömülü RIFE ağının bir ara zaman için çıktısı (ağ çözünürlüğünde)
struct RifeNet {
    out: crate::rife::RifeOut,
    /// ağ ızgarasının (dolgusuz) boyutu
    nw: usize,
    nh: usize,
    /// tam çözünürlük → ağ ölçeği
    sx: f32,
    sy: f32,
}

impl RifeNet {
    /// (x, y): ağ ızgarasında piksel merkezli koordinat → (u0, v0, u1, v1, maske)
    #[inline]
    fn sample(&self, x: f32, y: f32) -> [f32; 5] {
        let f = &self.out.flow;
        let (w, h) = (f.w, f.h);
        let x = x.clamp(0.0, (self.nw - 1) as f32);
        let y = y.clamp(0.0, (self.nh - 1) as f32);
        let x0 = x as usize;
        let y0 = y as usize;
        let x1 = (x0 + 1).min(w - 1);
        let y1 = (y0 + 1).min(h - 1);
        let ax = x - x0 as f32;
        let ay = y - y0 as f32;
        let n = w * h;
        let bil = |d: &[f32], off: usize| -> f32 {
            let a = d[off + y0 * w + x0] + (d[off + y0 * w + x1] - d[off + y0 * w + x0]) * ax;
            let b = d[off + y1 * w + x0] + (d[off + y1 * w + x1] - d[off + y1 * w + x0]) * ax;
            a + (b - a) * ay
        };
        [bil(&f.d, 0), bil(&f.d, n), bil(&f.d, 2 * n), bil(&f.d, 3 * n), bil(&self.out.mask.d, 0)]
    }
}

/// Bir adayın (t anından iki kaynağa ofsetler + karışım ağırlığı) yörünge maliyeti:
/// sabit hızla sürdürülen hareket a-1 ve b+1 karelerinde aynı parlaklığı vermeli.
/// Çerçeve dışı örnekler hesaba katılmaz; kanıt yoksa NaN.
#[allow(clippy::too_many_arguments)]
fn traj_side(fp: &FlowPair, x: f32, y: f32, ax: f32, ay: f32, bx: f32, by: f32, wa: f32) -> f32 {
    let (w, h) = (fp.la.w as f32, fp.la.h as f32);
    let inside = |x: f32, y: f32| x >= 0.0 && y >= 0.0 && x <= w - 1.0 && y <= h - 1.0;
    let rho = |d: f32| d.abs().min(0.1);
    let (pax, pay, pbx, pby) = (x + ax, y + ay, x + bx, y + by);
    let (ina, inb) = (inside(pax, pay), inside(pbx, pby));
    let va = fp.la.sample(pax, pay);
    let vb = fp.lb.sample(pbx, pby);
    let (dx, dy) = (pbx - pax, pby - pay);
    let mut num = 0f32;
    let mut den = 0f32;
    if let (true, Some((lp, rp))) = (ina, &fp.lp) {
        let (qx, qy) = (pax - dx / rp, pay - dy / rp);
        if inside(qx, qy) {
            num += wa * rho(lp.sample(qx, qy) - va);
            den += wa;
        }
    }
    if let (true, Some((ln, rn))) = (inb, &fp.ln) {
        let (qx, qy) = (pbx + dx / rn, pby + dy / rn);
        if inside(qx, qy) {
            num += (1.0 - wa) * rho(ln.sample(qx, qy) - vb);
            den += 1.0 - wa;
        }
    }
    if ina && inb {
        let both = 4.0 * wa * (1.0 - wa);
        num += both * rho(va - vb);
        den += both;
    }
    if den < 0.05 {
        f32::NAN
    } else {
        num / den
    }
}

/// Kadraj dışı koruması: her akış pikselinde, adayın karıştırdığı kaynak konumlarının
/// ne kadarının çerçeve dışına düştüğü (0..1). RIFE, kadrajdan çıkan/giren içerikte
/// dolgu bölgesinden örnek alıp şeritlenebilir.
fn outside_share(w: usize, h: usize, ax: f32, ay: f32, bx: f32, by: f32, wa: f32, x: f32, y: f32) -> f32 {
    let out = |px: f32, py: f32| -> f32 {
        // 1 piksel tolerans; ötesinde dışarı taştıkça artar
        let dx = (-px - 1.0).max(px - w as f32).max(0.0);
        let dy = (-py - 1.0).max(py - h as f32).max(0.0);
        ((dx + dy) / 2.0).min(1.0)
    };
    wa * out(x + ax, y + ay) + (1.0 - wa) * out(x + bx, y + by)
}

/// Ağ girişi: küçültülmüş RGB, kenar tekrarıyla 128'in katına doldurulmuş
fn rife_input(f: &Frame, nw: usize, nh: usize, m: &ColorMatrix) -> crate::rife::Tensor {
    let rgb = f.to_rgb_planar(nw, nh, m);
    let pw = nw.div_ceil(128) * 128;
    let ph = nh.div_ceil(128) * 128;
    let mut t = crate::rife::Tensor::zeros(3, ph, pw);
    for c in 0..3 {
        let src = &rgb[c];
        let dst = &mut t.d[c * ph * pw..(c + 1) * ph * pw];
        for y in 0..ph {
            let sy = y.min(nh - 1);
            for x in 0..pw {
                dst[y * pw + x] = src[sy * nw + x.min(nw - 1)];
            }
        }
    }
    t
}

impl Interpolator {
    pub fn new(backend: Backend, matrix: ColorMatrix) -> Self {
        Interpolator {
            backend,
            flow_max_dim: 1280,
            matrix,
            cache: Mutex::new(None),
            warnings: Mutex::new(Vec::new()),
            last_fallback: Mutex::new(0.0),
            fallback_log: Mutex::new(Vec::new()),
        }
    }

    /// Gömülü RIFE ağını çalıştırır (model yoksa ya da devre dışıysa None)
    fn rife_net(&self, a: &Frame, b: &Frame, t: f32) -> Option<RifeNet> {
        if self.backend != Backend::BuiltIn {
            return None;
        }
        let net = crate::rife::shared()?;
        let (w, h) = (a.fmt.width, a.fmt.height);
        let long = w.max(h) as f32;
        // 4K'da ağ yarım çözünürlükte çalışır (Practical-RIFE'ın UHD önerisi)
        let d = if long > 4096.0 { 2048.0 / long } else if long > 2048.0 { 0.5 } else { 1.0 };
        let nw = ((w as f32 * d).round() as usize).max(32);
        let nh = ((h as f32 * d).round() as usize).max(32);
        let (ta, tb) = rayon::join(|| rife_input(a, nw, nh, &self.matrix), || rife_input(b, nw, nh, &self.matrix));
        match net.infer(&ta, &tb, t) {
            Ok(out) => Some(RifeNet { out, nw, nh, sx: nw as f32 / w as f32, sy: nh as f32 / h as f32 }),
            Err(e) => {
                let mut w = self.warnings.lock().unwrap();
                let msg = format!("RIFE çalışmadı, yalnızca optik akış kullanıldı: {e}");
                if !w.contains(&msg) {
                    w.push(msg);
                }
                None
            }
        }
    }

    /// `key`: (a, b) kaynak indeksleri — aynı çift için akış önbellekten kullanılır
    pub fn interpolate(&self, a: &Frame, b: &Frame, key: (usize, usize), t: f32, nb: &Neighbors) -> Result<Frame> {
        if t <= 1e-4 {
            return Ok(a.clone());
        }
        if t >= 1.0 - 1e-4 {
            return Ok(b.clone());
        }
        if let Backend::Rife { exe, model } = &self.backend {
            match self.rife(a, b, t, exe, model.as_deref()) {
                Ok(f) => return Ok(f),
                Err(e) => {
                    let mut w = self.warnings.lock().unwrap();
                    let msg = format!("RIFE çalışmadı, yerleşik yönteme geçildi: {e}");
                    if !w.contains(&msg) {
                        w.push(msg);
                    }
                }
            }
        }
        let (f, fallback) = self.synthesize(a, b, key, t, nb);
        *self.last_fallback.lock().unwrap() = fallback;
        self.fallback_log.lock().unwrap().push(fallback);
        Ok(f)
    }

    fn flows(&self, a: &Frame, b: &Frame, key: (usize, usize), nb: &Neighbors) -> Arc<FlowPair> {
        let full_key = (key.0, key.1, nb.prev.map(|p| p.1), nb.next.map(|p| p.1));
        {
            let g = self.cache.lock().unwrap();
            if let Some(fp) = g.as_ref() {
                if fp.key == full_key {
                    return fp.clone();
                }
            }
        }
        let t0 = std::time::Instant::now();
        let prof = std::env::var("FF_PROF").is_ok();
        let lap = |what: &str| {
            if prof {
                eprintln!("  [{:.2}s] {what}", t0.elapsed().as_secs_f64());
            }
        };
        let la = a.luma_image(self.flow_max_dim);
        let lb = b.luma_image(self.flow_max_dim);
        let (fw, fh) = (la.w, la.h);
        let p = interp_dis_params();

        // Komşu çiftlerden önsel akışlar (yarım çözünürlükte): düzgün hareket
        // varsayımıyla a→b hareketi ≈ oran × komşu çiftin hareketi
        let half = (self.flow_max_dim / 2).max(64);
        let (pa, pb) = rayon::join(
            || {
                nb.prev.map(|(f, _, r)| {
                    let cur = a.luma_image(half);
                    let oth = f.luma_image(half);
                    prior_flow(&cur, &oth, r, fw, fh)
                })
            },
            || {
                nb.next.map(|(f, _, r)| {
                    let cur = b.luma_image(half);
                    let oth = f.luma_image(half);
                    prior_flow(&cur, &oth, r, fw, fh)
                })
            },
        );
        // Doğrudan akış, önsel akışla başlatılır (büyük sıçramalarda yanlış eşleşmeyi önler)
        lap("önsel akışlar");
        let init01 = pa.as_ref().map(|x| &x.0);
        let init10 = pb.as_ref().map(|x| &x.0);
        let (f01, f10) = rayon::join(|| compute_flow(&la, &lb, &p, init01), || compute_flow(&lb, &la, &p, init10));
        if std::env::var("FF_DUMP").is_ok() {
            dump("dis01_u", fw, fh, &f01.u);
            dump("dis01_v", fw, fh, &f01.v);
            dump("dis10_u", fw, fh, &f10.u);
            if let Some((pf, _)) = &pa {
                dump("prior01_u", fw, fh, &pf.u);
                dump("prior01_v", fw, fh, &pf.v);
            }
            if let Some((pf, _)) = &pb {
                dump("prior10_u", fw, fh, &pf.u);
            }
            dump("la", fw, fh, &la.data);
            dump("lb", fw, fh, &lb.data);
        }
        // Aday akışlar arasından seçim. Komşu kareler varsa yalnızca a→b eşleşmesine
        // değil, hareketin a-1 ve b+1 karelerinde de tutup tutmadığına bakılır
        // (sabit hız yörüngesi). Tekrarlı desenlerde (pencere sıraları, çit, tuğla)
        // yanlış periyoda kayan eşleşme iki karede kusursuz görünür ama komşu
        // karelerde tutmaz; böylece ayıklanır.
        lap("doğrudan akışlar");
        let lp = nb.prev.map(|(f, _, r)| (f.luma_image(self.flow_max_dim), r));
        let ln = nb.next.map(|(f, _, r)| (f.luma_image(self.flow_max_dim), r));
        let res_scale0 = (fw.max(fh) as f32 / 1280.0).max(0.25);
        let tr01 = Trajectory {
            src: &la,
            dst: &lb,
            before: lp.as_ref().map(|(img, r)| (img, 1.0 / r)),
            after: ln.as_ref().map(|(img, r)| (img, 1.0 / r)),
        };
        let tr10 = Trajectory {
            src: &lb,
            dst: &la,
            before: ln.as_ref().map(|(img, r)| (img, 1.0 / r)),
            after: lp.as_ref().map(|(img, r)| (img, 1.0 / r)),
        };
        let has_traj = lp.is_some() || ln.is_some();
        let (f01, f10) = if has_traj {
            // Önsel akışlar kaba (yarım çözünürlük, oranla ölçeklenmiş). Yerel olarak
            // inceltilmiş sürümleri de aday olur: doğru "çukurda" ama birkaç piksel
            // kaymış bir aday, yanlış periyottaki keskin eşleşmeye maliyette yenilmesin.
            let local = DisParams { max_levels: 3, coarse_search: 0, stride: 4, iters: 10, var_iters: 0, ..interp_dis_params() };
            let neg = |f: &FlowField| FlowField { w: f.w, h: f.h, u: f.u.iter().map(|v| -v).collect(), v: f.v.iter().map(|v| -v).collect() };
            let pa_f = pa.as_ref().map(|x| &x.0);
            let pb_f = pb.as_ref().map(|x| &x.0);
            let npb = pb_f.map(neg);
            let npa = pa_f.map(neg);
            let refine01 = |f: Option<&FlowField>| f.map(|f| compute_flow(&la, &lb, &local, Some(f)));
            let refine10 = |f: Option<&FlowField>| f.map(|f| compute_flow(&lb, &la, &local, Some(f)));
            let ((pa_r, npb_r), (pb_r, npa_r)) = rayon::join(
                || rayon::join(|| refine01(pa_f), || refine01(npb.as_ref())),
                || rayon::join(|| refine10(pb_f), || refine10(npa.as_ref())),
            );
            let (n10, n01) = (neg(&f10), neg(&f01));
            let mut base01: Vec<&FlowField> = vec![&n10];
            base01.extend(pa_r.as_ref());
            base01.extend(npb_r.as_ref());
            let mut base10: Vec<&FlowField> = vec![&n01];
            base10.extend(pb_r.as_ref());
            base10.extend(npa_r.as_ref());
            lap("yerel inceltme");
            // 1. geçiş: her yön kendi adaylarından
            let (s01, s10) = rayon::join(
                || {
                    let mut c = vec![&f01];
                    c.extend(base01.iter().copied());
                    select_by_trajectory(&c, &tr01, res_scale0, "01a")
                },
                || {
                    let mut c = vec![&f10];
                    c.extend(base10.iter().copied());
                    select_by_trajectory(&c, &tr10, res_scale0, "10a")
                },
            );
            lap("seçim 1");
            // 2. geçiş: bir yönde doğru bulunan hareket, ters çevrilip (tam geometriyle)
            // diğer yöne aday olarak verilir; iki yön birbirini düzeltir
            let (i10, i01) = rayon::join(|| invert_flow(&s01), || invert_flow(&s10));
            rayon::join(
                || {
                    let mut c = vec![&s01, &i01, &f01];
                    c.extend(base01.iter().copied());
                    select_by_trajectory(&c, &tr01, res_scale0, "01")
                },
                || {
                    let mut c = vec![&s10, &i10, &f10];
                    c.extend(base10.iter().copied());
                    select_by_trajectory(&c, &tr10, res_scale0, "10")
                },
            )
        } else {
            (f01, f10)
        };
        if std::env::var("FF_DUMP").is_ok() {
            dump("sel01_u", fw, fh, &f01.u);
            dump("sel10_u", fw, fh, &f10.u);
        }
        lap("seçim 2");
        let trust01: Vec<f32> = conf_from_err(&consistency_error(&f01, &f10), 0.8).iter().map(|c| c + 0.02).collect();
        let trust10: Vec<f32> = conf_from_err(&consistency_error(&f10, &f01), 0.8).iter().map(|c| c + 0.02).collect();
        // Güvenilir akışı benzer renkli komşulara yayarak hareket sınırlarını keskinleştir
        let (f01, f10) = rayon::join(|| refine_flow(&f01, &la, &trust01), || refine_flow(&f10, &lb, &trust10));
        // Derinlik vekili yalnızca güvenilir akışta anlamlı: hatalı akış "yakın" sanılmasın
        let depth = |f: &FlowField, trust: &[f32]| -> Vec<f32> {
            let mu = median_of(&f.u);
            let mv = median_of(&f.v);
            f.u.iter()
                .zip(&f.v)
                .zip(trust)
                .map(|((u, v), tr)| {
                    let z = ((u - mu).powi(2) + (v - mv).powi(2)).sqrt();
                    z * ((tr - 0.35) / 0.4).clamp(0.0, 1.0)
                })
                .collect()
        };
        let z01 = depth(&f01, &trust01);
        let z10 = depth(&f10, &trust10);
        // Son akışların güvenilirliği: tutarlılık ve fotometrik eşleşme
        let res_scale = (fw.max(fh) as f32 / 1280.0).max(0.25);
        let (rel01, rel10) = rayon::join(
            || reliability(&f01, &f10, &tr01, res_scale, "01"),
            || reliability(&f10, &f01, &tr10, res_scale, "10"),
        );
        if std::env::var("FF_DUMP").is_ok() {
            dump("f01_u", fw, fh, &f01.u);
            dump("f01_v", fw, fh, &f01.v);
            dump("f10_u", fw, fh, &f10.u);
            dump("f10_v", fw, fh, &f10.v);
            dump("rel01", fw, fh, &rel01);
            dump("rel10", fw, fh, &rel10);
        }
        lap("güven/derinlik/inceltme");
        let fp = Arc::new(FlowPair { key: full_key, f01, f10, z01, z10, rel01, rel10, la, lb, lp, ln });
        *self.cache.lock().unwrap() = Some(fp.clone());
        fp
    }

    /// Sağlam ara kare üretimi.
    ///
    /// 1. Her iki kareden t anına ileri yayma (önde olan yüzey kazanır); boşluklar
    ///    arka plan tercihli itme-çekme ile doldurulur. Piksel piksel yöntem
    ///    değiştirilmediği için kırık parçalar oluşmaz.
    /// 2. Güven haritası: iki kareden taşınan görüntüler birbirini tutuyor mu?
    ///    Tutmayan bölgelerde orta düzeyde yumuşatılmış hareketle hizalanmış iki
    ///    karenin harmanı kullanılır. En kötü durumda hafif hareket bulanıklığı gibi
    ///    görünür, parçalanma gibi değil.
    /// 3. Tüm geçişler bulanıklaştırılmış ağırlıklarla yapılır, keskin dikiş yok.
    ///
    /// Dönüş: üretilen kare ve yedek (yumuşak geçiş) kullanılan alan oranı (0..1).
    pub fn synthesize(&self, a: &Frame, b: &Frame, key: (usize, usize), t: f32, nb: &Neighbors) -> (Frame, f32) {
        use crate::flow::ops::{approx_median, box_blur, gauss_blur, lowpass, min_filter, push_pull};
        let fp = self.flows(a, b, key, nb);
        let (fw, fh) = (fp.f01.w, fp.f01.h);
        let n = fw * fh;
        let rs = (fw.max(fh) as f32 / 1280.0).max(0.25);
        let beta = 0.5 / rs;
        let (sa, sb) = rayon::join(
            || splat(&fp.f01, &fp.rel01, &fp.z01, t, beta),
            || splat(&fp.f10, &fp.rel10, &fp.z10, 1.0 - t, beta),
        );

        // Yayılmış alanları çöz: ofset, kapsama (görünürlük), güvenilirlik
        struct Side {
            gu: Vec<f32>,
            gv: Vec<f32>,
            keep: Vec<f32>,
            pull: Vec<f32>,
            rel: Vec<f32>,
        }
        let decode = |s: &Vec<[f32; 6]>| -> Side {
            let mut sd = Side { gu: vec![0.0; n], gv: vec![0.0; n], keep: vec![0.0; n], pull: vec![0.0; n], rel: vec![0.0; n] };
            for i in 0..n {
                let [su, sv, sz, sw, sr, sc] = s[i];
                if sw > 1e-12 && sc > 1e-4 {
                    sd.gu[i] = su / sw;
                    sd.gv[i] = sv / sw;
                    let rel = (sr / sc).clamp(0.0, 1.0);
                    let cov = (sc / 0.6).clamp(0.0, 1.0);
                    sd.keep[i] = cov;
                    // delik doldururken arka planı (baskın hareketi) tercih et
                    sd.pull[i] = cov * (0.05 + rel) * (-beta * sz / sw).exp();
                    sd.rel[i] = rel;
                }
            }
            sd
        };
        let (da, db) = rayon::join(|| decode(&sa), || decode(&sb));
        let fill = |s: &Side| -> (Vec<f32>, Vec<f32>) {
            let mut r = push_pull(&[&s.gu, &s.gv], &s.keep, &s.pull, fw, fh);
            let v = r.pop().unwrap();
            let u = r.pop().unwrap();
            (u, v)
        };
        let ((gau, gav), (gbu, gbv)) = rayon::join(|| fill(&da), || fill(&db));
        // Yayma deliklerinin (genişleyen hareket) dolgusuyla oluşan tek piksellik
        // akış sıçramaları dokuda kumlanma yapar; 3×3 medyanla temizlenir
        let med = |u: Vec<f32>, v: Vec<f32>| {
            let m = FlowField { w: fw, h: fh, u, v }.median3();
            (m.u, m.v)
        };
        let ((gau, gav), (gbu, gbv)) = rayon::join(|| med(gau, gav), || med(gbu, gbv));

        // Yedek: orta düzeyde yumuşatılmış hareket (piksel gürültüsü yok, nesne hareketi korunur)
        let mf = ((8.0 * rs).round() as usize).max(2);
        let ((mau, mav), (mbu, mbv)) = rayon::join(
            || (lowpass(&gau, fw, fh, mf), lowpass(&gav, fw, fh, mf)),
            || (lowpass(&gbu, fw, fh, mf), lowpass(&gbv, fw, fh, mf)),
        );


        // İki kareden taşınan parlaklıklar uyuşuyor mu? (1 piksellik kaymaya toleranslı)
        let d = warp_disagreement(&fp.la, &fp.lb, &gau, &gav, &gbu, &gbv);
        let rr = (2.0 * rs).round().max(1.0) as usize;
        let dbar = box_blur(&d, fw, fh, rr);
        let sigma_d = (2.5 * approx_median(&dbar)).max(0.035);
        let sig = 1.5 * rs.max(0.5);
        let va = gauss_blur(&da.keep, fw, fh, sig);
        let vb = gauss_blur(&db.keep, fw, fh, sig);
        let ra = gauss_blur(&da.rel, fw, fh, sig);
        let rb = gauss_blur(&db.rel, fw, fh, sig);
        let mut kraw = vec![0f32; n];
        let mut wmix = vec![0f32; n];
        for i in 0..n {
            let agree = (-(dbar[i] / sigma_d).powi(2)).exp();
            let (a_, b_) = (va[i].clamp(0.0, 1.0), vb[i].clamp(0.0, 1.0));
            let (ra_, rb_) = (ra[i].clamp(0.0, 1.0), rb[i].clamp(0.0, 1.0));
            let both = a_ * b_;
            // 1) iki taraf da görünür ve uyuşuyor: zamana göre harmanla
            let k1 = both * agree;
            // 2) görünür ama uyuşmuyor: biri belirgin şekilde daha güvenilirse yalnız onu kullan
            let pick = (((ra_ - rb_).abs() - 0.15) / 0.3).clamp(0.0, 1.0) * ra_.max(rb_);
            let k2 = both * (1.0 - agree) * pick;
            let w2 = if ra_ >= rb_ { 1.0 } else { 0.0 };
            // 3) tek taraflı görünürlük (örtülme): o tarafın güvenilirliğine göre
            let ka = a_ * (1.0 - b_) * (0.25 + 0.75 * ra_);
            let kb = b_ * (1.0 - a_) * (0.25 + 0.75 * rb_);
            let ksum = k1 + k2 + ka + kb;
            kraw[i] = ksum.clamp(0.0, 1.0);
            let wa = (1.0 - t) * (a_ + 0.01);
            let wb = t * (b_ + 0.01);
            let wt = wa / (wa + wb);
            wmix[i] = if ksum > 1e-4 { (k1 * wt + k2 * w2 + ka) / ksum } else { wt };
        }
        // Gömülü RIFE varsa: taşınan akışın pürüzlü olduğu yerler (hareket sınırları,
        // yayma deliklerinden kalan sıçramalar) de ağa bırakılır. Bu bölgelerde klasik
        // yayma kumlanma/kırılma üretmeye yatkındır; ağ örtülmeyi daha iyi çözer.
        let rife_ok = self.backend == Backend::BuiltIn && crate::rife::shared().is_some();
        // Pürüz cezası öncesi güven (RIFE'nin veto edildiği yerlerde geri yüklenir)
        let kraw_nr = kraw.clone();
        if rife_ok && std::env::var("FF_NO_ROUGH").is_err() {
            let rough = |u: &[f32], v: &[f32]| -> Vec<f32> {
                let (bu, bv) = (box_blur(u, fw, fh, 1), box_blur(v, fw, fh, 1));
                let r: Vec<f32> = (0..n).map(|i| (u[i] - bu[i]).abs() + (v[i] - bv[i]).abs()).collect();
                box_blur(&r, fw, fh, 2)
            };
            let (rga, rgb) = rayon::join(|| rough(&gau, &gav), || rough(&gbu, &gbv));
            let sr = 1.0 * rs.max(0.5);
            for i in 0..n {
                let (a_, b_) = (va[i].clamp(0.0, 1.0), vb[i].clamp(0.0, 1.0));
                let r = (a_ * rga[i] + b_ * rgb[i]) / (a_ + b_ + 1e-3);
                kraw[i] *= (-(r / sr).powi(2)).exp();
            }
            if std::env::var("FF_DUMP").is_ok() {
                dump("rough_a", fw, fh, &rga);
            }
        }
        // Güveni sorunlu bölgelerin biraz dışına yay, sonra yumuşat (dikişsiz geçiş)
        let er = (3.0 * rs).round().max(1.0) as usize;
        let mut k = gauss_blur(&min_filter(&kraw, fw, fh, er), fw, fh, 2.5 * rs.max(0.5));
        let wmix = gauss_blur(&wmix, fw, fh, sig);
        let fallback = k.iter().map(|x| 1.0 - x.clamp(0.0, 1.0)).sum::<f32>() / n as f32;
        // Akışın emin olmadığı bölgeler gömülü RIFE ağıyla doldurulur (örtülme, hızlı
        // bulanık ön plan). Her yer güvenilirse ağ hiç çalıştırılmaz.
        let rnet = if fallback > 0.0005 { self.rife_net(a, b, t) } else { None };
        // Hakemlik: komşu kareler (a-1, b+1) varsa, her bölgede iki adayın (bizim akış /
        // RIFE) önerdiği hareket yolunun o karelerde de tutup tutmadığına bakılır.
        // RIFE yalnızca iki kare görür; tekrarlı desende yanlış periyoda kayabilir.
        // Akışımız ise örtülmede bocalayabilir. Kanıtı güçlü olan taraf seçilir.
        // sf: güvensiz bölgede yumuşak yedeğin (F) RIFE'ye göre payı (0 = tümüyle RIFE).
        // RIFE yalnızca, kaynak örneklerinin belirgin şekilde kadraj dışına düştüğü
        // yerlerde (kadrajdan çıkan içerik) bizim akışa göre geri planda bırakılır.
        let mut sf = vec![0f32; n];
        if let Some(r) = rnet.as_ref() {
            let (sxf, syf) = (a.fmt.width as f32 / fw as f32, a.fmt.height as f32 / fh as f32);
            let cx = 1.0 / (r.sx * sxf);
            let cy = 1.0 / (r.sy * syf);
            let mut g = vec![0f32; n];
            let mut vraw = vec![0f32; n];
            g.par_chunks_mut(fw).zip(vraw.par_chunks_mut(fw)).enumerate().for_each(|(y, (row, vrow))| {
                for x in 0..fw {
                    let i = y * fw + x;
                    let (xf, yf) = (x as f32, y as f32);
                    let q = r.sample((xf + 0.5) * sxf * r.sx - 0.5, (yf + 0.5) * syf * r.sy - 0.5);
                    let or = outside_share(fw, fh, q[0] * cx, q[1] * cy, q[2] * cx, q[3] * cy, q[4].clamp(0.0, 1.0), xf, yf);
                    let of = outside_share(fw, fh, mau[i], mav[i], mbu[i], mbv[i], 1.0 - t, xf, yf);
                    let guard = ((or - of - 0.1) / 0.3).clamp(0.0, 1.0);
                    // Tekrarlı desen koruması: RIFE'nin önerdiği hareket bizim akışınkinden
                    // belirgin şekilde farklıysa ve bizim akış komşu karelerle (a-1, b+1)
                    // tutarlıysa, RIFE büyük olasılıkla yanlış periyoda kaymıştır.
                    let (mdx, mdy) = (gbu[i] - gau[i], gbv[i] - gav[i]);
                    let (mrx, mry) = ((q[2] - q[0]) * cx, (q[3] - q[1]) * cy);
                    let diff = ((mrx - mdx).powi(2) + (mry - mdy).powi(2)).sqrt();
                    let tm = 2.0 * rs.max(0.5) + 0.15 * (mdx * mdx + mdy * mdy).sqrt();
                    let veto = if diff > tm {
                        let cd = traj_side(&fp, xf, yf, gau[i], gav[i], gbu[i], gbv[i], wmix[i].clamp(0.0, 1.0));
                        let cr = traj_side(&fp, xf, yf, q[0] * cx, q[1] * cy, q[2] * cx, q[3] * cy, q[4].clamp(0.0, 1.0));
                        if cd.is_finite() && cr.is_finite() {
                            // RIFE'nin hareketi komşu karelerde açıkça daha az tutarlı olmalı
                            // (örtülme sınırında iki aday da kendi içinde tutarlı olabilir)
                            ((diff - tm) / tm).clamp(0.0, 1.0)
                                * ((0.035 - cd) / 0.015).clamp(0.0, 1.0)
                                * ((cr - cd - 0.01) / 0.02).clamp(0.0, 1.0)
                        } else {
                            0.0
                        }
                    } else {
                        0.0
                    };
                    row[x] = guard;
                    vrow[x] = veto;
                }
            });
            // Periyot kayması bölgesel bir hatadır: kanıt geniş bir pencerede toplanır,
            // böylece desenli bölgenin tamamı birlikte korunur (yamalı karar olmaz)
            let vb = box_blur(&vraw, fw, fh, (20.0 * rs).round().max(8.0) as usize);
            let (veto_lo, veto_w): (f32, f32) = std::env::var("FF_VETO")
                .ok()
                .and_then(|v| {
                    let p: Vec<f32> = v.split(',').filter_map(|x| x.parse().ok()).collect();
                    (p.len() == 2).then(|| (p[0], p[1]))
                })
                .unwrap_or((0.22, 0.2));
            #[allow(non_snake_case)]
            let (VETO_LO, VETO_W) = (veto_lo, veto_w);
            if std::env::var("FF_DUMP").is_ok() {
                dump("vraw", fw, fh, &vraw);
                dump("vb", fw, fh, &vb);
            }
            for i in 0..n {
                // ölü bölge: dağınık/yerel kanıt (örtülme sınırları) veto etmez
                g[i] = g[i].max(((vb[i] - VETO_LO) / VETO_W).clamp(0.0, 1.0));
            }
            sf = gauss_blur(&g, fw, fh, 2.0 * rs.max(0.5));
            // Veto/koruma bölgelerinde bizim akış RIFE'siz moddaki gibi davranır:
            // pürüz cezası geri alınır (aksi halde yumuşak yedek çift görüntü verir)
            if sf.iter().any(|&v| v > 0.01) {
                let k_nr = gauss_blur(&min_filter(&kraw_nr, fw, fh, er), fw, fh, 2.5 * rs.max(0.5));
                for i in 0..n {
                    let v = sf[i].clamp(0.0, 1.0);
                    k[i] += v * (k_nr[i] - k[i]).max(0.0);
                }
            }
            if std::env::var("FF_DUMP").is_ok() {
                dump("guard", fw, fh, &sf);
                let mut cd = vec![0f32; n];
                let mut cf = vec![0f32; n];
                let mut cr = vec![0f32; n];
                for y in 0..fh {
                    for x in 0..fw {
                        let i = y * fw + x;
                        let (xf, yf) = (x as f32, y as f32);
                        cd[i] = traj_side(&fp, xf, yf, gau[i], gav[i], gbu[i], gbv[i], wmix[i].clamp(0.0, 1.0));
                        cf[i] = traj_side(&fp, xf, yf, mau[i], mav[i], mbu[i], mbv[i], 1.0 - t);
                        let q = r.sample((xf + 0.5) * sxf * r.sx - 0.5, (yf + 0.5) * syf * r.sy - 0.5);
                        cr[i] = traj_side(&fp, xf, yf, q[0] * cx, q[1] * cy, q[2] * cx, q[3] * cy, q[4].clamp(0.0, 1.0));
                    }
                }
                dump("cost_d", fw, fh, &cd);
                dump("cost_f", fw, fh, &cf);
                dump("cost_r", fw, fh, &cr);
            }
        } else {
            sf.iter_mut().for_each(|v| *v = 1.0);
        }
        // rapor için: RIFE'ye (ya da yedeğe) bırakılan alan oranı
        let fallback = k.iter().map(|x| 1.0 - x.clamp(0.0, 1.0)).sum::<f32>() / n as f32;
        if std::env::var("FF_DUMP").is_ok() {
            dump("k", fw, fh, &k);
            dump("kraw", fw, fh, &kraw);
            dump("wmix", fw, fh, &wmix);
            dump("dbar", fw, fh, &dbar);
            dump("gau", fw, fh, &gau);
            dump("gbu", fw, fh, &gbu);
            dump("keep_a", fw, fh, &da.keep);
            dump("keep_b", fw, fh, &db.keep);
        }

        let fallback_only = std::env::var("FF_FALLBACK_ONLY").is_ok();
        const NC: usize = 11;
        let maps: Vec<[f32; NC]> = (0..n)
            .map(|i| [gau[i], gav[i], gbu[i], gbv[i], wmix[i], mau[i], mav[i], mbu[i], mbv[i], k[i], sf[i]])
            .collect();
        let scale_x = a.fmt.width as f32 / fw as f32;
        let scale_y = a.fmt.height as f32 / fh as f32;
        let sample_map = |x: f32, y: f32| -> [f32; NC] {
            let x = x.clamp(0.0, (fw - 1) as f32);
            let y = y.clamp(0.0, (fh - 1) as f32);
            let x0 = x as usize;
            let y0 = y as usize;
            let x1 = (x0 + 1).min(fw - 1);
            let y1 = (y0 + 1).min(fh - 1);
            let fx = x - x0 as f32;
            let fy = y - y0 as f32;
            let (m00, m01, m10, m11) = (&maps[y0 * fw + x0], &maps[y0 * fw + x1], &maps[y1 * fw + x0], &maps[y1 * fw + x1]);
            let mut o = [0f32; NC];
            for c in 0..NC {
                o[c] = (m00[c] * (1.0 - fx) + m01[c] * fx) * (1.0 - fy) + (m10[c] * (1.0 - fx) + m11[c] * fx) * fy;
            }
            o
        };
        let mut out = Frame::new(a.fmt);
        let maxv = a.fmt.max_value();
        for p in 0..3 {
            let (pw, ph) = a.fmt.plane_dims(p);
            let psx = a.fmt.width as f32 / pw as f32;
            let psy = a.fmt.height as f32 / ph as f32;
            let kx = scale_x / psx;
            let ky = scale_y / psy;
            let pa = &a.planes[p];
            let pb = &b.planes[p];
            let rnet = rnet.as_ref();
            out.planes[p].par_chunks_mut(pw).enumerate().for_each(|(y, row)| {
                for x in 0..pw {
                    let lx = (x as f32 + 0.5) * psx;
                    let ly = (y as f32 + 0.5) * psy;
                    let m = sample_map(lx / scale_x - 0.5, ly / scale_y - 0.5);
                    let (xf, yf) = (x as f32, y as f32);
                    let kk = if fallback_only { 0.0 } else { m[9].clamp(0.0, 1.0) };
                    let mut v = 0f32;
                    if kk > 0.002 {
                        let va = sample_bicubic(pa, pw, ph, xf + m[0] * kx, yf + m[1] * ky);
                        let vb = sample_bicubic(pb, pw, ph, xf + m[2] * kx, yf + m[3] * ky);
                        v += kk * (m[4] * va + (1.0 - m[4]) * vb);
                    }
                    if kk < 0.998 {
                        let sfv = if rnet.is_some() { m[10].clamp(0.0, 1.0) } else { 1.0 };
                        let mut alt = 0f32;
                        if sfv > 0.002 {
                            let va = sample_bicubic(pa, pw, ph, xf + m[5] * kx, yf + m[6] * ky);
                            let vb = sample_bicubic(pb, pw, ph, xf + m[7] * kx, yf + m[8] * ky);
                            alt += sfv * ((1.0 - t) * va + t * vb);
                        }
                        if let (Some(r), true) = (rnet, sfv < 0.998) {
                            // ağ akışı: ağ pikseli → bu düzlemin pikseli
                            let q = r.sample(lx * r.sx - 0.5, ly * r.sy - 0.5);
                            let (ux, uy) = (1.0 / (r.sx * psx), 1.0 / (r.sy * psy));
                            let va = sample_bicubic(pa, pw, ph, xf + q[0] * ux, yf + q[1] * uy);
                            let vb = sample_bicubic(pb, pw, ph, xf + q[2] * ux, yf + q[3] * uy);
                            alt += (1.0 - sfv) * (q[4] * va + (1.0 - q[4]) * vb);
                        }
                        v += (1.0 - kk) * alt;
                    }
                    row[x] = v.round().clamp(0.0, maxv) as u16;
                }
            });
        }
        (out, fallback)
    }

    fn rife(&self, a: &Frame, b: &Frame, t: f32, exe: &Path, model: Option<&Path>) -> Result<Frame> {
        if (t - 0.5).abs() > 1e-3 && model.is_none() {
            bail!("ara zaman {t:.2} için rife-v4 modeli gerekli");
        }
        let dir = std::env::temp_dir().join(format!("framefix-rife-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let (w, h) = (a.fmt.width, a.fmt.height);
        let pa = dir.join("a.png");
        let pb = dir.join("b.png");
        let po = dir.join("o.png");
        let _ = std::fs::remove_file(&po);
        write_png(&pa, w, h, &a.to_rgb8(&self.matrix))?;
        write_png(&pb, w, h, &b.to_rgb8(&self.matrix))?;
        let mut cmd = Command::new(exe);
        cmd.arg("-0").arg(&pa).arg("-1").arg(&pb).arg("-o").arg(&po);
        if let Some(m) = model {
            cmd.arg("-m").arg(m);
            cmd.args(["-s", &format!("{t:.4}")]);
        }
        if let Some(d) = exe.parent() {
            cmd.current_dir(d);
        }
        let out = cmd.output().context("rife-ncnn-vulkan başlatılamadı")?;
        if !out.status.success() || !po.exists() {
            bail!("{}", String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("bilinmeyen hata"));
        }
        let (ow, oh, rgb) = read_png_rgb(&po)?;
        if ow != w || oh != h {
            bail!("RIFE çıktısı beklenmeyen boyutta ({ow}x{oh})");
        }
        Ok(Frame::from_rgb8(a.fmt, &rgb, &self.matrix))
    }
}

/// Akış güvenilirliği: ileri-geri tutarlılık × yerel fotometrik eşleşme (0..1)
fn reliability(f: &FlowField, back: &FlowField, tr: &Trajectory, rs: f32, tag: &str) -> Vec<f32> {
    let (w, h) = (f.w, f.h);
    let cons = consistency_error(f, back);
    // fotometrik eşleşme; komşu kareler varsa yörünge boyunca (tekrarlı desende
    // yanlış periyoda kaymış akış iki karede tutsa da komşu karelerde tutmaz)
    let ph = trajectory_cost(f, tr);
    let ph = crate::flow::ops::box_blur(&ph, w, h, 1);
    let sp = (2.5 * crate::flow::ops::approx_median(&ph)).max(0.03);
    let sc = 1.2 * rs.max(0.6);
    if std::env::var("FF_DUMP").is_ok() {
        dump(&format!("cons{tag}"), w, h, &cons);
        dump(&format!("ph{tag}"), w, h, &ph);
        eprintln!("rel {tag}: sp {sp} sc {sc}");
    }
    (0..w * h)
        .map(|i| (-(cons[i] / sc).powi(2)).exp() * (-(ph[i] / sp).powi(2)).exp())
        .collect()
}

/// Piksel başına yörünge maliyeti (normalize: tek kare farkı ölçeğinde)
fn trajectory_cost(f: &FlowField, tr: &Trajectory) -> Vec<f32> {
    let (w, h) = (f.w, f.h);
    let nt = 1.0 + 0.5 * (tr.before.is_some() as u32 + tr.after.is_some() as u32) as f32;
    let mut c = vec![0f32; w * h];
    c.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            let i = y * w + x;
            row[x] = traj_cost_at(tr, x as f32, y as f32, tr.src.data[i], f.u[i], f.v[i], 1.0) / nt;
        }
    });
    c
}

/// Yörünge maliyeti (kesik L1). `tau` çarpanı 1.0 iken üst sınır 0.12.
#[inline]
fn traj_cost_at(tr: &Trajectory, x: f32, y: f32, s0: f32, u: f32, v: f32, tau_mul: f32) -> f32 {
    let tau = 0.12 * tau_mul;
    let (w, h) = (tr.src.w as f32, tr.src.h as f32);
    let inside = |x: f32, y: f32| x >= -0.5 && y >= -0.5 && x <= w - 0.5 && y <= h - 0.5;
    let rho = |d: f32| d.abs().min(tau);
    let (xd, yd) = (x + u, y + v);
    let mut c = if inside(xd, yd) { rho(tr.dst.sample(xd, yd) - s0) } else { 0.6 * tau };
    if let Some((img, kb)) = tr.before {
        let (xb, yb) = (x - u * kb, y - v * kb);
        c += 0.5 * if inside(xb, yb) { rho(img.sample(xb, yb) - s0) } else { 0.6 * tau };
    }
    if let Some((img, ka)) = tr.after {
        let (xa, ya) = (x + u * (1.0 + ka), y + v * (1.0 + ka));
        c += 0.5 * if inside(xa, ya) { rho(img.sample(xa, ya) - s0) } else { 0.6 * tau };
    }
    c
}

/// Akışı ters çevirir: a→b akışı b'nin ızgarasına ileri yayılır (b→a akışı olur);
/// kaplanmayan delikler itme-çekme ile doldurulur.
fn invert_flow(f: &FlowField) -> FlowField {
    let (w, h) = (f.w, f.h);
    let n = w * h;
    let ones = vec![1f32; n];
    let zeros = vec![0f32; n];
    let acc = splat(f, &ones, &zeros, 1.0, 0.0);
    let mut gu = vec![0f32; n];
    let mut gv = vec![0f32; n];
    let mut cov = vec![0f32; n];
    for i in 0..n {
        let a = acc[i];
        if a[3] > 1e-6 {
            gu[i] = a[0] / a[3];
            gv[i] = a[1] / a[3];
            cov[i] = (a[5] / 0.5).clamp(0.0, 1.0);
        }
    }
    let mut r = crate::flow::ops::push_pull(&[&gu, &gv], &cov, &cov, w, h);
    let v = r.pop().unwrap();
    let u = r.pop().unwrap();
    FlowField { w, h, u, v }
}

/// İki kareyi verilen ofsetlerle t anına taşıyıp farklarını ölçer; 1 piksellik
/// kaymalar uyuşmazlık sayılmaz (keskin kenarlarda gereksiz yedeğe düşmemek için).
fn warp_disagreement(la: &ImageF, lb: &ImageF, au: &[f32], av: &[f32], bu: &[f32], bv: &[f32]) -> Vec<f32> {
    let (w, h) = (la.w, la.h);
    let mut wa = vec![0f32; w * h];
    let mut wb = vec![0f32; w * h];
    wa.par_chunks_mut(w).zip(wb.par_chunks_mut(w)).enumerate().for_each(|(y, (ra, rb))| {
        for x in 0..w {
            let i = y * w + x;
            ra[x] = la.sample(x as f32 + au[i], y as f32 + av[i]);
            rb[x] = lb.sample(x as f32 + bu[i], y as f32 + bv[i]);
        }
    });
    let mut d = vec![0f32; w * h];
    d.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            let i = y * w + x;
            let mut m1 = f32::MAX;
            let mut m2 = f32::MAX;
            for dy in -1isize..=1 {
                let yy = (y as isize + dy).clamp(0, h as isize - 1) as usize;
                for dx in -1isize..=1 {
                    let xx = (x as isize + dx).clamp(0, w as isize - 1) as usize;
                    let j = yy * w + xx;
                    m1 = m1.min((wa[i] - wb[j]).abs());
                    m2 = m2.min((wb[i] - wa[j]).abs());
                }
            }
            row[x] = m1.max(m2);
        }
    });
    d
}

/// İleri yayma: kaynak karedeki her p, t anında p + t·F(p) konumuna taşınır; aynı noktaya
/// düşen yüzeylerden kameraya yakın olan (baskın hareketten çok sapan) ağırlık kazanır.
/// Dönüş: [Σw·du, Σw·dv, Σw·z, Σw, Σ(çift doğrusal·güven), Σ(çift doğrusal)]
fn splat(f: &FlowField, rel: &[f32], z: &[f32], t: f32, beta: f32) -> Vec<[f32; 6]> {
    let (w, h) = (f.w, f.h);
    let mut acc = vec![[0f32; 6]; w * h];
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let (u, v) = (f.u[i], f.v[i]);
            let r = rel[i];
            let imp = (0.02 + r) * (beta * z[i]).min(30.0).exp();
            let tx = x as f32 + t * u;
            let ty = y as f32 + t * v;
            if tx < -0.99 || ty < -0.99 || tx > w as f32 - 0.01 || ty > h as f32 - 0.01 {
                continue;
            }
            let x0 = tx.floor();
            let y0 = ty.floor();
            let fx = tx - x0;
            let fy = ty - y0;
            let (du, dv) = (-t * u, -t * v);
            for (ox, oy, wb) in [
                (0, 0, (1.0 - fx) * (1.0 - fy)),
                (1, 0, fx * (1.0 - fy)),
                (0, 1, (1.0 - fx) * fy),
                (1, 1, fx * fy),
            ] {
                let xx = x0 as isize + ox;
                let yy = y0 as isize + oy;
                if xx < 0 || yy < 0 || xx >= w as isize || yy >= h as isize {
                    continue;
                }
                let k = yy as usize * w + xx as usize;
                let ww = wb * imp;
                let a = &mut acc[k];
                a[0] += ww * du;
                a[1] += ww * dv;
                a[2] += ww * z[i];
                a[3] += ww;
                a[4] += wb * r;
                a[5] += wb;
            }
        }
    }
    acc
}

/// Ortak (joint) bilateral süzgeç: akışı, tutarlılığı yüksek ve rengi benzer
/// komşulardan yeniden kestirir. Örtülen bölgelerdeki hatalı akış, aynı
/// yüzeydeki güvenilir akışla değiştirilir; hareket sınırları görüntü
/// kenarlarına oturur.
pub fn refine_flow(f: &FlowField, guide: &crate::flow::ImageF, conf: &[f32]) -> FlowField {
    let (w, h) = (f.w, f.h);
    let r: isize = ((w.max(h) as f32 / 160.0).round() as isize).clamp(2, 6);
    let sigma_s = r as f32 * 0.6;
    let sigma_r = 0.06f32;
    let mut out = FlowField::zeros(w, h);
    let ws: Vec<f32> = (-r..=r)
        .flat_map(|dy| (-r..=r).map(move |dx| (dx, dy)))
        .map(|(dx, dy)| (-((dx * dx + dy * dy) as f32) / (2.0 * sigma_s * sigma_s)).exp())
        .collect();
    let step = if r > 3 { 2 } else { 1 };
    out.u.par_chunks_mut(w).zip(out.v.par_chunks_mut(w)).enumerate().for_each(|(y, (ru, rv))| {
        for x in 0..w {
            let g0 = guide.data[y * w + x];
            let mut su = 0f32;
            let mut sv = 0f32;
            let mut sw = 0f32;
            let mut k = 0usize;
            let side = (2 * r + 1) as usize;
            for dy in -r..=r {
                let yy = y as isize + dy;
                if yy < 0 || yy >= h as isize || (dy % step != 0) {
                    k += side;
                    continue;
                }
                for dx in -r..=r {
                    let xx = x as isize + dx;
                    if xx < 0 || xx >= w as isize || (dx % step != 0) {
                        k += 1;
                        continue;
                    }
                    let j = yy as usize * w + xx as usize;
                    let dg = guide.data[j] - g0;
                    let wr = (-(dg * dg) / (2.0 * sigma_r * sigma_r)).exp();
                    let ww = ws[k] * wr * conf[j];
                    su += ww * f.u[j];
                    sv += ww * f.v[j];
                    sw += ww;
                    k += 1;
                }
            }
            let i = y * w + x;
            if sw > 1e-6 {
                ru[x] = su / sw;
                rv[x] = sv / sw;
            } else {
                ru[x] = f.u[i];
                rv[x] = f.v[i];
            }
        }
    });
    out
}

#[inline(always)]
fn cubic_w(t: f32) -> [f32; 4] {
    // Catmull-Rom
    let t2 = t * t;
    let t3 = t2 * t;
    [
        -0.5 * t3 + t2 - 0.5 * t,
        1.5 * t3 - 2.5 * t2 + 1.0,
        -1.5 * t3 + 2.0 * t2 + 0.5 * t,
        0.5 * t3 - 0.5 * t2,
    ]
}

#[inline(always)]
pub fn sample_bicubic(p: &[u16], w: usize, h: usize, x: f32, y: f32) -> f32 {
    let x = x.clamp(0.0, (w - 1) as f32);
    let y = y.clamp(0.0, (h - 1) as f32);
    let xi = x.floor() as isize;
    let yi = y.floor() as isize;
    let wx = cubic_w(x - xi as f32);
    let wy = cubic_w(y - yi as f32);
    let mut acc = 0f32;
    let mut lo = f32::MAX;
    let mut hi = f32::MIN;
    for j in 0..4 {
        let yy = (yi + j as isize - 1).clamp(0, h as isize - 1) as usize;
        let row = &p[yy * w..(yy + 1) * w];
        let mut r = 0f32;
        for i in 0..4 {
            let xx = (xi + i as isize - 1).clamp(0, w as isize - 1) as usize;
            let v = row[xx] as f32;
            if (1..=2).contains(&i) && (1..=2).contains(&j) {
                lo = lo.min(v);
                hi = hi.max(v);
            }
            r += wx[i] * v;
        }
        acc += wy[j] * r;
    }
    // Aşım (ringing) olmasın diye en yakın 4 örneğin aralığına kırp
    acc.clamp(lo, hi)
}

pub fn write_png(path: &Path, w: usize, h: usize, rgb: &[u8]) -> Result<()> {
    let file = std::fs::File::create(path)?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w as u32, h as u32);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let mut wr = enc.write_header()?;
    wr.write_image_data(rgb)?;
    Ok(())
}

pub fn write_png_rgba(path: &Path, w: usize, h: usize, rgba: &[u8]) -> Result<()> {
    let file = std::fs::File::create(path)?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w as u32, h as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut wr = enc.write_header()?;
    wr.write_image_data(rgba)?;
    Ok(())
}

pub fn read_png_rgb(path: &Path) -> Result<(usize, usize, Vec<u8>)> {
    let file = std::fs::File::open(path)?;
    let mut dec = png::Decoder::new(std::io::BufReader::new(file));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = dec.read_info()?;
    let mut buf = vec![0u8; reader.output_buffer_size().ok_or_else(|| anyhow!("PNG boyutu"))?];
    let info = reader.next_frame(&mut buf)?;
    let (w, h) = (info.width as usize, info.height as usize);
    let ch = match info.color_type {
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        _ => bail!("desteklenmeyen PNG"),
    };
    let mut rgb = Vec::with_capacity(w * h * 3);
    for px in buf[..w * h * ch].chunks_exact(ch) {
        match ch {
            1 | 2 => rgb.extend([px[0], px[0], px[0]]),
            _ => rgb.extend([px[0], px[1], px[2]]),
        }
    }
    Ok((w, h, rgb))
}
