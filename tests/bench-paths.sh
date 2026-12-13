#!/bin/sh
# A/B benchmark for the interactive paths, on Xvfb.
#
# Two binaries are driven through the same fixed workloads, interleaved, so a
# change can be judged against the tree it came from on the same machine. CPU is
# the WM process's own runtime, not wall clock, and the drivers run a fixed
# number of operations, so run-to-run variance in process spawn timing does not
# change how much work the WM was given.
#
# Reported per scenario:
#   cpu       WM process runtime from /proc/<pid>/schedstat, so the drivers and
#             their process spawn cost are excluded.
#   frames    distinct frames presented (120 fps x11grab + framemd5): how much
#             of the work reached the screen.
#   gap50/95  the median and 95th percentile interval between presented frames,
#             in ms. The median is the honest smoothness figure; the tail is
#             where a stall would show up.
#   uploads   image requests and pixels sent, from the WM's own counters.
#
# Usage: tests/bench-paths.sh <binary-a> <binary-b> [runs]
#
#   runs  interleaved repetitions (medians are reported), default 5
#
# A scenario subset can be selected with SCENARIOS, e.g.
#   SCENARIOS="drag resize" tests/bench-paths.sh a b 3
#
# Requires: Xvfb, xdotool, xterm, xclock, ffmpeg (x11grab), wmctrl, python3.

set -eu

A="${1:?first binary}"
B="${2:?second binary}"
RUNS="${3:-5}"

DISPLAY_NUM=":97"
SCREEN="1600x900x24"
WORK=$(mktemp -d)
CONFIG="$WORK/config"

cleanup() {
    status=$?
    for pid in ${CLIENT_PID:-} ${WM_PID:-} ${XVFB_PID:-} ${FFMPEG_PID:-}; do
        kill "$pid" 2>/dev/null || true
    done
    rm -rf "$WORK"
    exit "$status"
}
trap cleanup EXIT INT TERM

for tool in Xvfb xdotool xterm xclock ffmpeg xwininfo xprop xrdb wmctrl; do
    command -v "$tool" >/dev/null 2>&1 || { echo "missing $tool" >&2; exit 1; }
done

mkdir -p "$CONFIG/maverick"
printf '[general]\nworkspaces = 2\nmod_key = "alt"\n' >"$CONFIG/maverick/config.toml"
export XDG_CONFIG_HOME="$CONFIG"

Xvfb "$DISPLAY_NUM" -screen 0 "$SCREEN" -ac >/dev/null 2>&1 &
XVFB_PID=$!
export DISPLAY="$DISPLAY_NUM"
for _ in $(seq 1 100); do
    xdpyinfo >/dev/null 2>&1 && break
    sleep 0.05
done
printf 'Xft.dpi: 96\n' | xrdb -nocpp -merge 2>/dev/null || true

cpu_ns() { awk '{print $1}' "/proc/$1/schedstat"; }

# Cumulative upload counters from the WM's own frame stats, when enabled.
upload_counters() {
    sed 's/\x1b\[[0-9;]*m//g' "$WORK/wm.log" 2>/dev/null |
        grep -o 'uploads=[0-9]* pixels=[0-9]*' | tail -1 |
        sed 's/uploads=\([0-9]*\) pixels=\([0-9]*\)/\1 \2/'
}

start_wm() {
    MAVERICK_FRAME_STATS=1 "$1" --log maverick=info >"$WORK/wm.log" 2>&1 &
    WM_PID=$!
    for _ in $(seq 1 500); do
        xprop -root _NET_SUPPORTING_WM_CHECK 2>/dev/null | grep -q '0x' && return 0
        sleep 0.01
    done
    echo "WM did not take the display" >&2
    cat "$WORK/wm.log" >&2
    return 1
}

# Distinct-frame statistics from a framemd5 capture.
frame_stats() {
    awk -F', ' '
        /^[0-9]/ {
            pts = $3 + 0
            hash = $6
            if (hash != prev) {
                if (frames > 0) { gaps[gap_count++] = (pts - prev_pts) / 1000.0 }
                prev_pts = pts
                prev = hash
                frames++
            }
        }
        END {
            if (frames == 0) { print "0 0.0 0.0"; exit }
            if (gap_count == 0) { printf "%d 0.0 0.0\n", frames; exit }
            # insertion sort; a run has at most a few hundred distinct frames
            for (i = 2; i <= gap_count; i++) {
                t = gaps[i]
                for (j = i - 1; j >= 1 && gaps[j] > t; j--) gaps[j + 1] = gaps[j]
                gaps[j + 1] = t
            }
            idx = int(gap_count * 0.95); if (idx < 1) idx = 1
            mid = int(gap_count * 0.5); if (mid < 1) mid = 1
            printf "%d %.1f %.1f\n", frames, gaps[idx], gaps[mid]
        }'
}

# run_scenario <name> <seconds> <driver...>
measure() {
    driver=$1
    capture=$2
    before=$(cpu_ns "$WM_PID")
    up_before=$(upload_counters)
    ffmpeg -hide_banner -loglevel error -f x11grab -framerate 120 \
        -video_size 1600x900 -i "$DISPLAY_NUM" -t "$capture" -f framemd5 - \
        >"$WORK/frames.txt" 2>/dev/null &
    FFMPEG_PID=$!
    "$driver"
    after=$(cpu_ns "$WM_PID")
    wait "$FFMPEG_PID" 2>/dev/null || true
    FFMPEG_PID=""
    up_after=$(upload_counters)
    cpu=$(awk -v a="$before" -v b="$after" 'BEGIN { printf "%.1f", (b - a) / 1000000 }')
    ups=$(awk -v a="$up_before" -v b="$up_after" 'BEGIN {
        split(a, x, " "); split(b, y, " ")
        u = y[1] - x[1]; px = y[2] - x[2]
        if (u < 0) u = 0
        if (px < 0) px = 0
        printf "%d %d", u, px
    }')
    stats=$(frame_stats <"$WORK/frames.txt")
    echo "$cpu $stats $ups"
}

# --- drivers: fixed operation counts, paced inside one xdotool process ------
# Every driver builds a single command chain so the event rate is set by
# xdotool's own `sleep`, not by process spawn latency.
frame_xy() {
    xwininfo -id "$FRAME" | awk '/Absolute upper-left X/{x=$4} /Absolute upper-left Y/{y=$4} END{print x, y}'
}
frame_rect() {
    xwininfo -id "$FRAME" | awk '
        /Absolute upper-left X/{x=$4} /Absolute upper-left Y/{y=$4}
        /Width:/{w=$2} /Height:/{h=$2} END{print x, y, w, h}'
}

# A drag gesture of $1 motion steps, out and back, from the title bar.
drag_chain() {
    steps=$1
    read -r cx cy <<EOF
$(frame_xy)
EOF
    set -- mousemove $((cx + 100)) $((cy + 15)) mousedown 1
    i=1
    while [ "$i" -le "$steps" ]; do
        set -- "$@" mousemove $((cx + (900 - cx) * i / steps)) $((cy + (380 - cy) * i / steps)) sleep 0.006
        i=$((i + 1))
    done
    i=$((steps - 1))
    while [ "$i" -ge 0 ]; do
        set -- "$@" mousemove $((cx + (240 - cx) * i / steps)) $((cy + (150 - cy) * i / steps)) sleep 0.006
        i=$((i - 1))
    done
    xdotool "$@" mouseup 1
}
drv_drag() { n=0; while [ "$n" -lt 2 ]; do drag_chain 90; sleep 0.15; n=$((n + 1)); done; }

drv_resize() {
    n=0
    while [ "$n" -lt 4 ]; do
        read -r x y w h <<EOF
$(frame_rect)
EOF
        set -- mousemove $((x + w - 5)) $((y + h - 5)) mousedown 1
        i=1
        while [ "$i" -le 26 ]; do
            set -- "$@" mousemove $((x + w + 100 * i / 26)) $((y + h + 60 * i / 26)) sleep 0.006
            i=$((i + 1))
        done
        i=25
        while [ "$i" -ge 0 ]; do
            set -- "$@" mousemove $((x + w + 100 * i / 26)) $((y + h + 60 * i / 26)) sleep 0.006
            i=$((i - 1))
        done
        xdotool "$@" mouseup 1
        n=$((n + 1))
    done
}

drv_maximize() {
    n=0
    while [ "$n" -lt 20 ]; do
        if [ $((n % 2)) -eq 0 ]; then
            wmctrl -i -r "$WIN" -b add,maximized_vert,maximized_horz 2>/dev/null || true
        else
            wmctrl -i -r "$WIN" -b remove,maximized_vert,maximized_horz 2>/dev/null || true
        fi
        sleep 0.07
        n=$((n + 1))
    done
}

drv_openclose() {
    n=0
    while [ "$n" -lt 8 ]; do
        xclock -update 1 >/dev/null 2>&1 &
        pid=$!
        sleep 0.18
        kill "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
        sleep 0.12
        n=$((n + 1))
    done
}

# `xdotool type` consumes every remaining argument as text, so each action is
# its own invocation; chaining them types the command names into the search box.
drv_typing() {
    xdotool key alt+d
    sleep 0.5
    n=0
    while [ "$n" -lt 8 ]; do
        xdotool type --delay 0 "term"
        sleep 0.12
        xdotool key BackSpace BackSpace BackSpace BackSpace
        sleep 0.12
        n=$((n + 1))
    done
    xdotool key Escape
    sleep 0.2
}

drv_hover() {
    xdotool key alt+d
    sleep 0.5
    y=160
    n=0
    while [ "$n" -lt 20 ]; do
        set -- mousemove 240 "$y"
        while [ "$y" -lt 400 ]; do
            set -- "$@" mousemove 240 "$y" sleep 0.005
            y=$((y + 10))
        done
        xdotool "$@"
        y=160
        n=$((n + 1))
    done
    xdotool key Escape
    sleep 0.2
}

drv_bar() {
    n=0
    while [ "$n" -lt 12 ]; do
        xdotool key alt+2
        sleep 0.06
        xdotool key alt+1
        sleep 0.06
        n=$((n + 1))
    done
}

drv_calendar() {
    # The clock sits at the right end of the bar; click it to open the calendar.
    xdotool mousemove 1545 8 click 1
    sleep 0.5
    n=0
    while [ "$n" -lt 12 ]; do
        xdotool mousemove 1490 60 sleep 0.005 mousemove 1500 90 sleep 0.005 \
                mousemove 1510 120 sleep 0.005 mousemove 1520 150
        n=$((n + 1))
    done
    xdotool key Escape
    sleep 0.2
}

drv_idle() { sleep 5; }

scenario() {
    case "$1" in
        drag)      measure drv_drag 4 ;;
        resize)    measure drv_resize 4 ;;
        maximize)  measure drv_maximize 3 ;;
        openclose) measure drv_openclose 4 ;;
        typing)    measure drv_typing 4 ;;
        hover)     measure drv_hover 4 ;;
        bar)       measure drv_bar 3 ;;
        calendar)  measure drv_calendar 4 ;;
        idle)      measure drv_idle 5 ;;
    esac
}

SCENARIOS="${SCENARIOS:-drag resize maximize openclose typing hover bar calendar idle}"

run_all() {
    binary=$1
    label=$2
    start_wm "$binary"
    sleep 1
    xclock -title BenchClient -update 1 >/dev/null 2>&1 &
    CLIENT_PID=$!
    sleep 1
    WIN=$(xdotool search --name BenchClient | tail -1)
    FRAME=$(xwininfo -root -tree | awk '/^     0x[0-9a-f]+ /{line=$0} /BenchClient/{print line; exit}' | awk '{print $1}')
    rss=$(awk '/^Rss:/{print $2}' "/proc/$WM_PID/smaps_rollup")
    pss=$(awk '/^Pss:/{print $2}' "/proc/$WM_PID/smaps_rollup")
    echo "$label rss_kib $rss" >&2
    echo "$label pss_kib $pss" >&2
    for s in $SCENARIOS; do
        sleep 1.2
        read -r cpu frames gap gap50 ups pixels <<EOF
$(scenario "$s")
EOF
        echo "$label $s $cpu $frames $gap $gap50 $ups $pixels"
        sleep 1.2
    done
    kill "$CLIENT_PID" 2>/dev/null || true
    CLIENT_PID=""
    kill "$WM_PID" 2>/dev/null || true
    wait "$WM_PID" 2>/dev/null || true
    WM_PID=""
    sleep 0.3
}

: >"$WORK/results.txt"
i=1
while [ "$i" -le "$RUNS" ]; do
    run_all "$A" A 2>>"$WORK/mem.txt" >>"$WORK/results.txt"
    run_all "$B" B 2>>"$WORK/mem.txt" >>"$WORK/results.txt"
    i=$((i + 1))
done

echo
awk '
{
    key = $2; side = $1
    cpu[key, side] = cpu[key, side] " " $3
    frames[key, side] = frames[key, side] " " $4
    gap[key, side] = gap[key, side] " " $5
    gap50[key, side] = gap50[key, side] " " $6
    ups[key, side] = ups[key, side] " " $7
    pix[key, side] = pix[key, side] " " $8
    if (!(key in seen)) { order[++n] = key; seen[key] = 1 }
}
function med(list,    arr, k, j, t, len) {
    len = split(list, arr, " ")
    # insertion sort, runs are short
    for (k = 2; k <= len; k++) {
        t = arr[k]
        for (j = k - 1; j >= 1 && arr[j] > t; j--) arr[j + 1] = arr[j]
        arr[j + 1] = t
    }
    if (len == 0) return 0
    if (len % 2) return arr[(len + 1) / 2]
    return (arr[len / 2] + arr[len / 2 + 1]) / 2
}
END {
    printf "%-10s %10s %10s %8s   %9s %9s %12s %9s %9s\n", "scenario", "cpu A", "cpu B", "change", "frames A/B", "gap50 A/B", "gap95 A/B", "uploads A/B", "px A/B"
    for (i = 1; i <= n; i++) {
        k = order[i]
        a = med(cpu[k, "A"]); b = med(cpu[k, "B"])
        fa = med(frames[k, "A"]); fb = med(frames[k, "B"])
        ga = med(gap[k, "A"]); gb = med(gap[k, "B"])
        ma = med(gap50[k, "A"]); mb = med(gap50[k, "B"])
        pct = (a > 0) ? (b - a) / a * 100 : 0
        ua = med(ups[k, "A"]); ub = med(ups[k, "B"])
        pa = med(pix[k, "A"]); pb = med(pix[k, "B"])
        printf "%-10s %10.1f %10.1f %+7.1f%%   %9.0f/%.0f %8.1f/%.1f %11.1f/%.1f %9.0f/%.0f %9.0f/%.0f\n", k, a, b, pct, fa, fb, ma, mb, ga, gb, ua, ub, pa, pb
    }
}' "$WORK/results.txt"
echo
echo "memory (kib):"
sort -u "$WORK/mem.txt"
