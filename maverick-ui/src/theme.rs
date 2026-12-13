//! Vector theming.
//!
//! Every image in the WM is an SVG rasterised at the size and scale it is drawn
//! at. There is no bitmap asset anywhere, which is the point: a 1x PNG stretched
//! to 1.5x is exactly the blur this design is trying to avoid. Rasterising at
//! the target keeps edges sharp at any fractional scale.
//!
//! Rasterised images are cached by `(name, width, height)` because the same
//! title bar is redrawn on every damage event; re-running the SVG parser per
//! frame would be the one obvious way to make this slow.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use resvg::tiny_skia;
use serde::Deserialize;

const DEFAULT_BAR_BACKGROUND: &str = "#101418ff";
const DEFAULT_BAR_FOREGROUND: &str = "#d8dee9";
const DEFAULT_MENU_BACKGROUND: &str = "#101418f2";
const DEFAULT_MENU_FOREGROUND: &str = "#d8dee9";
const DEFAULT_ACCENT: &str = "#4c9aff";
const DEFAULT_BORDER: &str = "#0a0d10";
const DEFAULT_BAR_OPACITY: f32 = 0.9;

/// Optional per-user overrides for the theme palette. Colours are `#rrggbb`
/// or `#rrggbbaa`; unspecified fields come from `theme.toml` and then the
/// built-in palette.
#[derive(Debug, Clone, Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ThemeConfig {
    /// Directory containing `theme.toml` and SVG assets, or a name looked up
    /// under the XDG and system theme directories.
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar_background: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar_foreground: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub menu_background: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub menu_foreground: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub border: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hover_background: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub indicator: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub indicator_inactive: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selection: Option<String>,
    /// Optional multiplier for the bar background's alpha, from 0.0 to 1.0.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background_opacity: Option<f32>,
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self {
            name: "maverick".into(),
            bar_background: None,
            bar_foreground: None,
            menu_background: None,
            menu_foreground: None,
            accent: None,
            border: None,
            hover_background: None,
            indicator: None,
            indicator_inactive: None,
            selection: None,
            background_opacity: None,
        }
    }
}

/// Optional palette shipped with a theme directory. User config values take
/// precedence over these, and both take precedence over the built-in palette.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ThemeManifest {
    name: Option<String>,
    author: Option<String>,
    colors: ThemeColors,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ThemeColors {
    bar_background: Option<String>,
    bar_foreground: Option<String>,
    menu_background: Option<String>,
    menu_foreground: Option<String>,
    accent: Option<String>,
    border: Option<String>,
    hover_background: Option<String>,
    indicator: Option<String>,
    indicator_inactive: Option<String>,
    selection: Option<String>,
    background_opacity: Option<f32>,
}

/// A rasterised image, premultiplied RGBA8, ready for `put_image`.
#[derive(Debug, Clone)]
pub struct Raster {
    pub width: u16,
    pub height: u16,
    pub data: Vec<u8>,
}

impl Raster {
    pub fn new(width: u16, height: u16) -> Self {
        Self {
            width,
            height,
            data: vec![0; usize::from(width) * usize::from(height) * 4],
        }
    }

    pub fn pixmap(&mut self) -> Option<tiny_skia::PixmapMut<'_>> {
        tiny_skia::PixmapMut::from_bytes(
            &mut self.data,
            u32::from(self.width),
            u32::from(self.height),
        )
    }
}

/// RGBA colour, straight alpha (not premultiplied).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    /// Parse `#rrggbb` or `#rrggbbaa`. Anything else is a startup error naming
    /// the colour, because a silently black bar is hard to diagnose.
    pub fn parse(text: &str) -> Result<Self> {
        let hex = text.trim().trim_start_matches('#');
        let byte = |at: usize| -> Result<u8> {
            u8::from_str_radix(&hex[at..at + 2], 16)
                .with_context(|| format!("invalid colour {text:?}: not hexadecimal"))
        };

        match hex.len() {
            6 => Ok(Self {
                r: byte(0)?,
                g: byte(2)?,
                b: byte(4)?,
                a: 0xff,
            }),
            8 => Ok(Self {
                r: byte(0)?,
                g: byte(2)?,
                b: byte(4)?,
                a: byte(6)?,
            }),
            _ => anyhow::bail!("invalid colour {text:?}: expected #rrggbb or #rrggbbaa"),
        }
    }

    /// Same colour at a different opacity, used when no compositor is running.
    pub fn with_alpha(self, a: u8) -> Self {
        Self { a, ..self }
    }

    /// Mix the RGB channels toward another colour, keeping this colour's alpha.
    pub fn mix(self, other: Self, amount: f32) -> Self {
        let t = amount.clamp(0.0, 1.0);
        let mix = |a: u8, b: u8| -> u8 {
            (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round() as u8
        };
        Self {
            r: mix(self.r, other.r),
            g: mix(self.g, other.g),
            b: mix(self.b, other.b),
            a: self.a,
        }
    }

    /// Composite this colour over an opaque surface. Frames are 24-bit, so
    /// the side/bottom rim needs a pre-blended opaque colour rather than an
    /// alpha value the server would ignore.
    pub fn over(self, background: Self) -> Self {
        let alpha = u32::from(self.a);
        let blend = |front: u8, back: u8| -> u8 {
            ((u32::from(front) * alpha + u32::from(back) * (255 - alpha)) / 255) as u8
        };
        Self {
            r: blend(self.r, background.r),
            g: blend(self.g, background.g),
            b: blend(self.b, background.b),
            a: 0xff,
        }
    }

    /// `#rrggbb`, for substituting a palette colour into an SVG asset.
    fn hex6(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }

    fn alpha(self) -> String {
        format!("{:.3}", f32::from(self.a) / 255.0)
    }

    pub fn to_tiny(self) -> tiny_skia::Color {
        tiny_skia::Color::from_rgba8(self.r, self.g, self.b, self.a)
    }
}

/// Where the theme's assets live, plus the colours from the config.
/// Rasterised assets kept at once. A dragged title bar asks for a new width on
/// every motion event, and a 4K strip is around a megabyte, so the cache is
/// bounded by entry count and evicts the least recently used one.
const THEME_CACHE_LIMIT: usize = 32;

pub struct Theme {
    dir: Option<PathBuf>,
    cache: HashMap<(String, u16, u16), Raster>,
    cache_order: VecDeque<(String, u16, u16)>,
    /// Parsed SVG trees, reused when the same asset is rasterised at many
    /// widths during a resize. Parsing was the expensive half of the work.
    svg_trees: HashMap<String, resvg::usvg::Tree>,
    pub bar_background: Rgba,
    pub bar_background_top: Rgba,
    pub bar_background_bottom: Rgba,
    pub bar_foreground: Rgba,
    pub menu_background: Rgba,
    pub menu_background_top: Rgba,
    pub menu_background_bottom: Rgba,
    pub menu_foreground: Rgba,
    pub accent: Rgba,
    pub border: Rgba,
    /// Neutral pill behind a hovered bar or dock item.
    pub hover_background: Rgba,
    /// Squircle for a focused running application.
    pub indicator: Rgba,
    /// Dimmer squircle for a running but unfocused application.
    pub indicator_inactive: Rgba,
    /// Selected launcher row and similarly emphasised controls.
    pub selection: Rgba,
    pub corner_radius: u16,
    /// Opacity applied to the bar and title background SVGs.
    pub background_opacity: f32,
}

impl Theme {
    pub fn load(config: &ThemeConfig, corner_radius: u16, composited: bool) -> Result<Self> {
        let dir = resolve_theme_dir(&config.name);
        if dir.is_none() {
            tracing::info!(
                theme = %config.name,
                "no theme directory found, drawing built-in vector shapes"
            );
        }

        let manifest = dir.as_deref().and_then(load_manifest);
        if let Some(manifest) = &manifest {
            tracing::info!(
                theme = %manifest.name.as_deref().unwrap_or(&config.name),
                author = %manifest.author.as_deref().unwrap_or("unknown"),
                "loaded theme manifest"
            );
        }
        let colors = manifest.map(|manifest| manifest.colors).unwrap_or_default();
        let opacity = config
            .background_opacity
            .or(colors.background_opacity)
            .unwrap_or(DEFAULT_BAR_OPACITY)
            .clamp(0.0, 1.0);
        let bar_background = Rgba::parse(palette_value(
            config.bar_background.as_ref(),
            colors.bar_background.as_ref(),
            DEFAULT_BAR_BACKGROUND,
        ))?;
        let bar_foreground = Rgba::parse(palette_value(
            config.bar_foreground.as_ref(),
            colors.bar_foreground.as_ref(),
            DEFAULT_BAR_FOREGROUND,
        ))?;
        let menu_background = Rgba::parse(palette_value(
            config.menu_background.as_ref(),
            colors.menu_background.as_ref(),
            DEFAULT_MENU_BACKGROUND,
        ))?;
        let menu_foreground = Rgba::parse(palette_value(
            config.menu_foreground.as_ref(),
            colors.menu_foreground.as_ref(),
            DEFAULT_MENU_FOREGROUND,
        ))?;
        let accent = Rgba::parse(palette_value(
            config.accent.as_ref(),
            colors.accent.as_ref(),
            DEFAULT_ACCENT,
        ))?;
        let border = Rgba::parse(palette_value(
            config.border.as_ref(),
            colors.border.as_ref(),
            DEFAULT_BORDER,
        ))?;
        let optional = |user: Option<&String>, manifest: Option<&String>| -> Result<Option<Rgba>> {
            user.or(manifest)
                .map(|value| Rgba::parse(value))
                .transpose()
        };
        let hover_background = optional(
            config.hover_background.as_ref(),
            colors.hover_background.as_ref(),
        )?
        .unwrap_or_else(|| bar_foreground.with_alpha(0x28));
        let indicator =
            optional(config.indicator.as_ref(), colors.indicator.as_ref())?.unwrap_or(accent);
        let indicator_inactive = optional(
            config.indicator_inactive.as_ref(),
            colors.indicator_inactive.as_ref(),
        )?
        .unwrap_or_else(|| accent.with_alpha(0xb0));
        let selection =
            optional(config.selection.as_ref(), colors.selection.as_ref())?.unwrap_or(accent);
        let gradient = |base: Rgba| -> (Rgba, Rgba) {
            let white = Rgba {
                r: 255,
                g: 255,
                b: 255,
                a: base.a,
            };
            let black = Rgba {
                r: 0,
                g: 0,
                b: 0,
                a: base.a,
            };
            (
                base.mix(accent, 0.06).mix(white, 0.02),
                base.mix(black, 0.12),
            )
        };
        let (bar_background_top, bar_background_bottom) = gradient(bar_background);
        let (menu_background_top, menu_background_bottom) = gradient(menu_background);

        let mut theme = Self {
            dir,
            cache: HashMap::new(),
            cache_order: VecDeque::new(),
            svg_trees: HashMap::new(),
            bar_background,
            bar_background_top,
            bar_background_bottom,
            bar_foreground,
            menu_background,
            menu_background_top,
            menu_background_bottom,
            menu_foreground,
            accent,
            border,
            hover_background,
            indicator,
            indicator_inactive,
            selection,
            corner_radius,
            background_opacity: opacity,
        };

        if !composited {
            theme.bar_background = theme.bar_background.with_alpha(0xff);
            theme.bar_background_top = theme.bar_background_top.with_alpha(0xff);
            theme.bar_background_bottom = theme.bar_background_bottom.with_alpha(0xff);
            theme.menu_background = theme.menu_background.with_alpha(0xff);
            theme.menu_background_top = theme.menu_background_top.with_alpha(0xff);
            theme.menu_background_bottom = theme.menu_background_bottom.with_alpha(0xff);
            theme.background_opacity = 1.0;
        }

        Ok(theme)
    }

    pub fn outline_top(&self) -> Rgba {
        self.bar_foreground.with_alpha(0x48)
    }

    pub fn outline_bottom(&self) -> Rgba {
        // Still visible on a dark surface: the rim fades down, but does not
        // disappear into the background at the bottom.
        self.bar_foreground.with_alpha(0x28)
    }

    pub fn outline_top_focused(&self) -> Rgba {
        self.accent.with_alpha(0x70)
    }

    pub fn outline_bottom_focused(&self) -> Rgba {
        self.accent.with_alpha(0x38)
    }

    /// Whether the selected theme ships this SVG asset. Callers that have a
    /// built-in vector fallback can use this to tell "no asset" from the
    /// fallback shape `image` would otherwise return.
    pub fn has_asset(&self, name: &str) -> bool {
        self.dir
            .as_deref()
            .is_some_and(|dir| dir.join(format!("{name}.svg")).is_file())
    }

    /// Rasterise `name` at exactly `width` x `height`. `scale` only matters for
    /// SVGs whose own size should be respected; a stretchable asset ignores it
    /// because the caller already multiplied the size by the output scale.
    pub fn image(&mut self, name: &str, width: u16, height: u16) -> Option<Raster> {
        self.image_ref(name, width, height).cloned()
    }

    /// Borrow a cached asset without cloning its pixels. The bar background is
    /// the largest repeated upload; cloning it on every paint was a full
    /// framebuffer copy per frame.
    pub fn image_ref(&mut self, name: &str, width: u16, height: u16) -> Option<&Raster> {
        if width == 0 || height == 0 {
            return None;
        }

        let key = (name.to_string(), width, height);
        if self.cache.contains_key(&key) {
            if let Some(position) = self.cache_order.iter().position(|entry| entry == &key) {
                if let Some(entry) = self.cache_order.remove(position) {
                    self.cache_order.push_back(entry);
                }
            }
        } else {
            let mut raster = Raster::new(width, height);

            let drawn = self
                .dir
                .as_ref()
                .and_then(|dir| std::fs::read(dir.join(format!("{name}.svg"))).ok())
                .and_then(|bytes| self.render_svg(name, &bytes, &mut raster).ok());

            if drawn.is_none() {
                // No asset: draw the shape in code so the WM still has a usable
                // frame instead of an invisible window.
                self.draw_fallback(name, &mut raster);
            }

            self.cache_order.push_back(key.clone());
            self.cache.insert(key.clone(), raster);
            while self.cache_order.len() > THEME_CACHE_LIMIT {
                if let Some(oldest) = self.cache_order.pop_front() {
                    self.cache.remove(&oldest);
                }
            }
        }

        self.cache.get(&key)
    }

    fn render_svg(&mut self, name: &str, bytes: &[u8], raster: &mut Raster) -> Result<()> {
        if !self.svg_trees.contains_key(name) {
            let text = std::str::from_utf8(bytes).context("theme asset is not UTF-8")?;
            let text = self.expand_tokens(text);
            let options = resvg::usvg::Options {
                // Assets keep valid default colours so they also render in a
                // browser or editor; the injected classes recolour them from the
                // active palette at draw time.
                style_sheet: Some(self.stylesheet()),
                ..Default::default()
            };
            let tree =
                resvg::usvg::Tree::from_str(&text, &options).context("cannot parse theme asset")?;
            self.svg_trees.insert(name.to_string(), tree);
        }

        let tree = self
            .svg_trees
            .get(name)
            .expect("the tree was inserted if it was missing");
        let size = tree.size();
        if size.width() <= 0.0 || size.height() <= 0.0 {
            anyhow::bail!("theme asset has no size");
        }

        let sx = f32::from(raster.width) / size.width();
        let sy = f32::from(raster.height) / size.height();
        let transform = tiny_skia::Transform::from_scale(sx, sy);

        let mut pixmap = raster.pixmap().context("cannot map raster")?;
        resvg::render(tree, transform, &mut pixmap);
        Ok(())
    }

    /// Palette rules injected into every asset. Default colours in the SVG are
    /// presentation attributes, so these rules override them without making
    /// the file itself depend on Maverick.
    fn stylesheet(&self) -> String {
        format!(
            ".mv-fill-bar-bg{{fill:{bar_bg}}}             .mv-stop-bar-bg{{stop-color:{bar_bg}}}             .mv-stop-bar-top{{stop-color:{bar_top}}}             .mv-stop-bar-bottom{{stop-color:{bar_bottom}}}             .mv-fill-bar-fg{{fill:{bar_fg}}}             .mv-stroke-bar-fg{{stroke:{bar_fg}}}             .mv-fill-menu-bg{{fill:{menu_bg};fill-opacity:{menu_alpha}}}             .mv-stop-menu-bg{{stop-color:{menu_bg}}}             .mv-stop-menu-top{{stop-color:{menu_top}}}             .mv-stop-menu-bottom{{stop-color:{menu_bottom}}}             .mv-fill-menu-fg{{fill:{menu_fg}}}             .mv-stroke-menu-fg{{stroke:{menu_fg}}}             .mv-fill-accent{{fill:{accent}}}             .mv-fill-border{{fill:{border}}}             .mv-stroke-border{{stroke:{border}}}             .mv-fill-hover{{fill:{hover_bg};fill-opacity:{hover_alpha}}}             .mv-fill-indicator{{fill:{indicator}}}             .mv-fill-indicator-inactive{{fill:{indicator_inactive};fill-opacity:{indicator_inactive_alpha}}}             .mv-fill-selection{{fill:{selection};fill-opacity:{selection_alpha}}}             .mv-stroke-selection{{stroke:{selection}}}",
            bar_bg = self.bar_background.hex6(),
            bar_top = self.bar_background_top.hex6(),
            bar_bottom = self.bar_background_bottom.hex6(),
            bar_fg = self.bar_foreground.hex6(),
            menu_bg = self.menu_background.hex6(),
            menu_top = self.menu_background_top.hex6(),
            menu_bottom = self.menu_background_bottom.hex6(),
            menu_alpha = self.menu_background.alpha(),
            menu_fg = self.menu_foreground.hex6(),
            accent = self.accent.hex6(),
            border = self.border.hex6(),
            hover_bg = self.hover_background.hex6(),
            hover_alpha = self.hover_background.alpha(),
            indicator = self.indicator.hex6(),
            indicator_inactive = self.indicator_inactive.hex6(),
            indicator_inactive_alpha = self.indicator_inactive.alpha(),
            selection = self.selection.hex6(),
            selection_alpha = self.selection.alpha(),
        )
    }

    /// Substitute palette colours into an SVG. Shape, geometry and any
    /// per-surface opacity belong to the asset; every colour a theme owner may
    /// want to change comes from `[colors]` through these tokens. Custom themes
    /// may use either this or the `mv-*` classes.
    fn expand_tokens(&self, text: &str) -> String {
        let mut out = text.to_string();
        for (name, colour) in [
            ("bar_background", self.bar_background),
            ("bar_background_top", self.bar_background_top),
            ("bar_background_bottom", self.bar_background_bottom),
            ("bar_foreground", self.bar_foreground),
            ("menu_background", self.menu_background),
            ("menu_background_top", self.menu_background_top),
            ("menu_background_bottom", self.menu_background_bottom),
            ("menu_foreground", self.menu_foreground),
            ("accent", self.accent),
            ("border", self.border),
            ("hover_background", self.hover_background),
            ("indicator", self.indicator),
            ("indicator_inactive", self.indicator_inactive),
            ("selection", self.selection),
        ] {
            out = out.replace(&format!("{{{{{name}}}}}"), &colour.hex6());
        }

        out.replace("{{bar_alpha}}", &self.bar_background.alpha())
            .replace("{{menu_alpha}}", &self.menu_background.alpha())
            .replace("{{hover_alpha}}", &self.hover_background.alpha())
            .replace(
                "{{indicator_inactive_alpha}}",
                &self.indicator_inactive.alpha(),
            )
            .replace("{{selection_alpha}}", &self.selection.alpha())
    }

    /// Shapes drawn in code, used when the theme has no SVG for something.
    fn draw_fallback(&self, name: &str, raster: &mut Raster) {
        if matches!(
            name,
            "button-close" | "button-maximize" | "button-minimize" | "button-pin"
        ) {
            self.draw_button_glyph(name, raster);
            return;
        }

        let (top, bottom, radius) = match name {
            "bar" => (self.bar_background_top, self.bar_background_bottom, 0),
            "menu" => (
                self.menu_background_top,
                self.menu_background_bottom,
                self.corner_radius,
            ),
            "title" => (
                self.bar_background_top,
                self.bar_background_bottom,
                self.corner_radius,
            ),
            _ => (self.bar_background_top, self.bar_background_bottom, 0),
        };

        let Some(mut pixmap) = raster.pixmap() else {
            return;
        };

        let width = pixmap.width() as f32;
        let height = pixmap.height() as f32;
        let Some(shader) = tiny_skia::LinearGradient::new(
            tiny_skia::Point::from_xy(0.0, 0.0),
            tiny_skia::Point::from_xy(0.0, height.max(1.0)),
            vec![
                tiny_skia::GradientStop::new(0.0, top.to_tiny()),
                tiny_skia::GradientStop::new(1.0, bottom.to_tiny()),
            ],
            tiny_skia::SpreadMode::Pad,
            tiny_skia::Transform::identity(),
        ) else {
            return;
        };
        let paint = tiny_skia::Paint {
            shader,
            anti_alias: true,
            ..Default::default()
        };

        let rect = tiny_skia::Rect::from_xywh(0.0, 0.0, width, height);
        let Some(rect) = rect else { return };

        if radius == 0 {
            pixmap.fill_rect(rect, &paint, tiny_skia::Transform::identity(), None);
            return;
        }

        let r = f32::from(radius).min(width / 2.0).min(height / 2.0);
        let Some(path) = rounded_rect(0.0, 0.0, width, height, r) else {
            return;
        };

        pixmap.fill_path(
            &path,
            &paint,
            tiny_skia::FillRule::Winding,
            tiny_skia::Transform::identity(),
            None,
        );
    }

    /// A close, maximise or minimise glyph drawn as strokes, so the buttons are
    /// still readable without a theme installed. The old fallback filled the
    /// whole button with the foreground colour, which looked like three grey
    /// squares.
    fn draw_button_glyph(&self, name: &str, raster: &mut Raster) {
        let Some(mut pixmap) = raster.pixmap() else {
            return;
        };

        let width = pixmap.width() as f32;
        let height = pixmap.height() as f32;
        let short = width.min(height);
        let inset = (short * 0.30).max(2.0);
        let (x0, y0) = (inset, inset);
        let (x1, y1) = (width - inset, height - inset);

        let mut paint = tiny_skia::Paint::default();
        paint.set_color(self.bar_foreground.to_tiny());
        paint.anti_alias = true;

        let stroke = tiny_skia::Stroke {
            width: (short * 0.09).max(1.0),
            line_cap: tiny_skia::LineCap::Round,
            line_join: tiny_skia::LineJoin::Round,
            ..Default::default()
        };

        let mut builder = tiny_skia::PathBuilder::new();
        match name {
            "button-close" => {
                builder.move_to(x0, y0);
                builder.line_to(x1, y1);
                builder.move_to(x1, y0);
                builder.line_to(x0, y1);
            }
            "button-minimize" => {
                let y = (y0 + y1) / 2.0;
                builder.move_to(x0, y);
                builder.line_to(x1, y);
            }
            "button-maximize" => {
                builder.move_to(x0, y0);
                builder.line_to(x1, y0);
                builder.line_to(x1, y1);
                builder.line_to(x0, y1);
                builder.close();
            }
            "button-pin" => {
                builder.move_to(x0 + (x1 - x0) * 0.55, y0);
                builder.line_to(x1, y0 + (y1 - y0) * 0.45);
                builder.move_to(x0, y1);
                builder.line_to(x0 + (x1 - x0) * 0.55, y0 + (y1 - y0) * 0.45);
            }
            _ => return,
        }

        let Some(path) = builder.finish() else {
            return;
        };

        pixmap.stroke_path(
            &path,
            &paint,
            &stroke,
            tiny_skia::Transform::identity(),
            None,
        );
    }
}

/// A rounded rectangle as a path. tiny-skia has no rounded-rect type, so the
/// arcs are emitted as quadratics, which is visually identical at these radii.
/// A superellipse squircle stretched to `w` x `h`.
///
/// `|x|^2.65 + |y|^2.65 = 1` is the curve fitted from the Meego/N9 Inkscape
/// launcher icon. It is rounder than the old exponent-4 shape, which had
/// visibly square shoulders, but is not a plain ellipse.
pub fn squircle_rect(x: f32, y: f32, w: f32, h: f32) -> Option<tiny_skia::Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let cx = x + w / 2.0;
    let cy = y + h / 2.0;
    let rx = w / 2.0;
    let ry = h / 2.0;
    let exponent = 2.0 / 2.65;
    let steps = 96usize;

    let mut builder = tiny_skia::PathBuilder::new();
    for step in 0..=steps {
        let angle = std::f32::consts::TAU * step as f32 / steps as f32;
        let cos = angle.cos();
        let sin = angle.sin();
        let px = cx + rx * cos.abs().powf(exponent) * cos.signum();
        let py = cy + ry * sin.abs().powf(exponent) * sin.signum();
        if step == 0 {
            builder.move_to(px, py);
        } else {
            builder.line_to(px, py);
        }
    }
    builder.close();
    builder.finish()
}

/// The colour of the thin inner rim on menus, popups and frames. The Meego
/// icon uses a white-to-black gradient at 25%; the gradient is intentionally
/// left out here, but the rim itself is part of the visual language.
pub fn outline_colour(theme: &Theme) -> Rgba {
    theme.bar_foreground.with_alpha(0x40)
}

/// Which edge of a surface is attached to its parent/bar. Attached edges must
/// not get a second outline where the parent already has one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OmitEdge {
    None,
    Top,
    Right,
    Bottom,
    Left,
}

/// Fill a rectangle with a vertical colour gradient. Used for the subtle
/// accent tint on a focused title bar.
pub fn paint_vertical_gradient(
    canvas: &mut Raster,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    top: Rgba,
    bottom: Rgba,
) {
    if width <= 0.0 || height <= 0.0 {
        return;
    }
    let Some(shader) = tiny_skia::LinearGradient::new(
        tiny_skia::Point::from_xy(x, y),
        tiny_skia::Point::from_xy(x, y + height),
        vec![
            tiny_skia::GradientStop::new(0.0, top.to_tiny()),
            tiny_skia::GradientStop::new(1.0, bottom.to_tiny()),
        ],
        tiny_skia::SpreadMode::Pad,
        tiny_skia::Transform::identity(),
    ) else {
        return;
    };
    let Some(rect) = tiny_skia::Rect::from_xywh(x, y, width, height) else {
        return;
    };
    let Some(mut pixmap) = canvas.pixmap() else {
        return;
    };
    let paint = tiny_skia::Paint {
        shader,
        anti_alias: true,
        ..Default::default()
    };
    pixmap.fill_rect(rect, &paint, tiny_skia::Transform::identity(), None);
}

/// Outline a window surface with the same per-corner squircle contour as its
/// X Shape mask. The stroke is centred on the contour and clipped by the
/// window shape, leaving a one-pixel rim on the inside.
#[allow(clippy::too_many_arguments)]
pub fn paint_surface_outline(
    canvas: &mut Raster,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    radii: [f32; 4],
    thickness: f32,
    colour: Rgba,
) {
    paint_surface_outline_edges(
        canvas,
        x,
        y,
        width,
        height,
        radii,
        thickness,
        colour,
        OmitEdge::None,
    );
}

#[allow(clippy::too_many_arguments)]
pub fn paint_surface_outline_edges(
    canvas: &mut Raster,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    radii: [f32; 4],
    thickness: f32,
    colour: Rgba,
    omit: OmitEdge,
) {
    if width <= 0.0 || height <= 0.0 || thickness <= 0.0 {
        return;
    }
    let Some(path) = outline_path(x, y, width, height, radii, omit) else {
        return;
    };
    let Some(mut pixmap) = canvas.pixmap() else {
        return;
    };
    let mut paint = tiny_skia::Paint::default();
    paint.set_color(tiny_skia::Color::from_rgba8(
        colour.r, colour.g, colour.b, colour.a,
    ));
    paint.anti_alias = true;
    let stroke = tiny_skia::Stroke {
        width: 2.0 * thickness,
        line_join: tiny_skia::LineJoin::Round,
        ..Default::default()
    };
    pixmap.stroke_path(
        &path,
        &paint,
        &stroke,
        tiny_skia::Transform::identity(),
        None,
    );
}

#[allow(clippy::too_many_arguments)]
pub fn paint_surface_outline_gradient(
    canvas: &mut Raster,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    radii: [f32; 4],
    thickness: f32,
    top: Rgba,
    bottom: Rgba,
    omit: OmitEdge,
) {
    if width <= 0.0 || height <= 0.0 || thickness <= 0.0 {
        return;
    }
    let Some(path) = outline_path(x, y, width, height, radii, omit) else {
        return;
    };
    let Some(shader) = tiny_skia::LinearGradient::new(
        tiny_skia::Point::from_xy(x, y),
        tiny_skia::Point::from_xy(x, y + height),
        vec![
            tiny_skia::GradientStop::new(0.0, top.to_tiny()),
            tiny_skia::GradientStop::new(1.0, bottom.to_tiny()),
        ],
        tiny_skia::SpreadMode::Pad,
        tiny_skia::Transform::identity(),
    ) else {
        return;
    };
    let Some(mut pixmap) = canvas.pixmap() else {
        return;
    };
    let paint = tiny_skia::Paint {
        shader,
        anti_alias: true,
        ..Default::default()
    };
    let stroke = tiny_skia::Stroke {
        width: 2.0 * thickness,
        line_join: tiny_skia::LineJoin::Round,
        ..Default::default()
    };
    pixmap.stroke_path(
        &path,
        &paint,
        &stroke,
        tiny_skia::Transform::identity(),
        None,
    );
}

fn outline_path(
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    radii: [f32; 4],
    omit: OmitEdge,
) -> Option<tiny_skia::Path> {
    if omit == OmitEdge::None {
        squircle_path(x, y, width, height, radii)
    } else {
        squircle_path_omitting(x, y, width, height, radii, omit)
    }
}

/// Build the per-corner squircle contour used for outlines and filled
/// surfaces. `radii` is top-left, top-right, bottom-right, bottom-left.
pub fn squircle_path(x: f32, y: f32, w: f32, h: f32, radii: [f32; 4]) -> Option<tiny_skia::Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let clamp = |r: f32| r.max(0.0).min(w / 2.0).min(h / 2.0);
    let [tl, tr, br, bl] = [
        clamp(radii[0]),
        clamp(radii[1]),
        clamp(radii[2]),
        clamp(radii[3]),
    ];
    let steps = 18usize;
    let mut builder = tiny_skia::PathBuilder::new();
    builder.move_to(x + tl, y);
    builder.line_to(x + w - tr, y);
    for step in 1..=steps {
        let edge = tr * step as f32 / steps as f32;
        builder.line_to(x + w - corner_offset(edge, tr), y + edge);
    }
    builder.line_to(x + w, y + h - br);
    for step in 1..=steps {
        let edge = br * (1.0 - step as f32 / steps as f32);
        builder.line_to(x + w - corner_offset(edge, br), y + h - edge);
    }
    builder.line_to(x + bl, y + h);
    for step in 1..=steps {
        let edge = bl * step as f32 / steps as f32;
        builder.line_to(x + corner_offset(edge, bl), y + h - edge);
    }
    builder.line_to(x, y + tl);
    for step in 1..=steps {
        let edge = tl * (1.0 - step as f32 / steps as f32);
        builder.line_to(x + corner_offset(edge, tl), y + edge);
    }
    builder.close();
    builder.finish()
}

fn squircle_path_omitting(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radii: [f32; 4],
    omit: OmitEdge,
) -> Option<tiny_skia::Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let clamp = |r: f32| r.max(0.0).min(w / 2.0).min(h / 2.0);
    let [tl, tr, br, bl] = [
        clamp(radii[0]),
        clamp(radii[1]),
        clamp(radii[2]),
        clamp(radii[3]),
    ];
    let top = omit != OmitEdge::Top;
    let right = omit != OmitEdge::Right;
    let bottom = omit != OmitEdge::Bottom;
    let left = omit != OmitEdge::Left;
    let steps = 18usize;

    let mut segments: Vec<Option<Vec<(f32, f32)>>> = Vec::with_capacity(8);
    segments.push(top.then(|| vec![(x + tl, y), (x + w - tr, y)]));
    segments.push((top && right).then(|| {
        (0..=steps)
            .map(|step| {
                let edge = tr * step as f32 / steps as f32;
                (x + w - corner_offset(edge, tr), y + edge)
            })
            .collect()
    }));
    segments.push(right.then(|| vec![(x + w, y + tr), (x + w, y + h - br)]));
    segments.push((right && bottom).then(|| {
        (0..=steps)
            .map(|step| {
                let edge = br * (1.0 - step as f32 / steps as f32);
                (x + w - corner_offset(edge, br), y + h - edge)
            })
            .collect()
    }));
    segments.push(bottom.then(|| vec![(x + w - br, y + h), (x + bl, y + h)]));
    segments.push((bottom && left).then(|| {
        (0..=steps)
            .map(|step| {
                let edge = bl * step as f32 / steps as f32;
                (x + corner_offset(edge, bl), y + h - edge)
            })
            .collect()
    }));
    segments.push(left.then(|| vec![(x, y + h - bl), (x, y + tl)]));
    segments.push((left && top).then(|| {
        (0..=steps)
            .map(|step| {
                let edge = tl * (1.0 - step as f32 / steps as f32);
                (x + corner_offset(edge, tl), y + edge)
            })
            .collect()
    }));

    let mut builder = tiny_skia::PathBuilder::new();
    let mut previous = false;
    for segment in segments.into_iter().flatten() {
        let Some(first) = segment.first().copied() else {
            previous = false;
            continue;
        };
        if previous {
            builder.line_to(first.0, first.1);
        } else {
            builder.move_to(first.0, first.1);
        }
        for (px, py) in segment.iter().skip(1) {
            builder.line_to(*px, *py);
        }
        previous = true;
    }
    builder.finish()
}

fn corner_offset(edge: f32, radius: f32) -> f32 {
    if radius <= 0.0 || edge >= radius {
        return 0.0;
    }
    let q = (radius - edge) / radius;
    radius * (1.0 - (1.0 - q.powf(2.65)).powf(1.0 / 2.65))
}

/// Pixel damage between two rasters. Consecutive changed rows are merged when
/// their horizontal spans overlap or touch, which keeps a hovered menu row or a
/// hovering bar item to one upload instead of one request per row.
pub fn raster_damage(previous: &Raster, current: &Raster) -> Vec<(i32, i32, u16, u16)> {
    if previous.width != current.width || previous.height != current.height {
        return if current.width > 0 && current.height > 0 {
            vec![(0, 0, current.width, current.height)]
        } else {
            Vec::new()
        };
    }
    if previous.data == current.data {
        return Vec::new();
    }
    let width = usize::from(current.width);
    let mut out: Vec<(i32, i32, u16, u16)> = Vec::new();
    let mut open: Option<(usize, usize, usize, usize)> = None;
    // One cheap pass over the rows first. When enough of them differ, the
    // result can only be one full upload, and scanning every pixel of a strip
    // that a pulse ring is moving across would be wasted work.
    let mut changed_rows = 0usize;
    for y in 0..usize::from(current.height) {
        let start = y * width * 4;
        if previous.data[start..start + width * 4] != current.data[start..start + width * 4] {
            changed_rows += 1;
        }
    }
    if changed_rows * 100 >= usize::from(current.height) * 60 {
        return vec![(0, 0, current.width, current.height)];
    }

    for y in 0..usize::from(current.height) {
        let start = y * width * 4;
        let end = start + width * 4;
        let old = &previous.data[start..end];
        let new = &current.data[start..end];
        // Most rows of a chrome surface are byte-identical between frames (a
        // clock tick changes a glyph, a hover changes one pill). Comparing a
        // row with `memcmp` is vectorised and an order of magnitude cheaper
        // than the per-pixel loop below, which then runs only for rows that
        // actually changed.
        if old == new {
            if let Some(run) = open.take() {
                out.push((
                    run.0 as i32,
                    run.1 as i32,
                    (run.2 - run.0 + 1) as u16,
                    (run.3 - run.1 + 1) as u16,
                ));
            }
            continue;
        }
        let mut first = None;
        let mut last = 0usize;
        // Compare the row in eight-byte chunks: two pixels at a time, which
        // halves the number of comparisons and, more importantly, lets the
        // compiler emit a single load-compare per chunk instead of a slice
        // comparison per pixel. A moving pulse ring changes most rows, so this
        // scan is on the animation path.
        for (index, (old_chunk, new_chunk)) in
            old.chunks_exact(8).zip(new.chunks_exact(8)).enumerate()
        {
            if old_chunk == new_chunk {
                continue;
            }
            let pixel = index * 2;
            let head = pixel * 4;
            let first_differs = old[head..head + 4] != new[head..head + 4];
            let second_differs = old[head + 4..head + 8] != new[head + 4..head + 8];
            let chunk_first = if first_differs { pixel } else { pixel + 1 };
            let chunk_last = if second_differs { pixel + 1 } else { pixel };
            first.get_or_insert(chunk_first);
            last = chunk_last;
        }
        if width % 2 == 1 {
            // An odd-width row has one pixel the chunk pass cannot reach.
            let pixel = width - 1;
            let at = pixel * 4;
            if old[at..at + 4] != new[at..at + 4] {
                first.get_or_insert(pixel);
                last = pixel;
            }
        }
        let Some(first) = first else {
            if let Some(run) = open.take() {
                out.push((
                    run.0 as i32,
                    run.1 as i32,
                    (run.2 - run.0 + 1) as u16,
                    (run.3 - run.1 + 1) as u16,
                ));
            }
            continue;
        };
        match &mut open {
            Some(run)
                if y == run.1 + run.3 - run.1 + 1 && first <= run.2 + 1 && last + 1 >= run.0 =>
            {
                run.0 = run.0.min(first);
                run.2 = run.2.max(last);
                run.3 = y;
            }
            _ => {
                if let Some(run) = open.take() {
                    out.push((
                        run.0 as i32,
                        run.1 as i32,
                        (run.2 - run.0 + 1) as u16,
                        (run.3 - run.1 + 1) as u16,
                    ));
                }
                open = Some((first, y, last, y));
            }
        }
    }
    if let Some(run) = open {
        out.push((
            run.0 as i32,
            run.1 as i32,
            (run.2 - run.0 + 1) as u16,
            (run.3 - run.1 + 1) as u16,
        ));
    }
    out
}

/// Copy a tight RGBA rectangle out of a larger raster for a partial upload.
pub fn raster_region(raster: &Raster, x: i32, y: i32, width: u16, height: u16) -> Vec<u8> {
    let mut data = Vec::with_capacity(usize::from(width) * usize::from(height) * 4);
    for row in 0..usize::from(height) {
        let source = ((y as usize + row) * usize::from(raster.width) + x as usize) * 4;
        data.extend_from_slice(&raster.data[source..source + usize::from(width) * 4]);
    }
    data
}

/// `value / 255`, rounded down, without a division.
///
/// The divisor is always the alpha of a pixel, so a `/ 255` here compiles to a
/// real 32-bit divide — tens of cycles in the innermost loop of every glyph,
/// icon and decoration blit. The multiply-shift form is exact for every input
/// up to `255 * 255` and gives bit-identical results to the divide, so the
/// rendered pixels do not change.
#[inline]
pub fn div255(value: u32) -> u32 {
    // 0x8081 / 2^23 == 1/255 for this range.
    (value * 0x8081) >> 23
}

/// A rectangle with superellipse corners of a fixed radius. Unlike
/// [`squircle_rect`] this keeps straight edges, so wide menu rows and bars do
/// not turn into ovals.
pub fn squircle_surface(x: f32, y: f32, w: f32, h: f32, radius: f32) -> Option<tiny_skia::Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let r = radius.max(0.0).min(w / 2.0).min(h / 2.0);
    let steps = 18usize;
    let mut builder = tiny_skia::PathBuilder::new();
    builder.move_to(x + r, y);
    builder.line_to(x + w - r, y);
    for step in 1..=steps {
        let edge = r * step as f32 / steps as f32;
        builder.line_to(x + w - corner_offset(edge, r), y + edge);
    }
    builder.line_to(x + w, y + h - r);
    for step in 1..=steps {
        let edge = r * (1.0 - step as f32 / steps as f32);
        builder.line_to(x + w - corner_offset(edge, r), y + h - edge);
    }
    builder.line_to(x + r, y + h);
    for step in 1..=steps {
        let edge = r * step as f32 / steps as f32;
        builder.line_to(x + corner_offset(edge, r), y + h - edge);
    }
    builder.line_to(x, y + r);
    for step in 1..=steps {
        let edge = r * (1.0 - step as f32 / steps as f32);
        builder.line_to(x + corner_offset(edge, r), y + edge);
    }
    builder.close();
    builder.finish()
}

pub fn rounded_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    let r = r.min(w / 2.0).min(h / 2.0);
    let (x0, y0, x1, y1) = (x, y, x + w, y + h);

    let mut builder = tiny_skia::PathBuilder::new();
    builder.move_to(x0 + r, y0);
    builder.line_to(x1 - r, y0);
    builder.quad_to(x1, y0, x1, y0 + r);
    builder.line_to(x1, y1 - r);
    builder.quad_to(x1, y1, x1 - r, y1);
    builder.line_to(x0 + r, y1);
    builder.quad_to(x0, y1, x0, y1 - r);
    builder.line_to(x0, y0 + r);
    builder.quad_to(x0, y0, x0 + r, y0);
    builder.close();
    builder.finish()
}

fn load_manifest(dir: &Path) -> Option<ThemeManifest> {
    let path = dir.join("theme.toml");
    let text = std::fs::read_to_string(&path).ok()?;
    match toml::from_str(&text) {
        Ok(manifest) => Some(manifest),
        Err(err) => {
            tracing::warn!(path = %path.display(), %err, "cannot parse theme manifest");
            None
        }
    }
}

fn palette_value<'a>(
    user: Option<&'a String>,
    theme: Option<&'a String>,
    default: &'a str,
) -> &'a str {
    user.or(theme).map(String::as_str).unwrap_or(default)
}

fn resolve_theme_dir(name: &str) -> Option<PathBuf> {
    let candidate = Path::new(name);
    if candidate.is_dir() {
        return Some(candidate.to_path_buf());
    }

    let mut roots = Vec::new();
    if let Some(config) = std::env::var_os("XDG_CONFIG_HOME") {
        roots.push(PathBuf::from(config).join("maverick").join("themes"));
    } else if let Some(home) = std::env::var_os("HOME") {
        roots.push(PathBuf::from(home).join(".config/maverick/themes"));
    }
    if let Some(data) = std::env::var_os("XDG_DATA_HOME") {
        roots.push(PathBuf::from(data).join("maverick/themes"));
    } else if let Some(home) = std::env::var_os("HOME") {
        roots.push(PathBuf::from(home).join(".local/share/maverick/themes"));
    }
    roots.push(PathBuf::from("/usr/local/share/maverick/themes"));
    roots.push(PathBuf::from("/usr/share/maverick/themes"));

    // Running straight from a checkout (`target/release/maverick`) should use
    // the SVGs in `themes/` without an install step. An installed binary hits
    // the `../share` candidate or the system paths above.
    if let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    {
        for relative in ["themes", "../../themes", "../share/maverick/themes"] {
            roots.push(exe_dir.join(relative));
        }
    }

    for root in roots {
        let dir = root.join(name);
        if dir.is_dir() {
            return Some(dir);
        }
    }

    None
}

#[cfg(test)]
mod div255_tests {
    use super::div255;

    #[test]
    fn dividing_by_255_matches_the_arithmetic_division() {
        for value in 0..=(255 * 255) {
            assert_eq!(div255(value), value / 255, "value {value}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_palette_is_used_and_user_colors_override_it() {
        let dir = std::env::temp_dir().join(format!("maverick-theme-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("theme.toml"),
            "name = \"Test\"\n\n[colors]\nbar_background = \"#112233\"\nbar_foreground = \"#445566\"\nmenu_background = \"#778899\"\nmenu_foreground = \"#aabbcc\"\naccent = \"#010203\"\nbackground_opacity = 0.5\n",
        )
        .unwrap();

        let config = ThemeConfig {
            name: dir.to_string_lossy().into_owned(),
            ..ThemeConfig::default()
        };
        let theme = Theme::load(&config, 8, true).unwrap();
        assert_eq!(theme.bar_foreground, Rgba::parse("#445566").unwrap());
        assert_eq!(theme.menu_background, Rgba::parse("#778899").unwrap());
        assert_eq!(theme.accent, Rgba::parse("#010203").unwrap());
        assert_eq!(theme.bar_background.a, 255);
        assert_eq!(theme.background_opacity, 0.5);
        assert_eq!(
            theme.hover_background,
            theme.bar_foreground.with_alpha(0x28)
        );
        assert_eq!(theme.indicator, theme.accent);
        assert_eq!(theme.indicator_inactive, theme.accent.with_alpha(0xb0));
        assert_eq!(theme.selection, theme.accent);

        let override_config = ThemeConfig {
            accent: Some("#abcdef".into()),
            ..config
        };
        let theme = Theme::load(&override_config, 8, true).unwrap();
        assert_eq!(theme.accent, Rgba::parse("#abcdef").unwrap());

        let rendered = theme.expand_tokens(
            "<rect fill=\"{{bar_background}}\" stroke=\"{{accent}}\"/>\
             <stop stop-opacity=\"{{bar_alpha}}\"/>\
             <rect fill=\"{{hover_background}}\" fill-opacity=\"{{hover_alpha}}\"/>",
        );
        assert!(rendered.contains("fill=\"#112233\""));
        assert!(rendered.contains("stroke=\"#abcdef\""));
        assert!(rendered.contains("stop-opacity=\"1.000\""));
        assert!(rendered.contains("fill=\"#445566\""));
        assert!(rendered.contains("fill-opacity=\"0.157\""));

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn asset_classes_are_recoloured_from_the_palette() {
        let dir =
            std::env::temp_dir().join(format!("maverick-theme-class-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("start.svg"),
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16" class="mv-fill-accent" fill="#000000"/></svg>"##,
        )
        .unwrap();

        let config = ThemeConfig {
            name: dir.to_string_lossy().into_owned(),
            accent: Some("#010203".into()),
            ..ThemeConfig::default()
        };
        let mut theme = Theme::load(&config, 8, true).unwrap();
        let icon = theme.image("start", 16, 16).unwrap();
        let pixel = &icon.data[(8 * 16 + 8) * 4..][..4];
        assert_eq!(pixel, [1, 2, 3, 255]);

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn damage_merges_changed_rows_and_extracts_them() {
        let before = Raster::new(8, 4);
        let mut after = before.clone();
        for y in 1..3 {
            for x in 2..4 {
                let at = (y * 8 + x) * 4;
                after.data[at..at + 4].copy_from_slice(&[255, 0, 0, 255]);
            }
        }

        let damage = raster_damage(&before, &after);
        assert_eq!(damage, vec![(2, 1, 2, 2)]);

        let region = raster_region(&after, 2, 1, 2, 2);
        assert_eq!(region, [255, 0, 0, 255].repeat(4));
    }

    #[test]
    fn damage_is_empty_for_identical_rasters() {
        let raster = Raster::new(5, 3);
        assert!(raster_damage(&raster, &raster.clone()).is_empty());
    }

    #[test]
    fn damage_covers_every_changed_pixel() {
        // Deterministic pseudo-random content: scroll-like frames change most
        // rows, with different horizontal spans per row.
        let width = 37u16;
        let height = 29u16;
        let mut state = 0x1234_5678_9abc_def0u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut before = Raster::new(width, height);
        for (index, byte) in before.data.iter_mut().enumerate() {
            *byte = (index as u8).wrapping_mul(31).wrapping_add(7);
        }
        let mut after = before.clone();
        for y in 0..height {
            let left = (next() % u64::from(width)) as usize;
            let right = left + (next() % u64::from(width - left as u16)) as usize;
            for x in left..=right.min(usize::from(width) - 1) {
                let at = (usize::from(y) * usize::from(width) + x) * 4;
                let value = next() as u8;
                after.data[at..at + 4].copy_from_slice(&[
                    value,
                    value.wrapping_add(1),
                    value.wrapping_add(2),
                    255,
                ]);
            }
        }

        let damage = raster_damage(&before, &after);
        let mut covered = vec![false; usize::from(width) * usize::from(height)];
        for (x, y, w, h) in &damage {
            for row in 0..usize::from(*h) {
                for col in 0..usize::from(*w) {
                    covered[(*y as usize + row) * usize::from(width) + *x as usize + col] = true;
                }
            }
            let region = raster_region(&after, *x, *y, *w, *h);
            assert_eq!(region.len(), usize::from(*w) * usize::from(*h) * 4);
        }
        for y in 0..usize::from(height) {
            for x in 0..usize::from(width) {
                let at = (y * usize::from(width) + x) * 4;
                if before.data[at..at + 4] != after.data[at..at + 4] {
                    assert!(
                        covered[y * usize::from(width) + x],
                        "changed pixel {x},{y} not covered"
                    );
                }
            }
        }
    }

    #[test]
    fn damage_is_full_when_the_size_changes() {
        let before = Raster::new(4, 4);
        let after = Raster::new(6, 2);
        assert_eq!(raster_damage(&before, &after), vec![(0, 0, 6, 2)]);
        assert!(raster_damage(&after, &Raster::new(0, 0)).is_empty());
    }
}
