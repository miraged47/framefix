"""Güncelleme zip'ini paketle karşılaştırır: her dosya var mı, içerik (CRC) ve
çalıştırılabilirlik izni aynı mı. Kullanım: check_zip.py FrameFix-x-mac.zip FrameFix.app"""
import os, stat, sys, zipfile, zlib

zpath, app = sys.argv[1], sys.argv[2]
base = os.path.dirname(os.path.abspath(app))
want = {}
for root, dirs, files in os.walk(app):
    for f in files:
        p = os.path.join(root, f)
        want[os.path.relpath(p, base)] = p
z = zipfile.ZipFile(zpath)
got = {i.filename: i for i in z.infolist() if not i.is_dir()}
bad = []
if set(want) != set(got):
    bad.append(f"dosya listesi farklı: eksik {sorted(set(want) - set(got))[:5]}, fazla {sorted(set(got) - set(want))[:5]}")
for rel, p in want.items():
    i = got.get(rel)
    if not i:
        continue
    with open(p, "rb") as fh:
        crc = zlib.crc32(fh.read()) & 0xFFFFFFFF
    if crc != i.CRC or os.path.getsize(p) != i.file_size:
        bad.append(f"{rel}: içerik farklı")
    mode = (i.external_attr >> 16) & 0o777
    if (os.stat(p).st_mode & 0o111) != (mode & 0o111) or i.create_system != 3:
        bad.append(f"{rel}: izinler farklı ({oct(mode)})")
if not any(r.endswith("Contents/MacOS/framefix") for r in got):
    bad.append("FrameFix.app/Contents/MacOS/framefix yok")
if bad:
    print("HATA: güncelleme zip'i paketle uyuşmuyor:\n  " + "\n  ".join(bad[:20]))
    sys.exit(1)
print(f"güncelleme zip'i doğrulandı: {len(got)} dosya, içerik ve izinler aynı")
