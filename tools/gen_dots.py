#!/usr/bin/env python3
"""Puantiyeli kumaş + hızlı el + cam yansıması: tekrar eden desende ara kare testi.

Kumaş esnek biçimde dalgalanır ve kayar, önünden ten renkli bir el hızla geçer,
arka plandaki camda hareket eden yarı saydam bir yansıma vardır. Hareket bulanıklığı
ve kamera gürültüsü eklenir. Çıktı: video + her içerik zamanı için gerçek kare.
Kullanım: gen_dots.py <klasör>
"""
import os, sys, subprocess
import numpy as np
from PIL import Image, ImageDraw, ImageFilter

out = sys.argv[1]
os.makedirs(out, exist_ok=True)
W, H = 1280, 720
rng = np.random.default_rng(5)

# kumaş dokusu: koyu kahve zemin, beyaz puantiyeler (düzenli ızgara + küçük kaymalar)
FW, FH = 2200, 1400
fab = Image.new("RGB", (FW, FH), (38, 30, 32))
d = ImageDraw.Draw(fab)
for gy in range(0, FH, 70):
    for gx in range(0, FW, 70):
        x = gx + (35 if (gy // 70) % 2 else 0) + rng.integers(-4, 5)
        y = gy + rng.integers(-4, 5)
        r = 9 + rng.integers(-1, 2)
        d.ellipse([x - r, y - r, x + r, y + r], fill=(232, 228, 220))
# kumaş kıvrımları (gölge)
yy, xx = np.mgrid[0:FH, 0:FW].astype(np.float32)
shade = 0.75 + 0.25 * np.sin(xx / 90.0 + np.sin(yy / 140.0) * 2.0)
fab = Image.fromarray(np.clip(np.asarray(fab, np.float32) * shade[..., None], 0, 255).astype(np.uint8)).filter(ImageFilter.GaussianBlur(1.0))
fab_arr = np.asarray(fab, np.float32)

# arka plan: metro camı, iç mekân yansıması
bg = np.zeros((H, W, 3), np.float32)
bg[:] = (70, 78, 84)
win = (700, 60, 1240, 420)
yy2, xx2 = np.mgrid[0:H, 0:W].astype(np.float32)
refl_src = Image.new("RGB", (W * 2, H), (0, 0, 0))
rd = ImageDraw.Draw(refl_src)
for i in range(40):
    x = rng.integers(0, W * 2); y = rng.integers(40, 460); s = rng.integers(20, 120)
    rd.rectangle([x, y, x + s * 3, y + s // 3], fill=tuple(int(v) for v in rng.integers(120, 255, 3)))
refl_src = np.asarray(refl_src.filter(ImageFilter.GaussianBlur(6)), np.float32)

def sample(img, mx, my):
    h, w = img.shape[:2]
    x0 = np.clip(np.floor(mx).astype(int), 0, w - 2); y0 = np.clip(np.floor(my).astype(int), 0, h - 2)
    fx = np.clip(mx - x0, 0, 1)[..., None]; fy = np.clip(my - y0, 0, 1)[..., None]
    a = img[y0, x0]; b = img[y0, x0 + 1]; c = img[y0 + 1, x0]; e = img[y0 + 1, x0 + 1]
    return (a * (1 - fx) + b * fx) * (1 - fy) + (c * (1 - fx) + e * fx) * fy

def render(t, seed):
    img = bg.copy()
    # cam yansıması kendi hızında kayar
    x0, y0, x1, y1 = win
    rx = (xx2[y0:y1, x0:x1] + 14.0 * t) % (W * 2 - 2)
    ref = sample(refl_src, rx, yy2[y0:y1, x0:x1])
    img[y0:y1, x0:x1] = img[y0:y1, x0:x1] * 0.55 + 0.35 * ref + 18
    # kumaş: kayma + esnek dalga (zamanla değişen), alt-sağ bölgeyi kaplar
    ph = t * 0.22
    mx = xx2 * 0.95 + 300 + 6.0 * t + 14 * np.sin(yy2 / 110.0 + ph) + 10 * np.sin(xx2 / 230.0 - ph * 0.7)
    my = yy2 * 0.95 + 200 + 2.5 * t + 12 * np.cos(xx2 / 150.0 + ph * 1.3)
    cloth = sample(fab_arr, mx, my)
    edge = 560 + 120 * np.sin(yy2 / 300.0) - 3.0 * t   # kumaşın sol kenarı (omuz/kol hattı)
    m = np.clip((xx2 - edge) / 3.0, 0, 1)[..., None]
    img = img * (1 - m) + cloth * m
    # hızlı hareket eden el (ten rengi), kumaşın önünden geçer
    cx = 420 + 22.0 * t; cy = 560 - 6.0 * t
    hand = np.exp(-(((xx2 - cx) / 95.0) ** 2 + ((yy2 - cy) / 70.0) ** 2) * 3.0)
    hm = np.clip(hand * 2.2, 0, 1)[..., None]
    skin = np.stack([np.full_like(xx2, 214), np.full_like(xx2, 170), np.full_like(xx2, 150)], -1)
    skin = skin * (0.85 + 0.15 * np.sin((xx2 - cx) / 12.0))[..., None]
    img = img * (1 - hm) + skin * hm
    # yatay hareket bulanıklığı (el hızına yakın) ve gürültü
    k = 5
    img = sum(np.roll(img, s, axis=1) for s in range(-k // 2, k // 2 + 1)) / k
    r = np.random.default_rng(seed)
    img = img * (1 + 0.01 * r.standard_normal()) + r.normal(0, 2.5, img.shape)
    return np.clip(img, 0, 255).astype(np.uint8)

n = 72
times = list(range(n))
# kare atlamalar: 20 (1 eksik), 45 (1 eksik)
seq = []
t = 0
for i in range(n):
    seq.append(t)
    t += 2 if i in (19, 44) else 1
p = subprocess.Popen(["ffmpeg", "-y", "-v", "error", "-f", "rawvideo", "-pix_fmt", "rgb24", "-s", f"{W}x{H}", "-framerate", "24",
                      "-i", "pipe:0", "-c:v", "libx264", "-crf", "18", "-pix_fmt", "yuv420p", f"{out}/dots_glitch.mp4"], stdin=subprocess.PIPE)
for i, tt in enumerate(seq):
    p.stdin.write(render(tt, tt).tobytes())
p.stdin.close(); p.wait()
for tt in (20, 46):
    Image.fromarray(render(tt, tt)).save(f"{out}/truth_{tt}.png")
print("ok", seq[18:23], seq[43:48])
