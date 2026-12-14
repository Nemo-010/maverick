# Design

## What this is

A stacking and tiling X11 window manager written directly against `x11rb`.
There is no toolkit: the protocol connection, the event loop, the decoration
rendering, the bar and the launcher are all this program.

The design is driven by three constraints taken from the rest of the desktop it
is meant to sit in:

1. **The server composites, the WM does not.** A window manager that also
   composites (`_NET_WM_CM_S0`) forces every client through its own pass and
   takes away direct scanout, per-output variable refresh and HDR from the
   server underneath. This WM never claims the compositor selection. It draws
   only its own surfaces: the bar, the launcher, and window decorations.
2. **Scale is read per output, not guessed.** The RandR output property `DPI`
   (96 = 1x) is the convention shared by the phoenix, XLibre and yserver
   servers and by the patched GTK and Qt builds. The WM reads the same property,
   so a bar, a decoration and a client agree on what 1x means.
3. **The desktop chrome is resolution-independent.** Theme SVGs are rasterised
   at the target size and scale, and text is rasterised the same way. App and
   tray icons can be PNG or client-published pixels; they are decoded and scaled
   separately from the vector theme artwork.

## Visual direction

The intended look is a compact hybrid of MeeGo and Metro: flat surfaces, a
dense edge bar, generous spacing between items, rounded hover pills, and a
launcher that can put application icons on the left of each row. This is a
design goal, not an accident of the implementation. Launcher icons have a
config switch (`[bar.module_options.launcher] icons`) because the typographic
version is a valid variant of the same direction.

## Repository map

```
src/
  main.rs       argument parsing, logging, startup
  config.rs     the TOML schema, with defaults and unknown-key rejection
  plugins.rs    the catalogue the config is validated against

  x11.rs        connection, atoms, per-output DPI, ARGB visual, keymap
  x11/atoms.rs  every interned atom, generated from one table
  scale.rs      the per-output DPI table and its fallback chain
  sync.rs       the _NET_WM_SYNC_REQUEST handshake

  wm.rs         policy: manage/unmanage, focus, stacking, EWMH, keys, events
  client.rs     a managed window: kind, hints, state, title
  layout.rs     stacking and tiling arrangement, one function each
  decor.rs      decoration metrics and frame rendering

  theme.rs      re-exports the shared theme module
  text.rs       re-exports the shared text module
  wallpaper.rs  root background: per-output/workspace resolution and swap

  bar.rs        the bar window, its modules, and the launcher
  popup.rs      the shared cascade for application and context menus
  dock.rs       the dock, on its own edge or folded into a bar
  icons.rs      icon lookup: theme directories and _NET_WM_ICON

  desktop.rs    .desktop parsing, search, and Exec quoting
  search.rs     launcher matching across scripts and small typos
  translit.rs   Latin <-> Cyrillic transliteration and diacritic folding
  spawn.rs      launching a client pinned to the display we manage
  caffeine.rs   keeping the screen saver and DPMS away

  appmenu.rs    the focused application's menu bar, over org.gtk.Menus
  appmenu/dbus.rs  the org.gtk.Menus client
  appmenu/off.rs   the stub for a build without D-Bus
  tray.rs       the tray's types, and which backend is compiled
  tray/sni.rs   the StatusNotifierItem watcher and DBusMenu reader
  tray/off.rs   the stub for a build without D-Bus
  xembed.rs     the older XEmbed tray manager

maverick-ui/    shared theme, metrics, text, raster and wallpaper primitives
maverick-login/ greetd greeter and its greetd/xsession packaging
maverick-lockscreen/ PAM-authenticated X11 lock screen
maverick-power-management/ idle lock, DPMS, battery, lid and suspend policy
themes/         the default SVG assets, palette, sizes and timings
examples/       a commented configuration
tests/          the Xvfb session, theming check and performance harness
```

Every `*/off.rs` exists so that both builds compile the same callers. The
types those callers see are declared once in the parent module, never twice,
because two hand-maintained copies of a struct are two chances to break one
build while the other still passes.

### Coordinate model

The WM keeps two coordinate spaces and never mixes them:

* **logical**: what the config says (`title_height = 30`, `inner_gap = 6`).
* **device**: what the server sees, `logical * scale`.

`DecorMetrics::scaled` and `scaled_height` are the only places the multiply
happens. A decoration is rasterised at device size, a layout is computed in
device pixels, and a module measures itself in device pixels.

### Frames

`manage` reparents the client into a frame window, sets `_NET_FRAME_EXTENTS` so
clients can position shadows and popups, and records `WM_STATE`. The frame is a
real window with an alpha channel when the server has a 32-bit visual. The
client is offset inside it by the decoration metrics.

`unmanage` reverses this exactly, including reparenting back to the root before
destroying the frame; doing it in the other order leaves the client inside a
destroyed window.

A `ConfigureRequest` from a framed client is answered with the decoration
offset, not with the root coordinates in the request: once reparented, the
client's position inside the frame belongs to the decoration. Size changes are
honoured and the frame follows through `ConfigureNotify`. Applying the root
coordinates verbatim put clients that reposition themselves — Adobe Flash
Player is one — at `0,0` inside their frame, hiding the title bar under the
client.

The reparent itself happens at the decoration offset for the same reason, and
`_NET_WM_SYNC_REQUEST` has a one-second fallback: a client that never answers
the handshake is resized anyway rather than keeping a stale geometry. That is
what keeps dialogs whose client is slow to acknowledge from covering their own
title bar.

A title-bar drag takes an active pointer grab and suspends
focus-follows-mouse until the button is released. Without the grab the cursor
can outrun the frame, motion and release land on the window underneath, and the
window being moved can end up below the one it was dragged across. Release
re-focuses and raises the moved window.

A client-side-decorated window has no frame to press, so the same grab is
available through `_NET_WM_MOVERESIZE`: direction 8 moves, directions 0–7
resize. A modifier + right button is also grabbed on the root, which is the only
way to reach an edge when the press lands on a client's child window; the drag
resizes from the corner nearest the pointer. Size requests are clamped to the
work area, so a HiDPI-aware client that multiplies a stale saved geometry by its
scale cannot create a window larger than the screen.

Starting or ending a grab also makes the server emit enter and leave events with
a `NotifyGrab`/`NotifyUngrab` mode. Those are not the user moving the pointer,
so focus-follows-mouse ignores them. Otherwise an ungrab with the cursor over
the window underneath hands focus back to it and raises it over the window that
was just moved.

## Window arrangement

Tiling mode is an i3-style split tree (`src/tiling.rs`), one per workspace. A
leaf is a window; every internal node is a container that either lays its
children out along an axis (`splith` left-to-right, `splitv` top-to-bottom) or
shows one child at a time behind a title strip (`tabbed`, `stacked`). The tree
is plain data with plain operations, so where a window lands and what a key does
to it are unit-tested without a display.

* **New windows** open beside the focused one, as a sibling directly after it
  in whichever container holds it. On an empty workspace the first window is
  the only child of the workspace root, which splits along
  `[layouts.tiling] default_orientation` (horizontal on a wide output). A
  second window therefore opens to the right; a third opens beside whichever
  window has focus. A window with no focused anchor - moved in from another
  workspace, or opened while nothing in the tree has focus - is placed beside
  the tree's active leaf (the same thing i3's `con_descend_focused(workspace)`
  names), so it joins a tabbed or stacked workspace container as another tab
  instead of being appended beside the wrapper at the root.
* **Closing and moving out** removes empty containers and flattens a redundant
  pair of single-child splits of opposite axes (`H [ A, V [ H [ B, C ] ] ]`
  becomes `H [ A, B, C ]`), i3's `tree_flatten`.
* **`split toggle`** (`super+z`) wraps the focused window in a container of the
  opposite axis, so the next window opens below it instead of beside it; on a
  single-child split container it flips that container's axis instead.
* **`layout` cycling** (`super+r`) changes the container holding the focused
  window: splith → tabbed → splitv → splith (the i3 config's `layout toggle
  splith tabbed splitv`); `super+shift+r` cycles the other way. When that
  container is the workspace root, i3's rule applies: the root's children are
  wrapped in a new container of the requested layout.
* **Moving a window** (`super+shift+dir`) is i3's `move <direction>`: siblings in
  a container running along that axis swap, a window at the edge climbs to the
  next container along, and a workspace with no container running that axis
  gets a new outer split (the implicit container: moving one of three columns
  down leaves the other two in a row with the moved window below).
* **Resizing** (`super+ctrl+dir`) changes the focused branch's share of its split
  container by 15 percentage points, taking the change from its siblings.
* **Focus** (`super+hjkl` or arrows) walks the tree the way i3 does: up to the
  nearest ancestor whose layout runs along that axis, across one sibling, then
  down to the leaf that sibling last focused. In a tabbed container left/right
  therefore moves between tabs, and in a stacked one up/down moves between
  titles.
* **Floating** (`super+shift+space`) removes a window from the tree; dialogs and
  transients never enter it. Floating windows keep their own geometry, clamp to
  the work area, are centred on request, and stay above tiled windows and tab
  strips. The `focus:mode` action switches focus between the floating and tiled
  windows (available as an action for a config that binds it).
* **The scratchpad** (`super+shift+x` parks, `super+x` shows or hides) keeps a
  window out of the tree, hidden; showing it returns it floating and centred.
* **Workspaces** are per workspace; `super+shift+N` moves the focused window to
  workspace N and attaches it at the root of that workspace's tree.

`layout::Placement` carries a **frame** rectangle: the outer bounds including
the title strip and side bands. The code that configures a window subtracts the
decoration to get the client size and adds it back for the frame, so a tiled
slot fits inside its gap exactly instead of growing past it by a title bar. The
old master/stack tiling got this wrong and let frames overlap each other and run
off the work area.

Each mode has its own options under `[layouts.tiling]` and `[layouts.stacking]`,
so switching a workspace between them with `layout:toggle` brings that mode's
own numbers with it. Tiling's gaps follow i3: the work area is inset by
`outer_gap + inner_gap`, and every container puts `inner_gap` between its own
children. The defaults are the reference setup's `inner_gap = 12`,
`outer_gap = 0`. Stacking keeps the numbers it always had: `cascade_step = 0`
(one pixel), `clamp_to_work_area = false`, and `margin = 6`, which is the clear
space kept around a free window when it is placed or clamped. Nothing in
`[layouts.tiling]` reaches stacking or the reverse.

A tabbed or stacked container's title strip is its own override-redirect window
(`src/tabbar.rs`), because the visible child may draw its own decorations (CSD)
and have no frame to draw tabs into. It uses the title paint and palette,
`[metrics.tab]` for height/font/padding, and clicking a tab or moving focus
changes which child is visible; the others are unmapped. `tab_hidden` is kept
apart from `hidden` so minimising and workspace switching do not forget which
tab was active.

Stacking stays the **default** layout and is unchanged: every window keeps the
geometry the client or the user gave it, and each workspace remembers which mode
it is in. `super+space` (`layout:toggle`) switches a workspace between the two,
each mode using its own `[layouts.*]` options. The tree is kept up to date even
while a workspace is in stacking mode, so switching to tiling has every window
in place.

Switching modes is not a geometry round trip: leaving tiling keeps the geometry
the layout last gave each window (it is not restored to wherever the window was
before it was tiled), and entering tiling discards the free position until the
window is floated again. In stacking mode every window is already free-positioned,
so `floating:toggle` has nothing to toggle there and is a no-op; `resize:set` and
`move:center` still act on the focused window, which is why the default
`shift+space` binding (float, resize to 708x385, centre) resizes and centres in
the default stacking mode as well.

### The bar

The bar can sit on any edge and is one window per output, drawn entirely by the
WM at that output's scale. On a left or right edge it is a vertical column and
the module text is rotated clockwise, so a long clock does not widen the bar.

Modules are trait objects picked by name from the config, so enabling,
disabling and reordering them is a config edit rather than a code change. Three
kinds of module exist, and they differ in how they get their size:

* **content-sized** ones measure their own text or icons every paint
* **`spacer`** absorbs the leftover width, and is what turns a left-to-right
  list into groups
* **`dock`** measures the running and pinned applications the dock module holds,
  which is why the bar needs the dock's items before it can lay itself out

Layout is a single pass along the bar's axis — left to right, or top to bottom on
a vertical bar — over the measured widths, then a second pass that assigns the
leftover space to the spacers. With two spacers the group between them is centred
and everything after the last one is pushed to the far edge; with one, the group
after it is right-aligned. The default configuration uses two spacers with the
dock between them, so the dock is centred and the clock lands on the right edge
beside the status group.

That second pass is why a spacer cannot simply report a width: `measure` gives
the minimum, `layout_modules` gives the position, and hit testing uses the
rewritten widths so a click lands on what was drawn.

### The dock

`[bar] position` and `[dock] position` are the same enum, and that is the whole
rule for folding: **when both name the same edge, the bar draws the dock and no
dock window is created.** Otherwise each reserves its own edge.

A dock with its own window has one of three shapes, and only one is horizontal.
`top` is drawn inside a top bar; without a top bar, a top-positioned dock has
nowhere to draw.

| position | shape | reserves |
|---|---|---|
| `bottom` | horizontal strip, as wide as its items | height |
| `left` | centred vertical column | width |
| `right` | the mirror of `left` | width |

A dock that is hidden — no items, or folded into a bar that will not draw it —
publishes an all-zero strut, so it reserves nothing and maximized windows use
the whole output. The strut array is positional (`_NET_WM_STRUT_PARTIAL` is
left, right, top, bottom, then the start and end of each edge's extent), so a
wrong index is not a compile error: it quietly reserves space on another edge.
It is therefore built by one function taking plain numbers, and that function is
unit-tested.

The work area subtracts the bar's own reservation plus every client strut plus
the dock's reservation on whichever edge it occupies. Missing the dock's right
edge would leave maximized windows running underneath it.

Each dock item groups windows by desktop entry or window class. Its running
indicators form a left-to-right row below the icon even when the dock itself is
vertical; this uses the gap between icons rather than covering the app artwork.
At four or more windows, the third marker becomes a plus and a badge shows the
count. A context click opens the desktop actions and pin/close commands. The
`Close Window...` picker is explicit, never opened by hover, and is positioned
outside the dock: above a bottom dock, below a top dock, to the right of a left
dock, or to the left of a right dock. Thumbnails are laid out left-to-right for
top/bottom docks and top-to-bottom for left/right docks.

### The application menu

Two surfaces, deliberately separate:

**The bar module** draws the top-level entries of the focused application's menu
bar — `File`, `Edit`, `View` — as buttons. It holds no model of its own.

**`popup.rs`** draws what a click on one of those opens: a cascade of
override-redirect windows, one per level, each rasterised with the same SVG
background and glyph path as the bar. A row with a nested menu opens the next
level beside it, flipped to the other side when it would run off the output, and
the first level is clamped inside the output for the same reason.

Only one cascade is ever open. Moving to a different row of a parent level
replaces the levels to its right, which is what makes the cascade a path rather
than a tree of windows. A click on a leaf reports the action; nothing in the WM
knows what `New Window` means, which is the point of the protocol.

Pointer motion highlights the row under the cursor with the same theme hover
asset used by the bar. A launcher context menu pins the highlighted launcher
item while it is open; clicks outside dismiss it without activating the row
underneath.

The model is owned by the bar, not by the module. A module is a renderer that
reads a snapshot out of its context, and the popup needs the same tree that the
module draws — so the provider lives where both can reach it, and the module
receives a slice. The model refreshes at one second, re-read on focus change,
and the popup closes when the model no longer matches what it is showing.

### The system tray

Tray icons are not windows. An item publishes an object on the session bus, and
the host draws the icon from `IconName` or `IconPixmap` and calls back into the
item when it is clicked. Everything the WM needs is therefore protocol, and
`zbus` is the only dependency this adds.

D-Bus is asynchronous and the WM is not, so the tray runs on its own thread with
its own tokio runtime. The WM sees `TrayHost::snapshot` and `TrayHost::click`,
neither of which blocks; clicks are queued into the same channel the bus signals
arrive on, so the thread sleeps until there is work.

Two bus situations, one implementation:

**Owned.** Nobody else holds `org.kde.StatusNotifierWatcher`, so the WM owns it
and registrations arrive as method calls on its own interface. A registration
method must not wait on the bus, so it normalises the id and posts it to the
loop; the read happens there.

**Secondary.** A shell already holds the name, which is the normal case when the
WM runs nested inside GNOME. A watcher may have several hosts, so the WM
registers as one and reads the item list from the existing watcher. The
watcher's list drops the sender of a path-only registration, so the WM also
subscribes to the registration call itself to recover it — that is what Electron
and Ayatana need.

Both modes are reconciled by a 30-second timer. In secondary mode the timer asks
the watcher, which is authoritative. In owned mode there is nobody to ask, so it
re-reads every id an item has **announced**, whether or not reading it
succeeded: an item routinely registers before its object can be introspected,
and a retry list built from what is on screen would lose that icon forever.

### Damage

The WM owns only its own windows and does not track client damage. It repaints a
decoration when the focus changes, when the client resizes, when the title
changes, and on `Expose`. Client content is never copied or recomposited.

Two things keep a drag across another window from turning into a repaint storm.
A `ConfigureNotify` that only moves a framed client is ignored: its size did not
change, so the decoration is not redrawn. Frames also ask the server for
backing store, so a decoration covered by another window is restored by the
server instead of coming back as an `Expose` that costs a vector render and a
full-frame upload per motion event.

### Failure behaviour

* A second WM cannot start: `SUBSTRUCTURE_REDIRECT` fails with `BadAccess` and
  the error names the reason.
* No compositor: translucent colours are flattened to opaque, because an alpha
  channel with nothing behind it shows framebuffer garbage.
* No 32-bit visual: frames and the bar fall back to the root depth.
* No `DPI` property on any output: every output is 1x, and nothing else changes.
* Unknown config key: startup error naming the key, not a silently ignored line.
* A Wayland session above a nested display: clients the WM starts are pinned to
  X11 (`GDK_BACKEND=x11`, `QT_QPA_PLATFORM=xcb`, and the Wayland connection
  variables removed). A Wayland window would open on the host desktop, outside
  the display the WM manages, so it is not an option for a spawned client.

## Deliberate non-goals for now

* **Compositing.** See constraint 1. Blur and transparency are the compositor's
  job; this WM only makes its own surfaces translucent for a compositor to blur.
* **Bitmap themes.** Vector only, on purpose.
* **Complex text shaping.** Latin-style left-to-right coverage; see `GAPS.md`.
* **A toolkit dependency.** The two D-Bus protocols are spoken over the wire by
  `zbus`, and the properties that point at them are read by `x11rb`. Nothing
  links GTK, Qt or libdbus. `org.gtk.Menus` is a name on the bus, not a library,
  the same way `org.freedesktop.*` needs no freedesktop code.
* **Reimplementing a tray item's menu.** A published DBusMenu tree is rendered
  by the shared cascade and its actions are sent back to the item. If the item
  has no DBusMenu, a right click sends `ContextMenu` and the item positions its
  own menu.

## Event loop

`Wm::run` drains the connection, updates the bar, flushes, and then blocks in
`poll(2)` on the connection's file descriptor with a one-second timeout. X
events wake it immediately; the timeout exists only for the clock and the
modules that refresh from outside X (tray, status). The old fixed 200 ms sleep
is gone: it added up to 200 ms to every key and pointer event, which made a
nested session feel slower than the server underneath it.

The D-Bus clients are not on this loop at all. Both run on their own thread and
publish a generation counter, so the bar repaints when something changed rather
than because the bus was read.
