# Theming

Every element the WM draws is described by the theme. Nothing about the look is
stated in the drawing code: a colour, a size, a corner radius or an animation
length reaches the pixels because the theme says so, and the built-in values are
the shipped theme, so a configuration that is silent and one that writes every
default out produce byte-identical pixels.

Three files are involved, and they layer in this order, each overriding the one
before it:

1. the built-in values in `maverick-ui/src/metrics.rs` and `maverick-ui/src/theme.rs`,
2. the theme directory's `theme.toml` (`[colors]`, `[metrics]`, `[animation]`, `[paint]`),
3. the user's `config.toml` (`[theme]`, `[theme.metrics]`, `[theme.animation]`, `[theme.paint]`).

Unknown keys are rejected in all three, so a misspelt metric is an error rather
than a setting that silently does nothing.

## What a paint is

Anything that is not text is painted by a `Paint`, which is one of:

```toml
hover = "#d8dee928"                                    # a colour
hover = { from = "#4c9aff", to = "#2a6fd0", angle = 90 } # a gradient, degrees clockwise
hover = { asset = "hover" }                            # an SVG in the theme directory
```

An asset is rasterised to the element's own box — the hover pill's item
rectangle, the title button's cell, the placeholder's icon square. Rasterised
assets are cached by `(asset, width, height)` and shared through `Rc`, so a
repeated element costs one bitmap, not one per frame.

### How an asset fills its box, and what size to draw it at

There is no fixed pixel size to design for: an asset is drawn at whatever box
the element has, so it has to be **resolution-independent** (vector, no bitmap
traces) and its **`viewBox` aspect ratio has to suit the box**.

For a box whose shape is fixed — every icon, glyph and button — design square
artwork in a square `viewBox` and it fits at any size. For a box whose shape
varies with the layout, design artwork that is *meant* to stretch: the shipped
`bar.svg`, `menu.svg` and `title.svg` are 8x32 gradients that become 1920x32 on
screen, which is the point of a vector background.

When the artwork must not stretch, say so. `fit = "contain"` scales both axes by
the same factor so the artwork fits inside the box, centred, with transparent
letterboxing — nothing is ever distorted and nothing is cropped:

```toml
start = { asset = "start", fit = "contain" }
hover = { asset = "hover", fit = "contain" }
```

`fit = "stretch"` is the default and is what backgrounds rely on. Both are
checked: `tests/theming-check.sh` renders a square asset in a wide pill with each
and reports the difference, and unit tests assert that `contain` keeps a square
asset square, centres it, letterboxes with transparent pixels and never crops,
while `stretch` reaches the box edges.

| Asset | Box it is drawn into | Shape | What to draw |
|---|---|---|---|
| `bar` | the whole bar: output width × `[bar] height` | stretches | a horizontal band; 8x32 is what the shipped theme uses |
| `menu` | the launcher, a cascade level, the calendar or the picker | stretches | a panel with its corner radius already in the artwork, or flat fill |
| `title` | one window's title strip: frame width × `[decorations] title_height` | stretches | a horizontal band |
| `hover` | one item's pill: item width × item height, and a square cell for a title button | stretches | a pill or squircle; use `fit = "contain"` for a round highlight that must stay round |
| `selection` | a cascade row, as wide as the level | stretches | the same advice as `hover` |
| `placeholder` | a square icon box | square | a tile; its own corner is the tile's shape |
| `today` | one calendar cell | near-square | a squircle or pill |
| `indicator`, `indicator-inactive` | a small square dot | square | a dot |
| `scrollbar-track`, `scrollbar-thumb` | a narrow vertical bar | stretches | a strip |
| `button` | a square title-button cell | square | a glyph; the shipped theme draws these in code, so this is only for a theme that ships its own |
| `start` | a square logo box, `[metrics.bar] glyph × start_scale` | square | a logo |
| `pin` | a square title-button cell | square | a glyph |
| `button-close`, `button-maximize`, `button-minimize`, `button-pin` | a square title-button cell, `title_height - 2 × side` | square | a glyph, drawn in `bar_foreground` |
| `status-wifi`, `status-bluetooth`, `status-ethernet`, `status-volume`, `status-volume-muted`, `status-caffeine` | a square glyph box, `[metrics.bar] glyph` | square | a symbolic glyph |

In device pixels, so a theme never needs to know a resolution — only a shape:
symbolic glyphs and tray icons at `[metrics.bar] glyph × scale`, the start logo
at `glyph × start_scale × scale`, title-bar buttons and their hover at
`[decorations] title_height − 2 × side`, launcher row icons at
`[metrics.launcher] icon_size × scale`, dock icons at `[dock] icon_size × scale`,
and `hover`, `selection`, `today` and the indicator dots at the box they belong
to. Every one of those is then multiplied by the output's scale, so the same
theme is correct at 1x and at 2x.

A `fit` of `contain` applies to whatever box the element has, so it is the safe
answer for any artwork whose shape matters: it never distorts and never crops,
and the space it does not use is transparent rather than filled.

Text is colour only: a gradient inside glyphs would need per-glyph clipping and
would fight the damage-tracked upload path. Text colours are therefore palette
entries, not paints.

## Palette

| Key | Drives |
|---|---|
| `bar_background` | the bar's fill, and the frame's side and bottom bands |
| `bar_foreground` | every bar label, icons, the title text, button glyphs |
| `menu_background` | launcher, cascade and calendar fill |
| `menu_foreground` | launcher rows, cascade entries, calendar numbers |
| `accent` | selection, indicators, rims of focused windows, rings, the clock link |
| `border` | the outline of the running-window badge |
| `background_opacity` | opacity of the bar and title artwork |
| `hover_background` | hover pill under the pointer |
| `indicator`, `indicator_inactive` | running-application dots (focused, unfocused) |
| `bar_foreground_dim` | layout name, calendar arrows |
| `bar_foreground_muted` | inactive workspace numbers |
| `bar_foreground_disabled` | a device present but unusable (Ethernet without link) |
| `bar_foreground_off` | something switched off (caffeine, muted output) |
| `menu_foreground_faint` | search-field placeholder |
| `menu_foreground_dim` | alphabet section label |
| `menu_foreground_muted` | submenu arrow, result count, letter index |
| `menu_foreground_quiet` | days of the neighbouring month |
| `title_foreground_unfocused` | title text of an unfocused window |
| `outline_top`, `outline_bottom` | rim of an unfocused surface (gradient ends) |
| `outline_top_focused`, `outline_bottom_focused` | rim of a focused window |
| `divider` | hairlines inside the launcher |
| `panel_background` | backing behind the letter column and section header |
| `scrollbar_track`, `scrollbar_thumb` | launcher scrollbar |
| `placeholder_background`, `placeholder_foreground` | tile and initial for an app with no icon |
| `title_tint_top`, `title_tint_bottom` | accent wash on a focused title strip |
| `pin_accent` | always-on-top underline |
| `ring`, `ring_edge` | window pulse ring, and the same ring on the frame bands |
| `calendar_today` | pill behind today's date |
| `selection` | selected row text |

## Painted surfaces (`[paint]`)

| Key | Element | Default |
|---|---|---|
| `bar` | the bar background | `asset = "bar"`, else the built-in gradient |
| `menu` | launcher, cascade, calendar, thumbnail picker | `asset = "menu"` |
| `title` | a window's title strip | `asset = "title"` |
| `hover` | hover pill: bar items, dock items, title buttons, calendar arrows | `asset = "hover"`, else a superellipse |
| `selection` | cascade row highlight | its colour |
| `placeholder` | tile for an application with no icon | its colour |
| `today` | pill behind today's date | its colour |
| `indicator`, `indicator_inactive` | running-application dots | their colours |
| `scrollbar_track`, `scrollbar_thumb` | launcher scrollbar | their colours |
| `button` | title-bar button glyphs when the theme ships no SVG for them | `bar_foreground` |
| `start` | the start button's logo | `asset = "start"` |
| `pin` | the always-on-top indicator | `pin_accent` |
| `slider_fill`, `slider_track`, `slider_knob` | the filled part, the empty part and the knob of a slider in a control panel | accent, `bar_foreground` at low alpha, `bar_foreground` |

A full-surface background (`bar`, `menu`, `title`) keeps its built-in vector
shape when the theme ships no artwork, which is why the shipped theme and the
built-in fallback look the same. An element that names an asset the theme does
not ship falls back to its palette colour.

### Control panels

The volume and network panels are drawn from `[metrics.panel]` and four paints:
`panel_background` behind the rows, `slider_track` for the empty part of a
slider, `slider_fill` for the filled part and `slider_knob` for the handle. The
track and the fill are both drawn in the same squircle as the knob, with the row
height deciding the curve, so a round slider stays round at any scale and no
theme has to ship shapes for it. `heading_height`, `heading_font_size` and
`heading_gap` size the section headings that separate outputs from
applications, and `label_share` caps the label column: a longer label is
ellipsised instead of running under the slider.

What the pointer does is fixed, not themed. Rows that respond take the hover
wash and, for a slider, the hand cursor; a heading takes neither, and clicking
one keeps the panel open because it is part of the panel, not the desktop behind
it. The panel's own background dismisses it, and so does a click anywhere else on
the desktop, the way a menu closes.

A row can also carry an application icon: `icon_size` is its box and `icon_gap`
the space before the label. The panel resolves it exactly as the launcher does —
the icon name the application published, then its desktop entry's `Icon=`, then
the initial-letter tile in `[paint] placeholder` — so a theme that restyles
launcher icons restyles these too. `[bar.module_options.sound] icons = false`
turns the column off, which is the same key the launcher uses.

The label column is shared by the rows that have a slider, so every track starts
at the same x; `label_share` caps it and `min_track` keeps the slider draggable
when a theme raises that cap. A row with no slider is not clipped to that column:
it has no track to collide with, so its label uses the whole width up to its
value, which is what keeps a long interface name intact.

## Sizes (`[metrics]`)

All lengths are logical pixels, multiplied by the output's scale where they are
used, exactly like `[bar] height` and `[decorations] title_height`.

| Group | Covers |
|---|---|
| `metrics` | `text_baseline` (the fraction of a font size a baseline sits below its line centre) and `roundness` (the corner curve, below) |
| `metrics.bar` | module padding, small-label font, glyph box, item gap, hover padding and `hover_radius`, workspace pill, start logo scale, indicator sizes, bar rim width, icon opacities (dim, off, muted, pinned), icon-to-label gap |
| `metrics.launcher` | window width, visible rows, row and header heights, letter column (width, minimum, font, step, inset), search font, section and count scales, row icon and gap, caret, scrollbar, scroll gutter |
| `metrics.calendar` | cell width, padding, header, weekday and row heights, arrow buttons, day and label fonts, weeks, today pill insets |
| `metrics.popup` | row and separator heights, padding, font, arrow width, minimum width, `selection_radius` and insets, mnemonic underline |
| `metrics.dock` | item gap, hover padding, padding, marker size and minimum, badge font, padding, outline, plus stroke, overflow threshold |
| `metrics.frame` | fallback radius, title font scale and floor, title inset, pin underline, button glyph proportions, rim width, pulse thickness/inset/fade/widths, button opacities, corner arc margin |
| `metrics.placeholder` | initial letter scale |
| `metrics.thumbnail` | window preview size, title row, padding, font |
| `metrics.panel` | the volume and network panels: width, header, row, separator and section-heading heights, heading font and gap, fonts, value column, label share, minimum track, icon size and gap, slider track height and knob radius, row inset, slider opacities, and `max_volume` (the slider's ceiling, 100 = unity gain) |
| `metrics.tab` | the title strip above a tabbed or stacked container: row height, font size and padding. It uses the `title` paint and the palette (accent for the active tab's underline, hover paint for the highlight) |

`[bar] font`, `font_size`, `height` and `margin` and the `[decorations]` sizes
are configuration rather than theme, because they describe the layout the user
wants rather than the look of the artwork.

## Shape (`[metrics] roundness`, `[metrics.radii]`)

Two things decide what a corner looks like, and they are separate on purpose.

**The curve.** `roundness` is the superellipse exponent `|x|^n + |y|^n = 1` used
for every rounded corner in the desktop: 2.0 is a plain ellipse, 2.65 the
Meego/N9 curve this theme is built on, and higher values push the shoulders
towards a right angle. It is one value, not one per surface, because it is the
shape language rather than a size.

It is also the value the X shape clip and the drawn artwork share. A window is
cut by a shape mask and its background and outline are drawn separately; if the
two used different curves the corner would show a seam. Both read
`theme.roundness()`, so they cannot drift, and a test renders both paths.

**The radius.** `[metrics.radii]` sets a corner radius per surface, in logical
pixels:

| Key | Surface |
|---|---|
| `bar` | the bar window itself, including its shape clip. `0` (the default) is flush with its edge |
| `launcher` | the launcher, rounded on the edge away from the bar |
| `calendar` | the month view |
| `popup` | a cascade level, rounded on whichever edges are not attached to its parent |
| `thumbnail` | the window picker |
| `frame` | window frames |

An **absent** key follows `[decorations] corner_radius` — the single value every
surface shared before radii were per-surface — so an existing configuration
keeps the look it had, and a theme can detach one surface without touching the
rest. Setting `0.0` explicitly makes that surface square; the shipped
`theme.toml` leaves these commented out for exactly that reason.

Three surfaces round by fraction rather than by length, because their size is
not fixed: a bar item's hover pill by `[metrics.bar] hover_radius` (a fraction of
the pill's short side, `0.5` is a capsule), a selected cascade row by
`[metrics.popup] selection_radius` (a fraction of the row height), and every
application icon by `[metrics] icon_radius` (below).

The dock's hover pill and the no-icon placeholder tile are full-box squircles:
the box *is* the radius, so `roundness` is what shapes them.

### Icons

`[metrics] icon_radius` cuts a corner into application icons, as a fraction of
the icon's short side: `0.0` — the default, and what the shipped theme uses —
leaves the artwork exactly as the icon theme ships it, and `0.5` is a capsule.

It applies to icons that are square artwork: launcher result rows, dock items,
tray items and window previews. It deliberately does not apply to symbolic
glyphs — the Wi-Fi, volume and battery indicators, the start logo, the title-bar
button glyphs — which are drawn shapes in the palette's own colours rather than
pictures with a corner to cut.

The cut is a multiply, done once when an icon is loaded rather than once per
frame: the mask is a squircle built with the same `roundness` as everything
else, cached per icon box, and the loader caches the cut raster. A theme that
changes the rounding drops that cache, so a reload takes effect immediately.

Window decorations take the shape from the two controls above — `radii.frame`
for the radius and `roundness` for the curve — and the title-bar button hover is
a full-box squircle, so the curve is what shapes it too.

Window frames keep `[decorations] corner_radius` as their user-facing control.
An explicit `[metrics.radii] frame` overrides it, and with neither set the
frame falls back to `[metrics.frame] fallback_radius`, which is what a
`corner_radius = 0` configuration has always done.

## Animation (`[animation]`)

| Key | Element | Default |
|---|---|---|
| `flash` | press pulse on bar modules, dock items, cascade rows, title buttons | 360 ms |
| `open` | a window appearing | 180 ms |
| `close` | a window closing | 190 ms |
| `maximize` | maximise/restore pulse | 260 ms |
| `focus` | a window gaining focus | 140 ms |

Each ring carries its own duration, thickness, inward travel, fade exponent and
its start and end width; `flash` carries its duration, fade, radii, ring ratio
and widt, and the alphas of the disc and the ring.

## Where the drawing code is

| Surface | File |
|---|---|
| bar, its modules, launcher, calendar, window picker | `src/bar.rs` |
| window frames, title strips, buttons, pulses | `src/decor.rs` |
| dock window and item cells | `src/dock.rs` |
| menu cascade | `src/popup.rs` |
| icon lookup and the no-icon tile | `src/icons.rs` |
| window rings and their timings | `src/wm.rs` |
| palette, paints, raster helpers, cache | `maverick-ui/src/theme.rs` |
| sizes and timings | `maverick-ui/src/metrics.rs` |

## Checking a theme change

```sh
# Rendering is identical to the previous binary, at 1x and 2x.
tests/render-compare.sh old-binary new-binary /tmp/render 1

# Every settings group reaches the pixels: colour, gradient paint, metric,
# animation duration, corner curve, and the radius of the launcher, the bar and
# a window frame.
tests/theming-check.sh ./target/release/maverick
```

The shipped `themes/maverick/theme.toml` spells out every default that is a
fixed value, and a unit test asserts that writing them out produces exactly the
built-in values — so the file and the code cannot drift apart. The per-surface
radii are the exception and are commented out, because a value written there
would pin a surface to that radius instead of inheriting
`[decorations] corner_radius`.
