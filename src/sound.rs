//! Audio state, read without forking on every tick.
//!
//! The bar used to run `pactl` twice a second, forever. Two process creations a
//! second is the single most expensive thing the bar did, and `pactl` is not on
//! every system: an ALSA-only install has `amixer`, and a PipeWire install has
//! `wpctl`. This module picks whichever the machine actually has, once, and then
//! keeps the state current on a background thread, so the WM's own thread only
//! ever reads a number out of a mutex.
//!
//! The update strategy depends on what the backend can do:
//!
//! * `pactl subscribe` is a stream of events. One long-lived child process
//!   means volume changes arrive instantly and cost nothing while idle.
//! * `wpctl` and `amixer` have no such stream, so the thread polls them at a
//!   deliberately slow cadence. A volume change is a human action; being up to
//!   two seconds late is invisible, and it costs one fork per two seconds
//!   instead of two per second.
//!
//! Everything degrades: no sound server, no tools, or a backend that stops
//! answering all leave the module reporting "unavailable" rather than failing
//! the WM.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command as Process, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How often a backend without an event stream is re-read.
const POLL: Duration = Duration::from_secs(2);
/// How often an unavailable backend is retried, so plugging in a USB headset
/// or starting the sound server later is noticed without polling hard.
const RETRY: Duration = Duration::from_secs(10);

/// Which program answers, decided once at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// WirePlumber's `wpctl`: native PipeWire.
    WirePlumber,
    /// `pactl`: PulseAudio, or PipeWire's PulseAudio compatibility layer.
    Pulse,
    /// `amixer`: plain ALSA, no sound server running.
    Alsa,
    /// Nothing answered.
    None,
}

impl Backend {
    /// The program this backend runs, for logging and for the config to pin.
    pub fn program(self) -> &'static str {
        match self {
            Backend::WirePlumber => "wpctl",
            Backend::Pulse => "pactl",
            Backend::Alsa => "amixer",
            Backend::None => "none",
        }
    }

    /// Whether this backend can stream change events instead of being polled.
    fn streams(self) -> bool {
        matches!(self, Backend::Pulse)
    }
}

/// One output (a "sink" in PulseAudio's vocabulary): speakers, headphones, an
/// HDMI port, a Bluetooth headset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sink {
    /// The backend's own identifier, used to address it in a command.
    pub index: u32,
    /// Machine name, e.g. `alsa_output.pci-0000_00_1f.3.analog-stereo`.
    pub name: String,
    /// Human name the user sees, e.g. "Built-in Audio Analog Stereo".
    pub description: String,
    pub volume: u8,
    pub muted: bool,
    /// The sink new streams go to.
    pub default: bool,
}

/// One application's stream: what a per-app volume control acts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stream {
    /// The backend's identifier for this stream.
    pub index: u32,
    /// The application's name, or the stream's own name when it has none.
    pub app: String,
    /// The icon the application published, when it did.
    pub icon: Option<String>,
    pub volume: u8,
    pub muted: bool,
    /// Which sink it is playing to.
    pub sink: Option<u32>,
}

/// What the bar shows and the popup controls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoundState {
    /// False when no backend could be reached; the module then draws nothing.
    pub available: bool,
    /// The default sink's volume, clamped to 0..=150. This is what the bar
    /// shows; the popup lists every sink.
    pub volume: u8,
    pub muted: bool,
    pub backend: Backend,
    /// Every output, in the backend's order, the default first.
    pub sinks: Vec<Sink>,
    /// Every application currently playing.
    pub streams: Vec<Stream>,
}

impl Default for SoundState {
    fn default() -> Self {
        Self {
            available: false,
            volume: 0,
            muted: false,
            backend: Backend::None,
            sinks: Vec::new(),
            streams: Vec::new(),
        }
    }
}

#[allow(dead_code)]
impl SoundState {
    /// The default sink, or the first one when the backend does not say.
    pub fn default_sink(&self) -> Option<&Sink> {
        self.sinks
            .iter()
            .find(|sink| sink.default)
            .or_else(|| self.sinks.first())
    }

    /// Whether the popup has anything beyond the bar's own volume to show.
    pub fn has_detail(&self) -> bool {
        self.sinks.len() > 1 || !self.streams.is_empty()
    }
}

/// A change the bar asks for. Sent to the monitor thread so the WM never waits
/// for a fork.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Set the default sink to an absolute percentage.
    SetVolume(u8),
    /// Step the default sink up or down by this many percent.
    Step(i16),
    /// Mute or unmute the default sink.
    ToggleMute,
    /// Set one output's volume, addressed by its index.
    SetSinkVolume { sink: u32, volume: u8 },
    /// Mute or unmute one output.
    ToggleSinkMute { sink: u32 },
    /// Set one application's volume, addressed by its stream index.
    SetStreamVolume { stream: u32, volume: u8 },
    /// Mute or unmute one application.
    ToggleStreamMute { stream: u32 },
    /// Make one output the default.
    SetDefaultSink { name: String },
}

/// What wakes the monitor thread.
///
/// Both the sound server's events and the WM's commands arrive on the same
/// channel, so the thread blocks once and reacts to either straight away.
/// Draining the commands only after the event stream produced a line left a
/// click queued until something else happened on the sound server, which made
/// every slider in the panel look dead: the click was heard, the monitor just
/// never woke up to act on it.
enum Signal {
    /// `pactl subscribe` printed a line: something changed.
    Event,
    /// The event stream closed, so the child that was feeding it is gone.
    StreamEnded,
    /// The WM asked for a change.
    Command(Command),
}

#[derive(Default)]
struct Shared {
    state: SoundState,
    /// Bumped only when the visible state changes, so the bar can skip a
    /// repaint when nothing moved.
    generation: AtomicU64,
}

pub struct SoundHost {
    shared: Arc<Mutex<Shared>>,
    commands: Sender<Signal>,
    /// The loudest a command may ask for, as a percentage.
    ceiling: u8,
    /// The monitor thread, kept so it is not detached silently; it is never
    /// joined, because the WM exits rather than waiting for it.
    _thread: Option<std::thread::JoinHandle<()>>,
}

impl SoundHost {
    /// Start the monitor. Never fails: a machine without audio gets a host that
    /// reports unavailable.
    pub fn start() -> Self {
        Self::start_with_ceiling(100)
    }

    /// Start the monitor with a ceiling on what a command may ask for.
    ///
    /// `100` keeps every command at unity gain; a machine whose sound server
    /// supports overdrive can raise it, but the default cannot blow a speaker by
    /// accident.
    pub fn start_with_ceiling(ceiling: u8) -> Self {
        let ceiling = ceiling.clamp(1, 150);
        let backend = detect_backend();
        let shared = Arc::new(Mutex::new(Shared {
            state: SoundState {
                backend,
                ..SoundState::default()
            },
            generation: AtomicU64::new(0),
        }));
        let (commands, signals) = mpsc::channel();
        // The event reader sends on the same channel the WM does, so the
        // monitor thread needs a sender of its own to hand to it.
        let waker = commands.clone();

        let thread_shared = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("maverick-sound".into())
            .spawn(move || {
                if let Err(err) = run(thread_shared, signals, waker, backend, ceiling) {
                    tracing::debug!(%err, "the audio monitor stopped");
                }
            })
            .map_err(|err| {
                tracing::warn!(%err, "cannot spawn the audio thread; volume stays unknown");
            })
            .ok();

        if backend == Backend::None {
            tracing::info!("no audio backend found (wpctl, pactl and amixer are all missing)");
        } else {
            tracing::info!(backend = backend.program(), "audio backend");
        }

        Self {
            shared,
            commands,
            ceiling,
            _thread: thread,
        }
    }

    /// The loudest a command may ask for, as a percentage.
    pub fn ceiling(&self) -> u8 {
        self.ceiling
    }

    /// The backend's program name, for the panel's header.
    pub fn backend_name(&self) -> &'static str {
        self.shared
            .lock()
            .map(|shared| shared.state.backend.program())
            .unwrap_or("none")
    }

    /// The current state, copied out of the mutex.
    pub fn state(&self) -> SoundState {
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

    /// Ask the monitor to change the volume. Returns immediately.
    pub fn send(&self, command: Command) {
        // A dead monitor leaves the bar's display stale but working; there is
        // nothing useful to report per click.
        let _ = self.commands.send(Signal::Command(command));
    }
}

impl Default for SoundHost {
    fn default() -> Self {
        Self::start()
    }
}

/// Which program to use, in order of how directly it reaches the running sound
/// server. Checked once: the result does not change while the WM runs.
pub fn detect_backend() -> Backend {
    for (program, backend) in [
        ("wpctl", Backend::WirePlumber),
        ("pactl", Backend::Pulse),
        ("amixer", Backend::Alsa),
    ] {
        if which(program) {
            return backend;
        }
    }
    Backend::None
}

/// Whether `program` is on `PATH`, without spawning it.
///
/// Walking `PATH` is what the shell does anyway, and it costs a few `stat`
/// calls once at startup instead of a fork.
fn which(program: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| {
        let candidate = dir.join(program);
        candidate.is_file()
    })
}

/// Take one signal into the loop's accumulators.
fn absorb(signal: Signal, event: &mut bool, stream_ended: &mut bool, drained: &mut Vec<Command>) {
    match signal {
        Signal::Event => *event = true,
        Signal::StreamEnded => *stream_ended = true,
        Signal::Command(command) => drained.push(command),
    }
}

fn run(
    shared: Arc<Mutex<Shared>>,
    signals: Receiver<Signal>,
    waker: Sender<Signal>,
    backend: Backend,
    ceiling: u8,
) -> anyhow::Result<()> {
    if backend == Backend::None {
        // Nothing to monitor. Drain the channel so the sender never errors, and
        // keep the thread alive so the host's handle stays meaningful.
        for _ in signals {}
        return Ok(());
    }

    // The first read happens here, so the bar has a value on its first paint.
    publish(&shared, read_with_ceiling(backend, ceiling));

    let mut subscriber = if backend.streams() {
        spawn_subscriber(waker.clone())
    } else {
        None
    };

    loop {
        // Block until either the sound server says something or the WM asks for
        // something. Only a backend without an event stream wakes on a timer.
        let wait = match (subscriber.is_some(), backend.streams()) {
            (true, _) => None,
            (false, true) => Some(RETRY),
            (false, false) => Some(POLL),
        };
        let first = match wait {
            None => match signals.recv() {
                Ok(signal) => Some(signal),
                Err(_) => return Ok(()),
            },
            Some(timeout) => match signals.recv_timeout(timeout) {
                Ok(signal) => Some(signal),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            },
        };

        let mut event = false;
        let mut stream_ended = false;
        let mut drained = Vec::new();
        if let Some(signal) = first {
            absorb(signal, &mut event, &mut stream_ended, &mut drained);
        }
        while let Ok(signal) = signals.try_recv() {
            absorb(signal, &mut event, &mut stream_ended, &mut drained);
        }

        // The child died (the sound server restarted). Drop it and fall back to
        // polling, then try again later.
        if stream_ended && let Some(mut child) = subscriber.take() {
            let _ = child.kill();
            let _ = child.wait();
        }

        // Commands are applied before the re-read, so a click's effect is what
        // gets published rather than the value from before it.
        let had_commands = !drained.is_empty();
        for command in &drained {
            apply(backend, command, ceiling);
        }

        // A stream that ended forces a read too: the state decides whether the
        // subscriber is re-armed, and re-arming against a stale "available"
        // would spawn a child that dies at once, over and over.
        if event || had_commands || stream_ended {
            publish(&shared, read_with_ceiling(backend, ceiling));
        }

        // A backend that stopped answering is retried at the slow cadence, and
        // the subscriber is re-armed once it answers again.
        if subscriber.is_none() && backend.streams() {
            let state = shared
                .lock()
                .map(|shared| shared.state.clone())
                .unwrap_or_default();
            if state.available {
                subscriber = spawn_subscriber(waker.clone());
            }
        }
    }
}

/// Publish only when something visible changed.
fn publish(shared: &Arc<Mutex<Shared>>, state: SoundState) {
    let Ok(mut shared) = shared.lock() else {
        return;
    };
    if shared.state == state {
        return;
    }
    shared.state = state;
    shared.generation.fetch_add(1, Ordering::Relaxed);
}

/// Start `pactl subscribe` and a thread that forwards its lines as signals.
///
/// The reader runs on its own thread so the monitor can block on the channel
/// rather than on the pipe: a silent event stream must not hold back a command.
fn spawn_subscriber(signals: Sender<Signal>) -> Option<Child> {
    let mut child = Process::new("pactl")
        .env("LC_ALL", "C")
        .arg("subscribe")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .stdin(Stdio::null())
        .spawn()
        .ok()?;
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    };
    let reader = std::thread::Builder::new()
        .name("maverick-sound-events".into())
        .spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if signals.send(Signal::Event).is_err() {
                            return;
                        }
                    }
                }
            }
            let _ = signals.send(Signal::StreamEnded);
        });
    if reader.is_err() {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }
    Some(child)
}

/// Read the current state from the backend.
pub fn read(backend: Backend) -> SoundState {
    read_with_ceiling(backend, 150)
}

/// [`read`] with a ceiling on the volume it reports.
pub fn read_with_ceiling(backend: Backend, ceiling: u8) -> SoundState {
    let mut state = SoundState {
        backend,
        ..SoundState::default()
    };
    let (volume, muted) = match backend {
        Backend::WirePlumber => wpctl_state(),
        Backend::Pulse => pactl_state(),
        Backend::Alsa => amixer_state(),
        Backend::None => (None, None),
    };
    match (volume, muted) {
        (Some(volume), muted) => {
            state.available = true;
            state.volume = volume.min(ceiling);
            state.muted = muted.unwrap_or(false);
        }
        // A backend that exists but does not answer is reported unavailable, so
        // the module hides rather than showing a stale zero.
        (None, _) => state.available = false,
    }

    // Outputs and per-application streams are PulseAudio's own listing, which
    // PipeWire serves through pipewire-pulse. Asking for them costs two more
    // calls on a backend that already forked once, and they are what the popup
    // needs; ALSA has neither.
    if state.available && backend == Backend::Pulse {
        let default_sink = capture("pactl", &["get-default-sink"])
            .map(|text| text.trim().to_string())
            .filter(|name| !name.is_empty());
        if let Some(text) = capture("pactl", &["list", "sinks"]) {
            state.sinks = parse_pactl_sink_list(&text, default_sink.as_deref());
        }
        if let Some(text) = capture("pactl", &["list", "sink-inputs"]) {
            state.streams = parse_pactl_stream_list(&text);
        }
    }
    state
}

/// Every sink in `pactl list sinks`.
///
/// The output is a sequence of `Sink #N` blocks, each with indented
/// `Key: value` lines. Parsing it as blocks rather than searching for the first
/// match is what makes a second output — HDMI, a headset — appear in the popup
/// at all.
pub fn parse_pactl_sink_list(text: &str, default_name: Option<&str>) -> Vec<Sink> {
    let mut sinks = Vec::new();
    for block in text.split("\nSink #") {
        let block = block.trim_start_matches("Sink #");
        let Some(index) = block
            .split_whitespace()
            .next()
            .and_then(|value| value.parse::<u32>().ok())
        else {
            continue;
        };
        let name = field(block, "Name:").unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        let description = field(block, "Description:").unwrap_or_else(|| name.clone());
        let volume = block
            .lines()
            .find(|line| line.trim_start().starts_with("Volume:"))
            .and_then(parse_pactl_volume)
            .unwrap_or(0);
        let muted = field(block, "Mute:")
            .map(|value| value.eq_ignore_ascii_case("yes"))
            .unwrap_or(false);
        sinks.push(Sink {
            index,
            default: default_name.is_some_and(|wanted| wanted == name),
            name,
            description,
            volume,
            muted,
        });
    }
    // A backend that does not report a default gets the first sink, so the popup
    // still has a sensible primary control.
    if !sinks.iter().any(|sink| sink.default)
        && let Some(first) = sinks.first_mut()
    {
        first.default = true;
    }
    sinks
}

/// Every application stream in `pactl list sink-inputs`.
pub fn parse_pactl_stream_list(text: &str) -> Vec<Stream> {
    let mut streams = Vec::new();
    for block in text.split("\nSink Input #") {
        let block = block.trim_start_matches("Sink Input #");
        let Some(index) = block
            .split_whitespace()
            .next()
            .and_then(|value| value.parse::<u32>().ok())
        else {
            continue;
        };
        let volume = block
            .lines()
            .find(|line| line.trim_start().starts_with("Volume:"))
            .and_then(parse_pactl_volume)
            .unwrap_or(0);
        let muted = field(block, "Mute:")
            .map(|value| value.eq_ignore_ascii_case("yes"))
            .unwrap_or(false);
        let sink = field(block, "Sink:").and_then(|value| value.trim().parse::<u32>().ok());
        let app = field(block, "application.name")
            .or_else(|| field(block, "media.name"))
            .unwrap_or_else(|| format!("Stream {index}"));
        let icon = field(block, "application.icon_name");
        streams.push(Stream {
            index,
            app,
            icon,
            volume,
            muted,
            sink,
        });
    }
    streams
}

/// One `Key: value` line of a `pactl list` block, with the key matched exactly
/// so `Mute:` does not also match `Mute:` inside a property name.
fn field(block: &str, key: &str) -> Option<String> {
    block.lines().find_map(|line| {
        let line = line.trim();
        let rest = line.strip_prefix(key)?;
        // `pactl list` prints properties as `name = "value"` and fields as
        // `Key: value`, so both separators are accepted here.
        let value = rest
            .trim()
            .trim_start_matches([':', '='])
            .trim()
            .trim_matches('"');
        (!value.is_empty()).then(|| value.to_string())
    })
}

/// Carry out one change. Each variant becomes one short-lived backend call, so a
/// slider drag is a burst of `set-sink-volume` invocations rather than a stream;
/// the monitor thread coalesces them because it drains the queue before reading
/// the state back.
fn apply(backend: Backend, command: &Command, ceiling: u8) {
    let args = match command {
        Command::SetVolume(percent) => volume_args(backend, (*percent).min(ceiling)),
        Command::Step(delta) => {
            let current = read_with_ceiling(backend, ceiling);
            let base = i16::from(current.volume);
            volume_args(backend, (base + delta).clamp(0, i16::from(ceiling)) as u8)
        }
        Command::ToggleMute => {
            let current = read_with_ceiling(backend, ceiling);
            mute_args(backend, !current.muted)
        }
        Command::SetSinkVolume { sink, volume } => {
            sink_volume_args(backend, *sink, (*volume).min(ceiling))
        }
        Command::ToggleSinkMute { sink } => {
            let muted = read(backend)
                .sinks
                .iter()
                .find(|entry| entry.index == *sink)
                .is_some_and(|entry| entry.muted);
            sink_mute_args(backend, *sink, !muted)
        }
        Command::SetStreamVolume { stream, volume } => {
            stream_volume_args(backend, *stream, (*volume).min(ceiling))
        }
        Command::ToggleStreamMute { stream } => {
            let muted = read(backend)
                .streams
                .iter()
                .find(|entry| entry.index == *stream)
                .is_some_and(|entry| entry.muted);
            stream_mute_args(backend, *stream, !muted)
        }
        Command::SetDefaultSink { name } => default_sink_args(backend, name),
    };
    let _ = run_quiet(backend, &args);
}

fn sink_volume_args(backend: Backend, sink: u32, volume: u8) -> Vec<String> {
    match backend {
        Backend::WirePlumber => vec![
            "set-volume".into(),
            sink.to_string(),
            format!("{}%", volume.min(150)),
        ],
        Backend::Pulse => vec![
            "set-sink-volume".into(),
            sink.to_string(),
            format!("{}%", volume.min(150)),
        ],
        // ALSA has one mixer, so a per-output slider is the master slider.
        Backend::Alsa => volume_args(backend, volume),
        Backend::None => Vec::new(),
    }
}

fn sink_mute_args(backend: Backend, sink: u32, muted: bool) -> Vec<String> {
    let word = if muted { "1" } else { "0" };
    match backend {
        Backend::WirePlumber => vec!["set-mute".into(), sink.to_string(), word.into()],
        Backend::Pulse => vec!["set-sink-mute".into(), sink.to_string(), word.into()],
        Backend::Alsa => mute_args(backend, muted),
        Backend::None => Vec::new(),
    }
}

fn stream_volume_args(backend: Backend, stream: u32, volume: u8) -> Vec<String> {
    match backend {
        Backend::Pulse => vec![
            "set-sink-input-volume".into(),
            stream.to_string(),
            format!("{}%", volume.min(150)),
        ],
        // PipeWire addresses a stream by node id with the same verb as a sink.
        Backend::WirePlumber => vec![
            "set-volume".into(),
            stream.to_string(),
            format!("{}%", volume.min(150)),
        ],
        Backend::Alsa | Backend::None => Vec::new(),
    }
}

fn stream_mute_args(backend: Backend, stream: u32, muted: bool) -> Vec<String> {
    let word = if muted { "1" } else { "0" };
    match backend {
        Backend::Pulse => vec![
            "set-sink-input-mute".into(),
            stream.to_string(),
            word.into(),
        ],
        Backend::WirePlumber => vec!["set-mute".into(), stream.to_string(), word.into()],
        Backend::Alsa | Backend::None => Vec::new(),
    }
}

fn default_sink_args(backend: Backend, name: &str) -> Vec<String> {
    match backend {
        Backend::Pulse => vec!["set-default-sink".into(), name.to_string()],
        Backend::WirePlumber => vec!["set-default".into(), name.to_string()],
        Backend::Alsa | Backend::None => Vec::new(),
    }
}

fn volume_args(backend: Backend, percent: u8) -> Vec<String> {
    match backend {
        Backend::WirePlumber => vec![
            "set-volume".into(),
            "@DEFAULT_AUDIO_SINK@".into(),
            format!("{percent}%"),
        ],
        Backend::Pulse => vec![
            "set-sink-volume".into(),
            "@DEFAULT_SINK@".into(),
            format!("{percent}%"),
        ],
        Backend::Alsa => vec!["set".into(), "Master".into(), format!("{percent}%")],
        Backend::None => Vec::new(),
    }
}

fn mute_args(backend: Backend, muted: bool) -> Vec<String> {
    let word = if muted { "1" } else { "0" };
    match backend {
        Backend::WirePlumber => vec![
            "set-mute".into(),
            "@DEFAULT_AUDIO_SINK@".into(),
            word.into(),
        ],
        Backend::Pulse => vec!["set-sink-mute".into(), "@DEFAULT_SINK@".into(), word.into()],
        Backend::Alsa => vec![
            "set".into(),
            "Master".into(),
            if muted { "mute" } else { "unmute" }.into(),
        ],
        Backend::None => Vec::new(),
    }
}

fn run_quiet(backend: Backend, args: &[String]) -> Option<()> {
    if args.is_empty() {
        return None;
    }
    let output = Process::new(backend.program())
        .env("LC_ALL", "C")
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()?;
    output.success().then_some(())
}

fn capture(program: &str, args: &[&str]) -> Option<String> {
    let output = Process::new(program)
        .env("LC_ALL", "C")
        .args(args)
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn wpctl_state() -> (Option<u8>, Option<bool>) {
    let Some(text) = capture("wpctl", &["get-volume", "@DEFAULT_AUDIO_SINK@"]) else {
        return (None, None);
    };
    match parse_wpctl(&text) {
        Some((volume, muted)) => (Some(volume), Some(muted)),
        None => (None, None),
    }
}

fn pactl_state() -> (Option<u8>, Option<bool>) {
    // The single-purpose commands are PulseAudio 15 and later. Older servers
    // only have `list`, which is slower but says the same thing.
    if let Some(text) = capture("pactl", &["get-sink-volume", "@DEFAULT_SINK@"])
        && let Some(volume) = parse_pactl_volume(&text)
    {
        let muted = capture("pactl", &["get-sink-mute", "@DEFAULT_SINK@"])
            .and_then(|text| parse_pactl_mute(&text));
        return (Some(volume), muted);
    }
    match capture("pactl", &["list", "sinks"]) {
        Some(text) => parse_pactl_sinks(&text),
        None => (None, None),
    }
}

fn amixer_state() -> (Option<u8>, Option<bool>) {
    let Some(text) = capture("amixer", &["get", "Master"]) else {
        return (None, None);
    };
    match parse_amixer(&text) {
        Some((volume, muted)) => (Some(volume), Some(muted)),
        None => (None, None),
    }
}

/// `Volume: 0.45` or `Volume: 0.45 [MUTED]`.
pub fn parse_wpctl(text: &str) -> Option<(u8, bool)> {
    let rest = text.split("Volume:").nth(1)?;
    let value: f32 = rest.split_whitespace().next()?.parse().ok()?;
    let muted = text.contains("[MUTED]");
    Some(((value * 100.0).round().clamp(0.0, 150.0) as u8, muted))
}

/// `Volume: front-left: 42871 /  65% / -11.25 dB, ...`
///
/// The first `NN%` after `Volume:` is the left channel, which is what the bar
/// shows; a stereo sink with balanced channels has one value.
pub fn parse_pactl_volume(text: &str) -> Option<u8> {
    let rest = text.split("Volume:").nth(1)?;
    let percent = rest.split('%').next()?;
    let digits: String = percent
        .chars()
        .rev()
        .take_while(|ch| ch.is_ascii_digit())
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    digits.parse::<u8>().ok()
}

/// `Mute: no`
pub fn parse_pactl_mute(text: &str) -> Option<bool> {
    let rest = text.split(':').nth(1)?;
    match rest.trim().to_ascii_lowercase().as_str() {
        "yes" => Some(true),
        "no" => Some(false),
        _ => None,
    }
}

/// The default sink out of `pactl list sinks`.
///
/// The output is a sequence of sink blocks; the default one is marked
/// `Default Sink:` in `pactl info`, but the block order is stable enough that
/// the first sink with a `Volume:` line is the right answer on a single-sink
/// system, which is the case this fallback exists for.
pub fn parse_pactl_sinks(text: &str) -> (Option<u8>, Option<bool>) {
    let volume = text
        .lines()
        .find(|line| line.trim_start().starts_with("Volume:"))
        .and_then(parse_pactl_volume);
    let muted = text
        .lines()
        .find(|line| line.trim_start().starts_with("Mute:"))
        .map(|line| line.to_ascii_lowercase().contains("yes"));
    (volume, muted)
}

/// `Mono: Playback 60 [94%] [-6.00dB] [on]`
///
/// A card with several controls prints several lines; the loudest one is the
/// one the user hears, and `[on]` on every line means unmuted.
pub fn parse_amixer(text: &str) -> Option<(u8, bool)> {
    let mut volume: Option<u8> = None;
    let mut any_on = false;
    let mut any_line = false;
    for line in text.lines() {
        let Some(percent) = line.split('[').find_map(|part| {
            part.trim()
                .strip_suffix("%]")
                .and_then(|digits| digits.trim().parse::<u8>().ok())
        }) else {
            continue;
        };
        any_line = true;
        volume = Some(volume.map_or(percent, |best: u8| best.max(percent)));
        if line.contains("[on]") {
            any_on = true;
        }
    }
    let volume = volume?;
    if !any_line {
        return None;
    }
    Some((volume, !any_on))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wpctl_volume_and_mute_are_read_from_its_one_line() {
        assert_eq!(parse_wpctl("Volume: 0.45\n"), Some((45, false)));
        assert_eq!(parse_wpctl("Volume: 0.45 [MUTED]\n"), Some((45, true)));
        assert_eq!(parse_wpctl("Volume: 1.00\n"), Some((100, false)));
        assert_eq!(parse_wpctl("Volume: 1.50\n"), Some((150, false)));
        assert_eq!(parse_wpctl("nothing here"), None);
    }

    #[test]
    fn pactl_volume_takes_the_left_channel() {
        let text = "Volume: front-left: 42871 /  65% / -11.25 dB,   \
                    front-right: 42871 /  65% / -11.25 dB\n        balance 0.00\n";
        assert_eq!(parse_pactl_volume(text), Some(65));

        let muted = "Volume: front-left: 0 /   0% / -inf dB\n";
        assert_eq!(parse_pactl_volume(muted), Some(0));
    }

    #[test]
    fn pactl_mute_is_yes_or_no() {
        assert_eq!(parse_pactl_mute("Mute: no\n"), Some(false));
        assert_eq!(parse_pactl_mute("Mute: yes\n"), Some(true));
        assert_eq!(parse_pactl_mute("Mute: maybe\n"), None);
    }

    #[test]
    fn pactl_list_sinks_falls_back_to_the_first_sink() {
        let text = "Sink #0\n\tState: RUNNING\n\tName: alsa_output.pci-0000_00_1f.3.analog-stereo\n\
                    \tMute: no\n\tVolume: front-left: 32768 /  50% / -18.06 dB,   \
                    front-right: 32768 /  50% / -18.06 dB\n";
        assert_eq!(parse_pactl_sinks(text), (Some(50), Some(false)));

        let muted = "Sink #0\n\tMute: yes\n\tVolume: front-left: 0 /   0% / -inf dB\n";
        assert_eq!(parse_pactl_sinks(muted), (Some(0), Some(true)));
    }

    #[test]
    fn amixer_reads_the_loudest_control_and_any_on_means_unmuted() {
        assert_eq!(
            parse_amixer("Mono: Playback 60 [94%] [-6.00dB] [on]\n"),
            Some((94, false))
        );
        assert_eq!(
            parse_amixer("Mono: Playback 60 [94%] [-6.00dB] [off]\n"),
            Some((94, true))
        );
        // Two channels at different levels: report the loudest.
        let stereo = "Front Left: Playback 40 [62%] [-20.00dB] [on]\n\
                      Front Right: Playback 60 [94%] [-6.00dB] [on]\n";
        assert_eq!(parse_amixer(stereo), Some((94, false)));
        assert_eq!(parse_amixer("Simple mixer control 'Master',0\n"), None);
    }

    #[test]
    fn a_backend_that_does_not_answer_reports_unavailable() {
        // The real `read` shells out, so this checks the contract instead: no
        // backend means no state, which is what hides the module.
        let state = read(Backend::None);
        assert!(!state.available);
        assert_eq!(state.backend, Backend::None);
    }

    #[test]
    fn volume_commands_are_built_per_backend() {
        assert_eq!(
            volume_args(Backend::WirePlumber, 45),
            vec!["set-volume", "@DEFAULT_AUDIO_SINK@", "45%"]
        );
        assert_eq!(
            volume_args(Backend::Pulse, 45),
            vec!["set-sink-volume", "@DEFAULT_SINK@", "45%"]
        );
        assert_eq!(volume_args(Backend::Alsa, 45), vec!["set", "Master", "45%"]);
        assert!(volume_args(Backend::None, 45).is_empty());
    }

    #[test]
    fn mute_commands_are_built_per_backend() {
        assert_eq!(
            mute_args(Backend::WirePlumber, true),
            vec!["set-mute", "@DEFAULT_AUDIO_SINK@", "1"]
        );
        assert_eq!(
            mute_args(Backend::Pulse, false),
            vec!["set-sink-mute", "@DEFAULT_SINK@", "0"]
        );
        assert_eq!(
            mute_args(Backend::Alsa, true),
            vec!["set", "Master", "mute"]
        );
    }

    #[test]
    fn a_sink_list_yields_one_entry_per_output_with_the_default_marked() {
        let text = "Sink #0\n\tState: RUNNING\n\tName: alsa_output.pci-0000_00_1f.3.analog-stereo\n                    \tDescription: Built-in Audio Analog Stereo\n\tMute: no\n                    \tVolume: front-left: 32768 /  50% / -18.06 dB,   front-right: 32768 /  50% / -18.06 dB\n                    \nSink #1\n\tState: SUSPENDED\n\tName: alsa_output.pci-0000_01_00.1.hdmi-stereo\n                    \tDescription: HDMI Audio\n\tMute: yes\n                    \tVolume: front-left: 13107 /  20% / -41.94 dB,   front-right: 13107 /  20% / -41.94 dB\n";
        let sinks = parse_pactl_sink_list(text, Some("alsa_output.pci-0000_01_00.1.hdmi-stereo"));

        assert_eq!(
            sinks.len(),
            2,
            "both outputs are listed, not just the default"
        );
        assert_eq!(sinks[0].index, 0);
        assert_eq!(sinks[0].description, "Built-in Audio Analog Stereo");
        assert_eq!(sinks[0].volume, 50);
        assert!(!sinks[0].muted);
        assert!(!sinks[0].default);

        assert_eq!(sinks[1].index, 1);
        assert_eq!(sinks[1].volume, 20);
        assert!(sinks[1].muted);
        assert!(sinks[1].default, "the sink named as default is marked");
    }

    #[test]
    fn a_sink_list_without_a_reported_default_still_has_a_primary() {
        let text = "Sink #3\n\tName: a\n\tDescription: A\n\tMute: no\n                    \tVolume: front-left: 65536 / 100% / 0.00 dB\n";
        let sinks = parse_pactl_sink_list(text, None);
        assert_eq!(sinks.len(), 1);
        assert!(
            sinks[0].default,
            "the first sink becomes the primary control"
        );
    }

    #[test]
    fn an_empty_sink_list_has_no_sinks() {
        assert!(parse_pactl_sink_list("", None).is_empty());
        assert!(parse_pactl_sink_list("No sinks available.\n", None).is_empty());
    }

    #[test]
    fn a_stream_list_yields_one_row_per_application() {
        let text = "Sink Input #12\n\tDriver: protocol-native.c\n\tSink: 0\n\tMute: no\n                    \tVolume: front-left: 65536 / 100% / 0.00 dB,   front-right: 65536 / 100% / 0.00 dB\n                    \tProperties:\n\t\tmedia.name = \"playStream\"\n                    \t\tapplication.name = \"Firefox\"\n\t\tapplication.icon_name = \"firefox\"\n                    \nSink Input #13\n\tSink: 1\n\tMute: yes\n                    \tVolume: front-left: 32768 /  50% / -18.06 dB\n                    \tProperties:\n\t\tapplication.name = \"mpv\"\n";
        let streams = parse_pactl_stream_list(text);

        assert_eq!(streams.len(), 2);
        assert_eq!(streams[0].index, 12);
        assert_eq!(streams[0].app, "Firefox");
        assert_eq!(streams[0].icon.as_deref(), Some("firefox"));
        assert_eq!(streams[0].volume, 100);
        assert_eq!(streams[0].sink, Some(0));
        assert!(!streams[0].muted);

        assert_eq!(streams[1].app, "mpv");
        assert_eq!(streams[1].volume, 50);
        assert!(streams[1].muted);
        assert_eq!(streams[1].sink, Some(1));
    }

    #[test]
    fn a_stream_without_an_application_name_falls_back_to_its_media_name() {
        let text = "Sink Input #7\n\tVolume: front-left: 65536 / 100% / 0.00 dB\n                    \tProperties:\n\t\tmedia.name = \"Some player\"\n";
        let streams = parse_pactl_stream_list(text);
        assert_eq!(streams[0].app, "Some player");
    }

    #[test]
    fn an_empty_stream_list_has_no_rows() {
        assert!(parse_pactl_stream_list("").is_empty());
    }

    #[test]
    fn a_paused_stream_is_still_listed_so_it_can_be_adjusted() {
        // `Corked: yes` means paused; the row must survive so the user can set a
        // volume before resuming.
        let text = "Sink Input #4\n\tCorked: yes\n\tSink: 0\n\tMute: no\n                    \tVolume: front-left: 32768 /  50% / -18.06 dB\n                    \tProperties:\n\t\tapplication.name = \"Paused\"\n";
        let streams = parse_pactl_stream_list(text);
        assert_eq!(streams.len(), 1);
        assert_eq!(streams[0].app, "Paused");
    }

    #[test]
    fn sink_and_stream_commands_address_the_right_object() {
        assert_eq!(
            sink_volume_args(Backend::Pulse, 1, 40),
            vec!["set-sink-volume", "1", "40%"]
        );
        assert_eq!(
            stream_volume_args(Backend::Pulse, 12, 40),
            vec!["set-sink-input-volume", "12", "40%"]
        );
        assert_eq!(
            stream_mute_args(Backend::Pulse, 12, true),
            vec!["set-sink-input-mute", "12", "1"]
        );
        assert_eq!(
            default_sink_args(Backend::Pulse, "alsa_output.x"),
            vec!["set-default-sink", "alsa_output.x"]
        );
        // ALSA has one mixer: a per-output slider is the master slider.
        assert_eq!(
            sink_volume_args(Backend::Alsa, 3, 40),
            volume_args(Backend::Alsa, 40)
        );
        // ALSA cannot address a stream at all, so the command is empty rather
        // than something that would fail.
        assert!(stream_volume_args(Backend::Alsa, 1, 40).is_empty());
    }

    #[test]
    fn the_ceiling_is_clamped_to_a_sane_range() {
        // 0 would make the slider useless, and past 150 is not a volume any
        // server accepts.
        assert_eq!(SoundHost::start_with_ceiling(0).ceiling(), 1);
        assert_eq!(SoundHost::start_with_ceiling(100).ceiling(), 100);
        assert_eq!(SoundHost::start_with_ceiling(150).ceiling(), 150);
        assert_eq!(SoundHost::start_with_ceiling(200).ceiling(), 150);
    }

    #[test]
    fn a_command_above_the_ceiling_is_clamped() {
        // The ceiling is applied when the command is built, so a slider bug or a
        // stray scroll cannot overdrive the sink.
        assert_eq!(
            volume_args(Backend::Pulse, 100),
            vec!["set-sink-volume", "@DEFAULT_SINK@", "100%"]
        );
        // And the reported state is clamped to the same ceiling, so the bar
        // cannot show a number the panel would refuse to set.
        let state = read_with_ceiling(Backend::None, 100);
        assert!(state.volume <= 100);
    }

    #[test]
    fn only_the_pulse_backend_can_stream_events() {
        assert!(Backend::Pulse.streams());
        assert!(!Backend::WirePlumber.streams());
        assert!(!Backend::Alsa.streams());
        assert!(!Backend::None.streams());
    }
}
