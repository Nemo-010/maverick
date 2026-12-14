//! Network and Bluetooth state, from the kernel rather than from a distro tool.
//!
//! Everything here comes from interfaces the kernel exposes to every
//! distribution: `/sys/class/net`, `/sys/class/bluetooth`, `/sys/class/rfkill`
//! and `/proc/net/wireless`. There is no `nmcli`, no `iw`, no `nm-applet` and no
//! D-Bus network manager, so it works the same on a minimal container, an Arch
//! install with NetworkManager and a Debian box with systemd-networkd — and it
//! keeps working when the desktop's network applet is not running.
//!
//! The wireless SSID is the one thing sysfs does not carry, so it is read with
//! the kernel's own wireless-extensions ioctl. That is a single `ioctl` on a
//! socket, not a process: it costs microseconds, and it simply returns nothing
//! on a driver that does not implement it.
//!
//! Reads happen on a background thread at a deliberately slow cadence. A link
//! coming up is a human-scale event; the bar needs to notice within a couple of
//! seconds, not within a millisecond, and the WM's own thread must never wait
//! for a filesystem walk.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How often the kernel's view is re-read. A cable being plugged in or a Wi-Fi
/// association completing is not urgent, and this keeps the cost to a handful
/// of file reads every two seconds on a thread that is not the WM.
const POLL: Duration = Duration::from_secs(2);

/// What a link is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    Wifi,
    Wired,
    /// `lo`, or a tunnel/bridge the user does not care about in the bar.
    Other,
}

/// One interface as the bar sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interface {
    pub name: String,
    pub kind: LinkKind,
    /// `operstate` is `up`. This is the link being usable, not the cable being
    /// plugged in.
    pub up: bool,
    /// The carrier bit: the cable is connected, or the association exists.
    pub carrier: bool,
    /// The SSID of the access point this interface is joined to, when the
    /// kernel will tell us.
    pub ssid: Option<String>,
    /// Link quality, 0..=100, from `/proc/net/wireless`.
    pub signal: Option<u8>,
}

/// Everything the bar needs, gathered in one pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetworkState {
    /// Every interface except loopback.
    pub interfaces: Vec<Interface>,
    /// A wireless interface exists.
    pub wifi: bool,
    /// The wireless radio is switched on, from rfkill. This is the radio, not
    /// the association: a laptop with the radio on but no network is
    /// `wifi_on` and not `wifi_connected`. Machines with no rfkill entry for
    /// Wi-Fi report the interface's own up state instead.
    pub wifi_on: bool,
    /// A wireless interface is associated and up.
    pub wifi_connected: bool,
    /// The SSID of the first associated wireless interface.
    pub ssid: Option<String>,
    /// Signal of that interface, 0..=100.
    pub signal: Option<u8>,
    /// A wired interface exists.
    pub ethernet: bool,
    /// A wired interface has a carrier and is up.
    pub ethernet_up: bool,
    /// A Bluetooth adapter exists.
    pub bluetooth: bool,
    /// The adapter is not blocked by rfkill.
    pub bluetooth_on: bool,
}

impl NetworkState {
    /// The wireless interface the bar reports on, if any.
    pub fn wireless(&self) -> Option<&Interface> {
        self.interfaces
            .iter()
            .find(|interface| interface.kind == LinkKind::Wifi)
    }

    /// The wired interfaces, in name order.
    pub fn wired(&self) -> impl Iterator<Item = &Interface> {
        self.interfaces
            .iter()
            .filter(|interface| interface.kind == LinkKind::Wired)
    }
}

/// The shell command that switches the wireless radio on or off.
///
/// Reading state never runs a process; changing it has to. The kernel reserves
/// that for `CAP_NET_ADMIN`, so a click asks the smallest tool that can do it:
/// the session manager's own `nmcli` when it is installed (unprivileged, and it
/// asks polkit), then the rfkill switch the hardware key uses, then the
/// interface itself. Each step is tried in order and the first that works wins,
/// so a machine without NetworkManager is not left with a dead click.
pub fn wifi_toggle(state: &NetworkState) -> Option<String> {
    let interface = state.wireless().map(|interface| quote(&interface.name));
    let (radio, device) = if state.wifi_on {
        ("off", "down")
    } else {
        ("on", "up")
    };
    let mut steps = vec![format!("nmcli radio wifi {radio} 2>/dev/null")];
    steps.push(format!(
        "rfkill {} wifi 2>/dev/null",
        if state.wifi_on { "block" } else { "unblock" }
    ));
    if let Some(name) = interface {
        steps.push(format!("ip link set dev {name} {device}"));
    }
    Some(steps.join(" || "))
}

/// The shell command that brings the wired link up or down.
///
/// The interface a click acts on is the one that is carrying traffic, or the
/// first one when none is, so a machine with two ports toggles the port the
/// icon is reporting on.
pub fn ethernet_toggle(state: &NetworkState) -> Option<String> {
    let interface = state
        .wired()
        .find(|interface| interface.up && interface.carrier)
        .or_else(|| state.wired().next())?;
    let name = quote(&interface.name);
    if interface.up {
        Some(format!(
            "nmcli device disconnect {name} 2>/dev/null || ip link set dev {name} down"
        ))
    } else {
        Some(format!(
            "nmcli device connect {name} 2>/dev/null || ip link set dev {name} up"
        ))
    }
}

/// The shell command that switches the Bluetooth radio over.
///
/// `currently_on` is what the bar is showing: a click flips the switch, so the
/// command is the opposite. rfkill is the only tool every distribution agrees on
/// for this — there is no Bluetooth equivalent of `ip link` — and it is the same
/// switch the hardware key flips.
pub fn bluetooth_toggle(currently_on: bool) -> String {
    format!(
        "rfkill {} bluetooth",
        if currently_on { "block" } else { "unblock" }
    )
}

/// An interface name as a shell word.
///
/// Kernel interface names cannot contain a quote or a space, but a click is a
/// shell command line, so the value is quoted and any quote is dropped rather
/// than allowed to close the string.
fn quote(name: &str) -> String {
    format!("'{}'", name.replace('\'', ""))
}

#[derive(Default)]
struct Shared {
    state: NetworkState,
    /// Bumped only when the visible state changes.
    generation: AtomicU64,
}

pub struct NetworkHost {
    shared: Arc<Mutex<Shared>>,
    _thread: Option<std::thread::JoinHandle<()>>,
}

impl NetworkHost {
    /// Start the monitor. Never fails: a machine with no network gets an empty
    /// state, which hides the modules.
    pub fn start() -> Self {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let thread_shared = Arc::clone(&shared);

        let thread = std::thread::Builder::new()
            .name("maverick-network".into())
            .spawn(move || {
                loop {
                    let state = read_state(Path::new("/"));
                    publish(&thread_shared, state);
                    std::thread::sleep(POLL);
                }
            })
            .map_err(|err| {
                tracing::warn!(%err, "cannot spawn the network thread; link state stays unknown");
            })
            .ok();

        Self {
            shared,
            _thread: thread,
        }
    }

    /// The current state, copied out of the mutex.
    pub fn state(&self) -> NetworkState {
        self.shared
            .lock()
            .map(|shared| shared.state.clone())
            .unwrap_or_default()
    }

    /// Generation counter, so the bar repaints only on change.
    pub fn generation(&self) -> u64 {
        self.shared
            .lock()
            .map(|shared| shared.generation.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    /// Re-read shortly after a command that changes a link.
    ///
    /// A toggle is a child process, so the change lands after the click
    /// returns. Reading once immediately would usually see the old state and
    /// then wait for the two-second poll, so the bar lags a click by up to two
    /// seconds, which reads as "the click did nothing". A pair of reads on a
    /// throwaway thread catches the change as it lands, and the poll remains
    /// the fallback for anything slower.
    pub fn refresh_soon(&self) {
        let shared = Arc::clone(&self.shared);
        let spawned = std::thread::Builder::new()
            .name("maverick-network-recheck".into())
            .spawn(move || {
                std::thread::sleep(Duration::from_millis(150));
                publish(&shared, read_state(Path::new("/")));
                std::thread::sleep(Duration::from_millis(450));
                publish(&shared, read_state(Path::new("/")));
            });
        if let Err(err) = spawned {
            tracing::warn!(%err, "cannot re-read the link state after a click");
        }
    }
}

impl Default for NetworkHost {
    fn default() -> Self {
        Self::start()
    }
}

fn publish(shared: &Arc<Mutex<Shared>>, state: NetworkState) {
    let Ok(mut shared) = shared.lock() else {
        return;
    };
    if shared.state == state {
        return;
    }
    shared.state = state;
    shared.generation.fetch_add(1, Ordering::Relaxed);
}

/// Read the whole network state from a sysfs root.
///
/// `root` is a parameter so a test can point it at a fixture tree instead of the
/// running machine's `/sys`.
pub fn read_state(root: &Path) -> NetworkState {
    let mut state = NetworkState::default();

    for interface in read_interfaces(root) {
        match interface.kind {
            LinkKind::Wifi => {
                state.wifi = true;
                if interface.up && interface.carrier {
                    state.wifi_connected = true;
                    if state.ssid.is_none() {
                        state.ssid = interface.ssid.clone();
                        state.signal = interface.signal;
                    }
                }
            }
            LinkKind::Wired => {
                state.ethernet = true;
                if interface.up && interface.carrier {
                    state.ethernet_up = true;
                }
            }
            LinkKind::Other => {}
        }
        state.interfaces.push(interface);
    }
    state.interfaces.sort_by(|a, b| a.name.cmp(&b.name));

    let (bluetooth, bluetooth_on) = read_bluetooth(root);
    state.bluetooth = bluetooth;
    state.bluetooth_on = bluetooth_on;
    state.wifi_on = wifi_radio_on(root, &state);

    state
}

fn read_interfaces(root: &Path) -> Vec<Interface> {
    let net = root.join("sys/class/net");
    let Ok(entries) = std::fs::read_dir(&net) else {
        return Vec::new();
    };

    let wireless_stats = read_proc_wireless(root);
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name == "lo" {
            continue;
        }
        let path = entry.path();
        let kind = link_kind(&path);
        if kind == LinkKind::Other {
            continue;
        }

        let operstate = read_trimmed(&path.join("operstate")).unwrap_or_default();
        let carrier = read_trimmed(&path.join("carrier"))
            .map(|value| value == "1")
            .unwrap_or_else(|| operstate == "up");
        let up = operstate == "up";

        let (ssid, signal) = if kind == LinkKind::Wifi {
            let ssid = read_ssid(&name);
            let signal = wireless_stats.get(&name).copied();
            (ssid, signal)
        } else {
            (None, None)
        };

        out.push(Interface {
            name,
            kind,
            up,
            carrier,
            ssid,
            signal,
        });
    }
    out
}

/// Whether an interface is wireless, wired, or neither.
///
/// `wireless/` and `phy80211/` are the kernel's own markers for a wireless
/// device; they are present for both the old wireless-extensions drivers and
/// modern `mac80211` ones. A wired interface is one with a `device/` link whose
/// name does not start with `wl`, which covers `eth0`, `enp3s0`, `eno1` and the
/// rest of the predictable-name zoo.
fn link_kind(path: &Path) -> LinkKind {
    if path.join("wireless").exists() || path.join("phy80211").exists() {
        return LinkKind::Wifi;
    }
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();
    if name.starts_with("wl") {
        return LinkKind::Wifi;
    }
    let looks_wired =
        name.starts_with("en") || name.starts_with("eth") || path.join("device").exists();
    if looks_wired {
        LinkKind::Wired
    } else {
        LinkKind::Other
    }
}

fn read_trimmed(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|value| value.trim().to_string())
}

/// Link quality per interface from `/proc/net/wireless`.
///
/// The third column is the driver's link quality, on the 0..70 scale the
/// wireless extensions define; anything above 70 is reported as a full signal.
fn read_proc_wireless(root: &Path) -> std::collections::HashMap<String, u8> {
    let mut out = std::collections::HashMap::new();
    let Ok(text) = std::fs::read_to_string(root.join("proc/net/wireless")) else {
        return out;
    };
    for line in text.lines().skip(2) {
        let mut parts = line.split(':');
        let Some(name) = parts.next() else { continue };
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let Some(rest) = parts.next() else { continue };
        let quality = rest
            .split_whitespace()
            .nth(1)
            .and_then(|value| value.trim_end_matches('.').parse::<f32>().ok());
        if let Some(quality) = quality {
            out.insert(
                name.to_string(),
                ((quality / 70.0) * 100.0).round().clamp(0.0, 100.0) as u8,
            );
        }
    }
    out
}

fn read_bluetooth(root: &Path) -> (bool, bool) {
    let bluetooth_dir = root.join("sys/class/bluetooth");
    let present = std::fs::read_dir(&bluetooth_dir)
        .map(|entries| {
            entries
                .flatten()
                .any(|entry| entry.file_name().to_string_lossy().starts_with("hci"))
        })
        .unwrap_or(false);
    if !present {
        // No adapter, so nothing is switched on. `bluetooth_on` only means
        // anything when there is a radio to switch.
        return (false, false);
    }
    (true, bluetooth_unblocked(root))
}

/// Whether any rfkill switch blocks Bluetooth.
///
/// `rfkill`'s `type` file is the only way to tell a Bluetooth switch from a
/// Wi-Fi one; a machine with no rfkill at all is assumed unblocked, because
/// there is nothing that could have blocked it.
fn bluetooth_unblocked(root: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(root.join("sys/class/rfkill")) else {
        return true;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let kind = read_trimmed(&path.join("type")).unwrap_or_default();
        if kind != "bluetooth" {
            continue;
        }
        let blocked = |name: &str| {
            read_trimmed(&path.join(name))
                .map(|value| value != "0")
                .unwrap_or(false)
        };
        if blocked("soft") || blocked("hard") {
            return false;
        }
    }
    true
}

/// Whether the wireless radio is switched on.
///
/// A Wi-Fi rfkill switch is the authority when there is one: it is what the
/// hardware key and `rfkill block wifi` act on, and an interface that is
/// administratively down while the radio is on is a different thing from a
/// radio that is switched off. A driver with no rfkill entry falls back to the
/// interface's own state, and a machine with no wireless interface at all is
/// off.
fn wifi_radio_on(root: &Path, state: &NetworkState) -> bool {
    if !state.wifi {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(root.join("sys/class/rfkill")) else {
        return state
            .wireless()
            .is_some_and(|interface| interface.up || interface.carrier);
    };
    let mut found = false;
    for entry in entries.flatten() {
        let path = entry.path();
        let kind = read_trimmed(&path.join("type")).unwrap_or_default();
        if kind != "wlan" && kind != "wifi" {
            continue;
        }
        found = true;
        let blocked = |name: &str| {
            read_trimmed(&path.join(name))
                .map(|value| value != "0")
                .unwrap_or(false)
        };
        if blocked("hard") {
            return false;
        }
        if blocked("soft") {
            // A soft block is "the radio is off"; the next entry cannot undo it.
            return false;
        }
    }
    if found {
        return true;
    }
    state
        .wireless()
        .is_some_and(|interface| interface.up || interface.carrier)
}

/// The SSID an interface is joined to, via the wireless-extensions ioctl.
///
/// This is the only part of the network state that sysfs does not carry. It is
/// one `ioctl` on an `AF_INET` datagram socket: no process, no D-Bus, no
/// dependency. A driver that does not implement it (or an interface that is not
/// associated) returns nothing, and the bar simply shows "connected".
#[cfg(target_os = "linux")]
pub fn read_ssid(interface: &str) -> Option<String> {
    /// `SIOCGIWESSID` from `linux/wireless.h`.
    const SIOCGIWESSID: libc::c_ulong = 0x8B1B;
    const IFNAMSIZ: usize = 16;

    #[repr(C)]
    struct IwPoint {
        pointer: *mut libc::c_char,
        length: u16,
        flags: u16,
    }

    #[repr(C)]
    struct IwReq {
        name: [libc::c_char; IFNAMSIZ],
        essid: IwPoint,
    }

    if interface.len() >= IFNAMSIZ || interface.is_empty() {
        return None;
    }

    // SAFETY: the socket is closed before returning, and every pointer handed to
    // the ioctl points at a live local buffer of the length given alongside it.
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0);
        if fd < 0 {
            return None;
        }

        let mut buffer = [0u8; 32];
        let mut request = IwReq {
            name: [0; IFNAMSIZ],
            essid: IwPoint {
                pointer: buffer.as_mut_ptr().cast(),
                length: buffer.len() as u16,
                flags: 0,
            },
        };
        for (slot, byte) in request.name.iter_mut().zip(interface.bytes()) {
            *slot = byte as libc::c_char;
        }

        let result = libc::ioctl(fd, SIOCGIWESSID, &mut request as *mut IwReq);
        libc::close(fd);
        if result < 0 {
            return None;
        }

        let length = usize::from(request.essid.length).min(buffer.len());
        if length == 0 {
            return None;
        }
        let name = String::from_utf8_lossy(&buffer[..length])
            .trim()
            .to_string();
        (!name.is_empty()).then_some(name)
    }
}

#[cfg(not(target_os = "linux"))]
pub fn read_ssid(_interface: &str) -> Option<String> {
    None
}

/// A fixture tree for the tests, so the parsers can be exercised without the
/// machine's real hardware.
#[cfg(test)]
fn fixture(files: &[(&str, &str)]) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!(
        "maverick-net-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        if let Some(parent) = full.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&full, contents);
    }
    root
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A state with one interface of each kind, for the command builders, which
    /// only read names and flags.
    fn mixed() -> NetworkState {
        let interface = |name: &str, kind, up, carrier| Interface {
            name: name.to_string(),
            kind,
            up,
            carrier,
            ssid: (kind == LinkKind::Wifi && carrier).then(|| "home".to_string()),
            signal: (kind == LinkKind::Wifi && carrier).then_some(70),
        };
        NetworkState {
            interfaces: vec![
                interface("enp3s0", LinkKind::Wired, true, true),
                interface("enp3s1", LinkKind::Wired, false, false),
                interface("wlan0", LinkKind::Wifi, true, true),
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

    #[test]
    fn switching_wifi_off_tries_the_session_manager_then_the_kernel() {
        let line = wifi_toggle(&mixed()).expect("a command");
        // The order matters: polkit first, so a normal session does not need
        // root, and the kernel last so a machine without NetworkManager is not
        // left with a dead click.
        let off = line.find("nmcli radio wifi off").expect("nmcli first");
        let rfkill = line.find("rfkill block wifi").expect("rfkill second");
        let link = line.find("ip link set dev 'wlan0' down").expect("ip last");
        assert!(off < rfkill && rfkill < link, "wrong order: {line}");
    }

    #[test]
    fn switching_wifi_on_undoes_exactly_what_off_did() {
        let mut state = mixed();
        state.wifi_on = false;
        state.wifi_connected = false;
        let line = wifi_toggle(&state).expect("a command");
        assert!(line.contains("nmcli radio wifi on"), "{line}");
        assert!(line.contains("rfkill unblock wifi"), "{line}");
        assert!(line.contains("ip link set dev 'wlan0' up"), "{line}");
    }

    #[test]
    fn the_wired_toggle_acts_on_the_port_the_icon_reports() {
        // enp3s1 is down and unplugged; the click must not switch off the port
        // that is carrying traffic, and must not switch on the wrong one.
        let mut state = mixed();
        let line = ethernet_toggle(&state).expect("a command");
        assert!(line.contains("'enp3s0'"), "the connected port: {line}");
        assert!(line.contains("nmcli device disconnect"), "{line}");
        assert!(line.contains("ip link set dev 'enp3s0' down"), "{line}");

        // With nothing connected, the first interface is the one to bring up.
        state.interfaces[0].up = false;
        state.interfaces[0].carrier = false;
        let line = ethernet_toggle(&state).expect("a command");
        assert!(line.contains("'enp3s0'"), "{line}");
        assert!(line.contains("ip link set dev 'enp3s0' up"), "{line}");
        assert!(line.contains("nmcli device connect"), "{line}");
    }

    #[test]
    fn a_machine_with_no_wired_port_has_no_wired_toggle() {
        let mut state = mixed();
        state
            .interfaces
            .retain(|interface| interface.kind != LinkKind::Wired);
        assert_eq!(ethernet_toggle(&state), None);
    }

    #[test]
    fn the_bluetooth_switch_is_the_one_the_hardware_key_flips() {
        // The argument is the current state, so the command is the opposite of
        // it: a second click undoes the first.
        assert_eq!(bluetooth_toggle(true), "rfkill block bluetooth");
        assert_eq!(bluetooth_toggle(false), "rfkill unblock bluetooth");
    }

    #[test]
    fn an_interface_name_cannot_close_the_shell_quote() {
        // Kernel names cannot contain a quote, but the value still ends up in a
        // shell command line, so it is stripped rather than trusted.
        assert_eq!(quote("wlan0"), "'wlan0'");
        assert_eq!(quote("w'lan0"), "'wlan0'");
        assert_eq!(quote("a b"), "'a b'");
    }

    #[test]
    fn the_wifi_radio_is_read_from_rfkill_not_from_the_association() {
        // A radio that is switched off has no association, so `wifi_connected`
        // alone would report "off" for an interface that is merely idle. The
        // rfkill switch is what the toggle acts on, so it is what the click
        // must be decided from.
        let root = fixture(&[
            ("sys/class/net/wlan0/operstate", "down\n"),
            ("sys/class/net/wlan0/wireless/", ""),
            ("sys/class/rfkill/rfkill0/type", "wlan\n"),
            ("sys/class/rfkill/rfkill0/soft", "0\n"),
            ("sys/class/rfkill/rfkill0/hard", "0\n"),
        ]);
        let state = read_state(&root);
        assert!(state.wifi);
        assert!(state.wifi_on, "the radio is on although nothing is joined");
        assert!(!state.wifi_connected);
        let _ = std::fs::remove_dir_all(&root);

        let root = fixture(&[
            ("sys/class/net/wlan0/operstate", "down\n"),
            ("sys/class/net/wlan0/wireless/", ""),
            ("sys/class/rfkill/rfkill0/type", "wlan\n"),
            ("sys/class/rfkill/rfkill0/soft", "1\n"),
            ("sys/class/rfkill/rfkill0/hard", "0\n"),
        ]);
        let state = read_state(&root);
        assert!(!state.wifi_on, "a soft block is the radio switched off");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_wired_link_with_a_carrier_is_up() {
        let root = fixture(&[
            ("sys/class/net/eth0/operstate", "up\n"),
            ("sys/class/net/eth0/carrier", "1\n"),
            ("sys/class/net/eth0/device/uevent", ""),
        ]);
        let state = read_state(&root);
        assert!(state.ethernet);
        assert!(state.ethernet_up);
        assert!(!state.wifi);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_wired_link_without_a_carrier_is_present_but_down() {
        let root = fixture(&[
            ("sys/class/net/enp3s0/operstate", "down\n"),
            ("sys/class/net/enp3s0/carrier", "0\n"),
            ("sys/class/net/enp3s0/device/uevent", ""),
        ]);
        let state = read_state(&root);
        assert!(state.ethernet, "the interface is there");
        assert!(!state.ethernet_up, "but nothing is plugged in");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_wireless_interface_is_found_by_its_kernel_marker() {
        let root = fixture(&[
            ("sys/class/net/wlan0/operstate", "up\n"),
            ("sys/class/net/wlan0/carrier", "1\n"),
            ("sys/class/net/wlan0/wireless/", ""),
            (
                "proc/net/wireless",
                "Inter-| sta-|   Quality\n face | tus |\nwlan0: 0000   56.  -54.  -256\n",
            ),
        ]);
        let state = read_state(&root);
        assert!(state.wifi);
        assert!(state.wifi_connected);
        assert_eq!(state.signal, Some(80), "56/70 is 80%");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn loopback_and_unknown_links_are_left_out() {
        let root = fixture(&[
            ("sys/class/net/lo/operstate", "unknown\n"),
            ("sys/class/net/docker0/operstate", "down\n"),
        ]);
        let state = read_state(&root);
        assert!(state.interfaces.is_empty());
        assert!(!state.ethernet);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn bluetooth_presence_and_rfkill_are_read_from_sysfs() {
        let blocked = fixture(&[
            ("sys/class/bluetooth/hci0/address", "00:00:00:00:00:00\n"),
            ("sys/class/rfkill/rfkill0/type", "bluetooth\n"),
            ("sys/class/rfkill/rfkill0/soft", "1\n"),
            ("sys/class/rfkill/rfkill0/hard", "0\n"),
        ]);
        let state = read_state(&blocked);
        assert!(state.bluetooth);
        assert!(!state.bluetooth_on, "a soft block turns the radio off");
        let _ = std::fs::remove_dir_all(&blocked);

        let open = fixture(&[
            ("sys/class/bluetooth/hci0/address", "00:00:00:00:00:00\n"),
            ("sys/class/rfkill/rfkill0/type", "bluetooth\n"),
            ("sys/class/rfkill/rfkill0/soft", "0\n"),
            ("sys/class/rfkill/rfkill0/hard", "0\n"),
        ]);
        let state = read_state(&open);
        assert!(state.bluetooth_on);
        let _ = std::fs::remove_dir_all(&open);
    }

    #[test]
    fn no_bluetooth_adapter_means_no_bluetooth() {
        let root = fixture(&[("sys/class/net/eth0/operstate", "up\n")]);
        let state = read_state(&root);
        assert!(!state.bluetooth);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_machine_with_no_sysfs_reports_nothing() {
        let state = read_state(Path::new("/nonexistent-maverick-root"));
        assert_eq!(state, NetworkState::default());
    }

    #[test]
    fn reading_an_interface_that_does_not_exist_yields_no_ssid() {
        // The ioctl fails for a name the kernel does not know, which is the
        // graceful answer rather than a panic.
        assert_eq!(read_ssid("maverick-nonexistent0"), None);
        assert_eq!(read_ssid(""), None);
        // A name at the interface-name limit cannot be a real interface.
        assert_eq!(read_ssid("aaaaaaaaaaaaaaaaaaaa"), None);
    }
}
