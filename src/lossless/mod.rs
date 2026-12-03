//! Kayıpsız (akıllı) dışa aktarma.
//!
//! Kaynağın sıkıştırılmış akışı mümkün olduğunca olduğu gibi kullanılır:
//!  - Dokunulmayan kareler bayt bayt kopyalanır.
//!  - Eksik kare için üretilen ara kare, akışa ayrı, referans olmayan bir resim
//!    olarak eklenir (bkz. `frames`); komşu kareler hiç değişmez.
//!  - Başka hiçbir karenin başvurmadığı fazla kareler akıştan çıkarılır.
//!  - Bunların yapılamadığı GOP'lar (bir anahtar kareden diğerine kadar olan kare
//!    grupları) kaynakla aynı codec, profil, piksel biçimi ve renk etiketleriyle
//!    yeniden kodlanır.
//! Böylece kaynaktan gelen kareler çözüldüğünde kaynakla bit-bit aynıdır: renk
//! kayması ya da kalite kaybı olmaz; dosya boyutu yalnızca eklenen kareler (ve
//! varsa yeniden kodlanan bölümler) kadar değişir.
//!
//! Her dışa aktarmanın sonunda çıktı ffmpeg ile çözülüp kare kare doğrulanır:
//! kaynaktan gelen her kare kaynaktaki karşılığıyla, eklenen ya da yeniden kodlanan
//! her kare kodlayıcının ürettiğiyle aynı olmalıdır.

pub mod avc;
pub mod bits;
pub mod frames;
pub mod mp4;
pub mod nal;

use crate::analyze::{Analysis, Progress};
use crate::audio::EditedAudio;
use crate::interp::{Interpolator, Neighbors};
use crate::plan::{OutFrame, Plan};
use crate::video::decode::{passthrough_args, FrameReader};
use crate::video::encode::{color_args, Encoder};
use crate::video::tools::tools;
use crate::video::{Frame, VideoInfo};
use anyhow::{anyhow, bail, Context, Result};
use frames::{GopEdit, Source};
use mp4::{Atom, Mp4, Sample, WSample, WTrack};
use nal::{AvcC, HvcC, HEVC_PPS, HEVC_SPS, HEVC_VPS};
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;

/// Yeniden kodlanan bölümlerin kalite ayarı (görsel olarak ayırt edilemez düzey)
const X264_CRF: &str = "14";
const X265_CRF: &str = "16";
/// Akışa eklenen tek başına (intra) karelerin kalite ayarı: boyutu kaynağın
/// anahtar karelerine yakın, ara kareye göre ~50 dB üstü
const X264_INS_CRF: &str = "18";
const X265_INS_CRF: &str = "20";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Kind {
    Avc,
    Hevc,
    /// ProRes profili (prores_ks numarası)
    ProRes(u8),
}

impl Kind {
    pub fn label(&self) -> &'static str {
        match self {
            Kind::Avc => "H.264",
            Kind::Hevc => "HEVC",
            Kind::ProRes(_) => "ProRes",
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct LosslessStats {
    pub codec: String,
    /// kaynaktan gelen ve kaynakla bit-bit aynı çözülen kare sayısı
    pub copied: usize,
    /// akışa ayrı resim olarak eklenen ara kare sayısı
    pub inserted: usize,
    /// akıştan çıkarılan fazla kare sayısı
    pub dropped: usize,
    /// yeniden kodlanan bölümlerdeki kare sayısı
    pub reencoded: usize,
    /// yeniden kodlanan bölüm sayısı
    pub segments: usize,
    /// çıktı kare kare doğrulandı mı
    pub verified: bool,
    pub size_in: u64,
    pub size_out: u64,
}

/// Kaynak dosyanın kayıpsız dışa aktarma için çözümlenmiş yapısı
pub struct Layout {
    pub path: PathBuf,
    file: Mp4,
    /// görüntü izinin trak sırası
    vtrak: usize,
    pub kind: Kind,
    entry: Atom,
    samples: Vec<Sample>,
    /// çözme sırası → gösterim sırası
    disp: Vec<usize>,
    /// gösterim sırası → çözme sırası
    dec: Vec<usize>,
    /// GOP'lar: [başlangıç, bitiş) — çözme ve gösterim sırasında aynı aralık; kopyalanabilir mi
    pub gops: Vec<(usize, usize, bool)>,
    timescale: u32,
    dur: u32,
    len_size: usize,
    /// kayıttaki ve anahtar karelerdeki parametre setleri
    ps_nals: Vec<Vec<u8>>,
    /// örneklerin içinde de parametre seti var mı
    inband_ps: bool,
    /// kare düzeyinde ekleme için resim bilgisi (çözümlenemediyse neden)
    src: std::result::Result<Source, String>,
}

impl Layout {
    pub fn frame_count(&self) -> usize {
        self.samples.len()
    }
    pub fn keyframes(&self) -> usize {
        self.gops.iter().filter(|g| g.2).count()
    }
    /// Kare düzeyinde ekleme kullanılamıyorsa nedeni
    pub fn frame_level_issue(&self) -> Option<&str> {
        self.src.as_ref().err().map(|s| s.as_str())
    }
}

fn read_at(f: &mut File, off: u64, size: u32) -> Result<Vec<u8>> {
    f.seek(SeekFrom::Start(off))?;
    let mut v = vec![0u8; size as usize];
    f.read_exact(&mut v)?;
    Ok(v)
}

fn is_idr(kind: Kind, data: &[u8], len_size: usize) -> bool {
    let Ok(nals) = nal::split_nals(data, len_size) else { return false };
    match kind {
        Kind::Avc => nals.iter().any(|n| nal::avc_nal_type(n) == 5),
        Kind::Hevc => {
            let vcl: Vec<u8> = nals.iter().map(|n| nal::hevc_nal_type(n)).filter(|&t| t < 32).collect();
            !vcl.is_empty() && vcl.iter().all(|&t| t == 19 || t == 20)
        }
        Kind::ProRes(_) => true,
    }
}

/// Kayıttaki ve anahtar karelerdeki parametre setleri; örneklerde parametre seti var mı
fn collect_ps(path: &Path, kind: Kind, entry: &Atom, samples: &[Sample], len_size: usize) -> Result<(Vec<Vec<u8>>, bool)> {
    let mut nals: Vec<Vec<u8>> = Vec::new();
    match kind {
        Kind::Avc => {
            let c = AvcC::parse(entry_child(entry, b"avcC")?.data())?;
            nals.extend(c.sps.clone());
            nals.extend(c.pps.clone());
        }
        Kind::Hevc => {
            let c = HvcC::parse(entry_child(entry, b"hvcC")?.data())?;
            for a in &c.arrays {
                if matches!(a.nal_type(), HEVC_VPS | HEVC_SPS | HEVC_PPS) {
                    nals.extend(a.nals.clone());
                }
            }
        }
        Kind::ProRes(_) => return Ok((nals, false)),
    }
    let mut inband = false;
    let mut f = File::open(path)?;
    for s in samples.iter().filter(|s| s.sync).take(400) {
        let d = read_at(&mut f, s.offset, s.size)?;
        for n in nal::split_nals(&d, len_size)? {
            let ps = match kind {
                Kind::Avc => matches!(nal::avc_nal_type(n), 7 | 8),
                _ => matches!(nal::hevc_nal_type(n), HEVC_VPS | HEVC_SPS | HEVC_PPS),
            };
            if ps {
                inband = true;
                if !nals.iter().any(|x| x == n) {
                    nals.push(n.to_vec());
                }
            }
        }
    }
    Ok((nals, inband))
}

/// Parametre seti kimlikleri: (VPS, SPS, PPS)
fn ps_ids(kind: Kind, nals: &[Vec<u8>]) -> Result<(Vec<u32>, Vec<u32>, Vec<u32>)> {
    let (mut vps, mut sps, mut pps) = (Vec::new(), Vec::new(), Vec::new());
    for n in nals {
        match kind {
            Kind::Avc => match nal::avc_nal_type(n) {
                7 => sps.push(nal::avc_sps_info(n)?.2),
                8 => pps.push(nal::avc_pps_ids(n)?.0),
                _ => {}
            },
            _ => match nal::hevc_nal_type(n) {
                HEVC_VPS => vps.push((n.get(2).copied().unwrap_or(0) >> 4) as u32),
                HEVC_SPS => sps.push(nal::parse_hevc_sps(n)?.id),
                HEVC_PPS => pps.push(nal::parse_hevc_pps(n)?.id),
                _ => {}
            },
        }
    }
    Ok((vps, sps, pps))
}

fn entry_child(entry: &Atom, kind: &mp4::FourCC) -> Result<Atom> {
    mp4::visual_entry_children(entry)?
        .into_iter()
        .find(|a| &a.kind == kind)
        .ok_or_else(|| anyhow!("{} yok", mp4::fourcc_str(kind)))
}

/// Kaynağı kayıpsız dışa aktarma için inceler. Desteklenmiyorsa nedeni hata olarak döner.
pub fn inspect(info: &VideoInfo, frame_count: usize) -> Result<Layout> {
    let ext = info.path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if !matches!(ext.as_str(), "mp4" | "mov" | "m4v") {
        bail!("{} kapsayıcısı desteklenmiyor (MP4 ve MOV desteklenir)", ext.to_uppercase());
    }
    if info.rotation != 0 {
        bail!("döndürme bilgisi taşıyan videolar desteklenmiyor");
    }
    if info.work_pix_fmt != info.src_pix_fmt {
        bail!("{} piksel biçimi desteklenmiyor", info.src_pix_fmt);
    }
    let file = Mp4::open(&info.path)?;
    let traks = file.traks();
    let vids: Vec<usize> = traks.iter().enumerate().filter(|(_, t)| &mp4::handler(t) == b"vide").map(|(i, _)| i).collect();
    if vids.len() != 1 {
        bail!("dosyada {} görüntü izi var (tek iz desteklenir)", vids.len());
    }
    let vtrak = vids[0];
    let vt = traks[vtrak];
    let stsd = vt.path(&[b"mdia", b"minf", b"stbl", b"stsd"]).ok_or_else(|| anyhow!("stsd yok"))?;
    let entries = mp4::stsd_entries(stsd.data())?;
    if entries.len() != 1 {
        bail!("birden çok örnek tanımı desteklenmiyor");
    }
    let entry = entries[0].clone();
    let kind = match &entry.kind {
        b"avc1" => Kind::Avc,
        b"hvc1" | b"hev1" => Kind::Hevc,
        b"apco" => Kind::ProRes(0),
        b"apcs" => Kind::ProRes(1),
        b"apcn" => Kind::ProRes(2),
        b"apch" => Kind::ProRes(3),
        b"ap4h" => Kind::ProRes(4),
        b"ap4x" => Kind::ProRes(5),
        k => bail!("{} codec'i desteklenmiyor (H.264, HEVC ve ProRes desteklenir)", mp4::fourcc_str(k).trim()),
    };
    let samples = mp4::read_samples(vt)?;
    if samples.len() != frame_count {
        bail!("kapsayıcıdaki kare sayısı ({}) çözülen kare sayısıyla ({frame_count}) uyuşmuyor", samples.len());
    }
    if samples.is_empty() {
        bail!("boş görüntü izi");
    }
    if samples.iter().any(|s| s.sdi != 1) {
        bail!("birden çok örnek tanımı desteklenmiyor");
    }
    let (timescale, _) = mp4::media_timescale(vt)?;
    // sabit kare hızı
    let mut counts: std::collections::HashMap<u32, usize> = std::collections::HashMap::new();
    for s in &samples {
        *counts.entry(s.dur).or_default() += 1;
    }
    let dur = counts.iter().max_by_key(|(_, &c)| c).map(|(&d, _)| d).unwrap_or(0);
    if dur == 0 {
        bail!("kare süresi okunamadı");
    }
    let mut order: Vec<usize> = (0..samples.len()).collect();
    order.sort_by_key(|&i| samples[i].pts());
    for w in order.windows(2) {
        if samples[w[1]].pts() - samples[w[0]].pts() != dur as i64 {
            bail!("değişken kare hızlı videolar desteklenmiyor");
        }
    }
    let mut disp = vec![0usize; samples.len()];
    for (d, &i) in order.iter().enumerate() {
        disp[i] = d;
    }
    let len_size = match kind {
        Kind::Avc => {
            let c = mp4::visual_entry_children(&entry)?;
            let a = c.iter().find(|a| &a.kind == b"avcC").ok_or_else(|| anyhow!("avcC yok"))?;
            AvcC::parse(a.data())?.len_size
        }
        Kind::Hevc => {
            let c = mp4::visual_entry_children(&entry)?;
            let a = c.iter().find(|a| &a.kind == b"hvcC").ok_or_else(|| anyhow!("hvcC yok"))?;
            HvcC::parse(a.data())?.len_size()
        }
        Kind::ProRes(_) => 0,
    };
    // temiz kesim noktaları: IDR ve öncesindeki tüm kareler daha önce gösteriliyor
    let n = samples.len();
    let mut premax = vec![i64::MIN; n];
    let mut sufmin = vec![i64::MAX; n + 1];
    for i in 0..n {
        premax[i] = samples[i].pts().max(if i > 0 { premax[i - 1] } else { i64::MIN });
    }
    for i in (0..n).rev() {
        sufmin[i] = samples[i].pts().min(sufmin[i + 1]);
    }
    let mut f = File::open(&info.path)?;
    let mut cuts = Vec::new();
    for k in 0..n {
        if !samples[k].sync || (k > 0 && premax[k - 1] >= sufmin[k]) {
            continue;
        }
        let ok = match kind {
            Kind::ProRes(_) => true,
            _ => is_idr(kind, &read_at(&mut f, samples[k].offset, samples[k].size)?, len_size),
        };
        if ok {
            cuts.push(k);
        }
    }
    let mut bounds = cuts.clone();
    if bounds.first() != Some(&0) {
        bounds.insert(0, 0);
    }
    bounds.push(n);
    let gops = bounds.windows(2).map(|w| (w[0], w[1], cuts.binary_search(&w[0]).is_ok())).collect();
    let (ps_nals, inband_ps) = collect_ps(&info.path, kind, &entry, &samples, len_size)?;
    let mut dec = vec![0usize; n];
    for (d, &p) in disp.iter().enumerate() {
        dec[p] = d;
    }
    let mut l = Layout {
        path: info.path.clone(),
        file,
        vtrak,
        kind,
        entry,
        samples,
        disp,
        dec,
        gops,
        timescale,
        dur,
        len_size,
        ps_nals,
        inband_ps,
        src: Err(String::new()),
    };
    l.src = frames::parse_source(&l, &l.ps_nals).map_err(|e| format!("{e:#}"));
    if let (Ok(src), Kind::Avc) = (&l.src, kind) {
        let sps = &src.avc.as_ref().unwrap().sps;
        // eklenen kareler kaynağın SPS'iyle çözülür: ölçekleme matrisi gibi araçlar desteklenmez
        if sps.tools[4] != 0 || sps.tools[5] != 0 || !sps.frame_mbs_only {
            l.src = Err("SPS özellikleri desteklenmiyor".into());
        }
    }
    if let (Ok(src), Kind::Hevc) = (&l.src, kind) {
        let sps = &src.hevc.as_ref().unwrap().sps;
        if !matches!(sps.profile_idc, 1 | 2) || sps.tools[12] != 0 || sps.tools[16] != 0 || sps.separate_colour_plane {
            l.src = Err("HEVC profili/araçları desteklenmiyor".into());
        }
    }
    Ok(l)
}


#[derive(Clone, Debug)]
pub enum Seg {
    /// Kaynaktaki bir GOP (ya da GOP'un baştan kapalı bir parçası): kareleri kopyalanır;
    /// bazıları çıkarılabilir, araya yeni kareler eklenebilir. `range`: kaynak kare aralığı
    /// [s, e) — gösterim ve kod çözme sırasında aynı kümedir.
    Gop { gop: usize, range: (usize, usize), out: usize, len: usize, edit: GopEdit },
    /// Çıktının [out, out+len) aralığı yeniden kodlanır
    Encode { out: usize, len: usize },
}

pub struct SegPlan {
    pub segs: Vec<Seg>,
    /// POC çarpanı (1 = değişiklik yok)
    pub factor: i64,
    pub inserted: usize,
    /// çarpan, hareket vektörü ölçeklemesinde yuvarlama farkı doğurabilecek bir
    /// uzaklık çifti içeriyor (doğrulama tutmazsa çarpansız yeniden denenir)
    pub risky: bool,
}

impl SegPlan {
    /// (kaynaktan gelen, eklenen, yeniden kodlanan, çıkarılan)
    pub fn counts(&self) -> (usize, usize, usize, usize) {
        let mut c = (0, 0, 0, 0);
        for s in &self.segs {
            match s {
                Seg::Gop { len, edit, .. } => {
                    c.0 += len - edit.news.len();
                    c.1 += edit.news.len();
                    c.3 += edit.dropped.len() + edit.hidden.len();
                }
                Seg::Encode { len, .. } => c.2 += len,
            }
        }
        c
    }
}

/// Planı bölümlere ayırır: her GOP ya olduğu gibi/düzenlenerek kopyalanır ya da yeniden kodlanır
pub fn segments(l: &Layout, plan: &Plan) -> SegPlan {
    segments_with(l, plan, true)
}

fn segments_with(l: &Layout, plan: &Plan, allow_risky: bool) -> SegPlan {
    let n_out = plan.frames.len();
    let mut gop_of = vec![0usize; l.samples.len()];
    for (g, &(s, e, _)) in l.gops.iter().enumerate() {
        for x in gop_of.iter_mut().take(e).skip(s) {
            *x = g;
        }
    }
    // her çıktı karesini bir GOP'a ata: ara kare, önündeki kaynak karenin GOP'una
    let mut assign: Vec<Option<usize>> = Vec::with_capacity(n_out);
    let mut cur: Option<usize> = None;
    for of in &plan.frames {
        if let OutFrame::Src(j) = *of {
            cur = Some(gop_of[j]);
        }
        assign.push(cur);
    }
    let mut runs: Vec<(Option<usize>, usize, usize)> = Vec::new();
    for (i, a) in assign.iter().enumerate() {
        match runs.last_mut() {
            Some(r) if r.0 == *a => r.2 = i + 1,
            _ => runs.push((*a, i, i + 1)),
        }
    }
    let mut seen: HashMap<usize, usize> = HashMap::new();
    for r in &runs {
        if let Some(g) = r.0 {
            *seen.entry(g).or_default() += 1;
        }
    }
    // kare düzeyinde aday koşular
    struct Cand {
        g: usize,
        kept: Vec<usize>,
        gaps: Vec<frames::Gap>,
        need: i64,
    }
    let mut cands: HashMap<usize, Cand> = HashMap::new();
    for (ri, &(g, o0, o1)) in runs.iter().enumerate() {
        let Some(g) = g else { continue };
        if seen[&g] != 1 || !l.gops[g].2 {
            continue;
        }
        let Some((kept, gaps)) = frames::gaps_of(&plan.frames[o0..o1], o0) else { continue };
        let need = match (&l.src, l.kind) {
            (_, Kind::ProRes(_)) => 1,
            (Ok(src), _) => frames::needed_factor(src, &l.dec, &gaps),
            _ => 1,
        };
        cands.insert(ri, Cand { g, kept, gaps, need });
    }
    let mut factor = 1i64;
    let mut risky = false;
    let poc_type0 = match &l.src {
        Ok(src) => src.avc.as_ref().map(|a| a.sps.poc_type == 0).unwrap_or(true),
        Err(_) => false,
    };
    if matches!(l.kind, Kind::Hevc | Kind::Avc) && poc_type0 {
        if let Ok(src) = &l.src {
            let want = cands.values().map(|c| c.need).filter(|&n| n <= 4).max().unwrap_or(1);
            factor = [want, 2, 1].into_iter().filter(|&f| f <= want).find(|&f| frames::scaling_safe(&src.pics, f)).unwrap_or(1);
            if factor < want && allow_risky && !src.pics.iter().any(|p| p.poc_sensitive) {
                factor = want;
                risky = true;
            }
        }
    }
    let mut segs: Vec<Seg> = Vec::new();
    let mut ins = 0usize;
    let push_encode = |segs: &mut Vec<Seg>, o0: usize, o1: usize| {
        if let Some(Seg::Encode { out, len }) = segs.last_mut() {
            if *out + *len == o0 {
                *len += o1 - o0;
                return;
            }
        }
        segs.push(Seg::Encode { out: o0, len: o1 - o0 });
    };
    for (ri, &(_, o0, o1)) in runs.iter().enumerate() {
        let Some(c) = cands.get(&ri) else {
            push_encode(&mut segs, o0, o1);
            continue;
        };
        let (s, e, _) = l.gops[c.g];
        let edit = match (l.kind, &l.src) {
            (Kind::ProRes(_), _) => {
                // her kare kendi başına: yeni kareler doğrudan eklenir
                if c.kept != [s] {
                    None
                } else {
                    let mut news = Vec::new();
                    for (_, _, outs) in &c.gaps {
                        for &o in outs {
                            news.push(frames::NewFrame { out: o, poc: 0, after: s, frame_num: 0, lsb: 0, rps: Default::default(), ins: 0 });
                        }
                    }
                    let mut out_of = HashMap::new();
                    out_of.insert(s, o0);
                    for (i, n) in news.iter_mut().enumerate() {
                        n.ins = ins + i;
                    }
                    Some(GopEdit { dropped: vec![], hidden: vec![], news, out_of })
                }
            }
            (_, Ok(src)) if c.need <= factor => {
                frames::plan_gop(src, &l.dec, &l.disp, (s, e), &c.kept, &c.gaps, o0, o1 - o0, factor, ins)
            }
            _ => {
                // kare düzeyi yoksa yalnızca hiç değişmeyen GOP kopyalanır
                if c.gaps.is_empty() && c.kept.len() == e - s {
                    let out_of = (s..e).map(|d| (d, o0 + l.disp[d] - s)).collect();
                    Some(GopEdit { dropped: vec![], hidden: vec![], news: vec![], out_of })
                } else {
                    None
                }
            }
        };
        match edit {
            Some(edit) => {
                ins += edit.news.len();
                segs.push(Seg::Gop { gop: c.g, range: (s, e), out: o0, len: o1 - o0, edit });
            }
            None => {
                // GOP'un tamamı kopyalanamıyorsa (ör. H.264'te başvurulan bir kare çıkıyor)
                // baştaki kapalı bir parçası kopyalanır, yeniden kodlama oradan başlar
                let head = match &l.src {
                    Ok(src) if !matches!(l.kind, Kind::ProRes(_)) => split_head(l, src, plan, (s, e), o0, o1, factor, ins),
                    _ => None,
                };
                match head {
                    Some((d, o_cut, edit)) => {
                        ins += edit.news.len();
                        segs.push(Seg::Gop { gop: c.g, range: (s, d), out: o0, len: o_cut - o0, edit });
                        push_encode(&mut segs, o_cut, o1);
                    }
                    None => push_encode(&mut segs, o0, o1),
                }
            }
        }
    }
    // POC çarpanı yalnızca gerçekten eklenen kare varsa uygulanır
    if ins == 0 {
        factor = 1;
    }
    SegPlan { segs, factor, inserted: ins, risky: risky && factor > 1 }
}

/// GOP'un baştan kopyalanabilecek en uzun parçası: [s, d) kaynak kareleri kod çözme
/// sırasında da ilk sıradadır (yalnızca birbirine başvurur) ve bu parçaya düşen çıktı
/// kareleri kare düzeyinde kurulabilir. (d, çıktıdaki kesim, düzenleme)
#[allow(clippy::too_many_arguments)]
fn split_head(
    l: &Layout,
    src: &frames::Source,
    plan: &Plan,
    (s, e): (usize, usize),
    o0: usize,
    o1: usize,
    factor: i64,
    ins: usize,
) -> Option<(usize, usize, GopEdit)> {
    // kapalı kesimler: gösterim [s, d) kümesi kod çözme [s, d) kümesine eşit
    let mut cuts = Vec::new();
    let mut mx = 0usize;
    for d in s + 1..e {
        mx = mx.max(l.dec[d - 1]);
        if mx == d - 1 {
            cuts.push(d);
        }
    }
    for &d in cuts.iter().rev() {
        let o_cut = (o0..o1).find(|&i| plan.frames[i].max_src() >= d).unwrap_or(o1);
        if o_cut <= o0 || o_cut >= o1 || plan.frames[o0] != OutFrame::Src(s) {
            continue;
        }
        let Some((kept, gaps)) = frames::gaps_of(&plan.frames[o0..o_cut], o0) else { continue };
        if frames::needed_factor(src, &l.dec, &gaps) > factor {
            continue;
        }
        if let Some(edit) = frames::plan_gop(src, &l.dec, &l.disp, (s, d), &kept, &gaps, o0, o_cut - o0, factor, ins) {
            return Some((d, o_cut, edit));
        }
    }
    None
}

/// Geliştirme: resim bilgisi ve plan
pub fn debug_dump(l: &Layout, plan: &Plan) {
    println!("kind {:?} gops {:?}", l.kind, l.gops);
    match &l.src {
        Ok(src) => {
            for (i, p) in src.pics.iter().enumerate().take(std::env::var("FF_LL_N").ok().and_then(|v| v.parse().ok()).unwrap_or(60)) {
                println!(
                    "dec {i:3} disp {:3} poc {:4} lsb {:3} msb {:3} ref {} drop {} fn {} anchor {} idr {} rps {:?}",
                    l.disp[i], p.poc, p.lsb, p.msb, p.is_ref, p.droppable, p.frame_num, p.anchor, p.idr, p.rps
                );
            }
        }
        Err(e) => println!("kaynak çözümlenemedi: {e}"),
    }
    let sp = segments(l, plan);
    println!("factor {} inserted {}", sp.factor, sp.inserted);
    for s in &sp.segs {
        match s {
            Seg::Gop { gop, range, out, len, edit } => {
                println!("GOP {gop} {range:?} out {out} len {len} dropped {:?} news {:?}", edit.dropped, edit.news.iter().map(|n| (n.out, n.poc, n.after, n.frame_num, n.lsb)).collect::<Vec<_>>())
            }
            Seg::Encode { out, len } => println!("ENCODE out {out} len {len}"),
        }
    }
}

/// (kaynaktan gelen, eklenen, yeniden kodlanan) kare sayıları
pub fn estimate(l: &Layout, plan: &Plan) -> (usize, usize, usize) {
    let c = segments(l, plan).counts();
    (c.0, c.1, c.2)
}

// ---------------------------------------------------------------- kodlama

/// Geçici klasör; bırakılınca silinir
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new() -> Result<TempDir> {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let p = std::env::temp_dir().join(format!("framefix-{}-{t}", std::process::id()));
        std::fs::create_dir_all(&p).context("geçici klasör oluşturulamadı")?;
        Ok(TempDir(p))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Kaynakta kullanılmayan bir H.264 parametre seti kimliği
fn pick_avc_id(used: &[u32]) -> Result<u32> {
    (3..=6)
        .chain(7..=14)
        .chain(1..=2)
        .chain(15..=31)
        .find(|k| !used.contains(k))
        .ok_or_else(|| anyhow!("boş parametre seti kimliği bulunamadı"))
}

/// Yeniden kodlanan bölümler (`intra` = false) ya da eklenen tek başına kareler
/// (`intra` = true) için kodlayıcı ayarları
fn segment_args(l: &Layout, info: &VideoInfo, avc_id: u32, intra: bool) -> Result<(Vec<String>, bool)> {
    let t = tools()?;
    let s = |x: &str| x.to_string();
    let mut a: Vec<String> = Vec::new();
    let mov;
    match l.kind {
        Kind::Avc => {
            if !t.has_encoder("libx264") {
                bail!("ffmpeg'de libx264 kodlayıcısı yok");
            }
            let c = AvcC::parse(entry_child(&l.entry, b"avcC")?.data())?;
            let profile = match c.profile {
                66 => "baseline",
                77 => "main",
                100 => "high",
                110 => "high10",
                122 => "high422",
                244 => "high444",
                p => bail!("H.264 profili {p} desteklenmiyor"),
            };
            let crf = if intra { X264_INS_CRF } else { X264_CRF };
            a.extend([s("-c:v"), s("libx264"), s("-preset"), s("slow"), s("-crf"), s(crf)]);
            a.extend([s("-pix_fmt"), info.src_pix_fmt.clone(), s("-profile:v"), s(profile)]);
            if c.level >= 10 {
                a.extend([s("-level:v"), format!("{}.{}", c.level / 10, c.level % 10)]);
            }
            if intra {
                a.extend([s("-x264-params"), format!("sps-id={avc_id}:keyint=1:bframes=0:scenecut=0")]);
            } else {
                a.extend([s("-x264-params"), format!("sps-id={avc_id}:open-gop=0")]);
            }
            mov = false;
        }
        Kind::Hevc => {
            if !t.has_encoder("libx265") {
                bail!("ffmpeg'de libx265 kodlayıcısı yok");
            }
            let crf = if intra { X265_INS_CRF } else { X265_CRF };
            a.extend([s("-c:v"), s("libx265"), s("-preset"), s("medium"), s("-crf"), s(crf)]);
            a.extend([s("-pix_fmt"), info.src_pix_fmt.clone()]);
            let mut p = String::from("log-level=error:open-gop=0:info=0:weightp=0:weightb=0");
            if intra {
                // kaynağın SPS'iyle çözülecek: kodlama araçları kaynağınkiyle aynı olmalı
                let src = l.src.as_ref().map_err(|e| anyhow!("{e}"))?;
                let t = &src.hevc.as_ref().unwrap().sps.tools;
                let (min_cb, diff_cb, min_tb, diff_tb, th_inter, th_intra) = (t[6], t[7], t[8], t[9], t[10], t[11]);
                p.push_str(&format!(
                    ":keyint=1:bframes=0:ctu={}:min-cu-size={}:max-tu-size={}:tu-intra-depth={}:tu-inter-depth={}:sao={}:strong-intra-smoothing={}",
                    1 << (min_cb + diff_cb),
                    1 << min_cb,
                    1 << (min_tb + 2 + diff_tb),
                    th_intra + 1,
                    th_inter + 1,
                    t[15],
                    t[17]
                ));
            }
            a.extend([s("-x265-params"), p]);
            a.extend([s("-tag:v"), s("hvc1")]);
            mov = false;
        }
        Kind::ProRes(p) => {
            if !t.has_encoder("prores_ks") {
                bail!("ffmpeg'de prores_ks kodlayıcısı yok");
            }
            a.extend([s("-c:v"), s("prores_ks"), s("-profile:v"), p.to_string(), s("-vendor"), s("apl0")]);
            a.extend([s("-pix_fmt"), info.src_pix_fmt.clone()]);
            mov = true;
        }
    }
    a.extend(color_args(info));
    Ok((a, mov))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Seg(usize),
    Ins,
}

/// Yeniden kodlanacak bölümleri ve eklenecek kareleri üretir.
/// Dönüş: (bölüm dosyaları, eklenen kareler dosyası)
#[allow(clippy::too_many_arguments)]
fn encode_parts(
    a: &Analysis,
    plan: &Plan,
    l: &Layout,
    sp: &SegPlan,
    interp: &Interpolator,
    tmp: &Path,
    avc_id: u32,
    prog: &Progress,
    interpolated: &mut usize,
) -> Result<(Vec<PathBuf>, Option<PathBuf>)> {
    let n_out = plan.frames.len();
    let mut target: Vec<Option<Target>> = vec![None; n_out];
    let mut n_seg = 0;
    for s in &sp.segs {
        match s {
            Seg::Encode { out, len } => {
                for x in target.iter_mut().skip(*out).take(*len) {
                    *x = Some(Target::Seg(n_seg));
                }
                n_seg += 1;
            }
            Seg::Gop { edit, .. } => {
                for nf in &edit.news {
                    target[nf.out] = Some(Target::Ins);
                }
            }
        }
    }
    let total = target.iter().filter(|t| t.is_some()).count();
    if total == 0 {
        return Ok((vec![], None));
    }
    let (vargs, mov) = segment_args(l, &a.info, avc_id, false)?;
    let ext = if mov { "mov" } else { "mp4" };
    let paths: Vec<PathBuf> = (0..n_seg).map(|i| tmp.join(format!("seg{i:04}.{ext}"))).collect();
    let ins_path = tmp.join(format!("inserts.{ext}"));
    let mut ins_enc = if sp.inserted > 0 {
        let (iargs, imov) = segment_args(l, &a.info, 0, true)?;
        Some(Encoder::open_segment(&a.info, &ins_path, iargs, imov)?)
    } else {
        None
    };

    // her çıktı karesinden sonra gereken en küçük kaynak kare (a-1 komşusu dahil)
    let mut suffix_min = vec![usize::MAX; n_out + 1];
    for i in (0..n_out).rev() {
        suffix_min[i] = if target[i].is_some() {
            suffix_min[i + 1].min(plan.frames[i].min_src().saturating_sub(1))
        } else {
            suffix_min[i + 1]
        };
    }
    let mut reader = FrameReader::open(&a.info, None, None)?;
    let n_src = plan.source_count;
    let mut buf: VecDeque<(usize, Frame)> = VecDeque::new();
    let mut next_src = 0usize;
    let mut cur: Option<(usize, Encoder)> = None;
    let mut done = 0usize;
    let res: Result<()> = (|| {
        for i in 0..n_out {
            let Some(tg) = target[i] else { continue };
            if prog.cancel.load(Ordering::Relaxed) {
                bail!("İptal edildi");
            }
            if let Target::Seg(e) = tg {
                if cur.as_ref().map(|c| c.0) != Some(e) {
                    if let Some((_, enc)) = cur.take() {
                        enc.finish()?;
                    }
                    cur = Some((e, Encoder::open_segment(&a.info, &paths[e], vargs.clone(), mov)?));
                }
            }
            let of = plan.frames[i];
            let need = if of.is_interp() { (of.max_src() + 1).min(n_src - 1) } else { of.max_src() };
            let keep_from = suffix_min[i];
            while next_src <= need {
                if next_src < keep_from {
                    if !reader.skip_frame()? {
                        return Err(reader.short_error(next_src, n_src));
                    }
                } else {
                    let f = match reader.next_frame()? {
                        Some(f) => f,
                        None => return Err(reader.short_error(next_src, n_src)),
                    };
                    buf.push_back((next_src, f));
                }
                next_src += 1;
            }
            let get = |j: usize| -> Option<&Frame> {
                let base = buf.front()?.0;
                buf.get(j.checked_sub(base)?).map(|x| &x.1)
            };
            let frame: Frame = match of {
                OutFrame::Src(j) => get(j).ok_or_else(|| anyhow!("kare {j} tamponda yok"))?.clone(),
                OutFrame::Interp { a: ja, b: jb, t } => {
                    let (pv, nx) = plan.neighbors_for(ja, jb);
                    let nb = Neighbors {
                        prev: pv.and_then(|(j, r)| get(j).map(|f| (f, j, r))),
                        next: nx.and_then(|(j, r)| get(j).map(|f| (f, j, r))),
                    };
                    let fa = get(ja).ok_or_else(|| anyhow!("kare {ja} tamponda yok"))?;
                    let fb = get(jb).ok_or_else(|| anyhow!("kare {jb} tamponda yok"))?;
                    *interpolated += 1;
                    interp.interpolate(fa, fb, (ja, jb), t, &nb)?
                }
            };
            match tg {
                Target::Seg(_) => cur.as_mut().unwrap().1.write(&frame)?,
                Target::Ins => ins_enc.as_mut().ok_or_else(|| anyhow!("ekleme kodlayıcısı yok"))?.write(&frame)?,
            }
            let keep_next = suffix_min[i + 1];
            while buf.front().map(|x| x.0 < keep_next).unwrap_or(false) {
                buf.pop_front();
            }
            done += 1;
            if done % 2 == 0 || done == total {
                (prog.cb)(done as f32 / total as f32 * 0.8, &format!("Değişen kareler kodlanıyor… {done}/{total}"));
            }
        }
        if let Some((_, enc)) = cur.take() {
            enc.finish()?;
        }
        if let Some(enc) = ins_enc.take() {
            enc.finish()?;
        }
        Ok(())
    })();
    if let Err(e) = res {
        if let Some((_, enc)) = cur.take() {
            enc.abort();
        }
        if let Some(enc) = ins_enc.take() {
            enc.abort();
        }
        return Err(e);
    }
    Ok((paths, if sp.inserted > 0 { Some(ins_path) } else { None }))
}

// ---------------------------------------------------------------- birleştirme

struct EncSeg {
    samples: Vec<Sample>,
    /// örneklerin okunacağı dosya (giriş listesindeki sıra)
    file: usize,
    /// yeniden yazılmış örnekler için: blob dosyasındaki konumlar
    rewritten: Option<Vec<(u64, u32)>>,
    disp: Vec<usize>,
}

fn video_trak(m: &Mp4) -> Result<&Atom> {
    m.traks()
        .into_iter()
        .find(|t| &mp4::handler(t) == b"vide")
        .ok_or_else(|| anyhow!("yeniden kodlanan bölümde görüntü izi yok"))
}

fn video_entry(m: &Mp4) -> Result<(Vec<Sample>, Atom)> {
    let vt = video_trak(m)?;
    let samples = mp4::read_samples(vt)?;
    let stsd = vt.path(&[b"mdia", b"minf", b"stbl", b"stsd"]).ok_or_else(|| anyhow!("stsd yok"))?;
    let e = mp4::stsd_entries(stsd.data())?.into_iter().next().ok_or_else(|| anyhow!("örnek tanımı yok"))?;
    Ok((samples, e))
}

/// Blob dosyasına (yeniden yazılmış örnekler) ekleme
struct Blob {
    w: BufWriter<File>,
    off: u64,
}

impl Blob {
    fn put(&mut self, d: &[u8]) -> Result<(u64, u32)> {
        self.w.write_all(d)?;
        let r = (self.off, d.len() as u32);
        self.off += d.len() as u64;
        Ok(r)
    }
}

/// Çıktı dosyasını yazar
#[allow(clippy::too_many_arguments)]
#[allow(clippy::too_many_arguments)]
fn assemble(
    l: &Layout,
    sp: &SegPlan,
    encoded: &[PathBuf],
    inserts: Option<&Path>,
    avc_id: u32,
    audio_files: &[PathBuf],
    tmp: &Path,
    out: &Path,
    prog: &Progress,
) -> Result<()> {
    let mut inputs: Vec<PathBuf> = vec![l.path.clone()];
    inputs.extend(encoded.iter().cloned());
    let ins_idx = inputs.len();
    if let Some(p) = inserts {
        inputs.push(p.to_path_buf());
    }
    let blob_path = tmp.join("rewritten.bin");
    let blob_idx = inputs.len();
    let mut blob = Blob { w: BufWriter::new(File::create(&blob_path)?), off: 0 };

    let mut entry_kids = mp4::visual_entry_children(&l.entry)?;
    let mut avcc = match l.kind {
        Kind::Avc => Some(AvcC::parse(entry_child(&l.entry, b"avcC")?.data())?),
        _ => None,
    };
    let mut hvcc = match l.kind {
        Kind::Hevc => Some(HvcC::parse(entry_child(&l.entry, b"hvcC")?.data())?),
        _ => None,
    };
    let (src_vps, src_sps, src_pps) = ps_ids(l.kind, &l.ps_nals)?;
    let mut next_vps = src_vps.iter().max().map(|v| v + 1).unwrap_or(0);
    let mut next_sps = src_sps.iter().max().map(|v| v + 1).unwrap_or(0);
    let mut next_pps = src_pps.iter().max().map(|v| v + 1).unwrap_or(0);
    let f = sp.factor;

    // --- eklenen kareler: parametre setleri ve örnekler
    let mut ps_map: HashMap<Vec<u8>, Vec<u8>> = HashMap::new(); // kaynak PS → yeniden yazılmış
    let mut ins_samples: Vec<(usize, u64, u32)> = Vec::new(); // (dosya, konum, boyut) — eklenme sırasıyla
    if let Some(p) = inserts {
        let m = Mp4::open(p)?;
        let (samples, e) = video_entry(&m)?;
        if samples.len() != sp.inserted {
            bail!("eklenen kare dosyasında {} kare var, {} bekleniyordu", samples.len(), sp.inserted);
        }
        let mut news: Vec<&frames::NewFrame> = Vec::new();
        for s in &sp.segs {
            if let Seg::Gop { edit, .. } = s {
                news.extend(edit.news.iter());
            }
        }
        news.sort_by_key(|n| n.ins);
        let mut fsrc = File::open(p)?;
        match l.kind {
            Kind::ProRes(_) => {
                if e.kind != l.entry.kind {
                    bail!("ProRes profili tutmadı ({} / {})", mp4::fourcc_str(&e.kind), mp4::fourcc_str(&l.entry.kind));
                }
                for s in &samples {
                    ins_samples.push((ins_idx, s.offset, s.size));
                }
            }
            Kind::Avc => {
                let src = l.src.as_ref().map_err(|e| anyhow!("{e}"))?;
                let a = src.avc.as_ref().unwrap();
                let c = AvcC::parse(entry_child(&e, b"avcC")?.data())?;
                let own_sps = avc::parse_sps(c.sps.first().ok_or_else(|| anyhow!("SPS yok"))?)?;
                let own_pps_nal = c.pps.first().ok_or_else(|| anyhow!("PPS yok"))?;
                let own_pps = avc::parse_pps(own_pps_nal)?;
                if own_sps.tools != a.sps.tools {
                    bail!("eklenen karelerin kodlama araçları kaynakla uyuşmuyor");
                }
                let mut used: Vec<u32> = src_pps.clone();
                used.push(avc_id);
                let ins_pps = pick_avc_id(&used)?;
                let dst = avcc.as_mut().unwrap();
                dst.pps.push(avc::pps_with_ids(own_pps_nal, ins_pps, a.sps.id)?);
                // kaynak SPS: DPB'de eklenen kareye yer
                for s in dst.sps.iter_mut() {
                    let bigger = avc::sps_rewrite(s, frames::pow2_log(f), 1)?;
                    ps_map.insert(s.clone(), bigger.clone());
                    *s = bigger;
                }
                for (q, s) in samples.iter().enumerate() {
                    let d = read_at(&mut fsrc, s.offset, s.size)?;
                    let nf = news[q];
                    let mut outn: Vec<Vec<u8>> = Vec::new();
                    for n in nal::split_nals(&d, c.len_size)? {
                        if matches!(nal::avc_nal_type(n), 1 | 5) {
                            let mut eff = a.sps.clone();
                            eff.log2_max_poc_lsb += frames::pow2_log(f);
                            outn.push(avc::idr_to_nonref(n, &eff, &own_sps, &own_pps, ins_pps, nf.frame_num, nf.lsb)?);
                        }
                    }
                    let (o, sz) = blob.put(&nal::join_nals(&outn, l.len_size)?)?;
                    ins_samples.push((blob_idx, o, sz));
                }
            }
            Kind::Hevc => {
                let src = l.src.as_ref().map_err(|e| anyhow!("{e}"))?;
                let h = src.hevc.as_ref().unwrap();
                let c = HvcC::parse(entry_child(&e, b"hvcC")?.data())?;
                let mut own_spss = HashMap::new();
                let mut own_ppss = HashMap::new();
                let mut own_pps_nal = None;
                for n in c.nals_of(HEVC_SPS) {
                    let s = nal::parse_hevc_sps(n)?;
                    let mut a = s.tools.clone();
                    let mut b = h.sps.tools.clone();
                    // yalnızca ara kodlamayı etkileyen araçlar (amp, ara dönüşüm derinliği) karşılaştırılmaz
                    for v in [&mut a, &mut b] {
                        v[10] = 0;
                        v[14] = 0;
                    }
                    if a != b {
                        bail!("eklenen karelerin kodlama araçları kaynakla uyuşmuyor");
                    }
                    own_spss.insert(s.id, s);
                }
                for n in c.nals_of(HEVC_PPS) {
                    let p = nal::parse_hevc_pps(n)?;
                    own_ppss.insert(p.id, p);
                    own_pps_nal = Some(n.clone());
                }
                let ins_pps = next_pps;
                next_pps += 1;
                let dst = hvcc.as_mut().unwrap();
                dst.add(HEVC_PPS, nal::hevc_pps_with_ids(own_pps_nal.as_ref().ok_or_else(|| anyhow!("PPS yok"))?, ins_pps, h.sps.id)?);
                for (q, s) in samples.iter().enumerate() {
                    let d = read_at(&mut fsrc, s.offset, s.size)?;
                    let nf = news[q];
                    let mut outn: Vec<Vec<u8>> = Vec::new();
                    for n in nal::split_nals(&d, c.len_size())? {
                        if nal::hevc_nal_type(n) < 32 {
                            outn.push(frames::hevc_new_slice(n, &own_spss, &own_ppss, &h.sps, f, ins_pps, nf)?);
                        }
                    }
                    let (o, sz) = blob.put(&nal::join_nals(&outn, l.len_size)?)?;
                    ins_samples.push((blob_idx, o, sz));
                }
            }
        }
    }
    // HEVC: POC çarpanı ve/veya eklenen kareler için VPS/SPS güncellemesi
    if let Some(dst) = hvcc.as_mut() {
        let extra_dpb = if sp.inserted > 0 { 1 } else { 0 };
        if extra_dpb > 0 || f > 1 {
            for a in dst.arrays.iter_mut() {
                for n in a.nals.iter_mut() {
                    let new = match nal::hevc_nal_type(n) {
                        HEVC_VPS if extra_dpb > 0 => nal::hevc_vps_with_bigger_dpb(n, extra_dpb)?,
                        HEVC_SPS => nal::hevc_sps_rewrite(n, frames::pow2_log(f), extra_dpb)?,
                        _ => continue,
                    };
                    ps_map.insert(n.clone(), new.clone());
                    *n = new;
                }
            }
        }
    }

    // HEVC: gizlenecek resimler için pic_output_flag taşıyan PPS kopyaları
    let mut hide_pps: HashMap<u32, u32> = HashMap::new();
    let any_hidden = sp.segs.iter().any(|s| matches!(s, Seg::Gop { edit, .. } if !edit.hidden.is_empty()));
    if any_hidden {
        let dst = hvcc.as_mut().ok_or_else(|| anyhow!("gizleme yalnızca HEVC'de"))?;
        let src_ppss: Vec<Vec<u8>> = dst.nals_of(HEVC_PPS).into_iter().filter(|n| {
            nal::parse_hevc_pps(n).map(|p| src_pps.contains(&p.id)).unwrap_or(false)
        }).cloned().collect();
        for n in src_ppss {
            let p = nal::parse_hevc_pps(&n)?;
            if hide_pps.contains_key(&p.id) {
                continue;
            }
            let id = next_pps;
            next_pps += 1;
            dst.add(HEVC_PPS, nal::hevc_pps_with_output_flag(&n, id)?);
            hide_pps.insert(p.id, id);
        }
    }

    // --- yeniden kodlanan bölümler
    let mut hevc_sets: Vec<(Vec<Vec<u8>>, (u32, u32, u32))> = Vec::new();
    let mut enc: Vec<EncSeg> = Vec::new();
    for (ei, p) in encoded.iter().enumerate() {
        let m = Mp4::open(p)?;
        let (samples, e) = video_entry(&m)?;
        let mut order: Vec<usize> = (0..samples.len()).collect();
        order.sort_by_key(|&i| samples[i].pts());
        let mut disp = vec![0; samples.len()];
        for (d, &i) in order.iter().enumerate() {
            disp[i] = d;
        }
        if samples.first().map(|s| !s.sync).unwrap_or(true) {
            bail!("yeniden kodlanan bölüm anahtar kareyle başlamıyor");
        }
        let mut rewritten = None;
        match l.kind {
            Kind::Avc => {
                let c = AvcC::parse(entry_child(&e, b"avcC")?.data())?;
                let dst = avcc.as_mut().unwrap();
                for s in &c.sps {
                    let id = nal::avc_sps_info(s)?.2;
                    match dst.sps.iter().find(|x| nal::avc_sps_info(x).map(|i| i.2).ok() == Some(id)) {
                        Some(x) if x == s => {}
                        Some(_) => bail!("yeniden kodlanan bölümlerin parametre setleri birbirinden farklı"),
                        None => dst.sps.push(s.clone()),
                    }
                }
                for s in &c.pps {
                    let id = nal::avc_pps_ids(s)?.0;
                    match dst.pps.iter().find(|x| nal::avc_pps_ids(x).map(|i| i.0).ok() == Some(id)) {
                        Some(x) if x == s => {}
                        Some(_) => bail!("yeniden kodlanan bölümlerin parametre setleri birbirinden farklı"),
                        None => dst.pps.push(s.clone()),
                    }
                }
                if c.len_size != l.len_size {
                    let mut fr = File::open(p)?;
                    let mut v = Vec::new();
                    for s in &samples {
                        let d = read_at(&mut fr, s.offset, s.size)?;
                        let nals = nal::split_nals(&d, c.len_size)?;
                        v.push(blob.put(&nal::join_nals(&nals, l.len_size)?)?);
                    }
                    rewritten = Some(v);
                }
            }
            Kind::Hevc => {
                let c = HvcC::parse(entry_child(&e, b"hvcC")?.data())?;
                let ps: Vec<&Vec<u8>> = c
                    .arrays
                    .iter()
                    .filter(|a| matches!(a.nal_type(), HEVC_VPS | HEVC_SPS | HEVC_PPS))
                    .flat_map(|a| a.nals.iter())
                    .collect();
                let mut chosen: Option<nal::HevcRewriter> = None;
                for (set, bases) in &hevc_sets {
                    let mut rw = nal::HevcRewriter::new(bases.0, bases.1, bases.2);
                    let out: Vec<Vec<u8>> = ps.iter().map(|n| rw.rewrite_ps(n)).collect::<Result<_>>()?;
                    if &out == set {
                        chosen = Some(rw);
                        break;
                    }
                }
                let mut rw = match chosen {
                    Some(x) => x,
                    None => {
                        let bases = (next_vps, next_sps, next_pps);
                        let mut rw = nal::HevcRewriter::new(bases.0, bases.1, bases.2);
                        let out: Vec<Vec<u8>> = ps.iter().map(|n| rw.rewrite_ps(n)).collect::<Result<_>>()?;
                        next_vps += rw.vps_map.len().max(1) as u32;
                        next_sps += rw.sps_map.len().max(1) as u32;
                        next_pps += rw.pps_map.len().max(1) as u32;
                        let dst = hvcc.as_mut().unwrap();
                        for n in &out {
                            dst.add(nal::hevc_nal_type(n), n.clone());
                        }
                        hevc_sets.push((out, bases));
                        rw
                    }
                };
                let mut fr = File::open(p)?;
                let mut v = Vec::new();
                for s in &samples {
                    let d = read_at(&mut fr, s.offset, s.size)?;
                    let o = rw.rewrite_sample(&d, c.len_size(), l.len_size).with_context(|| format!("bölüm {ei} yeniden yazılamadı"))?;
                    v.push(blob.put(&o)?);
                }
                rewritten = Some(v);
            }
            Kind::ProRes(_) => {
                if e.kind != l.entry.kind {
                    bail!("ProRes profili tutmadı ({} / {})", mp4::fourcc_str(&e.kind), mp4::fourcc_str(&l.entry.kind));
                }
            }
        }
        enc.push(EncSeg { samples, file: 1 + ei, rewritten, disp });
    }

    // örnek tanımı
    if let Some(c) = &avcc {
        if c.sps.len() > 31 || c.pps.len() > 255 {
            bail!("çok fazla parametre seti");
        }
        for k in entry_kids.iter_mut().filter(|k| &k.kind == b"avcC") {
            *k = Atom::raw(b"avcC", c.write());
        }
    }
    if let Some(c) = &hvcc {
        for k in entry_kids.iter_mut().filter(|k| &k.kind == b"hvcC") {
            *k = Atom::raw(b"hvcC", c.write());
        }
    }
    let new_entry = mp4::rebuild_visual_entry(&l.entry, &entry_kids);

    // kaynak örneği yeniden yazılmalı mı (POC çarpanı ya da örnek içi parametre setleri)
    let hevc_src = l.src.as_ref().ok().and_then(|s| s.hevc.as_ref());
    let avc_src = l.src.as_ref().ok().and_then(|s| s.avc.as_ref());
    let need_rewrite = f > 1 || (l.inband_ps && !ps_map.is_empty());
    let mut fsrc = File::open(&l.path)?;
    let mut src_sample = |k: usize, hide: bool, blob: &mut Blob| -> Result<(usize, u64, u32)> {
        let sm = &l.samples[k];
        if !need_rewrite && !hide {
            return Ok((0, sm.offset, sm.size));
        }
        let d = read_at(&mut fsrc, sm.offset, sm.size)?;
        let mut outn: Vec<Vec<u8>> = Vec::new();
        for n in nal::split_nals(&d, l.len_size)? {
            if let Some(x) = ps_map.get(n) {
                outn.push(x.clone());
            } else if l.kind == Kind::Hevc && (f > 1 || hide) && nal::hevc_nal_type(n) < 32 {
                let h = hevc_src.ok_or_else(|| anyhow!("HEVC bilgisi yok"))?;
                let hp = if hide {
                    let (rbsp, _) = bits::unescape(&n[2..]);
                    let sh = nal::parse_slice(&rbsp, nal::hevc_nal_type(n), &h.spss, &h.ppss)?;
                    Some(*hide_pps.get(&sh.pps_id).ok_or_else(|| anyhow!("gizleme PPS'i yok"))?)
                } else {
                    None
                };
                outn.push(frames::hevc_rewrite_slice(n, h, f, hp)?);
            } else if l.kind == Kind::Avc && f > 1 && matches!(nal::avc_nal_type(n), 1 | 5) {
                let a = avc_src.ok_or_else(|| anyhow!("H.264 bilgisi yok"))?;
                outn.push(avc::scale_slice(n, &a.spss, &a.ppss, f as u32, frames::pow2_log(f))?);
            } else {
                outn.push(n.to_vec());
            }
        }
        let (o, sz) = blob.put(&nal::join_nals(&outn, l.len_size)?)?;
        Ok((blob_idx, o, sz))
    };

    // görüntü örnekleri (çözme sırasında) ve gösterim konumları
    struct OutV {
        file: usize,
        offset: u64,
        size: u32,
        sync: bool,
        /// gösterim konumu; gizli resimlerde yok
        disp: Option<usize>,
    }
    let mut vs: Vec<OutV> = Vec::with_capacity(l.samples.len() + sp.inserted);
    let mut ei = 0;
    for (si, s) in sp.segs.iter().enumerate() {
        match s {
            Seg::Gop { range, edit, .. } => {
                let (g0, g1) = *range;
                for k in g0..g1 {
                    if !edit.dropped.contains(&k) {
                        let hide = edit.hidden.contains(&k);
                        let (file, offset, size) = src_sample(k, hide, &mut blob)?;
                        let disp = if hide {
                            None
                        } else {
                            Some(*edit.out_of.get(&k).ok_or_else(|| anyhow!("kare {k} için çıktı konumu yok"))?)
                        };
                        vs.push(OutV { file, offset, size, sync: l.samples[k].sync, disp });
                    }
                    let mut after: Vec<&frames::NewFrame> = edit.news.iter().filter(|n| n.after == k).collect();
                    after.sort_by_key(|n| n.poc);
                    for nf in after {
                        let (file, offset, size) = ins_samples[nf.ins];
                        vs.push(OutV { file, offset, size, sync: matches!(l.kind, Kind::ProRes(_)), disp: Some(nf.out) });
                    }
                }
            }
            Seg::Encode { out, len } => {
                let e = &enc[ei];
                ei += 1;
                if e.samples.len() != *len {
                    bail!("yeniden kodlanan bölümde {} kare var, {len} bekleniyordu", e.samples.len());
                }
                for (q, sm) in e.samples.iter().enumerate() {
                    let (file, offset, size) = match &e.rewritten {
                        Some(v) => (blob_idx, v[q].0, v[q].1),
                        None => (e.file, sm.offset, sm.size),
                    };
                    vs.push(OutV { file, offset, size, sync: sm.sync, disp: Some(out + e.disp[q]) });
                }
            }
        }
        if si % 8 == 0 {
            (prog.cb)(0.8 + 0.03 * si as f32 / sp.segs.len().max(1) as f32, "Dosya birleştiriliyor…");
        }
    }
    blob.w.flush()?;
    drop(blob);
    inputs.push(blob_path);

    // gösterilen kare sayısı; gizli resimler sunum aralığının dışına (sona) konur
    let m_out = vs.iter().filter(|v| v.disp.is_some()).count();
    {
        let mut seen = vec![false; m_out];
        for d in vs.iter().filter_map(|v| v.disp) {
            if d >= m_out || seen[d] {
                bail!("çıktı kare sırası tutarsız");
            }
            seen[d] = true;
        }
    }
    let mut hid = 0;
    let slots: Vec<usize> = vs
        .iter()
        .map(|v| match v.disp {
            Some(d) => d,
            None => {
                hid += 1;
                m_out + hid - 1
            }
        })
        .collect();
    let delay = slots.iter().enumerate().map(|(n, &d)| n as i64 - d as i64).max().unwrap_or(0).max(0) as usize;
    let dur = l.dur;
    let cts: Vec<i32> = slots.iter().enumerate().map(|(n, &d)| ((d + delay - n) as i64 * dur as i64) as i32).collect();

    // moov
    let mut moov = l.file.moov.clone();
    let movie_ts = mp4::movie_timescale(&moov)? as u64;
    let media_dur = vs.len() as u64 * dur as u64;
    let shown_dur = m_out as u64 * dur as u64;
    // yukarı yuvarlanır (ffmpeg gibi): son kare tam süresince gösterilir
    let ts = (l.timescale as u128).max(1);
    let movie_dur = ((shown_dur as u128 * movie_ts as u128 + ts - 1) / ts) as u64;
    let trak_positions: Vec<usize> = moov.kids().iter().enumerate().filter(|(_, a)| &a.kind == b"trak").map(|(i, _)| i).collect();
    {
        let vt = &mut moov.kids_mut().unwrap()[trak_positions[l.vtrak]];
        let old_elst = mp4::read_elst(vt);
        let stbl = vt.path_mut(&[b"mdia", b"minf", b"stbl"]).ok_or_else(|| anyhow!("stbl yok"))?;
        let kids = stbl.kids_mut().unwrap();
        kids.retain(|a| matches!(&a.kind, b"stsd"));
        kids[0] = Atom::raw(b"stsd", mp4::build_stsd(&[new_entry]));
        kids.push(mp4::stts_atom(&vec![dur; vs.len()]));
        if let Some(c) = mp4::ctts_atom(&cts) {
            kids.push(c);
        }
        if let Some(s) = mp4::stss_atom(&vs.iter().map(|v| v.sync).collect::<Vec<_>>()) {
            kids.push(s);
        }
        kids.push(mp4::stsz_atom(&vs.iter().map(|v| v.size).collect::<Vec<_>>()));
        mp4::set_mdhd_duration(vt, media_dur);
        // düzenleme listesi: baştaki boş düzenlemeler korunur, ardından tüm kareler
        let mut el: Vec<(u64, i64, u32)> = old_elst.iter().take_while(|e| e.1 == -1).cloned().collect();
        let lead: u64 = el.iter().map(|e| e.0).sum();
        el.push((movie_dur, delay as i64 * dur as i64, 0x0001_0000));
        let elst = mp4::elst_atom(&el);
        match vt.child_mut(b"edts") {
            Some(edts) => {
                edts.remove_children(&[b"elst"]);
                if let Some(k) = edts.kids_mut() {
                    k.push(elst);
                }
            }
            None => {
                let edts = Atom { kind: *b"edts", body: mp4::Body::Kids(vec![elst]) };
                let k = vt.kids_mut().unwrap();
                let pos = k.iter().position(|a| &a.kind == b"mdia").unwrap_or(k.len());
                k.insert(pos, edts);
            }
        }
        mp4::set_tkhd_duration(vt, lead + movie_dur);
    }
    // yeniden zamanlanan ses izleri: örnek tabloları ve süreler yeni ses dosyasından,
    // iz kimliği, adı ve dili kaynaktan
    let mut audio_repl: HashMap<usize, (usize, Vec<Sample>, u32)> = HashMap::new();
    if !audio_files.is_empty() {
        let soun: Vec<usize> = l.file.traks().iter().enumerate().filter(|(_, t)| &mp4::handler(t) == b"soun").map(|(i, _)| i).collect();
        for (k, &ti) in soun.iter().enumerate() {
            let Some(p) = audio_files.get(k) else { continue };
            let am = Mp4::open(p)?;
            let at = am
                .traks()
                .into_iter()
                .find(|t| &mp4::handler(t) == b"soun")
                .ok_or_else(|| anyhow!("ses dosyasında ses izi yok"))?
                .clone();
            let samples = mp4::read_samples(&at)?;
            let (ats, a_media_dur) = mp4::media_timescale(&at)?;
            let a_movie_ts = mp4::movie_timescale(&am.moov)?.max(1) as u64;
            let trak = &mut moov.kids_mut().unwrap()[trak_positions[ti]];
            let old_elst = mp4::read_elst(trak);
            let old_mdia = trak.child(b"mdia").cloned().ok_or_else(|| anyhow!("mdia yok"))?;
            let mut new_mdia = at.child(b"mdia").cloned().ok_or_else(|| anyhow!("mdia yok"))?;
            if let Some(h) = old_mdia.child(b"hdlr") {
                new_mdia.set_child(h.clone());
            }
            // dil kodu
            if let (Some(om), Some(nm)) = (old_mdia.child(b"mdhd").map(|a| a.data().to_vec()), new_mdia.child_mut(b"mdhd").and_then(|a| a.data_mut())) {
                let lo = if om.first() == Some(&1) { 32 } else { 20 };
                let ln = if nm.first() == Some(&1) { 32 } else { 20 };
                if om.len() >= lo + 2 && nm.len() >= ln + 2 {
                    nm[ln..ln + 2].copy_from_slice(&om[lo..lo + 2]);
                }
            }
            trak.set_child(new_mdia);
            trak.remove_children(&[b"edts"]);
            let mut el: Vec<(u64, i64, u32)> = old_elst.iter().take_while(|e| e.1 == -1).cloned().collect();
            for &(sd, mt, r) in &mp4::read_elst(&at) {
                el.push(((sd as u128 * movie_ts as u128 / a_movie_ts as u128) as u64, mt, r));
            }
            let total: u64 = if el.iter().any(|e| e.1 != -1) {
                el.iter().map(|e| e.0).sum()
            } else {
                el.iter().map(|e| e.0).sum::<u64>() + (a_media_dur as u128 * movie_ts as u128 / ats.max(1) as u128) as u64
            };
            if !el.is_empty() {
                let edts = Atom { kind: *b"edts", body: mp4::Body::Kids(vec![mp4::elst_atom(&el)]) };
                let kids = trak.kids_mut().unwrap();
                let pos = kids.iter().position(|a| &a.kind == b"mdia").unwrap_or(kids.len());
                kids.insert(pos, edts);
            }
            mp4::set_tkhd_duration(trak, total);
            inputs.push(p.clone());
            audio_repl.insert(ti, (inputs.len() - 1, samples, ats));
        }
    }
    let max_dur = moov.kids().iter().filter(|a| &a.kind == b"trak").map(mp4::tkhd_duration).max().unwrap_or(movie_dur);
    mp4::set_mvhd_duration(&mut moov, max_dur);

    // yazılacak izler
    let mut tracks = Vec::new();
    for (ti, t) in l.file.traks().iter().enumerate() {
        if ti == l.vtrak {
            let ts = l.timescale as f64;
            tracks.push(WTrack {
                trak_index: ti,
                samples: vs
                    .iter()
                    .enumerate()
                    .map(|(n, v)| WSample { file: v.file, offset: v.offset, size: v.size, sdi: 1, time: (n as f64 * dur as f64) / ts })
                    .collect(),
            });
        } else if let Some((fi, ss, ts)) = audio_repl.get(&ti) {
            let ts = (*ts).max(1) as f64;
            tracks.push(WTrack {
                trak_index: ti,
                samples: ss.iter().map(|s| WSample { file: *fi, offset: s.offset, size: s.size, sdi: s.sdi, time: s.dts as f64 / ts }).collect(),
            });
        } else {
            let ss = mp4::read_samples(t).with_context(|| format!("{}. iz okunamadı", ti + 1))?;
            let ts = mp4::media_timescale(t)?.0.max(1) as f64;
            tracks.push(WTrack {
                trak_index: ti,
                samples: ss.iter().map(|s| WSample { file: 0, offset: s.offset, size: s.size, sdi: s.sdi, time: s.dts as f64 / ts }).collect(),
            });
        }
    }
    // üst düzeydeki ek kutular (ör. XMP)
    let mut extra = Vec::new();
    {
        let mut f = File::open(&l.path)?;
        for b in &l.file.top {
            if matches!(&b.kind, b"ftyp" | b"moov" | b"mdat" | b"free" | b"skip" | b"wide") {
                continue;
            }
            if b.size <= 16 << 20 {
                extra.push(mp4::read_box(&mut f, b)?);
            }
        }
    }
    let input_refs: Vec<&Path> = inputs.iter().map(|p| p.as_path()).collect();
    mp4::write_file(out, l.file.ftyp.as_deref(), moov, &extra, &tracks, &input_refs, &mut |x| {
        (prog.cb)(0.83 + 0.07 * x, "Dosya yazılıyor…");
    })
}

// ---------------------------------------------------------------- doğrulama

/// Videonun her karesinin MD5 özeti (gösterim sırasında)
pub fn frame_hashes(path: &Path) -> Result<Vec<String>> {
    let t = tools()?;
    let out = Command::new(&t.ffmpeg)
        .args(["-nostdin", "-hide_banner", "-loglevel", "error"])
        .args(crate::video::decode::input_args(&t))
        .arg("-i")
        .arg(path)
        .args(["-map", "0:v:0", "-an", "-sn", "-dn"])
        .args(passthrough_args(&t))
        .args(["-f", "framemd5", "-"])
        .stdin(Stdio::null())
        .output()
        .context("ffmpeg (doğrulama) başlatılamadı")?;
    if !out.status.success() {
        bail!("doğrulama için çözülemedi: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .filter_map(|l| l.rsplit(',').next().map(|h| h.trim().to_string()))
        .collect())
}

/// Çıktıyı kare kare doğrular
fn verify(l: &Layout, sp: &SegPlan, encoded: &[PathBuf], inserts: Option<&Path>, out: &Path, n_out: usize) -> Result<()> {
    let (src, outh, seg_h, ins_h) = std::thread::scope(|sc| {
        let a = sc.spawn(|| frame_hashes(&l.path));
        let b = sc.spawn(|| frame_hashes(out));
        let c = sc.spawn(|| encoded.iter().map(|p| frame_hashes(p)).collect::<Result<Vec<_>>>());
        let d = sc.spawn(|| inserts.map(frame_hashes).transpose());
        (a.join().unwrap(), b.join().unwrap(), c.join().unwrap(), d.join().unwrap())
    });
    let (src, outh, seg_h, ins_h) = (src?, outh?, seg_h?, ins_h?);
    if outh.len() != n_out {
        bail!("çıktıda {} kare çözüldü, {n_out} bekleniyordu", outh.len());
    }
    let mut ei = 0;
    for s in &sp.segs {
        match s {
            Seg::Gop { edit, .. } => {
                for (&k, &o) in &edit.out_of {
                    let j = l.disp[k];
                    if outh[o] != src[j] {
                        bail!("{o}. çıktı karesi kaynaktaki {j}. kareyle aynı değil");
                    }
                }
                for nf in &edit.news {
                    let h = ins_h.as_ref().and_then(|h| h.get(nf.ins)).ok_or_else(|| anyhow!("eklenen kare özeti yok"))?;
                    if &outh[nf.out] != h {
                        bail!("{}. çıktı karesi (eklenen) kodlayıcının ürettiğinden farklı çözüldü", nf.out);
                    }
                }
            }
            Seg::Encode { out, len } => {
                let h = &seg_h[ei];
                ei += 1;
                if h.len() != *len {
                    bail!("yeniden kodlanan bölüm {} kare verdi, {len} bekleniyordu", h.len());
                }
                for i in 0..*len {
                    if outh[out + i] != h[i] {
                        bail!("{}. çıktı karesi kodlayıcının ürettiğinden farklı çözüldü", out + i);
                    }
                }
            }
        }
    }
    Ok(())
}

/// Kayıpsız dışa aktarma. Dönüş: (istatistikler, üretilen ara kare sayısı)
/// `audio`: dudak senkronu için yeniden zamanlanmış ses (yoksa kaynağın ses izleri aynen kopyalanır)
pub fn render_lossless(
    a: &Analysis,
    plan: &Plan,
    interp: &Interpolator,
    output: &Path,
    audio: Option<&[EditedAudio]>,
    prog: &Progress,
) -> Result<(LosslessStats, usize)> {
    (prog.cb)(0.0, "Kaynak akış inceleniyor…");
    let l = inspect(&a.info, a.frame_count)?;
    let sp = segments_with(&l, plan, true);
    match render_with(a, plan, interp, output, audio, prog, &l, &sp) {
        Err(e) if sp.risky && !prog.cancel.load(Ordering::Relaxed) => {
            // POC çarpanı bu videoda bir hareket vektörünü farklı yuvarlattı: çarpansız dene
            let sp2 = segments_with(&l, plan, false);
            render_with(a, plan, interp, output, audio, prog, &l, &sp2).map_err(|e2| e2.context(format!("ilk deneme: {e:#}")))
        }
        r => r,
    }
}

#[allow(clippy::too_many_arguments)]
fn render_with(
    a: &Analysis,
    plan: &Plan,
    interp: &Interpolator,
    output: &Path,
    audio: Option<&[EditedAudio]>,
    prog: &Progress,
    l: &Layout,
    sp: &SegPlan,
) -> Result<(LosslessStats, usize)> {
    let (l, sp) = (l, sp);
    let tmp = TempDir::new()?;
    let avc_id = match l.kind {
        Kind::Avc => {
            let (_, sps, pps) = ps_ids(l.kind, &l.ps_nals)?;
            let used: Vec<u32> = sps.into_iter().chain(pps).collect();
            pick_avc_id(&used)?
        }
        _ => 0,
    };
    let mut interpolated = 0;
    let (encoded, inserts) = encode_parts(a, plan, l, sp, interp, &tmp.0, avc_id, prog, &mut interpolated)?;
    if prog.cancel.load(Ordering::Relaxed) {
        bail!("İptal edildi");
    }
    (prog.cb)(0.8, "Dosya birleştiriliyor…");
    // yeniden zamanlanan ses: kaynakla aynı kapsayıcı biçiminde ayrı dosyalara kodlanır
    let mut audio_files = Vec::new();
    if let Some(ed) = audio {
        let mov = l.path.extension().map(|e| e.to_string_lossy().eq_ignore_ascii_case("mov")).unwrap_or(false);
        for (k, e) in ed.iter().enumerate() {
            let p = tmp.0.join(format!("audio{k}.{}", if mov { "mov" } else { "mp4" }));
            Encoder::encode_audio_file(e, &p, mov)?;
            audio_files.push(p);
        }
    }
    assemble(l, sp, &encoded, inserts.as_deref(), avc_id, &audio_files, &tmp.0, output, prog)?;
    (prog.cb)(0.9, "Kareler doğrulanıyor…");
    if let Err(e) = verify(l, sp, &encoded, inserts.as_deref(), output, plan.frames.len()) {
        let _ = std::fs::remove_file(output);
        return Err(e.context("kayıpsız çıktı doğrulanamadı"));
    }
    let (copied, inserted, reencoded, dropped) = sp.counts();
    let size_in = std::fs::metadata(&l.path).map(|m| m.len()).unwrap_or(0);
    let size_out = std::fs::metadata(output).map(|m| m.len()).unwrap_or(0);
    Ok((
        LosslessStats {
            codec: l.kind.label().to_string(),
            copied,
            inserted,
            dropped,
            reencoded,
            segments: sp.segs.iter().filter(|s| matches!(s, Seg::Encode { .. })).count(),
            verified: true,
            size_in,
            size_out,
        },
        interpolated,
    ))
}
