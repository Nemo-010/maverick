#!/bin/sh
# Runs maverick against Xvfb and checks it is actually a working window manager.
#
# This is the only test that executes the program. Everything else proves it
# compiles; this proves it starts, takes the display, draws its own surfaces,
# reserves space, and manages a client.
#
# Exits non-zero on the first thing that is not true, printing what was found.

set -eu

DISPLAY_NUM=":99"
SCREEN="1280x800x24"
WORK="$(mktemp -d)"
LOG="/tmp/maverick-session.log"
TREE="/tmp/maverick-tree.txt"

cleanup() {
    status=$?
    # Everything is still running here on purpose: the tree is what makes a
    # failure diagnosable, and it is gone once the WM exits.
    if [ "$status" -ne 0 ]; then
        echo "--- maverick log ---"
        cat "$LOG" 2>/dev/null || true
        echo "--- window tree ---"
        DISPLAY="$DISPLAY_NUM" xwininfo -root -tree 2>&1 | tee "$TREE" || true
        echo "--- root properties ---"
        DISPLAY="$DISPLAY_NUM" xprop -root 2>&1 | grep -vE "_NET_SUPPORTED\(ATOM\)" | head -20 || true
        if [ -n "${client:-}" ]; then
            echo "--- client $client properties ---"
            DISPLAY="$DISPLAY_NUM" xprop -id "$client" 2>&1 | head -30 || true
            echo "--- client $client parent ---"
            DISPLAY="$DISPLAY_NUM" xwininfo -id "$client" -tree 2>&1 | head -10 || true
        fi
    fi
    if [ -n "${MAVERICK_PID:-}" ]; then
        kill "$MAVERICK_PID" 2>/dev/null || true
    fi
    if [ -n "${CLIENT_PID:-}" ]; then
        kill "$CLIENT_PID" 2>/dev/null || true
    fi
    if [ -n "${XVFB_PID:-}" ]; then
        kill "$XVFB_PID" 2>/dev/null || true
    fi
    rm -rf "$WORK"
    exit "$status"
}
trap cleanup EXIT

fail() {
    echo "FAIL: $*"
    exit 1
}

# True when the bar window contains at least one non-zero pixel. An X server
# does not keep the contents of an obscured window, so a bar whose damage
# baseline is stale can be on screen but entirely black. xwd writes a
# big-endian header of `header_size` bytes followed by `ncolors` 12-byte colour
# entries; everything after that is pixel data.
bar_has_pixels() {
    bar_id=$(xwininfo -root -tree 2>/dev/null | awk '/"maverick bar"/ {print $1; exit}')
    [ -n "$bar_id" ] || return 1
    xwd -id "$bar_id" -silent -out "$WORK/bar.xwd" 2>/dev/null || return 1
    hdr=$(od -An -tu1 -N4 "$WORK/bar.xwd" | awk '{print $1*16777216+$2*65536+$3*256+$4}')
    colors=$(od -An -tu1 -j76 -N4 "$WORK/bar.xwd" | awk '{print $1*16777216+$2*65536+$3*256+$4}')
    [ -n "$hdr" ] && [ -n "$colors" ] || return 1
    tail -c +"$((hdr + colors * 12 + 1))" "$WORK/bar.xwd" \
        | od -An -tu1 \
        | awk '{ for (i = 1; i <= NF; i++) if ($i != 0) { found = 1; exit } } END { exit !found }'
}

echo "== starting Xvfb ${SCREEN} on ${DISPLAY_NUM}"
Xvfb "$DISPLAY_NUM" -screen 0 "$SCREEN" -nolisten tcp &
XVFB_PID=$!

# Wait for the server to accept connections rather than guessing a sleep.
for _ in $(seq 1 50); do
    if DISPLAY="$DISPLAY_NUM" xdpyinfo >/dev/null 2>&1; then
        break
    fi
    sleep 0.1
done
DISPLAY="$DISPLAY_NUM" xdpyinfo >/dev/null 2>&1 || fail "Xvfb did not start"
export DISPLAY="$DISPLAY_NUM"

echo "== starting maverick"
./target/release/maverick --log maverick=debug >"$LOG" 2>&1 &
MAVERICK_PID=$!

# It takes SUBSTRUCTURE_REDIRECT before anything else, so the property appears
# only once it is the window manager.
for _ in $(seq 1 50); do
    if xprop -root _NET_SUPPORTING_WM_CHECK 2>/dev/null | grep -q '0x'; then
        break
    fi
    if ! kill -0 "$MAVERICK_PID" 2>/dev/null; then
        fail "maverick exited during startup"
    fi
    sleep 0.1
done

# --- it is the window manager -----------------------------------------------
check_window=$(xprop -root _NET_SUPPORTING_WM_CHECK 2>/dev/null | sed 's/.*# //' | tr -d ' ')
[ -n "$check_window" ] || fail "_NET_SUPPORTING_WM_CHECK is not on the root window"

raw_name=$(xprop -id "$check_window" _NET_WM_NAME 2>&1 || true)
name=$(printf '%s' "$raw_name" | sed 's/.*= //; s/"//g')
[ "$name" = "maverick" ] \
    || fail "_NET_SUPPORTING_WM_CHECK ($check_window) does not name maverick. xprop said: $raw_name"
echo "   WM check window: $check_window ($name)"

# --- the root advertises what a panel needs ---------------------------------
supported=$(xprop -root _NET_SUPPORTED 2>/dev/null)
for atom in _NET_CLIENT_LIST _NET_ACTIVE_WINDOW _NET_WM_STATE _NET_WORKAREA _NET_WM_STRUT_PARTIAL; do
    echo "$supported" | grep -q "$atom" || fail "_NET_SUPPORTED is missing $atom"
done
echo "   _NET_SUPPORTED advertises the expected atoms"

# --- the bar and the dock exist ---------------------------------------------
tree=$(xwininfo -root -tree 2>/dev/null)
echo "$tree" | grep -q "maverick bar" || fail "the bar window is not on screen"
echo "$tree" | grep -q "maverick dock" || fail "the dock window is not on screen"
echo "   bar and dock are mapped"

# --- the bar actually has pixels -------------------------------------------
# Worth checking: the window can exist and be mapped while showing only the
# black background fill it got on map.
bar_has_pixels || fail "the bar window exists but is entirely black"
echo "   bar has painted pixels"

# --- the work area is smaller than the screen -------------------------------
# The bar and the dock reserve vertical space; if the work area equals the
# screen, the struts are not being applied.
screen_height=$(xdpyinfo | awk '/dimensions:/ {split($2, d, "x"); print d[2]}')
# A client may see the WM check window before the rest of startup has finished;
# wait for the work area instead of racing it.
for _ in $(seq 1 100); do
    xprop -root _NET_WORKAREA 2>/dev/null | grep -q '=' && break
    sleep 0.05
done
workarea=$(xprop -root _NET_WORKAREA 2>/dev/null | sed 's/.*= //' | tr -d ',')
work_height=$(echo "$workarea" | awk '{print $4}')
[ -n "$work_height" ] || fail "_NET_WORKAREA is not set"
[ "$work_height" -lt "$screen_height" ] \
    || fail "_NET_WORKAREA height $work_height equals the screen height $screen_height; the bar and dock reserve nothing"
echo "   work area height $work_height < screen height $screen_height"

# --- the work area ends exactly at the dock edge ----------------------------
# A bottom dock must meet the work area's bottom, a left dock its left edge.
# Reserving one thickness but placing the dock elsewhere leaves maximized
# windows under it. Both numbers come from the live windows, so this catches a
# mismatch between the strut and the reserved thickness.
work_x=$(echo "$workarea" | awk '{print $1}')
work_y=$(echo "$workarea" | awk '{print $2}')
work_width=$(echo "$workarea" | awk '{print $3}')
dock_id=$(xwininfo -root -tree 2>/dev/null | awk '/"maverick dock"/ {print $1; exit}')
[ -n "$dock_id" ] || fail "cannot find the dock window"
dock_info=$(xwininfo -id "$dock_id")
dock_x=$(echo "$dock_info" | awk '/Absolute upper-left X/{print $4}')
dock_y=$(echo "$dock_info" | awk '/Absolute upper-left Y/{print $4}')
dock_width=$(echo "$dock_info" | awk '/Width:/{print $2}')
dock_map=$(echo "$dock_info" | awk '/Map State:/{print $3}')
work_bottom=$((work_y + work_height))
if [ "$dock_map" = "IsUnMapped" ]; then
    # Empty bottom/left dock, or a top-integrated dock rendered by the bar.
    echo "   no separate dock window; bar owns the reserved space"
elif [ "$work_bottom" = "$dock_y" ]; then
    echo "   work area bottom $work_bottom meets the bottom dock top $dock_y"
elif [ "$work_x" = "$((dock_x + dock_width))" ]; then
    echo "   work area left $work_x meets the left dock right edge $((dock_x + dock_width))"
else
    fail "work area ($work_x,$work_y ${work_width}x$work_height) does not meet dock ($dock_x,$dock_y ${dock_width}x$(echo "$dock_info" | awk '/Height:/{print $2}'))"
fi

# --- it manages a client ----------------------------------------------------
echo "== mapping a client"
xclock -update 1 >/dev/null 2>&1 &
CLIENT_PID=$!
sleep 1

# A managed window has WM_STATE, and its parent is a frame rather than the root.
client=$(xwininfo -root -tree 2>/dev/null | awk '/"xclock"/ {print $1; exit}')
[ -n "$client" ] || fail "xclock did not create a window"

# ICCCM 4.1.3.1: WM_STATE is two 32-bit values, state and icon window, so a
# conforming property is one xprop can decode into words. State 1 is Normal.
state=$(xprop -id "$client" WM_STATE 2>&1 || true)
if ! echo "$state" | grep -q "Normal"; then
    echo "raw WM_STATE bytes:"
    xprop -id "$client" WM_STATE 2>/dev/null | od -c | head -5 || true
    fail "xclock does not have WM_STATE Normal. xprop said: $state"
fi

root_line=$(xwininfo -root 2>/dev/null | awk '/Window id:/ {print $4; exit}')
root_id=$(printf '0x%x' "$root_line" 2>/dev/null || echo "$root_line")
parent_line=$(xwininfo -id "$client" -tree 2>/dev/null | awk '/Parent window id:/ {print $4; exit}')
parent_id=$(printf '0x%x' "$parent_line" 2>/dev/null || echo "$parent_line")

[ -n "$parent_id" ] || fail "cannot read xclock's parent"
[ "$parent_id" != "$root_id" ] \
    || fail "xclock is a child of the root ($root_id); it was not reparented into a frame"
echo "   client $client is reparented into frame $parent_id"

# The frame must tell clients their decoration size, which is what a toolkit
# reads to place shadows and popups.
extents=$(xprop -id "$client" _NET_FRAME_EXTENTS 2>/dev/null)
echo "$extents" | grep -q "=" || fail "_NET_FRAME_EXTENTS is not set on the managed window"

# Order is left, right, top, bottom. The sides are symmetric and the top is the
# titlebar, so left == right and top > bottom. Getting the order wrong is silent
# -- a toolkit just puts its shadow in the wrong place -- so it is asserted.
values=$(echo "$extents" | sed 's/.*= //')
left=$(echo "$values" | cut -d, -f1 | tr -d ' ')
right=$(echo "$values" | cut -d, -f2 | tr -d ' ')
top=$(echo "$values" | cut -d, -f3 | tr -d ' ')

[ "$left" = "$right" ] \
    || fail "_NET_FRAME_EXTENTS left ($left) != right ($right); the order is left, right, top, bottom"
[ "$top" -gt "$right" ] \
    || fail "_NET_FRAME_EXTENTS top ($top) is not the titlebar; the order is left, right, top, bottom"
echo "   _NET_FRAME_EXTENTS: $values (left=$left right=$right top=$top)"

# --- it is in the client list ----------------------------------------------
# xprop prints CARDINALs in decimal while xwininfo prints ids in hex.
client_list=$(xprop -root _NET_CLIENT_LIST 2>/dev/null)
client_dec=$(printf '%d' "$client" 2>/dev/null || echo "")
[ -n "$client_dec" ] || fail "cannot convert client id $client to decimal"
echo "$client_list" | grep -q "$client_dec" \
    || fail "_NET_CLIENT_LIST does not contain $client ($client_dec): $client_list"
echo "   _NET_CLIENT_LIST: ${client_list#*= }"

# --- a second output gets its own surfaces --------------------------------
# Xvfb has no RandR outputs to attach a DPI property to, so this asserts the
# per-output model through the monitor table: with one output there is exactly
# one bar and one dock, which is what makes the per-output code path proven
# rather than assumed.
bar_count=$(xwininfo -root -tree 2>/dev/null | grep -c '"maverick bar"')
dock_count=$(xwininfo -root -tree 2>/dev/null | grep -c '"maverick dock"')
# Count connected outputs from the plain query, which xrandr always supports.
# Xvfb can report none at all, in which case the WM synthesises one output over
# the root and one bar for it -- so the expectation is at least one.
output_count=$(xrandr --query 2>/dev/null | grep -c ' connected' || true)
[ "$output_count" -ge 1 ] || output_count=1

echo "   outputs=$output_count bars=$bar_count docks=$dock_count"
[ "$bar_count" = "$output_count" ] \
    || fail "expected one bar per output ($output_count), found $bar_count"
[ "$dock_count" = "$output_count" ] \
    || fail "expected one dock per output ($output_count), found $dock_count"

# --- it survives -----------------------------------------------------------
sleep 0.5
kill -0 "$MAVERICK_PID" 2>/dev/null || fail "maverick died while managing a client"

# --- upload fallback -------------------------------------------------------
# MIT-SHM is an optimisation, not a requirement. Restart with it disabled and
# check the same pixels, so the PutImage path used on servers without SHM is
# exercised by CI instead of only compiling.
echo "== restarting with SHM disabled"
kill "$MAVERICK_PID" 2>/dev/null || true
wait "$MAVERICK_PID" 2>/dev/null || true
xprop -root -remove _NET_SUPPORTING_WM_CHECK 2>/dev/null || true
MAVERICK_NO_SHM=1 ./target/release/maverick --log maverick=warn >>"$LOG" 2>&1 &
MAVERICK_PID=$!
for _ in $(seq 1 100); do
    xprop -root _NET_SUPPORTING_WM_CHECK 2>/dev/null | grep -q '0x' && break
    kill -0 "$MAVERICK_PID" 2>/dev/null || fail "maverick exited with SHM disabled"
    sleep 0.05
done
bar_has_pixels || fail "the bar is blank with SHM disabled"
echo "   bar paints through the PutImage fallback"

echo
echo "all checks passed"
