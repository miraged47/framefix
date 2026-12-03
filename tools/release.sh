#!/bin/bash
# dist/release-<sürüm>/ içindeki dosyaları framefix-releases deposunda yeni bir sürüm olarak yayımlar.
# Gerekli: gh (GitHub CLI), o depoya yazma izniyle giriş yapılmış (gh auth login).
# Kullanım: bash tools/release.sh [sürüm]   (varsayılan: Cargo.toml'daki sürüm)
set -euo pipefail
cd "$(dirname "$0")/.."
VERSION=${1:-$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)}
REPO=${FRAMEFIX_UPDATE_REPO:-}
if [ -z "$REPO" ] && [ -f tools/macos-dmg/auth.env ]; then
  REPO=$(grep -m1 '^FRAMEFIX_UPDATE_REPO=' tools/macos-dmg/auth.env | cut -d= -f2- || true)
fi
REPO=${REPO:-miraged47/framefix-releases}
REL="dist/release-$VERSION"
Z="$REL/FrameFix-$VERSION-mac.zip"
for f in "$Z" "$Z.sha256" "$REL/notlar.md"; do
  [ -f "$f" ] || { echo "HATA: $f yok; önce tools/macos-dmg/build_dmg.sh çalıştırın"; exit 1; }
done
(cd "$REL" && sha256sum -c "$(basename "$Z").sha256")
FILES=("$Z" "$Z.sha256")
[ -f "$REL/FrameFix-$VERSION.dmg.zip" ] && FILES+=("$REL/FrameFix-$VERSION.dmg.zip")
gh release create "v$VERSION" "${FILES[@]}" --repo "$REPO" --title "FrameFix $VERSION" --notes-file "$REL/notlar.md"
echo "yayımlandı: $REPO v$VERSION"
