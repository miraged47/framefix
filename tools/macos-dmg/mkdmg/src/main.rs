//! mkdmg <kaynak_klasör> <çıktı.dmg> <etiket>  — kaynak klasörün İÇERİĞİNİ DMG köküne koyar
//! mkdmg --check <dmg> <kaynak_klasör>         — DMG'yi geri okuyup kaynakla karşılaştırır
use anyhow::{bail, ensure, Result};
use apple_dmg::{DmgReader, DmgWriter};
use fatfs::{Dir, FileSystem, FormatVolumeOptions, FsOptions, ReadWriteSeek};
use fscommon::BufStream;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{Cursor, Read, Write};
use std::path::Path;

fn symlink(target: &str) -> Result<Vec<u8>> {
    let x = format!("XSym\n{:04}\n{:x}\n{}\n", target.len(), md5::compute(target.as_bytes()), target);
    let mut x = x.into_bytes();
    ensure!(x.len() <= 1067);
    x.resize(1067, b' ');
    Ok(x)
}

fn add_dir<T: ReadWriteSeek>(src: &Path, dest: &Dir<'_, T>) -> Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(src)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = e.file_name().to_string_lossy().to_string();
        let ft = e.file_type()?;
        let p = src.join(&name);
        if ft.is_symlink() {
            let t = std::fs::read_link(&p)?;
            let mut f = dest.create_file(&name)?;
            f.write_all(&symlink(&t.to_string_lossy())?)?;
        } else if ft.is_dir() {
            let d = dest.create_dir(&name)?;
            add_dir(&p, &d)?;
        } else {
            let mut f = dest.create_file(&name)?;
            std::io::copy(&mut File::open(&p)?, &mut f)?;
        }
    }
    Ok(())
}

fn dir_size(p: &Path) -> u64 {
    let mut s = 0;
    for e in std::fs::read_dir(p).unwrap().flatten() {
        let m = std::fs::symlink_metadata(e.path()).unwrap();
        s += if m.is_dir() { dir_size(&e.path()) + 4096 } else { m.len() + 4096 };
    }
    s
}

fn collect<T: ReadWriteSeek>(dir: &Dir<'_, T>, prefix: &str, out: &mut Vec<(String, Vec<u8>)>) -> Result<()> {
    for e in dir.iter() {
        let e = e?;
        let n = e.file_name();
        if n == "." || n == ".." {
            continue;
        }
        let path = format!("{prefix}{n}");
        if e.is_dir() {
            collect(&e.to_dir(), &format!("{path}/"), out)?;
        } else {
            let mut b = Vec::new();
            e.to_file().read_to_end(&mut b)?;
            out.push((path, b));
        }
    }
    Ok(())
}

fn local_files(src: &Path, prefix: &str, out: &mut Vec<(String, Vec<u8>)>) -> Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(src)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let n = e.file_name().to_string_lossy().to_string();
        let p = src.join(&n);
        let ft = e.file_type()?;
        if ft.is_symlink() {
            out.push((format!("{prefix}{n}"), symlink(&std::fs::read_link(&p)?.to_string_lossy())?));
        } else if ft.is_dir() {
            local_files(&p, &format!("{prefix}{n}/"), out)?;
        } else {
            out.push((format!("{prefix}{n}"), std::fs::read(&p)?));
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    let a: Vec<String> = std::env::args().collect();
    if a.len() == 4 && a[1] == "--check" {
        let dmg_path = Path::new(&a[2]);
        // 1) apple-dmg ile geri oku, sağlama toplamlarını doğrula
        let mut r = DmgReader::open(dmg_path)?;
        let names: Vec<String> = (0..r.plist().partitions().len()).map(|i| r.partition_name(i).to_string()).collect();
        println!("bölümler: {names:?}");
        let crc = r.data_checksum()?;
        println!("veri sağlaması: hesaplanan {crc:#x}");
        let fat = r.partition_data(1)?;
        // 2) bağımsız kütüphane (udif) ile aynı bölümü çöz
        let mut u = udif::DmgArchive::open(dmg_path)?;
        let parts = u.partitions();
        println!("udif bölümleri: {:?}", parts.iter().map(|p| (&p.name, p.size)).collect::<Vec<_>>());
        let idx = parts.iter().position(|p| p.name.contains("FAT32")).unwrap();
        let fat2 = u.extract_partition(parts[idx].id)?;
        println!("apple-dmg ve udif aynı veriyi veriyor: {}", Sha256::digest(&fat) == Sha256::digest(&fat2));
        ensure!(Sha256::digest(&fat) == Sha256::digest(&fat2));
        // 3) FAT32 içeriğini kaynakla karşılaştır
        let fs = FileSystem::new(BufStream::new(Cursor::new(fat)), FsOptions::new())?;
        println!("birim etiketi: {:?}", fs.volume_label());
        let mut got = Vec::new();
        collect(&fs.root_dir(), "", &mut got)?;
        let mut exp = Vec::new();
        local_files(Path::new(&a[3]), "", &mut exp)?;
        got.sort();
        exp.sort();
        ensure!(got.len() == exp.len(), "dosya sayısı farklı: {} / {}", got.len(), exp.len());
        for ((gn, gb), (en, eb)) in got.iter().zip(&exp) {
            if gn != en || Sha256::digest(gb) != Sha256::digest(eb) {
                bail!("fark: {gn} / {en}");
            }
            println!("  ok {:>10} {gn}", gb.len());
        }
        println!("KONTROL TAMAM: {} dosya birebir aynı", got.len());
        return Ok(());
    }
    ensure!(a.len() == 4, "kullanım: mkdmg <klasör> <çıktı.dmg> <etiket>");
    let (src, out, label) = (Path::new(&a[1]), Path::new(&a[2]), &a[3]);
    let bytes = dir_size(src) * 105 / 100 + (48 << 20);
    let sectors = (bytes / 512) as u32;
    let mut img = vec![0u8; sectors as usize * 512];
    {
        let mut lbl = [b' '; 11];
        let n = label.len().min(11);
        lbl[..n].copy_from_slice(&label.as_bytes()[..n]);
        let opts = FormatVolumeOptions::new()
            .volume_label(lbl)
            .bytes_per_sector(512)
            .total_sectors(sectors)
            .fat_type(fatfs::FatType::Fat32);
        let mut disk = BufStream::new(Cursor::new(&mut img));
        fatfs::format_volume(&mut disk, opts)?;
        let fs = FileSystem::new(disk, FsOptions::new())?;
        add_dir(src, &fs.root_dir())?;
        fs.unmount()?;
    }
    DmgWriter::create(out)?.create_fat32(&img)?;
    println!("yazıldı: {} ({} MB ham FAT32)", out.display(), img.len() >> 20);
    Ok(())
}
