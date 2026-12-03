//! Kare düzeyinde ekleme ve çıkarma.
//!
//! Eksik bir kare için üretilen ara kare, kaynağın sıkıştırılmış akışına yeni bir
//! resim olarak eklenir: tek başına çözülebilen (intra) ve hiçbir karenin
//! başvurmadığı (referans olmayan) bir resim. Gösterim sırası POC (resim sırası
//! sayacı) ile belirlenir; yeni resme komşularının arasında kalan bir POC verilir.
//! Referans olmadığı için kod çözücünün referans durumunu değiştirmez; böylece
//! kaynaktaki tüm kareler hiç dokunulmadan, bit-bit aynı çözülür.
//!
//! Aynı şekilde, başka hiçbir karenin başvurmadığı bir fazla kare akıştan
//! çıkarılabilir. Bunların mümkün olmadığı GOP'lar (ör. çıkarılacak kare referans
//! karesiyse) bütünüyle yeniden kodlanır.
//!
//! HEVC kodlayıcıları (x265) kareleri 0, 1, 2… diye numaralar; araya yer açmak için
//! tüm POC değerleri ikiyle (gerekirse dörtle) çarpılır. Bu, hareket vektörü
//! ölçeklemesindeki yuvarlama yüzünden nadiren sonucu değiştirebilir; her resmin
//! referans uzaklıkları önceden denetlenir, risk varsa bu yol kullanılmaz.

use super::avc::{self, AvcPps, AvcSps};
use super::nal::{self, HevcPps, HevcSps, StRps};
use super::{Kind, Layout};
use anyhow::{anyhow, bail, Result};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

#[derive(Clone, Debug, Default)]
pub struct Pic {
    pub poc: i64,
    pub lsb: i64,
    pub msb: i64,
    /// H.264: nal_ref_idc != 0; HEVC: alt katman referansı olmayan tür değil
    pub is_ref: bool,
    /// akıştan çıkarılabilir (hiçbir resim başvurmuyor)
    pub droppable: bool,
    pub frame_num: u32,
    /// HEVC: sonraki resimlerin POC türetmesinde kullanılan resim (prevTid0Pic)
    pub anchor: bool,
    /// HEVC: kısa dönem referans kümesi (mutlak POC, şimdiki resimde kullanılıyor mu)
    pub rps: Vec<(i64, bool)>,
    pub idr: bool,
    /// H.264: çözümü POC uzaklıklarına bağlı (zamansal doğrudan / örtük ağırlık)
    pub poc_sensitive: bool,
}

pub struct AvcSrc {
    pub sps: AvcSps,
    pub spss: HashMap<u32, AvcSps>,
    pub ppss: HashMap<u32, AvcPps>,
}

pub struct HevcSrc {
    pub sps: HevcSps,
    pub spss: HashMap<u32, HevcSps>,
    pub ppss: HashMap<u32, HevcPps>,
}

pub struct Source {
    pub pics: Vec<Pic>,
    pub avc: Option<AvcSrc>,
    pub hevc: Option<HevcSrc>,
}

/// Uzunluk önekli verinin başından NAL'ları çıkarır (son NAL kesik olabilir)
fn prefix_nals(d: &[u8], len_size: usize) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + len_size <= d.len() {
        let mut n = 0usize;
        for k in 0..len_size {
            n = (n << 8) | d[i + k] as usize;
        }
        i += len_size;
        let e = (i + n).min(d.len());
        out.push(&d[i..e]);
        i += n;
    }
    out
}

fn derive_msb(lsb: i64, prev_lsb: i64, prev_msb: i64, max: i64) -> i64 {
    if lsb < prev_lsb && prev_lsb - lsb >= max / 2 {
        prev_msb + max
    } else if lsb > prev_lsb && lsb - prev_lsb > max / 2 {
        prev_msb - max
    } else {
        prev_msb
    }
}

/// Kaynağın tüm resimlerinin POC ve referans bilgisini çıkarır
pub fn parse_source(l: &Layout, ps_nals: &[Vec<u8>]) -> Result<Source> {
    let mut f = File::open(&l.path)?;
    let mut buf = Vec::new();
    // dilim başlığı örneğin başındadır: önce 4 KB okunur, yetmezse tamamı
    let mut read_prefix = |off: u64, size: u32, full: bool| -> Result<Vec<u8>> {
        let n = if full { size as usize } else { (size as usize).min(4096) };
        buf.resize(n, 0);
        f.seek(SeekFrom::Start(off))?;
        f.read_exact(&mut buf)?;
        Ok(buf.clone())
    };
    match l.kind {
        Kind::Avc => {
            let mut spss = HashMap::new();
            let mut ppss = HashMap::new();
            for n in ps_nals {
                match nal::avc_nal_type(n) {
                    7 => {
                        let s = avc::parse_sps(n)?;
                        spss.insert(s.id, s);
                    }
                    8 => {
                        let p = avc::parse_pps(n)?;
                        ppss.insert(p.id, p);
                    }
                    _ => {}
                }
            }
            if spss.len() != 1 {
                bail!("birden çok SPS");
            }
            let sps = spss.values().next().unwrap().clone();
            let max_lsb = 1i64 << sps.log2_max_poc_lsb;
            let max_fn = 1i64 << sps.log2_max_frame_num;
            let (mut pm, mut pl) = (0i64, 0i64);
            let (mut prev_off, mut prev_fn) = (0i64, 0i64);
            let mut pics = Vec::with_capacity(l.samples.len());
            for s in &l.samples {
                let parse = |d: &[u8]| -> Result<avc::AvcSliceInfo> {
                    let sl = prefix_nals(d, l.len_size)
                        .into_iter()
                        .find(|n| matches!(nal::avc_nal_type(n), 1 | 5))
                        .ok_or_else(|| anyhow!("dilim bulunamadı"))?;
                    avc::slice_info(sl, &spss, &ppss)
                };
                let si = match parse(&read_prefix(s.offset, s.size, false)?) {
                    Ok(x) => x,
                    Err(_) => parse(&read_prefix(s.offset, s.size, true)?)?,
                };
                if si.delta_bottom != 0 {
                    bail!("alan POC farkı desteklenmiyor");
                }
                let mut p = Pic {
                    is_ref: si.nal_ref_idc != 0,
                    droppable: si.nal_ref_idc == 0,
                    frame_num: si.frame_num,
                    idr: si.idr,
                    poc_sensitive: si.temporal_direct || si.implicit_weights,
                    ..Default::default()
                };
                match sps.poc_type {
                    0 => {
                        if si.idr {
                            pm = 0;
                            pl = 0;
                        }
                        let lsb = si.poc_lsb as i64;
                        let msb = derive_msb(lsb, pl, pm, max_lsb);
                        p.lsb = lsb;
                        p.msb = msb;
                        p.poc = msb + lsb;
                        if p.is_ref {
                            pm = msb;
                            pl = lsb;
                        }
                    }
                    2 => {
                        let fnum = si.frame_num as i64;
                        let off = if si.idr {
                            0
                        } else if prev_fn > fnum {
                            prev_off + max_fn
                        } else {
                            prev_off
                        };
                        p.poc = if si.idr {
                            0
                        } else if p.is_ref {
                            2 * (off + fnum)
                        } else {
                            2 * (off + fnum) - 1
                        };
                        prev_off = off;
                        prev_fn = fnum;
                    }
                    _ => bail!("POC türü 1 desteklenmiyor"),
                }
                p.anchor = p.is_ref;
                pics.push(p);
            }
            Ok(Source { pics, avc: Some(AvcSrc { sps, spss, ppss }), hevc: None })
        }
        Kind::Hevc => {
            let mut spss = HashMap::new();
            let mut ppss = HashMap::new();
            for n in ps_nals {
                match nal::hevc_nal_type(n) {
                    nal::HEVC_SPS => {
                        let s = nal::parse_hevc_sps(n)?;
                        spss.insert(s.id, s);
                    }
                    nal::HEVC_PPS => {
                        let p = nal::parse_hevc_pps(n)?;
                        ppss.insert(p.id, p);
                    }
                    _ => {}
                }
            }
            if spss.len() != 1 {
                bail!("birden çok SPS");
            }
            let sps = spss.values().next().unwrap().clone();
            let max_lsb = 1i64 << sps.log2_max_poc_lsb;
            let (mut pl, mut pm) = (0i64, 0i64);
            let mut pics = Vec::with_capacity(l.samples.len());
            let mut max_tid = 0u8;
            let mut tids = Vec::new();
            for (i, s) in l.samples.iter().enumerate() {
                let parse = |d: &[u8]| -> Result<(u8, u8, nal::HevcSlice)> {
                    let sl = prefix_nals(d, l.len_size)
                        .into_iter()
                        .find(|n| nal::hevc_nal_type(n) < 32)
                        .ok_or_else(|| anyhow!("dilim bulunamadı"))?;
                    let t = nal::hevc_nal_type(sl);
                    let tid = (sl.get(1).copied().unwrap_or(1) & 7).saturating_sub(1);
                    let (rbsp, _) = super::bits::unescape(sl.get(2..).ok_or_else(|| anyhow!("kısa dilim"))?);
                    Ok((t, tid, nal::parse_slice(&rbsp, t, &spss, &ppss)?))
                };
                let (t, tid, sh) = match parse(&read_prefix(s.offset, s.size, false)?) {
                    Ok(x) => x,
                    Err(_) => parse(&read_prefix(s.offset, s.size, true)?)?,
                };
                max_tid = max_tid.max(tid);
                tids.push(tid);
                if sh.long_term {
                    bail!("uzun dönem referanslar desteklenmiyor");
                }
                let idr = t == 19 || t == 20;
                let irap = (16..=23).contains(&t);
                let lsb = if idr { 0 } else { sh.poc_lsb as i64 };
                let msb = if idr || (irap && (i == 0 || t <= 18)) { 0 } else { derive_msb(lsb, pl, pm, max_lsb) };
                let slnr = t <= 14 && t % 2 == 0;
                let poc = msb + lsb;
                let p = Pic {
                    poc,
                    lsb,
                    msb,
                    is_ref: !slnr,
                    droppable: false,
                    frame_num: 0,
                    anchor: tid == 0 && !(6..=9).contains(&t) && !slnr,
                    rps: sh.rps.neg.iter().chain(sh.rps.pos.iter()).map(|&(d, u)| (poc + d as i64, u)).collect(),
                    idr,
                    poc_sensitive: false,
                };
                if p.anchor {
                    pl = lsb;
                    pm = msb;
                }
                pics.push(p);
            }
            // alt katman referansı olmayan resimler, en üst katmandaysa çıkarılabilir
            for (p, &tid) in pics.iter_mut().zip(&tids) {
                p.droppable = !p.is_ref && tid == max_tid;
            }
            Ok(Source { pics, avc: None, hevc: Some(HevcSrc { sps, spss, ppss }) })
        }
        Kind::ProRes(_) => Ok(Source { pics: vec![], avc: None, hevc: None }),
    }
}

/// POC'ları `f` ile çarpmak hareket vektörü ölçeklemesini değiştirir mi?
/// Her resmin kullandığı referans uzaklıklarından oluşabilecek tüm (tb, td)
/// çiftleri denetlenir (uzamsal ve zamansal aday ölçeklemesi).
pub fn scaling_safe(pics: &[Pic], f: i64) -> bool {
    if f == 1 {
        return true;
    }
    // H.264: POC yalnızca zamansal doğrudan tahminde ve örtük ağırlıklarda kullanılır
    if pics.iter().any(|p| p.poc_sensitive) {
        return false;
    }
    let by_poc: HashMap<i64, usize> = HashMap::new();
    let mut seen = by_poc;
    let mut cvs_start = 0usize;
    for (i, p) in pics.iter().enumerate() {
        if p.idr {
            seen.clear();
            cvs_start = i;
        }
        let _ = cvs_start;
        let cur: Vec<i64> = p.rps.iter().filter(|r| r.1).map(|r| p.poc - r.0).collect();
        let mut pairs: Vec<(i64, i64)> = Vec::new();
        for &a in &cur {
            for &b in &cur {
                pairs.push((a, b));
            }
        }
        for r in p.rps.iter().filter(|r| r.1) {
            if let Some(&ci) = seen.get(&r.0) {
                let col = &pics[ci];
                for c in col.rps.iter().filter(|x| x.1) {
                    let td = col.poc - c.0;
                    for &tb in &cur {
                        pairs.push((tb, td));
                    }
                }
            }
        }
        for (tb, td) in pairs {
            if td == 0 {
                continue;
            }
            let (tb, td) = (tb as i32, td as i32);
            if nal::dist_scale(tb, td) != nal::dist_scale(tb * f as i32, td * f as i32) {
                return false;
            }
        }
        seen.insert(p.poc, i);
    }
    true
}

/// Akışa eklenecek yeni resim
#[derive(Clone, Debug)]
pub struct NewFrame {
    /// çıktıdaki gösterim konumu
    pub out: usize,
    /// (çarpılmış) POC
    pub poc: i64,
    /// hangi kaynak resimden (çözme sırası) hemen sonra
    pub after: usize,
    /// H.264: frame_num
    pub frame_num: u32,
    /// yazılacak POC lsb
    pub lsb: u32,
    /// HEVC: şimdiki resme göre referans kümesi (tümü "sonrakiler için tutulan")
    pub rps: StRps,
    /// eklenen kareler akışındaki sıra
    pub ins: usize,
}

/// Bir GOP'un kare düzeyinde planı
#[derive(Clone, Debug)]
pub struct GopEdit {
    /// çıkarılan kaynak resimler (çözme sırası)
    pub dropped: Vec<usize>,
    /// akışta kalan ama gösterilmeyen (başka karelerin başvurduğu) resimler — HEVC
    pub hidden: Vec<usize>,
    pub news: Vec<NewFrame>,
    /// kaynak resim (çözme sırası) → çıktı konumu
    pub out_of: HashMap<usize, usize>,
}

/// Bir GOP'un çıktısındaki boşluklar: (önceki kaynak, sonraki kaynak ya da yok, yeni kare çıktı konumları)
pub type Gap = (usize, Option<usize>, Vec<usize>);

/// GOP'un çıktısını incele: tutulan kaynak kareler (gösterim sırası) ve aralarındaki yeni kareler
pub fn gaps_of(run: &[crate::plan::OutFrame], out0: usize) -> Option<(Vec<usize>, Vec<Gap>)> {
    use crate::plan::OutFrame;
    let mut kept = Vec::new();
    let mut gaps: Vec<Gap> = Vec::new();
    let mut pending: Vec<usize> = Vec::new();
    for (k, of) in run.iter().enumerate() {
        match *of {
            OutFrame::Src(j) => {
                if let Some(&last) = kept.last() {
                    if j <= last {
                        return None;
                    }
                    if !pending.is_empty() {
                        gaps.push((last, Some(j), std::mem::take(&mut pending)));
                    }
                } else if !pending.is_empty() {
                    return None;
                }
                kept.push(j);
            }
            OutFrame::Interp { .. } => pending.push(out0 + k),
        }
    }
    if !pending.is_empty() {
        gaps.push((*kept.last()?, None, pending));
    }
    Some((kept, gaps))
}

/// Gereken POC çarpanı: her boşluğa düşen yeni kare için ara POC değeri olmalı
pub fn needed_factor(src: &Source, dec_of: &[usize], gaps: &[Gap]) -> i64 {
    let mut f = 1i64;
    for (a, b, news) in gaps {
        if let Some(b) = b {
            let d = src.pics[dec_of[*b]].poc - src.pics[dec_of[*a]].poc;
            if d <= 0 {
                return i64::MAX;
            }
            while f * d - 1 < news.len() as i64 && f < 8 {
                f *= 2;
            }
        }
    }
    f
}

/// GOP için kare düzeyinde plan; mümkün değilse None.
/// `f`: POC çarpanı, `gop`: [s, e) (gösterim ve çözme aralığı aynı)
#[allow(clippy::too_many_arguments)]
pub fn plan_gop(
    src: &Source,
    dec_of: &[usize],
    disp_of: &[usize],
    gop: (usize, usize),
    kept: &[usize],
    gaps: &[Gap],
    out0: usize,
    run_len: usize,
    f: i64,
    ins_base: usize,
) -> Option<GopEdit> {
    let (s, e) = gop;
    if kept.first() != Some(&s) {
        return None;
    }
    let poc = |disp: usize| src.pics[dec_of[disp]].poc * f;
    let mut dropped = Vec::new();
    let mut hidden = Vec::new();
    {
        let mut ki = 0;
        for j in s..e {
            if ki < kept.len() && kept[ki] == j {
                ki += 1;
            } else {
                let d = dec_of[j];
                if src.pics[d].droppable {
                    dropped.push(d);
                } else if src.hevc.is_some() {
                    // başvurulan resim: akışta kalır, gösterilmez
                    hidden.push(d);
                } else {
                    return None;
                }
            }
        }
    }
    let kept_dec: Vec<usize> = kept.iter().map(|&j| dec_of[j]).collect();
    // akışta bulunan (gösterilen ya da gizli) resim
    let is_kept = |d: usize| -> bool { d >= s && d < e && !dropped.contains(&d) };
    let hidden_pocs: Vec<i64> = hidden.iter().map(|&d| src.pics[d].poc * f).collect();
    let mut news = Vec::new();
    for (a, b, outs) in gaps {
        let lo = poc(*a);
        let n = outs.len() as i64;
        let xs: Vec<i64> = match b {
            Some(b) => {
                let hi = poc(*b);
                // gizli resimlerin POC'ları dolu
                let free: Vec<i64> = (lo + 1..hi).filter(|x| !hidden_pocs.contains(x)).collect();
                if (free.len() as i64) < n {
                    return None;
                }
                let m = free.len() as i64;
                (0..n).map(|q| free[(((q + 1) * (m + 1)) / (n + 1) - 1).clamp(0, m - 1) as usize]).collect()
            }
            None => {
                let top = hidden_pocs.iter().copied().filter(|&x| x > lo).max().unwrap_or(lo);
                (0..n).map(|q| top + q + 1).collect()
            }
        };
        for (q, &x) in xs.iter().enumerate() {
            // gösterimde bundan önce gelen tüm tutulan resimler çözülmüş olmalı
            let after = kept_dec.iter().copied().filter(|&d| src.pics[d].poc * f < x).max()?;
            news.push(NewFrame { out: outs[q], poc: x, after, frame_num: 0, lsb: 0, rps: StRps::default(), ins: 0 });
        }
    }
    if news.is_empty() && dropped.is_empty() && hidden.is_empty() {
        let out_of = (s..e).map(|d| (d, out0 + disp_of[d] - s)).collect();
        return Some(GopEdit { dropped, hidden, news, out_of });
    }
    // her yeni resim için POC/frame_num/RPS
    for nf in news.iter_mut() {
        let x = nf.poc;
        if x < 0 {
            return None;
        }
        if let Some(a) = &src.avc {
            let sps = &a.sps;
            // son referans resim (çözme sırasında, eklemeden önce)
            let prev_ref = (s..=nf.after).rev().find(|&d| is_kept(d) && src.pics[d].is_ref)?;
            let pr = &src.pics[prev_ref];
            nf.frame_num = ((pr.frame_num as i64 + 1) % (1i64 << sps.log2_max_frame_num)) as u32;
            match sps.poc_type {
                0 => {
                    let max = (1i64 << sps.log2_max_poc_lsb) * f;
                    let lsb = x % max;
                    if derive_msb(lsb, pr.lsb * f, pr.msb * f, max) + lsb != x {
                        return None;
                    }
                    nf.lsb = lsb as u32;
                }
                2 if f == 1 => {
                    // POC, frame_num'dan türetilir: tek ek kare, iki referans arasına
                    let next = (nf.after + 1..e).find(|&d| is_kept(d));
                    if !src.pics[nf.after].is_ref || next.map(|d| !src.pics[d].is_ref).unwrap_or(false) {
                        return None;
                    }
                    if 2 * (pr.frame_num as i64 + 1) - 1 + (pr.poc - 2 * pr.frame_num as i64) != x {
                        return None;
                    }
                }
                _ => return None,
            }
        } else if let Some(h) = &src.hevc {
            let max = (1i64 << h.sps.log2_max_poc_lsb) * f;
            let anchor = (s..=nf.after).rev().find(|&d| is_kept(d) && src.pics[d].anchor)?;
            let ap = &src.pics[anchor];
            let lsb = x % max;
            if derive_msb(lsb, ap.lsb * f, ap.msb * f, max) + lsb != x {
                return None;
            }
            nf.lsb = lsb as u32;
            // sonraki kaynak resmin tuttuğu referansları koru
            if let Some(nd) = (nf.after + 1..e).find(|&d| is_kept(d)) {
                let mut r = StRps::default();
                for &(abs, _) in &src.pics[nd].rps {
                    let d = abs * f - x;
                    if d == 0 {
                        return None;
                    }
                    if d < 0 {
                        r.neg.push((d as i32, false));
                    } else {
                        r.pos.push((d as i32, false));
                    }
                }
                nf.rps = r;
            }
        } else {
            return None;
        }
    }
    // H.264 POC türü 2'de iki referans olmayan resim art arda gelemez
    if let Some(a) = &src.avc {
        if a.sps.poc_type == 2 {
            let mut afters: Vec<usize> = news.iter().map(|n| n.after).collect();
            afters.sort();
            if afters.windows(2).any(|w| w[0] == w[1]) || !dropped.is_empty() || !hidden.is_empty() {
                return None;
            }
        }
    }
    news.sort_by_key(|n| n.out);
    for (i, n) in news.iter_mut().enumerate() {
        n.ins = ins_base + i;
    }
    // tutulan kaynak resimlerin çıktı konumları: koşu içinde gösterim sırasıyla
    let mut out_of = HashMap::new();
    let news_out: Vec<usize> = news.iter().map(|n| n.out).collect();
    let mut ki = 0;
    for o in out0..out0 + run_len {
        if news_out.contains(&o) {
            continue;
        }
        out_of.insert(kept_dec[ki], o);
        ki += 1;
    }
    if ki != kept_dec.len() {
        return None;
    }
    Some(GopEdit { dropped, hidden, news, out_of })
}

fn log2_of(f: i64) -> u32 {
    63 - (f.max(1) as u64).leading_zeros()
}

/// x265'in ürettiği IDR dilimini, kaynağın (etkin) SPS'i altında referans olmayan
/// bir TRAIL_N resmine çevirir. Dilim verisi aynen kalır.
pub fn hevc_new_slice(
    nal: &[u8],
    own_spss: &HashMap<u32, HevcSps>,
    own_ppss: &HashMap<u32, HevcPps>,
    src_sps: &HevcSps,
    f: i64,
    new_pps: u32,
    nf: &NewFrame,
) -> Result<Vec<u8>> {
    use super::bits::{unescape, BitWriter};
    let t = nal::hevc_nal_type(nal);
    let payload = nal.get(2..).ok_or_else(|| anyhow!("kısa dilim"))?;
    let (rbsp, pos) = unescape(payload);
    let sh = nal::parse_slice(&rbsp, t, own_spss, own_ppss)?;
    if sh.slice_type != 2 || sh.dependent {
        bail!("eklenen kare I dilimi değil");
    }
    let mut w = BitWriter::new();
    w.bit(sh.first as u32);
    w.ue(new_pps);
    w.copy_bits(&rbsp, sh.pps_bits.1, sh.poc_block[0]);
    w.u(nf.lsb, src_sps.log2_max_poc_lsb + log2_of(f));
    w.bit(0); // short_term_ref_pic_set_sps_flag
    nal::write_st_rps(&mut w, &nf.rps, src_sps.st_rps.len());
    if src_sps.long_term {
        if src_sps.num_lt_sps > 0 {
            w.ue(0);
        }
        w.ue(0);
    }
    if src_sps.temporal_mvp {
        w.bit(1);
    }
    w.copy_bits(&rbsp, sh.poc_block[3], sh.end);
    // NAL başlığı: TRAIL_N, katman 0, TemporalId 0
    Ok(nal::assemble_slice([0x00, 0x01], w, payload, &pos, sh.data_start()))
}

/// Kaynak dilimi yeniden yazar: POC değerini ve referans kümesini `f` ile çarpar;
/// `hide` verilirse resim o PPS'e bağlanır ve pic_output_flag = 0 yapılır
pub fn hevc_rewrite_slice(nal: &[u8], h: &HevcSrc, f: i64, hide: Option<u32>) -> Result<Vec<u8>> {
    use super::bits::{unescape, BitWriter};
    let t = nal::hevc_nal_type(nal);
    if t >= 32 || (f == 1 && hide.is_none()) {
        return Ok(nal.to_vec());
    }
    let payload = &nal[2..];
    let (rbsp, pos) = unescape(payload);
    let sh = nal::parse_slice(&rbsp, t, &h.spss, &h.ppss)?;
    if sh.dependent {
        if hide.is_some() {
            bail!("bağımlı dilim segmentleri gizlenemiyor");
        }
        return Ok(nal.to_vec());
    }
    let idr = t == 19 || t == 20;
    let mut w = BitWriter::new();
    match hide {
        Some(pps) => {
            w.copy_bits(&rbsp, 0, sh.pps_bits.0);
            w.ue(pps);
            w.copy_bits(&rbsp, sh.pps_bits.1, sh.type_end);
            w.bit(0); // pic_output_flag
            let after = sh.output_flag_bit.map(|b| b + 1).unwrap_or(sh.type_end);
            w.copy_bits(&rbsp, after, sh.poc_block[0]);
        }
        None => w.copy_bits(&rbsp, 0, sh.poc_block[0]),
    }
    if !idr && f > 1 {
        w.u(sh.poc_lsb * f as u32, h.sps.log2_max_poc_lsb + log2_of(f));
        w.bit(0);
        let scaled = StRps {
            neg: sh.rps.neg.iter().map(|&(d, u)| (d * f as i32, u)).collect(),
            pos: sh.rps.pos.iter().map(|&(d, u)| (d * f as i32, u)).collect(),
        };
        nal::write_st_rps(&mut w, &scaled, h.sps.st_rps.len());
        w.copy_bits(&rbsp, sh.poc_block[2], sh.end);
    } else {
        w.copy_bits(&rbsp, sh.poc_block[0], sh.end);
    }
    Ok(nal::assemble_slice([nal[0], nal[1]], w, payload, &pos, sh.data_start()))
}

pub fn pow2_log(f: i64) -> u32 {
    log2_of(f)
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::lossless::bits::{BitReader, BitWriter};

    #[test]
    fn st_rps_roundtrip() {
        let r = StRps { neg: vec![(-1, true), (-3, false), (-8, true)], pos: vec![(2, true), (5, false)] };
        let mut w = BitWriter::new();
        nal::write_st_rps(&mut w, &r, 0);
        w.stop_and_align();
        let mut rd = BitReader::new(&w.data);
        let nn = rd.ue().unwrap();
        let np = rd.ue().unwrap();
        assert_eq!((nn, np), (3, 2));
        let mut poc = 0i32;
        for &(d, u) in &r.neg {
            poc -= rd.ue().unwrap() as i32 + 1;
            assert_eq!(poc, d);
            assert_eq!(rd.flag().unwrap(), u);
        }
    }

    #[test]
    fn msb_derivation() {
        assert_eq!(derive_msb(2, 250, 0, 256), 256);
        assert_eq!(derive_msb(250, 2, 256, 256), 0);
        assert_eq!(derive_msb(10, 8, 0, 256), 0);
    }

    #[test]
    fn scale_factor_one_is_safe() {
        assert!(scaling_safe(&[], 1));
        assert_eq!(nal::dist_scale(1, 1), nal::dist_scale(2, 2));
    }
}
