#!/bin/sh
# Drives the sound panel under Xvfb and checks that its sliders really move.
#
# There is no sound server here, so this injects one: a fake `pactl` on PATH that
# records what it was asked to set and reports a volume back. That makes the
# panel's end-to-end path -- click, drag, command, re-read -- testable without
# audio hardware.
#
# Row positions are not hard-coded: the theme decides them, so the test walks the
# panel and finds the row that answers instead of assuming where it is.
set -eu
BIN="${1:?binary}"
DISPLAY_NUM=":52"
WORK=$(mktemp -d)
cleanup() {
    status=$?
    for pid in ${WM_PID:-} ${XVFB_PID:-}; do kill "$pid" 2>/dev/null || true; done
    rm -rf "$WORK"
    exit "$status"
}
trap cleanup EXIT INT TERM

mkdir -p "$WORK/bin" "$WORK/config/maverick/themes" "$WORK/state"
cp -r "$(dirname "$0")/../themes/maverick" "$WORK/config/maverick/themes/"

# A fake pactl: two sinks and one application stream. The volume it was last
# asked to set is kept in a file, so get-sink-volume reflects the change. It also
# answers `info`, which is what the module runs to tell an installed backend from
# a working one: without it the probe fails, no backend is chosen, and the panel
# is empty.
cat >"$WORK/bin/pactl" <<'FAKE'
#!/bin/sh
state="$FAKE_STATE"
[ -f "$state/vol" ] || echo 50 >"$state/vol"
case "$1" in
  # The backend probe: a backend is picked only when it answers, so the fake has
  # to answer the same call the real one does.
  info)
      echo "Server Name: PulseAudio (on PipeWire 1.4.2)"
      ;;
  get-sink-volume)
      echo "Volume: front-left: 32768 / $(cat "$state/vol")% / -18.06 dB"
      ;;
  get-sink-mute)
      echo "Mute: no"
      ;;
  get-default-sink)
      echo "fake_sink_0"
      ;;
  set-sink-volume)
      echo "sink $2 $3" >>"$state/journal"
      echo "$3" | tr -d '%' >"$state/vol"
      ;;
  set-sink-input-volume)
      echo "stream $2 $3" >>"$state/journal"
      ;;
  list)
      if [ "$2" = "sinks" ]; then
          echo "Sink #0"
          echo "	Name: fake_sink_0"
          echo "	Description: Fake Speakers"
          echo "	Mute: no"
          echo "	Volume: front-left: 32768 / $(cat "$state/vol")% / -18.06 dB"
          echo ""
          echo "Sink #1"
          echo "	Name: fake_sink_1"
          echo "	Description: Fake HDMI"
          echo "	Mute: no"
          echo "	Volume: front-left: 32768 / 30% / -18.06 dB"
      else
          echo "Sink Input #12"
          echo "	Sink: 0"
          echo "	Mute: no"
          echo "	Volume: front-left: 65536 / 100% / 0.00 dB"
          echo "	Properties:"
          echo '		application.name = "FakeApp"'
      fi
      ;;
  subscribe)
      # An event stream that never fires: enough for the backend to consider
      # itself streaming, and it costs nothing while idle.
      sleep 3600
      ;;
esac
FAKE
chmod +x "$WORK/bin/pactl"

printf '[general]\nworkspaces = 2\nmod_key = "alt"\n' >"$WORK/config/maverick/config.toml"
export XDG_CONFIG_HOME="$WORK/config"
export PATH="$WORK/bin:$PATH"
export FAKE_STATE="$WORK/state"
JOURNAL="$WORK/state/journal"

Xvfb "$DISPLAY_NUM" -screen 0 1280x800x24 -ac >/dev/null 2>&1 &
XVFB_PID=$!
export DISPLAY="$DISPLAY_NUM"
sleep 0.8

"$BIN" --log maverick=warn >"$WORK/log" 2>&1 &
WM_PID=$!
for _ in $(seq 1 200); do
    xprop -root _NET_SUPPORTING_WM_CHECK 2>/dev/null | grep -q 0x && break
    sleep 0.02
done
sleep 1.5

panel_id() {
    xwininfo -root -tree 2>/dev/null | awk '/"maverick sound"/ {print $1; exit}'
}

# The panel is placed relative to the module that opened it, so its geometry is
# read back rather than assumed.
panel_geometry() {
    xwininfo -id "$PANEL" | awk '
        /Absolute upper-left X/{x=$4} /Absolute upper-left Y/{y=$4}
        /Width:/{w=$2} /Height:/{h=$2} END{print x, y, w, h}'
}

# The right button opens a panel; the left one switches the device the module
# reports on, which is why this walks the bar with button 3.
click_bar() {
    xdotool mousemove "$1" 12 click 3
    sleep 0.4
}

# Find the sound module by right-clicking along the bar where it is drawn, and
# keep the x that opened it so the panel can be reopened without the search.
HIT_X=""
for x in $(seq 600 8 1272); do
    click_bar "$x"
    if [ -n "$(panel_id)" ]; then
        HIT_X=$x
        break
    fi
    xdotool key Escape 2>/dev/null || true
done
[ -n "$HIT_X" ] || { echo "FAIL: could not open the sound panel"; exit 1; }
echo "sound module at x=$HIT_X"

ensure_open() {
    PANEL=$(panel_id)
    if [ -z "$PANEL" ]; then
        click_bar "$HIT_X"
        PANEL=$(panel_id)
    fi
    [ -n "$PANEL" ]
}

journal_lines() {
    [ -f "$JOURNAL" ] || { echo 0; return; }
    wc -l <"$JOURNAL" | tr -d ' '
}

press_at() {
    xdotool mousemove "$1" "$2" mousedown 1
    sleep 0.08
    xdotool mouseup 1
    sleep 0.25
}

ensure_open || { echo "FAIL: the sound panel did not reopen"; exit 1; }
read -r px py pw ph <<EOF
$(panel_geometry)
EOF
echo "panel at ${px},${py} ${pw}x${ph}"

# Walk the panel for the first row that answers a click with a volume command.
ROW_Y=""
KEPT_OPEN=0
y=$((ph * 3 / 10))
while [ "$y" -le $((ph - 4)) ]; do
    ensure_open || { echo "FAIL: the panel disappeared while walking it"; exit 1; }
    read -r px py pw ph <<EOF
$(panel_geometry)
EOF
    before=$(journal_lines)
    press_at $((px + pw / 2)) $((py + y))
    if [ "$(journal_lines)" -gt "$before" ]; then
        ROW_Y=$y
        break
    fi
    # A heading or a gap is inside the panel, so it must not dismiss it.
    if [ -n "$(panel_id)" ]; then
        KEPT_OPEN=1
    fi
    y=$((y + 2))
done

[ -n "$ROW_Y" ] || {
    echo "FAIL: no row in the panel answered a click with a volume command"
    echo "--- backend journal ---"
    cat "$JOURNAL" 2>/dev/null || echo "(empty)"
    exit 1
}
echo "first answering row at y=$ROW_Y"
echo "backend journal:"
cat "$JOURNAL"

first=$(head -1 "$JOURNAL")
case "$first" in
  "sink 0 "*)
      ;;
  *)
      echo "FAIL: expected a set-sink-volume on sink 0, got '$first'"
      exit 1
      ;;
esac

[ "$KEPT_OPEN" -eq 1 ] || {
    echo "FAIL: a click inside the panel always dismissed it"
    exit 1
}

# Now a real drag on that row: press near the left of the track, walk to the
# right end with the button held, release. The last command must be near the
# ceiling.
ensure_open || { echo "FAIL: the panel closed before the drag"; exit 1; }
read -r px py pw ph <<EOF
$(panel_geometry)
EOF
track_y=$((py + ROW_Y))
xdotool mousemove $((px + 12)) "$track_y" mousedown 1
sleep 0.1
step=0
while [ "$step" -le 6 ]; do
    x=$((px + 12 + (pw - 24) * step / 6))
    xdotool mousemove "$x" "$track_y"
    sleep 0.05
    step=$((step + 1))
done
xdotool mouseup 1
sleep 0.5

last=$(tail -1 "$JOURNAL")
echo "drag ended with: $last"
case "$last" in
  "sink 0 "*)
      percent=${last##* }
      percent=${percent%\%}
      [ "$percent" -ge 90 ] || {
          echo "FAIL: dragging to the right end set $percent%, expected >= 90%"
          exit 1
      }
      ;;
  *)
      echo "FAIL: the drag never reached the sink, last command was '$last'"
      exit 1
      ;;
esac

echo
echo "all panel interaction checks passed"
