#!/bin/bash
# Tüm test videolarında tespiti çalıştırır ve beklenenle karşılaştırır
BIN=${BIN:-/home/claude/framefix/target/release/framefix-cli}
DIR=${1:-/home/claude/testvids}
SENS=${SENS:-normal}
for f in pan_clean pan_glitch zoom_glitch cut_clean ball_dup sky_skip_1080 handheld_clean handheld_glitch; do
  echo "=== $f"
  $BIN analyze $DIR/$f.mp4 --sensitivity $SENS --metrics $DIR/$f.csv 2>/dev/null | grep -E "^#|tespit|analiz" 
done
if [ -f $DIR/dots/dots_glitch.mp4 ]; then
  echo "=== dots_glitch (beklenen: kare atlama 20, 45)"
  $BIN analyze $DIR/dots/dots_glitch.mp4 --sensitivity $SENS 2>/dev/null | grep -E "^#|tespit"
fi
python3 -c "import json; [print('beklenen', k, [(e['kind'],e['frame']) for e in v]) for k,v in json.load(open('$DIR/expected.json')).items()]"
