//! MP4 / QuickTime (MOV) kapsayıcısını okuma ve yeniden yazma.
//!
//! Yalnızca kayıpsız dışa aktarmanın ihtiyacı kadarı: kutu ağacı, örnek tabloları
//! (stsz/stsc/stco/co64/stts/ctts/stss), ve örnekleri yeni bir `mdat` içine
//! (izler arasında zamana göre serpiştirerek) yazan, `moov`'u başa koyan yazıcı.

use anyhow::{anyhow, bail, Context, Result};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

pub type FourCC = [u8; 4];

/// İçine inilen kap kutuları (diğerleri ham bayt olarak taşınır)
const CONTAINERS: [&FourCC; 6] = [b"moov", b"trak", b"mdia", b"minf", b"stbl", b"edts"];

#[derive(Clone, Debug)]
pub enum Body {
    Raw(Vec<u8>),
    Kids(Vec<Atom>),
}

#[derive(Clone, Debug)]
pub struct Atom {
    pub kind: FourCC,
    pub body: Body,
}

pub fn fourcc_str(k: &FourCC) -> String {
    k.iter().map(|&c| if c.is_ascii_graphic() || c == b' ' { c as char } else { '?' }).collect()
}

impl Atom {
    pub fn raw(kind: &FourCC, data: Vec<u8>) -> Atom {
        Atom { kind: *kind, body: Body::Raw(data) }
    }
    pub fn data(&self) -> &[u8] {
        match &self.body {
            Body::Raw(d) => d,
            Body::Kids(_) => &[],
        }
    }
    pub fn data_mut(&mut self) -> Option<&mut Vec<u8>> {
        match &mut self.body {
            Body::Raw(d) => Some(d),
            Body::Kids(_) => None,
        }
    }
    pub fn kids(&self) -> &[Atom] {
        match &self.body {
            Body::Kids(k) => k,
            Body::Raw(_) => &[],
        }
    }
    pub fn kids_mut(&mut self) -> Option<&mut Vec<Atom>> {
        match &mut self.body {
            Body::Kids(k) => Some(k),
            Body::Raw(_) => None,
        }
    }
    pub fn child(&self, kind: &FourCC) -> Option<&Atom> {
        self.kids().iter().find(|a| &a.kind == kind)
    }
    pub fn child_mut(&mut self, kind: &FourCC) -> Option<&mut Atom> {
        self.kids_mut()?.iter_mut().find(|a| &a.kind == kind)
    }
    /// İç içe yol: ["mdia", "minf", "stbl"]
    pub fn path(&self, p: &[&FourCC]) -> Option<&Atom> {
        let mut cur = self;
        for k in p {
            cur = cur.child(k)?;
        }
        Some(cur)
    }
    pub fn path_mut(&mut self, p: &[&FourCC]) -> Option<&mut Atom> {
        let mut cur = self;
        for k in p {
            cur = cur.child_mut(k)?;
        }
        Some(cur)
    }
    /// Aynı türden çocuğu değiştirir; yoksa ekler
    pub fn set_child(&mut self, a: Atom) {
        if let Some(k) = self.kids_mut() {
            if let Some(x) = k.iter_mut().find(|x| x.kind == a.kind) {
                *x = a;
            } else {
                k.push(a);
            }
        }
    }
    pub fn remove_children(&mut self, kinds: &[&FourCC]) {
        if let Some(k) = self.kids_mut() {
            k.retain(|x| !kinds.contains(&&x.kind));
        }
    }
    pub fn write(&self, out: &mut Vec<u8>) {
        let start = out.len();
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.extend_from_slice(&self.kind);
        match &self.body {
            Body::Raw(d) => out.extend_from_slice(d),
            Body::Kids(k) => {
                for a in k {
                    a.write(out);
                }
            }
        }
        let size = (out.len() - start) as u32;
        out[start..start + 4].copy_from_slice(&size.to_be_bytes());
    }
    pub fn encoded_len(&self) -> usize {
        8 + match &self.body {
            Body::Raw(d) => d.len(),
            Body::Kids(k) => k.iter().map(|a| a.encoded_len()).sum(),
        }
    }
}

pub fn parse_atoms(data: &[u8]) -> Result<Vec<Atom>> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i + 8 <= data.len() {
        let size32 = u32::from_be_bytes(data[i..i + 4].try_into().unwrap()) as u64;
        let kind: FourCC = data[i + 4..i + 8].try_into().unwrap();
        let (hdr, size) = match size32 {
            1 => {
                if i + 16 > data.len() {
                    bail!("bozuk kutu başlığı");
                }
                (16usize, u64::from_be_bytes(data[i + 8..i + 16].try_into().unwrap()))
            }
            0 => (8usize, (data.len() - i) as u64),
            s => (8usize, s),
        };
        if size < hdr as u64 || i as u64 + size > data.len() as u64 {
            // QuickTime'da kapların sonunda 4 baytlık sıfır sonlandırıcı olabilir
            if size32 == 0 && data.len() - i < 8 {
                break;
            }
            bail!("bozuk kutu: {} (boyut {size})", fourcc_str(&kind));
        }
        let body = &data[i + hdr..i + size as usize];
        let atom = if CONTAINERS.contains(&&kind) {
            Atom { kind, body: Body::Kids(parse_atoms(body)?) }
        } else {
            Atom { kind, body: Body::Raw(body.to_vec()) }
        };
        out.push(atom);
        i += size as usize;
    }
    Ok(out)
}

/// Dosyanın en üst düzey kutuları
#[derive(Clone, Debug)]
pub struct TopBox {
    pub kind: FourCC,
    pub offset: u64,
    pub header: u64,
    pub size: u64,
}

pub fn scan_top(f: &mut File) -> Result<Vec<TopBox>> {
    let len = f.metadata()?.len();
    let mut out = Vec::new();
    let mut off = 0u64;
    while off + 8 <= len {
        f.seek(SeekFrom::Start(off))?;
        let mut h = [0u8; 16];
        f.read_exact(&mut h[..8])?;
        let size32 = u32::from_be_bytes(h[..4].try_into().unwrap()) as u64;
        let kind: FourCC = h[4..8].try_into().unwrap();
        let (header, size) = match size32 {
            1 => {
                f.read_exact(&mut h[8..16])?;
                (16, u64::from_be_bytes(h[8..16].try_into().unwrap()))
            }
            0 => (8, len - off),
            s => (8, s),
        };
        if size < header || off + size > len {
            bail!("bozuk dosya yapısı ({} kutusu)", fourcc_str(&kind));
        }
        out.push(TopBox { kind, offset: off, header, size });
        off += size;
    }
    Ok(out)
}

pub fn read_box(f: &mut File, b: &TopBox) -> Result<Vec<u8>> {
    if b.size > 512 << 20 {
        bail!("{} kutusu çok büyük", fourcc_str(&b.kind));
    }
    f.seek(SeekFrom::Start(b.offset))?;
    let mut v = vec![0u8; b.size as usize];
    f.read_exact(&mut v)?;
    Ok(v)
}

#[derive(Clone, Copy, Debug)]
pub struct Sample {
    pub offset: u64,
    pub size: u32,
    pub dts: i64,
    /// sunum zamanı = dts + cts
    pub cts: i32,
    pub dur: u32,
    pub sync: bool,
    /// örnek tanımı (stsd girdisi), 1'den başlar
    pub sdi: u32,
}

impl Sample {
    pub fn pts(&self) -> i64 {
        self.dts + self.cts as i64
    }
}

fn be32(d: &[u8], i: usize) -> Result<u32> {
    d.get(i..i + 4).map(|s| u32::from_be_bytes(s.try_into().unwrap())).ok_or_else(|| anyhow!("kısa tablo"))
}
fn be64(d: &[u8], i: usize) -> Result<u64> {
    d.get(i..i + 8).map(|s| u64::from_be_bytes(s.try_into().unwrap())).ok_or_else(|| anyhow!("kısa tablo"))
}
pub fn be16(d: &[u8], i: usize) -> u16 {
    u16::from_be_bytes([d[i], d[i + 1]])
}

pub fn handler(trak: &Atom) -> FourCC {
    trak.path(&[b"mdia", b"hdlr"])
        .and_then(|h| h.data().get(8..12))
        .map(|s| s.try_into().unwrap())
        .unwrap_or(*b"????")
}

/// (zaman ölçeği, süre) — mdhd'den
pub fn media_timescale(trak: &Atom) -> Result<(u32, u64)> {
    let d = trak.path(&[b"mdia", b"mdhd"]).ok_or_else(|| anyhow!("mdhd yok"))?.data();
    if d.first() == Some(&1) {
        Ok((be32(d, 20)?, be64(d, 24)?))
    } else {
        Ok((be32(d, 12)?, be32(d, 16)? as u64))
    }
}

pub fn movie_timescale(moov: &Atom) -> Result<u32> {
    let d = moov.child(b"mvhd").ok_or_else(|| anyhow!("mvhd yok"))?.data();
    if d.first() == Some(&1) {
        be32(d, 20)
    } else {
        be32(d, 12)
    }
}

/// Bir izin örnek listesi (çözme sırasında)
pub fn read_samples(trak: &Atom) -> Result<Vec<Sample>> {
    let stbl = trak.path(&[b"mdia", b"minf", b"stbl"]).ok_or_else(|| anyhow!("stbl yok"))?;
    let get = |k: &FourCC| stbl.child(k).map(|a| a.data());
    // boyutlar
    let stsz = get(b"stsz").ok_or_else(|| anyhow!("stsz yok (stz2 desteklenmiyor)"))?;
    let fixed = be32(stsz, 4)?;
    let count = be32(stsz, 8)? as usize;
    let mut sizes = Vec::with_capacity(count);
    for i in 0..count {
        sizes.push(if fixed != 0 { fixed } else { be32(stsz, 12 + 4 * i)? });
    }
    // parça (chunk) konumları
    let chunk_offs: Vec<u64> = if let Some(d) = get(b"stco") {
        let n = be32(d, 4)? as usize;
        (0..n).map(|i| be32(d, 8 + 4 * i).map(|v| v as u64)).collect::<Result<_>>()?
    } else if let Some(d) = get(b"co64") {
        let n = be32(d, 4)? as usize;
        (0..n).map(|i| be64(d, 8 + 8 * i)).collect::<Result<_>>()?
    } else {
        bail!("stco/co64 yok");
    };
    let stsc = get(b"stsc").ok_or_else(|| anyhow!("stsc yok"))?;
    let nsc = be32(stsc, 4)? as usize;
    let mut sc = Vec::with_capacity(nsc);
    for i in 0..nsc {
        sc.push((be32(stsc, 8 + 12 * i)?, be32(stsc, 12 + 12 * i)?, be32(stsc, 16 + 12 * i)?));
    }
    let mut samples = Vec::with_capacity(count);
    let mut si = 0usize;
    for (ci, &coff) in chunk_offs.iter().enumerate() {
        let chunk_no = ci as u32 + 1;
        let e = sc.iter().rev().find(|e| e.0 <= chunk_no).ok_or_else(|| anyhow!("bozuk stsc"))?;
        let mut off = coff;
        for _ in 0..e.1 {
            if si >= count {
                break;
            }
            samples.push(Sample { offset: off, size: sizes[si], dts: 0, cts: 0, dur: 0, sync: true, sdi: e.2 });
            off += sizes[si] as u64;
            si += 1;
        }
    }
    if si != count {
        bail!("örnek tablosu tutarsız ({si}/{count})");
    }
    // zamanlar
    let stts = get(b"stts").ok_or_else(|| anyhow!("stts yok"))?;
    let n = be32(stts, 4)? as usize;
    let mut k = 0usize;
    let mut t = 0i64;
    for i in 0..n {
        let c = be32(stts, 8 + 8 * i)? as usize;
        let d = be32(stts, 12 + 8 * i)?;
        for _ in 0..c {
            if k < count {
                samples[k].dts = t;
                samples[k].dur = d;
                t += d as i64;
                k += 1;
            }
        }
    }
    if let Some(ctts) = get(b"ctts") {
        let n = be32(ctts, 4)? as usize;
        let mut k = 0usize;
        for i in 0..n {
            let c = be32(ctts, 8 + 8 * i)? as usize;
            let o = be32(ctts, 12 + 8 * i)? as i32;
            for _ in 0..c {
                if k < count {
                    samples[k].cts = o;
                    k += 1;
                }
            }
        }
    }
    if let Some(stss) = get(b"stss") {
        for s in samples.iter_mut() {
            s.sync = false;
        }
        let n = be32(stss, 4)? as usize;
        for i in 0..n {
            let num = be32(stss, 8 + 4 * i)? as usize;
            if num >= 1 && num <= count {
                samples[num - 1].sync = true;
            }
        }
    }
    Ok(samples)
}

/// Bir mp4/mov dosyasının ayrıştırılmış hâli
pub struct Mp4 {
    pub top: Vec<TopBox>,
    pub ftyp: Option<Vec<u8>>,
    pub moov: Atom,
}

impl Mp4 {
    pub fn open(path: &Path) -> Result<Mp4> {
        let mut f = File::open(path).with_context(|| format!("{} açılamadı", path.display()))?;
        let top = scan_top(&mut f)?;
        let mut ftyp = None;
        let mut moov = None;
        for b in &top {
            match &b.kind {
                b"ftyp" => ftyp = Some(read_box(&mut f, b)?),
                b"moov" => {
                    let raw = read_box(&mut f, b)?;
                    let mut atoms = parse_atoms(&raw)?;
                    moov = atoms.pop();
                }
                b"moof" => bail!("parçalı (fragmented) MP4 desteklenmiyor"),
                _ => {}
            }
        }
        let moov = moov.ok_or_else(|| anyhow!("moov kutusu bulunamadı"))?;
        if moov.child(b"mvex").is_some() {
            bail!("parçalı (fragmented) MP4 desteklenmiyor");
        }
        Ok(Mp4 { top, ftyp, moov })
    }

    pub fn traks(&self) -> Vec<&Atom> {
        self.moov.kids().iter().filter(|a| &a.kind == b"trak").collect()
    }
}

/// stsd içindeki örnek girdileri (ham kutular)
pub fn stsd_entries(stsd: &[u8]) -> Result<Vec<Atom>> {
    if stsd.len() < 8 {
        bail!("kısa stsd");
    }
    let n = be32(stsd, 4)? as usize;
    let v = parse_atoms(&stsd[8..])?;
    if v.len() != n {
        bail!("stsd girdi sayısı tutarsız");
    }
    Ok(v)
}

pub fn build_stsd(entries: &[Atom]) -> Vec<u8> {
    let mut d = vec![0u8; 8];
    d[4..8].copy_from_slice(&(entries.len() as u32).to_be_bytes());
    for e in entries {
        e.write(&mut d);
    }
    d
}

/// Görüntü örnek girdisinin (avc1/hvc1/apch…) sabit alanları 78 bayt; ardından alt kutular
pub const VISUAL_ENTRY_FIXED: usize = 78;

pub fn visual_entry_children(entry: &Atom) -> Result<Vec<Atom>> {
    let d = entry.data();
    if d.len() < VISUAL_ENTRY_FIXED {
        bail!("kısa görüntü örnek girdisi");
    }
    parse_atoms(&d[VISUAL_ENTRY_FIXED..])
}

pub fn rebuild_visual_entry(entry: &Atom, kids: &[Atom]) -> Atom {
    let mut d = entry.data()[..VISUAL_ENTRY_FIXED].to_vec();
    for k in kids {
        k.write(&mut d);
    }
    Atom::raw(&entry.kind, d)
}

// ------------------------------------------------------------ tablo yazıcılar

fn full_box(version: u8) -> Vec<u8> {
    vec![version, 0, 0, 0]
}

pub fn stts_atom(durs: &[u32]) -> Atom {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for &d in durs {
        match runs.last_mut() {
            Some((c, x)) if *x == d => *c += 1,
            _ => runs.push((1, d)),
        }
    }
    let mut d = full_box(0);
    d.extend((runs.len() as u32).to_be_bytes());
    for (c, x) in runs {
        d.extend(c.to_be_bytes());
        d.extend(x.to_be_bytes());
    }
    Atom::raw(b"stts", d)
}

pub fn ctts_atom(offs: &[i32]) -> Option<Atom> {
    if offs.iter().all(|&o| o == 0) {
        return None;
    }
    let neg = offs.iter().any(|&o| o < 0);
    let mut runs: Vec<(u32, i32)> = Vec::new();
    for &o in offs {
        match runs.last_mut() {
            Some((c, x)) if *x == o => *c += 1,
            _ => runs.push((1, o)),
        }
    }
    let mut d = full_box(if neg { 1 } else { 0 });
    d.extend((runs.len() as u32).to_be_bytes());
    for (c, x) in runs {
        d.extend(c.to_be_bytes());
        d.extend(x.to_be_bytes());
    }
    Some(Atom::raw(b"ctts", d))
}

pub fn stss_atom(sync: &[bool]) -> Option<Atom> {
    if sync.iter().all(|&s| s) {
        return None;
    }
    let idx: Vec<u32> = sync.iter().enumerate().filter(|(_, &s)| s).map(|(i, _)| i as u32 + 1).collect();
    let mut d = full_box(0);
    d.extend((idx.len() as u32).to_be_bytes());
    for i in idx {
        d.extend(i.to_be_bytes());
    }
    Some(Atom::raw(b"stss", d))
}

pub fn stsz_atom(sizes: &[u32]) -> Atom {
    let mut d = full_box(0);
    let same = sizes.first().map(|&s| sizes.iter().all(|&x| x == s)).unwrap_or(true) && !sizes.is_empty();
    if same {
        d.extend(sizes[0].to_be_bytes());
        d.extend((sizes.len() as u32).to_be_bytes());
    } else {
        d.extend(0u32.to_be_bytes());
        d.extend((sizes.len() as u32).to_be_bytes());
        for s in sizes {
            d.extend(s.to_be_bytes());
        }
    }
    Atom::raw(b"stsz", d)
}

/// Bir alanın sürüme göre (32/64 bit) yerini bulup yeni değer yazar.
/// `v0`/`v1`: sürüm 0 ve 1'deki bayt konumu (tam kutu başlığı dahil)
fn set_dur_field(d: &mut [u8], v0: usize, v1: usize, val: u64) {
    if d.first() == Some(&1) {
        if d.len() >= v1 + 8 {
            d[v1..v1 + 8].copy_from_slice(&val.to_be_bytes());
        }
    } else if d.len() >= v0 + 4 {
        d[v0..v0 + 4].copy_from_slice(&(val.min(u32::MAX as u64) as u32).to_be_bytes());
    }
}

pub fn set_mdhd_duration(trak: &mut Atom, dur: u64) {
    if let Some(d) = trak.path_mut(&[b"mdia", b"mdhd"]).and_then(|a| a.data_mut()) {
        set_dur_field(d, 16, 24, dur);
    }
}

pub fn set_tkhd_duration(trak: &mut Atom, dur: u64) {
    if let Some(d) = trak.child_mut(b"tkhd").and_then(|a| a.data_mut()) {
        set_dur_field(d, 20, 28, dur);
    }
}

pub fn tkhd_duration(trak: &Atom) -> u64 {
    let Some(d) = trak.child(b"tkhd").map(|a| a.data()) else { return 0 };
    if d.first() == Some(&1) {
        be64(d, 28).unwrap_or(0)
    } else {
        be32(d, 20).unwrap_or(0) as u64
    }
}

pub fn set_mvhd_duration(moov: &mut Atom, dur: u64) {
    if let Some(d) = moov.child_mut(b"mvhd").and_then(|a| a.data_mut()) {
        set_dur_field(d, 16, 24, dur);
    }
}

/// edts/elst girdileri: (süre — film zaman ölçeğinde, medya zamanı, hız)
pub fn read_elst(trak: &Atom) -> Vec<(u64, i64, u32)> {
    let Some(d) = trak.path(&[b"edts", b"elst"]).map(|a| a.data()) else { return vec![] };
    let v1 = d.first() == Some(&1);
    let n = be32(d, 4).unwrap_or(0) as usize;
    let mut out = Vec::new();
    let mut i = 8;
    for _ in 0..n {
        if v1 {
            let (Ok(sd), Ok(mt), Ok(r)) = (be64(d, i), be64(d, i + 8), be32(d, i + 16)) else { break };
            out.push((sd, mt as i64, r));
            i += 20;
        } else {
            let (Ok(sd), Ok(mt), Ok(r)) = (be32(d, i), be32(d, i + 4), be32(d, i + 8)) else { break };
            out.push((sd as u64, mt as i32 as i64, r));
            i += 12;
        }
    }
    out
}

pub fn elst_atom(entries: &[(u64, i64, u32)]) -> Atom {
    let big = entries.iter().any(|e| e.0 > u32::MAX as u64 || e.1 > i32::MAX as i64);
    let mut d = full_box(if big { 1 } else { 0 });
    d.extend((entries.len() as u32).to_be_bytes());
    for &(sd, mt, r) in entries {
        if big {
            d.extend(sd.to_be_bytes());
            d.extend(mt.to_be_bytes());
        } else {
            d.extend((sd as u32).to_be_bytes());
            d.extend((mt as i32).to_be_bytes());
        }
        d.extend(r.to_be_bytes());
    }
    Atom::raw(b"elst", d)
}

// ------------------------------------------------------------------ yazıcı

/// Çıktıya yazılacak bir örnek: hangi dosyanın hangi konumundan
#[derive(Clone, Copy, Debug)]
pub struct WSample {
    pub file: usize,
    pub offset: u64,
    pub size: u32,
    pub sdi: u32,
    /// serpiştirme için saniye cinsinden çözme zamanı
    pub time: f64,
}

pub struct WTrack {
    /// moov içindeki trak sırası
    pub trak_index: usize,
    pub samples: Vec<WSample>,
}

struct Chunk {
    track: usize,
    first: usize,
    count: usize,
    bytes: u64,
    time: f64,
}

fn chunkify(tracks: &[WTrack], target_sec: f64, max_bytes: u64) -> Vec<Chunk> {
    let mut chunks = Vec::new();
    for (ti, t) in tracks.iter().enumerate() {
        let mut i = 0;
        while i < t.samples.len() {
            let s0 = t.samples[i];
            let mut j = i;
            let mut bytes = 0u64;
            while j < t.samples.len() {
                let s = t.samples[j];
                if j > i && (s.sdi != s0.sdi || s.time - s0.time >= target_sec || bytes + s.size as u64 > max_bytes) {
                    break;
                }
                bytes += s.size as u64;
                j += 1;
            }
            chunks.push(Chunk { track: ti, first: i, count: j - i, bytes, time: s0.time });
            i = j;
        }
    }
    chunks.sort_by(|a, b| a.time.partial_cmp(&b.time).unwrap_or(std::cmp::Ordering::Equal).then(a.track.cmp(&b.track)));
    chunks
}

fn stsc_atom(chunks: &[(u32, u32)]) -> Atom {
    // (örnek sayısı, sdi) dizisinden sıkıştırılmış stsc
    let mut entries: Vec<(u32, u32, u32)> = Vec::new();
    for (i, &(n, sdi)) in chunks.iter().enumerate() {
        match entries.last() {
            Some(&(_, pn, ps)) if pn == n && ps == sdi => {}
            _ => entries.push((i as u32 + 1, n, sdi)),
        }
    }
    let mut d = full_box(0);
    d.extend((entries.len() as u32).to_be_bytes());
    for (a, b, c) in entries {
        d.extend(a.to_be_bytes());
        d.extend(b.to_be_bytes());
        d.extend(c.to_be_bytes());
    }
    Atom::raw(b"stsc", d)
}

fn chunk_offsets_atom(offs: &[u64], co64: bool) -> Atom {
    let mut d = full_box(0);
    d.extend((offs.len() as u32).to_be_bytes());
    if co64 {
        for o in offs {
            d.extend(o.to_be_bytes());
        }
        Atom::raw(b"co64", d)
    } else {
        for o in offs {
            d.extend((*o as u32).to_be_bytes());
        }
        Atom::raw(b"stco", d)
    }
}

/// Örnekleri yeni bir dosyaya yazar. `moov` içindeki her izin stsc ve stco/co64
/// tabloları yeni yerleşime göre yeniden üretilir (diğer tablolar çağıranındır).
/// `extra`: moov'dan sonra mdat'tan önce aynen yazılacak üst düzey kutular.
pub fn write_file(
    out_path: &Path,
    ftyp: Option<&[u8]>,
    mut moov: Atom,
    extra: &[Vec<u8>],
    tracks: &[WTrack],
    inputs: &[&Path],
    progress: &mut dyn FnMut(f32),
) -> Result<()> {
    let chunks = chunkify(tracks, 0.5, 8 << 20);
    let payload: u64 = chunks.iter().map(|c| c.bytes).sum();
    // stsc her iz için sabit; ofsetler sonradan
    let mut per_track: Vec<Vec<(u32, u32)>> = vec![Vec::new(); tracks.len()];
    for c in &chunks {
        per_track[c.track].push((c.count as u32, tracks[c.track].samples[c.first].sdi));
    }
    let trak_idx: Vec<usize> = moov
        .kids()
        .iter()
        .enumerate()
        .filter(|(_, a)| &a.kind == b"trak")
        .map(|(i, _)| i)
        .collect();
    let ftyp_len = ftyp.map(|f| f.len() as u64).unwrap_or(0);
    let extra_len: u64 = extra.iter().map(|e| e.len() as u64).sum();
    let co64 = payload + ftyp_len + extra_len + (64 << 20) > u32::MAX as u64;
    let mdat_hdr: u64 = if payload + 8 > u32::MAX as u64 { 16 } else { 8 };

    let build = |moov: &mut Atom, base: u64| -> Result<()> {
        let mut rel = 0u64;
        let mut offs: Vec<Vec<u64>> = vec![Vec::new(); tracks.len()];
        for c in &chunks {
            offs[c.track].push(base + rel);
            rel += c.bytes;
        }
        for (ti, t) in tracks.iter().enumerate() {
            let mi = *trak_idx.get(t.trak_index).ok_or_else(|| anyhow!("iz yok"))?;
            let trak = &mut moov.kids_mut().unwrap()[mi];
            let stbl = trak.path_mut(&[b"mdia", b"minf", b"stbl"]).ok_or_else(|| anyhow!("stbl yok"))?;
            stbl.remove_children(&[b"stco", b"co64", b"stsc"]);
            let kids = stbl.kids_mut().unwrap();
            // stsc, stsz'den önce; ofsetler en sona (sıra katı değil ama alışılmış düzen)
            let pos = kids.iter().position(|a| &a.kind == b"stsz").unwrap_or(kids.len());
            kids.insert(pos, stsc_atom(&per_track[ti]));
            kids.push(chunk_offsets_atom(&offs[ti], co64));
        }
        Ok(())
    };
    build(&mut moov, 0)?;
    let moov_len = moov.encoded_len() as u64;
    let base = ftyp_len + moov_len + extra_len + mdat_hdr;
    build(&mut moov, base)?;
    let mut moov_bytes = Vec::with_capacity(moov_len as usize);
    moov.write(&mut moov_bytes);
    if moov_bytes.len() as u64 != moov_len {
        bail!("moov boyutu tutarsız");
    }

    let mut files: Vec<BufReader<File>> = inputs
        .iter()
        .map(|p| File::open(p).map(|f| BufReader::with_capacity(1 << 20, f)).with_context(|| format!("{} açılamadı", p.display())))
        .collect::<Result<_>>()?;
    let mut pos_in: Vec<u64> = vec![u64::MAX; files.len()];
    let tmp = out_path.with_extension("framefix-tmp");
    let res: Result<()> = (|| {
        let mut w = BufWriter::with_capacity(4 << 20, File::create(&tmp).context("çıktı dosyası oluşturulamadı")?);
        if let Some(f) = ftyp {
            w.write_all(f)?;
        }
        w.write_all(&moov_bytes)?;
        for e in extra {
            w.write_all(e)?;
        }
        if mdat_hdr == 16 {
            w.write_all(&1u32.to_be_bytes())?;
            w.write_all(b"mdat")?;
            w.write_all(&(payload + 16).to_be_bytes())?;
        } else {
            w.write_all(&((payload + 8) as u32).to_be_bytes())?;
            w.write_all(b"mdat")?;
        }
        let mut buf = Vec::new();
        let mut done = 0u64;
        for (ci, c) in chunks.iter().enumerate() {
            for s in &tracks[c.track].samples[c.first..c.first + c.count] {
                let fi = s.file;
                if pos_in[fi] != s.offset {
                    files[fi].seek(SeekFrom::Start(s.offset))?;
                }
                buf.resize(s.size as usize, 0);
                files[fi].read_exact(&mut buf).context("örnek okunamadı")?;
                pos_in[fi] = s.offset + s.size as u64;
                w.write_all(&buf)?;
                done += s.size as u64;
            }
            if ci % 16 == 0 {
                progress(done as f32 / payload.max(1) as f32);
            }
        }
        w.flush()?;
        drop(w);
        std::fs::rename(&tmp, out_path).context("çıktı dosyası taşınamadı")?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}
