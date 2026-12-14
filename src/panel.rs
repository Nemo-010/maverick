//! Control panels that hang off the bar.
//!
//! A panel is a small window with a title and a list of rows. A row is either a
//! slider (an output's volume, an application's volume) or a plain row that
//! reports state and can be clicked (a network interface, a Bluetooth switch).
//!
//! One type serves every module that needs this shape, so the sound panel and
//! the network panel cannot drift apart in spacing, hit testing or the way they
//! answer a click. Everything about how they look — sizes, colours, the slider
//! track and knob — comes from the theme.

use anyhow::Result;
use x11rb::protocol::xproto::{
    ConfigureWindowAux, ConnectionExt as _, CreateWindowAux, EventMask, Window,
};

use crate::text::TextEngine;
use crate::theme::{Raster, Theme};
use crate::x11::X11;

/// What a row does when it is clicked.
///
/// Not every variant is produced by the two panels that exist today; a mute
/// switch and a device connect are part of the shape a panel has, and the
/// Bluetooth device list uses `ToggleDevice`.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PanelAction {
    /// Set a slider to an absolute percentage.
    SetVolume { target: PanelTarget, volume: u8 },
    /// Mute or unmute.
    ToggleMute { target: PanelTarget },
    /// Make this output the default.
    SetDefault { name: String },
    /// Connect or disconnect a Bluetooth device.
    ToggleDevice { address: String },
    /// A device-level action the module handles itself.
    Command(String),
}

/// Which object a slider or a mute acts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PanelTarget {
    /// An output, by the backend's index.
    Sink(u32),
    /// One application's stream.
    Stream(u32),
    /// The default output.
    Default,
}

/// What one row shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelRow {
    /// Text on the left.
    pub label: String,
    /// Text on the right, usually a value. Empty for a plain row.
    pub value: String,
    /// `Some` makes the row a slider at this percentage; `None` makes it a
    /// clickable row.
    pub slider: Option<u8>,
    /// Whether the row's control is switched off, drawn dimmed.
    pub off: bool,
    /// Marks the row as the current default or the selected entry.
    pub selected: bool,
    /// The action a click on the row (or its slider) produces.
    pub action: Option<PanelAction>,
    /// Drawn as a gap rather than a row.
    pub separator: bool,
    /// Drawn as a section heading: the label in the heading font, with a rule
    /// filling the rest of the width. This is what separates "Outputs" from
    /// "Applications" so the two lists cannot be read as one.
    pub heading: bool,
    /// An icon name to draw before the label, e.g. the application's own icon.
    /// Resolved by the panel exactly as the launcher resolves one: the name the
    /// application publishes, then the desktop entry's, then an initial tile.
    pub icon: Option<String>,
}

impl PanelRow {
    /// A plain row that reports state.
    pub fn row(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            slider: None,
            off: false,
            selected: false,
            action: None,
            separator: false,
            heading: false,
            icon: None,
        }
    }

    /// A slider row.
    pub fn slider(label: impl Into<String>, volume: u8, action: PanelAction) -> Self {
        Self {
            label: label.into(),
            value: format!("{volume}%"),
            slider: Some(volume),
            off: false,
            selected: false,
            action: Some(action),
            separator: false,
            heading: false,
            icon: None,
        }
    }

    /// A gap between groups.
    pub fn separator() -> Self {
        Self {
            label: String::new(),
            value: String::new(),
            slider: None,
            off: false,
            selected: false,
            action: None,
            separator: true,
            heading: false,
            icon: None,
        }
    }

    /// A section heading: "Outputs", "Applications", "Interfaces".
    ///
    /// It carries its own space above, so a heading is the whole separation
    /// between one group and the next.
    pub fn heading(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: String::new(),
            slider: None,
            off: false,
            selected: false,
            action: None,
            separator: false,
            heading: true,
            icon: None,
        }
    }

    pub fn with_off(mut self, off: bool) -> Self {
        self.off = off;
        self
    }

    pub fn with_selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub fn with_action(mut self, action: PanelAction) -> Self {
        self.action = Some(action);
        self
    }

    /// Draw an icon before the label.
    pub fn with_icon(mut self, icon: impl Into<String>) -> Self {
        self.icon = Some(icon.into());
        self
    }
}

/// What a press on the panel landed on.
///
/// The three cases are different on purpose: a heading must not dismiss the
/// panel, because a heading is part of it, while a click on the background
/// around the rows must.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PanelPress {
    /// A slider row, already moved to the pointer.
    Slider(PanelAction),
    /// A row that runs an action.
    Action(PanelAction),
    /// A row with nothing to do: a heading or a separator.
    Inert,
    /// The panel's own background, outside every row.
    Background,
}

/// A row's position in device pixels, for hit testing.
#[derive(Debug, Clone, Copy)]
struct Slot {
    top: i32,
    height: i32,
    /// Where the slider track starts and how wide it is, when the row has one.
    track: Option<(i32, i32)>,
}

/// An open panel.
pub struct Panel {
    window: Window,
    pub title: String,
    /// A short right-aligned note in the header, e.g. the audio backend. Drawn
    /// in the muted colour so it reads as a detail rather than a second title.
    pub subtitle: String,
    rows: Vec<PanelRow>,
    geometry: (i16, i16, u16, u16),
    scale: f64,
    radius: u16,
    slots: Vec<Slot>,
    /// The row whose slider is being dragged.
    drag: Option<usize>,
    /// The row under the pointer, for the highlight.
    hover: Option<usize>,
    last_uploaded: Option<Raster>,
    dirty: bool,
    /// A stable name, so the bar can tell one panel from another.
    pub kind: &'static str,
    /// The loudest a slider may ask for, as a percentage.
    max_volume: u8,
    /// Application icons, looked up the way the launcher looks them up: by the
    /// icon name the application publishes, then the desktop entry for it, then
    /// the initial-letter tile. Kept between paints so a repaint does not
    /// rescan the icon theme.
    icons: crate::icons::IconCache,
    /// What each row's label actually said on the last draw, ellipsis included.
    /// Kept so a test (and the visual dump) can tell a label that fits from one
    /// that was shortened, which is not visible from the row itself.
    labels: Vec<String>,
}

impl Panel {
    /// Create and map a panel anchored under the bar.
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        x11: &X11,
        theme: &Theme,
        text: &TextEngine,
        kind: &'static str,
        title: impl Into<String>,
        rows: Vec<PanelRow>,
        anchor: (i16, i16),
        scale: f64,
        radius: u16,
        ceiling: u8,
    ) -> Result<Self> {
        let metrics = theme.metrics.panel;
        let (width, height) = measure(&metrics, &rows, scale);
        let max_x = (i32::from(x11.width) - i32::from(width)).max(0);
        let x = (i32::from(anchor.0) - i32::from(width) / 2).clamp(0, max_x);
        let mut y = i32::from(anchor.1);
        if y + i32::from(height) > i32::from(x11.height) {
            y = (i32::from(anchor.1) - i32::from(height)).max(0);
        }

        let window = x11.create_window(
            x11.root,
            x11.frame_depth(),
            x11.frame_visual(),
            x as i16,
            y as i16,
            width,
            height,
            &CreateWindowAux::new()
                .background_pixel(0)
                .override_redirect(1)
                .backing_store(x11rb::protocol::xproto::BackingStore::ALWAYS)
                .event_mask(
                    EventMask::EXPOSURE
                        | EventMask::BUTTON_PRESS
                        | EventMask::BUTTON_RELEASE
                        | EventMask::POINTER_MOTION
                        | EventMask::LEAVE_WINDOW,
                ),
        )?;
        x11.set_string(window, x11.atoms.net_wm_name, &format!("maverick {kind}"))?;
        x11.conn.map_window(window)?;
        if let Err(err) = maverick_ui::shape::squircle_window(
            &x11.conn,
            window,
            width,
            height,
            maverick_ui::shape::Corners::top_square_bottom(radius),
            theme.roundness(),
        ) {
            tracing::warn!(%err, "cannot shape the panel");
        }
        x11.flush();

        // The title is drawn into the header, but measuring uses the rows only.
        let _ = text;

        Ok(Self {
            window,
            title: title.into(),
            subtitle: String::new(),
            rows,
            geometry: (x as i16, y as i16, width, height),
            scale,
            radius,
            slots: Vec::new(),
            drag: None,
            hover: None,
            last_uploaded: None,
            dirty: true,
            kind,
            max_volume: ceiling.clamp(1, 150),
            icons: crate::icons::IconCache::new(),
            labels: Vec::new(),
        })
    }

    pub fn contains(&self, window: Window) -> bool {
        window == self.window
    }

    pub fn window(&self) -> Window {
        self.window
    }

    /// Replace the rows, e.g. after the volume changed underneath us.
    ///
    /// The window is resized only when the row count changed, so a volume update
    /// does not flicker the panel.
    pub fn set_rows(&mut self, rows: Vec<PanelRow>) {
        if self.rows == rows {
            return;
        }
        self.rows = rows;
        self.dirty = true;
    }

    /// Track the pointer for the hover highlight. Returns true when it moved.
    ///
    /// Only rows that respond to a click take the highlight: a hover wash over a
    /// section heading would promise an action that does not exist.
    pub fn pointer_motion(&mut self, _x: i32, y: i32) -> bool {
        if self.drag.is_some() {
            return false;
        }
        let hover = self.row_at(y).filter(|index| self.actionable(*index));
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

    /// A press starts a slider drag, or acts on a plain row.
    pub fn press(&mut self, x: i32, y: i32) -> PanelPress {
        let Some(index) = self.row_at(y) else {
            return PanelPress::Background;
        };
        let Some(row) = self.rows.get(index) else {
            return PanelPress::Background;
        };
        if row.slider.is_none() {
            return match row.action.clone() {
                Some(action) => PanelPress::Action(action),
                None => PanelPress::Inert,
            };
        }
        // The volume is computed before the drag starts: a row whose track has
        // no width yet has no position to map, and it must not leave the panel
        // waiting for a release.
        let Some(volume) = self.volume_at(index, x) else {
            return PanelPress::Inert;
        };
        self.drag = Some(index);
        let off = row.off;
        if let Some(row) = self.rows.get_mut(index) {
            row.slider = Some(volume);
            // A muted row keeps reading "muted": changing its volume is not
            // the same as unmuting it.
            row.value = if off {
                "muted".to_string()
            } else {
                format!("{volume}%")
            };
            self.dirty = true;
        }
        match self.action_for(index, volume) {
            Some(action) => PanelPress::Slider(action),
            None => PanelPress::Inert,
        }
    }

    /// Whether a row responds to a click or to the pointer at all.
    fn actionable(&self, index: usize) -> bool {
        self.rows
            .get(index)
            .is_some_and(|row| row.slider.is_some() || row.action.is_some())
    }

    /// Whether a point is over a slider row.
    pub fn over_slider(&self, _x: i32, y: i32) -> bool {
        self.row_at(y)
            .and_then(|index| self.rows.get(index))
            .is_some_and(|row| row.slider.is_some())
    }

    /// A motion during a drag moves the slider.
    ///
    /// The row's value is updated here, before the backend is told, so the knob
    /// follows the pointer at pointer speed instead of waiting for a round trip
    /// through the sound server. The monitor's next published state replaces it
    /// with the authoritative value.
    pub fn drag_to(&mut self, x: i32) -> Option<PanelAction> {
        let index = self.drag?;
        let volume = self.volume_at(index, x)?;
        if let Some(row) = self.rows.get_mut(index) {
            row.slider = Some(volume);
            row.value = if row.off {
                "muted".to_string()
            } else {
                format!("{volume}%")
            };
            self.dirty = true;
        }
        self.action_for(index, volume)
    }

    /// Release ends a drag. Returns true when a drag was in progress, so the
    /// caller knows the release belonged to the panel.
    pub fn release(&mut self) -> bool {
        self.drag.take().is_some()
    }

    /// The volume a slider position means.
    fn volume_at(&self, index: usize, x: i32) -> Option<u8> {
        let slot = self.slots.get(index)?;
        let (start, width) = slot.track?;
        if width <= 0 {
            return None;
        }
        let fraction = ((x - start) as f64 / f64::from(width)).clamp(0.0, 1.0);
        Some((fraction * f64::from(self.max_volume)).round() as u8)
    }

    /// The action that sets `index` to `volume`.
    fn action_for(&self, index: usize, volume: u8) -> Option<PanelAction> {
        let row = self.rows.get(index)?;
        Some(PanelAction::SetVolume {
            target: target_of(row),
            volume,
        })
    }

    /// The row index under a y coordinate.
    fn row_at(&self, y: i32) -> Option<usize> {
        self.slots
            .iter()
            .position(|slot| y >= slot.top && y < slot.top + slot.height)
    }

    pub fn close(&mut self, x11: &X11) {
        let _ = x11.conn.destroy_window(self.window);
        x11.flush();
    }

    /// Re-upload the pixels the panel already had, for an Expose.
    #[allow(dead_code)]
    pub fn expose(&self, x11: &X11) -> Result<bool> {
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

    /// Render and upload. Returns the raster that was sent.
    pub fn paint(&mut self, x11: &X11, theme: &mut Theme, text: &TextEngine) -> Result<()> {
        // A theme reload can change the panel's own metrics while it is open, so
        // the window is resized to what the rows now need before drawing.
        self.sync_geometry(x11, theme);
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

    /// Resize the panel to what its rows need under the current theme.
    ///
    /// Called before drawing, so a theme that changes `[metrics.panel]` while a
    /// panel is open is followed instead of clipping. The damage baseline is
    /// dropped because the window's contents are gone once it changes size.
    pub fn sync_geometry(&mut self, x11: &X11, theme: &Theme) {
        let metrics = theme.metrics.panel;
        let (width, height) = measure(&metrics, &self.rows, self.scale);
        let (x, y, old_width, old_height) = self.geometry;
        if (width, height) == (old_width, old_height) {
            return;
        }
        // Keep the anchor: the panel hangs under the bar, so it grows downward
        // until it would leave the output, then upward.
        let max_y = (i32::from(x11.height) - i32::from(height)).max(0);
        let y = i32::from(y).clamp(0, max_y) as i16;
        self.geometry = (x, y, width, height);
        self.last_uploaded = None;
        self.dirty = true;
        let _ = x11.conn.configure_window(
            self.window,
            &ConfigureWindowAux::new()
                .x(i32::from(x))
                .y(i32::from(y))
                .width(u32::from(width))
                .height(u32::from(height)),
        );
        if let Err(err) = maverick_ui::shape::squircle_window(
            &x11.conn,
            self.window,
            width,
            height,
            maverick_ui::shape::Corners::top_square_bottom(self.radius),
            theme.roundness(),
        ) {
            tracing::debug!(%err, "cannot reshape the panel after a resize");
        }
    }

    /// Render the panel into a raster.
    pub fn draw(&mut self, theme: &mut Theme, text: &TextEngine) -> Raster {
        let metrics = theme.metrics.panel;
        let (_, _, width, height) = self.geometry;
        let menu_paint = theme.paints.menu.clone();
        let menu_fallback = theme.menu_background;
        let mut canvas = theme.surface(&menu_paint, width, height, menu_fallback);

        let padding = (metrics.padding * self.scale) as i32;
        let header = (metrics.header_height * self.scale) as i32;
        let row_height = (metrics.row_height * self.scale) as i32;
        let separator = (metrics.separator_height * self.scale) as i32;
        let heading_height = (metrics.heading_height * self.scale) as i32;
        let heading_px = (metrics.heading_font_size * self.scale) as f32;
        let heading_gap = (metrics.heading_gap * self.scale) as i32;
        let title_px = (metrics.title_font_size * self.scale) as f32;
        let label_px = (metrics.label_font_size * self.scale) as f32;
        let value_px = (metrics.value_font_size * self.scale) as f32;
        let value_width = (metrics.value_width * self.scale) as i32;
        let slider_height = (metrics.slider_height * self.scale).max(1.0) as u16;
        let knob = (metrics.knob_radius * self.scale).max(1.0) as f32;
        let baseline_fraction = theme.metrics.text_baseline as f32;
        let roundness = theme.roundness();

        // One label column for the whole panel, so the sliders line up and a
        // slider label is ellipsised instead of running over the track. It is
        // the widest of those labels, capped by `label_share` and by the room
        // the shortest usable track and the value column need.
        //
        // Only slider rows take part: a row with no track has nothing to align
        // with and nothing to collide with, so clipping it to this column was
        // what turned an interface name into "enp37…".
        let content = (i32::from(width) - 2 * padding).max(1);
        let gap = (metrics.label_gap * self.scale) as i32;
        // The icon box is measured once. A row only pays for it when it draws
        // an icon, so a list without icons is not indented for nothing.
        let icon = if self.rows.iter().any(|row| row.icon.is_some()) {
            (metrics.icon_size * self.scale).round().max(1.0) as i32
        } else {
            0
        };
        let icon_gap = if icon > 0 {
            (metrics.icon_gap * self.scale).round() as i32
        } else {
            0
        };
        let icon_inset = icon + icon_gap;
        let min_track = (metrics.min_track * self.scale) as i32;
        let share_cap = (content as f64 * metrics.label_share) as i32;
        let room_cap = (content - icon_inset - gap - min_track - value_width).max(1);
        let label_column = self
            .rows
            .iter()
            .filter(|row| !row.separator && !row.heading && row.slider.is_some())
            .map(|row| icon_inset + text.measure(&row.label, label_px).0.ceil() as i32)
            .max()
            .unwrap_or(1)
            .min(share_cap.min(room_cap))
            .max(1);
        let track_start = padding + label_column + gap;
        let track_end = i32::from(width) - padding - value_width;
        // The knob is a circle centred on the fill position, so the track is
        // inset by its radius at both ends: that is what stops the knob from
        // sitting on top of the value text at 100%.
        let track_left = track_start + knob as i32;
        let track_right = track_end - knob as i32;
        let track_width = (track_right - track_left).max(1);

        // Title, with an optional note on the far right. The note is a detail
        // ("which backend"), so it is muted and smaller than the title.
        text.draw_bold(
            &mut canvas,
            &self.title,
            padding as f32,
            header as f32 / 2.0 + title_px * baseline_fraction,
            title_px,
            theme.menu_foreground,
        );
        if !self.subtitle.is_empty() {
            let note_px = title_px * 0.85;
            let (note_w, _) = text.measure(&self.subtitle, note_px);
            text.draw(
                &mut canvas,
                &self.subtitle,
                (i32::from(width) - padding - note_w.round() as i32) as f32,
                header as f32 / 2.0 + note_px * baseline_fraction,
                note_px,
                theme.menu_foreground_quiet,
            );
        }
        crate::theme::fill_rect_opacity(
            &mut canvas,
            0,
            header - self.scale.round().max(1.0) as i32,
            width,
            self.scale.round().max(1.0) as u16,
            theme.divider,
            1.0,
        );

        self.slots.clear();
        self.labels.clear();
        let mut top = header + (metrics.vertical_padding * self.scale) as i32;
        for (index, row) in self.rows.iter().enumerate() {
            let row_h = if row.separator {
                separator
            } else if row.heading {
                heading_height
            } else {
                row_height
            };

            // A section heading: a small label with a rule filling the rest of
            // the width. The rule is the separation, so no extra gap is needed
            // and the two lists can never read as one.
            if row.heading {
                // The label sits in the lower part of the row and a hairline
                // runs from it to the far padding, at the label's own height.
                // That trailing rule is the separation: a gap alone let the two
                // lists read as one.
                let baseline = top as f32 + row_h as f32 - heading_px * 0.9;
                let label_width = text.measure(&row.label, heading_px).0.round() as i32;
                text.draw_bold(
                    &mut canvas,
                    &row.label,
                    padding as f32,
                    baseline,
                    heading_px,
                    theme.menu_foreground_dim,
                );
                // The rule starts after the label so it does not underline the
                // text, and runs to the far padding.
                let rule_start = padding + label_width + heading_gap;
                let rule_end = i32::from(width) - padding;
                let rule_y = baseline.round() as i32 - (heading_px * 0.35) as i32;
                // One logical pixel, so the rule is as thick at 2x as at 1x.
                let rule_thickness = self.scale.round().max(1.0) as u16;
                if rule_end > rule_start {
                    crate::theme::fill_rect_opacity(
                        &mut canvas,
                        rule_start,
                        rule_y,
                        (rule_end - rule_start).max(1) as u16,
                        rule_thickness,
                        theme.divider,
                        1.0,
                    );
                }
                self.slots.push(Slot {
                    top,
                    height: row_h,
                    track: None,
                });
                self.labels.push(row.label.clone());
                top += row_h;
                continue;
            }

            if row.separator {
                self.slots.push(Slot {
                    top,
                    height: row_h,
                    track: None,
                });
                self.labels.push(String::new());
                top += row_h;
                continue;
            }

            // Highlight behind the hovered or selected row. A selected row is
            // the current default or the active device, so it gets the
            // selection colour at low opacity: a full-strength fill across a
            // row reads as a button, not as "this is the one in use".
            if self.hover == Some(index) || row.selected {
                let (paint, fallback, opacity) = if self.hover == Some(index) {
                    (theme.paints.hover.clone(), theme.hover_background, 1.0)
                } else {
                    (theme.paints.selection.clone(), theme.selection, 0.16)
                };
                let inset = (metrics.row_inset * self.scale) as i32;
                let bounds = (
                    inset as f32,
                    top as f32,
                    (i32::from(width) - 2 * inset).max(1) as f32,
                    row_h as f32,
                );
                // `squircle_surface` keeps the edges straight and rounds only
                // the corners; `squircle_rect` is a full superellipse, which on
                // a wide row is an ellipse. Rows are pills, not ovals.
                let radius = (row_h as f32 * theme.radius_selection()).min(bounds.2 / 2.0);
                match crate::theme::squircle_surface(
                    bounds.0, bounds.1, bounds.2, bounds.3, radius, roundness,
                ) {
                    Some(path) => {
                        theme.paint_path(&mut canvas, bounds, &path, &paint, fallback, opacity)
                    }
                    None => theme.paint_rect(
                        &mut canvas,
                        bounds.0,
                        bounds.1,
                        bounds.2,
                        bounds.3,
                        &paint,
                        fallback,
                        opacity,
                    ),
                }
            }

            let baseline = top as f32 + row_h as f32 / 2.0 + label_px * baseline_fraction;
            let label_colour = if row.off {
                theme.menu_foreground_quiet
            } else {
                theme.menu_foreground
            };
            // A slider row shares the column above; a plain row may use
            // everything the value column does not need, because it has no track
            // to run into. This is what was clipping an interface name to a few
            // characters.
            let value_px_width = if row.value.is_empty() {
                0
            } else {
                text.measure(&row.value, value_px).0.round() as i32
            };
            // A row without an icon does not pay for the column: only rows
            // that draw one are indented, so nothing is wasted on the others.
            let row_inset = if icon > 0 && row.icon.is_some() {
                icon_inset
            } else {
                0
            };
            let budget = if row.slider.is_some() {
                label_column - row_inset
            } else {
                (content - row_inset - value_px_width - if value_px_width > 0 { gap } else { 0 })
                    .max(1)
            }
            .max(1);
            let label_x = padding + row_inset;

            // The row's icon, resolved the way the launcher resolves one. The
            // initial tile is the fallback, so a row with an icon name that has
            // no artwork still shows something rather than an empty gap.
            if icon > 0
                && let Some(name) = row.icon.as_deref()
            {
                let side = icon as u16;
                self.icons.set_rounding(theme);
                let initial = row
                    .label
                    .chars()
                    .next()
                    .map(|ch| ch.to_string())
                    .unwrap_or_default();
                let raster = match self.icons.themed(Some(theme), name, side) {
                    Some(raster) => raster,
                    None => self.icons.placeholder(side, theme, text, &initial),
                };
                let icon_y = top + (row_h - icon) / 2;
                crate::decor::blit(
                    &mut canvas,
                    &raster,
                    padding,
                    icon_y,
                    if row.off { 0.6 } else { 1.0 },
                );
            }

            let label = ellipsize(text, &row.label, label_px, budget as f32);
            self.labels.push(label.clone());
            text.draw(
                &mut canvas,
                &label,
                label_x as f32,
                baseline,
                label_px,
                label_colour,
            );

            let mut track = None;
            if let Some(volume) = row.slider {
                {
                    // The slider lives in the column between the label and the
                    // value, inset by the knob's radius at both ends so the
                    // knob is never drawn on top of the value text.
                    let start = track_left;
                    let centre = top + row_h / 2;

                    // The track and its filled portion are squircles, not
                    // plain rectangles: a bar with square ends next to a round
                    // knob reads as two different controls. The radius is half
                    // the track height, so the empty track is a capsule and the
                    // filled part keeps the same rounded ends.
                    let track_y = (centre - i32::from(slider_height) / 2) as f32;
                    let track_radius = f32::from(slider_height) / 2.0;
                    let track_bounds = (
                        start as f32,
                        track_y,
                        track_width as f32,
                        f32::from(slider_height),
                    );
                    match crate::theme::squircle_surface(
                        track_bounds.0,
                        track_bounds.1,
                        track_bounds.2,
                        track_bounds.3,
                        track_radius,
                        roundness,
                    ) {
                        Some(path) => theme.paint_path(
                            &mut canvas,
                            track_bounds,
                            &path,
                            &theme.paints.slider_track,
                            theme.bar_foreground.with_alpha(0x28),
                            metrics.track_opacity as f32,
                        ),
                        None => theme.paint_rect(
                            &mut canvas,
                            track_bounds.0,
                            track_bounds.1,
                            track_bounds.2,
                            track_bounds.3,
                            &theme.paints.slider_track,
                            theme.bar_foreground.with_alpha(0x28),
                            metrics.track_opacity as f32,
                        ),
                    }

                    // Filled portion, with the same rounded ends.
                    let filled = (track_width as f64 * f64::from(volume)
                        / f64::from(self.max_volume.max(1)))
                    .round() as i32;
                    if filled > 0 {
                        let fill = (
                            start as f32,
                            track_y,
                            filled as f32,
                            f32::from(slider_height),
                        );
                        match crate::theme::squircle_surface(
                            fill.0,
                            fill.1,
                            fill.2,
                            fill.3,
                            track_radius,
                            roundness,
                        ) {
                            Some(path) => theme.paint_path(
                                &mut canvas,
                                fill,
                                &path,
                                &theme.paints.slider_fill,
                                theme.accent,
                                metrics.fill_opacity as f32,
                            ),
                            None => theme.paint_rect(
                                &mut canvas,
                                fill.0,
                                fill.1,
                                fill.2,
                                fill.3,
                                &theme.paints.slider_fill,
                                theme.accent,
                                metrics.fill_opacity as f32,
                            ),
                        }
                    }
                    // Knob.
                    let knob_x = start + filled;
                    let Some(path) = crate::theme::squircle_rect(
                        knob_x as f32 - knob,
                        centre as f32 - knob,
                        knob * 2.0,
                        knob * 2.0,
                        roundness,
                    ) else {
                        top += row_h;
                        continue;
                    };
                    theme.paint_path(
                        &mut canvas,
                        (
                            knob_x as f32 - knob,
                            centre as f32 - knob,
                            knob * 2.0,
                            knob * 2.0,
                        ),
                        &path,
                        &theme.paints.slider_knob,
                        theme.bar_foreground,
                        1.0,
                    );
                    track = Some((start, track_width));
                }
            }

            // Value column on the right.
            if !row.value.is_empty() {
                let (value_w, _) = text.measure(&row.value, value_px);
                let right = i32::from(width) - padding;
                text.draw(
                    &mut canvas,
                    &row.value,
                    (right - value_w.round() as i32) as f32,
                    baseline,
                    value_px,
                    if row.off {
                        theme.menu_foreground_quiet
                    } else {
                        theme.menu_foreground_muted
                    },
                );
            }

            self.slots.push(Slot {
                top,
                height: row_h,
                track,
            });
            top += row_h;
        }

        crate::theme::paint_surface_outline_gradient(
            &mut canvas,
            0.0,
            0.0,
            f32::from(width),
            f32::from(height),
            [0.0, 0.0, f32::from(self.radius), f32::from(self.radius)],
            self.scale as f32,
            theme.outline_top,
            theme.outline_bottom,
            crate::theme::OmitEdge::Top,
            roundness,
        );

        canvas
    }
}

/// Shorten `value` to fit `available` pixels, with an ellipsis.
///
/// The panel measures in device pixels, so this measures as it goes rather than
/// assuming a character width: a proportional font has no such thing.
fn ellipsize(text: &TextEngine, value: &str, px: f32, available: f32) -> String {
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

/// The target a row's action addresses.
fn target_of(row: &PanelRow) -> PanelTarget {
    match &row.action {
        Some(PanelAction::SetVolume { target, .. }) | Some(PanelAction::ToggleMute { target }) => {
            target.clone()
        }
        _ => PanelTarget::Default,
    }
}

/// The panel's size for its rows, in device pixels.
fn measure(metrics: &crate::theme::Panel, rows: &[PanelRow], scale: f64) -> (u16, u16) {
    let header = metrics.header_height * scale;
    let row_height = metrics.row_height * scale;
    let separator = metrics.separator_height * scale;
    let padding = metrics.vertical_padding * scale;

    let heading = metrics.heading_height * scale;
    let content: f64 = rows
        .iter()
        .map(|row| {
            if row.separator {
                separator
            } else if row.heading {
                heading
            } else {
                row_height
            }
        })
        .sum();
    let height = (header + content + 2.0 * padding).round().max(1.0) as u16;
    let width = (metrics.width * scale)
        .round()
        .max(metrics.min_width * scale)
        .max(1.0) as u16;
    (width, height)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metrics() -> crate::theme::Panel {
        crate::theme::Panel::default()
    }

    fn theme() -> Theme {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("themes/maverick");
        let config = crate::theme::ThemeConfig {
            name: dir.display().to_string(),
            ..crate::theme::ThemeConfig::default()
        };
        Theme::load(&config, 12, true).expect("the shipped theme loads")
    }

    fn text() -> TextEngine {
        TextEngine::new("").expect("the default font loads")
    }

    /// Build a panel without a window, so `draw` can be exercised without an X
    /// server. The geometry is what `open` would have computed.
    fn headless(rows: Vec<PanelRow>, title: &str) -> Panel {
        headless_with(&metrics(), rows, title, 1.0)
    }

    fn headless_with(
        metrics: &crate::theme::Panel,
        rows: Vec<PanelRow>,
        title: &str,
        scale: f64,
    ) -> Panel {
        let (width, height) = measure(metrics, &rows, scale);
        Panel {
            window: 0,
            title: title.to_string(),
            subtitle: String::new(),
            rows,
            geometry: (0, 0, width, height),
            scale,
            radius: 12,
            slots: Vec::new(),
            drag: None,
            hover: None,
            last_uploaded: None,
            dirty: true,
            kind: "test",
            max_volume: metrics.max_volume.clamp(1.0, 150.0) as u8,
            icons: crate::icons::IconCache::new(),
            labels: Vec::new(),
        }
    }

    /// The rows the dump and several tests share, with one application that has
    /// an icon so the icon column and the plain-row label budget are exercised.
    pub(super) fn sound_rows() -> Vec<PanelRow> {
        vec![
            PanelRow::heading("Outputs"),
            PanelRow::slider(
                "Starship/Matisse HD Audio Controller Analog Stereo (default)",
                65,
                PanelAction::SetVolume {
                    target: PanelTarget::Sink(0),
                    volume: 65,
                },
            )
            .with_selected(true),
            PanelRow::slider(
                "Navi 48 HDMI/DP Audio Controller Digital Stereo (HDMI 2)",
                20,
                PanelAction::SetVolume {
                    target: PanelTarget::Sink(1),
                    volume: 20,
                },
            )
            .with_off(true),
            PanelRow::heading("Applications"),
            PanelRow::slider(
                "ViberPC",
                100,
                PanelAction::SetVolume {
                    target: PanelTarget::Stream(12),
                    volume: 100,
                },
            )
            .with_icon("viber"),
            PanelRow::slider(
                "Trivalent",
                50,
                PanelAction::SetVolume {
                    target: PanelTarget::Stream(13),
                    volume: 50,
                },
            ),
        ]
    }

    /// The first slider row's index and slot, so a test does not have to assume
    /// a row number: headings and gaps come before it.
    fn first_slider(panel: &Panel) -> (usize, Slot) {
        panel
            .slots
            .iter()
            .enumerate()
            .find(|(index, _)| panel.rows[*index].slider.is_some())
            .map(|(index, slot)| (index, *slot))
            .expect("a slider row")
    }

    #[test]
    fn a_panel_grows_with_its_rows() {
        let empty = measure(&metrics(), &[], 1.0);
        let one = measure(&metrics(), &[PanelRow::row("a", "b")], 1.0);
        let three = measure(
            &metrics(),
            &[
                PanelRow::row("a", "b"),
                PanelRow::separator(),
                PanelRow::row("c", "d"),
            ],
            1.0,
        );
        assert_eq!(empty.0, one.0, "the width does not depend on the rows");
        assert!(one.1 > empty.1, "a row makes it taller");
        assert!(three.1 > one.1, "more rows make it taller still");
    }

    #[test]
    fn the_panel_scales_with_the_output() {
        let one = measure(&metrics(), &[PanelRow::row("a", "b")], 1.0);
        let two = measure(&metrics(), &[PanelRow::row("a", "b")], 2.0);
        assert!(two.0 > one.0 && two.1 > one.1);
    }

    #[test]
    fn a_slider_row_reports_its_percentage() {
        let row = PanelRow::slider(
            "Speakers",
            45,
            PanelAction::SetVolume {
                target: PanelTarget::Sink(0),
                volume: 45,
            },
        );
        assert_eq!(row.value, "45%");
        assert_eq!(row.slider, Some(45));
        assert!(!row.separator);
    }

    #[test]
    fn a_separator_has_no_content() {
        let row = PanelRow::separator();
        assert!(row.separator);
        assert!(row.label.is_empty() && row.value.is_empty());
        assert!(row.slider.is_none() && row.action.is_none());
    }

    #[test]
    fn a_rows_target_is_taken_from_its_action() {
        let sink = PanelRow::row("a", "b").with_action(PanelAction::ToggleMute {
            target: PanelTarget::Sink(2),
        });
        assert_eq!(target_of(&sink), PanelTarget::Sink(2));

        let stream = PanelRow::row("a", "b").with_action(PanelAction::SetVolume {
            target: PanelTarget::Stream(9),
            volume: 10,
        });
        assert_eq!(target_of(&stream), PanelTarget::Stream(9));

        assert_eq!(target_of(&PanelRow::row("a", "b")), PanelTarget::Default);
    }

    #[test]
    fn slider_rows_can_be_marked_off_and_selected() {
        let row = PanelRow::row("x", "y").with_off(true).with_selected(true);
        assert!(row.off);
        assert!(row.selected);
    }

    #[test]
    fn a_panel_renders_its_rows() {
        let mut theme = theme();
        let text = text();
        let mut panel = headless(sound_rows(), "Sound (pactl)");
        let raster = panel.draw(&mut theme, &text);

        assert_eq!(raster.width, panel.geometry.2);
        assert_eq!(raster.height, panel.geometry.3);
        assert!(
            raster.data.iter().any(|byte| *byte != 0),
            "the panel drew nothing"
        );
        assert_eq!(panel.slots.len(), panel.rows.len());
        let with_track = panel
            .slots
            .iter()
            .filter(|slot| slot.track.is_some())
            .count();
        assert_eq!(with_track, 4, "four sliders, one separator");
    }

    #[test]
    fn a_click_on_a_slider_maps_to_a_volume() {
        let mut theme = theme();
        let text = text();
        let mut panel = headless(sound_rows(), "Sound");
        panel.draw(&mut theme, &text);

        let (_, slot) = first_slider(&panel);
        let (start, width) = slot.track.expect("the row has a track");
        let y = slot.top + slot.height / 2;

        // The far right is the panel's ceiling, which is 100% by default: a
        // slider must not be able to blow a speaker by accident.
        match panel.press(start + width, y) {
            PanelPress::Slider(PanelAction::SetVolume { volume, .. }) => assert_eq!(volume, 100),
            other => panic!("expected a volume action, got {other:?}"),
        }
        panel.release();

        match panel.press(start, y) {
            PanelPress::Slider(PanelAction::SetVolume { volume, .. }) => assert_eq!(volume, 0),
            other => panic!("expected a volume action, got {other:?}"),
        }
        panel.release();

        match panel.press(start + width / 2, y) {
            PanelPress::Slider(PanelAction::SetVolume { volume, .. }) => assert!(
                (47..=53).contains(&volume),
                "half the track is about 50% of 100, got {volume}"
            ),
            other => panic!("expected a volume action, got {other:?}"),
        }
    }

    #[test]
    fn a_heading_is_not_the_outside_of_the_panel() {
        // A heading rows sits inside the panel, so clicking one must not dismiss
        // it the way a click on the background does.
        let mut theme = theme();
        let text = text();
        let mut panel = headless(sound_rows(), "Sound");
        panel.draw(&mut theme, &text);

        let heading = panel.slots[0];
        assert!(panel.rows[0].heading, "row 0 is the section heading");
        assert_eq!(
            panel.press(10, heading.top + heading.height / 2),
            PanelPress::Inert,
            "a heading does nothing and keeps the panel open"
        );
        assert!(
            !panel.over_slider(10, heading.top + heading.height / 2),
            "and a heading never takes the slider cursor"
        );
        assert!(
            !panel.pointer_motion(10, heading.top + heading.height / 2),
            "nor the hover highlight"
        );

        // The padding above the first row is the background, which closes it.
        assert_eq!(panel.press(10, 1), PanelPress::Background);
    }

    #[test]
    fn the_volume_ceiling_is_configurable_and_defaults_to_unity() {
        // Default: unity gain, so the slider cannot overdrive by accident.
        let mut theme = theme();
        let text = text();
        let mut panel = headless(sound_rows(), "Sound");
        panel.draw(&mut theme, &text);
        assert_eq!(panel.max_volume, 100, "the default ceiling is 100%");

        let (_, slot) = first_slider(&panel);
        let (start, width) = slot.track.expect("a track");
        let y = slot.top + slot.height / 2;
        match panel.press(start + width, y) {
            PanelPress::Slider(PanelAction::SetVolume { volume, .. }) => assert_eq!(volume, 100),
            other => panic!("expected 100, got {other:?}"),
        }
        panel.release();

        // A theme that wants overdrive says so, and the slider reaches 150.
        let allowed = crate::theme::Panel {
            max_volume: 150.0,
            ..crate::theme::Panel::default()
        };
        let mut panel = headless_with(&allowed, sound_rows(), "Sound", 1.0);
        panel.draw(&mut theme, &text);
        assert_eq!(panel.max_volume, 150);
        let (_, slot) = first_slider(&panel);
        let (start, width) = slot.track.expect("a track");
        let y = slot.top + slot.height / 2;
        match panel.press(start + width, y) {
            PanelPress::Slider(PanelAction::SetVolume { volume, .. }) => assert_eq!(volume, 150),
            other => panic!("expected 150, got {other:?}"),
        }
    }

    #[test]
    fn a_drag_continues_after_the_press() {
        let mut theme = theme();
        let text = text();
        let mut panel = headless(sound_rows(), "Sound");
        panel.draw(&mut theme, &text);

        let (_, slot) = first_slider(&panel);
        let (start, width) = slot.track.expect("a track");
        let y = slot.top + slot.height / 2;

        panel.press(start, y);
        let dragged = panel.drag_to(start + width).expect("a drag action");
        assert!(matches!(dragged, PanelAction::SetVolume { .. }));
        assert!(panel.release(), "the release ends the drag");
        assert!(panel.drag_to(start).is_none(), "and stops producing values");
    }

    #[test]
    fn a_plain_row_returns_its_action() {
        let mut theme = theme();
        let text = text();
        let rows = vec![
            PanelRow::row("Bluetooth", "off")
                .with_action(PanelAction::Command("bluetooth-toggle".into())),
        ];
        let mut panel = headless(rows, "Network");
        panel.draw(&mut theme, &text);
        let slot = panel.slots[0];
        let action = panel.press(10, slot.top + slot.height / 2);
        assert_eq!(
            action,
            PanelPress::Action(PanelAction::Command("bluetooth-toggle".into()))
        );
    }

    /// The selection highlight, isolated by diffing a panel with a selected row
    /// against the same panel without one.
    fn selection_region(selected: bool) -> (u16, u16, Vec<bool>) {
        let mut theme = theme();
        let text = text();
        let mut rows = vec![PanelRow::slider(
            "Speakers",
            50,
            PanelAction::SetVolume {
                target: PanelTarget::Sink(0),
                volume: 50,
            },
        )];
        if selected {
            rows[0] = rows[0].clone().with_selected(true);
        }
        let mut panel = headless(rows, "Sound");
        let raster = panel.draw(&mut theme, &text);
        let plain = {
            let mut other = headless(
                vec![PanelRow::slider(
                    "Speakers",
                    50,
                    PanelAction::SetVolume {
                        target: PanelTarget::Sink(0),
                        volume: 50,
                    },
                )],
                "Sound",
            );
            other.draw(&mut theme, &text)
        };
        let mask = raster
            .data
            .chunks_exact(4)
            .zip(plain.data.chunks_exact(4))
            .map(|(a, b)| a != b)
            .collect();
        (raster.width, raster.height, mask)
    }

    #[test]
    fn the_selection_highlight_is_a_rounded_rectangle_not_an_ellipse() {
        let (width, height, mask) = selection_region(true);
        let w = usize::from(width);
        let at = |x: usize, y: usize| mask[y * w + x];

        // Rows of the mask that contain any selection, and their extent.
        let mut bands: Vec<(usize, usize, usize)> = Vec::new();
        for y in 0..usize::from(height) {
            let xs: Vec<usize> = (0..w).filter(|x| at(*x, y)).collect();
            if xs.len() > 20 {
                bands.push((y, xs[0], *xs.last().unwrap()));
            }
        }
        assert!(!bands.is_empty(), "no selection was drawn");

        let (first_y, first_left, first_right) = bands[0];
        let (last_y, last_left, _) = *bands.last().unwrap();
        let (_, mid_left, mid_right) = bands[bands.len() / 2];

        // A wide pill: the middle rows run edge to edge, and the corners are
        // cut by a small radius. An ellipse would narrow steadily from the
        // middle to the top and bottom instead.
        let mid_span = mid_right - mid_left;
        let top_span = first_right - first_left;
        assert!(
            mid_span > 200,
            "the highlight spans the row, got {mid_span}px"
        );
        // The first row of a rounded rect is already most of the width (only
        // the corner radius is missing); an ellipse's first row is a sliver.
        assert!(
            top_span * 100 >= mid_span * 90,
            "the top edge is nearly full width ({top_span} vs {mid_span}), so \
             the shape is a rounded rectangle rather than an ellipse"
        );
        // And it is genuinely rounded: the corners are missing pixels.
        assert!(
            first_left > 0 || last_left > 0,
            "the corners are cut, so it is not a plain rectangle"
        );
        // Height matches the row, not the whole panel.
        assert!(
            (last_y - first_y) < usize::from(height) / 2,
            "the highlight is one row tall"
        );
    }

    #[test]
    fn a_long_label_is_ellipsised_and_stays_out_of_the_slider() {
        let mut theme = theme();
        let text = text();
        let long = "Starship/Matisse HD Audio Controller Analog Stereo (default)";
        let rows = vec![PanelRow::slider(
            long,
            50,
            PanelAction::SetVolume {
                target: PanelTarget::Sink(0),
                volume: 50,
            },
        )];
        let mut panel = headless(rows, "Sound");
        panel.draw(&mut theme, &text);

        let (_, slot) = first_slider(&panel);
        let (track_start, _) = slot.track.expect("a track");

        // The label column never reaches the slider.
        let label_px = crate::theme::Panel::default().label_font_size as f32;
        let share = crate::theme::Panel::default().label_share;
        let content = f64::from(panel.geometry.2) - 2.0 * crate::theme::Panel::default().padding;
        let limit = (content * share) as f32;
        assert!(
            track_start as f32 > limit,
            "the slider starts past the label column ({track_start} > {limit})"
        );

        // And the text that is drawn really is shortened.
        let shortened = ellipsize(&text, long, label_px, limit);
        assert!(shortened.ends_with('…'), "a long label is ellipsised");
        assert!(shortened.len() < long.len());
    }

    #[test]
    fn the_knob_never_reaches_the_value_column() {
        let mut theme = theme();
        let text = text();
        let rows = vec![PanelRow::slider(
            "Speakers",
            150,
            PanelAction::SetVolume {
                target: PanelTarget::Sink(0),
                volume: 150,
            },
        )];
        let mut panel = headless(rows, "Sound");
        panel.draw(&mut theme, &text);

        let (_, slot) = first_slider(&panel);
        let (start, width) = slot.track.expect("a track");
        let knob = (crate::theme::Panel::default().knob_radius * panel.scale) as i32;
        let value_width = crate::theme::Panel::default().value_width as i32;
        let padding = crate::theme::Panel::default().padding as i32;
        let value_left = i32::from(panel.geometry.2) - padding - value_width;

        // At full volume the knob's right edge is still left of the value text.
        assert!(
            start + width + knob <= value_left,
            "knob at {}+{}+{} overlaps the value column starting at {}",
            start,
            width,
            knob,
            value_left
        );
    }

    /// Render the panel with a theme derived from the shipped one.
    fn render_with(
        metrics: Option<crate::theme::MetricsPatch>,
        paint: Option<crate::theme::PaintConfig>,
    ) -> Raster {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("themes/maverick");
        let config = crate::theme::ThemeConfig {
            name: dir.display().to_string(),
            metrics: metrics.unwrap_or_default(),
            paint: paint.unwrap_or_default(),
            ..crate::theme::ThemeConfig::default()
        };
        let mut theme = Theme::load(&config, 12, true).expect("theme");
        let text = text();
        let mut panel = headless_with(&theme.metrics.panel, sound_rows(), "Sound", 1.0);
        panel.draw(&mut theme, &text)
    }

    fn differing_pixels(a: &Raster, b: &Raster) -> usize {
        a.data
            .chunks_exact(4)
            .zip(b.data.chunks_exact(4))
            .filter(|(x, y)| x != y)
            .count()
    }

    #[test]
    fn the_panel_follows_the_themes_metrics() {
        // Row height and padding are the panel's own metrics; changing them has
        // to change the picture, or the panel is not themed at all.
        let base = render_with(None, None);
        let taller = render_with(
            Some(crate::theme::MetricsPatch {
                panel: crate::theme::PanelPatch {
                    row_height: Some(44.0),
                    ..Default::default()
                },
                ..Default::default()
            }),
            None,
        );
        assert_ne!(
            base.height, taller.height,
            "a taller row makes a taller panel"
        );
        assert!(
            differing_pixels(&base, &taller) > 0,
            "the taller row changed nothing on screen"
        );
    }

    #[test]
    fn the_panel_follows_the_themes_slider_paints() {
        // A slider is a paint like every other surface: a colour, a gradient or
        // an asset. A different fill colour must reach the pixels.
        use crate::theme::{PaintConfig, PaintSpec};
        let base = render_with(None, None);
        let recoloured = render_with(
            None,
            Some(PaintConfig {
                slider_fill: Some(PaintSpec::Colour("#ff0000".into())),
                slider_knob: Some(PaintSpec::Colour("#00ff00".into())),
                ..Default::default()
            }),
        );
        let changed = differing_pixels(&base, &recoloured);
        assert!(changed > 100, "the slider paints changed {changed} px");
    }

    #[test]
    fn the_panel_follows_the_themes_palette() {
        let base = render_with(None, None);
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("themes/maverick");
        let config = crate::theme::ThemeConfig {
            name: dir.display().to_string(),
            accent: Some("#ff0000".into()),
            ..crate::theme::ThemeConfig::default()
        };
        let mut theme = Theme::load(&config, 12, true).expect("theme");
        let text = text();
        let mut panel = headless(sound_rows(), "Sound");
        let recoloured = panel.draw(&mut theme, &text);
        assert!(
            differing_pixels(&base, &recoloured) > 100,
            "the accent colour reached the panel"
        );
    }

    #[test]
    fn a_plain_row_gets_the_whole_width_for_its_label() {
        // The bug this guards: a row with no slider was ellipsised to the
        // slider column anyway, so a wired interface name came out as
        // "enp37…" while the row had a hundred pixels of empty space beside it.
        let mut theme = theme();
        let text = text();
        let name = "enp37s0f0np0u1u2c2";
        let rows = vec![PanelRow::heading("Wired"), PanelRow::row(name, "connected")];
        let mut panel = headless(rows, "Ethernet");
        panel.draw(&mut theme, &text);
        assert_eq!(
            panel.labels[1], name,
            "the whole interface name, not an ellipsis"
        );
    }

    #[test]
    fn a_plain_row_is_not_clipped_by_a_stingy_label_share() {
        // `label_share` exists to stop a slider's label running into the track.
        // A row with no track has nothing to collide with, so a theme that sets
        // a small share must not shorten it.
        let mut theme = theme();
        let text = text();
        let stingy = crate::theme::Panel {
            label_share: 0.1,
            ..crate::theme::Panel::default()
        };
        let rows = vec![PanelRow::row("enp37s0f0np0", "connected")];
        let mut panel = headless_with(&stingy, rows, "Ethernet", 1.0);
        panel.draw(&mut theme, &text);
        assert_eq!(panel.labels[0], "enp37s0f0np0");
    }

    #[test]
    fn a_slider_label_does_keep_to_the_shared_column() {
        // The other half of the rule: slider labels share one column, so the
        // tracks line up and a long one is shortened instead of running over
        // the track.
        let mut theme = theme();
        let text = text();
        let rows = vec![
            PanelRow::slider(
                "A very long output name that cannot fit in the column",
                50,
                PanelAction::SetVolume {
                    target: PanelTarget::Sink(0),
                    volume: 50,
                },
            ),
            PanelRow::slider(
                "Short",
                50,
                PanelAction::SetVolume {
                    target: PanelTarget::Sink(1),
                    volume: 50,
                },
            ),
        ];
        let mut panel = headless(rows, "Sound");
        let raster = panel.draw(&mut theme, &text);
        assert!(
            panel.labels[0].ends_with('…'),
            "a long slider label is shortened: {:?}",
            panel.labels[0]
        );
        assert_eq!(panel.labels[1], "Short");
        assert_eq!(
            panel.slots[0].track.map(|track| track.0),
            panel.slots[1].track.map(|track| track.0),
            "both tracks start at the same x"
        );
        assert!(raster.width > 0);
    }

    #[test]
    fn a_row_with_an_icon_draws_one_and_keeps_its_label() {
        let mut theme = theme();
        let text = text();
        let plain = vec![PanelRow::slider(
            "Trivalent",
            50,
            PanelAction::SetVolume {
                target: PanelTarget::Stream(3),
                volume: 50,
            },
        )];
        let iconic = vec![plain[0].clone().with_icon("no-such-icon-anywhere")];

        let mut without = headless(plain, "Sound");
        let a = without.draw(&mut theme, &text);
        let mut with = headless(iconic, "Sound");
        let b = with.draw(&mut theme, &text);

        assert_eq!(with.labels[0], "Trivalent", "the label still fits");
        assert!(
            differing_pixels(&a, &b) > 20,
            "the icon column is drawn, not just reserved"
        );
    }

    #[test]
    fn the_icon_column_does_not_push_the_value_off_the_row() {
        let mut theme = theme();
        let text = text();
        let rows = vec![
            PanelRow::slider(
                "Trivalent",
                50,
                PanelAction::SetVolume {
                    target: PanelTarget::Stream(3),
                    volume: 50,
                },
            )
            .with_icon("no-such-icon-anywhere")
            .with_selected(true),
            PanelRow::row("enp37s0f0np0", "connected").with_icon("no-such-icon-anywhere"),
        ];
        let mut panel = headless(rows, "Sound");
        panel.draw(&mut theme, &text);
        assert_eq!(panel.labels[1], "enp37s0f0np0");
        // The track still starts after the icon and the label, and stays wide
        // enough to be dragged.
        let (start, width) = panel.slots[0].track.expect("a track");
        assert!(start > 0 && width > 20, "track at {start} wide {width}");
    }

    #[test]
    fn a_slider_moves_under_the_pointer_without_waiting_for_the_backend() {
        // The bug this guards: the row only changed when the monitor published
        // a new state, so a drag looked completely dead until the sound server
        // answered. The row must follow the pointer immediately.
        let mut theme = theme();
        let text = text();
        let mut panel = headless(sound_rows(), "Sound");
        panel.draw(&mut theme, &text);

        let (index, slot) = first_slider(&panel);
        let (start, width) = slot.track.expect("a track");
        let y = slot.top + slot.height / 2;
        let before = panel.rows[index].value.clone();

        panel.press(start + width / 2, y);
        let after_press = panel.rows[index].value.clone();
        assert_ne!(
            before, after_press,
            "the row follows the press: {before} -> {after_press}"
        );
        assert!(panel.dirty, "and the panel wants a repaint");

        // And it keeps following while dragged.
        panel.dirty = false;
        panel.drag_to(start + width / 4);
        assert!(panel.dirty, "a drag keeps repainting");
        let quarter = panel.rows[index].slider.expect("a value");
        assert!(
            (20..=30).contains(&quarter),
            "a quarter across 100% is about 25%, got {quarter}"
        );
    }

    #[test]
    fn a_slider_reports_its_hover_for_the_cursor() {
        let mut theme = theme();
        let text = text();
        let mut panel = headless(sound_rows(), "Sound");
        panel.draw(&mut theme, &text);

        let (_, slot) = first_slider(&panel);
        let y = slot.top + slot.height / 2;
        assert!(panel.over_slider(10, y), "a slider row is draggable");

        // A heading is not.
        let heading_y = panel.slots[0].top + panel.slots[0].height / 2;
        assert!(!panel.over_slider(10, heading_y), "a heading is not");
    }

    #[test]
    fn a_muted_row_keeps_saying_muted_while_it_is_dragged() {
        // Adjusting a muted output must not silently unmute it, so the value
        // column keeps reading "muted" while the knob moves.
        let mut theme = theme();
        let text = text();
        let rows = vec![
            PanelRow::slider(
                "Speakers",
                50,
                PanelAction::SetVolume {
                    target: PanelTarget::Sink(0),
                    volume: 50,
                },
            )
            .with_off(true),
        ];
        let mut panel = headless(rows, "Sound");
        panel.draw(&mut theme, &text);
        panel.rows[0].value = "muted".into();

        let (_, slot) = first_slider(&panel);
        let (start, width) = slot.track.expect("a track");
        let y = slot.top + slot.height / 2;
        panel.press(start + width / 2, y);
        assert_eq!(panel.rows[0].value, "muted");
    }

    #[test]
    fn the_header_splits_the_title_from_its_note() {
        // "Sound" on the left and the backend on the far right, in the muted
        // colour: the two used to be one string, which read as a single title.
        let mut theme = theme();
        let text = text();
        let mut panel = headless(sound_rows(), "Sound");
        panel.subtitle = "pactl".into();
        let with_note = panel.draw(&mut theme, &text);

        let mut plain = headless(sound_rows(), "Sound");
        let without = plain.draw(&mut theme, &text);

        let changed = with_note
            .data
            .chunks_exact(4)
            .zip(without.data.chunks_exact(4))
            .filter(|(a, b)| a != b)
            .count();
        assert!(changed > 0, "the note is drawn");

        // The note lives in the right half of the header, the title in the left.
        let width = usize::from(with_note.width);
        let header_rows = usize::from(with_note.height / 6);
        let right_changed = with_note
            .data
            .chunks_exact(4)
            .zip(without.data.chunks_exact(4))
            .enumerate()
            .filter(|(index, (a, b))| {
                let x = index % width;
                let y = index / width;
                a != b && x > width / 2 && y < header_rows
            })
            .count();
        assert!(right_changed > 0, "the note is right-aligned in the header");
    }

    #[test]
    fn the_slider_track_is_a_squircle_like_the_knob() {
        // A square-ended bar next to a round knob reads as two controls. The
        // squircle property that matters is the corner: the track's top-left
        // pixel is cut away, while the same pixel in the middle is painted.
        let mut theme = theme();
        let text = text();
        let mut panel = headless(sound_rows(), "Sound");
        // Zero the sliders so the *empty* track's colour is what is sampled; a
        // heading is not a slider and must keep its kind, or `first_slider`
        // finds the wrong row.
        panel
            .rows
            .iter_mut()
            .filter(|row| row.slider.is_some())
            .for_each(|row| row.slider = Some(0));
        let raster = panel.draw(&mut theme, &text);

        let (_, slot) = first_slider(&panel);
        let (start, width) = slot.track.expect("a track");
        let slider_height = crate::theme::Panel::default().slider_height as i32;
        let track_top = slot.top + slot.height / 2 - slider_height / 2;

        let px = |x: i32, y: i32| {
            let at = (usize::try_from(y).unwrap_or(0) * usize::from(raster.width)
                + usize::try_from(x).unwrap_or(0))
                * 4;
            [raster.data[at], raster.data[at + 1], raster.data[at + 2]]
        };
        // The row's own background, sampled just outside the track at the same
        // height, is what a cut-away corner should look like.
        let background = px(start - 3, track_top);
        let corner = px(start, track_top);
        let middle = px(start + width / 2, track_top);

        let near = |a: [u8; 3], b: [u8; 3]| a.iter().zip(&b).all(|(x, y)| x.abs_diff(*y) <= 8);

        assert!(
            near(corner, background),
            "the track's corner is cut away: corner {corner:?} vs background {background:?}"
        );
        assert!(
            !near(middle, background),
            "the middle of the track is painted: {middle:?} vs {background:?}"
        );
    }

    #[test]
    fn set_rows_only_dirties_when_something_changed() {
        let mut theme = theme();
        let text = text();
        let mut panel = headless(sound_rows(), "Sound");
        panel.draw(&mut theme, &text);
        // `draw` renders; only `paint` clears the flag, so clear it here.
        panel.dirty = false;

        panel.set_rows(sound_rows());
        assert!(!panel.dirty, "identical rows are not a change");

        let mut changed = sound_rows();
        changed[1].value = "10%".into();
        panel.set_rows(changed);
        assert!(panel.dirty, "a changed row is");
    }
}

#[cfg(test)]
mod visual {
    //! Renders a panel to a PNG so it can be looked at:
    //! `PANEL_PNG=/tmp/p.png cargo test --release panel::visual -- --ignored`
    use super::*;

    #[test]
    #[ignore]
    fn dump_a_sound_panel() {
        dump(
            std::env::var("PANEL_SCALE")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(1.0),
        );
    }

    /// The network panel, with interface names of the length the kernel
    /// actually produces. `PANEL_KIND=ethernet` picks the wired-only panel.
    #[test]
    #[ignore]
    fn dump_a_network_panel() {
        let scale = std::env::var("PANEL_SCALE")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(1.0);
        let rows = vec![
            PanelRow::heading("Interfaces"),
            PanelRow::row("Wi-Fi", "home").with_selected(true),
            PanelRow::row("enp37s0f0np0", "connected").with_selected(true),
            PanelRow::row("enp37s0f0np0u1u2c2", "unplugged"),
        ];
        dump_rows(rows, "Network", "", scale);
    }

    fn dump(scale: f64) {
        // The same rows the real sound panel builds, so the picture cannot
        // drift from what ships.
        let rows = super::tests::sound_rows();
        dump_rows(rows, "Sound", "pactl", scale);
    }

    fn dump_rows(rows: Vec<PanelRow>, title: &str, subtitle: &str, scale: f64) {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("themes/maverick");
        let config = crate::theme::ThemeConfig {
            name: dir.display().to_string(),
            ..crate::theme::ThemeConfig::default()
        };
        let mut theme = Theme::load(&config, 12, true).expect("theme");
        let text = TextEngine::new("").expect("font");

        let metrics = crate::theme::Panel::default();
        let (width, height) = measure(&metrics, &rows, scale);
        let mut panel = Panel {
            window: 0,
            title: title.into(),
            subtitle: subtitle.into(),
            rows,
            geometry: (0, 0, width, height),
            scale,
            radius: (12.0 * scale).round() as u16,
            slots: Vec::new(),
            drag: None,
            hover: Some(3),
            last_uploaded: None,
            dirty: true,
            kind: "test",
            max_volume: metrics.max_volume.clamp(1.0, 150.0) as u8,
            icons: crate::icons::IconCache::new(),
            labels: Vec::new(),
        };
        let raster = panel.draw(&mut theme, &text);

        // Report the structure, so a layout change can be checked without
        // reading pixels.
        for (index, (row, slot)) in panel.rows.iter().zip(&panel.slots).enumerate() {
            let kind = if row.heading {
                "heading"
            } else if row.separator {
                "gap"
            } else if row.slider.is_some() {
                "slider"
            } else {
                "row"
            };
            eprintln!(
                "  [{index}] {kind:<8} y={:>3}..{:>3} track={:?} label={:?} shown={:?}",
                slot.top,
                slot.top + slot.height,
                slot.track,
                row.label,
                panel.labels.get(index)
            );
        }

        let path =
            std::env::var("PANEL_PNG").unwrap_or_else(|_| "/tmp/maverick-panel.png".to_string());
        let file = std::fs::File::create(&path).expect("create png");
        let mut encoder =
            png::Encoder::new(file, u32::from(raster.width), u32::from(raster.height));
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("png header");
        writer.write_image_data(&raster.data).expect("png data");
        eprintln!("wrote {path}");
    }
}
