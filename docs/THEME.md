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
rectangle, the title button's cell, the placeholder's icon square — so a theme
ships one SVG and it is correct at 20 px and at 4K. Rasterised assets are cached
by `(asset, width, height)` and shared through `Rc`, so a repeated element costs
one bitmap, not one per frame.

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

A full-surface background (`bar`, `menu`, `title`) keeps its built-in vector
shape when the theme ships no artwork, which is why the shipped theme and the
built-in fallback look the same. An element that names an asset the theme does
not ship falls back to its palette colour.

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
