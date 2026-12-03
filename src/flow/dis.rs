//! DIS (Dense Inverse Search) tabanlı piramitli yoğun optik akış.
//!
//! Kroeger ve ark. (2016) yönteminin sadeleştirilmiş bir uygulaması:
//! her piramit seviyesinde örtüşen yamalar için ters-bileşimsel Lucas-Kanade
//! araması, ardından fotometrik hataya göre ağırlıklı yoğunlaştırma ve medyan
//! süzgeci. En kaba seviyede büyük hareketleri yakalamak için tam arama yapılır.

use super::image::{FlowField, ImageF};
use rayon::prelude::*;

#[derive(Clone, Debug)]
pub struct DisParams {
    pub patch: usize,
    pub stride: usize,
    pub iters: usize,
    /// En kaba seviyenin kısa kenarı bu değerin altına inmez
    pub min_coarse: usize,
    pub max_levels: usize,
    /// En kaba seviyedeki tam arama yarıçapı (piksel)
    pub coarse_search: i32,
    /// Yama ortalamasını çıkar (parlaklık titremesine dayanıklılık)
    pub mean_norm: bool,
    /// Her seviyede varyasyonel iyileştirme yinelemesi (0 = kapalı)
    pub var_iters: usize,
}

impl Default for DisParams {
    fn default() -> Self {
        DisParams {
            patch: 8,
            stride: 4,
            iters: 16,
            min_coarse: 16,
            max_levels: 7,
            coarse_search: 6,
            mean_norm: true,
            var_iters: 0,
        }
    }
}

/// Yama varyansı bu değerin altındaysa (σ ≈ 4/255) yama desensiz sayılır
const TEX_VAR: f32 = 2.5e-4;

fn build_pyramid(img: &ImageF, p: &DisParams) -> Vec<ImageF> {
    let mut pyr = vec![img.blur3()];
    while pyr.len() < p.max_levels {
        let last = pyr.last().unwrap();
        if last.w.min(last.h) / 2 < p.min_coarse.max(p.patch) {
            break;
        }
        pyr.push(last.half());
    }
    pyr
}

fn patch_positions(len: usize, ps: usize, stride: usize) -> Vec<usize> {
    let mut v = Vec::new();
    if len <= ps {
        v.push(0);
        return v;
    }
    let mut x = 0;
    while x + ps <= len {
        v.push(x);
        x += stride;
    }
    let last = len - ps;
    if *v.last().unwrap() != last {
        v.push(last);
    }
    v
}

/// Her koordinat için onu kapsayan yama indekslerinin listesi
fn covering(positions: &[usize], ps: usize, len: usize) -> Vec<Vec<u32>> {
    let mut cov = vec![Vec::new(); len];
    for (i, &p) in positions.iter().enumerate() {
        for x in p..(p + ps).min(len) {
            cov[x].push(i as u32);
        }
    }
    cov
}

/// I0'dan I1'e akış: I0(x) ≈ I1(x + F(x)). `init` verilirse en kaba seviyede başlangıç olarak kullanılır.
pub fn compute_flow(i0: &ImageF, i1: &ImageF, p: &DisParams, init: Option<&FlowField>) -> FlowField {
    assert_eq!((i0.w, i0.h), (i1.w, i1.h));
    let pyr0 = build_pyramid(i0, p);
    let pyr1 = build_pyramid(i1, p);
    let nlev = pyr0.len();
    let mut flow: Option<FlowField> = None;

    for lev in (0..nlev).rev() {
        let a = &pyr0[lev];
        let b = &pyr1[lev];
        let (w, h) = (a.w, a.h);
        let coarsest = lev == nlev - 1;
        let u_init = match (&flow, coarsest, init) {
            (Some(f), _, _) => f.resize(w, h),
            (None, true, Some(f0)) => f0.resize(w, h),
            _ => FlowField::zeros(w, h),
        };
        let ps = p.patch.min(w).min(h);
        let xs = patch_positions(w, ps, p.stride.min(ps));
        let ys = patch_positions(h, ps, p.stride.min(ps));
        let (gx, gy) = a.gradients();
        let n = ps * ps;
        let search = if coarsest { p.coarse_search } else { 0 };
        let iters = p.iters;
        let mean_norm = p.mean_norm;

        let patches: Vec<(usize, usize)> = ys
            .iter()
            .flat_map(|&y| xs.iter().map(move |&x| (x, y)))
            .collect();

        let results: Vec<(f32, f32, f32)> = patches
            .par_iter()
            .map(|&(px, py)| {
                let mut t = vec![0f32; n];
                let mut tgx = vec![0f32; n];
                let mut tgy = vec![0f32; n];
                let mut k = 0;
                for yy in py..py + ps {
                    for xx in px..px + ps {
                        t[k] = a.at(xx, yy);
                        tgx[k] = gx.at(xx, yy);
                        tgy[k] = gy.at(xx, yy);
                        k += 1;
                    }
                }
                let mt = if mean_norm { t.iter().sum::<f32>() / n as f32 } else { 0.0 };
                // Doku miktarı: desensiz yamada eşleşme rastgeledir; arama yapma,
                // hareketi kaba seviyeden / desenli komşulardan devral.
                let mean_all = t.iter().sum::<f32>() / n as f32;
                let var_t = t.iter().map(|v| (v - mean_all) * (v - mean_all)).sum::<f32>() / n as f32;
                let tex = var_t / (var_t + TEX_VAR);
                let mut h11 = 0f32;
                let mut h12 = 0f32;
                let mut h22 = 0f32;
                for i in 0..n {
                    h11 += tgx[i] * tgx[i];
                    h12 += tgx[i] * tgy[i];
                    h22 += tgy[i] * tgy[i];
                }
                let reg = 1e-6 * n as f32;
                h11 += reg;
                h22 += reg;
                let det = h11 * h22 - h12 * h12;

                let cx = px as f32 + ps as f32 * 0.5 - 0.5;
                let cy = py as f32 + ps as f32 * 0.5 - 0.5;
                let (mut u0, mut v0) = u_init.sample(cx, cy);
                if var_t < 0.6 * TEX_VAR {
                    return (u0, v0, tex);
                }

                let ssd = |u: f32, v: f32| -> f32 {
                    let mut wsum = 0f32;
                    let mut vals = [0f32; 256];
                    let mut k = 0;
                    for yy in 0..ps {
                        for xx in 0..ps {
                            let s = b.sample((px + xx) as f32 + u, (py + yy) as f32 + v);
                            if k < 256 {
                                vals[k] = s;
                            }
                            wsum += s;
                            k += 1;
                        }
                    }
                    let mw = if mean_norm { wsum / n as f32 } else { 0.0 };
                    let mut e = 0f32;
                    for i in 0..n.min(256) {
                        let d = (vals[i] - mw) - (t[i] - mt);
                        e += d * d;
                    }
                    e
                };

                // En kaba seviyede tam sayı tam arama: başlangıçtan belirgin şekilde
                // daha iyi bir eşleşme yoksa başlangıçta kal (küçük hareket tercih edilir)
                if search > 0 {
                    let e_init = ssd(u0, v0);
                    let mut best = f32::MAX;
                    let (bu, bv) = (u0, v0);
                    let (mut cu, mut cv) = (u0, v0);
                    for dy in -search..=search {
                        for dx in -search..=search {
                            if dx == 0 && dy == 0 {
                                continue;
                            }
                            let pen = 1.0 + 0.004 * (dx * dx + dy * dy) as f32;
                            let e = ssd(bu + dx as f32, bv + dy as f32) * pen;
                            if e < best {
                                best = e;
                                cu = bu + dx as f32;
                                cv = bv + dy as f32;
                            }
                        }
                    }
                    if best < 0.85 * e_init {
                        u0 = cu;
                        v0 = cv;
                    }
                }

                if det.abs() < 1e-12 {
                    return (u0, v0, tex);
                }
                let e0 = ssd(u0, v0);
                let (mut u, mut v) = (u0, v0);
                let mut warped = vec![0f32; n];
                for _ in 0..iters {
                    let mut k = 0;
                    let mut wsum = 0f32;
                    for yy in 0..ps {
                        for xx in 0..ps {
                            let s = b.sample((px + xx) as f32 + u, (py + yy) as f32 + v);
                            warped[k] = s;
                            wsum += s;
                            k += 1;
                        }
                    }
                    let mw = if mean_norm { wsum / n as f32 } else { 0.0 };
                    let mut b1 = 0f32;
                    let mut b2 = 0f32;
                    for i in 0..n {
                        let e = (warped[i] - mw) - (t[i] - mt);
                        b1 += tgx[i] * e;
                        b2 += tgy[i] * e;
                    }
                    let du = (h22 * b1 - h12 * b2) / det;
                    let dv = (h11 * b2 - h12 * b1) / det;
                    u -= du;
                    v -= dv;
                    if du * du + dv * dv < 1e-4 {
                        break;
                    }
                }
                // Iraksama ya da aşırı sapma varsa başlangıca dön
                let moved = ((u - u0).powi(2) + (v - v0).powi(2)).sqrt();
                if !u.is_finite() || !v.is_finite() || moved > ps as f32 {
                    return (u0, v0, tex);
                }
                let e1 = ssd(u, v);
                if e1 > e0 {
                    (u0, v0, tex)
                } else {
                    (u, v, tex)
                }
            })
            .collect();

        // Yoğunlaştırma
        let cov_x = covering(&xs, ps, w);
        let cov_y = covering(&ys, ps, h);
        let ncols = xs.len();
        let mut f = FlowField::zeros(w, h);
        f.u.par_chunks_mut(w)
            .zip(f.v.par_chunks_mut(w))
            .enumerate()
            .for_each(|(y, (ru, rv))| {
                for x in 0..w {
                    let i0v = a.at(x, y);
                    let mut su = 0f32;
                    let mut sv = 0f32;
                    let mut sw = 0f32;
                    for &iy in &cov_y[y] {
                        for &ix in &cov_x[x] {
                            let (pu, pv, tex) = results[iy as usize * ncols + ix as usize];
                            let d = (b.sample(x as f32 + pu, y as f32 + pv) - i0v).abs();
                            // desensiz yamaların sözü az geçer
                            let wt = tex.max(0.02) / d.max(0.004);
                            su += wt * pu;
                            sv += wt * pv;
                            sw += wt;
                        }
                    }
                    if sw > 0.0 {
                        ru[x] = su / sw;
                        rv[x] = sv / sw;
                    } else {
                        let (uu, vv) = u_init.sample(x as f32, y as f32);
                        ru[x] = uu;
                        rv[x] = vv;
                    }
                }
            });
        let mut f = f.median3();
        if p.var_iters > 0 {
            variational_refine(a, b, &mut f, p.var_iters);
        }
        flow = Some(f);
    }
    flow.unwrap()
}

/// Varyasyonel iyileştirme (DIS makalesindeki gibi): parlaklık sabitliği + gradyan
/// sabitliği (ışık titremesine dayanıklı) veri terimi ve kenar korumalı düzgünlük
/// terimi, Charbonnier cezalarıyla; kırmızı-siyah SOR ile çözülür.
pub fn variational_refine(i0: &ImageF, i1: &ImageF, f: &mut FlowField, iters: usize) {
    let (w, h) = (f.w, f.h);
    if w < 3 || h < 3 {
        return;
    }
    let n = w * h;
    // OpenCV DIS varsayılanları (0..255 ölçeğinde): alfa=20, gama=10, delta=5
    let (alpha, gamma, delta) = (20.0f32, 10.0f32, 5.0f32);
    let eps2 = 1e-6f32;
    let omega = 1.6f32;
    let s255 = 255.0f32;
    // I1'i mevcut akışla geri çevir; türevler 255 ölçeğinde
    let mut w1 = vec![0f32; n];
    w1.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            let i = y * w + x;
            row[x] = i1.sample(x as f32 + f.u[i], y as f32 + f.v[i]) * s255;
        }
    });
    let i0s: Vec<f32> = i0.data.iter().map(|v| v * s255).collect();
    let grad = |img: &[f32]| -> (Vec<f32>, Vec<f32>) {
        let mut gx = vec![0f32; n];
        let mut gy = vec![0f32; n];
        for y in 0..h {
            for x in 0..w {
                let xm = x.saturating_sub(1);
                let xp = (x + 1).min(w - 1);
                let ym = y.saturating_sub(1);
                let yp = (y + 1).min(h - 1);
                gx[y * w + x] = 0.5 * (img[y * w + xp] - img[y * w + xm]);
                gy[y * w + x] = 0.5 * (img[yp * w + x] - img[ym * w + x]);
            }
        }
        (gx, gy)
    };
    let avg: Vec<f32> = i0s.iter().zip(&w1).map(|(a, b)| 0.5 * (a + b)).collect();
    let (ix, iy) = grad(&avg);
    let it: Vec<f32> = w1.iter().zip(&i0s).map(|(a, b)| a - b).collect();
    let (gx0, gy0) = grad(&i0s);
    let (gx1, gy1) = grad(&w1);
    let gxa: Vec<f32> = gx0.iter().zip(&gx1).map(|(a, b)| 0.5 * (a + b)).collect();
    let gya: Vec<f32> = gy0.iter().zip(&gy1).map(|(a, b)| 0.5 * (a + b)).collect();
    let (ixx, ixy) = grad(&gxa);
    let (_, iyy) = grad(&gya);
    let ixt: Vec<f32> = gx1.iter().zip(&gx0).map(|(a, b)| a - b).collect();
    let iyt: Vec<f32> = gy1.iter().zip(&gy0).map(|(a, b)| a - b).collect();

    let mut du = vec![0f32; n];
    let mut dv = vec![0f32; n];
    let u0 = f.u.clone();
    let v0 = f.v.clone();
    // her yinelemede: ağırlıkları güncelle, sonra kırmızı-siyah SOR adımları
    for _ in 0..iters {
        // veri terimi ağırlıkları
        let mut wd = vec![0f32; n];
        let mut wg = vec![0f32; n];
        for i in 0..n {
            let r = ix[i] * du[i] + iy[i] * dv[i] + it[i];
            wd[i] = delta / (r * r + eps2).sqrt().max(1e-3) * 0.5;
            let rx = ixx[i] * du[i] + ixy[i] * dv[i] + ixt[i];
            let ry = ixy[i] * du[i] + iyy[i] * dv[i] + iyt[i];
            wg[i] = gamma / (rx * rx + ry * ry + eps2).sqrt().max(1e-3) * 0.5;
        }
        // düzgünlük ağırlıkları (piksel başına, komşuyla ortalanır)
        let mut ws = vec![0f32; n];
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                let xp = (x + 1).min(w - 1);
                let yp = (y + 1).min(h - 1);
                let ux = u0[y * w + xp] + du[y * w + xp] - u0[i] - du[i];
                let uy = u0[yp * w + x] + du[yp * w + x] - u0[i] - du[i];
                let vx = v0[y * w + xp] + dv[y * w + xp] - v0[i] - dv[i];
                let vy = v0[yp * w + x] + dv[yp * w + x] - v0[i] - dv[i];
                ws[i] = alpha * 0.5 / (ux * ux + uy * uy + vx * vx + vy * vy + 1e-4).sqrt();
            }
        }
        for color in 0..2usize {
            // Kırmızı-siyah: aynı renkteki pikseller yalnızca diğer rengi okur
            let (du_ref, dv_ref) = (&du, &dv);
            let rows: Vec<(usize, Vec<(usize, f32, f32)>)> = (0..h)
                .into_par_iter()
                .map(|y| {
                    let (du, dv) = (du_ref, dv_ref);
                    let mut upd = Vec::with_capacity(w / 2 + 1);
                    let start = (y + color) % 2;
                    let mut x = start;
                    while x < w {
                        let i = y * w + x;
                        let mut sw = 0f32;
                        let mut su = 0f32;
                        let mut sv = 0f32;
                        let nbs = [
                            (x > 0, i.wrapping_sub(1)),
                            (x + 1 < w, i + 1),
                            (y > 0, i.wrapping_sub(w)),
                            (y + 1 < h, i + w),
                        ];
                        for (ok, j) in nbs {
                            if ok {
                                let wn = 0.5 * (ws[i] + ws[j]);
                                sw += wn;
                                su += wn * (u0[j] + du[j] - u0[i]);
                                sv += wn * (v0[j] + dv[j] - v0[i]);
                            }
                        }
                        // veri terimi katsayıları
                        let a11 = wd[i] * ix[i] * ix[i] + wg[i] * (ixx[i] * ixx[i] + ixy[i] * ixy[i]);
                        let a12 = wd[i] * ix[i] * iy[i] + wg[i] * (ixx[i] * ixy[i] + ixy[i] * iyy[i]);
                        let a22 = wd[i] * iy[i] * iy[i] + wg[i] * (ixy[i] * ixy[i] + iyy[i] * iyy[i]);
                        let b1 = wd[i] * ix[i] * it[i] + wg[i] * (ixx[i] * ixt[i] + ixy[i] * iyt[i]);
                        let b2 = wd[i] * iy[i] * it[i] + wg[i] * (ixy[i] * ixt[i] + iyy[i] * iyt[i]);
                        let nu = (su - b1 - a12 * dv[i]) / (sw + a11 + 1e-9);
                        let du_new = (1.0 - omega) * du[i] + omega * nu;
                        let nv = (sv - b2 - a12 * du_new) / (sw + a22 + 1e-9);
                        let dv_new = (1.0 - omega) * dv[i] + omega * nv;
                        upd.push((i, du_new, dv_new));
                        x += 2;
                    }
                    (y, upd)
                })
                .collect();
            for (_, upd) in rows {
                for (i, a, b) in upd {
                    du[i] = a;
                    dv[i] = b;
                }
            }
        }
    }
    for i in 0..n {
        // aşırı düzeltmeleri sınırla (doğrusallaştırma yalnızca küçük adımlarda geçerli)
        f.u[i] += du[i].clamp(-2.0, 2.0);
        f.v[i] += dv[i].clamp(-2.0, 2.0);
    }
}

/// Akış alanının ileri-geri tutarlılık hatası: |F01(x) + F10(x + F01(x))|
pub fn consistency_error(f01: &FlowField, f10: &FlowField) -> Vec<f32> {
    let (w, h) = (f01.w, f01.h);
    let mut out = vec![0f32; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            let i = y * w + x;
            let (u, v) = (f01.u[i], f01.v[i]);
            let (bu, bv) = f10.sample(x as f32 + u, y as f32 + v);
            row[x] = ((u + bu).powi(2) + (v + bv).powi(2)).sqrt();
        }
    });
    out
}
