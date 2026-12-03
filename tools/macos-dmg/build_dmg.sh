#!/bin/bash
# Linux üzerinde FrameFix.dmg üretir (Mac gerekmez).
#   - Rust kodu zig ile macOS için (Apple Silicon + Intel) çapraz derlenir.
#   - Sistem framework'leri için Apple SDK yerine sembol taslakları (gen_sdk.py) kullanılır.
#     Yeni bir bağımlılık yeni sembol getirirse bağlama "undefined symbol" ile durur;
#     o zaman map_symbols.py ile symbols.json güncellenir.
#   - ffmpeg 7.1 (imageio-ffmpeg derlemesi) uygulamanın içine gömülür.
#   - Paket rcodesign ile ad-hoc imzalanır, apple-dmg ile sıkıştırılmış DMG yazılır
#     ve DMG geri okunup kaynakla karşılaştırılır.
# Kullanım: bash tools/macos-dmg/build_dmg.sh [çıktı.dmg]
set -euo pipefail
cd "$(dirname "$0")/../.."
ROOT=$(pwd); HERE="$ROOT/tools/macos-dmg"
OUT=${1:-"$ROOT/dist/FrameFix.dmg"}
WORK=${WORK:-"$ROOT/target/dmg-work"}
mkdir -p "$WORK" "$(dirname "$OUT")"
VERSION=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)

# Şirket hesabıyla giriş: istemci kimliği ve izinli alan adları derlemeye gömülür.
# Değerler repoya girmez; ortam değişkeni ya da (git'e eklenmeyen) tools/macos-dmg/auth.env dosyası:
#   FRAMEFIX_GOOGLE_CLIENT_ID=...apps.googleusercontent.com
#   FRAMEFIX_GOOGLE_CLIENT_SECRET=...
#   FRAMEFIX_ALLOWED_DOMAINS=sirket.com
if [ -f "$HERE/auth.env" ]; then set -a; . "$HERE/auth.env"; set +a; fi
if [ -z "${FRAMEFIX_GOOGLE_CLIENT_ID:-}" ] || [ -z "${FRAMEFIX_ALLOWED_DOMAINS:-}" ]; then
  if [ "${FRAMEFIX_NO_AUTH:-}" != "1" ]; then
    echo "HATA: FRAMEFIX_GOOGLE_CLIENT_ID ve FRAMEFIX_ALLOWED_DOMAINS gerekli (girişsiz derleme için FRAMEFIX_NO_AUTH=1)"; exit 1
  fi
  echo "UYARI: girişsiz derleme (FRAMEFIX_NO_AUTH=1) — bu DMG'yi dağıtmayın"
else
  export FRAMEFIX_GOOGLE_CLIENT_ID FRAMEFIX_GOOGLE_CLIENT_SECRET FRAMEFIX_ALLOWED_DOMAINS
  echo "giriş açık: ${FRAMEFIX_ALLOWED_DOMAINS}"
fi
# Uygulama içi güncelleme: yeni sürümler gizli bir GitHub deposunun Releases bölümünden alınır.
# Uygulamaya yalnızca o depoyu okuyabilen bir anahtar gömülür (auth.env'de):
#   FRAMEFIX_UPDATE_TOKEN=github_pat_...
#   FRAMEFIX_UPDATE_REPO=kullanici/framefix-releases
if [ -n "${FRAMEFIX_UPDATE_TOKEN:-}" ]; then
  export FRAMEFIX_UPDATE_TOKEN FRAMEFIX_UPDATE_REPO="${FRAMEFIX_UPDATE_REPO:-miraged47/framefix-releases}"
  echo "güncelleme açık: ${FRAMEFIX_UPDATE_REPO}"
else
  echo "UYARI: FRAMEFIX_UPDATE_TOKEN yok — bu derleme yeni sürümleri göremez"
fi
LIPO=$(command -v llvm-lipo || ls /usr/lib/llvm-*/bin/llvm-lipo 2>/dev/null | tail -1)
[ -n "$LIPO" ] || { echo "llvm-lipo gerekli (apt install llvm)"; exit 1; }

pip install --quiet --break-system-packages "ziglang==0.15.2" cargo-zigbuild pillow
command -v rcodesign >/dev/null || cargo install --locked apple-codesign
rustup target add aarch64-apple-darwin x86_64-apple-darwin

python3 "$HERE/gen_sdk.py" "$WORK/sdk"
# Her mimari ayrı derlenir ve evrensel dosya elle birleştirilir. (cargo-zigbuild'in
# universal2 hedefi birden çok çalıştırılabilir dosyada mimari dilimlerini karıştırabiliyor:
# 1.1'in ilk derlemesinde arayüzün arm64 dilimi komut satırı aracı çıkmıştı.)
for t in aarch64-apple-darwin x86_64-apple-darwin; do
  SDKROOT="$WORK/sdk" MACOSX_DEPLOYMENT_TARGET=11.0 FRAMEFIX_EXTRA_LINK_ARGS="-Wl,-headerpad_max_install_names" \
    cargo zigbuild --release --target $t
done
UNI="$WORK/universal"; mkdir -p "$UNI"
for b in framefix framefix-cli; do
  rm -f "$UNI/$b"
  "$LIPO" -create -output "$UNI/$b" target/aarch64-apple-darwin/release/$b target/x86_64-apple-darwin/release/$b
  # Doğrulama: her dilim kendi mimarisinin derlemesiyle birebir aynı olmalı
  for a in arm64:aarch64 x86_64:x86_64; do
    arch=${a%%:*}; t=${a##*:}-apple-darwin
    "$LIPO" "$UNI/$b" -thin $arch -output "$WORK/slice.tmp"
    cmp -s "$WORK/slice.tmp" target/$t/release/$b || { echo "HATA: $b $arch dilimi yanlış"; exit 1; }
  done
done
rm -f "$WORK/slice.tmp"
# Arayüz her iki mimaride de AppKit'e bağlı olmalı; komut satırı aracı bağlı olmamalı
OBJDUMP=$(dirname "$LIPO")/llvm-objdump
for a in arm64 x86_64; do
  "$OBJDUMP" --macho --dylibs-used --arch $a "$UNI/framefix" | grep -q AppKit.framework || { echo "HATA: framefix $a AppKit'e bağlı değil"; exit 1; }
  ! "$OBJDUMP" --macho --dylibs-used --arch $a "$UNI/framefix-cli" | grep -q AppKit.framework || { echo "HATA: framefix-cli $a AppKit'e bağlı"; exit 1; }
done
echo "mimari dilimleri doğrulandı"

# Gömülü ffmpeg (iki mimari tek dosyada)
FF="$WORK/ffmpeg"; mkdir -p "$FF"
for plat in macosx_11_0_arm64 macosx_10_9_x86_64; do
  pip download --quiet --no-deps --only-binary=:all: --platform $plat "imageio-ffmpeg==0.6.0" -d "$FF"
done
for w in "$FF"/*.whl; do python3 -m zipfile -e "$w" "$FF/x" >/dev/null; done

STAGE="$WORK/root"; APP="$STAGE/FrameFix.app"; rm -rf "$STAGE"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources/bin"
cp "$UNI/framefix" "$UNI/framefix-cli" "$APP/Contents/MacOS/"
"$LIPO" -create -output "$APP/Contents/Resources/bin/ffmpeg" "$FF"/x/imageio_ffmpeg/binaries/ffmpeg-macos-*
chmod 755 "$APP/Contents/MacOS/"* "$APP/Contents/Resources/bin/ffmpeg"
python3 -c "from PIL import Image; Image.open('assets/icon_1024.png').convert('RGBA').save('$APP/Contents/Resources/FrameFix.icns', sizes=[(16,16),(32,32),(64,64),(128,128),(256,256),(512,512),(1024,1024)])"
printf 'APPL????' > "$APP/Contents/PkgInfo"
sed "s/@VERSION@/$VERSION/g" "$HERE/Info.plist" > "$APP/Contents/Info.plist"
cp "$HERE/FFMPEG-LISANS.txt" "$HERE/RIFE-LISANS.txt" "$APP/Contents/Resources/"
mkdir -p "$APP/Contents/Resources/models"
cp assets/models/rife426.ffm "$APP/Contents/Resources/models/"
rcodesign sign "$APP/Contents/Resources/bin/ffmpeg"
rcodesign sign "$APP"
python3 "$HERE/check_signature.py" "$APP"

ln -sfn /Applications "$STAGE/Applications"
cp "$HERE/Kurulum.txt" "$STAGE/"
cargo build --release --manifest-path "$HERE/mkdmg/Cargo.toml" --target-dir "$WORK/mkdmg-target"
MK="$WORK/mkdmg-target/release/mkdmg"
rm -f "$OUT"; "$MK" "$STAGE" "$OUT" FrameFix
"$MK" --check "$OUT" "$STAGE"
ls -la "$OUT"

# Sürüm dosyaları (GitHub Releases'e yüklenir):
#   FrameFix-<sürüm>-mac.zip         uygulama içi güncelleme bunu indirir (içinde FrameFix.app)
#   FrameFix-<sürüm>-mac.zip.sha256  indirilen zip bununla doğrulanır
#   FrameFix-<sürüm>.dmg.zip         elle kurulum için DMG (zip'li)
#   notlar.md                        sürüm notları (Kurulum.txt'den)
REL="$(dirname "$OUT")/release-$VERSION"
rm -rf "$REL"; mkdir -p "$REL"
UZIP="$REL/FrameFix-$VERSION-mac.zip"
(cd "$STAGE" && TZ=UTC zip -qry -X "$UZIP" FrameFix.app)
python3 "$HERE/check_zip.py" "$UZIP" "$APP"
(cd "$REL" && sha256sum "$(basename "$UZIP")" > "$(basename "$UZIP").sha256")
(cd "$(dirname "$OUT")" && rm -f "$REL/FrameFix-$VERSION.dmg.zip" && zip -qj "$REL/FrameFix-$VERSION.dmg.zip" "$OUT")
python3 "$HERE/release_notes.py" "$HERE/Kurulum.txt" "$VERSION" > "$REL/notlar.md"
echo "sürüm dosyaları: $REL"; ls -la "$REL"
