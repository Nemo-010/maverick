# Testing Maverick

This is the working checklist for changes to Maverick. It has four layers:

1. compile and lint,
2. unit tests,
3. the Xvfb session test,
4. the manual visual and interaction pass.

A change is not done because it compiles. The window manager is a running X11
client: the things that break are window contents, focus, stacking, struts and
frame timing, and those only show up on a live server.

Run everything from the repository root.

## Prerequisites

Minimum for the build and unit tests:

- Rust (stable) and Cargo.
- `pkg-config`, `libxcb`, `libxkbcommon`, `fontconfig`, `freetype2`.

For the session and visual tests:

- `Xvfb` from `xorg-server-xvfb`.
- `x11-utils`: `xprop`, `xwininfo`, `xdpyinfo`, `xwd`, `xrandr`.
- `xrdb` (`xorg-xrdb`) and `xrefresh` (`xorg-xrefresh`).
- `x11-apps`: `xclock`, `xeyes`, `xterm`.
- `xdotool`.
- DejaVu fonts.

For the benchmarks:

- `perf` and `ffmpeg` with `x11grab` (only `tests/bench-session.sh`).
- ImageMagick (`magick` / `convert`) only if you want to convert `xwd`
  captures to PNG by hand; the scripts themselves use `xwd` and shell only.

On Arch the setup used for the numbers in `PERFORMANCE.md` is:

```sh
pacman -S --needed base-devel rust clang pam fontconfig freetype2 \
    xorg-server-xvfb xorg-xwd xorg-xrandr xorg-xrdb xorg-xrefresh \
    xorg-xprop xorg-xwininfo xorg-xdpyinfo x11-apps xdotool xterm ttf-dejavu \
    perf ffmpeg imagemagick
```

A clean config is important. Every test below sets `XDG_CONFIG_HOME` to a
temporary directory so the user's real `~/.config/maverick` does not leak in.

> `XDG_CONFIG_HOME` wins over `HOME`. If it is already set in your shell, a
> config written under `$HOME/.config` is ignored. Set `XDG_CONFIG_HOME`
> explicitly in scripts, or unset it before testing.

## 1. Compile and lint

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo build --release --locked
```

Expected: all three exit 0. `-D warnings` is what CI enforces; do not rely on
plain `cargo build`.

The no-tray build is a separate CI job because the tray is optional:

```sh
cargo build --release --locked --no-default-features
cargo tree --no-default-features --prefix none | grep -c zbus   # must print 0
```

Run it when touching `tray`, `xembed`, `Cargo.toml` features, or anything under
`appmenu`.

## 2. Unit tests

```sh
cargo test --workspace
```

Expected: every suite passes. The tests that matter for the rendering work are:

- `maverick-ui/src/theme.rs`: `damage_*` tests for row merging, identical
  frames and size changes.
- `maverick-ui/src/text.rs`: glyph cache hits and the two-generation budget.
- `maverick-ui/src/scale.rs`: DPI fallback chain and monitor ambiguity.
- `maverick-ui/src/wallpaper.rs`: config merge rules.
- `src/config.rs`: strict parsing and default key bindings.

If you change placement, add a property-style test next to the existing layout
tests rather than only testing one hand-picked client.

## 3. Xvfb session test

```sh
cargo build --release
./tests/xvfb-session.sh
```

This is the only test that runs the real binary as a window manager. It proves,
in order:

- Xvfb starts and `maverick` takes `_NET_SUPPORTING_WM_CHECK`.
- `_NET_SUPPORTED` advertises the atoms a panel or taskbar needs.
- The bar and dock windows exist.
- **The bar has painted pixels.** A mapped but entirely black bar is a failure;
  this catches a stale damage baseline after the dock covers the bar at
  startup.
- `_NET_WORKAREA` is smaller than the screen (struts are applied).
- The work area meets the dock edge when a separate dock is used.
- `xclock` is reparented into a frame, has `WM_STATE Normal`, and publishes
  `_NET_FRAME_EXTENTS` in the correct order.
- `_NET_CLIENT_LIST` contains the client.
- There is one bar and one dock per connected output.
- The WM survives client management.
- With `MAVERICK_NO_SHM=1`, the same bar pixel check passes through the
  `PutImage` fallback.

Run it locally before every rendering, bar, decoration or X11 upload change.
CI runs it on every push.

## 3a. Control panel input test

```sh
cargo build --release
./tests/panel-input.sh ./target/release/maverick
```

The panels read a sound server this machine may not have, so the script puts a
fake `pactl` on `PATH` that records what it was asked to set. It then opens the
sound panel by right-clicking the bar, walks the rows to find the first one that
answers with a volume command, and drags it to the right end. It asserts:

- A click on a slider reaches the backend as `set-sink-volume` on the default
  sink, with a volume in the row's range.
- The drag ends near the panel's ceiling, so the knob, the mapping and the
  command agree.
- A click on a heading or a gap keeps the panel open, while a click on the
  panel's background dismisses it.

Row positions come from the theme's metrics, so the script does not hard-code a
`y` that a metrics change would invalidate. Run it after touching the panel,
the sliders, the sound monitor's command path, or the bar's hit testing: a
`Bar::contains` that omits the panel and a monitor thread that only drained
commands after an event both looked exactly like "the sliders do nothing".

It also covers the backend probe. The module prefers `pactl` and only falls back
to `wpctl`, so a probe that rejected the fake would leave the panel with no rows
and the walk below would fail — which is what a `pactl` installed without
`pipewire-pulse` behind it looks like.

## 3b. Bar click test

```sh
cargo build --release
./tests/bar-click.sh ./target/release/maverick
```

Two buttons, two meanings: left switches the device, right opens the panel. The
script puts fake `pactl`, `nmcli`, `rfkill` and `ip` on `PATH` that record what
they were asked to do, finds each module by right-clicking along the bar (only a
module with a panel answers that), and asserts:

- Right click on the sound icon opens its panel, and a click elsewhere closes it.
- Left click on the sound icon mutes the default sink, and a second click
  unmutes it, so the icon is a switch and not a one-way command.
- Left click on the wired icon asks a device tool to bring the link down;
  right click opens the wired panel.

It skips the wired half on a machine with no wired interface. Run it after
touching the bar's hit testing, the button routing, `ClickAction`, or the module
clicks.

## 3c. Tiling test

```sh
cargo build --release
./tests/tiling.sh ./target/release/maverick
```

This runs the real binary under Xvfb with the workspace starting in tiling mode
(stacking stays the shipped default), mod set to alt and the scale pinned to 1.0
for stable geometry; the i3-like tiling gaps (inner 12 / outer 0) are the
shipped `[layouts.tiling]` defaults. It opens four terminals and drives the
keyboard and pointer. It asserts, against the actual frame rectangles:

- New windows tile left to right inside the work area, 12px from the edge and
  at least 12px apart (xterm's size increments add a few pixels of slack).
- `alt+arrows` move focus in tree order; `alt+shift+Right` swaps the focused
  container with its neighbour.
- `alt+z` and a new window place it below the focused one, not beside it.
- `alt+r` cycles the workspace container splith → tabbed → splitv → splith:
  tabbed has exactly one mapped window and a `maverick tabbar` strip, keyboard
  focus and a click on the strip switch the visible tab, the strip disappears
  outside tabbed layout.
- `alt+shift+space` floats and centres the focused window around 708×385 while
  the others stay tiled; `alt+super+space` (`floating:toggle` with super as the
  secondary modifier) tiles it again.
- `alt+shift+2` moves the window to workspace 2 where `alt+2` shows it and
  `alt+1` hides it again.
- `alt+shift+x` parks a window on the scratchpad, `alt+x` shows it floating and
  centred, and a second `alt+x` hides it.
- `alt+space` (`layout:toggle`, the key that leaves the default stacking mode)
  toggles out of tiling and back to the same layout.

Row and frame positions are read back from X rather than hard-coded, so a
metrics or decoration change does not invalidate the test.

## 4. Manual visual and interaction pass

Start a disposable session:

```sh
WORK=$(mktemp -d)
mkdir -p "$WORK/config/maverick"
cat >"$WORK/config/maverick/config.toml" <<'EOF'
[general]
workspaces = 4
mod_key = "alt"

[display]
scale = 1
EOF
XDG_CONFIG_HOME="$WORK/config" Xvfb :90 -screen 0 1920x1080x24 -dpi 96 &
DISPLAY=:90 XDG_CONFIG_HOME="$WORK/config" ./target/release/maverick --log maverick=info
```

Use a separate display for this; never point a test WM at your real session.
Start applications only after the bar window exists. A window mapped while
`maverick` is still in `scan_existing()` is adopted as an existing window and
does not take focus; that is a startup race in the test, not a focus bug.

For GTK4/Electron checks on X11, force the backend and keep the application on
the test display:

```sh
GDK_BACKEND=x11 WAYLAND_DISPLAY= gtk4-demo
# Electron: --ozone-platform=x11, otherwise Chromium may pick Wayland
electron --no-sandbox --ozone-platform=x11 --disable-gpu /path/to/app
```

Two real applications that exercise the CSD path:

- **AM-GUI** is Electron but advertises no frame. Run it with
  `am-gui --ozone-platform=x11`. `_MOTIF_WM_HINTS` must show decorations off and
  the window must have the root as its parent; it gets the open, maximize and
  close overlay rings like any unframed client.
- **Alpaca** is a Flatpak GTK4 application. A Flatpak sandbox gets its own X11
  socket bound to the host display, so it cannot see an Xvfb display through
  `/tmp/.X11-unix`. Start Xvfb with `-listen tcp -ac`, put a wrapper in `/tmp`
  that exports `DISPLAY=127.0.0.1:<display>` and `exec alpaca`, then run:

  ```sh
  flatpak run --share=network --nosocket=x11 --nosocket=wayland \
      --filesystem=/tmp --command=/bin/sh com.jeffser.Alpaca /tmp/run-alpaca.sh
  ```

  The wrapper must be visible inside the sandbox; `--filesystem=/tmp` plus
  `--nosocket=x11` is what makes the TCP display the only one available.

### Startup and surfaces

- [ ] The desktop comes up with the bar, dock (or integrated dock), and the
      wallpaper. No black bar, no 1x1 windows visible at the top-left.
- [ ] The cursor theme is installed; moving, resizing and normal cursors differ.
- [ ] `xwininfo -root -tree` shows one `maverick bar` and one `maverick dock`
      per output, plus the WM check window.
- [ ] Start `xterm`: it gets a frame, a title, working buttons and focus.

### Bar

- [ ] Every configured module is present in the configured order and position
      (`top`, `bottom`, `left`, `right`; try a vertical bar too).
- [ ] `start` opens the launcher; `workspaces` switches; the clock opens the
      calendar; tray icons show their menus.
- [ ] Hovering an item draws the rounded hover pill, and moving between items
      moves it without leaving trails.
- [ ] Clicking an item plays the accent click flash once.
- [ ] Waiting for a clock minute change updates the clock without repainting
      artefacts anywhere else on the bar.
- [ ] `alt+2` / `alt+1` updates the active workspace indicator and does not
      disturb other modules.
- [ ] `alt+Space` toggles layout; the bar stays correct.

### Launcher

- [ ] `alt+d` or the start icon opens it; `Escape` closes it.
- [ ] Typing filters the list; backspace restores entries; the search field
      shows the text.
- [ ] Hovering a row highlights exactly that row; moving the pointer leaves no
      highlighted ghost on the previous row.
- [ ] Up/Down changes the selected row; Return launches it.
- [ ] Scrolling the list with the wheel keeps the header and alphabet strip
      fixed. Scroll all the way down, then up: every row is complete and no
      row is duplicated or missing.
- [ ] Dragging the scrollbar thumb scrolls smoothly; the hover highlight
      follows rows and no stale text is left behind.
- [ ] Do both at scale 2 as well. A duplicated or missing row here is the
      signature of an SHM segment reused before the server read it.
- [ ] Clicking a letter jumps to that section.
- [ ] Opening and closing the launcher repeatedly does not grow memory without
      bound or leave black rectangles where the window was.

### Application menu

A client that publishes `_GTK_MENUBAR` (a GTK app with an app menu) is needed.

- [ ] The focused application's menu appears in the bar.
- [ ] Clicking a top-level entry opens a cascade; hovering another top-level
      entry switches the cascade.
- [ ] Submenus open and close; their rounded corners and placement at the
      screen edge are correct.
- [ ] Escape and clicking elsewhere close the whole cascade.

### Calendar

- [ ] Clicking the clock opens the calendar at the clock, inside the output.
- [ ] Previous/next month arrows work; hover highlights the hovered arrow and
      day; today is marked.
- [ ] Escape closes it; reopening shows the current month.
- [ ] Resizing the output (if you can) keeps the calendar on screen.

### Windows and layout

- [ ] A new window is placed without covering the bar or dock.
- [ ] Click-to-focus, raise-on-focus, and focus-follows-mouse (if enabled) work.
- [ ] Drag a window by its title bar; it follows the pointer and stops at the
      work-area edges.
- [ ] Resize from every edge and corner; the client and frame stay in sync.
- [ ] Drag one corner out and back with a normal mouse speed: the frame, the
      client content and the title bar stay one rectangle. There must be no
      strip of frame background between the border and the content, and when
      the button is released the client is at exactly the requested size.
- [ ] Repeat slowly and quickly. GTK4 clients resize through their own edge
      grip; Electron `frame:false` windows that do not delegate can be resized
      with modifier+right-drag.
- [ ] Resize against the work-area edge: holding the pointer there does not
      make the window jitter or keep repainting.
- [ ] Repeat at scale 2; title text and buttons stay sharp during the drag and
      the final strip is fully painted.
- [ ] `alt+f` fullscreen and back; the frame decorations disappear and return.
- [ ] Maximize/restore keeps the client content correct and the work area
      respected.
- [ ] Tiling and stacking modes arrange and restore windows correctly.
- [ ] Closing a framed window (titlebar X, `alt+q`) shows the 190 ms accent
      ring after the frame disappears and leaves no frame behind.
- [ ] Closing an unframed/CSD window rings the client rectangle for the same
      190 ms. Test it the way a user does: click the **application's own**
      close button, not only `alt+q`. The ring must appear when the app
      destroys its window. Use `gtk4-demo` and an Electron window with
      `frame: false`; both set `_MOTIF_WM_HINTS` decorations to 0.
- [ ] Opening a CSD window shows the short fading accent ring; maximize shows
      the ring moving from a few pixels inside the edge out to the edge. There
      must be exactly one ring, even though EWMH sends maximize as two separate
      axis messages.
- [ ] If no CSD app is available, set `[decorations] enabled = false`: open,
      maximize and close `xterm` with `alt+q` to exercise the same overlay
      rings.
- [ ] The pin button toggles always-on-top and the pin indicator reflects it.

### Decorations and animations

- [ ] Title, icon, buttons and ellipsis are correct at scale 1 and 2.
- [ ] Focused and unfocused frames differ by gradient and outline, not by a
      different layout.
- [ ] Hovering each title button shows the pill on that button only.
- [ ] Open, maximize and close pulses animate smoothly and end on the exact
      static frame (no leftover accent ring or missing border pixels).
- [ ] Clicking a button plays the click flash under the outline, not over it.
- [ ] Resizing a window does not leave the old shape mask or corner artefacts.
- [ ] With two windows, animating one does not flicker or repaint the other.

### Popups and context menus

- [ ] Right-clicking a dock item opens its context menu; activating an entry
      works.
- [ ] The tray context menu opens at the tray icon and stays on screen.
- [ ] Menus that would run off the right or bottom edge are flipped or clamped.
- [ ] Hovering a submenu row highlights one row and opens the child level.
- [ ] Popups have the same radius and outline language as the bar and calendar.

### Hot reload

- [ ] `alt+r` reloads the config; the theme, bar height, modules and key
      bindings change without restarting.
- [ ] Editing `config.toml` triggers the debounced reload.
- [ ] After a theme change there are no stale colours in the bar, menus or
      decorations, and the bar is not black.
- [ ] Removing a module from `bar.modules` removes it; adding one shows it.

### Scaling and multiple outputs

- [ ] A `[display] scale = 2` config produces a 64 px bar (32 logical) and
      doubled decorations; text is sharp, not upscaled.
- [ ] Changing scale via config/hot reload keeps everything on screen.
- [ ] With two outputs (Xephyr/Xorg, not Xvfb) each gets its own bar and dock at
      its own scale; windows dragged across keep a sane decoration scale.

### Fallbacks and hostile environments

- [ ] `MAVERICK_NO_SHM=1` produces identical visuals to the default run.
- [ ] Missing wallpaper file: logs a warning, leaves a usable background.
- [ ] Missing font: falls back without panicking.
- [ ] No D-Bus session: tray and application menu warn and are unavailable; the
      rest still starts.
- [ ] No 32-bit visual (plain Xvfb): frames and bar are opaque, not invisible.
- [ ] No compositor: transparency is pre-blended; nothing depends on a running
      compositor.

## 5. Frame pipeline checks

These target the damage, SHM and animation work specifically.

### No black surfaces

- [ ] On startup the bar is painted, even though the dock window briefly covers
      it (the smoke test asserts this).
- [ ] Open the launcher, drag a window over it, then move the window away: the
      launcher is intact (Expose re-uploads the cached raster).
- [ ] Run `xrefresh` (or `xrefresh -display :90`): every surface is repainted
      and none is left black. This forces Expose on the bar, menus and frames
      without needing another window to cover them.
- [ ] Minimize and restore a window over the bar/menu; no part of the chrome
      stays black or stale.
- [ ] Switch workspaces with the launcher or calendar open; they close or
      repaint correctly.

### Partial repaint correctness

- [ ] Hover across launcher rows: exactly one row changes; no stale highlight,
      no missing pixels at row boundaries.
- [ ] Scroll the launcher list quickly up and down: no duplicate rows, no
      missing rows, and the scrollbar thumb stays in step. Compare a capture
      against a full-upload build or against a freshly opened menu at the same
      scroll offset if you suspect a stale SHM image.
- [ ] Hover across bar items: only the old and new pill areas change.
- [ ] Let the clock tick: only the clock text area changes, and the rest of the
      bar is byte-identical.
- [ ] Run a maximize pulse: the ring moves and the old ring is erased on every
      frame (no trail).
- [ ] Resize a decorated window quickly: the title strip and edges follow the
      new width without tearing or a one-frame-old strip.

### Refresh pacing

- [ ] The startup log's `output` line reports the refresh the monitor is
      actually running (`refresh_hz=`). Xvfb has no usable mode timings and
      must report the 60 Hz fallback.
- [ ] On a 120/144 Hz display, a maximize pulse, close ghost and launcher
      click flash update at that refresh, not at 60 Hz. A 240 fps capture (or a
      frame counter) distinguishes the two; `MAVERICK_FRAME_MS=16.666` caps the
      same animation at 60 Hz for comparison.
- [ ] With two outputs of different refresh, animate a window on the faster
      output: the slow output's bar must not cap it. Move the window to the
      slow output and confirm it is paced there instead.
- [ ] Resize a window on a high-refresh output and confirm the geometry steps
      follow that output's cadence, not a fixed 16 ms.
- [ ] `MAVERICK_FRAME_MS=8.333` changes the pacing (a bar flash should produce
      roughly twice the distinct frames of the default 60 Hz Xvfb run).
- [ ] The unit tests cover mode refresh derivation (`dot_clock`, `htotal`,
      `vtotal`) and the 60 Hz fallback for zero or absurd timings.

### Upload accounting

Run with:

```sh
MAVERICK_FRAME_STATS=1 ./target/release/maverick --log maverick=info
```

Once a second it logs:

```text
image uploads uploads=12 pixels=18342
```

The counters are cumulative. Useful checks:

- Idle with only the clock: one small upload per second, a few hundred to a few
  thousand pixels; not the whole bar.
- Hovering one launcher row: one or two small rectangles, not the full menu.
- Opening a menu or resizing a frame: one full upload for that surface, then
  small ones.
- A bar hover must not upload the menu, and a menu hover must not upload the
  bar.

If `pixels` jumps by the full surface on every pointer event, the damage
baseline is being lost or the 60% full-upload cutoff is misbehaving.

### SHM parity

```sh
MAVERICK_NO_SHM=1 MAVERICK_FRAME_STATS=1 ./target/release/maverick --log maverick=debug
```

- [ ] The debug log says `using MIT-SHM for image uploads` on the default run.
- [ ] `xdpyinfo -ext MIT-SHM` reports the extension on the test server.
- [ ] With `MAVERICK_NO_SHM=1` the log never mentions SHM and all visuals are
      identical.
- [ ] A missing extension falls back silently; a failing SHM request logs
      `SHM upload failed; using PutImage` and keeps painting. The first request
      is checked once; later ones are asynchronous.

## 6. Performance

### The existing harness

```sh
tests/bench-session.sh [display] [runs] [resolution] [scale]
# e.g.
tests/bench-session.sh :98 5 1920x1080 1
tests/bench-session.sh :98 3 3840x2160 2.5
```

It reports startup, map latency, launcher open, idle RSS/PSS, drag CPU and
presented FPS, resize, and maximize/restore. The method and current numbers are
in [`PERFORMANCE.md`](PERFORMANCE.md).

Compare runs on the same host, at the same resolution/scale, with the same
config. Do not compare an Xvfb run to a real Xorg run, or a run with a
compositor to one without.

### Measuring the interaction paths by hand

Wall time is too noisy on Xvfb; use the WM's own `schedstat` runtime and the
upload counters.

```sh
wake_cpu_ns() { awk '{print $1}' "/proc/$WM_PID/schedstat"; }
```

Scenarios used for the bar/damage and decoration numbers:

- **Launcher open**: `alt+d` until `maverick launcher` is mapped; median of 5.
- **Menu navigation**: open the launcher, press Down 30 times and Up 30 times
  (or move over rows); measure CPU and the `uploads`/`pixels` delta.
- **Bar switches**: `alt+2` and `alt+1`, ten times each; measure CPU and the
  upload delta.
- **Pulse**: maximize both axes with EWMH, wait for the pulse, restore;
  measure one full cycle.
- **Hover**: sweep the pointer across the title buttons or dock items; measure
  one sweep.

Take the median of at least three runs and interleave the two binaries. A/B
comparisons need the same config, scale and display; build the baseline commit
in a separate worktree so both binaries are release builds.

```sh
git worktree add /tmp/maverick-baseline 2268e1b
cargo build --release --manifest-path /tmp/maverick-baseline/Cargo.toml
```

The upload counters live in `src/x11.rs` (`put_rgba_region`) and the
`MAVERICK_FRAME_STATS` log is in `src/wm.rs`. A baseline without them can still
be compared for CPU, latency and RSS; the pixel columns need the counters in
both trees.

### Memory

Read RSS and PSS from the live process, not from `ps`:

```sh
awk '/^Rss:/{print $2}' /proc/$WM_PID/smaps_rollup
awk '/^Pss:/{print $2}' /proc/$WM_PID/smaps_rollup
```

Measure:

- idle after 5 s with 1 client,
- idle with 12 clients (title-strip baselines are evicted after 1 s of quiet;
  this is where a regression shows),
- with the launcher open (menu raster + cascade caches),
- after opening and closing the launcher 20 times (should return to the idle
  level).

A few hundred KiB of growth with more windows is expected from the glyph and
theme caches. Tens of MiB, or growth on every open/close cycle, is not.

### Pixel-identical animation regression

When changing decoration or animation drawing, capture before and after and
compare:

```sh
# with the WM running and a client focused
xwd -root -silent -out /tmp/frame-static.xwd
# hover a title button, capture again
xwd -root -silent -out /tmp/frame-hover.xwd
# start a maximize pulse and capture during it
xwd -root -silent -out /tmp/frame-pulse.xwd
```

Convert to PNG if you like, then diff with the bar area and the client-drawn
content masked out. The bar clock ticks and the client may draw a clock face;
those are not decoration regressions. The pulse frame must differ from the
static frame (the ring exists) and match the old build's pulse frame.

## 7. Release checklist

Before calling a change done:

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --workspace --all-targets -- -D warnings`
- [ ] `cargo test --workspace`
- [ ] `cargo build --release --locked`
- [ ] `./tests/xvfb-session.sh`
- [ ] Manual pass over the sections touched by the change (bar, launcher,
      decor, popups, scaling).
- [ ] If rendering/upload code changed: `MAVERICK_FRAME_STATS=1` sanity check,
      `MAVERICK_NO_SHM=1` parity, launcher wheel scroll and scrollbar drag.
- [ ] If resize code changed: corner and edge drags, a fast out-and-back drag,
      final client size, and scale 2.
- [ ] If animation code changed: pulse/hover visual pass, the pixel-identical
      comparison, and refresh pacing at 60 Hz and a higher-refresh output (or
      via `MAVERICK_FRAME_MS`).
- [ ] If window management changed: two-client focus, move, resize, maximize,
      close, workspace switch.
- [ ] README/PERFORMANCE updated if behaviour, defaults or measured numbers
      changed.

## Troubleshooting

- **Bar is black in Xvfb but fine elsewhere**: the dock window covers the bar
  at startup and the damage baseline was not invalidated on `Expose`. Run the
  bar pixel check in `tests/xvfb-session.sh`.
- **Text is tiny or huge**: Xvfb defaults to 75 DPI. Pass `-dpi 96` (or 192) and
  set `[display] scale` explicitly in the config; do not rely on automatic
  scale from an 800 px framebuffer.
- **`xdotool windowstate` only applies one axis**: it accepts one state per
  invocation. Call it once for `maximized_vert` and once for `maximized_horz`.
  Target `xdotool getactivewindow`, not `search --name`: Electron apps often
  have a hidden 10x10 helper window whose name matches and which ignores
  `_NET_WM_STATE`.
- **Screenshot diffs always show the clock**: mask the bar and any client-drawn
  clock/hands before comparing.
- **`perf` is unavailable or restricted**: use `schedstat` for CPU; it is exact
  for a single-threaded process and needs no privileges.
- **Config changes are ignored**: `XDG_CONFIG_HOME` is set to something else in
  your shell. Set it explicitly for the test session.
- **Themes are missing when running a build from `target`**: run the binary
  from the repository root, or install the themes under an XDG data directory.
- **Testing with a compositor and without one gives different results**: claim
  only what you tested. Maverick is designed for the no-compositor case; a
  compositor changes what the server keeps and when `Expose` arrives.
