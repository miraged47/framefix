#!/usr/bin/env python3
"""FrameFix için bilinen hatalar içeren sentetik test videoları üretir.

Her video, "içerik zamanı" listesinden render edilir. Hatasız video için
liste 0,1,2,...; hatalı videoda örneğin 0,1,2,4,5 (kare atlama) ya da
0,1,1,2 (çift kare). Ayrıca doğru (hatasız) karelerin PNG'leri ve beklenen
tespitler JSON olarak yazılır.

Kullanım: python3 gen_tests.py <çıktı_klasörü>
"""
import json
import os
import subprocess
import sys

import numpy as np
from PIL import Image, ImageDraw, ImageFilter

RNG = np.random.default_rng(7)


def value_noise(w, h, octaves, rng):
    acc = np.zeros((h, w), np.float32)
    amp, tot = 1.0, 0.0
    for o in range(octaves):
        cw, ch = max(2, w // (256 >> o) if (256 >> o) > 0 else w), max(2, h // (256 >> o) if (256 >> o) > 0 else h)
        small = rng.random((ch, cw)).astype(np.float32)
        img = Image.fromarray((small * 255).astype(np.uint8)).resize((w, h), Image.BICUBIC)
        acc += amp * (np.asarray(img, np.float32) / 255.0)
        tot += amp
        amp *= 0.55
    return acc / tot


def landscape(w, h, rng, sky_frac=0.0):
    """Ayrıntılı bir arka plan dokusu (şehir/doğa benzeri)."""
    n1 = value_noise(w, h, 6, rng)
    n2 = value_noise(w, h, 5, rng)
    n3 = value_noise(w, h, 4, rng)
    rgb = np.stack([0.25 + 0.6 * n1, 0.3 + 0.5 * n2, 0.2 + 0.5 * n3], -1)
    img = Image.fromarray((np.clip(rgb, 0, 1) * 255).astype(np.uint8))
    d = ImageDraw.Draw(img)
    for _ in range(int(w * h / 6000)):
        x, y = rng.integers(0, w), rng.integers(int(h * sky_frac), h)
        s = int(rng.integers(6, 60))
        col = tuple(int(c) for c in rng.integers(20, 235, 3))
        k = rng.integers(0, 3)
        if k == 0:
            d.rectangle([x, y, x + s, y + int(s * rng.uniform(0.5, 3))], fill=col)
        elif k == 1:
            d.ellipse([x, y, x + s, y + s], fill=col)
        else:
            d.line([x, y, x + s * 2, y + int(rng.integers(-s, s))], fill=col, width=int(rng.integers(1, 5)))
    if sky_frac > 0:
        arr = np.asarray(img).copy()
        sky_h = int(h * sky_frac)
        grad = np.linspace(0, 1, sky_h)[:, None]
        clouds = value_noise(w, sky_h, 3, rng)[:, :, None]
        base = np.stack([0.45 + 0.25 * grad, 0.6 + 0.2 * grad, 0.92 + 0.0 * grad], -1)
        base = np.broadcast_to(base, (sky_h, w, 3))
        sky = np.clip(base + 0.12 * (clouds - 0.5), 0, 1)
        arr[:sky_h] = (sky * 255).astype(np.uint8)
        img = Image.fromarray(arr)
    return img.filter(ImageFilter.GaussianBlur(0.6))


def foreground(w, h, rng):
    """Paralaks için önde duran ağaç/direk benzeri RGBA katman."""
    img = Image.new("RGBA", (w, h), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    x = 0
    while x < w:
        x += int(rng.integers(180, 420))
        tw = int(rng.integers(18, 50))
        col = tuple(int(c) for c in rng.integers(20, 90, 3)) + (255,)
        d.rectangle([x, int(h * rng.uniform(0.15, 0.5)), x + tw, h], fill=col)
        cx, cy = x + tw // 2, int(h * rng.uniform(0.1, 0.35))
        r = int(rng.integers(60, 140))
        d.ellipse([cx - r, cy - r, cx + r, cy + r], fill=tuple(int(c) for c in rng.integers(30, 120, 3)) + (255,))
    return img.filter(ImageFilter.GaussianBlur(0.8))


def affine_crop(img, W, H, cx, cy, scale):
    """img üzerinde (cx, cy) merkezli, `scale` büyütmeli W x H görüntü."""
    a = 1.0 / scale
    c = cx - a * W / 2
    f = cy - a * H / 2
    return img.transform((W, H), Image.AFFINE, (a, 0, c, 0, a, f), resample=Image.BICUBIC)


class Scene:
    def render(self, t):
        raise NotImplementedError


class PanScene(Scene):
    def __init__(self, W, H, speed, parallax=True, sky=0.0, vy=0.0):
        self.W, self.H, self.speed, self.vy = W, H, speed, vy
        self.bw = W + int(abs(speed) * 400) + 400
        self.x0 = 200 + W / 2 if speed >= 0 else self.bw - 200 - W / 2
        self.bg = landscape(self.bw, H + 200, RNG, sky)
        self.fg = foreground(W + int(abs(speed) * 2.4 * 400) + 800, H + 200, RNG) if parallax else None

    def render(self, t):
        W, H = self.W, self.H
        x = self.x0 + self.speed * t
        y = 100 + H / 2 + self.vy * t
        frame = affine_crop(self.bg, W, H, x, y, 1.0).convert("RGBA")
        if self.fg is not None:
            fgl = affine_crop(self.fg, W, H, 300 + W / 2 + self.speed * 2.4 * t, 100 + H / 2, 1.0)
            frame = Image.alpha_composite(frame, fgl)
        return frame.convert("RGB")


class ZoomScene(Scene):
    def __init__(self, W, H, rate):
        self.W, self.H, self.rate = W, H, rate
        self.bg = landscape(W + 400, H + 300, RNG)

    def render(self, t):
        s = 1.0 + self.rate * t
        return affine_crop(self.bg, self.W, self.H, self.W / 2 + 200 + 0.3 * t, self.H / 2 + 150, s)


class BallScene(Scene):
    """Sabit kamera, hareket eden nesne (çift kare için piksel farkı testi)."""

    def __init__(self, W, H):
        self.W, self.H = W, H
        self.bg = landscape(W, H, RNG)

    def render(self, t):
        img = self.bg.copy()
        d = ImageDraw.Draw(img)
        x = 100 + 9.0 * t
        y = self.H / 2 + 120 * np.sin(t / 9.0)
        d.ellipse([x - 70, y - 70, x + 70, y + 70], fill=(230, 60, 40))
        d.rectangle([self.W - 200 - 6 * t, 200, self.W - 80 - 6 * t, 400], fill=(40, 70, 220))
        return img


class CutScene(Scene):
    def __init__(self, W, H, cut_at):
        self.a = PanScene(W, H, 7.0, parallax=True)
        self.b = PanScene(W, H, -5.0, parallax=False)
        self.cut_at = cut_at

    def render(self, t):
        if t < self.cut_at:
            # yavaşça hızlanan kamera
            return self.a.render(t + 0.004 * t * t)
        return self.b.render(t - self.cut_at)


def encode(frames_iter, W, H, path, fps=24, crf=20, audio=True):
    cmd = ["ffmpeg", "-y", "-hide_banner", "-loglevel", "error",
           "-f", "rawvideo", "-pix_fmt", "rgb24", "-s", f"{W}x{H}", "-framerate", str(fps), "-i", "pipe:0"]
    if audio:
        cmd += ["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000", "-shortest", "-c:a", "aac", "-b:a", "128k"]
    cmd += ["-c:v", "libx264", "-preset", "medium", "-crf", str(crf), "-pix_fmt", "yuv420p",
            "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709", path]
    p = subprocess.Popen(cmd, stdin=subprocess.PIPE)
    for f in frames_iter:
        p.stdin.write(np.asarray(f, np.uint8).tobytes())
    p.stdin.close()
    if p.wait() != 0:
        raise SystemExit("ffmpeg failed")


def build(scene, times, W, H, path, truth_dir=None, truth_times=None, audio=True, crf=20):
    cache = {}

    def get(t):
        if t not in cache:
            cache[t] = scene.render(t)
        return cache[t]

    encode((get(t) for t in times), W, H, path, audio=audio, crf=crf)
    if truth_dir and truth_times is not None:
        os.makedirs(truth_dir, exist_ok=True)
        for t in truth_times:
            get(t).save(os.path.join(truth_dir, f"t{t:07.2f}.png"))


def main():
    out = sys.argv[1] if len(sys.argv) > 1 else "testvids"
    os.makedirs(out, exist_ok=True)
    global build
    _build = build

    def build(scene, times, W, H, path, **kw):  # noqa: F811
        if os.path.exists(path) and os.environ.get("REGEN") != "1":
            return
        _build(scene, times, W, H, path, **kw)
    W, H = 1280, 720
    expect = {}

    # 1) Hatasız pan (yanlış alarm kontrolü)
    pan = PanScene(W, H, 8.0, parallax=True)
    n = 168
    build(pan, list(range(n)), W, H, f"{out}/pan_clean.mp4")
    expect["pan_clean.mp4"] = []

    # 2) Hatalı pan: atlama @40, çift kare @80, kare değişimi @120, 2 kare atlama @150
    times = []
    t = 0
    exp = []
    for i in range(n):
        times.append(t)
        t += 1
        if len(times) == 40:   # kare 40 = içerik 41 (40 eksik)
            t += 1
        if len(times) == 80:   # kare 80 = kare 79 kopyası (hold)
            t -= 1
        if len(times) == 120:  # kare 120 = kare 119 kopyası, kare 121 = içerik +2
            t -= 1
        if len(times) == 121:
            t += 1
        if len(times) == 150:  # iki kare eksik
            t += 2
    expect["pan_glitch.mp4"] = [
        {"kind": "Skip", "frame": 40, "missing": 1, "truth_t": [40]},
        {"kind": "Duplicate", "frame": 80},
        {"kind": "Substitution", "frame": 120, "truth_t": [None]},
        {"kind": "Skip", "frame": 150, "missing": 2},
    ]
    build(pan, times, W, H, f"{out}/pan_glitch.mp4", truth_dir=f"{out}/pan_truth", truth_times=[39, 40, 41, 119, 120, 121, 149, 150, 151, 152])
    with open(f"{out}/pan_glitch_times.json", "w") as fh:
        json.dump(times, fh)

    # 3) Zoom (dolly) + atlama + çift kare
    zoom = ZoomScene(W, H, 0.004)
    zt, t = [], 0
    for i in range(120):
        zt.append(t)
        t += 1
        if len(zt) == 50:
            t += 1
        if len(zt) == 90:
            t -= 1
    expect["zoom_glitch.mp4"] = [{"kind": "Skip", "frame": 50}, {"kind": "Duplicate", "frame": 90}]
    build(zoom, zt, W, H, f"{out}/zoom_glitch.mp4", audio=False)

    # 4) Sahne kesmesi + hızlanma, hatasız
    cut = CutScene(W, H, 70)
    build(cut, list(range(140)), W, H, f"{out}/cut_clean.mp4")
    expect["cut_clean.mp4"] = []

    # 5) Sabit kamera, hareketli nesne, çift kare @60
    ball = BallScene(W, H)
    bt, t = [], 0
    for i in range(110):
        bt.append(t)
        t += 1
        if len(bt) == 60:
            t -= 1
    expect["ball_dup.mp4"] = [{"kind": "Duplicate", "frame": 60}]
    build(ball, bt, W, H, f"{out}/ball_dup.mp4")

    # 6) Gökyüzü ağırlıklı yavaş pan, atlama @70, 1080p
    sky = PanScene(1920, 1080, 5.0, parallax=False, sky=0.55)
    st, t = [], 0
    for i in range(130):
        st.append(t)
        t += 1
        if len(st) == 70:
            t += 1
    expect["sky_skip_1080.mp4"] = [{"kind": "Skip", "frame": 70}]
    build(sky, st, 1920, 1080, f"{out}/sky_skip_1080.mp4", crf=23)

    with open(f"{out}/expected.json", "w") as fh:
        json.dump(expect, fh, indent=1)
    print("ok", out)


if __name__ == "__main__" and not (len(sys.argv) > 2 and sys.argv[2] == "handheld"):
    main()


class HandheldScene(Scene):
    """Elde çekim hissi: hız titremesi, sarsıntı, parlaklık titremesi ve film greni."""

    def __init__(self, W, H, speed, seed=3):
        self.W, self.H, self.speed = W, H, speed
        self.base = PanScene(W, H, speed, parallax=True)
        self.rng = np.random.default_rng(seed)
        self.flicker = {}

    def render(self, t, noise_seed=None):
        # t: içerik zamanı; konum düzgün hız + küçük sarsıntı
        shake_y = 3.0 * np.sin(t * 0.37) + 1.2 * np.sin(t * 1.9)
        shake_x = 1.5 * np.sin(t * 0.83)
        img = self.base.render(t + shake_x / self.speed)
        img = img.transform(img.size, Image.AFFINE, (1, 0, 0, 0, 1, shake_y), resample=Image.BICUBIC)
        arr = np.asarray(img, np.float32)
        r = np.random.default_rng(int(t * 1000) if noise_seed is None else noise_seed)
        gain = 1.0 + 0.025 * np.sin(t * 2.3) + 0.01 * r.standard_normal()
        arr = arr * gain + r.normal(0, 3.0, arr.shape)
        return Image.fromarray(np.clip(arr, 0, 255).astype(np.uint8))


def handheld_tests(out):
    W, H = 1280, 720
    rng = np.random.default_rng(11)
    hh = HandheldScene(W, H, 7.0)
    n = 160
    # düzensiz hız: her adım 1 ± 0.12
    steps = 1.0 + 0.12 * rng.standard_normal(n)
    clean_t = np.concatenate([[0.0], np.cumsum(steps[:-1])])
    build(hh, [float(round(x, 4)) for x in clean_t], W, H, f"{out}/handheld_clean.mp4", crf=26)
    gl = list(clean_t)
    # kare atlama @45: içerik bir adım ileri kayar
    gl = gl[:45] + [x + steps[44] for x in gl[45:]]
    # birebir çift kare @90
    gl = gl[:90] + [gl[89]] + gl[90:-1]
    # yeniden üretilmiş duraklama @130 (neredeyse aynı konum, farklı gren)
    gl = gl[:130] + [gl[129] + 0.03] + [x + 0.03 for x in gl[130:-1]]
    build(hh, [float(round(x, 4)) for x in gl], W, H, f"{out}/handheld_glitch.mp4", crf=26)
    return {
        "handheld_clean.mp4": [],
        "handheld_glitch.mp4": [{"kind": "Skip", "frame": 45}, {"kind": "Duplicate", "frame": 90}, {"kind": "Duplicate", "frame": 130}],
    }


if __name__ == "__main__" and len(sys.argv) > 2 and sys.argv[2] == "handheld":
    o = sys.argv[1]
    exp = handheld_tests(o)
    e = json.load(open(f"{o}/expected.json"))
    e.update(exp)
    json.dump(e, open(f"{o}/expected.json", "w"), indent=1)
    print("handheld ok")
