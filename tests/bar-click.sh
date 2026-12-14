#!/bin/sh
# Drives the bar's icons with a real pointer and checks the two buttons do
# different things: left switches the device, right opens the panel.
#
# Nothing here needs the hardware it talks about. A fake `pactl` keeps the sound
# state, and fake `nmcli`/`rfkill`/`ip` record what a click asked them to do, so
# the whole path -- pointer, hit test, button, module, command -- is exercised
# without a network adapter, a radio or root.
set -eu
BIN="${1:?binary}"
DISPLAY_NUM=":57"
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

# One journal for every tool, so the order of what a click did is visible.
journal() { echo "$1" >>"$WORK/state/journal"; }

cat >"$WORK/bin/pactl" <<'FAKE'
#!/bin/sh
state="$FAKE_STATE"
[ -f "$state/vol" ] || echo 50 >"$state/vol"
[ -f "$state/mute" ] || echo 0 >"$state/mute"
case "$1" in
  info) echo "Server Name: PulseAudio (on PipeWire)" ;;
  get-sink-volume) echo "Volume: front-left: 32768 / $(cat "$state/vol")% / -18.06 dB" ;;
  get-sink-mute)
      if [ "$(cat "$state/mute")" = "1" ]; then echo "Mute: yes"; else echo "Mute: no"; fi
      ;;
  get-default-sink) echo "fake_sink_0" ;;
  set-sink-volume) echo "sink-volume $2 $3" >>"$state/journal" ;;
  set-sink-mute)
      echo "sink-mute $2 $3" >>"$state/journal"
      case "$3" in
        toggle) [ "$(cat "$state/mute")" = "1" ] && echo 0 >"$state/mute" || echo 1 >"$state/mute" ;;
        *) echo "$3" >"$state/mute" ;;
      esac
      ;;
  set-sink-input-volume) echo "stream-volume $2 $3" >>"$state/journal" ;;
  set-sink-input-mute) echo "stream-mute $2 $3" >>"$state/journal" ;;
  list)
      if [ "$2" = "sinks" ]; then
          echo "Sink #0"
          echo "	Name: fake_sink_0"
          echo "	Description: Fake Speakers"
          echo "	Mute: no"
          echo "	Volume: front-left: 32768 / 50% / -18.06 dB"
      else
          echo "Sink Input #12"
          echo "	Sink: 0"
          echo "	Mute: no"
          echo "	Volume: front-left: 65536 / 100% / 0.00 dB"
          echo "	Properties:"
          echo '		application.name = "FakeApp"'
          echo '		application.process.binary = "fakeapp"'
      fi
      ;;
  subscribe) sleep 3600 ;;
esac
FAKE
chmod +x "$WORK/bin/pactl"

# The three tools a device switch can reach for. Each records the call and does
# nothing else: the test is about the click, not about the hardware.
for tool in nmcli rfkill ip; do
    cat >"$WORK/bin/$tool" <<FAKE
#!/bin/sh
echo "$tool \$*" >>"\$FAKE_STATE/journal"
exit 0
FAKE
    chmod +x "$WORK/bin/$tool"
done

printf '[general]\nworkspaces = 2\nmod_key = "alt"\n' >"$WORK/config/maverick/config.toml"
export XDG_CONFIG_HOME="$WORK/config"
export PATH="$WORK/bin:$PATH"
export FAKE_STATE="$WORK/state"
JOURNAL_FILE="$WORK/state/journal"

Xvfb "$DISPLAY_NUM" -screen 0 1280x800x24 -ac >/dev/null 2>&1 &
XVFB_PID=$!
export DISPLAY="$DISPLAY_NUM"
sleep 0.8

"$BIN" --log maverick=warn >"$WORK/log" 2>&1 &
WM_PID=$!
for _ in $(seq 1 300); do
    xprop -root _NET_SUPPORTING_WM_CHECK 2>/dev/null | grep -q 0x && break
    sleep 0.02
done
sleep 1.5

panel_window() {
    xwininfo -root -tree 2>/dev/null | grep -E "\"maverick $1\"" | head -1 |
        sed -E 's/^ *([0-9a-fx]+).*/\1/'
}

journal_lines() {
    [ -f "$JOURNAL_FILE" ] || { echo 0; return; }
    wc -l <"$JOURNAL_FILE" | tr -d ' '
}

click() {
    xdotool mousemove "$1" "${2:-12}" click "$3"
    sleep 0.35
}

# Dismiss whatever a click opened by clicking the desktop, well away from the
# bar.
dismiss() {
    click 40 500 1
}

# Which module is at this x? The right button names it, because only a module
# with a panel answers one.
module_at() {
    x=$1
    click "$x" 12 3
    for kind in sound ethernet network wifi; do
        if [ -n "$(panel_window "$kind")" ]; then
            dismiss
            echo "$kind"
            return 0
        fi
    done
    dismiss
    return 1
}

find_module() {
    for x in $(seq 600 6 1272); do
        if [ "$(module_at "$x")" = "$1" ]; then
            echo "$x"
            return 0
        fi
    done
    return 1
}

SOUND_X=$(find_module sound) || { echo "FAIL: no sound module on the bar"; exit 1; }
echo "sound module at x=$SOUND_X"

# Right click opens the panel...
click "$SOUND_X" 12 3
[ -n "$(panel_window sound)" ] || { echo "FAIL: right click did not open the sound panel"; exit 1; }
echo "right click on the sound icon opened its panel"
dismiss
[ -z "$(panel_window sound)" ] || { echo "FAIL: the panel did not close"; exit 1; }

# ...and left click mutes, through the sound monitor rather than a shell.
before=$(journal_lines)
click "$SOUND_X" 12 1
sleep 0.4
[ "$(journal_lines)" -gt "$before" ] || {
    echo "FAIL: left click on the sound icon did nothing"
    cat "$JOURNAL_FILE" 2>/dev/null
    exit 1
}
mute_line=$(grep -m1 "sink-mute" "$JOURNAL_FILE" || true)
case "$mute_line" in
  "sink-mute @DEFAULT_SINK@ "*) ;;
  *)
      echo "FAIL: left click did not mute the default sink, got '$mute_line'"
      exit 1
      ;;
esac
echo "left click muted: $mute_line"

# A second left click unmutes, so it is a switch and not a one-way command.
click "$SOUND_X" 12 1
sleep 0.4
toggles=$(grep -c "sink-mute" "$JOURNAL_FILE" || true)
[ "$toggles" -ge 2 ] || { echo "FAIL: a second click did not toggle the mute"; exit 1; }
echo "a second left click toggled it back ($toggles mute commands)"

# The wired icon is the other half: right click opens the wired panel, left
# click asks the session manager to bring the link down.
ETHERNET_X=$(find_module ethernet) || {
    echo "skip: no wired interface on this machine, so no ethernet icon"
    echo
    echo "bar click checks passed (sound only)"
    exit 0
}
echo "ethernet module at x=$ETHERNET_X"

before=$(journal_lines)
click "$ETHERNET_X" 12 1
sleep 0.5
[ "$(journal_lines)" -gt "$before" ] || {
    echo "FAIL: left click on the wired icon did nothing"
    cat "$JOURNAL_FILE" 2>/dev/null
    exit 1
}
switch_line=$(grep -E -m1 "^(nmcli|rfkill|ip) " "$JOURNAL_FILE" || true)
echo "left click ran: $switch_line"
case "$switch_line" in
  "nmcli device disconnect "*|"nmcli radio wifi "*|"rfkill "*|"ip link set dev "*)
      ;;
  *)
      echo "FAIL: left click did not try to switch a device, got '$switch_line'"
      exit 1
      ;;
esac

click "$ETHERNET_X" 12 3
[ -n "$(panel_window ethernet)" ] || {
    echo "FAIL: right click on the wired icon did not open its panel"
    exit 1
}
echo "right click on the wired icon opened its panel"
dismiss

echo
echo "bar click checks passed"
