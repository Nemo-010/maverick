//! A managed window: what we know about it, and how it is laid out.

use crate::config::Button;
use maverick_ui::theme::Raster;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, GetPropertyReply, Window};
use x11rb::rust_connection::RustConnection as X11Connection;

use crate::x11::X11;

/// What the window says it is. Drives whether it gets a frame, whether it
/// tiles, and which stacking layer it lands in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Normal,
    Dialog,
    Utility,
    Toolbar,
    Menu,
    Splash,
    Tooltip,
    Notification,
    Dock,
    Desktop,
}

impl Kind {
    /// Docks, desktops and popups are never tiled and never framed.
    pub fn is_tileable(self) -> bool {
        matches!(self, Kind::Normal)
    }

    pub fn is_framed(self) -> bool {
        matches!(self, Kind::Normal | Kind::Dialog | Kind::Utility)
    }

    /// Windows above ordinary ones regardless of focus.
    pub fn is_above(self) -> bool {
        matches!(self, Kind::Dock | Kind::Notification | Kind::Tooltip)
    }

    pub fn is_below(self) -> bool {
        matches!(self, Kind::Desktop)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SizeHints {
    pub min_width: u32,
    pub min_height: u32,
    pub max_width: u32,
    pub max_height: u32,
    pub width_inc: u32,
    pub height_inc: u32,
    pub base_width: u32,
    pub base_height: u32,
    /// `USPosition` from `WM_NORMAL_HINTS`: the user (usually a session
    /// restore) chose this position, rather than the toolkit defaulting it.
    pub user_position: bool,
}

impl Default for SizeHints {
    fn default() -> Self {
        Self {
            min_width: 1,
            min_height: 1,
            max_width: u32::MAX,
            max_height: u32::MAX,
            width_inc: 0,
            height_inc: 0,
            base_width: 0,
            base_height: 0,
            user_position: false,
        }
    }
}

impl SizeHints {
    /// Round a size to the client's increments, then clamp to its limits.
    pub fn apply(&self, width: u32, height: u32) -> (u32, u32) {
        let mut w = width.max(self.min_width).min(self.max_width);
        let mut h = height.max(self.min_height).min(self.max_height);

        if let Some(steps) =
            (w.saturating_sub(self.base_width.max(self.min_width))).checked_div(self.width_inc)
        {
            w = self.base_width.max(self.min_width) + steps * self.width_inc;
        }
        if let Some(steps) =
            (h.saturating_sub(self.base_height.max(self.min_height))).checked_div(self.height_inc)
        {
            h = self.base_height.max(self.min_height) + steps * self.height_inc;
        }

        (w, h)
    }
}

/// Inputs that determine the static frame edges. The title strip is not part
/// of this: hover and click-flash frames change it while the edges stay put.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EdgeKey {
    pub width: u16,
    pub height: u16,
    pub strip: u16,
    pub side: u16,
    pub bottom: u16,
    pub radius: u16,
    pub scale_bits: u64,
    pub focused: bool,
}

/// Inputs that determine the static title strip while a pulse is running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BaseKey {
    pub width: u16,
    pub strip: u16,
    pub strip_height: u16,
    pub side: u16,
    pub focused: bool,
    pub above: bool,
    pub hover: Option<Button>,
    pub title_hash: u64,
    pub font_bits: u32,
    pub scale_bits: u64,
    pub show_title: bool,
    pub buttons_hash: u64,
    pub radius: u16,
}

/// Cached decoration state for one frame.
///
/// The shape only changes when the frame is resized, while hover and pulse
/// animations redraw the same window at 60 Hz. Keeping the shape key here lets
/// those frames skip the Shape request entirely.
#[derive(Debug, Default, Clone)]
pub struct DecorCache {
    /// `(width, height, radius, background pixel)` the frame window was last
    /// shaped and given a background for. The background is what the server
    /// fills newly exposed border pixels with, so a theme reload has to
    /// re-send it.
    pub shape: Option<(u16, u16, u16, u32)>,
    /// Strip pixels last uploaded, used as the damage baseline.
    pub strip: Option<Raster>,
    /// Geometry and focus the static edges were last painted for. A frame
    /// without a pulse can skip them entirely when this matches.
    pub edge_key: Option<EdgeKey>,
    /// Static strip contents, kept only while a pulse runs. Recreating the
    /// title, icons and outline at 60 Hz was the largest part of a pulse.
    pub base: Option<Raster>,
    pub base_key: Option<BaseKey>,
}

#[derive(Debug, Clone)]
pub struct Client {
    pub window: Window,
    pub frame: Option<Window>,
    pub decor: DecorCache,
    pub kind: Kind,
    pub title: String,
    pub class: String,
    /// Kept for window rules, which do not exist yet.
    #[allow(dead_code)]
    pub instance: String,

    /// Client geometry, in root coordinates.
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,

    /// Geometry to restore when leaving fullscreen.
    pub restore: Option<(i16, i16, u16, u16)>,
    /// Geometry to restore when unmaximizing. Kept separate from `restore` so
    /// maximizing a fullscreen window (or the reverse) does not lose either.
    pub maximize_restore: Option<(i16, i16, u16, u16)>,

    pub workspace: usize,
    pub focused: bool,

    pub fullscreen: bool,
    pub maximized_vert: bool,
    pub maximized_horz: bool,
    /// Hidden because it is minimised or on another workspace.
    pub hidden: bool,
    /// True when the window floats instead of taking a slot in the tiling
    /// tree: dialogs and transients start here, and `floating toggle` moves a
    /// normal window in and out of the tree.
    pub floating: bool,
    /// Hidden because it is an inactive child of a tabbed or stacked
    /// container. Kept apart from `hidden` so switching workspaces and
    /// minimising do not forget which tab was showing.
    pub tab_hidden: bool,
    /// Stacking hints a client can set through `_NET_WM_STATE`. Read by the
    /// stacking pass once layer assignment lands.
    #[allow(dead_code)]
    pub sticky: bool,
    #[allow(dead_code)]
    pub above: bool,
    #[allow(dead_code)]
    pub below: bool,

    pub transient_for: Option<Window>,
    /// Set when the client draws its own decorations through `_MOTIF_WM_HINTS`.
    pub decorated: bool,
    pub hints: SizeHints,
    /// Scale the *decoration* is drawn at, from the monitor the window is on.
    ///
    /// This is not the scale of the client's content. Scaling what an
    /// application draws is the toolkit's job: the patched GTK and Qt builds
    /// read the output's `DPI` property and rasterise at that scale themselves.
    /// A window manager that tried to scale client pixels could not do it on
    /// X11 anyway, and doing the geometry twice would disagree with the client.
    ///
    /// Used only for [`crate::decor::DecorMetrics::scaled`] and the frame
    /// extents, which are the two things the WM actually draws or measures.
    pub decoration_scale: f64,
    /// Whether the window publishes `_NET_WM_SYNC_REQUEST_COUNTER`.
    ///
    /// Read once when the window is managed. A layout pass used to ask the
    /// server again for every geometry change, which is a round trip in the
    /// middle of a resize or a maximise.
    pub syncs: bool,
    /// Stacking position, higher is on top. Kept because the X stacking order is
    /// the source of truth but the layout needs a stable order too.
    pub stack: u64,
}

impl Client {
    pub fn new(x11: &X11, window: Window) -> Self {
        // Every property below is read from the same window, and a round trip
        // to the server costs more than all of the parsing put together. The
        // requests go out as one batch and the replies are collected in order,
        // so mapping a window waits for the server once instead of seven times.
        let name_cookie =
            x11.conn
                .get_property(false, window, x11.atoms.net_wm_name, AtomEnum::ANY, 0, 4096);
        let wm_name_cookie = x11.conn.get_property(
            false,
            window,
            u32::from(AtomEnum::WM_NAME),
            AtomEnum::ANY,
            0,
            4096,
        );
        let class_cookie =
            x11.conn
                .get_property(false, window, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256);
        let kind_cookie = x11.conn.get_property(
            false,
            window,
            x11.atoms.net_wm_window_type,
            AtomEnum::ANY,
            0,
            1024,
        );
        let hints_cookie = x11.conn.get_property(
            false,
            window,
            u32::from(AtomEnum::WM_NORMAL_HINTS),
            AtomEnum::ANY,
            0,
            1024,
        );
        let motif_cookie = x11.conn.get_property(
            false,
            window,
            x11.atoms.motif_wm_hints,
            AtomEnum::ANY,
            0,
            1024,
        );
        let transient_cookie = x11.conn.get_property(
            false,
            window,
            AtomEnum::WM_TRANSIENT_FOR,
            AtomEnum::WINDOW,
            0,
            1,
        );
        let sync_cookie = x11.conn.get_property(
            false,
            window,
            x11.atoms.net_wm_sync_request_counter,
            AtomEnum::ANY,
            0,
            1024,
        );

        let name = property_value(name_cookie);
        let wm_name = property_value(wm_name_cookie);
        let title = name
            .filter(|value| !value.is_empty())
            .or(wm_name)
            .unwrap_or_default();

        let (instance, class) = parse_class(class_cookie);
        let kind = parse_kind(x11, property_cardinals(kind_cookie));
        let hints = parse_size_hints(property_cardinals(hints_cookie));
        let decorated = !parse_motif_undecorated(property_cardinals(motif_cookie));
        let transient_for =
            property_cardinals(transient_cookie).and_then(|values| values.first().copied());
        // Recorded here so a later layout pass does not have to ask again.
        let syncs = property_cardinals(sync_cookie).is_some_and(|values| !values.is_empty());

        Self {
            window,
            frame: None,
            decor: DecorCache::default(),
            kind,
            title,
            class,
            instance,
            x: 0,
            y: 0,
            width: 1,
            height: 1,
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
            above: kind.is_above(),
            below: kind.is_below(),
            transient_for,
            decorated,
            hints,
            decoration_scale: 1.0,
            stack: 0,
            syncs,
        }
    }

    /// The window that actually gets mapped and stacked: the frame when there
    /// is one, else the client itself.
    pub fn outer(&self) -> Window {
        self.frame.unwrap_or(self.window)
    }

    /// Whether this window can take a slot in a tiling tree at all: an
    /// ordinary toplevel with no transient parent. A dialog or a toolbar is
    /// floated instead.
    pub fn can_tile(&self) -> bool {
        self.kind.is_tileable() && self.transient_for.is_none()
    }

    /// Whether this window is currently tiled: it can tile, is not floating
    /// and is not fullscreen (a fullscreen window keeps its slot in the tree
    /// but is placed over the whole output).
    pub fn tiles(&self) -> bool {
        self.can_tile() && !self.fullscreen && !self.floating
    }
}

/// A property's bytes, or `None` when it is absent or empty.
fn property_value(
    cookie: std::result::Result<
        x11rb::cookie::Cookie<'_, X11Connection, GetPropertyReply>,
        x11rb::errors::ConnectionError,
    >,
) -> Option<String> {
    let reply = cookie.ok()?.reply().ok()?;
    if reply.value.is_empty() {
        return None;
    }
    Some(String::from_utf8_lossy(&reply.value).into_owned())
}

/// A property's 32-bit values, or `None` when it is absent.
fn property_cardinals(
    cookie: std::result::Result<
        x11rb::cookie::Cookie<'_, X11Connection, GetPropertyReply>,
        x11rb::errors::ConnectionError,
    >,
) -> Option<Vec<u32>> {
    let reply = cookie.ok()?.reply().ok()?;
    Some(reply.value32()?.collect())
}

fn parse_class(
    cookie: std::result::Result<
        x11rb::cookie::Cookie<'_, X11Connection, GetPropertyReply>,
        x11rb::errors::ConnectionError,
    >,
) -> (String, String) {
    let Some(reply) = cookie.ok().and_then(|cookie| cookie.reply().ok()) else {
        return (String::new(), String::new());
    };

    // WM_CLASS is two NUL-terminated strings: instance, then class.
    let mut parts = reply.value.split(|&byte| byte == 0);
    let instance = parts
        .next()
        .map(|s| String::from_utf8_lossy(s).into_owned());
    let class = parts
        .next()
        .map(|s| String::from_utf8_lossy(s).into_owned());

    (instance.unwrap_or_default(), class.unwrap_or_default())
}

fn parse_kind(x11: &X11, atoms: Option<Vec<u32>>) -> Kind {
    let Some(atoms) = atoms else {
        return Kind::Normal;
    };

    let map = [
        (x11.atoms.net_wm_window_type_desktop, Kind::Desktop),
        (x11.atoms.net_wm_window_type_dock, Kind::Dock),
        (x11.atoms.net_wm_window_type_toolbar, Kind::Toolbar),
        (x11.atoms.net_wm_window_type_menu, Kind::Menu),
        (x11.atoms.net_wm_window_type_dropdown_menu, Kind::Menu),
        (x11.atoms.net_wm_window_type_popup_menu, Kind::Menu),
        (x11.atoms.net_wm_window_type_utility, Kind::Utility),
        (x11.atoms.net_wm_window_type_splash, Kind::Splash),
        (x11.atoms.net_wm_window_type_dialog, Kind::Dialog),
        (x11.atoms.net_wm_window_type_tooltip, Kind::Tooltip),
        (
            x11.atoms.net_wm_window_type_notification,
            Kind::Notification,
        ),
        (x11.atoms.net_wm_window_type_combo, Kind::Menu),
        (x11.atoms.net_wm_window_type_dnd, Kind::Menu),
        (x11.atoms.net_wm_window_type_normal, Kind::Normal),
    ];

    for atom in atoms {
        for (candidate, kind) in map {
            if atom == candidate {
                return kind;
            }
        }
    }

    Kind::Normal
}

/// `WM_NORMAL_HINTS`, the ICCCM size hint structure.
fn parse_size_hints(values: Option<Vec<u32>>) -> SizeHints {
    let Some(values) = values else {
        return SizeHints::default();
    };
    if values.len() < 18 {
        return SizeHints::default();
    }

    const PMIN_SIZE: u32 = 1 << 4;
    const PMAX_SIZE: u32 = 1 << 5;
    const PRESIZE_INC: u32 = 1 << 6;
    const PBASE_SIZE: u32 = 1 << 8;

    let flags = values[0];
    let mut hints = SizeHints {
        user_position: flags & 1 != 0,
        ..SizeHints::default()
    };

    if flags & PMIN_SIZE != 0 {
        hints.min_width = values[5].max(1);
        hints.min_height = values[6].max(1);
    }
    if flags & PMAX_SIZE != 0 {
        // Zero means "no limit" in ICCCM.
        if values[7] > 0 {
            hints.max_width = values[7];
        }
        if values[8] > 0 {
            hints.max_height = values[8];
        }
    }
    if flags & PRESIZE_INC != 0 {
        hints.width_inc = values[9];
        hints.height_inc = values[10];
    }
    if flags & PBASE_SIZE != 0 {
        hints.base_width = values[15];
        hints.base_height = values[16];
    }

    hints
}

/// `_MOTIF_WM_HINTS` decoration flag, which is how GTK and Qt ask for
/// client-side decorations.
fn parse_motif_undecorated(values: Option<Vec<u32>>) -> bool {
    let Some(values) = values else {
        return false;
    };
    if values.len() < 3 {
        return false;
    }

    const MWM_HINTS_DECORATIONS: u32 = 1 << 1;
    let flags = values[0];
    let decorations = values[2];

    flags & MWM_HINTS_DECORATIONS != 0 && decorations == 0
}
