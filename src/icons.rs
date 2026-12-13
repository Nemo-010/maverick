//! Application icons.
//!
//! Two sources, in this order:
//!
//! 1. `_NET_WM_ICON` on the window, which is what the application itself
//!    published. This is the only source that is certain to be the right icon.
//! 2. The icon theme, resolved from the `Icon=` key of the application's
//!    `.desktop` file.
//!
//! Both are rasterised at the dock's device size before anything is drawn, so a
//! 1.5x dock gets a 1.5x icon rather than a stretched 1x one. SVG and PNG are
//! both supported: an icon theme is a mix of the two and refusing one of them
//! would leave holes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use x11rb::protocol::xproto::ConnectionExt as _;

use crate::text::TextEngine;
use crate::theme::Raster;

/// Preferred icon sizes, largest first. A theme is asked for the smallest entry
/// that still covers the device size, because downscaling reads better than
/// upscaling.
const THEME_SIZES: &[u32] = &[512, 256, 192, 128, 96, 64, 48, 32, 24, 16];

pub struct IconCache {
    /// `None` records a name that has no icon file, so a row without art does
    /// not walk the theme directories again on the next frame.
    cache: HashMap<(String, u16), Option<Raster>>,
    /// The corner rounding the cached icons were cut with, as
    /// `(fraction, curve)` in bits. The mask is applied when an icon is loaded,
    /// not when it is drawn, so a row costs a multiply once instead of once per
    /// frame; a theme change that moves either value drops the cache.
    rounding: Option<(u32, u64)>,
    /// Fallback tiles, which depend on the accent colour and the initial.
    placeholders: HashMap<(String, u16, String), Raster>,
    roots: Vec<PathBuf>,
}

impl IconCache {
    pub fn new() -> Self {
        let mut roots = Vec::new();

        if let Some(data) = std::env::var_os("XDG_DATA_HOME") {
            roots.push(PathBuf::from(data).join("icons"));
        } else if let Some(home) = std::env::var_os("HOME") {
            let home = PathBuf::from(home);
            roots.push(home.join(".local/share/icons"));
            roots.push(home.join(".icons"));
        }

        if let Some(dirs) = std::env::var_os("XDG_DATA_DIRS") {
            for dir in std::env::split_paths(&dirs) {
                roots.push(dir.join("icons"));
            }
        } else {
            roots.push(PathBuf::from("/usr/local/share/icons"));
            roots.push(PathBuf::from("/usr/share/icons"));
        }

        roots.push(PathBuf::from("/usr/share/pixmaps"));

        // Flatpak may not put its export trees in XDG_DATA_DIRS for every
        // launcher environment, but its `.desktop` files name icons from them.
        if let Some(data_home) = std::env::var_os("XDG_DATA_HOME") {
            roots.push(PathBuf::from(data_home).join("flatpak/exports/share/icons"));
        } else if let Some(home) = std::env::var_os("HOME") {
            roots.push(PathBuf::from(home).join(".local/share/flatpak/exports/share/icons"));
        }
        roots.push(PathBuf::from("/var/lib/flatpak/exports/share/icons"));

        // Host icons are needed for host desktop files seen through
        // `/run/host`; the container's own `/usr/share/icons` does not contain
        // them.
        if Path::new("/run/host/usr/share/icons").is_dir() {
            roots.push(PathBuf::from("/run/host/usr/share/icons"));
        }
        if Path::new("/run/host/usr/local/share/icons").is_dir() {
            roots.push(PathBuf::from("/run/host/usr/local/share/icons"));
        }
        if Path::new("/run/host/usr/share/pixmaps").is_dir() {
            roots.push(PathBuf::from("/run/host/usr/share/pixmaps"));
        }

        // Host Flatpak exports. A container sees the host's system Flatpak
        // installation under `/run/host`, and the `.desktop` files from that
        // export name icons that are only in the matching export tree.
        for path in [
            "/run/host/var/lib/flatpak/exports/share/icons",
            "/run/host/var/lib/snapd/desktop/icons",
        ] {
            if Path::new(path).is_dir() {
                roots.push(PathBuf::from(path));
            }
        }
        if let Some(home) = std::env::var_os("HOME") {
            let home = Path::new(&home);
            let user_exports = Path::new("/run/host")
                .join(home.strip_prefix("/").unwrap_or(home))
                .join(".local/share/flatpak/exports/share/icons");
            if user_exports.is_dir() {
                roots.push(user_exports);
            }
        }

        Self {
            cache: HashMap::new(),
            rounding: None,
            placeholders: HashMap::new(),
            roots,
        }
    }

    /// Follow the theme's icon rounding.
    ///
    /// Called before an icon is asked for; it is a comparison on the common
    /// path, and only a theme that changes the rounding drops the cached art.
    pub fn set_rounding(&mut self, theme: &crate::theme::Theme) {
        let wanted = (theme.radius_icon() > 0.0).then(|| {
            (
                (theme.radius_icon() * 1000.0).round() as u32,
                theme.roundness().clamped().to_bits(),
            )
        });
        if self.rounding == wanted {
            return;
        }
        self.rounding = wanted;
        self.cache.clear();
    }

    /// Cut the theme's corner into an icon, if the theme asks for one.
    fn round(&self, raster: Raster, theme: Option<&crate::theme::Theme>) -> Raster {
        match theme {
            Some(theme) => theme.round_icon(&raster).unwrap_or(raster),
            None => raster,
        }
    }

    /// Add an `IconThemePath` published by a tray item. Chromium/Electron put
    /// their status icons in a private temporary directory, so the named icon
    /// is not in any system theme.
    pub fn add_root(&mut self, root: &str) {
        if root.is_empty() {
            return;
        }
        let root = PathBuf::from(root);
        if root.is_dir() && !self.roots.contains(&root) {
            self.roots.insert(0, root);
        }
    }

    /// Icon for a named application, sized for the target.
    ///
    /// `theme` is `Some` wherever the icon is drawn as app artwork the theme
    /// may round; the tray resolves icons in one pass and is rounded afterwards,
    /// so it passes `None`.
    pub fn themed(
        &mut self,
        theme: Option<&crate::theme::Theme>,
        name: &str,
        size: u16,
    ) -> Option<Raster> {
        if name.is_empty() || size == 0 {
            return None;
        }

        let key = (name.to_string(), size);
        if let Some(cached) = self.cache.get(&key) {
            return cached.clone();
        }

        let raster = self
            .load_themed(name, size)
            .map(|raster| self.round(raster, theme));

        if self.cache.len() > 256 {
            self.cache.clear();
        }
        self.cache.insert(key, raster.clone());

        raster
    }

    /// The fallback tile for an entry with no icon, cached per initial, size
    /// and accent.
    ///
    /// A launcher or dock row without an icon used to rasterise a superellipse
    /// and a glyph on every frame, which is the most expensive thing on the row
    /// and the most repeated.
    pub fn placeholder(
        &mut self,
        size: u16,
        theme: &crate::theme::Theme,
        text: &TextEngine,
        initial: &str,
    ) -> Raster {
        // Keyed on the paint as well as the letter, so a theme change is a
        // different tile rather than a stale one.
        let paint = format!("{:?}", theme.paints.placeholder);
        let key = (initial.to_string(), size, paint);
        if let Some(cached) = self.placeholders.get(&key) {
            return cached.clone();
        }

        let raster = placeholder(size, theme, text, initial);
        if self.placeholders.len() > 256 {
            self.placeholders.clear();
        }
        self.placeholders.insert(key, raster.clone());
        raster
    }

    fn load_themed(&mut self, name: &str, size: u16) -> Option<Raster> {
        let path = self.find(name)?;
        let bytes = std::fs::read(&path).ok()?;

        // Themes and desktop files sometimes point at an icon with no
        // extension. Sniff SVG instead of trusting the file name, so those
        // icons are not silently dropped.
        let svg_by_extension = path.extension().and_then(|ext| ext.to_str()) == Some("svg");
        let svg_by_content = path.extension().is_none()
            && std::str::from_utf8(&bytes).is_ok_and(|text| text.contains("<svg"));

        let raster = if svg_by_extension || svg_by_content {
            let text = std::str::from_utf8(&bytes).ok()?;
            rasterise_svg(text, size, size)?
        } else {
            rasterise_image(&bytes, size)?
        };

        Some(raster)
    }

    /// Locate an icon file under the theme roots.
    ///
    /// The layout is `<root>/<theme>/<context>/<size>/<name>.<ext>` or
    /// `<root>/<theme>/<size>x<size>/<context>/<name>.<ext>`; rather than
    /// encode every variant, the roots are walked and the first file whose stem
    /// matches and whose extension is one of the two supported ones wins, with
    /// larger sizes preferred.
    fn find(&self, name: &str) -> Option<PathBuf> {
        // An absolute path is already the icon file: use it directly, with or
        // without one of the supported extensions.
        if Path::new(name).is_absolute() {
            let path = Path::new(name);
            if path.is_file() {
                return Some(path.to_path_buf());
            }
            for ext in ["svg", "png"] {
                let with_extension = PathBuf::from(format!("{name}.{ext}"));
                if with_extension.is_file() {
                    return Some(with_extension);
                }
            }
            return None;
        }

        for root in &self.roots {
            // Pixmaps directory: icons live flat here.
            for ext in ["svg", "png"] {
                let direct = root.join(format!("{name}.{ext}"));
                if direct.is_file() {
                    return Some(direct);
                }
            }

            if let Some(found) = scan_theme(root, name) {
                return Some(found);
            }
        }

        None
    }

    /// Icon published by the application in `_NET_WM_ICON`.
    ///
    /// The property is a list of `PIXEL32` entries, each `width, height` followed
    /// by `width * height` ARGB values. The largest entry that is not larger than
    /// twice the target is used: a 512x512 icon scaled to 48 is both wasteful and
    /// worse looking than the 64x64 entry the application also shipped.
    pub fn window_icon(
        &mut self,
        theme: Option<&crate::theme::Theme>,
        x11: &crate::x11::X11,
        window: u32,
        size: u16,
    ) -> Option<Raster> {
        if size == 0 {
            return None;
        }

        let key = (format!("#window{window}"), size);
        if let Some(cached) = self.cache.get(&key) {
            return cached.clone();
        }

        let reply = x11
            .conn
            .get_property(
                false,
                window,
                x11.atoms.net_wm_icon,
                x11rb::protocol::xproto::AtomEnum::CARDINAL,
                0,
                1 << 20,
            )
            .ok()?
            .reply()
            .ok()?;

        let values: Vec<u32> = reply.value32()?.collect();
        let (width, height, pixels) = best_icon(&values, u32::from(size) * 2)?;
        let raster = self.round(raster_from_argb(pixels, width, height, size), theme);

        if self.cache.len() > 256 {
            self.cache.clear();
        }
        self.cache.insert(key, Some(raster.clone()));

        Some(raster)
    }
}

impl Default for IconCache {
    fn default() -> Self {
        Self::new()
    }
}

/// Pick the best `_NET_WM_ICON` entry. Returns width, height and the pixel slice.
fn best_icon(values: &[u32], limit: u32) -> Option<(u32, u32, &[u32])> {
    let mut best: Option<(u32, u32, &[u32])> = None;
    let mut best_score = u32::MAX;
    let mut at = 0usize;

    while at + 2 <= values.len() {
        let width = values[at];
        let height = values[at + 1];
        let count = (width as usize).checked_mul(height as usize)?;

        if at + 2 + count > values.len() || width == 0 || height == 0 {
            break;
        }

        let pixels = &values[at + 2..at + 2 + count];

        // Prefer the smallest icon that is at least the limit; if none is, take
        // the largest available.
        let score = if width >= limit {
            width
        } else {
            u32::MAX / 2 + (limit - width)
        };

        if score < best_score {
            best_score = score;
            best = Some((width, height, pixels));
        }

        at += 2 + count;
    }

    best
}

/// Decode a `_NET_WM_ICON` property and scale its best entry.
pub(crate) fn from_net_wm_icon(values: &[u32], size: u16) -> Option<Raster> {
    if size == 0 {
        return None;
    }
    let (width, height, pixels) = best_icon(values, u32::from(size) * 2)?;
    Some(raster_from_argb(pixels, width, height, size))
}

/// Build a premultiplied RGBA raster from `_NET_WM_ICON` data, scaled to `size`.
/// Premultiplied RGBA, scaled to a square. Public because the tray hands over
/// pixels in exactly this form.
pub fn from_rgba(pixels: &[u8], width: u32, height: u32, size: u16) -> Option<Raster> {
    if width == 0 || height == 0 || size == 0 {
        return None;
    }
    let needed = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if pixels.len() < needed {
        return None;
    }

    let (pixels, width, height) = trim_icon(pixels, width, height);
    Some(scale_rgba(&pixels, width, height, size))
}

fn raster_from_argb(pixels: &[u32], width: u32, height: u32, size: u16) -> Raster {
    let mut source = Vec::with_capacity(pixels.len() * 4);

    for argb in pixels {
        let a = ((argb >> 24) & 0xff) as u8;
        let r = ((argb >> 16) & 0xff) as u8;
        let g = ((argb >> 8) & 0xff) as u8;
        let b = (argb & 0xff) as u8;

        // ICCCM says the data is straight alpha; every consumer of a 32-bit
        // visual expects premultiplied.
        source.push(premultiply(r, a));
        source.push(premultiply(g, a));
        source.push(premultiply(b, a));
        source.push(a);
    }

    let (source, width, height) = trim_icon(&source, width, height);
    scale_rgba(&source, width, height, size)
}

fn premultiply(channel: u8, alpha: u8) -> u8 {
    ((u32::from(channel) * u32::from(alpha)) / 255) as u8
}

fn rasterise_svg(text: &str, width: u16, height: u16) -> Option<Raster> {
    let options = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_str(text, &options).ok()?;

    let mut raster = Raster::new(width, height);
    let size = tree.size();
    if size.width() <= 0.0 || size.height() <= 0.0 {
        return None;
    }

    let transform = resvg::tiny_skia::Transform::from_scale(
        f32::from(width) / size.width(),
        f32::from(height) / size.height(),
    );

    let mut pixmap = raster.pixmap()?;
    resvg::render(&tree, transform, &mut pixmap);

    Some(raster)
}

fn rasterise_image(bytes: &[u8], size: u16) -> Option<Raster> {
    let image = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (width, height) = image.dimensions();

    // `image` gives straight alpha; the rest of the WM works in premultiplied
    // RGBA, and the scaler blends in that space.
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for px in image.pixels() {
        let a = px[3];
        rgba.push(premultiply(px[0], a));
        rgba.push(premultiply(px[1], a));
        rgba.push(premultiply(px[2], a));
        rgba.push(a);
    }

    let (rgba, width, height) = trim_icon(&rgba, width, height);
    Some(scale_rgba(&rgba, width, height, size))
}

/// Icons from Wine and a few legacy desktops are often a tiny glyph in a large
/// transparent or uniformly coloured canvas. Cropping that canvas before
/// scaling makes the visible mark fill the tray cell instead of staying a dot in
/// the middle.
fn trim_icon(source: &[u8], width: u32, height: u32) -> (Vec<u8>, u32, u32) {
    let (source, width, height) = trim_transparent(source, width, height);
    trim_uniform_background(&source, width, height)
}

fn trim_transparent(source: &[u8], width: u32, height: u32) -> (Vec<u8>, u32, u32) {
    if width == 0 || height == 0 {
        return (source.to_vec(), width, height);
    }
    let mut min_x = width;
    let mut min_y = height;
    let mut max_x = 0;
    let mut max_y = 0;
    let mut found = false;

    for y in 0..height {
        for x in 0..width {
            let offset = ((y * width + x) * 4) as usize;
            if source.get(offset + 3).copied().unwrap_or(0) > 16 {
                found = true;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    if !found || (min_x == 0 && min_y == 0 && max_x + 1 == width && max_y + 1 == height) {
        return (source.to_vec(), width, height);
    }

    let cropped_width = max_x - min_x + 1;
    let cropped_height = max_y - min_y + 1;
    let mut cropped = Vec::with_capacity((cropped_width * cropped_height * 4) as usize);
    for y in min_y..=max_y {
        let start = ((y * width + min_x) * 4) as usize;
        let end = start + (cropped_width * 4) as usize;
        if let Some(row) = source.get(start..end) {
            cropped.extend_from_slice(row);
        }
    }
    (cropped, cropped_width, cropped_height)
}

fn trim_uniform_background(source: &[u8], width: u32, height: u32) -> (Vec<u8>, u32, u32) {
    if width < 3 || height < 3 {
        return (source.to_vec(), width, height);
    }
    let corner = |x: u32, y: u32| -> [u8; 4] {
        let at = ((y * width + x) * 4) as usize;
        [source[at], source[at + 1], source[at + 2], source[at + 3]]
    };
    let background = corner(0, 0);
    if background[3] < 16 {
        return (source.to_vec(), width, height);
    }
    for (x, y) in [(width - 1, 0), (0, height - 1), (width - 1, height - 1)] {
        let other = corner(x, y);
        if other[3] < 16 || colour_distance(background, other) > 24 {
            return (source.to_vec(), width, height);
        }
    }

    let mut min_x = width;
    let mut min_y = height;
    let mut max_x = 0;
    let mut max_y = 0;
    let mut found = false;
    for y in 0..height {
        for x in 0..width {
            let pixel = corner(x, y);
            if pixel[3] > 16 && colour_distance(background, pixel) > 24 {
                found = true;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    if !found || (min_x == 0 && min_y == 0 && max_x + 1 == width && max_y + 1 == height) {
        return (source.to_vec(), width, height);
    }

    let cropped_width = max_x - min_x + 1;
    let cropped_height = max_y - min_y + 1;
    let mut cropped = Vec::with_capacity((cropped_width * cropped_height * 4) as usize);
    for y in min_y..=max_y {
        let start = ((y * width + min_x) * 4) as usize;
        let end = start + (cropped_width * 4) as usize;
        if let Some(row) = source.get(start..end) {
            cropped.extend_from_slice(row);
        }
    }
    (cropped, cropped_width, cropped_height)
}

fn colour_distance(a: [u8; 4], b: [u8; 4]) -> u32 {
    let dr = i32::from(a[0]) - i32::from(b[0]);
    let dg = i32::from(a[1]) - i32::from(b[1]);
    let db = i32::from(a[2]) - i32::from(b[2]);
    (dr * dr + dg * dg + db * db) as u32
}

/// Bilinear scale to a square. Icons are square in every theme that matters and
/// the dock only ever asks for squares, so one factor is enough.
fn scale_rgba(source: &[u8], width: u32, height: u32, size: u16) -> Raster {
    let mut target = Raster::new(size, size);
    let tw = f32::from(size);
    let th = f32::from(size);

    for y in 0..size {
        for x in 0..size {
            let sx = (f32::from(x) + 0.5) * (width as f32 / tw);
            let sy = (f32::from(y) + 0.5) * (height as f32 / th);

            let (x0, y0, x1, y1, fx, fy) = bilinear_weights(sx, sy, width, height);
            let at = |px: u32, py: u32| -> [f32; 4] {
                let offset = ((py * width + px) * 4) as usize;
                [
                    f32::from(source[offset]),
                    f32::from(source[offset + 1]),
                    f32::from(source[offset + 2]),
                    f32::from(source[offset + 3]),
                ]
            };

            let p00 = at(x0, y0);
            let p10 = at(x1, y0);
            let p01 = at(x0, y1);
            let p11 = at(x1, y1);

            let mut out = [0u8; 4];
            for channel in 0..4 {
                let top = p00[channel] + (p10[channel] - p00[channel]) * fx;
                let bottom = p01[channel] + (p11[channel] - p01[channel]) * fx;
                out[channel] = (top + (bottom - top) * fy).clamp(0.0, 255.0) as u8;
            }

            let offset = (usize::from(y) * usize::from(size) + usize::from(x)) * 4;
            target.data[offset..offset + 4].copy_from_slice(&out);
        }
    }

    target
}

fn bilinear_weights(sx: f32, sy: f32, width: u32, height: u32) -> (u32, u32, u32, u32, f32, f32) {
    let cx = (sx - 0.5).max(0.0);
    let cy = (sy - 0.5).max(0.0);

    let x0 = (cx.floor() as u32).min(width - 1);
    let y0 = (cy.floor() as u32).min(height - 1);
    let x1 = (x0 + 1).min(width - 1);
    let y1 = (y0 + 1).min(height - 1);

    (x0, y0, x1, y1, cx - cx.floor(), cy - cy.floor())
}

/// Scan one theme root for a matching icon file, preferring larger entries.
fn scan_theme(root: &Path, name: &str) -> Option<PathBuf> {
    let mut best: Option<(u32, PathBuf)> = None;

    let themes = std::fs::read_dir(root).ok()?;
    for theme in themes.flatten() {
        if !theme.path().is_dir() {
            continue;
        }

        for size in THEME_SIZES {
            let stems = [
                theme.path().join(format!("{size}x{size}/apps")),
                theme.path().join(format!("{size}/apps")),
            ];

            for stem in stems {
                for ext in ["svg", "png"] {
                    let candidate = stem.join(format!("{name}.{ext}"));
                    if candidate.is_file() {
                        let score = *size;
                        best = match best {
                            Some((current, _)) if current >= score => best,
                            _ => Some((score, candidate)),
                        };
                    }
                }
            }
        }

        // Scalable assets beat any fixed size when present.
        let scalable = theme.path().join("scalable/apps");
        for ext in ["svg", "png"] {
            let candidate = scalable.join(format!("{name}.{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    best.map(|(_, path)| path)
}

/// Fallback tile: a fully rounded tile in the accent colour with the
/// application's initial, used when neither the window nor the theme has an
/// icon. It uses the same corner roundness as the bar/dock hover pill.
/// The tile drawn for an application with no icon.
///
/// The tile's fill is a theme paint — a colour, a gradient or an asset — and the
/// initial is drawn in the theme's placeholder foreground.
pub fn placeholder(
    size: u16,
    theme: &crate::theme::Theme,
    text: &TextEngine,
    initial: &str,
) -> Raster {
    let mut raster = Raster::new(size, size);
    let side = f32::from(size);
    if let Some(path) = crate::theme::squircle_rect(0.0, 0.0, side, side, theme.roundness()) {
        theme.paint_path(
            &mut raster,
            (0.0, 0.0, side, side),
            &path,
            &theme.paints.placeholder,
            theme.placeholder_background,
            1.0,
        );
    }

    let px = side * theme.metrics.placeholder.font_scale as f32;
    let (text_width, _) = text.measure(initial, px);
    let baseline = side / 2.0 + px * theme.metrics.text_baseline as f32;

    text.draw(
        &mut raster,
        initial,
        (side - text_width) / 2.0,
        baseline,
        px,
        theme.placeholder_foreground,
    );

    raster
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_smallest_icon_that_covers_the_target() {
        // Two entries: 16x16 and 64x64. A 48px dock should take the 64.
        let mut values = vec![16, 16];
        values.extend(std::iter::repeat_n(0xff00_00ff, 16 * 16));
        values.extend_from_slice(&[64, 64]);
        values.extend(std::iter::repeat_n(0xff00_ff00, 64 * 64));

        let (width, _, _) = best_icon(&values, 96).expect("an icon");
        assert_eq!(width, 64);
    }

    #[test]
    fn falls_back_to_the_largest_when_nothing_covers_the_target() {
        let mut values = vec![16, 16];
        values.extend(std::iter::repeat_n(0u32, 16 * 16));

        let (width, _, _) = best_icon(&values, 512).expect("an icon");
        assert_eq!(width, 16);
    }

    #[test]
    fn an_absolute_svg_without_an_extension_is_an_icon() {
        let path = std::env::temp_dir().join(format!(
            "maverick-extensionless-icon-{}",
            std::process::id()
        ));
        std::fs::write(
            &path,
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16" fill="#4c9aff"/></svg>"##,
        )
        .unwrap();

        let mut cache = IconCache::new();
        let icon = cache
            .themed(None, path.to_str().unwrap(), 32)
            .expect("an icon");

        assert_eq!(icon.width, 32);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn transparent_padding_is_trimmed_before_scaling() {
        let mut pixels = vec![0u8; 8 * 8 * 4];
        for y in 2..6 {
            for x in 3..6 {
                let at = ((y * 8 + x) * 4) as usize;
                pixels[at] = 0xff;
                pixels[at + 3] = 0xff;
            }
        }
        let raster = from_rgba(&pixels, 8, 8, 16).expect("a scaled icon");
        assert_eq!(raster.width, 16);
        assert_eq!(raster.data[3], 0xff);
    }

    #[test]
    fn a_small_mark_in_an_opaque_canvas_fills_the_result() {
        let mut pixels = vec![0u8; 8 * 8 * 4];
        for pixel in pixels.chunks_exact_mut(4) {
            pixel[3] = 0xff;
        }
        for y in 2..6 {
            for x in 2..6 {
                let at = ((y * 8 + x) * 4) as usize;
                pixels[at] = 0xff;
                pixels[at + 1] = 0;
                pixels[at + 2] = 0;
            }
        }
        let raster = from_rgba(&pixels, 8, 8, 16).expect("scaled");
        let centre = ((8 * 16 + 8) * 4) as usize;
        assert_eq!(raster.data[centre], 0xff);
        assert_eq!(raster.data[centre + 1], 0);
    }

    #[test]
    fn truncated_icon_data_is_ignored() {
        // Announces 64x64 but carries two pixels.
        let values = vec![64, 64, 0xff00_0000, 0xff00_0000];
        assert!(best_icon(&values, 48).is_none());
    }
}
