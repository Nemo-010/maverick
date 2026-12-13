//! Per-monitor scale, with the fallback chain a real desktop needs.
//!
//! # Why this is its own module
//!
//! The RandR `DPI` output property is a convention, not a standard. The servers
//! that publish it (phoenix, XLibre, yserver) and the toolkits that read it
//! (the patched GTK and Qt builds) all agree that 96 means 1x, but a stock Xorg
//! publishes nothing, XWayland reaches it through XSettings, and a bare X
//! server may only have X resources. A window manager that looks at one of
//! those and gives up on the others scales correctly on exactly one server.
//!
//! # The fallback chain
//!
//! Per output, in order:
//!
//! 1. the `DPI` output property on the output itself;
//! 2. if there are no RandR 1.5 monitors at all, the first connected output's
//!    `DPI` (RandR 1.2 servers can publish the property without monitor
//!    rectangles);
//! 3. a desktop-wide value: XSettings `Xft/DPI`, then the `Xft.dpi` X resource,
//!    multiplied by XSettings `Gdk/WindowScalingFactor` or, absent that,
//!    `GDK_SCALE`;
//! 4. the screen's own physical DPI, which is what `Xephyr -dpi 240` and
//!    `Xorg -dpi` set (`Xephyr` publishes no per-output `DPI` property);
//! 5. 96.
//!
//! # Multi-monitor: the point is to *not* guess
//!
//! [`MonitorDpi::for_window`] answers `Some(dpi)` only when every monitor the
//! window visibly touches agrees. A window straddling two monitors of different
//! density gets `None`, and the caller keeps whatever scale it already had.
//! That is deliberate: picking one of the two makes the window resize as it
//! crosses the boundary, and then resize back when the pointer moves again,
//! which is worse than leaving it alone. A text terminal or a window manager
//! drawn at two densities has no correct answer; not thrashing is the correct
//! behaviour.

use x11rb::connection::Connection;
use x11rb::protocol::randr::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{self, Atom, ConnectionExt as _, Window};
use x11rb::rust_connection::RustConnection;

/// DPI that means "no scaling".
pub const BASE_DPI: f32 = 96.0;

/// Sanity bounds. A property outside these is a broken value, not an intent.
const MIN_DPI: f32 = 48.0;
const MAX_DPI: f32 = 384.0;

/// A name/value pair from an XSettings blob.
#[derive(Debug, PartialEq)]
struct Setting {
    name: Vec<u8>,
    int_value: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    fn right(self) -> i32 {
        self.x + self.width
    }

    fn bottom(self) -> i32 {
        self.y + self.height
    }

    /// Whether the two rectangles share any pixel.
    ///
    /// Edges that merely touch do not overlap: a window that ends exactly where
    /// the next monitor begins is on one monitor, not both.
    fn overlaps(self, other: Self) -> bool {
        self.x.max(other.x) < self.right().min(other.right())
            && self.y.max(other.y) < self.bottom().min(other.bottom())
    }
}

#[derive(Debug, Clone)]
struct Monitor {
    name: String,
    bounds: Rect,
    dpi: Option<f32>,
    /// Current mode's vertical refresh, when the server reports a usable mode.
    refresh_hz: Option<f32>,
}

/// Vertical refresh of a RandR mode, or `None` for a mode without timings.
fn mode_refresh_hz(dot_clock: u32, htotal: u16, vtotal: u16) -> Option<f32> {
    if dot_clock == 0 || htotal == 0 || vtotal == 0 {
        return None;
    }
    let hz = f64::from(dot_clock) / (f64::from(htotal) * f64::from(vtotal));
    (20.0..=500.0).contains(&hz).then_some(hz as f32)
}

/// Refresh of the mode currently driving `output`.
fn output_refresh(
    connection: &RustConnection,
    resources: Option<&randr::GetScreenResourcesCurrentReply>,
    output: randr::Output,
    timestamp: u32,
) -> Option<f32> {
    let resources = resources?;
    let info = connection
        .randr_get_output_info(output, timestamp)
        .ok()?
        .reply()
        .ok()?;
    if info.crtc == 0 {
        return None;
    }
    let crtc = connection
        .randr_get_crtc_info(info.crtc, timestamp)
        .ok()?
        .reply()
        .ok()?;
    if crtc.mode == 0 {
        return None;
    }
    let mode = resources.modes.iter().find(|mode| mode.id == crtc.mode)?;
    mode_refresh_hz(mode.dot_clock, mode.htotal, mode.vtotal)
}

/// Every monitor the server reports, each with the DPI it asks for.
#[derive(Debug, Clone)]
pub struct MonitorDpi {
    monitors: Vec<Monitor>,
    fallback: f32,
    atom: Atom,
}

impl MonitorDpi {
    pub fn read(connection: &RustConnection, root: Window) -> Self {
        let atom = connection
            .intern_atom(true, b"DPI")
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .map_or(x11rb::NONE, |reply| reply.atom);

        let resources = connection
            .randr_get_screen_resources_current(root)
            .ok()
            .and_then(|cookie| cookie.reply().ok());
        let timestamp = resources.as_ref().map_or(0, |reply| reply.config_timestamp);

        let monitors: Vec<Monitor> = if atom == x11rb::NONE {
            Vec::new()
        } else {
            connection
                .randr_get_monitors(root, true)
                .ok()
                .and_then(|cookie| cookie.reply().ok())
                .into_iter()
                .flat_map(|reply| reply.monitors)
                .enumerate()
                .map(|(index, monitor)| {
                    let mut dpi = None;
                    let mut refresh_hz = None;
                    for output in monitor.outputs {
                        if dpi.is_none() {
                            dpi = output_dpi(connection, output, atom);
                        }
                        if refresh_hz.is_none() {
                            refresh_hz =
                                output_refresh(connection, resources.as_ref(), output, timestamp);
                        }
                        if dpi.is_some() && refresh_hz.is_some() {
                            break;
                        }
                    }
                    Monitor {
                        name: connection
                            .get_atom_name(monitor.name)
                            .ok()
                            .and_then(|cookie| cookie.reply().ok())
                            .map(|reply| String::from_utf8_lossy(&reply.name).into_owned())
                            .filter(|name| !name.is_empty())
                            .unwrap_or_else(|| format!("monitor{index}")),
                        bounds: Rect {
                            x: i32::from(monitor.x),
                            y: i32::from(monitor.y),
                            width: i32::from(monitor.width),
                            height: i32::from(monitor.height),
                        },
                        dpi,
                        refresh_hz,
                    }
                })
                .collect()
        };

        // What to use where no monitor published anything.
        let fallback = if monitors.is_empty() && atom != x11rb::NONE {
            legacy_output_dpi(connection, root, atom)
                .unwrap_or_else(|| desktop_dpi(connection, root))
        } else if monitors.is_empty() || monitors.iter().any(|monitor| monitor.dpi.is_none()) {
            // At least one monitor is silent: the desktop-wide value has to be
            // good enough to stand in for it.
            desktop_dpi(connection, root)
        } else {
            BASE_DPI
        };

        tracing::debug!(monitors = monitors.len(), fallback, "read monitor DPI");

        Self {
            monitors,
            fallback,
            atom,
        }
    }

    /// Whether a RandR event can change the layout.
    ///
    /// Geometry and topology always matter; an output property only matters if
    /// it is the DPI one. Without this filter every brightness or colour
    /// property a display server touches would re-run layout.
    pub fn affects_layout(&self, event: randr::NotifyEvent) -> bool {
        match event.sub_code {
            randr::Notify::CRTC_CHANGE
            | randr::Notify::OUTPUT_CHANGE
            | randr::Notify::RESOURCE_CHANGE => true,
            randr::Notify::OUTPUT_PROPERTY => {
                self.atom == x11rb::NONE || self.atom == event.u.as_op().atom
            }
            _ => false,
        }
    }

    /// The one DPI every monitor agrees on, when they all do.
    ///
    /// Lets a caller skip geometry entirely for the common single-scale desktop.
    pub fn uniform_dpi(&self) -> Option<f32> {
        let dpi = self
            .monitors
            .first()
            .and_then(|monitor| monitor.dpi)
            .unwrap_or(self.fallback);

        self.monitors
            .iter()
            .all(|monitor| monitor.dpi.unwrap_or(self.fallback) == dpi)
            .then_some(dpi)
    }

    /// A DPI to start with: the first monitor that published one, else the
    /// desktop-wide value.
    pub fn startup_dpi(&self) -> f32 {
        self.monitors
            .iter()
            .find_map(|monitor| monitor.dpi)
            .unwrap_or(self.fallback)
    }

    /// The DPI for a window, or `None` when the monitors it touches disagree.
    ///
    /// `None` is not a failure; it means "leave the scale alone".
    pub fn for_window(&self, window: Rect) -> Option<f32> {
        // Only visible parts count. Off-screen pixels and the gap between two
        // monitors have no DPI of their own.
        let mut visible = self
            .monitors
            .iter()
            .filter(|monitor| monitor.bounds.overlaps(window))
            .map(|monitor| monitor.dpi.unwrap_or(self.fallback));

        let dpi = visible.next()?;
        visible.all(|other| other == dpi).then_some(dpi)
    }

    /// Scale factor for a window, with `current` kept when it is ambiguous.
    ///
    /// This is the shape every caller wants: an answer that is always usable.
    pub fn scale_for_window(&self, window: Rect, current: f64) -> f64 {
        match self.for_window(window) {
            Some(dpi) => f64::from(dpi) / f64::from(BASE_DPI),
            None => current,
        }
    }

    pub fn dpi_to_scale(dpi: f32) -> f64 {
        f64::from(dpi) / f64::from(BASE_DPI)
    }

    /// Monitor rectangles with their names and refresh, for output-keyed
    /// configuration and frame pacing.
    pub fn named_monitors(&self) -> impl Iterator<Item = (&str, Rect, f32, Option<f32>)> + '_ {
        self.monitors.iter().map(|monitor| {
            (
                monitor.name.as_str(),
                monitor.bounds,
                monitor.dpi.unwrap_or(self.fallback),
                monitor.refresh_hz,
            )
        })
    }

    pub fn is_empty(&self) -> bool {
        self.monitors.is_empty()
    }
}

/// The `DPI` property of one output, clamped to something believable.
fn output_dpi(connection: &RustConnection, output: randr::Output, atom: Atom) -> Option<f32> {
    let integer = u32::from(xproto::AtomEnum::INTEGER);

    let reply = connection
        .randr_get_output_property(output, atom, integer, 0, 1, false, false)
        .ok()?
        .reply()
        .ok()?;

    if reply.type_ != integer
        || reply.format != 32
        || reply.num_items != 1
        || reply.bytes_after != 0
    {
        return None;
    }

    // x11rb hands back native byte order for protocol data, not the server's
    // image byte order.
    let dpi = i32::from_ne_bytes(reply.data.as_slice().try_into().ok()?);

    (dpi > 0).then(|| (dpi as f32).clamp(MIN_DPI, MAX_DPI))
}

/// For servers that publish `DPI` but have no RandR 1.5 monitor list.
fn legacy_output_dpi(connection: &RustConnection, root: Window, atom: Atom) -> Option<f32> {
    let resources = connection
        .randr_get_screen_resources_current(root)
        .ok()?
        .reply()
        .ok()?;

    resources.outputs.into_iter().find_map(|output| {
        let info = connection
            .randr_get_output_info(output, resources.config_timestamp)
            .ok()?
            .reply()
            .ok()?;

        if info.connection != randr::Connection::CONNECTED {
            return None;
        }

        output_dpi(connection, output, atom)
    })
}

fn property(connection: &RustConnection, window: Window, atom: Atom) -> Option<Vec<u8>> {
    let reply = connection
        .get_property(false, window, atom, xproto::AtomEnum::ANY, 0, u32::MAX)
        .ok()?
        .reply()
        .ok()?;

    (!reply.value.is_empty()).then_some(reply.value)
}

/// The desktop-wide DPI, from XSettings, X resources, or the environment.
///
/// `(base dpi) * (scale factor)`, clamped. XSettings is asked first because it
/// is the live one: a desktop that changes its scale updates XSettings, while
/// `Xft.dpi` is often only written at login.
fn desktop_dpi(connection: &RustConnection, root: Window) -> f32 {
    let settings = read_xsettings(connection, root);

    let xft_from_settings = settings
        .iter()
        .find(|setting| setting.name == b"Xft/DPI")
        // XSettings stores DPI in thousandths.
        .and_then(|setting| (setting.int_value > 0).then_some(setting.int_value as f32 / 1024.0));

    let scale_from_settings = settings
        .iter()
        .find(|setting| setting.name == b"Gdk/WindowScalingFactor")
        .and_then(|setting| (setting.int_value > 0).then_some(setting.int_value as f32));

    let resource_atom = xproto::AtomEnum::RESOURCE_MANAGER.into();
    let dpi = xft_from_settings.or_else(|| {
        property(connection, root, resource_atom).and_then(|data| parse_xresources(&data))
    });

    let env_scale = std::env::var("GDK_SCALE")
        .ok()
        .and_then(|value| value.parse::<f32>().ok())
        .filter(|value| *value > 0.0);

    let base = dpi
        .or_else(|| screen_dpi(connection, root))
        .unwrap_or(BASE_DPI);
    let scale = scale_from_settings.or(env_scale).unwrap_or(1.0);

    (base * scale).clamp(MIN_DPI, MAX_DPI)
}

/// The screen's physical DPI, from the millimetre size the server reports.
///
/// `Xephyr -dpi 240` and `Xorg -dpi` change this and nothing else; Xephyr does
/// not publish the RandR `DPI` output property the per-output path looks for.
/// Both width and height are averaged when both are usable, because a server
/// with non-square pixels should not halve the answer.
fn screen_dpi(connection: &RustConnection, root: Window) -> Option<f32> {
    let screen = connection
        .setup()
        .roots
        .iter()
        .find(|screen| screen.root == root)?;

    let dpi_from = |millimetres: u16, pixels: u16| -> Option<f32> {
        (millimetres > 0).then(|| f32::from(pixels) * 25.4 / f32::from(millimetres))
    };

    let width = dpi_from(screen.width_in_millimeters, screen.width_in_pixels);
    let height = dpi_from(screen.height_in_millimeters, screen.height_in_pixels);

    let dpi = match (width, height) {
        (Some(width), Some(height)) => (width + height) / 2.0,
        (Some(width), None) => width,
        (None, Some(height)) => height,
        (None, None) => return None,
    };

    dpi.is_finite().then(|| dpi.clamp(MIN_DPI, MAX_DPI))
}

/// Read and parse the `_XSETTINGS_SETTINGS` blob from the selection owner.
fn read_xsettings(connection: &RustConnection, root: Window) -> Vec<Setting> {
    let _ = root;

    let Ok(settings_atom) = connection
        .intern_atom(false, b"_XSETTINGS_SETTINGS")
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .map(|reply| reply.atom)
        .ok_or(())
    else {
        return Vec::new();
    };

    let Ok(owner_atom) = connection
        .intern_atom(false, b"_XSETTINGS_S0")
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .map(|reply| reply.atom)
        .ok_or(())
    else {
        return Vec::new();
    };

    let Some(owner) = connection
        .get_selection_owner(owner_atom)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .map(|reply| reply.owner)
        .filter(|owner| *owner != x11rb::NONE)
    else {
        return Vec::new();
    };

    property(connection, owner, settings_atom)
        .map(|data| parse_xsettings(&data))
        .unwrap_or_default()
}

/// Parse an XSettings blob into its integer settings.
///
/// Layout: a byte order, three unused bytes, a serial, then a count; each entry
/// is a kind, a 2-byte name length, the name, padding to four bytes, and the
/// value. Only integers are kept, which is all this needs.
fn parse_xsettings(data: &[u8]) -> Vec<Setting> {
    if data.len() < 12 {
        return Vec::new();
    }

    let little = match data[0] {
        0 => true,
        1 => false,
        _ => return Vec::new(),
    };

    let count = read_u32(&data[8..12], little) as usize;
    let mut out = Vec::new();
    let mut at = 12usize;

    for _ in 0..count {
        if at + 4 > data.len() {
            break;
        }

        let kind = data[at];
        let name_len = read_u16(&data[at + 2..at + 4], little) as usize;
        at += 4;

        if at + name_len > data.len() {
            break;
        }
        let name = data[at..at + name_len].to_vec();
        at = align4(at + name_len);

        let value_start = at;
        let value_len = match kind {
            // Integer and colour are four bytes.
            0 | 2 => 4,
            1 => {
                if at + 4 > data.len() {
                    break;
                }
                let len = read_u32(&data[at..at + 4], little) as usize;
                at += 4 + len;
                align4(at) - value_start
            }
            _ => 4,
        };

        if value_start + 4 > data.len() {
            break;
        }

        if kind == 0 {
            out.push(Setting {
                name,
                int_value: read_u32(&data[value_start..value_start + 4], little) as i32,
            });
        }

        at = align4(value_start + value_len);
    }

    out
}

/// `Xft.dpi` from a `RESOURCE_MANAGER` blob.
fn parse_xresources(data: &[u8]) -> Option<f32> {
    let text = std::str::from_utf8(data).ok()?;

    for line in text.lines() {
        let Some(value) = line.trim().strip_prefix("Xft.dpi:") else {
            continue;
        };
        if let Ok(dpi) = value.trim().parse::<f32>()
            && dpi > 0.0
        {
            return Some(dpi);
        }
    }

    None
}

fn align4(value: usize) -> usize {
    (value + 3) & !3
}

fn read_u16(data: &[u8], little: bool) -> u16 {
    let bytes = [data[0], data[1]];
    if little {
        u16::from_le_bytes(bytes)
    } else {
        u16::from_be_bytes(bytes)
    }
}

fn read_u32(data: &[u8], little: bool) -> u32 {
    let bytes = [data[0], data[1], data[2], data[3]];
    if little {
        u32::from_le_bytes(bytes)
    } else {
        u32::from_be_bytes(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(monitors: &[(Rect, Option<f32>)], fallback: f32) -> MonitorDpi {
        MonitorDpi {
            monitors: monitors
                .iter()
                .map(|(bounds, dpi)| Monitor {
                    name: String::new(),
                    bounds: *bounds,
                    dpi: *dpi,
                    refresh_hz: None,
                })
                .collect(),
            fallback,
            atom: x11rb::NONE,
        }
    }

    fn rect(x: i32, y: i32, width: i32, height: i32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn a_window_on_one_monitor_takes_that_monitors_dpi() {
        let dpi = layout(
            &[
                (rect(0, 0, 1000, 900), Some(144.0)),
                (rect(1000, 0, 1000, 900), Some(96.0)),
            ],
            96.0,
        );

        assert_eq!(dpi.for_window(rect(1000, 0, 600, 300)), Some(96.0));
        assert_eq!(dpi.for_window(rect(400, 0, 600, 300)), Some(144.0));
        assert_eq!(dpi.for_window(rect(-300, 100, 600, 300)), Some(144.0));
        assert_eq!(dpi.for_window(rect(1700, 100, 600, 300)), Some(96.0));
    }

    #[test]
    fn a_window_spanning_two_densities_is_ambiguous() {
        // The whole reason this module exists: crossing a boundary must not
        // produce a number, because either number is wrong for half the window.
        let dpi = layout(
            &[
                (rect(0, 0, 1000, 900), Some(144.0)),
                (rect(1000, 0, 1000, 900), Some(96.0)),
            ],
            96.0,
        );

        assert_eq!(dpi.for_window(rect(999, 0, 600, 300)), None);
        assert_eq!(dpi.for_window(rect(401, 0, 600, 300)), None);
        assert_eq!(dpi.for_window(rect(0, 0, 1001, 900)), None);
    }

    #[test]
    fn an_ambiguous_window_keeps_its_current_scale() {
        let dpi = layout(
            &[
                (rect(0, 0, 1000, 900), Some(144.0)),
                (rect(1000, 0, 1000, 900), Some(96.0)),
            ],
            96.0,
        );

        // Straddling: nothing to compute, so the caller's value survives.
        assert_eq!(dpi.scale_for_window(rect(999, 0, 600, 300), 1.5), 1.5);

        // Fully on the 96 monitor: 1.0.
        assert_eq!(dpi.scale_for_window(rect(1200, 0, 600, 300), 1.5), 1.0);
    }

    #[test]
    fn monitors_that_touch_without_overlapping_do_not_mix() {
        // A window ending exactly where the next monitor starts is on one.
        let dpi = layout(
            &[
                (rect(0, 0, 1000, 900), Some(144.0)),
                (rect(1000, 0, 1000, 900), Some(96.0)),
            ],
            96.0,
        );

        assert_eq!(dpi.for_window(rect(0, 0, 1000, 900)), Some(144.0));
        assert_eq!(dpi.for_window(rect(1000, 0, 1000, 900)), Some(96.0));
    }

    #[test]
    fn a_window_off_screen_gets_nothing() {
        let dpi = layout(&[(rect(0, 0, 1000, 900), Some(144.0))], 96.0);
        assert_eq!(dpi.for_window(rect(5000, 5000, 100, 100)), None);
    }

    #[test]
    fn a_monitor_without_a_dpi_uses_the_desktop_value() {
        let dpi = layout(
            &[
                (rect(0, 0, 1000, 900), Some(144.0)),
                (rect(1000, 0, 1000, 900), None),
            ],
            192.0,
        );

        assert_eq!(dpi.for_window(rect(1200, 0, 100, 100)), Some(192.0));
    }

    #[test]
    fn uniform_dpi_is_reported_only_when_every_monitor_agrees() {
        let same = layout(
            &[
                (rect(0, 0, 1000, 900), Some(96.0)),
                (rect(1000, 0, 1000, 900), Some(96.0)),
            ],
            96.0,
        );
        assert_eq!(same.uniform_dpi(), Some(96.0));

        let mixed = layout(
            &[
                (rect(0, 0, 1000, 900), Some(144.0)),
                (rect(1000, 0, 1000, 900), Some(96.0)),
            ],
            96.0,
        );
        assert_eq!(mixed.uniform_dpi(), None);
    }

    #[test]
    fn startup_dpi_prefers_a_published_monitor_over_the_fallback() {
        let dpi = layout(&[(rect(0, 0, 100, 100), Some(144.0))], 192.0);
        assert_eq!(dpi.startup_dpi(), 144.0);

        let silent = layout(&[(rect(0, 0, 100, 100), None)], 192.0);
        assert_eq!(silent.startup_dpi(), 192.0);
    }

    #[test]
    fn xresources_dpi_is_parsed_and_bad_values_ignored() {
        assert_eq!(parse_xresources(b"Xft.dpi:\t144\n"), Some(144.0));
        assert_eq!(
            parse_xresources(b"Xft.antialias: 1\nXft.dpi: 192\n"),
            Some(192.0)
        );
        assert_eq!(parse_xresources(b"Xft.dpi: 0\n"), None);
        assert_eq!(parse_xresources(b"Xft.dpi: nope\n"), None);
        assert_eq!(parse_xresources(b"Xft.antialias: 1\n"), None);
    }

    #[test]
    fn xsettings_integers_are_read_in_both_byte_orders() {
        // One integer setting named "K" with value 144.
        let build = |little: bool| {
            let mut data = vec![if little { 0 } else { 1 }, 0, 0, 0];
            data.extend_from_slice(&[0, 0, 0, 0]); // serial
            let count = 1u32;
            data.extend_from_slice(&if little {
                count.to_le_bytes()
            } else {
                count.to_be_bytes()
            });

            data.push(0); // kind: integer
            data.push(0);
            let len = 1u16;
            data.extend_from_slice(&if little {
                len.to_le_bytes()
            } else {
                len.to_be_bytes()
            });
            data.push(b'K');
            data.extend_from_slice(&[0, 0, 0]); // pad to 4
            let value = 144u32;
            data.extend_from_slice(&if little {
                value.to_le_bytes()
            } else {
                value.to_be_bytes()
            });

            data
        };

        for little in [true, false] {
            let settings = parse_xsettings(&build(little));
            assert_eq!(
                settings,
                vec![Setting {
                    name: b"K".to_vec(),
                    int_value: 144
                }],
                "little endian: {little}"
            );
        }
    }

    #[test]
    fn a_truncated_xsettings_blob_does_not_panic() {
        assert!(parse_xsettings(&[]).is_empty());
        assert!(parse_xsettings(&[0; 11]).is_empty());
        // Announces a setting, then stops before the name.
        assert!(parse_xsettings(&[0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0]).is_empty());
    }

    #[test]
    fn dpi_becomes_a_scale() {
        assert_eq!(MonitorDpi::dpi_to_scale(96.0), 1.0);
        assert_eq!(MonitorDpi::dpi_to_scale(144.0), 1.5);
        assert_eq!(MonitorDpi::dpi_to_scale(192.0), 2.0);
    }
    #[test]
    fn mode_refresh_is_derived_from_mode_timings() {
        assert_eq!(mode_refresh_hz(148_500_000, 2200, 1125), Some(60.0));
        assert_eq!(mode_refresh_hz(594_000_000, 4400, 1125), Some(120.0));
        assert_eq!(mode_refresh_hz(0, 2200, 1125), None);
        assert_eq!(mode_refresh_hz(148_500_000, 0, 1125), None);
        assert_eq!(mode_refresh_hz(1_000_000_000, 100, 100), None);
    }
}
