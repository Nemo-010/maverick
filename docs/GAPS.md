# Gaps

What this build does not do, why, and what it would take. Written down so that
"not implemented" is a known state rather than a surprise.

Two things this file is **not**: it does not describe how the implemented parts
work (that is [`DESIGN.md`](DESIGN.md)), and it does not list anything as
impossible without saying why. A feature was listed here once as unimplementable
and was not; the correction is in the application-menu section below, because
the wrong reasoning is worth remembering.

## The global application menu

The focused application's own `File` / `Edit` / `View` hierarchy is read over
`org.gtk.Menus` and its entries are invoked through `org.gtk.Actions`. No
application is patched, and no toolkit is linked: both are bus protocols, spoken
by `zbus`, and the properties that point at them are read by `x11rb`.

The correction worth keeping: this used to be listed as impossible because X11
has no protocol for a global menu bar. That is true and beside the point — GTK
has published one over D-Bus since 2.32, and GTK 3 and GTK 4 both still do. A
`GtkApplication` that calls `gtk_application_set_menubar()` exports its
`GMenuModel` and stamps the bus name and object paths onto every one of its
toplevel windows. See `gtk/gtkapplication-x11.c`,
`gtk_application_impl_x11_handle_window_realize`, identical in the `gtk-3-24` and
`main` branches. What is dead is the Unity-era
`com.canonical.AppMenu.Registrar`, which needed patched toolkits.

### Applications that publish nothing

**Many GNOME applications set no menubar at all.** They put nothing in
`set_menubar()` and rely on GNOME Shell's `AppMenu` instead, which is a flat list
built from the `.desktop` file's `Actions=` key. Those applications get an empty
`appmenu` module.

A `.desktop` fallback is not used to populate the top-level application menu.
Those desktop actions are available from the launcher's and dock's context
menus, but applications without a published menubar still have no `File` / `Edit`
hierarchy in the bar.

### Applications with an in-window menubar only

Most Qt applications and any GTK application that does not use
`GtkApplication`. There is no protocol for those and none is possible without
the application's cooperation, because the menu exists only as widgets inside
the client's own window.

**Qt** is the specific case worth naming: `QGuiApplication` has
`set_desktop_file_name` but publishes no menu model. Qt's global menu support
went through the dead Unity registrar and was never replaced.

### Keyboard navigation of the cascade

Arrow keys, `Enter`, `Escape`, mnemonic characters and first-letter matching work
while a cascade is open. The first key highlights the first row; `Right` or
`Enter` opens a folder, `Left` closes a level, and `Enter` on a leaf invokes it.
The mnemonic character is underlined, pointer motion highlights popup rows, and
moving across the top-level menu switches the open cascade.

### The app menu as a separate surface

When an application publishes both, the menubar is preferred and the flat app
menu is only used when there is no menubar. GNOME Shell shows them as one
combined menu; this does not.

## The system tray

### XEmbed

`StatusNotifierItem` over D-Bus and the old XEmbed tray
(`_NET_SYSTEM_TRAY_S0`) are both implemented. XEmbed clients are reparented into
a manager strip in the tray module. Wine hosts the icon in `explorer.exe`, whose
own `_NET_WM_ICON` is the Wine glass; the manager therefore finds the nearby
application window by process id and scales that window's real icon into the
tray cell. An overlay draws the scaled icon and forwards pointer motion and
buttons back to the bar and the native XEmbed window, so the bar hover pill and
clicks keep working. SNI items and XEmbed items share the same reserved cells.
One manager owns the screen selection, as the protocol requires.

### Scrolling

StatusNotifierItem items receive `Scroll(delta, orientation)` from the wheel,
so a volume or brightness indicator can use it. XEmbed clients are still not
sent wheel events.

### The item's own menu

A StatusNotifierItem that publishes a `Menu` object is read through
`com.canonical.dbusmenu` and drawn by the same themed cascade as the application
menu. Items without a DBusMenu fall back to their own `ContextMenu` method.

### Tray hosting mode

The tray owns `org.kde.StatusNotifierWatcher` when it can, and attaches to
whoever holds it otherwise — that is how the same tray appears in a nested
session and in the shell around it. If the other watcher later exits, the tray
takes the name over and keeps its item cache.

### What is cached, and what that costs

An item is re-read when it announces a change, and every item is re-read every
30 seconds in case it does not. Decoded pixels are cached per item and keyed by
a hash of the bytes the item sent, so an unchanged icon costs nothing after the
first decode.

The cost of that key: two icons with identical bytes are treated as one, and an
icon that changes and changes back within one refresh cycle is not noticed. Both
are correct for what tray icons do.

## Window behaviour

### Tiling: what i3 has that maverick does not

Tiling is an i3-style split tree with splith/splitv/tabbed/stacked containers,
focus/move/resize keys, floating toggle, scratchpad, layout cycling and split
toggling. Still missing compared with i3:

- **Window rules.** There is no `for_window` equivalent, so "float this class",
  "open that one on workspace 2" or "start this one in tabbed" is not possible
  from the config. Dialogs and transients float automatically; an ordinary
  window has to be floated with the key.
- **Dragging tiled windows.** Dragging a tiled window's title bar moves the
  frame freely and the next layout pass snaps it back; i3's tiling drag swaps or
  re-inserts containers with drop indicators.
- **Focus parent/child.** Focus is always on a window; `focus parent` to open
  the next window beside a whole branch is not implemented.
- **Marks, scratchpad criteria, named workspaces and moving a workspace between
  outputs** are not implemented. Workspaces are numbered 1..N, fixed at startup.
- **Multiple outputs.** The tiling work area is the output at (0,0) (else the
  primary), so tiling lives on one output; workspaces are not pinned to outputs
  the way i3's output assignments are.
- **Smart gaps and per-workspace gaps.** `inner_gap` and `outer_gap` are global;
  there is no `smart_gaps` and no per-side outer gap.
- **Tabbed title strip theme.** The strip follows the title paint and
  `[metrics.tab]`; it has no separate paint entries of its own.
- **Currently `super+right-drag` resizes a window** from its nearest corner, the
  same as before; in tiling mode that resize is overwritten by the next layout.

### A framed client cannot move its own frame

A framed client's `ConfigureRequest` position is ignored; only its size is
honoured, and the frame keeps the client at the decoration offset. A client that
positions its own windows — a dialog that centres itself on the parent, for
example — cannot move its frame yet.

The size half is enough for what currently launches. Honouring the position
needs the request translated from root coordinates into the frame before it is
applied, and applying the root coordinates verbatim is exactly the bug that put
clients at `0,0` in their own frame.

## Input devices, touch and tablets

The target for now is a **desktop or laptop with a keyboard and a mouse or
touchpad**. Tablets and phones are not targets. A convertible tablet may work as
a laptop while its keyboard is attached; touch-only use is not a supported
workflow.

### Touchpad

Basic touchpad use comes from the X server and libinput, not from the WM: tap,
click, drag and two-finger vertical scroll arrive as core pointer and button
events. The WM gives button 4/5 a special meaning over the bar, where they
scroll the launcher while it is open and otherwise go to the tray item under the
pointer. Horizontal scroll, tap-to-click, natural scrolling and tap-and-drag are
the X server's settings; the WM does not override them.

There are no WM-level touchpad gestures yet. Three-finger touchscreen swipes do
switch workspaces, and a three-finger swipe up opens the launcher; pinch, rotate,
edge gestures and raw touchpad gestures are not implemented.

### Touchscreen

One finger works through X's core pointer emulation and behaves like the mouse:
tap, drag, title-bar buttons, bar items, dock items, the launcher and its
scrollbar all accept it. Three-finger touchscreen swipes are recognised through
XInput2: left/right switch workspaces and up opens the launcher. Still missing:

* pinch, rotate and four-finger gestures;
* no long-press context menu;
* no kinetic scrolling;
* no virtual keyboard integration;
* no touch-friendly row sizing beyond the regular spacing and hover padding.

### Stylus and drawing tablets

A stylus is seen as a pointer. The WM does not read pressure, tilt, rotation,
eraser or tablet-pad buttons. Applications that use those through their own
toolkit may still receive them from the X server; window decorations, the bar and
the launcher ignore them.

### Touch implementation

The WM enables XInput2 touch events on the root and keeps a small gesture state
machine. This covers touchscreens; raw touchpad axes, pressure and stylus
classes are still not read. Nested Xephyr sessions forward ordinary pointer
events, not real touch, so gestures need Xorg with libinput and actual hardware
to test.

## Limitations that are structural

These are not unfinished work. They are properties of the design, or of X11.

### Text shaping

Glyphs are rasterised by `fontdue`, which does not shape. Latin and Cyrillic
render correctly because a one-to-one character-to-glyph mapping happens to be
right for them. Arabic, Hebrew, Devanagari and other scripts that need joining
or reordering render as isolated glyphs in logical order. Fixing this means
`harfbuzz`-style shaping and a shaper dependency, not a small patch.

Ligatures are not applied. Kerning is not applied.

### 32-bit visual depends on the server

The ARGB visual is probed at startup, not assumed. Xvfb lists a 32-bit visual but
refuses to create windows with it, so the WM logs that and draws opaque there;
Xorg and the phoenix-based servers accept it. What is missing is a colormap
fallback if the *colormap* is what fails rather than the window.

### Rounded corners

`decorations.corner_radius` is rasterised into the decoration's own SVG shape,
so corners are rounded within the decoration. The frame window itself is not
masked, so the area outside the radius inside the frame rectangle is drawn as
transparent rather than clipped. With a compositor this looks correct; without
one it shows whatever was behind the window. A proper implementation needs an
XShape region or a 1-bit mask on the frame.

### Partial DPI changes mid-session

When an output's `DPI` changes, the WM re-reads the table, re-rasterises
decorations at the new scale and resizes the bar. Clients are told only as much as
their toolkit polls the property; the WM does not synthesise a configure event for
a client whose scale changed. The patched GTK and Qt builds watch it themselves;
a stock toolkit will not notice.

### A window on two monitors keeps one scale

`scale::MonitorDpi::for_window` answers only when every monitor a window visibly
touches agrees. A window straddling 1x and 1.5x keeps whichever scale it had, so
half of it is always at the wrong density. That is deliberate — the alternative
resizes the window every time the pointer crosses the boundary — but it is a
limitation, not a solution. The real fix is the one the server cannot do today:
scale the window per monitor, which needs a compositor.

### Frame timing

`_NET_WM_FRAME_DRAWN` and `_NET_WM_FRAME_TIMINGS` are not advertised, because
this WM is not a compositor and cannot know when a client's frame reached the
screen. The server underneath is the one that knows.

## Login and lock screen

`maverick-login` and `maverick-lockscreen` are separate X11 processes, not a
display manager or a compositor. The lock screen grabs the keyboard and pointer
and stays up until PAM accepts the current user's password. It needs
`/etc/pam.d/maverick-lockscreen`; without that file PAM falls through to the
system `other` stack and rejects every password.

A compositor is still a better security boundary. On plain X11 every client
with access to the same display can send synthetic input or read pixels, so a
lock screen can only make a casual bypass inconvenient. Wayland's per-client
isolation is the real fix, and that is outside this X11 WM.

DPMS, suspend, brightness and battery policy are deliberately separate:
`maverick-lockscreen` only authenticates and unlocks.
`maverick-power-management` owns idle and power policy, and starts the lock
screen before its own suspend and before logind's `PrepareForSleep`.

Neither screen supports per-output or per-workspace wallpaper overrides; they
draw one surface. Use `[login.wallpaper]` or `[lock.wallpaper]` for a distinct
background without changing the WM's `[wallpaper]`.

## Implementation notes worth knowing

* The launcher keycodes are numeric (`9` Escape, `36` Return, `22` Backspace,
  `111` Up, `116` Down) which is wrong on non-PC layouts. It should go through
  the keysym map like the bindings do.
* The event loop wakes once a second for the clock and module refreshes. Events
  wake it immediately, so this is not input latency; a format with `%S` still
  updates at one-second granularity.
* A module measures in device pixels and holds no reference back into the WM.
  Everything it reads arrives through one context struct, which is what keeps
  enabling or reordering modules from being a code change.
