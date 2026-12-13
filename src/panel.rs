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
use x11rb::protocol::xproto::{ConnectionExt as _, CreateWindowAux, EventMask, Window};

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
        }
    }

    /// A slider row.
    pub fn slider(label: impl Into<String>, volume: u8, action: PanelAction) -> Self {
        Self {
            label: label.into(),
            value: format!("{volume}%"),
            slider: Some(volume.min(150)),
            off: false,
            selected: false,
            action: Some(action),
            separator: false,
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
    pub fn pointer_motion(&mut self, _x: i32, y: i32) -> bool {
        if self.drag.is_some() {
            return false;
        }
        let hover = self.row_at(y);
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
    pub fn press(&mut self, x: i32, y: i32) -> Option<PanelAction> {
        let index = self.row_at(y)?;
        if self.rows.get(index)?.slider.is_some() {
            self.drag = Some(index);
            return self.slider_action(index, x);
        }
        self.rows.get(index).and_then(|row| row.action.clone())
    }

    /// A motion during a drag moves the slider. Returns the new value's action.
    pub fn drag_to(&mut self, x: i32) -> Option<PanelAction> {
        let index = self.drag?;
        self.slider_action(index, x)
    }

    /// Release ends a drag. Returns true when a drag was in progress, so the
    /// caller knows the release belonged to the panel.
    pub fn release(&mut self) -> bool {
        self.drag.take().is_some()
    }

    /// The action for a slider position, or the row's action when it has no
    /// slider.
    fn slider_action(&self, index: usize, x: i32) -> Option<PanelAction> {
        let row = self.rows.get(index)?;
        let slot = self.slots.get(index)?;
        let (start, width) = slot.track?;
        if width <= 0 {
            return row.action.clone();
        }
        let fraction = ((x - start) as f64 / f64::from(width)).clamp(0.0, 1.0);
        let volume = (fraction * 150.0).round() as u8;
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
        let title_px = (metrics.title_font_size * self.scale) as f32;
        let label_px = (metrics.label_font_size * self.scale) as f32;
        let value_px = (metrics.value_font_size * self.scale) as f32;
        let value_width = (metrics.value_width * self.scale) as i32;
        let slider_height = (metrics.slider_height * self.scale).max(1.0) as u16;
        let knob = (metrics.knob_radius * self.scale).max(1.0) as f32;
        let baseline_fraction = theme.metrics.text_baseline as f32;
        let roundness = theme.roundness();

        // Title.
        text.draw_bold(
            &mut canvas,
            &self.title,
            padding as f32,
            header as f32 / 2.0 + title_px * baseline_fraction,
            title_px,
            theme.menu_foreground,
        );
        crate::theme::fill_rect_opacity(&mut canvas, 0, header - 1, width, 1, theme.divider, 1.0);

        self.slots.clear();
        let mut top = header + (metrics.vertical_padding * self.scale) as i32;
        for (index, row) in self.rows.iter().enumerate() {
            let row_h = if row.separator { separator } else { row_height };

            if row.separator {
                self.slots.push(Slot {
                    top,
                    height: row_h,
                    track: None,
                });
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
                match crate::theme::squircle_rect(bounds.0, bounds.1, bounds.2, bounds.3, roundness)
                {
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
            text.draw(
                &mut canvas,
                &row.label,
                padding as f32,
                baseline,
                label_px,
                label_colour,
            );

            let mut track = None;
            if let Some(volume) = row.slider {
                {
                    // The slider fills the space between the label and the
                    // value column; a long application name gets at most half.
                    let label_width = text.measure(&row.label, label_px).0 as i32;
                    let gap = (metrics.label_gap * self.scale) as i32;
                    let start = (padding + label_width + gap)
                        .max(padding + (i32::from(width) - 2 * padding) / 2);
                    let end = i32::from(width) - padding - value_width;
                    let track_width = (end - start).max(1);
                    let centre = top + row_h / 2;

                    // Empty track.
                    theme.paint_rect(
                        &mut canvas,
                        start as f32,
                        (centre - i32::from(slider_height) / 2) as f32,
                        track_width as f32,
                        f32::from(slider_height),
                        &theme.paints.slider_track,
                        theme.bar_foreground.with_alpha(0x28),
                        metrics.track_opacity as f32,
                    );
                    // Filled portion.
                    let filled = (track_width as f64 * f64::from(volume) / 150.0).round() as i32;
                    if filled > 0 {
                        theme.paint_rect(
                            &mut canvas,
                            start as f32,
                            (centre - i32::from(slider_height) / 2) as f32,
                            filled as f32,
                            f32::from(slider_height),
                            &theme.paints.slider_fill,
                            theme.accent,
                            metrics.fill_opacity as f32,
                        );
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

    let content: f64 = rows
        .iter()
        .map(|row| if row.separator { separator } else { row_height })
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
        let (width, height) = measure(&metrics(), &rows, 1.0);
        Panel {
            window: 0,
            title: title.to_string(),
            rows,
            geometry: (0, 0, width, height),
            scale: 1.0,
            radius: 12,
            slots: Vec::new(),
            drag: None,
            hover: None,
            last_uploaded: None,
            dirty: true,
            kind: "test",
        }
    }

    fn sound_rows() -> Vec<PanelRow> {
        vec![
            PanelRow::slider(
                "Built-in Audio Analog Stereo (default)",
                65,
                PanelAction::SetVolume {
                    target: PanelTarget::Sink(0),
                    volume: 65,
                },
            )
            .with_selected(true),
            PanelRow::slider(
                "HDMI Audio",
                20,
                PanelAction::SetVolume {
                    target: PanelTarget::Sink(1),
                    volume: 20,
                },
            )
            .with_off(true),
            PanelRow::separator(),
            PanelRow::slider(
                "Firefox",
                100,
                PanelAction::SetVolume {
                    target: PanelTarget::Stream(12),
                    volume: 100,
                },
            ),
            PanelRow::slider(
                "mpv",
                50,
                PanelAction::SetVolume {
                    target: PanelTarget::Stream(13),
                    volume: 50,
                },
            ),
        ]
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

        let slot = panel.slots[0];
        let (start, width) = slot.track.expect("the row has a track");
        let y = slot.top + slot.height / 2;

        let full = panel.press(start + width, y).expect("an action");
        match full {
            PanelAction::SetVolume { volume, .. } => assert_eq!(volume, 150),
            other => panic!("expected a volume action, got {other:?}"),
        }
        panel.release();

        let silent = panel.press(start, y).expect("an action");
        match silent {
            PanelAction::SetVolume { volume, .. } => assert_eq!(volume, 0),
            other => panic!("expected a volume action, got {other:?}"),
        }
        panel.release();

        let half = panel.press(start + width / 2, y).expect("an action");
        match half {
            PanelAction::SetVolume { volume, .. } => assert!(
                (70..=80).contains(&volume),
                "half the track is about 75%, got {volume}"
            ),
            other => panic!("expected a volume action, got {other:?}"),
        }
    }

    #[test]
    fn a_drag_continues_after_the_press() {
        let mut theme = theme();
        let text = text();
        let mut panel = headless(sound_rows(), "Sound");
        panel.draw(&mut theme, &text);

        let slot = panel.slots[0];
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
            Some(PanelAction::Command("bluetooth-toggle".into()))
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
        changed[0].value = "10%".into();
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
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("themes/maverick");
        let config = crate::theme::ThemeConfig {
            name: dir.display().to_string(),
            ..crate::theme::ThemeConfig::default()
        };
        let mut theme = Theme::load(&config, 12, true).expect("theme");
        let text = TextEngine::new("").expect("font");

        let rows = vec![
            PanelRow::slider(
                "Built-in Audio Analog Stereo (default)",
                65,
                PanelAction::SetVolume {
                    target: PanelTarget::Sink(0),
                    volume: 65,
                },
            )
            .with_selected(true),
            PanelRow::slider(
                "HDMI Audio",
                20,
                PanelAction::SetVolume {
                    target: PanelTarget::Sink(1),
                    volume: 20,
                },
            )
            .with_off(true),
            PanelRow::separator(),
            PanelRow::slider(
                "Firefox",
                100,
                PanelAction::SetVolume {
                    target: PanelTarget::Stream(12),
                    volume: 100,
                },
            ),
            PanelRow::slider(
                "mpv",
                50,
                PanelAction::SetVolume {
                    target: PanelTarget::Stream(13),
                    volume: 50,
                },
            ),
        ];
        let metrics = crate::theme::Panel::default();
        let (width, height) = measure(&metrics, &rows, 1.0);
        let mut panel = Panel {
            window: 0,
            title: "Sound (pactl)".into(),
            rows,
            geometry: (0, 0, width, height),
            scale: 1.0,
            radius: 12,
            slots: Vec::new(),
            drag: None,
            hover: Some(3),
            last_uploaded: None,
            dirty: true,
            kind: "sound",
        };
        let raster = panel.draw(&mut theme, &text);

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
