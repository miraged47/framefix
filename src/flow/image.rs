//! Basit kayan noktalı tek kanallı görüntü ve akış alanı yardımcıları.

use rayon::prelude::*;

#[derive(Clone, Debug)]
pub struct ImageF {
    pub w: usize,
    pub h: usize,
    pub data: Vec<f32>,
}

impl ImageF {
    pub fn new(w: usize, h: usize) -> Self {
        ImageF { w, h, data: vec![0.0; w * h] }
    }

    pub fn from_u8(w: usize, h: usize, src: &[u8]) -> Self {
        ImageF {
            w,
            h,
            data: src.iter().map(|&v| v as f32 * (1.0 / 255.0)).collect(),
        }
    }

    #[inline(always)]
    pub fn at(&self, x: usize, y: usize) -> f32 {
        self.data[y * self.w + x]
    }

    #[inline(always)]
    pub fn at_clamped(&self, x: isize, y: isize) -> f32 {
        let xc = x.clamp(0, self.w as isize - 1) as usize;
        let yc = y.clamp(0, self.h as isize - 1) as usize;
        self.data[yc * self.w + xc]
    }

    /// Kenarda sabitlenmiş çift doğrusal örnekleme
    #[inline(always)]
    pub fn sample(&self, x: f32, y: f32) -> f32 {
        let maxx = (self.w - 1) as f32;
        let maxy = (self.h - 1) as f32;
        let x = x.clamp(0.0, maxx);
        let y = y.clamp(0.0, maxy);
        let x0 = x as usize;
        let y0 = y as usize;
        let x1 = (x0 + 1).min(self.w - 1);
        let y1 = (y0 + 1).min(self.h - 1);
        let fx = x - x0 as f32;
        let fy = y - y0 as f32;
        let r0 = y0 * self.w;
        let r1 = y1 * self.w;
        let a = self.data[r0 + x0];
        let b = self.data[r0 + x1];
        let c = self.data[r1 + x0];
        let d = self.data[r1 + x1];
        (a + (b - a) * fx) + ((c + (d - c) * fx) - (a + (b - a) * fx)) * fy
    }

    /// Alan ortalamalı küçültme (kesirli oranlar desteklenir)
    pub fn resize_area(&self, nw: usize, nh: usize) -> ImageF {
        let tmp = resize_area_1d(&self.data, self.w, self.h, nw, true);
        let data = resize_area_1d(&tmp, nw, self.h, nh, false);
        ImageF { w: nw, h: nh, data }
    }

    pub fn resize_bilinear(&self, nw: usize, nh: usize) -> ImageF {
        let sx = self.w as f32 / nw as f32;
        let sy = self.h as f32 / nh as f32;
        let mut out = ImageF::new(nw, nh);
        out.data
            .par_chunks_mut(nw)
            .enumerate()
            .for_each(|(y, row)| {
                let fy = (y as f32 + 0.5) * sy - 0.5;
                for (x, o) in row.iter_mut().enumerate() {
                    let fx = (x as f32 + 0.5) * sx - 0.5;
                    *o = self.sample(fx, fy);
                }
            });
        out
    }

    /// 2 kat küçültme (piramit seviyesi)
    pub fn half(&self) -> ImageF {
        let nw = (self.w / 2).max(1);
        let nh = (self.h / 2).max(1);
        self.resize_area(nw, nh)
    }

    /// 3x3 [1 2 1] ayrılabilir bulanıklaştırma
    pub fn blur3(&self) -> ImageF {
        let (w, h) = (self.w, self.h);
        let mut tmp = vec![0f32; w * h];
        for y in 0..h {
            let r = &self.data[y * w..(y + 1) * w];
            let o = &mut tmp[y * w..(y + 1) * w];
            for x in 0..w {
                let l = r[x.saturating_sub(1)];
                let c = r[x];
                let rr = r[(x + 1).min(w - 1)];
                o[x] = 0.25 * l + 0.5 * c + 0.25 * rr;
            }
        }
        let mut out = vec![0f32; w * h];
        for y in 0..h {
            let up = &tmp[y.saturating_sub(1) * w..];
            let mid = &tmp[y * w..];
            let dn = &tmp[(y + 1).min(h - 1) * w..];
            for x in 0..w {
                out[y * w + x] = 0.25 * up[x] + 0.5 * mid[x] + 0.25 * dn[x];
            }
        }
        ImageF { w, h, data: out }
    }

    /// Sobel türevleri (piksel başına birim)
    pub fn gradients(&self) -> (ImageF, ImageF) {
        let (w, h) = (self.w, self.h);
        let mut gx = ImageF::new(w, h);
        let mut gy = ImageF::new(w, h);
        gx.data
            .par_chunks_mut(w)
            .zip(gy.data.par_chunks_mut(w))
            .enumerate()
            .for_each(|(y, (rx, ry))| {
                let y = y as isize;
                for x in 0..w as isize {
                    let p = |dx: isize, dy: isize| self.at_clamped(x + dx, y + dy);
                    let dx = (p(1, -1) + 2.0 * p(1, 0) + p(1, 1)) - (p(-1, -1) + 2.0 * p(-1, 0) + p(-1, 1));
                    let dy = (p(-1, 1) + 2.0 * p(0, 1) + p(1, 1)) - (p(-1, -1) + 2.0 * p(0, -1) + p(1, -1));
                    rx[x as usize] = dx * 0.125;
                    ry[x as usize] = dy * 0.125;
                }
            });
        (gx, gy)
    }

    pub fn mean(&self) -> f32 {
        self.data.iter().sum::<f32>() / self.data.len().max(1) as f32
    }
}

/// Tek eksende alan ortalamalı yeniden boyutlandırma
fn resize_area_1d(src: &[f32], w: usize, h: usize, n: usize, horizontal: bool) -> Vec<f32> {
    let len = if horizontal { w } else { h };
    if n == len {
        return src.to_vec();
    }
    // Her çıkış örneği için (kaynak indeks, ağırlık) listesi
    let scale = len as f64 / n as f64;
    let mut taps: Vec<Vec<(usize, f32)>> = Vec::with_capacity(n);
    for o in 0..n {
        let a = o as f64 * scale;
        let b = (o + 1) as f64 * scale;
        let mut t = Vec::new();
        if scale >= 1.0 {
            let mut i = a.floor() as usize;
            while (i as f64) < b && i < len {
                let lo = a.max(i as f64);
                let hi = b.min(i as f64 + 1.0);
                if hi > lo {
                    t.push((i, ((hi - lo) / scale) as f32));
                }
                i += 1;
            }
        } else {
            // büyütme: doğrusal
            let c = (o as f64 + 0.5) * scale - 0.5;
            let c = c.clamp(0.0, (len - 1) as f64);
            let i0 = c.floor() as usize;
            let i1 = (i0 + 1).min(len - 1);
            let f = (c - i0 as f64) as f32;
            t.push((i0, 1.0 - f));
            if i1 != i0 {
                t.push((i1, f));
            }
        }
        taps.push(t);
    }
    if horizontal {
        let mut out = vec![0f32; n * h];
        out.par_chunks_mut(n).enumerate().for_each(|(y, row)| {
            let s = &src[y * w..(y + 1) * w];
            for (o, t) in taps.iter().enumerate() {
                row[o] = t.iter().map(|&(i, wt)| s[i] * wt).sum();
            }
        });
        out
    } else {
        let mut out = vec![0f32; w * n];
        out.par_chunks_mut(w).enumerate().for_each(|(o, row)| {
            for &(i, wt) in &taps[o] {
                let s = &src[i * w..(i + 1) * w];
                for x in 0..w {
                    row[x] += s[x] * wt;
                }
            }
        });
        out
    }
}

/// Yoğun hareket (optik akış) alanı: I0(x) ≈ I1(x + F(x))
#[derive(Clone, Debug)]
pub struct FlowField {
    pub w: usize,
    pub h: usize,
    pub u: Vec<f32>,
    pub v: Vec<f32>,
}

impl FlowField {
    pub fn zeros(w: usize, h: usize) -> Self {
        FlowField { w, h, u: vec![0.0; w * h], v: vec![0.0; w * h] }
    }

    #[inline(always)]
    pub fn sample(&self, x: f32, y: f32) -> (f32, f32) {
        let maxx = (self.w - 1) as f32;
        let maxy = (self.h - 1) as f32;
        let x = x.clamp(0.0, maxx);
        let y = y.clamp(0.0, maxy);
        let x0 = x as usize;
        let y0 = y as usize;
        let x1 = (x0 + 1).min(self.w - 1);
        let y1 = (y0 + 1).min(self.h - 1);
        let fx = x - x0 as f32;
        let fy = y - y0 as f32;
        let i00 = y0 * self.w + x0;
        let i01 = y0 * self.w + x1;
        let i10 = y1 * self.w + x0;
        let i11 = y1 * self.w + x1;
        let w00 = (1.0 - fx) * (1.0 - fy);
        let w01 = fx * (1.0 - fy);
        let w10 = (1.0 - fx) * fy;
        let w11 = fx * fy;
        (
            self.u[i00] * w00 + self.u[i01] * w01 + self.u[i10] * w10 + self.u[i11] * w11,
            self.v[i00] * w00 + self.v[i01] * w01 + self.v[i10] * w10 + self.v[i11] * w11,
        )
    }

    /// Yeni boyuta çift doğrusal büyütme; vektörler de ölçeklenir
    pub fn resize(&self, nw: usize, nh: usize) -> FlowField {
        let sx = self.w as f32 / nw as f32;
        let sy = self.h as f32 / nh as f32;
        let mut out = FlowField::zeros(nw, nh);
        out.u
            .par_chunks_mut(nw)
            .zip(out.v.par_chunks_mut(nw))
            .enumerate()
            .for_each(|(y, (ru, rv))| {
                let fy = (y as f32 + 0.5) * sy - 0.5;
                for x in 0..nw {
                    let fx = (x as f32 + 0.5) * sx - 0.5;
                    let (u, v) = self.sample(fx, fy);
                    ru[x] = u / sx;
                    rv[x] = v / sy;
                }
            });
        out
    }

    /// 3x3 medyan süzgeci (aykırı yamaları bastırır)
    pub fn median3(&self) -> FlowField {
        let (w, h) = (self.w, self.h);
        let med = |src: &Vec<f32>| -> Vec<f32> {
            let mut out = vec![0f32; w * h];
            out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
                let mut buf = [0f32; 9];
                for x in 0..w {
                    let mut n = 0;
                    for dy in -1isize..=1 {
                        let yy = (y as isize + dy).clamp(0, h as isize - 1) as usize;
                        for dx in -1isize..=1 {
                            let xx = (x as isize + dx).clamp(0, w as isize - 1) as usize;
                            buf[n] = src[yy * w + xx];
                            n += 1;
                        }
                    }
                    buf.sort_unstable_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                    row[x] = buf[4];
                }
            });
            out
        };
        FlowField { w, h, u: med(&self.u), v: med(&self.v) }
    }
}
