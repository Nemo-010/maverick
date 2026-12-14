//! The edge bar, its modules, and the launcher.
//!
//! The bar is a `_NET_WM_WINDOW_TYPE_DOCK` window owned by the WM. It publishes
//! `_NET_WM_STRUT_PARTIAL`, so tiled and maximized windows stop below it, and it
//! is drawn entirely by us: an SVG background rasterised at the output scale,
//! then glyphs at the same scale.
//!
//! Modules are trait objects picked by name from the config, so enabling,
//! disabling and reordering them is a config edit and not a code change.
//! Everything a module reads comes through [`ModuleCtx`], which is what keeps
//! the bar from holding a reference back into the WM.

use std::collections::HashMap;
use std::ffi::CString;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use image::imageops;
use resvg::tiny_skia;
use x11rb::protocol::xproto::{
    ChangeWindowAttributesAux, ConfigureWindowAux, ConnectionExt as _, CreateWindowAux, EventMask,
    Window,
};

use crate::config::{Config, DockPosition, LayoutMode};
use crate::damage::upload_raster_diff;
use crate::decor::blit;
use crate::text::TextEngine;
use crate::theme::{Raster, Roundness, Theme};
use crate::wm::{BarContext, Wm};
use crate::x11::X11;

/// `strftime` format used by the clock when the config does not name one.
const DEFAULT_CLOCK_FORMAT: &str = "%a %d %b %H:%M";

pub trait Module {
    fn name(&self) -> &'static str;

    /// Width wanted, in device pixels.
    fn measure(&self, ctx: &ModuleCtx<'_>) -> u16;

    fn draw(&self, ctx: &ModuleCtx<'_>, canvas: &mut Raster, x: i32, width: u16);

    /// True when the module's visible state changed and the bar must repaint.
    fn update(&mut self, _now: SystemTime) -> bool {
        false
    }

    fn click(&mut self, _offset: i32, _width: u16, _ctx: &ModuleCtx<'_>) -> Option<ClickAction> {
        None
    }

    /// Whether a right click on this module opens its panel.
    ///
    /// A module that has one action per button says so here, and then gets the
    /// right button as `ContextMenu` in [`ModuleCtx::tray_button`]. Every other
    /// module keeps the old behaviour, where the right button is not its
    /// business.
    fn opens_panel(&self) -> bool {
        false
    }

    /// Images this module needs drawn, keyed by name, rasterised at `size`.
    ///
    /// A module cannot rasterise by itself: the theme needs `&mut`, and the
    /// tray needs its own icon cache. Collecting them once per paint keeps both
    /// out of the draw path.
    fn glyphs(&self, _size: u16) -> Vec<(String, Raster)> {
        Vec::new()
    }

    /// The tray host, when this module owns one. The bar uses it for menus
    /// that arrive asynchronously after a right click.
    fn tray_host(&self) -> Option<crate::tray::TrayHost> {
        None
    }

    fn xembed_host(&self) -> Option<crate::xembed::XEmbedHost> {
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClickAction {
    ToggleLauncher,
    FocusWorkspace(usize),
    /// Run a shell command (a status icon that controls hardware).
    Run(String),
    /// Run a shell command that changes a device's state, then re-read the
    /// monitors: a toggle is asynchronous, and the bar must not sit on the old
    /// state until its next poll.
    RunDevice(String),
    /// Mute or unmute the default output, through the sound monitor so the bar
    /// and the sound server cannot disagree.
    ToggleMute,
    /// Open the focused application's menu at one of its top-level entries.
    /// `offset` is that button's left edge inside the module, in device pixels,
    /// so the popup can be hung under the button that was clicked.
    OpenAppMenu {
        entry: usize,
        offset: i32,
    },
    /// Open the clock's month view under the clock module.
    ToggleCalendar,
    /// Keep the display awake, or let the saved timeouts take over again.
    ToggleCaffeine,
    /// Focus (or minimize) a running dock window from the integrated dock.
    DockWindow(Window),
    /// Open (or close) a control panel that hangs under the module, identified
    /// by its kind so the same panel can be found again.
    TogglePanel(&'static str),
}

/// Whether a click with this button belongs to the module at all.
///
/// The tray owns all three buttons (activate, secondary, context menu), and the
/// dock uses the right one for a window's own menu. Any other module is a
/// switch: the primary button acts on it. It also gets the right button when it
/// has a panel behind it, which is the "left switches it, right opens it" split.
/// The middle button is nobody's.
fn module_accepts(button: crate::tray::TrayClick, name: &str, opens_panel: bool) -> bool {
    // The tray takes every button (activate, secondary, context menu, wheel) and
    // the dock takes the lot as well; their own code decides what each means.
    if matches!(name, "tray" | "dock") {
        return true;
    }
    match button {
        crate::tray::TrayClick::Activate => true,
        crate::tray::TrayClick::ContextMenu => opens_panel,
        crate::tray::TrayClick::SecondaryActivate | crate::tray::TrayClick::Scroll { .. } => false,
    }
}

/// Whether this click is the one that opens a panel rather than switching the
/// device itself.
///
/// The bar routes the right button to a module only when it has a panel behind
/// it (see [`Module::opens_panel`]), so a module's click can tell the two apart
/// with this and give the button the meaning a status icon is expected to have:
/// left switches the thing, right opens what it is.
fn opens_panel_click(ctx: &ModuleCtx<'_>) -> bool {
    ctx.tray_button == crate::tray::TrayClick::ContextMenu
}

pub struct ModuleCtx<'a> {
    pub text: &'a TextEngine,
    pub theme: &'a Theme,
    pub bar: &'a BarContext,
    pub scale: f64,
    /// The bar's text size, from `[bar] font_size`. The larger bar labels use
    /// it; the smaller ones use the theme's `metrics.bar.small_font_size`.
    pub font_size: f32,
    /// Bar thickness in device pixels: the window height on a horizontal bar,
    /// the window width on a vertical one.
    pub height: i32,
    /// True for a left or right bar, where modules are stacked along y.
    pub vertical: bool,
    pub clock: String,
    /// Which mouse button started the click, for modules that have more than
    /// one action per item.
    pub tray_button: crate::tray::TrayClick,
    /// The click in root coordinates, for protocols that ask for a screen
    /// position rather than just a button.
    pub pointer: (i32, i32),
    /// Theme assets rasterised this frame, so modules that only hold `&Theme`
    /// can still draw them. Rasterising needs `&mut Theme` and happens once in
    /// [`Bar::paint`].
    pub glyphs: &'a HashMap<String, Raster>,
    /// Top-level entries of the focused application's menu bar, ready to draw.
    /// Empty when the application publishes none.
    pub appmenu: &'a [crate::appmenu::MenuEntry],
}

pub struct Bar {
    window: Window,
    /// Which output this bar belongs to. Everything it draws is scaled by that
    /// output's own factor, so a bar on a 1x monitor is not drawn at 2x.
    output_index: usize,
    /// Sizes and animations, copied from the theme. A bar keeps its own copy
    /// so hit testing and pointer handling do not need the theme threaded
    /// through them; `tick` refreshes it, so a hot-reloaded theme takes effect
    /// on the next pass.
    metrics: crate::theme::Metrics,
    animations: crate::theme::Animations,
    /// Corner radii in device pixels for this output, resolved by the theme.
    /// The bar keeps its own copy for the same reason it keeps the metrics:
    /// popup creation does not thread a theme through.
    radius_launcher: u16,
    radius_calendar: u16,
    radius_popup: u16,
    radius_thumbnail: u16,
    /// Which edge of the output the bar is attached to.
    position: DockPosition,
    /// Thickness of the bar, in device pixels: its height on a horizontal
    /// edge, or its width on a vertical one.
    height_px: u16,
    /// Margin between the output's edge and the bar, in device pixels.
    margin_px: u16,
    scale: f64,
    modules: Vec<Box<dyn Module>>,
    /// Width each module got in the last layout, so hit testing and drawing
    /// agree even for content-sized modules. A spacer stores the gap it
    /// absorbed, not the zero it measured.
    widths: Vec<u16>,
    /// Left edge of each module in the last layout. The centre group is not a
    /// sum of the widths before it, so the offsets have to be kept explicitly.
    positions: Vec<i32>,
    /// The `strftime` format the clock is rendered with.
    clock_format: String,
    menu: Option<Menu>,
    /// The focused application's menu bar, and the model behind it.
    appmenu: AppMenuState,
    /// The open cascade for one of that menu bar's entries.
    popup: Option<crate::popup::Popup>,
    /// The month view opened from the clock.
    calendar: Option<Calendar>,
    /// A control panel hanging under a module: volume, network.
    panel: Option<crate::panel::Panel>,

    /// The generations the open panel was built from, so `tick` knows when to
    /// rebuild it without comparing every row.
    panel_sound_generation: u64,
    panel_network_generation: u64,
    /// The module the pointer is over when a wheel event arrives, so a wheel
    /// over the volume indicator steps it.
    scroll_target: Option<(usize, i32, u16)>,
    /// Generations of the background monitors this bar has drawn, and whether
    /// one of them moved since the last paint.
    monitor_network_generation: u64,
    monitor_sound_generation: u64,
    dirty_monitors: bool,
    /// The explicitly requested close-window picker.
    thumbnails: Option<ThumbPopup>,
    /// True when the thumbnail picker is being used to close a window.
    thumb_close: bool,
    /// Where the next DBusMenu context menu should open, in root coordinates.
    pending_tray_menu: Option<(i16, i16)>,
    /// The item that owns the currently open DBusMenu.
    tray_menu_id: Option<String>,
    launcher_pending: Option<String>,
    /// Whether launcher rows show application icons.
    launcher_icons: bool,
    /// Whether the sound panel shows an icon for each application. Off by
    /// default in neither case: both follow `icons` in their module options.
    sound_icons: bool,
    popup_pending: Option<(usize, String)>,
    /// What opened the cascade, so a second click on the same app-menu button
    /// closes it, and a launcher context click knows which desktop entry it is
    /// acting on.
    popup_source: Option<PopupSource>,
    dock_context: Option<DockContext>,
    last_canvas: Option<Raster>,
    /// Buffer reused for the next bar render. Swapped with `last_canvas` after
    /// each upload so a hovering pointer does not allocate a full bar per event.
    scratch: Option<Raster>,
    click_flash: Option<ClickFlash>,
    /// Rounded hover pill beneath the bar item under the pointer, in bar
    /// coordinates. Recomputed on motion so it follows the layout.
    hover: Option<(i32, i32, u16, u16)>,
    geometry: (i16, i16, u16, u16),
}

/// What an open popup belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PopupSource {
    /// A top-level entry of the focused application's menu bar.
    AppMenu(usize),
    /// A launcher row's context menu, holding an index into `Menu::entries`.
    Launcher(usize),
    /// A `com.canonical.dbusmenu` tree fetched for a tray item.
    Tray,
    /// The shared application context menu, opened from the dock.
    Dock,
}

#[derive(Clone, Copy)]
enum DockAction {
    Keep,
    Close,
    Pick,
}

#[derive(Debug, Clone)]
struct DockContext {
    entry: crate::desktop::DesktopEntry,
    pinned: bool,
    windows: Vec<Window>,
    thumbnail_anchor: (i16, i16),
    position: DockPosition,
}

/// A short pulse at the last activated position in the bar.
struct ClickFlash {
    point: (i32, i32),
    started: Instant,
}

/// The focused application's menu, and where it comes from.
///
/// The bar owns this rather than the `appmenu` module: a module is a renderer
/// that reads a snapshot out of [`ModuleCtx`], and the popup needs the same tree
/// the module draws. Keeping the provider here is what lets both see one model.
struct AppMenuState {
    host: crate::appmenu::AppMenuHost,
    /// The application whose menu is loaded, read off the focused window.
    target: Option<crate::appmenu::Target>,
    /// The window `target` was read from, so it is only re-read on focus change.
    window: Option<Window>,
    entries: Vec<crate::appmenu::MenuEntry>,
    /// The provider's generation at the last read, so a repaint only happens on
    /// a real change.
    generation: u64,
}

impl AppMenuState {
    fn new() -> Self {
        Self {
            // Starting never fails: an unavailable bus leaves an empty menu.
            host: crate::appmenu::AppMenuHost::start()
                .expect("AppMenuHost::start is infallible by construction"),
            target: None,
            window: None,
            entries: Vec::new(),
            generation: 0,
        }
    }
}

impl Bar {
    /// A bar for one output, placed along that output's top edge.
    pub fn new(wm: &mut Wm, output_index: usize) -> Result<Self> {
        let scale = output_scale(wm, output_index);
        let height_px = scaled_height(wm.config.bar.height, scale);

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
                        | EventMask::PROPERTY_CHANGE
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
            .set_string(window, wm.x11.atoms.net_wm_name, "maverick bar")?;
        wm.x11
            .set_cardinals(window, wm.x11.atoms.maverick_bar, &[1])?;

        wm.x11.conn.map_window(window)?;

        let modules = build_modules(&wm.config);
        let count = modules.len();
        let bar_clock_format = clock_format(wm.config.bar.module_options.get("clock"));
        let launcher_icons = launcher_icons_enabled(wm.config.bar.module_options.get("launcher"));
        let sound_icons = module_icons_enabled(wm.config.bar.module_options.get("sound"));

        let mut bar = Self {
            window,
            metrics: wm.theme.metrics,
            animations: wm.theme.animations,
            radius_launcher: wm.theme.radius_launcher(scale),
            radius_calendar: wm.theme.radius_calendar(scale),
            radius_popup: wm.theme.radius_popup(scale),
            radius_thumbnail: wm.theme.radius_thumbnail(scale),
            output_index,
            position: wm.config.bar.position,
            height_px,
            margin_px: 0,
            scale,
            modules,
            widths: vec![0; count],
            positions: vec![0; count],
            clock_format: bar_clock_format,
            menu: None,
            appmenu: AppMenuState::new(),
            popup: None,
            calendar: None,
            panel: None,
            panel_sound_generation: 0,
            panel_network_generation: 0,
            scroll_target: None,
            monitor_network_generation: 0,
            monitor_sound_generation: 0,
            dirty_monitors: false,
            thumbnails: None,
            thumb_close: false,
            pending_tray_menu: None,
            tray_menu_id: None,
            launcher_pending: None,
            launcher_icons,
            sound_icons,
            popup_pending: None,
            popup_source: None,
            dock_context: None,
            last_canvas: None,
            scratch: None,
            click_flash: None,
            hover: None,
            geometry: (0, 0, wm.x11.width, height_px),
        };

        bar.place(wm, wm.config.bar.margin)?;
        bar.publish_strut(&wm.x11)?;
        bar.paint(wm)?;

        Ok(bar)
    }

    fn place(&mut self, wm: &Wm, margin_logical: u16) -> Result<()> {
        let margin = ((f64::from(margin_logical) * self.scale).round() as i16).max(0);

        let (ox, oy, ow, oh) = wm
            .outputs
            .get(self.output_index)
            .map(|output| (output.x, output.y, output.width, output.height))
            .unwrap_or((0, 0, wm.x11.width, wm.x11.height));

        self.position = wm.config.bar.position;
        let (x, y, width, height) = bar_rect(self.position, ox, oy, ow, oh, margin, self.height_px);

        self.margin_px = margin.max(0) as u16;
        self.hover = None;
        self.geometry = (x, y, width, height);
        // Moving or resizing a window discards the pixels we uploaded before
        // the change; the next paint must upload the whole surface.
        self.last_canvas = None;

        wm.x11.conn.configure_window(
            self.window,
            &ConfigureWindowAux::new()
                .x(i32::from(x))
                .y(i32::from(y))
                .width(u32::from(width))
                .height(u32::from(height)),
        )?;

        // A bar is square by default, so this is one rectangle and one
        // request; a theme that rounds it gets the same curve the outline on
        // top of it is drawn with.
        if let Err(err) = maverick_ui::shape::squircle_window(
            &wm.x11.conn,
            self.window,
            width,
            height,
            maverick_ui::shape::Corners::all(wm.theme.radius_bar(self.scale)),
            wm.theme.roundness(),
        ) {
            tracing::warn!(%err, "cannot shape the bar");
        }

        Ok(())
    }

    fn vertical(&self) -> bool {
        self.position.is_vertical()
    }

    /// The point just outside the bar where a popup should start, measured
    /// along the bar from its origin.
    fn popup_anchor(&self, along: i32) -> (i16, i16) {
        let (x, y, width, height) = self.geometry;
        match self.position {
            DockPosition::Top => (
                x.saturating_add(along as i16),
                y.saturating_add(height as i16),
            ),
            DockPosition::Bottom => (x.saturating_add(along as i16), y),
            DockPosition::Left => (
                x.saturating_add(width as i16),
                y.saturating_add(along as i16),
            ),
            DockPosition::Right => (x, y.saturating_add(along as i16)),
        }
    }

    /// Axis coordinate of a pointer event: x on a horizontal bar, y on a
    /// vertical one.
    fn axis(&self, x: i32, y: i32) -> i32 {
        if self.vertical() { y } else { x }
    }

    /// Reserve the bar's thickness on its edge. A bar drawn over an existing
    /// panel still has to make tiled/maximized windows stop at it.
    fn publish_strut(&self, x11: &X11) -> Result<()> {
        let strut = bar_strut(self.position, self.geometry, x11.width, x11.height);
        x11.set_cardinals(self.window, x11.atoms.net_wm_strut_partial, &strut)?;
        Ok(())
    }

    pub fn on_outputs_changed(&mut self, wm: &mut Wm) -> Result<()> {
        if self.output_index >= wm.outputs.len() {
            return Ok(());
        }

        self.scale = output_scale(wm, self.output_index);
        self.height_px = scaled_height(wm.config.bar.height, self.scale);

        self.place(wm, wm.config.bar.margin)?;
        self.publish_strut(&wm.x11)?;
        self.paint(wm)?;
        Ok(())
    }

    /// Destroy the bar's windows. Called when its output goes away.
    pub fn destroy(&mut self, x11: &X11) {
        self.close_launcher(x11);
        self.close_appmenu(x11);
        let _ = x11.conn.destroy_window(self.window);
        x11.flush();
    }

    /// Which output this bar is on.
    pub fn output_index(&self) -> usize {
        self.output_index
    }

    pub fn contains(&self, window: Window) -> bool {
        window == self.window
            || self
                .panel
                .as_ref()
                .is_some_and(|panel| panel.contains(window))
            || self.menu.as_ref().is_some_and(|menu| menu.window == window)
            || self
                .popup
                .as_ref()
                .is_some_and(|popup| popup.contains(window))
            || self
                .calendar
                .as_ref()
                .is_some_and(|calendar| calendar.contains(window))
            || self
                .thumbnails
                .as_ref()
                .is_some_and(|thumbnails| thumbnails.window == window)
    }

    /// Thickness and margin the bar reserves on its edge, in device pixels.
    /// These are relative to the output, not root coordinates: adding the
    /// output's own origin again would push windows far down on a second
    /// monitor.
    fn reserved(&self) -> (u16, u16, u16, u16) {
        let thickness = self.height_px.saturating_add(self.margin_px);
        match self.position {
            DockPosition::Top => (0, 0, thickness, 0),
            DockPosition::Bottom => (0, 0, 0, thickness),
            DockPosition::Left => (thickness, 0, 0, 0),
            DockPosition::Right => (0, thickness, 0, 0),
        }
    }

    pub fn reserved_left(&self) -> u16 {
        self.reserved().0
    }

    pub fn reserved_right(&self) -> u16 {
        self.reserved().1
    }

    pub fn reserved_top(&self) -> u16 {
        self.reserved().2
    }

    pub fn reserved_bottom(&self) -> u16 {
        self.reserved().3
    }

    pub fn launcher_open(&self) -> bool {
        self.menu.is_some()
    }

    /// The WM uses a short poll interval while this pulse is animating.
    pub fn animation_active(&self) -> bool {
        let a = self.animations;

        self.click_flash
            .as_ref()
            .is_some_and(|flash| flash.started.elapsed() < a.flash_duration())
            || self
                .menu
                .as_ref()
                .is_some_and(|menu| menu.flash.is_some() || menu.close_at.is_some())
            || self
                .popup
                .as_ref()
                .is_some_and(|popup| popup.animation_pending())
            || self
                .calendar
                .as_ref()
                .is_some_and(|calendar| calendar.flash_active())
    }

    /// The launcher window, when it is open.
    pub fn menu_window(&self) -> Option<Window> {
        self.menu.as_ref().map(|menu| menu.window)
    }

    /// Follow the pointer over the launcher. Returns true when it repainted.
    pub fn menu_hover(&mut self, wm: &mut Wm, window: Window, x: i32, y: i32) -> Result<bool> {
        if matches!(self.popup_source, Some(PopupSource::Launcher(_))) {
            return Ok(false);
        }
        let Some(menu) = self.menu.as_mut() else {
            return Ok(false);
        };

        if menu.window != window || !menu.hover(x, y) {
            return Ok(false);
        }

        self.paint_menu(wm)?;
        wm.x11.flush();
        Ok(true)
    }

    /// Scroll the launcher result list by wheel clicks.
    pub fn scroll(&mut self, wm: &mut Wm, delta: isize) -> Result<bool> {
        // Wheel over a module that has a volume steps it; that is what a
        // scroll wheel over a volume indicator is for.
        if let Some((index, _, _)) = self.scroll_target {
            if self
                .modules
                .get(index)
                .is_some_and(|module| module.name() == "sound")
                && let Some(host) = wm.sound.as_ref()
            {
                let step = if delta < 0 { 5 } else { -5 };
                host.send(crate::sound::Command::Step(step));
                return Ok(true);
            }
        }

        let Some(menu) = self.menu.as_mut() else {
            return Ok(false);
        };

        if !menu.scroll_by(delta) {
            return Ok(false);
        }

        self.paint_menu(wm)?;
        wm.x11.flush();
        Ok(true)
    }

    pub fn menu_release(&mut self, window: Window) {
        if let Some(menu) = self.menu.as_mut()
            && menu.window == window
        {
            menu.scroll_drag = None;
        }
    }

    /// The pointer left the launcher: clear the highlight.
    pub fn menu_leave(&mut self, wm: &mut Wm, window: Window) -> Result<bool> {
        if matches!(self.popup_source, Some(PopupSource::Launcher(_))) {
            return Ok(false);
        }
        let Some(menu) = self.menu.as_mut() else {
            return Ok(false);
        };

        if menu.window != window || !menu.leave() {
            return Ok(false);
        }

        self.paint_menu(wm)?;
        wm.x11.flush();
        Ok(true)
    }

    /// Open or close the launcher. The desktop index is built here, on request,
    /// never in the background.
    pub fn toggle_launcher(&mut self, x11: &X11, _config: &crate::config::Config) {
        let m = self.metrics;

        // The launcher, the application menu and the calendar are popups over
        // the same bar; only one may be open.
        self.close_appmenu(x11);
        self.close_calendar(x11);
        self.close_thumbnails(x11);

        if self.menu.is_some() {
            self.close_launcher(x11);
            return;
        }

        let width = ((460.0 + m.launcher.alphabet_width) * self.scale)
            .round()
            .max(1.0) as u16;
        let height = (((m.launcher.rows as f64 + 1.5) * 25.0 + m.launcher.header_height)
            * self.scale)
            .round()
            .max(1.0) as u16;
        let (x, y, bar_width, bar_height) = self.geometry;
        let (x, y) = match self.position {
            DockPosition::Top => (x, y.saturating_add(bar_height as i16)),
            DockPosition::Bottom => (x, y.saturating_sub(height as i16)),
            DockPosition::Left => (x.saturating_add(bar_width as i16), y),
            DockPosition::Right => (x.saturating_sub(width as i16), y),
        };
        let max_x = (i32::from(x11.width) - i32::from(width)).max(0);
        let max_y = (i32::from(x11.height) - i32::from(height)).max(0);
        let x = i32::from(x).clamp(0, max_x) as i16;
        let y = i32::from(y).clamp(0, max_y) as i16;

        match Menu::open(
            x11,
            (x, y, width, height),
            self.scale,
            self.radius_launcher,
            self.launcher_icons,
            self.metrics,
            self.animations,
        ) {
            Ok(menu) => self.menu = Some(menu),
            Err(err) => tracing::warn!(%err, "cannot open the launcher"),
        }
    }

    fn toggle_calendar(&mut self, wm: &mut Wm, anchor: (i16, i16)) -> Result<()> {
        self.close_appmenu(&wm.x11);
        if self.close_calendar(&wm.x11) {
            return Ok(());
        }
        self.close_launcher(&wm.x11);

        match Calendar::open(
            &wm.x11,
            anchor,
            self.scale,
            self.radius_calendar,
            self.metrics,
            self.animations,
        ) {
            Ok(calendar) => {
                self.calendar = Some(calendar);
                self.paint_calendar(wm)?;
                wm.x11.flush();
            }
            Err(err) => tracing::warn!(%err, "cannot open the calendar"),
        }

        Ok(())
    }

    fn close_thumbnails(&mut self, x11: &X11) {
        self.thumb_close = false;
        if let Some(thumbnails) = self.thumbnails.take() {
            let _ = x11.conn.destroy_window(thumbnails.window);
            x11.flush();
        }
    }

    pub fn handles_pointer(&self, window: Window) -> bool {
        window == self.window
            || self
                .panel
                .as_ref()
                .is_some_and(|panel| panel.contains(window))
            || self
                .calendar
                .as_ref()
                .is_some_and(|calendar| calendar.contains(window))
            || self
                .thumbnails
                .as_ref()
                .is_some_and(|thumbnails| thumbnails.window == window)
    }

    /// Update the bar's hover pill and application-menu cascade.
    pub fn pointer_motion(&mut self, wm: &mut Wm, window: Window, x: i32, y: i32) -> Result<bool> {
        // A slider drag follows the pointer even when it leaves the row, so the
        // panel sees motion before anything else.
        let drag_action = self.panel.as_mut().and_then(|panel| panel.drag_to(x));
        if let Some(action) = drag_action {
            self.apply_panel_action(wm, action);
            // Repaint straight away so the knob tracks the pointer, and keep
            // the hand cursor even when the pointer leaves the row.
            if let Some(panel) = self.panel.as_ref() {
                if wm.cursors.hand != x11rb::NONE {
                    let _ = wm.x11.conn.change_window_attributes(
                        panel.window(),
                        &ChangeWindowAttributesAux::new().cursor(wm.cursors.hand),
                    );
                }
            }
            if let Err(err) = self.paint_panel(wm) {
                tracing::warn!(%err, "cannot repaint the panel during a drag");
            }
            wm.x11.flush();
            return Ok(true);
        }
        if self
            .panel
            .as_mut()
            .is_some_and(|panel| panel.contains(window) && panel.pointer_motion(x, y))
        {
            // A slider says it can be dragged with a hand cursor; a plain row
            // gets the arrow back.
            if let Some(panel) = self.panel.as_ref() {
                let over = panel.over_slider(x, y);
                let cursor = if over {
                    wm.cursors.hand
                } else {
                    wm.cursors.left_ptr
                };
                if cursor != x11rb::NONE {
                    let _ = wm.x11.conn.change_window_attributes(
                        panel.window(),
                        &ChangeWindowAttributesAux::new().cursor(cursor),
                    );
                }
            }
            self.paint_panel(wm)?;
            wm.x11.flush();
            return Ok(true);
        }
        if self
            .panel
            .as_ref()
            .is_some_and(|panel| panel.contains(window))
        {
            return Ok(true);
        }
        if self
            .calendar
            .as_mut()
            .is_some_and(|calendar| calendar.contains(window) && calendar.pointer_motion(x, y))
        {
            self.paint_calendar(wm)?;
            wm.x11.flush();
            return Ok(true);
        }
        if self
            .calendar
            .as_ref()
            .is_some_and(|calendar| calendar.contains(window))
        {
            return Ok(true);
        }
        if self
            .thumbnails
            .as_ref()
            .is_some_and(|thumbnails| thumbnails.window == window)
        {
            return Ok(true);
        }
        if window != self.window {
            return Ok(false);
        }
        // A close-window picker is deliberate state. Keep it open for pointer
        // motion inside the picker, but never create additional hover previews.
        if self.thumb_close {
            return Ok(false);
        }

        let target = self.hit_test(x, y);
        self.scroll_target = target;
        let hover = target.and_then(|(index, offset, width)| self.hover_rect(index, offset, width));
        let hover_changed = hover != self.hover;
        if hover_changed {
            self.hover = hover;
            self.paint_bar(wm)?;
            wm.x11.flush();
        }

        let Some((module_index, offset, _)) = target else {
            self.close_thumbnails(&wm.x11);
            return Ok(hover_changed);
        };

        // Moving across the top-level application menu switches the open
        // cascade. Without this the pointer can open one menu and then sit on
        // another, which is not how a menu bar behaves.
        if self.modules[module_index].name() == "appmenu"
            && matches!(self.popup_source, Some(PopupSource::AppMenu(_)))
        {
            let mut cursor = 0i32;
            for (entry_index, width) in
                appmenu_buttons(&self.appmenu.entries, self.scale, &wm.text, self.metrics)
            {
                if offset >= cursor && offset < cursor + width {
                    if self.popup_source != Some(PopupSource::AppMenu(entry_index)) {
                        let left = self.positions.get(module_index).copied().unwrap_or(0);
                        let anchor = self.popup_anchor(left + cursor);
                        self.open_appmenu(wm, entry_index, anchor)?;
                        self.paint_popup(wm)?;
                        wm.x11.flush();
                    }
                    return Ok(true);
                }
                cursor += width;
            }
        }

        if self.modules[module_index].name() != "dock" {
            self.close_thumbnails(&wm.x11);
            return Ok(hover_changed);
        }
        Ok(hover_changed)
    }

    pub fn pointer_leave(&mut self, wm: &mut Wm, window: Window, root_x: i16, root_y: i16) {
        if self
            .panel
            .as_mut()
            .is_some_and(|panel| panel.contains(window) && panel.pointer_leave())
        {
            let _ = self.paint_panel(wm);
            wm.x11.flush();
            return;
        }
        let point = (i32::from(root_x), i32::from(root_y));
        let inside = |geometry: (i16, i16, u16, u16)| {
            let (x, y, width, height) = geometry;
            point.0 >= i32::from(x)
                && point.0 < i32::from(x) + i32::from(width)
                && point.1 >= i32::from(y)
                && point.1 < i32::from(y) + i32::from(height)
        };

        if window == self.window {
            if self
                .thumbnails
                .as_ref()
                .is_some_and(|thumbnails| inside(thumbnails.geometry))
            {
                return;
            }
            self.close_thumbnails(&wm.x11);
            if self.hover.take().is_some() {
                let _ = self.paint_bar(wm);
                wm.x11.flush();
            }
        } else if self
            .thumbnails
            .as_ref()
            .is_some_and(|thumbnails| thumbnails.window == window)
        {
            self.close_thumbnails(&wm.x11);
        } else if self
            .calendar
            .as_mut()
            .is_some_and(|calendar| calendar.contains(window) && calendar.pointer_leave())
        {
            let _ = self.paint_calendar(wm);
            wm.x11.flush();
        }
    }

    fn close_launcher(&mut self, x11: &X11) {
        self.launcher_pending = None;
        if let Some(menu) = self.menu.take() {
            let _ = x11.conn.destroy_window(menu.window);
            let _ = x11.conn.ungrab_pointer(x11rb::CURRENT_TIME);
            x11.flush();
        }
    }

    fn close_appmenu(&mut self, x11: &X11) {
        self.popup_source = None;
        self.popup_pending = None;
        self.pending_tray_menu = None;
        self.tray_menu_id = None;
        self.dock_context = None;
        if let Some(mut popup) = self.popup.take() {
            popup.close(x11);
        }
    }

    /// Open or close a control panel. Only one panel, and only one popup of any
    /// kind, is open at a time.
    fn toggle_panel(&mut self, wm: &mut Wm, kind: &'static str, anchor: (i16, i16)) -> Result<()> {
        let already = self.panel.as_ref().is_some_and(|panel| panel.kind == kind);
        self.close_panel(&wm.x11);
        if already {
            return Ok(());
        }
        self.close_appmenu(&wm.x11);
        self.close_calendar(&wm.x11);
        self.close_launcher(&wm.x11);
        self.close_thumbnails(&wm.x11);

        let (title, rows) = match self.panel_rows(wm, kind) {
            Some(rows) => rows,
            None => return Ok(()),
        };
        let subtitle = match kind {
            "sound" => wm
                .sound
                .as_ref()
                .map(|host| host.backend_name().to_string())
                .unwrap_or_default(),
            _ => String::new(),
        };
        let radius = self.radius_popup;
        // The panel's ceiling comes from the monitor, so the slider cannot ask
        // for more than the backend will allow.
        let ceiling = wm.sound.as_ref().map(|host| host.ceiling()).unwrap_or(100);
        match crate::panel::Panel::open(
            &wm.x11, &wm.theme, &wm.text, kind, title, rows, anchor, self.scale, radius, ceiling,
        ) {
            Ok(mut panel) => {
                panel.subtitle = subtitle;
                self.panel = Some(panel);
                self.panel_sound_generation =
                    wm.sound.as_ref().map(|host| host.generation()).unwrap_or(0);
                self.panel_network_generation = wm
                    .network
                    .as_ref()
                    .map(|host| host.generation())
                    .unwrap_or(0);
                self.paint_panel(wm)?;
                wm.x11.flush();
            }
            Err(err) => tracing::warn!(%err, kind, "cannot open the panel"),
        }
        Ok(())
    }

    /// Carry out a click on a panel row.
    fn apply_panel_action(&mut self, wm: &mut Wm, action: crate::panel::PanelAction) {
        use crate::panel::{PanelAction, PanelTarget};

        match action {
            PanelAction::SetVolume { target, volume } => {
                let command = match target {
                    PanelTarget::Sink(sink) => {
                        crate::sound::Command::SetSinkVolume { sink, volume }
                    }
                    PanelTarget::Stream(stream) => {
                        crate::sound::Command::SetStreamVolume { stream, volume }
                    }
                    PanelTarget::Default => crate::sound::Command::SetVolume(volume),
                };
                if let Some(host) = wm.sound.as_ref() {
                    host.send(command);
                }
            }
            PanelAction::ToggleMute { target } => {
                let command = match target {
                    PanelTarget::Sink(sink) => crate::sound::Command::ToggleSinkMute { sink },
                    PanelTarget::Stream(stream) => {
                        crate::sound::Command::ToggleStreamMute { stream }
                    }
                    PanelTarget::Default => crate::sound::Command::ToggleMute,
                };
                if let Some(host) = wm.sound.as_ref() {
                    host.send(command);
                }
            }
            PanelAction::SetDefault { name } => {
                if let Some(host) = wm.sound.as_ref() {
                    host.send(crate::sound::Command::SetDefaultSink { name });
                }
            }
            PanelAction::Command(command) => {
                // The two panel switches go through the same helpers the bar's
                // left click uses, so a radio that the panel switched off looks
                // switched off on the bar as well.
                let state = wm.network.as_ref().map(|host| host.state());
                let line = match command.as_str() {
                    "bluetooth-toggle" => {
                        let on = state.as_ref().is_some_and(|state| state.bluetooth_on);
                        Some(crate::network::bluetooth_toggle(on))
                    }
                    "wifi" => state.as_ref().and_then(crate::network::wifi_toggle),
                    other => {
                        tracing::debug!(command = other, "panel command");
                        None
                    }
                };
                if let Some(line) = line {
                    crate::spawn::command(&line);
                    if let Some(host) = wm.network.as_ref() {
                        host.refresh_soon();
                    }
                }
            }
            PanelAction::ToggleDevice { address } => {
                tracing::debug!(address = %address, "bluetooth device toggle requested");
            }
        }
    }

    /// Rebuild a panel's rows from the current state and repaint it.
    fn refresh_panel(&mut self, wm: &mut Wm) {
        let Some(kind) = self.panel.as_ref().map(|panel| panel.kind) else {
            return;
        };
        let Some((title, rows)) = self.panel_rows(wm, kind) else {
            return;
        };
        let subtitle = match kind {
            "sound" => wm
                .sound
                .as_ref()
                .map(|host| host.backend_name().to_string())
                .unwrap_or_default(),
            _ => String::new(),
        };
        self.panel_sound_generation = wm.sound.as_ref().map(|host| host.generation()).unwrap_or(0);
        self.panel_network_generation = wm
            .network
            .as_ref()
            .map(|host| host.generation())
            .unwrap_or(0);
        if let Some(panel) = self.panel.as_mut() {
            panel.title = title;
            panel.subtitle = subtitle;
            panel.set_rows(rows);
        }
        if let Err(err) = self.paint_panel(wm) {
            tracing::warn!(%err, "cannot repaint the panel");
        }
        wm.x11.flush();
    }

    /// The panel's window, for routing a release back to it.
    pub fn panel_window(&self) -> Option<Window> {
        self.panel.as_ref().map(|panel| panel.window())
    }

    /// End a slider drag.
    pub fn panel_release(&mut self) {
        if let Some(panel) = self.panel.as_mut() {
            panel.release();
        }
    }

    fn close_panel(&mut self, x11: &X11) -> bool {
        let Some(mut panel) = self.panel.take() else {
            return false;
        };
        panel.close(x11);
        true
    }

    fn paint_panel(&mut self, wm: &mut Wm) -> Result<()> {
        let Some(panel) = self.panel.as_mut() else {
            return Ok(());
        };
        panel.paint(&wm.x11, &mut wm.theme, &wm.text)
    }

    /// The rows the sound panel shows: one slider per output, one per
    /// application that is playing, and the mute switches.
    fn sound_panel_rows(&self, wm: &Wm) -> (String, Vec<crate::panel::PanelRow>) {
        let Some(host) = wm.sound.as_ref() else {
            return (
                "Sound".into(),
                vec![crate::panel::PanelRow::row("No audio", "")],
            );
        };
        // One read of the desktop index for the whole panel, and none at all
        // when the icons are switched off: resolving an icon per stream against
        // a fresh copy would rescan every `.desktop` file once per row.
        let entries = if self.sound_icons {
            crate::desktop::all()
        } else {
            Vec::new()
        };
        sound_panel_rows_from(&host.state(), &entries)
    }

    /// The rows a panel kind shows, or `None` when the kind is unknown.
    ///
    /// Each indicator opens the panel about itself: the wired icon lists the
    /// wired interfaces, the wireless one lists the link it is drawing, and the
    /// generic "network" kind is the whole picture. A panel that mixed them made
    /// a click on one icon look like it belonged to another.
    fn panel_rows(&self, wm: &Wm, kind: &str) -> Option<(String, Vec<crate::panel::PanelRow>)> {
        match kind {
            "sound" => Some(self.sound_panel_rows(wm)),
            "network" | "wifi" | "ethernet" => Some(self.network_panel_rows(wm, kind)),
            _ => None,
        }
    }

    /// Whether a panel kind follows the sound monitor rather than the network
    /// one.
    fn panel_follows_sound(kind: &str) -> bool {
        kind == "sound"
    }

    /// The rows the network panel shows: every interface with its state, and a
    /// Bluetooth switch when there is an adapter.
    fn network_panel_rows(&self, wm: &Wm, kind: &str) -> (String, Vec<crate::panel::PanelRow>) {
        use crate::panel::PanelRow;

        let title = network_panel_title(kind);
        let Some(host) = wm.network.as_ref() else {
            return (title.into(), vec![PanelRow::row("No network", "")]);
        };
        network_panel_rows(&host.state(), kind)
    }

    fn close_calendar(&mut self, x11: &X11) -> bool {
        let Some(mut calendar) = self.calendar.take() else {
            return false;
        };
        calendar.close(x11);
        true
    }

    /// True when the application menu cascade is open.
    pub fn popup_open(&self) -> bool {
        self.popup.is_some()
    }

    /// True when a control panel is open. A panel hangs under its module the way
    /// a menu does, so a click anywhere else has to dismiss it.
    pub fn panel_open(&self) -> bool {
        self.panel.is_some()
    }

    pub fn handles_popup_pointer(&self, window: Window) -> bool {
        self.popup
            .as_ref()
            .is_some_and(|popup| popup.contains(window))
    }

    pub fn popup_pointer_motion(&mut self, wm: &mut Wm, window: Window, y: i32) -> Result<bool> {
        let changed = self
            .popup
            .as_mut()
            .is_some_and(|popup| popup.pointer_motion(&wm.x11, window, y));
        if changed {
            self.paint_popup(wm)?;
            wm.x11.flush();
        }
        Ok(changed)
    }

    pub fn calendar_open(&self) -> bool {
        self.calendar.is_some()
    }

    pub fn thumbnails_open(&self) -> bool {
        self.thumbnails.is_some()
    }

    /// Close the cascade, the month view and the panel, if any is open. A click
    /// outside the bar does this.
    pub fn close_popup(&mut self, x11: &X11) {
        self.close_appmenu(x11);
        self.close_calendar(x11);
        self.close_thumbnails(x11);
        self.close_panel(x11);
    }

    /// Re-read which application is focused and what it publishes.
    ///
    /// The target costs three property reads on the focused window, so it is
    /// only re-read when focus actually moves. The model itself is refreshed by
    /// the provider's own thread, and its generation counter says when the
    /// result is different from what is on screen.
    ///
    /// Returns true when the model changed, which means an open cascade is
    /// showing a tree that no longer exists.
    fn refresh_appmenu(&mut self, wm: &Wm) -> bool {
        let focused = wm.focus;
        let mut changed = false;

        if focused != self.appmenu.window {
            self.appmenu.window = focused;

            let target = focused.and_then(|window| crate::appmenu::Target::read(&wm.x11, window));

            if target != self.appmenu.target {
                if let Some(target) = &target {
                    tracing::debug!(
                        window = ?focused,
                        bus = %target.bus_name,
                        path = %target.menubar_path,
                        "focused application publishes a global GTK menu"
                    );
                } else if let Some(window) = focused {
                    tracing::debug!(
                        window,
                        "focused application has no org.gtk.Menus menu properties"
                    );
                }
                self.appmenu.host.set_target(target.clone());
                self.appmenu.target = target;
                changed = true;
            }
        }

        let generation = self.appmenu.host.generation();
        if generation != self.appmenu.generation {
            self.appmenu.generation = generation;
            self.appmenu.entries = self.appmenu.host.entries();
            changed = true;
        }

        changed
    }

    /// GTK may set its menu properties after the window has already gained
    /// focus. Force a fresh read when one of those properties changes.
    pub fn appmenu_properties_changed(&mut self, wm: &Wm, window: Window) -> bool {
        if self.appmenu.window != Some(window) {
            return false;
        }

        self.appmenu.window = None;
        self.appmenu.target = None;
        self.appmenu.host.set_target(None);
        self.appmenu.entries.clear();
        self.appmenu.generation = self.appmenu.host.generation();
        let _ = self.refresh_appmenu(wm);
        true
    }

    /// Open the popup for one top-level entry of the application's menu bar,
    /// hung under the button that was clicked.
    fn open_appmenu(&mut self, wm: &mut Wm, entry: usize, anchor: (i16, i16)) -> Result<()> {
        // Only one popup may hang off the bar at a time.
        self.close_launcher(&wm.x11);
        self.close_calendar(&wm.x11);

        // Clicking the same button again closes the menu, which is what every
        // menu bar does.
        if self.popup.is_some() && self.popup_source == Some(PopupSource::AppMenu(entry)) {
            self.close_appmenu(&wm.x11);
            return Ok(());
        }

        self.close_appmenu(&wm.x11);

        let Some(item) = self.appmenu.entries.get(entry) else {
            return Ok(());
        };

        let entries = item.submenu().to_vec();
        if entries.is_empty() {
            return Ok(());
        }

        match crate::popup::Popup::open(
            &wm.x11,
            &mut wm.theme,
            &wm.text,
            anchor,
            entries,
            self.scale,
            true,
            false,
            self.radius_popup,
        ) {
            Ok(popup) => {
                self.popup = Some(popup);
                self.popup_source = Some(PopupSource::AppMenu(entry));
            }
            Err(err) => tracing::warn!(%err, "cannot open the application menu"),
        }

        Ok(())
    }

    /// Render the open cascade. Called on every bar paint, and after a click
    /// opened another level.
    fn paint_popup(&mut self, wm: &mut Wm) -> Result<()> {
        let Some(popup) = self.popup.as_mut() else {
            return Ok(());
        };

        let rendered = popup.render(&mut wm.theme, &wm.text);
        let mut windows = Vec::with_capacity(rendered.len());
        for (window, _width, _height, canvas) in rendered {
            let previous = popup.take_upload(window);
            upload_raster_diff(
                &wm.x11,
                window,
                wm.x11.frame_depth(),
                previous.as_ref(),
                &canvas,
            )?;
            popup.store_upload(window, canvas);
            windows.push(window);
        }
        popup.retain_uploads(&windows);

        Ok(())
    }

    fn dock_preview_anchor(&self, pointer: (i16, i16)) -> (i16, i16) {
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

    #[allow(clippy::too_many_arguments)]
    pub fn open_dock_context(
        &mut self,
        wm: &mut Wm,
        entry: crate::desktop::DesktopEntry,
        pinned: bool,
        windows: Vec<Window>,
        anchor: (i16, i16),
        position: DockPosition,
        thumbnail_anchor: (i16, i16),
    ) -> Result<()> {
        let mut entries = vec![popup_item("Open", "dock.open")];
        for action in &entry.actions {
            entries.push(popup_item(
                action.name.clone(),
                format!("dock.action.{}", action.id),
            ));
        }
        if !windows.is_empty() {
            entries.push(crate::appmenu::MenuEntry::Separator);
            if windows.len() == 1 {
                entries.push(popup_item("Close", "dock.close"));
            } else {
                entries.push(popup_item("Close Window...", "dock.close-pick"));
                entries.push(popup_item("Close All Windows", "dock.close-all"));
            }
        }
        entries.push(crate::appmenu::MenuEntry::Separator);
        entries.push(if pinned {
            popup_item("Remove from Dock", "dock.unpin")
        } else {
            popup_item("Add to Dock", "dock.pin")
        });

        self.close_launcher(&wm.x11);
        self.close_calendar(&wm.x11);
        self.close_appmenu(&wm.x11);
        self.close_thumbnails(&wm.x11);
        match crate::popup::Popup::open(
            &wm.x11,
            &mut wm.theme,
            &wm.text,
            anchor,
            entries,
            self.scale,
            true,
            true,
            self.radius_popup,
        ) {
            Ok(popup) => {
                self.popup = Some(popup);
                self.popup_source = Some(PopupSource::Dock);
                self.dock_context = Some(DockContext {
                    entry,
                    pinned,
                    windows,
                    thumbnail_anchor,
                    position,
                });
                self.paint_popup(wm)?;
                wm.x11.flush();
            }
            Err(err) => tracing::warn!(%err, "cannot open the dock context menu"),
        }
        Ok(())
    }

    fn activate_dock_context(&mut self, wm: &mut Wm, action: &str) -> DockAction {
        let Some(context) = self.dock_context.clone() else {
            return DockAction::Close;
        };
        if action == "dock.open" {
            crate::spawn::command(&context.entry.exec);
        } else if action == "dock.pin" {
            if let Err(err) = wm.set_pinned(&context.entry.id, true) {
                tracing::warn!(%err, id = %context.entry.id, "cannot pin the application");
            }
        } else if action == "dock.unpin" {
            if let Err(err) = wm.set_pinned(&context.entry.id, false) {
                tracing::warn!(%err, id = %context.entry.id, "cannot unpin the application");
            }
        } else if action == "dock.close" {
            if let Some(window) = context.windows.first() {
                wm.request_close(*window);
            }
            return DockAction::Close;
        } else if action == "dock.close-all" {
            for window in &context.windows {
                wm.request_close(*window);
            }
            return DockAction::Close;
        } else if action == "dock.close-pick" {
            return DockAction::Pick;
        } else if let Some(id) = action.strip_prefix("dock.action.")
            && let Some(action) = context.entry.actions.iter().find(|action| action.id == id)
        {
            crate::spawn::command(&action.exec);
        }
        let _ = context.pinned;
        DockAction::Keep
    }

    fn open_dock_close_picker(
        &mut self,
        wm: &mut Wm,
        windows: Vec<Window>,
        anchor: (i16, i16),
        dock_position: DockPosition,
    ) -> Result<()> {
        let windows: Vec<(Window, String)> = windows
            .into_iter()
            .map(|window| {
                let title = wm
                    .clients
                    .iter()
                    .find(|client| client.window == window)
                    .map(|client| client.title.clone())
                    .unwrap_or_default();
                (window, title)
            })
            .collect();
        let placement = match dock_position {
            DockPosition::Top => ThumbPlacement::Below,
            DockPosition::Bottom => ThumbPlacement::Above,
            DockPosition::Left => ThumbPlacement::Right,
            DockPosition::Right => ThumbPlacement::Left,
        };
        self.close_thumbnails(&wm.x11);
        match ThumbPopup::open(
            &wm.x11,
            &mut wm.theme,
            &wm.text,
            &windows,
            anchor,
            placement,
            self.scale,
            self.radius_thumbnail,
        ) {
            Ok(Some(thumbnails)) => {
                self.thumbnails = Some(thumbnails);
                self.thumb_close = true;
                self.paint_thumbnails(wm)?;
                wm.x11.flush();
            }
            Ok(None) => {}
            Err(err) => tracing::warn!(%err, "cannot open the close-window thumbnails"),
        }
        Ok(())
    }

    /// Open the context menu for one launcher row:
    /// Open the context menu for one launcher row: open it, run one of its
    /// desktop actions, or pin it to the dock.
    fn open_launcher_context(&mut self, wm: &mut Wm, y: i32, anchor: (i16, i16)) -> Result<()> {
        let Some((index, entry, pinned)) = self.menu.as_ref().and_then(|menu| {
            let index = menu.entry_index_at(y)?;
            let entry = menu.entries.get(index)?.clone();
            let pinned = wm.is_pinned(&entry.id);
            Some((index, entry, pinned))
        }) else {
            return Ok(());
        };

        let mut entries = vec![popup_item("Open", "launcher.open")];
        for action in &entry.actions {
            entries.push(popup_item(
                action.name.clone(),
                format!("launcher.action.{}", action.id),
            ));
        }
        entries.push(crate::appmenu::MenuEntry::Separator);
        entries.push(if pinned {
            popup_item("Remove from Dock", "launcher.unpin")
        } else {
            popup_item("Add to Dock", "launcher.pin")
        });

        self.close_appmenu(&wm.x11);
        match crate::popup::Popup::open(
            &wm.x11,
            &mut wm.theme,
            &wm.text,
            anchor,
            entries,
            self.scale,
            false,
            false,
            self.radius_popup,
        ) {
            Ok(popup) => {
                self.popup = Some(popup);
                self.popup_source = Some(PopupSource::Launcher(index));
            }
            Err(err) => tracing::warn!(%err, "cannot open the launcher context menu"),
        }

        Ok(())
    }

    fn activate_launcher_context(&mut self, wm: &mut Wm, index: usize, action: &str) {
        let Some(entry) = self
            .menu
            .as_ref()
            .and_then(|menu| menu.entries.get(index))
            .cloned()
        else {
            return;
        };

        if action == "launcher.open" {
            crate::spawn::command(&entry.exec);
        } else if action == "launcher.pin" {
            if let Err(err) = wm.set_pinned(&entry.id, true) {
                tracing::warn!(%err, id = %entry.id, "cannot pin the application");
            }
        } else if action == "launcher.unpin" {
            if let Err(err) = wm.set_pinned(&entry.id, false) {
                tracing::warn!(%err, id = %entry.id, "cannot unpin the application");
            }
        } else if let Some(id) = action.strip_prefix("launcher.action.")
            && let Some(action) = entry.actions.iter().find(|action| action.id == id)
        {
            crate::spawn::command(&action.exec);
        }
    }

    fn activate_tray_menu(&self, action: &str) {
        let Some(id) = self.tray_menu_id.as_deref() else {
            return;
        };
        let Ok(item_id) = action.parse::<i32>() else {
            return;
        };
        if let Some(host) = self.modules.iter().find_map(|module| module.tray_host()) {
            host.menu_event(id, item_id);
        }
    }

    /// A click inside the cascade.
    fn click_popup(
        &mut self,
        wm: &mut Wm,
        window: Window,
        x: i32,
        y: i32,
        _button: crate::tray::TrayClick,
    ) -> Result<()> {
        let Some(mut popup) = self.popup.take() else {
            return Ok(());
        };

        let outcome = popup.click(&wm.x11, &mut wm.theme, &wm.text, window, x, y);

        match outcome {
            Ok(crate::popup::Outcome::Activate { action, target }) => {
                match self.popup_source {
                    Some(PopupSource::Launcher(index)) => {
                        self.popup_pending = Some((index, action));
                    }
                    Some(PopupSource::AppMenu(_)) => {
                        // The application runs its own action. Nothing here
                        // knows what "New Window" means, which is the point of
                        // the protocol.
                        tracing::debug!(action, "menu action");
                        self.appmenu.host.activate(&action, target);
                    }
                    Some(PopupSource::Tray) => self.activate_tray_menu(&action),
                    Some(PopupSource::Dock) => match self.activate_dock_context(wm, &action) {
                        DockAction::Keep => {}
                        DockAction::Close => {
                            popup.close(&wm.x11);
                            self.popup_source = None;
                            self.dock_context = None;
                            return Ok(());
                        }
                        DockAction::Pick => {
                            popup.close(&wm.x11);
                            self.popup_source = None;
                            if let Some(context) = self.dock_context.take() {
                                self.open_dock_close_picker(
                                    wm,
                                    context.windows,
                                    context.thumbnail_anchor,
                                    context.position,
                                )?;
                            }
                            return Ok(());
                        }
                    },
                    None => {}
                }
                self.popup = Some(popup);
                self.paint_popup(wm)?;
                wm.x11.flush();
            }
            Ok(crate::popup::Outcome::Changed) => {
                self.popup = Some(popup);
                self.paint_popup(wm)?;
                wm.x11.flush();
            }
            Ok(crate::popup::Outcome::Ignored) => {
                self.popup = Some(popup);
            }
            Err(err) => {
                self.popup_source = None;
                popup.close(&wm.x11);
                return Err(err);
            }
        }

        Ok(())
    }

    /// Feed a key to the launcher. `ch` is the printable character the key
    /// produces, if any. Returns true when the key was consumed.
    /// Feed a navigation key to the popup cascade. Returns true when the
    /// popup consumed it.
    pub fn handle_popup_input(&mut self, wm: &mut Wm, key: crate::popup::PopupKey) -> bool {
        let Some(mut popup) = self.popup.take() else {
            return false;
        };

        let outcome = popup.handle_key(&wm.x11, &mut wm.theme, &wm.text, key);
        match outcome {
            Ok(crate::popup::KeyOutcome::Changed) => {
                self.popup = Some(popup);
                if let Err(err) = self.paint_popup(wm) {
                    tracing::warn!(%err, "cannot repaint the application menu");
                }
                wm.x11.flush();
                true
            }
            Ok(crate::popup::KeyOutcome::Activate { action, target }) => {
                match self.popup_source {
                    Some(PopupSource::Launcher(index)) => {
                        self.activate_launcher_context(wm, index, &action);
                    }
                    Some(PopupSource::AppMenu(_)) => {
                        tracing::debug!(action, "menu action");
                        self.appmenu.host.activate(&action, target);
                    }
                    Some(PopupSource::Tray) => self.activate_tray_menu(&action),
                    Some(PopupSource::Dock) => match self.activate_dock_context(wm, &action) {
                        DockAction::Keep => {}
                        DockAction::Close => {
                            popup.close(&wm.x11);
                            self.popup_source = None;
                            self.dock_context = None;
                            self.tray_menu_id = None;
                            return true;
                        }
                        DockAction::Pick => {
                            popup.close(&wm.x11);
                            self.popup_source = None;
                            if let Some(context) = self.dock_context.take() {
                                let _ = self.open_dock_close_picker(
                                    wm,
                                    context.windows,
                                    context.thumbnail_anchor,
                                    context.position,
                                );
                            }
                            return true;
                        }
                    },
                    None => {}
                }
                popup.close(&wm.x11);
                self.tray_menu_id = None;
                self.popup_source = None;
                true
            }
            Ok(crate::popup::KeyOutcome::Close) => {
                popup.close(&wm.x11);
                self.popup_source = None;
                true
            }
            Ok(crate::popup::KeyOutcome::Ignored) => {
                self.popup = Some(popup);
                true
            }
            Err(err) => {
                tracing::warn!(%err, "menu key failed");
                popup.close(&wm.x11);
                self.popup_source = None;
                true
            }
        }
    }

    pub fn handle_menu_input(&mut self, x11: &X11, keycode: u8, ch: Option<char>) -> bool {
        let Some(menu) = self.menu.as_mut() else {
            return false;
        };

        match menu.handle_key(keycode, ch) {
            MenuKey::Close => {
                self.close_launcher(x11);
                true
            }
            MenuKey::Run => {
                let command = menu.selected_command();
                self.close_launcher(x11);
                if let Some(command) = command {
                    crate::spawn::command(&command);
                }
                true
            }
            MenuKey::Changed | MenuKey::Ignored => true,
        }
    }

    pub fn tick(&mut self, wm: &mut Wm, frame_due: bool) -> Result<()> {
        let a = self.animations;

        // The network and audio monitors publish on their own threads; a new
        // generation is the only signal this bar needs to redraw.
        let network = wm
            .network
            .as_ref()
            .map(|host| host.generation())
            .unwrap_or(0);
        if network != self.monitor_network_generation {
            self.monitor_network_generation = network;
            self.dirty_monitors = true;
        }
        let sound = wm.sound.as_ref().map(|host| host.generation()).unwrap_or(0);
        if sound != self.monitor_sound_generation {
            self.monitor_sound_generation = sound;
            self.dirty_monitors = true;
        }

        self.metrics = wm.theme.metrics;
        self.animations = wm.theme.animations;
        self.radius_launcher = wm.theme.radius_launcher(self.scale);
        self.radius_calendar = wm.theme.radius_calendar(self.scale);
        self.radius_popup = wm.theme.radius_popup(self.scale);
        self.radius_thumbnail = wm.theme.radius_thumbnail(self.scale);
        let now = SystemTime::now();
        let mut dirty = false;

        for module in &mut self.modules {
            if module.update(now) {
                dirty = true;
            }
        }

        if let Some(host) = self.modules.iter().find_map(|module| module.tray_host())
            && let Some((id, entries)) = host.take_menu()
            && let Some(anchor) = self.pending_tray_menu.take()
        {
            if entries.is_empty() {
                self.pending_tray_menu = None;
            } else {
                self.close_launcher(&wm.x11);
                self.close_calendar(&wm.x11);
                self.close_appmenu(&wm.x11);
                match crate::popup::Popup::open(
                    &wm.x11,
                    &mut wm.theme,
                    &wm.text,
                    anchor,
                    entries,
                    self.scale,
                    true,
                    false,
                    self.radius_popup,
                ) {
                    Ok(popup) => {
                        self.popup = Some(popup);
                        self.popup_source = Some(PopupSource::Tray);
                        self.tray_menu_id = Some(id);
                        self.paint_popup(wm)?;
                        dirty = true;
                    }
                    Err(err) => tracing::warn!(%err, "cannot open the tray menu"),
                }
            }
        }

        // A different application is focused, or the focused one changed its own
        // menu: either way the bar shows something stale, and an open cascade is
        // showing a tree that no longer exists.
        if self.refresh_appmenu(wm) {
            self.close_appmenu(&wm.x11);
            dirty = true;
        }

        // An open panel follows its own module's state, so a volume changed
        // elsewhere (a media key, another applet) shows up without a click.
        if let Some(kind) = self.panel.as_ref().map(|panel| panel.kind) {
            let changed = if Self::panel_follows_sound(kind) {
                wm.sound
                    .as_ref()
                    .is_some_and(|host| host.generation() != self.panel_sound_generation)
            } else {
                wm.network
                    .as_ref()
                    .is_some_and(|host| host.generation() != self.panel_network_generation)
            };
            if changed {
                self.refresh_panel(wm);
            }
        }

        if std::mem::take(&mut self.dirty_monitors) {
            dirty = true;
        }

        if std::mem::take(&mut self.dirty_monitors) {
            dirty = true;
        }

        if self.animation_active() {
            // A flash is an animation: it is redrawn once per display frame,
            // not once per event-loop pass.
            dirty |= frame_due;
        } else if self.click_flash.is_some() {
            self.click_flash = None;
            dirty = true;
        }

        let mut close_launcher = false;
        if let Some(menu) = self.menu.as_mut() {
            if let Some((_, _, started)) = menu.flash {
                if started.elapsed() < a.flash_duration() {
                    if frame_due {
                        menu.dirty = true;
                        dirty = true;
                    }
                } else {
                    menu.flash = None;
                    menu.dirty = true;
                    dirty = true;
                }
            }
            if menu.close_at.is_some_and(|at| Instant::now() >= at) {
                close_launcher = true;
            }
        }
        if close_launcher {
            if let Some(command) = self.launcher_pending.take() {
                crate::spawn::command(&command);
            }
            self.close_launcher(&wm.x11);
        }

        if self
            .popup
            .as_ref()
            .is_some_and(|popup| popup.flash_active())
        {
            self.paint_popup(wm)?;
            dirty = true;
        }
        if self.popup.as_ref().is_some_and(|popup| popup.close_due()) {
            if let Some((index, action)) = self.popup_pending.take() {
                self.activate_launcher_context(wm, index, &action);
            }
            self.close_appmenu(&wm.x11);
            dirty = true;
        }

        if let Some(calendar) = self.calendar.as_mut() {
            if let Some((_, _, started)) = calendar.flash {
                if started.elapsed() < a.flash_duration() {
                    if frame_due {
                        calendar.dirty = true;
                        dirty = true;
                    }
                } else {
                    calendar.flash = None;
                    calendar.dirty = true;
                    dirty = true;
                }
            }
        }

        if dirty {
            self.paint(wm)?;
        }

        Ok(())
    }

    pub fn click(
        &mut self,
        wm: &mut Wm,
        window: Window,
        x: i32,
        y: i32,
        button: crate::tray::TrayClick,
    ) -> Result<()> {
        if self
            .thumbnails
            .as_ref()
            .is_some_and(|thumbnails| thumbnails.window == window)
        {
            let target = self
                .thumbnails
                .as_ref()
                .and_then(|thumbnails| thumbnails.click(x, y));
            let close = self.thumb_close;
            self.close_thumbnails(&wm.x11);
            if let Some(target) = target {
                if close {
                    wm.request_close(target);
                } else {
                    wm.activate_dock_window(target);
                }
            }
            return Ok(());
        }

        // Clicks on the bar outside the picker dismiss it as well. A click on
        // the picker itself was handled above.
        if self.thumb_close {
            self.close_thumbnails(&wm.x11);
        }

        // A click on the cascade belongs to it, not to the bar behind it.
        if self
            .popup
            .as_ref()
            .is_some_and(|popup| popup.contains(window))
        {
            return self.click_popup(wm, window, x, y, button);
        }

        // A launcher context menu is modal to the pointer. Clicking another
        // launcher row must only dismiss it; the row beneath is not activated
        // by the same click.
        if self.popup.is_some() && matches!(self.popup_source, Some(PopupSource::Launcher(_))) {
            self.close_appmenu(&wm.x11);
            return Ok(());
        }

        if self
            .panel
            .as_ref()
            .is_some_and(|panel| panel.contains(window))
        {
            let pressed = self
                .panel
                .as_mut()
                .map(|panel| panel.press(x, y))
                .unwrap_or(crate::panel::PanelPress::Background);
            match pressed {
                crate::panel::PanelPress::Slider(action)
                | crate::panel::PanelPress::Action(action) => {
                    self.apply_panel_action(wm, action);
                    self.refresh_panel(wm);
                }
                // A heading or a gap is part of the panel, not the outside of
                // it: clicking one keeps the panel open.
                crate::panel::PanelPress::Inert => {}
                // A click on the panel's own background closes it, which is what
                // a popup that has no title bar should do.
                crate::panel::PanelPress::Background => {
                    self.close_panel(&wm.x11);
                }
            }
            return Ok(());
        }
        if self
            .calendar
            .as_ref()
            .is_some_and(|calendar| calendar.contains(window))
        {
            let changed = self
                .calendar
                .as_mut()
                .is_some_and(|calendar| calendar.click(x, y));
            if changed {
                self.paint_calendar(wm)?;
                wm.x11.flush();
            } else {
                self.close_calendar(&wm.x11);
            }
            return Ok(());
        }

        if let Some(anchor) = self
            .menu
            .as_ref()
            .filter(|menu| menu.window == window)
            .map(|menu| (menu.geometry.0 + x as i16, menu.geometry.1 + y as i16))
        {
            if button == crate::tray::TrayClick::ContextMenu
                && self
                    .menu
                    .as_ref()
                    .is_some_and(|menu| x >= menu.content_width())
            {
                return Ok(());
            }
            if button == crate::tray::TrayClick::ContextMenu {
                self.open_launcher_context(wm, y, anchor)?;
                return Ok(());
            }
            if button != crate::tray::TrayClick::Activate {
                return Ok(());
            }

            self.close_appmenu(&wm.x11);
            let command = self.menu.as_mut().and_then(|menu| menu.click(x, y));
            if let Some(command) = command {
                self.close_launcher(&wm.x11);
                crate::spawn::command(&command);
                return Ok(());
            }
            if let Some(window) = self.menu.as_ref().map(|menu| menu.window)
                && self
                    .menu
                    .as_ref()
                    .is_some_and(|menu| menu.scroll_drag.is_some())
            {
                wm.grab_menu_pointer(window);
            }
            self.paint(wm)?;
            wm.x11.flush();
            return Ok(());
        }

        let Some((index, offset, width)) = self.hit_test(x, y) else {
            // A click on the bar but outside every module: dismiss the menu,
            // the same as a click anywhere else on the desktop.
            self.close_appmenu(&wm.x11);
            self.close_calendar(&wm.x11);
            return Ok(());
        };

        if !module_accepts(
            button,
            self.modules[index].name(),
            self.modules[index].opens_panel(),
        ) {
            self.close_appmenu(&wm.x11);
            self.close_calendar(&wm.x11);
            return Ok(());
        }

        let context = wm.bar_context(self.output_index);
        let glyphs = self.rasterise_glyphs(wm);
        let clock = current_clock(&self.clock_format);
        let pointer = (
            i32::from(self.geometry.0) + x,
            i32::from(self.geometry.1) + y,
        );

        if self.modules[index].name() == "dock" && button == crate::tray::TrayClick::ContextMenu {
            let (icon, gap, padding) = DockBarModule::metrics(self.scale, self.metrics);
            let relative = offset - padding;
            if let Some(item_index) = item_index(relative, icon, gap)
                && let Some(item) = context.dock_items.get(item_index)
                && let Some(entry) = item.desktop.clone()
            {
                let item_left = padding + item_index as i32 * (icon + gap);
                let bar_anchor = self.dock_preview_anchor((pointer.0 as i16, pointer.1 as i16));
                let anchor_along =
                    i32::from(self.geometry.0) + self.positions[index] + item_left + icon / 2;
                let anchor = if self.vertical() {
                    (
                        pointer.0 as i16,
                        (i32::from(self.geometry.1) + self.positions[index] + item_left + icon / 2)
                            as i16,
                    )
                } else {
                    (anchor_along as i16, bar_anchor.1)
                };
                self.open_dock_context(
                    wm,
                    entry,
                    item.pinned,
                    item.windows.clone(),
                    anchor,
                    self.position,
                    self.dock_preview_anchor((pointer.0 as i16, pointer.1 as i16)),
                )?;
            }
            return Ok(());
        }

        let tray_context =
            self.modules[index].name() == "tray" && button == crate::tray::TrayClick::ContextMenu;
        if tray_context {
            tracing::debug!(offset, pointer = ?pointer, "tray context menu requested");
        }

        let action = {
            let ctx = ModuleCtx {
                text: &wm.text,
                theme: &wm.theme,
                bar: &context,
                scale: self.scale,
                font_size: wm.config.bar.font_size,
                height: i32::from(if self.vertical() {
                    self.geometry.2
                } else {
                    self.height_px
                }),
                vertical: self.vertical(),
                clock,
                tray_button: button,
                pointer,
                glyphs: &glyphs,
                appmenu: &self.appmenu.entries,
            };
            self.modules[index].click(offset, width, &ctx)
        };
        let should_flash = (action.is_some() || self.modules[index].name() == "tray")
            && !matches!(button, crate::tray::TrayClick::Scroll { .. });
        if should_flash {
            self.click_flash = Some(ClickFlash {
                point: (x, y),
                started: Instant::now(),
            });
        }

        match action {
            Some(ClickAction::ToggleLauncher) => {
                self.toggle_launcher(&wm.x11, &wm.config);
            }
            Some(ClickAction::FocusWorkspace(index)) => {
                wm.focus_workspace(index);
            }
            Some(ClickAction::Run(command)) => {
                crate::spawn::command(&command);
            }
            Some(ClickAction::RunDevice(command)) => {
                crate::spawn::command(&command);
                if let Some(host) = wm.network.as_ref() {
                    host.refresh_soon();
                }
            }
            Some(ClickAction::ToggleMute) => {
                if let Some(host) = wm.sound.as_ref() {
                    host.send(crate::sound::Command::ToggleMute);
                }
            }
            Some(ClickAction::ToggleCalendar) => {
                let left = self.positions.get(index).copied().unwrap_or(0);
                let width = self.widths.get(index).copied().unwrap_or(0);
                let anchor = self.popup_anchor(left + i32::from(width) / 2);
                self.toggle_calendar(wm, anchor)?;
            }
            Some(ClickAction::TogglePanel(kind)) => {
                let left = self.positions.get(index).copied().unwrap_or(0);
                let width = self.widths.get(index).copied().unwrap_or(0);
                let anchor = self.popup_anchor(left + i32::from(width) / 2);
                self.toggle_panel(wm, kind, anchor)?;
            }
            Some(ClickAction::ToggleCaffeine) => {
                if let Err(err) = wm.toggle_caffeine() {
                    tracing::warn!(error = %format!("{err:#}"), "cannot toggle caffeine");
                }
            }
            Some(ClickAction::DockWindow(window)) => {
                wm.activate_dock_window(window);
            }
            Some(ClickAction::OpenAppMenu { entry, offset }) => {
                // The button's start on the screen: the module's offset in the
                // bar, plus its offset inside the module.
                let left = self.positions.get(index).copied().unwrap_or(0);
                let anchor = self.popup_anchor(left + offset);
                self.open_appmenu(wm, entry, anchor)?;
            }
            None => {
                // Any other click on the bar dismisses an open menu.
                self.close_appmenu(&wm.x11);
                self.close_calendar(&wm.x11);
            }
        }

        // Set this after the generic "dismiss" path above; that path clears
        // pending popups, and a right click on a tray item is not a dismissal.
        if tray_context {
            self.pending_tray_menu = Some((pointer.0 as i16, pointer.1 as i16));
        }

        if should_flash {
            self.paint(wm)?;
        }

        Ok(())
    }

    fn hit_test(&self, x: i32, y: i32) -> Option<(usize, i32, u16)> {
        let axis = self.axis(x, y);
        for (index, width) in self.widths.iter().enumerate() {
            let left = self.positions.get(index).copied().unwrap_or(0);
            let width_i32 = i32::from(*width);
            if axis >= left && axis < left + width_i32 {
                return Some((index, axis - left, *width));
            }
        }

        None
    }

    /// The pill under the pointer, in bar coordinates. Icons inside the dock,
    /// tray and workspace modules get one cell each; text/icon modules get the
    /// whole module, which already includes their padding.
    fn hover_rect(&self, index: usize, offset: i32, width: u16) -> Option<(i32, i32, u16, u16)> {
        let m = self.metrics;

        let module = self.modules.get(index)?;
        let name = module.name();
        if name == "spacer" || width == 0 {
            return None;
        }

        let left = self.positions.get(index).copied().unwrap_or(0);
        let (start, length, content_end) = match name {
            "dock" => {
                let (icon, gap, padding) = DockBarModule::metrics(self.scale, self.metrics);
                let relative = offset - padding;
                let step = (icon + gap).max(1);
                let item = item_index(relative, icon, gap)?;
                (
                    left + padding + item as i32 * step,
                    icon,
                    left + i32::from(width) - padding,
                )
            }
            "tray" => {
                let cell = (m.bar.glyph * self.scale).round().max(1.0) as i32;
                let gap = (m.bar.item_gap * self.scale).round() as i32;
                let step = cell + gap;
                let relative = offset.max(0);
                let item = item_index(relative, cell, gap)?;
                (left + item as i32 * step, cell, left + i32::from(width))
            }
            "workspaces" => {
                let pill = (m.bar.workspace_pill * self.scale).round().max(1.0) as i32;
                let gap = (m.bar.item_gap * self.scale).round() as i32;
                let step = pill + gap;
                let relative = offset.max(0);
                let item = item_index(relative, pill, gap)?;
                (left + item as i32 * step, pill, left + i32::from(width))
            }
            _ => (left, i32::from(width), left + i32::from(width)),
        };

        if start >= content_end || start + length > content_end {
            return None;
        }

        // A little breathing room on each side makes the pill read as a
        // button rather than a tight bounding box around a glyph.
        let pad = (m.bar.hover_padding * self.scale).round() as i32;
        let axis_length = i32::from(if self.vertical() {
            self.geometry.3
        } else {
            self.geometry.2
        });
        let raw_end = start + length;
        let start = (start - pad).max(0);
        let end = (raw_end + pad).min(axis_length);
        let length = (end - start).max(1);

        let margin = (m.bar.hover_padding * self.scale).round() as i32;
        let thickness = if self.vertical() {
            i32::from(self.geometry.2)
        } else {
            i32::from(self.geometry.3)
        };
        let cross = (thickness - margin * 2).max(1);

        if self.vertical() {
            Some((
                margin.max(0),
                start,
                cross as u16,
                length.clamp(1, i32::from(u16::MAX)) as u16,
            ))
        } else {
            Some((
                start,
                margin.max(0),
                length.clamp(1, i32::from(u16::MAX)) as u16,
                cross as u16,
            ))
        }
    }

    fn rasterise_glyphs(&self, wm: &mut Wm) -> HashMap<String, Raster> {
        let m = self.metrics;

        let mut glyphs = HashMap::new();
        let size = (m.bar.glyph * self.scale).round() as u16;
        if size == 0 {
            return glyphs;
        }

        // Application icons — the tray's, which are other applications' logos —
        // take the theme's rounding. Symbolic glyphs further down do not: they
        // are drawn shapes, not square artwork with a corner to cut.
        for module in &self.modules {
            for (name, raster) in module.glyphs(size) {
                let raster = if name.starts_with("tray-") {
                    wm.theme.round_icon(&raster).unwrap_or(raster)
                } else {
                    raster
                };
                glyphs.insert(name, raster);
            }
        }

        let logo = (m.bar.glyph * m.bar.start_scale * self.scale).round() as u16;
        if logo > 0
            && let Some(image) = wm.theme.image("start", logo, logo)
        {
            glyphs.insert("start".to_string(), image);
        }

        // Only the status glyphs render at the plain glyph size. The start
        // logo has its own, larger box above; overwriting it here made it draw
        // off-centre inside that box.
        for name in [
            "status-wifi",
            "status-bluetooth",
            "status-ethernet",
            "status-volume",
            "status-volume-muted",
            "status-caffeine",
        ] {
            if let Some(image) = wm.theme.image(name, size, size) {
                glyphs.insert(name.to_string(), image);
            }
        }

        if wm.config.dock_integrated() {
            let x11 = &wm.x11;
            let text = &wm.text;
            let theme = &wm.theme;
            if let Some(dock) = wm
                .docks
                .iter_mut()
                .find(|dock| dock.output_index() == self.output_index)
            {
                for (name, raster) in dock.bar_glyphs(x11, theme, text, size) {
                    glyphs.insert(name, raster);
                }
            }

            // Optional SVG shapes for the running/focused squircle. The
            // fallback is still the code-drawn rounded dot.
            for (asset, weight) in [
                ("indicator", m.bar.indicator_focused as f32),
                ("indicator-inactive", m.bar.indicator_inactive as f32),
            ] {
                if !wm.theme.has_asset(asset) {
                    continue;
                }
                let dot = ((i32::from(size) as f32 * weight).round() as u16).max(1);
                if let Some(image) = wm.theme.image(asset, dot, dot) {
                    glyphs.insert(format!("dock-{asset}-{dot}"), image);
                }
            }
        }

        glyphs
    }

    /// Repaint one of the bar's windows. An Expose for the launcher or a popup
    /// must not repaint the bar and the whole menu: dragging a window over an
    /// open launcher generates those Expose events continuously, and repainting
    /// all three surfaces on every one made the drag lag.
    pub fn expose(&mut self, wm: &mut Wm, window: Window) -> Result<bool> {
        if window == self.window {
            // X does not keep the contents of an obscured window, so an
            // Expose means the pixels we last uploaded may be gone. Drop the
            // damage baseline and repaint the whole surface.
            self.last_canvas = None;
            self.paint_bar(wm)?;
            wm.x11.flush();
            return Ok(true);
        }
        if self.menu.as_ref().is_some_and(|menu| menu.window == window) {
            let mut repaint = false;
            if let Some(menu) = self.menu.as_mut() {
                match menu.last_uploaded.as_ref() {
                    Some(raster) => {
                        wm.x11.put_rgba(
                            menu.window,
                            wm.x11.frame_depth(),
                            raster.width,
                            raster.height,
                            &raster.data,
                        )?;
                    }
                    None => {
                        menu.dirty = true;
                        repaint = true;
                    }
                }
            }
            if repaint {
                self.paint_menu(wm)?;
            }
            wm.x11.flush();
            return Ok(true);
        }
        if self
            .popup
            .as_ref()
            .is_some_and(|popup| popup.contains(window))
        {
            if let Some(popup) = self.popup.as_mut() {
                popup.invalidate(window);
            }
            self.paint_popup(wm)?;
            wm.x11.flush();
            return Ok(true);
        }
        if self
            .calendar
            .as_ref()
            .is_some_and(|calendar| calendar.contains(window))
        {
            let mut repaint = false;
            if let Some(calendar) = self.calendar.as_mut() {
                match calendar.last_uploaded.as_ref() {
                    Some(raster) => {
                        wm.x11.put_rgba(
                            calendar.window,
                            wm.x11.frame_depth(),
                            raster.width,
                            raster.height,
                            &raster.data,
                        )?;
                    }
                    None => {
                        calendar.dirty = true;
                        repaint = true;
                    }
                }
            }
            if repaint {
                self.paint_calendar(wm)?;
            }
            wm.x11.flush();
            return Ok(true);
        }
        if self
            .thumbnails
            .as_ref()
            .is_some_and(|thumbnails| thumbnails.window == window)
        {
            self.paint_thumbnails(wm)?;
            wm.x11.flush();
            return Ok(true);
        }

        Ok(false)
    }

    fn place_xembed(&self, wm: &Wm) {
        let m = self.metrics;

        let Some(index) = self
            .modules
            .iter()
            .position(|module| module.name() == "tray")
        else {
            return;
        };
        let Some(host) = self.modules[index].xembed_host() else {
            return;
        };
        let count = host.count();
        if count == 0 {
            return;
        }

        let cell = (m.bar.glyph * self.scale).round().max(1.0) as i32;
        let gap = (m.bar.item_gap * self.scale).round() as i32;
        let span = (count as i32 * cell + (count.saturating_sub(1)) as i32 * gap).max(1);
        let left = self.positions.get(index).copied().unwrap_or(0);
        let (x, y, width, height) = self.geometry;
        let (x, y, width, height) = if self.vertical() {
            (
                x,
                y.saturating_add(left as i16),
                width,
                span.min(i32::from(height)) as u16,
            )
        } else {
            (
                x.saturating_add(left as i16),
                y,
                span.min(i32::from(width)) as u16,
                height,
            )
        };
        let background = u32::from(wm.theme.bar_background.r) << 16
            | u32::from(wm.theme.bar_background.g) << 8
            | u32::from(wm.theme.bar_background.b);
        host.set_geometry(
            x,
            y,
            width,
            height,
            background,
            self.vertical(),
            self.window,
            self.geometry.0,
            self.geometry.1,
        );
    }

    fn paint_bar(&mut self, wm: &mut Wm) -> Result<()> {
        let m = self.metrics;
        let a = self.animations;

        let (width, height) = (self.geometry.2, self.geometry.3);
        let vertical = self.vertical();
        let axis_length = i32::from(if vertical { height } else { width });

        if width == 0 || height == 0 {
            return Ok(());
        }

        let mut canvas = match self.scratch.take() {
            Some(mut scratch) if scratch.width == width && scratch.height == height => {
                scratch.data.fill(0);
                scratch
            }
            _ => Raster::new(width, height),
        };
        // The bar's own background: the theme's artwork if it ships one, else
        // its palette colour or gradient. Same for the hover pill below.
        let background_opacity = wm.theme.background_opacity;
        let bar_paint = wm.theme.paints.bar.clone();
        let bar_fallback = wm.theme.bar_background;
        if width > 0 && height > 0 {
            wm.theme.paint_rect(
                &mut canvas,
                0.0,
                0.0,
                f32::from(width),
                f32::from(height),
                &bar_paint,
                bar_fallback,
                background_opacity,
            );
        }

        if let Some((x, y, width, height)) = self.hover {
            let hover_paint = wm.theme.paints.hover.clone();
            let hover_fallback = wm.theme.hover_background;
            let pitch = height.min(width) as f32 * wm.theme.radius_bar_hover();
            match crate::theme::rounded_rect(
                x as f32,
                y as f32,
                f32::from(width),
                f32::from(height),
                pitch,
            ) {
                Some(path) => wm.theme.paint_path(
                    &mut canvas,
                    (x as f32, y as f32, f32::from(width), f32::from(height)),
                    &path,
                    &hover_paint,
                    hover_fallback,
                    1.0,
                ),
                None => wm.theme.paint_rect(
                    &mut canvas,
                    x as f32,
                    y as f32,
                    f32::from(width),
                    f32::from(height),
                    &hover_paint,
                    hover_fallback,
                    1.0,
                ),
            }
        }

        let context = wm.bar_context(self.output_index);
        let glyphs = self.rasterise_glyphs(wm);
        let clock = current_clock(&self.clock_format);

        let ctx = ModuleCtx {
            text: &wm.text,
            theme: &wm.theme,
            bar: &context,
            scale: self.scale,
            font_size: wm.config.bar.font_size,
            height: i32::from(if vertical { width } else { height }),
            vertical,
            clock,
            tray_button: crate::tray::TrayClick::Activate,
            pointer: (0, 0),
            glyphs: &glyphs,
            appmenu: &self.appmenu.entries,
        };

        self.widths.resize(self.modules.len(), 0);

        for (index, module) in self.modules.iter().enumerate() {
            self.widths[index] = module.measure(&ctx);
        }

        let spacers: Vec<bool> = self
            .modules
            .iter()
            .map(|module| module.name() == "spacer")
            .collect();

        let module_gap = (m.bar.item_gap * self.scale).round() as i32;
        self.positions = layout_modules(&mut self.widths, &spacers, axis_length, module_gap);
        self.place_xembed(wm);

        for (index, module) in self.modules.iter().enumerate() {
            let x = self.positions[index];
            module.draw(&ctx, &mut canvas, x, self.widths[index]);
        }

        if let Some(flash) = self.click_flash.as_ref() {
            let progress = flash.started.elapsed().as_secs_f32() / a.flash_duration().as_secs_f32();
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

        let bar_radius = wm.theme.radius_bar(self.scale);
        crate::theme::paint_surface_outline_gradient(
            &mut canvas,
            0.0,
            0.0,
            f32::from(width),
            f32::from(height),
            [f32::from(bar_radius); 4],
            wm.theme.metrics.bar.outline_width as f32 * self.scale as f32,
            wm.theme.outline_top,
            wm.theme.outline_bottom,
            crate::theme::OmitEdge::None,
            wm.theme.roundness(),
        );

        upload_raster_diff(
            &wm.x11,
            self.window,
            wm.x11.frame_depth(),
            self.last_canvas.as_ref(),
            &canvas,
        )?;
        self.scratch = self.last_canvas.replace(canvas);

        Ok(())
    }

    fn paint_menu(&mut self, wm: &mut Wm) -> Result<()> {
        let Some(menu) = self.menu.as_mut() else {
            return Ok(());
        };

        if !menu.dirty && menu.last_uploaded.is_some() {
            return Ok(());
        }
        menu.draw(&mut wm.theme, &wm.text);
        let Some(canvas) = menu.canvas.as_ref() else {
            menu.dirty = false;
            return Ok(());
        };
        upload_raster_diff(
            &wm.x11,
            menu.window,
            wm.x11.frame_depth(),
            menu.last_uploaded.as_ref(),
            canvas,
        )?;
        // The buffer just uploaded becomes the damage baseline, and the old
        // baseline becomes the next draw target: no allocation per frame.
        std::mem::swap(&mut menu.last_uploaded, &mut menu.canvas);
        menu.dirty = false;
        Ok(())
    }

    fn paint_calendar(&mut self, wm: &mut Wm) -> Result<()> {
        let Some(calendar) = self.calendar.as_mut() else {
            return Ok(());
        };

        if !calendar.dirty && calendar.last_uploaded.is_some() {
            return Ok(());
        }
        let previous = calendar.last_uploaded.take();
        let canvas = calendar.draw(&mut wm.theme, &wm.text);
        upload_raster_diff(
            &wm.x11,
            calendar.window,
            wm.x11.frame_depth(),
            previous.as_ref(),
            &canvas,
        )?;
        calendar.last_uploaded = Some(canvas);
        calendar.dirty = false;
        Ok(())
    }

    fn paint_thumbnails(&self, wm: &mut Wm) -> Result<()> {
        let Some(thumbnails) = self.thumbnails.as_ref() else {
            return Ok(());
        };
        let (_, _, width, height) = thumbnails.geometry;
        wm.x11.put_rgba(
            thumbnails.window,
            wm.x11.frame_depth(),
            width,
            height,
            &thumbnails.canvas.data,
        )?;
        Ok(())
    }

    /// Repaint only the launcher, which is what a keystroke can change.
    pub fn paint_launcher(&mut self, wm: &mut Wm) -> Result<()> {
        self.paint_menu(wm)?;
        wm.x11.flush();
        Ok(())
    }

    pub fn paint(&mut self, wm: &mut Wm) -> Result<()> {
        self.paint_bar(wm)?;
        self.paint_panel(wm)?;
        self.paint_menu(wm)?;
        self.paint_popup(wm)?;
        self.paint_calendar(wm)?;
        self.paint_thumbnails(wm)?;
        wm.x11.flush();
        Ok(())
    }
}

/// Scale of one output, or of the desktop when the table is empty.
fn output_scale(wm: &Wm, output_index: usize) -> f64 {
    wm.outputs
        .get(output_index)
        .map_or(1.0, |output| output.scale)
}

fn scaled_height(logical: u16, scale: f64) -> u16 {
    ((f64::from(logical) * scale).round() as u16).max(8)
}

/// Geometry of a bar on one edge of an output.
///
/// `margin` is already in device pixels. The returned tuple is
/// `(x, y, width, height)` in root coordinates.
fn bar_rect(
    position: DockPosition,
    ox: i16,
    oy: i16,
    ow: u16,
    oh: u16,
    margin: i16,
    thickness: u16,
) -> (i16, i16, u16, u16) {
    let margin = margin.max(0);
    let t = i32::from(thickness);
    let ox = i32::from(ox);
    let oy = i32::from(oy);
    let ow = i32::from(ow);
    let oh = i32::from(oh);
    let m = i32::from(margin);

    let (x, y, width, height) = match position {
        DockPosition::Top => (ox + m, oy + m, ow - m * 2, t),
        DockPosition::Bottom => (ox + m, oy + oh - m - t, ow - m * 2, t),
        DockPosition::Left => (ox + m, oy + m, t, oh - m * 2),
        DockPosition::Right => (ox + ow - m - t, oy + m, t, oh - m * 2),
    };

    (
        x.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
        y.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
        width.clamp(1, i32::from(u16::MAX)) as u16,
        height.clamp(1, i32::from(u16::MAX)) as u16,
    )
}

/// `_NET_WM_STRUT_PARTIAL` for a bar on `position`.
///
/// The twelve values are left, right, top and bottom thickness, then the start
/// and end of each reserved edge's extent. Reserving the whole distance from
/// the bar to the root edge is what makes a bottom bar on a non-primary output
/// still stop maximized windows.
fn bar_strut(
    position: DockPosition,
    geometry: (i16, i16, u16, u16),
    root_width: u16,
    root_height: u16,
) -> [u32; 12] {
    let (x, y, width, height) = geometry;
    let x = i32::from(x);
    let y = i32::from(y);
    let width = i32::from(width);
    let height = i32::from(height);
    let root_width = i32::from(root_width);
    let root_height = i32::from(root_height);

    let x0 = x.max(0) as u32;
    let x1 = (x + width).max(0) as u32;
    let y0 = y.max(0) as u32;
    let y1 = (y + height).max(0) as u32;

    match position {
        DockPosition::Top => [
            0,
            0,
            (y + height).max(0) as u32,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            x0,
            x1,
        ],
        DockPosition::Bottom => [
            0,
            0,
            0,
            (root_height - y).max(0) as u32,
            0,
            0,
            0,
            0,
            0,
            0,
            x0,
            x1,
        ],
        DockPosition::Left => [(x + width).max(0) as u32, 0, 0, 0, y0, y1, 0, 0, 0, 0, 0, 0],
        DockPosition::Right => [
            0,
            (root_width - x).max(0) as u32,
            0,
            0,
            0,
            0,
            y0,
            y1,
            0,
            0,
            0,
            0,
        ],
    }
}

/// Place the modules along the bar.
///
/// A spacer is a flexible gap, not a zero-width module. One spacer pushes
/// everything after it to the right edge. Two or more spacers put the group
/// between the first and the last one at the exact centre of the bar, and the
/// group after the last one at the right edge. That is enough to describe the
/// usual left / centre / right layout without a second config key.
///
/// The widths of the spacer modules are rewritten to the gaps they absorbed,
/// so hit testing uses the same geometry as drawing.
fn layout_modules(widths: &mut [u16], spacers: &[bool], bar_width: i32, gap: i32) -> Vec<i32> {
    let count = widths.len();
    let mut positions = vec![0i32; count];
    if count == 0 {
        return positions;
    }
    let gap = gap.max(0);

    let spacer_indices: Vec<usize> = (0..count)
        .filter(|&index| spacers.get(index).copied().unwrap_or(false))
        .collect();

    let group = |start: usize, end: usize, widths: &[u16]| -> i32 {
        let count = end.saturating_sub(start);
        if count == 0 {
            return 0;
        }
        let content: i32 = (start..end).map(|index| i32::from(widths[index])).sum();
        content + gap * (count.saturating_sub(1) as i32)
    };

    match spacer_indices.as_slice() {
        [] => {
            let mut x = 0;
            for index in 0..count {
                positions[index] = x;
                x += i32::from(widths[index]);
                if index + 1 < count {
                    x += gap;
                }
            }
        }
        [spacer] => {
            let mut x = 0;
            for index in 0..*spacer {
                positions[index] = x;
                x += i32::from(widths[index]);
                if index + 1 < *spacer {
                    x += gap;
                }
            }
            let left_end = x;

            let right_width = group(spacer + 1, count, widths);
            let right_start = (bar_width - right_width).max(left_end);

            positions[*spacer] = left_end;
            widths[*spacer] = (right_start - left_end).max(0) as u16;

            let mut x = right_start;
            for index in spacer + 1..count {
                positions[index] = x;
                x += i32::from(widths[index]);
                if index + 1 < count {
                    x += gap;
                }
            }
        }
        _ => {
            let first = spacer_indices[0];
            let last = *spacer_indices.last().unwrap();

            let mut x = 0;
            for index in 0..first {
                positions[index] = x;
                x += i32::from(widths[index]);
                if index + 1 < first {
                    x += gap;
                }
            }
            let left_end = x;

            let centre_width = group(first + 1, last, widths);
            let right_width = group(last + 1, count, widths);
            let centre_start = ((bar_width - centre_width) / 2).max(left_end);
            let right_start = (bar_width - right_width).max(centre_start + centre_width);

            positions[first] = left_end;
            widths[first] = (centre_start - left_end).max(0) as u16;

            let mut x = centre_start;
            for index in first + 1..last {
                positions[index] = x;
                x += i32::from(widths[index]);
                if index + 1 < last {
                    x += gap;
                }
            }

            positions[last] = x;
            widths[last] = (right_start - x).max(0) as u16;

            let mut x = right_start;
            for index in last + 1..count {
                positions[index] = x;
                x += i32::from(widths[index]);
                if index + 1 < count {
                    x += gap;
                }
            }
        }
    }

    positions
}

/// Which item a pointer along a module is nearest to.
///
/// Gaps are part of the hit area: the hover pill extends into them, so the
/// pointer must not fall into a dead strip between two icons. The first half of
/// a gap belongs to the item on its left, the second half to the next item.
fn item_index(relative: i32, cell: i32, gap: i32) -> Option<usize> {
    if relative < 0 || cell <= 0 {
        return None;
    }
    let gap = gap.max(0);
    let step = cell + gap;
    let index = (relative / step).max(0) as usize;
    let remainder = relative % step;
    if gap > 0 && remainder >= cell && remainder - cell >= gap / 2 {
        Some(index + 1)
    } else {
        Some(index)
    }
}

/// Build the module list from the config, in the configured order.
fn build_modules(config: &Config) -> Vec<Box<dyn Module>> {
    let mut modules: Vec<Box<dyn Module>> = Vec::new();

    for name in &config.bar.modules {
        if !config.plugins.is_enabled(name) {
            tracing::info!(module = %name, "module disabled by configuration");
            continue;
        }

        let options = config.bar.module_options.get(name);

        let module: Option<Box<dyn Module>> = match name.as_str() {
            "start" => Some(Box::new(StartModule)),
            "appmenu" => Some(Box::new(AppMenuModule)),
            "launcher" => Some(Box::new(LauncherModule)),
            "workspaces" => Some(Box::new(WorkspacesModule)),
            "spacer" => Some(Box::new(SpacerModule)),
            "status" => Some(Box::new(StatusModule)),
            "ethernet" => Some(Box::new(EthernetModule)),
            "sound" => Some(Box::new(SoundModule)),
            "caffeine" => Some(Box::new(CaffeineModule)),
            "dock" => Some(Box::new(DockBarModule)),
            "tray" => Some(Box::new(TrayModule::new())),
            "clock" => Some(Box::new(ClockModule::new(options))),
            "layout" => Some(Box::new(LayoutModule)),
            other => {
                tracing::warn!(module = other, "unknown module, skipping");
                None
            }
        };

        if let Some(module) = module {
            tracing::debug!(module = module.name(), "bar module loaded");
            modules.push(module);
        }
    }

    modules
}

// ------------------------------------------------------------------- modules

/// The start button: the top-left button that opens the launcher.
///
/// This is deliberately not the clock. The clock shows the time and nothing
/// else; the button is where a start menu belongs.
struct StartModule;

impl Module for StartModule {
    fn name(&self) -> &'static str {
        "start"
    }

    fn measure(&self, ctx: &ModuleCtx<'_>) -> u16 {
        let m = ctx.theme.metrics;

        let glyph = (m.bar.glyph * m.bar.start_scale * ctx.scale).round() as u16;
        glyph + (m.bar.padding * ctx.scale) as u16 * 2
    }

    fn draw(&self, ctx: &ModuleCtx<'_>, canvas: &mut Raster, x: i32, width: u16) {
        let m = ctx.theme.metrics;

        let size = (m.bar.glyph * m.bar.start_scale * ctx.scale).round() as u16;
        let padding = (m.bar.padding * ctx.scale) as i32;

        // Centre the glyph inside the module rather than pinning it left. On a
        // vertical bar the module's axis is y, so the same rule is transposed.
        let (glyph_x, y) = if ctx.vertical {
            (
                (i32::from(canvas.width) - i32::from(size)) / 2,
                x + padding + ((i32::from(width) - padding * 2 - i32::from(size)) / 2).max(0),
            )
        } else {
            (
                x + padding + ((i32::from(width) - padding * 2 - i32::from(size)) / 2).max(0),
                (i32::from(canvas.height) - i32::from(size)) / 2,
            )
        };

        if let Some(image) = ctx.glyphs.get("start") {
            blit(canvas, image, glyph_x, y, 1.0);
        } else {
            // No theme asset: a plain accent square stands in, which is
            // recognisable as a button even without the logo.
            let accent = ctx.theme.accent;
            for row in 0..i32::from(size) {
                for col in 0..i32::from(size) {
                    let px = glyph_x + col;
                    let py = y + row;
                    if px < 0
                        || py < 0
                        || px >= i32::from(canvas.width)
                        || py >= i32::from(canvas.height)
                    {
                        continue;
                    }
                    let offset = ((py * i32::from(canvas.width) + px) * 4) as usize;
                    canvas.data[offset] = accent.r;
                    canvas.data[offset + 1] = accent.g;
                    canvas.data[offset + 2] = accent.b;
                    canvas.data[offset + 3] = 0xff;
                }
            }
        }
    }

    fn click(&mut self, _offset: i32, _width: u16, _ctx: &ModuleCtx<'_>) -> Option<ClickAction> {
        Some(ClickAction::ToggleLauncher)
    }
}

/// The focused application's menu bar.
///
/// The entries come from `org.gtk.Menus` — see `src/appmenu.rs` for where they
/// are read, and why that needs no toolkit anywhere in the loop. This module is
/// only the renderer: it draws the top-level entries as buttons, and a click on
/// one asks the bar to hang that entry's popup beneath it.
struct AppMenuModule;

/// Each top-level button as `(entry index, width)`, in device pixels.
///
/// `measure`, `draw` and `click` all go through this, so the three agree by
/// construction instead of by three copies of the same arithmetic. Group breaks
/// are skipped but their indices are kept, because a click has to name the entry
/// it opened.
fn appmenu_buttons(
    entries: &[crate::appmenu::MenuEntry],
    scale: f64,
    text: &TextEngine,
    m: crate::theme::Metrics,
) -> Vec<(usize, i32)> {
    let px = m.launcher.font_size as f32 * scale as f32;
    let padding = (m.bar.padding * scale).round() as i32;

    entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| match entry {
            crate::appmenu::MenuEntry::Separator => None,
            crate::appmenu::MenuEntry::Item { label, .. } => Some((
                index,
                text.measure(label, px).0.round() as i32 + padding * 2,
            )),
        })
        .collect()
}

impl Module for AppMenuModule {
    fn name(&self) -> &'static str {
        "appmenu"
    }

    fn measure(&self, ctx: &ModuleCtx<'_>) -> u16 {
        let width: i32 = appmenu_buttons(ctx.appmenu, ctx.scale, ctx.text, ctx.theme.metrics)
            .iter()
            .map(|(_, width)| *width)
            .sum();
        width.max(0) as u16
    }

    fn draw(&self, ctx: &ModuleCtx<'_>, canvas: &mut Raster, x: i32, _width: u16) {
        let m = ctx.theme.metrics;

        let px = ctx.font_size * ctx.scale as f32;
        let baseline = ctx.height as f32 / 2.0 + px * m.text_baseline as f32;
        let padding = (m.bar.padding * ctx.scale).round() as i32;
        let mut cursor = x;

        for (index, width) in appmenu_buttons(ctx.appmenu, ctx.scale, ctx.text, ctx.theme.metrics) {
            let Some(entry) = ctx.appmenu.get(index) else {
                continue;
            };

            if ctx.vertical {
                let (rotated_width, _) = ctx.text.rotated_size(entry.label(), px);
                ctx.text.draw_rotated_cw(
                    canvas,
                    entry.label(),
                    (i32::from(canvas.width) - i32::from(rotated_width)) / 2,
                    cursor + padding,
                    px,
                    ctx.theme.bar_foreground,
                );
            } else {
                ctx.text.draw(
                    canvas,
                    entry.label(),
                    (cursor + padding) as f32,
                    baseline,
                    px,
                    ctx.theme.bar_foreground,
                );
                crate::popup::draw_mnemonic_underline(
                    canvas,
                    ctx.text,
                    entry.label(),
                    entry.mnemonic(),
                    (cursor + padding) as f32,
                    baseline,
                    px,
                    ctx.theme.bar_foreground,
                    ctx.scale,
                    ctx.theme.metrics.popup,
                );
            }

            cursor += width;
        }
    }

    fn click(&mut self, offset: i32, _width: u16, ctx: &ModuleCtx<'_>) -> Option<ClickAction> {
        let mut cursor = 0i32;

        for (index, width) in appmenu_buttons(ctx.appmenu, ctx.scale, ctx.text, ctx.theme.metrics) {
            if offset >= cursor && offset < cursor + width {
                return Some(ClickAction::OpenAppMenu {
                    entry: index,
                    offset: cursor,
                });
            }
            cursor += width;
        }

        None
    }
}

struct LauncherModule;

impl Module for LauncherModule {
    fn name(&self) -> &'static str {
        "launcher"
    }

    fn measure(&self, ctx: &ModuleCtx<'_>) -> u16 {
        let m = ctx.theme.metrics;

        let px = ctx.font_size * ctx.scale as f32;
        ctx.text.measure("Applications", px).0 as u16 + (m.bar.padding * ctx.scale) as u16 * 2
    }

    fn draw(&self, ctx: &ModuleCtx<'_>, canvas: &mut Raster, x: i32, _width: u16) {
        let m = ctx.theme.metrics;

        let px = ctx.font_size * ctx.scale as f32;
        let baseline = ctx.height as f32 / 2.0 + px * m.text_baseline as f32;
        let padding = (m.bar.padding * ctx.scale) as i32;

        if ctx.vertical {
            let (rotated_width, _) = ctx.text.rotated_size("Applications", px);
            ctx.text.draw_rotated_cw(
                canvas,
                "Applications",
                (i32::from(canvas.width) - i32::from(rotated_width)) / 2,
                x + padding,
                px,
                ctx.theme.bar_foreground,
            );
        } else {
            ctx.text.draw(
                canvas,
                "Applications",
                (x + padding) as f32,
                baseline,
                px,
                ctx.theme.bar_foreground,
            );
        }
    }

    fn click(&mut self, _offset: i32, _width: u16, _ctx: &ModuleCtx<'_>) -> Option<ClickAction> {
        Some(ClickAction::ToggleLauncher)
    }
}

struct WorkspacesModule;

impl Module for WorkspacesModule {
    fn name(&self) -> &'static str {
        "workspaces"
    }

    fn measure(&self, ctx: &ModuleCtx<'_>) -> u16 {
        let m = ctx.theme.metrics;

        if ctx.bar.workspaces == 0 {
            return 0;
        }
        let pill = (m.bar.workspace_pill * ctx.scale).round().max(1.0) as u16;
        let gap = (m.bar.item_gap * ctx.scale).round() as u16;
        pill.saturating_mul(ctx.bar.workspaces as u16)
            .saturating_add(gap.saturating_mul(ctx.bar.workspaces.saturating_sub(1) as u16))
    }

    fn draw(&self, ctx: &ModuleCtx<'_>, canvas: &mut Raster, x: i32, _width: u16) {
        let m = ctx.theme.metrics;

        let pill = (m.bar.workspace_pill * ctx.scale).round().max(1.0) as i32;
        let step = pill + (m.bar.item_gap * ctx.scale).round() as i32;
        let px = m.bar.small_font_size as f32 * ctx.scale as f32;

        for index in 0..ctx.bar.workspaces {
            let label = (index + 1).to_string();
            let text_width = ctx.text.measure(&label, px).0;
            let centre = x + index as i32 * step + pill / 2;
            let baseline = if ctx.vertical {
                centre as f32 + px * m.text_baseline as f32
            } else {
                ctx.height as f32 / 2.0 + px * m.text_baseline as f32
            };

            let colour = if index == ctx.bar.current_workspace {
                ctx.theme.selection
            } else {
                ctx.theme.bar_foreground_muted
            };

            let text_x = if ctx.vertical {
                (i32::from(canvas.width) as f32 - text_width) / 2.0
            } else {
                centre as f32 - text_width / 2.0
            };
            ctx.text
                .draw_bold(canvas, &label, text_x, baseline, px, colour);
        }
    }

    fn click(&mut self, offset: i32, _width: u16, ctx: &ModuleCtx<'_>) -> Option<ClickAction> {
        let m = ctx.theme.metrics;

        let pill = (m.bar.workspace_pill * ctx.scale).round().max(1.0) as i32;
        let gap = (m.bar.item_gap * ctx.scale).round() as i32;
        let index = item_index(offset.max(0), pill, gap)?;
        (index < ctx.bar.workspaces).then_some(ClickAction::FocusWorkspace(index))
    }
}

struct LayoutModule;

impl Module for LayoutModule {
    fn name(&self) -> &'static str {
        "layout"
    }

    fn measure(&self, ctx: &ModuleCtx<'_>) -> u16 {
        let m = ctx.theme.metrics;

        let px = m.bar.small_font_size as f32 * ctx.scale as f32;
        ctx.text.measure(layout_label(ctx.bar.layout), px).0 as u16
            + (m.bar.padding * ctx.scale) as u16 * 2
    }

    fn draw(&self, ctx: &ModuleCtx<'_>, canvas: &mut Raster, x: i32, _width: u16) {
        let m = ctx.theme.metrics;

        let px = m.bar.small_font_size as f32 * ctx.scale as f32;
        let baseline = ctx.height as f32 / 2.0 + px * m.text_baseline as f32;
        let padding = (m.bar.padding * ctx.scale) as i32;
        let label = layout_label(ctx.bar.layout);

        if ctx.vertical {
            let (rotated_width, _) = ctx.text.rotated_size(label, px);
            ctx.text.draw_rotated_cw(
                canvas,
                label,
                (i32::from(canvas.width) - i32::from(rotated_width)) / 2,
                x + padding,
                px,
                ctx.theme.bar_foreground_dim,
            );
        } else {
            ctx.text.draw(
                canvas,
                label,
                (x + padding) as f32,
                baseline,
                px,
                ctx.theme.bar_foreground_dim,
            );
        }
    }
}

fn layout_label(mode: LayoutMode) -> &'static str {
    match mode {
        LayoutMode::Stacking => "stacking",
        LayoutMode::Tiling => "tiling",
    }
}

/// Measures zero and draws nothing. Between two modules it pushes what follows
/// to the right; in the default config it separates the left group from the
/// right group.
struct SpacerModule;

impl Module for SpacerModule {
    fn name(&self) -> &'static str {
        "spacer"
    }

    fn measure(&self, _ctx: &ModuleCtx<'_>) -> u16 {
        0
    }

    fn draw(&self, _ctx: &ModuleCtx<'_>, _canvas: &mut Raster, _x: i32, _width: u16) {}
}

/// Wi-Fi and Bluetooth indicators, present only when the hardware is.
///
/// Detection is a filesystem check rather than a background service: a wireless
/// interface appears as `/sys/class/net/*/wireless`, an adapter as
/// `/sys/class/bluetooth/hci0`.
/// Wi-Fi and Bluetooth indicators.
///
/// A pure view of [`crate::network`]'s state: the monitor thread does the
/// probing, so this module has nothing of its own to keep and cannot disagree
/// with the network panel.
struct StatusModule;

impl Module for StatusModule {
    fn name(&self) -> &'static str {
        "status"
    }

    fn measure(&self, ctx: &ModuleCtx<'_>) -> u16 {
        let m = ctx.theme.metrics;

        let count = u16::from(ctx.bar.network.wifi) + u16::from(ctx.bar.network.bluetooth);
        count.saturating_mul((m.bar.glyph * ctx.scale) as u16)
    }

    fn draw(&self, ctx: &ModuleCtx<'_>, canvas: &mut Raster, x: i32, _width: u16) {
        let m = ctx.theme.metrics;

        let size = (m.bar.glyph * ctx.scale).round() as u16;
        let mut cursor = x;

        for (present, name) in [
            (ctx.bar.network.wifi, "status-wifi"),
            (ctx.bar.network.bluetooth, "status-bluetooth"),
        ] {
            if !present {
                continue;
            }
            if let Some(image) = ctx.glyphs.get(name) {
                // A radio that is switched off is drawn dim, which is how the
                // indicator shows that a click would switch it on.
                let switched_off = match name {
                    "status-bluetooth" => !ctx.bar.network.bluetooth_on,
                    "status-wifi" => !ctx.bar.network.wifi_on,
                    _ => false,
                };
                let opacity = if switched_off {
                    m.bar.dim_opacity as f32
                } else {
                    1.0
                };
                let (px, py) = if ctx.vertical {
                    ((i32::from(canvas.width) - i32::from(size)) / 2, cursor)
                } else {
                    (cursor, (i32::from(canvas.height) - i32::from(size)) / 2)
                };
                blit(canvas, image, px, py, opacity);
            }
            cursor += i32::from(size);
        }
    }

    /// The network monitor owns the probing; this only mirrors what it last
    /// published. `Bar::tick` calls `sync` with the generation it saw.
    fn update(&mut self, _now: SystemTime) -> bool {
        false
    }

    fn opens_panel(&self) -> bool {
        true
    }

    fn click(&mut self, offset: i32, _width: u16, ctx: &ModuleCtx<'_>) -> Option<ClickAction> {
        let m = ctx.theme.metrics;

        let cell = (m.bar.glyph * ctx.scale).round().max(1.0) as i32;
        let index = (offset / cell).max(0) as usize;

        let mut present = Vec::new();
        if ctx.bar.network.wifi {
            present.push("wifi");
        }
        if ctx.bar.network.bluetooth {
            present.push("bluetooth");
        }

        let network = &ctx.bar.network;
        match present.get(index) {
            // Right click opens the panel for whichever indicator was hit.
            Some(&kind) if opens_panel_click(ctx) => Some(ClickAction::TogglePanel(match kind {
                "bluetooth" => "network",
                _ => "wifi",
            })),
            // Left click switches the radio, which is what a status icon is
            // for. Bluetooth has no device list yet, so that is all it does.
            Some(&"bluetooth") => Some(ClickAction::RunDevice(crate::network::bluetooth_toggle(
                network.bluetooth_on,
            ))),
            Some(&"wifi") => crate::network::wifi_toggle(network).map(ClickAction::RunDevice),
            _ => None,
        }
    }
}

/// System tray, StatusNotifierItem over D-Bus.
///
/// Items are not windows: the host asks each item for its icon and draws it
/// here, then calls back into the item when it is clicked. That is why this
/// draws rather than hosting foreign windows, and why the icons scale with the
/// output like everything else in the bar.
/// Rasterised tray icons, tagged with what produced them.
///
/// Both the generation and the size have to match before the icons can be the
/// same picture, so both are part of the key rather than being assumed.
struct CachedGlyphs {
    generation: u64,
    size: u16,
    glyphs: Vec<(String, Raster)>,
}

struct TrayModule {
    host: crate::tray::TrayHost,
    xembed: crate::xembed::XEmbedHost,
    count: usize,
    xembed_count: usize,
    generation: u64,
    xembed_generation: u64,
    /// Rasterised icons, kept between paints.
    ///
    /// A fresh `IconCache` per paint was the expensive part: it made every
    /// `themed()` lookup a miss, so each paint rescanned the icon theme,
    /// parsed the SVG and rasterised it again, once per item. Keyed by
    /// generation and size, both of which have to change before the icons can
    /// be different.
    glyphs: std::cell::RefCell<Option<CachedGlyphs>>,
}

impl TrayModule {
    fn new() -> Self {
        Self {
            // Starting never fails: an unavailable bus leaves an empty tray.
            host: crate::tray::TrayHost::start()
                .expect("TrayHost::start is infallible by construction"),
            xembed: crate::xembed::XEmbedHost::start(),
            count: 0,
            xembed_count: 0,
            generation: 0,
            xembed_generation: 0,
            glyphs: std::cell::RefCell::new(None),
        }
    }
}

impl Module for TrayModule {
    fn name(&self) -> &'static str {
        "tray"
    }

    fn tray_host(&self) -> Option<crate::tray::TrayHost> {
        Some(self.host.clone())
    }

    fn xembed_host(&self) -> Option<crate::xembed::XEmbedHost> {
        Some(self.xembed.clone())
    }

    fn measure(&self, ctx: &ModuleCtx<'_>) -> u16 {
        let m = ctx.theme.metrics;

        let count = self.count + self.xembed_count;
        if count == 0 {
            return 0;
        }
        let cell = (m.bar.glyph * ctx.scale).round().max(1.0) as u16;
        let gap = (m.bar.item_gap * ctx.scale).round() as u16;
        cell.saturating_mul(count as u16)
            .saturating_add(gap.saturating_mul(count.saturating_sub(1) as u16))
    }

    fn draw(&self, ctx: &ModuleCtx<'_>, canvas: &mut Raster, x: i32, _width: u16) {
        let m = ctx.theme.metrics;

        let cell = (m.bar.glyph * ctx.scale).round().max(1.0) as i32;
        let step = cell + (m.bar.item_gap * ctx.scale).round() as i32;

        for index in 0..self.count {
            let slot = self.xembed_count + index;
            let (px, py) = if ctx.vertical {
                ((i32::from(canvas.width) - cell) / 2, x + slot as i32 * step)
            } else {
                (
                    x + slot as i32 * step,
                    (i32::from(canvas.height) - cell) / 2,
                )
            };
            if let Some(image) = ctx.glyphs.get(&format!("tray-{index}")) {
                blit(canvas, image, px, py, 1.0);
            } else {
                // An item whose icon could not be decoded still occupies a
                // cell. Draw a placeholder instead of leaving a blank hover.
                let title = self
                    .host
                    .snapshot()
                    .get(index)
                    .map(|item| item.title.clone())
                    .unwrap_or_default();
                let initial = title
                    .chars()
                    .next()
                    .map(|ch| ch.to_string())
                    .unwrap_or_else(|| "?".to_string());
                let placeholder =
                    crate::icons::placeholder(cell as u16, ctx.theme, ctx.text, &initial);
                blit(canvas, &placeholder, px, py, 1.0);
            }
        }
    }

    fn update(&mut self, _now: SystemTime) -> bool {
        let generation = self.host.generation();
        let xembed_generation = self.xembed.generation();
        if generation == self.generation && xembed_generation == self.xembed_generation {
            return false;
        }

        self.generation = generation;
        self.count = self.host.snapshot().len();
        self.xembed_generation = xembed_generation;
        self.xembed_count = self.xembed.count();
        true
    }

    fn opens_panel(&self) -> bool {
        true
    }

    fn click(&mut self, offset: i32, _width: u16, ctx: &ModuleCtx<'_>) -> Option<ClickAction> {
        let m = ctx.theme.metrics;

        let cell = (m.bar.glyph * ctx.scale).round().max(1.0) as i32;
        let gap = (m.bar.item_gap * ctx.scale).round() as i32;
        let step = cell + gap;
        let relative = offset - self.xembed_count as i32 * step;
        if relative < 0 {
            return None;
        }
        let index = item_index(relative, cell, gap)?;

        if index >= self.count {
            return None;
        }

        // Left activates, middle asks for the secondary action, right opens the
        // item's own menu. All three are the item's decision; the bar only
        // reports which button was used.
        tracing::debug!(index, button = ?ctx.tray_button, "tray module click");
        self.host
            .click(index, ctx.tray_button, ctx.pointer.0, ctx.pointer.1);
        None
    }

    fn glyphs(&self, size: u16) -> Vec<(String, Raster)> {
        // The icons can only differ when the generation or the size does, so a
        // repaint caused by the clock or a workspace switch reuses them.
        if let Some(cached) = self.glyphs.borrow().as_ref()
            && cached.generation == self.generation
            && cached.size == size
        {
            return cached.glyphs.clone();
        }

        let items = self.host.snapshot();
        let mut cache = crate::icons::IconCache::new();
        let mut out = Vec::with_capacity(items.len());

        for (index, item) in items.iter().enumerate() {
            cache.add_root(&item.icon_theme_path);
            let raster = item
                .icon_pixels
                .as_ref()
                .and_then(|(width, height, pixels)| {
                    crate::icons::from_rgba(pixels, *width, *height, size)
                })
                .or_else(|| cache.themed(None, &item.icon_name, size));

            if let Some(raster) = raster {
                out.push((format!("tray-{index}"), raster));
            }
        }

        *self.glyphs.borrow_mut() = Some(CachedGlyphs {
            generation: self.generation,
            size,
            glyphs: out.clone(),
        });
        out
    }
}

/// The wired link indicator, also a pure view of the network monitor.
struct EthernetModule;

impl Module for EthernetModule {
    fn name(&self) -> &'static str {
        "ethernet"
    }

    fn measure(&self, ctx: &ModuleCtx<'_>) -> u16 {
        let m = ctx.theme.metrics;

        if !ctx.bar.network.ethernet {
            return 0;
        }
        if ctx.glyphs.contains_key("status-ethernet") {
            (m.bar.glyph * ctx.scale) as u16
        } else {
            let px = m.bar.small_font_size as f32 * ctx.scale as f32;
            ctx.text.measure("ETH", px).0 as u16 + (m.bar.padding * ctx.scale) as u16 * 2
        }
    }

    fn draw(&self, ctx: &ModuleCtx<'_>, canvas: &mut Raster, x: i32, _width: u16) {
        let m = ctx.theme.metrics;

        if !ctx.bar.network.ethernet {
            return;
        }

        let size = (m.bar.glyph * ctx.scale).round() as u16;
        let opacity = if ctx.bar.network.ethernet_up {
            1.0
        } else {
            ctx.theme.metrics.bar.dim_opacity as f32
        };
        let colour = ctx
            .theme
            .bar_foreground
            .with_alpha(if ctx.bar.network.ethernet_up {
                0xff
            } else {
                0x70
            });

        if let Some(image) = ctx.glyphs.get("status-ethernet") {
            let (px, py) = if ctx.vertical {
                ((i32::from(canvas.width) - i32::from(size)) / 2, x)
            } else {
                (x, (i32::from(canvas.height) - i32::from(size)) / 2)
            };
            blit(canvas, image, px, py, opacity);
        } else {
            let px = m.bar.small_font_size as f32 * ctx.scale as f32;
            if ctx.vertical {
                let (rotated_width, _) = ctx.text.rotated_size("ETH", px);
                ctx.text.draw_rotated_cw(
                    canvas,
                    "ETH",
                    (i32::from(canvas.width) - i32::from(rotated_width)) / 2,
                    x + (m.bar.padding * ctx.scale) as i32,
                    px,
                    colour,
                );
            } else {
                let baseline = canvas.height as f32 / 2.0 + px * m.text_baseline as f32;
                ctx.text.draw(
                    canvas,
                    "ETH",
                    (x + (m.bar.padding * ctx.scale) as i32) as f32,
                    baseline,
                    px,
                    colour,
                );
            }
        }
    }

    /// The network monitor owns the probing; this module only draws it.
    fn update(&mut self, _now: SystemTime) -> bool {
        false
    }

    /// Left click brings the cable up or down; right click opens the wired
    /// panel, which is where the link state, the interface name and the address
    /// are.
    fn opens_panel(&self) -> bool {
        true
    }

    fn click(&mut self, _offset: i32, _width: u16, ctx: &ModuleCtx<'_>) -> Option<ClickAction> {
        let network = &ctx.bar.network;
        if !network.ethernet {
            return None;
        }
        if opens_panel_click(ctx) {
            return Some(ClickAction::TogglePanel("ethernet"));
        }
        crate::network::ethernet_toggle(network).map(ClickAction::RunDevice)
    }
}

/// The default output's volume.
///
/// A pure view of [`crate::sound`]'s state: the monitor thread owns the process
/// forks, and this module draws the number it last published. That is why a
/// second output's bar shows the same volume without a second thread.
struct SoundModule;

impl Module for SoundModule {
    fn name(&self) -> &'static str {
        "sound"
    }

    fn measure(&self, ctx: &ModuleCtx<'_>) -> u16 {
        let m = ctx.theme.metrics;

        if !ctx.bar.sound.available {
            return 0;
        }

        let px = m.bar.small_font_size as f32 * ctx.scale as f32;
        let text = format!("{}%", ctx.bar.sound.volume);
        let text_width = ctx.text.measure(&text, px).0;
        let icon = (m.bar.glyph * ctx.scale) as u16;
        let has_icon = ctx.glyphs.contains_key("status-volume")
            || ctx.glyphs.contains_key("status-volume-muted");
        if ctx.vertical {
            if has_icon {
                icon
            } else {
                text_width as u16 + (m.bar.padding * ctx.scale) as u16 * 2
            }
        } else if has_icon {
            icon + (m.bar.icon_label_gap * ctx.scale) as u16 + text_width as u16
        } else {
            text_width as u16 + (m.bar.padding * ctx.scale) as u16 * 2
        }
    }

    fn draw(&self, ctx: &ModuleCtx<'_>, canvas: &mut Raster, x: i32, _width: u16) {
        let m = ctx.theme.metrics;

        if !ctx.bar.sound.available {
            return;
        }

        let px = m.bar.small_font_size as f32 * ctx.scale as f32;
        let text = format!("{}%", ctx.bar.sound.volume);
        let baseline = canvas.height as f32 / 2.0 + px * m.text_baseline as f32;
        let icon_name = if ctx.bar.sound.muted {
            "status-volume-muted"
        } else {
            "status-volume"
        };
        let icon = ctx
            .glyphs
            .get(icon_name)
            .or_else(|| ctx.glyphs.get("status-volume"));
        let colour = if ctx.bar.sound.muted {
            ctx.theme.bar_foreground_disabled
        } else {
            ctx.theme.bar_foreground
        };

        if ctx.vertical {
            if let Some(icon) = icon {
                let size = (m.bar.glyph * ctx.scale).round() as u16;
                blit(
                    canvas,
                    icon,
                    (i32::from(canvas.width) - i32::from(size)) / 2,
                    x,
                    if ctx.bar.sound.muted {
                        m.bar.muted_opacity as f32
                    } else {
                        1.0
                    },
                );
            } else {
                let (rotated_width, _) = ctx.text.rotated_size(&text, px);
                ctx.text.draw_rotated_cw(
                    canvas,
                    &text,
                    (i32::from(canvas.width) - i32::from(rotated_width)) / 2,
                    x + (m.bar.padding * ctx.scale) as i32,
                    px,
                    colour,
                );
            }
            return;
        }

        let mut text_x = x + (m.bar.padding * ctx.scale) as i32;
        if let Some(icon) = icon {
            let size = (m.bar.glyph * ctx.scale).round() as u16;
            let y = (i32::from(canvas.height) - i32::from(size)) / 2;
            blit(
                canvas,
                icon,
                x,
                y,
                if ctx.bar.sound.muted {
                    m.bar.muted_opacity as f32
                } else {
                    1.0
                },
            );
            text_x = x + i32::from(size) + (m.bar.icon_label_gap * ctx.scale) as i32;
        }

        ctx.text
            .draw(canvas, &text, text_x as f32, baseline, px, colour);
    }

    fn update(&mut self, _now: SystemTime) -> bool {
        false
    }

    /// Left click mutes or unmutes the default output, the way a volume key
    /// does; right click opens the panel with the sliders and the per-output
    /// and per-application controls.
    fn opens_panel(&self) -> bool {
        true
    }

    fn click(&mut self, _offset: i32, _width: u16, ctx: &ModuleCtx<'_>) -> Option<ClickAction> {
        if !ctx.bar.sound.available {
            return None;
        }
        if opens_panel_click(ctx) {
            return Some(ClickAction::TogglePanel("sound"));
        }
        Some(ClickAction::ToggleMute)
    }
}

struct CaffeineModule;

impl Module for CaffeineModule {
    fn name(&self) -> &'static str {
        "caffeine"
    }

    fn measure(&self, ctx: &ModuleCtx<'_>) -> u16 {
        let m = ctx.theme.metrics;

        if ctx.glyphs.contains_key("status-caffeine") {
            (m.bar.glyph * ctx.scale) as u16
        } else {
            let px = m.bar.small_font_size as f32 * ctx.scale as f32;
            ctx.text.measure("C", px).0 as u16 + (m.bar.padding * ctx.scale) as u16 * 2
        }
    }

    fn draw(&self, ctx: &ModuleCtx<'_>, canvas: &mut Raster, x: i32, _width: u16) {
        let m = ctx.theme.metrics;

        let size = (m.bar.glyph * ctx.scale).round() as u16;
        let opacity = if ctx.bar.caffeine {
            1.0
        } else {
            m.bar.off_opacity as f32
        };
        let label = if ctx.bar.caffeine { "C" } else { "c" };
        let colour =
            ctx.theme
                .bar_foreground
                .with_alpha(if ctx.bar.caffeine { 0xff } else { 0x60 });

        if let Some(image) = ctx.glyphs.get("status-caffeine") {
            let (px, py) = if ctx.vertical {
                ((i32::from(canvas.width) - i32::from(size)) / 2, x)
            } else {
                (x, (i32::from(canvas.height) - i32::from(size)) / 2)
            };
            blit(canvas, image, px, py, opacity);
        } else {
            let px = m.bar.small_font_size as f32 * ctx.scale as f32;
            if ctx.vertical {
                let (rotated_width, _) = ctx.text.rotated_size(label, px);
                ctx.text.draw_rotated_cw(
                    canvas,
                    label,
                    (i32::from(canvas.width) - i32::from(rotated_width)) / 2,
                    x + (m.bar.padding * ctx.scale) as i32,
                    px,
                    colour,
                );
            } else {
                let baseline = canvas.height as f32 / 2.0 + px * m.text_baseline as f32;
                ctx.text.draw(
                    canvas,
                    label,
                    (x + (m.bar.padding * ctx.scale) as i32) as f32,
                    baseline,
                    px,
                    colour,
                );
            }
        }
    }

    fn click(&mut self, _offset: i32, _width: u16, _ctx: &ModuleCtx<'_>) -> Option<ClickAction> {
        Some(ClickAction::ToggleCaffeine)
    }
}

struct DockBarModule;

impl DockBarModule {
    /// Icon cell, gap and padding for this module, in device pixels.
    fn metrics(scale: f64, m: crate::theme::Metrics) -> (i32, i32, i32) {
        let b = m.bar;
        (
            (b.glyph * scale).round().max(1.0) as i32,
            (b.item_gap * scale).round().max(0.0) as i32,
            (b.padding * scale).round().max(0.0) as i32,
        )
    }
}

impl Module for DockBarModule {
    fn name(&self) -> &'static str {
        "dock"
    }

    fn measure(&self, ctx: &ModuleCtx<'_>) -> u16 {
        let count = ctx.bar.dock_items.len();
        if count == 0 {
            return 0;
        }
        let (icon, gap, padding) = Self::metrics(ctx.scale, ctx.theme.metrics);
        let content = count as i32 * icon + (count.saturating_sub(1) as i32) * gap + padding * 2;
        content.max(0) as u16
    }

    fn draw(&self, ctx: &ModuleCtx<'_>, canvas: &mut Raster, x: i32, _width: u16) {
        let m = ctx.theme.metrics;
        let (icon, gap, padding) = Self::metrics(ctx.scale, ctx.theme.metrics);
        let mut cursor = x + padding;

        for (index, item) in ctx.bar.dock_items.iter().enumerate() {
            let opacity = if item.window.is_some() {
                1.0
            } else {
                m.bar.pinned_opacity as f32
            };
            let (px, py) = if ctx.vertical {
                ((i32::from(canvas.width) - icon) / 2, cursor)
            } else {
                (cursor, (i32::from(canvas.height) - icon) / 2)
            };

            if let Some(image) = ctx.glyphs.get(&format!("dock-{index}")) {
                blit(canvas, image, px, py, opacity);
            } else {
                // Missing dock icons still own a cell; an empty cell would make
                // the hover pill look broken.
                let initial = item
                    .title
                    .chars()
                    .next()
                    .map(|ch| ch.to_string())
                    .unwrap_or_else(|| "?".to_string());
                let placeholder =
                    crate::icons::placeholder(icon as u16, ctx.theme, ctx.text, &initial);
                blit(canvas, &placeholder, px, py, opacity);
            }

            if item.window.is_some() {
                crate::dock::draw_window_indicators(
                    canvas,
                    ctx.text,
                    px,
                    py,
                    icon,
                    item.windows.len(),
                    item.focused,
                    ctx.scale,
                    ctx.theme.indicator,
                    ctx.theme.indicator_inactive,
                    ctx.theme.accent,
                    ctx.theme.border,
                    ctx.theme.bar_foreground,
                    ctx.theme.metrics.dock,
                    ctx.theme,
                );
            }

            cursor += icon + gap;
        }
    }

    fn click(&mut self, offset: i32, _width: u16, ctx: &ModuleCtx<'_>) -> Option<ClickAction> {
        let (icon, gap, padding) = Self::metrics(ctx.scale, ctx.theme.metrics);
        let relative = offset - padding;
        let index = item_index(relative, icon, gap)?;
        let item = ctx.bar.dock_items.get(index)?;
        if let Some(window) = item.window {
            Some(ClickAction::DockWindow(window))
        } else {
            item.exec.clone().map(ClickAction::Run)
        }
    }
}

struct ClockModule {
    last: String,
    format: String,
    /// The finest time unit the format can display, in seconds: `strftime` is
    /// only rerun when that unit rolls over. The default `%a %d %b %H:%M` can
    /// only change once a minute, so it is formatted once a minute instead of
    /// once per loop iteration.
    granularity: u64,
    /// The unit the last format belongs to, as epoch seconds divided by
    /// `granularity`.
    slot: Option<u64>,
}

impl ClockModule {
    fn new(options: Option<&toml::Value>) -> Self {
        let format = clock_format(options);
        Self {
            last: String::new(),
            granularity: clock_granularity(&format),
            format,
            slot: None,
        }
    }
}

/// The finest unit `format` can display, in seconds.
///
/// An unrecognised conversion is treated as per-second, which is only ever
/// slower than it needs to be.
fn clock_granularity(format: &str) -> u64 {
    let mut has_hour = false;
    let mut chars = format.chars();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            continue;
        }
        match chars.next() {
            // `%T` and `%r` carry seconds, `%R` does not.
            Some('S' | 's' | 'T' | 'r') => return 1,
            Some('M' | 'R' | 'H' | 'I' | 'p' | 'P' | 'l' | 'k') => has_hour = true,
            // Anything else, `%` included, is not a time field this can reason
            // about; keep the conservative cadence.
            Some(_) => {}
            None => {}
        }
    }
    if has_hour { 60 } else { 3600 }
}

impl Module for ClockModule {
    fn name(&self) -> &'static str {
        "clock"
    }

    fn measure(&self, ctx: &ModuleCtx<'_>) -> u16 {
        let m = ctx.theme.metrics;

        let px = ctx.font_size * ctx.scale as f32;
        ctx.text.measure_bold(&ctx.clock, px).0 as u16 + (m.bar.padding * ctx.scale) as u16 * 2
    }

    fn draw(&self, ctx: &ModuleCtx<'_>, canvas: &mut Raster, x: i32, _width: u16) {
        let m = ctx.theme.metrics;

        let px = ctx.font_size * ctx.scale as f32;
        let baseline = ctx.height as f32 / 2.0 + px * m.text_baseline as f32;
        let padding = (m.bar.padding * ctx.scale) as i32;

        if ctx.vertical {
            let (rotated_width, _) = ctx.text.rotated_size(&ctx.clock, px);
            ctx.text.draw_rotated_cw(
                canvas,
                &ctx.clock,
                (i32::from(canvas.width) - i32::from(rotated_width)) / 2,
                x + padding,
                px,
                ctx.theme.bar_foreground,
            );
        } else {
            ctx.text.draw_bold(
                canvas,
                &ctx.clock,
                (x + padding) as f32,
                baseline,
                px,
                ctx.theme.bar_foreground,
            );
        }
    }

    fn update(&mut self, _now: SystemTime) -> bool {
        let seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        let slot = seconds / self.granularity;
        if self.slot == Some(slot) {
            return false;
        }
        // The first update fills the slot; the clock was formatted when the
        // module was created.
        if self.slot.is_none() {
            self.slot = Some(slot);
            if self.last.is_empty() {
                self.last = current_clock(&self.format);
                return true;
            }
            return false;
        }
        self.slot = Some(slot);
        let now = current_clock(&self.format);
        if now != self.last {
            self.last = now;
            return true;
        }
        false
    }

    fn click(&mut self, _offset: i32, _width: u16, _ctx: &ModuleCtx<'_>) -> Option<ClickAction> {
        Some(ClickAction::ToggleCalendar)
    }
}

/// Whether the launcher shows application icons, from
/// `[bar.module_options.launcher] icons`.
fn launcher_icons_enabled(options: Option<&toml::Value>) -> bool {
    module_icons_enabled(options)
}

/// Whether a module that can show icons shows them, from `icons` in its
/// `[bar.module_options.<module>]` table. On unless it says otherwise, which is
/// how the launcher has always behaved.
fn module_icons_enabled(options: Option<&toml::Value>) -> bool {
    options
        .and_then(|value| value.get("icons"))
        .and_then(|value| value.as_bool())
        .unwrap_or(true)
}

/// The `strftime` format the clock uses, from `[bar.module_options.clock]`.
fn clock_format(options: Option<&toml::Value>) -> String {
    options
        .and_then(|value| value.get("format"))
        .and_then(|value| value.as_str())
        .filter(|format| !format.is_empty())
        .unwrap_or(DEFAULT_CLOCK_FORMAT)
        .to_string()
}

/// Local time, formatted with `strftime` so the date and the time share one
/// config key. `localtime_r` rather than a timezone crate: one libc call is
/// cheaper than a dependency and honours the user's locale.
fn current_clock(format: &str) -> String {
    local_now()
        .map(|tm| format_tm(&tm, format))
        .unwrap_or_default()
}

fn local_now() -> Option<libc::tm> {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as libc::time_t)
        .unwrap_or(0);

    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let result = unsafe { libc::localtime_r(&seconds, &mut tm) };
    (!result.is_null()).then_some(tm)
}

fn format_tm(tm: &libc::tm, format: &str) -> String {
    let Ok(format) = CString::new(format) else {
        return String::new();
    };

    let mut buffer = [0u8; 128];
    let len = unsafe {
        libc::strftime(
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            format.as_ptr(),
            tm,
        )
    };

    if len == 0 {
        return String::new();
    }

    String::from_utf8_lossy(&buffer[..len]).into_owned()
}

fn month_tm(year: i32, month: u32) -> libc::tm {
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = year - 1900;
    tm.tm_mon = month as i32 - 1;
    tm.tm_mday = 1;
    tm.tm_isdst = -1;
    unsafe { libc::mktime(&mut tm) };
    tm
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        _ => 30,
    }
}

fn weekday_labels() -> Vec<String> {
    let mut labels = Vec::with_capacity(7);
    for day in 1..=7 {
        // 2024-01-01 was a Monday; the calendar draws Monday first.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        tm.tm_year = 124;
        tm.tm_mon = 0;
        tm.tm_mday = day;
        tm.tm_isdst = -1;
        unsafe { libc::mktime(&mut tm) };
        labels.push(format_tm(&tm, "%a"));
    }
    labels
}

// ------------------------------------------------------------------ calendar

/// The month view opened by clicking the clock. Like every other WM surface it
/// is an override-redirect window drawn by us, so it works on any X11 session
/// without a toolkit or a DBus calendar service.
struct Calendar {
    window: Window,
    /// Sizes and timings copied from the theme; refreshed when it is drawn.
    metrics: crate::theme::Metrics,
    animations: crate::theme::Animations,
    geometry: (i16, i16, u16, u16),
    year: i32,
    month: u32,
    scale: f64,
    radius: u16,
    hover_button: Option<usize>,
    flash: Option<(i32, i32, Instant)>,
    last_uploaded: Option<Raster>,
    dirty: bool,
}

impl Calendar {
    fn open(
        x11: &X11,
        anchor: (i16, i16),
        scale: f64,
        radius: u16,
        metrics: crate::theme::Metrics,
        animations: crate::theme::Animations,
    ) -> Result<Self> {
        let m = metrics.calendar;
        let width = ((m.weeks as f64 * m.cell_width + 2.0 * m.padding) * scale)
            .round()
            .max(1.0) as u16;
        let height = ((m.header_height
            + m.weekday_height
            + m.weeks as f64 * m.row_height
            + m.bottom_padding)
            * scale)
            .round()
            .max(1.0) as u16;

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
                        | EventMask::POINTER_MOTION
                        | EventMask::LEAVE_WINDOW,
                ),
        )?;

        x11.set_string(window, x11.atoms.net_wm_name, "maverick calendar")?;
        x11.conn.map_window(window)?;
        if let Err(err) = maverick_ui::shape::squircle_window(
            &x11.conn,
            window,
            width,
            height,
            maverick_ui::shape::Corners::top_square_bottom(radius),
            metrics.roundness.into(),
        ) {
            tracing::warn!(%err, "cannot shape the calendar");
        }
        x11.flush();

        let now = local_now().unwrap_or_else(|| unsafe { std::mem::zeroed() });
        Ok(Self {
            window,
            metrics,
            animations,
            geometry: (x as i16, y as i16, width, height),
            year: now.tm_year + 1900,
            month: (now.tm_mon + 1).max(1) as u32,
            scale,
            radius,
            hover_button: None,
            flash: None,
            last_uploaded: None,
            dirty: true,
        })
    }

    fn contains(&self, window: Window) -> bool {
        window == self.window
    }

    fn close(&mut self, x11: &X11) {
        let _ = x11.conn.destroy_window(self.window);
        x11.flush();
    }

    fn header_height(&self) -> i32 {
        (self.metrics.calendar.header_height * self.scale) as i32
    }

    fn header_buttons(&self) -> [(i32, i32); 4] {
        let (_, _, width, _) = self.geometry;
        let m = self.metrics.calendar;
        let pad = (m.padding * self.scale) as i32;
        let button = (m.button_width * self.scale) as i32;
        [
            (pad, button),
            (pad + button, button),
            (i32::from(width) - pad - 2 * button, button),
            (i32::from(width) - pad - button, button),
        ]
    }

    fn pointer_motion(&mut self, x: i32, y: i32) -> bool {
        let hover_button = if y >= 0 && y < self.header_height() {
            self.header_buttons()
                .iter()
                .position(|(left, width)| x >= *left && x < *left + *width)
        } else {
            None
        };
        if hover_button == self.hover_button {
            return false;
        }
        self.hover_button = hover_button;
        self.dirty = true;
        true
    }

    fn pointer_leave(&mut self) -> bool {
        if self.hover_button.take().is_none() {
            return false;
        }
        self.dirty = true;
        true
    }

    fn flash_active(&self) -> bool {
        let a = self.animations;

        self.flash
            .is_some_and(|(_, _, started)| started.elapsed() < a.flash_duration())
    }

    /// A click in the header arrows moves a month or a year. `false` means the
    /// click was elsewhere and the caller should close the calendar.
    fn click(&mut self, x: i32, y: i32) -> bool {
        if y < 0 || y >= self.header_height() {
            return false;
        }

        for (index, (left, width)) in self.header_buttons().iter().enumerate() {
            if x < *left || x >= *left + *width {
                continue;
            }

            match index {
                0 => self.year -= 1,
                1 => self.previous_month(),
                2 => self.next_month(),
                _ => self.year += 1,
            }
            self.flash = Some((x, y, Instant::now()));
            self.dirty = true;
            return true;
        }

        false
    }

    fn previous_month(&mut self) {
        if self.month == 1 {
            self.year -= 1;
            self.month = 12;
        } else {
            self.month -= 1;
        }
    }

    fn next_month(&mut self) {
        if self.month == 12 {
            self.year += 1;
            self.month = 1;
        } else {
            self.month += 1;
        }
    }

    fn draw(&mut self, theme: &mut Theme, text: &TextEngine) -> Raster {
        self.metrics = theme.metrics;
        self.animations = theme.animations;
        let m = self.metrics;
        let a = self.animations;

        let (_, _, width, height) = self.geometry;
        let menu_paint = theme.paints.menu.clone();
        let menu_fallback = theme.menu_background;
        let mut canvas = theme.surface(&menu_paint, width, height, menu_fallback);

        let c = m.calendar;
        let header_h = (c.header_height * self.scale) as i32;
        let weekday_h = (c.weekday_height * self.scale) as i32;
        let row_h = (c.row_height * self.scale) as i32;
        let px = c.day_font_size as f32 * self.scale as f32;
        let small = c.label_font_size as f32 * self.scale as f32;
        let cell_w = i32::from(width) / c.weeks.max(1) as i32;

        if let Some(index) = self.hover_button
            && let Some((left, button_width)) = self.header_buttons().get(index).copied()
        {
            let top = (header_h - button_width) / 2;
            let button_size = button_width.clamp(1, i32::from(u16::MAX)) as u16;
            let hover = theme.paints.hover.clone();
            let fallback = theme.hover_background;
            let bounds = (
                left as f32,
                top as f32,
                f32::from(button_size),
                f32::from(button_size),
            );
            match crate::theme::squircle_rect(
                bounds.0,
                bounds.1,
                bounds.2,
                bounds.3,
                theme.roundness(),
            ) {
                Some(path) => theme.paint_path(&mut canvas, bounds, &path, &hover, fallback, 1.0),
                None => theme.paint_rect(
                    &mut canvas,
                    bounds.0,
                    bounds.1,
                    bounds.2,
                    bounds.3,
                    &hover,
                    fallback,
                    1.0,
                ),
            }
        }

        let month = month_tm(self.year, self.month);
        let title = format_tm(&month, "%B %Y");
        draw_centered(
            &mut canvas,
            text,
            &title,
            i32::from(width) / 2,
            header_h / 2 + (px * m.text_baseline as f32) as i32,
            px,
            theme.menu_foreground,
            true,
        );

        for ((left, button_width), glyph) in
            self.header_buttons().into_iter().zip(["«", "‹", "›", "»"])
        {
            draw_centered(
                &mut canvas,
                text,
                glyph,
                left + button_width / 2,
                header_h / 2 + (small * m.text_baseline as f32) as i32,
                small,
                theme.menu_foreground_dim,
                true,
            );
        }

        let today = local_now();
        let first = (month.tm_wday + 6) % 7;
        let days = days_in_month(self.year, self.month);
        let grid_top = header_h;
        let day_top = grid_top + weekday_h;
        let muted = theme.menu_foreground_quiet;

        for (index, label) in weekday_labels().iter().enumerate() {
            let centre = index as i32 * cell_w + cell_w / 2;
            draw_centered(
                &mut canvas,
                text,
                label,
                centre,
                grid_top + weekday_h / 2 + (small * m.text_baseline as f32) as i32,
                small,
                theme.menu_foreground_muted,
                true,
            );
        }

        let (previous_year, previous_month) = if self.month == 1 {
            (self.year - 1, 12)
        } else {
            (self.year, self.month - 1)
        };
        let previous_days = days_in_month(previous_year, previous_month);
        for index in 0..first {
            let day = previous_days - first as u32 + 1 + index as u32;
            draw_calendar_day(
                &mut canvas,
                text,
                day,
                index * cell_w,
                day_top,
                cell_w,
                row_h,
                px,
                muted,
                false,
                m.text_baseline as f32,
            );
        }

        for day in 1..=days {
            let index = first + day as i32 - 1;
            let col = index % 7;
            let row = index / 7;
            if row as usize >= c.weeks {
                break;
            }

            let x = col * cell_w;
            let y = day_top + row * row_h;
            let is_today = today.as_ref().is_some_and(|tm| {
                tm.tm_year + 1900 == self.year
                    && (tm.tm_mon + 1) as u32 == self.month
                    && tm.tm_mday as u32 == day
            });

            if is_today {
                let inset_x = (c.today_inset_x * self.scale).round() as i32;
                let inset_y = (c.today_inset_y * self.scale).round() as i32;
                let today = theme.paints.today.clone();
                let fallback = theme.calendar_today;
                let pixel = (
                    (x + inset_x) as f32,
                    (y + inset_y) as f32,
                    (cell_w - 2 * inset_x).max(1) as f32,
                    (row_h - 2 * inset_y).max(1) as f32,
                );
                match crate::theme::squircle_rect(
                    pixel.0,
                    pixel.1,
                    pixel.2,
                    pixel.3,
                    theme.roundness(),
                ) {
                    Some(path) => {
                        theme.paint_path(&mut canvas, pixel, &path, &today, fallback, 1.0)
                    }
                    None => theme.paint_rect(
                        &mut canvas,
                        pixel.0,
                        pixel.1,
                        pixel.2,
                        pixel.3,
                        &today,
                        fallback,
                        1.0,
                    ),
                }
            }

            draw_centered(
                &mut canvas,
                text,
                &day.to_string(),
                x + cell_w / 2,
                y + row_h / 2 + (px * m.text_baseline as f32) as i32,
                px,
                if is_today {
                    theme.accent
                } else {
                    theme.menu_foreground
                },
                true,
            );
        }

        let (next_year, next_month) = if self.month == 12 {
            (self.year + 1, 1)
        } else {
            (self.year, self.month + 1)
        };
        let next_days = days_in_month(next_year, next_month) as i32;
        let occupied = first + days as i32;
        for day in 1..=((c.weeks as i32 * 7) - occupied).max(0) {
            let index = occupied + day - 1;
            let col = index % 7;
            let row = index / 7;
            if row as usize >= c.weeks || day > next_days {
                break;
            }
            draw_calendar_day(
                &mut canvas,
                text,
                day as u32,
                col * cell_w,
                day_top + row * row_h,
                cell_w,
                row_h,
                px,
                muted,
                false,
                m.text_baseline as f32,
            );
        }

        if let Some((x, y, started)) = self.flash {
            let progress = started.elapsed().as_secs_f32() / a.flash_duration().as_secs_f32();
            if progress < 1.0 {
                crate::theme::draw_click_flash(
                    &mut canvas,
                    (x, y),
                    self.scale,
                    progress,
                    theme.accent,
                    &theme.animations.flash,
                );
            }
        }

        let radius = f32::from(self.radius);
        crate::theme::paint_surface_outline_gradient(
            &mut canvas,
            0.0,
            0.0,
            f32::from(width),
            f32::from(height),
            [0.0, 0.0, radius, radius],
            self.scale as f32,
            theme.outline_top,
            theme.outline_bottom,
            crate::theme::OmitEdge::Top,
            theme.roundness(),
        );

        let _ = height;
        canvas
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_calendar_day(
    canvas: &mut Raster,
    text: &TextEngine,
    day: u32,
    x: i32,
    y: i32,
    cell_width: i32,
    row_height: i32,
    px: f32,
    colour: crate::theme::Rgba,
    bold: bool,
    baseline_fraction: f32,
) {
    draw_centered(
        canvas,
        text,
        &day.to_string(),
        x + cell_width / 2,
        y + row_height / 2 + (px * baseline_fraction) as i32,
        px,
        colour,
        bold,
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ThumbPlacement {
    Below,
    Above,
    Right,
    Left,
}

pub(crate) struct ThumbPopup {
    pub(crate) window: Window,
    pub(crate) geometry: (i16, i16, u16, u16),
    slots: Vec<(i32, i32, u16, u16, Window)>,
    pub(crate) canvas: Raster,
}

impl ThumbPopup {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn open(
        x11: &X11,
        theme: &mut Theme,
        text: &TextEngine,
        windows: &[(Window, String)],
        anchor: (i16, i16),
        placement: ThumbPlacement,
        scale: f64,
        radius: u16,
    ) -> Result<Option<Self>> {
        let t = theme.metrics.thumbnail;
        let thumb_w = (t.width * scale).round().max(t.min_width) as u32;
        let thumb_h = (t.height * scale).round().max(t.min_height) as u32;
        let label_h = (t.label_height * scale).round().max(t.min_label_height) as i32;
        let padding = (t.padding * scale).round().max(t.min_padding) as i32;
        let cell_w = thumb_w as i32 + padding * 2;
        let cell_h = thumb_h as i32 + label_h + padding * 2;
        let vertical = matches!(placement, ThumbPlacement::Left | ThumbPlacement::Right);

        let mut previews = Vec::new();
        for (window, title) in windows {
            let Some((width, height, rgba)) = x11.read_window_rgba(*window) else {
                continue;
            };
            let Some(image) = image::RgbaImage::from_raw(u32::from(width), u32::from(height), rgba)
            else {
                continue;
            };
            let ratio = (thumb_w as f32 / f32::from(width)).min(thumb_h as f32 / f32::from(height));
            let nw = ((f32::from(width) * ratio).round() as u32).max(1);
            let nh = ((f32::from(height) * ratio).round() as u32).max(1);
            let resized = imageops::resize(&image, nw, nh, imageops::FilterType::Triangle);
            previews.push((
                *window,
                Raster {
                    width: nw as u16,
                    height: nh as u16,
                    data: resized.into_raw(),
                },
                title.clone(),
            ));
        }

        if previews.is_empty() {
            return Ok(None);
        }

        let width = if vertical {
            cell_w + padding * 2
        } else {
            previews.len() as i32 * cell_w + padding * 2
        }
        .max(1) as u16;
        let height = if vertical {
            previews.len() as i32 * cell_h + padding * 2
        } else {
            cell_h + padding * 2
        }
        .max(1) as u16;
        let max_x = (i32::from(x11.width) - i32::from(width)).max(0);
        let max_y = (i32::from(x11.height) - i32::from(height)).max(0);
        let (x, y) = match placement {
            ThumbPlacement::Below => (
                i32::from(anchor.0) - i32::from(width) / 2,
                i32::from(anchor.1),
            ),
            ThumbPlacement::Above => (
                i32::from(anchor.0) - i32::from(width) / 2,
                i32::from(anchor.1) - i32::from(height),
            ),
            ThumbPlacement::Right => (
                i32::from(anchor.0),
                i32::from(anchor.1) - i32::from(height) / 2,
            ),
            ThumbPlacement::Left => (
                i32::from(anchor.0) - i32::from(width),
                i32::from(anchor.1) - i32::from(height) / 2,
            ),
        };
        let x = x.clamp(0, max_x);
        let y = y.clamp(0, max_y);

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
        x11.set_string(window, x11.atoms.net_wm_name, "maverick thumbnails")?;
        let corners = match placement {
            ThumbPlacement::Below => maverick_ui::shape::Corners::top_square_bottom(radius),
            ThumbPlacement::Above => maverick_ui::shape::Corners::bottom_square_top(radius),
            ThumbPlacement::Right => maverick_ui::shape::Corners::left_square_right(radius),
            ThumbPlacement::Left => maverick_ui::shape::Corners::right_square_left(radius),
        };
        if let Err(err) = maverick_ui::shape::squircle_window(
            &x11.conn,
            window,
            width,
            height,
            corners,
            Roundness(theme.metrics.roundness),
        ) {
            tracing::warn!(%err, "cannot shape the thumbnails");
        }

        let menu_paint = theme.paints.menu.clone();
        let menu_fallback = theme.menu_background;
        let mut canvas = theme.surface(&menu_paint, width, height, menu_fallback);
        let mut slots = Vec::with_capacity(previews.len());
        let label_px = (t.font_size * scale) as f32;

        for (index, (target, image, title)) in previews.iter().enumerate() {
            let cell_x = padding + if vertical { 0 } else { index as i32 * cell_w };
            let cell_y = padding + if vertical { index as i32 * cell_h } else { 0 };
            let image_x = cell_x + (cell_w - i32::from(image.width)) / 2;
            let image_y = cell_y + padding;
            blit(&mut canvas, image, image_x, image_y, 1.0);

            let label: String = if title.chars().count() > 22 {
                let mut value: String = title.chars().take(21).collect();
                value.push('…');
                value
            } else {
                title.clone()
            };
            let baseline = image_y + i32::from(image.height) + label_h / 2;
            ctx_label(
                &mut canvas,
                text,
                &label,
                cell_x + padding,
                baseline,
                label_px,
                theme.menu_foreground,
            );
            slots.push((cell_x, cell_y, cell_w as u16, cell_h as u16, *target));
        }

        let omit = match placement {
            ThumbPlacement::Below => crate::theme::OmitEdge::Top,
            ThumbPlacement::Above => crate::theme::OmitEdge::Bottom,
            ThumbPlacement::Right => crate::theme::OmitEdge::Left,
            ThumbPlacement::Left => crate::theme::OmitEdge::Right,
        };
        crate::theme::paint_surface_outline_gradient(
            &mut canvas,
            0.0,
            0.0,
            f32::from(width),
            f32::from(height),
            corners.radii(),
            scale as f32,
            theme.outline_top,
            theme.outline_bottom,
            omit,
            theme.roundness(),
        );

        x11.put_rgba(window, x11.frame_depth(), width, height, &canvas.data)?;
        x11.conn.map_window(window)?;
        x11.flush();

        Ok(Some(Self {
            window,
            geometry: (x as i16, y as i16, width, height),
            slots,
            canvas,
        }))
    }

    pub(crate) fn click(&self, x: i32, y: i32) -> Option<Window> {
        self.slots
            .iter()
            .find_map(|(left, top, width, height, window)| {
                (x >= *left
                    && x < *left + i32::from(*width)
                    && y >= *top
                    && y < *top + i32::from(*height))
                .then_some(*window)
            })
    }
}

fn ctx_label(
    canvas: &mut Raster,
    text: &TextEngine,
    value: &str,
    x: i32,
    baseline: i32,
    px: f32,
    colour: crate::theme::Rgba,
) {
    text.draw(canvas, value, x as f32, baseline as f32, px, colour);
}

#[allow(clippy::too_many_arguments)]
fn draw_centered(
    canvas: &mut Raster,
    text: &TextEngine,
    value: &str,
    centre: i32,
    baseline: i32,
    px: f32,
    colour: crate::theme::Rgba,
    bold: bool,
) {
    let (width, _) = if bold {
        text.measure_bold(value, px)
    } else {
        text.measure(value, px)
    };
    if bold {
        text.draw_bold(
            canvas,
            value,
            centre as f32 - width / 2.0,
            baseline as f32,
            px,
            colour,
        );
    } else {
        text.draw(
            canvas,
            value,
            centre as f32 - width / 2.0,
            baseline as f32,
            px,
            colour,
        );
    }
}

// ------------------------------------------------------------------ launcher

/// One leaf of a popup built by the bar rather than by the application.
fn popup_item(label: impl Into<String>, action: impl Into<String>) -> crate::appmenu::MenuEntry {
    crate::appmenu::MenuEntry::Item {
        label: label.into(),
        mnemonic: None,
        action: Some(action.into()),
        target: None,
        submenu: Vec::new(),
    }
}

#[derive(Clone, Copy)]
struct Scrollbar {
    track_x: i32,
    track_y: i32,
    track_width: i32,
    track_height: i32,
    thumb_y: i32,
    thumb_height: i32,
    max_scroll: usize,
}

struct Menu {
    window: Window,
    /// Sizes and timings copied from the theme; refreshed when it is drawn.
    metrics: crate::theme::Metrics,
    animations: crate::theme::Animations,
    entries: Vec<crate::desktop::DesktopEntry>,
    /// Lowercased and folded comparison fields for `entries`, built once so a
    /// keystroke does not allocate them for every application.
    prepared: Vec<crate::search::Prepared>,
    /// Every entry matching the query, not just the visible page.
    filtered: Vec<usize>,
    /// First filtered index of each alphabet section. Empty while searching.
    sections: Vec<crate::alphabet::Section>,
    /// Full side-strip labels (base alphabet plus any extra present letters).
    index_labels: Vec<String>,
    /// First visible result, in `filtered` indices.
    scroll: usize,
    /// Pointer offset inside the scrollbar thumb while dragging it.
    scroll_drag: Option<i32>,
    /// The highlighted result, in `filtered` indices. `None` means nothing is
    /// highlighted, which is what the menu shows until the pointer is over a
    /// row or the keyboard moves.
    selected: Option<usize>,
    query: String,
    scale: f64,
    radius: u16,
    show_icons: bool,
    /// Icons are loaded lazily for visible rows and cached for this menu.
    icons: crate::icons::IconCache,
    geometry: (i16, i16, u16, u16),
    /// Pixels last sent to the server, used as the damage baseline and for a
    /// cheap Expose re-upload without re-rendering.
    last_uploaded: Option<Raster>,
    /// The part of a launcher frame that cannot change between keystrokes: the
    /// theme background and the surface outline. Rasterised once and copied
    /// into every frame instead of being redrawn.
    base: Option<Raster>,
    base_key: Option<MenuBaseKey>,
    /// The draw target, swapped with `last_uploaded` after each upload so a
    /// keystroke reuses one buffer instead of allocating 400 KiB.
    canvas: Option<Raster>,
    dirty: bool,
    /// Click pulse after a row is activated.
    flash: Option<(i32, i32, Instant)>,
    close_at: Option<Instant>,
}

/// Everything the static launcher chrome depends on.
#[derive(Clone, Copy, PartialEq, Eq)]
struct MenuBaseKey {
    width: u16,
    height: u16,
    scale: u64,
    radius: u16,
    /// The theme can be reloaded while a launcher is open.
    menu_background: crate::theme::Rgba,
    menu_foreground: crate::theme::Rgba,
    accent: crate::theme::Rgba,
    outline_top: crate::theme::Rgba,
    outline_bottom: crate::theme::Rgba,
    /// The alphabet section header is chrome too: which one is shown depends on
    /// the scroll position, not on the frame.
    section: Option<usize>,
}

enum MenuKey {
    Close,
    Run,
    Changed,
    Ignored,
}

impl Menu {
    fn open(
        x11: &X11,
        geometry: (i16, i16, u16, u16),
        scale: f64,
        radius: u16,
        show_icons: bool,
        metrics: crate::theme::Metrics,
        animations: crate::theme::Animations,
    ) -> Result<Self> {
        let (x, y, width, height) = geometry;

        let window = x11.create_window(
            x11.root,
            x11.frame_depth(),
            x11.frame_visual(),
            x,
            y,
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

        x11.set_cardinals(window, x11.atoms.maverick_launcher, &[1])?;
        x11.set_string(window, x11.atoms.net_wm_name, "maverick launcher")?;
        x11.conn.map_window(window)?;
        if let Err(err) = maverick_ui::shape::squircle_window(
            &x11.conn,
            window,
            width,
            height,
            maverick_ui::shape::Corners::top_square_bottom(radius),
            metrics.roundness.into(),
        ) {
            tracing::warn!(%err, "cannot shape the launcher");
        }
        x11.flush();

        // Built here: opening the menu is the request for this index.
        let t_all = std::time::Instant::now();
        let entries = crate::desktop::all();
        let t_all = t_all.elapsed();
        let t_before_order = std::time::Instant::now();
        let (filtered, sections) = crate::alphabet::ordered_entries(&entries);
        let t_order = t_before_order.elapsed();
        let t_before_labels = std::time::Instant::now();
        let index_labels = crate::alphabet::index_labels(&sections);
        let t_labels = t_before_labels.elapsed();
        let t_before_prepare = std::time::Instant::now();
        let prepared = crate::search::prepare(&entries);
        let t_prepare = t_before_prepare.elapsed();
        tracing::info!(
            entries = entries.len(),
            all_ms = t_all.as_secs_f64() * 1e3,
            order_ms = t_order.as_secs_f64() * 1e3,
            labels_ms = t_labels.as_secs_f64() * 1e3,
            prepare_ms = t_prepare.as_secs_f64() * 1e3,
            "OPEN"
        );

        Ok(Self {
            window,
            metrics,
            animations,
            entries,
            prepared,
            filtered,
            sections,
            index_labels,
            scroll: 0,
            scroll_drag: None,
            selected: None,
            query: String::new(),
            scale,
            radius,
            show_icons,
            icons: crate::icons::IconCache::new(),
            geometry,
            last_uploaded: None,
            base: None,
            base_key: None,
            canvas: None,
            dirty: true,
            flash: None,
            close_at: None,
        })
    }

    fn refilter(&mut self) {
        if self.query.trim().is_empty() {
            let (filtered, sections) = crate::alphabet::ordered_entries(&self.entries);
            self.index_labels = crate::alphabet::index_labels(&sections);
            self.filtered = filtered;
            self.sections = sections;
        } else {
            self.filtered = crate::search::rank_prepared(&self.prepared, &self.query);
            self.sections.clear();
            self.index_labels.clear();
        }
        self.scroll = 0;
        self.selected = (!self.filtered.is_empty()).then_some(0);
        self.dirty = true;
    }

    /// Keep the selected result inside the visible window.
    fn ensure_visible(&mut self) {
        let m = self.metrics;

        let Some(selected) = self.selected else {
            return;
        };

        if selected < self.scroll {
            self.scroll = selected;
        } else if selected >= self.scroll + m.launcher.rows {
            self.scroll = selected + 1 - m.launcher.rows;
        }

        let max_scroll = self.filtered.len().saturating_sub(m.launcher.rows);
        self.scroll = self.scroll.min(max_scroll);
    }

    /// Scroll the result list by `delta` rows. Returns true when it moved.
    fn scroll_by(&mut self, delta: isize) -> bool {
        let m = self.metrics;

        let max_scroll = self.filtered.len().saturating_sub(m.launcher.rows);
        if max_scroll == 0 {
            return false;
        }

        let next = if delta < 0 {
            self.scroll.saturating_sub(delta.unsigned_abs())
        } else {
            self.scroll.saturating_add(delta as usize)
        }
        .min(max_scroll);

        let changed = next != self.scroll;
        self.scroll = next;
        if changed {
            self.dirty = true;
        }
        changed
    }

    fn handle_key(&mut self, keycode: u8, ch: Option<char>) -> MenuKey {
        match keycode {
            // Escape
            9 => MenuKey::Close,
            // Return
            36 => MenuKey::Run,
            // Backspace
            22 => {
                self.query.pop();
                self.refilter();
                self.dirty = true;
                MenuKey::Changed
            }
            // Up
            111 => {
                if !self.filtered.is_empty() {
                    let current = self.selected.unwrap_or(self.scroll);
                    self.selected = Some(current.saturating_sub(1));
                    self.ensure_visible();
                    self.dirty = true;
                }
                MenuKey::Changed
            }
            // Down
            116 => {
                if !self.filtered.is_empty() {
                    let current = self.selected.unwrap_or(self.scroll);
                    let next = (current + 1).min(self.filtered.len() - 1);
                    self.selected = Some(next);
                    self.ensure_visible();
                    self.dirty = true;
                }
                MenuKey::Changed
            }
            _ => {
                if let Some(ch) = ch
                    && !ch.is_control()
                {
                    self.query.push(ch);
                    self.refilter();
                    self.dirty = true;
                    return MenuKey::Changed;
                }
                MenuKey::Ignored
            }
        }
    }

    fn selected_command(&self) -> Option<String> {
        let index = *self.filtered.get(self.selected.unwrap_or(self.scroll))?;
        self.entries.get(index).map(|entry| entry.exec.clone())
    }

    fn header_height(&self) -> i32 {
        let m = self.metrics;

        (m.launcher.header_height * self.scale).round().max(1.0) as i32
    }

    fn alphabet_width(&self) -> i32 {
        let m = self.metrics;

        (m.launcher.alphabet_width * self.scale).round().max(12.0) as i32
    }

    fn content_width(&self) -> i32 {
        i32::from(self.geometry.2) - self.alphabet_width()
    }

    fn list_top(&self) -> i32 {
        (self.metrics.launcher.row_height * self.scale).round() as i32 + self.header_height()
    }

    fn current_section(&self) -> Option<usize> {
        if self.sections.is_empty() {
            return None;
        }
        let mut current = 0;
        for (index, section) in self.sections.iter().enumerate() {
            if section.first <= self.scroll {
                current = index;
            } else {
                break;
            }
        }
        Some(current)
    }

    fn alphabet_track(&self) -> (i32, i32) {
        let height = i32::from(self.geometry.3);
        let track_y = self.list_top() + (self.metrics.launcher.alphabet_inset * self.scale) as i32;
        let corner = i32::from(self.radius);
        let bottom = corner.max((self.metrics.launcher.alphabet_inset * self.scale) as i32);
        let track_height = height - track_y - bottom;
        (track_y, track_height)
    }

    fn alphabet_marks(&self) -> Vec<(usize, i32)> {
        if self.index_labels.is_empty() {
            return Vec::new();
        }
        let (track_y, track_height) = self.alphabet_track();
        if track_height <= 0 {
            return Vec::new();
        }
        let font = (self.metrics.launcher.alphabet_font_size * self.scale)
            .max(self.metrics.launcher.alphabet_min_font_size);
        let gap = (font * self.metrics.launcher.alphabet_step).max(1.0) as i32;
        let max_marks = (track_height / gap).max(1) as usize;
        let count = self.index_labels.len();
        let mut indices = Vec::new();
        if count <= max_marks {
            indices.extend(0..count);
        } else {
            let denominator = max_marks.saturating_sub(1).max(1);
            for position in 0..max_marks {
                let index = position * (count - 1) / denominator;
                if indices.last() != Some(&index) {
                    indices.push(index);
                }
            }
        }
        let count = indices.len();
        if count == 0 {
            return Vec::new();
        }
        indices
            .into_iter()
            .enumerate()
            .map(|(position, index)| {
                let y =
                    track_y + ((position as f32 + 0.5) / count as f32 * track_height as f32) as i32;
                (index, y)
            })
            .collect()
    }

    fn alphabet_contains(&self, x: i32, y: i32) -> bool {
        if self.index_labels.is_empty() {
            return false;
        }
        if x < self.content_width() || x >= i32::from(self.geometry.2) {
            return false;
        }
        let (track_y, track_height) = self.alphabet_track();
        track_height > 0 && y >= track_y && y < track_y + track_height
    }

    fn alphabet_label_at(&self, x: i32, y: i32) -> Option<usize> {
        if !self.alphabet_contains(x, y) {
            return None;
        }
        self.alphabet_marks()
            .into_iter()
            .min_by_key(|(_, mark_y)| (y - *mark_y).abs())
            .map(|(index, _)| index)
    }

    fn jump_to_section(&mut self, index: usize) -> bool {
        let m = self.metrics;

        let Some(section) = self.sections.get(index) else {
            return false;
        };
        let max_scroll = self.filtered.len().saturating_sub(m.launcher.rows);
        self.scroll = section.first.min(max_scroll);
        self.selected = Some(section.first.min(self.filtered.len().saturating_sub(1)));
        self.dirty = true;
        true
    }

    fn scrollbar(&self) -> Option<Scrollbar> {
        let m = self.metrics;

        if self.filtered.len() <= m.launcher.rows {
            return None;
        }
        let (_, _, _, height) = self.geometry;
        let content_width = self.content_width();
        let margin = (self.metrics.launcher.scrollbar_width * self.scale)
            .round()
            .max(self.metrics.launcher.scrollbar_min) as i32;
        let track_width = (self.metrics.launcher.scrollbar_width * self.scale)
            .round()
            .max(self.metrics.launcher.scrollbar_min) as i32;
        let track_x = content_width - margin - track_width;
        let track_y = self.list_top() + (self.metrics.launcher.alphabet_inset * self.scale) as i32;
        let track_height =
            i32::from(height) - track_y - (self.metrics.launcher.scrollbar_gap * self.scale) as i32;
        if track_height <= 0 {
            return None;
        }
        let thumb_height = ((m.launcher.rows as f32 / self.filtered.len() as f32)
            * track_height as f32)
            .max(self.metrics.launcher.scrollbar_min_thumb as f32 * self.scale as f32)
            as i32;
        let max_scroll = self.filtered.len() - m.launcher.rows;
        let thumb_y = track_y
            + ((track_height - thumb_height) as f32 * self.scroll as f32 / max_scroll as f32)
                as i32;
        Some(Scrollbar {
            track_x,
            track_y,
            track_width,
            track_height,
            thumb_y,
            thumb_height,
            max_scroll,
        })
    }

    fn scroll_hit(&self, x: i32, y: i32) -> Option<Scrollbar> {
        let bar = self.scrollbar()?;
        let (_, _, _, height) = self.geometry;
        let content_width = self.content_width();
        // Reserve the whole right-hand gutter, not just the painted thumb.
        // Clicking there must never fall through to the application row.
        let gutter = (self.metrics.launcher.scroll_hit_width * self.scale)
            .round()
            .max(self.metrics.launcher.scroll_hit_min) as i32;
        let hit_left = (content_width - gutter).max(0);
        (x >= hit_left && x < content_width && y >= self.list_top() && y < i32::from(height))
            .then_some(bar)
    }

    fn set_scroll_from_thumb(&mut self, y: i32, grab: i32) -> bool {
        let Some(bar) = self.scrollbar() else {
            return false;
        };
        let travel = (bar.track_height - bar.thumb_height).max(1);
        let top = (y - grab).clamp(bar.track_y, bar.track_y + travel);
        let next =
            (((top - bar.track_y) as f32 / travel as f32) * bar.max_scroll as f32).round() as usize;
        let changed = next != self.scroll;
        self.scroll = next;
        if changed {
            self.dirty = true;
        }
        changed
    }

    fn begin_scroll(&mut self, x: i32, y: i32) -> bool {
        let Some(bar) = self.scroll_hit(x, y) else {
            return false;
        };
        let grab = if y >= bar.thumb_y && y < bar.thumb_y + bar.thumb_height {
            y - bar.thumb_y
        } else {
            bar.thumb_height / 2
        };
        self.scroll_drag = Some(grab);
        // Even when the thumb does not move (a click on the current thumb
        // position), this press belongs to the scrollbar. Returning the
        // "scroll changed" result here let the same click fall through to a
        // row and launch the application.
        self.set_scroll_from_thumb(y, grab);
        true
    }

    /// Row under a y coordinate inside the menu, excluding the search field.
    fn row_at(&self, y: i32) -> Option<usize> {
        let row_height = (self.metrics.launcher.row_height * self.scale).round() as i32;
        let list_top = self.list_top();
        if y < list_top {
            return None;
        }

        let row = ((y - list_top) / row_height).max(0) as usize;
        let index = self.scroll + row;
        (index < self.filtered.len()).then_some(index)
    }

    /// Follow the pointer. Returns true when the highlight moved.
    fn hover(&mut self, x: i32, y: i32) -> bool {
        if let Some(grab) = self.scroll_drag {
            return self.set_scroll_from_thumb(y, grab);
        }

        if x >= self.content_width() {
            let changed = self.selected.is_some();
            self.selected = None;
            if changed {
                self.dirty = true;
            }
            return changed;
        }

        if self.scroll_hit(x, y).is_some() {
            let changed = self.selected.is_some();
            self.selected = None;
            if changed {
                self.dirty = true;
            }
            return changed;
        }

        let row = self.row_at(y);
        let changed = row != self.selected;
        self.selected = row;
        if changed {
            self.dirty = true;
        }
        changed
    }

    /// The pointer left the menu: nothing is highlighted until it comes back.
    fn leave(&mut self) -> bool {
        let changed = self.selected.is_some();
        self.selected = None;
        if changed {
            self.dirty = true;
        }
        changed
    }

    fn click(&mut self, x: i32, y: i32) -> Option<String> {
        let a = self.animations;

        if self.alphabet_contains(x, y) {
            if let Some(label_index) = self.alphabet_label_at(x, y)
                && let Some(label) = self.index_labels.get(label_index)
                && let Some(section) = self
                    .sections
                    .iter()
                    .position(|section| section.label == *label)
            {
                self.jump_to_section(section);
            }
            return None;
        }
        if x >= self.content_width() {
            return None;
        }
        if self.begin_scroll(x, y) {
            return None;
        }
        let row = self.row_at(y)?;
        self.selected = Some(row);
        self.flash = Some((x, y, Instant::now()));
        self.close_at = Some(Instant::now() + a.flash_duration());
        self.dirty = true;
        self.selected_command()
    }

    /// Index into `entries` of the row under `y`, for opening its context menu.
    fn entry_index_at(&self, y: i32) -> Option<usize> {
        let row = self.row_at(y)?;
        self.filtered.get(row).copied()
    }

    /// Render the menu into its own canvas. The caller uploads it, because the
    /// menu has no connection of its own.
    ///
    /// The frame is composed in two layers. Everything that depends only on the
    /// theme and the geometry — the background artwork and the outline — is
    /// rasterised once into `base`; each frame starts as a copy of it. What
    /// depends on the query, the selection or the scroll position is painted
    /// over that copy.
    fn draw(&mut self, theme: &mut Theme, text: &TextEngine) {
        // Sizes and timings are refreshed here so a hot-reloaded theme applies
        // to a launcher that is already open.
        self.metrics = theme.metrics;
        self.animations = theme.animations;
        let m = self.metrics;
        let a = self.animations;

        let (_, _, width, height) = self.geometry;

        let current_section = if self.query.trim().is_empty() {
            self.current_section()
        } else {
            None
        };
        let base_key = MenuBaseKey {
            width,
            height,
            scale: self.scale.to_bits(),
            radius: self.radius,
            menu_background: theme.menu_background,
            menu_foreground: theme.menu_foreground,
            accent: theme.accent,
            outline_top: theme.outline_top,
            outline_bottom: theme.outline_bottom,
            section: current_section,
        };
        if self.base_key != Some(base_key) || self.base.is_none() {
            let mut base = match theme.image_ref("menu", width, height) {
                Some(background) => Raster {
                    width: background.width,
                    height: background.height,
                    data: background.data.clone(),
                },
                None => Raster::new(width, height),
            };
            // The alphabet column is static chrome as well, and it is painted
            // before the outline exactly like the rest of the surface fill.
            // Keeping it here means the cached outline is not covered by it on
            // the next frame.
            let row_height = (self.metrics.launcher.row_height * self.scale).round() as i32;
            let content_width = self.content_width();
            let alphabet_width = self.alphabet_width();
            fill_rect(
                &mut base,
                content_width,
                row_height,
                alphabet_width.max(0),
                (i32::from(height) - row_height).max(0),
                theme.panel_background,
            );
            fill_rect(
                &mut base,
                content_width,
                row_height,
                1,
                (i32::from(height) - row_height).max(0),
                theme.divider,
            );
            if let Some(section) = current_section.and_then(|index| self.sections.get(index)) {
                let padding = (m.bar.padding * self.scale) as i32;
                fill_rect(
                    &mut base,
                    0,
                    row_height,
                    content_width.max(0),
                    self.header_height().max(0),
                    theme.panel_background,
                );
                let px = self.metrics.launcher.font_size as f32 * self.scale as f32;
                let small = px * self.metrics.launcher.section_font_scale as f32;
                let header = self.header_height();
                let baseline =
                    row_height as f32 + header as f32 / 2.0 + small * m.text_baseline as f32;
                text.draw(
                    &mut base,
                    &section.label,
                    padding as f32,
                    baseline,
                    small,
                    theme.accent,
                );
            }
            let list_top = self.list_top();
            fill_rect(
                &mut base,
                0,
                list_top - 1,
                content_width.max(0),
                1,
                theme.divider,
            );
            self.stroke_outline(&mut base, theme);
            self.base = Some(base);
            self.base_key = Some(base_key);
        }
        let mut canvas = match self.canvas.take() {
            Some(canvas) if canvas.width == width && canvas.height == height => canvas,
            _ => Raster::new(width, height),
        };
        match self.base.as_ref() {
            Some(base) if base.data.len() == canvas.data.len() => {
                canvas.data.copy_from_slice(&base.data);
            }
            _ => canvas.data.fill(0),
        }

        let row_height = (self.metrics.launcher.row_height * self.scale).round() as i32;
        let list_top = self.list_top();
        let content_width = self.content_width();
        let alphabet_width = self.alphabet_width();
        let padding = (m.bar.padding * self.scale) as i32;
        let px = self.metrics.launcher.font_size as f32 * self.scale as f32;
        let icon_size = if self.show_icons {
            (self.metrics.launcher.icon_size * self.scale)
                .round()
                .max(1.0) as u16
        } else {
            0
        };
        let icon_gap = if self.show_icons {
            (self.metrics.launcher.icon_gap * self.scale).round() as i32
        } else {
            0
        };
        let text_padding = if self.show_icons {
            padding + i32::from(icon_size) + icon_gap
        } else {
            padding
        };

        let baseline = row_height as f32 / 2.0 + px * m.text_baseline as f32;
        let query = if self.query.is_empty() {
            "Type to search…".to_string()
        } else {
            self.query.clone()
        };

        let colour = if self.query.is_empty() {
            theme.menu_foreground_faint
        } else {
            theme.menu_foreground
        };

        text.draw(&mut canvas, &query, padding as f32, baseline, px, colour);

        // The search field is always taking keys while the launcher is open;
        // show a caret so that is visible even before the first character.
        let (query_width, _) = text.measure(&query, px);
        let caret_x = if self.query.is_empty() {
            padding
        } else {
            padding + query_width.round() as i32 + 2
        };
        let caret_height = (px * 1.1).round().max(2.0) as i32;
        let caret_width = (self.metrics.launcher.caret_width * self.scale)
            .round()
            .max(1.0) as i32;
        fill_rect(
            &mut canvas,
            caret_x,
            (row_height - caret_height) / 2,
            caret_width,
            caret_height,
            theme.accent,
        );

        if !self.query.is_empty() {
            let count = format!("{}", self.filtered.len());
            let small = px * self.metrics.launcher.count_font_scale as f32;
            let (count_width, _) = text.measure(&count, small);
            let right =
                content_width - padding - (self.metrics.launcher.count_inset * self.scale) as i32;
            text.draw(
                &mut canvas,
                &count,
                (right - count_width.round() as i32) as f32,
                baseline,
                small,
                theme.menu_foreground_muted,
            );
        }

        for (offset, index) in self
            .filtered
            .iter()
            .enumerate()
            .skip(self.scroll)
            .take(m.launcher.rows)
        {
            let Some(entry) = self.entries.get(*index) else {
                continue;
            };

            let row = offset.saturating_sub(self.scroll);
            let y = list_top + row as i32 * row_height;
            let baseline = y as f32 + row_height as f32 / 2.0 + px * m.text_baseline as f32;

            let colour = if self.selected == Some(offset) {
                theme.selection
            } else {
                theme.menu_foreground
            };

            if self.show_icons {
                let icon_name = entry.icon.clone();
                let initial = entry
                    .name
                    .chars()
                    .next()
                    .map(|ch| ch.to_string())
                    .unwrap_or_default();
                self.icons.set_rounding(theme);
                let icon = match self.icons.themed(Some(theme), &icon_name, icon_size) {
                    Some(icon) => icon,
                    None => self.icons.placeholder(icon_size, theme, text, &initial),
                };
                let icon_y = y + (row_height - i32::from(icon_size)) / 2;
                blit(&mut canvas, &icon, padding, icon_y, 1.0);
            }

            text.draw(
                &mut canvas,
                &entry.name,
                text_padding as f32,
                baseline,
                px,
                colour,
            );
        }

        if let Some(bar) = self.scrollbar() {
            fill_rect(
                &mut canvas,
                bar.track_x,
                bar.track_y,
                bar.track_width,
                bar.track_height,
                theme.scrollbar_track,
            );
            fill_rect(
                &mut canvas,
                bar.track_x,
                bar.thumb_y,
                bar.track_width,
                bar.thumb_height,
                theme.scrollbar_thumb,
            );
        }

        let current_label = current_section
            .and_then(|index| self.sections.get(index))
            .map(|section| section.label.as_str());
        if !self.index_labels.is_empty() {
            let font = (m.launcher.alphabet_font_size * self.scale)
                .max(m.launcher.alphabet_min_font_size) as f32;
            for (index, y) in self.alphabet_marks() {
                let Some(label) = self.index_labels.get(index) else {
                    continue;
                };
                let (label_width, _) = text.measure(label, font);
                let x = content_width as f32 + (alphabet_width as f32 - label_width) / 2.0;
                let baseline = y as f32 + font * m.text_baseline as f32;
                let colour = if current_label == Some(label.as_str()) {
                    theme.accent
                } else {
                    theme.menu_foreground_muted
                };
                text.draw(&mut canvas, label, x, baseline, font, colour);
            }
        }

        if let Some((x, y, started)) = self.flash {
            let progress = started.elapsed().as_secs_f32() / a.flash_duration().as_secs_f32();
            if progress < 1.0 {
                crate::theme::draw_click_flash(
                    &mut canvas,
                    (x, y),
                    self.scale,
                    progress,
                    theme.accent,
                    &theme.animations.flash,
                );
            }
        }

        // The outline is part of the cached base, but a click pulse reaches the
        // surface edge and is painted over it, so the stroke is repeated when a
        // pulse is on screen. That is the only case where the base layer and
        // the dynamic layer overlap.
        if self.flash.is_some() {
            self.stroke_outline(&mut canvas, theme);
        }
        self.canvas = Some(canvas);
    }

    /// The surface outline, which depends only on the theme and the geometry.
    fn stroke_outline(&self, canvas: &mut Raster, theme: &Theme) {
        let (_, _, width, height) = self.geometry;
        let radius = f32::from(self.radius);
        crate::theme::paint_surface_outline_gradient(
            canvas,
            0.0,
            0.0,
            f32::from(width),
            f32::from(height),
            [0.0, 0.0, radius, radius],
            self.scale as f32,
            theme.outline_top,
            theme.outline_bottom,
            crate::theme::OmitEdge::Top,
            theme.roundness(),
        );
    }
}

/// Fill an axis-aligned rectangle in a canvas.
fn fill_rect(
    canvas: &mut Raster,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    colour: crate::theme::Rgba,
) {
    if width <= 0 || height <= 0 {
        return;
    }

    let Some(mut pixmap) = canvas.pixmap() else {
        return;
    };
    let Some(rect) = tiny_skia::Rect::from_xywh(x as f32, y as f32, width as f32, height as f32)
    else {
        return;
    };

    let mut paint = tiny_skia::Paint::default();
    paint.set_color(tiny_skia::Color::from_rgba8(
        colour.r, colour.g, colour.b, colour.a,
    ));
    paint.anti_alias = true;
    pixmap.fill_rect(rect, &paint, tiny_skia::Transform::identity(), None);
}

/// The title a network panel puts in its header.
fn network_panel_title(kind: &str) -> &'static str {
    match kind {
        "wifi" => "Wi-Fi",
        "ethernet" => "Ethernet",
        _ => "Network",
    }
}

/// The rows for one network panel, built from a state so the filter can be
/// tested without a running session.
fn network_panel_rows(
    state: &crate::network::NetworkState,
    kind: &str,
) -> (String, Vec<crate::panel::PanelRow>) {
    use crate::panel::{PanelAction, PanelRow};

    let wireless_only = kind == "wifi";
    let wired_only = kind == "ethernet";
    let mut rows = Vec::new();
    if wireless_only {
        rows.push(PanelRow::heading("Wireless"));
    } else if wired_only {
        rows.push(PanelRow::heading("Wired"));
    } else if state.wifi || state.ethernet {
        rows.push(PanelRow::heading("Interfaces"));
    }
    if state.wifi && !wired_only {
        let ssid = state.ssid.clone().unwrap_or_else(|| {
            if state.wifi_connected {
                "connected".into()
            } else {
                "not connected".into()
            }
        });
        let value = match state.signal {
            Some(signal) if state.wifi_connected => format!("{signal}%"),
            _ => String::new(),
        };
        rows.push(
            PanelRow::row("Wi-Fi", ssid)
                .with_action(PanelAction::Command("wifi".into()))
                .with_off(!state.wifi_connected)
                .with_selected(state.wifi_connected),
        );
        if state.wireless().is_some()
            && let Some(row) = rows.last_mut()
        {
            row.value = value;
        }
    } else if wireless_only {
        rows.push(PanelRow::row("No wireless adapter", "").with_off(true));
    }

    if !wireless_only {
        let mut wired = 0;
        for interface in state.wired() {
            wired += 1;
            let value = if interface.up && interface.carrier {
                "connected".to_string()
            } else if interface.carrier {
                "no address".to_string()
            } else {
                "unplugged".to_string()
            };
            rows.push(
                PanelRow::row(interface.name.clone(), value)
                    .with_off(!(interface.up && interface.carrier))
                    .with_selected(interface.up && interface.carrier),
            );
        }
        if wired_only && wired == 0 {
            rows.push(PanelRow::row("No wired interface", "").with_off(true));
        }
    }

    // Bluetooth belongs to the whole picture, not to one indicator: its own
    // click toggles the radio instead.
    if state.bluetooth && kind == "network" {
        rows.push(PanelRow::separator());
        rows.push(
            PanelRow::row("Bluetooth", if state.bluetooth_on { "on" } else { "off" })
                .with_action(PanelAction::Command("bluetooth-toggle".into()))
                .with_off(!state.bluetooth_on),
        );
    }

    if rows.is_empty() {
        rows.push(PanelRow::row("No interfaces", ""));
    }

    (network_panel_title(kind).into(), rows)
}

/// The icon to draw for one application stream.
///
/// The order is the launcher's: what the application itself published first,
/// then the desktop entry it belongs to — matched by the name the stream
/// reports, then by its executable — and nothing at all when neither matches, in
/// which case the panel draws the initial-letter tile.
fn stream_icon(
    stream: &crate::sound::Stream,
    entries: &[crate::desktop::DesktopEntry],
) -> Option<String> {
    if let Some(icon) = stream.icon.as_deref().filter(|icon| !icon.is_empty()) {
        return Some(icon.to_string());
    }
    if let Some(entry) = crate::desktop::resolve_in(entries, &stream.app).or_else(|| {
        stream
            .binary
            .as_deref()
            .filter(|binary| !binary.is_empty())
            .and_then(|binary| crate::desktop::resolve_in(entries, binary))
    }) {
        return (!entry.icon.is_empty()).then(|| entry.icon.clone());
    }

    // A stream often reports the long name of an application whose desktop id
    // is the short one ("ViberPC" against "viber"), which no exact or
    // contained match catches. A prefix is the last resort before the tile.
    let app = stream.app.to_lowercase();
    entries
        .iter()
        .filter(|entry| !entry.icon.is_empty())
        .find(|entry| {
            let id = entry.id.to_lowercase();
            id.len() >= 3 && app.starts_with(&id)
        })
        .map(|entry| entry.icon.clone())
}

/// The rows the sound panel shows for one state.
///
/// Built outside the bar so the shape of the list can be tested without a
/// session. A backend that lists no outputs — `amixer`'s single mixer, or
/// `wpctl`, which has no way to enumerate them on the versions distributions
/// ship — still has the master volume, and the panel must offer it: a heading
/// with nothing under it cannot be dragged.
fn sound_panel_rows_from(
    state: &crate::sound::SoundState,
    entries: &[crate::desktop::DesktopEntry],
) -> (String, Vec<crate::panel::PanelRow>) {
    use crate::panel::{PanelAction, PanelRow, PanelTarget};

    if !state.available {
        return (
            "Sound".into(),
            vec![PanelRow::row(
                format!("No audio backend ({})", state.backend.program()),
                "",
            )],
        );
    }

    let mut rows = vec![PanelRow::heading("Outputs")];
    if state.sinks.is_empty() {
        let mut row = PanelRow::slider(
            "Default output",
            state.volume,
            PanelAction::SetVolume {
                target: PanelTarget::Default,
                volume: state.volume,
            },
        );
        row.value = if state.muted {
            "muted".into()
        } else {
            format!("{}%", state.volume)
        };
        rows.push(row.with_off(state.muted).with_selected(true));
    }
    for sink in &state.sinks {
        let label = if sink.default {
            format!("{} (default)", sink.description)
        } else {
            sink.description.clone()
        };
        let mut row = PanelRow::slider(
            label,
            sink.volume,
            PanelAction::SetVolume {
                target: PanelTarget::Sink(sink.index),
                volume: sink.volume,
            },
        );
        row.value = if sink.muted {
            "muted".into()
        } else {
            format!("{}%", sink.volume)
        };
        row = row.with_off(sink.muted).with_selected(sink.default);
        rows.push(row);
    }

    if !state.streams.is_empty() {
        rows.push(PanelRow::heading("Applications"));
        for stream in &state.streams {
            let mut row = PanelRow::slider(
                stream.app.clone(),
                stream.volume,
                PanelAction::SetVolume {
                    target: PanelTarget::Stream(stream.index),
                    volume: stream.volume,
                },
            );
            row.value = if stream.muted {
                "muted".into()
            } else {
                format!("{}%", stream.volume)
            };
            row = row.with_off(stream.muted);
            if let Some(icon) = stream_icon(stream, entries) {
                row = row.with_icon(icon);
            }
            rows.push(row);
        }
    }

    ("Sound".into(), rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_navigation_wraps_across_years() {
        let mut calendar = Calendar {
            window: 0,
            metrics: crate::theme::Metrics::default(),
            animations: crate::theme::Animations::default(),
            geometry: (0, 0, 283, 250),
            year: 2026,
            month: 1,
            scale: 1.0,
            radius: 12,
            hover_button: None,
            flash: None,
            last_uploaded: None,
            dirty: false,
        };

        calendar.previous_month();
        assert_eq!((calendar.year, calendar.month), (2025, 12));
        calendar.next_month();
        assert_eq!((calendar.year, calendar.month), (2026, 1));
        calendar.next_month();
        assert_eq!((calendar.year, calendar.month), (2026, 2));
    }

    #[test]
    fn calendar_header_hover_tracks_and_clears_the_arrow_button() {
        let mut calendar = Calendar {
            window: 0,
            metrics: crate::theme::Metrics::default(),
            animations: crate::theme::Animations::default(),
            geometry: (0, 0, 283, 250),
            year: 2026,
            month: 1,
            scale: 1.0,
            radius: 12,
            hover_button: None,
            flash: None,
            last_uploaded: None,
            dirty: false,
        };
        let (left, width) = calendar.header_buttons()[2];
        let x = left + width / 2;
        let y = calendar.header_height() / 2;

        assert!(calendar.pointer_motion(x, y));
        assert_eq!(calendar.hover_button, Some(2));
        assert!(!calendar.pointer_motion(x, y));
        assert!(calendar.pointer_leave());
        assert_eq!(calendar.hover_button, None);
    }

    #[test]
    fn calendar_month_lengths_include_leap_years() {
        assert_eq!(super::days_in_month(2024, 2), 29);
        assert_eq!(super::days_in_month(2025, 2), 28);
        assert_eq!(super::days_in_month(2026, 12), 31);
        assert_eq!(super::days_in_month(2026, 4), 30);
    }

    #[test]
    fn calendar_weekday_labels_cover_a_full_week() {
        assert_eq!(super::weekday_labels().len(), 7);
    }
    #[test]
    fn two_spacers_centre_the_middle_group() {
        let mut widths = vec![50, 0, 40, 0, 20];
        let spacers = [false, true, false, true, false];

        let positions = layout_modules(&mut widths, &spacers, 200, 0);

        assert_eq!(positions, vec![0, 50, 80, 120, 180]);
        assert_eq!(widths, vec![50, 30, 40, 60, 20]);
    }

    #[test]
    fn one_spacer_pushes_the_right_group_to_the_edge() {
        let mut widths = vec![50, 0, 20];
        let spacers = [false, true, false];

        let positions = layout_modules(&mut widths, &spacers, 200, 0);

        assert_eq!(positions, vec![0, 50, 180]);
        assert_eq!(widths, vec![50, 130, 20]);
    }

    #[test]
    fn no_spacer_is_sequential() {
        let mut widths = vec![50, 40];
        let spacers = [false, false];

        let positions = layout_modules(&mut widths, &spacers, 200, 0);

        assert_eq!(positions, vec![0, 50]);
        assert_eq!(widths, vec![50, 40]);
    }

    /// A bar on each edge spans that edge and keeps its thickness.
    #[test]
    fn bar_rect_moves_to_every_edge() {
        let output = (100, 50, 1000, 800);
        let thickness = 32;
        let margin = 4;

        assert_eq!(
            bar_rect(
                DockPosition::Top,
                output.0,
                output.1,
                output.2,
                output.3,
                margin,
                thickness
            ),
            (104, 54, 992, 32)
        );
        assert_eq!(
            bar_rect(
                DockPosition::Bottom,
                output.0,
                output.1,
                output.2,
                output.3,
                margin,
                thickness
            ),
            (104, 814, 992, 32)
        );
        assert_eq!(
            bar_rect(
                DockPosition::Left,
                output.0,
                output.1,
                output.2,
                output.3,
                margin,
                thickness
            ),
            (104, 54, 32, 792)
        );
        assert_eq!(
            bar_rect(
                DockPosition::Right,
                output.0,
                output.1,
                output.2,
                output.3,
                margin,
                thickness
            ),
            (1064, 54, 32, 792)
        );
    }

    /// The strut array has a fixed field order; a wrong slot reserves the wrong
    /// edge and is not a compile error.
    #[test]
    fn bar_strut_reserves_the_named_edge() {
        let top = bar_strut(DockPosition::Top, (0, 0, 1280, 32), 1280, 720);
        assert_eq!((top[0], top[1], top[2], top[3]), (0, 0, 32, 0));
        assert_eq!((top[10], top[11]), (0, 1280));

        let bottom = bar_strut(DockPosition::Bottom, (0, 688, 1280, 32), 1280, 720);
        assert_eq!((bottom[0], bottom[1], bottom[2], bottom[3]), (0, 0, 0, 32));

        let left = bar_strut(DockPosition::Left, (0, 0, 32, 720), 1280, 720);
        assert_eq!((left[0], left[1], left[2], left[3]), (32, 0, 0, 0));
        assert_eq!((left[4], left[5]), (0, 720));

        let right = bar_strut(DockPosition::Right, (1248, 0, 32, 720), 1280, 720);
        assert_eq!((right[0], right[1], right[2], right[3]), (0, 32, 0, 0));
        assert_eq!((right[6], right[7]), (0, 720));
    }
    #[test]
    fn module_gaps_keep_hover_pills_apart() {
        let mut widths = vec![20, 30];
        let spacers = [false, false];
        let positions = layout_modules(&mut widths, &spacers, 200, 8);

        assert_eq!(positions, vec![0, 28]);
        assert_eq!(widths, vec![20, 30]);

        let mut widths = vec![20, 0, 30, 0, 20];
        let spacers = [false, true, false, true, false];
        let positions = layout_modules(&mut widths, &spacers, 200, 8);

        assert_eq!(positions, vec![0, 20, 85, 115, 180]);
        assert_eq!(widths, vec![20, 65, 30, 65, 20]);
    }
    #[test]
    fn the_left_button_switches_and_the_right_one_opens_the_panel() {
        use crate::tray::TrayClick;

        // A switch module takes both buttons...
        assert!(module_accepts(TrayClick::Activate, "sound", true));
        assert!(module_accepts(TrayClick::ContextMenu, "sound", true));
        // ...and keeps ignoring the middle one.
        assert!(!module_accepts(TrayClick::SecondaryActivate, "sound", true));

        // A module with nothing behind it still ignores the right button, which
        // is what every module did before this.
        assert!(module_accepts(TrayClick::Activate, "workspaces", false));
        assert!(!module_accepts(TrayClick::ContextMenu, "workspaces", false));

        // The tray and the dock keep all of their buttons.
        assert!(module_accepts(TrayClick::ContextMenu, "tray", false));
        assert!(module_accepts(TrayClick::ContextMenu, "dock", false));
        assert!(module_accepts(TrayClick::SecondaryActivate, "tray", false));
    }

    #[test]
    fn exactly_the_device_indicators_offer_a_panel() {
        // The modules whose left click switches a device, and whose right click
        // therefore opens the panel that describes it.
        assert!(StatusModule.opens_panel(), "wifi and bluetooth");
        assert!(EthernetModule.opens_panel());
        assert!(SoundModule.opens_panel());

        // Everything else keeps the old single-action behaviour.
        assert!(!StartModule.opens_panel());
        assert!(!LauncherModule.opens_panel());
        assert!(!WorkspacesModule.opens_panel());
        assert!(!SpacerModule.opens_panel());
        assert!(!LayoutModule.opens_panel());
        assert!(!ClockModule::new(None).opens_panel());
        assert!(!CaffeineModule.opens_panel());
        assert!(!AppMenuModule.opens_panel());
    }

    #[test]
    fn a_stream_icon_comes_from_the_application_then_from_its_entry() {
        let entry = crate::desktop::DesktopEntry {
            id: "trivalent".into(),
            name: "Trivalent".into(),
            exec: "trivalent".into(),
            executable: "trivalent".into(),
            icon: "org.example.Trivalent".into(),
            wm_class: None,
            actions: Vec::new(),
        };
        let entries = vec![entry];

        // What the application published wins.
        let mut stream = stream_fixture("Trivalent", None);
        stream.icon = Some("trivalent-nightly".into());
        assert_eq!(
            stream_icon(&stream, &entries).as_deref(),
            Some("trivalent-nightly")
        );

        // Otherwise the desktop entry, matched by the name the stream reports.
        let stream = stream_fixture("Trivalent", None);
        assert_eq!(
            stream_icon(&stream, &entries).as_deref(),
            Some("org.example.Trivalent")
        );

        // Or by the executable, which is how a stream whose name is a process
        // name still gets its icon.
        let stream = stream_fixture("something-else", Some("trivalent"));
        assert_eq!(
            stream_icon(&stream, &entries).as_deref(),
            Some("org.example.Trivalent")
        );

        // A long application name against a short desktop id is the case no
        // exact match catches: the stream says "ViberPC", the entry is "viber".
        let stream = stream_fixture("ViberPC", None);
        assert_eq!(
            stream_icon(&stream, &entries),
            None,
            "a prefix only matches on the id, not on the name"
        );
        let viber = crate::desktop::DesktopEntry {
            id: "viber".into(),
            name: "Viber".into(),
            exec: "viber".into(),
            executable: "viber".into(),
            icon: "viber".into(),
            wm_class: None,
            actions: Vec::new(),
        };
        assert_eq!(
            stream_icon(&stream, &[viber]).as_deref(),
            Some("viber"),
            "a desktop id that the stream's name starts with"
        );

        // Nothing matches, and the panel falls back to the initial tile.
        let stream = stream_fixture("unknown", None);
        assert_eq!(stream_icon(&stream, &entries), None);
        assert_eq!(stream_icon(&stream, &[]), None);
    }

    fn stream_fixture(app: &str, binary: Option<&str>) -> crate::sound::Stream {
        crate::sound::Stream {
            index: 7,
            app: app.into(),
            icon: None,
            binary: binary.map(str::to_string),
            volume: 50,
            muted: false,
            sink: Some(0),
        }
    }

    #[test]
    fn the_sound_panel_shows_application_icons() {
        let mut state = master_only_state();
        state.backend = crate::sound::Backend::Pulse;
        state.streams = vec![stream_fixture("ViberPC", Some("viber"))];

        // The application's own icon name is used as-is.
        let mut published = stream_fixture("ViberPC", Some("viber"));
        published.icon = Some("viber-desktop".into());
        state.streams = vec![published];
        let (_, rows) = sound_panel_rows_from(&state, &[]);
        let app_row = rows.last().expect("an application row");
        assert_eq!(app_row.icon.as_deref(), Some("viber-desktop"));

        // Without a published icon, the desktop entry's `Icon=` is used, which
        // is how the launcher does it.
        let entry = crate::desktop::DesktopEntry {
            id: "viber".into(),
            name: "ViberPC".into(),
            exec: "viber".into(),
            executable: "viber".into(),
            icon: "viber-icon".into(),
            wm_class: None,
            actions: Vec::new(),
        };
        state.streams = vec![stream_fixture("ViberPC", Some("viber"))];
        let (_, rows) = sound_panel_rows_from(&state, &[entry]);
        assert_eq!(
            rows.last().and_then(|row| row.icon.as_deref()),
            Some("viber-icon")
        );

        // And with no index at all — `icons = false` — the row has none, so the
        // panel draws no icon column.
        let (_, rows) = sound_panel_rows_from(&state, &[]);
        assert_eq!(rows.last().and_then(|row| row.icon.as_deref()), None);
    }

    #[test]
    fn the_sound_module_shows_icons_unless_it_is_told_not_to() {
        assert!(module_icons_enabled(None));
        let on: toml::Value = toml::from_str("icons = true").unwrap();
        assert!(module_icons_enabled(Some(&on)));
        let off: toml::Value = toml::from_str("icons = false").unwrap();
        assert!(!module_icons_enabled(Some(&off)));

        // The launcher's own key is the same option, so the two cannot drift.
        assert_eq!(
            launcher_icons_enabled(Some(&off)),
            module_icons_enabled(Some(&off))
        );
    }

    #[test]
    fn launcher_icons_default_to_on_and_can_be_disabled() {
        assert!(launcher_icons_enabled(None));

        let on: toml::Value = toml::from_str("icons = true").unwrap();
        assert!(launcher_icons_enabled(Some(&on)));

        let off: toml::Value = toml::from_str("icons = false").unwrap();
        assert!(!launcher_icons_enabled(Some(&off)));
    }

    /// A state with one wired link, one wireless link and an adapter, so a
    /// filter can be told apart from the whole picture.
    fn mixed_state() -> crate::network::NetworkState {
        use crate::network::{Interface, LinkKind, NetworkState};

        NetworkState {
            interfaces: vec![
                Interface {
                    name: "enp1s0".into(),
                    kind: LinkKind::Wired,
                    up: true,
                    carrier: true,
                    ssid: None,
                    signal: None,
                },
                Interface {
                    name: "wlan0".into(),
                    kind: LinkKind::Wifi,
                    up: true,
                    carrier: true,
                    ssid: Some("home".into()),
                    signal: Some(70),
                },
            ],
            wifi: true,
            wifi_on: true,
            wifi_connected: true,
            ssid: Some("home".into()),
            signal: Some(70),
            ethernet: true,
            ethernet_up: true,
            bluetooth: true,
            bluetooth_on: true,
        }
    }

    fn labels(rows: &[crate::panel::PanelRow]) -> Vec<String> {
        rows.iter().map(|row| row.label.clone()).collect()
    }

    #[test]
    fn each_network_indicator_opens_a_panel_about_itself() {
        // The bug this guards: every network icon opened the same panel, so a
        // click on the Bluetooth or Wi-Fi icon showed the wired interfaces.
        let state = mixed_state();

        let (title, wifi) = network_panel_rows(&state, "wifi");
        assert_eq!(title, "Wi-Fi");
        assert!(labels(&wifi).contains(&"Wi-Fi".to_string()));
        assert!(
            !labels(&wifi).contains(&"enp1s0".to_string()),
            "a wireless panel must not list the cable: {:?}",
            labels(&wifi)
        );

        let (title, wired) = network_panel_rows(&state, "ethernet");
        assert_eq!(title, "Ethernet");
        assert!(labels(&wired).contains(&"enp1s0".to_string()));
        assert!(
            !labels(&wired).contains(&"Wi-Fi".to_string()),
            "a wired panel must not list the radio: {:?}",
            labels(&wired)
        );

        let (_, all) = network_panel_rows(&state, "network");
        assert!(labels(&all).contains(&"enp1s0".to_string()));
        assert!(labels(&all).contains(&"Wi-Fi".to_string()));
        assert!(labels(&all).contains(&"Bluetooth".to_string()));
    }

    /// A sound state with no output list, as `wpctl` and `amixer` report.
    fn master_only_state() -> crate::sound::SoundState {
        crate::sound::SoundState {
            available: true,
            volume: 40,
            muted: false,
            backend: crate::sound::Backend::WirePlumber,
            sinks: Vec::new(),
            streams: Vec::new(),
        }
    }

    #[test]
    fn a_backend_without_an_output_list_still_gets_a_slider() {
        // Under `wpctl` (or `amixer`) nothing enumerates the outputs, so the
        // panel used to draw an "Outputs" heading over an empty box and the
        // volume could not be changed at all. The master volume is the one
        // control that always exists.
        let (title, rows) = sound_panel_rows_from(&master_only_state(), &[]);
        assert_eq!(title, "Sound");
        assert_eq!(rows.len(), 2, "one heading and one slider: {rows:?}");
        assert!(rows[0].heading);
        assert_eq!(rows[1].label, "Default output");
        assert_eq!(rows[1].slider, Some(40));
        assert_eq!(
            rows[1].action,
            Some(crate::panel::PanelAction::SetVolume {
                target: crate::panel::PanelTarget::Default,
                volume: 40,
            })
        );
    }

    #[test]
    fn a_backend_that_lists_outputs_does_not_get_the_fallback_row() {
        let mut state = master_only_state();
        state.backend = crate::sound::Backend::Pulse;
        state.sinks = vec![crate::sound::Sink {
            index: 0,
            name: "speakers".into(),
            description: "Speakers".into(),
            volume: 55,
            muted: false,
            default: true,
        }];
        let (_, rows) = sound_panel_rows_from(&state, &[]);
        assert_eq!(rows.len(), 2, "a heading and the real sink: {rows:?}");
        assert_eq!(rows[1].label, "Speakers (default)");
        assert_eq!(rows[1].slider, Some(55));
    }

    #[test]
    fn a_panel_for_a_missing_adapter_says_so() {
        let empty = crate::network::NetworkState::default();
        let (_, wifi) = network_panel_rows(&empty, "wifi");
        assert_eq!(labels(&wifi), vec!["Wireless", "No wireless adapter"]);
        let (_, wired) = network_panel_rows(&empty, "ethernet");
        assert_eq!(labels(&wired), vec!["Wired", "No wired interface"]);
    }
}
