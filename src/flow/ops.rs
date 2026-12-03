//! Tek kanallı kayan noktalı haritalar için yardımcı işlemler
//! (bulanıklaştırma, minimum süzgeci, delik doldurma, yeniden boyutlandırma).

use super::image::ImageF;
use rayon::prelude::*;

/// Tek geçişli kutu bulanıklaştırma (kenarda ortalama, yarıçap r)
pub fn box_blur(data: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    if r == 0 {
        return data.to_vec();
    }
    let mut tmp = vec![0f32; w * h];
    tmp.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let src = &data[y * w..(y + 1) * w];
        let mut acc = 0f32;
        let mut cnt = 0usize;
        for x in 0..r.min(w) {
            acc += src[x];
            cnt += 1;
        }
        for x in 0..w {
            if x + r < w {
                acc += src[x + r];
                cnt += 1;
            }
            if x > r {
                acc -= src[x - r - 1];
                cnt -= 1;
            }
            row[x] = acc / cnt as f32;
        }
    });
    let mut out = vec![0f32; w * h];
    // dikey: sütun blokları halinde
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let lo = y.saturating_sub(r);
        let hi = (y + r).min(h - 1);
        let inv = 1.0 / (hi - lo + 1) as f32;
        for yy in lo..=hi {
            let s = &tmp[yy * w..(yy + 1) * w];
            for x in 0..w {
                row[x] += s[x];
            }
        }
        for v in row.iter_mut() {
            *v *= inv;
        }
    });
    out
}

/// Gauss'a yakın bulanıklaştırma (üç kutu geçişi)
pub fn gauss_blur(data: &[f32], w: usize, h: usize, sigma: f32) -> Vec<f32> {
    if sigma < 0.3 {
        return data.to_vec();
    }
    // n=3 geçiş için kutu genişliği: sqrt(12σ²/n + 1)
    let wid = (12.0 * sigma * sigma / 3.0 + 1.0).sqrt();
    let r = (((wid - 1.0) / 2.0).round() as usize).max(1);
    let a = box_blur(data, w, h, r);
    let b = box_blur(&a, w, h, r);
    box_blur(&b, w, h, r)
}

/// Minimum süzgeci (kare pencere, yarıçap r) — güveni sorunlu bölgelerin çevresine yayar
pub fn min_filter(data: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    if r == 0 {
        return data.to_vec();
    }
    let mut tmp = vec![0f32; w * h];
    tmp.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let src = &data[y * w..(y + 1) * w];
        for x in 0..w {
            let lo = x.saturating_sub(r);
            let hi = (x + r).min(w - 1);
            row[x] = src[lo..=hi].iter().copied().fold(f32::MAX, f32::min);
        }
    });
    let mut out = vec![0f32; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let lo = y.saturating_sub(r);
        let hi = (y + r).min(h - 1);
        row.copy_from_slice(&tmp[lo * w..(lo + 1) * w]);
        for yy in lo + 1..=hi {
            let s = &tmp[yy * w..(yy + 1) * w];
            for x in 0..w {
                row[x] = row[x].min(s[x]);
            }
        }
    });
    out
}

/// Haritayı küçültüp geri büyüterek düşük frekanslı (çok yumuşak) halini verir
pub fn lowpass(data: &[f32], w: usize, h: usize, factor: usize) -> Vec<f32> {
    let sw = (w / factor).max(2);
    let sh = (h / factor).max(2);
    let img = ImageF { w, h, data: data.to_vec() };
    let small = img.resize_area(sw, sh);
    let small = ImageF { w: sw, h: sh, data: gauss_blur(&small.data, sw, sh, 1.0) };
    small.resize_bilinear(w, h).data
}

/// Ağırlıklı itme-çekme (push-pull) ile delik doldurma.
///
/// `keep`: 0..1, piksel değerinin ne kadar korunacağı (1 = bilinen değer).
/// `pull`: kaba seviyelere taşınırken kullanılacak ağırlık (doldurma tercihi).
/// Birden fazla kanal birlikte doldurulur.
pub fn push_pull(channels: &[&[f32]], keep: &[f32], pull: &[f32], w: usize, h: usize) -> Vec<Vec<f32>> {
    let nc = channels.len();
    // Seviye 0: değerler ve ağırlıklar
    let mut levels: Vec<(usize, usize, Vec<Vec<f32>>, Vec<f32>)> = Vec::new();
    let vals0: Vec<Vec<f32>> = channels.iter().map(|c| c.to_vec()).collect();
    let w0: Vec<f32> = pull.iter().zip(keep).map(|(p, k)| p * (*k > 1e-4) as i32 as f32).collect();
    levels.push((w, h, vals0, w0));
    // Çekme: 2x2 ağırlıklı ortalama
    loop {
        let (cw, ch, ref vals, ref wt) = levels[levels.len() - 1];
        if cw <= 2 && ch <= 2 {
            break;
        }
        let nw = cw.div_ceil(2);
        let nh = ch.div_ceil(2);
        let mut nv = vec![vec![0f32; nw * nh]; nc];
        let mut nwt = vec![0f32; nw * nh];
        for y in 0..nh {
            for x in 0..nw {
                let mut sw = 0f32;
                let mut acc = vec![0f32; nc];
                for dy in 0..2 {
                    for dx in 0..2 {
                        let sx = 2 * x + dx;
                        let sy = 2 * y + dy;
                        if sx >= cw || sy >= ch {
                            continue;
                        }
                        let j = sy * cw + sx;
                        let ww = wt[j];
                        sw += ww;
                        for c in 0..nc {
                            acc[c] += ww * vals[c][j];
                        }
                    }
                }
                let i = y * nw + x;
                if sw > 1e-8 {
                    for c in 0..nc {
                        nv[c][i] = acc[c] / sw;
                    }
                }
                nwt[i] = sw.min(1.0);
            }
        }
        levels.push((nw, nh, nv, nwt));
    }
    // İtme: kabadan inceye; eksik ağırlık kaba seviyeden tamamlanır
    let last = levels.len() - 1;
    for l in (0..last).rev() {
        let (cw, ch, ref cvals, _) = levels[l + 1];
        let coarse: Vec<ImageF> = cvals.iter().map(|v| ImageF { w: cw, h: ch, data: v.clone() }).collect();
        let (fw, fh, ref mut vals, ref wt) = levels[l];
        let kw: Vec<f32> = if l == 0 { keep.iter().map(|k| k.clamp(0.0, 1.0)).collect() } else { wt.clone() };
        for c in 0..nc {
            let sx = cw as f32 / fw as f32;
            let sy = ch as f32 / fh as f32;
            let co = &coarse[c];
            vals[c].par_chunks_mut(fw).enumerate().for_each(|(y, row)| {
                let cy = (y as f32 + 0.5) * sy - 0.5;
                for x in 0..fw {
                    let cx = (x as f32 + 0.5) * sx - 0.5;
                    let k = kw[y * fw + x];
                    row[x] = k * row[x] + (1.0 - k) * co.sample(cx, cy);
                }
            });
        }
    }
    levels.swap_remove(0).2
}

/// Ortanca (yaklaşık: her n'inci örnek)
pub fn approx_median(v: &[f32]) -> f32 {
    let step = (v.len() / 20000).max(1);
    let mut s: Vec<f32> = v.iter().step_by(step).copied().filter(|x| x.is_finite()).collect();
    if s.is_empty() {
        return 0.0;
    }
    let mid = s.len() / 2;
    s.select_nth_unstable_by(mid, |a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    s[mid]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_pull_fills_hole() {
        let (w, h) = (16, 16);
        let mut v = vec![5.0f32; w * h];
        let mut keep = vec![1.0f32; w * h];
        for y in 6..10 {
            for x in 6..10 {
                v[y * w + x] = 0.0;
                keep[y * w + x] = 0.0;
            }
        }
        let out = push_pull(&[&v], &keep, &keep, w, h);
        for y in 0..h {
            for x in 0..w {
                assert!((out[0][y * w + x] - 5.0).abs() < 1e-3);
            }
        }
    }

    #[test]
    fn blur_preserves_constant() {
        let d = vec![2.0f32; 50 * 30];
        let b = gauss_blur(&d, 50, 30, 3.0);
        assert!(b.iter().all(|x| (x - 2.0).abs() < 1e-4));
        let m = min_filter(&d, 50, 30, 2);
        assert!(m.iter().all(|x| (x - 2.0).abs() < 1e-6));
    }
}
