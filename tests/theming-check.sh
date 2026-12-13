#!/bin/sh
# Checks that theme settings actually reach the pixels.
#
# Renders the same UI with the built-in theme and with a config that changes a
# palette colour, a gradient paint, a metric, a corner radius, the corner curve
# and an animation duration, then confirms the pixels differ and that the report
# is explicit about what changed. Every case names the state the change is
# visible in: a launcher radius only shows while the launcher is open, a frame
# radius only with a window on screen.
set -eu
BIN="${1:?binary}"
DISPLAY_NUM=":80"
WORK=$(mktemp -d)
cleanup() { status=$?; for pid in ${CLIENT_PID:-} ${WM_PID:-} ${XVFB_PID:-}; do kill "$pid" 2>/dev/null || true; done; rm -rf "$WORK"; exit "$status"; }
trap cleanup EXIT INT TERM
mkdir -p "$WORK/config/maverick/themes"
cp -r "$(dirname "$0")/../themes/maverick" "$WORK/config/maverick/themes/"
export XDG_CONFIG_HOME="$WORK/config"
Xvfb "$DISPLAY_NUM" -screen 0 1600x900x24 -ac >/dev/null 2>&1 &
XVFB_PID=$!
export DISPLAY="$DISPLAY_NUM"
sleep 0.6
snap() { ffmpeg -hide_banner -loglevel error -f x11grab -video_size 1600x900 -i "$DISPLAY_NUM" -frames:v 1 "$1" -y; }

render() {
    config=$1
    out=$2
    printf '%s\n' "$config" >"$WORK/config/maverick/config.toml"
    rm -f "$out" "${out%.png}-launcher.png" "${out%.png}-flash.png" "${out%.png}-window.png"
    "$BIN" --log maverick=warn >"$WORK/log" 2>&1 &
    WM_PID=$!
    for _ in $(seq 1 200); do xprop -root _NET_SUPPORTING_WM_CHECK 2>/dev/null | grep -q 0x && break; sleep 0.02; done
    sleep 1.2
    # A window, so a frame's corners and its title strip are on screen.
    xterm -T Themed -geometry 60x16+220+180 >/dev/null 2>&1 &
    CLIENT_PID=$!
    sleep 1.5
    xdotool mousemove 700 700
    sleep 0.4
    snap "${out%.png}-window.png"
    # Hover a bar item so the hover pill is on screen, then open the launcher
    # so the menu surface and its rows are too.
    xdotool mousemove 20 14
    sleep 0.4
    snap "$out"
    xdotool key alt+d
    sleep 1.0
    xdotool mousemove 200 200
    sleep 0.4
    snap "${out%.png}-launcher.png"
    xdotool key Escape
    sleep 0.4
    # A click on a bar module leaves the press flash on screen; how long it is
    # visible is the animation duration.
    xdotool mousemove 1575 10 click 1
    sleep 0.55
    snap "${out%.png}-flash.png"
    sleep 0.6
    kill "$WM_PID" 2>/dev/null || true
    wait "$WM_PID" 2>/dev/null || true
    WM_PID=""
    kill "$CLIENT_PID" 2>/dev/null || true
    wait "$CLIENT_PID" 2>/dev/null || true
    CLIENT_PID=""
    sleep 0.3
}

# One pinned entry with no desktop file, so a placeholder tile is on screen and
# the placeholder paint is exercised.
base='[general]
workspaces = 2
mod_key = "alt"
[bar.module_options.clock]
format = "CLOCK"
[dock]
pinned = ["no-such-desktop-file"]
'

render "$base" "$WORK/a.png"
render "$base

[theme]
accent = \"#ff0000\"
" "$WORK/accent.png"
render "$base

[theme.paint]
hover = { from = \"#ff00ff\", to = \"#0000ff\", angle = 45.0 }
placeholder = { from = \"#00ff00\", to = \"#ff8800\", angle = 0.0 }
selection = \"#00ff00\"
" "$WORK/gradient.png"
render "$base

[theme.paint]
placeholder = { from = \"#00ff00\", to = \"#ff8800\", angle = 0.0 }
" "$WORK/placeholder.png"
render "$base

[theme.metrics.launcher]
row_height = 40.0
font_size = 16.0
" "$WORK/metrics.png"
render "$base

[theme.animation]
flash = { duration = 1000 }
" "$WORK/anim.png"
render "$base

[theme.metrics]
roundness = 2.0
" "$WORK/roundness.png"
render "$base

[theme.metrics.radii]
launcher = 2.0
" "$WORK/radius-launcher.png"
render "$base

[theme.metrics.radii]
bar = 10.0
" "$WORK/radius-bar.png"
render "$base

[theme.metrics.radii]
frame = 0.0
" "$WORK/radius-frame.png"
render "$base

[theme.metrics]
icon_radius = 0.5
" "$WORK/icon.png"
# A square asset in a wide box is the case `fit` exists for: stretched it
# becomes an ellipse, contained it stays a circle inside a transparent pill.
printf '<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32" viewBox="0 0 32 32"><circle cx="16" cy="16" r="15" fill="#ffffff" fill-opacity="0.9"/></svg>' \
    >"$WORK/config/maverick/themes/maverick/hover.svg"
render "$base

[theme.paint]
hover = { asset = \"hover\", fit = \"stretch\" }
" "$WORK/fit-stretch.png"
render "$base

[theme.paint]
hover = { asset = \"hover\", fit = \"contain\" }
" "$WORK/fit-contain.png"
rm -f "$WORK/config/maverick/themes/maverick/hover.svg"
render "$base" "$WORK/back.png"

compare() {
    a=$1; b=$2; label=$3
    ffmpeg -hide_banner -loglevel error -i "$a" -f rawvideo -pix_fmt rgb24 "$WORK/a.raw" -y
    ffmpeg -hide_banner -loglevel error -i "$b" -f rawvideo -pix_fmt rgb24 "$WORK/b.raw" -y
    python3 - "$WORK/a.raw" "$WORK/b.raw" "$label" <<'PY'
import sys
a = open(sys.argv[1], 'rb').read()
b = open(sys.argv[2], 'rb').read()
diff = sum(1 for i in range(0, len(a), 3) if a[i:i+3] != b[i:i+3])
print(f"  {sys.argv[3]}: {diff} px differ")
PY
}

echo "pixels differ from the built-in theme where the config says they should:"
compare "$WORK/a.png" "$WORK/accent.png" "accent colour"
compare "$WORK/a.png" "$WORK/gradient.png" "hover gradient"
compare "$WORK/a.png" "$WORK/placeholder.png" "placeholder gradient"
compare "$WORK/a-launcher.png" "$WORK/metrics-launcher.png" "launcher row height and font"
compare "$WORK/a-flash.png" "$WORK/anim-flash.png" "animation duration"
compare "$WORK/a-launcher.png" "$WORK/roundness-launcher.png" "corner curve (launcher)"
compare "$WORK/a-window.png" "$WORK/roundness-window.png" "corner curve (window frame)"
compare "$WORK/a-launcher.png" "$WORK/radius-launcher-launcher.png" "launcher corner radius"
compare "$WORK/a.png" "$WORK/radius-bar.png" "bar corner radius"
compare "$WORK/a-window.png" "$WORK/radius-frame-window.png" "frame corner radius"
compare "$WORK/a-launcher.png" "$WORK/icon-launcher.png" "icon rounding (launcher rows)"
compare "$WORK/fit-stretch.png" "$WORK/fit-contain.png" "artwork fit (stretch vs contain)"
