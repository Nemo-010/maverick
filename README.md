# maverick

An X11 stacking and tiling window manager, written in Rust directly against
[`x11rb`](https://github.com/psychon/x11rb). No toolkit, no Xlib, no xcb.

Status: **early**. It starts, manages windows, tiles and stacks, draws its own
decorations and an edge bar, and reads per-output scale. The target is a desktop
or laptop with a keyboard and a mouse/touchpad; touch-only tablets and phones
are explicitly out of scope for now. `docs/GAPS.md` is the honest list of what is
missing; read it before expecting a daily driver.

## What it is for

What it does differently from most window managers:

**It does not composite.** The compositor selection stays free, so the server
underneath keeps direct scanout, per-output variable refresh and HDR. A WM that
composites takes all three away. This one draws only its own windows.

**Scale is per output.** `DPI` from RandR is read per output (96 = 1x) and the
bar and decorations are rasterised at that scale. Same property the patched GTK
and Qt builds read, so the desktop chrome and the applications agree.

**The visual direction is a compact Maemo/MeeGo hybrid, with Metro's
discipline.** Flat surfaces, generous item spacing, rounded hover pills, a dense
edge bar and an icon-forward launcher are deliberate. The squircle geometry,
inner rim light and bar-attached popups take cues from Nokia N9/Maemo and MeeGo
Harmattan launcher artwork. Launcher icons are optional so the same layout can
stay purely typographic.

**The desktop chrome is resolution-independent.** Theme SVGs and text are
rasterised at the output's target scale. Application icons may be SVG, PNG or
client-published pixels; they are decoded and scaled for the dock rather than
used as the bar's fixed-resolution artwork.

**The system tray and the global menu bar speak D-Bus, and that dependency is
optional.** Tray icons come from `org.kde.StatusNotifierItem`, which is what GTK3,
Qt and Electron all publish. The menu bar comes from `org.gtk.Menus`, which is
what any `GtkApplication` publishes when it sets a menubar. Both are pure
protocol: no GTK, Qt, libdbus or other toolkit is linked, and `zbus` is pulled in
only by the two features that need it:

```toml
[features]
default = ["tray", "appmenu"]
tray = ["dep:zbus", "dep:futures-util", "dep:tokio"]
appmenu = ["dep:zbus"]
```

Build with `--no-default-features` and the binary has no D-Bus dependency at
all; the tray reports no items, the menu bar stays empty, and nothing else
changes.

**The global menu bar is real, not a mock.** The focused application's own
File / Edit / View hierarchy is read over `org.gtk.Menus` — the same path GNOME
Shell and Unity use — and its entries are invoked through `org.gtk.Actions`.
Nothing is guessed and no application is patched. `docs/GAPS.md` says exactly
which applications publish a menubar and which do not.

**The tray sleeps when nothing is happening.** One bus match rule delivers
change notifications, a name-owner watch drops the icons of a departing
application, and a 30-second timer is the safety net for implementations that do
not send any. Clicks arrive on the same channel, so the tray thread is idle
rather than polling. See `docs/DESIGN.md` for the two hosting modes, which are
how the same tray works both as the session's watcher and as a guest of GNOME's.

## Build

```sh
cargo build --release                      # with the D-Bus tray
cargo build --release --no-default-features  # without any D-Bus dependency
cargo test
```

## Run

```sh
maverick              # reads $XDG_CONFIG_HOME/maverick/config.toml
maverick --list-plugins
maverick --log maverick=debug
```

It refuses to start if another window manager owns the display, and says so.

## Configure

The user config is merged over the system config (`/etc/maverick/config.toml`,
shipped by distributions): tables are merged recursively and scalars or arrays
replace the system value, so a user file only overrides the keys it sets.

`examples/config.toml` is fully commented and every key is optional. The parts
worth knowing:

```toml
[general]
workspaces = 4
default_layout = "stacking"   # or "tiling"; super+space toggles a workspace

[layouts.tiling]               # tiling's own settings
default_orientation = "auto"  # horizontal, vertical or auto
inner_gap = 12                # gaps inner: between windows and at the edge
outer_gap = 0                 # gaps outer: added to inner_gap

[layouts.stacking]             # stacking's own settings
cascade_step = 0              # 0 behaves as 1px
clamp_to_work_area = false
margin = 6                    # clear space around free windows

[bar]
position = "top"              # top, bottom, left or right
height = 32                   # logical pixels
modules = ["start", "appmenu", "workspaces", "spacer", "dock", "spacer", "tray", "ethernet", "sound", "status", "caffeine", "clock"]

[bar.module_options.clock]
format = "%a %d %b %H:%M"     # any strftime format

[bar.module_options.launcher]
icons = true                  # application icons on launcher rows
# Search matches Latin and Cyrillic spellings of the same name, ignores
# Serbian diacritics, and accepts small typos such as "fierfox".

# `left`, `right`, `bottom`, or `top`; matching the bar's position puts the
# dock inside the bar instead of in a separate window.
[dock]
position = "top"
height = 64
icon_size = 46
pinned = ["foot", "thunar", "firefox"]

[decorations]
title_height = 34
side = 7
bottom = 7
corner_radius = 9
buttons = ["minimize", "maximize", "close", "pin"]
```

Modules are listed by name and drawn in that order. Removing a name removes the
module; `[plugins] disabled = [...]` turns one off without editing the order.
A `spacer` is a flexible gap: one right-aligns what follows it, and two put the
group between them in the exact centre of the bar. The bar can sit on any edge:
`top`, `bottom`, `left` or `right`. A left/right bar is a vertical column; its
text is rotated so it stays readable without widening the bar. When the dock's
`position` matches the bar's, the `dock` module draws it inside the bar and no
separate dock window is created. Otherwise the dock keeps its own window:
`bottom` is a horizontal strip, and `left`/`right` are centred vertical
columns. A `top` dock requires a top bar so it can be drawn inside it. Each
surface reserves its thickness through `_NET_WM_STRUT_PARTIAL`, so maximized and
tiled windows stop at it.

Right-clicking a dock item opens its application actions and pin/close commands.
For apps with multiple windows, `Close Window...` opens an explicit thumbnail
picker outside the dock edge; thumbnails do not appear on ordinary hover. A
running item shows one to three squircles for its windows, then two squircles, a
plus, and a count badge for four or more. Pinning or unpinning from the dock
writes only `[dock] pinned` back to the user's `config.toml`; comments and the
rest of the file are left untouched.

The clock's `format` is passed to `strftime`; `%a %d %b %H:%M` gives the local
weekday, date and time.

Unknown keys are a startup error, so a typo names itself instead of quietly
doing nothing.

### Default keys

The tiling keys follow the i3 configuration they were modelled on.

| keys | action |
|---|---|
| `super+Return` | spawn `foot` |
| `super+d` | launcher |
| `super+q` | close focused window |
| `super+alt+l` | lock the screen |
| `super+alt+r` | reload config |
| `super+h/j/k/l` or arrow keys | focus the window in that direction (tree order, as i3 walks it) |
| `super+shift+h/j/k/l` or arrows | move the focused container within the split tree; a floating window moves by pixels |
| `super+ctrl+h/j/k/l` or arrows | resize the focused container (15% of its split when tiled; 100 px when floating) |
| `super+1` … `super+0` | workspace 1 … 10 (up to `[general] workspaces`, default 4) |
| `super+shift+1` … `super+0` | move the focused window to workspace 1 … 10 |
| `super+r` | cycle the container layout: splith → tabbed → splitv |
| `super+shift+r` | the reverse: splitv → splith → tabbed |
| `super+z` | toggle the split direction (splith ↔ splitv) |
| `super+shift+space` | float the focused window centred at 708×385; toggle back to tiling (in stacking mode, where windows are already free, it just resizes and centres the focused window) |
| `super+alt+space` | toggle floating without changing the size |
| `super+space` | toggle the workspace between stacking (default) and tiling |
| `super+x` / `super+shift+x` | show / park the scratchpad window |
| `super+shift+f` or `super+f` | fullscreen; covers the bar and dock until toggled off |
| `super` + right-drag | resize the window under the pointer from its nearest corner |

`super` is `general.mod_key`, so the whole table moves to another modifier with
one config line.

Defining **any** `[[keys]]` entry replaces this table entirely rather than adding
to it. That is one line in `grab_keys`, and it is the reason the whole default
set is a table in `config.rs` instead of being spread through the WM: there is
exactly one place to copy from when customising.

## Theme

Vector only. A theme directory holds SVG assets and a `theme.toml` that
describes the whole look: a palette, the sizes and proportions of every surface,
and the timings of every animation. Nothing about the look is fixed in the
drawing code, and the built-in values are the shipped theme, so a configuration
that says nothing renders exactly like one that writes every default out. Point
`[theme] name` at a directory with the same asset names to replace the theme.

[`docs/THEME.md`](docs/THEME.md) is the full map: every painted surface, every
colour, every size and every animation, with the defaults. In short:

- **Colours** are `#rrggbb` or `#rrggbbaa`. The palette keys are
  `bar_background`, `bar_foreground`, `menu_background`, `menu_foreground`,
  `accent`, `border`, `hover_background`, `indicator`, `indicator_inactive`,
  `selection` and `background_opacity`, plus the secondary text and rim colours
  that derive from them when a theme omits them, so an older theme keeps
  working. Values come from the theme's `[colors]`, overridden by the user's
  `[theme]`.
- **Surfaces** can be painted with a colour, a gradient or an SVG from the theme
  directory: `hover = { from = "#4c9aff", to = "#2a6fd0", angle = 90 }`, or
  `placeholder = { asset = "placeholder" }`. An asset is rasterised to the
  element's own box, so one SVG is correct at any size. `[theme.paint]` sets
  them for the bar, the menus, the title strips, the hover pill, the selection
  pill, the placeholder tile, today's date, the indicators, the scrollbar, the
  title buttons, the start logo and the pin.
- **Shape** is one curve plus a radius per surface. `roundness` is the
  superellipse exponent every rounded corner is drawn *and* clipped with,
  `[metrics.radii]` gives the bar, the launcher, the calendar, cascade levels,
  the window picker and window frames independent radii (an absent one follows
  `[decorations] corner_radius`, so an existing configuration looks unchanged),
  and `icon_radius` cuts a corner into application icons — launcher rows, dock
  and tray items — without touching symbolic glyphs.
- **Sizes** are logical pixels multiplied by the output scale, grouped under
  `[metrics.bar]`, `[metrics.launcher]`, `[metrics.calendar]`, `[metrics.popup]`,
  `[metrics.dock]`, `[metrics.frame]`, `[metrics.placeholder]` and
  `[metrics.thumbnail]`. The user's `[theme.metrics]` overrides individual keys.
- **Animations** are the press pulse plus the open, close, maximise and focus
  rings, each with its own duration, thickness and fade, under
  `[theme.animation]` / the theme's `[animation]`.

Unknown keys are rejected everywhere, so a misspelt metric is an error rather
than a setting that does nothing.

Shapes and geometry belong to the SVGs; colours a user may want to change belong
to the palette. Assets keep valid default colours so they also render in a
browser or editor. At draw time Maverick injects palette rules for elements
carrying classes such as `mv-fill-accent`, `mv-fill-bar-bg`,
`mv-fill-bar-fg`, `mv-stroke-bar-fg`, `mv-fill-menu-bg`, `mv-fill-menu-fg`,
`mv-fill-hover`, `mv-fill-indicator`, `mv-fill-indicator-inactive`,
`mv-fill-selection`, and `mv-fill-border`. A theme that wants its own artwork
can use those classes or,
for compatibility, token placeholders such as `fill="{{accent}}"`; a palette
override recolours either form without editing the artwork.

Translucency is drawn by the WM only when a compositor owns `_NET_WM_CM_S0`.
Without one, translucent colours are flattened to opaque: an alpha channel with
nothing behind it shows framebuffer garbage.

**Blur is the compositor's job.** This WM makes its surfaces translucent; what
blurs them is whatever compositor is running underneath.

## Wallpaper

The background is built in, not a plugin: it is drawn into the root pixmap and
swapped when the workspace changes. Configuration lives under `[wallpaper]`,
with `image`, `color` or a two-colour `gradient`, and GNOME's placement names:

| `scaling` | behaviour |
|---|---|
| `none` | native pixels, top-left, no scaling |
| `scaled` | fit inside the output, preserving aspect ratio |
| `stretched` | fill the output, ignoring aspect ratio |
| `zoom` | cover the output, preserving aspect ratio and cropping |
| `centered` | native pixels centred |
| `spanned` | one image across the union of all outputs |
| `mosaic` | tile the image at its native size |

Images are PNG, JPEG or WebP. `scaling_range` is `all` (one scaling for every wallpaper) or `per-wallpaper`
(each override can name its own). Overrides are keyed by RandR output name and
by 1-based workspace number; `[wallpaper.workspace_outputs."2"."DP-1"]` is the
most specific. `primary` is accepted as an output key for the primary monitor.
Workspace changes re-render the background; output changes and config reload
do too.

The greeter reads `[wallpaper]` from `/etc/maverick/config.toml` (or a
standalone `/etc/maverick/wallpaper.toml`). The lock screen runs as the logged-in
user, so it reads the user's `~/.config/maverick/config.toml` and falls back to
the system file. Both have one surface, so only the base `image`, `color`,
`gradient` and `scaling` apply; per-output and per-workspace overrides are
ignored.

Either screen can use a different background without changing the WM:

```toml
[login.wallpaper]
image = "/usr/share/backgrounds/login.jpg"

[lock.wallpaper]
image = "/home/user/Pictures/lock.jpg"
scaling = "zoom"
```

Only the fields present in an override are replaced; everything else still
comes from `[wallpaper]`. Set `MAVERICK_WALLPAPER_CONFIG` to preview another
file in Xephyr. Without a wallpaper source both keep the theme/menu background.

## Documentation

* [`docs/DESIGN.md`](docs/DESIGN.md) — architecture and the reasoning behind it
* [`docs/GAPS.md`](docs/GAPS.md) — what is not implemented, and why
* [`PERFORMANCE.md`](PERFORMANCE.md) — what it costs, measured, and the method
* [`TESTING.md`](TESTING.md) — how to run the tests and the manual pass, and what to check
* [`examples/config.toml`](examples/config.toml) — every key, commented

## What is in the box

| | |
|---|---|
| tiling | i3-style split tree per workspace: new windows open beside the focused one, splith/splitv/tabbed/stacked containers, focus/move/resize keys, floating toggle, scratchpad, move-to-workspace; `super+space` toggles a workspace between stacking (the default) and tiling |
| edge bar | top, bottom, left or right, one per output at that output's own scale; the clock opens a month calendar |
| wallpaper | per output and per workspace, with image, gradient or solid colour; separate login/lock overrides |
| lock screen | PAM-authenticated X11 lock with the same theme and wallpaper |
| power | idle lock, DPMS, lid/battery suspend, brightness, lock-before-sleep |
| dock | per output, dynamic length, hidden when empty; folds into a bar on the same edge or has its own `left`/`right`/`bottom` window; app actions, pin/close menus, explicit multi-window thumbnail picker, and window-count indicators |
| decorations | SVG titlebar, rounded corners, far-left always-on-top pin, configurable height and buttons |
| per-output scale | RandR `DPI` (96 = 1x), falling back to XSettings, X resources, `GDK_SCALE`, the screen DPI, then 1x |
| status icons | Wi-Fi and Bluetooth; left click switches the radio off or on, right click opens the panel describing it |
| ethernet | left click brings the cable up or down, right click opens the wired panel |
| sound | default sink volume and mute; left click mutes or unmutes, right click opens the panel with a slider per output and per application, plus each application's icon |
| caffeine | keeps the X screen saver and DPMS awake until toggled off |
| system tray | optional StatusNotifierItem and XEmbed; the SNI host joins an existing shell watcher in nested sessions, reads private icon theme paths, and draws DBusMenu context menus |
| global menu bar | the focused application's own menus, over `org.gtk.Menus`, optional |
| resize sync | `_NET_WM_SYNC_REQUEST`, so resizing does not tear |
| EWMH | client lists, active window, desktops, workarea, struts, fullscreen |

The session test in CI starts Xvfb, runs the WM against it, and asserts that it
owns the display, maps its surfaces, reserves stride in `_NET_WORKAREA`, and
reparents a client into a frame with `WM_STATE` and `_NET_FRAME_EXTENTS` set.
The performance harness is `tests/bench-session.sh`; its methodology and latest
numbers are in [`PERFORMANCE.md`](PERFORMANCE.md). The full testing checklist,
including the frame-damage and animation checks, is in
[`TESTING.md`](TESTING.md).

## Licence

MIT.
