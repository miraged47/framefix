#!/usr/bin/env python3
"""symbols.json'dan (sembol -> framework) macOS bağlayıcı taslakları (.tbd) üretir.

Apple SDK'sı kullanılmaz: yalnızca bağlanan sembollerin adları ve sistem
kütüphanelerinin kurulum yolları yazılır. Kullanım: gen_sdk.py <çıktı_klasörü>
"""
import collections, json, os, sys

out = sys.argv[1]
here = os.path.dirname(os.path.abspath(__file__))
m = json.load(open(os.path.join(here, "symbols.json")))
FW = {"AppKit": "C", "Foundation": "C", "CoreFoundation": "A", "CoreGraphics": "A", "CoreText": "A",
      "ApplicationServices": "A", "CoreVideo": "A", "Carbon": "A", "QuartzCore": "A", "Metal": "A"}
by = collections.defaultdict(list)
for s, lib in m.items():
    by[lib].append("_" + s)

def tbd(install, path, syms):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    body = ("--- !tapi-tbd\ntbd-version:     4\ntargets:         [ x86_64-macos, arm64-macos ]\n"
            f"install-name:    '{install}'\ncurrent-version: 1\n")
    if syms:
        body += ("exports:\n  - targets:         [ x86_64-macos, arm64-macos ]\n"
                 "    symbols:         [ " + ", ".join(sorted(syms)) + " ]\n")
    open(path, "w").write(body + "...\n")

for n, v in FW.items():
    tbd(f"/System/Library/Frameworks/{n}.framework/Versions/{v}/{n}",
        f"{out}/System/Library/Frameworks/{n}.framework/{n}.tbd", by.get(n, []))
tbd("/usr/lib/libobjc.A.dylib", f"{out}/usr/lib/libobjc.tbd", by.get("objc", []))
json.dump({"Version": "15.5", "CanonicalName": "macosx15.5"}, open(f"{out}/SDKSettings.json", "w"))
print("taslak SDK:", out, {k: len(v) for k, v in by.items()})
