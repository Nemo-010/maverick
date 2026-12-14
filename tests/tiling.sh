#!/bin/sh
# Runs maverick under Xvfb in tiling mode and drives it with real windows and
# keys.
#
# Stacking stays the default layout, so the config only starts workspaces in
# tiling mode and pins the scale (for stable geometry). Everything else is the
# shipped default: the i3-like tiling gaps (inner 12, outer 0), alt+r cycling
# the container layout, alt+z toggling the split direction, alt+shift+space
# floating a window and alt+shift+2 moving it to workspace 2. The script checks
# the behaviour of each against the actual frame geometry rather than a
# screenshot. The `layout:toggle` key (super+space / alt+space) that switches a
# workspace from the default stacking to tiling is exercised at the end.
set -eu
BIN="${1:?binary}"
DISPLAY_NUM=":59"
WORK=$(mktemp -d)
cleanup() {
    status=$?
    if [ "$status" -ne 0 ] && [ -f "$WORK/log" ]; then
        echo "--- maverick log ---"
        tail -20 "$WORK/log"
        echo "--- window tree ---"
        DISPLAY="$DISPLAY_NUM" xwininfo -root -tree 2>&1 | head -60 || true
    fi
    for pid in ${WM_PID:-} ${XVFB_PID:-}; do kill "$pid" 2>/dev/null || true; done
    for pid in ${CLIENT_PIDS:-}; do kill "$pid" 2>/dev/null || true; done
    rm -rf "$WORK"
    exit "$status"
}
trap cleanup EXIT INT TERM

mkdir -p "$WORK/config/maverick/themes"
cp -r "$(dirname "$0")/../themes/maverick" "$WORK/config/maverick/themes/"
cat >"$WORK/config/maverick/config.toml" <<'CFG'
[general]
mod_key = "alt"
default_layout = "tiling"

[display]
scale = 1.0
CFG
export XDG_CONFIG_HOME="$WORK/config"

Xvfb "$DISPLAY_NUM" -screen 0 1280x800x24 -ac >/dev/null 2>&1 &
XVFB_PID=$!
export DISPLAY="$DISPLAY_NUM"
sleep 1

"$BIN" --log maverick=warn >"$WORK/log" 2>&1 &
WM_PID=$!
for _ in $(seq 1 300); do
    xprop -root _NET_SUPPORTING_WM_CHECK 2>/dev/null | grep -q 0x && break
    sleep 0.02
done
sleep 1

fail() {
    echo "FAIL: $*"
    exit 1
}

CLIENT_PIDS=""
spawn() {
    xterm -T "$1" -geometry 80x24+100+100 >/dev/null 2>&1 &
    CLIENT_PIDS="$CLIENT_PIDS $!"
    for _ in $(seq 1 100); do
        [ -n "$(id_of "$1" 2>/dev/null || true)" ] && break
        sleep 0.05
    done
    sleep 0.35
}

name_of() {
    xprop -id "$1" WM_NAME 2>/dev/null | sed -n 's/.*= "\(.*\)"/\1/p'
}

id_of() {
    for w in $(xdotool search --class xterm 2>/dev/null); do
        if [ "$(name_of "$w")" = "$1" ]; then
            printf '%s\n' "$w"
            return 0
        fi
    done
    return 1
}

frame_of() {
    w=$(id_of "$1") || return 1
    p=$(xwininfo -id "$w" -tree | sed -n 's/.*Parent window id: \(0x[0-9a-f]*\).*/\1/p')
    xwininfo -id "$p" | awk '
        /Absolute upper-left X/{x=$4} /Absolute upper-left Y/{y=$4}
        /Width:/{w=$2} /Height:/{h=$2}
        END{print w, x, y, h}'
}

fx() { frame_of "$1" | awk '{print $2}'; }
fy() { frame_of "$1" | awk '{print $3}'; }
fw() { frame_of "$1" | awk '{print $1}'; }
fh() { frame_of "$1" | awk '{print $4}'; }

mapped() {
    w=$(id_of "$1") || { echo no; return; }
    if [ "$(xwininfo -id "$w" | awk '/Map State/{print $3}')" = "IsViewable" ]; then
        echo yes
    else
        echo no
    fi
}

active() {
    id=$(xprop -root _NET_ACTIVE_WINDOW 2>/dev/null | sed -E 's/.*= //')
    case "$id" in
        0x*) ;;
        ''|*[!0-9]*) echo ""; return ;;
        *) id=$(printf '0x%x' "$id") ;;
    esac
    name_of "$id"
}

focus_window() {
    # Click the middle of a window's title strip to focus it. (The strip is the
    # WM's frame, so the press always reaches the WM; a click in the client
    # area is an application event, not a WM one.)
    w=$(id_of "$1") || fail "no window named $1"
    p=$(xwininfo -id "$w" -tree | sed -n 's/.*Parent window id: \(0x[0-9a-f]*\).*/\1/p')
    read -r x y wd ht <<EOF
$(xwininfo -id "$p" | awk '/Absolute upper-left X/{x=$4}/Absolute upper-left Y/{y=$4}/Width:/{w=$2}/Height:/{h=$2}END{print x, y, w, h}')
EOF
    xdotool mousemove $((x + wd / 2)) $((y + 10)) click 1
    sleep 0.35
}

key() { xdotool key "$1"; sleep 0.45; }

# The work area, as the WM reserves it.
read -r WORK_X WORK_Y WORK_W WORK_H <<EOF
$(xprop -root _NET_WORKAREA | sed -E 's/.*= ([0-9]+), ([0-9]+), ([0-9]+), ([0-9]+).*/\1 \2 \3 \4/')
EOF
[ "$WORK_H" -gt 0 ] || fail "no _NET_WORKAREA"
echo "work area: ${WORK_W}x${WORK_H}+${WORK_X}+${WORK_Y}"

# --- 1. Opening windows tiles them side by side inside the area ------------
spawn alpha
spawn bravo
spawn charlie
sleep 0.4

for name in alpha bravo charlie; do
    mapped "$name" | grep -q yes || fail "$name is not mapped after opening"
done

gap=12
top=$((WORK_Y + gap))
for name in alpha bravo charlie; do
    y=$(fy "$name")
    x=$(fx "$name")
    w=$(fw "$name")
    h=$(fh "$name")
    [ "$y" -eq "$top" ] || fail "$name top is $y, expected $top (working area inset by the gap)"
    [ $((x + w)) -le $((WORK_X + WORK_W - gap + 6)) ] || fail "$name overflows the right edge: x=$x w=$w"
    [ $((y + h)) -le $((WORK_Y + WORK_H - gap + 6)) ] || fail "$name overflows the bottom edge: y=$y h=$h"
done
ax=$(fx alpha); aw=$(fw alpha)
bx=$(fx bravo); bw=$(fw bravo)
cx=$(fx charlie)
[ "$ax" -lt "$bx" ] || fail "alpha is not left of bravo ($ax vs $bx)"
[ "$bx" -lt "$cx" ] || fail "bravo is not left of charlie ($bx vs $cx)"
[ $((bx - ax - aw)) -ge $gap ] || fail "gap between alpha and bravo is too small"
[ $((bx - ax - aw)) -le $((gap + 16)) ] || fail "gap between alpha and bravo is too large ($((bx - ax - aw)))"
echo "three windows tile left to right with the gap"

# --- 2. Focus moves through the tree --------------------------------------
[ "$(active)" = "charlie" ] || fail "charlie should have focus after opening, got $(active)"
key alt+Left
[ "$(active)" = "bravo" ] || fail "focus left from charlie gave $(active), not bravo"
key alt+Left
[ "$(active)" = "alpha" ] || fail "focus left from bravo gave $(active), not alpha"
key alt+Left
[ "$(active)" = "alpha" ] || fail "focus left at the edge should stay, got $(active)"
key alt+Right
[ "$(active)" = "bravo" ] || fail "focus right from alpha gave $(active), not bravo"
echo "focus moves between tiled windows with alt+arrows"

# --- 3. Moving a container swaps it with its neighbour --------------------
key alt+shift+Right
ax2=$(fx alpha)
bx2=$(fx bravo)
cx2=$(fx charlie)
[ "$ax2" -lt "$cx2" ] && [ "$cx2" -lt "$bx2" ] || \
    fail "move right did not swap bravo with charlie (x: $ax2 $bx2 $cx2)"
echo "alt+shift+arrow moves the focused container in the tree"

# --- 4. Split toggle + a new window: it opens below, not beside -----------
# Focus is on bravo, the rightmost column.
key alt+z
spawn delta
sleep 0.3
bx=$(fx bravo); by=$(fy bravo); bw=$(fw bravo); bh=$(fh bravo)
dx=$(fx delta); dy=$(fy delta); dw=$(fw delta)
[ "$dx" -eq "$bx" ] || fail "delta should be in the same column as bravo (dx=$dx bx=$bx)"
[ "$dy" -gt "$by" ] || fail "delta should be below bravo (dy=$dy by=$by)"
[ $((dy - by - bh)) -ge $gap ] || fail "no gap between bravo and delta"
[ $((dw - bw)) -ge -6 ] && [ $((dw - bw)) -le 6 ] && \
    [ $((dy + $(fh delta))) -le $((WORK_Y + WORK_H)) ] || fail "delta does not fit under bravo"
echo "alt+z split toggle puts the next window below the focused one"

# --- 5. Layout cycling: side by side -> tabs -> stacked -> side by side ----
# Focus the leftmost window and cycle the workspace container.
focus_window alpha
key alt+r
# Tabbed: one strip window and exactly one viewable tiled window.
strip=$(xwininfo -root -tree | sed -n 's/^ *\(0x[0-9a-f]*\) "maverick tabbar".*/\1/p' | head -1)
[ -n "$strip" ] || fail "alt+r did not open a tab strip"
[ "$(xwininfo -root -tree | grep -c 'maverick tabbar')" -eq 1 ] || fail "expected one tab strip"
viewable=0
for name in alpha bravo charlie delta; do
    [ "$(mapped "$name")" = "yes" ] && viewable=$((viewable + 1))
done
[ "$viewable" -eq 1 ] || fail "a tabbed container should show one window, $viewable are mapped"
[ "$(mapped alpha)" = "yes" ] || fail "the focused window's tab should be the visible one"

# Keyboard focus moves between tabs, changing which one is visible.
key alt+Right
[ "$(active)" = "charlie" ] || fail "focus right in tabs gave $(active), not charlie"
[ "$(mapped charlie)" = "yes" ] || fail "charlie's tab should be visible"
[ "$(mapped alpha)" = "no" ] || fail "alpha's tab should be hidden"

# Clicking a tab also switches the visible window. Tab widths come from the
# font, so try a few positions until the visible window changes.
clicked=0
read -r sx sy sw sh <<EOF
$(xwininfo -id "$strip" | awk '/Absolute upper-left X/{x=$4}/Absolute upper-left Y/{y=$4}/Width:/{w=$2}/Height:/{h=$2}END{print x, y, w, h}')
EOF
before=$(active)
for offset in 20 45 75 110 150 200 260; do
    xdotool mousemove $((sx + offset)) $((sy + sh / 2)) click 1
    sleep 0.3
    if [ "$(active)" != "$before" ]; then
        clicked=1
        break
    fi
done
[ "$clicked" -eq 1 ] || fail "clicking the tab strip did not switch tabs"

key alt+r
viewable=0
for name in alpha bravo charlie delta; do
    [ "$(mapped "$name")" = "yes" ] && viewable=$((viewable + 1))
done
[ "$viewable" -eq 4 ] || fail "splitv should show all four windows, $viewable are mapped"
xw=$(fx alpha); bx=$(fx bravo)
[ "$xw" -eq "$bx" ] || fail "splitv should stack the workspace windows in one column"
key alt+r
viewable=0
for name in alpha bravo charlie delta; do
    [ "$(mapped "$name")" = "yes" ] && viewable=$((viewable + 1))
done
[ "$viewable" -eq 4 ] || fail "splith should show all four windows"
[ -z "$(xwininfo -root -tree | sed -n 's/.*"maverick tabbar".*//p' | head -1)" ] || \
    fail "the tab strip should be gone outside tabbed layout"
echo "alt+r cycles splith -> tabbed -> splitv -> splith"

# --- 6. Floating: alt+shift+space floats and centres, toggling re-tiles -----
focus_window alpha
key alt+shift+space
read -r fx0 fy0 fw0 fh0 <<EOF
$(frame_of alpha | awk '{print $2, $3, $1, $4}')
EOF
cx=$((WORK_X + WORK_W / 2))
cy=$((WORK_Y + WORK_H / 2))
fcx=$((fx0 + fw0 / 2))
fcy=$((fy0 + fh0 / 2))
[ "$fw0" -ge 660 ] && [ "$fw0" -le 760 ] || fail "floated window width is $fw0, expected about 708"
[ "$fh0" -ge 350 ] && [ "$fh0" -le 440 ] || fail "floated window height is $fh0, expected about 385"
[ $((fcx - cx)) -ge -25 ] && [ $((fcx - cx)) -le 25 ] || fail "floated window is not centred horizontally ($fcx vs $cx)"
[ $((fcy - cy)) -ge -25 ] && [ $((fcy - cy)) -le 25 ] || fail "floated window is not centred vertically ($fcy vs $cy)"
for name in bravo charlie delta; do
    [ "$(mapped "$name")" = "yes" ] || fail "$name should stay tiled while alpha floats"
done
# alt+super+space is plain floating:toggle (mod is alt, so the secondary
# modifier is super).
key alt+super+space
[ "$(fh alpha)" -gt 500 ] || fail "floating toggle off should tile alpha again (height $(fh alpha))"
echo "alt+shift+space floats and centres; alt+super+space tiles it again"

# --- 7. Moving a window to another workspace -------------------------------
focus_window alpha
key alt+shift+2
sleep 0.4
[ "$(mapped alpha)" = "no" ] || fail "alpha should leave workspace 1 when moved to 2"
key alt+2
sleep 0.5
[ "$(mapped alpha)" = "yes" ] || fail "alpha should be visible on workspace 2"
[ "$(active)" = "alpha" ] || fail "alpha should be focused on workspace 2, got $(active)"
[ "$(mapped bravo)" = "no" ] || fail "bravo belongs to workspace 1"
key alt+1
sleep 0.5
[ "$(mapped alpha)" = "no" ] || fail "alpha belongs to workspace 2 now"
[ "$(mapped bravo)" = "yes" ] || fail "bravo should be back on workspace 1"
echo "alt+shift+N moves the focused window to workspace N, alt+N switches"

# --- 8. Scratchpad ---------------------------------------------------------
focus_window bravo
key alt+shift+x
[ "$(mapped bravo)" = "no" ] || fail "move to scratchpad should hide the window"
key alt+x
[ "$(mapped bravo)" = "yes" ] || fail "scratchpad show should map the window again"
# Shown centred.
read -r scrx scry scrw scrh <<EOF
$(frame_of bravo | awk '{print $2, $3, $1, $4}')
EOF
scx=$((scrx + scrw / 2))
scy=$((scry + scrh / 2))
[ $((scx - cx)) -ge -25 ] && [ $((scx - cx)) -le 25 ] || fail "scratchpad window is not centred horizontally"
[ $((scy - cy)) -ge -25 ] && [ $((scy - cy)) -le 25 ] || fail "scratchpad window is not centred vertically"
key alt+x
[ "$(mapped bravo)" = "no" ] || fail "a second scratchpad show should hide the window again"
echo "alt+shift+x and alt+x park and show a scratchpad window"

# --- 9. Toggling the workspace mode ----------------------------------------
# Stacking is the default layout; the same key that switched this workspace to
# tiling switches it back, and switching to tiling again restores the tree.
before_l1=$(frame_of charlie)
before_l2=$(frame_of delta)
key alt+space
[ "$(active)" != "" ] || fail "focus was lost when toggling the layout"
key alt+space
[ "$(frame_of charlie)" = "$before_l1" ] || \
    fail "toggling stacking and back changed the tiling layout: $(frame_of charlie) != $before_l1"
[ "$(frame_of delta)" = "$before_l2" ] || \
    fail "toggling stacking and back changed the tiling layout: $(frame_of delta) != $before_l2"
echo "alt+space (layout:toggle) leaves tiling and returns to the same layout"

# --- 10. Moving a window into a tabbed workspace joins the tabs -----------
# Workspace 3 starts empty; put one window on it, wrap the workspace root in
# tabs, then move a window from workspace 1 there. The moved window must become
# another tab in that container, not a sibling beside it at the workspace root.
key alt+3
sleep 0.3
spawn echo1
key alt+r
key alt+1
sleep 0.3
focus_window charlie
key alt+shift+3
sleep 0.4
key alt+3
sleep 0.5
strip=$(xwininfo -root -tree | sed -n 's/^ *\(0x[0-9a-f]*\) "maverick tabbar".*/\1/p' | head -1)
[ -n "$strip" ] || fail "workspace 3's tab strip is missing after moving a window in"
viewable=0
for name in echo1 charlie; do
    [ "$(mapped "$name")" = "yes" ] && viewable=$((viewable + 1))
done
[ "$viewable" -eq 1 ] || fail "a tabbed workspace should show one of its two windows, $viewable are mapped"
moved=$(mapped charlie)
[ "$moved" = "yes" ] || fail "the window moved in should be the active tab (charlie mapped=$moved)"
read -r sx sy sw sh <<EOF
$(xwininfo -id "$strip" | awk '/Absolute upper-left X/{x=$4}/Absolute upper-left Y/{y=$4}/Width:/{w=$2}/Height:/{h=$2}END{print x, y, w, h}')
EOF
cx2=$(fx charlie); cy2=$(fy charlie); cw2=$(fw charlie)
[ "$cy2" -ge $((sy + sh)) ] || fail "the tabbed window's frame starts above the strip bottom ($cy2 < $((sy + sh)))"
[ "$cw2" -ge $((sw - 20)) ] || fail "the moved window is not in the tabbed slot (width $cw2, strip $sw)"
before_x=$cx2; before_y=$cy2
key alt+Left
[ "$(active)" = "echo1" ] || fail "focus left in the tabbed container gave $(active), not echo1"
[ "$(mapped echo1)" = "yes" ] || fail "alt+Left should show echo1's tab"
[ "$(mapped charlie)" = "no" ] || fail "alt+Left should hide charlie's tab"
[ "$(fx echo1)" = "$before_x" ] && [ "$(fy echo1)" = "$before_y" ] || \
    fail "switching tabs moved the slot ($(fx echo1),$(fy echo1) vs $before_x,$before_y)"
echo "a window moved into a tabbed workspace joins the tab container"

# --- 11. Stacking mode: shift+space still resizes and centres -----------
# charlie moved to workspace 3 above, so delta is the window on workspace 1.
key alt+1
sleep 0.4
key alt+space
sleep 0.3
focus_window delta
key alt+shift+space
read -r fwx fwy fww fwh <<EOF
$(frame_of delta | awk '{print $2, $3, $1, $4}')
EOF
[ "$fww" -ge 660 ] && [ "$fww" -le 780 ] || fail "in stacking mode shift+space should resize to about 708 wide (+decoration), got $fww"
[ "$fwh" -ge 350 ] && [ "$fwh" -le 470 ] || fail "in stacking mode shift+space should resize to about 385 tall (+decoration), got $fwh"
fcx=$((fwx + fww / 2))
fcy=$((fwy + fwh / 2))
[ $((fcx - cx)) -ge -25 ] && [ $((fcx - cx)) -le 25 ] || fail "in stacking mode shift+space should centre horizontally ($fcx vs $cx)"
[ $((fcy - cy)) -ge -25 ] && [ $((fcy - cy)) -le 25 ] || fail "in stacking mode shift+space should centre vertically ($fcy vs $cy)"
echo "alt+shift+space resizes and centres the focused window in stacking mode too"

echo
echo "all tiling checks passed"
