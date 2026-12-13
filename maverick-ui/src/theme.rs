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

pub use crate::metrics::{
    Animations, AnimationsPatch, Bar, BarPatch, Calendar, CalendarPatch, Dock, DockPatch, Flash,
    FlashPatch, Frame, FramePatch, Launcher, LauncherPatch, Metrics, MetricsPatch, Panel,
    PanelPatch, Placeholder, PlaceholderPatch, Popup, PopupPatch, Radii, Ring, RingPatch,
    Thumbnail, ThumbnailPatch,
};
pub use crate::shape::Roundness;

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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar_foreground_dim: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar_foreground_muted: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar_foreground_disabled: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar_foreground_off: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub menu_foreground_faint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub menu_foreground_dim: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub menu_foreground_muted: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub menu_foreground_quiet: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title_foreground_unfocused: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outline_top: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outline_bottom: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outline_top_focused: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outline_bottom_focused: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub divider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub panel_background: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scrollbar_track: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scrollbar_thumb: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub placeholder_background: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub placeholder_foreground: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title_tint_top: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title_tint_bottom: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pin_accent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ring: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ring_edge: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub calendar_today: Option<String>,
    /// Painted surfaces: colour, gradient or SVG asset per element.
    pub paint: PaintConfig,
    /// Sizes and proportions: see [`Metrics`].
    pub metrics: MetricsPatch,
    /// Animation timings: see [`Animations`].
    pub animation: AnimationsPatch,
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
            bar_foreground_dim: None,
            bar_foreground_muted: None,
            bar_foreground_disabled: None,
            bar_foreground_off: None,
            menu_foreground_faint: None,
            menu_foreground_dim: None,
            menu_foreground_muted: None,
            menu_foreground_quiet: None,
            title_foreground_unfocused: None,
            outline_top: None,
            outline_bottom: None,
            outline_top_focused: None,
            outline_bottom_focused: None,
            divider: None,
            panel_background: None,
            scrollbar_track: None,
            scrollbar_thumb: None,
            placeholder_background: None,
            placeholder_foreground: None,
            title_tint_top: None,
            title_tint_bottom: None,
            pin_accent: None,
            ring: None,
            ring_edge: None,
            calendar_today: None,
            paint: PaintConfig::default(),
            metrics: MetricsPatch::default(),
            animation: AnimationsPatch::default(),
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
    metrics: MetricsPatch,
    animation: AnimationsPatch,
    paint: PaintConfig,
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
    bar_foreground_dim: Option<String>,
    bar_foreground_muted: Option<String>,
    bar_foreground_disabled: Option<String>,
    bar_foreground_off: Option<String>,
    menu_foreground_faint: Option<String>,
    menu_foreground_dim: Option<String>,
    menu_foreground_muted: Option<String>,
    menu_foreground_quiet: Option<String>,
    title_foreground_unfocused: Option<String>,
    outline_top: Option<String>,
    outline_bottom: Option<String>,
    outline_top_focused: Option<String>,
    outline_bottom_focused: Option<String>,
    divider: Option<String>,
    panel_background: Option<String>,
    scrollbar_track: Option<String>,
    scrollbar_thumb: Option<String>,
    placeholder_background: Option<String>,
    placeholder_foreground: Option<String>,
    title_tint_top: Option<String>,
    title_tint_bottom: Option<String>,
    pin_accent: Option<String>,
    ring: Option<String>,
    ring_edge: Option<String>,
    calendar_today: Option<String>,
}

/// The identity of a cached icon mask: the box, the corner fraction in
/// thousandths and the curve in bits.
type MaskKey = (u16, u16, u32, u64);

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

/// How an SVG asset fills the box it is drawn into.
///
/// This is the one thing about artwork a theme cannot express by drawing it
/// correctly, so it is a setting rather than an assumption:
///
/// * [`Fit::Stretch`] — fill the box exactly, scaling x and y independently.
///   Correct for artwork that is *meant* to stretch, which is why it is the
///   default: a background gradient designed as 8x32 has to become 1920x32.
///   Wrong for a logo or an icon, which becomes distorted.
/// * [`Fit::Contain`] — scale both axes by the same factor so the artwork fits
///   inside the box, centred. Nothing is ever distorted or cropped; the
///   leftover space is transparent.
///
/// A square asset in a square box looks the same either way, so a theme only
/// has to think about this when the box is not square.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Fit {
    /// Fill the box, scaling each axis independently. The default.
    #[default]
    Stretch,
    /// Scale uniformly to fit inside the box, centred. Never distorts, never
    /// crops.
    Contain,
}

impl Fit {
    /// The source rectangle and destination offset for an asset of `source`
    /// drawn into `width` x `height`.
    ///
    /// Returns the uniform scale and the destination origin, so the caller can
    /// build one transform: `Stretch` scales x and y independently from the
    /// origin, `Contain` scales both by the smaller factor and centres the
    /// result.
    fn placement(self, source: (f32, f32), width: f32, height: f32) -> (f32, f32, f32, f32) {
        let (sw, sh) = source;
        match self {
            Fit::Stretch => (width / sw, height / sh, 0.0, 0.0),
            Fit::Contain => {
                let scale = (width / sw).min(height / sh);
                let drawn = (sw * scale, sh * scale);
                (
                    scale,
                    scale,
                    (width - drawn.0) / 2.0,
                    (height - drawn.1) / 2.0,
                )
            }
        }
    }
}

/// What paints a themed surface: a flat colour, a gradient, or an SVG asset.
///
/// Every element that is not text accepts all three, because they answer
/// different design questions: a colour is a palette decision, a gradient makes
/// a surface feel lit, and an asset lets a theme ship artwork. Which one is used
/// is configuration, never a constant in the drawing code.
#[derive(Debug, Clone, PartialEq)]
pub enum Paint {
    Colour(Rgba),
    /// A linear gradient between two colours.
    Gradient {
        from: Rgba,
        to: Rgba,
        /// Degrees, clockwise from "top to bottom". The shipped vertical
        /// gradient is 90 and is what a theme gets when it omits the angle.
        angle: f32,
    },
    /// An SVG in the theme directory, rasterised to the element's own box.
    /// A theme without that file gets the surface's fallback colour.
    Asset(String, Fit),
    /// The surface's artwork if the theme ships it, else the vector shape this
    /// WM draws for it in code. This is what the full-surface backgrounds use,
    /// so a theme with no assets still looks like the built-in one.
    Builtin(String, Fit),
}

impl Paint {
    /// The single colour a surface falls back to when its asset is not in the
    /// theme directory, and when a caller needs one flat pixel.
    fn flat(&self, fallback: Rgba) -> Rgba {
        match self {
            Paint::Colour(colour) => *colour,
            Paint::Gradient { from, .. } => *from,
            Paint::Asset(..) | Paint::Builtin(..) => fallback,
        }
    }
}

/// The configuration form of [`Paint`].
///
/// Either a colour string, or a table with exactly one of `color`, `from`/`to`
/// or `asset`:
///
/// ```toml
/// [paint]
/// hover = "#d8dee928"
/// selection = { from = "#4c9aff", to = "#2a6fd0", angle = 90.0 }
/// placeholder = { asset = "placeholder" }
/// ```
#[derive(Debug, Clone, PartialEq, serde::Serialize, Deserialize)]
#[serde(untagged)]
pub enum PaintSpec {
    Colour(String),
    Table(PaintTable),
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PaintTable {
    pub color: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    /// Degrees, clockwise. Defaults to 90, top to bottom.
    pub angle: Option<f32>,
    /// An SVG file in the theme directory, without the extension.
    pub asset: Option<String>,
    /// How that artwork fills the element's box: `stretch` (the default) or
    /// `contain`, which never distorts or crops.
    pub fit: Option<Fit>,
}

impl Paint {
    /// Resolve a configuration entry. `fallback` is the palette colour the
    /// surface already has, so a theme that only sets colours needs no entry
    /// here at all.
    pub fn resolve(spec: Option<&PaintSpec>, fallback: Rgba) -> Result<Self> {
        let Some(spec) = spec else {
            return Ok(Paint::Colour(fallback));
        };
        match spec {
            PaintSpec::Colour(text) => Ok(Paint::Colour(Rgba::parse(text)?)),
            PaintSpec::Table(table) => {
                if let Some(asset) = table.asset.as_ref().filter(|asset| !asset.is_empty()) {
                    return Ok(Paint::Asset(asset.clone(), table.fit.unwrap_or_default()));
                }
                let from = table
                    .from
                    .as_ref()
                    .or(table.to.as_ref())
                    .or(table.color.as_ref());
                let Some(from) = from else {
                    anyhow::bail!("a paint table needs `color`, `from`/`to` or `asset`");
                };
                let from = Rgba::parse(from)?;
                let to = match table.to.as_ref() {
                    Some(to) => Rgba::parse(to)?,
                    // A table with only `color` is a flat colour.
                    None if table.from.is_none() => return Ok(Paint::Colour(from)),
                    None => from,
                };
                Ok(Paint::Gradient {
                    from,
                    to,
                    angle: table.angle.unwrap_or(90.0),
                })
            }
        }
    }
}

/// The paints of every themed surface, resolved from `[paint]` and the palette.
#[derive(Debug, Clone, PartialEq)]
pub struct Paints {
    /// The bar's own background.
    pub bar: Paint,
    /// The launcher, menu cascade and calendar background.
    pub menu: Paint,
    /// The title strip of a window.
    pub title: Paint,
    /// Pill under a hovered bar or dock item.
    pub hover: Paint,
    /// Pill behind a selected launcher row.
    pub selection: Paint,
    /// Tile behind an application's initial when it has no icon.
    pub placeholder: Paint,
    /// Pill behind today's date.
    pub today: Paint,
    /// Running-application indicator.
    pub indicator: Paint,
    /// The same indicator for a window that is not focused.
    pub indicator_inactive: Paint,
    /// The filled part of a slider.
    pub slider_fill: Paint,
    /// The unfilled part of a slider.
    pub slider_track: Paint,
    /// The knob on a slider.
    pub slider_knob: Paint,
    /// Scrollbar track and thumb.
    pub scrollbar_track: Paint,
    /// Scrollbar thumb.
    pub scrollbar_thumb: Paint,
    /// Button glyphs on a title bar.
    pub button: Paint,
    /// The start button's logo.
    pub start: Paint,
    /// The pin (always-on-top) indicator.
    pub pin: Paint,
}

impl PaintConfig {
    /// Layer `user` over `self`: every surface the user names wins, the rest
    /// stay as the theme manifest set them.
    fn merge(&self, user: &PaintConfig) -> PaintConfig {
        let pick = |a: &Option<PaintSpec>, b: &Option<PaintSpec>| b.clone().or_else(|| a.clone());
        PaintConfig {
            bar: pick(&self.bar, &user.bar),
            menu: pick(&self.menu, &user.menu),
            title: pick(&self.title, &user.title),
            hover: pick(&self.hover, &user.hover),
            selection: pick(&self.selection, &user.selection),
            placeholder: pick(&self.placeholder, &user.placeholder),
            today: pick(&self.today, &user.today),
            indicator: pick(&self.indicator, &user.indicator),
            slider_fill: pick(&self.slider_fill, &user.slider_fill),
            slider_track: pick(&self.slider_track, &user.slider_track),
            slider_knob: pick(&self.slider_knob, &user.slider_knob),
            scrollbar_track: pick(&self.scrollbar_track, &user.scrollbar_track),
            scrollbar_thumb: pick(&self.scrollbar_thumb, &user.scrollbar_thumb),
            button: pick(&self.button, &user.button),
            start: pick(&self.start, &user.start),
            indicator_inactive: pick(&self.indicator_inactive, &user.indicator_inactive),
            pin: pick(&self.pin, &user.pin),
        }
    }
}

/// What `[paint]` may name. Every field is optional; an absent one derives from
/// the palette exactly as before.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PaintConfig {
    pub bar: Option<PaintSpec>,
    pub menu: Option<PaintSpec>,
    pub title: Option<PaintSpec>,
    pub hover: Option<PaintSpec>,
    pub selection: Option<PaintSpec>,
    pub placeholder: Option<PaintSpec>,
    pub today: Option<PaintSpec>,
    pub indicator: Option<PaintSpec>,
    pub slider_fill: Option<PaintSpec>,
    pub slider_track: Option<PaintSpec>,
    pub slider_knob: Option<PaintSpec>,
    pub scrollbar_track: Option<PaintSpec>,
    pub scrollbar_thumb: Option<PaintSpec>,
    pub button: Option<PaintSpec>,
    pub start: Option<PaintSpec>,
    pub indicator_inactive: Option<PaintSpec>,
    pub pin: Option<PaintSpec>,
}

/// Where the theme's assets live, plus the colours from the config.
/// Rasterised assets kept at once. A dragged title bar asks for a new width on
/// every motion event, and a 4K strip is around a megabyte, so the cache is
/// bounded by entry count and evicts the least recently used one.
const THEME_CACHE_LIMIT: usize = 32;

pub struct Theme {
    dir: Option<PathBuf>,
    /// Rasters handed out through [`Theme::asset`]. Interior mutability, so a
    /// surface painted from a `&Theme` can still rasterise its asset; `Rc`
    /// shares the pixels instead of copying them per frame, and the entries
    /// live in `shared_order` for the same bounded-LRU reason as `cache_order`.
    shared: std::cell::RefCell<HashMap<(String, u16, u16), std::rc::Rc<Raster>>>,
    shared_order: std::cell::RefCell<VecDeque<(String, u16, u16)>>,
    /// Squircle coverage masks for icon rounding, keyed by box and curve.
    /// Building one is a path fill per icon size; the same size repeats for
    /// every row of a launcher, so it is built once.
    masks: std::cell::RefCell<HashMap<MaskKey, std::rc::Rc<Raster>>>,
    /// Painted surfaces: colours, gradients and assets, resolved once at load.
    pub paints: Paints,
    /// The `[paint]` entries the paints were resolved from, kept so a reload
    /// resolves from the same place instead of guessing.
    pub paint_config: PaintConfig,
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
    /// Secondary text: a layout name, a calendar arrow.
    pub bar_foreground_dim: Rgba,
    /// Lower-emphasis text: an inactive workspace number, a weekday label.
    pub bar_foreground_muted: Rgba,
    /// Text for a device that is present but not usable.
    pub bar_foreground_disabled: Rgba,
    /// Text for something the user switched off.
    pub bar_foreground_off: Rgba,
    /// Search-field placeholder text.
    pub menu_foreground_faint: Rgba,
    /// Menu text that is secondary but still readable.
    /// Menu text that is prominent but not full strength.
    pub menu_foreground_dim: Rgba,
    /// Menu text that is secondary but still readable.
    pub menu_foreground_muted: Rgba,
    /// Days belonging to the neighbouring month.
    pub menu_foreground_quiet: Rgba,
    /// Title text of an unfocused window.
    pub title_foreground_unfocused: Rgba,
    /// Rim of an unfocused surface: top and bottom of the gradient.
    pub outline_top: Rgba,
    /// Bottom of the unfocused rim gradient.
    pub outline_bottom: Rgba,
    /// Rim of a focused window.
    pub outline_top_focused: Rgba,
    /// Bottom of the focused rim gradient.
    pub outline_bottom_focused: Rgba,
    /// Hairline that separates a list from its surroundings.
    pub divider: Rgba,
    /// Backing behind the launcher's letter column and section header.
    pub panel_background: Rgba,
    /// Scrollbar track.
    pub scrollbar_track: Rgba,
    /// Scrollbar thumb.
    pub scrollbar_thumb: Rgba,
    /// Tile behind an application's initial when it has no icon.
    pub placeholder_background: Rgba,
    /// That tile's initial.
    pub placeholder_foreground: Rgba,
    /// Accent wash over the title strip of a focused window: top and bottom.
    pub title_tint_top: Rgba,
    /// Bottom of that wash.
    pub title_tint_bottom: Rgba,
    /// Accent of the always-on-top indicator.
    pub pin_accent: Rgba,
    /// Ring drawn by a window pulse.
    pub ring: Rgba,
    /// Ring drawn along a frame's side and bottom bands.
    pub ring_edge: Rgba,
    /// Pill behind today's date.
    pub calendar_today: Rgba,
    /// Sizes and proportions for every surface.
    pub metrics: Metrics,
    /// Corner radii per surface, as the theme and the frame configuration give
    /// them. `None` means "follow [`Theme::corner_radius`]"; the accessors below
    /// are the only place that resolution happens, so every surface rounds by
    /// the same rule.
    pub radii: Radii,
    /// The radius every surface inherited before radii were per-surface: the
    /// frame's configured radius, or the fallback when that is zero.
    shared_radius: f64,
    /// Animation timings.
    pub animations: Animations,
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
        // Sizes and timings layer the same way the palette does: the built-in
        // values first, then the theme's own, then the user's overrides.
        let mut metrics = Metrics::default();
        let mut animations = Animations::default();
        let paints = match &manifest {
            Some(manifest) => {
                metrics.apply(&manifest.metrics);
                animations.apply(&manifest.animation);
                manifest.paint.merge(&config.paint)
            }
            None => config.paint.clone(),
        };
        metrics.apply(&config.metrics);
        animations.apply(&config.animation);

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

        // Every remaining colour is derived from those unless the theme names
        // one of its own. The derived value is the built-in one, so a theme
        // that omits a key looks exactly like the built-in theme.
        let derived = |user: Option<&String>,
                       manifest: Option<&String>,
                       base: Rgba,
                       alpha: u8|
         -> Result<Rgba> {
            Ok(optional(user, manifest)?.unwrap_or_else(|| base.with_alpha(alpha)))
        };
        let bar_foreground_dim = derived(
            config.bar_foreground_dim.as_ref(),
            colors.bar_foreground_dim.as_ref(),
            bar_foreground,
            0xb0,
        )?;
        let bar_foreground_muted = derived(
            config.bar_foreground_muted.as_ref(),
            colors.bar_foreground_muted.as_ref(),
            bar_foreground,
            0x90,
        )?;
        let bar_foreground_disabled = derived(
            config.bar_foreground_disabled.as_ref(),
            colors.bar_foreground_disabled.as_ref(),
            bar_foreground,
            0x70,
        )?;
        let bar_foreground_off = derived(
            config.bar_foreground_off.as_ref(),
            colors.bar_foreground_off.as_ref(),
            bar_foreground,
            0x60,
        )?;
        let menu_foreground_faint = derived(
            config.menu_foreground_faint.as_ref(),
            colors.menu_foreground_faint.as_ref(),
            menu_foreground,
            0x80,
        )?;
        let menu_foreground_dim = derived(
            config.menu_foreground_dim.as_ref(),
            colors.menu_foreground_dim.as_ref(),
            menu_foreground,
            0xb0,
        )?;
        let menu_foreground_muted = derived(
            config.menu_foreground_muted.as_ref(),
            colors.menu_foreground_muted.as_ref(),
            menu_foreground,
            0x90,
        )?;
        let menu_foreground_quiet = derived(
            config.menu_foreground_quiet.as_ref(),
            colors.menu_foreground_quiet.as_ref(),
            menu_foreground,
            0x55,
        )?;
        let title_foreground_unfocused = derived(
            config.title_foreground_unfocused.as_ref(),
            colors.title_foreground_unfocused.as_ref(),
            bar_foreground,
            0xa0,
        )?;
        let outline_top = derived(
            config.outline_top.as_ref(),
            colors.outline_top.as_ref(),
            bar_foreground,
            0x48,
        )?;
        let outline_bottom = derived(
            config.outline_bottom.as_ref(),
            colors.outline_bottom.as_ref(),
            bar_foreground,
            0x28,
        )?;
        let outline_top_focused = derived(
            config.outline_top_focused.as_ref(),
            colors.outline_top_focused.as_ref(),
            accent,
            0x70,
        )?;
        let outline_bottom_focused = derived(
            config.outline_bottom_focused.as_ref(),
            colors.outline_bottom_focused.as_ref(),
            accent,
            0x38,
        )?;
        let divider = derived(
            config.divider.as_ref(),
            colors.divider.as_ref(),
            bar_foreground,
            0x20,
        )?;
        let panel_background = derived(
            config.panel_background.as_ref(),
            colors.panel_background.as_ref(),
            menu_background,
            0xf0,
        )?;
        let scrollbar_track = derived(
            config.scrollbar_track.as_ref(),
            colors.scrollbar_track.as_ref(),
            bar_foreground,
            0x28,
        )?;
        let scrollbar_thumb = derived(
            config.scrollbar_thumb.as_ref(),
            colors.scrollbar_thumb.as_ref(),
            accent,
            0xb0,
        )?;
        let placeholder_background = derived(
            config.placeholder_background.as_ref(),
            colors.placeholder_background.as_ref(),
            accent,
            0xc0,
        )?;
        let placeholder_foreground = optional(
            config.placeholder_foreground.as_ref(),
            colors.placeholder_foreground.as_ref(),
        )?
        .unwrap_or(Rgba {
            r: 255,
            g: 255,
            b: 255,
            a: 0xff,
        });
        let title_tint_top = derived(
            config.title_tint_top.as_ref(),
            colors.title_tint_top.as_ref(),
            accent,
            0x18,
        )?;
        let title_tint_bottom = derived(
            config.title_tint_bottom.as_ref(),
            colors.title_tint_bottom.as_ref(),
            accent,
            0x04,
        )?;
        let pin_accent = derived(
            config.pin_accent.as_ref(),
            colors.pin_accent.as_ref(),
            accent,
            0xff,
        )?;
        let ring = derived(config.ring.as_ref(), colors.ring.as_ref(), accent, 220)?;
        let ring_edge = derived(
            config.ring_edge.as_ref(),
            colors.ring_edge.as_ref(),
            accent,
            230,
        )?;
        let calendar_today = derived(
            config.calendar_today.as_ref(),
            colors.calendar_today.as_ref(),
            accent,
            0x60,
        )?;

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

        let shared_radius = if corner_radius == 0 {
            metrics.frame.fallback_radius
        } else {
            f64::from(corner_radius)
        };
        let mut theme = Self {
            dir,
            radii: metrics.radii,
            shared_radius,
            shared: std::cell::RefCell::new(HashMap::new()),
            shared_order: std::cell::RefCell::new(VecDeque::new()),
            masks: std::cell::RefCell::new(HashMap::new()),
            paint_config: config.paint.clone(),
            paints: Paints {
                bar: Paint::Colour(bar_background),
                menu: Paint::Colour(menu_background),
                title: Paint::Colour(bar_background),
                hover: Paint::Colour(hover_background),
                selection: Paint::Colour(selection),
                placeholder: Paint::Colour(placeholder_background),
                today: Paint::Colour(calendar_today),
                indicator: Paint::Colour(indicator),
                indicator_inactive: Paint::Colour(indicator_inactive),
                slider_fill: Paint::Colour(accent),
                slider_track: Paint::Colour(bar_foreground.with_alpha(0x28)),
                slider_knob: Paint::Colour(bar_foreground),
                scrollbar_track: Paint::Colour(scrollbar_track),
                scrollbar_thumb: Paint::Colour(scrollbar_thumb),
                button: Paint::Colour(bar_foreground),
                start: Paint::Colour(accent),
                pin: Paint::Colour(pin_accent),
            },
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
            bar_foreground_dim,
            bar_foreground_muted,
            bar_foreground_disabled,
            bar_foreground_off,
            menu_foreground_faint,
            menu_foreground_dim,
            menu_foreground_muted,
            menu_foreground_quiet,
            title_foreground_unfocused,
            outline_top,
            outline_bottom,
            outline_top_focused,
            outline_bottom_focused,
            divider,
            panel_background,
            scrollbar_track,
            scrollbar_thumb,
            placeholder_background,
            placeholder_foreground,
            title_tint_top,
            title_tint_bottom,
            pin_accent,
            ring,
            ring_edge,
            calendar_today,
            metrics,
            animations,
            corner_radius,
            background_opacity: opacity,
        };

        theme.resolve_paints(&paints)?;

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

    /// Resolve `[paint]` into concrete paints, falling back to the palette.
    ///
    /// The default for a surface that ships artwork is that artwork: a theme
    /// that has `hover.svg` gets it, and one that does not gets the palette
    /// colour. That is exactly the behaviour before paints were configurable,
    /// so the shipped theme renders identically either way.
    fn resolve_paints(&mut self, config: &PaintConfig) -> Result<()> {
        let shader = |user: Option<&PaintSpec>, fallback: Rgba, asset: &str| -> Result<Paint> {
            match user {
                Some(spec) => Paint::resolve(Some(spec), fallback),
                None if self.has_asset(asset) => {
                    Ok(Paint::Asset(asset.to_string(), Fit::default()))
                }
                None => Ok(Paint::Colour(fallback)),
            }
        };

        let background = |user: Option<&PaintSpec>, name: &str| -> Result<Paint> {
            match user {
                Some(spec) => Paint::resolve(Some(spec), self.bar_background),
                // A full-surface background keeps its built-in vector shape
                // when the theme ships no artwork for it.
                None => Ok(Paint::Builtin(name.to_string(), Fit::default())),
            }
        };

        self.paints = Paints {
            bar: background(config.bar.as_ref(), "bar")?,
            menu: background(config.menu.as_ref(), "menu")?,
            title: background(config.title.as_ref(), "title")?,
            hover: shader(config.hover.as_ref(), self.hover_background, "hover")?,
            selection: shader(config.selection.as_ref(), self.selection, "selection")?,
            placeholder: shader(
                config.placeholder.as_ref(),
                self.placeholder_background,
                "placeholder",
            )?,
            today: shader(config.today.as_ref(), self.calendar_today, "today")?,
            indicator: shader(config.indicator.as_ref(), self.indicator, "indicator")?,
            indicator_inactive: shader(
                config.indicator_inactive.as_ref(),
                self.indicator_inactive,
                "indicator-inactive",
            )?,
            slider_fill: shader(config.slider_fill.as_ref(), self.accent, "slider-fill")?,
            slider_track: shader(
                config.slider_track.as_ref(),
                self.bar_foreground.with_alpha(0x28),
                "slider-track",
            )?,
            slider_knob: shader(
                config.slider_knob.as_ref(),
                self.bar_foreground,
                "slider-knob",
            )?,
            scrollbar_track: shader(
                config.scrollbar_track.as_ref(),
                self.scrollbar_track,
                "scrollbar-track",
            )?,
            scrollbar_thumb: shader(
                config.scrollbar_thumb.as_ref(),
                self.scrollbar_thumb,
                "scrollbar-thumb",
            )?,
            button: shader(config.button.as_ref(), self.bar_foreground, "button")?,
            start: shader(config.start.as_ref(), self.accent, "start")?,
            pin: shader(config.pin.as_ref(), self.pin_accent, "pin")?,
        };
        Ok(())
    }

    /// An asset scaled by `fit` into a `width` x `height` raster.
    ///
    /// `Stretch` is the plain [`Theme::asset`] path. `Contain` rasterises the
    /// artwork at its own aspect ratio and centres it on a transparent raster,
    /// so a square logo drawn into a wide hover pill stays square instead of
    /// becoming an ellipse.
    pub fn fitted_asset(
        &self,
        name: &str,
        fit: Fit,
        width: u16,
        height: u16,
    ) -> Option<std::rc::Rc<Raster>> {
        if fit == Fit::Stretch {
            return self.asset(name, width, height);
        }
        let dir = self.dir.as_ref()?;
        let source = self.svg_size(name)?;
        let (sx, sy, dx, dy) = fit.placement(source, f32::from(width), f32::from(height));
        // The drawn extent in device pixels; the artwork is rasterised at that
        // size and then blitted at the offset.
        let drawn_w = (source.0 * sx).round().max(1.0) as u16;
        let drawn_h = (source.1 * sy).round().max(1.0) as u16;
        let dir_key = dir.display().to_string();
        let key = (
            format!("{name}@{dir_key}#contain({drawn_w}x{drawn_h})"),
            width,
            height,
        );
        if let Some(cached) = self.shared.borrow().get(&key) {
            return Some(cached.clone());
        }

        let inner = self.asset(name, drawn_w, drawn_h)?;
        let mut canvas = Raster::new(width, height);
        blit_raster(
            &mut canvas,
            &inner,
            dx.round() as i32,
            dy.round() as i32,
            1.0,
        );
        let canvas = std::rc::Rc::new(canvas);
        self.shared.borrow_mut().insert(key.clone(), canvas.clone());
        let mut order = self.shared_order.borrow_mut();
        order.push_back(key);
        while order.len() > THEME_CACHE_LIMIT {
            if let Some(oldest) = order.pop_front() {
                self.shared.borrow_mut().remove(&oldest);
            }
        }
        drop(order);
        Some(canvas)
    }

    /// The device size an SVG declares, in its own units.
    fn svg_size(&self, name: &str) -> Option<(f32, f32)> {
        let dir = self.dir.as_ref()?;
        let bytes = std::fs::read(dir.join(format!("{name}.svg"))).ok()?;
        let text = std::str::from_utf8(&bytes).ok()?;
        let text = self.expand_tokens(text);
        let options = resvg::usvg::Options {
            style_sheet: Some(self.stylesheet()),
            ..Default::default()
        };
        let tree = resvg::usvg::Tree::from_str(&text, &options).ok()?;
        let size = tree.size();
        (size.width() > 0.0 && size.height() > 0.0).then(|| (size.width(), size.height()))
    }

    /// [`Theme::asset_or_shape`] scaled by `fit`.
    pub fn fitted_asset_or_shape(
        &self,
        name: &str,
        fit: Fit,
        width: u16,
        height: u16,
    ) -> Option<std::rc::Rc<Raster>> {
        if fit == Fit::Stretch {
            return self.asset_or_shape(name, width, height);
        }
        if self.has_asset(name) {
            return self.fitted_asset(name, fit, width, height);
        }
        // No artwork: the built-in shape is drawn to the box, which is what it
        // is for.
        self.asset_or_shape(name, width, height)
    }

    /// An owned raster of an asset, scaled by `fit`.
    ///
    /// Falls back to the surface's built-in vector shape when the theme ships
    /// no artwork, exactly like [`Theme::image`]: the shape is drawn to fill
    /// the box, which is what it is for.
    pub fn fitted_image(
        &mut self,
        name: &str,
        fit: Fit,
        width: u16,
        height: u16,
    ) -> Option<Raster> {
        match fit {
            Fit::Stretch => self.image(name, width, height),
            Fit::Contain if self.has_asset(name) => self
                .fitted_asset(name, fit, width, height)
                .map(|raster| (*raster).clone()),
            Fit::Contain => self.image(name, width, height),
        }
    }

    /// Rasterise a theme SVG at exactly `width` x `height`, shared.
    ///
    /// Unlike [`Theme::image`] this needs only `&self`, which is what lets a
    /// surface painted from a borrowed theme rasterise its own artwork. The
    /// pixels are shared through `Rc`, not copied per frame.
    pub fn asset(&self, name: &str, width: u16, height: u16) -> Option<std::rc::Rc<Raster>> {
        if width == 0 || height == 0 {
            return None;
        }
        let key = (name.to_string(), width, height);
        if self.shared.borrow().contains_key(&key) {
            // Touch the entry so a size that is used every frame stays in the
            // bounded cache while a resize sweep's intermediate widths fall out.
            let mut order = self.shared_order.borrow_mut();
            if let Some(position) = order.iter().position(|entry| entry == &key) {
                if let Some(entry) = order.remove(position) {
                    order.push_back(entry);
                }
            }
            drop(order);
            return self.shared.borrow().get(&key).cloned();
        }

        let mut raster = Raster::new(width, height);
        if !self.render_shared(name, width, height, &mut raster) {
            return None;
        }

        let raster = std::rc::Rc::new(raster);
        self.shared.borrow_mut().insert(key.clone(), raster.clone());
        let mut order = self.shared_order.borrow_mut();
        order.push_back(key.clone());
        while order.len() > THEME_CACHE_LIMIT {
            if let Some(oldest) = order.pop_front() {
                self.shared.borrow_mut().remove(&oldest);
            }
        }
        drop(order);
        Some(raster)
    }

    /// An owned raster with `paint` applied at `width` x `height`.
    ///
    /// For surfaces the caller then draws into (a menu, a title strip), as
    /// opposed to [`Theme::paint_rect`] which composites onto an existing
    /// canvas.
    pub fn surface(&mut self, paint: &Paint, width: u16, height: u16, fallback: Rgba) -> Raster {
        match paint {
            Paint::Asset(name, fit) | Paint::Builtin(name, fit) => {
                match self.fitted_image(name, *fit, width, height) {
                    Some(raster) => raster,
                    None => {
                        let mut raster = Raster::new(width, height);
                        fill_rect_opacity(&mut raster, 0, 0, width, height, fallback, 1.0);
                        raster
                    }
                }
            }
            other => {
                let mut raster = Raster::new(width, height);
                self.paint_rect(
                    &mut raster,
                    0.0,
                    0.0,
                    f32::from(width),
                    f32::from(height),
                    other,
                    fallback,
                    1.0,
                );
                raster
            }
        }
    }

    /// The surface's artwork, or the vector shape drawn for it in code.
    ///
    /// This is what [`Theme::image`] has always answered with, exposed for the
    /// paint paths so `Paint::Builtin` and `image()` cannot disagree.
    pub fn asset_or_shape(
        &self,
        name: &str,
        width: u16,
        height: u16,
    ) -> Option<std::rc::Rc<Raster>> {
        if let Some(raster) = self.asset(name, width, height) {
            return Some(raster);
        }
        if width == 0 || height == 0 {
            return None;
        }
        let key = (name.to_string(), width, height);
        if let Some(cached) = self.shared.borrow().get(&key).cloned() {
            return Some(cached);
        }
        let mut raster = Raster::new(width, height);
        self.draw_fallback(name, &mut raster);
        let raster = std::rc::Rc::new(raster);
        self.shared.borrow_mut().insert(key.clone(), raster.clone());
        let mut order = self.shared_order.borrow_mut();
        order.push_back(key);
        while order.len() > THEME_CACHE_LIMIT {
            if let Some(oldest) = order.pop_front() {
                self.shared.borrow_mut().remove(&oldest);
            }
        }
        drop(order);
        Some(raster)
    }

    /// Rasterise `name` into `raster`, if the theme has it and it parses.
    fn render_shared(&self, name: &str, width: u16, height: u16, raster: &mut Raster) -> bool {
        let Some(dir) = self.dir.as_ref() else {
            return false;
        };
        let Ok(bytes) = std::fs::read(dir.join(format!("{name}.svg"))) else {
            return false;
        };
        let Ok(text) = std::str::from_utf8(&bytes) else {
            return false;
        };
        let text = self.expand_tokens(text);
        let options = resvg::usvg::Options {
            style_sheet: Some(self.stylesheet()),
            ..Default::default()
        };
        let Ok(tree) = resvg::usvg::Tree::from_str(&text, &options) else {
            return false;
        };
        let size = tree.size();
        if size.width() <= 0.0 || size.height() <= 0.0 {
            return false;
        }
        let transform = tiny_skia::Transform::from_scale(
            f32::from(width) / size.width(),
            f32::from(height) / size.height(),
        );
        let Some(mut pixmap) = raster.pixmap() else {
            return false;
        };
        resvg::render(&tree, transform, &mut pixmap);
        true
    }

    /// Fill `x, y, width, height` with a paint.
    ///
    /// A gradient runs along the paint's own angle across that box; an asset is
    /// rasterised at exactly that box, so the element's geometry is the size the
    /// artwork is drawn at and no theme needs to know any pixel size.
    #[allow(clippy::too_many_arguments)]
    pub fn paint_rect(
        &self,
        canvas: &mut Raster,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        paint: &Paint,
        fallback: Rgba,
        opacity: f32,
    ) {
        if width <= 0.0 || height <= 0.0 {
            return;
        }
        let (w, h) = (
            width.round().max(1.0) as u16,
            height.round().max(1.0) as u16,
        );

        match paint {
            Paint::Colour(colour) => {
                fill_rect_opacity(canvas, x as i32, y as i32, w, h, *colour, opacity);
            }
            Paint::Gradient { from, to, angle } => {
                paint_linear_gradient(canvas, x, y, width, height, *from, *to, *angle, opacity);
            }
            Paint::Asset(name, fit) => match self.fitted_asset(name, *fit, w, h) {
                Some(raster) => blit_raster(canvas, &raster, x as i32, y as i32, opacity),
                // The theme names artwork it does not ship: the element still
                // needs a fill, so it gets its palette colour.
                None => fill_rect_opacity(
                    canvas,
                    x as i32,
                    y as i32,
                    w,
                    h,
                    paint.flat(fallback),
                    opacity,
                ),
            },
            Paint::Builtin(name, fit) => match self.fitted_asset_or_shape(name, *fit, w, h) {
                Some(raster) => blit_raster(canvas, &raster, x as i32, y as i32, opacity),
                None => fill_rect_opacity(canvas, x as i32, y as i32, w, h, fallback, opacity),
            },
        }
    }

    /// Fill a shape with a paint, for a surface whose outline is a path (a
    /// pill, a squircle, an indicator dot).
    ///
    /// An asset defines its own shape, so it is blitted into the path's box
    /// instead of being clipped to the path: artwork that is not a squircle is
    /// a legitimate answer for a theme.
    pub fn paint_path(
        &self,
        canvas: &mut Raster,
        bounds: (f32, f32, f32, f32),
        path: &tiny_skia::Path,
        paint: &Paint,
        fallback: Rgba,
        opacity: f32,
    ) {
        let (x, y, width, height) = bounds;
        if width <= 0.0 || height <= 0.0 {
            return;
        }
        match paint {
            Paint::Asset(..) | Paint::Builtin(..) => {
                self.paint_rect(canvas, x, y, width, height, paint, fallback, opacity)
            }
            Paint::Colour(colour) => {
                fill_path_colour(canvas, path, *colour, opacity);
            }
            Paint::Gradient { from, to, angle } => {
                let Some(shader) =
                    gradient_shader(x, y, width, height, *from, *to, *angle, opacity)
                else {
                    return;
                };
                fill_path_shader(canvas, path, &shader);
            }
        }
    }

    /// The superellipse exponent every rounded corner is drawn and clipped
    /// with. Both sides read it here, so a theme cannot make the clip and the
    /// artwork disagree.
    pub fn roundness(&self) -> Roundness {
        Roundness(self.metrics.roundness)
    }

    /// A surface's radius in device pixels, inheriting the shared one when the
    /// theme does not name it.
    fn radius_or(&self, which: Option<f64>, scale: f64) -> u16 {
        let logical = which.unwrap_or(self.shared_radius).max(0.0);
        (logical * scale).round().max(1.0) as u16
    }

    /// The bar window's radius. Zero by default: a bar is flush with its edge.
    pub fn radius_bar(&self, scale: f64) -> u16 {
        let logical = self.radii.bar.unwrap_or(0.0).max(0.0);
        (logical * scale).round() as u16
    }

    /// The launcher, rounded on the edge away from the bar.
    pub fn radius_launcher(&self, scale: f64) -> u16 {
        self.radius_or(self.radii.launcher, scale)
    }

    /// The month view.
    pub fn radius_calendar(&self, scale: f64) -> u16 {
        self.radius_or(self.radii.calendar, scale)
    }

    /// One cascade level, rounded on whichever edges are not attached.
    pub fn radius_popup(&self, scale: f64) -> u16 {
        self.radius_or(self.radii.popup, scale)
    }

    /// The window picker.
    pub fn radius_thumbnail(&self, scale: f64) -> u16 {
        self.radius_or(self.radii.thumbnail, scale)
    }

    /// A window frame. The frame keeps `[decorations] corner_radius` as its
    /// user-facing control, so an explicit `[metrics.radii] frame` is the only
    /// thing that overrides it, and a zero configuration falls back exactly as
    /// it always did.
    pub fn radius_frame(&self, scale: f64) -> u16 {
        match self.radii.frame {
            Some(logical) => (logical.max(0.0) * scale).round() as u16,
            None if self.corner_radius == 0 => {
                let m = self.metrics.frame;
                (m.fallback_radius * scale)
                    .round()
                    .max(m.fallback_min_radius) as u16
            }
            None => (f64::from(self.corner_radius) * scale).round().max(1.0) as u16,
        }
    }

    /// How much of an icon's corner is cut away, as a fraction of its short
    /// side. Zero means the artwork is drawn exactly as the theme ships it.
    pub fn radius_icon(&self) -> f32 {
        self.metrics.icon_radius.clamp(0.0, 0.5) as f32
    }

    /// The coverage mask that rounds an icon box, or `None` when the theme
    /// rounds nothing.
    ///
    /// A mask is white at full alpha inside the squircle and transparent
    /// outside, antialiased on the curve, so multiplying an icon by its alpha
    /// cuts the corner with the same curve the rest of the desktop uses.
    pub fn icon_mask(&self, width: u16, height: u16) -> Option<std::rc::Rc<Raster>> {
        let fraction = self.radius_icon();
        if fraction <= 0.0 || width == 0 || height == 0 {
            return None;
        }
        let roundness = self.roundness();
        let key = (
            width,
            height,
            (fraction * 1000.0).round() as u32,
            roundness.clamped().to_bits(),
        );
        if let Some(cached) = self.masks.borrow().get(&key) {
            return Some(cached.clone());
        }

        let (w, h) = (f32::from(width), f32::from(height));
        let radius = w.min(h) * fraction;
        let path = squircle_surface(0.0, 0.0, w, h, radius, roundness)?;
        let mut mask = Raster::new(width, height);
        {
            let mut pixmap = mask.pixmap()?;
            let mut paint = tiny_skia::Paint::default();
            paint.set_color(tiny_skia::Color::from_rgba8(255, 255, 255, 255));
            paint.anti_alias = true;
            pixmap.fill_path(
                &path,
                &paint,
                tiny_skia::FillRule::Winding,
                tiny_skia::Transform::identity(),
                None,
            );
        }

        let mask = std::rc::Rc::new(mask);
        self.masks.borrow_mut().insert(key, mask.clone());
        Some(mask)
    }

    /// An icon with the theme's corner cut into it, or the same raster when the
    /// theme rounds nothing.
    ///
    /// The raster is premultiplied, so scaling every channel by the mask's
    /// alpha is the whole operation.
    pub fn round_icon(&self, raster: &Raster) -> Option<Raster> {
        let mask = self.icon_mask(raster.width, raster.height)?;
        let mut out = raster.clone();
        for (pixel, coverage) in out.data.chunks_exact_mut(4).zip(mask.data.chunks_exact(4)) {
            let cover = u32::from(coverage[3]);
            if cover == 255 {
                continue;
            }
            if cover == 0 {
                pixel.fill(0);
                continue;
            }
            for channel in pixel.iter_mut() {
                *channel = div255(u32::from(*channel) * cover) as u8;
            }
        }
        Some(out)
    }

    /// A hovered bar item's pill radius, as a fraction of the pill's short side.
    pub fn radius_bar_hover(&self) -> f32 {
        self.metrics.bar.hover_radius.clamp(0.0, 0.5) as f32
    }

    /// A selected cascade row's radius, as a fraction of the row height.
    pub fn radius_selection(&self) -> f32 {
        self.metrics.popup.selection_radius.clamp(0.0, 0.5) as f32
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
            ".mv-fill-bar-bg{{fill:{bar_bg}}}             .mv-stop-bar-bg{{stop-color:{bar_bg}}}             .mv-stop-bar-top{{stop-color:{bar_top}}}             .mv-stop-bar-bottom{{stop-color:{bar_bottom}}}             .mv-fill-bar-fg{{fill:{bar_fg}}}             .mv-stroke-bar-fg{{stroke:{bar_fg}}}             .mv-fill-menu-bg{{fill:{menu_bg};fill-opacity:{menu_alpha}}}             .mv-stop-menu-bg{{stop-color:{menu_bg}}}             .mv-stop-menu-top{{stop-color:{menu_top}}}             .mv-stop-menu-bottom{{stop-color:{menu_bottom}}}             .mv-fill-menu-fg{{fill:{menu_fg}}}             .mv-stroke-menu-fg{{stroke:{menu_fg}}}             .mv-fill-accent{{fill:{accent}}}             .mv-fill-border{{fill:{border}}}             .mv-stroke-border{{stroke:{border}}}             .mv-fill-hover{{fill:{hover_bg};fill-opacity:{hover_alpha}}}             .mv-fill-indicator{{fill:{indicator}}}             .mv-fill-indicator-inactive{{fill:{indicator_inactive};fill-opacity:{indicator_inactive_alpha}}}             .mv-fill-selection{{fill:{selection};fill-opacity:{selection_alpha}}}             .mv-stroke-selection{{stroke:{selection}}}             .mv-fill-bar-dim{{fill:{bar_dim}}}             .mv-fill-bar-muted{{fill:{bar_muted}}}             .mv-fill-bar-disabled{{fill:{bar_disabled}}}             .mv-fill-bar-off{{fill:{bar_off}}}             .mv-fill-menu-faint{{fill:{menu_faint}}}             .mv-fill-menu-dim{{fill:{menu_dim}}}             .mv-fill-menu-muted{{fill:{menu_muted}}}             .mv-fill-menu-quiet{{fill:{menu_quiet}}}             .mv-fill-title-unfocused{{fill:{title_unfocused}}}             .mv-stroke-outline-top{{stroke:{outline_top}}}             .mv-stroke-outline-bottom{{stroke:{outline_bottom}}}             .mv-stroke-outline-top-focused{{stroke:{outline_top_focused}}}             .mv-stroke-outline-bottom-focused{{stroke:{outline_bottom_focused}}}             .mv-fill-divider{{fill:{divider}}}             .mv-fill-panel{{fill:{panel}}}             .mv-fill-scrollbar-track{{fill:{scrollbar_track}}}             .mv-fill-scrollbar-thumb{{fill:{scrollbar_thumb}}}             .mv-fill-placeholder{{fill:{placeholder_bg}}}             .mv-fill-placeholder-fg{{fill:{placeholder_fg}}}             .mv-fill-title-tint-top{{fill:{title_tint_top}}}             .mv-fill-title-tint-bottom{{fill:{title_tint_bottom}}}             .mv-fill-pin{{fill:{pin_accent}}}             .mv-stroke-ring{{stroke:{ring}}}             .mv-fill-ring{{fill:{ring}}}             .mv-fill-ring-edge{{fill:{ring_edge}}}             .mv-fill-calendar-today{{fill:{calendar_today}}}",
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
            bar_dim = self.bar_foreground_dim.hex6(),
            bar_muted = self.bar_foreground_muted.hex6(),
            bar_disabled = self.bar_foreground_disabled.hex6(),
            bar_off = self.bar_foreground_off.hex6(),
            menu_faint = self.menu_foreground_faint.hex6(),
            menu_dim = self.menu_foreground_dim.hex6(),
            menu_muted = self.menu_foreground_muted.hex6(),
            menu_quiet = self.menu_foreground_quiet.hex6(),
            title_unfocused = self.title_foreground_unfocused.hex6(),
            outline_top = self.outline_top.hex6(),
            outline_bottom = self.outline_bottom.hex6(),
            outline_top_focused = self.outline_top_focused.hex6(),
            outline_bottom_focused = self.outline_bottom_focused.hex6(),
            divider = self.divider.hex6(),
            panel = self.panel_background.hex6(),
            scrollbar_track = self.scrollbar_track.hex6(),
            scrollbar_thumb = self.scrollbar_thumb.hex6(),
            placeholder_bg = self.placeholder_background.hex6(),
            placeholder_fg = self.placeholder_foreground.hex6(),
            title_tint_top = self.title_tint_top.hex6(),
            title_tint_bottom = self.title_tint_bottom.hex6(),
            pin_accent = self.pin_accent.hex6(),
            ring = self.ring.hex6(),
            ring_edge = self.ring_edge.hex6(),
            calendar_today = self.calendar_today.hex6(),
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
            ("bar_foreground_dim", self.bar_foreground_dim),
            ("bar_foreground_muted", self.bar_foreground_muted),
            ("bar_foreground_disabled", self.bar_foreground_disabled),
            ("bar_foreground_off", self.bar_foreground_off),
            ("menu_foreground_faint", self.menu_foreground_faint),
            ("menu_foreground_dim", self.menu_foreground_dim),
            ("menu_foreground_muted", self.menu_foreground_muted),
            ("menu_foreground_quiet", self.menu_foreground_quiet),
            (
                "title_foreground_unfocused",
                self.title_foreground_unfocused,
            ),
            ("outline_top", self.outline_top),
            ("outline_bottom", self.outline_bottom),
            ("outline_top_focused", self.outline_top_focused),
            ("outline_bottom_focused", self.outline_bottom_focused),
            ("divider", self.divider),
            ("panel_background", self.panel_background),
            ("scrollbar_track", self.scrollbar_track),
            ("scrollbar_thumb", self.scrollbar_thumb),
            ("placeholder_background", self.placeholder_background),
            ("placeholder_foreground", self.placeholder_foreground),
            ("title_tint_top", self.title_tint_top),
            ("title_tint_bottom", self.title_tint_bottom),
            ("pin_accent", self.pin_accent),
            ("ring", self.ring),
            ("ring_edge", self.ring_edge),
            ("calendar_today", self.calendar_today),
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
            .replace("{{outline_top_alpha}}", &self.outline_top.alpha())
            .replace("{{outline_bottom_alpha}}", &self.outline_bottom.alpha())
            .replace("{{panel_alpha}}", &self.panel_background.alpha())
            .replace("{{divider_alpha}}", &self.divider.alpha())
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
pub fn squircle_rect(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    roundness: Roundness,
) -> Option<tiny_skia::Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let cx = x + w / 2.0;
    let cy = y + h / 2.0;
    let rx = w / 2.0;
    let ry = h / 2.0;
    // Computed in f32 exactly as the fixed 2.65 was, so the default curve is
    // bit-identical rather than one ulp away from it.
    let exponent = 2.0_f32 / roundness.clamped() as f32;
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
    roundness: Roundness,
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
        roundness,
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
    roundness: Roundness,
) {
    if width <= 0.0 || height <= 0.0 || thickness <= 0.0 {
        return;
    }
    let Some(path) = outline_path(x, y, width, height, radii, omit, roundness) else {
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
    roundness: Roundness,
) {
    if width <= 0.0 || height <= 0.0 || thickness <= 0.0 {
        return;
    }
    let Some(path) = outline_path(x, y, width, height, radii, omit, roundness) else {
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
    roundness: Roundness,
) -> Option<tiny_skia::Path> {
    if omit == OmitEdge::None {
        squircle_path(x, y, width, height, radii, roundness)
    } else {
        squircle_path_omitting(x, y, width, height, radii, omit, roundness)
    }
}

/// Build the per-corner squircle contour used for outlines and filled
/// surfaces. `radii` is top-left, top-right, bottom-right, bottom-left.
pub fn squircle_path(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radii: [f32; 4],
    roundness: Roundness,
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
    let steps = 18usize;
    let mut builder = tiny_skia::PathBuilder::new();
    builder.move_to(x + tl, y);
    builder.line_to(x + w - tr, y);
    for step in 1..=steps {
        let edge = tr * step as f32 / steps as f32;
        builder.line_to(x + w - corner_offset(edge, tr, roundness), y + edge);
    }
    builder.line_to(x + w, y + h - br);
    for step in 1..=steps {
        let edge = br * (1.0 - step as f32 / steps as f32);
        builder.line_to(x + w - corner_offset(edge, br, roundness), y + h - edge);
    }
    builder.line_to(x + bl, y + h);
    for step in 1..=steps {
        let edge = bl * step as f32 / steps as f32;
        builder.line_to(x + corner_offset(edge, bl, roundness), y + h - edge);
    }
    builder.line_to(x, y + tl);
    for step in 1..=steps {
        let edge = tl * (1.0 - step as f32 / steps as f32);
        builder.line_to(x + corner_offset(edge, tl, roundness), y + edge);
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
    roundness: Roundness,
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
                (x + w - corner_offset(edge, tr, roundness), y + edge)
            })
            .collect()
    }));
    segments.push(right.then(|| vec![(x + w, y + tr), (x + w, y + h - br)]));
    segments.push((right && bottom).then(|| {
        (0..=steps)
            .map(|step| {
                let edge = br * (1.0 - step as f32 / steps as f32);
                (x + w - corner_offset(edge, br, roundness), y + h - edge)
            })
            .collect()
    }));
    segments.push(bottom.then(|| vec![(x + w - br, y + h), (x + bl, y + h)]));
    segments.push((bottom && left).then(|| {
        (0..=steps)
            .map(|step| {
                let edge = bl * step as f32 / steps as f32;
                (x + corner_offset(edge, bl, roundness), y + h - edge)
            })
            .collect()
    }));
    segments.push(left.then(|| vec![(x, y + h - bl), (x, y + tl)]));
    segments.push((left && top).then(|| {
        (0..=steps)
            .map(|step| {
                let edge = tl * (1.0 - step as f32 / steps as f32);
                (x + corner_offset(edge, tl, roundness), y + edge)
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

fn corner_offset(edge: f32, radius: f32, roundness: Roundness) -> f32 {
    if radius <= 0.0 || edge >= radius {
        return 0.0;
    }
    let n = roundness.clamped() as f32;
    let q = (radius - edge) / radius;
    radius * (1.0 - (1.0 - q.powf(n)).powf(1.0 / n))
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

/// Fill a rectangle with a flat colour at a given opacity.
///
/// The primitive every paint path falls back to. Written once here so the bar,
/// the dock, the menus and the decorations cannot disagree about what "opacity
/// 0.7 of this colour" means.
pub fn fill_rect_opacity(
    canvas: &mut Raster,
    x: i32,
    y: i32,
    width: u16,
    height: u16,
    colour: Rgba,
    opacity: f32,
) {
    if width == 0 || height == 0 {
        return;
    }
    let factor = (opacity.clamp(0.0, 1.0) * 255.0).round() as u32;
    if factor == 0 {
        return;
    }
    // The colour is straight alpha, so it has to be premultiplied by its own
    // alpha before it is added to the destination. Scaling by `opacity` alone
    // made every semi-transparent paint draw at nearly full strength: a
    // `#d8dee920` divider came out as a bright line instead of a faint one.
    let a = div255(u32::from(colour.a) * factor);
    if a == 0 {
        return;
    }
    let premultiply = |channel: u8| -> u8 { div255(u32::from(channel) * a) as u8 };
    let (r, g, b) = (
        premultiply(colour.r),
        premultiply(colour.g),
        premultiply(colour.b),
    );

    // Premultiplied source over the destination, row by row.
    let canvas_width = usize::from(canvas.width);
    let height_px = usize::from(canvas.height);
    let left = x.max(0) as usize;
    let right = (x + i32::from(width)).min(canvas_width as i32).max(0) as usize;
    if left >= right {
        return;
    }
    for row in 0..usize::from(height) {
        let py = y + row as i32;
        if py < 0 {
            continue;
        }
        let py = py as usize;
        if py >= height_px {
            break;
        }
        let base = (py * canvas_width + left) * 4;
        for column in 0..(right - left) {
            let at = base + column * 4;
            let inv = 255 - a;
            canvas.data[at] = (u32::from(r) + div255(u32::from(canvas.data[at]) * inv)) as u8;
            canvas.data[at + 1] =
                (u32::from(g) + div255(u32::from(canvas.data[at + 1]) * inv)) as u8;
            canvas.data[at + 2] =
                (u32::from(b) + div255(u32::from(canvas.data[at + 2]) * inv)) as u8;
            canvas.data[at + 3] = (a + div255(u32::from(canvas.data[at + 3]) * inv)) as u8;
        }
    }
}

/// A linear gradient shader across a box, at an angle in degrees clockwise from
/// top-to-bottom.
#[allow(clippy::too_many_arguments)]
fn gradient_shader(
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    from: Rgba,
    to: Rgba,
    angle: f32,
    opacity: f32,
) -> Option<tiny_skia::Shader<'static>> {
    let factor = (opacity.clamp(0.0, 1.0) * 255.0).round() as u32;
    // Straight alpha, with only the alpha scaled: the gradient shader
    // premultiplies by it, so scaling the channels too would square it.
    let scale = |colour: Rgba| -> tiny_skia::Color {
        let a = div255(u32::from(colour.a) * factor) as u8;
        tiny_skia::Color::from_rgba8(colour.r, colour.g, colour.b, a)
    };

    // The gradient axis runs through the centre of the box along `angle`.
    let radians = angle.to_radians();
    let (dx, dy) = (radians.sin(), -radians.cos());
    let half = (dx.abs() * width + dy.abs() * height) / 2.0;
    let cx = x + width / 2.0;
    let cy = y + height / 2.0;
    tiny_skia::LinearGradient::new(
        tiny_skia::Point::from_xy(cx - dx * half, cy - dy * half),
        tiny_skia::Point::from_xy(cx + dx * half, cy + dy * half),
        vec![
            tiny_skia::GradientStop::new(0.0, scale(from)),
            tiny_skia::GradientStop::new(1.0, scale(to)),
        ],
        tiny_skia::SpreadMode::Pad,
        tiny_skia::Transform::identity(),
    )
}

/// Fill a box with a linear gradient.
#[allow(clippy::too_many_arguments)]
pub fn paint_linear_gradient(
    canvas: &mut Raster,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    from: Rgba,
    to: Rgba,
    angle: f32,
    opacity: f32,
) {
    let Some(shader) = gradient_shader(x, y, width, height, from, to, angle, opacity) else {
        return;
    };
    let Some(rect) = tiny_skia::Rect::from_xywh(x, y, width.max(1.0), height.max(1.0)) else {
        return;
    };
    let Some(mut pixmap) = canvas.pixmap() else {
        return;
    };
    let paint = tiny_skia::Paint {
        shader,
        anti_alias: false,
        ..Default::default()
    };
    pixmap.fill_rect(rect, &paint, tiny_skia::Transform::identity(), None);
}

fn fill_path_colour(canvas: &mut Raster, path: &tiny_skia::Path, colour: Rgba, opacity: f32) {
    let factor = (opacity.clamp(0.0, 1.0) * 255.0).round() as u32;
    // Only the alpha is scaled. `Color` is straight alpha and the renderer
    // premultiplies by it, so scaling the channels here as well premultiplied
    // twice: a 16% selection tint came out at about 1/255 and was invisible.
    let a = div255(u32::from(colour.a) * factor) as u8;
    if a == 0 {
        return;
    }
    let mut paint = tiny_skia::Paint::default();
    paint.set_color(tiny_skia::Color::from_rgba8(
        colour.r, colour.g, colour.b, a,
    ));
    paint.anti_alias = true;
    let Some(mut pixmap) = canvas.pixmap() else {
        return;
    };
    pixmap.fill_path(
        path,
        &paint,
        tiny_skia::FillRule::Winding,
        tiny_skia::Transform::identity(),
        None,
    );
}

fn fill_path_shader(
    canvas: &mut Raster,
    path: &tiny_skia::Path,
    shader: &tiny_skia::Shader<'static>,
) {
    let paint = tiny_skia::Paint {
        shader: shader.clone(),
        anti_alias: true,
        ..Default::default()
    };
    let Some(mut pixmap) = canvas.pixmap() else {
        return;
    };
    pixmap.fill_path(
        path,
        &paint,
        tiny_skia::FillRule::Winding,
        tiny_skia::Transform::identity(),
        None,
    );
}

/// The press pulse: a disc that grows and fades, with a brighter ring inside
/// it.
///
/// One implementation for the bar, the dock and the title buttons. It used to be
/// three copies of the same arithmetic, which is three chances for them to
/// drift apart.
pub fn draw_click_flash(
    canvas: &mut Raster,
    point: (i32, i32),
    scale: f64,
    progress: f32,
    colour: Rgba,
    flash: &crate::metrics::Flash,
) {
    let progress = progress.clamp(0.0, 1.0);
    let fade = (1.0 - progress).powf(flash.fade_exponent as f32);
    let alpha = (f32::from(flash.disc_alpha) * fade) as u8;
    let radius = ((flash.radius_from as f32
        + (flash.radius_to - flash.radius_from) as f32 * progress)
        * scale as f32)
        .max(1.0);

    let Some(mut pixmap) = canvas.pixmap() else {
        return;
    };
    let Some(path) = tiny_skia::PathBuilder::from_circle(point.0 as f32, point.1 as f32, radius)
    else {
        return;
    };

    let mut paint = tiny_skia::Paint::default();
    paint.set_color(tiny_skia::Color::from_rgba8(
        colour.r, colour.g, colour.b, alpha,
    ));
    paint.anti_alias = true;
    pixmap.fill_path(
        &path,
        &paint,
        tiny_skia::FillRule::Winding,
        tiny_skia::Transform::identity(),
        None,
    );

    let inner = radius * flash.ring_ratio as f32;
    let Some(ring) = tiny_skia::PathBuilder::from_circle(point.0 as f32, point.1 as f32, inner)
    else {
        return;
    };
    let mut ring_paint = tiny_skia::Paint::default();
    ring_paint.set_color(tiny_skia::Color::from_rgba8(
        colour.r,
        colour.g,
        colour.b,
        (f32::from(flash.ring_alpha) * fade) as u8,
    ));
    ring_paint.anti_alias = true;
    let stroke = tiny_skia::Stroke {
        width: (flash.ring_width as f32 * scale as f32).max(1.0),
        ..Default::default()
    };
    pixmap.stroke_path(
        &ring,
        &ring_paint,
        &stroke,
        tiny_skia::Transform::identity(),
        None,
    );
}

/// Composite a whole raster onto a canvas at a position, at a given opacity.
pub fn blit_raster(canvas: &mut Raster, source: &Raster, x: i32, y: i32, opacity: f32) {
    let tw = i32::from(canvas.width);
    let th = i32::from(canvas.height);
    let sw = i32::from(source.width);
    let sh = i32::from(source.height);
    let left = x.max(0);
    let top = y.max(0);
    let right = (x + sw).min(tw);
    let bottom = (y + sh).min(th);
    if left >= right || top >= bottom {
        return;
    }
    let opacity = opacity.clamp(0.0, 1.0);
    let factor = (opacity * 255.0).round() as u32;
    if factor == 0 {
        return;
    }

    for row in top..bottom {
        let src_row = (row - y) * sw;
        let dst_row = row * tw;
        for column in left..right {
            let at = ((src_row + (column - x)) * 4) as usize;
            let to = ((dst_row + column) * 4) as usize;
            let mut a = u32::from(source.data[at + 3]);
            if a == 0 {
                continue;
            }
            let mut r = u32::from(source.data[at]);
            let mut g = u32::from(source.data[at + 1]);
            let mut b = u32::from(source.data[at + 2]);
            if factor < 255 {
                a = div255(a * factor);
                r = div255(r * factor);
                g = div255(g * factor);
                b = div255(b * factor);
            }
            let inv = 255 - a;
            canvas.data[to] = (r + div255(u32::from(canvas.data[to]) * inv)) as u8;
            canvas.data[to + 1] = (g + div255(u32::from(canvas.data[to + 1]) * inv)) as u8;
            canvas.data[to + 2] = (b + div255(u32::from(canvas.data[to + 2]) * inv)) as u8;
            canvas.data[to + 3] = (a + div255(u32::from(canvas.data[to + 3]) * inv)) as u8;
        }
    }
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
pub fn squircle_surface(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    roundness: Roundness,
) -> Option<tiny_skia::Path> {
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
        builder.line_to(x + w - corner_offset(edge, r, roundness), y + edge);
    }
    builder.line_to(x + w, y + h - r);
    for step in 1..=steps {
        let edge = r * (1.0 - step as f32 / steps as f32);
        builder.line_to(x + w - corner_offset(edge, r, roundness), y + h - edge);
    }
    builder.line_to(x + r, y + h);
    for step in 1..=steps {
        let edge = r * step as f32 / steps as f32;
        builder.line_to(x + corner_offset(edge, r, roundness), y + h - edge);
    }
    builder.line_to(x, y + r);
    for step in 1..=steps {
        let edge = r * (1.0 - step as f32 / steps as f32);
        builder.line_to(x + corner_offset(edge, r, roundness), y + edge);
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
mod manifest_tests {
    use super::*;

    /// The shipped theme's own `theme.toml`, read straight from the tree.
    fn shipped_manifest() -> ThemeManifest {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../themes/maverick/theme.toml");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("cannot read {}: {err}", path.display()));
        toml::from_str(&text)
            .unwrap_or_else(|err| panic!("the shipped theme.toml does not parse: {err}"))
    }

    #[test]
    fn the_shipped_theme_spells_out_the_built_in_values() {
        // "The existing theme must be the default": writing every value out in
        // theme.toml has to produce exactly the built-in result, or the file and
        // the code have drifted apart.
        let manifest = shipped_manifest();
        let mut metrics = Metrics::default();
        metrics.apply(&manifest.metrics);
        assert_eq!(metrics, Metrics::default());

        let mut animations = Animations::default();
        animations.apply(&manifest.animation);
        assert_eq!(animations, Animations::default());
    }

    #[test]
    fn a_misspelt_metric_in_a_theme_is_an_error() {
        assert!(toml::from_str::<ThemeManifest>("[metrics.bar]\npad = 4.0\n").is_err());
        assert!(toml::from_str::<ThemeManifest>("[animation.flash]\nlength = 4\n").is_err());
        assert!(
            toml::from_str::<ThemeManifest>("[paint]\nhover = { asset = \"a\", colour = \"b\" }\n")
                .is_err()
        );
    }
}

#[cfg(test)]
mod paint_tests {
    use super::*;

    fn rgba(text: &str) -> Rgba {
        Rgba::parse(text).expect("a colour")
    }

    #[test]
    fn a_paint_is_a_colour_a_gradient_or_an_asset() {
        let colour = PaintSpec::Colour("#112233".into());
        assert_eq!(
            Paint::resolve(Some(&colour), rgba("#000000")).expect("resolves"),
            Paint::Colour(rgba("#112233"))
        );

        let spec: PaintSpec = toml::from_str("from = \"#ff0000\"\nto = \"#0000ff\"\nangle = 45.0")
            .expect("a gradient spec");
        assert_eq!(
            Paint::resolve(Some(&spec), rgba("#000000")).expect("resolves"),
            Paint::Gradient {
                from: rgba("#ff0000"),
                to: rgba("#0000ff"),
                angle: 45.0
            }
        );

        let spec: PaintSpec = toml::from_str("asset = \"hover\"").expect("an asset spec");
        assert_eq!(
            Paint::resolve(Some(&spec), rgba("#000000")).expect("resolves"),
            Paint::Asset("hover".into(), Fit::Stretch),
            "artwork stretches unless the theme says otherwise"
        );

        let spec: PaintSpec =
            toml::from_str("asset = \"start\"\nfit = \"contain\"").expect("a fitted asset");
        assert_eq!(
            Paint::resolve(Some(&spec), rgba("#000000")).expect("resolves"),
            Paint::Asset("start".into(), Fit::Contain)
        );
    }

    #[test]
    fn a_paint_without_a_surface_falls_back_to_the_palette() {
        assert_eq!(
            Paint::resolve(None, rgba("#abcdef")).expect("resolves"),
            Paint::Colour(rgba("#abcdef"))
        );
    }

    #[test]
    fn an_empty_paint_table_is_an_error() {
        let spec: PaintSpec = toml::from_str("angle = 45.0").expect("parses");
        assert!(Paint::resolve(Some(&spec), rgba("#000000")).is_err());
    }
}

#[cfg(test)]
mod radius_tests {
    use super::*;

    fn theme_with(corner_radius: u16, radii: Radii) -> Theme {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../themes/maverick");
        let config = ThemeConfig {
            name: dir.display().to_string(),
            metrics: MetricsPatch {
                radii,
                ..MetricsPatch::default()
            },
            ..ThemeConfig::default()
        };
        Theme::load(&config, corner_radius, true).expect("the shipped theme loads")
    }

    #[test]
    fn every_surface_follows_the_frame_radius_by_default() {
        // The one shared value every surface had before radii were per-surface.
        let theme = theme_with(12, Radii::default());
        assert_eq!(theme.radius_launcher(1.0), 12);
        assert_eq!(theme.radius_calendar(1.0), 12);
        assert_eq!(theme.radius_popup(1.0), 12);
        assert_eq!(theme.radius_thumbnail(1.0), 12);
        assert_eq!(theme.radius_frame(1.0), 12);
        // The bar is the exception: flush with its edge unless it says otherwise.
        assert_eq!(theme.radius_bar(1.0), 0);
    }

    #[test]
    fn a_named_radius_detaches_one_surface() {
        let radii = Radii {
            launcher: Some(2.0),
            popup: Some(0.0),
            ..Radii::default()
        };
        let theme = theme_with(12, radii);
        assert_eq!(theme.radius_launcher(1.0), 2);
        assert_eq!(
            theme.radius_popup(1.0),
            1,
            "zero clamps to one device pixel"
        );
        assert_eq!(theme.radius_calendar(1.0), 12, "the rest follow the config");
    }

    #[test]
    fn radii_scale_with_the_output() {
        let theme = theme_with(12, Radii::default());
        assert_eq!(theme.radius_launcher(2.0), 24);
        assert_eq!(theme.radius_launcher(1.5), 18);
    }

    #[test]
    fn a_frame_radius_can_be_made_square() {
        // An explicit zero is a square frame, not "follow the configuration".
        let radii = Radii {
            frame: Some(0.0),
            ..Radii::default()
        };
        assert_eq!(theme_with(12, radii).radius_frame(1.0), 0);

        // With no configuration radius the frame falls back, as it always has.
        assert_eq!(
            theme_with(0, Radii::default()).radius_frame(1.0),
            Metrics::default().frame.fallback_radius as u16
        );
    }

    #[test]
    fn the_bar_can_be_rounded() {
        let radii = Radii {
            bar: Some(8.0),
            ..Radii::default()
        };
        assert_eq!(theme_with(12, radii).radius_bar(1.0), 8);
        assert_eq!(theme_with(12, radii).radius_bar(2.0), 16);
    }

    #[test]
    fn the_corner_curve_comes_from_the_theme_and_is_clamped() {
        let theme = theme_with(12, Radii::default());
        assert_eq!(theme.roundness(), Roundness(2.65));
        assert_eq!(Roundness(1.0).clamped(), 1.5, "flatter than an ellipse");
        assert_eq!(Roundness(99.0).clamped(), 12.0, "past a squarer shoulder");
    }
}

#[cfg(test)]
mod icon_rounding_tests {
    use super::*;

    fn theme_with_icons(icon_radius: f64) -> Theme {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../themes/maverick");
        let config = ThemeConfig {
            name: dir.display().to_string(),
            metrics: MetricsPatch {
                icon_radius: Some(icon_radius),
                ..MetricsPatch::default()
            },
            ..ThemeConfig::default()
        };
        Theme::load(&config, 12, true).expect("the shipped theme loads")
    }

    fn solid(size: u16) -> Raster {
        let mut raster = Raster::new(size, size);
        for pixel in raster.data.chunks_exact_mut(4) {
            pixel.copy_from_slice(&[200, 100, 50, 255]);
        }
        raster
    }

    fn alpha_at(raster: &Raster, x: u16, y: u16) -> u8 {
        raster.data[(usize::from(y) * usize::from(raster.width) + usize::from(x)) * 4 + 3]
    }

    #[test]
    fn the_default_theme_rounds_no_icon() {
        // "The existing theme must be the default": with no icon radius the
        // artwork is handed through untouched, corner pixels included.
        let theme = theme_with_icons(0.0);
        assert!(theme.icon_mask(32, 32).is_none());
        assert!(theme.round_icon(&solid(32)).is_none());
    }

    #[test]
    fn a_radius_cuts_the_corners_and_keeps_the_middle() {
        let theme = theme_with_icons(0.35);
        let rounded = theme.round_icon(&solid(32)).expect("rounds");

        assert_eq!(alpha_at(&rounded, 0, 0), 0, "the corner is cut away");
        assert_eq!(alpha_at(&rounded, 31, 0), 0);
        assert_eq!(alpha_at(&rounded, 0, 31), 0);
        assert_eq!(alpha_at(&rounded, 31, 31), 0);
        assert_eq!(alpha_at(&rounded, 16, 16), 255, "the middle is untouched");
        // The edges away from the corners stay.
        assert_eq!(alpha_at(&rounded, 16, 0), 255);
        assert_eq!(*rounded.data.first().unwrap(), 0, "the corner pixel clears");
    }

    #[test]
    fn cutting_is_a_multiply_so_the_colour_keeps_its_hue() {
        let theme = theme_with_icons(0.5);
        let rounded = theme.round_icon(&solid(40)).expect("rounds");
        // Every surviving pixel keeps the source's ratios.
        for pixel in rounded.data.chunks_exact(4) {
            if pixel[3] == 0 {
                continue;
            }
            let alpha = u32::from(pixel[3]);
            assert_eq!(u32::from(pixel[0]), 200 * alpha / 255, "red tracks alpha");
            assert_eq!(u32::from(pixel[1]), 100 * alpha / 255, "green tracks alpha");
            assert_eq!(u32::from(pixel[2]), 50 * alpha / 255, "blue tracks alpha");
        }
    }

    #[test]
    fn the_mask_is_cached_per_box_and_curve() {
        let theme = theme_with_icons(0.35);
        let first = theme.icon_mask(24, 24).expect("a mask");
        let second = theme.icon_mask(24, 24).expect("the same mask");
        assert!(std::rc::Rc::ptr_eq(&first, &second), "built once per size");
    }
}

#[cfg(test)]
mod fit_tests {
    use super::*;

    fn theme() -> Theme {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../themes/maverick");
        let config = ThemeConfig {
            name: dir.display().to_string(),
            ..ThemeConfig::default()
        };
        Theme::load(&config, 12, true).expect("the shipped theme loads")
    }

    /// Extent of the non-transparent pixels, as `(left, top, right, bottom)`.
    fn bounds(raster: &Raster) -> Option<(u32, u32, u32, u32)> {
        let (mut left, mut top, mut right, mut bottom) = (u32::MAX, u32::MAX, 0, 0);
        let mut found = false;
        for (index, pixel) in raster.data.chunks_exact(4).enumerate() {
            if pixel[3] == 0 {
                continue;
            }
            found = true;
            let x = (index as u32) % u32::from(raster.width);
            let y = (index as u32) / u32::from(raster.width);
            left = left.min(x);
            top = top.min(y);
            right = right.max(x);
            bottom = bottom.max(y);
        }
        found.then_some((left, top, right, bottom))
    }

    #[test]
    fn stretch_fills_the_box_and_distorts_a_square_asset() {
        // `start.svg` is square artwork with a one-unit margin. Stretched into a
        // 4:1 box it keeps that margin as a fraction, so the drawn extent is
        // 4:1 too — that is the distortion.
        let theme = theme();
        let stretched = theme
            .fitted_asset("start", Fit::Stretch, 80, 20)
            .expect("stretches");
        let (left, top, right, bottom) = bounds(&stretched).expect("has pixels");
        let (drawn_w, drawn_h) = (right - left + 1, bottom - top + 1);
        assert!(
            drawn_w >= 3 * drawn_h,
            "a square asset stretched into 4:1 comes out wide: {drawn_w}x{drawn_h}"
        );
        assert!(
            left <= 4 && right >= 75,
            "it reaches the box edges: {left}..{right}"
        );
    }

    #[test]
    fn contain_keeps_the_asset_square_and_never_crops() {
        let theme = theme();
        let contained = theme
            .fitted_asset("start", Fit::Contain, 80, 20)
            .expect("contains");

        let (left, top, right, bottom) = bounds(&contained).expect("has pixels");
        let drawn_w = right - left + 1;
        let drawn_h = bottom - top + 1;
        assert!(
            drawn_w.abs_diff(drawn_h) <= 2,
            "a square asset stays square: {drawn_w}x{drawn_h}"
        );
        assert!(
            drawn_w <= 80 && drawn_h <= 20,
            "the artwork never exceeds its box"
        );
        // Centred horizontally, and using the full height of the short axis.
        let centre = (u32::from(contained.width)) / 2;
        assert!(
            (left + drawn_w / 2).abs_diff(centre) <= 2,
            "centred: {:?}",
            (left, drawn_w, centre)
        );
        assert!(drawn_h >= 16, "fills the height it can use: {drawn_h}");
    }

    #[test]
    fn contain_in_a_box_of_the_same_ratio_matches_stretch() {
        // Square in, square out: the two modes agree, so a theme that sets
        // `contain` on square artwork changes nothing.
        let theme = theme();
        let stretched = theme
            .fitted_asset("start", Fit::Stretch, 32, 32)
            .expect("stretches");
        let contained = theme
            .fitted_asset("start", Fit::Contain, 32, 32)
            .expect("contains");
        assert_eq!(stretched.data, contained.data);
    }

    #[test]
    fn a_contained_asset_has_no_pixels_outside_it() {
        let theme = theme();
        let contained = theme
            .fitted_asset("start", Fit::Contain, 80, 20)
            .expect("contains");
        // The left and right of a letterboxed box are transparent, not black.
        let mid = (u32::from(contained.height) / 2) * u32::from(contained.width) * 4;
        assert_eq!(contained.data[mid as usize + 3], 0, "letterbox is clear");
    }
}

#[cfg(test)]
mod fill_tests {
    use super::*;

    fn pixel(raster: &Raster, x: u16, y: u16) -> [u8; 4] {
        let at = (usize::from(y) * usize::from(raster.width) + usize::from(x)) * 4;
        [
            raster.data[at],
            raster.data[at + 1],
            raster.data[at + 2],
            raster.data[at + 3],
        ]
    }

    #[test]
    fn a_semi_transparent_colour_is_premultiplied_before_it_is_added() {
        // Half-opacity red over black must be half red, not full red. This is
        // the bug that made a `#d8dee920` divider a bright line.
        let mut canvas = Raster::new(4, 4);
        fill_rect_opacity(
            &mut canvas,
            0,
            0,
            4,
            4,
            Rgba::parse("#ff000080").unwrap(),
            1.0,
        );
        let [r, g, b, a] = pixel(&canvas, 1, 1);
        assert!((r as i16 - 128).abs() <= 1, "red is half strength, got {r}");
        assert_eq!((g, b), (0, 0));
        assert!((a as i16 - 128).abs() <= 1, "alpha is half, got {a}");
    }

    #[test]
    fn a_faint_colour_stays_faint() {
        // `bar_foreground` at 0x20 over a dark panel: barely visible, which is
        // what a divider is for.
        let mut canvas = Raster::new(4, 4);
        for px in canvas.data.chunks_exact_mut(4) {
            px.copy_from_slice(&[16, 20, 24, 255]);
        }
        fill_rect_opacity(
            &mut canvas,
            0,
            0,
            4,
            4,
            Rgba::parse("#d8dee920").unwrap(),
            1.0,
        );
        let [r, _, _, _] = pixel(&canvas, 1, 1);
        assert!(
            r < 60,
            "a 12% colour over a dark panel must stay dark, got {r}"
        );
    }

    #[test]
    fn an_opaque_colour_ignores_the_alpha_path() {
        let mut canvas = Raster::new(4, 4);
        fill_rect_opacity(
            &mut canvas,
            0,
            0,
            4,
            4,
            Rgba::parse("#204080").unwrap(),
            1.0,
        );
        assert_eq!(pixel(&canvas, 1, 1), [0x20, 0x40, 0x80, 0xff]);
    }

    #[test]
    fn a_painted_shape_honours_its_opacity_once() {
        // The bug this guards: `set_color` takes straight alpha and the
        // renderer premultiplies, so scaling the channels too made a 16%
        // highlight about 1/255 and invisible.
        let mut theme_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../themes/maverick");
        if !theme_dir.is_dir() {
            theme_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("themes/maverick");
        }
        let config = ThemeConfig {
            name: theme_dir.display().to_string(),
            ..ThemeConfig::default()
        };
        let theme = Theme::load(&config, 12, true).expect("theme");

        let mut canvas = Raster::new(40, 40);
        for px in canvas.data.chunks_exact_mut(4) {
            px.copy_from_slice(&[0, 0, 0, 255]);
        }
        let path = squircle_rect(0.0, 0.0, 40.0, 40.0, theme.roundness()).expect("path");
        // 16% of the accent over black must be clearly visible, not a rounding
        // error: roughly 16% of the accent's own channels.
        theme.paint_path(
            &mut canvas,
            (0.0, 0.0, 40.0, 40.0),
            &path,
            &Paint::Colour(theme.accent),
            theme.accent,
            0.16,
        );
        let [r, _, b, _] = pixel(&canvas, 20, 20);
        let expected_r = (u32::from(theme.accent.r) * 41 / 255) as u8;
        let expected_b = (u32::from(theme.accent.b) * 41 / 255) as u8;
        assert!(
            r.abs_diff(expected_r) <= 3,
            "red {r} should be about {expected_r}"
        );
        assert!(
            b.abs_diff(expected_b) <= 3,
            "blue {b} should be about {expected_b}"
        );
    }

    #[test]
    fn opacity_multiplies_the_colours_own_alpha() {
        // 50% colour at 50% opacity is 25% coverage.
        let mut canvas = Raster::new(4, 4);
        fill_rect_opacity(
            &mut canvas,
            0,
            0,
            4,
            4,
            Rgba::parse("#ffffff80").unwrap(),
            0.5,
        );
        let [r, _, _, a] = pixel(&canvas, 1, 1);
        assert!((r as i16 - 64).abs() <= 2, "quarter strength, got {r}");
        assert!((a as i16 - 64).abs() <= 2, "quarter alpha, got {a}");
    }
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

#[cfg(test)]
mod asset_tests {
    use super::*;

    fn shipped_theme() -> Theme {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../themes/maverick");
        let config = ThemeConfig {
            name: dir.display().to_string(),
            ..ThemeConfig::default()
        };
        Theme::load(&config, 12, true).expect("the shipped theme loads")
    }

    #[test]
    fn a_shipped_asset_rasterises_with_pixels() {
        let theme = shipped_theme();
        let raster = theme.asset("bar", 200, 32).expect("bar.svg rasterises");
        assert_eq!((raster.width, raster.height), (200, 32));
        assert!(
            raster.data.iter().any(|byte| *byte != 0),
            "bar.svg rendered an empty raster"
        );
    }

    #[test]
    fn painting_a_rectangle_leaves_pixels() {
        let theme = shipped_theme();
        let mut canvas = Raster::new(200, 32);
        theme.paint_rect(
            &mut canvas,
            0.0,
            0.0,
            200.0,
            32.0,
            &theme.paints.bar,
            theme.bar_background,
            1.0,
        );
        assert!(
            canvas.data.iter().any(|byte| *byte != 0),
            "the bar paint drew nothing"
        );
    }
}
