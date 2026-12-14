//! Layout geometry shared by both modes.
//!
//! A [`Placement`] describes a window's **frame** rectangle: the outer bounds of
//! the window including its title strip and side bands. The code that configures
//! windows turns that into the client size by subtracting the decoration, and
//! adds the client size from the frame size again. Keeping the frame rect as the
//! unit is what lets tiled windows fit exactly inside their gap: a column given
//! 500 pixels gets a 500-pixel frame, and its client is 500 minus the decoration.
//!
//! Stacking mode leaves every window where the user put it. Tiling mode is
//! arranged by [`crate::tiling`], which computes frame rectangles from the split
//! tree; this module provides the shared rect type plus the clamping both modes
//! apply to free-positioned windows.

use crate::client::Client;
use crate::config::{Config, LayoutMode};
use crate::decor::DecorMetrics;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
}

impl Rect {
    pub fn right(&self) -> i32 {
        i32::from(self.x) + i32::from(self.width)
    }

    pub fn bottom(&self) -> i32 {
        i32::from(self.y) + i32::from(self.height)
    }

    /// Inset on every side, never producing a negative size.
    pub fn inset(&self, amount: i32) -> Rect {
        let amount = amount.max(0);
        let width = (i32::from(self.width) - amount * 2).max(1);
        let height = (i32::from(self.height) - amount * 2).max(1);
        Rect {
            x: (i32::from(self.x) + amount) as i16,
            y: (i32::from(self.y) + amount) as i16,
            width: width as u16,
            height: height as u16,
        }
    }
}

/// One decision: put `window` at `rect`. The rect is the frame rect; the client
/// inside it is offset and sized by the decoration metrics in the caller.
#[derive(Debug, Clone, Copy)]
pub struct Placement {
    pub window: u32,
    pub rect: Rect,
}

/// The frame rectangle a window has at its own geometry.
///
/// Used by stacking mode and by floating windows in tiling mode: both keep the
/// client's own position and size, and only the frame around it is derived.
pub fn frame_rect(client: &Client, config: &Config) -> Rect {
    let (width, height) = if client.frame.is_some() {
        let metrics =
            DecorMetrics::from_config(&config.decorations).scaled(client.decoration_scale);
        metrics.frame_size(client.width, client.height)
    } else {
        (client.width, client.height)
    };
    Rect {
        x: client.x,
        y: client.y,
        width,
        height,
    }
}

/// Keep a frame inside the work area, with `gap` on every side.
pub fn clamp_to_work_area(rect: Rect, work: Rect, gap: i32) -> Rect {
    let gap = gap.max(0);
    let width = rect
        .width
        .min(work.width.saturating_sub((gap * 2) as u16).max(1));
    let height = rect
        .height
        .min(work.height.saturating_sub((gap * 2) as u16).max(1));
    let min_x = i32::from(work.x) + gap;
    let min_y = i32::from(work.y) + gap;
    let max_x = work.right() - i32::from(width) - gap;
    let max_y = work.bottom() - i32::from(height) - gap;
    Rect {
        x: i32::from(rect.x).clamp(min_x, max_x.max(min_x)) as i16,
        y: i32::from(rect.y).clamp(min_y, max_y.max(min_y)) as i16,
        width,
        height,
    }
}

/// The area the tiling tree lays out in.
///
/// i3's gap rule: the work area is inset by `outer_gap + inner_gap`, so the
/// inner gap sits at the outer edge as well and the outer gap is added to it.
/// `[layouts.stacking]` contributes nothing here.
pub fn tiling_area(config: &Config, work_area: Rect) -> Rect {
    work_area.inset(
        i32::from(config.layouts.tiling.outer_gap) + i32::from(config.layouts.tiling.inner_gap),
    )
}

/// Stacking mode: each window keeps the geometry the user or the client gave it.
pub fn stacking(config: &Config, work_area: Rect, clients: &[&Client]) -> Vec<Placement> {
    let mut placements = Vec::with_capacity(clients.len());
    for client in clients {
        let mut rect = frame_rect(client, config);
        if config.layouts.stacking.clamp_to_work_area {
            rect = clamp_to_work_area(rect, work_area, i32::from(config.layouts.stacking.margin));
        }
        placements.push(Placement {
            window: client.window,
            rect,
        });
    }
    placements
}

/// Windows that are not in the tiling tree - dialogs, transients and windows
/// the user floated - keep their own geometry, clamped to the work area. Tiling
/// mode clamps these to `[layouts.tiling] outer_gap`, the same clear space the
/// tiled slots keep from the edge; in stacking mode every window goes through
/// [`stacking`] and its own `[layouts.stacking] margin` instead.
pub fn floating(config: &Config, work_area: Rect, clients: &[&Client]) -> Vec<Placement> {
    let mut placements = Vec::with_capacity(clients.len());
    for client in clients {
        let rect = clamp_to_work_area(
            frame_rect(client, config),
            work_area,
            i32::from(config.layouts.tiling.outer_gap),
        );
        placements.push(Placement {
            window: client.window,
            rect,
        });
    }
    placements
}

/// The layout mode's name, for logging and diagnostics.
#[allow(dead_code)]
pub fn mode_name(mode: LayoutMode) -> &'static str {
    match mode {
        LayoutMode::Stacking => "stacking",
        LayoutMode::Tiling => "tiling",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::{DecorCache, Kind, SizeHints};

    fn client(window: u32, x: i16, y: i16, width: u16, height: u16) -> Client {
        Client {
            window,
            frame: None,
            decor: DecorCache::default(),
            kind: Kind::Normal,
            title: String::new(),
            class: String::new(),
            instance: String::new(),
            x,
            y,
            width,
            height,
            restore: None,
            maximize_restore: None,
            workspace: 0,
            focused: false,
            fullscreen: false,
            maximized_vert: false,
            maximized_horz: false,
            hidden: false,
            floating: false,
            tab_hidden: false,
            sticky: false,
            above: false,
            below: false,
            transient_for: None,
            decorated: true,
            hints: SizeHints::default(),
            decoration_scale: 1.0,
            syncs: false,
            stack: 0,
        }
    }

    fn work() -> Rect {
        Rect {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
        }
    }

    #[test]
    fn stacking_clamps_with_the_stacking_margin_not_the_tiling_gaps() {
        let mut config = Config::default();
        config.layouts.stacking.clamp_to_work_area = true;
        config.layouts.stacking.margin = 20;
        config.layouts.tiling.inner_gap = 1;
        config.layouts.tiling.outer_gap = 99;

        let client = client(1, -100, 500, 100, 100);
        let placements = stacking(&config, work(), &[&client]);
        let rect = placements[0].rect;
        assert_eq!(rect.x, 20, "clamped by the stacking margin");
        assert_eq!(rect.y, 480, "bottom edge minus margin and height");
    }

    #[test]
    fn stacking_leaves_free_windows_alone_by_default() {
        // The default is clamp_to_work_area = false: a window outside the work
        // area keeps its own geometry, which is what stacking always did.
        let config = Config::default();
        let client = client(1, -300, 900, 100, 100);
        let placements = stacking(&config, work(), &[&client]);
        assert_eq!(placements[0].rect.x, -300);
        assert_eq!(placements[0].rect.y, 900);
    }

    #[test]
    fn floating_windows_on_a_tiled_workspace_clamp_with_the_tiling_outer_gap() {
        let mut config = Config::default();
        config.layouts.tiling.inner_gap = 12;
        config.layouts.tiling.outer_gap = 5;
        config.layouts.stacking.margin = 40;

        let client = client(1, -50, -50, 100, 100);
        let placements = floating(&config, work(), &[&client]);
        assert_eq!(placements[0].rect.x, 5);
        assert_eq!(placements[0].rect.y, 5);
    }

    #[test]
    fn the_tiling_area_uses_the_tiling_gaps_only() {
        let mut config = Config::default();
        config.layouts.tiling.inner_gap = 12;
        config.layouts.tiling.outer_gap = 0;
        config.layouts.stacking.margin = 40;

        // inner 12 at the outer edge: 12px clear on every side.
        let area = tiling_area(&config, work());
        assert_eq!((area.x, area.y), (12, 12));
        assert_eq!((area.width, area.height), (776, 576));

        config.layouts.tiling.outer_gap = 4;
        let area = tiling_area(&config, work());
        assert_eq!((area.x, area.y), (16, 16), "outer_gap adds to inner_gap");
    }
}
