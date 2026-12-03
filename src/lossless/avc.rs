//! H.264 parametre setleri ve dilim başlıkları: kare düzeyinde ekleme için
//! gereken kadarı (SPS/PPS çözümleme, DPB boyutunu büyütme, x264'ün ürettiği
//! IDR karesini referans olmayan bir I karesine çevirme).

use super::bits::{escape, unescape, BitReader, BitWriter};
use anyhow::{anyhow, bail, Result};
use std::collections::HashMap;

#[derive(Clone, Debug)]
pub struct AvcSps {
    pub id: u32,
    pub profile: u32,
    pub chroma_format_idc: u32,
    pub separate_colour_plane: bool,
    pub log2_max_frame_num: u32,
    pub poc_type: u32,
    pub log2_max_poc_lsb: u32,
    pub frame_mbs_only: bool,
    /// log2_max_pic_order_cnt_lsb_minus4 alanının bit aralığı (POC türü 0)
    pub poc_bits: Option<(usize, usize)>,
    /// I dilimlerinin çözümünü etkileyen alanlar (karşılaştırma için)
    pub tools: Vec<u32>,
    /// max_num_reorder_frames ve max_dec_frame_buffering alanlarının bit aralığı (varsa)
    pub restriction: Option<(usize, usize, u32, u32)>,
}

fn scaling_list(r: &mut BitReader, size: usize) -> Result<()> {
    let mut last = 8i32;
    let mut next = 8i32;
    for _ in 0..size {
        if next != 0 {
            let d = r.se()?;
            next = (last + d + 256) % 256;
        }
        last = if next == 0 { last } else { next };
    }
    Ok(())
}

fn hrd(r: &mut BitReader) -> Result<()> {
    let cnt = r.ue()?;
    r.skip(8)?;
    for _ in 0..=cnt {
        r.ue()?;
        r.ue()?;
        r.skip(1)?;
    }
    r.skip(20)?;
    Ok(())
}

pub fn parse_sps(nal: &[u8]) -> Result<AvcSps> {
    let (rbsp, _) = unescape(nal.get(1..).ok_or_else(|| anyhow!("boş SPS"))?);
    let mut r = BitReader::new(&rbsp);
    let profile = r.u(8)?;
    r.skip(16)?;
    let id = r.ue()?;
    let mut chroma = 1;
    let mut sep = false;
    let mut bd = (0, 0);
    let mut qpprime = false;
    let mut scaling = false;
    if matches!(profile, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
        chroma = r.ue()?;
        if chroma == 3 {
            sep = r.flag()?;
        }
        bd = (r.ue()?, r.ue()?);
        qpprime = r.flag()?;
        scaling = r.flag()?;
        if scaling {
            for i in 0..(if chroma != 3 { 8 } else { 12 }) {
                if r.flag()? {
                    scaling_list(&mut r, if i < 6 { 16 } else { 64 })?;
                }
            }
        }
    }
    let log2_max_frame_num = r.ue()? + 4;
    let poc_type = r.ue()?;
    let mut log2_max_poc_lsb = 0;
    let mut poc_bits = None;
    if poc_type == 0 {
        let p0 = r.pos();
        log2_max_poc_lsb = r.ue()? + 4;
        poc_bits = Some((p0, r.pos()));
    } else if poc_type == 1 {
        r.skip(1)?;
        r.se()?;
        r.se()?;
        let n = r.ue()?;
        for _ in 0..n {
            r.se()?;
        }
    }
    r.ue()?; // max_num_ref_frames
    r.skip(1)?; // gaps
    let w = r.ue()?;
    let h = r.ue()?;
    let frame_mbs_only = r.flag()?;
    let mut mbaff = false;
    if !frame_mbs_only {
        mbaff = r.flag()?;
    }
    r.skip(1)?; // direct_8x8_inference
    let mut crop = [0u32; 4];
    if r.flag()? {
        for c in crop.iter_mut() {
            *c = r.ue()?;
        }
    }
    let mut restriction = None;
    if r.flag()? {
        // VUI
        if r.flag()? && r.u(8)? == 255 {
            r.skip(32)?;
        }
        if r.flag()? {
            r.skip(1)?;
        }
        if r.flag()? {
            r.skip(4)?;
            if r.flag()? {
                r.skip(24)?;
            }
        }
        if r.flag()? {
            r.ue()?;
            r.ue()?;
        }
        if r.flag()? {
            r.skip(65)?;
        }
        let nal_hrd = r.flag()?;
        if nal_hrd {
            hrd(&mut r)?;
        }
        let vcl_hrd = r.flag()?;
        if vcl_hrd {
            hrd(&mut r)?;
        }
        if nal_hrd || vcl_hrd {
            r.skip(1)?;
        }
        r.skip(1)?; // pic_struct_present
        if r.flag()? {
            r.skip(1)?;
            r.ue()?;
            r.ue()?;
            r.ue()?;
            r.ue()?;
            let s0 = r.pos();
            let reorder = r.ue()?;
            let dpb = r.ue()?;
            restriction = Some((s0, r.pos(), reorder, dpb));
        }
    }
    let tools = vec![chroma, sep as u32, bd.0, bd.1, qpprime as u32, scaling as u32, w, h, frame_mbs_only as u32, mbaff as u32, crop[0], crop[1], crop[2], crop[3]];
    Ok(AvcSps { id, profile, chroma_format_idc: chroma, separate_colour_plane: sep, log2_max_frame_num, poc_type, log2_max_poc_lsb, frame_mbs_only, poc_bits, tools, restriction })
}

/// SPS'i yeniden yazar: POC lsb alanını `poc_extra` bit uzatır, VUI'deki
/// max_dec_frame_buffering değerini `dpb_extra` artırır (çözülen görüntüyü
/// etkilemez; araya eklenen kareye DPB'de yer açar)
pub fn sps_rewrite(nal: &[u8], poc_extra: u32, dpb_extra: u32) -> Result<Vec<u8>> {
    let sps = parse_sps(nal)?;
    if poc_extra > 0 && sps.poc_bits.is_none() {
        bail!("POC türü 0 değil");
    }
    let (rbsp, _) = unescape(&nal[1..]);
    let stop = BitReader::trailing_stop_bit(&rbsp).ok_or_else(|| anyhow!("boş SPS"))?;
    let mut w = BitWriter::new();
    let mut at = 0;
    if let Some((p0, p1)) = sps.poc_bits {
        w.copy_bits(&rbsp, 0, p0);
        w.ue(sps.log2_max_poc_lsb - 4 + poc_extra);
        at = p1;
    }
    match sps.restriction {
        Some((s0, s1, reorder, dpb)) if dpb_extra > 0 => {
            w.copy_bits(&rbsp, at, s0);
            w.ue(reorder);
            w.ue(dpb + dpb_extra);
            w.copy_bits(&rbsp, s1, stop);
        }
        _ => w.copy_bits(&rbsp, at, stop),
    }
    w.stop_and_align();
    let mut out = vec![nal[0]];
    out.extend(escape(&w.data));
    Ok(out)
}

#[derive(Clone, Debug)]
pub struct AvcPps {
    pub id: u32,
    pub sps_id: u32,
    pub cabac: bool,
    pub bottom_field_poc: bool,
    pub slice_groups: u32,
    pub num_ref_l0: u32,
    pub num_ref_l1: u32,
    pub weighted_pred: bool,
    pub weighted_bipred: u32,
    pub deblocking_control: bool,
    pub redundant_pic_cnt: bool,
    pub ids_end: usize,
}

pub fn parse_pps(nal: &[u8]) -> Result<AvcPps> {
    let (rbsp, _) = unescape(nal.get(1..).ok_or_else(|| anyhow!("boş PPS"))?);
    let mut r = BitReader::new(&rbsp);
    let id = r.ue()?;
    let sps_id = r.ue()?;
    let ids_end = r.pos();
    let cabac = r.flag()?;
    let bottom_field_poc = r.flag()?;
    let slice_groups = r.ue()? + 1;
    if slice_groups > 1 {
        bail!("dilim grupları desteklenmiyor");
    }
    let num_ref_l0 = r.ue()? + 1;
    let num_ref_l1 = r.ue()? + 1;
    let weighted_pred = r.flag()?;
    let weighted_bipred = r.u(2)?;
    r.se()?;
    r.se()?;
    r.se()?;
    let deblocking_control = r.flag()?;
    r.skip(1)?; // constrained_intra_pred
    let redundant_pic_cnt = r.flag()?;
    Ok(AvcPps { id, sps_id, cabac, bottom_field_poc, slice_groups, num_ref_l0, num_ref_l1, weighted_pred, weighted_bipred, deblocking_control, redundant_pic_cnt, ids_end })
}

/// PPS'in kendi kimliğini ve başvurduğu SPS kimliğini değiştirir
pub fn pps_with_ids(nal: &[u8], pps_id: u32, sps_id: u32) -> Result<Vec<u8>> {
    let p = parse_pps(nal)?;
    let (rbsp, _) = unescape(&nal[1..]);
    let stop = BitReader::trailing_stop_bit(&rbsp).ok_or_else(|| anyhow!("boş PPS"))?;
    let mut w = BitWriter::new();
    w.ue(pps_id);
    w.ue(sps_id);
    w.copy_bits(&rbsp, p.ids_end, stop);
    w.stop_and_align();
    let mut out = vec![nal[0]];
    out.extend(escape(&w.data));
    Ok(out)
}

/// Kaynak karelerin dilim başlığı (bit konumları RBSP içinde)
#[derive(Clone, Copy, Debug)]
pub struct AvcSliceInfo {
    pub nal_ref_idc: u8,
    pub idr: bool,
    pub first_mb: u32,
    pub slice_type: u32,
    pub frame_num: u32,
    pub poc_lsb: u32,
    pub delta_bottom: i32,
    /// pic_order_cnt_lsb alanının bit aralığı
    pub poc_bits: (usize, usize),
    /// B diliminde zamansal doğrudan (temporal direct) tahmin
    pub temporal_direct: bool,
    /// örtük ağırlıklı çift yönlü tahmin (POC uzaklıklarına bağlı)
    pub implicit_weights: bool,
    pub cabac: bool,
    /// başlığın bittiği bit (CABAC hizalamasından önce)
    pub end: usize,
}

fn ref_list_mod(r: &mut BitReader) -> Result<()> {
    if r.flag()? {
        loop {
            let idc = r.ue()?;
            if idc == 3 {
                break;
            }
            if idc > 5 {
                bail!("geçersiz başvuru listesi değişikliği");
            }
            r.ue()?;
        }
    }
    Ok(())
}

fn pred_weight_table(r: &mut BitReader, chroma: bool, l0: u32, l1: Option<u32>) -> Result<()> {
    r.ue()?;
    if chroma {
        r.ue()?;
    }
    for n in std::iter::once(l0).chain(l1) {
        for _ in 0..n {
            if r.flag()? {
                r.se()?;
                r.se()?;
            }
            if chroma && r.flag()? {
                for _ in 0..2 {
                    r.se()?;
                    r.se()?;
                }
            }
        }
    }
    Ok(())
}

/// Dilim başlığını sonuna kadar çözümler
pub fn slice_info(nal: &[u8], spss: &HashMap<u32, AvcSps>, ppss: &HashMap<u32, AvcPps>) -> Result<AvcSliceInfo> {
    slice_info_rbsp(nal[0], &unescape(&nal[1..]).0, spss, ppss)
}

pub fn slice_info_rbsp(hdr: u8, rbsp: &[u8], spss: &HashMap<u32, AvcSps>, ppss: &HashMap<u32, AvcPps>) -> Result<AvcSliceInfo> {
    let t = hdr & 0x1f;
    let nal_ref_idc = (hdr >> 5) & 3;
    let mut r = BitReader::new(rbsp);
    let first_mb = r.ue()?;
    let slice_type = r.ue()? % 5; // 0 P, 1 B, 2 I, 3 SP, 4 SI
    let pps_id = r.ue()?;
    let pps = ppss.get(&pps_id).ok_or_else(|| anyhow!("PPS {pps_id} yok"))?;
    let sps = spss.get(&pps.sps_id).ok_or_else(|| anyhow!("SPS {} yok", pps.sps_id))?;
    if sps.separate_colour_plane {
        r.skip(2)?;
    }
    let frame_num = r.u(sps.log2_max_frame_num)?;
    if !sps.frame_mbs_only {
        bail!("geçmeli (interlaced) video desteklenmiyor");
    }
    if t == 5 {
        r.ue()?;
    }
    let mut poc_lsb = 0;
    let mut delta_bottom = 0;
    let p0 = r.pos();
    if sps.poc_type == 0 {
        poc_lsb = r.u(sps.log2_max_poc_lsb)?;
    }
    let poc_bits = (p0, r.pos());
    if sps.poc_type == 0 && pps.bottom_field_poc {
        delta_bottom = r.se()?;
    }
    if sps.poc_type == 1 {
        bail!("POC türü 1 desteklenmiyor");
    }
    if pps.redundant_pic_cnt {
        r.ue()?;
    }
    let mut temporal_direct = false;
    if slice_type == 1 {
        temporal_direct = !r.flag()?;
    }
    let (mut l0, mut l1) = (pps.num_ref_l0, pps.num_ref_l1);
    if matches!(slice_type, 0 | 1 | 3) && r.flag()? {
        l0 = r.ue()? + 1;
        if slice_type == 1 {
            l1 = r.ue()? + 1;
        }
    }
    if slice_type != 2 && slice_type != 4 {
        ref_list_mod(&mut r)?;
        if slice_type == 1 {
            ref_list_mod(&mut r)?;
        }
    }
    if (pps.weighted_pred && matches!(slice_type, 0 | 3)) || (pps.weighted_bipred == 1 && slice_type == 1) {
        pred_weight_table(&mut r, sps.chroma_format_idc != 0 && !sps.separate_colour_plane, l0, if slice_type == 1 { Some(l1) } else { None })?;
    }
    if nal_ref_idc != 0 {
        if t == 5 {
            r.skip(2)?;
        } else if r.flag()? {
            loop {
                let op = r.ue()?;
                if op == 0 {
                    break;
                }
                if op == 5 {
                    bail!("MMCO 5 desteklenmiyor");
                }
                if op == 1 || op == 3 {
                    r.ue()?;
                }
                if op == 2 {
                    r.ue()?;
                }
                if op == 3 || op == 6 {
                    r.ue()?;
                }
                if op == 4 {
                    r.ue()?;
                }
            }
        }
    }
    if pps.cabac && slice_type != 2 && slice_type != 4 {
        r.ue()?;
    }
    r.se()?;
    if slice_type == 3 || slice_type == 4 {
        if slice_type == 3 {
            r.skip(1)?;
        }
        r.se()?;
    }
    if pps.deblocking_control {
        let idc = r.ue()?;
        if idc != 1 {
            r.se()?;
            r.se()?;
        }
    }
    let end = r.pos();
    if pps.cabac {
        // cabac_alignment_one_bit'ler 1 olmalı
        while r.pos() % 8 != 0 {
            if r.bit()? != 1 {
                bail!("dilim başlığı hizalaması tutmadı");
            }
        }
    }
    Ok(AvcSliceInfo {
        nal_ref_idc,
        idr: t == 5,
        first_mb,
        slice_type,
        frame_num,
        poc_lsb,
        delta_bottom,
        poc_bits,
        temporal_direct,
        implicit_weights: pps.weighted_bipred == 2 && slice_type == 1,
        cabac: pps.cabac,
        end,
    })
}

/// Dilimin POC lsb değerini `f` ile çarpar (alan `extra` bit uzar)
pub fn scale_slice(nal: &[u8], spss: &HashMap<u32, AvcSps>, ppss: &HashMap<u32, AvcPps>, f: u32, extra: u32) -> Result<Vec<u8>> {
    let t = nal[0] & 0x1f;
    if !matches!(t, 1 | 5) || f == 1 {
        return Ok(nal.to_vec());
    }
    let (rbsp, _) = unescape(&nal[1..]);
    let si = slice_info_rbsp(nal[0], &rbsp, spss, ppss)?;
    let bits = (si.poc_bits.1 - si.poc_bits.0) as u32;
    let mut w = BitWriter::new();
    w.copy_bits(&rbsp, 0, si.poc_bits.0);
    w.u(si.poc_lsb * f, bits + extra);
    w.copy_bits(&rbsp, si.poc_bits.1, si.end);
    let mut out = vec![nal[0]];
    if si.cabac {
        while w.bit_len() % 8 != 0 {
            w.bit(1);
        }
        let mut body = w.data;
        body.extend_from_slice(&rbsp[si.end.div_ceil(8)..]);
        out.extend(escape(&body));
    } else {
        let stop = BitReader::trailing_stop_bit(&rbsp).ok_or_else(|| anyhow!("boş dilim"))?;
        w.copy_bits(&rbsp, si.end, stop);
        w.stop_and_align();
        out.extend(escape(&w.data));
    }
    Ok(out)
}

/// x264'ün ürettiği bir I dilimini (IDR) kaynak akışına, referans olmayan
/// (nal_ref_idc = 0) bir I dilimi olarak yerleştirir.
/// `src_sps`: etkin (kaynak) SPS; `own_sps`/`own_pps`: x264'ün parametre setleri
pub fn idr_to_nonref(nal: &[u8], src_sps: &AvcSps, own_sps: &AvcSps, own_pps: &AvcPps, new_pps_id: u32, frame_num: u32, poc_lsb: u32) -> Result<Vec<u8>> {
    let t = nal[0] & 0x1f;
    if t != 5 && t != 1 {
        bail!("dilim değil");
    }
    let (rbsp, _) = unescape(&nal[1..]);
    let mut r = BitReader::new(&rbsp);
    let first_mb = r.ue()?;
    let slice_type = r.ue()?;
    if slice_type % 5 != 2 {
        bail!("eklenen kare I dilimi değil");
    }
    r.ue()?; // pps_id
    if own_sps.separate_colour_plane {
        r.skip(2)?;
    }
    r.skip(own_sps.log2_max_frame_num as usize)?;
    if t == 5 {
        r.ue()?; // idr_pic_id
    }
    if own_sps.poc_type == 0 {
        r.skip(own_sps.log2_max_poc_lsb as usize)?;
        if own_pps.bottom_field_poc {
            r.se()?;
        }
    } else if own_sps.poc_type == 1 {
        bail!("POC türü 1 desteklenmiyor");
    }
    if own_pps.redundant_pic_cnt {
        r.ue()?;
    }
    // dec_ref_pic_marking (nal_ref_idc != 0)
    if (nal[0] >> 5) & 3 != 0 {
        if t == 5 {
            r.skip(2)?;
        } else if r.flag()? {
            loop {
                let op = r.ue()?;
                if op == 0 {
                    break;
                }
                if op == 1 || op == 3 {
                    r.ue()?;
                }
                if op == 2 {
                    r.ue()?;
                }
                if op == 3 || op == 6 {
                    r.ue()?;
                }
                if op == 4 {
                    r.ue()?;
                }
            }
        }
    }
    let rest = r.pos(); // slice_qp_delta ve sonrası
    r.se()?;
    if own_pps.deblocking_control {
        let idc = r.ue()?;
        if idc != 1 {
            r.se()?;
            r.se()?;
        }
    }
    let end = r.pos();

    let mut w = BitWriter::new();
    w.ue(first_mb);
    w.ue(slice_type);
    w.ue(new_pps_id);
    if src_sps.separate_colour_plane {
        bail!("ayrık renk düzlemi desteklenmiyor");
    }
    w.u(frame_num, src_sps.log2_max_frame_num);
    match src_sps.poc_type {
        0 => {
            w.u(poc_lsb, src_sps.log2_max_poc_lsb);
            if own_pps.bottom_field_poc {
                w.ue(0); // se(0)
            }
        }
        2 => {}
        _ => bail!("POC türü 1 desteklenmiyor"),
    }
    if own_pps.redundant_pic_cnt {
        w.ue(0);
    }
    w.copy_bits(&rbsp, rest, end);
    if own_pps.cabac {
        // cabac_alignment_one_bit, ardından bayt hizalı dilim verisi
        while w.bit_len() % 8 != 0 {
            w.bit(1);
        }
        let data = end.div_ceil(8);
        let mut out = vec![0x01u8];
        let mut body = w.data;
        body.extend_from_slice(&rbsp[data..]);
        out.extend(escape(&body));
        Ok(out)
    } else {
        let stop = BitReader::trailing_stop_bit(&rbsp).ok_or_else(|| anyhow!("boş dilim"))?;
        w.copy_bits(&rbsp, end, stop);
        w.stop_and_align();
        let mut out = vec![0x01u8];
        out.extend(escape(&w.data));
        Ok(out)
    }
}
