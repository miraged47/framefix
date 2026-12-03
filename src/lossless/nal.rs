//! H.264 / HEVC NAL birimleri: örneklerin bölünmesi, avcC/hvcC kayıtları ve
//! yeniden kodlanan HEVC parçalarının parametre seti kimliklerinin değiştirilmesi.
//!
//! Neden kimlik değişikliği: kopyalanan kaynak kareler ile yeniden kodlanan kareler
//! aynı izde, tek bir örnek tanımı (avcC/hvcC) altında durur. İki kodlayıcının
//! parametre setleri farklı olduğundan ikisi de kayda farklı kimliklerle konur.
//! x264 bunu `sps-id` ile kendisi yapar; x265'te böyle bir seçenek yok, bu yüzden
//! onun VPS/SPS/PPS kimlikleri ve dilim başlıklarındaki PPS kimliği burada
//! bit düzeyinde yeniden yazılır (dilim verisi bayt bayt aynen kalır).

use super::bits::{escape, unescape, BitReader, BitWriter};
use anyhow::{anyhow, bail, Result};
use std::collections::HashMap;

/// Uzunluk önekli örneği NAL birimlerine böler
pub fn split_nals(sample: &[u8], len_size: usize) -> Result<Vec<&[u8]>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < sample.len() {
        if i + len_size > sample.len() {
            bail!("bozuk NAL uzunluğu");
        }
        let mut n = 0usize;
        for k in 0..len_size {
            n = (n << 8) | sample[i + k] as usize;
        }
        i += len_size;
        if i + n > sample.len() {
            bail!("NAL örnek sınırını aşıyor");
        }
        out.push(&sample[i..i + n]);
        i += n;
    }
    Ok(out)
}

pub fn join_nals<T: AsRef<[u8]>>(nals: &[T], len_size: usize) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    for n in nals {
        let n = n.as_ref();
        if len_size < 4 && n.len() >= 1usize << (8 * len_size) {
            bail!("NAL birimi uzunluk alanına sığmıyor");
        }
        for k in (0..len_size).rev() {
            out.push((n.len() >> (8 * k)) as u8);
        }
        out.extend_from_slice(n);
    }
    Ok(out)
}

// ----------------------------------------------------------------------- H.264

pub fn avc_nal_type(nal: &[u8]) -> u8 {
    nal.first().map(|b| b & 0x1f).unwrap_or(0)
}

#[derive(Clone, Debug)]
pub struct AvcC {
    pub version: u8,
    pub profile: u8,
    pub compat: u8,
    pub level: u8,
    pub len_size: usize,
    pub sps: Vec<Vec<u8>>,
    pub pps: Vec<Vec<u8>>,
    /// High profilleri için ek alanlar (aynen korunur)
    pub tail: Vec<u8>,
}

impl AvcC {
    pub fn parse(d: &[u8]) -> Result<AvcC> {
        if d.len() < 7 {
            bail!("kısa avcC");
        }
        let mut i = 5;
        let nsps = (d[i] & 0x1f) as usize;
        i += 1;
        let mut sps = Vec::new();
        for _ in 0..nsps {
            let n = u16::from_be_bytes([*d.get(i).ok_or_else(|| anyhow!("kısa avcC"))?, *d.get(i + 1).unwrap_or(&0)]) as usize;
            sps.push(d.get(i + 2..i + 2 + n).ok_or_else(|| anyhow!("kısa avcC"))?.to_vec());
            i += 2 + n;
        }
        let npps = *d.get(i).ok_or_else(|| anyhow!("kısa avcC"))? as usize;
        i += 1;
        let mut pps = Vec::new();
        for _ in 0..npps {
            let n = u16::from_be_bytes([*d.get(i).ok_or_else(|| anyhow!("kısa avcC"))?, *d.get(i + 1).unwrap_or(&0)]) as usize;
            pps.push(d.get(i + 2..i + 2 + n).ok_or_else(|| anyhow!("kısa avcC"))?.to_vec());
            i += 2 + n;
        }
        Ok(AvcC {
            version: d[0],
            profile: d[1],
            compat: d[2],
            level: d[3],
            len_size: (d[4] & 3) as usize + 1,
            sps,
            pps,
            tail: d[i.min(d.len())..].to_vec(),
        })
    }
    pub fn write(&self) -> Vec<u8> {
        let mut d = vec![self.version, self.profile, self.compat, self.level, 0xfc | (self.len_size as u8 - 1)];
        d.push(0xe0 | self.sps.len() as u8);
        for s in &self.sps {
            d.extend((s.len() as u16).to_be_bytes());
            d.extend(s);
        }
        d.push(self.pps.len() as u8);
        for p in &self.pps {
            d.extend((p.len() as u16).to_be_bytes());
            d.extend(p);
        }
        d.extend(&self.tail);
        d
    }
}

/// SPS: (profile_idc, level_idc, seq_parameter_set_id)
pub fn avc_sps_info(nal: &[u8]) -> Result<(u8, u8, u32)> {
    let (rbsp, _) = unescape(nal.get(1..).ok_or_else(|| anyhow!("boş SPS"))?);
    let mut r = BitReader::new(&rbsp);
    let profile = r.u(8)? as u8;
    r.skip(8)?;
    let level = r.u(8)? as u8;
    let id = r.ue()?;
    Ok((profile, level, id))
}

/// PPS: (pic_parameter_set_id, seq_parameter_set_id)
pub fn avc_pps_ids(nal: &[u8]) -> Result<(u32, u32)> {
    let (rbsp, _) = unescape(nal.get(1..).ok_or_else(|| anyhow!("boş PPS"))?);
    let mut r = BitReader::new(&rbsp);
    Ok((r.ue()?, r.ue()?))
}

// ------------------------------------------------------------------------ HEVC

pub fn hevc_nal_type(nal: &[u8]) -> u8 {
    nal.first().map(|b| (b >> 1) & 0x3f).unwrap_or(63)
}

pub const HEVC_VPS: u8 = 32;
pub const HEVC_SPS: u8 = 33;
pub const HEVC_PPS: u8 = 34;

#[derive(Clone, Debug)]
pub struct HvcArray {
    /// array_completeness + reserved + NAL türü
    pub head: u8,
    pub nals: Vec<Vec<u8>>,
}

impl HvcArray {
    pub fn nal_type(&self) -> u8 {
        self.head & 0x3f
    }
}

#[derive(Clone, Debug)]
pub struct HvcC {
    /// numOfArrays'ten önceki 22 bayt
    pub head: Vec<u8>,
    pub arrays: Vec<HvcArray>,
}

impl HvcC {
    pub fn parse(d: &[u8]) -> Result<HvcC> {
        if d.len() < 23 {
            bail!("kısa hvcC");
        }
        let head = d[..22].to_vec();
        let n = d[22] as usize;
        let mut i = 23;
        let mut arrays = Vec::new();
        let short = || anyhow!("kısa hvcC");
        for _ in 0..n {
            let h = *d.get(i).ok_or_else(short)?;
            let cnt = u16::from_be_bytes([*d.get(i + 1).ok_or_else(short)?, *d.get(i + 2).ok_or_else(short)?]) as usize;
            i += 3;
            let mut nals = Vec::new();
            for _ in 0..cnt {
                let len = u16::from_be_bytes([*d.get(i).ok_or_else(short)?, *d.get(i + 1).ok_or_else(short)?]) as usize;
                nals.push(d.get(i + 2..i + 2 + len).ok_or_else(short)?.to_vec());
                i += 2 + len;
            }
            arrays.push(HvcArray { head: h, nals });
        }
        Ok(HvcC { head, arrays })
    }
    pub fn len_size(&self) -> usize {
        (self.head[21] & 3) as usize + 1
    }
    pub fn write(&self) -> Vec<u8> {
        let mut d = self.head.clone();
        d.push(self.arrays.len() as u8);
        for a in &self.arrays {
            d.push(a.head);
            d.extend((a.nals.len() as u16).to_be_bytes());
            for n in &a.nals {
                d.extend((n.len() as u16).to_be_bytes());
                d.extend(n);
            }
        }
        d
    }
    pub fn nals_of(&self, t: u8) -> Vec<&Vec<u8>> {
        self.arrays.iter().filter(|a| a.nal_type() == t).flat_map(|a| a.nals.iter()).collect()
    }
    /// Aynı türdeki diziye ekler (yoksa yeni dizi açar)
    pub fn add(&mut self, t: u8, nal: Vec<u8>) {
        if let Some(a) = self.arrays.iter_mut().find(|a| a.nal_type() == t) {
            a.nals.push(nal);
        } else {
            self.arrays.push(HvcArray { head: 0x80 | t, nals: vec![nal] });
        }
    }
}

pub fn rbsp_of(nal: &[u8], hdr: usize) -> Result<Vec<u8>> {
    Ok(unescape(nal.get(hdr..).ok_or_else(|| anyhow!("kısa NAL"))?).0)
}

fn profile_tier_level(r: &mut BitReader, max_sub_layers_minus1: u32) -> Result<()> {
    r.skip(96)?; // genel profil/katman/seviye (88 + 8 bit)
    let mut prof = [false; 8];
    let mut lvl = [false; 8];
    for i in 0..max_sub_layers_minus1 as usize {
        prof[i] = r.flag()?;
        lvl[i] = r.flag()?;
    }
    if max_sub_layers_minus1 > 0 {
        for _ in max_sub_layers_minus1..8 {
            r.skip(2)?;
        }
    }
    for i in 0..max_sub_layers_minus1 as usize {
        if prof[i] {
            r.skip(88)?;
        }
        if lvl[i] {
            r.skip(8)?;
        }
    }
    Ok(())
}

fn scaling_list_data(r: &mut BitReader) -> Result<()> {
    for size_id in 0..4 {
        let step = if size_id == 3 { 3 } else { 1 };
        let mut m = 0;
        while m < 6 {
            if !r.flag()? {
                r.ue()?;
            } else {
                let coef = (64).min(1 << (4 + (size_id << 1)));
                if size_id > 1 {
                    r.se()?;
                }
                for _ in 0..coef {
                    r.se()?;
                }
            }
            m += step;
        }
    }
    Ok(())
}

/// Kısa dönem referans resim kümesi: (delta POC, şimdiki resimde kullanılıyor mu)
#[derive(Clone, Debug, Default)]
pub struct StRps {
    pub neg: Vec<(i32, bool)>,
    pub pos: Vec<(i32, bool)>,
}

impl StRps {
    pub fn num_delta(&self) -> usize {
        self.neg.len() + self.pos.len()
    }
    pub fn used_count(&self) -> u32 {
        self.neg.iter().chain(self.pos.iter()).filter(|x| x.1).count() as u32
    }
}

fn st_ref_pic_set(r: &mut BitReader, idx: usize, num_in_sps: usize, sets: &[StRps]) -> Result<StRps> {
    let inter = if idx != 0 { r.flag()? } else { false };
    if inter {
        let delta_idx_minus1 = if idx == num_in_sps { r.ue()? as usize } else { 0 };
        let sign = r.bit()?;
        let abs = r.ue()? as i32 + 1;
        let delta_rps = if sign == 1 { -abs } else { abs };
        let ref_idx = idx.checked_sub(delta_idx_minus1 + 1).ok_or_else(|| anyhow!("geçersiz RPS başvurusu"))?;
        let rf = sets.get(ref_idx).ok_or_else(|| anyhow!("geçersiz RPS başvurusu"))?;
        let n = rf.num_delta();
        let mut used = vec![false; n + 1];
        let mut use_delta = vec![true; n + 1];
        for j in 0..=n {
            used[j] = r.flag()?;
            if !used[j] {
                use_delta[j] = r.flag()?;
            }
        }
        let nn = rf.neg.len();
        let np = rf.pos.len();
        let mut out = StRps::default();
        // 7-61
        for j in (0..np).rev() {
            let d = rf.pos[j].0 + delta_rps;
            if d < 0 && use_delta[nn + j] {
                out.neg.push((d, used[nn + j]));
            }
        }
        if delta_rps < 0 && use_delta[n] {
            out.neg.push((delta_rps, used[n]));
        }
        for j in 0..nn {
            let d = rf.neg[j].0 + delta_rps;
            if d < 0 && use_delta[j] {
                out.neg.push((d, used[j]));
            }
        }
        // 7-62
        for j in (0..nn).rev() {
            let d = rf.neg[j].0 + delta_rps;
            if d > 0 && use_delta[j] {
                out.pos.push((d, used[j]));
            }
        }
        if delta_rps > 0 && use_delta[n] {
            out.pos.push((delta_rps, used[n]));
        }
        for j in 0..np {
            let d = rf.pos[j].0 + delta_rps;
            if d > 0 && use_delta[nn + j] {
                out.pos.push((d, used[nn + j]));
            }
        }
        Ok(out)
    } else {
        let nn = r.ue()? as usize;
        let np = r.ue()? as usize;
        if nn > 16 || np > 16 {
            bail!("geçersiz RPS");
        }
        let mut out = StRps::default();
        let mut poc = 0i32;
        for _ in 0..nn {
            poc -= r.ue()? as i32 + 1;
            out.neg.push((poc, r.flag()?));
        }
        poc = 0;
        for _ in 0..np {
            poc += r.ue()? as i32 + 1;
            out.pos.push((poc, r.flag()?));
        }
        Ok(out)
    }
}

#[derive(Clone, Debug)]
pub struct HevcSps {
    pub id: u32,
    pub vps_id: u32,
    pub profile_idc: u32,
    pub chroma_array_type: u32,
    pub separate_colour_plane: bool,
    pub log2_max_poc_lsb: u32,
    pub st_rps: Vec<StRps>,
    pub long_term: bool,
    pub num_lt_sps: u32,
    pub lt_used_sps: Vec<bool>,
    pub temporal_mvp: bool,
    pub sao: bool,
    pub pic_size_in_ctbs: u32,
    /// bit konumları (RBSP içinde): sps_seq_parameter_set_id başlangıcı ve sonu
    pub id_bits: (usize, usize),
    /// log2_max_pic_order_cnt_lsb_minus4 alanının başı ile alt katman sıralama
    /// bilgisinin sonu arası: [poc başı, poc sonu, sıralama sonu]
    pub order_bits: [usize; 3],
    pub ordering_present: bool,
    pub max_sub_layers_minus1: u32,
    /// (max_dec_pic_buffering_minus1, max_num_reorder_pics, max_latency_increase_plus1)
    pub ordering: Vec<(u32, u32, u32)>,
    /// Kesit verisinin çözümünü etkileyen kodlama araçları (karşılaştırma için)
    pub tools: Vec<u32>,
}

pub fn parse_hevc_sps(nal: &[u8]) -> Result<HevcSps> {
    let rbsp = rbsp_of(nal, 2)?;
    let mut r = BitReader::new(&rbsp);
    let vps_id = r.u(4)?;
    let max_sub = r.u(3)?;
    r.skip(1)?;
    let ptl = r.pos();
    profile_tier_level(&mut r, max_sub)?;
    let profile_idc = {
        let mut q = BitReader::new(&rbsp);
        q.skip(ptl + 3)?;
        q.u(5)?
    };
    let p0 = r.pos();
    let id = r.ue()?;
    let id_bits = (p0, r.pos());
    let chroma = r.ue()?;
    let mut sep = false;
    if chroma == 3 {
        sep = r.flag()?;
    }
    let w = r.ue()?;
    let h = r.ue()?;
    if r.flag()? {
        for _ in 0..4 {
            r.ue()?;
        }
    }
    let bd_luma = r.ue()?;
    let bd_chroma = r.ue()?;
    let o0 = r.pos();
    let log2_max_poc_lsb = r.ue()? + 4;
    let o1 = r.pos();
    let ordering_present = r.flag()?;
    let start = if ordering_present { 0 } else { max_sub };
    let mut ordering = Vec::new();
    for _ in start..=max_sub {
        ordering.push((r.ue()?, r.ue()?, r.ue()?));
    }
    let o2 = r.pos();
    let log2_min_cb = r.ue()? + 3;
    let log2_diff_cb = r.ue()?;
    let log2_min_tb = r.ue()?;
    let log2_diff_tb = r.ue()?;
    let th_inter = r.ue()?;
    let th_intra = r.ue()?;
    let scaling = r.flag()?;
    let mut scaling_data = false;
    if scaling {
        scaling_data = r.flag()?;
        if scaling_data {
            scaling_list_data(&mut r)?;
        }
    }
    let amp = r.flag()?;
    let sao = r.flag()?;
    let pcm = r.flag()?;
    if pcm {
        r.skip(8)?;
        r.ue()?;
        r.ue()?;
        r.skip(1)?;
    }
    let nst = r.ue()? as usize;
    if nst > 64 {
        bail!("geçersiz SPS");
    }
    let mut st_rps: Vec<StRps> = Vec::new();
    for i in 0..nst {
        let s = st_ref_pic_set(&mut r, i, nst, &st_rps)?;
        st_rps.push(s);
    }
    let long_term = r.flag()?;
    let mut num_lt_sps = 0;
    let mut lt_used_sps = Vec::new();
    if long_term {
        num_lt_sps = r.ue()?;
        for _ in 0..num_lt_sps {
            r.skip(log2_max_poc_lsb as usize)?;
            lt_used_sps.push(r.flag()?);
        }
    }
    let temporal_mvp = r.flag()?;
    let strong = r.flag()?;
    let ctb = log2_min_cb + log2_diff_cb;
    let ctb_size = 1u32 << ctb;
    let pic_size_in_ctbs = w.div_ceil(ctb_size) * h.div_ceil(ctb_size);
    let tools = vec![
        chroma,
        sep as u32,
        w,
        h,
        bd_luma,
        bd_chroma,
        log2_min_cb,
        log2_diff_cb,
        log2_min_tb,
        log2_diff_tb,
        th_inter,
        th_intra,
        scaling as u32,
        scaling_data as u32,
        amp as u32,
        sao as u32,
        pcm as u32,
        strong as u32,
    ];
    Ok(HevcSps {
        id,
        vps_id,
        profile_idc,
        chroma_array_type: if sep { 0 } else { chroma },
        separate_colour_plane: sep,
        log2_max_poc_lsb,
        st_rps,
        long_term,
        num_lt_sps,
        lt_used_sps,
        temporal_mvp,
        sao,
        pic_size_in_ctbs,
        id_bits,
        order_bits: [o0, o1, o2],
        ordering_present,
        max_sub_layers_minus1: max_sub,
        ordering,
        tools,
    })
}

#[derive(Clone, Debug)]
pub struct HevcPps {
    pub id: u32,
    pub sps_id: u32,
    pub dependent_slices: bool,
    pub output_flag: bool,
    pub extra_bits: u32,
    pub cabac_init_present: bool,
    pub num_ref_l0_default: u32,
    pub num_ref_l1_default: u32,
    pub slice_chroma_qp_offsets: bool,
    pub weighted_pred: bool,
    pub weighted_bipred: bool,
    pub tiles: bool,
    pub wpp: bool,
    pub loop_filter_across_slices: bool,
    pub deblock_override_enabled: bool,
    pub deblock_disabled: bool,
    pub lists_mod: bool,
    pub header_ext: bool,
    pub chroma_qp_offset_list: bool,
    /// pps_seq_parameter_set_id'nin bittiği bit
    pub ids_end: usize,
}

pub fn parse_hevc_pps(nal: &[u8]) -> Result<HevcPps> {
    let rbsp = rbsp_of(nal, 2)?;
    let mut r = BitReader::new(&rbsp);
    let id = r.ue()?;
    let sps_id = r.ue()?;
    let ids_end = r.pos();
    let dependent_slices = r.flag()?;
    let output_flag = r.flag()?;
    let extra_bits = r.u(3)?;
    r.skip(1)?; // sign data hiding
    let cabac_init_present = r.flag()?;
    let num_ref_l0_default = r.ue()? + 1;
    let num_ref_l1_default = r.ue()? + 1;
    r.se()?;
    r.skip(1)?; // constrained intra
    let transform_skip = r.flag()?;
    if r.flag()? {
        r.ue()?;
    }
    r.se()?;
    r.se()?;
    let slice_chroma_qp_offsets = r.flag()?;
    let weighted_pred = r.flag()?;
    let weighted_bipred = r.flag()?;
    r.skip(1)?; // transquant bypass
    let tiles = r.flag()?;
    let wpp = r.flag()?;
    if tiles {
        let cols = r.ue()?;
        let rows = r.ue()?;
        if !r.flag()? {
            for _ in 0..cols {
                r.ue()?;
            }
            for _ in 0..rows {
                r.ue()?;
            }
        }
        r.skip(1)?;
    }
    let loop_filter_across_slices = r.flag()?;
    let mut deblock_override_enabled = false;
    let mut deblock_disabled = false;
    if r.flag()? {
        deblock_override_enabled = r.flag()?;
        deblock_disabled = r.flag()?;
        if !deblock_disabled {
            r.se()?;
            r.se()?;
        }
    }
    if r.flag()? {
        scaling_list_data(&mut r)?;
    }
    let lists_mod = r.flag()?;
    r.ue()?;
    let header_ext = r.flag()?;
    let mut chroma_qp_offset_list = false;
    if r.flag()? {
        let range = r.flag()?;
        let multi = r.flag()?;
        let d3 = r.flag()?;
        let scc = r.flag()?;
        let _ = r.u(4)?;
        if multi || d3 || scc {
            bail!("HEVC uzantıları desteklenmiyor");
        }
        if range {
            if transform_skip {
                r.ue()?;
            }
            r.skip(1)?;
            chroma_qp_offset_list = r.flag()?;
        }
    }
    Ok(HevcPps {
        id,
        sps_id,
        dependent_slices,
        output_flag,
        extra_bits,
        cabac_init_present,
        num_ref_l0_default,
        num_ref_l1_default,
        slice_chroma_qp_offsets,
        weighted_pred,
        weighted_bipred,
        tiles,
        wpp,
        loop_filter_across_slices,
        deblock_override_enabled,
        deblock_disabled,
        lists_mod,
        header_ext,
        chroma_qp_offset_list,
        ids_end,
    })
}

fn ceil_log2(v: u32) -> u32 {
    if v <= 1 {
        0
    } else {
        32 - (v - 1).leading_zeros()
    }
}

fn pred_weight_table(r: &mut BitReader, chroma: u32, l0: u32, l1: Option<u32>) -> Result<()> {
    r.ue()?;
    if chroma != 0 {
        r.se()?;
    }
    for n in std::iter::once(l0).chain(l1) {
        let mut lw = vec![false; n as usize];
        let mut cw = vec![false; n as usize];
        for x in lw.iter_mut() {
            *x = r.flag()?;
        }
        if chroma != 0 {
            for x in cw.iter_mut() {
                *x = r.flag()?;
            }
        }
        for i in 0..n as usize {
            if lw[i] {
                r.se()?;
                r.se()?;
            }
            if cw[i] {
                for _ in 0..2 {
                    r.se()?;
                    r.se()?;
                }
            }
        }
    }
    Ok(())
}

/// Çözümlenmiş HEVC dilim başlığı (bit konumları RBSP içinde)
#[derive(Clone, Debug)]
pub struct HevcSlice {
    pub nal_type: u8,
    pub first: bool,
    pub dependent: bool,
    pub pps_id: u32,
    pub pps_bits: (usize, usize),
    pub slice_type: u32,
    /// slice_type'tan hemen sonraki bit (pic_output_flag'in yeri)
    pub type_end: usize,
    /// PPS'te output_flag_present_flag varsa pic_output_flag'in konumu
    pub output_flag_bit: Option<usize>,
    /// IDR olmayan resimlerde POC/RPS bloğu: [başlangıç, POC lsb sonu, RPS sonu, blok sonu)
    /// IDR'de dört değer de aynı konumu gösterir (blok yok)
    pub poc_block: [usize; 4],
    pub poc_lsb: u32,
    /// şimdiki resmin kısa dönem referans kümesi
    pub rps: StRps,
    pub long_term: bool,
    /// byte_alignment()'tan hemen önceki bit
    pub end: usize,
}

impl HevcSlice {
    /// İlk dilim segmentinden sonraki dilim verisinin (RBSP) başladığı bayt
    pub fn data_start(&self) -> usize {
        self.end / 8 + 1
    }
}

/// Dilim başlığını çözümler
pub fn parse_slice(rbsp: &[u8], nal_type: u8, spss: &HashMap<u32, HevcSps>, ppss: &HashMap<u32, HevcPps>) -> Result<HevcSlice> {
    let mut r = BitReader::new(rbsp);
    let first = r.flag()?;
    if (16..=23).contains(&nal_type) {
        r.skip(1)?;
    }
    let p0 = r.pos();
    let pps_id = r.ue()?;
    let pps_bits = (p0, r.pos());
    let pps = ppss.get(&pps_id).ok_or_else(|| anyhow!("PPS {pps_id} yok"))?;
    let sps = spss.get(&pps.sps_id).ok_or_else(|| anyhow!("SPS {} yok", pps.sps_id))?;
    let mut dependent = false;
    if !first {
        if pps.dependent_slices {
            dependent = r.flag()?;
        }
        r.skip(ceil_log2(sps.pic_size_in_ctbs) as usize)?;
    }
    let mut slice_type = 2;
    let mut type_end = r.pos();
    let mut output_flag_bit = None;
    let mut poc_block = [r.pos(); 4];
    let mut poc_lsb = 0;
    let mut rps = StRps::default();
    let mut long_term = false;
    if !dependent {
        r.skip(pps.extra_bits as usize)?;
        slice_type = r.ue()?; // 0 B, 1 P, 2 I
        type_end = r.pos();
        if pps.output_flag {
            output_flag_bit = Some(r.pos());
            r.skip(1)?;
        }
        if sps.separate_colour_plane {
            r.skip(2)?;
        }
        poc_block = [r.pos(); 4];
        let mut temporal_mvp_slice = false;
        let mut num_pic_total_curr = 0u32;
        if nal_type != 19 && nal_type != 20 {
            poc_lsb = r.u(sps.log2_max_poc_lsb)?;
            poc_block[1] = r.pos();
            let sps_flag = r.flag()?;
            rps = if !sps_flag {
                let n = sps.st_rps.len();
                st_ref_pic_set(&mut r, n, n, &sps.st_rps)?
            } else {
                let n = sps.st_rps.len() as u32;
                let idx = if n > 1 { r.u(ceil_log2(n))? } else { 0 };
                sps.st_rps.get(idx as usize).cloned().ok_or_else(|| anyhow!("geçersiz RPS indeksi"))?
            };
            poc_block[2] = r.pos();
            num_pic_total_curr += rps.used_count();
            if sps.long_term {
                let num_lt_sps = if sps.num_lt_sps > 0 { r.ue()? } else { 0 };
                let num_lt_pics = r.ue()?;
                long_term = num_lt_sps + num_lt_pics > 0;
                for i in 0..(num_lt_sps + num_lt_pics) {
                    if i < num_lt_sps {
                        let idx = if sps.num_lt_sps > 1 { r.u(ceil_log2(sps.num_lt_sps))? } else { 0 };
                        if sps.lt_used_sps.get(idx as usize).copied().unwrap_or(false) {
                            num_pic_total_curr += 1;
                        }
                    } else {
                        r.skip(sps.log2_max_poc_lsb as usize)?;
                        if r.flag()? {
                            num_pic_total_curr += 1;
                        }
                    }
                    if r.flag()? {
                        r.ue()?;
                    }
                }
            }
            if sps.temporal_mvp {
                temporal_mvp_slice = r.flag()?;
            }
            poc_block[3] = r.pos();
        }
        let mut sao_luma = false;
        let mut sao_chroma = false;
        if sps.sao {
            sao_luma = r.flag()?;
            if sps.chroma_array_type != 0 {
                sao_chroma = r.flag()?;
            }
        }
        if slice_type == 0 || slice_type == 1 {
            let mut l0 = pps.num_ref_l0_default;
            let mut l1 = pps.num_ref_l1_default;
            if r.flag()? {
                l0 = r.ue()? + 1;
                if slice_type == 0 {
                    l1 = r.ue()? + 1;
                }
            }
            if pps.lists_mod && num_pic_total_curr > 1 {
                let bits = ceil_log2(num_pic_total_curr) as usize;
                if r.flag()? {
                    r.skip(bits * l0 as usize)?;
                }
                if slice_type == 0 && r.flag()? {
                    r.skip(bits * l1 as usize)?;
                }
            }
            if slice_type == 0 {
                r.skip(1)?;
            }
            if pps.cabac_init_present {
                r.skip(1)?;
            }
            if temporal_mvp_slice {
                let mut from_l0 = true;
                if slice_type == 0 {
                    from_l0 = r.flag()?;
                }
                if (from_l0 && l0 > 1) || (!from_l0 && l1 > 1) {
                    r.ue()?;
                }
            }
            if (pps.weighted_pred && slice_type == 1) || (pps.weighted_bipred && slice_type == 0) {
                pred_weight_table(&mut r, sps.chroma_array_type, l0, if slice_type == 0 { Some(l1) } else { None })?;
            }
            r.ue()?; // five_minus_max_num_merge_cand
        }
        r.se()?; // slice_qp_delta
        if pps.slice_chroma_qp_offsets {
            r.se()?;
            r.se()?;
        }
        if pps.chroma_qp_offset_list {
            r.skip(1)?;
        }
        let mut override_flag = false;
        if pps.deblock_override_enabled {
            override_flag = r.flag()?;
        }
        let mut deblock_disabled = pps.deblock_disabled;
        if override_flag {
            deblock_disabled = r.flag()?;
            if !deblock_disabled {
                r.se()?;
                r.se()?;
            }
        }
        if pps.loop_filter_across_slices && (sao_luma || sao_chroma || !deblock_disabled) {
            r.skip(1)?;
        }
    }
    if pps.tiles || pps.wpp {
        let n = r.ue()?;
        if n > 0 {
            let len = r.ue()? + 1;
            if len > 32 {
                bail!("geçersiz giriş noktası uzunluğu");
            }
            r.skip(len as usize * n as usize)?;
        }
    }
    if pps.header_ext {
        let n = r.ue()?;
        r.skip(8 * n as usize)?;
    }
    let end = r.pos();
    // byte_alignment(): 1 ve ardından sıfırlar
    if r.bit()? != 1 {
        bail!("dilim başlığı hizalaması tutmadı");
    }
    while r.pos() % 8 != 0 {
        if r.bit()? != 0 {
            bail!("dilim başlığı hizalaması tutmadı");
        }
    }
    Ok(HevcSlice { nal_type, first, dependent, pps_id, pps_bits, slice_type, type_end, output_flag_bit, poc_block, poc_lsb, rps, long_term, end })
}

/// Açık (SPS'e başvurmayan) kısa dönem RPS yazar. `idx`: SPS'teki küme sayısı
pub fn write_st_rps(w: &mut BitWriter, rps: &StRps, idx: usize) {
    if idx != 0 {
        w.bit(0); // inter_ref_pic_set_prediction_flag
    }
    let mut neg = rps.neg.clone();
    let mut pos = rps.pos.clone();
    neg.sort_by(|a, b| b.0.cmp(&a.0));
    pos.sort_by(|a, b| a.0.cmp(&b.0));
    w.ue(neg.len() as u32);
    w.ue(pos.len() as u32);
    let mut prev = 0i32;
    for (d, u) in neg {
        w.ue((prev - d - 1) as u32);
        w.bit(u as u32);
        prev = d;
    }
    prev = 0;
    for (d, u) in pos {
        w.ue((d - prev - 1) as u32);
        w.bit(u as u32);
        prev = d;
    }
}

/// Yeni dilim NAL'ı: başlık RBSP bitleri + özgün dilim verisi (kaçışlı hâliyle)
pub fn assemble_slice(nal_hdr: [u8; 2], header: BitWriter, payload: &[u8], pos: &[usize], data_start: usize) -> Vec<u8> {
    let mut header = header;
    header.stop_and_align();
    let mut out = nal_hdr.to_vec();
    out.extend(escape(&header.data));
    if data_start < pos.len() {
        out.extend_from_slice(&payload[pos[data_start]..]);
    }
    out
}

/// HEVC SPS'i yeniden yazar: POC lsb alanını `poc_extra` bit uzatır, DPB boyutunu
/// `dpb_extra` artırır (çözülen görüntüleri etkilemez)
pub fn hevc_sps_rewrite(nal: &[u8], poc_extra: u32, dpb_extra: u32) -> Result<Vec<u8>> {
    let sps = parse_hevc_sps(nal)?;
    let rbsp = rbsp_of(nal, 2)?;
    let stop = BitReader::trailing_stop_bit(&rbsp).ok_or_else(|| anyhow!("boş SPS"))?;
    let [o0, _, o2] = sps.order_bits;
    let mut w = BitWriter::new();
    w.copy_bits(&rbsp, 0, o0);
    w.ue(sps.log2_max_poc_lsb - 4 + poc_extra);
    w.bit(sps.ordering_present as u32);
    for &(dec, reorder, lat) in &sps.ordering {
        w.ue(dec + dpb_extra);
        w.ue(reorder);
        w.ue(lat);
    }
    w.copy_bits(&rbsp, o2, stop);
    w.stop_and_align();
    let mut out = nal[..2].to_vec();
    out.extend(escape(&w.data));
    Ok(out)
}

/// VPS'teki DPB boyutlarını `extra` artırır
pub fn hevc_vps_with_bigger_dpb(nal: &[u8], extra: u32) -> Result<Vec<u8>> {
    let rbsp = rbsp_of(nal, 2)?;
    let stop = BitReader::trailing_stop_bit(&rbsp).ok_or_else(|| anyhow!("boş VPS"))?;
    let mut r = BitReader::new(&rbsp);
    r.skip(12)?;
    let max_sub = r.u(3)?;
    r.skip(17)?;
    profile_tier_level(&mut r, max_sub)?;
    let o0 = r.pos();
    let present = r.flag()?;
    let start = if present { 0 } else { max_sub };
    let mut ord = Vec::new();
    for _ in start..=max_sub {
        ord.push((r.ue()?, r.ue()?, r.ue()?));
    }
    let o1 = r.pos();
    let mut w = BitWriter::new();
    w.copy_bits(&rbsp, 0, o0);
    w.bit(present as u32);
    for (d, n, l) in ord {
        w.ue(d + extra);
        w.ue(n);
        w.ue(l);
    }
    w.copy_bits(&rbsp, o1, stop);
    w.stop_and_align();
    let mut out = nal[..2].to_vec();
    out.extend(escape(&w.data));
    Ok(out)
}

/// PPS'in kimliğini ve başvurduğu SPS kimliğini değiştirir
pub fn hevc_pps_with_ids(nal: &[u8], pps_id: u32, sps_id: u32) -> Result<Vec<u8>> {
    let p = parse_hevc_pps(nal)?;
    let rbsp = rbsp_of(nal, 2)?;
    let stop = BitReader::trailing_stop_bit(&rbsp).ok_or_else(|| anyhow!("boş PPS"))?;
    let mut w = BitWriter::new();
    w.ue(pps_id);
    w.ue(sps_id);
    w.copy_bits(&rbsp, p.ids_end, stop);
    w.stop_and_align();
    let mut out = nal[..2].to_vec();
    out.extend(escape(&w.data));
    Ok(out)
}

/// PPS'in, dilim başlığında pic_output_flag taşıyan bir kopyası (yeni kimlikle):
/// gizlenecek (gösterilmeyecek) resimler bu PPS'e başvurur
pub fn hevc_pps_with_output_flag(nal: &[u8], new_id: u32) -> Result<Vec<u8>> {
    let p = parse_hevc_pps(nal)?;
    let rbsp = rbsp_of(nal, 2)?;
    let stop = BitReader::trailing_stop_bit(&rbsp).ok_or_else(|| anyhow!("boş PPS"))?;
    let mut w = BitWriter::new();
    w.ue(new_id);
    w.ue(p.sps_id);
    w.copy_bits(&rbsp, p.ids_end, p.ids_end + 1); // dependent_slice_segments_enabled_flag
    w.bit(1); // output_flag_present_flag
    w.copy_bits(&rbsp, p.ids_end + 2, stop);
    w.stop_and_align();
    let mut out = nal[..2].to_vec();
    out.extend(escape(&w.data));
    Ok(out)
}

/// MV ölçekleme katsayısı (H.265 8.5.3.2.7). POC'lar ikiyle çarpıldığında
/// sonuç değişmiyorsa bu uzaklık çifti güvenlidir.
pub fn dist_scale(tb: i32, td: i32) -> i32 {
    let td = td.clamp(-128, 127);
    let tb = tb.clamp(-128, 127);
    if td == 0 {
        return 0;
    }
    let tx = (16384 + (td.abs() >> 1)) / td;
    ((tb * tx + 32) >> 6).clamp(-4096, 4095)
}

/// Yeniden kodlanan bir HEVC parçasının kimliklerini değiştirir
pub struct HevcRewriter {
    /// yeni kimliklerin başlangıcı (VPS, SPS, PPS)
    bases: (u32, u32, u32),
    pub vps_map: HashMap<u32, u32>,
    pub sps_map: HashMap<u32, u32>,
    pub pps_map: HashMap<u32, u32>,
    spss: HashMap<u32, HevcSps>,
    ppss: HashMap<u32, HevcPps>,
}

impl HevcRewriter {
    /// `vps0`/`sps0`/`pps0`: kullanılacak ilk yeni kimlikler
    pub fn new(vps0: u32, sps0: u32, pps0: u32) -> Self {
        HevcRewriter {
            bases: (vps0, sps0, pps0),
            vps_map: HashMap::new(),
            sps_map: HashMap::new(),
            pps_map: HashMap::new(),
            spss: HashMap::new(),
            ppss: HashMap::new(),
        }
    }

    fn map_id(map: &mut HashMap<u32, u32>, old: u32, base: u32, max: u32) -> Result<u32> {
        if let Some(&v) = map.get(&old) {
            return Ok(v);
        }
        let v = base + old;
        if v > max {
            bail!("parametre seti kimliği sınırı aşıldı");
        }
        map.insert(old, v);
        Ok(v)
    }

    /// Parametre setini (VPS/SPS/PPS) yeni kimliklerle yeniden yazar
    pub fn rewrite_ps(&mut self, nal: &[u8]) -> Result<Vec<u8>> {
        let bases = self.bases;
        let t = hevc_nal_type(nal);
        let rbsp = rbsp_of(nal, 2)?;
        let stop = BitReader::trailing_stop_bit(&rbsp).ok_or_else(|| anyhow!("boş parametre seti"))?;
        let mut w = BitWriter::new();
        match t {
            HEVC_VPS => {
                let mut r = BitReader::new(&rbsp);
                let old = r.u(4)?;
                let new = Self::map_id(&mut self.vps_map, old, bases.0, 15)?;
                w.u(new, 4);
                w.copy_bits(&rbsp, 4, stop);
            }
            HEVC_SPS => {
                let mut sps = parse_hevc_sps(nal)?;
                let new_vps = Self::map_id(&mut self.vps_map, sps.vps_id, bases.0, 15)?;
                let new_id = Self::map_id(&mut self.sps_map, sps.id, bases.1, 15)?;
                w.u(new_vps, 4);
                w.copy_bits(&rbsp, 4, sps.id_bits.0);
                w.ue(new_id);
                w.copy_bits(&rbsp, sps.id_bits.1, stop);
                // dilim başlıkları eski kimliklerle çözümleneceği için eski kimlikle saklanır
                sps.vps_id = new_vps;
                self.spss.insert(sps.id, sps);
            }
            HEVC_PPS => {
                let pps = parse_hevc_pps(nal)?;
                let new_id = Self::map_id(&mut self.pps_map, pps.id, bases.2, 63)?;
                let new_sps = Self::map_id(&mut self.sps_map, pps.sps_id, bases.1, 15)?;
                w.ue(new_id);
                w.ue(new_sps);
                w.copy_bits(&rbsp, pps.ids_end, stop);
                self.ppss.insert(pps.id, pps);
            }
            _ => return Ok(nal.to_vec()),
        }
        w.stop_and_align();
        let mut out = nal[..2].to_vec();
        out.extend(escape(&w.data));
        Ok(out)
    }

    /// Dilim NAL'ındaki PPS kimliğini değiştirir; dilim verisi aynen kalır
    pub fn rewrite_slice(&self, nal: &[u8]) -> Result<Vec<u8>> {
        let t = hevc_nal_type(nal);
        let payload = nal.get(2..).ok_or_else(|| anyhow!("kısa dilim"))?;
        let (rbsp, pos) = unescape(payload);
        let sh = parse_slice(&rbsp, t, &self.spss, &self.ppss)?;
        let new = *self.pps_map.get(&sh.pps_id).ok_or_else(|| anyhow!("PPS {} eşlenmemiş", sh.pps_id))?;
        let mut w = BitWriter::new();
        w.copy_bits(&rbsp, 0, sh.pps_bits.0);
        w.ue(new);
        w.copy_bits(&rbsp, sh.pps_bits.1, sh.end);
        Ok(assemble_slice([nal[0], nal[1]], w, payload, &pos, sh.data_start()))
    }

    /// Bir örneğin tüm NAL'larını yeniden yazar
    pub fn rewrite_sample(&mut self, sample: &[u8], len_in: usize, len_out: usize) -> Result<Vec<u8>> {
        let nals = split_nals(sample, len_in)?;
        let mut out: Vec<Vec<u8>> = Vec::with_capacity(nals.len());
        for n in nals {
            let t = hevc_nal_type(n);
            out.push(match t {
                0..=31 => self.rewrite_slice(n)?,
                HEVC_VPS | HEVC_SPS | HEVC_PPS => self.rewrite_ps(n)?,
                _ => n.to_vec(),
            });
        }
        join_nals(&out, len_out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hvcc_roundtrip() {
        let mut d = vec![1u8; 22];
        d[21] = 0x0f;
        d.push(2);
        d.extend([0xa0, 0, 1, 0, 3, 0x40, 0x01, 0x0c]);
        d.extend([0xa1, 0, 1, 0, 2, 0x42, 0x01]);
        let h = HvcC::parse(&d).unwrap();
        assert_eq!(h.write(), d);
        assert_eq!(h.len_size(), 4);
        assert_eq!(h.nals_of(HEVC_VPS).len(), 1);
    }

    #[test]
    fn avcc_roundtrip() {
        let d = vec![1u8, 0x4d, 0x40, 0x33, 0xff, 0xe1, 0, 4, 0x67, 0x4d, 0x40, 0x33, 1, 0, 2, 0x68, 0xee];
        let a = AvcC::parse(&d).unwrap();
        assert_eq!(a.write(), d);
        assert_eq!(a.len_size, 4);
    }
}
