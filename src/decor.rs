//! Window decorations.
//!
//! A frame is a real X window that the client is reparented into. Its title bar
//! is an SVG rasterised at the output's scale, so on a 1.5x output the
//! decoration is drawn at 1.5x with vector edges instead of being a 1x bitmap
//! stretched.
//!
//! Sizes in the config are logical pixels; [`DecorMetrics::scaled`] turns them
//! into the device pixels for the output the window sits on.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use anyhow::Result;
use resvg::tiny_skia;
use x11rb::protocol::xproto::{ChangeWindowAttributesAux, ConnectionExt as _, Window};

use crate::client::{BaseKey, DecorCache, EdgeKey};
use crate::config::{Button, Decorations};
use crate::damage::upload_raster_diff;
use crate::text::TextEngine;
use crate::theme::{Raster, Theme, div255};
use crate::x11::X11;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecorMetrics {
    pub title_height: u16,
    pub side: u16,
    pub bottom: u16,
    pub radius: u16,
}

impl DecorMetrics {
    pub fn from_config(config: &Decorations) -> Self {
        Self {
            title_height: config.title_height,
            side: config.side,
            bottom: config.bottom,
            radius: config.corner_radius,
        }
    }

    /// Device pixels for an output scale.
    pub fn scaled(self, scale: f64) -> Self {
        let px = |value: u16| ((f64::from(value) * scale).round() as u16).max(1);
        Self {
            title_height: if self.title_height == 0 {
                0
            } else {
                px(self.title_height)
            },
            side: px(self.side),
            bottom: px(self.bottom),
            radius: if self.radius == 0 { 0 } else { px(self.radius) },
        }
    }

    /// Total frame size for a client of `width` x `height`.
    pub fn frame_size(&self, width: u16, height: u16) -> (u16, u16) {
        (
            width.saturating_add(self.side * 2),
            height
                .saturating_add(self.title_height)
                .saturating_add(self.bottom),
        )
    }

    /// Where the client sits inside the frame.
    pub fn client_offset(&self) -> (i16, i16) {
        (self.side as i16, self.title_height as i16)
    }

    /// Side of the square button box, in device pixels. Zero when the title is
    /// too short to hold one.
    pub fn button_size(&self) -> i32 {
        (i32::from(self.title_height) - 2 * i32::from(self.side.max(1))).max(0)
    }
}

/// The button under a point in the title bar, if any.
///
/// `x` and `y` are relative to the frame. The buttons are laid out right to
/// left in the order the config lists them, which is the order
/// [`draw_frame`] paints them in: the first entry is the rightmost.
pub fn button_at(
    metrics: DecorMetrics,
    buttons: &[Button],
    frame_width: u16,
    x: i32,
    y: i32,
) -> Option<Button> {
    let size = metrics.button_size();
    if size <= 0 {
        return None;
    }

    let side = i32::from(metrics.side.max(1));
    let top = i32::from(metrics.side);
    if y < top || y >= top + size {
        return None;
    }

    // The pin lives on the far left, independently of the right-hand strip.
    if buttons.contains(&Button::Pin) && x >= side && x < side + size {
        return Some(Button::Pin);
    }

    let mut button_x = i32::from(frame_width) - i32::from(metrics.side) - size;
    for button in buttons {
        if *button == Button::Pin {
            continue;
        }
        if x >= button_x && x < button_x + size {
            return Some(*button);
        }
        button_x -= size + side;
    }

    None
}

/// Draw a complete frame into the frame window.
///
/// Everything is composed into one buffer and uploaded once: background, the
/// buttons, then the title. Uploading three times would tear within the frame
/// on a slow connection.
/// Everything a frame needs besides the connection and the theme. Grouped so
/// the call site reads as a decision rather than a positional list.
#[derive(Clone, Copy)]
pub struct Pulse {
    pub progress: f32,
    pub maximize: bool,
}

pub struct FrameSpec<'a> {
    pub metrics: DecorMetrics,
    pub title: &'a str,
    pub above: bool,
    pub cache: &'a mut DecorCache,
    pub frame: Window,
    pub width: u16,
    pub height: u16,
    pub focused: bool,
    pub buttons: &'a [Button],
    pub show_title: bool,
    pub font_size: f32,
    pub scale: f64,
    pub flash: Option<(i32, i32, f32)>,
    pub hover: Option<Button>,
    /// Open/close fade, or the moving inward/outward ring on maximise.
    pub pulse: Option<Pulse>,
}

pub fn draw_frame(
    x11: &X11,
    theme: &mut Theme,
    text: &TextEngine,
    spec: FrameSpec<'_>,
) -> Result<()> {
    let FrameSpec {
        metrics,
        title,
        above,
        cache,
        frame,
        width,
        height,
        focused,
        buttons,
        show_title,
        font_size,
        scale,
        flash,
        hover,
        pulse,
    } = spec;

    if width == 0 || height == 0 {
        return Ok(());
    }

    // The client covers everything below the title bar. Painting a full-frame
    // background there made a 4K maximise rasterise and upload tens of megabytes
    // behind a window nobody sees. Fill the frame with the solid surface colour
    // and draw only the title strip.
    let background = theme.bar_background;
    let strip_height = metrics.title_height.min(height);
    // The theme resolves the frame's radius: an explicit `[metrics.radii] frame`
    // wins, otherwise `[decorations] corner_radius` does, otherwise the
    // fallback — the same order every other surface follows.
    let radius = theme.radius_frame(scale);
    // The shape depends only on the frame size and radius. Hover, pulse and
    // close animations redraw the same window many times; re-sending the Shape
    // request on each of those frames was pure overhead.
    // Opaque, because the bands below are cleared with it and an ARGB window
    // background of zero alpha would leave them transparent.
    let background_pixel = (0xff << 24)
        | (u32::from(background.r) << 16)
        | (u32::from(background.g) << 8)
        | u32::from(background.b);
    if cache.shape != Some((width, height, radius, background_pixel)) {
        cache.shape = Some((width, height, radius, background_pixel));
        let _ = x11.conn.change_window_attributes(
            frame,
            &ChangeWindowAttributesAux::new().background_pixel(background_pixel),
        );
        if let Err(err) = maverick_ui::shape::squircle_corners(
            &x11.conn,
            frame,
            width,
            height,
            radius,
            theme.roundness(),
        ) {
            tracing::warn!(%err, "cannot shape the window frame");
        }
    }
    let strip = strip_height.max(1);
    // One allocation per redraw, not one persistent buffer per client: a
    // 4K title strip is close to a megabyte, and most windows are idle most of
    // the time. The previous pixels are still kept for the damage diff.
    let mut canvas = Raster::new(width, strip);

    let (outline_top, outline_bottom) = if focused {
        (theme.outline_top_focused, theme.outline_bottom_focused)
    } else {
        (theme.outline_top, theme.outline_bottom)
    };

    // A pulse redraws the strip at 60 Hz for a quarter of a second. Keep the
    // static contents (background SVG, buttons, title, outline) in a buffer and
    // only draw the moving ring on top. The buffer is dropped when the pulse
    // ends, so it does not add to idle memory. Flash frames keep the direct
    // path: the ripple is drawn under the outline there.
    let use_base = pulse.is_some() && flash.is_none();
    if use_base {
        let mut hasher = DefaultHasher::new();
        title.hash(&mut hasher);
        let base_key = BaseKey {
            width,
            strip,
            strip_height,
            side: metrics.side,
            focused,
            above,
            hover,
            title_hash: hasher.finish(),
            font_bits: font_size.to_bits(),
            scale_bits: scale.to_bits(),
            show_title,
            buttons_hash: buttons.iter().fold(0u64, |hash, button| {
                hash.wrapping_mul(31).wrapping_add(*button as u64)
            }),
            radius,
        };
        if cache.base_key != Some(base_key) || cache.base.is_none() {
            let mut base = match cache.base.take() {
                Some(mut base) if base.width == width && base.height == strip => {
                    base.data.fill(0);
                    base
                }
                _ => Raster::new(width, strip),
            };
            draw_strip_base(
                &mut base,
                theme,
                text,
                metrics,
                width,
                height,
                strip_height,
                focused,
                buttons,
                show_title,
                font_size,
                scale,
                title,
                above,
                hover,
                radius,
                outline_top,
                outline_bottom,
            );
            cache.base = Some(base);
            cache.base_key = Some(base_key);
        }
        if let Some(base) = cache.base.as_ref() {
            canvas.data.copy_from_slice(&base.data);
        }
    } else {
        cache.base = None;
        cache.base_key = None;
        draw_strip_base(
            &mut canvas,
            theme,
            text,
            metrics,
            width,
            height,
            strip_height,
            focused,
            buttons,
            show_title,
            font_size,
            scale,
            title,
            above,
            hover,
            radius,
            outline_top,
            outline_bottom,
        );
    }

    if let Some((x, y, progress)) = flash {
        crate::theme::draw_click_flash(
            &mut canvas,
            (x, y),
            scale,
            progress,
            theme.accent,
            &theme.animations.flash,
        );
    }
    if let Some(pulse) = pulse {
        let frame_metrics = theme.metrics.frame;
        let progress = pulse.progress.clamp(0.0, 1.0);
        if pulse.maximize {
            let thickness = (frame_metrics.pulse_thickness * scale).max(1.0) as f32;
            let max_inset =
                (f32::from(metrics.side) - thickness - frame_metrics.pulse_inset_margin as f32)
                    .max(1.0);
            let inset = (max_inset * (1.0 - progress)).round().max(0.0);
            if inset > 0.0 {
                let corner = (radius as f32 - inset).max(0.0);
                crate::theme::paint_surface_outline(
                    &mut canvas,
                    inset,
                    inset,
                    (f32::from(width) - 2.0 * inset).max(1.0),
                    (f32::from(height) - 2.0 * inset).max(1.0),
                    [corner; 4],
                    thickness,
                    theme.ring,
                    theme.roundness(),
                );
            }
        } else {
            let fade = (1.0 - progress).powf(frame_metrics.pulse_fade_exponent as f32);
            crate::theme::paint_surface_outline(
                &mut canvas,
                0.0,
                0.0,
                f32::from(width),
                f32::from(height),
                [radius as f32; 4],
                ((frame_metrics.pulse_width_from
                    + (frame_metrics.pulse_width_to - frame_metrics.pulse_width_from)
                        * f64::from(fade))
                    * scale)
                    .max(1.0) as f32,
                theme
                    .ring
                    .with_alpha((f32::from(theme.ring.a) * fade) as u8),
                theme.roundness(),
            );
        }
    }
    let depth = x11.frame_depth();
    let previous = cache.strip.take();
    upload_raster_diff(x11, frame, depth, previous.as_ref(), &canvas)?;
    cache.strip = Some(canvas);
    paint_frame_edges(
        x11,
        frame,
        width,
        height,
        strip_height.max(1),
        metrics.side,
        metrics.bottom,
        radius,
        outline_top.over(theme.bar_background),
        outline_bottom.over(theme.bar_background),
        pulse,
        theme.bar_background,
        scale,
        focused,
        theme.metrics.frame,
        theme.ring,
        theme.ring_edge,
        theme.roundness(),
        cache,
    )?;

    Ok(())
}

/// Everything in the title strip that does not move during a pulse.
#[allow(clippy::too_many_arguments)]
fn draw_strip_base(
    canvas: &mut Raster,
    theme: &mut Theme,
    text: &TextEngine,
    metrics: DecorMetrics,
    width: u16,
    height: u16,
    strip_height: u16,
    focused: bool,
    buttons: &[Button],
    show_title: bool,
    font_size: f32,
    scale: f64,
    title: &str,
    above: bool,
    hover: Option<Button>,
    radius: u16,
    outline_top: crate::theme::Rgba,
    outline_bottom: crate::theme::Rgba,
) {
    // Background for the visible title strip. The asset is stretched to the
    // strip size, which is what a vector title bar is for: one SVG, any width,
    // no tiling seam.
    let background_opacity = theme.background_opacity;
    if strip_height > 0 {
        let title_paint = theme.paints.title.clone();
        let title_fallback = theme.bar_background;
        theme.paint_rect(
            canvas,
            0.0,
            0.0,
            f32::from(width),
            f32::from(strip_height),
            &title_paint,
            title_fallback,
            background_opacity,
        );
        if focused {
            let (tint_top, tint_bottom) = (theme.title_tint_top, theme.title_tint_bottom);
            crate::theme::paint_vertical_gradient(
                canvas,
                0.0,
                0.0,
                f32::from(width),
                f32::from(strip_height),
                tint_top,
                tint_bottom,
            );
        }
    }

    // Pin on the far left; the other buttons stay right-to-left on the right.
    let button_size = metrics.button_size();
    let mut button_x = i32::from(width) - i32::from(metrics.side) - button_size;
    let pin = buttons.contains(&Button::Pin);

    if button_size > 0 {
        if pin && hover == Some(Button::Pin) {
            paint_button_hover(
                canvas,
                theme,
                i32::from(metrics.side),
                i32::from(metrics.side),
                button_size,
                scale,
            );
        }

        let pin_off_opacity = theme.metrics.frame.pin_off_opacity as f32;
        if pin
            && let Some(image) =
                theme.image_ref("button-pin", button_size as u16, button_size as u16)
        {
            let y = i32::from(metrics.side);
            blit(
                canvas,
                image,
                i32::from(metrics.side),
                y,
                if above { 1.0 } else { pin_off_opacity },
            );
            if above {
                let underline = theme.metrics.frame.pin_underline as i32;
                for row in y + button_size - underline..y + button_size {
                    for col in i32::from(metrics.side)..i32::from(metrics.side) + button_size {
                        if row < 0 || col < 0 {
                            continue;
                        }
                        let offset = ((row * i32::from(width) + col) * 4) as usize;
                        canvas.data[offset] = theme.pin_accent.r;
                        canvas.data[offset + 1] = theme.pin_accent.g;
                        canvas.data[offset + 2] = theme.pin_accent.b;
                        canvas.data[offset + 3] = theme.pin_accent.a;
                    }
                }
            }
        }

        for button in buttons {
            if *button == Button::Pin {
                continue;
            }
            let name = match button {
                Button::Close => "button-close",
                Button::Maximize => "button-maximize",
                Button::Minimize => "button-minimize",
                Button::Pin => continue,
            };

            if hover == Some(*button) {
                paint_button_hover(
                    canvas,
                    theme,
                    button_x,
                    i32::from(metrics.side),
                    button_size,
                    scale,
                );
            }

            let unfocused_opacity = theme.metrics.frame.unfocused_button_opacity as f32;
            if let Some(image) = theme.image_ref(name, button_size as u16, button_size as u16) {
                let colour = if focused { 1.0 } else { unfocused_opacity };
                blit(canvas, image, button_x, i32::from(metrics.side), colour);
            }

            button_x -= button_size + i32::from(metrics.side.max(1));
        }
    }

    if show_title && !title.is_empty() && metrics.title_height > 0 {
        let px = font_size * (f64::from(metrics.title_height) / 30.0).max(0.6) as f32;
        let (text_width, _) = text.measure(title, px);

        let pin_width = if pin {
            button_size + i32::from(metrics.side)
        } else {
            0
        };
        let title_left = i32::from(metrics.side)
            + pin_width
            + (8.0 * f64::from(metrics.side).clamp(1.0, 2.0)) as i32;
        let available = (button_x - title_left).max(0) as f32;
        let title = if text_width > available {
            ellipsize(text, title, px, available)
        } else {
            title.to_string()
        };

        let baseline = text.baseline_for(&title, f64::from(metrics.title_height) as f32 / 2.0, px);

        let colour = if focused {
            theme.bar_foreground
        } else {
            theme.title_foreground_unfocused
        };

        text.draw(canvas, &title, title_left as f32, baseline, px, colour);
    }

    crate::theme::paint_surface_outline_gradient(
        canvas,
        0.0,
        0.0,
        f32::from(width),
        f32::from(height),
        [radius as f32; 4],
        scale as f32,
        outline_top,
        outline_bottom,
        crate::theme::OmitEdge::None,
        theme.roundness(),
    );
}

#[allow(clippy::too_many_arguments)]
fn paint_corner_arc(
    x11: &X11,
    frame: Window,
    width: u16,
    height: u16,
    radius: u16,
    span: u16,
    origin_x: u16,
    origin_y: u16,
    thickness: f32,
    colour: crate::theme::Rgba,
    background: crate::theme::Rgba,
    roundness: crate::theme::Roundness,
) -> Result<()> {
    let mut raster = Raster::new(span, span);
    for pixel in raster.data.chunks_exact_mut(4) {
        pixel.copy_from_slice(&[background.r, background.g, background.b, 0xff]);
    }
    crate::theme::paint_surface_outline(
        &mut raster,
        -f32::from(origin_x),
        -f32::from(origin_y),
        f32::from(width),
        f32::from(height),
        [radius as f32; 4],
        thickness,
        colour,
        roundness,
    );
    x11.put_rgba_region(
        frame,
        x11.frame_depth(),
        (origin_x as i16, origin_y as i16),
        span,
        span,
        &raster.data,
    )
}

/// The title canvas only contains the strip. Extend the rim down the side
/// bands and across the bottom so the frame reads as one outlined surface.
#[allow(clippy::too_many_arguments)]
fn paint_frame_edges(
    x11: &X11,
    frame: Window,
    width: u16,
    height: u16,
    strip: u16,
    side_width: u16,
    bottom: u16,
    radius: u16,
    outline_top: crate::theme::Rgba,
    outline_bottom: crate::theme::Rgba,
    pulse: Option<Pulse>,
    background: crate::theme::Rgba,
    scale: f64,
    focused: bool,
    frame_metrics: crate::theme::Frame,
    ring: crate::theme::Rgba,
    ring_edge: crate::theme::Rgba,
    roundness: crate::theme::Roundness,
    cache: &mut DecorCache,
) -> Result<()> {
    if width == 0 || height == 0 {
        return Ok(());
    }
    let key = EdgeKey {
        width,
        height,
        strip,
        side: side_width,
        bottom,
        radius,
        scale_bits: scale.to_bits(),
        focused,
    };
    // Hover and click-flash frames only change the strip. The edges were
    // already painted for this geometry and focus state; re-sending the side
    // bands and corner arcs on every animation frame was pure overhead.
    if pulse.is_none() && cache.edge_key == Some(key) {
        return Ok(());
    }
    // A pulse moves a ring across the edges. Mark the static paint stale so the
    // frame after the pulse clears the last ring.
    cache.edge_key = if pulse.is_none() { Some(key) } else { None };
    let depth = x11.frame_depth();
    let side_height = height.saturating_sub(strip);
    let side_band = side_width.min(width / 2);
    let bottom_band = bottom.min(height / 2);

    // Repaint the whole border band, not just the old one-pixel outline. This
    // clears the previous frame of a moving maximise ring as well as a fading
    // open/close pulse.
    //
    // The bands are one solid colour, which is the frame's background, so the
    // server can fill them itself: two requests and no pixel data instead of
    // two device-pixel buffers, their swizzle and their upload. A 4K frame has
    // tens of thousands of those pixels in every pulse frame.
    let __c0 = std::time::Instant::now();
    if side_height > 0 && side_band > 0 {
        let _ = x11.conn.clear_area(
            false,
            frame,
            0,
            i16::try_from(strip).unwrap_or(0),
            side_band,
            side_height,
        );
        let _ = x11.conn.clear_area(
            false,
            frame,
            i16::try_from(width - side_band).unwrap_or(0),
            i16::try_from(strip).unwrap_or(0),
            side_band,
            side_height,
        );
    }
    if bottom_band > 0 {
        let _ = x11.conn.clear_area(
            false,
            frame,
            0,
            i16::try_from(height - bottom_band).unwrap_or(0),
            width,
            bottom_band,
        );
    }
    let _ = background;

    let paint_column = |offset: u16, length: u16, pixel: [u8; 4]| -> Result<()> {
        if length == 0 || offset * 2 >= width {
            return Ok(());
        }
        let mut column = Vec::with_capacity(usize::from(length) * 4);
        for _ in 0..length {
            column.extend_from_slice(&pixel);
        }
        x11.put_rgba_region(
            frame,
            depth,
            (offset as i16, strip as i16),
            1,
            length,
            &column,
        )?;
        x11.put_rgba_region(
            frame,
            depth,
            ((width - 1 - offset) as i16, strip as i16),
            1,
            length,
            &column,
        )?;
        Ok(())
    };
    let paint_row = |offset: u16, pixel: [u8; 4]| -> Result<()> {
        if offset * 2 >= width {
            return Ok(());
        }
        let row_width = width.saturating_sub(offset * 2);
        let mut row = Vec::with_capacity(usize::from(row_width) * 4);
        for _ in 0..row_width {
            row.extend_from_slice(&pixel);
        }
        x11.put_rgba_region(
            frame,
            depth,
            (offset as i16, (height - 1 - offset) as i16),
            row_width,
            1,
            &row,
        )?;
        Ok(())
    };

    let outline_thickness = (frame_metrics.outline_width * scale).round().max(1.0) as u16;
    let outline_bottom_pixel = [outline_bottom.r, outline_bottom.g, outline_bottom.b, 0xff];
    if side_height > 0 && outline_thickness > 0 {
        let t = usize::from(outline_thickness);
        let mut column = vec![0u8; t * usize::from(side_height) * 4];
        for row in 0..usize::from(side_height) {
            let y = usize::from(strip) + row;
            let t_fraction = if height > 1 {
                y as f32 / f32::from(height - 1)
            } else {
                0.0
            };
            let colour = outline_top.mix(outline_bottom, t_fraction);
            let pixel = [colour.r, colour.g, colour.b, 0xff];
            for offset in 0..t {
                let at = (row * t + offset) * 4;
                column[at..at + 4].copy_from_slice(&pixel);
            }
        }
        x11.put_rgba_region(
            frame,
            depth,
            (0, strip as i16),
            outline_thickness,
            side_height,
            &column,
        )?;
        x11.put_rgba_region(
            frame,
            depth,
            ((width - outline_thickness) as i16, strip as i16),
            outline_thickness,
            side_height,
            &column,
        )?;
    }
    for offset in 0..outline_thickness {
        paint_row(offset, outline_bottom_pixel)?;
    }

    // The straight side and bottom lines stop at the rounded corners. Paint
    // the two bottom corner arcs separately with the same AA path as the
    // title strip, otherwise the curve is the only part with no rim.
    let corner_span = u32::from(radius)
        .saturating_add(u32::from(outline_thickness))
        .saturating_add(frame_metrics.corner_arc_margin as u32)
        .min(u32::from(width))
        .min(u32::from(height));
    if radius > 0 && corner_span > 2 {
        let span = corner_span as u16;
        let origin_y = height.saturating_sub(span);
        paint_corner_arc(
            x11,
            frame,
            width,
            height,
            radius,
            span,
            0,
            origin_y,
            f32::from(outline_thickness),
            outline_bottom,
            background,
            roundness,
        )?;
        paint_corner_arc(
            x11,
            frame,
            width,
            height,
            radius,
            span,
            width.saturating_sub(span),
            origin_y,
            f32::from(outline_thickness),
            outline_bottom,
            background,
            roundness,
        )?;
    }

    if let Some(pulse) = pulse {
        let progress = pulse.progress.clamp(0.0, 1.0);
        if pulse.maximize {
            let thickness = (frame_metrics.pulse_thickness * scale).round().max(1.0) as u16;
            let max_inset =
                side_band.saturating_sub(thickness + frame_metrics.pulse_inset_margin as u16);
            let inset = (f32::from(max_inset) * (1.0 - progress)).round() as u16;
            let pulse_colour = ring_edge.over(background);
            let pixel = [pulse_colour.r, pulse_colour.g, pulse_colour.b, 0xff];
            for offset in inset..inset.saturating_add(thickness) {
                if offset >= side_band || offset * 2 >= width {
                    break;
                }
                let length = height.saturating_sub(strip).saturating_sub(offset + 1);
                paint_column(offset, length, pixel)?;
                paint_row(offset, pixel)?;
            }
        } else {
            let fade = (1.0 - progress).powf(frame_metrics.pulse_fade_exponent as f32);
            let width = frame_metrics.edge_pulse_width_from
                + (frame_metrics.edge_pulse_width_to - frame_metrics.edge_pulse_width_from)
                    * f64::from(fade);
            let band = (width * scale).round().max(1.0) as u16;
            let pulse_colour = ring
                .with_alpha((f32::from(ring.a) * fade) as u8)
                .over(background);
            let pixel = [pulse_colour.r, pulse_colour.g, pulse_colour.b, 0xff];
            let band = band.min(side_band).min(bottom_band).max(1);
            for offset in 1..band {
                paint_column(offset, side_height, pixel)?;
                paint_row(offset, pixel)?;
            }
        }
    }
    Ok(())
}

/// Neutral pill behind a title-bar button. The optional `hover.svg` asset can
/// replace the built-in rounded square, just like the bar/dock hover.
fn paint_button_hover(
    canvas: &mut Raster,
    theme: &mut Theme,
    x: i32,
    y: i32,
    size: i32,
    scale: f64,
) {
    if theme.has_asset("hover")
        && let Some(image) = theme.image_ref("hover", size as u16, size as u16)
    {
        blit(canvas, image, x, y, 1.0);
        return;
    }

    let roundness = theme.roundness();
    let Some(path) = crate::theme::squircle_rect(
        x as f32 + scale as f32,
        y as f32 + scale as f32,
        (size as f32 - 2.0 * scale as f32).max(1.0),
        (size as f32 - 2.0 * scale as f32).max(1.0),
        roundness,
    ) else {
        return;
    };
    let Some(mut pixmap) = canvas.pixmap() else {
        return;
    };
    let mut paint = tiny_skia::Paint::default();
    paint.set_color(theme.hover_background.to_tiny());
    paint.anti_alias = true;
    pixmap.fill_path(
        &path,
        &paint,
        tiny_skia::FillRule::Winding,
        tiny_skia::Transform::identity(),
        None,
    );
}

fn ellipsize(text: &TextEngine, value: &str, px: f32, available: f32) -> String {
    let ellipsis = "…";
    let mut out = String::new();

    for ch in value.chars() {
        let mut candidate = out.clone();
        candidate.push(ch);

        let (width, _) = text.measure(&format!("{candidate}{ellipsis}"), px);
        if width > available {
            break;
        }

        out = candidate;
    }

    out.push_str(ellipsis);
    out
}

/// Copy `source` onto `target` at (`x`, `y`), multiplying alpha by `opacity`.
///
/// Source-over, both premultiplied, so no unpremultiply round trip is needed.
/// The clip is computed once and the opacity factors are lifted out of the
/// loop: this runs for every icon and every decoration stripe, and the original
/// per-pixel bounds tests and runtime divisions showed up in the launcher's
/// row rendering.
pub fn blit(target: &mut Raster, source: &Raster, x: i32, y: i32, opacity: f32) {
    let tw = i32::from(target.width);
    let th = i32::from(target.height);
    let sw = i32::from(source.width);
    let sh = i32::from(source.height);

    // The part of the source that lands inside the destination.
    let left = x.max(0);
    let top = y.max(0);
    let right = (x + sw).min(tw);
    let bottom = (y + sh).min(th);
    if left >= right || top >= bottom {
        return;
    }

    let opacity = opacity.clamp(0.0, 1.0);
    let factor = (opacity * 255.0) as u32;
    if factor == 0 {
        return;
    }

    for row in top..bottom {
        let src_row = (row - y) * sw;
        let dst_row = row * tw;

        for col in left..right {
            let src_at = ((src_row + (col - x)) * 4) as usize;
            let dst_at = ((dst_row + col) * 4) as usize;

            let mut sa = u32::from(source.data[src_at + 3]);
            if sa == 0 {
                continue;
            }
            let (mut sr, mut sg, mut sb) = (
                u32::from(source.data[src_at]),
                u32::from(source.data[src_at + 1]),
                u32::from(source.data[src_at + 2]),
            );

            if factor < 255 {
                sa = div255(sa * factor);
                sr = div255(sr * factor);
                sg = div255(sg * factor);
                sb = div255(sb * factor);
            }

            let inv = 255 - sa;
            target.data[dst_at] = (sr + div255(u32::from(target.data[dst_at]) * inv)) as u8;
            target.data[dst_at + 1] = (sg + div255(u32::from(target.data[dst_at + 1]) * inv)) as u8;
            target.data[dst_at + 2] = (sb + div255(u32::from(target.data[dst_at + 2]) * inv)) as u8;
            target.data[dst_at + 3] = (sa + div255(u32::from(target.data[dst_at + 3]) * inv)) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metrics() -> DecorMetrics {
        DecorMetrics {
            title_height: 30,
            side: 1,
            bottom: 1,
            radius: 0,
        }
    }

    #[test]
    fn buttons_are_hit_right_to_left() {
        let buttons = [Button::Close, Button::Maximize, Button::Minimize];
        let width = 200;
        let metrics = metrics();

        assert_eq!(
            button_at(metrics, &buttons, width, 180, 10),
            Some(Button::Close)
        );
        assert_eq!(
            button_at(metrics, &buttons, width, 150, 10),
            Some(Button::Maximize)
        );
        assert_eq!(
            button_at(metrics, &buttons, width, 120, 10),
            Some(Button::Minimize)
        );
    }

    #[test]
    fn the_client_area_is_not_a_button() {
        let buttons = [Button::Close, Button::Maximize, Button::Minimize];
        let metrics = metrics();

        assert_eq!(button_at(metrics, &buttons, 200, 180, 0), None);
        assert_eq!(button_at(metrics, &buttons, 200, 180, 30), None);
        assert_eq!(button_at(metrics, &buttons, 200, 40, 10), None);
    }
}
