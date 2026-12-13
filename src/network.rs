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

    /// Re-read now, for a click that should not wait for the next poll.
    pub fn refresh(&self) {
        let state = read_state(Path::new("/"));
        publish(&self.shared, state);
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
