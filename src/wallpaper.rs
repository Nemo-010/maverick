//! Root wallpaper, drawn per output and per workspace.
//!
//! An X window manager should not need a desktop shell to show a background.
//! This module renders the configured source (image, gradient or solid colour)
//! into the root pixmap, with one placement decision per output, and swaps the
//! pixmap when the workspace changes.
//!
//! The scaling names and their meaning follow GNOME's background options:
//! `none`, `scaled`, `stretched`, `zoom`, `centered`, `spanned`, and `mosaic`
//! (GNOME calls the last one `wallpaper`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::Result;
use image::{RgbaImage, imageops};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{ChangeWindowAttributesAux, ConnectionExt as _, Pixmap};

use crate::config::{
    Wallpaper, WallpaperGradient, WallpaperScaling, WallpaperScalingRange, WallpaperSpec,
};
use crate::theme::Rgba;
use crate::x11::{Output, X11};

const DEFAULT_COLOR: &str = "#000000";

const PIXMAP_CACHE: usize = 3;

#[derive(Default)]
pub struct WallpaperState {
    images: HashMap<PathBuf, RgbaImage>,
    /// Effective configuration that produced the current root pixmap.
    current: Option<String>,
    /// Rendered root pixmaps, so revisiting a workspace is a pixmap swap
    /// instead of a decode/scale/upload.
    pixmaps: Vec<(String, Pixmap)>,
}

struct Effective<'a> {
    image: Option<&'a str>,
    gradient: Option<&'a WallpaperGradient>,
    color: Option<&'a str>,
    scaling: WallpaperScaling,
}

impl WallpaperState {
    pub fn apply(
        &mut self,
        x11: &X11,
        config: &Wallpaper,
        workspace: usize,
        outputs: &[Output],
    ) -> Result<()> {
        if !config.enabled {
            self.clear(x11)?;
            return Ok(());
        }

        let workspace_number = (workspace + 1).to_string();
        let signature = wallpaper_signature(config, &workspace_number, outputs);

        // Same wallpaper on another workspace: leave the root pixmap alone.
        if self.current.as_deref() == Some(signature.as_str()) {
            return Ok(());
        }

        // Already rendered for a workspace visited earlier: swap server-side
        // pixmaps, no decoding, scaling or upload.
        if let Some((_, pixmap)) = self
            .pixmaps
            .iter()
            .find(|(key, _)| key == &signature)
            .cloned()
        {
            self.set_pixmap(x11, pixmap)?;
            self.current = Some(signature);
            return Ok(());
        }

        let primary = outputs
            .iter()
            .find(|output| output.primary)
            .or(outputs.first());

        let spanned = match config.scaling_range {
            WallpaperScalingRange::All => config.scaling == WallpaperScaling::Spanned,
            WallpaperScalingRange::PerWallpaper => outputs.iter().any(|output| {
                resolve(config, &workspace_number, output).scaling == WallpaperScaling::Spanned
            }),
        };

        let mut canvas = Raster::new(x11.width, x11.height);
        let base_colour = resolve_colour(config.color.as_deref());
        fill_solid(&mut canvas, base_colour);

        if spanned {
            if let Some(primary) = primary
                && let Some((min_x, min_y, width, height)) = output_union(outputs)
            {
                let effective = resolve(config, &workspace_number, primary);
                let local = self.render(x11, &effective, width, height, WallpaperScaling::Zoom);
                blit_raster(&mut canvas, &local, min_x, min_y);
            }
        } else {
            for output in outputs {
                let effective = resolve(config, &workspace_number, output);
                let local = self.render(
                    x11,
                    &effective,
                    u32::from(output.width),
                    u32::from(output.height),
                    effective.scaling,
                );
                blit_raster(
                    &mut canvas,
                    &local,
                    i32::from(output.x),
                    i32::from(output.y),
                );
            }
        }

        let pixmap = self.create_pixmap(x11, &canvas)?;
        self.set_pixmap(x11, pixmap)?;
        self.current = Some(signature.clone());
        self.pixmaps.push((signature, pixmap));
        while self.pixmaps.len() > PIXMAP_CACHE {
            let current = self.current.as_deref();
            let Some(index) = self
                .pixmaps
                .iter()
                .position(|(key, _)| Some(key.as_str()) != current)
            else {
                break;
            };
            let (_, old) = self.pixmaps.remove(index);
            let _ = x11.conn.free_pixmap(old);
        }
        Ok(())
    }

    fn render(
        &mut self,
        _x11: &X11,
        effective: &Effective<'_>,
        width: u32,
        height: u32,
        scaling: WallpaperScaling,
    ) -> Raster {
        let mut canvas = Raster::new(width as u16, height as u16);
        fill_solid(&mut canvas, resolve_colour(effective.color));

        if let Some(path) = effective.image {
            match self.load(path) {
                Some(image) => draw_image(&mut canvas, image, scaling),
                None => {
                    if let Some(gradient) = effective.gradient {
                        draw_gradient(&mut canvas, gradient);
                    }
                }
            }
        } else if let Some(gradient) = effective.gradient {
            draw_gradient(&mut canvas, gradient);
        }

        canvas
    }

    fn load(&mut self, path: &str) -> Option<&RgbaImage> {
        let path = expand_home(path);
        if !self.images.contains_key(&path) {
            match image::open(&path) {
                Ok(image) => {
                    self.images.insert(path.clone(), image.to_rgba8());
                    if self.images.len() > 8 {
                        self.images.retain(|key, _| key == &path);
                    }
                }
                Err(err) => {
                    tracing::warn!(path = %path.display(), %err, "cannot load wallpaper");
                    return None;
                }
            }
        }
        self.images.get(&path)
    }

    fn create_pixmap(&self, x11: &X11, canvas: &Raster) -> Result<Pixmap> {
        let pixmap = x11.conn.generate_id()?;
        x11.conn.create_pixmap(
            x11.root_depth(),
            pixmap,
            x11.root,
            canvas.width,
            canvas.height,
        )?;
        x11.put_rgba(
            pixmap,
            x11.root_depth(),
            canvas.width,
            canvas.height,
            &canvas.data,
        )?;
        Ok(pixmap)
    }

    fn set_pixmap(&self, x11: &X11, pixmap: Pixmap) -> Result<()> {
        x11.conn.change_window_attributes(
            x11.root,
            &ChangeWindowAttributesAux::new().background_pixmap(pixmap),
        )?;
        x11.conn.clear_area(false, x11.root, 0, 0, 0, 0)?;
        x11.flush();
        Ok(())
    }

    fn clear(&mut self, x11: &X11) -> Result<()> {
        // Always set the root background, even when no wallpaper pixmap was
        // ever installed: otherwise a disabled wallpaper leaves the server's
        // default root (a grey #505050 in yserver) on screen.
        x11.conn.change_window_attributes(
            x11.root,
            &ChangeWindowAttributesAux::new().background_pixel(0),
        )?;
        x11.conn.clear_area(false, x11.root, 0, 0, 0, 0)?;
        for (_, pixmap) in self.pixmaps.drain(..) {
            let _ = x11.conn.free_pixmap(pixmap);
        }
        self.current = None;
        x11.flush();
        Ok(())
    }
}

fn wallpaper_signature(config: &Wallpaper, workspace: &str, outputs: &[Output]) -> String {
    let primary = outputs
        .iter()
        .find(|output| output.primary)
        .or(outputs.first());
    let spanned = match config.scaling_range {
        WallpaperScalingRange::All => config.scaling == WallpaperScaling::Spanned,
        WallpaperScalingRange::PerWallpaper => outputs
            .iter()
            .any(|output| resolve(config, workspace, output).scaling == WallpaperScaling::Spanned),
    };

    let mut signature = String::new();
    if spanned {
        if let Some(primary) = primary {
            let effective = resolve(config, workspace, primary);
            signature.push_str("spanned|");
            append_effective(&mut signature, &effective);
            if let Some((x, y, width, height)) = output_union(outputs) {
                signature.push_str(&format!("|{x},{y},{width},{height}"));
            }
        }
    } else {
        for output in outputs {
            let effective = resolve(config, workspace, output);
            signature.push_str(&format!(
                "{}:{}x{}+{}+{}|",
                output.name, output.width, output.height, output.x, output.y
            ));
            append_effective(&mut signature, &effective);
        }
    }
    signature
}

fn append_effective(signature: &mut String, effective: &Effective<'_>) {
    if let Some(image) = effective.image {
        signature.push_str(image);
        // A file can be replaced in place, as a wallpaper switcher does.
        if let Ok(metadata) = std::fs::metadata(expand_home(image)) {
            signature.push_str(&format!(
                ":{}:{:?}|",
                metadata.len(),
                metadata.modified().ok()
            ));
        }
    }
    signature.push('|');
    if let Some(gradient) = effective.gradient {
        signature.push_str(&format!(
            "{}>{}@{}|",
            gradient.from, gradient.to, gradient.angle
        ));
    }
    signature.push_str(effective.color.unwrap_or(""));
    signature.push('|');
    signature.push_str(match effective.scaling {
        WallpaperScaling::None => "none",
        WallpaperScaling::Scaled => "scaled",
        WallpaperScaling::Stretched => "stretched",
        WallpaperScaling::Zoom => "zoom",
        WallpaperScaling::Centered => "centered",
        WallpaperScaling::Spanned => "spanned",
        WallpaperScaling::Mosaic => "mosaic",
    });
    signature.push('|');
}

fn resolve<'a>(config: &'a Wallpaper, workspace: &str, output: &Output) -> Effective<'a> {
    let workspace_output = config.workspace_outputs.get(workspace).and_then(|outputs| {
        outputs
            .get(&output.name)
            .or_else(|| output.primary.then(|| outputs.get("primary")).flatten())
    });
    let workspace_spec = config.workspaces.get(workspace);
    let output_spec = config.outputs.get(&output.name).or_else(|| {
        output
            .primary
            .then(|| config.outputs.get("primary"))
            .flatten()
    });

    let layers = [workspace_output, workspace_spec, output_spec];
    let source = layers
        .iter()
        .flatten()
        .find_map(|spec| source(spec))
        .or_else(|| base_source(config));

    let scaling = match config.scaling_range {
        WallpaperScalingRange::All => config.scaling,
        WallpaperScalingRange::PerWallpaper => layers
            .iter()
            .flatten()
            .find_map(|spec| spec.scaling)
            .unwrap_or(config.scaling),
    };

    Effective {
        image: source.and_then(|(image, _, _)| image),
        gradient: source.and_then(|(_, gradient, _)| gradient),
        color: layers
            .iter()
            .flatten()
            .find_map(|spec| spec.color.as_deref().filter(|value| !value.is_empty()))
            .or_else(|| config.color.as_deref().filter(|value| !value.is_empty())),
        scaling,
    }
}

type Source<'a> = (
    Option<&'a str>,
    Option<&'a WallpaperGradient>,
    Option<&'a str>,
);

fn source<'a>(spec: &'a WallpaperSpec) -> Option<Source<'a>> {
    let image = spec.image.as_deref().filter(|value| !value.is_empty());
    let color = spec.color.as_deref().filter(|value| !value.is_empty());
    if image.is_some() || spec.gradient.is_some() || color.is_some() {
        Some((image, spec.gradient.as_ref(), color))
    } else {
        None
    }
}

fn base_source(config: &Wallpaper) -> Option<Source<'_>> {
    let image = config.image.as_deref().filter(|value| !value.is_empty());
    if image.is_some() || config.gradient.is_some() || config.color.is_some() {
        Some((image, config.gradient.as_ref(), config.color.as_deref()))
    } else {
        None
    }
}

fn resolve_colour(value: Option<&str>) -> Rgba {
    value
        .and_then(|value| Rgba::parse(value).ok())
        .or_else(|| Rgba::parse(DEFAULT_COLOR).ok())
        .unwrap_or(Rgba {
            r: 0,
            g: 0,
            b: 0,
            a: 255,
        })
}

fn output_union(outputs: &[Output]) -> Option<(i32, i32, u32, u32)> {
    let first = outputs.first()?;
    let mut min_x = i32::from(first.x);
    let mut min_y = i32::from(first.y);
    let mut max_x = min_x + i32::from(first.width);
    let mut max_y = min_y + i32::from(first.height);

    for output in &outputs[1..] {
        min_x = min_x.min(i32::from(output.x));
        min_y = min_y.min(i32::from(output.y));
        max_x = max_x.max(i32::from(output.x) + i32::from(output.width));
        max_y = max_y.max(i32::from(output.y) + i32::from(output.height));
    }

    Some((min_x, min_y, (max_x - min_x) as u32, (max_y - min_y) as u32))
}

pub struct Raster {
    pub width: u16,
    pub height: u16,
    pub data: Vec<u8>,
}

impl Raster {
    fn new(width: u16, height: u16) -> Self {
        Self {
            width,
            height,
            data: vec![0; usize::from(width) * usize::from(height) * 4],
        }
    }

    fn put(&mut self, x: i32, y: i32, colour: Rgba) {
        if x < 0 || y < 0 || x >= i32::from(self.width) || y >= i32::from(self.height) {
            return;
        }
        let offset = ((y * i32::from(self.width) + x) * 4) as usize;
        self.data[offset] = colour.r;
        self.data[offset + 1] = colour.g;
        self.data[offset + 2] = colour.b;
        self.data[offset + 3] = colour.a;
    }
}

fn fill_solid(canvas: &mut Raster, colour: Rgba) {
    for pixel in canvas.data.chunks_exact_mut(4) {
        pixel[0] = colour.r;
        pixel[1] = colour.g;
        pixel[2] = colour.b;
        pixel[3] = colour.a;
    }
}

fn draw_gradient(canvas: &mut Raster, gradient: &WallpaperGradient) {
    let from = resolve_colour(Some(&gradient.from));
    let to = resolve_colour(Some(&gradient.to));
    let angle = f32::to_radians(gradient.angle);
    let (dx, dy) = (angle.cos(), angle.sin());
    let width = f32::from(canvas.width);
    let height = f32::from(canvas.height);
    let corners = [(0.0, 0.0), (width, 0.0), (0.0, height), (width, height)];
    let projections: Vec<f32> = corners.iter().map(|(x, y)| x * dx + y * dy).collect();
    let min = projections.iter().copied().fold(f32::INFINITY, f32::min);
    let max = projections
        .iter()
        .copied()
        .fold(f32::NEG_INFINITY, f32::max);
    let span = (max - min).max(1.0);

    for y in 0..canvas.height {
        for x in 0..canvas.width {
            let t = ((f32::from(x) * dx + f32::from(y) * dy) - min) / span;
            let t = t.clamp(0.0, 1.0);
            let r = lerp(from.r, to.r, t);
            let g = lerp(from.g, to.g, t);
            let b = lerp(from.b, to.b, t);
            canvas.put(i32::from(x), i32::from(y), Rgba { r, g, b, a: 255 });
        }
    }
}

fn lerp(from: u8, to: u8, t: f32) -> u8 {
    (f32::from(from) + (f32::from(to) - f32::from(from)) * t).round() as u8
}

fn draw_image(canvas: &mut Raster, image: &RgbaImage, scaling: WallpaperScaling) {
    let (iw, ih) = image.dimensions();
    if iw == 0 || ih == 0 {
        return;
    }
    let (width, height) = (u32::from(canvas.width), u32::from(canvas.height));

    match scaling {
        WallpaperScaling::Stretched => {
            if (iw, ih) == (width, height) {
                blit_image(canvas, image, 0, 0);
            } else {
                let resized =
                    imageops::resize(image, width, height, imageops::FilterType::Triangle);
                blit_image(canvas, &resized, 0, 0);
            }
        }
        WallpaperScaling::Scaled => {
            let scale = (width as f32 / iw as f32).min(height as f32 / ih as f32);
            let (nw, nh) = sized(iw, ih, scale);
            let x = (i32::from(canvas.width) - nw as i32) / 2;
            let y = (i32::from(canvas.height) - nh as i32) / 2;
            if (nw, nh) == (iw, ih) {
                blit_image(canvas, image, x, y);
            } else {
                let resized = imageops::resize(image, nw, nh, imageops::FilterType::Triangle);
                blit_image(canvas, &resized, x, y);
            }
        }
        WallpaperScaling::Zoom | WallpaperScaling::Spanned => {
            let scale = (width as f32 / iw as f32).max(height as f32 / ih as f32);
            let (nw, nh) = sized(iw, ih, scale);
            let x = (i32::from(canvas.width) - nw as i32) / 2;
            let y = (i32::from(canvas.height) - nh as i32) / 2;
            if (nw, nh) == (iw, ih) {
                blit_image(canvas, image, x, y);
            } else {
                let resized = imageops::resize(image, nw, nh, imageops::FilterType::Triangle);
                blit_image(canvas, &resized, x, y);
            }
        }
        WallpaperScaling::Centered => {
            blit_image(
                canvas,
                image,
                (i32::from(canvas.width) - iw as i32) / 2,
                (i32::from(canvas.height) - ih as i32) / 2,
            );
        }
        WallpaperScaling::None => {
            blit_image(canvas, image, 0, 0);
        }
        WallpaperScaling::Mosaic => {
            let mut y = 0;
            while y < i32::from(canvas.height) {
                let mut x = 0;
                while x < i32::from(canvas.width) {
                    blit_image(canvas, image, x, y);
                    x += iw as i32;
                }
                y += ih as i32;
            }
        }
    }
}

fn sized(width: u32, height: u32, scale: f32) -> (u32, u32) {
    (
        (width as f32 * scale).round().max(1.0) as u32,
        (height as f32 * scale).round().max(1.0) as u32,
    )
}

fn blit_image(canvas: &mut Raster, image: &RgbaImage, x: i32, y: i32) {
    let (iw, ih) = image.dimensions();
    for row in 0..ih as i32 {
        let ty = y + row;
        if ty < 0 || ty >= i32::from(canvas.height) {
            continue;
        }
        for col in 0..iw as i32 {
            let tx = x + col;
            if tx < 0 || tx >= i32::from(canvas.width) {
                continue;
            }
            let pixel = image.get_pixel(col as u32, row as u32);
            blend(canvas, tx, ty, pixel.0);
        }
    }
}

fn blit_raster(background: &mut Raster, foreground: &Raster, x: i32, y: i32) {
    for row in 0..i32::from(foreground.height) {
        let ty = y + row;
        if ty < 0 || ty >= i32::from(background.height) {
            continue;
        }
        for col in 0..i32::from(foreground.width) {
            let tx = x + col;
            if tx < 0 || tx >= i32::from(background.width) {
                continue;
            }
            let source = ((row * i32::from(foreground.width) + col) * 4) as usize;
            blend(
                background,
                tx,
                ty,
                [
                    foreground.data[source],
                    foreground.data[source + 1],
                    foreground.data[source + 2],
                    foreground.data[source + 3],
                ],
            );
        }
    }
}

fn blend(canvas: &mut Raster, x: i32, y: i32, pixel: [u8; 4]) {
    if x < 0 || y < 0 || x >= i32::from(canvas.width) || y >= i32::from(canvas.height) {
        return;
    }
    let offset = ((y * i32::from(canvas.width) + x) * 4) as usize;
    let alpha = u32::from(pixel[3]);
    if alpha == 255 {
        canvas.data[offset] = pixel[0];
        canvas.data[offset + 1] = pixel[1];
        canvas.data[offset + 2] = pixel[2];
        canvas.data[offset + 3] = 255;
        return;
    }
    if alpha == 0 {
        return;
    }
    let inverse = 255 - alpha;
    canvas.data[offset] =
        ((u32::from(pixel[0]) * alpha + u32::from(canvas.data[offset]) * inverse) / 255) as u8;
    canvas.data[offset + 1] =
        ((u32::from(pixel[1]) * alpha + u32::from(canvas.data[offset + 1]) * inverse) / 255) as u8;
    canvas.data[offset + 2] =
        ((u32::from(pixel[2]) * alpha + u32::from(canvas.data[offset + 2]) * inverse) / 255) as u8;
    canvas.data[offset + 3] = 255;
}

fn expand_home(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return Path::new(&home).join(rest);
    }
    PathBuf::from(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{WallpaperGradient, WallpaperSpec};
    use std::collections::BTreeMap;

    fn output(name: &str, primary: bool) -> Output {
        Output {
            name: name.into(),
            x: 0,
            y: 0,
            width: 100,
            height: 100,
            scale: 1.0,
            refresh_hz: 60.0,
            primary,
        }
    }

    #[test]
    fn wallpaper_toml_parses_outputs_workspaces_and_modes() {
        let config: Wallpaper = toml::from_str(
            r##"
enabled = true
scaling = "zoom"
scaling_range = "per-wallpaper"
color = "#101418"

[outputs."DP-1"]
scaling = "mosaic"

[workspaces."2"]
gradient = { from = "#000000", to = "#ffffff", angle = 45 }

[workspace_outputs."2"."DP-1"]
color = "#202830"
"##,
        )
        .unwrap();

        assert!(config.enabled);
        assert_eq!(config.scaling_range, WallpaperScalingRange::PerWallpaper);
        assert_eq!(
            config.outputs["DP-1"].scaling,
            Some(WallpaperScaling::Mosaic)
        );
        assert_eq!(
            config.workspaces["2"].gradient.as_ref().unwrap().angle,
            45.0
        );
        assert_eq!(
            config.workspace_outputs["2"]["DP-1"].color.as_deref(),
            Some("#202830")
        );
    }

    #[test]
    fn the_same_effective_wallpaper_has_one_signature_across_workspaces() {
        let config = Wallpaper {
            enabled: true,
            image: Some("same.png".into()),
            scaling: WallpaperScaling::Zoom,
            ..Default::default()
        };
        let outputs = [output("DP-1", true)];

        assert_eq!(
            wallpaper_signature(&config, "1", &outputs),
            wallpaper_signature(&config, "2", &outputs)
        );
    }

    #[test]
    fn an_override_changes_the_signature() {
        let config = Wallpaper {
            enabled: true,
            image: Some("same.png".into()),
            workspaces: BTreeMap::from([(
                "2".into(),
                WallpaperSpec {
                    scaling: Some(WallpaperScaling::Mosaic),
                    ..Default::default()
                },
            )]),
            scaling_range: WallpaperScalingRange::PerWallpaper,
            ..Default::default()
        };
        let outputs = [output("DP-1", true)];

        assert_ne!(
            wallpaper_signature(&config, "1", &outputs),
            wallpaper_signature(&config, "2", &outputs)
        );
    }
    #[test]
    fn workspace_overrides_output_and_base() {
        let config = Wallpaper {
            enabled: true,
            image: Some("base.png".into()),
            outputs: BTreeMap::from([(
                "DP-1".into(),
                WallpaperSpec {
                    image: Some("output.png".into()),
                    ..Default::default()
                },
            )]),
            workspaces: BTreeMap::from([(
                "2".into(),
                WallpaperSpec {
                    image: Some("workspace.png".into()),
                    ..Default::default()
                },
            )]),
            ..Default::default()
        };

        assert_eq!(
            resolve(&config, "2", &output("DP-1", true)).image,
            Some("workspace.png")
        );
        assert_eq!(
            resolve(&config, "1", &output("DP-1", true)).image,
            Some("output.png")
        );
        assert_eq!(
            resolve(&config, "1", &output("HDMI-1", false)).image,
            Some("base.png")
        );
    }

    #[test]
    fn per_wallpaper_scaling_uses_the_override() {
        let config = Wallpaper {
            enabled: true,
            scaling: WallpaperScaling::Zoom,
            scaling_range: WallpaperScalingRange::PerWallpaper,
            outputs: BTreeMap::from([(
                "DP-1".into(),
                WallpaperSpec {
                    scaling: Some(WallpaperScaling::Mosaic),
                    ..Default::default()
                },
            )]),
            ..Default::default()
        };

        assert_eq!(
            resolve(&config, "1", &output("DP-1", true)).scaling,
            WallpaperScaling::Mosaic
        );
        assert_eq!(
            resolve(&config, "1", &output("HDMI-1", false)).scaling,
            WallpaperScaling::Zoom
        );
    }

    #[test]
    fn gradient_colours_are_interpolated() {
        let mut canvas = Raster::new(2, 1);
        fill_solid(&mut canvas, resolve_colour(Some("#000000")));
        draw_gradient(
            &mut canvas,
            &WallpaperGradient {
                from: "#000000".into(),
                to: "#ffffff".into(),
                angle: 0.0,
            },
        );
        assert_eq!(canvas.data[3], 255);
        assert!(canvas.data[0] < 255);
    }
}
