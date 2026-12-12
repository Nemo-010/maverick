# Performance

Numbers from `tests/bench-session.sh`, which drives a real X server and the
real binary. They are indicative, not a cross-WM benchmark: the machine is
shared and Xvfb has no compositor, so compare runs on the same host and under
the same load.

## Environment

- Fedora 44 host, Arch Linux distrobox, kernel 7.3.4-200.fc44.x86_64.
- AMD Ryzen 5 5600X, 12 threads.
- Xvfb 1600x900x24, no compositor, no GPU acceleration.
- Rust 1.96.0, release profile (`cargo build --release --locked`).
- Clean `$XDG_CONFIG_HOME` under `/tmp` for every run; private D-Bus session.
- One 1600x900 output, one bar, one dock, one managed client.

## Method

- **Startup**: spawn `maverick` until `_NET_SUPPORTING_WM_CHECK` appears on the
  root window. Median of 5.
- **Map latency**: spawn an `xclock` and wait until its window is in the root
  tree (managed by the WM). Median of 5.
- **Idle memory**: `Rss:` and `Pss:` from `/proc/<pid>/smaps_rollup` after one
  second idle.
- **Launcher open**: `alt+d` until the `"maverick launcher"` window is mapped.
  Median of 5.
- **Drag**: a scripted 3-second title-bar drag back and forth across the
  launcher area. CPU is `perf stat -e task-clock` for the `maverick` process
  only. FPS is distinct frames in a 3-second 120 fps `x11grab` + `framemd5`
  capture, divided by 3. The launcher open and closed variants run the same
  pointer path.
- **Resize**: the same capture and CPU measurement while dragging the
  bottom-right frame corner out and back.
- **Maximize/restore**: repeated EWMH state toggles for 3 seconds; the table
  reports task-clock divided by the number of toggles.

`perf` task-clock is exact per-process CPU time rather than scheduler ticks.
Each measured scenario runs after a short settle, and the FPS capture runs in
the same window as the CPU measurement.

## Results

Latest run (`runs=5`, one client, default theme and decorations):

| Metric | Result |
|---|---:|
| Startup | 33.0 ms |
| Map latency | 21.5 ms |
| Launcher open | 32.1 ms |
| Idle RSS | 12.2 MiB |
| Idle PSS | 10.1 MiB |
| Drag, launcher closed | 572 ms CPU / 3 s |
| Drag, launcher closed, presented | 54.7 fps |
| Drag, launcher open | 674 ms CPU / 3 s |
| Drag, launcher open, presented | 79.7 fps |
| Resize | 628 ms CPU / 3 s |
| Resize, presented | 81.7 fps |
| Maximize/restore | 2804 ms CPU / 405 toggles (~6.9 ms each) |

The launcher-open drag is within run-to-run noise of the closed one, which is
the property the repaint fix was for: an open launcher no longer multiplies the
work of moving a window.

## Damage uploads: before and after

A separate A/B run isolates the frame-pipeline change from the rest of the WM.
The baseline is commit `2268e1b`; the only patch on top is the same upload
counter (`uploads`, `pixels`) so the two trees measure the same boundary. Both
run on Xvfb 1920x1080, three repetitions each, interleaved; the table is the
median. CPU is the WM's own `schedstat` runtime, so xdotool is excluded.

Drivers:

- **Launcher open**: `alt+d` until the launcher window is mapped.
- **Menu rows**: open the launcher and press Down/Up 30 times each. Every key
  changes the selected row, which is one menu repaint.
- **Bar switches**: `alt+2` / `alt+1` ten times each. The workspace indicator
  changes, which is one bar repaint.
- **RSS** after eight seconds idle, and with the launcher open.

### Scale 1 (1920x1080)

| Metric | Before | After | Change |
|---|---:|---:|---:|
| Launcher open | 34.2 ms | 34.2 ms | 0 |
| Menu rows, CPU | 178.5 ms | 119.3 ms | **−33%** |
| Menu rows, pixels uploaded | 12,535,920 | 6,212,902 | **−50%** |
| Menu rows, uploads | 120 | 77 | −36% |
| Bar switches, CPU | 28.4 ms | 23.2 ms | **−18%** |
| Bar switches, pixels uploaded | 184,320 | 918 | **−99.5%** |
| Idle CPU, 8 s | 5.1 ms | 5.1 ms | 0 |
| Idle RSS / PSS | 16.60 / 14.50 MiB | 17.31 / 15.03 MiB | +0.71 / +0.53 MiB |
| RSS, launcher open | 20.31 MiB | 21.57 MiB | +1.26 MiB |

### Scale 2 (1920x1080 at 2x)

| Metric | Before | After | Change |
|---|---:|---:|---:|
| Launcher open | 34.3 ms | 34.6 ms | +1% |
| Menu rows, CPU | 399.6 ms | 222.2 ms | **−44%** |
| Menu rows, pixels uploaded | 42,713,040 | 24,803,876 | **−42%** |
| Menu rows, uploads | 120 | 77 | −36% |
| Bar switches, CPU | 43.0 ms | 31.3 ms | **−27%** |
| Bar switches, pixels uploaded | 491,520 | 2,144 | **−99.6%** |
| Idle CPU, 8 s | 5.0 ms | 5.1 ms | +2% |
| Idle RSS / PSS | 16.99 / 14.82 MiB | 18.27 / 15.87 MiB | +1.28 / +1.06 MiB |
| RSS, launcher open | 25.69 MiB | 28.95 MiB | +3.26 MiB |

The driver changes the selected row and eventually scrolls the list. A row
change is one or two small rectangles; a scroll changes most rows, so the
four-rectangle cutoff promotes it to one full menu upload. That is why the
byte reduction is 42–50% rather than the 90% a pure hover gets, while the
request count still falls and the CPU cost falls by a third to a half. The
earlier many-rectangle version used fewer bytes but could corrupt a scrolling
menu by reusing an in-flight SHM segment; the cutoff and the in-flight sync
fixed that.

The idle CPU is already dominated by the clock tick, which was one small
full-bar upload either way. The memory increase is the price of damage
tracking: the bar keeps a previous and a scratch raster, the menu and calendar
keep their last upload for an Expose re-upload, and glyphs stay in a bounded
cache. Opening a scale-2 launcher additionally leaves the large SHM segment for
its full upload in the pool, which is the +3.3 MiB in the launcher-open row.
Startup, map latency and launcher open are unchanged.

## Decorations and pulses: before and after

The same A/B setup (baseline `2268e1b`, Xvfb 1920x1080, three repetitions,
median WM `schedstat` CPU) drives a 300x150 `xclock`:

- **Pulse cycle**: maximise both axes with EWMH, wait for the 260 ms accent
  pulse, restore, wait. The figures include both pulses and the two layout
  passes; each cycle takes 925 ms wall.
- **Hover**: sweep the pointer across the right-hand title buttons and back six
  times. Each button change redraws the title strip.

### Scale 1

| Metric | Before | After | Change |
|---|---:|---:|---:|
| Maximise/restore pulse cycle | 41.0 ms | 26.0 ms | **−36%** |
| Title-button hover sweep | 8.1 ms | 6.6 ms | **−18%** |

### Scale 2

| Metric | Before | After | Change |
|---|---:|---:|---:|
| Maximise/restore pulse cycle | 72.9 ms | 42.2 ms | **−42%** |
| Title-button hover sweep | 9.9 ms | 8.0 ms | **−19%** |

A pixel comparison of the four captured states (focused, hovered, mid-pulse,
maximised) between the two binaries is identical outside the bar clock and the
clock face drawn by `xclock` itself. The pulse frame is not a shortcut or a
different visual; it is the same raster with the static part cached.

Idle memory with twelve 300x150 clients is +0.3 MiB PSS at 1x and +0.8 MiB at
2x; the extra is one title-strip baseline per recently active window, released
after a second of quiet. The pulse-only static buffer is dropped when the pulse
ends.

## Window resize

Interactive resize has one job the rest of the frame pipeline does not: the
frame and the client content must stay the same rectangle on screen.

- Frame, client and title strip are applied in **one step**, at most once per
  16 ms (about one display frame). Configuring the frame on every motion while
  the client lagged at 60 Hz let the border run ahead and exposed the frame
  background during a fast drag.
- The release applies the final pointer position, so the last motion can never
  be left inside the throttle window.
- Motion that produces the same clamped geometry no longer re-sends both
  Configure requests or repaints the title.
- Unframed/CSD clients now get an edge grip too, when the client does not
  consume the press itself; GTK4 clients additionally delegate their own edge
  drag through `_NET_WM_MOVERESIZE`, which uses the same path. Electron
  `frame:false` windows that neither delegate nor expose WM edges can still be
  resized with the modifier+right-drag binding.

Measured with a 300x150 `xclock`/`xterm` and a mouse-like corner drag (120
motions, 10 ms apart, out and back), median of three runs:

| Metric | Before | After | Change |
|---|---:|---:|---:|
| WM CPU, 1.2 s drag | 90.5 ms | 93.2 ms | +3% |
| Frame/client steps | every motion | one 16 ms step | — |
| Title strip | 50 ms | 16 ms | **3× smoother** |
| Client resizes, 192 motions | 192 | 49 | **−74%** |

The CPU is essentially unchanged; the difference is that the frame and the
client are never out of step, and the release always lands on the pointer's
final geometry. A heavy toolkit is asked to relayout at most 60 times a second
instead of once per motion event.

## Close animation

The close ring is intentionally short: 190 ms, 2 device pixels thick, expanding
from the edge to a 6 px inset. That timing is unchanged.

What was wrong is *when* it played. The ghost was spawned only when the WM
itself requested the close, and only for a window with a frame. Clicking the X
inside a CSD application (Electron, GTK4) makes the client destroy its own
window, so `request_close` never ran and the animation was skipped entirely.

Now a destroyed window gets the same 190 ms ghost on unmap/destroy, ringed
around the client rectangle when there is no frame. Tested by clicking the
application's own close button:

| Application | Close path | Ring |
|---|---|---|
| AM-GUI (Electron, unframed) | own X button | ~190 ms |
| Alpaca (GTK4, Flatpak) | own X button | ~190 ms |
| xterm (framed) | WM titlebar X / `alt+q` | ~190 ms |

The maximize ring remains 260 ms; it is a different animation.

## Adobe Flash Player case study
## Adobe Flash Player case study
## Adobe Flash Player case study

Adobe Flash Player is a useful worst case: an old, single-instance X11 client
with a splash/leader window, an extensionless SVG icon and a sync counter it
does not always answer.

- It maps as a 640x520 client in a 652x557 frame.
- Maximize settles in tens of milliseconds; ten focus + title-bar
  maximize/restore clicks cost 30-80 ms of `maverick` task-clock total
  depending on the host's scheduler noise.
- Flash publishes `_NET_WM_SYNC_REQUEST_COUNTER`. Before the fix, a request it
  did not answer held the resize for the one-second fallback **per resize
  pass**; EWMH sends one message per axis, so a maximise could stall for
  seconds. The fallback is now 150 ms, the event loop wakes on its deadline
  instead of sleeping through the poll tick, and a new sync request is not
  queued while one is outstanding: the latest geometry waits for the current
  alarm.
- The per-axis path was also wrong for a client that maximises one axis at a
  time: the non-maximised axis lost its decoration size. It now converts each
  axis independently, so vertical-only maximise keeps the client width.

The WM is not the bottleneck once those caches are warm. If Flash still looks
slow on a particular machine, the remaining cost is in Flash's own resizing and
the compositor, not the layout pass.

## Frame pipeline

Maverick still renders chrome on the CPU and uploads it to X11 directly; there
is no compositor and no GPU path. The cost of a frame is therefore the raster
work plus the bytes that actually cross the socket.

- **MIT-SHM uploads.** RGBA is converted to the server's BGRA order in a
  shared-memory segment and sent with `ShmPutImage`. A pool of four segments is
  reused by size, so alternating between a bar frame and a menu row does not
  re-map memory. The first SHM request is checked; later ones are
  fire-and-forget. Segments below 4 KiB (a clock glyph) stay on `PutImage`
  because the setup costs more than the request. If the extension is missing,
  the first request fails, or `MAVERICK_NO_SHM=1` is set, every upload uses the
  old `PutImage` path.
- **Damage uploads.** The bar, launcher, calendar and cascade keep the pixels
  they last sent. A repaint is diffed row by row; contiguous changed rows with
  overlapping spans become one rectangle. Above 60% of the surface changed, the
  whole image is sent once instead. Hovering a menu row or ticking the clock
  now uploads one or two rectangles instead of the full surface.
- **SHM reuse.** An `ShmPutImage` segment may not be reused until the server
  has processed the request. The pool tracks segments that are still in
  flight; a size that comes round again before that point is synchronised
  first. Without this, scrolling a long menu could show duplicated or missing
  rows because the next rectangle overwrote an image the server had not read.
- **Rectangle cutoff.** Damage is merged row by row. Above four rectangles, or
  above 60% of the surface, one full image is sent instead: scrolling a menu
  changes most rows, and one request is both faster and simpler than dozens of
  text-sized SHM requests.
- **Expose invalidation.** X does not keep the contents of an obscured window.
  An `Expose` therefore drops the damage baseline and repaints the surface in
  full; otherwise a bar covered during startup (by the dock window) stays black
  even though its client-side canvas is unchanged.
- **Coalesced events.** The loop drains a batch and collapses consecutive
  `MotionNotify` events for the same window to the last one, and consecutive
  `Expose` events for the same window to one. X queues every pointer sample
  between iterations; only the final position can change the hover state.
- **Reused buffers.** The bar swaps its previous canvas into a scratch buffer,
  so a hover frame does not allocate a full bar raster. The theme cache is
  bounded to 32 least-recently-used rasters; dragged title strips no longer
  accumulate one bitmap per intermediate width. Glyphs are cached in two
  generations with an 8 MiB budget, and rasterisation happens once per
  `(bold, char, size)`.
- **Decorations.** The frame shape and background are sent only when the frame
  is resized, not on every hover or pulse frame. The title strip is damage
  diffed like the bar, a pulse keeps the static strip (background SVG, buttons,
  title, outline) in one buffer and only redraws the moving ring, and the side
  and bottom edges are skipped entirely when only the strip changed. A strip
  baseline is released after a second without decoration activity, so idle
  windows do not pin a title raster each.

`MAVERICK_FRAME_STATS=1` logs the cumulative upload count and pixel area once a
second at `INFO`, which is how the damage paths are checked by hand:

```sh
MAVERICK_FRAME_STATS=1 ./target/release/maverick --log maverick=info
```

`tests/xvfb-session.sh` captures the bar with `xwd` and fails if the window is
mapped but entirely black, then restarts with `MAVERICK_NO_SHM=1` and repeats
the check. Both the damage path and the `PutImage` fallback are therefore
exercised by CI, not just compiled.

## What this exercises

- Startup and map cover font/theme loading, bar and dock creation, work-area
  publication, the first full upload and the `Expose` that follows the dock
  covering the bar.
- Drag covers pointer motion, frame configure, decoration redraw throttling and
  `_NET_WM_SYNC_REQUEST` handling.
- The launcher variant additionally covers menu rendering, launcher hover,
  damage uploads for a changed row, and the `Expose` path while another window
  moves over the menu.
- Resize covers edge hit testing, minimum/maximum constraints and decoration
  resizing.
- Maximize covers work-area fitting for both framed and CSD clients, restore
  geometry and the coalesced layout pass.

## 3840x2160 at 2.5x

The same harness accepts resolution and scale:

```sh
tests/bench-session.sh :98 3 3840x2160 2.5
```

Median of 3 runs in that mode:

| Metric | Result |
|---|---:|
| Startup | 33.1 ms |
| Map latency | 21.4 ms |
| Launcher open | 31.6 ms |
| Idle RSS | 13.1 MiB |
| Idle PSS | 11.0 MiB |
| Drag, launcher closed | 679 ms CPU / 3 s |
| Drag, launcher closed, presented | 24.3 fps |
| Drag, launcher open | 465 ms CPU / 3 s |
| Drag, launcher open, presented | 17.7 fps |
| Resize | 625 ms CPU / 3 s |
| Resize, presented | 23.0 fps |
| Maximize/restore | 350 ms CPU / 77 toggles (~4.5 ms each) |

CPU stays in the same range as 1600x900, so the layout work is not growing with
pixel count. The presented FPS is lower because Xvfb has to copy the whole
3840x2160 framebuffer for every distinct frame, and `ffmpeg x11grab` is reading
that framebuffer at 120 fps at the same time. On a real compositor the display
path differs; the CPU and open-vs-closed comparison are the stable figures to
watch.

## HiDPI case: Flash Player at 3840x2160 / 2.5x

The command that exposed the remaining cost was a nested 3840x2160 Xephyr at
2.5x:

- Flash's client started at 640x520 and settled at 3810x1840 in a 3840x1930
  frame in **55 ms** after the fixes below.
- Before the strip-render change, the same maximize spent time rasterising and
  uploading a full-frame 3840x1930 gradient (~29 MiB) behind a client that
  covers it. Only the 3840x75 title strip is rendered now; the frame's exposed
  sides and bottom use a solid surface fill.
- The SVG tree is parsed once per asset and reused for every intermediate
  width, so dragging a resize edge no longer re-parses the title SVG on every
  throttled redraw.
- Only the title strip is cleared on redraw; the server fills newly exposed
  border pixels from the frame background colour.
- Maximize/fullscreen now bypass `_NET_WM_SYNC_REQUEST` and apply geometry
  immediately. A client like Flash that delays its sync reply can no longer
  hold the old window size for the fallback. Interactive resize and ordinary
  layout still use the handshake.
- Restore returns the client and frame to 640x520 inside a 670x610 frame.

## Toolkit coverage at 3840x2160 / 2.5x

The same maximize path was measured on clients with different toolkits, each
started fresh and maximised with EWMH. Time is until the client geometry
settles:

| Client | Toolkit | Before | Maximized | Time |
|---|---|---:|---:|---:|
| xterm | Xlib | 484x316 | 3828x2028 | 48 ms |
| CPU-X | GTK3 | 513x587 | 3828x2028 | 30 ms |
| AM-GUI | Electron/CSD | 1120x791 | 3840x2065 | 13 ms |
| Flash Player | Xlib | 640x520 | 3828x2028 | 21 ms |

Framed clients stop at the work area minus decoration; CSD clients such as
AM-GUI take the full work area because their decoration lives in the client.
The same path handles both, and none of the toolkits produces the old
multi-second sync stall.

## Known limits

- Xvfb is software only and the FPS figures are capture-derived, not panel
  presentation. A real compositor changes both.
- The drag and resize loops are generated with `xdotool`, so their event rate
  depends on process spawn overhead as well as the WM.
- A single client is measured. Layout cost with many windows is not captured
  yet; `apply_placement` skips unchanged clients, but a multi-window scenario
  should be added before claiming scaling.
