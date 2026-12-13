//! The dock: pinned applications and open windows, with icons.
//!
//! The dock is a `_NET_WM_WINDOW_TYPE_DOCK` window owned by the WM, laid out on
//! one edge of one output. It reserves its thickness with
//! `_NET_WM_STRUT_PARTIAL`, so tiled and maximized windows stop at it.
//!
//! Three placements have a window of their own — `bottom` (a horizontal strip),
//! and `left` and `right` (centred vertical columns) — and the fourth, `top`,
//! is drawn inside the bar instead and has no window at all.
//!
//! Items come from two places: the pinned list in the config, and the windows
//! that are currently running. A running window that matches a pinned entry
//! replaces it rather than appearing twice, which is what makes a dock usable.
//! Matching is on the window class against the pinned entry's `StartupWMClass`
//! or its desktop id, both lowercased.

use std::collections::HashSet;
use std::path::Path;
use std::time::Instant;

use anyhow::Result;
use resvg::tiny_skia;
use x11rb::protocol::xproto::{
    ConfigureWindowAux, ConnectionExt as _, CreateWindowAux, EventMask, Window,
};

use crate::client::{Client, Kind};
use crate::config::{Dock as DockConfig, DockEntry, DockPosition};
use crate::decor::blit;
use crate::icons::IconCache;
use crate::text::TextEngine;
use crate::theme::{Raster, Rgba};
use crate::wm::Wm;
use crate::x11::X11;

/// One button in the dock.
#[derive(Debug, Clone)]
pub struct Item {
    /// What the item represents: the desktop id for a pinned app, the window
    /// class for a running one.
    pub key: String,
    pub title: String,
    /// Present for a pinned entry, used when the app is not running.
    pub exec: Option<String>,
    /// Present when the app is running; the first window for compatibility.
    pub window: Option<Window>,
    /// Every open window belonging to this dock item.
    pub windows: Vec<Window>,
    /// Icon name from the desktop file, or the window class.
    pub icon: Option<String>,
    /// The desktop entry behind this item, when one was found. Used by the
    /// shared application context menu.
    pub desktop: Option<crate::desktop::DesktopEntry>,
    /// Whether this item is in the configured pinned list.
    pub pinned: bool,
    pub focused: bool,
}

impl Item {
    fn running(&self) -> bool {
        self.window.is_some()
    }
}

pub struct Dock {
    window: Window,
    /// Sizes and timings copied from the theme; refreshed on every tick.
    metrics: crate::theme::Metrics,
    animations: crate::theme::Animations,
    /// Which output this dock belongs to: its scale, its edge, its strut.
    output_index: usize,
    height_px: u16,
    icon_px: u16,
    scale: f64,
    items: Vec<Item>,
    /// Icon rectangles from the last paint, for hit testing.
    slots: Vec<Slot>,
    position: DockPosition,
    /// True when the bar draws this dock; no dock window is shown.
    integrated: bool,
    geometry: (i16, i16, u16, u16),
    focused_class: Option<String>,
    /// Item under the pointer, for the rounded hover pill.
    hover: Option<usize>,
    click_flash: Option<ClickFlash>,
    /// Kept across paints: the themed and `_NET_WM_ICON` rasters are the most
    /// expensive part of a dock repaint, and a focus change repaints the dock.
    icons: IconCache,
}

struct Slot {
    left: i32,
    top: i32,
    width: i32,
    height: i32,
    window: Window,
    exec: Option<String>,
}

/// A brief expanding accent pulse at the last dock click.
struct ClickFlash {
    point: (i32, i32),
    started: Instant,
}

impl Dock {
    /// A dock for one output, placed along that output's edge.
    pub fn new(wm: &mut Wm, output_index: usize) -> Result<Self> {
        let config = wm.config.dock.clone();
        let scale = output_scale(wm, output_index);
        let height_px = scaled(config.height, scale);
        let icon_px = scaled(config.icon_size, scale);

        let window = wm.x11.create_window(
            wm.x11.root,
            wm.x11.frame_depth(),
            wm.x11.frame_visual(),
            0,
            0,
            wm.x11.width,
            height_px,
            &CreateWindowAux::new()
                .background_pixel(0)
                .override_redirect(1)
                .event_mask(
                    EventMask::EXPOSURE
                        | EventMask::BUTTON_PRESS
                        | EventMask::BUTTON_RELEASE
                        | EventMask::POINTER_MOTION
                        | EventMask::LEAVE_WINDOW,
                ),
        )?;

        wm.x11.set_atoms(
            window,
            wm.x11.atoms.net_wm_window_type,
            &[wm.x11.atoms.net_wm_window_type_dock],
        )?;
        wm.x11
            .set_string(window, wm.x11.atoms.net_wm_name, "maverick dock")?;
        wm.x11
            .set_cardinals(window, wm.x11.atoms.maverick_dock, &[1])?;
        wm.x11.conn.map_window(window)?;

        let mut dock = Self {
            window,
            metrics: wm.theme.metrics,
            animations: wm.theme.animations,
            output_index,
            height_px,
            icon_px,
            scale,
            items: Vec::new(),
            slots: Vec::new(),
            position: config.position,
            integrated: wm.config.dock_on_bar_edge(),
            geometry: (0, 0, wm.x11.width, height_px),
            focused_class: None,
            hover: None,
            click_flash: None,
            icons: IconCache::new(),
        };

        dock.rebuild(&wm.config.dock, wm);
        dock.place(wm)?;
        dock.publish_strut(&wm.x11)?;
        dock.paint(wm)?;

        Ok(dock)
    }

    fn place(&mut self, wm: &Wm) -> Result<()> {
        let (ox, oy, ow, oh) = wm
            .outputs
            .get(self.output_index)
            .map(|output| (output.x, output.y, output.width, output.height))
            .unwrap_or((0, 0, wm.x11.width, wm.x11.height));

        let count = self.items.len() as u32;
        let icon = u32::from(self.icon_px);
        let gap = (self.metrics.dock.item_gap * self.scale).round().max(0.0) as u32;
        let padding = (self.metrics.dock.padding * self.scale).round().max(0.0) as u32;
        let content = if count == 0 {
            1
        } else {
            (count * icon + count.saturating_sub(1) * gap + padding * 2).max(1)
        };

        let (width, height, x, y) = match self.position {
            DockPosition::Bottom => {
                let width = content.min(u32::from(ow)).max(1) as u16;
                let height = if count == 0 { 1 } else { self.height_px };
                let x = ox + ((i32::from(ow) - i32::from(width)) / 2).max(0) as i16;
                let y =
                    i16::try_from(i32::from(oy) + i32::from(oh) - i32::from(height)).unwrap_or(0);
                (width, height, x, y)
            }
            DockPosition::Left => {
                let width = if count == 0 { 1 } else { self.height_px };
                let height = content.min(u32::from(oh)).max(1) as u16;
                let x = ox;
                let y = oy + ((i32::from(oh) - i32::from(height)) / 2).max(0) as i16;
                (width, height, x, y)
            }
            // `right` is `left` mirrored: the same centred column, hung off the
            // output's other edge.
            DockPosition::Right => {
                let width = if count == 0 { 1 } else { self.height_px };
                let height = content.min(u32::from(oh)).max(1) as u16;
                let x = i16::try_from(i32::from(ox) + i32::from(ow) - i32::from(width))
                    .unwrap_or(i16::MAX);
                let y = oy + ((i32::from(oh) - i32::from(height)) / 2).max(0) as i16;
                (width, height, x, y)
            }
            DockPosition::Top => (1, 1, ox, oy),
        };

        self.geometry = (x, y, width, height);
        self.hover = None;

        wm.x11.conn.configure_window(
            self.window,
            &ConfigureWindowAux::new()
                .x(i32::from(x))
                .y(i32::from(y))
                .width(u32::from(width))
                .height(u32::from(height)),
        )?;

        if count == 0 || self.integrated {
            let _ = wm.x11.conn.unmap_window(self.window);
        } else {
            let _ = wm.x11.conn.map_window(self.window);
        }

        Ok(())
    }

    fn publish_strut(&self, x11: &X11) -> Result<()> {
        let strut = if self.integrated {
            [0; 12]
        } else {
            strut_for(
                self.position,
                self.height_px,
                self.geometry,
                self.items.is_empty(),
            )
        };
        x11.set_cardinals(self.window, x11.atoms.net_wm_strut_partial, &strut)?;
        Ok(())
    }

    pub fn contains(&self, window: Window) -> bool {
        window == self.window
    }

    /// Show or move the rounded hover pill under the pointer.
    pub fn pointer_motion(&mut self, wm: &mut Wm, window: Window, x: i32, y: i32) -> Result<bool> {
        if window != self.window {
            return Ok(false);
        }
        let exact = self.slots.iter().position(|slot| {
            x >= slot.left
                && x < slot.left + slot.width
                && y >= slot.top
                && y < slot.top + slot.height
        });
        let hover = exact.or_else(|| {
            let vertical = self.position.is_vertical();
            let point = if vertical { y } else { x };
            self.slots
                .iter()
                .enumerate()
                .min_by_key(|(_, slot)| {
                    let start = if vertical { slot.top } else { slot.left };
                    let end = start + if vertical { slot.height } else { slot.width };
                    if point < start {
                        start - point
                    } else if point >= end {
                        point - end + 1
                    } else {
                        0
                    }
                })
                .map(|(index, _)| index)
        });

        let changed = if hover != self.hover {
            self.hover = hover;
            self.paint(wm)?;
            wm.x11.flush();
            true
        } else {
            false
        };
        Ok(changed)
    }

    pub fn pointer_leave(&mut self, wm: &mut Wm, window: Window) -> Result<bool> {
        if window != self.window {
            return Ok(false);
        }
        let changed = self.hover.take().is_some();

        if changed {
            self.paint(wm)?;
            wm.x11.flush();
        }
        Ok(changed)
    }

    pub fn expose(&mut self, wm: &mut Wm, window: Window) -> Result<bool> {
        if window == self.window {
            self.paint(wm)?;
            wm.x11.flush();
            return Ok(true);
        }
        Ok(false)
    }

    pub fn context_item(
        &self,
        x: i32,
        y: i32,
    ) -> Option<(crate::desktop::DesktopEntry, bool, Vec<Window>)> {
        let index = self.slots.iter().position(|slot| {
            x >= slot.left
                && x < slot.left + slot.width
                && y >= slot.top
                && y < slot.top + slot.height
        })?;
        let item = self.items.get(index)?;
        Some((item.desktop.clone()?, item.pinned, item.windows.clone()))
    }

    pub fn click_window(&mut self, _x11: &X11, window: Window, x: i32, y: i32) -> Option<Click> {
        if window == self.window {
            return self.click(x, y);
        }
        None
    }

    fn hover_rect(&self, index: usize) -> Option<(i32, i32, u16, u16)> {
        if index >= self.items.len() {
            return None;
        }

        let (_, _, width, height) = self.geometry;
        let icon = i32::from(self.icon_px);
        let gap = (self.metrics.dock.item_gap * self.scale).round() as i32;
        let count = self.items.len() as i32;
        let total = count * icon + (count - 1).max(0) * gap;
        let vertical = self.position.is_vertical();
        let along = if vertical {
            (i32::from(height) - total) / 2 + index as i32 * (icon + gap)
        } else {
            (i32::from(width) - total) / 2 + index as i32 * (icon + gap)
        };

        let pad = (self.metrics.dock.hover_padding * self.scale).round() as i32;
        let axis_length = i32::from(if vertical { height } else { width });
        let thickness = i32::from(if vertical { width } else { height });
        let cross = (thickness - pad * 2).max(1);
        let start = (along - pad).max(0);
        let end = (along + icon + pad).min(axis_length);
        let length = (end - start).max(1);

        if vertical {
            Some((pad.max(0), start, cross as u16, length as u16))
        } else {
            Some((start, pad.max(0), length as u16, cross as u16))
        }
    }

    /// Items the integrated bar module renders when the dock is on the top edge.
    pub fn items(&self) -> &[Item] {
        &self.items
    }

    /// Icons for the bar-integrated dock, at the bar's glyph size.
    pub fn bar_glyphs(
        &mut self,
        x11: &X11,
        theme: &crate::theme::Theme,
        text: &TextEngine,
        size: u16,
    ) -> Vec<(String, Raster)> {
        let mut out = Vec::with_capacity(self.items.len());
        for index in 0..self.items.len() {
            let item = self.items[index].clone();
            self.icons.set_rounding(theme);
            let raster = match self.item_icon(theme, x11, &item, size) {
                Some(raster) => raster,
                None => {
                    let initial = first_letter(&item.title);
                    self.icons.placeholder(size, theme, text, &initial)
                }
            };
            out.push((format!("dock-{index}"), raster));
        }
        out
    }

    /// Prefer the resolved desktop-file icon for known applications. Some apps
    /// publish a generic or stale `_NET_WM_ICON`; allowing that property to
    /// override a valid desktop icon makes one app appear with another app's
    /// icon after a dock rebuild. Unmatched windows still use their own icon
    /// first, then fall back to a themed icon by class.
    fn item_icon(
        &mut self,
        theme: &crate::theme::Theme,
        x11: &X11,
        item: &Item,
        size: u16,
    ) -> Option<Raster> {
        let themed = item
            .icon
            .as_deref()
            .and_then(|name| self.icons.themed(Some(theme), name, size));
        let window = item
            .window
            .and_then(|window| self.icons.window_icon(Some(theme), x11, window, size));

        if item.desktop.is_some() {
            themed.or(window)
        } else {
            window.or(themed)
        }
    }

    /// Thickness the dock reserves at the bottom edge, in device pixels.
    pub fn reserved_bottom(&self) -> u16 {
        if self.integrated || self.items.is_empty() || self.position != DockPosition::Bottom {
            0
        } else {
            self.height_px
        }
    }

    /// Thickness the dock reserves at the left edge, in device pixels.
    pub fn reserved_left(&self) -> u16 {
        if self.integrated || self.items.is_empty() || self.position != DockPosition::Left {
            0
        } else {
            self.height_px
        }
    }

    /// Thickness the dock reserves at the right edge, in device pixels.
    pub fn reserved_right(&self) -> u16 {
        if self.integrated || self.items.is_empty() || self.position != DockPosition::Right {
            0
        } else {
            self.height_px
        }
    }

    /// Everything the dock reserves, on whichever edge it sits on.
    ///
    /// Only one of the three is ever non-zero, but summing them means a caller
    /// that compares the total before and after a rebuild cannot forget an edge.
    pub fn reserved_total(&self) -> u16 {
        self.reserved_bottom() + self.reserved_left() + self.reserved_right()
    }

    /// Destroy the dock's window. Called when its output goes away.
    pub fn destroy(&mut self, x11: &X11) {
        let _ = x11.conn.destroy_window(self.window);
        x11.flush();
    }

    /// Which output this dock is on.
    pub fn output_index(&self) -> usize {
        self.output_index
    }

    pub fn position(&self) -> DockPosition {
        self.position
    }

    /// Point on the dock's outside edge for placing the close-window picker.
    pub fn outside_edge_anchor(&self, pointer: (i16, i16)) -> (i16, i16) {
        let (x, y, width, height) = self.geometry;
        match self.position {
            DockPosition::Top => (
                pointer.0,
                i16::try_from(i32::from(y) + i32::from(height)).unwrap_or(i16::MAX),
            ),
            DockPosition::Bottom => (pointer.0, y),
            DockPosition::Left => (
                i16::try_from(i32::from(x) + i32::from(width)).unwrap_or(i16::MAX),
                pointer.1,
            ),
            DockPosition::Right => (x, pointer.1),
        }
    }

    pub fn on_outputs_changed(&mut self, wm: &mut Wm) -> Result<()> {
        if self.output_index >= wm.outputs.len() {
            return Ok(());
        }

        self.scale = output_scale(wm, self.output_index);
        self.height_px = scaled(wm.config.dock.height, self.scale);
        self.icon_px = scaled(wm.config.dock.icon_size, self.scale);
        self.position = wm.config.dock.position;
        self.integrated = wm.config.dock_on_bar_edge();

        self.place(wm)?;
        self.publish_strut(&wm.x11)?;
        self.paint(wm)?;
        Ok(())
    }

    /// Recompute the item list from the pinned config and the running windows.
    pub fn rebuild(&mut self, config: &DockConfig, wm: &Wm) {
        let mut items: Vec<Item> = Vec::new();
        let mut claimed: HashSet<Window> = HashSet::new();
        let desktop_entries = crate::desktop::all();

        for query in &config.pinned {
            let entry = DockEntry::resolve_from(query, &desktop_entries);
            let key = entry.key();
            let desktop = desktop_entries
                .iter()
                .find(|desktop| desktop.id.eq_ignore_ascii_case(&entry.id))
                .cloned();
            let mut item = Item {
                key: key.clone(),
                title: entry.name.clone(),
                exec: Some(entry.exec.clone()),
                window: None,
                windows: Vec::new(),
                icon: Some(entry.icon.clone()),
                desktop,
                pinned: true,
                focused: false,
            };

            // A pinned app that is running takes the running window instead of
            // being drawn twice.
            for client in &wm.clients {
                if client.kind == Kind::Dock || client.kind == Kind::Desktop {
                    continue;
                }
                if !matches_entry(&entry, client) {
                    continue;
                }
                if item.window.is_none() {
                    item.window = Some(client.window);
                }
                item.windows.push(client.window);
                item.focused |= client.focused;
                claimed.insert(client.window);
            }

            items.push(item);
        }

        let mut running: Vec<&Client> = wm
            .clients
            .iter()
            .filter(|client| client.kind != Kind::Dock && client.kind != Kind::Desktop)
            .filter(|client| !claimed.contains(&client.window))
            .collect();
        running.sort_by_key(|client| client.window);

        // The same index serves running windows: their desktop files supply the
        // real icon instead of relying on the window class being an icon name.
        // A second window of the same application adds to the same item.
        let mut seen_running = std::collections::HashMap::<String, usize>::new();
        for client in running {
            let entry =
                crate::desktop::for_window(&desktop_entries, &client.class, &client.instance);
            tracing::debug!(
                window = client.window,
                title = %client.title,
                class = %client.class,
                instance = %client.instance,
                desktop = ?entry.map(|entry| entry.id.as_str()),
                "matched running window for dock"
            );
            let key = entry
                .map(|entry| entry.id.to_lowercase())
                .unwrap_or_else(|| client.class.to_lowercase());
            if let Some(&index) = seen_running.get(&key) {
                let item = &mut items[index];
                if item.window.is_none() {
                    item.window = Some(client.window);
                }
                item.windows.push(client.window);
                item.focused |= client.focused;
                continue;
            }
            seen_running.insert(key.clone(), items.len());

            let fallback_icon = if client.class.is_empty() {
                client.instance.clone()
            } else {
                client.class.clone()
            };

            items.push(Item {
                key,
                title: if !client.title.is_empty() {
                    client.title.clone()
                } else if let Some(entry) = entry {
                    entry.name.clone()
                } else {
                    client.class.clone()
                },
                exec: None,
                window: Some(client.window),
                windows: vec![client.window],
                icon: entry
                    .map(|entry| entry.icon.clone())
                    .filter(|icon| !icon.is_empty())
                    .or(Some(fallback_icon)),
                desktop: entry.cloned(),
                pinned: false,
                focused: client.focused,
            });
        }

        self.items = items;
        self.position = config.position;
        self.integrated = wm.config.dock_on_bar_edge();
        self.focused_class = self
            .items
            .iter()
            .find(|item| item.focused)
            .map(|item| item.key.clone());

        if let Err(err) = self.place(wm) {
            tracing::warn!(%err, "cannot place the dock");
        }
        if let Err(err) = self.publish_strut(&wm.x11) {
            tracing::warn!(%err, "cannot publish the dock strut");
        }
    }

    pub fn paint(&mut self, wm: &mut Wm) -> Result<()> {
        if self.items.is_empty() || self.integrated {
            self.slots.clear();
            self.hover = None;
            return Ok(());
        }

        let (_, _, width, height) = self.geometry;
        if width == 0 || height == 0 {
            return Ok(());
        }

        let mut canvas = Raster::new(width, height);
        self.slots.clear();

        let focused = wm
            .clients
            .iter()
            .find(|client| client.focused)
            .map(|client| client.window);

        let icon_px = i32::from(self.icon_px);
        let gap = (self.metrics.dock.item_gap * self.scale).round() as i32;
        let count = self.items.len() as i32;

        let total = count * icon_px + (count - 1).max(0) * gap;
        let vertical = self.position.is_vertical();
        let mut cursor = if vertical {
            (i32::from(height) - total) / 2
        } else {
            (i32::from(width) - total) / 2
        };
        let fixed = if vertical {
            (i32::from(width) - icon_px) / 2
        } else {
            (i32::from(height) - icon_px) / 2
        };

        if let Some(index) = self.hover
            && let Some((hx, hy, hw, hh)) = self.hover_rect(index)
        {
            if let Some(image) = wm
                .theme
                .has_asset("hover")
                .then(|| wm.theme.image("hover", hw, hh))
                .flatten()
            {
                blit(&mut canvas, &image, hx, hy, 1.0);
            } else {
                fill_squircle(
                    &mut canvas,
                    &wm.theme,
                    hx,
                    hy,
                    hw,
                    hh,
                    wm.theme.hover_background,
                );
            }
        }

        for index in 0..self.items.len() {
            let item = self.items[index].clone();

            self.icons.set_rounding(&wm.theme);
            let raster = match self.item_icon(&wm.theme, &wm.x11, &item, self.icon_px) {
                Some(raster) => raster,
                None => {
                    let initial = first_letter(&item.title);
                    self.icons
                        .placeholder(self.icon_px, &wm.theme, &wm.text, &initial)
                }
            };

            let (left, top) = if vertical {
                (fixed, cursor)
            } else {
                (cursor, fixed)
            };

            // Dim what is not running, so a pinned-but-closed app reads as a
            // launcher rather than an open window.
            let opacity = if item.running() { 1.0 } else { 0.7 };
            blit(&mut canvas, &raster, left, top, opacity);

            if item.running() {
                draw_window_indicators(
                    &mut canvas,
                    &wm.text,
                    left,
                    top,
                    icon_px,
                    item.windows.len(),
                    item.focused,
                    self.scale,
                    wm.theme.indicator,
                    wm.theme.indicator_inactive,
                    wm.theme.accent,
                    wm.theme.border,
                    wm.theme.bar_foreground,
                    wm.theme.metrics.dock,
                    &wm.theme,
                );
            }

            self.slots.push(Slot {
                left,
                top,
                width: icon_px,
                height: icon_px,
                window: item.window.unwrap_or(x11rb::NONE),
                exec: item.exec.clone(),
            });

            cursor += icon_px + gap;
        }

        let _ = focused;

        if let Some(flash) = self.click_flash.as_ref() {
            let progress = flash.started.elapsed().as_secs_f32()
                / self.animations.flash_duration().as_secs_f32();
            if progress < 1.0 {
                crate::theme::draw_click_flash(
                    &mut canvas,
                    flash.point,
                    self.scale,
                    progress,
                    wm.theme.accent,
                    &wm.theme.animations.flash,
                );
            }
        }

        wm.x11.put_rgba(
            self.window,
            wm.x11.frame_depth(),
            width,
            height,
            &canvas.data,
        )?;
        wm.x11.flush();

        Ok(())
    }

    /// A click inside the dock. Returns a command to spawn when a pinned entry
    /// that is not running was clicked.
    pub fn click(&mut self, x: i32, y: i32) -> Option<Click> {
        for slot in &self.slots {
            if x < slot.left
                || x >= slot.left + slot.width
                || y < slot.top
                || y >= slot.top + slot.height
            {
                continue;
            }

            self.click_flash = Some(ClickFlash {
                point: (x, y),
                started: Instant::now(),
            });

            if slot.window != x11rb::NONE {
                return Some(Click::Focus(slot.window));
            }

            if let Some(exec) = &slot.exec {
                return Some(Click::Spawn(exec.clone()));
            }
        }

        None
    }

    pub fn animation_active(&self) -> bool {
        self.click_flash
            .as_ref()
            .is_some_and(|flash| flash.started.elapsed() < self.animations.flash_duration())
    }

    /// Repaint while the pulse is running, and once more to clear it.
    ///
    /// `frame_due` is false when the loop is redrawing faster than the display;
    /// a pulse then keeps its remaining frames for the next one instead of
    /// uploading the whole dock again for every event that arrives.
    pub fn tick(&mut self, wm: &mut Wm, frame_due: bool) -> Result<()> {
        self.metrics = wm.theme.metrics;
        self.animations = wm.theme.animations;
        if self.animation_active() {
            if !frame_due {
                return Ok(());
            }
            return self.paint(wm);
        }
        if self.click_flash.take().is_some() {
            return self.paint(wm);
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
pub fn draw_window_indicators(
    canvas: &mut Raster,
    text: &TextEngine,
    left: i32,
    top: i32,
    icon: i32,
    count: usize,
    focused: bool,
    scale: f64,
    indicator: Rgba,
    inactive: Rgba,
    accent: Rgba,
    outline: Rgba,
    foreground: Rgba,
    m: crate::theme::Dock,
    theme: &crate::theme::Theme,
) {
    if count == 0 || icon <= 0 {
        return;
    }

    // Three windows still get three squircles. The plus means four or more,
    // with the exact total shown separately in the icon's upper-right corner.
    let (dots, plus) = indicator_layout(count, m.overflow);
    let markers = if plus { 3 } else { dots };
    // A 10% dot was visually a circle at HiDPI. A larger square gives the
    // Meego squircle corners room to read, matching the hover surface.
    let dot = ((f64::from(icon) * m.indicator_size).round() as i32).max(m.indicator_min as i32);
    let gap = (dot / 2).max(1);
    let colour = if focused { indicator } else { inactive };

    let edge = (2.0 * scale).round() as i32;
    let total_width = markers as i32 * dot + (markers.saturating_sub(1) as i32) * gap;
    let start_x = left + (icon - total_width) / 2;
    // Keep indicators centred left-to-right below each app image. On a
    // vertical dock, they sit in the gap before the next icon.
    let row_y = top + icon + edge / 2;
    let paint = if focused {
        &theme.paints.indicator
    } else {
        &theme.paints.indicator_inactive
    };
    for index in 0..dots {
        let x = start_x + index as i32 * (dot + gap);
        paint_squircle(
            canvas, theme, paint, x, row_y, dot as u16, dot as u16, colour,
        );
    }
    if plus {
        let centre_x = start_x + 2 * (dot + gap) + dot / 2;
        let centre_y = row_y + dot / 2;
        draw_plus(canvas, centre_x, centre_y, dot, colour, m.plus_divisor);
    }

    if count >= m.overflow {
        let label = count.min(99).to_string();
        let px = (m.badge_font_size * scale).max(m.badge_min_font_size) as f32;
        let (label_width, label_height) = text.measure(&label, px);
        let label_width = label_width.ceil() as i32;
        let label_height = label_height.ceil() as i32;
        let padding = (m.badge_padding * scale).round().max(1.0) as i32;
        let outline_width = (m.badge_outline * scale).round().max(1.0) as i32;
        let badge_size = label_width
            .max(label_height)
            .saturating_add(2 * (padding + outline_width));
        let badge_x = left + icon - badge_size / 2;
        // Anchor the badge on the icon's top-right corner. It intentionally
        // straddles the icon edge, like a notification badge, and may overlap
        // the dock hover pill without pushing the running-window markers.
        let badge_y = top - badge_size / 2;
        paint_squircle(
            canvas,
            theme,
            &theme.paints.placeholder,
            badge_x,
            badge_y,
            badge_size as u16,
            badge_size as u16,
            outline,
        );
        let inner_size = badge_size - 2 * outline_width;
        paint_squircle(
            canvas,
            theme,
            &theme.paints.today,
            badge_x + outline_width,
            badge_y + outline_width,
            inner_size as u16,
            inner_size as u16,
            accent,
        );
        let text_x = badge_x + (badge_size - label_width) / 2;
        let badge_baseline =
            text.baseline_for(&label, badge_y as f32 + badge_size as f32 / 2.0, px);
        text.draw(
            canvas,
            &label,
            text_x as f32,
            badge_baseline,
            px,
            foreground,
        );
    }
}

/// Fill a squircle with a theme paint, falling back to a flat colour.
#[allow(clippy::too_many_arguments)]
fn paint_squircle(
    canvas: &mut Raster,
    theme: &crate::theme::Theme,
    paint: &crate::theme::Paint,
    x: i32,
    y: i32,
    width: u16,
    height: u16,
    fallback: Rgba,
) {
    if width == 0 || height == 0 {
        return;
    }
    let bounds = (x as f32, y as f32, f32::from(width), f32::from(height));
    match crate::theme::squircle_rect(bounds.0, bounds.1, bounds.2, bounds.3, theme.roundness()) {
        Some(path) => theme.paint_path(canvas, bounds, &path, paint, fallback, 1.0),
        None => theme.paint_rect(
            canvas, bounds.0, bounds.1, bounds.2, bounds.3, paint, fallback, 1.0,
        ),
    }
}

fn indicator_layout(count: usize, overflow: usize) -> (usize, bool) {
    if count >= overflow {
        (2, true)
    } else {
        (count.min(3), false)
    }
}

fn draw_plus(
    canvas: &mut Raster,
    centre_x: i32,
    centre_y: i32,
    size: i32,
    colour: Rgba,
    divisor: f64,
) {
    let size = size.max(2);
    let stroke = (size as f64 / divisor).max(1.0) as u16;
    let length = size as u16;
    fill_rounded_rect(
        canvas,
        centre_x - size / 2,
        centre_y - i32::from(stroke) / 2,
        length,
        stroke,
        f32::from(stroke) / 2.0,
        colour,
    );
    fill_rounded_rect(
        canvas,
        centre_x - i32::from(stroke) / 2,
        centre_y - size / 2,
        stroke,
        length,
        f32::from(stroke) / 2.0,
        colour,
    );
}

fn fill_squircle(
    canvas: &mut Raster,
    theme: &crate::theme::Theme,
    x: i32,
    y: i32,
    width: u16,
    height: u16,
    colour: Rgba,
) {
    if width == 0 || height == 0 {
        return;
    }
    let Some(path) = crate::theme::squircle_rect(
        x as f32,
        y as f32,
        f32::from(width),
        f32::from(height),
        theme.roundness(),
    ) else {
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
    pixmap.fill_path(
        &path,
        &paint,
        tiny_skia::FillRule::Winding,
        tiny_skia::Transform::identity(),
        None,
    );
}

fn fill_rounded_rect(
    canvas: &mut Raster,
    x: i32,
    y: i32,
    width: u16,
    height: u16,
    radius: f32,
    colour: Rgba,
) {
    if width == 0 || height == 0 {
        return;
    }
    let Some(path) = crate::theme::rounded_rect(
        x as f32,
        y as f32,
        f32::from(width),
        f32::from(height),
        radius,
    ) else {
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
    pixmap.fill_path(
        &path,
        &paint,
        tiny_skia::FillRule::Winding,
        tiny_skia::Transform::identity(),
        None,
    );
}

#[derive(Debug, Clone)]
pub enum Click {
    Focus(Window),
    Spawn(String),
}

/// Scale of one output, or of the desktop when the table is empty.
fn output_scale(wm: &Wm, output_index: usize) -> f64 {
    wm.outputs
        .get(output_index)
        .map_or(1.0, |output| output.scale)
}

/// `_NET_WM_STRUT_PARTIAL` for a dock on `position`.
///
/// The twelve values are, in order: the thickness reserved on the left, right,
/// top and bottom edges, then the start and end of each reserved edge's extent
/// along that edge. A dock that is drawn inside the bar, or that has no items,
/// reserves nothing at all — which is what makes an empty dock disappear rather
/// than leave a strip of dead space.
///
/// Kept as a free function taking plain numbers so the field order can be
/// tested without a display.
fn strut_for(
    position: DockPosition,
    height_px: u16,
    geometry: (i16, i16, u16, u16),
    empty: bool,
) -> [u32; 12] {
    let (x, y, width, height) = geometry;

    if empty || position == DockPosition::Top {
        return [0; 12];
    }

    let thickness = u32::from(height_px);
    let x0 = u32::from(x.max(0) as u16);
    let x1 = x0 + u32::from(width);
    let y0 = u32::from(y.max(0) as u16);
    let y1 = y0 + u32::from(height);

    match position {
        DockPosition::Bottom => [0, 0, 0, thickness, 0, 0, 0, 0, 0, 0, x0, x1],
        DockPosition::Left => [thickness, 0, 0, 0, y0, y1, 0, 0, 0, 0, 0, 0],
        DockPosition::Right => [0, thickness, 0, 0, 0, 0, y0, y1, 0, 0, 0, 0],
        DockPosition::Top => [0; 12],
    }
}

fn scaled(logical: u16, scale: f64) -> u16 {
    ((f64::from(logical) * scale).round() as u16).max(1)
}

fn first_letter(value: &str) -> String {
    value
        .chars()
        .find(|ch| ch.is_alphanumeric())
        .map(|ch| ch.to_uppercase().to_string())
        .unwrap_or_else(|| "?".to_string())
}

/// Whether a running window belongs to a pinned entry.
fn matches_entry(entry: &DockEntry, client: &Client) -> bool {
    matches_identity(entry, &client.class, &client.instance)
}

fn matches_identity(entry: &DockEntry, class: &str, instance: &str) -> bool {
    let class = class.to_lowercase();
    let instance = instance.to_lowercase();

    if let Some(wm_class) = &entry.wm_class
        && !wm_class.is_empty()
        && class == wm_class.to_lowercase()
    {
        return true;
    }

    let id = entry.id.to_lowercase();
    let base = id.strip_suffix("-am").unwrap_or(&id);
    let executable = Path::new(&entry.executable)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(&entry.executable)
        .to_lowercase();
    let icon = Path::new(&entry.icon)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(&entry.icon)
        .to_lowercase();
    let key = entry.key();
    let identities = [key.as_str(), base, executable.as_str(), icon.as_str()];

    if !class.is_empty() && identities.contains(&class.as_str()) {
        return true;
    }
    if !instance.is_empty() && identities.contains(&instance.as_str()) {
        return true;
    }

    // Reverse-DNS instances (`io.github...cpu-x`) end with the desktop id.
    !instance.is_empty()
        && !base.is_empty()
        && (instance == base || instance.ends_with(&format!(".{base}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_windows_keep_three_squircles_and_four_plus_use_two_and_a_plus() {
        assert_eq!(indicator_layout(1, 4), (1, false));
        assert_eq!(indicator_layout(2, 4), (2, false));
        assert_eq!(indicator_layout(3, 4), (3, false));
        assert_eq!(indicator_layout(4, 4), (2, true));
        assert_eq!(indicator_layout(12, 4), (2, true));
    }

    #[test]
    fn initial_of_a_name_skips_leading_punctuation() {
        assert_eq!(first_letter("Thunar"), "T");
        assert_eq!(first_letter("_gnome-terminal"), "G");
        assert_eq!(first_letter(""), "?");
    }

    #[test]
    fn a_pinned_desktop_file_without_startupwmclass_matches_its_window() {
        let entry = DockEntry {
            id: "cpu-x-AM".into(),
            name: "CPU-X".into(),
            exec: "/home/user/.local/bin/cpu-x".into(),
            executable: "/home/user/.local/bin/cpu-x".into(),
            icon: "/home/user/apps/cpu-x/icons/cpu-x".into(),
            wm_class: None,
        };

        assert!(matches_identity(
            &entry,
            "Cpu-x",
            "io.github.thetumultuousunicornofdarkness.cpu-x"
        ));
        assert!(matches_identity(&entry, "cpu-x", "cpu-x"));
        assert!(!matches_identity(&entry, "firefox", "Navigator"));
    }
    #[test]
    fn a_dock_height_scales_with_the_output() {
        assert_eq!(scaled(52, 1.0), 52);
        assert_eq!(scaled(52, 1.5), 78);
        assert_eq!(scaled(52, 2.0), 104);
        assert_eq!(scaled(0, 2.0), 1);
    }

    /// A right dock reserves the right edge, and only the right edge.
    ///
    /// `_NET_WM_STRUT_PARTIAL` is a positional array, so a wrong index is not a
    /// compile error: it silently reserves space on another edge, and the
    /// symptom is windows stopping short of nothing.
    #[test]
    fn a_right_dock_reserves_the_right_edge_over_the_rows_it_spans() {
        let strut = strut_for(DockPosition::Right, 64, (1856, 100, 64, 300), false);

        assert_eq!(strut[0], 0, "left thickness");
        assert_eq!(strut[1], 64, "right thickness");
        assert_eq!(strut[2], 0, "top thickness");
        assert_eq!(strut[3], 0, "bottom thickness");
        assert_eq!(strut[6], 100, "right_start_y");
        assert_eq!(strut[7], 400, "right_end_y");
    }

    /// Left and right are mirror images: same shape, opposite edge.
    #[test]
    fn left_and_right_reserve_mirrored_edges() {
        let left = strut_for(DockPosition::Left, 64, (0, 100, 64, 300), false);
        let right = strut_for(DockPosition::Right, 64, (1856, 100, 64, 300), false);

        assert_eq!((left[0], left[1]), (64, 0));
        assert_eq!((right[0], right[1]), (0, 64));

        // Both span the same rows, but in the other side's slot pair.
        assert_eq!((left[4], left[5]), (100, 400));
        assert_eq!((right[6], right[7]), (100, 400));
    }

    #[test]
    fn a_bottom_dock_reserves_the_bottom_edge_over_the_columns_it_spans() {
        let strut = strut_for(DockPosition::Bottom, 64, (200, 736, 400, 64), false);

        assert_eq!((strut[0], strut[1], strut[2], strut[3]), (0, 0, 0, 64));
        assert_eq!((strut[10], strut[11]), (200, 600));
    }

    /// An empty dock, or one drawn by the bar, reserves nothing. Otherwise an
    /// empty dock would keep a strip of the work area unusable.
    #[test]
    fn an_empty_or_integrated_dock_reserves_nothing() {
        for position in [
            DockPosition::Bottom,
            DockPosition::Left,
            DockPosition::Right,
        ] {
            assert_eq!(
                strut_for(position, 64, (0, 0, 64, 64), true),
                [0; 12],
                "{position:?} with no items"
            );
        }

        assert_eq!(
            strut_for(DockPosition::Top, 64, (0, 0, 64, 64), false),
            [0; 12],
            "a top dock is drawn by the bar, which publishes its own strut"
        );
    }

    /// A dock on the far edge of an output whose origin is not zero.
    #[test]
    fn a_right_dock_on_a_second_output_uses_absolute_coordinates() {
        // The second output starts at x = 1920 and is 2560 wide, so a 64 pixel
        // dock sits at 1920 + 2560 - 64.
        let strut = strut_for(DockPosition::Right, 64, (4416, 0, 64, 1440), false);

        assert_eq!(strut[1], 64);
        assert_eq!((strut[6], strut[7]), (0, 1440));
    }
}
