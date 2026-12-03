//! Düzlemsel YUV kare tipi ve dönüşümler.
//!
//! Tüm örnekler bit derinliğinden bağımsız olarak `u16` içinde tutulur. Dokunulmayan
//! kareler kodlayıcıya bit-bit aynı gider; RGB dönüşümü yalnızca ekranda gösterim ve
//! (isteğe bağlı) RIFE ara kare üretimi için yapılır.

use crate::flow::image::ImageF;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameFormat {
    pub width: usize,
    pub height: usize,
    pub chroma_sx: u8,
    pub chroma_sy: u8,
    pub bit_depth: u8,
}

impl FrameFormat {
    pub fn chroma_w(&self) -> usize {
        (self.width + (1 << self.chroma_sx) - 1) >> self.chroma_sx
    }
    pub fn chroma_h(&self) -> usize {
        (self.height + (1 << self.chroma_sy) - 1) >> self.chroma_sy
    }
    pub fn plane_dims(&self, p: usize) -> (usize, usize) {
        if p == 0 {
            (self.width, self.height)
        } else {
            (self.chroma_w(), self.chroma_h())
        }
    }
    pub fn max_value(&self) -> f32 {
        ((1u32 << self.bit_depth) - 1) as f32
    }
    pub fn bytes_per_sample(&self) -> usize {
        if self.bit_depth > 8 {
            2
        } else {
            1
        }
    }
    pub fn raw_bytes(&self) -> usize {
        (self.width * self.height + 2 * self.chroma_w() * self.chroma_h()) * self.bytes_per_sample()
    }
}

#[derive(Clone)]
pub struct Frame {
    pub fmt: FrameFormat,
    pub planes: [Vec<u16>; 3],
}

/// YUV <-> RGB dönüşüm parametreleri
#[derive(Clone, Copy, Debug)]
pub struct ColorMatrix {
    pub kr: f32,
    pub kb: f32,
    pub full_range: bool,
}

impl ColorMatrix {
    pub fn new(bt601: bool, full_range: bool) -> Self {
        if bt601 {
            ColorMatrix { kr: 0.299, kb: 0.114, full_range }
        } else {
            ColorMatrix { kr: 0.2126, kb: 0.0722, full_range }
        }
    }
}

impl Frame {
    pub fn new(fmt: FrameFormat) -> Self {
        let ys = fmt.width * fmt.height;
        let cs = fmt.chroma_w() * fmt.chroma_h();
        Frame {
            fmt,
            planes: [vec![0; ys], vec![0; cs], vec![0; cs]],
        }
    }

    pub fn from_raw(fmt: FrameFormat, raw: &[u8]) -> Self {
        let mut f = Frame::new(fmt);
        let bps = fmt.bytes_per_sample();
        let mut off = 0;
        for p in 0..3 {
            let n = f.planes[p].len();
            let src = &raw[off..off + n * bps];
            if bps == 1 {
                for (d, s) in f.planes[p].iter_mut().zip(src) {
                    *d = *s as u16;
                }
            } else {
                for (d, s) in f.planes[p].iter_mut().zip(src.chunks_exact(2)) {
                    *d = u16::from_le_bytes([s[0], s[1]]);
                }
            }
            off += n * bps;
        }
        f
    }

    pub fn write_raw(&self, out: &mut Vec<u8>) {
        out.clear();
        let bps = self.fmt.bytes_per_sample();
        out.reserve(self.fmt.raw_bytes());
        for p in 0..3 {
            if bps == 1 {
                out.extend(self.planes[p].iter().map(|&v| v.min(255) as u8));
            } else {
                for &v in &self.planes[p] {
                    out.extend_from_slice(&v.to_le_bytes());
                }
            }
        }
    }

    /// Parlaklık düzlemini 0..1 aralığında kayan noktalı görüntü olarak verir,
    /// uzun kenar `max_dim` pikseli geçmeyecek şekilde alan ortalamasıyla küçültür.
    pub fn luma_image(&self, max_dim: usize) -> ImageF {
        let (w, h) = (self.fmt.width, self.fmt.height);
        let scale = 1.0 / self.fmt.max_value();
        let full = ImageF {
            w,
            h,
            data: self.planes[0].iter().map(|&v| v as f32 * scale).collect(),
        };
        let long = w.max(h);
        if long <= max_dim || max_dim == 0 {
            return full;
        }
        let f = max_dim as f32 / long as f32;
        let nw = ((w as f32 * f).round() as usize).max(8);
        let nh = ((h as f32 * f).round() as usize).max(8);
        full.resize_area(nw, nh)
    }

    #[inline]
    fn chroma_bilinear(&self, p: usize, x: f32, y: f32) -> f32 {
        // (x, y) parlaklık koordinatı; kroma örneği merkezlenmiş kabul edilir
        let sx = (1 << self.fmt.chroma_sx) as f32;
        let sy = (1 << self.fmt.chroma_sy) as f32;
        let (cw, ch) = self.fmt.plane_dims(1);
        let cx = ((x + 0.5) / sx - 0.5).clamp(0.0, (cw - 1) as f32);
        let cy = ((y + 0.5) / sy - 0.5).clamp(0.0, (ch - 1) as f32);
        let x0 = cx.floor() as usize;
        let y0 = cy.floor() as usize;
        let x1 = (x0 + 1).min(cw - 1);
        let y1 = (y0 + 1).min(ch - 1);
        let fx = cx - x0 as f32;
        let fy = cy - y0 as f32;
        let pl = &self.planes[p];
        let a = pl[y0 * cw + x0] as f32;
        let b = pl[y0 * cw + x1] as f32;
        let c = pl[y1 * cw + x0] as f32;
        let d = pl[y1 * cw + x1] as f32;
        (a * (1.0 - fx) + b * fx) * (1.0 - fy) + (c * (1.0 - fx) + d * fx) * fy
    }

    /// RGB (0..1) değerini verir; (x, y) parlaklık düzleminde tamsayı konum
    #[inline]
    fn rgb_at(&self, x: usize, y: usize, m: &ColorMatrix) -> [f32; 3] {
        let w = self.fmt.width;
        let shift = (self.fmt.bit_depth as i32 - 8) as f32;
        let sc = 2f32.powf(shift);
        let yv = self.planes[0][y * w + x] as f32;
        let u = self.chroma_bilinear(1, x as f32, y as f32);
        let v = self.chroma_bilinear(2, x as f32, y as f32);
        let (yn, cb, cr) = if m.full_range {
            let maxv = self.fmt.max_value();
            let mid = (1u32 << (self.fmt.bit_depth - 1)) as f32;
            (yv / maxv, (u - mid) / maxv, (v - mid) / maxv)
        } else {
            (
                (yv / sc - 16.0) / 219.0,
                (u / sc - 128.0) / 224.0,
                (v / sc - 128.0) / 224.0,
            )
        };
        let kg = 1.0 - m.kr - m.kb;
        let r = yn + 2.0 * (1.0 - m.kr) * cr;
        let b = yn + 2.0 * (1.0 - m.kb) * cb;
        let g = (yn - m.kr * r - m.kb * b) / kg;
        [r, g, b]
    }

    /// Ekranda göstermek için küçültülmüş RGBA8 görüntü (en fazla `max_w` x `max_h`).
    pub fn to_rgba_preview(&self, max_w: usize, max_h: usize, m: &ColorMatrix) -> (usize, usize, Vec<u8>) {
        let (w, h) = (self.fmt.width, self.fmt.height);
        let s = (max_w as f32 / w as f32).min(max_h as f32 / h as f32).min(1.0);
        let ow = ((w as f32 * s).round() as usize).max(1);
        let oh = ((h as f32 * s).round() as usize).max(1);
        let mut out = vec![0u8; ow * oh * 4];
        // Basit kutu-ortalama: her çıkış pikseli için kaynak bloğundan birkaç örnek
        let step_x = w as f32 / ow as f32;
        let step_y = h as f32 / oh as f32;
        let taps = if s < 0.5 { 2 } else { 1 };
        for oy in 0..oh {
            for ox in 0..ow {
                let mut acc = [0f32; 3];
                let mut n = 0.0;
                for ty in 0..taps {
                    for tx in 0..taps {
                        let sx = ((ox as f32 + (tx as f32 + 0.5) / taps as f32) * step_x) as usize;
                        let sy = ((oy as f32 + (ty as f32 + 0.5) / taps as f32) * step_y) as usize;
                        let c = self.rgb_at(sx.min(w - 1), sy.min(h - 1), m);
                        acc[0] += c[0];
                        acc[1] += c[1];
                        acc[2] += c[2];
                        n += 1.0;
                    }
                }
                let i = (oy * ow + ox) * 4;
                for k in 0..3 {
                    out[i + k] = ((acc[k] / n).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                }
                out[i + 3] = 255;
            }
        }
        (ow, oh, out)
    }

    /// Ağ girişi için küçültülmüş düzlemsel RGB (0..1), `nw`×`nh`.
    /// YUV düzlemleri önce alan ortalamasıyla küçültülür (dönüşüm doğrusal olduğundan
    /// RGB'yi küçültmekle aynı sonuç), sonra RGB'ye çevrilir.
    pub fn to_rgb_planar(&self, nw: usize, nh: usize, m: &ColorMatrix) -> [Vec<f32>; 3] {
        use crate::flow::ImageF;
        let plane = |p: usize| -> Vec<f32> {
            let (pw, ph) = self.fmt.plane_dims(p);
            let img = ImageF { w: pw, h: ph, data: self.planes[p].iter().map(|&v| v as f32).collect() };
            if pw >= nw && ph >= nh {
                img.resize_area(nw, nh).data
            } else {
                img.resize_bilinear(nw, nh).data
            }
        };
        let (yp, up, vp) = (plane(0), plane(1), plane(2));
        let maxv = self.fmt.max_value();
        let sc = 2f32.powf(self.fmt.bit_depth as f32 - 8.0);
        let mid = (1u32 << (self.fmt.bit_depth - 1)) as f32;
        let kg = 1.0 - m.kr - m.kb;
        let n = nw * nh;
        let mut out = [vec![0f32; n], vec![0f32; n], vec![0f32; n]];
        for i in 0..n {
            let (yn, cb, cr) = if m.full_range {
                (yp[i] / maxv, (up[i] - mid) / maxv, (vp[i] - mid) / maxv)
            } else {
                ((yp[i] / sc - 16.0) / 219.0, (up[i] / sc - 128.0) / 224.0, (vp[i] / sc - 128.0) / 224.0)
            };
            let r = yn + 2.0 * (1.0 - m.kr) * cr;
            let b = yn + 2.0 * (1.0 - m.kb) * cb;
            let g = (yn - m.kr * r - m.kb * b) / kg;
            out[0][i] = r.clamp(0.0, 1.0);
            out[1][i] = g.clamp(0.0, 1.0);
            out[2][i] = b.clamp(0.0, 1.0);
        }
        out
    }

    /// Tam çözünürlüklü RGB8 (RIFE için)
    pub fn to_rgb8(&self, m: &ColorMatrix) -> Vec<u8> {
        let (w, h) = (self.fmt.width, self.fmt.height);
        let mut out = vec![0u8; w * h * 3];
        for y in 0..h {
            for x in 0..w {
                let c = self.rgb_at(x, y, m);
                let i = (y * w + x) * 3;
                for k in 0..3 {
                    out[i + k] = (c[k].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                }
            }
        }
        out
    }

    /// RGB8'den kare oluşturur (kroma alt örneklemesi kutu ortalamasıyla)
    pub fn from_rgb8(fmt: FrameFormat, rgb: &[u8], m: &ColorMatrix) -> Frame {
        let (w, h) = (fmt.width, fmt.height);
        let mut f = Frame::new(fmt);
        let kg = 1.0 - m.kr - m.kb;
        let maxv = fmt.max_value();
        let sc = 2f32.powf(fmt.bit_depth as f32 - 8.0);
        let mid = (1u32 << (fmt.bit_depth - 1)) as f32;
        let mut cbf = vec![0f32; w * h];
        let mut crf = vec![0f32; w * h];
        for i in 0..w * h {
            let r = rgb[i * 3] as f32 / 255.0;
            let g = rgb[i * 3 + 1] as f32 / 255.0;
            let b = rgb[i * 3 + 2] as f32 / 255.0;
            let y = m.kr * r + kg * g + m.kb * b;
            cbf[i] = (b - y) / (2.0 * (1.0 - m.kb));
            crf[i] = (r - y) / (2.0 * (1.0 - m.kr));
            let yq = if m.full_range { y * maxv } else { (16.0 + 219.0 * y) * sc };
            f.planes[0][i] = yq.round().clamp(0.0, maxv) as u16;
        }
        let (cw, ch) = fmt.plane_dims(1);
        let bx = 1usize << fmt.chroma_sx;
        let by = 1usize << fmt.chroma_sy;
        for cy in 0..ch {
            for cx in 0..cw {
                let mut acb = 0.0;
                let mut acr = 0.0;
                let mut n = 0.0;
                for dy in 0..by {
                    for dx in 0..bx {
                        let x = (cx * bx + dx).min(w - 1);
                        let y = (cy * by + dy).min(h - 1);
                        acb += cbf[y * w + x];
                        acr += crf[y * w + x];
                        n += 1.0;
                    }
                }
                let (cb, cr) = (acb / n, acr / n);
                let q = |c: f32| -> u16 {
                    let v = if m.full_range { mid + c * maxv } else { (128.0 + 224.0 * c) * sc };
                    v.round().clamp(0.0, maxv) as u16
                };
                f.planes[1][cy * cw + cx] = q(cb);
                f.planes[2][cy * cw + cx] = q(cr);
            }
        }
        f
    }

    /// İki karenin parlaklık düzlemleri arasındaki PSNR (dB) — testler için
    pub fn psnr_luma(&self, other: &Frame) -> f64 {
        let maxv = self.fmt.max_value() as f64;
        let mut se = 0f64;
        for (a, b) in self.planes[0].iter().zip(&other.planes[0]) {
            let d = *a as f64 - *b as f64;
            se += d * d;
        }
        let mse = se / self.planes[0].len() as f64;
        if mse <= 1e-12 {
            return 99.0;
        }
        10.0 * (maxv * maxv / mse).log10()
    }
}
