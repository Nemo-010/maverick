//! X Shape masks with superellipse-cornered rectangles.

use anyhow::Result;
use x11rb::connection::Connection;
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{ClipOrdering, Rectangle, Window};

/// The superellipse exponent that decides how a rounded corner reads.
///
/// `|x|^n + |y|^n = 1`: 2.0 is a plain ellipse, 2.65 is the Meego/N9 launcher
/// curve fitted from the Inkscape reference, and higher values push the
/// shoulders towards a right angle. Every rounded corner uses one value — the
/// X shape clip that cuts a window and the drawn outline that sits on it — so a
/// theme can change the character of the corners without the clip and the
/// artwork disagreeing at the seam.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Roundness(pub f64);

impl Roundness {
    /// The fitted Meego/N9 curve: the default, and what the shipped theme uses.
    pub const MEEGO: Roundness = Roundness(2.65);

    /// Exponents below an ellipse or absurdly high are not curves any more.
    pub fn clamped(self) -> f64 {
        self.0.clamp(1.5, 12.0)
    }
}

impl Default for Roundness {
    fn default() -> Self {
        Self::MEEGO
    }
}

impl From<f64> for Roundness {
    fn from(exponent: f64) -> Self {
        Self(exponent)
    }
}

/// Per-corner radii, in device pixels. Zero means a square corner.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Corners {
    pub top_left: u16,
    pub top_right: u16,
    pub bottom_right: u16,
    pub bottom_left: u16,
}

impl Corners {
    /// Top-left, top-right, bottom-right, bottom-left, for the drawing paths.
    pub fn radii(self) -> [f32; 4] {
        [
            f32::from(self.top_left),
            f32::from(self.top_right),
            f32::from(self.bottom_right),
            f32::from(self.bottom_left),
        ]
    }

    pub fn all(radius: u16) -> Self {
        Self {
            top_left: radius,
            top_right: radius,
            bottom_right: radius,
            bottom_left: radius,
        }
    }

    /// A surface hanging from the bar: the bar-side edge stays square, the
    /// opposite edge is rounded.
    pub fn top_square_bottom(radius: u16) -> Self {
        Self {
            top_left: 0,
            top_right: 0,
            bottom_right: radius,
            bottom_left: radius,
        }
    }

    /// A surface sitting on top of the bar.
    pub fn bottom_square_top(radius: u16) -> Self {
        Self {
            top_left: radius,
            top_right: radius,
            bottom_right: 0,
            bottom_left: 0,
        }
    }

    /// A surface attached to a parent on its left side.
    pub fn left_square_right(radius: u16) -> Self {
        Self {
            top_left: 0,
            top_right: radius,
            bottom_right: radius,
            bottom_left: 0,
        }
    }

    /// A surface attached to a parent on its right side.
    pub fn right_square_left(radius: u16) -> Self {
        Self {
            top_left: radius,
            top_right: 0,
            bottom_right: 0,
            bottom_left: radius,
        }
    }
}

/// Clip `window` to a rectangle with per-corner superellipse corners.
pub fn squircle_window<C: Connection>(
    conn: &C,
    window: Window,
    width: u16,
    height: u16,
    corners: Corners,
    roundness: Roundness,
) -> Result<()> {
    if width == 0 || height == 0 {
        return Ok(());
    }

    let w = u32::from(width);
    let h = u32::from(height);
    let clamp = |radius: u16| u32::from(radius).min(w / 2).min(h / 2);
    let top_left = clamp(corners.top_left);
    let top_right = clamp(corners.top_right);
    let bottom_right = clamp(corners.bottom_right);
    let bottom_left = clamp(corners.bottom_left);

    let mut rectangles = Vec::with_capacity(usize::from(height));
    if top_left == 0 && top_right == 0 && bottom_right == 0 && bottom_left == 0 {
        rectangles.push(Rectangle {
            x: 0,
            y: 0,
            width,
            height,
        });
    } else {
        for y in 0..h {
            let top_edge = y;
            let bottom_edge = h - 1 - y;
            let left = corner_inset(top_edge, top_left, roundness).max(corner_inset(
                bottom_edge,
                bottom_left,
                roundness,
            ));
            let right = corner_inset(top_edge, top_right, roundness).max(corner_inset(
                bottom_edge,
                bottom_right,
                roundness,
            ));
            let width = w.saturating_sub(left + right);
            if width > 0 {
                rectangles.push(Rectangle {
                    x: left as i16,
                    y: y as i16,
                    width: width as u16,
                    height: 1,
                });
            }
        }
    }

    conn.shape_rectangles(
        shape::SO::SET,
        shape::SK::BOUNDING,
        ClipOrdering::UNSORTED,
        window,
        0,
        0,
        &rectangles,
    )?;
    conn.shape_rectangles(
        shape::SO::SET,
        shape::SK::CLIP,
        ClipOrdering::UNSORTED,
        window,
        0,
        0,
        &rectangles,
    )?;
    conn.flush()?;
    Ok(())
}

/// Clip a window to a ring just inside its squircle contour. Used by the
/// close ghost that survives after the real frame has gone.
#[allow(clippy::too_many_arguments)]
pub fn squircle_ring<C: Connection>(
    conn: &C,
    window: Window,
    width: u16,
    height: u16,
    radius: u16,
    inset: u16,
    thickness: u16,
    roundness: Roundness,
) -> Result<()> {
    if width == 0 || height == 0 || thickness == 0 {
        return Ok(());
    }
    let w = u32::from(width);
    let h = u32::from(height);
    let radius = u32::from(radius).min(w / 2).min(h / 2);
    let outer = u32::from(inset);
    let inner = outer + u32::from(thickness);
    let mut rectangles = Vec::with_capacity(usize::from(height) * 2);

    for y in 0..h {
        let Some((outer_left, outer_right)) = span(y, w, h, outer, radius, roundness) else {
            continue;
        };
        if let Some((inner_left, inner_right)) = span(y, w, h, inner, radius, roundness) {
            if inner_left > outer_left {
                rectangles.push(Rectangle {
                    x: outer_left as i16,
                    y: y as i16,
                    width: (inner_left - outer_left) as u16,
                    height: 1,
                });
            }
            if inner_right < outer_right {
                rectangles.push(Rectangle {
                    x: inner_right as i16,
                    y: y as i16,
                    width: (outer_right - inner_right) as u16,
                    height: 1,
                });
            }
        } else {
            rectangles.push(Rectangle {
                x: outer_left as i16,
                y: y as i16,
                width: (outer_right - outer_left) as u16,
                height: 1,
            });
        }
    }

    conn.shape_rectangles(
        shape::SO::SET,
        shape::SK::BOUNDING,
        ClipOrdering::UNSORTED,
        window,
        0,
        0,
        &rectangles,
    )?;
    conn.shape_rectangles(
        shape::SO::SET,
        shape::SK::CLIP,
        ClipOrdering::UNSORTED,
        window,
        0,
        0,
        &rectangles,
    )?;
    Ok(())
}

/// Make an override-redirect decoration window click-through. The shape
/// extension keeps the ring visible but gives it an empty input region.
pub fn ignore_input<C: Connection>(conn: &C, window: Window) -> Result<()> {
    conn.shape_rectangles(
        shape::SO::SET,
        shape::SK::INPUT,
        ClipOrdering::UNSORTED,
        window,
        0,
        0,
        &[],
    )?;
    Ok(())
}

fn span(
    y: u32,
    width: u32,
    height: u32,
    inset: u32,
    radius: u32,
    roundness: Roundness,
) -> Option<(u32, u32)> {
    if inset * 2 >= height || y < inset || y >= height - inset {
        return None;
    }
    let edge = (y - inset).min(height - inset - 1 - y);
    let corner = corner_inset(edge, radius, roundness);
    let left = inset + corner;
    let right = width.saturating_sub(inset + corner);
    (right > left).then_some((left, right))
}

/// Clip a window with the same radius on every corner.
pub fn squircle_corners<C: Connection>(
    conn: &C,
    window: Window,
    width: u16,
    height: u16,
    radius: u16,
    roundness: Roundness,
) -> Result<()> {
    squircle_window(conn, window, width, height, Corners::all(radius), roundness)
}

fn corner_inset(edge: u32, radius: u32, roundness: Roundness) -> u32 {
    if radius == 0 || edge >= radius {
        return 0;
    }
    let n = roundness.clamped();
    let radius_f = f64::from(radius);
    let q = f64::from(radius - edge) / radius_f;
    (radius_f * (1.0 - (1.0 - q.powf(n)).powf(1.0 / n))).round() as u32
}
