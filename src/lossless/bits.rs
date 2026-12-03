//! Bit düzeyinde okuma/yazma ve NAL "emulation prevention" işlemleri.

use anyhow::{bail, Result};

/// NAL yükünden (başlık hariç) taklit önleme baytlarını (00 00 03) çıkarır.
/// Dönen ikinci değer: RBSP'deki her baytın kaçışlı veride hangi konumdan geldiği.
pub fn unescape(data: &[u8]) -> (Vec<u8>, Vec<usize>) {
    let mut out = Vec::with_capacity(data.len());
    let mut pos = Vec::with_capacity(data.len());
    let mut zeros = 0;
    for (i, &b) in data.iter().enumerate() {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        if b == 0 {
            zeros += 1;
        } else {
            zeros = 0;
        }
        out.push(b);
        pos.push(i);
    }
    (out, pos)
}

/// RBSP'ye taklit önleme baytlarını ekler.
pub fn escape(rbsp: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rbsp.len() + 8);
    let mut zeros = 0;
    for &b in rbsp {
        if zeros >= 2 && b <= 3 {
            out.push(3);
            zeros = 0;
        }
        if b == 0 {
            zeros += 1;
        } else {
            zeros = 0;
        }
        out.push(b);
    }
    out
}

pub struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BitReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        BitReader { data, pos: 0 }
    }
    pub fn pos(&self) -> usize {
        self.pos
    }
    pub fn bits_left(&self) -> isize {
        self.data.len() as isize * 8 - self.pos as isize
    }
    pub fn bit(&mut self) -> Result<u32> {
        if self.pos >= self.data.len() * 8 {
            bail!("bit akışı beklenenden kısa");
        }
        let b = (self.data[self.pos >> 3] >> (7 - (self.pos & 7))) & 1;
        self.pos += 1;
        Ok(b as u32)
    }
    pub fn flag(&mut self) -> Result<bool> {
        Ok(self.bit()? == 1)
    }
    pub fn u(&mut self, n: u32) -> Result<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            v = (v << 1) | self.bit()?;
        }
        Ok(v)
    }
    pub fn skip(&mut self, n: usize) -> Result<()> {
        if self.pos + n > self.data.len() * 8 {
            bail!("bit akışı beklenenden kısa");
        }
        self.pos += n;
        Ok(())
    }
    pub fn ue(&mut self) -> Result<u32> {
        let mut lz = 0;
        while self.bit()? == 0 {
            lz += 1;
            if lz > 31 {
                bail!("geçersiz Exp-Golomb kodu");
            }
        }
        if lz == 0 {
            return Ok(0);
        }
        Ok(((1u64 << lz) - 1 + self.u(lz)? as u64) as u32)
    }
    pub fn se(&mut self) -> Result<i32> {
        let k = self.ue()? as i64;
        Ok(if k & 1 == 1 { ((k + 1) / 2) as i32 } else { -(k / 2) as i32 })
    }
    /// RBSP sonundaki durdurma bitinin konumu (son 1 biti)
    pub fn trailing_stop_bit(data: &[u8]) -> Option<usize> {
        for (i, &b) in data.iter().enumerate().rev() {
            if b != 0 {
                return Some(i * 8 + 7 - b.trailing_zeros() as usize);
            }
        }
        None
    }
}

#[derive(Default)]
pub struct BitWriter {
    pub data: Vec<u8>,
    nbits: usize,
}

impl BitWriter {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn bit(&mut self, b: u32) {
        if self.nbits % 8 == 0 {
            self.data.push(0);
        }
        if b & 1 == 1 {
            let last = self.data.len() - 1;
            self.data[last] |= 1 << (7 - (self.nbits % 8));
        }
        self.nbits += 1;
    }
    pub fn u(&mut self, v: u32, n: u32) {
        for i in (0..n).rev() {
            self.bit((v >> i) & 1);
        }
    }
    pub fn ue(&mut self, v: u32) {
        let x = v as u64 + 1;
        let len = 64 - x.leading_zeros();
        for _ in 0..len - 1 {
            self.bit(0);
        }
        for i in (0..len).rev() {
            self.bit(((x >> i) & 1) as u32);
        }
    }
    /// `src` içindeki [from, to) bit aralığını aynen kopyalar
    pub fn copy_bits(&mut self, src: &[u8], from: usize, to: usize) {
        let mut i = from;
        while i < to && i % 8 != 0 {
            self.bit(((src[i >> 3] >> (7 - (i & 7))) & 1) as u32);
            i += 1;
        }
        if self.nbits % 8 == 0 {
            while i + 8 <= to {
                self.data.push(src[i >> 3]);
                self.nbits += 8;
                i += 8;
            }
        }
        while i < to {
            self.bit(((src[i >> 3] >> (7 - (i & 7))) & 1) as u32);
            i += 1;
        }
    }
    /// rbsp_trailing_bits / byte_alignment: 1 ve ardından bayt sınırına kadar 0
    pub fn stop_and_align(&mut self) {
        self.bit(1);
        while self.nbits % 8 != 0 {
            self.bit(0);
        }
    }
    pub fn bit_len(&self) -> usize {
        self.nbits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn golomb_roundtrip() {
        let mut w = BitWriter::new();
        let vals = [0u32, 1, 2, 3, 7, 8, 255, 1000, 65535];
        for &v in &vals {
            w.ue(v);
        }
        w.u(5, 3);
        w.stop_and_align();
        let mut r = BitReader::new(&w.data);
        for &v in &vals {
            assert_eq!(r.ue().unwrap(), v);
        }
        assert_eq!(r.u(3).unwrap(), 5);
    }

    #[test]
    fn escape_roundtrip() {
        let raw = vec![0u8, 0, 1, 0, 0, 0, 0, 0, 3, 5, 0, 0, 2, 0, 0];
        let esc = escape(&raw);
        assert_eq!(unescape(&esc).0, raw);
        assert!(!esc.windows(3).any(|w| w[0] == 0 && w[1] == 0 && w[2] <= 2));
    }

    #[test]
    fn copy_bits_unaligned() {
        let src = [0b1011_0011u8, 0b0101_1100, 0b1111_0000];
        let mut w = BitWriter::new();
        w.bit(1);
        w.copy_bits(&src, 3, 21);
        let mut r = BitReader::new(&w.data);
        assert_eq!(r.bit().unwrap(), 1);
        let mut rs = BitReader::new(&src);
        rs.skip(3).unwrap();
        for _ in 3..21 {
            assert_eq!(r.bit().unwrap(), rs.bit().unwrap());
        }
    }
}
