//! The window manager itself: policy, on top of [`crate::x11`].
//!
//! This is where a window becomes *managed*: reparented into a frame, given a
//! place in a workspace, told about its size, and stacked and focused according
//! to the rules. Everything EWMH-visible on the root is maintained here.

use std::os::fd::AsRawFd;
use std::time::{Duration, Instant, SystemTime};

use anyhow::Result;
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::Event;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ConfigWindow, ConfigureWindowAux, ConnectionExt as _,
    CreateWindowAux, EventMask, InputFocus, Keycode, ModMask, Window, WindowClass,
};
use x11rb::wrapper::ConnectionExt as _;

use crate::bar::Bar;
use crate::client::{Client, Kind};
use crate::config::{Button, Config, KeyBinding, LayoutMode, ModKey};
use crate::decor::{self, DecorMetrics};
use crate::dock::Dock;
use crate::layout::{self, Placement, Rect};
use crate::sync::SyncState;
use crate::text::TextEngine;
use crate::theme::Theme;
use crate::x11::{Cursors, Output, X11};

/// Reserved space at the edges of an output, from `_NET_WM_STRUT_PARTIAL`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Struts {
    pub left: u32,
    pub right: u32,
    pub top: u32,
    pub bottom: u32,
}

/// Collapse consecutive notifications for the same window. X queues every
/// pointer sample between two loop iterations; the earlier ones cannot change
/// the final hover state or the frame position.
fn coalesce_events(events: &mut Vec<Event>) {
    let mut out: Vec<Event> = Vec::with_capacity(events.len());
    for event in events.drain(..) {
        let duplicate = match (&event, out.last()) {
            (Event::MotionNotify(next), Some(Event::MotionNotify(prev))) => {
                next.event == prev.event
            }
            (Event::Expose(next), Some(Event::Expose(prev))) => next.window == prev.window,
            _ => false,
        };
        if duplicate {
            out.pop();
        }
        out.push(event);
    }
    *events = out;
}

pub struct Workspace {
    pub mode: LayoutMode,
}

#[derive(Clone, Copy)]
struct WindowPulse {
    window: Window,
    started: Instant,
    duration: Duration,
    maximize: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GhostKind {
    /// The ring after a window is gone. It also covers clients that destroyed
    /// their own window, which is how CSD applications close themselves.
    Close,
    /// A new unframed window: the ring fades by thinning in place.
    Open,
    /// An unframed window maximising: the ring moves outward to the edge.
    Maximize,
}

struct Ghost {
    window: Window,
    /// Client this ring belongs to, so a newer pulse for the same window can
    /// replace the previous one instead of leaving two rings on screen.
    target: Window,
    started: Instant,
    duration: Duration,
    base_thickness: u16,
    max_inset: u16,
    width: u16,
    height: u16,
    radius: u16,
    kind: GhostKind,
    /// Output the ring is drawn on, so its frames use that refresh.
    output: usize,
}

pub struct Wm {
    pub x11: X11,
    pub config: Config,
    pub theme: Theme,
    pub text: TextEngine,
    pub outputs: Vec<Output>,
    pub cursors: Cursors,
    pub clients: Vec<Client>,
    pub workspaces: Vec<Workspace>,
    pub current_workspace: usize,
    pub focus: Option<Window>,
    /// One bar per output, indexed the same way as `outputs`.
    pub bars: Vec<Bar>,
    /// One dock per output.
    pub docks: Vec<Dock>,
    /// Resize handshakes, keyed by client window.
    sync: std::collections::HashMap<Window, SyncState>,

    keymap: crate::x11::Keymap,
    bindings: Vec<(Keycode, u16, Action)>,
    wm_check: Window,
    stack_counter: u64,
    struts: Struts,
    /// Set while we are moving or resizing a window with the pointer.
    drag: Option<Drag>,
    /// Last time a resize drag repainted its decoration, so the title bar
    /// follows without a full upload on every motion event.
    last_drag_redraw: Option<Instant>,
    /// Whether the WM currently owns the keyboard for the launcher.
    launcher_grabbed: bool,
    /// Click pulse on a decoration button.
    decor_flash: Option<(Window, (i32, i32), Instant)>,
    /// Short accent pulse around a frame when it opens, maximises, or is about
    /// to close. Drawn into the frame border, so a compositor is not needed.
    window_pulses: Vec<WindowPulse>,
    /// Windows whose close was requested by the WM; their frame is replaced
    /// by a click-through accent ghost after the real frame disappears.
    closing: std::collections::HashSet<Window>,
    ghosts: Vec<Ghost>,
    /// Pulses that must start only after the next arrange has settled.
    deferred_pulses: Vec<(Window, bool)>,
    /// Title-bar button under the pointer.
    decor_hover: Option<(Window, Button)>,
    /// Last time a decoration was redrawn. Cached strips are dropped after a
    /// short idle period so a dozen windows do not pin a title raster each.
    decor_activity: Instant,
    /// Last animation frame per output. Each monitor is paced by its own
    /// vertical refresh, so a 60 Hz panel and a 144 Hz panel do not share a
    /// 60 Hz ceiling.
    frame_clock: Vec<Instant>,
    /// `MAVERICK_FRAME_MS` override, for tests and for a display whose mode
    /// timings are unusable.
    frame_override: Option<Duration>,
    /// How many animations were running on the previous pass. An animation that
    /// starts or ends draws immediately instead of waiting for the deadline.
    last_animation_count: usize,
    /// Network and audio monitors. They are session-wide, not per output, so
    /// they live here rather than on a bar; a second output reads the same
    /// state instead of starting a second thread.
    pub network: Option<crate::network::NetworkHost>,
    pub sound: Option<crate::sound::SoundHost>,
    /// Root background, per output and workspace.
    wallpaper: crate::wallpaper::WallpaperState,
    caffeine: crate::caffeine::Caffeine,
    /// Geometry changed during this event batch; arrange once after it drains.
    arrange_pending: bool,
    /// Windows whose stored geometry was changed outside `apply_placement`, so
    /// the unchanged-rect fast path must not skip their next configure.
    placement_dirty: std::collections::HashSet<Window>,
    touch: TouchGesture,
    /// Last seen mtimes of the system and user config files.
    config_mtimes: (Option<SystemTime>, Option<SystemTime>),
    /// Set after a config mtime change and cleared once the write settles.
    config_dirty_at: Option<Instant>,
    /// Throttles the config stat calls to the clock tick rate.
    config_checked_at: Instant,
}

#[derive(Default)]
struct TouchGesture {
    points: std::collections::HashMap<(u16, u32), (f64, f64)>,
    start: Option<(f64, f64)>,
    last: Option<(f64, f64)>,
    max_points: usize,
}

struct Drag {
    window: Window,
    start_pointer: (i16, i16),
    start_geometry: (i16, i16, u16, u16),
    mode: DragMode,
    /// Mouse button that owns the drag, for the "did the user release it?"
    /// check when a release event is lost.
    button: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DragMode {
    Move,
    Resize(ResizeEdges),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ResizeEdges {
    left: bool,
    right: bool,
    top: bool,
    bottom: bool,
}

impl ResizeEdges {
    fn any(self) -> bool {
        self.left || self.right || self.top || self.bottom
    }

    fn from_direction(direction: u32) -> Option<Self> {
        let edges = match direction {
            0 => Self {
                left: true,
                right: false,
                top: true,
                bottom: false,
            },
            1 => Self {
                left: false,
                right: false,
                top: true,
                bottom: false,
            },
            2 => Self {
                left: false,
                right: true,
                top: true,
                bottom: false,
            },
            3 => Self {
                left: false,
                right: true,
                top: false,
                bottom: false,
            },
            4 => Self {
                left: false,
                right: true,
                top: false,
                bottom: true,
            },
            5 => Self {
                left: false,
                right: false,
                top: false,
                bottom: true,
            },
            6 => Self {
                left: true,
                right: false,
                top: false,
                bottom: true,
            },
            7 => Self {
                left: true,
                right: false,
                top: false,
                bottom: false,
            },
            _ => return None,
        };
        Some(edges)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Spawn(String),
    Close,
    Launcher,
    ToggleLayout,
    SetLayout(LayoutMode),
    Workspace(usize),
    FocusDir(Direction),
    MoveDir(Direction),
    ResizeDir(Direction),
    ToggleFullscreen,
    Reload,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

fn config_mtimes() -> (Option<SystemTime>, Option<SystemTime>) {
    let system = std::fs::metadata(Config::SYSTEM_CONFIG_PATH)
        .ok()
        .and_then(|metadata| metadata.modified().ok());
    let user = Config::default_path()
        .and_then(|path| std::fs::metadata(path).ok())
        .and_then(|metadata| metadata.modified().ok());
    (system, user)
}

impl Wm {
    pub fn new(config: Config) -> Result<Self> {
        // Read before `config` is moved into the struct below.
        let sound_ceiling = sound_ceiling(&config);
        let mut x11 = X11::connect()?;
        x11.acquire_wm()?;
        if let Err(err) = maverick_ui::display::apply(&x11.conn, x11.root, true) {
            tracing::warn!(%err, "cannot apply the display DPI settings");
        }
        x11.reread_scale();
        let cursors = match x11.create_cursors() {
            Ok(cursors) => cursors,
            Err(err) => {
                tracing::warn!(%err, "cannot load drag cursors");
                Cursors::none()
            }
        };

        let outputs = x11.outputs();
        let composited = compositor_running(&x11);

        for output in &outputs {
            tracing::info!(
                output = format!(
                    "{}x{}+{}+{}",
                    output.width, output.height, output.x, output.y
                ),
                scale = output.scale,
                refresh_hz = output.refresh_hz,
                primary = output.primary,
                "output"
            );
        }

        let frame_clock = vec![Instant::now(); outputs.len()];
        let frame_override = std::env::var("MAVERICK_FRAME_MS")
            .ok()
            .and_then(|value| value.parse::<f64>().ok())
            .filter(|ms| ms.is_finite() && *ms >= 1.0 && *ms <= 1000.0)
            .map(|ms| Duration::from_secs_f64(ms / 1000.0));

        if !composited {
            tracing::info!(
                "no compositor is running (_NET_WM_CM_S0 has no owner); \
                 translucent surfaces will be drawn opaque"
            );
        }

        let metrics = DecorMetrics::from_config(&config.decorations);
        let theme = Theme::load(&config.theme, metrics.radius, composited)?;
        let text = TextEngine::new(&config.bar.font)?;

        let wm_check = x11.create_window(
            x11.root,
            x11.frame_depth(),
            x11.frame_visual(),
            -1,
            -1,
            1,
            1,
            &CreateWindowAux::new().override_redirect(1),
        )?;

        let workspaces = (0..config.general.workspaces.max(1))
            .map(|_| Workspace {
                mode: config.general.default_layout,
            })
            .collect();

        let mut wm = Self {
            x11,
            config,
            theme,
            text,
            outputs,
            cursors,
            clients: Vec::new(),
            workspaces,
            current_workspace: 0,
            focus: None,
            bars: Vec::new(),
            docks: Vec::new(),
            sync: std::collections::HashMap::new(),
            keymap: crate::x11::Keymap::default(),
            bindings: Vec::new(),
            wm_check,
            stack_counter: 0,
            struts: Struts::default(),
            drag: None,
            last_drag_redraw: None,
            launcher_grabbed: false,
            decor_flash: None,
            window_pulses: Vec::new(),
            closing: std::collections::HashSet::new(),
            ghosts: Vec::new(),
            deferred_pulses: Vec::new(),
            decor_hover: None,
            decor_activity: Instant::now(),
            frame_clock,
            frame_override,
            last_animation_count: 0,
            network: Some(crate::network::NetworkHost::start()),
            sound: Some(crate::sound::SoundHost::start_with_ceiling(sound_ceiling)),
            wallpaper: crate::wallpaper::WallpaperState::default(),
            caffeine: crate::caffeine::Caffeine::default(),
            arrange_pending: false,
            placement_dirty: std::collections::HashSet::new(),
            touch: TouchGesture::default(),
            config_mtimes: config_mtimes(),
            config_dirty_at: None,
            config_checked_at: Instant::now(),
        };

        let cursor_scale = wm
            .outputs
            .iter()
            .map(|output| output.scale)
            .fold(1.0_f64, f64::max);
        let cursor_size = (24.0 * cursor_scale).round().max(1.0) as u32;
        if let Err(err) = maverick_ui::cursor::install_with_size(
            &wm.x11.conn,
            wm.x11.root,
            wm.x11.root,
            cursor_size,
        ) {
            tracing::warn!(%err, "cannot install the cursor theme");
        }

        wm.announce();
        wm.grab_keys()?;
        wm.grab_buttons()?;
        wm.select_randr()?;
        if let Err(err) = wm.enable_touch() {
            tracing::debug!(%err, "XInput2 touch gestures unavailable");
        }

        // One surface per output: a bar drawn at one density across two
        // monitors is wrong on one of them by construction.
        if wm.config.bar.enabled {
            for index in 0..wm.outputs.len() {
                let bar = Bar::new(&mut wm, index)?;
                wm.bars.push(bar);
            }
        }

        if wm.config.dock.enabled {
            for index in 0..wm.outputs.len() {
                let dock = Dock::new(&mut wm, index)?;
                wm.docks.push(dock);
            }
        }

        wm.scan_existing()?;
        wm.update_work_area()?;
        wm.apply_wallpaper();

        Ok(wm)
    }

    fn enable_touch(&self) -> Result<()> {
        use x11rb::protocol::xinput::{ConnectionExt as _, EventMask as XiEventMask, XIEventMask};

        if self
            .x11
            .conn
            .extension_information(x11rb::protocol::xinput::X11_EXTENSION_NAME)?
            .is_none()
        {
            return Ok(());
        }
        self.x11.conn.xinput_xi_query_version(2, 2)?.reply()?;
        let mask = XiEventMask {
            deviceid: 0,
            mask: vec![
                XIEventMask::TOUCH_BEGIN
                    | XIEventMask::TOUCH_UPDATE
                    | XIEventMask::TOUCH_END
                    | XIEventMask::TOUCH_OWNERSHIP,
            ],
        };
        self.x11
            .conn
            .xinput_xi_select_events(self.x11.root, &[mask])?;
        self.x11.flush();
        Ok(())
    }

    /// A launcher is an override-redirect window, so it never takes focus from
    /// the application. Grab the keyboard while it is open instead: typing then
    /// reaches the search field even when a client has focus.
    fn sync_launcher_grab(&mut self) {
        let open = self
            .bars
            .iter()
            .any(|bar| bar.launcher_open() || bar.popup_open());
        if open == self.launcher_grabbed {
            return;
        }

        if open {
            let grabbed = self
                .x11
                .conn
                .grab_keyboard(
                    false,
                    self.x11.root,
                    x11rb::CURRENT_TIME,
                    x11rb::protocol::xproto::GrabMode::ASYNC,
                    x11rb::protocol::xproto::GrabMode::ASYNC,
                )
                .ok()
                .and_then(|cookie| cookie.reply().ok())
                .is_some_and(|reply| reply.status == x11rb::protocol::xproto::GrabStatus::SUCCESS);

            if grabbed {
                self.launcher_grabbed = true;
            } else {
                tracing::warn!("cannot grab the keyboard for the launcher");
            }
        } else {
            let _ = self.x11.conn.ungrab_keyboard(x11rb::CURRENT_TIME);
            self.launcher_grabbed = false;
        }

        self.x11.flush();
    }

    pub fn activate_dock_window(&mut self, window: Window) {
        self.focus_or_minimize(window);
    }

    pub fn toggle_caffeine(&mut self) -> Result<()> {
        self.caffeine.toggle(&self.x11)?;
        self.redraw_bar()?;
        self.x11.flush();
        Ok(())
    }

    fn apply_wallpaper(&mut self) {
        if let Err(err) = self.wallpaper.apply(
            &self.x11,
            &self.config.wallpaper,
            self.current_workspace,
            &self.outputs,
        ) {
            tracing::warn!(%err, "cannot draw the wallpaper");
        }
    }

    pub fn run(&mut self) -> Result<()> {
        // One second is the clock's worst-case tick. Events wake the loop
        // immediately, so this timeout controls the clock and module refreshes,
        // not input latency; the old fixed 200 ms sleep added up to 200 ms to
        // every key and pointer event.
        const TICK_MS: libc::c_int = 1000;
        let frame_stats = std::env::var_os("MAVERICK_FRAME_STATS").is_some();
        let mut last_stats = Instant::now();

        loop {
            // Take one batch, then compress the samples the server queued while
            // the previous batch was being handled. Only the final pointer
            // position and one Expose per window can change what is drawn.
            let mut events = Vec::new();
            while let Some(event) = self.x11.conn.poll_for_event()? {
                events.push(event);
            }
            coalesce_events(&mut events);
            for event in events {
                if let Err(err) = self.handle_event(event) {
                    tracing::warn!(%err, "event handling failed");
                }
            }

            if frame_stats && last_stats.elapsed() >= Duration::from_secs(1) {
                last_stats = Instant::now();
                let (uploads, pixels) = self.x11.upload_stats();
                tracing::info!(uploads, pixels, "image uploads");
            }

            // A client sends one EWMH message per axis, so a single maximise
            // arrives as two state changes. Arranging after the event batch
            // coalesces them instead of running the whole layout twice.
            if self.arrange_pending {
                self.arrange_pending = false;
                self.arrange_current();
            }
            let deferred = std::mem::take(&mut self.deferred_pulses);
            for (window, maximize) in deferred {
                if self.clients.iter().any(|client| client.window == window) {
                    self.start_window_pulse(window, maximize);
                }
            }

            // Every animation is paced by the refresh of the output it runs
            // on. A redraw uploads pixels, and an upload can wake the loop with
            // the server's completion event; without this deadline each of
            // those wakeups drew another frame, which turned a pulse into a
            // loop that redrew as fast as the server answered.
            let decor_animating = self.decor_flash.is_some()
                || !self.window_pulses.is_empty()
                || !self.ghosts.is_empty();
            let animation_count = self.ghosts.len()
                + self.window_pulses.len()
                + usize::from(self.decor_flash.is_some())
                + self
                    .bars
                    .iter()
                    .filter(|bar| bar.animation_active())
                    .count()
                + self
                    .docks
                    .iter()
                    .filter(|dock| dock.animation_active())
                    .count();
            let animation_started = animation_count != self.last_animation_count;
            self.last_animation_count = animation_count;

            let now = Instant::now();
            let active_outputs = self.animation_outputs();
            let mut due = vec![false; self.outputs.len()];
            for &output in &active_outputs {
                let interval = self.frame_interval_for_output(output);
                let elapsed = self
                    .frame_clock
                    .get(output)
                    .map_or(interval, |last| now.duration_since(*last));
                if animation_started || elapsed >= interval {
                    due[output] = true;
                }
            }
            for (output, is_due) in due.iter().enumerate() {
                if *is_due && let Some(last) = self.frame_clock.get_mut(output) {
                    *last = now;
                }
            }

            if decor_animating {
                if let Some((window, _, started)) = self.decor_flash {
                    let output = self.client_output_index(window).unwrap_or(0);
                    if started.elapsed() >= self.theme.animations.flash_duration() {
                        self.decor_flash = None;
                        self.redraw_decoration(window);
                    } else if due.get(output).copied().unwrap_or(true) {
                        self.redraw_decoration(window);
                    }
                }

                let active_pulses: Vec<Window> = self
                    .window_pulses
                    .iter()
                    .filter(|pulse| {
                        pulse.started.elapsed() < pulse.duration
                            && self
                                .clients
                                .iter()
                                .any(|client| client.window == pulse.window)
                            && self
                                .client_output_index(pulse.window)
                                .is_none_or(|output| due.get(output).copied().unwrap_or(true))
                    })
                    .map(|pulse| pulse.window)
                    .collect();
                for window in active_pulses {
                    self.redraw_decoration(window);
                }
                let expired_pulses: Vec<Window> = self
                    .window_pulses
                    .iter()
                    .filter(|pulse| pulse.started.elapsed() >= pulse.duration)
                    .map(|pulse| pulse.window)
                    .collect();
                self.window_pulses
                    .retain(|pulse| pulse.started.elapsed() < pulse.duration);
                for window in expired_pulses {
                    if self.clients.iter().any(|client| client.window == window) {
                        self.redraw_decoration(window);
                    }
                }

                self.update_ghosts(&due);
            }

            // Damage baselines are only useful while a decoration is being
            // animated or hovered. After a quiet second, release them: a
            // maximised 4K title strip is close to a megabyte per window.
            if self.decor_activity.elapsed() >= Duration::from_secs(1)
                && self.decor_hover.is_none()
                && self.decor_flash.is_none()
                && self.window_pulses.is_empty()
                && self
                    .clients
                    .iter()
                    .any(|client| client.decor.strip.is_some())
            {
                for client in &mut self.clients {
                    client.decor.strip = None;
                }
            }

            let mut bars = std::mem::take(&mut self.bars);
            for bar in &mut bars {
                let output = bar.output_index();
                let frame_due = due.get(output).copied().unwrap_or(false);
                if let Err(err) = bar.tick(self, frame_due) {
                    tracing::warn!(%err, "bar update failed");
                }
            }
            self.bars = bars;

            self.sync_launcher_grab();

            let mut docks = std::mem::take(&mut self.docks);
            for dock in &mut docks {
                let output = dock.output_index();
                let frame_due = due.get(output).copied().unwrap_or(false);
                if let Err(err) = dock.tick(self, frame_due) {
                    tracing::warn!(%err, "dock update failed");
                }
            }
            self.docks = docks;

            self.expire_sync();
            self.watch_config();

            // Requests made by the handlers above have to reach the server
            // before the loop blocks, or the reply we are waiting for is still
            // sitting in our buffer.
            self.x11.conn.flush()?;

            let mut pollfd = libc::pollfd {
                fd: self.x11.conn.stream().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };

            // Wake for a sync deadline instead of sleeping through it until the
            // next clock tick; otherwise the fallback above only fires after the
            // one-second poll timeout, which is the stall it exists to avoid.
            let waiting_sync = self.sync.values().any(|state| state.waiting);
            let timeout = if waiting_sync || !active_outputs.is_empty() {
                // Sleep until the nearest output's next frame. Round up to the
                // next millisecond: waking a fraction early made the deadline
                // check skip a frame and halve the animation rate on a display
                // whose interval is not an exact number of milliseconds.
                let mut remaining = if active_outputs.is_empty() {
                    Duration::from_millis(16)
                } else {
                    Duration::from_secs(1)
                };
                for &output in &active_outputs {
                    let interval = self.frame_interval_for_output(output);
                    let elapsed = self
                        .frame_clock
                        .get(output)
                        .map_or(interval, |last| last.elapsed());
                    remaining = remaining.min(interval.saturating_sub(elapsed));
                }
                let millis = remaining.as_micros().div_ceil(1000);
                libc::c_int::try_from(millis.max(1)).unwrap_or(1).min(1000)
            } else {
                TICK_MS
            };
            let ready = unsafe { libc::poll(&mut pollfd, 1, timeout) };
            if ready < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err.into());
            }
        }
    }

    // ---------------------------------------------------------------- announce

    /// Publish everything on the root that a panel, a taskbar or a client reads.
    fn announce(&mut self) {
        let atoms = self.x11.atoms;

        self.x11
            .set_string(self.wm_check, atoms.net_wm_name, "maverick")
            .ok();
        self.x11
            .set_atoms(
                self.x11.root,
                atoms.net_supporting_wm_check,
                &[self.wm_check],
            )
            .ok();

        let supported = [
            atoms.net_supported,
            atoms.net_supporting_wm_check,
            atoms.net_wm_name,
            atoms.net_client_list,
            atoms.net_client_list_stacking,
            atoms.net_active_window,
            atoms.net_close_window,
            atoms.net_number_of_desktops,
            atoms.net_current_desktop,
            atoms.net_desktop_names,
            atoms.net_desktop_geometry,
            atoms.net_desktop_viewport,
            atoms.net_showing_desktop,
            atoms.net_workarea,
            atoms.net_wm_state,
            atoms.net_wm_state_fullscreen,
            atoms.net_wm_state_maximized_vert,
            atoms.net_wm_state_maximized_horz,
            atoms.net_wm_state_hidden,
            atoms.net_wm_state_above,
            atoms.net_wm_state_below,
            atoms.net_wm_state_sticky,
            atoms.net_wm_state_modal,
            atoms.net_wm_state_skip_taskbar,
            atoms.net_wm_state_skip_pager,
            atoms.net_wm_state_demands_attention,
            atoms.net_wm_window_type,
            atoms.net_wm_window_type_desktop,
            atoms.net_wm_window_type_dock,
            atoms.net_wm_window_type_toolbar,
            atoms.net_wm_window_type_menu,
            atoms.net_wm_window_type_utility,
            atoms.net_wm_window_type_splash,
            atoms.net_wm_window_type_dialog,
            atoms.net_wm_window_type_normal,
            atoms.net_wm_window_type_dropdown_menu,
            atoms.net_wm_window_type_popup_menu,
            atoms.net_wm_window_type_tooltip,
            atoms.net_wm_window_type_notification,
            atoms.net_wm_strut,
            atoms.net_wm_strut_partial,
            atoms.net_frame_extents,
            atoms.net_request_frame_extents,
            atoms.net_wm_moveresize,
            atoms.net_wm_pid,
            atoms.net_wm_window_type_combo,
            atoms.net_wm_window_type_dnd,
            atoms.net_wm_sync_request,
            atoms.net_wm_sync_request_counter,
        ];

        self.x11
            .set_atoms(self.x11.root, atoms.net_supported, &supported)
            .ok();

        let count = self.config.general.workspaces.max(1) as u32;
        self.x11
            .set_cardinals(self.x11.root, atoms.net_number_of_desktops, &[count])
            .ok();

        let names: Vec<&str> = (1..=count).map(workspace_name).collect();
        let joined = names.join("\0") + "\0";
        self.x11
            .conn
            .change_property8(
                x11rb::protocol::xproto::PropMode::REPLACE,
                self.x11.root,
                atoms.net_desktop_names,
                atoms.utf8_string,
                joined.as_bytes(),
            )
            .ok();

        self.x11
            .set_cardinals(
                self.x11.root,
                atoms.net_desktop_geometry,
                &[u32::from(self.x11.width), u32::from(self.x11.height)],
            )
            .ok();

        self.x11
            .set_cardinals(self.x11.root, atoms.net_current_desktop, &[0])
            .ok();
    }

    fn select_randr(&mut self) -> Result<()> {
        use x11rb::protocol::randr::NotifyMask;

        self.x11
            .conn
            .randr_select_input(
                self.x11.root,
                NotifyMask::SCREEN_CHANGE
                    | NotifyMask::CRTC_CHANGE
                    | NotifyMask::OUTPUT_CHANGE
                    | NotifyMask::OUTPUT_PROPERTY,
            )?
            .check()?;
        Ok(())
    }

    // ------------------------------------------------------------------- keys

    fn grab_keys(&mut self) -> Result<()> {
        self.keymap = self.x11.keymap()?;

        let bindings = if self.config.keys.is_empty() {
            crate::config::default_keys(self.config.general.mod_key)
        } else {
            self.config.keys.clone()
        };

        self.bindings.clear();

        for KeyBinding { keys, action } in &bindings {
            let Some((mods, keycode)) = self.parse_binding(keys) else {
                tracing::warn!(keys, "binding not understood, ignoring");
                continue;
            };

            let Some(action) = parse_action(action) else {
                tracing::warn!(action, "action not understood, ignoring");
                continue;
            };

            // Grab with and without the lock modifiers, so a binding keeps
            // working with Caps Lock or Num Lock on.
            for extra in [0u16, u16::from(ModMask::LOCK), u16::from(ModMask::M2)] {
                let _ = self.x11.conn.grab_key(
                    false,
                    self.x11.root,
                    ModMask::from(mods | extra),
                    keycode,
                    x11rb::protocol::xproto::GrabMode::ASYNC,
                    x11rb::protocol::xproto::GrabMode::ASYNC,
                );
            }

            self.bindings.push((keycode, mods, action));
        }

        self.x11.flush();
        Ok(())
    }

    /// Grab the modifier + right button for pointer resizing.
    ///
    /// A passive button grab on the root delivers the press even when it lands
    /// on a client's child window, which selecting `ButtonPress` on the
    /// toplevel cannot do. `Alt + right drag` resizes from the nearest corner.
    fn grab_buttons(&self) -> Result<()> {
        let modifier = match self.config.general.mod_key {
            ModKey::Super => ModMask::M4,
            ModKey::Alt => ModMask::M1,
        };

        for extra in [0u16, u16::from(ModMask::LOCK), u16::from(ModMask::M2)] {
            let _ = self.x11.conn.grab_button(
                false,
                self.x11.root,
                EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION,
                x11rb::protocol::xproto::GrabMode::ASYNC,
                x11rb::protocol::xproto::GrabMode::ASYNC,
                x11rb::NONE,
                self.cursors.resize_diag,
                3.into(),
                ModMask::from(u16::from(modifier) | extra),
            );
        }

        self.x11.flush();
        Ok(())
    }

    fn parse_binding(&self, text: &str) -> Option<(u16, Keycode)> {
        let mut mods = 0u16;
        let mut key = None;

        for part in text.split('+') {
            match part.trim().to_ascii_lowercase().as_str() {
                "super" | "mod4" | "win" => mods |= u16::from(ModMask::M4),
                "alt" | "mod1" => mods |= u16::from(ModMask::M1),
                "ctrl" | "control" => mods |= u16::from(ModMask::CONTROL),
                "shift" => mods |= u16::from(ModMask::SHIFT),
                other => key = Some(other.to_string()),
            }
        }

        let keysym = keysym_from_name(&key?)?;
        let keycode = *self.keymap.sym_to_code.get(&keysym)?;

        Some((mods, keycode))
    }

    // ------------------------------------------------------------- management

    fn scan_existing(&mut self) -> Result<()> {
        let tree = self.x11.conn.query_tree(self.x11.root)?.reply()?;
        for window in tree.children {
            let _ = self.manage(window, true);
        }
        Ok(())
    }

    /// Reparent a client into a frame and start managing it.
    fn manage(&mut self, window: Window, existing: bool) -> Result<()> {
        if self.clients.iter().any(|client| client.window == window) {
            tracing::debug!(window, "already managed");
            return Ok(());
        }

        // Both answers are needed before anything else happens, and the server
        // answers them in order: one round trip instead of two.
        let attributes_cookie = self.x11.conn.get_window_attributes(window)?;
        let geometry_cookie = self.x11.conn.get_geometry(window)?;
        let attributes = attributes_cookie.reply()?;
        if attributes.override_redirect {
            tracing::debug!(window, "override redirect, not managed");
            return Ok(());
        }
        if attributes.class == WindowClass::INPUT_ONLY {
            tracing::debug!(window, "input only, not managed");
            return Ok(());
        }

        tracing::debug!(window, "managing");

        let geometry = geometry_cookie.reply()?;

        let mut client = Client::new(&self.x11, window);
        client.x = geometry.x;
        client.y = geometry.y;
        client.width = geometry.width;
        client.height = geometry.height;
        client.workspace = self.current_workspace;
        let stack = self.next_stack();
        client.stack = stack;

        // The window's whole rectangle, not just its origin: a window that
        // straddles two densities is ambiguous and keeps 1x rather than
        // flickering between the two.
        // One scale for the whole desktop is the exact answer, so it skips the
        // geometry entirely; only a mixed-density desktop has to ask per window.
        let scale = self.x11.uniform_scale().unwrap_or_else(|| {
            self.x11.scale_for_window(
                crate::scale::Rect {
                    x: i32::from(client.x),
                    y: i32::from(client.y),
                    width: i32::from(client.width),
                    height: i32::from(client.height),
                },
                1.0,
            )
        });
        client.decoration_scale = scale;

        self.x11
            .conn
            .change_save_set(x11rb::protocol::xproto::SetMode::INSERT, window)?;

        // Listen on the client: property changes drive title and hints updates,
        // structure changes tell us when it dies.
        self.x11.conn.change_window_attributes(
            window,
            &ChangeWindowAttributesAux::new().event_mask(
                EventMask::PROPERTY_CHANGE
                    | EventMask::STRUCTURE_NOTIFY
                    | EventMask::ENTER_WINDOW
                    | EventMask::FOCUS_CHANGE
                    // Also the client window, so click-to-focus works on the
                    // content and a press on a client edge can start a resize.
                    | EventMask::BUTTON_PRESS,
            ),
        )?;

        let needs_frame = self.config.decorations.enabled
            && client.kind.is_framed()
            && client.decorated
            && !client.fullscreen;

        if needs_frame {
            self.create_frame(&mut client, scale)?;
        }

        let frame = client.frame.unwrap_or(client.window);

        self.x11.conn.change_window_attributes(
            frame,
            &ChangeWindowAttributesAux::new().event_mask(
                EventMask::SUBSTRUCTURE_REDIRECT
                    | EventMask::SUBSTRUCTURE_NOTIFY
                    | EventMask::EXPOSURE
                    | EventMask::BUTTON_PRESS
                    | EventMask::BUTTON_RELEASE
                    | EventMask::POINTER_MOTION
                    | EventMask::ENTER_WINDOW
                    | EventMask::LEAVE_WINDOW,
            ),
        )?;

        // Position the still-unmapped frame before it becomes visible, so a
        // new window never flashes at the client's (0,0) origin before smart
        // placement moves it.
        self.place_new(&mut client);

        // Reparent first, while the client is still unmapped: reparenting a
        // mapped window emits an UnmapNotify for it, which reads exactly like
        // the client withdrawing and would make the WM undo its own work.
        //
        // Reparent at the decoration offset, not at 0,0. The offset is applied
        // again later, but a client that never answers `_NET_WM_SYNC_REQUEST`
        // would otherwise sit at 0,0 and cover its own title bar; the Flash
        // Player About dialog is one.
        if let Some(frame) = client.frame {
            let metrics = self.metrics().scaled(scale);
            let (offset_x, offset_y) = metrics.client_offset();
            self.x11
                .conn
                .reparent_window(window, frame, offset_x, offset_y)?;
        }

        self.x11.conn.map_window(frame)?;
        self.x11.conn.map_window(window)?;

        self.set_frame_extents(&client)?;

        if let Err(err) = self.send_synthetic_configure(&client) {
            tracing::warn!(window = client.window, %err, "cannot send ConfigureNotify");
        }

        match self.set_wm_state(&client, 1) {
            Ok(()) => tracing::debug!(window = client.window, "WM_STATE written"),
            Err(err) => tracing::warn!(window = client.window, %err, "cannot write WM_STATE"),
        }

        let window_id = client.window;
        self.clients.push(client);

        self.arrange_current();
        if !existing {
            self.focus_window(window_id);
            self.start_window_pulse(window_id, false);
        }

        // Unconditional: a taskbar reads _NET_CLIENT_LIST, and a new window used
        // to skip this because the focus path ran instead.
        self.update_client_list();
        self.refresh_dock();

        self.x11.flush();
        Ok(())
    }

    fn create_frame(&mut self, client: &mut Client, scale: f64) -> Result<()> {
        let metrics = self.metrics().scaled(scale);
        let (width, height) = metrics.frame_size(client.width, client.height);

        let frame = self.x11.create_window(
            self.x11.root,
            self.x11.frame_depth(),
            self.x11.frame_visual(),
            client.x,
            client.y,
            width,
            height,
            &CreateWindowAux::new()
                .background_pixel(0)
                // Let the server keep the decoration contents when another
                // window covers them. Without this, dragging a window across a
                // second one produces an Expose storm that costs the WM a
                // full vector render and upload for every motion event.
                .backing_store(x11rb::protocol::xproto::BackingStore::ALWAYS),
        )?;

        client.frame = Some(frame);
        Ok(())
    }

    fn place_new(&mut self, client: &mut Client) {
        let kind = client.kind;

        if kind.is_above() {
            return;
        }

        let scale = client.decoration_scale;
        let metrics = self.metrics().scaled(scale);
        let (frame_width, frame_height) = metrics.frame_size(client.width, client.height);

        // Docks and desktops position themselves.
        if kind == Kind::Dock || kind == Kind::Desktop {
            let outer = client.outer();
            let _ = self.x11.conn.configure_window(
                outer,
                &ConfigureWindowAux::new()
                    .x(i32::from(client.x))
                    .y(i32::from(client.y))
                    .width(u32::from(frame_width))
                    .height(u32::from(frame_height)),
            );
            return;
        }

        // Toolkit defaults (and Wine/Electron launchers) frequently set an
        // initial position even when the user did not choose one. Respect only
        // an explicit USPosition, and still ignore its 0,0 default.
        let positioned = client.hints.user_position && (client.x != 0 || client.y != 0);
        if !positioned && self.workspaces[self.current_workspace].mode == LayoutMode::Stacking {
            let frame_rect = |existing: &Client| {
                let existing_metrics = self.metrics().scaled(existing.decoration_scale);
                let (width, height) = existing_metrics.frame_size(existing.width, existing.height);
                Rect {
                    x: existing.x,
                    y: existing.y,
                    width,
                    height,
                }
            };

            let parent_window = client.transient_for.or_else(|| {
                (client.kind == Kind::Dialog)
                    .then_some(self.focus)
                    .flatten()
            });
            let parent = parent_window
                .and_then(|window| self.clients.iter().find(|c| c.window == window))
                .filter(|parent| {
                    !parent.hidden
                        && parent.workspace == self.current_workspace
                        && parent.kind != Kind::Dock
                        && parent.kind != Kind::Desktop
                })
                .map(|parent| {
                    let rect = frame_rect(parent);
                    (rect, self.work_area_for(parent.x, parent.y))
                });

            let (work_area, center_x, center_y, avoid) = if let Some((parent, work_area)) = parent {
                // Dialogs and other transients belong to their parent, not to
                // an arbitrary free slot in the work area.
                let x =
                    i32::from(parent.x) + (i32::from(parent.width) - i32::from(frame_width)) / 2;
                let y =
                    i32::from(parent.y) + (i32::from(parent.height) - i32::from(frame_height)) / 2;
                (work_area, x, y, Vec::new())
            } else {
                let output_index = self.focused_output_index();
                let output = self.outputs.get(output_index);
                let (probe_x, probe_y) = output
                    .map(|output| {
                        (
                            output.x + (output.width / 2) as i16,
                            output.y + (output.height / 2) as i16,
                        )
                    })
                    .unwrap_or((0, 0));
                let work_area = self.work_area_for(probe_x, probe_y);
                let center_x = i32::from(work_area.x)
                    + (i32::from(work_area.width) - i32::from(frame_width)) / 2;
                let center_y = i32::from(work_area.y)
                    + ((i32::from(work_area.height) - i32::from(frame_height)) as f32 * 0.46)
                        as i32;
                let avoid = self
                    .clients
                    .iter()
                    .filter(|existing| {
                        existing.workspace == self.current_workspace
                            && !existing.hidden
                            && existing.kind != Kind::Dock
                            && existing.kind != Kind::Desktop
                    })
                    .map(|existing| (frame_rect(existing), self.focus == Some(existing.window)))
                    .collect();
                (work_area, center_x, center_y, avoid)
            };

            let gap = i32::from(self.config.general.outer_gap);
            let step = i32::from(self.config.layouts.stacking.cascade_step.max(1));
            let mut xs = vec![
                center_x,
                center_x + step,
                center_x - step,
                i32::from(work_area.x) + gap,
                work_area.right() - i32::from(frame_width) - gap,
            ];
            let mut ys = vec![
                center_y,
                center_y + step,
                center_y - step,
                i32::from(work_area.y) + gap,
                work_area.bottom() - i32::from(frame_height) - gap,
            ];
            for (existing, _) in &avoid {
                xs.push(i32::from(existing.x));
                xs.push(existing.right() + gap);
                xs.push(i32::from(existing.x) - i32::from(frame_width) - gap);
                ys.push(i32::from(existing.y));
                ys.push(existing.bottom() + gap);
                ys.push(i32::from(existing.y) - i32::from(frame_height) - gap);
            }

            let mut best_zero: Option<(Rect, i64)> = None;
            let mut best_fallback: Option<(Rect, i64, i64)> = None;
            for &x in &xs {
                for &y in &ys {
                    let candidate = clamp_placement(
                        Rect {
                            x: x.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
                            y: y.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
                            width: frame_width,
                            height: frame_height,
                        },
                        work_area,
                        gap,
                    );
                    let dx = i64::from(candidate.x) - i64::from(center_x);
                    let dy = i64::from(candidate.y) - i64::from(center_y);
                    let distance = dx * dx + dy * dy;
                    let mut score = 0i64;
                    for (existing, focused) in &avoid {
                        let overlap = overlap_area(candidate, *existing, gap);
                        if overlap > 0 {
                            score += overlap * if *focused { 3 } else { 1 };
                        }
                    }
                    if score == 0
                        && best_zero.is_none_or(|(_, best_distance)| distance < best_distance)
                    {
                        best_zero = Some((candidate, distance));
                    } else if score > 0
                        && best_fallback.is_none_or(|(_, best_score, best_distance)| {
                            score < best_score || (score == best_score && distance < best_distance)
                        })
                    {
                        best_fallback = Some((candidate, score, distance));
                    }
                }
            }

            if let Some((rect, _)) = best_zero
                .or_else(|| best_fallback.map(|(rect, score, distance)| (rect, score + distance)))
            {
                client.x = rect.x;
                client.y = rect.y;
            }
        }

        let outer = client.outer();
        let _ = self.x11.conn.configure_window(
            outer,
            &ConfigureWindowAux::new()
                .x(i32::from(client.x))
                .y(i32::from(client.y))
                .width(u32::from(frame_width))
                .height(u32::from(frame_height)),
        );
    }

    /// Publish how much decoration surrounds the client.
    ///
    /// The order is `left, right, top, bottom` and the units are **device
    /// pixels**, because that is the space the client window's own geometry is
    /// in. A toolkit converts them with its own scale factor, which is how GTK
    /// reads them: it takes `XGetGeometry` for the client, subtracts and adds
    /// these numbers, and divides the result by the surface scale.
    ///
    /// Getting the order wrong is silent: a toolkit puts its shadow and its
    /// popups in the wrong place and nothing errors.
    fn set_frame_extents(&self, client: &Client) -> Result<()> {
        let metrics = self.metrics().scaled(client.decoration_scale);
        let extents = [
            u32::from(metrics.side),         // left
            u32::from(metrics.side),         // right
            u32::from(metrics.title_height), // top
            u32::from(metrics.bottom),       // bottom
        ];

        self.x11
            .set_cardinals(client.window, self.x11.atoms.net_frame_extents, &extents)
    }

    /// Tell the client where it ended up, as ICCCM 4.1.5 requires.
    ///
    /// Reparenting means the client's stored coordinates are wrong, and a
    /// toolkit that never receives a synthetic ConfigureNotify can keep
    /// positioning itself against its old parent's origin.
    fn send_synthetic_configure(&self, client: &Client) -> Result<()> {
        let event = x11rb::protocol::xproto::ConfigureNotifyEvent {
            response_type: x11rb::protocol::xproto::CONFIGURE_NOTIFY_EVENT,
            sequence: 0,
            event: client.window,
            window: client.window,
            above_sibling: x11rb::NONE,
            x: client.x,
            y: client.y,
            width: client.width,
            height: client.height,
            border_width: 0,
            override_redirect: false,
        };

        // Fire and forget: the reply carries no information the WM acts on, and
        // waiting for it put a round trip in the middle of every managed
        // window.
        self.x11.conn.send_event(
            false,
            client.window,
            x11rb::protocol::xproto::EventMask::STRUCTURE_NOTIFY,
            event,
        )?;

        Ok(())
    }

    /// ICCCM 4.1.3.1: `WM_STATE` is a 32-bit property of type `WM_STATE`
    /// holding **two** values: the state, and the window that should be
    /// iconified in its place (zero for none).
    ///
    /// One value is not a shorter form of this: a client reading the second
    /// would read past the end of the property.
    fn set_wm_state(&self, client: &Client, state: u32) -> Result<()> {
        self.x11.set_property32_typed(
            client.window,
            self.x11.atoms.wm_state,
            self.x11.atoms.wm_state,
            &[state, 0],
        )
    }

    fn start_window_pulse(&mut self, window: Window, maximize: bool) {
        self.window_pulses.retain(|pulse| pulse.window != window);
        let Some(index) = self
            .clients
            .iter()
            .position(|client| client.window == window)
        else {
            return;
        };
        // A CSD window has no frame border to draw the pulse into. Ring the
        // client rectangle with a short-lived overlay instead.
        if self.clients[index].frame.is_none() {
            let client = &self.clients[index];
            let (x, y, width, height, scale) = (
                client.x,
                client.y,
                client.width,
                client.height,
                client.decoration_scale,
            );
            self.spawn_ring(
                window,
                x,
                y,
                width,
                height,
                scale,
                if maximize {
                    GhostKind::Maximize
                } else {
                    GhostKind::Open
                },
            );
            return;
        }
        self.window_pulses.push(WindowPulse {
            window,
            started: Instant::now(),
            duration: if maximize {
                crate::theme::Animations::ring_duration(&self.theme.animations.maximize)
            } else {
                crate::theme::Animations::ring_duration(&self.theme.animations.open)
            },
            maximize,
        });
        self.redraw_decoration(window);
        self.x11.flush();
    }

    fn start_focus_pulse(&mut self, window: Window) {
        if !self.clients.iter().any(|client| client.window == window) {
            return;
        }
        self.window_pulses.retain(|pulse| pulse.window != window);
        self.window_pulses.push(WindowPulse {
            window,
            started: Instant::now(),
            duration: crate::theme::Animations::ring_duration(&self.theme.animations.focus),
            maximize: false,
        });
        self.redraw_decoration(window);
        self.x11.flush();
    }

    /// Ask a client to close, but let the frame pulse finish first. Clients
    /// that disappear on their own still vanish immediately; this only shapes
    /// the WM-initiated close path.
    pub fn request_close(&mut self, window: Window) {
        if !self.clients.iter().any(|client| client.window == window) {
            let _ = self.x11.ask_close(window);
            return;
        }
        if !self.closing.insert(window) {
            return;
        }
        let _ = self.x11.ask_close(window);
        self.x11.flush();
    }

    fn spawn_close_ghost(&mut self, client: &Client) {
        let scale = client.decoration_scale;
        let metrics = self.metrics().scaled(scale);
        // A framed window is ringed around its frame. CSD clients (Electron,
        // GTK4) have no frame at all, but they still deserve the close
        // animation: ring the client rectangle itself.
        let (width, height) = if client.frame.is_some() {
            metrics.frame_size(client.width, client.height)
        } else {
            (client.width, client.height)
        };
        self.spawn_ring(
            client.window,
            client.x,
            client.y,
            width,
            height,
            scale,
            GhostKind::Close,
        );
    }

    /// An accent ring over a window that has no frame to draw into. CSD
    /// windows use this for the open and maximize pulses as well as the close
    /// ghost.
    #[allow(clippy::too_many_arguments)]
    fn spawn_ring(
        &mut self,
        target: Window,
        x: i16,
        y: i16,
        width: u16,
        height: u16,
        scale: f64,
        kind: GhostKind,
    ) {
        if width == 0 || height == 0 {
            return;
        }
        let output = self.output_index_at(
            i32::from(x) + i32::from(width) / 2,
            i32::from(y) + i32::from(height) / 2,
        );
        let radius = self.theme.radius_frame(scale);
        let animations = self.theme.animations;
        let ring = match kind {
            GhostKind::Close => animations.close,
            GhostKind::Open => animations.open,
            GhostKind::Maximize => animations.maximize,
        };
        let (base_thickness, max_inset, duration, name) = (
            (ring.thickness * scale).round().max(1.0) as u16,
            (ring.inset * scale).round() as u16,
            crate::theme::Animations::ring_duration(&ring),
            match kind {
                GhostKind::Close => "maverick close ghost",
                GhostKind::Open => "maverick open pulse",
                GhostKind::Maximize => "maverick maximize pulse",
            },
        );
        // Maximise arrives as one EWMH message per axis. The first may start a
        // pulse around the vertically maximised rectangle before the second
        // has resized the other axis; drop the older ring for the same window
        // so only one animation is visible.
        let mut stale = Vec::new();
        self.ghosts.retain(|ghost| {
            if ghost.target == target {
                stale.push(ghost.window);
                false
            } else {
                true
            }
        });
        for window in stale {
            let _ = self.x11.conn.destroy_window(window);
        }
        let accent = self.theme.accent;
        let pixel = (u32::from(accent.r) << 16) | (u32::from(accent.g) << 8) | u32::from(accent.b);
        let window = match self.x11.create_window(
            self.x11.root,
            self.x11.frame_depth(),
            self.x11.frame_visual(),
            x,
            y,
            width,
            height,
            &CreateWindowAux::new()
                .background_pixel(pixel)
                .override_redirect(1),
        ) {
            Ok(window) => window,
            Err(err) => {
                tracing::warn!(%err, "cannot create close ghost");
                return;
            }
        };
        let initial_inset = if kind == GhostKind::Maximize {
            max_inset
        } else {
            0
        };
        if let Err(err) = maverick_ui::shape::squircle_ring(
            &self.x11.conn,
            window,
            width,
            height,
            radius,
            initial_inset,
            base_thickness,
            self.theme.roundness(),
        ) {
            tracing::warn!(%err, "cannot shape close ghost");
            let _ = self.x11.conn.destroy_window(window);
            return;
        }
        let _ = maverick_ui::shape::ignore_input(&self.x11.conn, window);
        let _ = self
            .x11
            .set_string(window, self.x11.atoms.net_wm_name, name);
        let _ = self.x11.conn.map_window(window);
        self.ghosts.push(Ghost {
            window,
            target,
            started: Instant::now(),
            duration,
            base_thickness,
            max_inset,
            width,
            height,
            radius,
            kind,
            output,
        });
        let _ = self.x11.conn.flush();
    }

    fn update_ghosts(&mut self, due: &[bool]) {
        if self.ghosts.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut keep = Vec::with_capacity(self.ghosts.len());
        for ghost in std::mem::take(&mut self.ghosts) {
            let progress = (now.duration_since(ghost.started).as_secs_f32()
                / ghost.duration.as_secs_f32())
            .clamp(0.0, 1.0);
            if progress >= 1.0 {
                let _ = self.x11.conn.destroy_window(ghost.window);
                continue;
            }
            if !due.get(ghost.output).copied().unwrap_or(true) {
                keep.push(ghost);
                continue;
            }
            let (inset, thickness) = match ghost.kind {
                GhostKind::Close => (
                    (f32::from(ghost.max_inset) * progress).round() as u16,
                    (f32::from(ghost.base_thickness) * (1.0 - progress))
                        .round()
                        .max(1.0) as u16,
                ),
                GhostKind::Open => (
                    0,
                    (f32::from(ghost.base_thickness) * (1.0 - progress))
                        .round()
                        .max(1.0) as u16,
                ),
                GhostKind::Maximize => (
                    (f32::from(ghost.max_inset) * (1.0 - progress)).round() as u16,
                    ghost.base_thickness,
                ),
            };
            if let Err(err) = maverick_ui::shape::squircle_ring(
                &self.x11.conn,
                ghost.window,
                ghost.width,
                ghost.height,
                ghost.radius,
                inset,
                thickness,
                self.theme.roundness(),
            ) {
                tracing::warn!(%err, "cannot update close ghost");
                let _ = self.x11.conn.destroy_window(ghost.window);
                continue;
            }
            let _ = self
                .x11
                .conn
                .clear_area(false, ghost.window, 0, 0, ghost.width, ghost.height);
            keep.push(ghost);
        }
        self.ghosts = keep;
        let _ = self.x11.conn.flush();
    }

    fn unmanage(&mut self, window: Window, destroyed: bool) {
        let Some(index) = self
            .clients
            .iter()
            .position(|client| client.window == window)
        else {
            return;
        };

        let client = self.clients.remove(index);
        self.window_pulses.retain(|pulse| pulse.window != window);
        let closing = self.closing.remove(&window);

        if closing || destroyed {
            self.spawn_close_ghost(&client);
        }

        if let Some(mut state) = self.sync.remove(&window) {
            state.destroy(&self.x11);
        }

        let _ = self
            .x11
            .conn
            .change_save_set(x11rb::protocol::xproto::SetMode::DELETE, window);

        if let Some(frame) = client.frame {
            let _ = self
                .x11
                .conn
                .reparent_window(window, self.x11.root, client.x, client.y);
            let _ = self.x11.conn.destroy_window(frame);
        }

        if self.focus == Some(window) {
            self.focus = None;
            self.focus_next();
        }

        self.arrange_current();
        self.update_client_list();
        self.refresh_dock();
        self.x11.flush();
    }

    // ------------------------------------------------------------------ focus

    pub fn focus_window(&mut self, window: Window) {
        if let Some(client) = self.clients.iter().find(|client| client.window == window) {
            if client.hidden {
                return;
            }
        } else {
            return;
        }

        let previous = self.focus;
        self.focus = Some(window);
        tracing::debug!(window, previous = ?previous, "focus");

        for client in &mut self.clients {
            client.focused = client.window == window;
        }

        let _ =
            self.x11
                .conn
                .set_input_focus(InputFocus::POINTER_ROOT, window, x11rb::CURRENT_TIME);

        if self.config.general.raise_on_focus {
            self.raise(window);
        }

        if let Some(previous) = previous {
            self.redraw_decoration(previous);
        }
        if previous != Some(window) {
            self.start_focus_pulse(window);
        } else {
            self.redraw_decoration(window);
        }

        let _ = self
            .x11
            .set_cardinals(self.x11.root, self.x11.atoms.net_active_window, &[window]);

        if let Err(err) = self.redraw_bar() {
            tracing::warn!(%err, "cannot redraw the bar");
        }
        self.refresh_dock();

        self.x11.flush();
    }

    fn focus_next(&mut self) {
        let candidate = self
            .clients
            .iter()
            .filter(|client| client.workspace == self.current_workspace && !client.hidden)
            .filter(|client| client.kind != Kind::Dock)
            .max_by_key(|client| client.stack)
            .map(|client| client.window);

        if let Some(window) = candidate {
            self.focus_window(window);
        } else {
            let _ = self.x11.conn.set_input_focus(
                InputFocus::POINTER_ROOT,
                self.x11.root,
                x11rb::CURRENT_TIME,
            );
            let _ = self
                .x11
                .set_cardinals(self.x11.root, self.x11.atoms.net_active_window, &[0]);
        }
    }

    fn focus_direction(&mut self, direction: Direction) {
        let Some(current) = self
            .focus
            .and_then(|window| self.clients.iter().find(|client| client.window == window))
            .map(|client| (i32::from(client.x), i32::from(client.y), client.window))
        else {
            self.focus_next();
            return;
        };

        let (cx, cy, _) = current;

        let best = self
            .clients
            .iter()
            .filter(|client| client.window != current.2)
            .filter(|client| client.workspace == self.current_workspace && !client.hidden)
            .filter(|client| client.kind != Kind::Dock)
            .filter_map(|client| {
                let (x, y) = (i32::from(client.x), i32::from(client.y));
                let (dx, dy) = (x - cx, y - cy);

                let valid = match direction {
                    Direction::Left => dx < 0,
                    Direction::Right => dx > 0,
                    Direction::Up => dy < 0,
                    Direction::Down => dy > 0,
                };
                if !valid {
                    return None;
                }

                let distance = dx.abs() + dy.abs();
                Some((distance, client.window))
            })
            .min_by_key(|(distance, _)| *distance)
            .map(|(_, window)| window);

        if let Some(window) = best {
            self.focus_window(window);
        }
    }

    // ----------------------------------------------------------------- stacking

    fn raise(&mut self, window: Window) {
        // Read before the client borrow: `next_stack` needs the whole WM.
        let stack = self.next_stack();

        let Some(client) = self
            .clients
            .iter_mut()
            .find(|client| client.window == window)
        else {
            return;
        };
        client.stack = stack;
        let outer = client.outer();
        tracing::debug!(window, outer, "raise");

        let _ = self.x11.conn.configure_window(
            outer,
            &ConfigureWindowAux::new().stack_mode(x11rb::protocol::xproto::StackMode::ABOVE),
        );

        self.restack_above();
        self.update_client_list();
    }

    /// Pinned clients stay above ordinary focus raises.
    fn restack_above(&mut self) {
        let mut windows: Vec<(u64, Window)> = self
            .clients
            .iter()
            .filter(|client| (client.above || client.fullscreen) && !client.hidden)
            .filter(|client| client.kind != Kind::Dock)
            .map(|client| (client.stack, client.outer()))
            .collect();
        windows.sort_by_key(|(stack, _)| *stack);

        for (_, window) in windows {
            let _ = self.x11.conn.configure_window(
                window,
                &ConfigureWindowAux::new().stack_mode(x11rb::protocol::xproto::StackMode::ABOVE),
            );
        }
    }

    fn next_stack(&mut self) -> u64 {
        self.stack_counter += 1;
        self.stack_counter
    }

    // ------------------------------------------------------------------ layout

    fn metrics(&self) -> DecorMetrics {
        DecorMetrics::from_config(&self.config.decorations)
    }

    /// Topmost managed client whose frame contains a root point.
    fn client_at(&self, x: i16, y: i16) -> Option<usize> {
        self.clients
            .iter()
            .enumerate()
            .filter(|(_, client)| !client.hidden)
            .filter(|(_, client)| client.kind != Kind::Dock && client.kind != Kind::Desktop)
            .filter_map(|(index, client)| {
                let metrics = self.metrics().scaled(client.decoration_scale);
                let (width, height) = metrics.frame_size(client.width, client.height);
                let left = i32::from(client.x);
                let top = i32::from(client.y);
                let right = left + i32::from(width);
                let bottom = top + i32::from(height);
                (i32::from(x) >= left
                    && i32::from(x) < right
                    && i32::from(y) >= top
                    && i32::from(y) < bottom)
                    .then_some((index, client.stack))
            })
            .max_by_key(|(_, stack)| *stack)
            .map(|(index, _)| index)
    }

    /// Work area of the output a point falls on, minus reserved struts.
    fn work_area_for(&self, x: i16, y: i16) -> Rect {
        let output_index = self
            .outputs
            .iter()
            .position(|output| output.contains(i32::from(x), i32::from(y)))
            .or_else(|| self.outputs.iter().position(|output| output.primary))
            .unwrap_or(0);

        let Some(output) = self.outputs.get(output_index) else {
            return Rect {
                x: 0,
                y: 0,
                width: self.x11.width,
                height: self.x11.height,
            };
        };

        // Own surfaces first, for *this* output: the bar and dock are not
        // clients, so their reservation is in no `_NET_WM_STRUT_PARTIAL` we
        // manage, and each output has its own.
        let (bar_left, bar_right, bar_top, bar_bottom) = self
            .bars
            .iter()
            .find(|bar| bar.output_index() == output_index)
            .map_or((0, 0, 0, 0), |bar| {
                (
                    bar.reserved_left(),
                    bar.reserved_right(),
                    bar.reserved_top(),
                    bar.reserved_bottom(),
                )
            });

        let top = self.struts.top + u32::from(bar_top);
        let bottom = self.struts.bottom
            + u32::from(self.dock_reserved_bottom(output_index))
            + u32::from(bar_bottom);
        let left = self.struts.left
            + u32::from(self.dock_reserved_left(output_index))
            + u32::from(bar_left);
        let right = self.struts.right
            + u32::from(self.dock_reserved_right(output_index))
            + u32::from(bar_right);

        Rect {
            x: output.x + left as i16,
            y: output.y + top as i16,
            width: output.width.saturating_sub((left + right) as u16),
            height: output.height.saturating_sub((top + bottom) as u16),
        }
    }

    /// Match the number of bars and docks to the number of outputs.
    ///
    /// A monitor that appears gets its own surfaces; one that disappears takes
    /// its surfaces with it. Existing ones keep their identity, so a bar is not
    /// torn down and rebuilt when a third monitor is plugged in.
    fn reshape_bars_and_docks(&mut self) {
        let count = self.outputs.len();

        if self.config.bar.enabled {
            while self.bars.len() > count {
                if let Some(mut bar) = self.bars.pop() {
                    bar.destroy(&self.x11);
                }
            }
            while self.bars.len() < count {
                let index = self.bars.len();
                match Bar::new(self, index) {
                    Ok(bar) => self.bars.push(bar),
                    Err(err) => {
                        tracing::warn!(%err, index, "cannot create a bar for this output");
                        break;
                    }
                }
            }
        }

        if self.config.dock.enabled {
            while self.docks.len() > count {
                if let Some(mut dock) = self.docks.pop() {
                    dock.destroy(&self.x11);
                }
            }
            while self.docks.len() < count {
                let index = self.docks.len();
                match Dock::new(self, index) {
                    Ok(dock) => self.docks.push(dock),
                    Err(err) => {
                        tracing::warn!(%err, index, "cannot create a dock for this output");
                        break;
                    }
                }
            }
        }

        let mut bars = std::mem::take(&mut self.bars);
        for bar in &mut bars {
            if let Err(err) = bar.on_outputs_changed(self) {
                tracing::warn!(%err, "cannot resize the bar");
            }
        }
        self.bars = bars;

        let mut docks = std::mem::take(&mut self.docks);
        for dock in &mut docks {
            if let Err(err) = dock.on_outputs_changed(self) {
                tracing::warn!(%err, "cannot resize the dock");
            }
        }
        self.docks = docks;
    }

    /// Output the focused window is on, else the primary one.
    /// Output containing a root point, falling back to the primary output.
    fn output_index_at(&self, x: i32, y: i32) -> usize {
        self.outputs
            .iter()
            .position(|output| output.contains(x, y))
            .or_else(|| self.outputs.iter().position(|output| output.primary))
            .unwrap_or(0)
    }

    /// Output a client is centred on. Used for resize pacing and for the
    /// window-owned animations (pulses, close ghosts, click flashes).
    fn client_output_index(&self, window: Window) -> Option<usize> {
        let client = self.clients.iter().find(|client| client.window == window)?;
        Some(self.output_index_at(
            i32::from(client.x) + i32::from(client.width) / 2,
            i32::from(client.y) + i32::from(client.height) / 2,
        ))
    }

    fn frame_interval_for_output(&self, output: usize) -> Duration {
        if let Some(interval) = self.frame_override {
            return interval;
        }
        self.outputs
            .get(output)
            .map_or(Duration::from_micros(16_666), |output| {
                output.frame_interval()
            })
    }

    /// Outputs with something animating right now. Only those outputs need a
    /// frame deadline; an idle 60 Hz monitor does not slow down a 144 Hz one.
    fn animation_outputs(&self) -> Vec<usize> {
        let mut outputs = Vec::new();
        outputs.extend(
            self.bars
                .iter()
                .filter(|bar| bar.animation_active())
                .map(|bar| bar.output_index()),
        );
        outputs.extend(
            self.docks
                .iter()
                .filter(|dock| dock.animation_active())
                .map(|dock| dock.output_index()),
        );
        if let Some((window, _, _)) = self.decor_flash
            && let Some(output) = self.client_output_index(window)
        {
            outputs.push(output);
        }
        outputs.extend(
            self.window_pulses
                .iter()
                .filter_map(|pulse| self.client_output_index(pulse.window)),
        );
        outputs.extend(self.ghosts.iter().map(|ghost| ghost.output));
        outputs.sort_unstable();
        outputs.dedup();
        outputs
    }

    fn focused_output_index(&self) -> usize {
        if let Some(window) = self.focus
            && let Some(client) = self.clients.iter().find(|client| client.window == window)
            && let Some(index) = self.outputs.iter().position(|output| {
                output.contains(
                    i32::from(client.x) + i32::from(client.width) / 2,
                    i32::from(client.y) + i32::from(client.height) / 2,
                )
            })
        {
            return index;
        }

        self.outputs
            .iter()
            .position(|output| output.primary)
            .unwrap_or(0)
    }

    /// Thickness the dock on `output_index` reserves at the bottom.
    fn dock_reserved_bottom(&self, output_index: usize) -> u16 {
        self.docks
            .iter()
            .find(|dock| dock.output_index() == output_index)
            .map_or(0, Dock::reserved_bottom)
    }

    /// Thickness the dock on `output_index` reserves at the left edge.
    fn dock_reserved_left(&self, output_index: usize) -> u16 {
        self.docks
            .iter()
            .find(|dock| dock.output_index() == output_index)
            .map_or(0, Dock::reserved_left)
    }

    /// Thickness the dock on `output_index` reserves at the right edge.
    fn dock_reserved_right(&self, output_index: usize) -> u16 {
        self.docks
            .iter()
            .find(|dock| dock.output_index() == output_index)
            .map_or(0, Dock::reserved_right)
    }

    fn work_area(&self) -> Rect {
        self.work_area_for(0, 0)
    }

    fn arrange_current(&mut self) {
        let mode = self.workspaces[self.current_workspace].mode;
        let work_area = self.work_area_for(0, 0);

        let visible: Vec<&Client> = self
            .clients
            .iter()
            .filter(|client| client.workspace == self.current_workspace && !client.hidden)
            .filter(|client| client.kind != Kind::Dock && client.kind != Kind::Desktop)
            .collect();

        let placements = layout::arrange(&self.config, mode, work_area, &visible);

        for placement in placements {
            self.apply_placement(placement);
        }

        self.update_work_area().ok();
    }

    fn apply_placement(&mut self, placement: Placement) {
        let Some(index) = self
            .clients
            .iter()
            .position(|client| client.window == placement.window)
        else {
            return;
        };

        let scale = self.clients[index].decoration_scale;
        // A CSD client has no frame: adding the decoration metrics to its
        // requested size made every restore grow by a title bar and pushed it
        // against the top of the work area.
        let metrics = if self.clients[index].frame.is_some() {
            self.metrics().scaled(scale)
        } else {
            DecorMetrics {
                title_height: 0,
                side: 0,
                bottom: 0,
                radius: 0,
            }
        };
        let fullscreen = self.clients[index].fullscreen;
        let maximized_horz = self.clients[index].maximized_horz;
        let maximized_vert = self.clients[index].maximized_vert;
        // Fullscreen puts the client over the whole frame, including the title
        // strip, so nothing but the application is visible.
        let (offset_x, offset_y) = if fullscreen {
            (0, 0)
        } else {
            metrics.client_offset()
        };

        // Fullscreen takes the whole output; maximized takes the work area, so
        // the bar and any panel stay visible. An axis that is maximised while
        // the other is not only expands that axis. The rectangle is the frame:
        // the client inside it is smaller by the decoration metrics, otherwise
        // the frame would grow past the work area by its title bar.
        let mut rect = if fullscreen {
            self.full_output_rect(self.clients[index].x, self.clients[index].y)
        } else {
            placement.rect
        };

        if !fullscreen && (maximized_horz || maximized_vert) {
            let area = self.work_area_for(self.clients[index].x, self.clients[index].y);
            if maximized_horz {
                rect.x = area.x;
                rect.width = area.width;
            }
            if maximized_vert {
                rect.y = area.y;
                rect.height = area.height;
            }
        }

        // Per axis: a maximised/fullscreen axis has the work-area rectangle as
        // the frame, while the other axis keeps the client size the placement
        // carried. Converting the whole rect at once shrank the non-maximised
        // axis by its decoration every time one EWMH axis arrived alone.
        let frame_axis = fullscreen || maximized_horz;
        let vert_axis = fullscreen || maximized_vert;

        let mut width = if fullscreen {
            rect.width
        } else if maximized_horz {
            rect.width
                .saturating_sub(metrics.side.saturating_mul(2))
                .max(1)
        } else {
            rect.width
        };
        let mut height = if fullscreen {
            rect.height
        } else if maximized_vert {
            rect.height
                .saturating_sub(metrics.title_height.saturating_add(metrics.bottom))
                .max(1)
        } else {
            rect.height
        };

        if !fullscreen && !maximized_horz && !maximized_vert {
            (width, height) = {
                let hints = self.clients[index].hints;
                let (w, h) = hints.apply(u32::from(width), u32::from(height));
                (w as u16, h as u16)
            };
        }

        let frame_width = if frame_axis {
            rect.width
        } else {
            width.saturating_add(metrics.side.saturating_mul(2))
        };
        let frame_height = if vert_axis {
            rect.height
        } else {
            height
                .saturating_add(metrics.title_height)
                .saturating_add(metrics.bottom)
        };

        // The placement rect is a frame position; clamp the axes the window is
        // allowed to move on so it cannot hang below the dock by the height of
        // its own decoration.
        let area = self.work_area_for(rect.x, rect.y);
        if !frame_axis {
            let max_x = area.right() - i32::from(frame_width);
            rect.x =
                i32::from(rect.x).clamp(i32::from(area.x), max_x.max(i32::from(area.x))) as i16;
        }
        if !vert_axis {
            let max_y = area.bottom() - i32::from(frame_height);
            rect.y =
                i32::from(rect.y).clamp(i32::from(area.y), max_y.max(i32::from(area.y))) as i16;
        }

        // Most of a layout pass is windows that did not move. Configuring and
        // re-rasterising their decorations for an unchanged rect was the bulk
        // of a maximise when several windows were open.
        let client = &self.clients[index];
        if !self.placement_dirty.remove(&placement.window)
            && client.x == rect.x
            && client.y == rect.y
            && client.width == width
            && client.height == height
        {
            return;
        }

        let outer = self.clients[index].outer();
        let client = self.clients[index].window;

        // The frame is positioned now even when the client answers asynchronously;
        // without this, a client with a sync counter kept the old x/y in the WM's
        // model and a later restore saved the wrong place.
        self.clients[index].x = rect.x;
        self.clients[index].y = rect.y;

        // Ask the client to finish drawing before the resize lands. The frame is
        // moved first so the client's own configure arrives at the new position,
        // then the client is told the size it should reach, then the resize is
        // applied when it answers. Whether the window has a counter was recorded
        // when it was managed, so this does not cost a round trip per placement.
        let supports_sync = self.clients[index].syncs;

        // Maximise/fullscreen is a discrete command, not a live resize: waiting
        // for the client's sync counter here lets a slow client hold the window
        // at its old size for the whole fallback. Apply the geometry at once;
        // interactive resize and ordinary layout still use the handshake.
        let supports_sync = supports_sync && !fullscreen && !maximized_horz && !maximized_vert;

        if supports_sync {
            let state = self.sync.entry(client).or_default();
            let requested = crate::sync::Geometry {
                x: offset_x,
                y: offset_y,
                width,
                height,
            };

            // A burst of geometry changes (maximise arrives as one message per
            // axis) must not queue a new sync request while one is already
            // outstanding. Keep only the latest geometry and let the current
            // alarm deliver it.
            if state.waiting {
                state.pending = Some(requested);
                let _ = self.x11.conn.configure_window(
                    outer,
                    &ConfigureWindowAux::new()
                        .x(i32::from(rect.x))
                        .y(i32::from(rect.y))
                        .width(u32::from(frame_width))
                        .height(u32::from(frame_height)),
                );
                return;
            }

            if state.request(&self.x11, client, requested) {
                let _ = self.x11.conn.configure_window(
                    outer,
                    &ConfigureWindowAux::new()
                        .x(i32::from(rect.x))
                        .y(i32::from(rect.y))
                        .width(u32::from(frame_width))
                        .height(u32::from(frame_height)),
                );
                return;
            }
        }

        let _ = self.x11.conn.configure_window(
            outer,
            &ConfigureWindowAux::new()
                .x(i32::from(rect.x))
                .y(i32::from(rect.y))
                .width(u32::from(frame_width))
                .height(u32::from(frame_height)),
        );

        if self.clients[index].frame.is_some() {
            let _ = self.x11.conn.configure_window(
                client,
                &ConfigureWindowAux::new()
                    .x(i32::from(offset_x))
                    .y(i32::from(offset_y))
                    .width(u32::from(width))
                    .height(u32::from(height)),
            );
        }

        self.clients[index].x = rect.x;
        self.clients[index].y = rect.y;
        self.clients[index].width = width;
        self.clients[index].height = height;

        self.redraw_decoration(placement.window);
    }

    fn full_output_rect(&self, x: i16, y: i16) -> Rect {
        let output = self
            .outputs
            .iter()
            .find(|output| output.contains(i32::from(x), i32::from(y)))
            .or_else(|| self.outputs.iter().find(|output| output.primary))
            .or_else(|| self.outputs.first());

        match output {
            Some(output) => Rect {
                x: output.x,
                y: output.y,
                width: output.width,
                height: output.height,
            },
            None => Rect {
                x: 0,
                y: 0,
                width: self.x11.width,
                height: self.x11.height,
            },
        }
    }

    /// A dock click: focus a window, or minimize it when it is already focused.
    fn focus_or_minimize(&mut self, window: Window) {
        let hidden = self
            .clients
            .iter()
            .any(|client| client.window == window && client.hidden);

        if hidden {
            self.restore_window(window);
        } else if self.focus == Some(window) {
            self.minimize_window(window);
        } else {
            self.focus_window(window);
        }

        self.refresh_dock();
        self.x11.flush();
    }

    /// Iconify a window: ICCCM IconicState, unmap its frame, and move focus on.
    fn minimize_window(&mut self, window: Window) {
        let Some(index) = self
            .clients
            .iter()
            .position(|client| client.window == window)
        else {
            return;
        };

        // IconicState is the ICCCM way to iconify; the same path a taskbar
        // uses, and the one that is not gated on focus.
        let _ =
            self.x11
                .send_client_message(window, self.x11.atoms.wm_change_state, [3, 0, 0, 0, 0]);

        self.set_visibility(index, true);

        if self.focus == Some(window) {
            self.focus = None;
            self.focus_next();
        }

        self.arrange_current();
        self.refresh_dock();
        self.x11.flush();
    }

    /// Map an iconified window again and give it focus.
    fn restore_window(&mut self, window: Window) {
        let Some(index) = self
            .clients
            .iter()
            .position(|client| client.window == window)
        else {
            return;
        };

        self.set_visibility(index, false);
        self.arrange_current();
        self.focus_window(window);
        self.refresh_dock();
        self.x11.flush();
    }

    /// Apply visibility to one client and keep `WM_STATE` and
    /// `_NET_WM_STATE_HIDDEN` in step with it.
    fn set_visibility(&mut self, index: usize, hidden: bool) {
        self.clients[index].hidden = hidden;
        let outer = self.clients[index].outer();

        if hidden {
            let _ = self.x11.conn.unmap_window(outer);
        } else {
            let _ = self.x11.conn.map_window(outer);
        }

        let state = if hidden { 3 } else { 1 };
        let _ = self.set_wm_state(&self.clients[index], state);
        self.write_net_wm_state(index);
    }

    /// Publish the EWMH state atoms a client currently has.
    fn write_net_wm_state(&self, index: usize) {
        let Some(client) = self.clients.get(index) else {
            return;
        };

        let atoms = self.x11.atoms;
        let mut states = Vec::new();
        if client.fullscreen {
            states.push(atoms.net_wm_state_fullscreen);
        }
        if client.maximized_horz {
            states.push(atoms.net_wm_state_maximized_horz);
        }
        if client.maximized_vert {
            states.push(atoms.net_wm_state_maximized_vert);
        }
        if client.above {
            states.push(atoms.net_wm_state_above);
        }
        if client.hidden {
            states.push(atoms.net_wm_state_hidden);
        }

        let _ = self.x11.set_property32_typed(
            client.window,
            atoms.net_wm_state,
            AtomEnum::ATOM.into(),
            &states,
        );
    }

    /// Toggle the far-left pin: keep this window above ordinary windows.
    fn toggle_always_on_top(&mut self, window: Window) {
        let Some(index) = self
            .clients
            .iter()
            .position(|client| client.window == window)
        else {
            return;
        };

        let above = !self.clients[index].above;
        self.clients[index].above = above;
        self.write_net_wm_state(index);

        if above {
            self.raise(window);
        }
        self.redraw_decoration(window);
        self.x11.flush();
    }

    /// A title-bar click on the maximise button: toggle both axes together.
    fn toggle_maximize(&mut self, window: Window) {
        let Some(index) = self
            .clients
            .iter()
            .position(|client| client.window == window)
        else {
            return;
        };

        let horz = !self.clients[index].maximized_horz;
        let vert = !self.clients[index].maximized_vert;
        self.set_maximized(index, horz, vert);
    }

    /// Set the maximised axes on one client, saving or restoring its geometry.
    fn set_maximized(&mut self, index: usize, horz: bool, vert: bool) {
        let was_maximized =
            self.clients[index].maximized_horz || self.clients[index].maximized_vert;
        let is_maximized = horz || vert;

        if is_maximized && !was_maximized {
            let client = &self.clients[index];
            self.clients[index].maximize_restore =
                Some((client.x, client.y, client.width, client.height));
        } else if !is_maximized {
            if let Some((x, y, width, height)) = self.clients[index].maximize_restore.take() {
                let window = self.clients[index].window;
                let client = &mut self.clients[index];
                client.x = x;
                client.y = y;
                client.width = width;
                client.height = height;
                self.placement_dirty.insert(window);
            }
        }

        self.clients[index].maximized_horz = horz;
        self.clients[index].maximized_vert = vert;
        self.write_net_wm_state(index);
        let window = self.clients[index].window;
        self.deferred_pulses.retain(|(target, _)| *target != window);
        self.deferred_pulses.push((window, is_maximized));

        self.arrange_pending = true;
        self.x11.flush();
    }

    /// Whether a desktop id is already pinned, comparing through the same
    /// resolver the dock uses so a config entry written as a name or executable
    /// still matches its desktop id.
    pub fn is_pinned(&self, id: &str) -> bool {
        self.config.dock.pinned.iter().any(|query| {
            crate::config::DockEntry::resolve(query)
                .id
                .eq_ignore_ascii_case(id)
        })
    }

    /// Pin or unpin a desktop id, persist it, and rebuild the dock.
    pub fn set_pinned(&mut self, id: &str, pinned: bool) -> Result<()> {
        if pinned {
            if !self.is_pinned(id) {
                self.config.dock.pinned.push(id.to_string());
            }
        } else {
            self.config.dock.pinned.retain(|query| {
                !crate::config::DockEntry::resolve(query)
                    .id
                    .eq_ignore_ascii_case(id)
            });
        }

        self.config.save_dock_pins()?;
        self.refresh_dock();
        self.x11.flush();
        Ok(())
    }

    /// Recompute what the dock shows and repaint it.
    /// Recompute and repaint every dock.
    fn refresh_dock(&mut self) {
        let mut docks = std::mem::take(&mut self.docks);
        let before: u16 = docks.iter().map(Dock::reserved_total).sum();

        for dock in &mut docks {
            dock.rebuild(&self.config.dock, self);
            if let Err(err) = dock.paint(self) {
                tracing::warn!(%err, "cannot paint the dock");
            }
        }

        let after: u16 = docks.iter().map(Dock::reserved_total).sum();
        self.docks = docks;

        if before != after {
            // An empty dock is hidden and reserves nothing; when the first
            // window or pin appears, windows have to move above it again.
            if let Err(err) = self.update_work_area() {
                tracing::warn!(%err, "cannot update the work area after a dock change");
            }
            self.arrange_current();
        }

        if self.config.dock_integrated()
            && let Err(err) = self.redraw_bar()
        {
            tracing::warn!(%err, "cannot redraw the integrated dock");
        }
    }

    /// Repaint every bar.
    fn redraw_bar(&mut self) -> Result<()> {
        let mut bars = std::mem::take(&mut self.bars);
        let mut failure = None;

        for bar in &mut bars {
            if let Err(err) = bar.paint(self) {
                failure = Some(err);
            }
        }

        self.bars = bars;
        match failure {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    fn redraw_decoration(&mut self, window: Window) {
        self.decor_activity = Instant::now();
        let focus = self.focus == Some(window);

        let Some(index) = self
            .clients
            .iter()
            .position(|client| client.window == window)
        else {
            return;
        };
        let Some(frame) = self.clients[index].frame else {
            return;
        };

        let scale = self.clients[index].decoration_scale;
        let metrics = self.metrics().scaled(scale);
        let (width, height) =
            metrics.frame_size(self.clients[index].width, self.clients[index].height);

        let show_title = self.config.decorations.show_title;
        let frame_metrics = self.theme.metrics.frame;
        let font_size = (self.config.bar.font_size * frame_metrics.title_font_scale as f32)
            .max(frame_metrics.title_min_font_size as f32);
        let flash = self
            .decor_flash
            .filter(|(target, _, _)| *target == window)
            .map(|(_, point, started)| {
                (
                    point.0,
                    point.1,
                    (started.elapsed().as_secs_f32() / Duration::from_millis(360).as_secs_f32())
                        .clamp(0.0, 1.0),
                )
            });
        let hover = self
            .decor_hover
            .filter(|(target, _)| *target == window)
            .map(|(_, button)| button);
        let pulse = self
            .window_pulses
            .iter()
            .find(|pulse| pulse.window == window)
            .map(|pulse| decor::Pulse {
                progress: (pulse.started.elapsed().as_secs_f32() / pulse.duration.as_secs_f32())
                    .clamp(0.0, 1.0),
                maximize: pulse.maximize,
            });

        // The cache is mutated while the title and stacking bit are read;
        // those are disjoint fields, so an animation frame does not clone the
        // whole `Client` the way it used to.
        let client = &mut self.clients[index];
        let spec = decor::FrameSpec {
            metrics,
            title: &client.title,
            above: client.above,
            cache: &mut client.decor,
            frame,
            width,
            height,
            focused: focus,
            buttons: &self.config.decorations.buttons,
            show_title,
            font_size,
            scale,
            flash,
            hover,
            pulse,
        };

        if let Err(err) = decor::draw_frame(&self.x11, &mut self.theme, &self.text, spec) {
            tracing::warn!(%err, "cannot draw decoration");
        }
    }

    /// Keep scrollbar motion and the release inside the launcher even when the
    /// pointer leaves the menu. Without this, the menu stops seeing the drag on
    /// release and can fall through to whatever is underneath.
    pub fn grab_menu_pointer(&self, window: Window) -> bool {
        self.x11
            .conn
            .grab_pointer(
                false,
                window,
                EventMask::POINTER_MOTION | EventMask::BUTTON_RELEASE,
                x11rb::protocol::xproto::GrabMode::ASYNC,
                x11rb::protocol::xproto::GrabMode::ASYNC,
                x11rb::NONE,
                x11rb::NONE,
                x11rb::CURRENT_TIME,
            )
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .is_some_and(|reply| reply.status == x11rb::protocol::xproto::GrabStatus::SUCCESS)
    }

    fn update_decor_hover(&mut self, frame: Window, x: i16, y: i16) {
        let Some(client) = self
            .clients
            .iter()
            .find(|client| client.frame == Some(frame))
        else {
            return;
        };
        let window = client.window;
        let metrics = self.metrics().scaled(client.decoration_scale);
        let (width, _) = metrics.frame_size(client.width, client.height);
        let button = decor::button_at(
            metrics,
            &self.config.decorations.buttons,
            width,
            i32::from(x),
            i32::from(y),
        );
        let next = button.map(|button| (window, button));

        if next != self.decor_hover {
            self.decor_hover = next;
            self.redraw_decoration(window);
            self.x11.flush();
        }
    }

    /// Recompute `_NET_WORKAREA` and move the bar when the work area changes.
    fn update_work_area(&mut self) -> Result<()> {
        let area = self.work_area();
        let count = self.config.general.workspaces.max(1) as usize;

        let mut values = Vec::with_capacity(count * 4);
        for _ in 0..count {
            values.extend_from_slice(&[
                u32::from(area.x.max(0) as u16),
                u32::from(area.y.max(0) as u16),
                u32::from(area.width),
                u32::from(area.height),
            ]);
        }

        self.x11
            .set_cardinals(self.x11.root, self.x11.atoms.net_workarea, &values)?;
        Ok(())
    }

    fn update_client_list(&mut self) {
        let mut ordered: Vec<&Client> = self.clients.iter().collect();
        ordered.sort_by_key(|client| client.stack);

        let ids: Vec<u32> = ordered.iter().map(|client| client.window).collect();
        let _ = self
            .x11
            .set_cardinals(self.x11.root, self.x11.atoms.net_client_list, &ids);
        let _ =
            self.x11
                .set_cardinals(self.x11.root, self.x11.atoms.net_client_list_stacking, &ids);
    }

    // ------------------------------------------------------------------ struts

    /// Read `_NET_WM_STRUT_PARTIAL` from every dock and reserve it, so tiled
    /// windows and maximized windows do not go under the bar or a panel.
    fn update_struts(&mut self) {
        let mut struts = Struts::default();

        for client in &self.clients {
            let Some(values) = self
                .x11
                .get_cardinals(client.window, self.x11.atoms.net_wm_strut_partial)
            else {
                if let Some(values) = self
                    .x11
                    .get_cardinals(client.window, self.x11.atoms.net_wm_strut)
                {
                    if values.len() >= 4 {
                        struts.left = struts.left.max(values[0]);
                        struts.right = struts.right.max(values[1]);
                        struts.top = struts.top.max(values[2]);
                        struts.bottom = struts.bottom.max(values[3]);
                    }
                }
                continue;
            };

            if values.len() >= 12 {
                struts.left = struts.left.max(values[0]);
                struts.right = struts.right.max(values[1]);
                struts.top = struts.top.max(values[2]);
                struts.bottom = struts.bottom.max(values[3]);
            }
        }

        if self.struts != struts {
            self.struts = struts;
            self.arrange_current();
        }
    }

    // ------------------------------------------------------------------ events

    fn handle_event(&mut self, event: x11rb::protocol::Event) -> Result<()> {
        use x11rb::protocol::Event;

        match event {
            Event::MapRequest(event) => {
                tracing::debug!(window = event.window, "map request");
                self.manage(event.window, false)?;
            }
            Event::ConfigureRequest(event) => {
                if self
                    .drag
                    .as_ref()
                    .is_some_and(|drag| drag.window == event.window)
                {
                    return Ok(());
                }

                let mask = u16::from(event.value_mask);
                let wants_x = mask & u16::from(ConfigWindow::X) != 0;
                let wants_y = mask & u16::from(ConfigWindow::Y) != 0;
                let wants_width = mask & u16::from(ConfigWindow::WIDTH) != 0;
                let wants_height = mask & u16::from(ConfigWindow::HEIGHT) != 0;

                let client = self.clients.iter().find(|c| c.window == event.window);

                let mut aux = ConfigureWindowAux::new();

                match client {
                    Some(client)
                        if client.fullscreen
                            || (client.maximized_horz && client.maximized_vert) =>
                    {
                        // Ignore geometry requests while fullscreen or
                        // maximized; the layout owns the size.
                    }
                    Some(client) if client.frame.is_some() => {
                        // The client is inside a frame: its position is the
                        // decoration offset, never the root coordinates in the
                        // request. Applying those root coordinates verbatim put
                        // clients like Flash Player at 0,0 inside the frame,
                        // covering their own title bar.
                        let metrics = self.metrics().scaled(client.decoration_scale);
                        let (offset_x, offset_y) = metrics.client_offset();
                        aux = aux.x(i32::from(offset_x)).y(i32::from(offset_y));

                        // A client that asks for a size larger than the work
                        // area produces a window that cannot be used or even
                        // seen; a HiDPI-aware application multiplying an old
                        // saved size by 2.5 is enough to do it. Clamp the
                        // request instead of honouring it.
                        let area = self.work_area_for(client.x, client.y);
                        let max_width = area
                            .width
                            .saturating_sub(metrics.side.saturating_mul(2))
                            .max(1);
                        let max_height = area
                            .height
                            .saturating_sub(metrics.title_height.saturating_add(metrics.bottom))
                            .max(1);

                        if wants_width {
                            aux = aux.width(u32::from(event.width.min(max_width)));
                        }
                        if wants_height {
                            aux = aux.height(u32::from(event.height.min(max_height)));
                        }
                    }
                    _ => {
                        let area = client
                            .map(|client| self.work_area_for(client.x, client.y))
                            .unwrap_or_else(|| self.work_area());
                        let width = if wants_width {
                            event.width.min(area.width.max(1))
                        } else {
                            client.map_or(area.width, |client| client.width)
                        };
                        let height = if wants_height {
                            event.height.min(area.height.max(1))
                        } else {
                            client.map_or(area.height, |client| client.height)
                        };

                        if wants_x {
                            let max_x = area.right() - i32::from(width);
                            let x = i32::from(event.x)
                                .clamp(i32::from(area.x), max_x.max(i32::from(area.x)));
                            aux = aux.x(x);
                        }
                        if wants_y {
                            let max_y = area.bottom() - i32::from(height);
                            let y = i32::from(event.y)
                                .clamp(i32::from(area.y), max_y.max(i32::from(area.y)));
                            aux = aux.y(y);
                        }
                        if wants_width {
                            aux = aux.width(u32::from(width));
                        }
                        if wants_height {
                            aux = aux.height(u32::from(height));
                        }
                    }
                }

                let _ = self.x11.conn.configure_window(event.window, &aux);
            }
            Event::UnmapNotify(event) => {
                // Reparenting a mapped window emits UnmapNotify to the old
                // parent, so an event whose `event` field is not the window
                // itself is our own bookkeeping, not the client leaving. And a
                // synthetic event is the WM protocol, also not a withdrawal.
                //
                // Without both checks the WM unmanages every window it has just
                // adopted, which is exactly what the Xvfb session test caught.
                let synthetic = event.response_type & 0x80 != 0;
                let from_client = event.event == event.window;
                // A reparented client that withdraws itself (Wine hiding to
                // the tray, for example) unmaps into its frame, not into the
                // root. Treat that as the client leaving instead of leaving an
                // empty decorated frame behind.
                let from_frame = self.clients.iter().any(|client| {
                    client.window == event.window && client.frame == Some(event.event)
                });

                if !synthetic && (from_client || from_frame) {
                    self.unmanage(event.window, false);
                }
            }
            Event::DestroyNotify(event) => {
                // The client destroyed its window. This is what a CSD app does
                // when its own close button is clicked: no WM close request is
                // involved, but the close animation should still play.
                self.unmanage(event.window, true);
            }
            Event::XinputTouchBegin(event) => {
                self.touch_begin(event.deviceid, event.detail, event.root_x, event.root_y);
            }
            Event::XinputTouchUpdate(event) => {
                self.touch_update(event.deviceid, event.detail, event.root_x, event.root_y);
            }
            Event::XinputTouchEnd(event) => {
                self.touch_end(event.deviceid, event.detail);
            }
            Event::KeyPress(event) => {
                self.handle_key(event.detail, event.state.into(), event.time);
            }
            Event::ButtonPress(event) => {
                self.handle_button_press(event);
            }
            Event::ButtonRelease(event) => {
                // A panel slider drag ends on release, wherever the pointer is.
                if let Some(index) = self
                    .bars
                    .iter()
                    .position(|bar| bar.panel_window() == Some(event.event))
                {
                    let mut bar = self.bars.remove(index);
                    bar.panel_release();
                    self.bars.insert(index, bar);
                    self.x11.flush();
                    return Ok(());
                }

                if let Some(index) = self
                    .bars
                    .iter()
                    .position(|bar| bar.menu_window() == Some(event.event))
                {
                    let mut bar = self.bars.remove(index);
                    bar.menu_release(event.event);
                    self.bars.insert(index, bar);
                    let _ = self.x11.conn.ungrab_pointer(x11rb::CURRENT_TIME);
                    self.x11.flush();
                    return Ok(());
                }

                if let Some(drag) = self.drag.take() {
                    tracing::debug!(window = drag.window, "drag end");
                    self.last_drag_redraw = None;
                    let _ = self.x11.conn.ungrab_pointer(x11rb::CURRENT_TIME);
                    // The pointer may have moved again after the last applied
                    // frame, so use the release coordinates for the final
                    // geometry instead of leaving the client one step behind.
                    if let DragMode::Resize(edges) = drag.mode
                        && let Some(index) = self
                            .clients
                            .iter()
                            .position(|client| client.window == drag.window)
                    {
                        let dx = i32::from(event.root_x - drag.start_pointer.0);
                        let dy = i32::from(event.root_y - drag.start_pointer.1);
                        self.resize_drag(index, drag.start_geometry, edges, dx, dy, true);
                        self.last_drag_redraw = None;
                    }
                    // The press raised it, but focus-follows-mouse may have
                    // raised another window while the pointer was outside the
                    // frame; put the window the user was moving back on top.
                    self.focus_window(drag.window);
                    self.x11.flush();
                }
            }
            Event::MotionNotify(event) => {
                if self.drag.is_none()
                    && let Some(index) = self
                        .bars
                        .iter()
                        .position(|bar| bar.handles_popup_pointer(event.event))
                {
                    let mut bar = self.bars.remove(index);
                    let result =
                        bar.popup_pointer_motion(self, event.event, i32::from(event.event_y));
                    self.bars.insert(index, bar);
                    if let Err(err) = result {
                        tracing::warn!(%err, "popup hover failed");
                    }
                    self.x11.flush();
                    return Ok(());
                }

                if self.drag.is_none()
                    && let Some(index) = self
                        .bars
                        .iter()
                        .position(|bar| bar.handles_pointer(event.event))
                {
                    let mut bar = self.bars.remove(index);
                    let result = bar.pointer_motion(
                        self,
                        event.event,
                        i32::from(event.event_x),
                        i32::from(event.event_y),
                    );
                    self.bars.insert(index, bar);
                    if let Err(err) = result {
                        tracing::warn!(%err, "dock thumbnail hover failed");
                    }
                    self.x11.flush();
                    return Ok(());
                }

                if self.drag.is_none()
                    && let Some(index) = self
                        .docks
                        .iter()
                        .position(|dock| dock.contains(event.event))
                {
                    let mut dock = self.docks.remove(index);
                    let result = dock.pointer_motion(
                        self,
                        event.event,
                        i32::from(event.event_x),
                        i32::from(event.event_y),
                    );
                    self.docks.insert(index, dock);
                    if let Err(err) = result {
                        tracing::warn!(%err, "dock hover failed");
                    }
                    self.x11.flush();
                    return Ok(());
                }

                if self.drag.is_none()
                    && let Some(index) = self
                        .clients
                        .iter()
                        .position(|client| client.frame == Some(event.event))
                {
                    let frame = self.clients[index].frame.unwrap_or(event.event);
                    self.update_decor_hover(frame, event.event_x, event.event_y);
                    return Ok(());
                }

                // Pointer motion over the launcher moves the highlight. A drag
                // cannot be active at the same time as the launcher, because
                // opening it is a click on the bar.
                if let Some(index) = self
                    .bars
                    .iter()
                    .position(|bar| bar.menu_window() == Some(event.event))
                {
                    let mut bar = self.bars.remove(index);
                    let result = bar.menu_hover(
                        self,
                        event.event,
                        i32::from(event.event_x),
                        i32::from(event.event_y),
                    );
                    self.bars.insert(index, bar);

                    if let Err(err) = result {
                        tracing::warn!(%err, "launcher hover failed");
                    }
                    self.x11.flush();
                    return Ok(());
                }

                self.handle_motion(event);
            }
            Event::LeaveNotify(event) => {
                if self.decor_hover.as_ref().is_some_and(|(_, _)| {
                    self.clients
                        .iter()
                        .any(|client| client.frame == Some(event.event))
                }) {
                    self.decor_hover = None;
                    if let Some(client) = self
                        .clients
                        .iter()
                        .find(|client| client.frame == Some(event.event))
                    {
                        self.redraw_decoration(client.window);
                    }
                    self.x11.flush();
                    return Ok(());
                }

                if let Some(index) = self
                    .bars
                    .iter()
                    .position(|bar| bar.handles_pointer(event.event))
                {
                    let mut bar = self.bars.remove(index);
                    bar.pointer_leave(self, event.event, event.root_x, event.root_y);
                    self.bars.insert(index, bar);
                    self.x11.flush();
                    return Ok(());
                }

                if let Some(index) = self
                    .docks
                    .iter()
                    .position(|dock| dock.contains(event.event))
                {
                    let mut dock = self.docks.remove(index);
                    let result = dock.pointer_leave(self, event.event);
                    self.docks.insert(index, dock);
                    if let Err(err) = result {
                        tracing::warn!(%err, "dock leave failed");
                    }
                    self.x11.flush();
                    return Ok(());
                }

                if let Some(index) = self
                    .bars
                    .iter()
                    .position(|bar| bar.menu_window() == Some(event.event))
                {
                    let mut bar = self.bars.remove(index);
                    let result = bar.menu_leave(self, event.event);
                    self.bars.insert(index, bar);

                    if let Err(err) = result {
                        tracing::warn!(%err, "launcher leave failed");
                    }
                    self.x11.flush();
                    return Ok(());
                }
            }
            Event::EnterNotify(event) => {
                // Enter events caused by a pointer grab starting or ending are
                // not the user moving the mouse. When a drag ends with the
                // cursor over another window, the ungrab makes the server
                // report that window as entered; raising it then would put it
                // back over the window the user just moved.
                if event.mode != x11rb::protocol::xproto::NotifyMode::NORMAL {
                    return Ok(());
                }

                if self.drag.is_none()
                    && self
                        .clients
                        .iter()
                        .any(|client| client.frame == Some(event.event))
                {
                    self.update_decor_hover(event.event, event.event_x, event.event_y);
                }

                // A drag owns focus until the button is released; following the
                // pointer across the windows underneath would raise one of them
                // over the window being moved.
                if self.config.general.focus_follows_mouse && self.drag.is_none() {
                    if let Some(client) = self.clients.iter().find(|client| {
                        client.outer() == event.event || client.window == event.event
                    }) {
                        let window = client.window;
                        self.focus_window(window);
                    }
                }
            }
            Event::Expose(event) => {
                if let Some(index) = self.bars.iter().position(|bar| bar.contains(event.window)) {
                    let mut bar = self.bars.remove(index);
                    let result = bar.expose(self, event.window);
                    self.bars.insert(index, bar);

                    match result {
                        Ok(true) => return Ok(()),
                        Ok(false) => {}
                        Err(err) => return Err(err),
                    }
                }

                if let Some(index) = self
                    .docks
                    .iter()
                    .position(|dock| dock.contains(event.window))
                {
                    let mut dock = self.docks.remove(index);
                    let result = dock.expose(self, event.window);
                    self.docks.insert(index, dock);

                    match result {
                        Ok(true) => return Ok(()),
                        Ok(false) => {}
                        Err(err) => return Err(err),
                    }
                }

                if let Some(client) = self
                    .clients
                    .iter()
                    .find(|client| client.frame == Some(event.window))
                {
                    // While the user is resizing, the decoration is redrawn
                    // once on release; repainting it on every Expose is what
                    // made the drag lag behind the pointer.
                    if self
                        .drag
                        .as_ref()
                        .is_some_and(|drag| drag.window == client.window)
                    {
                        return Ok(());
                    }

                    let window = client.window;
                    self.redraw_decoration(window);
                }
            }
            Event::PropertyNotify(event) => {
                self.handle_property(event);
            }
            Event::ClientMessage(event) => {
                self.handle_client_message(event);
            }
            Event::SyncAlarmNotify(event) => {
                self.handle_sync_alarm(event.alarm);
            }
            Event::ShmCompletion(event) => {
                // The server has finished reading this segment: it may be
                // refilled without a round trip.
                self.x11.release_shm_segment(event.shmseg);
            }
            Event::MappingNotify(_) => {
                // Keyboard layout changed: the keycode for a keysym is no
                // longer what the bindings were grabbed with.
                self.grab_keys()?;
            }
            Event::RandrScreenChangeNotify(_) => {
                self.handle_randr();
            }
            Event::RandrNotify(event) => {
                // A brightness or colour property change is not a layout
                // change; only geometry, topology and the DPI property are.
                if self.x11.monitor_dpi.affects_layout(event) {
                    self.handle_randr();
                }
            }
            Event::ConfigureNotify(event) => {
                // A resize we initiated already configured the frame and the
                // client; the resulting ConfigureNotify must not feed back into
                // another redraw or size pass.
                if self
                    .drag
                    .as_ref()
                    .is_some_and(|drag| drag.window == event.window)
                {
                    return Ok(());
                }

                // Keep the frame the size the client says it is, for clients
                // that resize themselves.
                if let Some(index) = self
                    .clients
                    .iter()
                    .position(|client| client.window == event.window)
                {
                    if self.clients[index].frame.is_some() {
                        // Moving a frame also gives its child a ConfigureNotify
                        // with unchanged size. Redrawing the decoration for
                        // those would turn a drag into one rasterisation and
                        // full-frame upload per motion event.
                        if event.width == self.clients[index].width
                            && event.height == self.clients[index].height
                        {
                            return Ok(());
                        }

                        let scale = self.clients[index].decoration_scale;
                        let metrics = self.metrics().scaled(scale);
                        let (width, height) = metrics.frame_size(event.width, event.height);

                        if let Some(frame) = self.clients[index].frame {
                            let _ = self.x11.conn.configure_window(
                                frame,
                                &ConfigureWindowAux::new()
                                    .width(u32::from(width))
                                    .height(u32::from(height)),
                            );
                        }

                        self.clients[index].width = event.width;
                        self.clients[index].height = event.height;
                        self.redraw_decoration(event.window);
                    } else {
                        // A CSD client has no frame, so its own configure
                        // request is the only record of where it moved. Without
                        // this, maximizing saved the stale position and restore
                        // sent the window back there.
                        self.clients[index].x = event.x;
                        self.clients[index].y = event.y;
                        self.clients[index].width = event.width;
                        self.clients[index].height = event.height;
                    }
                }
            }
            _ => {}
        }

        Ok(())
    }

    /// The client finished drawing the frame it was asked for: apply the resize
    /// it was waiting on.
    fn handle_sync_alarm(&mut self, alarm: x11rb::protocol::sync::Alarm) {
        let Some(window) = self
            .sync
            .iter()
            .find(|(_, state)| state.matches(alarm))
            .map(|(window, _)| *window)
        else {
            return;
        };

        let Some(state) = self.sync.get_mut(&window) else {
            return;
        };
        let Some(geometry) = state.take_pending() else {
            return;
        };

        self.apply_sync_geometry(window, geometry);
    }

    /// Apply a resize that was waiting on `_NET_WM_SYNC_REQUEST`, either
    /// because the client answered or because it timed out.
    fn apply_sync_geometry(&mut self, window: Window, geometry: crate::sync::Geometry) {
        let Some(index) = self.clients.iter().position(|c| c.window == window) else {
            return;
        };

        if self.clients[index].frame.is_some() {
            let _ = self.x11.conn.configure_window(
                window,
                &ConfigureWindowAux::new()
                    .x(i32::from(geometry.x))
                    .y(i32::from(geometry.y))
                    .width(u32::from(geometry.width))
                    .height(u32::from(geometry.height)),
            );
        }

        self.clients[index].width = geometry.width;
        self.clients[index].height = geometry.height;

        self.redraw_decoration(window);
        self.x11.flush();
    }

    /// A client that never answers a sync request must not keep its old size
    /// forever. Flash Player publishes a sync counter but can ignore the request
    /// for seconds; waiting a full second, once per resize pass, is what made a
    /// maximise look stuck. A normally responsive client answers within a frame,
    /// so a short fallback is a tear at worst, never a frozen window.
    fn expire_sync(&mut self) {
        const TIMEOUT: std::time::Duration = std::time::Duration::from_millis(150);

        let expired: Vec<(Window, crate::sync::Geometry)> = self
            .sync
            .iter_mut()
            .filter_map(|(window, state)| {
                state
                    .take_expired(TIMEOUT)
                    .map(|geometry| (*window, geometry))
            })
            .collect();

        for (window, geometry) in expired {
            self.apply_sync_geometry(window, geometry);
        }
    }

    fn keycode_is(&self, keycode: Keycode, keysym: u32) -> bool {
        self.keymap.sym_to_code.get(&keysym).copied() == Some(keycode)
    }

    fn touch_begin(&mut self, device: u16, id: u32, x: i32, y: i32) {
        self.touch.points.insert((device, id), point_16_16(x, y));
        self.touch.max_points = self.touch.max_points.max(self.touch.points.len());
        self.touch.last = Some(touch_centroid(&self.touch.points));
        if self.touch.points.len() >= 3 && self.touch.start.is_none() {
            self.touch.start = self.touch.last;
        }
    }

    fn touch_update(&mut self, device: u16, id: u32, x: i32, y: i32) {
        self.touch.points.insert((device, id), point_16_16(x, y));
        self.touch.last = Some(touch_centroid(&self.touch.points));
        if self.touch.points.len() >= 3 && self.touch.start.is_none() {
            self.touch.start = self.touch.last;
        }
    }

    fn touch_end(&mut self, device: u16, id: u32) {
        self.touch.points.remove(&(device, id));
        if self.touch.points.len() >= 3 {
            return;
        }

        let start = self.touch.start.take();
        let end = self.touch.last.take();
        let max_points = std::mem::take(&mut self.touch.max_points);
        self.touch.points.clear();

        let (Some(start), Some(end)) = (start, end) else {
            return;
        };
        if max_points < 3 {
            return;
        }

        let dx = end.0 - start.0;
        let dy = end.1 - start.1;
        let threshold = 80.0;
        if dx.abs() > dy.abs() && dx.abs() > threshold {
            let count = self.workspaces.len();
            if count > 1 {
                let next = if dx < 0.0 {
                    (self.current_workspace + 1) % count
                } else {
                    (self.current_workspace + count - 1) % count
                };
                self.switch_workspace(next);
            }
        } else if dy < -threshold {
            self.toggle_launcher();
        }
    }

    fn toggle_launcher(&mut self) {
        let output_index = self.focused_output_index();
        let mut bars = std::mem::take(&mut self.bars);
        let mut failure = None;

        for bar in &mut bars {
            if bar.output_index() == output_index {
                bar.toggle_launcher(&self.x11, &self.config);
                if let Err(err) = bar.paint(self) {
                    failure = Some(err);
                }
            }
        }

        self.bars = bars;
        if let Some(err) = failure {
            tracing::warn!(%err, "cannot redraw the bar");
        }
    }

    fn handle_key(&mut self, keycode: Keycode, state: u16, _time: u32) {
        let mods = state & 0x00ff;

        // An open application menu owns the keyboard. The bar is an
        // override-redirect surface, so the WM routes keys to it directly.
        if self.bars.iter().any(Bar::popup_open) {
            let key = if self.keycode_is(keycode, 0xff52) {
                Some(crate::popup::PopupKey::Up)
            } else if self.keycode_is(keycode, 0xff54) {
                Some(crate::popup::PopupKey::Down)
            } else if self.keycode_is(keycode, 0xff51) {
                Some(crate::popup::PopupKey::Left)
            } else if self.keycode_is(keycode, 0xff53) {
                Some(crate::popup::PopupKey::Right)
            } else if self.keycode_is(keycode, 0xff0d) {
                Some(crate::popup::PopupKey::Enter)
            } else if self.keycode_is(keycode, 0xff1b) {
                Some(crate::popup::PopupKey::Escape)
            } else {
                self.x11
                    .char_for(&self.keymap, keycode, state & 1 != 0)
                    .map(crate::popup::PopupKey::Character)
            };

            if let Some(key) = key {
                let mut bars = std::mem::take(&mut self.bars);
                let mut consumed = false;
                for bar in &mut bars {
                    if bar.popup_open() {
                        consumed |= bar.handle_popup_input(self, key);
                    }
                }
                self.bars = bars;
                if consumed {
                    self.x11.flush();
                    return;
                }
            }
        }

        // Escape closes the application menu. The launcher already consumes it
        // through its own input handler, so this only runs when the cascade is
        // what is open.
        if keycode == 9
            && self
                .bars
                .iter()
                .any(|bar| bar.popup_open() || bar.calendar_open() || bar.panel_open())
        {
            let mut bars = std::mem::take(&mut self.bars);

            for bar in &mut bars {
                bar.close_popup(&self.x11);
            }

            let repaint = {
                let mut failure = None;
                for bar in &mut bars {
                    if let Err(err) = bar.paint(self) {
                        failure = Some(err);
                    }
                }
                failure
            };

            self.bars = bars;

            if let Some(err) = repaint {
                tracing::warn!(%err, "cannot redraw the bar");
            }

            self.x11.flush();
            return;
        }

        // An open launcher owns the keyboard: typing filters the list, Escape
        // closes, Return runs. The WM bindings are not consulted.
        if self.bars.iter().any(|bar| bar.launcher_open()) {
            let shifted = state & 1 != 0;
            let ch = self.x11.char_for(&self.keymap, keycode, shifted);

            let mut bars = std::mem::take(&mut self.bars);
            let mut consumed = false;
            let mut repaint = false;

            for bar in &mut bars {
                if bar.launcher_open() {
                    consumed |= bar.handle_menu_input(&self.x11, keycode, ch);
                    repaint = true;
                }
            }

            if repaint {
                let repaint_result = {
                    let mut failure = None;
                    for bar in &mut bars {
                        // A keystroke only ever changes the launcher's own
                        // surface; repainting the bar, the cascade and the
                        // calendar alongside it rebuilt a full bar raster for
                        // nothing.
                        if let Err(err) = bar.paint_launcher(self) {
                            failure = Some(err);
                        }
                    }
                    failure
                };
                self.bars = bars;
                if let Some(err) = repaint_result {
                    tracing::warn!(%err, "cannot redraw the bar");
                }
                if consumed {
                    self.x11.flush();
                    return;
                }
            } else {
                self.bars = bars;
            }
        }

        let action = self
            .bindings
            .iter()
            .find(|(code, binding_mods, _)| {
                *code == keycode && (mods & !u16::from(ModMask::LOCK)) == *binding_mods
            })
            .map(|(_, _, action)| action.clone());

        let Some(action) = action else { return };

        match action {
            Action::Spawn(command) => {
                crate::spawn::command(&command);
            }
            Action::Close => {
                if let Some(window) = self.focus {
                    self.request_close(window);
                }
            }
            Action::Launcher => self.toggle_launcher(),
            Action::ToggleLayout => {
                let workspace = &mut self.workspaces[self.current_workspace];
                workspace.mode = match workspace.mode {
                    LayoutMode::Stacking => LayoutMode::Tiling,
                    LayoutMode::Tiling => LayoutMode::Stacking,
                };
                self.arrange_current();
            }
            Action::SetLayout(mode) => {
                self.workspaces[self.current_workspace].mode = mode;
                self.arrange_current();
            }
            Action::Workspace(index) => {
                if index < self.workspaces.len() {
                    self.switch_workspace(index);
                }
            }
            Action::FocusDir(direction) => self.focus_direction(direction),
            Action::MoveDir(direction) => self.move_focused(direction),
            Action::ResizeDir(direction) => self.resize_focused(direction),
            Action::ToggleFullscreen => self.toggle_fullscreen(),
            Action::Reload => {
                if let Err(err) = self.reload() {
                    tracing::warn!(%err, "cannot reload the configuration");
                }
            }
            Action::Quit => {
                let _ = self.x11.conn.set_input_focus(
                    InputFocus::POINTER_ROOT,
                    self.x11.root,
                    x11rb::CURRENT_TIME,
                );
                let _ = self.x11.conn.flush();
                std::process::exit(0);
            }
        }

        self.x11.flush();
    }

    pub fn focus_workspace(&mut self, index: usize) {
        self.switch_workspace(index);
    }

    fn switch_workspace(&mut self, index: usize) {
        if index == self.current_workspace {
            return;
        }
        self.current_workspace = index;

        for client in &mut self.clients {
            let visible = client.workspace == index || client.kind == Kind::Dock;
            client.hidden = !visible;

            let outer = client.outer();
            let request = if visible {
                self.x11.conn.map_window(outer)
            } else {
                self.x11.conn.unmap_window(outer)
            };
            let _ = request;
        }

        let _ = self.x11.set_cardinals(
            self.x11.root,
            self.x11.atoms.net_current_desktop,
            &[index as u32],
        );

        self.arrange_current();
        self.focus_next();
        let _ = self.redraw_bar();
        self.apply_wallpaper();
        self.x11.flush();
    }

    fn toggle_fullscreen(&mut self) {
        let Some(window) = self.focus else { return };
        let Some(index) = self.clients.iter().position(|c| c.window == window) else {
            return;
        };

        let fullscreen = !self.clients[index].fullscreen;
        self.clients[index].fullscreen = fullscreen;

        let state = if fullscreen {
            self.clients[index].restore = Some((
                self.clients[index].x,
                self.clients[index].y,
                self.clients[index].width,
                self.clients[index].height,
            ));
            [1u32, self.x11.atoms.net_wm_state_fullscreen, 0, 1, 0]
        } else {
            if let Some((x, y, w, h)) = self.clients[index].restore.take() {
                self.clients[index].x = x;
                self.clients[index].y = y;
                self.clients[index].width = w;
                self.clients[index].height = h;
                let window = self.clients[index].window;
                self.placement_dirty.insert(window);
            }
            [0u32, self.x11.atoms.net_wm_state_fullscreen, 0, 1, 0]
        };

        let _ = self
            .x11
            .send_client_message(window, self.x11.atoms.net_wm_state, state);

        self.write_net_wm_state(index);
        self.arrange_current();
        if fullscreen {
            // A fullscreen frame must cover the bar and dock as well.
            self.raise(window);
        }
        self.x11.flush();
    }

    fn move_focused(&mut self, direction: Direction) {
        let Some(window) = self.focus else { return };
        let Some(index) = self.clients.iter().position(|c| c.window == window) else {
            return;
        };
        if !self.clients[index].tiles() {
            return;
        }

        // Swapping is a layout concern: rotate the window's position in the
        // client list, then re-arrange.
        let tileable: Vec<usize> = self
            .clients
            .iter()
            .enumerate()
            .filter(|(_, client)| {
                client.workspace == self.current_workspace && client.tiles() && !client.hidden
            })
            .map(|(index, _)| index)
            .collect();

        let Some(position) = tileable.iter().position(|&i| i == index) else {
            return;
        };

        let target = match direction {
            Direction::Left | Direction::Up => position.checked_sub(1),
            Direction::Right | Direction::Down => {
                if position + 1 < tileable.len() {
                    Some(position + 1)
                } else {
                    None
                }
            }
        };

        if let Some(target) = target {
            let other = tileable[target];
            self.clients.swap(index, other);
            self.arrange_current();
        }
    }

    /// Keyboard resize of the focused window, in stacking mode.
    fn resize_focused(&mut self, direction: Direction) {
        let Some(window) = self.focus else { return };
        let Some(index) = self.clients.iter().position(|c| c.window == window) else {
            return;
        };

        let client = &self.clients[index];
        if client.fullscreen || (client.maximized_horz && client.maximized_vert) {
            return;
        }

        let step = (24.0 * client.decoration_scale).round().max(1.0) as i32;
        let mut width = i32::from(client.width);
        let mut height = i32::from(client.height);

        match direction {
            Direction::Left => width -= step,
            Direction::Right => width += step,
            Direction::Up => height -= step,
            Direction::Down => height += step,
        }

        let hints = client.hints;
        let area = self.work_area_for(client.x, client.y);
        let metrics = self.metrics().scaled(client.decoration_scale);
        let min_width = hints.min_width.max(1) as i32;
        let min_height = hints.min_height.max(1) as i32;
        let max_width = (i32::from(area.width) - 2 * i32::from(metrics.side)).max(min_width);
        let max_height =
            (i32::from(area.height) - i32::from(metrics.title_height) - i32::from(metrics.bottom))
                .max(min_height);

        self.clients[index].width = width.clamp(min_width, max_width).max(1) as u16;
        self.clients[index].height = height.clamp(min_height, max_height).max(1) as u16;
        let window = self.clients[index].window;
        self.placement_dirty.insert(window);

        self.arrange_current();
        self.redraw_decoration(window);
        self.x11.flush();
    }

    fn handle_button_press(&mut self, event: x11rb::protocol::xproto::ButtonPressEvent) {
        // Modifier + right button is grabbed on the root, so it arrives here
        // even when the press landed on a client's child window. Resize from
        // the corner nearest the pointer.
        if event.event == self.x11.root && event.detail == 3 {
            let modifier = match self.config.general.mod_key {
                ModKey::Super => ModMask::M4,
                ModKey::Alt => ModMask::M1,
            };

            if u16::from(event.state) & u16::from(modifier) != 0 {
                if let Some(index) = self.client_at(event.root_x, event.root_y) {
                    let client = &self.clients[index];
                    let movable =
                        !(client.fullscreen || (client.maximized_horz && client.maximized_vert));
                    if movable {
                        let window = client.window;
                        let (start_x, start_y, width, height) =
                            (client.x, client.y, client.width, client.height);
                        let metrics = self.metrics().scaled(client.decoration_scale);
                        let (frame_width, frame_height) = metrics.frame_size(width, height);
                        let left = i32::from(event.root_x)
                            < i32::from(start_x) + i32::from(frame_width) / 2;
                        let top = i32::from(event.root_y)
                            < i32::from(start_y) + i32::from(frame_height) / 2;
                        let edges = ResizeEdges {
                            left,
                            right: !left,
                            top,
                            bottom: !top,
                        };

                        self.focus_window(window);
                        self.last_drag_redraw = None;
                        self.drag = Some(Drag {
                            window,
                            start_pointer: (event.root_x, event.root_y),
                            start_geometry: (start_x, start_y, width, height),
                            mode: DragMode::Resize(edges),
                            button: 3,
                        });
                        self.last_drag_redraw = None;
                        tracing::debug!(window, "modifier+right resize start");
                        self.x11.flush();
                    }
                }
            }
            return;
        }

        // A click on a bar or its launcher belongs to it, not to a client.
        let bar_index = self.bars.iter().position(|bar| bar.contains(event.event));

        let dock_index = self
            .docks
            .iter()
            .position(|dock| dock.contains(event.event));

        if let Some(dock_index) = dock_index {
            if event.detail == 3 {
                let output_index = self.docks[dock_index].output_index();
                let dock_position = self.docks[dock_index].position();
                let thumbnail_anchor =
                    self.docks[dock_index].outside_edge_anchor((event.root_x, event.root_y));
                if let Some((entry, pinned, windows)) = self.docks[dock_index]
                    .context_item(i32::from(event.event_x), i32::from(event.event_y))
                    && let Some(bar_index) = self
                        .bars
                        .iter()
                        .position(|bar| bar.output_index() == output_index)
                {
                    let mut bar = self.bars.remove(bar_index);
                    let result = bar.open_dock_context(
                        self,
                        entry,
                        pinned,
                        windows,
                        (event.root_x, event.root_y),
                        dock_position,
                        thumbnail_anchor,
                    );
                    self.bars.insert(bar_index, bar);
                    if let Err(err) = result {
                        tracing::warn!(%err, "cannot open the dock context menu");
                    }
                }
                self.x11.flush();
                return;
            }

            let click = self.docks[dock_index].click_window(
                &self.x11,
                event.event,
                i32::from(event.event_x),
                i32::from(event.event_y),
            );

            match click {
                Some(crate::dock::Click::Focus(window)) => self.focus_or_minimize(window),
                Some(crate::dock::Click::Spawn(command)) => {
                    crate::spawn::command(&command);
                }
                None => {}
            }

            self.x11.flush();
            return;
        }

        if let Some(bar_index) = bar_index {
            // Wheel clicks over the bar scroll the launcher when it is open.
            // If the launcher is closed, fall through so the same wheel event
            // can be delivered to a tray item instead.
            if event.detail == 4 || event.detail == 5 {
                let mut bar = self.bars.remove(bar_index);
                let result = bar.scroll(self, if event.detail == 4 { -3 } else { 3 });
                self.bars.insert(bar_index, bar);

                match result {
                    Ok(true) => {
                        self.x11.flush();
                        return;
                    }
                    Ok(false) => {}
                    Err(err) => {
                        tracing::warn!(%err, "launcher scroll failed");
                        return;
                    }
                }
            }

            // Buttons 1, 2 and 3 map onto the three SNI actions: activate,
            // secondary activate, and the item's own context menu. The wheel
            // maps onto the item's Scroll method.
            let button = match event.detail {
                2 => crate::tray::TrayClick::SecondaryActivate,
                3 => crate::tray::TrayClick::ContextMenu,
                4 => crate::tray::TrayClick::Scroll {
                    delta: -1,
                    horizontal: false,
                },
                5 => crate::tray::TrayClick::Scroll {
                    delta: 1,
                    horizontal: false,
                },
                _ => crate::tray::TrayClick::Activate,
            };

            let mut bar = self.bars.remove(bar_index);
            let result = bar.click(
                self,
                event.event,
                i32::from(event.event_x),
                i32::from(event.event_y),
                button,
            );
            self.bars.insert(bar_index, bar);

            if let Err(err) = result {
                tracing::warn!(%err, "bar click failed");
            }
            self.x11.flush();
            return;
        }

        // A click on a client, the desktop or anything else dismisses an open
        // menu or calendar: both are modal to the pointer by convention.
        if self.bars.iter().any(|bar| {
            bar.popup_open() || bar.calendar_open() || bar.thumbnails_open() || bar.panel_open()
        }) {
            let mut bars = std::mem::take(&mut self.bars);

            for bar in &mut bars {
                bar.close_popup(&self.x11);
            }

            let repaint = {
                let mut failure = None;
                for bar in &mut bars {
                    if let Err(err) = bar.paint(self) {
                        failure = Some(err);
                    }
                }
                failure
            };

            self.bars = bars;

            if let Some(err) = repaint {
                tracing::warn!(%err, "cannot redraw the bar");
            }
        }

        let found = self
            .clients
            .iter()
            .find(|client| client.frame == Some(event.event) || client.window == event.event)
            .map(|client| (client.window, client.frame == Some(event.event)));

        let Some((window, on_frame)) = found else {
            return;
        };
        let Some(index) = self
            .clients
            .iter()
            .position(|client| client.window == window)
        else {
            return;
        };

        let scale = self.clients[index].decoration_scale;
        let framed = self.clients[index].frame.is_some();
        let metrics = if framed {
            self.metrics().scaled(scale)
        } else {
            DecorMetrics {
                title_height: 0,
                side: 0,
                bottom: 0,
                radius: 0,
            }
        };

        if on_frame && event.detail == 1 && self.config.decorations.enabled {
            let (frame_width, _) =
                metrics.frame_size(self.clients[index].width, self.clients[index].height);
            let button = decor::button_at(
                metrics,
                &self.config.decorations.buttons,
                frame_width,
                i32::from(event.event_x),
                i32::from(event.event_y),
            );

            if let Some(button) = button {
                self.decor_flash = Some((
                    window,
                    (i32::from(event.event_x), i32::from(event.event_y)),
                    Instant::now(),
                ));
                self.focus_window(window);
                match button {
                    Button::Close => {
                        self.request_close(window);
                    }
                    Button::Minimize => self.minimize_window(window),
                    Button::Maximize => self.toggle_maximize(window),
                    Button::Pin => self.toggle_always_on_top(window),
                }
                self.x11.flush();
                return;
            }
        }

        self.focus_window(window);

        let movable = !(self.clients[index].fullscreen
            || (self.clients[index].maximized_horz && self.clients[index].maximized_vert));

        // Unframed/CSD clients cover their whole rectangle, so a press on the
        // outer few pixels is the only place the WM can offer a resize handle.
        // Without this, Electron `frame:false` and GTK4 windows had no WM edge
        // to grab and could not be resized at all.
        if event.detail == 1 && movable {
            let (frame_width, frame_height) =
                metrics.frame_size(self.clients[index].width, self.clients[index].height);
            let grip = if framed {
                (10.0 * scale).round().max(8.0) as i32
            } else {
                (7.0 * scale).round().max(5.0) as i32
            };
            let (offset_x, offset_y) = metrics.client_offset();
            let x = i32::from(event.event_x) + if on_frame { 0 } else { i32::from(offset_x) };
            let y = i32::from(event.event_y) + if on_frame { 0 } else { i32::from(offset_y) };
            let edges = ResizeEdges {
                left: x < grip,
                right: x >= i32::from(frame_width) - grip,
                top: y < grip,
                bottom: y >= i32::from(frame_height) - grip,
            };

            if edges.any() {
                let grab_window = self.clients[index].frame.unwrap_or(event.event);
                self.start_drag(
                    window,
                    grab_window,
                    (event.root_x, event.root_y),
                    DragMode::Resize(edges),
                    1,
                );
                return;
            }
        }

        // A click on the title bar of a framed window starts a move. A client
        // press above the client area cannot happen: the frame owns that part.
        if on_frame
            && event.detail == 1
            && movable
            && i32::from(event.event_y) < i32::from(metrics.title_height)
        {
            self.start_drag(
                window,
                event.event,
                (event.root_x, event.root_y),
                DragMode::Move,
                1,
            );
        }
    }

    /// Take the pointer grab and begin a move or resize.
    fn start_drag(
        &mut self,
        window: Window,
        grab_window: Window,
        start_pointer: (i16, i16),
        mode: DragMode,
        button: u8,
    ) -> bool {
        let cursor = match mode {
            DragMode::Move => self.cursors.move_,
            DragMode::Resize(edges) => {
                if (edges.left || edges.right) && (edges.top || edges.bottom) {
                    self.cursors.resize_diag
                } else if edges.left || edges.right {
                    self.cursors.resize_h
                } else {
                    self.cursors.resize_v
                }
            }
        };

        let grabbed = self
            .x11
            .conn
            .grab_pointer(
                false,
                grab_window,
                EventMask::POINTER_MOTION | EventMask::BUTTON_RELEASE | EventMask::BUTTON_PRESS,
                x11rb::protocol::xproto::GrabMode::ASYNC,
                x11rb::protocol::xproto::GrabMode::ASYNC,
                x11rb::NONE,
                cursor,
                x11rb::CURRENT_TIME,
            )
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .is_some_and(|reply| reply.status == x11rb::protocol::xproto::GrabStatus::SUCCESS);

        if !grabbed {
            tracing::warn!(window, "cannot grab the pointer for a drag");
            return false;
        }

        let Some(client) = self.clients.iter().find(|client| client.window == window) else {
            return false;
        };
        self.drag = Some(Drag {
            window,
            start_pointer,
            start_geometry: (client.x, client.y, client.width, client.height),
            mode,
            button,
        });
        self.last_drag_redraw = None;
        tracing::debug!(window, ?mode, "drag start");
        self.x11.flush();
        true
    }

    /// Start a move for a client that asked with `_NET_WM_MOVERESIZE`.
    ///
    /// CSD clients draw their own title bar, so the WM never sees a button
    /// press on a frame. They send the root coordinates of the press and the
    /// move direction instead; the WM takes the same pointer grab a frame
    /// title-bar drag would.
    fn begin_moveresize(
        &mut self,
        window: Window,
        x_root: i32,
        y_root: i32,
        direction: u32,
        button: u8,
    ) {
        let Some(index) = self
            .clients
            .iter()
            .position(|client| client.window == window)
        else {
            return;
        };

        let (outer, fullscreen_or_maximized) = {
            let client = &self.clients[index];
            (
                client.outer(),
                client.fullscreen || (client.maximized_horz && client.maximized_vert),
            )
        };
        if fullscreen_or_maximized {
            return;
        }

        let mode = if direction == 8 {
            DragMode::Move
        } else if let Some(edges) = ResizeEdges::from_direction(direction) {
            DragMode::Resize(edges)
        } else {
            return;
        };

        self.focus_window(window);
        self.start_drag(window, outer, (x_root as i16, y_root as i16), mode, button);
    }

    /// Apply one resize step from a pointer drag.
    fn resize_drag(
        &mut self,
        index: usize,
        start_geometry: (i16, i16, u16, u16),
        edges: ResizeEdges,
        dx: i32,
        dy: i32,
        force: bool,
    ) {
        let window = self.clients[index].window;
        let framed = self.clients[index].frame.is_some();
        let scale = self.clients[index].decoration_scale;
        let hints = self.clients[index].hints;
        let metrics = if framed {
            self.metrics().scaled(scale)
        } else {
            DecorMetrics {
                title_height: 0,
                side: 0,
                bottom: 0,
                radius: 0,
            }
        };

        let (start_x, start_y, start_width, start_height) = start_geometry;
        let frame_width = i32::from(start_width) + 2 * i32::from(metrics.side);
        let frame_height =
            i32::from(start_height) + i32::from(metrics.title_height) + i32::from(metrics.bottom);

        let mut left = i32::from(start_x);
        let mut top = i32::from(start_y);
        let mut right = left + frame_width;
        let mut bottom = top + frame_height;

        if edges.left {
            left += dx;
        }
        if edges.right {
            right += dx;
        }
        if edges.top {
            top += dy;
        }
        if edges.bottom {
            bottom += dy;
        }

        let min_client_width = (hints.min_width.max(1).min(i32::MAX as u32)) as i32;
        let min_client_height = (hints.min_height.max(1).min(i32::MAX as u32)) as i32;
        let min_frame_width = min_client_width + 2 * i32::from(metrics.side);
        let min_frame_height =
            min_client_height + i32::from(metrics.title_height) + i32::from(metrics.bottom);

        let area = self.work_area_for(start_x, start_y);
        let max_frame_width = i32::from(area.width).max(min_frame_width);
        let max_frame_height = i32::from(area.height).max(min_frame_height);

        if right - left < min_frame_width {
            if edges.left {
                left = right - min_frame_width;
            } else {
                right = left + min_frame_width;
            }
        }
        if bottom - top < min_frame_height {
            if edges.top {
                top = bottom - min_frame_height;
            } else {
                bottom = top + min_frame_height;
            }
        }
        if right - left > max_frame_width {
            if edges.left {
                left = right - max_frame_width;
            } else {
                right = left + max_frame_width;
            }
        }
        if bottom - top > max_frame_height {
            if edges.top {
                top = bottom - max_frame_height;
            } else {
                bottom = top + max_frame_height;
            }
        }

        // Keep the frame itself inside the work area as well as limiting its
        // size, so resizing an edge cannot push the window under the bar.
        left = left.max(i32::from(area.x));
        top = top.max(i32::from(area.y));
        right = right.min(area.right());
        bottom = bottom.min(area.bottom());

        let frame_width = right - left;
        let frame_height = bottom - top;
        let client_width = (frame_width - 2 * i32::from(metrics.side)).max(1) as u16;
        let client_height =
            (frame_height - i32::from(metrics.title_height) - i32::from(metrics.bottom)).max(1)
                as u16;
        let (offset_x, offset_y) = metrics.client_offset();

        // A pointer clamped at the work-area edge keeps producing motion with
        // the same target geometry. Re-sending both Configure requests and a
        // full title upload for those is pure noise.
        let client = &self.clients[index];
        if client.x == left as i16
            && client.y == top as i16
            && client.width == client_width
            && client.height == client_height
        {
            return;
        }

        let now = Instant::now();
        let interval =
            self.frame_interval_for_output(self.client_output_index(window).unwrap_or(0));
        if !force
            && self
                .last_drag_redraw
                .is_some_and(|last| now.duration_since(last) < interval)
        {
            return;
        }

        // Move the frame and the client together. Configuring the frame on
        // every event while the client lagged at 60 Hz let the border run
        // ahead of the content and exposed the frame background during a fast
        // drag. One cadence keeps the two rectangles identical on screen.
        let outer = self.clients[index].outer();
        let _ = self.x11.conn.configure_window(
            outer,
            &ConfigureWindowAux::new()
                .x(left)
                .y(top)
                .width(frame_width as u32)
                .height(frame_height as u32),
        );

        if framed {
            let _ = self.x11.conn.configure_window(
                window,
                &ConfigureWindowAux::new()
                    .x(i32::from(offset_x))
                    .y(i32::from(offset_y))
                    .width(u32::from(client_width))
                    .height(u32::from(client_height)),
            );
        }

        self.clients[index].x = left as i16;
        self.clients[index].y = top as i16;
        self.clients[index].width = client_width;
        self.clients[index].height = client_height;

        // Frame, client and title strip move in one step at up to 120 Hz. The
        // release forces the final step, so the last motion can never be left
        // inside the throttle window.
        self.redraw_decoration(window);
        self.last_drag_redraw = Some(now);

        self.x11.flush();
    }

    fn handle_motion(&mut self, event: x11rb::protocol::xproto::MotionNotifyEvent) {
        let Some(drag) = self.drag.as_ref() else {
            return;
        };

        // A lost ButtonRelease must not leave the window following the pointer
        // forever: the motion event carries the current button state.
        let button_mask = 1u16 << (7 + u16::from(drag.button));
        if u16::from(event.state) & button_mask == 0 {
            let drag = self.drag.take().expect("drag exists");
            self.last_drag_redraw = None;
            let _ = self.x11.conn.ungrab_pointer(x11rb::CURRENT_TIME);
            self.focus_window(drag.window);
            self.x11.flush();
            return;
        }

        let dx = event.root_x - drag.start_pointer.0;
        let dy = event.root_y - drag.start_pointer.1;

        let (start_x, start_y, _, _) = drag.start_geometry;
        let window = drag.window;
        let mode = drag.mode;

        let Some(index) = self.clients.iter().position(|c| c.window == window) else {
            return;
        };

        match mode {
            DragMode::Move => {
                // Keep the whole frame inside the work area: dragging a window
                // must not let it slip under the bar or the dock.
                let client = &self.clients[index];
                let metrics = self.metrics().scaled(client.decoration_scale);
                let (frame_width, frame_height) = metrics.frame_size(client.width, client.height);
                let area = self.work_area_for(start_x, start_y);
                let max_x = area.right() - i32::from(frame_width);
                let max_y = area.bottom() - i32::from(frame_height);
                let x = (i32::from(start_x) + i32::from(dx))
                    .clamp(i32::from(area.x), max_x.max(i32::from(area.x)));
                let y = (i32::from(start_y) + i32::from(dy))
                    .clamp(i32::from(area.y), max_y.max(i32::from(area.y)));

                self.clients[index].x = x as i16;
                self.clients[index].y = y as i16;

                let outer = self.clients[index].outer();
                let _ = self
                    .x11
                    .conn
                    .configure_window(outer, &ConfigureWindowAux::new().x(x).y(y));
            }
            DragMode::Resize(edges) => {
                self.resize_drag(
                    index,
                    drag.start_geometry,
                    edges,
                    i32::from(dx),
                    i32::from(dy),
                    false,
                );
            }
        }

        self.x11.flush();
    }

    fn handle_property(&mut self, event: x11rb::protocol::xproto::PropertyNotifyEvent) {
        let atoms = self.x11.atoms;

        if [
            atoms.gtk_unique_bus_name,
            atoms.gtk_application_object_path,
            atoms.gtk_menubar_object_path,
            atoms.gtk_app_menu_object_path,
        ]
        .contains(&event.atom)
        {
            if self.focus == Some(event.window) {
                let mut bars = std::mem::take(&mut self.bars);
                let mut changed = false;
                for bar in &mut bars {
                    changed |= bar.appmenu_properties_changed(self, event.window);
                }
                self.bars = bars;

                if changed && let Err(err) = self.redraw_bar() {
                    tracing::warn!(%err, "cannot redraw the bar after an app menu change");
                }
            }
            self.x11.flush();
            return;
        }

        if event.atom == atoms.net_wm_window_type
            || event.atom == atoms.net_wm_name
            || event.atom == u32::from(AtomEnum::WM_NAME)
        {
            if let Some(index) = self
                .clients
                .iter()
                .position(|client| client.window == event.window)
            {
                let refreshed = Client::new(&self.x11, event.window);
                self.clients[index].title = refreshed.title;
                self.clients[index].kind = refreshed.kind;
                self.redraw_decoration(event.window);
            }
        } else if event.atom == atoms.net_wm_strut_partial || event.atom == atoms.net_wm_strut {
            self.update_struts();
        } else if event.atom == atoms.net_wm_state {
            // A client asked for a state change through the property instead of
            // a ClientMessage; treat it the same way.
            if let Some(states) = self.x11.get_cardinals(event.window, atoms.net_wm_state) {
                if states.contains(&atoms.net_wm_state_fullscreen) {
                    if let Some(index) = self.clients.iter().position(|c| c.window == event.window)
                    {
                        if !self.clients[index].fullscreen {
                            let window = self.clients[index].window;
                            self.focus_window(window);
                            self.toggle_fullscreen();
                        }
                    }
                }
            }
        }

        self.x11.flush();
    }

    fn handle_client_message(&mut self, event: x11rb::protocol::xproto::ClientMessageEvent) {
        let atoms = self.x11.atoms;

        let lock_ended = self
            .x11
            .conn
            .intern_atom(false, b"_MAVERICK_LOCK_ENDED")
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .map(|reply| reply.atom);
        if lock_ended == Some(event.type_) {
            let _ = self.grab_keys();
            let _ = self.grab_buttons();
            return;
        }

        if event.type_ == atoms.net_current_desktop {
            if let Some(index) = event.data.as_data32().first() {
                self.switch_workspace(*index as usize);
            }
        } else if event.type_ == atoms.net_active_window {
            self.focus_window(event.window);
        } else if event.type_ == atoms.net_close_window {
            self.request_close(event.window);
        } else if event.type_ == atoms.net_wm_moveresize {
            // EWMH move/resize initiated by the client. CSD applications have
            // no WM frame to grab, so a drag on their own title bar arrives
            // here; without this branch they cannot be moved at all.
            let data = event.data.as_data32();
            let direction = data.get(2).copied().unwrap_or(u32::MAX);
            if direction == 8 || (0..=7).contains(&direction) {
                let button = data.get(3).copied().unwrap_or(1);
                let button = if (1..=3).contains(&button) {
                    button as u8
                } else {
                    1
                };
                self.begin_moveresize(
                    event.window,
                    data[0] as i32,
                    data[1] as i32,
                    direction,
                    button,
                );
            }
        } else if event.type_ == atoms.net_wm_state {
            let data = event.data.as_data32();
            let action = data[0];
            let first = data[1];
            let second = data[2];

            let touches_horz = first == atoms.net_wm_state_maximized_horz
                || second == atoms.net_wm_state_maximized_horz;
            let touches_vert = first == atoms.net_wm_state_maximized_vert
                || second == atoms.net_wm_state_maximized_vert;

            if first == atoms.net_wm_state_fullscreen || second == atoms.net_wm_state_fullscreen {
                let currently = self
                    .clients
                    .iter()
                    .find(|client| client.window == event.window)
                    .is_some_and(|client| client.fullscreen);

                let want = match action {
                    0 => false,
                    1 => true,
                    // Toggle.
                    2 => !currently,
                    _ => currently,
                };

                if want != currently {
                    self.focus_window(event.window);
                    self.toggle_fullscreen();
                }
            } else if touches_horz || touches_vert {
                let Some(index) = self
                    .clients
                    .iter()
                    .position(|client| client.window == event.window)
                else {
                    self.x11.flush();
                    return;
                };

                let horz = self.clients[index].maximized_horz;
                let vert = self.clients[index].maximized_vert;

                let new_horz = if touches_horz {
                    match action {
                        0 => false,
                        1 => true,
                        2 => !horz,
                        _ => horz,
                    }
                } else {
                    horz
                };
                let new_vert = if touches_vert {
                    match action {
                        0 => false,
                        1 => true,
                        2 => !vert,
                        _ => vert,
                    }
                } else {
                    vert
                };

                if new_horz != horz || new_vert != vert {
                    self.set_maximized(index, new_horz, new_vert);
                }
            }
        }

        self.x11.flush();
    }

    fn reload(&mut self) -> Result<()> {
        self.config = Config::load(None)?;
        // Re-applies the [display] DPI, output scales, bars/docks and cursor.
        self.handle_randr();

        let composited = compositor_running(&self.x11);
        let metrics = DecorMetrics::from_config(&self.config.decorations);
        self.theme = Theme::load(&self.config.theme, metrics.radius, composited)?;
        self.text = TextEngine::new(&self.config.bar.font.clone())?;
        // Theme colours and decoration metrics changed; the cached shape and
        // edge keys describe the old theme.
        for client in &mut self.clients {
            client.decor = crate::client::DecorCache::default();
        }

        self.grab_keys()?;
        self.grab_buttons()?;
        self.reshape_bars_and_docks();
        self.update_work_area().ok();
        self.refresh_dock();
        self.redraw_bar().ok();
        self.arrange_current();
        self.apply_wallpaper();
        Ok(())
    }

    fn watch_config(&mut self) {
        let now = Instant::now();
        if now.duration_since(self.config_checked_at) < Duration::from_millis(500) {
            return;
        }
        self.config_checked_at = now;

        let mtimes = config_mtimes();
        if mtimes != self.config_mtimes {
            self.config_mtimes = mtimes;
            self.config_dirty_at = Some(now);
        }
        if self
            .config_dirty_at
            .is_some_and(|dirty| now.duration_since(dirty) >= Duration::from_millis(250))
        {
            self.config_dirty_at = None;
            if let Err(err) = self.reload() {
                tracing::warn!(%err, "cannot hot-reload the configuration");
            }
        }
    }

    fn handle_randr(&mut self) {
        if let Err(err) = maverick_ui::display::apply(&self.x11.conn, self.x11.root, true) {
            tracing::warn!(%err, "cannot update the display DPI settings");
        }
        // Re-read before comparing: a `DPI` change moves no monitor, so the
        // geometry can be identical while the scale is not.
        self.x11.reread_scale();

        let outputs = self.x11.outputs();
        if outputs == self.outputs {
            return;
        }

        tracing::info!("output configuration changed");
        for output in &outputs {
            tracing::info!(
                output = format!(
                    "{}x{}+{}+{}",
                    output.width, output.height, output.x, output.y
                ),
                scale = output.scale,
                refresh_hz = output.refresh_hz,
                "output"
            );
        }
        self.outputs = outputs;
        self.frame_clock = vec![Instant::now(); self.outputs.len()];
        let cursor_scale = self
            .outputs
            .iter()
            .map(|output| output.scale)
            .fold(1.0_f64, f64::max);
        let cursor_size = (24.0 * cursor_scale).round().max(1.0) as u32;
        if let Err(err) = maverick_ui::cursor::install_with_size(
            &self.x11.conn,
            self.x11.root,
            self.x11.root,
            cursor_size,
        ) {
            tracing::warn!(%err, "cannot reinstall the cursor theme after a DPI change");
        }

        // Scale may have changed for a window: recompute over its whole
        // rectangle, and re-rasterise the decoration at the new scale rather
        // than stretching the old pixels.
        for index in 0..self.clients.len() {
            let current = self.clients[index].decoration_scale;
            let rect = crate::scale::Rect {
                x: i32::from(self.clients[index].x),
                y: i32::from(self.clients[index].y),
                width: i32::from(self.clients[index].width),
                height: i32::from(self.clients[index].height),
            };
            let scale = self.x11.scale_for_window(rect, current);

            if (scale - current).abs() > 0.001 {
                self.clients[index].decoration_scale = scale;
                let window = self.clients[index].window;
                self.redraw_decoration(window);
            }
        }

        self.reshape_bars_and_docks();

        self.update_struts();
        self.arrange_current();
        self.apply_wallpaper();
        self.x11.flush();
    }

    /// Map of everything a bar module needs to know, without borrowing the WM.
    pub fn bar_context(&self, output_index: usize) -> BarContext {
        let integrated_dock = self.config.dock_integrated();
        let dock_items = if integrated_dock {
            self.docks
                .iter()
                .find(|dock| dock.output_index() == output_index)
                .map(|dock| dock.items().to_vec())
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        BarContext {
            workspaces: self.workspaces.len(),
            current_workspace: self.current_workspace,
            focused: self
                .clients
                .iter()
                .find(|client| client.focused)
                .map(|client| FocusInfo {
                    title: client.title.clone(),
                    class: client.class.clone(),
                }),
            layout: self.workspaces[self.current_workspace].mode,
            caffeine: self.caffeine.enabled(),
            dock_items,
            // One mutex read each; the work happened on their own threads.
            network: self
                .network
                .as_ref()
                .map(|host| host.state())
                .unwrap_or_default(),
            sound: self
                .sound
                .as_ref()
                .map(|host| host.state())
                .unwrap_or_default(),
        }
    }
}

/// What the bar renders from, without giving it the whole WM.
#[derive(Debug, Clone)]
pub struct BarContext {
    pub workspaces: usize,
    pub current_workspace: usize,
    #[allow(dead_code)]
    pub focused: Option<FocusInfo>,
    pub layout: LayoutMode,
    pub caffeine: bool,
    pub dock_items: Vec<crate::dock::Item>,
    /// Network and audio state, gathered on their own threads. A module draws
    /// from here instead of reading `/sys` or forking a tool itself.
    pub network: crate::network::NetworkState,
    pub sound: crate::sound::SoundState,
}

/// The focused client. Kept on the bar's context so a module can name the
/// application it is drawing for; the menu bar itself reads its model from
/// `ModuleCtx::appmenu`.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct FocusInfo {
    pub title: String,
    pub class: String,
}

/// The loudest the volume slider may ask for, from
/// `[bar.module_options.sound] max_volume`.
///
/// Unity gain unless the user asks for more: a slider that silently reaches
/// 150% can blow a speaker with one drag, so overdrive is opt-in.
fn sound_ceiling(config: &Config) -> u8 {
    let requested = config
        .bar
        .module_options
        .get("sound")
        .and_then(|value| value.get("max_volume"))
        .and_then(|value| value.as_integer())
        .unwrap_or(100);
    requested.clamp(1, 150) as u8
}

fn workspace_name(index: u32) -> &'static str {
    const NAMES: [&str; 8] = [
        "one", "two", "three", "four", "five", "six", "seven", "eight",
    ];
    NAMES
        .get(index as usize % NAMES.len())
        .copied()
        .unwrap_or("workspace")
}

/// `_NET_WM_CM_S0` is an owned selection; when nobody owns it there is no
/// compositor and an alpha channel has nothing to blend against.
fn compositor_running(x11: &X11) -> bool {
    let name = format!("_NET_WM_CM_S{}", x11.screen_num);
    let Some(atom) = x11
        .conn
        .intern_atom(false, name.as_bytes())
        .ok()
        .and_then(|cookie| cookie.reply().ok())
    else {
        return false;
    };

    x11.conn
        .get_selection_owner(atom.atom)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .map(|owner| owner.owner != x11rb::NONE)
        .unwrap_or(false)
}

fn point_16_16(x: i32, y: i32) -> (f64, f64) {
    (f64::from(x) / 65536.0, f64::from(y) / 65536.0)
}

fn touch_centroid(points: &std::collections::HashMap<(u16, u32), (f64, f64)>) -> (f64, f64) {
    if points.is_empty() {
        return (0.0, 0.0);
    }
    let count = points.len() as f64;
    let (x, y) = points
        .values()
        .fold((0.0, 0.0), |(x, y), point| (x + point.0, y + point.1));
    (x / count, y / count)
}

fn parse_action(text: &str) -> Option<Action> {
    let text = text.trim();

    if let Some(command) = text.strip_prefix("spawn:") {
        return Some(Action::Spawn(command.to_string()));
    }
    if let Some(index) = text.strip_prefix("workspace:") {
        // The bar and the config write workspaces 1..N; the internal index is
        // 0-based. Without the subtraction `super+1` selected the second one.
        return index
            .parse::<usize>()
            .ok()
            .and_then(|index| index.checked_sub(1))
            .map(Action::Workspace);
    }
    if let Some(direction) = text.strip_prefix("focus:") {
        return parse_direction(direction).map(Action::FocusDir);
    }
    if let Some(direction) = text.strip_prefix("move:") {
        return parse_direction(direction).map(Action::MoveDir);
    }
    if let Some(direction) = text.strip_prefix("resize:") {
        return parse_direction(direction).map(Action::ResizeDir);
    }

    match text {
        "close" | "kill" => Some(Action::Close),
        "launcher" | "run" => Some(Action::Launcher),
        "layout:toggle" => Some(Action::ToggleLayout),
        "layout:tiling" => Some(Action::SetLayout(LayoutMode::Tiling)),
        "layout:stacking" => Some(Action::SetLayout(LayoutMode::Stacking)),
        "fullscreen:toggle" => Some(Action::ToggleFullscreen),
        "reload" => Some(Action::Reload),
        "quit" | "exit" => Some(Action::Quit),
        _ => None,
    }
}

fn parse_direction(text: &str) -> Option<Direction> {
    match text {
        "left" => Some(Direction::Left),
        "right" => Some(Direction::Right),
        "up" => Some(Direction::Up),
        "down" => Some(Direction::Down),
        _ => None,
    }
}

/// Keysym by name, for the names people write in a config file.
///
/// A full keysym table would be thousands of entries; these are the ones a
/// window manager binding actually uses, plus printable ASCII which is what
/// most bindings are.
fn keysym_from_name(name: &str) -> Option<u32> {
    let name = name.trim();
    if name.chars().count() == 1 {
        let ch = name.chars().next()?;
        if ch.is_ascii() {
            return Some(u32::from(ch as u8));
        }
    }

    let keysym = match name.to_ascii_lowercase().as_str() {
        "return" | "enter" => 0xff0d,
        "escape" => 0xff1b,
        "tab" => 0xff09,
        "space" => 0x0020,
        "backspace" => 0xff08,
        "delete" => 0xffff,
        "home" => 0xff50,
        "end" => 0xff57,
        "page_up" => 0xff55,
        "page_down" => 0xff56,
        "left" => 0xff51,
        "up" => 0xff52,
        "right" => 0xff53,
        "down" => 0xff54,
        "f1" => 0xffbe,
        "f2" => 0xffbf,
        "f3" => 0xffc0,
        "f4" => 0xffc1,
        "f5" => 0xffc2,
        "f6" => 0xffc3,
        "f7" => 0xffc4,
        "f8" => 0xffc5,
        "f9" => 0xffc6,
        "f10" => 0xffc7,
        "f11" => 0xffc8,
        "f12" => 0xffc9,
        _ => return None,
    };

    Some(keysym)
}

fn overlap_area(a: Rect, b: Rect, gap: i32) -> i64 {
    let ax0 = i32::from(a.x) - gap;
    let ay0 = i32::from(a.y) - gap;
    let ax1 = i32::from(a.x) + i32::from(a.width) + gap;
    let ay1 = i32::from(a.y) + i32::from(a.height) + gap;
    let bx0 = i32::from(b.x);
    let by0 = i32::from(b.y);
    let bx1 = i32::from(b.x) + i32::from(b.width);
    let by1 = i32::from(b.y) + i32::from(b.height);
    let width = (ax1.min(bx1) - ax0.max(bx0)).max(0);
    let height = (ay1.min(by1) - ay0.max(by0)).max(0);
    i64::from(width) * i64::from(height)
}

fn clamp_placement(mut rect: Rect, work: Rect, gap: i32) -> Rect {
    let min_x = i32::from(work.x) + gap;
    let min_y = i32::from(work.y) + gap;
    let max_x = work.right() - i32::from(rect.width) - gap;
    let max_y = work.bottom() - i32::from(rect.height) - gap;
    rect.x = i32::from(rect.x).clamp(min_x, max_x.max(min_x)) as i16;
    rect.y = i32::from(rect.y).clamp(min_y, max_y.max(min_y)) as i16;
    rect
}

#[cfg(test)]
mod keysym_tests {
    use super::keysym_from_name;

    #[test]
    fn named_keys_are_case_insensitive() {
        assert_eq!(keysym_from_name("Right"), Some(0xff53));
        assert_eq!(keysym_from_name("right"), Some(0xff53));
        assert_eq!(keysym_from_name("F12"), Some(0xffc9));
        assert_eq!(keysym_from_name("f12"), Some(0xffc9));
        assert_eq!(keysym_from_name("Page_Up"), Some(0xff55));
        assert_eq!(keysym_from_name("page_up"), Some(0xff55));
    }
}
