//! Partial image uploads shared by the bar, decorations and popups.
//!
//! Chrome keeps the pixels it last sent and diffs the next frame against them.
//! A hover or a clock tick then uploads a small rectangle instead of the whole
//! surface.

use anyhow::Result;
use maverick_ui::theme::{Raster, raster_damage, raster_region};
use x11rb::protocol::xproto::Window;

use crate::x11::X11;

/// Above this many rectangles, one full image is both cheaper and simpler.
/// Scrolling a long menu produces dozens of text-sized rectangles; sending
/// them as separate SHM requests also means synchronising segment reuse.
const MAX_PARTIAL_RECTS: usize = 4;

pub fn upload_raster_diff(
    x11: &X11,
    window: Window,
    depth: u8,
    previous: Option<&Raster>,
    current: &Raster,
) -> Result<()> {
    let Some(previous) = previous else {
        return x11.put_rgba(window, depth, current.width, current.height, &current.data);
    };
    let damage = raster_damage(previous, current);
    if damage.is_empty() {
        return Ok(());
    }
    let surface = u32::from(current.width) * u32::from(current.height);
    let changed: u32 = damage
        .iter()
        .map(|(_, _, width, height)| u32::from(*width) * u32::from(*height))
        .sum();
    if damage.len() > MAX_PARTIAL_RECTS
        || damage.len() == 1 && damage[0] == (0, 0, current.width, current.height)
        || changed.saturating_mul(100) >= surface.saturating_mul(60)
    {
        // One full PutImage is cheaper than many rectangles once most of the
        // surface changed, and the cutoff is the same one Smudge uses.
        return x11.put_rgba(window, depth, current.width, current.height, &current.data);
    }
    for (x, y, width, height) in damage {
        let data = raster_region(current, x, y, width, height);
        x11.put_rgba_region(window, depth, (x as i16, y as i16), width, height, &data)?;
    }
    Ok(())
}
