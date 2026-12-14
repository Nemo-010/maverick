//! Every size and timing the desktop chrome draws with.
//!
//! A theme is a palette *and* a set of proportions: the same colours at a
//! different row height are a different theme. These values live next to the
//! palette for that reason, and the defaults below are exactly the built-in
//! theme, so a configuration that says nothing and one that writes every
//! default out look identical.
//!
//! Lengths are logical pixels and are multiplied by the output's scale where
//! they are used, exactly like the `[bar]` and `[decorations]` sizes in the
//! configuration. Durations are milliseconds.
//!
//! A theme sets these in its `theme.toml` under `[metrics]` and `[animation]`;
//! a user overrides individual keys under `[theme.metrics]` and
//! `[theme.animation]` in the WM configuration. Every value is optional in both
//! places, and unknown keys are rejected, so a typo is an error rather than a
//! silently ignored setting.

use serde::{Deserialize, Serialize};

/// Declares a group of metrics: the concrete struct, its all-optional patch,
/// and the merge. One list of field names is the whole source of truth, so a
/// field cannot be added to the struct and forgotten by the merge.
macro_rules! metrics_group {
    (
        $(#[$meta:meta])*
        $name:ident, $patch:ident, $patch_doc:literal, {
            $(
                $(#[$field_meta:meta])*
                $field:ident: $ty:ty = $default:expr
            ),* $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        pub struct $name {
            $(
                $(#[$field_meta])*
                pub $field: $ty,
            )*
        }

        impl Default for $name {
            fn default() -> Self {
                Self {
                    $( $field: $default, )*
                }
            }
        }

        impl $name {
            /// Apply every field the patch sets, leaving the rest alone.
            pub fn apply(&mut self, patch: &$patch) {
                $(
                    if let Some(value) = patch.$field {
                        self.$field = value;
                    }
                )*
            }
        }

        #[doc = $patch_doc]
        #[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        pub struct $patch {
            $(
                $(#[$field_meta])*
                pub $field: Option<$ty>,
            )*
        }
    };
}

metrics_group! {
    /// The bar: its padding, the box each module's glyph is drawn in, and how
    /// much room a hover pill adds around an item.
    Bar, BarPatch, "Overrides for [`Bar`].", {
        /// Padding a text module keeps on each side.
        padding: f64 = 9.0,
        /// Font size for the smaller bar labels (workspace numbers, layout name
        /// and the text fallbacks of the icon modules). The bar's own
        /// `font_size` from `[bar]` is used for the clock, the launcher button
        /// and the application menu.
        small_font_size: f64 = 10.5,
        /// Square every status, tray and dock glyph is rasterised into.
        glyph: f64 = 18.0,
        /// Gap between modules that draw repeated items: workspace pills, tray
        /// icons, and the separator between the dock's own items.
        item_gap: f64 = 8.0,
        /// How far a hover pill extends past its item on each side.
        hover_padding: f64 = 4.0,
        /// A hovered item's pill radius, as a fraction of the pill's short
        /// side. `0.5` is a capsule, `0.0` a rectangle.
        hover_radius: f64 = 0.5,
        /// Gap between an icon and the label beside it.
        icon_label_gap: f64 = 4.0,
        /// Width of one workspace pill before its gap.
        workspace_pill: f64 = 21.0,
        /// The start button's logo is this many times the glyph box.
        start_scale: f64 = 1.4,
        /// Running-application indicator size, as a fraction of the glyph box.
        indicator_focused: f64 = 0.22,
        /// The same indicator for an application that is running but not
        /// focused.
        indicator_inactive: f64 = 0.15,
        /// Width of the rim around the bar, in logical pixels.
        outline_width: f64 = 1.0,
        /// Opacity of an icon whose device is present but not usable, such as a
        /// Bluetooth radio that is blocked or an Ethernet port without a link.
        dim_opacity: f64 = 0.4,
        /// Opacity of an icon for something that is switched off by the user.
        off_opacity: f64 = 0.45,
        /// Opacity of an icon for a muted output.
        muted_opacity: f64 = 0.5,
        /// Opacity of a docked application that is pinned but not running.
        pinned_opacity: f64 = 0.7,
    }
}

metrics_group! {
    /// The launcher: window size, row geometry, the search field, the letter
    /// index and the scrollbar.
    Launcher, LauncherPatch, "Overrides for [`Launcher`].", {
        /// Width of the list area, before the letter column.
        width: f64 = 460.0,
        /// Results visible at once.
        rows: usize = 10,
        /// Height of one result row, and of the search field above the list.
        row_height: f64 = 25.0,
        /// Height of the alphabet-section band between the search field and the
        /// first row.
        header_height: f64 = 18.0,
        /// Width of the letter column.
        alphabet_width: f64 = 22.0,
        /// The letter column never gets narrower than this.
        alphabet_min_width: f64 = 12.0,
        /// Font size of the letter column.
        alphabet_font_size: f64 = 9.0,
        /// The letter column's font never gets smaller than this.
        alphabet_min_font_size: f64 = 8.0,
        /// Vertical step between letters, as a fraction of the font size.
        alphabet_step: f64 = 0.9,
        /// Inset of the letter track from the top and bottom of the list.
        alphabet_inset: f64 = 4.0,
        /// Font size of the search field and the result rows.
        font_size: f64 = 10.0,
        /// Section label size, as a fraction of `font_size`.
        section_font_scale: f64 = 0.9,
        /// Result count size, as a fraction of `font_size`.
        count_font_scale: f64 = 0.85,
        /// Inset of the result count from the right edge.
        count_inset: f64 = 10.0,
        /// Application icon in a result row.
        icon_size: f64 = 18.0,
        /// Gap between a row's icon and its label.
        icon_gap: f64 = 6.0,
        /// Width of the text caret in the search field.
        caret_width: f64 = 2.0,
        /// Caret height, as a fraction of the font size.
        caret_height_scale: f64 = 1.1,
        /// Gap between the typed text and the caret.
        caret_gap: f64 = 2.0,
        /// Width of the scrollbar track.
        scrollbar_width: f64 = 6.0,
        /// The scrollbar never gets narrower or closer to the edge than this.
        scrollbar_min: f64 = 3.0,
        /// Gap above and below the scrollbar track.
        scrollbar_gap: f64 = 4.0,
        /// Shortest the scrollbar thumb can be when the list is scrolled off.
        scrollbar_min_thumb: f64 = 16.0,
        /// Gutter at the right edge that always scrolls instead of selecting a
        /// row, so a row hit cannot fall through to the wrong row.
        scroll_hit_width: f64 = 20.0,
        /// The gutter never gets narrower than this.
        scroll_hit_min: f64 = 12.0,
        /// Extra rows of height the window has, above `rows`: the search field
        /// is one, the rest is breathing room under the last row.
        extra_rows: f64 = 1.5,
    }
}

metrics_group! {
    /// The month view opened from the clock.
    Calendar, CalendarPatch, "Overrides for [`Calendar`].", {
        /// Width of one day cell.
        cell_width: f64 = 36.0,
        /// Padding on each side of the grid, and the inset of the header
        /// arrows.
        padding: f64 = 10.0,
        /// Height of the month title and its arrows.
        header_height: f64 = 34.0,
        /// Height of the weekday label row.
        weekday_height: f64 = 24.0,
        /// Height of one day row.
        row_height: f64 = 28.0,
        /// Padding below the last day row.
        bottom_padding: f64 = 14.0,
        /// Width of each header arrow button.
        button_width: f64 = 26.0,
        /// Font size of the day numbers.
        day_font_size: f64 = 10.0,
        /// Font size of the month title and the weekday labels.
        label_font_size: f64 = 9.0,
        /// Weeks shown, which is the most a month can span.
        weeks: usize = 6,
        /// The "today" pill is inset this far from its cell on each side.
        today_inset_x: f64 = 3.0,
        /// The same inset vertically.
        today_inset_y: f64 = 2.0,
    }
}

metrics_group! {
    /// The menu cascade: application menus, tray menus and launcher context
    /// menus.
    Popup, PopupPatch, "Overrides for [`Popup`].", {
        /// Height of one entry.
        row_height: f64 = 27.0,
        /// Height of a separator entry.
        separator_height: f64 = 8.0,
        /// Horizontal padding inside a level.
        padding: f64 = 14.0,
        /// Entry text size.
        font_size: f64 = 12.0,
        /// Width reserved for the submenu marker.
        arrow_width: f64 = 16.0,
        /// A level is never narrower than this.
        min_width: f64 = 130.0,
        /// Corner radius of the selection pill, as a fraction of the row
        /// height.
        selection_radius: f64 = 0.3,
        /// Inset of the selection pill from the level edge.
        selection_inset: f64 = 1.0,
        /// The selection pill is this many pixels shorter than its row.
        selection_height_inset: f64 = 2.0,
        /// Distance below the baseline of a mnemonic underline.
        mnemonic_gap: f64 = 2.0,
        /// Thickness of a mnemonic underline.
        mnemonic_width: f64 = 1.0,
    }
}

metrics_group! {
    /// The dock, whether it is its own window or drawn inside the bar.
    Dock, DockPatch, "Overrides for [`Dock`].", {
        /// Gap between item cells.
        item_gap: f64 = 8.0,
        /// How far the hover pill extends past an item on each side.
        hover_padding: f64 = 4.0,
        /// Space between the icon strip and the dock's edges.
        padding: f64 = 12.0,
        /// Running-window marker size, as a fraction of the icon.
        indicator_size: f64 = 0.22,
        /// The marker never gets smaller than this.
        indicator_min: f64 = 5.0,
        /// Font size of the window-count badge.
        badge_font_size: f64 = 8.0,
        /// The badge font never gets smaller than this.
        badge_min_font_size: f64 = 7.0,
        /// Padding inside the badge.
        badge_padding: f64 = 1.0,
        /// Width of the badge's outline.
        badge_outline: f64 = 0.5,
        /// The "+" marker's stroke is the marker size divided by this.
        plus_divisor: f64 = 3.0,
        /// Four or more windows collapse the markers and show the badge.
        overflow: usize = 4,
    }
}

metrics_group! {
    /// The title strip a tabbed or stacked container draws above its window.
    ///
    /// The strip is its own thin surface between split containers: one row
    /// for `tabbed`, one row per child for `stacked`. It follows the title
    /// paint and the palette like a window title bar does.
    Tab, TabPatch, "Overrides for [`Tab`].", {
        /// Height of one tab row in logical pixels.
        height: f64 = 26.0,
        /// Font size of a tab's title.
        font_size: f64 = 9.5,
        /// Horizontal padding inside one tab, on each side.
        padding: f64 = 8.0,
    }
}

metrics_group! {
    /// A control popup: the volume and network panels that hang off the bar.
    ///
    /// These are list-shaped rather than calendar-shaped, so they have their own
    /// group: a header row, one row per control, and a slider whose track height
    /// and knob size are what make it usable at 1x and at 2x.
    Panel, PanelPatch, "Overrides for [`Panel`].", {
        /// Width of the panel. Labels shorten to fit it rather than widening
        /// it, so a panel under the bar always hangs inside the output.
        width: f64 = 280.0,
        /// Height of the title row at the top.
        header_height: f64 = 30.0,
        /// Height of one control row.
        row_height: f64 = 30.0,
        /// Height of a gap that separates groups.
        separator_height: f64 = 8.0,
        /// Height of a section heading, including the space above it.
        heading_height: f64 = 26.0,
        /// Font size of a section heading.
        heading_font_size: f64 = 9.0,
        /// Gap between a section heading's label and the rule that follows it.
        heading_gap: f64 = 8.0,
        /// Padding on the left and right.
        padding: f64 = 12.0,
        /// Padding above and below the content.
        vertical_padding: f64 = 8.0,
        /// Font size of the title.
        title_font_size: f64 = 11.0,
        /// Font size of a row's label.
        label_font_size: f64 = 10.5,
        /// Font size of a row's value, e.g. "45%".
        value_font_size: f64 = 10.0,
        /// Width of the value column on the right.
        value_width: f64 = 42.0,
        /// Height of a slider track.
        slider_height: f64 = 4.0,
        /// Radius of the slider knob.
        knob_radius: f64 = 6.0,
        /// Gap between a row's label and its slider.
        label_gap: f64 = 8.0,
        /// Inset of a row's highlight pill from the panel edge.
        row_inset: f64 = 2.0,
        /// Opacity of a slider's filled portion, on top of whatever alpha the
        /// paint itself carries. `1.0` uses the paint as given, which is the
        /// predictable default: a theme sets the transparency in the paint.
        fill_opacity: f64 = 1.0,
        /// Opacity of a slider's empty portion, likewise on top of the paint's
        /// own alpha.
        track_opacity: f64 = 1.0,
        /// The loudest a slider can ask for, as a percentage. `100` keeps a
        /// slider at unity gain; a sound server that supports overdrive can be
        /// allowed up to 150, but the default must not be able to blow a
        /// speaker by accident.
        max_volume: f64 = 100.0,
        /// The panel is never narrower than this.
        min_width: f64 = 200.0,
        /// How much of a row's width the label column may take, as a fraction.
        /// The rest is the slider and the value column; a label wider than this
        /// is ellipsised rather than allowed to run over them.
        label_share: f64 = 0.45,
        /// Side of the square an application icon occupies in a row. `0` hides
        /// the icon column entirely.
        icon_size: f64 = 16.0,
        /// Gap between a row's icon and its label.
        icon_gap: f64 = 6.0,
        /// The narrowest a slider track may be before a label is shortened
        /// instead. This is what keeps a slider draggable in a panel that is
        /// full of long labels.
        min_track: f64 = 56.0,
    }
}

metrics_group! {
    /// The window picker the dock opens.
    Thumbnail, ThumbnailPatch, "Overrides for [`Thumbnail`].", {
        /// Preview size for one window.
        width: f64 = 150.0,
        /// Preview height.
        height: f64 = 90.0,
        /// The smallest a preview may be drawn at.
        min_width: f64 = 24.0,
        /// The smallest preview height.
        min_height: f64 = 18.0,
        /// Height of the title row under each preview.
        label_height: f64 = 18.0,
        /// The smallest the title row may be.
        min_label_height: f64 = 10.0,
        /// Gap between previews and around them.
        padding: f64 = 8.0,
        /// The smallest padding.
        min_padding: f64 = 4.0,
        /// Font size of a preview's title.
        font_size: f64 = 9.0,
    }
}

metrics_group! {
    /// The title bar and frame. The frame's own sizes (`title_height`, `side`,
    /// `bottom`, `corner_radius`) are in `[decorations]`; these are the
    /// proportions it is drawn with.
    Frame, FramePatch, "Overrides for [`Frame`].", {
        /// Corner radius used when `[decorations] corner_radius` is 0.
        fallback_radius: f64 = 9.0,
        /// The fallback radius never gets smaller than this.
        fallback_min_radius: f64 = 4.0,
        /// Title text size, as a multiple of the bar's `font_size`.
        title_font_scale: f64 = 1.15,
        /// The title text never gets smaller than this.
        title_min_font_size: f64 = 8.0,
        /// Gap between the title buttons and the title text, per side pixel.
        title_inset: f64 = 8.0,
        /// The side width is clamped to this before `title_inset` is applied,
        /// so a very thick frame does not push the title into the middle.
        title_inset_side_max: f64 = 2.0,
        /// Height of the accent underline under the pin button.
        pin_underline: f64 = 2.0,
        /// Inset of a built-in button glyph from its box, as a fraction.
        glyph_inset: f64 = 0.3,
        /// Stroke width of a built-in button glyph, as a fraction of its box.
        glyph_stroke: f64 = 0.09,
        /// Inset of the hover pill behind a title button.
        button_hover_inset: f64 = 1.0,
        /// Width of the rim along the sides and bottom of the frame.
        outline_width: f64 = 1.0,
        /// Thickness of the maximise ring drawn inside the frame.
        pulse_thickness: f64 = 2.0,
        /// The ring stops this far short of the frame edge.
        pulse_inset_margin: f64 = 1.0,
        /// Fade curve exponent of the open and close pulse.
        pulse_fade_exponent: f64 = 1.2,
        /// Ring width at the start of an open or close pulse.
        pulse_width_from: f64 = 1.0,
        /// Ring width at the end of one.
        pulse_width_to: f64 = 3.0,
        /// The same two widths for the ring that travels along the side and
        /// bottom bands.
        edge_pulse_width_from: f64 = 1.0,
        /// Width at the end of the edge ring.
        edge_pulse_width_to: f64 = 2.0,
        /// Opacity of the title-bar button glyphs when the window is not
        /// focused.
        unfocused_button_opacity: f64 = 0.55,
        /// Opacity of the pin glyph when the window is not always-on-top.
        pin_off_opacity: f64 = 0.55,
        /// Extra span the corner arc is rasterised with so the curve is not
        /// clipped.
        corner_arc_margin: f64 = 2.0,
    }
}

metrics_group! {
    /// The fallback tile drawn for an application without an icon.
    Placeholder, PlaceholderPatch, "Overrides for [`Placeholder`].", {
        /// Initial letter size, as a fraction of the tile.
        font_scale: f64 = 0.5,
    }
}

/// Corner radii in logical pixels, one per surface.
///
/// A radius belongs to a surface, not to the desktop: a square bar with a
/// rounded launcher is a design, not a mistake. Each field is optional, and an
/// absent one follows `[decorations] corner_radius` — the single value every
/// surface shared before radii became per-surface, which is why an existing
/// configuration keeps the look it had. Setting one explicitly (including
/// `0.0` for a square corner) detaches that surface from the shared value.
///
/// The *character* of the corner is not here: that is `roundness`, the
/// superellipse exponent, and it is shared by every surface because it is the
/// shape language rather than a per-element size.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Radii {
    /// The bar window itself. Zero by default: a bar along an edge is usually
    /// flush with it.
    pub bar: Option<f64>,
    /// The launcher, rounded on the edge away from the bar.
    pub launcher: Option<f64>,
    /// The month view.
    pub calendar: Option<f64>,
    /// A cascade level, rounded on whichever edges are not attached.
    pub popup: Option<f64>,
    /// The window picker.
    pub thumbnail: Option<f64>,
    /// Window frames.
    pub frame: Option<f64>,
}

impl Radii {
    /// Layer `patch` over these radii: every field it sets wins.
    pub fn merge(&mut self, patch: &Radii) {
        let pick = |a: Option<f64>, b: Option<f64>| b.or(a);
        self.bar = pick(self.bar, patch.bar);
        self.launcher = pick(self.launcher, patch.launcher);
        self.calendar = pick(self.calendar, patch.calendar);
        self.popup = pick(self.popup, patch.popup);
        self.thumbnail = pick(self.thumbnail, patch.thumbnail);
        self.frame = pick(self.frame, patch.frame);
    }
}

/// The full set of sizes, grouped by the surface they belong to.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Metrics {
    /// Distance a text baseline sits below the middle of its line, as a
    /// fraction of the font size. Shared by every label on every surface.
    pub text_baseline: f64,
    /// The superellipse exponent every rounded corner is drawn and clipped
    /// with: 2.0 is an ellipse, 2.65 the Meego/N9 curve, higher values squarer.
    pub roundness: f64,
    /// How much of an application icon's corner is cut away, as a fraction of
    /// its short side: `0.0` (the default) leaves the artwork exactly as the
    /// icon theme ships it, `0.5` is a capsule. Applied to application icons —
    /// launcher rows, dock items, tray items and window previews — not to
    /// symbolic glyphs, which are drawn shapes rather than square artwork.
    pub icon_radius: f64,
    /// Corner radii per surface, in logical pixels.
    pub radii: Radii,
    pub bar: Bar,
    pub launcher: Launcher,
    pub calendar: Calendar,
    pub popup: Popup,
    pub dock: Dock,
    pub frame: Frame,
    pub placeholder: Placeholder,
    pub thumbnail: Thumbnail,
    pub panel: Panel,
    pub tab: Tab,
}

impl Default for Metrics {
    fn default() -> Self {
        Self {
            text_baseline: 0.36,
            roundness: 2.65,
            icon_radius: 0.0,
            radii: Radii::default(),
            bar: Bar::default(),
            launcher: Launcher::default(),
            calendar: Calendar::default(),
            popup: Popup::default(),
            dock: Dock::default(),
            frame: Frame::default(),
            placeholder: Placeholder::default(),
            thumbnail: Thumbnail::default(),
            panel: Panel::default(),
            tab: Tab::default(),
        }
    }
}

impl Metrics {
    pub fn apply(&mut self, patch: &MetricsPatch) {
        if let Some(value) = patch.text_baseline {
            self.text_baseline = value;
        }
        if let Some(value) = patch.roundness {
            self.roundness = value;
        }
        if let Some(value) = patch.icon_radius {
            self.icon_radius = value;
        }
        self.radii.merge(&patch.radii);
        self.bar.apply(&patch.bar);
        self.launcher.apply(&patch.launcher);
        self.calendar.apply(&patch.calendar);
        self.popup.apply(&patch.popup);
        self.dock.apply(&patch.dock);
        self.frame.apply(&patch.frame);
        self.placeholder.apply(&patch.placeholder);
        self.thumbnail.apply(&patch.thumbnail);
        self.panel.apply(&patch.panel);
        self.tab.apply(&patch.tab);
    }
}

/// Overrides for [`Metrics`]; every field that is present wins.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MetricsPatch {
    pub text_baseline: Option<f64>,
    pub roundness: Option<f64>,
    pub icon_radius: Option<f64>,
    pub radii: Radii,
    pub bar: BarPatch,
    pub launcher: LauncherPatch,
    pub calendar: CalendarPatch,
    pub popup: PopupPatch,
    pub dock: DockPatch,
    pub frame: FramePatch,
    pub placeholder: PlaceholderPatch,
    pub thumbnail: ThumbnailPatch,
    pub panel: PanelPatch,
    pub tab: TabPatch,
}

metrics_group! {
    /// One short-lived pulse of a surface under the pointer: the disc that
    /// grows out of a click, and the ring around it.
    Flash, FlashPatch, "Overrides for [`Flash`].", {
        /// How long the pulse lasts.
        duration: u64 = 360,
        /// Fade curve exponent.
        fade_exponent: f64 = 1.4,
        /// Disc radius when the pulse starts.
        radius_from: f64 = 4.0,
        /// Disc radius when it ends.
        radius_to: f64 = 25.0,
        /// Radius of the ring, as a fraction of the disc.
        ring_ratio: f64 = 0.72,
        /// Ring stroke width.
        ring_width: f64 = 2.0,
        /// Alpha of the disc at its brightest.
        disc_alpha: u8 = 150,
        /// Alpha of the ring at its brightest.
        ring_alpha: u8 = 220,
    }
}

metrics_group! {
    /// A ring animation: the frame pulses, and the overlay rings used for a
    /// window that has no frame to draw into.
    Ring, RingPatch, "Overrides for [`Ring`].", {
        /// How long the animation lasts.
        duration: u64 = 180,
        /// Ring thickness at its thickest.
        thickness: f64 = 3.0,
        /// How far the ring travels inward.
        inset: f64 = 0.0,
        /// Fade curve exponent.
        fade_exponent: f64 = 1.2,
        /// Width of the ring at the start.
        width_from: f64 = 1.0,
        /// Width of the ring at the end, for the fading variants.
        width_to: f64 = 3.0,
    }
}

/// Animation timings and the few proportions that only make sense with them.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Animations {
    /// The click pulse on the bar, the dock, a menu row and a title button.
    pub flash: Flash,
    /// A window appearing.
    pub open: Ring,
    /// A window closing.
    pub close: Ring,
    /// A window being maximised or restored.
    pub maximize: Ring,
    /// A window gaining focus.
    pub focus: Ring,
}

impl Default for Animations {
    fn default() -> Self {
        Self {
            flash: Flash::default(),
            open: Ring {
                duration: 180,
                thickness: 3.0,
                inset: 0.0,
                ..Ring::default()
            },
            close: Ring {
                duration: 190,
                thickness: 2.0,
                inset: 6.0,
                ..Ring::default()
            },
            maximize: Ring {
                duration: 260,
                thickness: 2.0,
                inset: 5.0,
                ..Ring::default()
            },
            focus: Ring {
                duration: 140,
                thickness: 0.0,
                inset: 0.0,
                ..Ring::default()
            },
        }
    }
}

impl Animations {
    pub fn apply(&mut self, patch: &AnimationsPatch) {
        self.flash.apply(&patch.flash);
        self.open.apply(&patch.open);
        self.close.apply(&patch.close);
        self.maximize.apply(&patch.maximize);
        self.focus.apply(&patch.focus);
    }

    /// The click pulse's duration, as a value to compare against.
    pub fn flash_duration(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.flash.duration)
    }

    /// A ring animation's duration, as a value to compare against.
    pub fn ring_duration(ring: &Ring) -> std::time::Duration {
        std::time::Duration::from_millis(ring.duration)
    }

    /// The longest a stale decoration damage baseline is worth keeping.
    ///
    /// A baseline only pays for itself while something is animating; after the
    /// longest animation has certainly finished, it is released.
    pub fn longest(&self) -> std::time::Duration {
        let longest = [
            self.flash.duration,
            self.open.duration,
            self.close.duration,
            self.maximize.duration,
            self.focus.duration,
        ]
        .into_iter()
        .max()
        .unwrap_or(0);
        std::time::Duration::from_millis(longest)
    }
}

/// Overrides for [`Animations`]; every field that is present wins.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AnimationsPatch {
    pub flash: FlashPatch,
    pub open: RingPatch,
    pub close: RingPatch,
    pub maximize: RingPatch,
    pub focus: RingPatch,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_patch_only_changes_what_it_sets() {
        let mut metrics = Metrics::default();
        let patch: MetricsPatch =
            toml::from_str("[bar]\npadding = 4.0\n\n[launcher]\nrows = 3\n").expect("patch parses");
        metrics.apply(&patch);

        assert_eq!(metrics.bar.padding, 4.0);
        assert_eq!(metrics.launcher.rows, 3);
        // Everything else keeps its built-in value.
        assert_eq!(metrics.bar.glyph, Metrics::default().bar.glyph);
        assert_eq!(
            metrics.launcher.font_size,
            Metrics::default().launcher.font_size
        );
    }

    #[test]
    fn an_unknown_metric_is_an_error() {
        assert!(toml::from_str::<MetricsPatch>("[bar]\npad = 4.0\n").is_err());
        assert!(toml::from_str::<MetricsPatch>("[nope]\nx = 1.0\n").is_err());
    }

    #[test]
    fn the_longest_animation_covers_every_ring() {
        let animations = Animations::default();
        assert_eq!(
            animations.longest(),
            std::time::Duration::from_millis(360),
            "the click flash is the longest"
        );
    }

    #[test]
    fn the_animation_patch_layers() {
        let mut animations = Animations::default();
        let patch: AnimationsPatch =
            toml::from_str("[close]\nduration = 90\ninset = 2.0\n").expect("patch parses");
        animations.apply(&patch);
        assert_eq!(animations.close.duration, 90);
        assert_eq!(animations.close.inset, 2.0);
        assert_eq!(animations.close.thickness, 2.0);
        assert_eq!(animations.flash.duration, 360);
    }
}
