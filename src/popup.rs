//! A cascading menu drawn by the window manager.
//!
//! This is the drawing half of the global menu bar. It knows nothing about
//! D-Bus: it is handed a tree of [`MenuEntry`] and paints it, one
//! override-redirect window per level, exactly like the bar and the launcher —
//! an SVG background rasterised at the output's scale, then glyphs at the same
//! scale. No toolkit, no foreign windows, no client-side widgets.
//!
//! A level is opened at a position the caller picks; a row with a nested menu
//! opens the next level to its right, or to the left when there is no room, and
//! a click on a leaf reports the action so the caller can invoke it. Only one
//! cascade is ever open, so moving to another row of a parent level closes the
//! levels to its right.

use anyhow::Result;
use x11rb::protocol::xproto::{ConnectionExt as _, CreateWindowAux, EventMask, Window};

use crate::appmenu::{MenuEntry, MenuTarget};
use crate::text::TextEngine;
use crate::theme::{Raster, Theme};
use crate::x11::X11;
use maverick_ui::shape::{Corners, squircle_window};

/// Row height, in logical pixels.
const ROW: f64 = 27.0;
/// A group break is a gap, not a full row.
const BREAK: f64 = 8.0;
/// Horizontal padding inside a level.
const PADDING: f64 = 14.0;
/// Text size, in logical pixels.
const FONT: f64 = 12.0;
/// Space reserved on the right of a row that opens a submenu.
const ARROW: f64 = 16.0;
/// A level is never narrower than this, in logical pixels.
const MIN_WIDTH: f64 = 130.0;

/// A navigation key for an open cascade.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupKey {
    Up,
    Down,
    Left,
    Right,
    Enter,
    Escape,
    Character(char),
}

/// What a navigation key asked for.
#[derive(Debug, Clone)]
pub enum KeyOutcome {
    Changed,
    Activate {
        action: String,
        target: Option<MenuTarget>,
    },
    Close,
    Ignored,
}

/// What a click on the menu asked for.
#[derive(Debug, Clone)]
pub enum Outcome {
    /// A submenu opened or closed; the result must be redrawn.
    Changed,
    /// A leaf was chosen. The caller invokes the action.
    Activate {
        action: String,
        target: Option<MenuTarget>,
    },
    /// A click inside the menu that led nowhere, such as on a break.
    Ignored,
}

struct Level {
    window: Window,
    geometry: (i16, i16, u16, u16),
    corners: Corners,
    entries: Vec<MenuEntry>,
}

/// An open cascade. Empty means closed.
pub struct Popup {
    levels: Vec<Level>,
    scale: f64,
    radius: u16,
    flash: Option<(Window, (i32, i32), std::time::Instant)>,
    close_at: Option<std::time::Instant>,
    /// Level the keyboard is navigating.
    active_level: usize,
    /// Row inside `active_level`, or `None` until a key is pressed.
    selected: Option<usize>,
    /// Last raster uploaded per level, so a hover only re-uploads the row that
    /// changed instead of the whole cascade.
    uploads: std::collections::HashMap<Window, Raster>,
}

impl Popup {
    /// Open a first level at `anchor`.
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        x11: &X11,
        theme: &mut Theme,
        text: &TextEngine,
        anchor: (i16, i16),
        entries: Vec<MenuEntry>,
        scale: f64,
        attached_to_bar: bool,
        centered: bool,
        radius: u16,
    ) -> Result<Self> {
        // A context menu can be anchored anywhere, including the bottom of the
        // screen. Keep its first level inside the output instead of running off
        // it, exactly as a submenu would be flipped.
        let (width, height) = measure(&entries, scale, text);
        let anchor_x = if centered {
            i32::from(anchor.0) - i32::from(width) / 2
        } else {
            i32::from(anchor.0)
        };
        let x = anchor_x.min(i32::from(x11.width) - i32::from(width)).max(0);
        let y = i32::from(anchor.1)
            .min(i32::from(x11.height) - i32::from(height))
            .max(0);
        let anchor = (x as i16, y as i16);
        let corners = if attached_to_bar {
            Corners::top_square_bottom(radius)
        } else {
            Corners::all(radius)
        };

        let level = level_at(x11, theme, text, entries, anchor, scale, corners)?;
        let selected = first_selectable(&level.entries);

        Ok(Self {
            levels: vec![level],
            scale,
            radius,
            flash: None,
            close_at: None,
            active_level: 0,
            selected,
            uploads: std::collections::HashMap::new(),
        })
    }

    /// Forget the uploaded pixels for a window the server exposed; its
    /// contents may have been discarded while it was covered.
    pub fn invalidate(&mut self, window: Window) {
        self.uploads.remove(&window);
    }

    /// Previous upload for a level, moved out so the caller can replace it
    /// without cloning the whole raster.
    pub fn take_upload(&mut self, window: Window) -> Option<Raster> {
        self.uploads.remove(&window)
    }

    pub fn store_upload(&mut self, window: Window, raster: Raster) {
        self.uploads.insert(window, raster);
    }

    pub fn retain_uploads(&mut self, windows: &[Window]) {
        self.uploads.retain(|window, _| windows.contains(window));
    }

    /// True when the window is one of the cascade's own levels.
    pub fn contains(&self, window: Window) -> bool {
        self.levels.iter().any(|level| level.window == window)
    }

    /// Highlight the row under the pointer and close any child levels that no
    /// longer belong to the hovered row.
    pub fn pointer_motion(&mut self, x11: &X11, window: Window, y: i32) -> bool {
        let Some(level_index) = self.levels.iter().position(|level| level.window == window) else {
            return false;
        };
        let selected = self.row_at(level_index, y).map(|row| row.index);
        if self.active_level == level_index
            && self.selected == selected
            && self.levels.len() == level_index + 1
        {
            return false;
        }

        self.truncate(x11, level_index);
        self.active_level = level_index;
        self.selected = selected;
        true
    }

    /// Destroy every level.
    pub fn close(&mut self, x11: &X11) {
        while let Some(level) = self.levels.pop() {
            let _ = x11.conn.destroy_window(level.window);
        }
        x11.flush();
    }

    /// Destroy the levels to the right of `keep`, which stays open.
    fn truncate(&mut self, x11: &X11, keep: usize) {
        while self.levels.len() > keep + 1 {
            if let Some(level) = self.levels.pop() {
                let _ = x11.conn.destroy_window(level.window);
            }
        }
        x11.flush();
    }

    /// Handle a click at `y` inside `window`.
    pub fn click(
        &mut self,
        x11: &X11,
        theme: &mut Theme,
        text: &TextEngine,
        window: Window,
        x: i32,
        y: i32,
    ) -> Result<Outcome> {
        let Some(level_index) = self.levels.iter().position(|level| level.window == window) else {
            return Ok(Outcome::Ignored);
        };

        let Some(row) = self.row_at(level_index, y) else {
            return Ok(Outcome::Ignored);
        };
        self.active_level = level_index;
        self.selected = Some(row.index);

        // Everything below is owned so the borrow of the level ends before any
        // window is created or destroyed.
        let entry = &self.levels[level_index].entries[row.index];
        let folder = entry.is_folder();
        let submenu = entry.submenu().to_vec();
        let action = entry.action().map(str::to_string);
        let target = entry.target().cloned();
        let row_y = row.y;

        if folder {
            // The cascade is a single path: anything to the right is replaced.
            self.truncate(x11, level_index);

            let (width, height) = measure(&submenu, self.scale, text);
            let anchor = self.anchor_for(level_index, row_y, width, height, x11);
            let corners = submenu_corners(
                self.levels[level_index].geometry,
                anchor,
                width,
                self.radius,
            );
            let level = level_at(
                x11,
                theme,
                text,
                submenu.clone(),
                anchor,
                self.scale,
                corners,
            )?;
            self.levels.push(level);
            self.active_level = level_index + 1;
            self.selected = first_selectable(&submenu);

            return Ok(Outcome::Changed);
        }

        match action {
            Some(action) => {
                self.flash = Some((window, (x, y), std::time::Instant::now()));
                self.close_at =
                    Some(std::time::Instant::now() + std::time::Duration::from_millis(360));
                Ok(Outcome::Activate { action, target })
            }
            None => Ok(Outcome::Ignored),
        }
    }

    /// Handle one navigation key. The caller repaints on `Changed` and closes
    /// the cascade on `Close` or after `Activate`.
    pub fn handle_key(
        &mut self,
        x11: &X11,
        theme: &mut Theme,
        text: &TextEngine,
        key: PopupKey,
    ) -> Result<KeyOutcome> {
        if self.levels.is_empty() {
            return Ok(KeyOutcome::Close);
        }
        self.active_level = self.active_level.min(self.levels.len() - 1);

        match key {
            PopupKey::Escape => Ok(KeyOutcome::Close),
            PopupKey::Up => {
                self.move_selection(-1);
                Ok(KeyOutcome::Changed)
            }
            PopupKey::Down => {
                self.move_selection(1);
                Ok(KeyOutcome::Changed)
            }
            PopupKey::Left => {
                if self.active_level == 0 {
                    return Ok(KeyOutcome::Ignored);
                }
                self.truncate(x11, self.active_level - 1);
                self.active_level -= 1;
                self.selected = Some(self.selected.unwrap_or(0));
                Ok(KeyOutcome::Changed)
            }
            PopupKey::Right | PopupKey::Enter => self.open_or_activate(x11, theme, text),
            PopupKey::Character(ch) => {
                let entries = &self.levels[self.active_level].entries;
                if let Some(index) = entries.iter().position(|entry| {
                    entry
                        .mnemonic()
                        .or_else(|| entry.label().chars().next())
                        .is_some_and(|first| first.eq_ignore_ascii_case(&ch))
                }) {
                    self.selected = Some(index);
                    Ok(KeyOutcome::Changed)
                } else {
                    Ok(KeyOutcome::Ignored)
                }
            }
        }
    }

    fn open_or_activate(
        &mut self,
        x11: &X11,
        theme: &mut Theme,
        text: &TextEngine,
    ) -> Result<KeyOutcome> {
        let level_index = self.active_level;
        let Some(row) = self.selected else {
            self.selected = first_selectable(&self.levels[level_index].entries);
            return Ok(KeyOutcome::Changed);
        };
        let Some(entry) = self.levels[level_index].entries.get(row).cloned() else {
            return Ok(KeyOutcome::Ignored);
        };

        if entry.is_folder() {
            let submenu = entry.submenu().to_vec();
            self.truncate(x11, level_index);
            let (width, height) = measure(&submenu, self.scale, text);
            let row_y = self.row_top(level_index, row);
            let anchor = self.anchor_for(level_index, row_y, width, height, x11);
            let corners = submenu_corners(
                self.levels[level_index].geometry,
                anchor,
                width,
                self.radius,
            );
            let level = level_at(
                x11,
                theme,
                text,
                submenu.clone(),
                anchor,
                self.scale,
                corners,
            )?;
            self.levels.push(level);
            self.active_level = level_index + 1;
            self.selected = first_selectable(&submenu);
            return Ok(KeyOutcome::Changed);
        }

        match entry.action() {
            Some(action) => Ok(KeyOutcome::Activate {
                action: action.to_string(),
                target: entry.target().cloned(),
            }),
            None => Ok(KeyOutcome::Ignored),
        }
    }

    fn move_selection(&mut self, direction: i32) {
        let entries = &self.levels[self.active_level].entries;
        if entries.is_empty() {
            return;
        }
        let mut index = self
            .selected
            .unwrap_or_else(|| if direction > 0 { 0 } else { entries.len() - 1 });

        for _ in 0..entries.len().max(1) {
            if matches!(entries.get(index), Some(MenuEntry::Item { .. })) {
                self.selected = Some(index);
                return;
            }
            index = if direction > 0 {
                (index + 1) % entries.len()
            } else {
                (index + entries.len() - 1) % entries.len()
            };
        }
    }

    fn row_top(&self, level_index: usize, row: usize) -> i32 {
        self.levels[level_index]
            .entries
            .iter()
            .take(row)
            .map(|entry| row_height(entry, self.scale))
            .sum()
    }

    /// Paint every level. The caller uploads, because a level has no connection
    /// of its own.
    pub fn render(&self, theme: &mut Theme, text: &TextEngine) -> Vec<(Window, u16, u16, Raster)> {
        self.levels
            .iter()
            .enumerate()
            .map(|(index, level)| {
                let selected = (index == self.active_level)
                    .then_some(self.selected)
                    .flatten();
                let (window, width, height, mut canvas) =
                    paint(theme, text, level, self.scale, selected);
                if let Some((flash_window, (x, y), started)) = self.flash
                    && flash_window == window
                {
                    let progress = started.elapsed().as_secs_f32() / 0.360;
                    if progress < 1.0 {
                        crate::bar::draw_click_flash(
                            &mut canvas,
                            (x, y),
                            self.scale,
                            progress,
                            theme.accent,
                        );
                    }
                }
                (window, width, height, canvas)
            })
            .collect()
    }

    pub fn animation_pending(&self) -> bool {
        self.flash.is_some() || self.close_at.is_some()
    }

    pub fn flash_active(&self) -> bool {
        self.flash.is_some_and(|(_, _, started)| {
            started.elapsed() < std::time::Duration::from_millis(360)
        })
    }

    pub fn close_due(&self) -> bool {
        self.close_at
            .is_some_and(|at| std::time::Instant::now() >= at)
    }

    /// Which row of a level a y coordinate falls on, in device pixels.
    fn row_at(&self, level_index: usize, y: i32) -> Option<Row> {
        let entries = &self.levels[level_index].entries;
        let mut top = 0i32;

        for (index, entry) in entries.iter().enumerate() {
            let height = row_height(entry, self.scale);
            if y >= top && y < top + height {
                // A break is not a row: a click on it does nothing.
                return matches!(entry, MenuEntry::Item { .. }).then_some(Row { index, y: top });
            }
            top += height;
        }

        None
    }

    /// Where a submenu of the given level goes: beside the row, flipped to the
    /// other side when it would run off the screen.
    fn anchor_for(
        &self,
        level_index: usize,
        row_y: i32,
        width: u16,
        height: u16,
        x11: &X11,
    ) -> (i16, i16) {
        let (level_x, level_y, level_width, _) = self.levels[level_index].geometry;
        let screen_width = i32::from(x11.width);
        let screen_height = i32::from(x11.height);

        let mut x = i32::from(level_x) + i32::from(level_width);
        if x + i32::from(width) > screen_width {
            x = i32::from(level_x) - i32::from(width);
        }

        let mut y = i32::from(level_y) + row_y;
        if y + i32::from(height) > screen_height {
            y = screen_height - i32::from(height);
        }

        (x.max(0) as i16, y.max(0) as i16)
    }
}

struct Row {
    index: usize,
    /// Top of the row inside its level, in device pixels.
    y: i32,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_mnemonic_underline(
    canvas: &mut Raster,
    text: &TextEngine,
    label: &str,
    mnemonic: Option<char>,
    x: f32,
    baseline: f32,
    font: f32,
    colour: crate::theme::Rgba,
    scale: f64,
) {
    let Some(mnemonic) = mnemonic else {
        return;
    };
    let Some((byte, _)) = label
        .char_indices()
        .find(|(_, ch)| ch.eq_ignore_ascii_case(&mnemonic))
    else {
        return;
    };
    let prefix = &label[..byte];
    let width = label[byte..]
        .chars()
        .next()
        .map(|ch| text.measure(&ch.to_string(), font).0)
        .unwrap_or(0.0);
    let start = x + text.measure(prefix, font).0;
    let y = baseline + (2.0 * scale as f32).max(1.0);
    let height = (1.0 * scale as f32).max(1.0);
    let Some(mut pixmap) = canvas.pixmap() else {
        return;
    };
    let mut paint = resvg::tiny_skia::Paint::default();
    paint.set_color(resvg::tiny_skia::Color::from_rgba8(
        colour.r, colour.g, colour.b, colour.a,
    ));
    paint.anti_alias = true;
    if let Some(rect) = resvg::tiny_skia::Rect::from_xywh(start, y, width, height) {
        pixmap.fill_rect(rect, &paint, resvg::tiny_skia::Transform::identity(), None);
    }
}

fn first_selectable(entries: &[MenuEntry]) -> Option<usize> {
    entries
        .iter()
        .position(|entry| matches!(entry, MenuEntry::Item { .. }))
}

fn draw_selection(theme: &mut Theme, canvas: &mut Raster, x: f32, y: f32, width: f32, height: f32) {
    let x_px = x.round() as i32;
    let y_px = y.round() as i32;
    let width_px = width.round().max(1.0) as u16;
    let height_px = height.round().max(1.0) as u16;

    if theme.has_asset("hover")
        && let Some(image) = theme.image("hover", width_px, height_px)
    {
        crate::decor::blit(canvas, &image, x_px, y_px, 1.0);
        return;
    }

    let radius = (height.min(width) * 0.30).max(1.0);
    let Some(path) = crate::theme::squircle_surface(x, y, width, height, radius) else {
        return;
    };
    let Some(mut pixmap) = canvas.pixmap() else {
        return;
    };
    let mut paint = resvg::tiny_skia::Paint::default();
    paint.set_color(resvg::tiny_skia::Color::from_rgba8(
        theme.hover_background.r,
        theme.hover_background.g,
        theme.hover_background.b,
        theme.hover_background.a,
    ));
    paint.anti_alias = true;
    pixmap.fill_path(
        &path,
        &paint,
        resvg::tiny_skia::FillRule::Winding,
        resvg::tiny_skia::Transform::identity(),
        None,
    );
}

/// Height one entry occupies, in device pixels.
fn row_height(entry: &MenuEntry, scale: f64) -> i32 {
    let logical = match entry {
        MenuEntry::Separator => BREAK,
        MenuEntry::Item { .. } => ROW,
    };
    (logical * scale).round().max(1.0) as i32
}

/// The size a level needs, in device pixels.
fn measure(entries: &[MenuEntry], scale: f64, text: &TextEngine) -> (u16, u16) {
    let padding = (PADDING * scale).round() as i32;
    let arrow = (ARROW * scale).round() as i32;
    let font = (FONT * scale) as f32;

    let mut width = (MIN_WIDTH * scale).round() as i32;
    let mut height = 0i32;

    for entry in entries {
        height += row_height(entry, scale);

        if let MenuEntry::Item { label, submenu, .. } = entry {
            let text_width = text.measure(label, font).0.round() as i32;
            let reserve = if submenu.is_empty() { 0 } else { arrow };
            width = width.max(text_width + reserve + padding * 2);
        }
    }

    (width.max(1) as u16, height.max(1) as u16)
}

fn submenu_corners(
    parent: (i16, i16, u16, u16),
    anchor: (i16, i16),
    width: u16,
    radius: u16,
) -> Corners {
    let parent_left = i32::from(parent.0);
    let parent_right = parent_left + i32::from(parent.2);
    let left = i32::from(anchor.0);
    if left >= parent_right {
        Corners::left_square_right(radius)
    } else if left + i32::from(width) <= parent_left {
        Corners::right_square_left(radius)
    } else {
        Corners::all(radius)
    }
}

/// Create one level's window, paint it, and map it once it has content.
fn level_at(
    x11: &X11,
    theme: &mut Theme,
    text: &TextEngine,
    entries: Vec<MenuEntry>,
    anchor: (i16, i16),
    scale: f64,
    corners: Corners,
) -> Result<Level> {
    let (width, height) = measure(&entries, scale, text);

    let window = x11.create_window(
        x11.root,
        x11.frame_depth(),
        x11.frame_visual(),
        anchor.0,
        anchor.1,
        width,
        height,
        &CreateWindowAux::new()
            .background_pixel(0)
            .override_redirect(1)
            .backing_store(x11rb::protocol::xproto::BackingStore::ALWAYS)
            .event_mask(EventMask::EXPOSURE | EventMask::BUTTON_PRESS | EventMask::POINTER_MOTION),
    )?;

    x11.set_cardinals(window, x11.atoms.maverick_appmenu, &[1])?;
    if let Err(err) = squircle_window(&x11.conn, window, width, height, corners) {
        tracing::warn!(%err, "cannot shape the submenu");
    }

    let level = Level {
        window,
        geometry: (anchor.0, anchor.1, width, height),
        corners,
        entries,
    };

    // Uploaded before the map, so the level never appears empty.
    let (_, width, height, canvas) = paint(theme, text, &level, scale, None);
    x11.put_rgba(window, x11.frame_depth(), width, height, &canvas.data)?;
    x11.conn.map_window(window)?;
    x11.flush();

    Ok(level)
}

fn omitted_edge(corners: Corners) -> crate::theme::OmitEdge {
    use crate::theme::OmitEdge;
    if corners.top_left == 0
        && corners.top_right == 0
        && (corners.bottom_left > 0 || corners.bottom_right > 0)
    {
        OmitEdge::Top
    } else if corners.bottom_left == 0
        && corners.bottom_right == 0
        && (corners.top_left > 0 || corners.top_right > 0)
    {
        OmitEdge::Bottom
    } else if corners.top_left == 0
        && corners.bottom_left == 0
        && (corners.top_right > 0 || corners.bottom_right > 0)
    {
        OmitEdge::Left
    } else if corners.top_right == 0
        && corners.bottom_right == 0
        && (corners.top_left > 0 || corners.bottom_left > 0)
    {
        OmitEdge::Right
    } else {
        OmitEdge::None
    }
}

fn paint(
    theme: &mut Theme,
    text: &TextEngine,
    level: &Level,
    scale: f64,
    selected: Option<usize>,
) -> (Window, u16, u16, Raster) {
    let (_, _, width, height) = level.geometry;

    let mut canvas = match theme.image("menu", width, height) {
        Some(background) => background,
        None => Raster::new(width, height),
    };

    let padding = (PADDING * scale) as f32;
    let font = (FONT * scale) as f32;
    let row = (ROW * scale) as f32;
    let arrow = (ARROW * scale) as f32;

    let mut top = 0i32;

    for (index, entry) in level.entries.iter().enumerate() {
        let entry_height = row_height(entry, scale);

        let MenuEntry::Item { label, submenu, .. } = entry else {
            // A break is drawn as a gap: it reads the same and needs no colour
            // the theme may not define.
            top += entry_height;
            continue;
        };

        if selected == Some(index) {
            draw_selection(
                theme,
                &mut canvas,
                padding / 2.0,
                top as f32 + 1.0,
                f32::from(width) - padding,
                entry_height as f32 - 2.0,
            );
        }

        let baseline = top as f32 + row / 2.0 + font * 0.36;
        text.draw(
            &mut canvas,
            label,
            padding,
            baseline,
            font,
            theme.menu_foreground,
        );
        draw_mnemonic_underline(
            &mut canvas,
            text,
            label,
            entry.mnemonic(),
            padding,
            baseline,
            font,
            theme.menu_foreground,
            scale,
        );

        if !submenu.is_empty() {
            // A plain ">" rather than a fancy chevron: it is in every font the
            // user may have chosen, and a missing glyph is worse than a plain
            // one.
            let x = f32::from(width) - padding - arrow;
            text.draw(
                &mut canvas,
                ">",
                x,
                baseline,
                font,
                theme.menu_foreground.with_alpha(0x90),
            );
        }

        top += entry_height;
    }

    let omit = omitted_edge(level.corners);
    crate::theme::paint_surface_outline_gradient(
        &mut canvas,
        0.0,
        0.0,
        f32::from(width),
        f32::from(height),
        level.corners.radii(),
        scale as f32,
        theme.outline_top(),
        theme.outline_bottom(),
        omit,
    );

    (level.window, width, height, canvas)
}
