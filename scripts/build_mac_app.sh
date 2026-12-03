#!/bin/bash
# FrameFix — macOS uygulama paketi oluşturma
#
# Kullanım:
#   bash scripts/build_mac_app.sh             # dist/FrameFix.app oluşturur
#   bash scripts/build_mac_app.sh --install   # ayrıca /Applications klasörüne kopyalar
#   bash scripts/build_mac_app.sh --universal # Apple Silicon + Intel tek pakette
#
# Gerekenleri (Xcode komut satırı araçları, Rust, ffmpeg) kontrol eder,
# eksik olanları kurmayı dener.

set -euo pipefail
cd "$(dirname "$0")/.."

APP="FrameFix"
BUNDLE_ID="com.vitpepper.framefix"
VERSION=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
UNIVERSAL=0
INSTALL=0
for a in "$@"; do
  case "$a" in
    --universal) UNIVERSAL=1 ;;
    --install) INSTALL=1 ;;
    -h|--help) sed -n '2,11p' "$0"; exit 0 ;;
  esac
done

# $1 >= $2 ise 0 döner (macOS'un sort'unda -V olmayabilir)
ver_ge() {
  local IFS=.
  local a=($1) b=($2) i x y
  for i in 0 1 2; do
    x=${a[i]:-0}; y=${b[i]:-0}
    x=${x%%[^0-9]*}; y=${y%%[^0-9]*}
    if (( ${x:-0} > ${y:-0} )); then return 0; fi
    if (( ${x:-0} < ${y:-0} )); then return 1; fi
  done
  return 0
}

say()  { printf "\033[1;34m==>\033[0m %s\n" "$1"; }
warn() { printf "\033[1;33mUyarı:\033[0m %s\n" "$1"; }
fail() { printf "\033[1;31mHata:\033[0m %s\n" "$1"; exit 1; }

[[ "$(uname)" == "Darwin" ]] || fail "Bu betik macOS içindir."

# 1) Xcode komut satırı araçları (bağlayıcı için gerekli)
if ! xcode-select -p >/dev/null 2>&1; then
  say "Xcode Command Line Tools kuruluyor (açılan pencereden onaylayın)…"
  xcode-select --install || true
  fail "Kurulum tamamlanınca bu betiği tekrar çalıştırın."
fi

# 2) Rust (1.95 veya üstü)
[ -x "$HOME/.cargo/bin/cargo" ] && export PATH="$HOME/.cargo/bin:$PATH"
if ! command -v cargo >/dev/null 2>&1; then
  say "Rust bulunamadı; rustup ile kuruluyor…"
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
  export PATH="$HOME/.cargo/bin:$PATH"
fi
RV=$(rustc --version | awk '{print $2}')
if ! ver_ge "$RV" "1.95.0"; then
  if command -v rustup >/dev/null 2>&1; then
    say "Rust güncelleniyor ($RV → güncel sürüm)…"
    rustup update stable
  else
    fail "Rust $RV çok eski; 1.95 veya üstü gerekli."
  fi
fi

# 3) ffmpeg (uygulama çalışırken kullanılır)
if ! command -v ffmpeg >/dev/null 2>&1 && [ ! -x /opt/homebrew/bin/ffmpeg ] && [ ! -x /usr/local/bin/ffmpeg ]; then
  if command -v brew >/dev/null 2>&1; then
    say "ffmpeg kuruluyor (Homebrew)…"
    brew install ffmpeg
  else
    warn "ffmpeg bulunamadı. Homebrew kurup 'brew install ffmpeg' çalıştırın (https://brew.sh). Uygulama ffmpeg olmadan video açamaz."
  fi
fi

# 4) Derleme
# Şirket hesabıyla giriş: kimlik bilgileri git'e eklenmeyen tools/macos-dmg/auth.env dosyasından
if [ -f tools/macos-dmg/auth.env ]; then set -a; . tools/macos-dmg/auth.env; set +a; fi
if [ -n "${FRAMEFIX_GOOGLE_CLIENT_ID:-}" ] && [ -n "${FRAMEFIX_ALLOWED_DOMAINS:-}" ]; then
  export FRAMEFIX_GOOGLE_CLIENT_ID FRAMEFIX_GOOGLE_CLIENT_SECRET FRAMEFIX_ALLOWED_DOMAINS
  say "Şirket hesabıyla giriş açık: ${FRAMEFIX_ALLOWED_DOMAINS}"
else
  warn "tools/macos-dmg/auth.env yok: girişsiz derleniyor. Bu uygulamayı başkasına vermeyin."
fi
say "Derleniyor… (ilk derleme birkaç dakika sürebilir)"
if [ "$UNIVERSAL" = 1 ]; then
  rustup target add aarch64-apple-darwin x86_64-apple-darwin
  cargo build --release --locked --target aarch64-apple-darwin
  cargo build --release --locked --target x86_64-apple-darwin
  mkdir -p target/universal
  for b in framefix framefix-cli; do
    lipo -create -output "target/universal/$b" \
      "target/aarch64-apple-darwin/release/$b" "target/x86_64-apple-darwin/release/$b"
  done
  BIN="target/universal"
else
  cargo build --release --locked
  BIN="target/release"
fi

# 5) .app paketi
say "Uygulama paketi oluşturuluyor…"
DIST="dist"
APPDIR="$DIST/$APP.app"
rm -rf "$APPDIR"
mkdir -p "$APPDIR/Contents/MacOS" "$APPDIR/Contents/Resources"
cp "$BIN/framefix" "$APPDIR/Contents/MacOS/framefix"
cp "$BIN/framefix-cli" "$APPDIR/Contents/MacOS/framefix-cli"
mkdir -p "$APPDIR/Contents/Resources/models"
cp assets/models/rife426.ffm "$APPDIR/Contents/Resources/models/"
cp assets/models/LISANS.txt "$APPDIR/Contents/Resources/RIFE-LISANS.txt"

TMP=$(mktemp -d)
ICONSET="$TMP/$APP.iconset"
mkdir -p "$ICONSET"
for s in 16 32 128 256 512; do
  sips -z $s $s assets/icon_1024.png --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
  d=$((s * 2))
  sips -z $d $d assets/icon_1024.png --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APPDIR/Contents/Resources/$APP.icns"
rm -rf "$TMP"

cat > "$APPDIR/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>$APP</string>
  <key>CFBundleDisplayName</key><string>$APP</string>
  <key>CFBundleIdentifier</key><string>$BUNDLE_ID</string>
  <key>CFBundleExecutable</key><string>framefix</string>
  <key>CFBundleIconFile</key><string>$APP</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>CFBundleDevelopmentRegion</key><string>tr</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.video</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
</dict>
</plist>
PLIST

# Yerel (ad-hoc) imza: kendi Mac'inizde derlenen uygulama sorunsuz açılır
codesign --force --deep --sign - "$APPDIR" >/dev/null 2>&1 || warn "codesign başarısız (uygulama yine de çalışır)."

say "Hazır: $(pwd)/$APPDIR"
if [ "$INSTALL" = 1 ]; then
  rm -rf "/Applications/$APP.app"
  cp -R "$APPDIR" /Applications/
  say "/Applications klasörüne kopyalandı. Launchpad veya Spotlight'tan 'FrameFix' ile açabilirsiniz."
  open -R "/Applications/$APP.app" || true
else
  open -R "$APPDIR" || true
fi
echo
echo "Komut satırı aracı: $APPDIR/Contents/MacOS/framefix-cli --help"
