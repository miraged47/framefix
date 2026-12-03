# Bağımsız imza kontrolü: CodeDirectory sayfa özetleri + Info/Resources yuvaları
import struct, hashlib, sys, os
def slices(data):
    magic = struct.unpack(">I", data[:4])[0]
    if magic == 0xcafebabe:
        n = struct.unpack(">I", data[4:8])[0]
        for i in range(n):
            cpu, sub, off, size, align = struct.unpack(">iiIII", data[8+20*i:28+20*i])
            yield cpu, data[off:off+size]
    else:
        yield struct.unpack("<i", data[4:8])[0], data
def check(path, info_plist=None, code_res=None):
    data = open(path, "rb").read()
    ok_all = True
    for cpu, m in slices(data):
        ncmds = struct.unpack("<I", m[16:20])[0]; p = 32; cs = None
        for _ in range(ncmds):
            cmd, size = struct.unpack("<II", m[p:p+8])
            if cmd == 0x1d: cs = struct.unpack("<II", m[p+8:p+16])
            p += size
        if not cs: print(path, cpu, "İMZA YOK"); ok_all = False; continue
        off, sz = cs; blob = m[off:off+sz]
        magic, length, count = struct.unpack(">III", blob[:12])
        assert magic == 0xfade0cc0
        cds = []
        for i in range(count):
            typ, o = struct.unpack(">II", blob[12+8*i:20+8*i])
            if typ == 0 or (0x1000 <= typ < 0x1005):
                cds.append(blob[o:])
        for cd in cds:
            (cmagic, clen, ver, flags, hoff, ioff, nspec, ncode, climit, hsize, htype, plat, pglog) = struct.unpack(">IIIIIIIIIBBBB", cd[:40])
            assert cmagic == 0xfade0c02
            hf = {1: hashlib.sha1, 2: hashlib.sha256}[htype]
            pg = 1 << pglog
            bad = 0
            for i in range(ncode):
                exp = cd[hoff + i*hsize: hoff + (i+1)*hsize]
                got = hf(m[i*pg: min((i+1)*pg, climit)]).digest()[:hsize]
                if exp != got: bad += 1
            res = []
            for slot, f in ((1, info_plist), (3, code_res)):
                if f and nspec >= slot:
                    exp = cd[hoff - slot*hsize: hoff - (slot-1)*hsize]
                    got = hf(open(f, "rb").read()).digest()[:hsize]
                    res.append(f"slot{slot}={'ok' if exp == got else 'HATALI'}")
            ident = cd[ioff:cd.index(b"\0", ioff)].decode()
            arch = {16777228: "arm64", 16777223: "x86_64"}.get(cpu, cpu)
            st = "ok" if bad == 0 else f"{bad} HATALI SAYFA"
            if bad: ok_all = False
            print(f"  {os.path.basename(path):13s} {arch:6s} hash={hf.__name__[8:]} flags={flags:#x} id={ident} sayfalar({ncode})={st} {' '.join(res)}")
    return ok_all
app = sys.argv[1]
ip = f"{app}/Contents/Info.plist"; cr = f"{app}/Contents/_CodeSignature/CodeResources"
r = check(f"{app}/Contents/MacOS/framefix", ip, cr)
r &= check(f"{app}/Contents/MacOS/framefix-cli")
r &= check(f"{app}/Contents/Resources/bin/ffmpeg")
# CodeResources içindeki dosya özetleri
import plistlib, base64
d = plistlib.load(open(cr, "rb"))
for k, v in d["files2"].items():
    if "cdhash" in v:
        # iç içe kod: cdhash = CodeDirectory'nin sha256 özetinin ilk 20 baytı
        data = open(f"{app}/Contents/{k}", "rb").read()
        hashes = set()
        for cpu, m in slices(data):
            ncmds = struct.unpack("<I", m[16:20])[0]; p = 32
            for _ in range(ncmds):
                cmd, size = struct.unpack("<II", m[p:p+8])
                if cmd == 0x1d: off, sz = struct.unpack("<II", m[p+8:p+16])
                p += size
            blob = m[off:off+sz]; count = struct.unpack(">I", blob[8:12])[0]
            for i in range(count):
                typ, o = struct.unpack(">II", blob[12+8*i:20+8*i])
                if typ == 0:
                    l = struct.unpack(">I", blob[o+4:o+8])[0]
                    hashes.add(hashlib.sha256(blob[o:o+l]).digest()[:20])
        ok = v["cdhash"] in hashes
        print(f"  iç kod {k}: {'ok' if ok else 'HATALI'}"); r &= ok
        continue
    h = v["hash2"]
    got = hashlib.sha256(open(f"{app}/Contents/{k}", "rb").read()).digest()
    print(f"  kaynak {k}: {'ok' if got == h else 'HATALI'}")
    r &= got == h
print("SONUÇ:", "TAMAM" if r else "SORUN VAR")
