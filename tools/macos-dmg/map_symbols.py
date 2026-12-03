import json, os, re, sys, subprocess, collections
S = sys.argv[1] if len(sys.argv) > 1 else os.path.dirname(os.path.abspath(__file__))  # meta.json + flat.txt klasörü
meta = json.load(open(f"{S}/meta.json"))
# only crates actually resolved for the macOS target
resolved = {n["id"] for n in meta["resolve"]["nodes"]}
pkgs = [p for p in meta["packages"] if p["id"] in resolved]
syms = [l.strip()[1:] for l in open(f"{S}/flat.txt") if l.strip()]

link_re = re.compile(r'link\(\s*name\s*=\s*"([^"]+)"')
def crate_dir(p): return os.path.dirname(p["manifest_path"])

# index: for each rust file of each crate, find extern blocks + link attrs
decl = collections.defaultdict(set)  # sym -> {(crate, link)}
for p in pkgs:
    d = crate_dir(p)
    crate_links = set()
    files = []
    for root, _, fs in os.walk(d):
        for f in fs:
            if f.endswith(".rs"):
                files.append(os.path.join(root, f))
    texts = {}
    for f in files:
        try: t = open(f, encoding="utf-8", errors="ignore").read()
        except: continue
        texts[f] = t
        # crate-level empty extern blocks with link attrs
        for m in re.finditer(r'(#\[[^\]]*link\(\s*name\s*=\s*"([^"]+)"[^\]]*\]\s*)+extern\s+"[^"]+"\s*\{\s*\}', t):
            for l in link_re.findall(m.group(0)): crate_links.add(l)
    for f, t in texts.items():
        lines = t.split("\n")
        # map each line to its enclosing extern block's link names
        block_links = None; depth = 0; in_block = False
        pending_attrs = []
        for i, line in enumerate(lines):
            s = line.strip()
            if not in_block:
                if s.startswith("#[") or s.startswith("#![") :
                    pending_attrs.append(s)
                elif re.match(r'(pub\s+)?(unsafe\s+)?extern\s+"[^"]+"\s*\{', s):
                    attrs = " ".join(pending_attrs[-6:])
                    block_links = set(link_re.findall(attrs))
                    in_block = True; depth = s.count("{") - s.count("}")
                    pending_attrs = []
                    if depth <= 0: in_block = False
                    continue
                elif s and not s.startswith("//"):
                    pending_attrs = []
            else:
                depth += s.count("{") - s.count("}")
                for sym in re.findall(r'\b(?:fn|static(?:\s+mut)?)\s+([A-Za-z_][A-Za-z0-9_]*)', s):
                    links = block_links or crate_links or {"?"}
                    decl[sym].add((p["name"], tuple(sorted(links))))
                if depth <= 0: in_block = False

FW = {"AppKit","Foundation","CoreFoundation","CoreGraphics","CoreText","ApplicationServices","CoreVideo","Carbon","QuartzCore","Metal"}
out = {}
for s in syms:
    cands = decl.get(s, set())
    libs = set()
    for crate, links in cands:
        for l in links:
            if l in FW or l == "objc": libs.add(l)
    out[s] = (sorted(libs), sorted(cands))
amb = {s: v for s, v in out.items() if len(v[0]) != 1}
print("toplam", len(out), "tek eşleşme", len(out) - len(amb), "belirsiz", len(amb))
for s, (libs, cands) in sorted(amb.items()):
    print(" ", s, libs, cands[:4])
json.dump({s: v[0] for s, v in out.items()}, open(f"{S}/symmap.json", "w"), indent=0)
