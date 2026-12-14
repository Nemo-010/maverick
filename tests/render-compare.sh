#!/bin/sh
# Render the same UI states with two binaries and compare the pixels.
#
# This is how "the change is a speedup, not a redraw" is checked: the desktop,
# a focused window, the open launcher and the open calendar are captured with
# each binary and compared byte for byte. A non-zero count prints the bounding
# box of the difference, and a mask image is written next to the captures.
#
# The bar clock is pinned to a literal string in the generated config, and its
# date is not part of the comparison, so two runs a minute apart still match.
#
# Usage: tests/render-compare.sh <binary-a> <binary-b> [out-dir] [scale]
#
# Requires: Xvfb, xdotool, xterm, ffmpeg (x11grab and raw decoding), python3.
set -eu
A="${1:?first binary}"
B="${2:?second binary}"
OUT="${3:-/tmp/pixdiff}"
SCALE="${4:-1}"
DPI=$(awk -v s="$SCALE" 'BEGIN { printf "%d", 96 * s + 0.5 }')
rm -rf "$OUT"; mkdir -p "$OUT"
DISPLAY_NUM=":83"
WORK="$OUT/work"
mkdir -p "$WORK/config/maverick"
# Pin stacking mode: this comparison is about rendering, and the default
# layout changed to tiling along with the tiling rework.
printf '[general]\nworkspaces = 2\nmod_key = "alt"\ndefault_layout = "stacking"\n\n[bar.module_options.clock]\nformat = "CLOCK"\n' >"$WORK/config/maverick/config.toml"
# Install the shipped theme where the loader looks for it, so the comparison
# exercises the SVG assets and not only the built-in vector fallbacks.
if [ -d "$(dirname "$0")/../themes/maverick" ]; then
    mkdir -p "$WORK/config/maverick/themes"
    cp -r "$(dirname "$0")/../themes/maverick" "$WORK/config/maverick/themes/"
fi
export XDG_CONFIG_HOME="$WORK/config"
Xvfb "$DISPLAY_NUM" -screen 0 1600x900x24 -ac >/dev/null 2>&1 &
XVFB_PID=$!
export DISPLAY="$DISPLAY_NUM"
sleep 0.6
printf 'Xft.dpi: %s\n' "$DPI" | xrdb -nocpp -merge 2>/dev/null || true
# `draw_mouse 0` matters: x11grab paints the pointer into the capture by default,
# and the two binaries are captured one after the other in the same server, so the
# pointer is never in the same place twice. Without this the comparison reports a
# cursor-shaped difference over an otherwise identical desktop.
snap() { ffmpeg -hide_banner -loglevel error -f x11grab -draw_mouse 0 -video_size 1600x900 -i "$DISPLAY_NUM" -frames:v 1 "$1" -y; }
capture() {
    binary=$1; tag=$2; out="$OUT/$tag"; mkdir -p "$out"
    "$binary" --log maverick=warn >"$WORK/$tag.log" 2>&1 &
    WM_PID=$!
    for _ in $(seq 1 200); do xprop -root _NET_SUPPORTING_WM_CHECK 2>/dev/null | grep -q 0x && break; sleep 0.02; done
    sleep 1.2
    snap "$out/desktop.png"
    xterm -T Pixels -geometry 60x18+200+150 >/dev/null 2>&1 &
    CLIENT_PID=$!
    sleep 1.5
    xdotool mousemove 700 600; sleep 0.5
    snap "$out/window.png"
    xdotool key alt+d; sleep 1.0
    snap "$out/launcher.png"
    xdotool key Escape; sleep 0.5
    xdotool mousemove 1545 8 click 1; sleep 1.0
    snap "$out/calendar.png"
    xdotool key Escape; sleep 0.4
    kill "$CLIENT_PID" "$WM_PID" 2>/dev/null || true
    wait "$WM_PID" 2>/dev/null || true
    CLIENT_PID=""; WM_PID=""
    sleep 0.4
}
capture "$A" a
capture "$B" b
kill "$XVFB_PID" 2>/dev/null || true
for name in desktop window launcher calendar; do
    ffmpeg -hide_banner -loglevel error -i "$OUT/a/$name.png" -f rawvideo -pix_fmt rgb24 "$WORK/a.raw" -y
    ffmpeg -hide_banner -loglevel error -i "$OUT/b/$name.png" -f rawvideo -pix_fmt rgb24 "$WORK/b.raw" -y
    python3 - "$WORK/a.raw" "$WORK/b.raw" "$WORK/mask.pgm" "$name" <<'PY'
import sys
a = open(sys.argv[1],'rb').read(); b = open(sys.argv[2],'rb').read()
w, h = 1600, 900
mask = bytearray()
count = 0
xs=[]; ys=[]
for p in range(w*h):
    i = p*3
    same = a[i:i+3] == b[i:i+3]
    mask.append(0 if same else 255)
    if not same:
        count += 1
        xs.append(p % w); ys.append(p // w)
open(sys.argv[3],'wb').write(b"P5\n%d %d\n255\n" % (w,h) + bytes(mask))
if count:
    print(f"{sys.argv[4]}: {count} px, x{min(xs)}..{max(xs)} y{min(ys)}..{max(ys)}")
else:
    print(f"{sys.argv[4]}: identical")
PY
    ffmpeg -hide_banner -loglevel error -i "$WORK/mask.pgm" "$OUT/mask-$name.png" -y
    # Side-by-side crops of the differing band for eyeballing.
    ffmpeg -hide_banner -loglevel error -i "$OUT/a/$name.png" -i "$OUT/b/$name.png" -filter_complex "[0:v]crop=1600:320:0:0[a];[1:v]crop=1600:320:0:0[b];[a][b]vstack" "$OUT/pair-$name.png" -y
done
echo "captures in $OUT"
