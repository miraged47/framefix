"""Kurulum.txt'deki bu sürümün notlarını Markdown olarak yazar.
Başlık sürümün tamamı (1.7.0) ya da kısa hâli (1.7) olabilir; altında tirelerden bir çizgi olur.
Kullanım: release_notes.py Kurulum.txt 1.7.0"""
import sys

path, ver = sys.argv[1], sys.argv[2]
names = {ver, ver.removesuffix(".0")}
lines = open(path, encoding="utf-8-sig").read().splitlines()
out, on = [], False
for i, l in enumerate(lines):
    nxt = lines[i + 1] if i + 1 < len(lines) else ""
    is_head = nxt.strip() and set(nxt.strip()) == {"-"} and l.strip()
    if is_head:
        if on:
            break
        title = l.strip()
        on = title in names or title.split(" ")[0] in names
        continue
    if not on or (l.strip() and set(l.strip()) == {"-"}):
        continue
    if l.startswith("- "):
        out.append(l)
    elif l.startswith("  ") and out:
        out[-1] += " " + l.strip()
    elif l.strip():
        out.append(l.strip())
text = "\n".join(out).strip()
if not text:
    sys.exit(f"HATA: Kurulum.txt'de {ver} sürümünün notları yok")
print(text)
