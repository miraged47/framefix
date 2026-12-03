//! RIFE 4.26 ara kare ağı (Practical-RIFE, hzwer — MIT lisansı) için saf Rust,
//! CPU üzerinde çıkarım. Ağ yalnızca **hareket alanını ve karışım maskesini**
//! üretmek için kullanılır; son görüntü uygulamanın kendi örneklemesiyle, orijinal
//! YUV düzlemlerinden tam çözünürlükte ve bit derinliğinde oluşturulur.
//!
//! Ağırlık dosyası (`rife426.ffm`): "FFRIFE01", tensör sayısı (u32), her tensör için
//! ad uzunluğu (u16) + ad + boyut sayısı (u8) + boyutlar (u32) + f16 veriler.

use anyhow::{anyhow, bail, ensure, Context, Result};
use rayon::prelude::*;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Kanal-öncelikli (C, H, W) tensör
#[derive(Clone)]
pub struct Tensor {
    pub c: usize,
    pub h: usize,
    pub w: usize,
    pub d: Vec<f32>,
}

impl Tensor {
    pub fn zeros(c: usize, h: usize, w: usize) -> Tensor {
        Tensor { c, h, w, d: vec![0.0; c * h * w] }
    }
    #[inline]
    pub fn plane(&self, c: usize) -> &[f32] {
        let n = self.h * self.w;
        &self.d[c * n..(c + 1) * n]
    }
    pub fn channels(&self, from: usize, to: usize) -> Tensor {
        let n = self.h * self.w;
        Tensor { c: to - from, h: self.h, w: self.w, d: self.d[from * n..to * n].to_vec() }
    }
    pub fn cat(parts: &[&Tensor]) -> Tensor {
        let (h, w) = (parts[0].h, parts[0].w);
        let mut d = Vec::with_capacity(parts.iter().map(|p| p.d.len()).sum());
        let mut c = 0;
        for p in parts {
            assert_eq!((p.h, p.w), (h, w));
            d.extend_from_slice(&p.d);
            c += p.c;
        }
        Tensor { c, h, w, d }
    }
}

#[derive(Clone, Copy)]
struct SendPtr(*mut f32);
unsafe impl Send for SendPtr {}
unsafe impl Sync for SendPtr {}

#[inline]
fn lrelu(v: f32) -> f32 {
    if v >= 0.0 {
        v
    } else {
        0.2 * v
    }
}

/// Evrişim katmanı (ağırlık: co × (ci·k·k), PyTorch sırası)
struct Conv {
    w: Vec<f32>,
    b: Vec<f32>,
    ci: usize,
    co: usize,
    k: usize,
    stride: usize,
    pad: usize,
}

/// Bellek sınırı: im2col tamponu en fazla bu kadar sayı
const COL_BUDGET: usize = 1 << 20;

impl Conv {
    fn forward(&self, x: &Tensor) -> Tensor {
        assert_eq!(x.c, self.ci, "kanal sayısı");
        let (k, s, p) = (self.k, self.stride, self.pad);
        let ho = (x.h + 2 * p - k) / s + 1;
        let wo = (x.w + 2 * p - k) / s + 1;
        let kk = self.ci * k * k;
        let mut out = Tensor::zeros(self.co, ho, wo);
        let rows = (COL_BUDGET / (kk * wo)).max(1);
        let optr = SendPtr(out.d.as_mut_ptr());
        let strips: Vec<usize> = (0..ho).step_by(rows).collect();
        let plane_out = ho * wo;
        strips.par_iter().for_each(|&r0| {
            let optr = optr;
            let r1 = (r0 + rows).min(ho);
            let npx = (r1 - r0) * wo;
            let mut col = vec![0f32; kk * npx];
            for ci in 0..self.ci {
                let inp = x.plane(ci);
                for ky in 0..k {
                    for kx in 0..k {
                        let r = (ci * k + ky) * k + kx;
                        let dst = &mut col[r * npx..(r + 1) * npx];
                        for oy in r0..r1 {
                            let iy = (oy * s + ky) as isize - p as isize;
                            let drow = &mut dst[(oy - r0) * wo..(oy - r0 + 1) * wo];
                            if iy < 0 || iy >= x.h as isize {
                                continue;
                            }
                            let srow = &inp[iy as usize * x.w..(iy as usize + 1) * x.w];
                            for (ox, dv) in drow.iter_mut().enumerate() {
                                let ix = (ox * s + kx) as isize - p as isize;
                                if ix >= 0 && ix < x.w as isize {
                                    *dv = srow[ix as usize];
                                }
                            }
                        }
                    }
                }
            }
            unsafe {
                gemm(self.co, kk, npx, self.w.as_ptr(), col.as_ptr(), optr.0.add(r0 * wo), plane_out);
                for co in 0..self.co {
                    let b = self.b[co];
                    let row = std::slice::from_raw_parts_mut(optr.0.add(co * plane_out + r0 * wo), npx);
                    for v in row {
                        *v += b;
                    }
                }
            }
        });
        out
    }
}

/// 4×4 çekirdek, adım 2, dolgu 1 ters evrişim; dört faz ayrı 2×2 evrişim olarak
struct ConvT {
    /// faz (py*2+px) → co × (ci·4) ağırlık
    ph: [Vec<f32>; 4],
    b: Vec<f32>,
    ci: usize,
    co: usize,
}

/// (çekirdek indeksi, giriş ofseti) — faz 0 ve faz 1 için
const TAPS: [[(usize, isize); 2]; 2] = [[(1, 0), (3, -1)], [(0, 1), (2, 0)]];

impl ConvT {
    fn new(w: &[f32], b: Vec<f32>, ci: usize, co: usize) -> ConvT {
        // PyTorch ağırlık şekli: (ci, co, 4, 4)
        let mk = |py: usize, px: usize| -> Vec<f32> {
            let mut m = vec![0f32; co * ci * 4];
            for o in 0..co {
                for i in 0..ci {
                    for a in 0..2 {
                        for bb in 0..2 {
                            let ky = TAPS[py][a].0;
                            let kx = TAPS[px][bb].0;
                            m[o * ci * 4 + (i * 2 + a) * 2 + bb] = w[((i * co + o) * 4 + ky) * 4 + kx];
                        }
                    }
                }
            }
            m
        };
        ConvT { ph: [mk(0, 0), mk(0, 1), mk(1, 0), mk(1, 1)], b, ci, co }
    }

    fn forward(&self, x: &Tensor) -> Tensor {
        assert_eq!(x.c, self.ci);
        let (h, w) = (x.h, x.w);
        let (ho, wo) = (2 * h, 2 * w);
        let mut out = Tensor::zeros(self.co, ho, wo);
        let kk = self.ci * 4;
        let rows = (COL_BUDGET / (kk * w)).max(1);
        let optr = SendPtr(out.d.as_mut_ptr());
        let jobs: Vec<(usize, usize)> = (0..4).flat_map(|ph| (0..h).step_by(rows).map(move |r| (ph, r))).collect();
        jobs.par_iter().for_each(|&(ph, r0)| {
            let optr = optr;
            let (py, px) = (ph / 2, ph % 2);
            let r1 = (r0 + rows).min(h);
            let npx = (r1 - r0) * w;
            let mut col = vec![0f32; kk * npx];
            for ci in 0..self.ci {
                let inp = x.plane(ci);
                for a in 0..2 {
                    for bb in 0..2 {
                        let r = (ci * 2 + a) * 2 + bb;
                        let dy = TAPS[py][a].1;
                        let dx = TAPS[px][bb].1;
                        let dst = &mut col[r * npx..(r + 1) * npx];
                        for i in r0..r1 {
                            let iy = i as isize + dy;
                            if iy < 0 || iy >= h as isize {
                                continue;
                            }
                            let srow = &inp[iy as usize * w..(iy as usize + 1) * w];
                            let drow = &mut dst[(i - r0) * w..(i - r0 + 1) * w];
                            for (j, dv) in drow.iter_mut().enumerate() {
                                let ix = j as isize + dx;
                                if ix >= 0 && ix < w as isize {
                                    *dv = srow[ix as usize];
                                }
                            }
                        }
                    }
                }
            }
            let mut tmp = vec![0f32; self.co * npx];
            unsafe {
                gemm(self.co, kk, npx, self.ph[ph].as_ptr(), col.as_ptr(), tmp.as_mut_ptr(), npx);
                let plane = ho * wo;
                for co in 0..self.co {
                    let b = self.b[co];
                    for i in r0..r1 {
                        let oy = 2 * i + py;
                        let src = &tmp[co * npx + (i - r0) * w..co * npx + (i - r0 + 1) * w];
                        let base = optr.0.add(co * plane + oy * wo + px);
                        for (j, v) in src.iter().enumerate() {
                            *base.add(2 * j) = v + b;
                        }
                    }
                }
            }
        });
        out
    }
}

/// C (m×n, satır adımı ldc) = A (m×k, satır öncelikli) · B (k×n, satır öncelikli).
/// macOS'ta varsa Accelerate (Apple Silicon'da AMX hızlandırıcı) çalışma anında
/// dlopen ile bulunur; bağlama bağımlılığı yoktur, bulunamaz ya da ilk sınamada
/// yanlış sonuç verirse saf Rust matrixmultiply kullanılır.
unsafe fn gemm(m: usize, k: usize, n: usize, a: *const f32, b: *const f32, c: *mut f32, ldc: usize) {
    #[cfg(target_os = "macos")]
    if let Some(f) = accel::sgemm() {
        f(101, 111, 111, m as i32, n as i32, k as i32, 1.0, a, k as i32, b, n as i32, 0.0, c, ldc as i32);
        return;
    }
    matrixmultiply::sgemm(m, k, n, 1.0, a, k as isize, 1, b, n as isize, 1, 0.0, c, ldc as isize, 1);
}

#[cfg(target_os = "macos")]
mod accel {
    use std::ffi::{c_char, c_int, c_void};
    pub type Sgemm = unsafe extern "C" fn(
        c_int, c_int, c_int, c_int, c_int, c_int, f32, *const f32, c_int, *const f32, c_int, f32, *mut f32, c_int,
    );
    extern "C" {
        fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }

    pub fn sgemm() -> Option<Sgemm> {
        static F: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
        let p = *F.get_or_init(|| unsafe {
            if std::env::var_os("FRAMEFIX_NO_ACCELERATE").is_some() {
                return None;
            }
            let h = dlopen(c"/System/Library/Frameworks/Accelerate.framework/Accelerate".as_ptr(), 1 | 4);
            if h.is_null() {
                return None;
            }
            let s = dlsym(h, c"cblas_sgemm".as_ptr());
            if s.is_null() {
                return None;
            }
            let f: Sgemm = std::mem::transmute(s);
            self_test(f).then_some(s as usize)
        });
        p.map(|a| unsafe { std::mem::transmute::<usize, Sgemm>(a) })
    }

    /// Küçük bir çarpımı saf Rust sonucuyla karşılaştırır
    unsafe fn self_test(f: Sgemm) -> bool {
        let (m, k, n, ldc) = (13usize, 37usize, 29usize, 31usize);
        let a: Vec<f32> = (0..m * k).map(|i| ((i * 7919 % 101) as f32 - 50.0) / 37.0).collect();
        let b: Vec<f32> = (0..k * n).map(|i| ((i * 104729 % 97) as f32 - 48.0) / 29.0).collect();
        let mut c1 = vec![0f32; m * ldc];
        let mut c2 = vec![0f32; m * ldc];
        f(101, 111, 111, m as i32, n as i32, k as i32, 1.0, a.as_ptr(), k as i32, b.as_ptr(), n as i32, 0.0, c1.as_mut_ptr(), ldc as i32);
        matrixmultiply::sgemm(m, k, n, 1.0, a.as_ptr(), k as isize, 1, b.as_ptr(), n as isize, 1, 0.0, c2.as_mut_ptr(), ldc as isize, 1);
        c1.iter().zip(&c2).all(|(x, y)| (x - y).abs() <= 1e-3 * (1.0 + y.abs()))
    }
}

fn pixel_shuffle2(x: &Tensor) -> Tensor {
    let c = x.c / 4;
    let (h, w) = (x.h, x.w);
    let mut out = Tensor::zeros(c, 2 * h, 2 * w);
    out.d.par_chunks_mut(4 * h * w).enumerate().for_each(|(ch, o)| {
        for i in 0..2 {
            for j in 0..2 {
                let src = x.plane(ch * 4 + i * 2 + j);
                for y in 0..h {
                    for xx in 0..w {
                        o[(2 * y + i) * 2 * w + 2 * xx + j] = src[y * w + xx];
                    }
                }
            }
        }
    });
    out
}

/// PyTorch `F.interpolate(..., scale_factor=f, mode="bilinear", align_corners=False)`
/// birebir: çıkış boyutu taban(giriş·f), kaynak = (hedef + 0.5)/f − 0.5 (≥ 0)
fn interp(x: &Tensor, f: f64) -> Tensor {
    if (f - 1.0).abs() < 1e-12 {
        return x.clone();
    }
    let oh = (x.h as f64 * f).floor() as usize;
    let ow = (x.w as f64 * f).floor() as usize;
    let inv = 1.0 / f;
    let src = |o: usize, n: usize| -> (usize, usize, f32) {
        let s = ((o as f64 + 0.5) * inv - 0.5).max(0.0);
        let i0 = (s.floor() as usize).min(n - 1);
        let i1 = (i0 + 1).min(n - 1);
        (i0, i1, (s - i0 as f64) as f32)
    };
    let xs: Vec<(usize, usize, f32)> = (0..ow).map(|o| src(o, x.w)).collect();
    let ys: Vec<(usize, usize, f32)> = (0..oh).map(|o| src(o, x.h)).collect();
    let mut out = Tensor::zeros(x.c, oh, ow);
    out.d.par_chunks_mut(oh * ow).enumerate().for_each(|(c, o)| {
        let p = x.plane(c);
        for (oy, &(y0, y1, ly)) in ys.iter().enumerate() {
            let r0 = &p[y0 * x.w..(y0 + 1) * x.w];
            let r1 = &p[y1 * x.w..(y1 + 1) * x.w];
            for (ox, &(x0, x1, lx)) in xs.iter().enumerate() {
                let a = r0[x0] + (r0[x1] - r0[x0]) * lx;
                let b = r1[x0] + (r1[x1] - r1[x0]) * lx;
                o[oy * ow + ox] = a + (b - a) * ly;
            }
        }
    });
    out
}

/// grid_sample(bilinear, border, align_corners=True) ile geri çözgü: (x + u, y + v)
fn warp(x: &Tensor, flow: &Tensor, fc: usize) -> Tensor {
    let (h, w) = (x.h, x.w);
    let fu = flow.plane(fc);
    let fv = flow.plane(fc + 1);
    let mut out = Tensor::zeros(x.c, h, w);
    let maxx = (w - 1) as f32;
    let maxy = (h - 1) as f32;
    out.d.par_chunks_mut(w).enumerate().for_each(|(row, o)| {
        let c = row / h;
        let y = row % h;
        let p = x.plane(c);
        for xx in 0..w {
            let i = y * w + xx;
            let sx = (xx as f32 + fu[i]).clamp(0.0, maxx);
            let sy = (y as f32 + fv[i]).clamp(0.0, maxy);
            let x0 = sx.floor() as usize;
            let y0 = sy.floor() as usize;
            let x1 = (x0 + 1).min(w - 1);
            let y1 = (y0 + 1).min(h - 1);
            let ax = sx - x0 as f32;
            let ay = sy - y0 as f32;
            let a = p[y0 * w + x0] + (p[y0 * w + x1] - p[y0 * w + x0]) * ax;
            let b = p[y1 * w + x0] + (p[y1 * w + x1] - p[y1 * w + x0]) * ax;
            o[xx] = a + (b - a) * ay;
        }
    });
    out
}

struct ResConv {
    conv: Conv,
    beta: Vec<f32>,
}

struct Block {
    c0: Conv,
    c1: Conv,
    res: Vec<ResConv>,
    last: ConvT,
}

impl Block {
    /// (akış artışı 4 kanal, maske 1, öznitelik 8) — tam çözünürlükte
    fn forward(&self, x: &Tensor, flow: Option<&Tensor>, scale: f64) -> (Tensor, Tensor, Tensor) {
        let mut xi = interp(x, 1.0 / scale);
        if let Some(f) = flow {
            let mut fd = interp(f, 1.0 / scale);
            let k = (1.0 / scale) as f32;
            fd.d.iter_mut().for_each(|v| *v *= k);
            xi = Tensor::cat(&[&xi, &fd]);
        }
        let mut feat = self.c0.forward(&xi);
        feat.d.par_iter_mut().for_each(|v| *v = lrelu(*v));
        let mut feat2 = self.c1.forward(&feat);
        feat2.d.par_iter_mut().for_each(|v| *v = lrelu(*v));
        let mut feat = feat2;
        for r in &self.res {
            let mut y = r.conv.forward(&feat);
            let n = y.h * y.w;
            y.d.par_chunks_mut(n).zip(feat.d.par_chunks(n)).enumerate().for_each(|(c, (yc, xc))| {
                let b = r.beta[c];
                for (a, &xv) in yc.iter_mut().zip(xc) {
                    *a = lrelu(*a * b + xv);
                }
            });
            feat = y;
        }
        let tmp = pixel_shuffle2(&self.last.forward(&feat));
        let tmp = interp(&tmp, scale);
        let mut flow = tmp.channels(0, 4);
        let s = scale as f32;
        flow.d.iter_mut().for_each(|v| *v *= s);
        (flow, tmp.channels(4, 5), tmp.channels(5, 13))
    }
}

struct Head {
    c0: Conv,
    c1: Conv,
    c2: Conv,
    c3: ConvT,
}

impl Head {
    fn forward(&self, x: &Tensor) -> Tensor {
        let mut a = self.c0.forward(x);
        a.d.par_iter_mut().for_each(|v| *v = lrelu(*v));
        let mut b = self.c1.forward(&a);
        b.d.par_iter_mut().for_each(|v| *v = lrelu(*v));
        let mut c = self.c2.forward(&b);
        c.d.par_iter_mut().for_each(|v| *v = lrelu(*v));
        self.c3.forward(&c)
    }
}

/// RIFE çıktısı: ara zamandan iki kareye geri akışlar ve karışım maskesi
pub struct RifeOut {
    /// 0,1: t→kare0 akışı; 2,3: t→kare1 akışı (ağ çözünürlüğünde piksel)
    pub flow: Tensor,
    /// kare0 ağırlığı (0..1)
    pub mask: Tensor,
}

pub struct Rife {
    head: Head,
    blocks: Vec<Block>,
}

fn f16_to_f32(h: u16) -> f32 {
    let s = ((h >> 15) & 1) as u32;
    let e = ((h >> 10) & 0x1f) as u32;
    let m = (h & 0x3ff) as u32;
    let bits = if e == 0 {
        if m == 0 {
            s << 31
        } else {
            // alt-normal
            let mut e2 = 127 - 15 + 1;
            let mut m2 = m;
            while m2 & 0x400 == 0 {
                m2 <<= 1;
                e2 -= 1;
            }
            (s << 31) | ((e2 as u32) << 23) | ((m2 & 0x3ff) << 13)
        }
    } else if e == 31 {
        (s << 31) | (0xff << 23) | (m << 13)
    } else {
        (s << 31) | ((e + 127 - 15) << 23) | (m << 13)
    };
    f32::from_bits(bits)
}

fn read_weights(path: &Path) -> Result<HashMap<String, (Vec<usize>, Vec<f32>)>> {
    let b = std::fs::read(path).with_context(|| format!("model okunamadı: {}", path.display()))?;
    ensure!(b.len() > 12 && &b[..8] == b"FFRIFE01", "model dosyası tanınmadı");
    let mut o = 8;
    let rd_u32 = |o: &mut usize| -> Result<u32> {
        let v = u32::from_le_bytes(b.get(*o..*o + 4).ok_or_else(|| anyhow!("model kısa"))?.try_into()?);
        *o += 4;
        Ok(v)
    };
    let n = rd_u32(&mut o)? as usize;
    let mut m = HashMap::new();
    for _ in 0..n {
        let nl = u16::from_le_bytes(b.get(o..o + 2).ok_or_else(|| anyhow!("model kısa"))?.try_into()?) as usize;
        o += 2;
        let name = String::from_utf8(b.get(o..o + nl).ok_or_else(|| anyhow!("model kısa"))?.to_vec())?;
        o += nl;
        let nd = *b.get(o).ok_or_else(|| anyhow!("model kısa"))? as usize;
        o += 1;
        let mut shape = Vec::with_capacity(nd);
        for _ in 0..nd {
            shape.push(rd_u32(&mut o)? as usize);
        }
        let cnt: usize = shape.iter().product();
        let raw = b.get(o..o + cnt * 2).ok_or_else(|| anyhow!("model kısa"))?;
        o += cnt * 2;
        let data = raw.chunks_exact(2).map(|c| f16_to_f32(u16::from_le_bytes([c[0], c[1]]))).collect();
        m.insert(name, (shape, data));
    }
    Ok(m)
}

impl Rife {
    pub fn load(path: &Path) -> Result<Rife> {
        let mut t = read_weights(path)?;
        let mut take = |name: &str| -> Result<(Vec<usize>, Vec<f32>)> { t.remove(name).ok_or_else(|| anyhow!("modelde eksik: {name}")) };
        let mut conv = |pre: &str, stride: usize| -> Result<Conv> {
            let (sh, w) = take(&format!("{pre}.weight"))?;
            let (_, b) = take(&format!("{pre}.bias"))?;
            ensure!(sh.len() == 4 && sh[2] == sh[3], "{pre} şekli");
            Ok(Conv { w, b, co: sh[0], ci: sh[1], k: sh[2], stride, pad: sh[2] / 2 })
        };
        let c0 = conv("encode.cnn0", 2)?;
        let c1 = conv("encode.cnn1", 1)?;
        let c2 = conv("encode.cnn2", 1)?;
        let mut blocks_raw = Vec::new();
        for i in 0..5 {
            let a = conv(&format!("block{i}.conv0.0.0"), 2)?;
            let b = conv(&format!("block{i}.conv0.1.0"), 2)?;
            let mut res = Vec::new();
            for r in 0..8 {
                let cv = conv(&format!("block{i}.convblock.{r}.conv"), 1)?;
                res.push(cv);
            }
            blocks_raw.push((a, b, res));
        }
        drop(conv);
        let mut convt = |pre: &str| -> Result<ConvT> {
            let (sh, w) = take(&format!("{pre}.weight"))?;
            let (_, b) = take(&format!("{pre}.bias"))?;
            ensure!(sh.len() == 4 && sh[2] == 4 && sh[3] == 4, "{pre} şekli");
            Ok(ConvT::new(&w, b, sh[0], sh[1]))
        };
        let c3 = convt("encode.cnn3")?;
        let mut lasts = Vec::new();
        for i in 0..5 {
            lasts.push(convt(&format!("block{i}.lastconv.0"))?);
        }
        drop(convt);
        let mut blocks = Vec::new();
        for (i, ((a, b, res), last)) in blocks_raw.into_iter().zip(lasts).enumerate() {
            let mut rc = Vec::new();
            for (r, conv) in res.into_iter().enumerate() {
                let (_, beta) = take(&format!("block{i}.convblock.{r}.beta"))?;
                rc.push(ResConv { conv, beta });
            }
            blocks.push(Block { c0: a, c1: b, res: rc, last });
        }
        Ok(Rife { head: Head { c0, c1, c2, c3 }, blocks })
    }

    /// İki RGB (3×H×W, 0..1) kare için t anındaki akış ve maske.
    /// H ve W 128'in katı olmalı (dolgu çağıranın işi).
    pub fn infer(&self, img0: &Tensor, img1: &Tensor, t: f32) -> Result<RifeOut> {
        if img0.h % 128 != 0 || img0.w % 128 != 0 || img0.c != 3 || (img0.c, img0.h, img0.w) != (img1.c, img1.h, img1.w) {
            bail!("RIFE girişi 128'in katı boyutta 3 kanallı olmalı");
        }
        let (h, w) = (img0.h, img0.w);
        let f0 = self.head.forward(img0);
        let f1 = self.head.forward(img1);
        let tmap = Tensor { c: 1, h, w, d: vec![t; h * w] };
        let scales = [16.0, 8.0, 4.0, 2.0, 1.0];
        let x = Tensor::cat(&[img0, img1, &f0, &f1, &tmap]);
        let (mut flow, mut mask, mut feat) = self.blocks[0].forward(&x, None, scales[0]);
        drop(x);
        let mut wimg0 = warp(img0, &flow, 0);
        let mut wimg1 = warp(img1, &flow, 2);
        for i in 1..5 {
            let wf0 = warp(&f0, &flow, 0);
            let wf1 = warp(&f1, &flow, 2);
            let x = Tensor::cat(&[&wimg0, &wimg1, &wf0, &wf1, &tmap, &mask, &feat]);
            drop((wf0, wf1));
            let (fd, m0, ft) = self.blocks[i].forward(&x, Some(&flow), scales[i]);
            flow.d.par_iter_mut().zip(fd.d.par_iter()).for_each(|(a, b)| *a += b);
            mask = m0;
            feat = ft;
            if i < 4 {
                wimg0 = warp(img0, &flow, 0);
                wimg1 = warp(img1, &flow, 2);
            }
        }
        mask.d.par_iter_mut().for_each(|v| *v = 1.0 / (1.0 + (-*v).exp()));
        Ok(RifeOut { flow, mask })
    }

    /// Ağın kendi birleştirdiği RGB görüntü (yalnızca doğrulama/test için)
    pub fn merge_rgb(img0: &Tensor, img1: &Tensor, o: &RifeOut) -> Tensor {
        let a = warp(img0, &o.flow, 0);
        let b = warp(img1, &o.flow, 2);
        let n = a.h * a.w;
        let mut out = a.clone();
        for c in 0..3 {
            for i in 0..n {
                let m = o.mask.d[i];
                out.d[c * n + i] = a.d[c * n + i] * m + b.d[c * n + i] * (1.0 - m);
            }
        }
        out
    }
}

/// Model dosyasını bulur: FRAMEFIX_MODEL_DIR, uygulama paketi (Resources/models),
/// çalıştırılabilir dosyanın yanı (models/), geliştirme klasörü (assets/models).
pub fn find_model() -> Option<PathBuf> {
    static FOUND: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    FOUND.get_or_init(search_model).clone()
}

fn search_model() -> Option<PathBuf> {
    const NAME: &str = "rife426.ffm";
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(d) = std::env::var_os("FRAMEFIX_MODEL_DIR") {
        dirs.push(PathBuf::from(d));
    }
    if let Ok(exe) = std::env::current_exe() {
        let exe = exe.canonicalize().unwrap_or(exe);
        if let Some(dir) = exe.parent() {
            dirs.push(dir.join("../Resources/models"));
            dirs.push(dir.join("models"));
            // geliştirme: target/release/ → depo kökü
            dirs.push(dir.join("../../assets/models"));
        }
    }
    dirs.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/models"));
    dirs.into_iter().map(|d| d.join(NAME)).find(|p| p.is_file())
}

/// Süreç boyunca tek kez yüklenen model
pub fn shared() -> Option<&'static Rife> {
    static MODEL: std::sync::OnceLock<Option<Rife>> = std::sync::OnceLock::new();
    MODEL
        .get_or_init(|| {
            if std::env::var_os("FRAMEFIX_NO_RIFE").is_some() {
                return None;
            }
            let p = find_model()?;
            match Rife::load(&p) {
                Ok(m) => Some(m),
                Err(e) => {
                    eprintln!("RIFE modeli yüklenemedi: {e:#}");
                    None
                }
            }
        })
        .as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rnd(n: usize, seed: u64) -> Vec<f32> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                ((s >> 33) as f32 / (1u64 << 31) as f32) - 0.5
            })
            .collect()
    }

    #[test]
    fn conv_matches_naive() {
        let (ci, co, h, w) = (5, 7, 11, 13);
        for stride in [1, 2] {
            let x = Tensor { c: ci, h, w, d: rnd(ci * h * w, 1) };
            let l = Conv { w: rnd(co * ci * 9, 2), b: rnd(co, 3), ci, co, k: 3, stride, pad: 1 };
            let y = l.forward(&x);
            for o in 0..co {
                for oy in 0..y.h {
                    for ox in 0..y.w {
                        let mut acc = l.b[o];
                        for i in 0..ci {
                            for ky in 0..3 {
                                for kx in 0..3 {
                                    let iy = (oy * stride + ky) as isize - 1;
                                    let ix = (ox * stride + kx) as isize - 1;
                                    if iy >= 0 && ix >= 0 && (iy as usize) < h && (ix as usize) < w {
                                        acc += l.w[((o * ci + i) * 3 + ky) * 3 + kx] * x.d[(i * h + iy as usize) * w + ix as usize];
                                    }
                                }
                            }
                        }
                        let got = y.d[(o * y.h + oy) * y.w + ox];
                        assert!((got - acc).abs() < 1e-4, "{got} {acc}");
                    }
                }
            }
        }
    }

    #[test]
    fn conv_transpose_matches_naive() {
        let (ci, co, h, w) = (4, 3, 5, 6);
        let wt = rnd(ci * co * 16, 4);
        let b = rnd(co, 5);
        let x = Tensor { c: ci, h, w, d: rnd(ci * h * w, 6) };
        let l = ConvT::new(&wt, b.clone(), ci, co);
        let y = l.forward(&x);
        // tanım: out[oy] += in[iy] * w[ky], oy = 2*iy - 1 + ky
        let mut r = vec![0f32; co * 2 * h * 2 * w];
        for o in 0..co {
            for v in r[o * 4 * h * w..(o + 1) * 4 * h * w].iter_mut() {
                *v = b[o];
            }
        }
        for i in 0..ci {
            for o in 0..co {
                for iy in 0..h {
                    for ix in 0..w {
                        for ky in 0..4 {
                            for kx in 0..4 {
                                let oy = (2 * iy + ky) as isize - 1;
                                let ox = (2 * ix + kx) as isize - 1;
                                if oy >= 0 && ox >= 0 && (oy as usize) < 2 * h && (ox as usize) < 2 * w {
                                    r[(o * 2 * h + oy as usize) * 2 * w + ox as usize] +=
                                        x.d[(i * h + iy) * w + ix] * wt[((i * co + o) * 4 + ky) * 4 + kx];
                                }
                            }
                        }
                    }
                }
            }
        }
        for (a, b) in y.d.iter().zip(&r) {
            assert!((a - b).abs() < 1e-4, "{a} {b}");
        }
    }

    #[test]
    fn f16_roundtrip() {
        assert_eq!(f16_to_f32(0x3c00), 1.0);
        assert_eq!(f16_to_f32(0xc000), -2.0);
        assert!((f16_to_f32(0x3555) - 0.33325).abs() < 1e-4);
        assert_eq!(f16_to_f32(0x0000), 0.0);
    }
}
