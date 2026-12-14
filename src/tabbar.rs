//! The title strip above a tabbed or stacked container.
//!
//! A tabbed or stacked container shows one child at a time. The strip that names
//! the others is its own small override-redirect window, drawn by the WM: the
//! visible child's frame has a title bar of its own, and a container can hold
//! windows that draw themselves (CSD) with no frame at all, so the strip cannot
//! be part of any one window's decoration.
//!
//! It follows the theme's title paint and palette, and `[metrics.tab]` for its
//! height, font and padding. Clicking a tab switches the visible child.

use anyhow::Result;
use x11rb::protocol::xproto::{ConnectionExt as _, CreateWindowAux, EventMask, Window};

use crate::layout::Rect;
use crate::text::TextEngine;
use crate::theme::{Raster, Theme};
use crate::tiling::LayoutKind;

/// One tab in the strip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabEntry {
    /// The text shown on the tab.
    pub label: String,
    /// The window a click on the tab focuses. Zero when the child has no leaf.
    pub target: Window,
}

pub struct TabBar {
    pub window: Window,
    /// The container in the tiling tree this strip belongs to.
    pub container: u64,
    pub layout: LayoutKind,
    pub rect: Rect,
    pub scale: f64,
    entries: Vec<TabEntry>,
    active: usize,
    hover: Option<usize>,
    /// Where each tab was drawn, in strip coordinates, for hit testing.
    slots: Vec<Rect>,
    last_uploaded: Option<Raster>,
    dirty: bool,
    mapped: bool,
}

impl TabBar {
    pub fn open(
        x11: &crate::x11::X11,
        container: u64,
        layout: LayoutKind,
        rect: Rect,
        scale: f64,
    ) -> Result<Self> {
        let width = rect.width.max(1);
        let height = rect.height.max(1);
        let window = x11.create_window(
            x11.root,
            x11.frame_depth(),
            x11.frame_visual(),
            rect.x,
            rect.y,
            width,
            height,
            &CreateWindowAux::new()
                .background_pixel(0)
                .override_redirect(1)
                .backing_store(x11rb::protocol::xproto::BackingStore::ALWAYS)
                .event_mask(
                    EventMask::EXPOSURE
                        | EventMask::BUTTON_PRESS
                        | EventMask::POINTER_MOTION
                        | EventMask::LEAVE_WINDOW,
                ),
        )?;
        let _ = x11.set_string(window, x11.atoms.net_wm_name, "maverick tabbar");
        let _ = x11.conn.map_window(window);
        x11.flush();
        Ok(Self {
            window,
            container,
            layout,
            rect,
            scale,
            entries: Vec::new(),
            active: 0,
            hover: None,
            slots: Vec::new(),
            last_uploaded: None,
            dirty: true,
            mapped: true,
        })
    }

    pub fn contains(&self, window: Window) -> bool {
        self.window == window
    }

    /// Bring the strip in line with what the layout says it should show.
    pub fn update(
        &mut self,
        x11: &crate::x11::X11,
        layout: LayoutKind,
        rect: Rect,
        scale: f64,
        entries: Vec<TabEntry>,
        active: usize,
    ) {
        let geometry_changed = self.rect != rect;
        let theme_changed = (self.scale - scale).abs() > f64::EPSILON;
        let entries_changed =
            self.entries != entries || self.layout != layout || self.active != active;
        self.layout = layout;
        self.scale = scale;
        self.entries = entries;
        self.active = active.min(self.entries.len().saturating_sub(1));
        if geometry_changed {
            self.rect = rect;
            self.last_uploaded = None;
            let _ = x11.conn.configure_window(
                self.window,
                &x11rb::protocol::xproto::ConfigureWindowAux::new()
                    .x(i32::from(rect.x))
                    .y(i32::from(rect.y))
                    .width(u32::from(rect.width.max(1)))
                    .height(u32::from(rect.height.max(1))),
            );
            // The slot rectangles are in the old size; the next paint rebuilds
            // them.
            self.slots.clear();
        }
        if entries_changed || geometry_changed || theme_changed {
            self.dirty = true;
        }
    }

    pub fn set_mapped(&mut self, x11: &crate::x11::X11, visible: bool) {
        if visible == self.mapped {
            return;
        }
        self.mapped = visible;
        let _ = if visible {
            x11.conn.map_window(self.window)
        } else {
            x11.conn.unmap_window(self.window)
        };
    }

    pub fn close(&mut self, x11: &crate::x11::X11) {
        let _ = x11.conn.destroy_window(self.window);
        self.mapped = false;
    }

    /// The tab under a point in the strip's own coordinates.
    pub fn tab_at(&self, x: i32, y: i32) -> Option<usize> {
        if y < 0 || y >= i32::from(self.rect.height) || x < 0 || x >= i32::from(self.rect.width) {
            return None;
        }
        self.slots.iter().position(|slot| {
            x >= i32::from(slot.x) && x < i32::from(slot.x) + i32::from(slot.width)
        })
    }

    /// The window a click at this point should focus.
    pub fn click(&self, x: i32, y: i32) -> Option<Window> {
        let index = self.tab_at(x, y)?;
        let target = self.entries.get(index)?.target;
        (target != 0).then_some(target)
    }

    /// Track the pointer for the hover wash. Returns true when the highlight
    /// moved.
    pub fn pointer_motion(&mut self, x: i32, y: i32) -> bool {
        let hover = self.tab_at(x, y);
        if hover == self.hover {
            return false;
        }
        self.hover = hover;
        self.dirty = true;
        true
    }

    pub fn pointer_leave(&mut self) -> bool {
        if self.hover.take().is_none() {
            return false;
        }
        self.dirty = true;
        true
    }

    /// Re-upload the pixels the strip already had, for an Expose.
    pub fn expose(&self, x11: &crate::x11::X11) -> Result<bool> {
        let Some(raster) = self.last_uploaded.as_ref() else {
            return Ok(false);
        };
        x11.put_rgba(
            self.window,
            x11.frame_depth(),
            raster.width,
            raster.height,
            &raster.data,
        )?;
        Ok(true)
    }

    pub fn paint(
        &mut self,
        x11: &crate::x11::X11,
        theme: &mut Theme,
        text: &TextEngine,
    ) -> Result<()> {
        if !self.dirty && self.last_uploaded.is_some() {
            return Ok(());
        }
        let canvas = self.draw(theme, text);
        crate::damage::upload_raster_diff(
            x11,
            self.window,
            x11.frame_depth(),
            self.last_uploaded.as_ref(),
            &canvas,
        )?;
        self.last_uploaded = Some(canvas);
        self.dirty = false;
        Ok(())
    }

    fn draw(&mut self, theme: &mut Theme, text: &TextEngine) -> Raster {
        let width = self.rect.width.max(1);
        let height = self.rect.height.max(1);
        let mut canvas = Raster::new(width, height);
        let metrics = theme.metrics.tab;
        let font_px = (metrics.font_size * self.scale) as f32;
        let padding = (metrics.padding * self.scale).round().max(0.0) as i32;
        let baseline_fraction = theme.metrics.text_baseline as f32;

        // The strip uses the title-bar paint, so it sits with the window's own
        // title instead of introducing a new surface colour.
        let title_paint = theme.paints.title.clone();
        let title_fallback = theme.bar_background;
        let opacity = theme.background_opacity;
        theme.paint_rect(
            &mut canvas,
            0.0,
            0.0,
            f32::from(width),
            f32::from(height),
            &title_paint,
            title_fallback,
            opacity,
        );

        self.slots.clear();
        if self.entries.is_empty() {
            return canvas;
        }

        match self.layout {
            LayoutKind::Stacked => {
                let rows = self.entries.len() as i32;
                let row_height = (i32::from(height) / rows).max(1);
                for index in 0..self.entries.len() {
                    let top = index as i32 * row_height;
                    let slot = Rect {
                        x: 0,
                        y: top as i16,
                        width,
                        height: row_height as u16,
                    };
                    self.slots.push(slot);
                    let highlighted = index == self.active || self.hover == Some(index);
                    if highlighted {
                        let paint = theme.paints.hover.clone();
                        theme.paint_rect(
                            &mut canvas,
                            0.0,
                            top as f32,
                            f32::from(width),
                            row_height as f32,
                            &paint,
                            theme.hover_background,
                            0.5,
                        );
                    }
                    let colour = if index == self.active {
                        theme.menu_foreground
                    } else {
                        theme.menu_foreground_muted
                    };
                    let label = fit(
                        text,
                        &self.entries[index].label,
                        font_px,
                        (i32::from(width) - 2 * padding).max(1) as f32,
                    );
                    let baseline =
                        top as f32 + row_height as f32 / 2.0 + font_px * baseline_fraction;
                    text.draw(
                        &mut canvas,
                        &label,
                        padding as f32,
                        baseline,
                        font_px,
                        colour,
                    );
                    if index + 1 < rows as usize {
                        crate::theme::fill_rect_opacity(
                            &mut canvas,
                            0,
                            top + row_height - 1,
                            width,
                            1,
                            theme.divider,
                            1.0,
                        );
                    }
                }
            }
            _ => {
                // Horizontal tabs: each tab takes its label's width unless the
                // labels would overrun the strip, in which case they share it.
                let natural: Vec<i32> = self
                    .entries
                    .iter()
                    .map(|entry| {
                        (text.measure(&entry.label, font_px).0.round() as i32 + 2 * padding)
                            .max(padding * 2 + 1)
                    })
                    .collect();
                let total: i32 = natural.iter().sum();
                let available = i32::from(width);
                let widths: Vec<i32> = if total <= available {
                    natural
                } else {
                    natural
                        .iter()
                        .map(|width| {
                            ((i64::from(*width) * i64::from(available) / i64::from(total.max(1)))
                                as i32)
                                .max(1)
                        })
                        .collect()
                };
                let mut x = 0i32;
                for (index, entry) in self.entries.iter().enumerate() {
                    let tab_width = widths[index].min(available - x).max(0);
                    if tab_width == 0 {
                        break;
                    }
                    let slot = Rect {
                        x: x as i16,
                        y: 0,
                        width: tab_width as u16,
                        height,
                    };
                    self.slots.push(slot);
                    let active = index == self.active;
                    let hovered = self.hover == Some(index);
                    if active || hovered {
                        let paint = theme.paints.hover.clone();
                        theme.paint_rect(
                            &mut canvas,
                            x as f32,
                            0.0,
                            tab_width as f32,
                            f32::from(height),
                            &paint,
                            theme.hover_background,
                            if active { 0.85 } else { 0.5 },
                        );
                    }
                    let colour = if active {
                        theme.menu_foreground
                    } else {
                        theme.menu_foreground_muted
                    };
                    let label = fit(
                        text,
                        &entry.label,
                        font_px,
                        (tab_width - 2 * padding).max(1) as f32,
                    );
                    let baseline = f32::from(height) / 2.0 + font_px * baseline_fraction;
                    text.draw(
                        &mut canvas,
                        &label,
                        (x + padding) as f32,
                        baseline,
                        font_px,
                        colour,
                    );
                    if active {
                        // A short accent line under the active tab, the same
                        // colour language as focused items elsewhere.
                        let line = self.scale.round().max(1.0) as u16;
                        crate::theme::fill_rect_opacity(
                            &mut canvas,
                            x,
                            i32::from(height.saturating_sub(line)),
                            tab_width as u16,
                            line,
                            theme.accent,
                            1.0,
                        );
                    }
                    x += tab_width;
                }
            }
        }

        if !matches!(self.layout, LayoutKind::Stacked) {
            crate::theme::fill_rect_opacity(
                &mut canvas,
                0,
                i32::from(height) - 1,
                width,
                1,
                theme.divider,
                1.0,
            );
        }
        canvas
    }
}

/// Shorten a label to fit, with an ellipsis. A label that already fits is
/// returned unchanged.
fn fit(text: &TextEngine, value: &str, px: f32, available: f32) -> String {
    if text.measure(value, px).0 <= available {
        return value.to_string();
    }
    let ellipsis = "…";
    let ellipsis_width = text.measure(ellipsis, px).0;
    let mut out = String::new();
    for ch in value.chars() {
        let mut candidate = out.clone();
        candidate.push(ch);
        if text.measure(&candidate, px).0 + ellipsis_width > available {
            break;
        }
        out = candidate;
    }
    out.push_str(ellipsis);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_label_that_fits_is_untouched_and_a_long_one_gains_an_ellipsis() {
        let text = TextEngine::new("").expect("the default font loads");
        assert_eq!(fit(&text, "term", 10.0, 500.0), "term");
        let cut = fit(&text, "a very long window title indeed", 10.0, 40.0);
        assert!(cut.ends_with('…'), "{cut}");
        assert!(cut.chars().count() < "a very long window title indeed".chars().count());
    }
}
