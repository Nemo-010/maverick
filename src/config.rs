//! Configuration.
//!
//! One TOML file, deserialised straight into these types. Every field has a
//! default, so an empty file is a valid configuration and a user only writes
//! what they want to change. Unknown keys are rejected: a typo in a config file
//! that silently does nothing is worse than a startup error that names it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub general: General,
    pub bar: Bar,
    pub decorations: Decorations,
    pub layouts: Layouts,
    pub dock: Dock,
    pub keys: Vec<KeyBinding>,
    pub plugins: Plugins,
    pub theme: ThemeConfig,
    pub wallpaper: Wallpaper,
    /// Background override for the greetd greeter.
    pub login: SessionBackground,
    /// Background override for the lock screen.
    pub lock: SessionBackground,
    /// Display/DPI settings consumed by `maverick-ui::display`. Kept as a raw
    /// TOML value so the strict parser accepts system and user overrides.
    pub display: Option<toml::Value>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct SessionBackground {
    pub wallpaper: Option<WallpaperOverride>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct General {
    /// Number of workspaces. Each one remembers its own layout mode.
    pub workspaces: u8,
    /// Layout a new workspace starts in. Stacking stays the default: windows
    /// keep the geometry the application or the user gave them until the
    /// workspace is switched to tiling.
    pub default_layout: LayoutMode,
    /// Focus follows the pointer without a click. Off by default: a window
    /// changes focus and stacking only when it is clicked, as most desktops do.
    pub focus_follows_mouse: bool,
    /// Raise a window when it takes focus.
    pub raise_on_focus: bool,
    /// `super` modifiers that the WM eats while a binding is active.
    pub mod_key: ModKey,
}

impl Default for General {
    fn default() -> Self {
        Self {
            workspaces: 4,
            default_layout: LayoutMode::Stacking,
            focus_follows_mouse: false,
            raise_on_focus: true,
            mod_key: ModKey::Super,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LayoutMode {
    Stacking,
    Tiling,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ModKey {
    Super,
    Alt,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Layouts {
    pub tiling: Tiling,
    pub stacking: Stacking,
}

/// Which axis a new workspace splits along, i3's `default_orientation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DefaultOrientation {
    /// Horizontal on a wide output, vertical on a tall one.
    Auto,
    Horizontal,
    Vertical,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Tiling {
    /// Which way the workspace root splits its children: new windows open to
    /// the right (horizontal) or below (vertical) the focused one.
    pub default_orientation: DefaultOrientation,
    /// Gap between adjacent tiled windows and between them and the outer edge:
    /// i3's `gaps inner`. The inner gap also sits at the outer edge.
    pub inner_gap: u16,
    /// Extra gap along the work-area edge, added to `inner_gap`: i3's
    /// `gaps outer`.
    pub outer_gap: u16,
}

impl Default for Tiling {
    fn default() -> Self {
        Self {
            default_orientation: DefaultOrientation::Auto,
            // The defaults match the reference i3 setup this tiling follows:
            // `gaps inner 12`, `gaps outer 0`.
            inner_gap: 12,
            outer_gap: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Stacking {
    /// Cascade step for windows that do not place themselves. Zero is treated
    /// as one pixel.
    pub cascade_step: i16,
    /// Keep new windows inside the work area.
    pub clamp_to_work_area: bool,
    /// Space kept between a free window and the work-area edge, and the spacing
    /// used when a window has no position of its own. Not shared with tiling:
    /// switching the workspace mode keeps each mode's own numbers.
    pub margin: u16,
}

impl Default for Stacking {
    fn default() -> Self {
        // These are the numbers stacking has always run with when the config
        // says nothing: no clamping, a one-pixel cascade step, and the 6px
        // margin the old `general.outer_gap` gave free placement.
        Self {
            cascade_step: 0,
            clamp_to_work_area: false,
            margin: 6,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Bar {
    pub enabled: bool,
    /// Which edge the bar sits on. The dock folds into the bar when both name
    /// the same edge; otherwise each reserves its own edge.
    pub position: DockPosition,
    /// Thickness in logical pixels. Multiplied by the output scale before drawing.
    pub height: u16,
    pub margin: u16,
    /// Left to right. Modules that are not listed are not loaded, which is how
    /// a module gets disabled without editing code.
    pub modules: Vec<String>,
    /// Per-module settings, keyed by module name.
    pub module_options: BTreeMap<String, toml::Value>,
    /// Font family for the bar and menus. Empty means the built-in default.
    pub font: String,
    pub font_size: f32,
}

impl Default for Bar {
    fn default() -> Self {
        Self {
            enabled: true,
            position: DockPosition::Top,
            height: 32,
            margin: 0,
            // Two spacers split the bar into three groups; see
            // `bar::layout_modules`. The dock sits in the middle, because the
            // default dock position is `top`. The right group starts with the
            // tray, so items registering themselves appear at a fixed spot
            // instead of pushing the status icons around, and ends with the
            // clock, which belongs on the very right edge.
            modules: vec![
                "start".into(),
                "appmenu".into(),
                "workspaces".into(),
                "spacer".into(),
                "dock".into(),
                "spacer".into(),
                "tray".into(),
                "ethernet".into(),
                "sound".into(),
                "status".into(),
                "caffeine".into(),
                "clock".into(),
            ],
            module_options: BTreeMap::new(),
            font: String::new(),
            font_size: 11.5,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Decorations {
    pub enabled: bool,
    /// Title bar height in logical pixels.
    pub title_height: u16,
    /// Extra logical pixels on each side, for a shadow or a grip.
    pub side: u16,
    pub bottom: u16,
    /// Corner radius in logical pixels, applied to the frame silhouette.
    pub corner_radius: u16,
    /// Show the title text.
    pub show_title: bool,
    pub buttons: Vec<Button>,
}

impl Default for Decorations {
    fn default() -> Self {
        Self {
            enabled: true,
            title_height: 34,
            // The frame owns this band, so a pointer press here reaches the WM
            // and starts a resize. One pixel was unusably precise.
            side: 7,
            bottom: 7,
            corner_radius: 12,
            show_title: true,
            buttons: vec![
                Button::Close,
                Button::Maximize,
                Button::Minimize,
                Button::Pin,
            ],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Button {
    Minimize,
    Maximize,
    Close,
    /// Always-on-top toggle, drawn on the far left of the title bar.
    Pin,
}

/// The dock: pinned applications and open windows.
///
/// The dock folds into the bar when both have the same position. Otherwise it
/// is its own window on `bottom`, `left` or `right`; `top` without a top bar
/// has nowhere to go.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Dock {
    pub enabled: bool,
    /// Which edge the dock sits on. When this matches `[bar] position`, the
    /// bar draws the dock and no separate dock window is created.
    pub position: DockPosition,
    /// Thickness in logical pixels.
    pub height: u16,
    /// Icon edge in logical pixels.
    pub icon_size: u16,
    /// Applications that stay in the dock whether or not they are running,
    /// written as a desktop id, a name, or an executable.
    pub pinned: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DockPosition {
    Bottom,
    Left,
    /// Inside the bar, centred; the separate dock window is not shown.
    ///
    /// The default: a bar-only desktop needs one edge, and a dock that appears
    /// in the same bar as the clock cannot cover a window or steal a corner.
    #[default]
    Top,
    /// The mirror of `left`: a centred vertical column on the right edge.
    Right,
}

impl DockPosition {
    /// A left or right bar/dock is a vertical column rather than a horizontal
    /// strip.
    pub fn is_vertical(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }
}

impl Default for Dock {
    fn default() -> Self {
        Self {
            enabled: true,
            position: DockPosition::default(),
            height: 64,
            icon_size: 46,
            pinned: Vec::new(),
        }
    }
}

/// A pinned dock entry, after the desktop file behind it was resolved.
#[derive(Debug, Clone)]
pub struct DockEntry {
    /// Desktop id: the file name without `.desktop`.
    pub id: String,
    pub name: String,
    pub exec: String,
    /// First Exec argument, used when a window publishes no `StartupWMClass`.
    pub executable: String,
    pub icon: String,
    pub wm_class: Option<String>,
}

impl DockEntry {
    /// The key used to match a running window to this entry.
    pub fn key(&self) -> String {
        self.wm_class.as_deref().unwrap_or(&self.id).to_lowercase()
    }

    /// Resolve a config string into an entry. An application with no desktop
    /// file still gets an entry, so a typo is visible in the dock rather than
    /// silently missing.
    pub fn resolve(query: &str) -> Self {
        Self::resolve_from(query, &crate::desktop::all())
    }

    /// Resolve against an index the caller already built.
    pub fn resolve_from(query: &str, entries: &[crate::desktop::DesktopEntry]) -> Self {
        match crate::desktop::resolve_in(entries, query) {
            Some(entry) => Self {
                id: entry.id,
                name: entry.name,
                exec: entry.exec,
                executable: entry.executable,
                icon: entry.icon,
                wm_class: entry.wm_class,
            },
            None => Self {
                id: query.to_string(),
                name: query.to_string(),
                exec: query.to_string(),
                executable: query.to_string(),
                icon: query.to_string(),
                wm_class: None,
            },
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct KeyBinding {
    /// For example `super+Return` or `super+shift+q`.
    pub keys: String,
    /// For example `spawn:foot`, `close`, `layout:tiling`, `workspace:2`.
    pub action: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Plugins {
    /// Modules that are allowed to load. Empty means "everything the bar and
    /// the WM ship", so enabling one plugin does not silently disable others.
    pub enabled: Vec<String>,
    pub disabled: Vec<String>,
}

impl Plugins {
    pub fn is_enabled(&self, name: &str) -> bool {
        if self.disabled.iter().any(|d| d == name) {
            return false;
        }
        self.enabled.is_empty() || self.enabled.iter().any(|e| e == name)
    }
}

pub use maverick_ui::ThemeConfig;
pub use maverick_ui::wallpaper::{
    Wallpaper, WallpaperGradient, WallpaperOverride, WallpaperScaling, WallpaperScalingRange,
    WallpaperSpec,
};

impl Config {
    /// System-wide defaults shipped by a distribution.
    pub const SYSTEM_CONFIG_PATH: &'static str = "/etc/maverick/config.toml";

    /// `$XDG_CONFIG_HOME/maverick/config.toml`, else
    /// `$HOME/.config/maverick/config.toml`.
    pub fn default_path() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
        Some(base.join("maverick").join("config.toml"))
    }

    /// Load the system config, then overlay the user's on top of it.
    ///
    /// Tables merge recursively and everything else (scalars and arrays) is
    /// replaced, so a user only writes the keys they want to change and
    /// inherits the rest from the distribution's defaults.
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let system = read_toml(Path::new(Self::SYSTEM_CONFIG_PATH))?;

        let user_path = path.map(Path::to_path_buf).or_else(Self::default_path);
        let user = match user_path.as_deref() {
            Some(path) => read_toml(path)?,
            None => None,
        };

        let merged = match (system, user) {
            (Some(system), Some(user)) => Some(merge_tables(system, user)),
            (Some(system), None) => Some(system),
            (None, Some(user)) => Some(user),
            (None, None) => None,
        };

        let config = match merged {
            Some(value) => value.try_into().context("invalid Maverick configuration")?,
            None => {
                tracing::info!("no config file, using defaults");
                Self::default()
            }
        };

        config.warn_about_an_invisible_dock();
        Ok(config)
    }

    /// The dock belongs to the bar when both name the same edge. The window is
    /// hidden even if the `dock` module is missing; otherwise it would overlap
    /// the bar.
    pub fn dock_on_bar_edge(&self) -> bool {
        self.bar.enabled && self.dock.enabled && self.bar.position == self.dock.position
    }

    /// The dock is actually drawn by the bar when both name the same edge and
    /// the bar has a live `dock` module for it.
    pub fn dock_integrated(&self) -> bool {
        self.dock_on_bar_edge()
            && self.plugins.is_enabled("dock")
            && self.bar.modules.iter().any(|name| name == "dock")
    }

    /// A dock folded into the bar needs the bar to draw it.
    ///
    /// That makes it the one placement that can be configured and still be
    /// invisible: with no `dock` module in the bar list, or with the module
    /// disabled, there is nothing to draw it and no dock window either. The
    /// dock's own code cannot catch this, because it only ever sees its items.
    fn warn_about_an_invisible_dock(&self) {
        if !self.dock.enabled {
            return;
        }

        if self.bar.position != self.dock.position {
            if self.dock.position == DockPosition::Top {
                tracing::warn!(
                    "dock.position is \"top\", but [bar] position is not; a top \
                     dock is drawn by the bar. Set both to \"top\" or move the \
                     dock to \"bottom\", \"left\" or \"right\""
                );
            }
            return;
        }

        if !self.bar.modules.iter().any(|name| name == "dock") {
            tracing::warn!(
                "dock.position matches [bar] position, but the bar has no \"dock\" \
                 module; the dock will not be visible. Add \"dock\" to [bar] modules, \
                 or give the dock another position"
            );
        } else if !self.plugins.is_enabled("dock") {
            tracing::warn!(
                "dock.position matches [bar] position, but the \"dock\" plugin is \
                 disabled; the dock will not be visible"
            );
        }
    }

    /// Persist the current pinned list into the user's `config.toml`.
    ///
    /// Pins change at runtime from the dock; writing them back here keeps
    /// `config.toml` the single source of truth. `toml_edit` is used so the
    /// rest of the file, including comments and formatting, is preserved. With
    /// no user file yet, one is created containing only `[dock] pinned`.
    pub fn save_dock_pins(&self) -> Result<()> {
        let Some(path) = Self::default_path() else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
        }

        let mut document = if path.exists() {
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("cannot read {}", path.display()))?;
            text.parse::<toml_edit::DocumentMut>()
                .with_context(|| format!("cannot parse {}", path.display()))?
        } else {
            toml_edit::DocumentMut::new()
        };

        set_pinned(&mut document, &self.dock.pinned);

        let temp = path.with_extension("toml.tmp");
        if let Err(err) = std::fs::write(&temp, document.to_string()) {
            let _ = std::fs::remove_file(&temp);
            return Err(err).with_context(|| format!("cannot write {}", temp.display()));
        }
        if let Err(err) = std::fs::rename(&temp, &path) {
            let _ = std::fs::remove_file(&temp);
            return Err(err).with_context(|| format!("cannot replace {}", path.display()));
        }
        Ok(())
    }
}

/// Read a TOML file if it exists.
fn read_toml(path: &Path) -> Result<Option<toml::Value>> {
    if !path.exists() {
        return Ok(None);
    }
    let text =
        std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    let value =
        toml::from_str(&text).with_context(|| format!("cannot parse {}", path.display()))?;
    Ok(Some(value))
}

/// Deep-merge `overlay` onto `base`: tables merge, everything else replaces.
fn merge_tables(base: toml::Value, overlay: toml::Value) -> toml::Value {
    match (base, overlay) {
        (toml::Value::Table(mut base), toml::Value::Table(overlay)) => {
            for (key, value) in overlay {
                match base.remove(&key) {
                    Some(existing) => {
                        base.insert(key, merge_tables(existing, value));
                    }
                    None => {
                        base.insert(key, value);
                    }
                }
            }
            toml::Value::Table(base)
        }
        (_, overlay) => overlay,
    }
}

/// Replace `[dock] pinned` in an editable document, leaving everything else
/// (other keys, comments, formatting) untouched.
fn set_pinned(document: &mut toml_edit::DocumentMut, pinned: &[String]) {
    let mut array = toml_edit::Array::new();
    for entry in pinned {
        array.push(entry.as_str());
    }
    if !document.contains_key("dock") {
        document["dock"] = toml_edit::Item::Table(toml_edit::Table::new());
    }
    document["dock"]["pinned"] = toml_edit::value(array);
}

/// The default key bindings, used when the config file does not define `keys`.
///
/// Modelled on the i3 configuration this tiling follows: hjkl and the arrows
/// move focus, shift moves the focused container, ctrl resizes it, `r` and
/// `shift+r` cycle the container layout, `z` toggles the split direction,
/// `shift+space` floats a window (centred at a usable size), `x` handles the
/// scratchpad, and the number row switches workspaces or moves the focused
/// window to one.
///
/// A few maverick keys stay on maverick's own bindings rather than the i3
/// config's: `super+d` opens the launcher (the i3 config puts `focus right` on
/// it as part of a wasd scheme, which would cost maverick its launcher),
/// `super+Return` starts a terminal, and `super+space` still switches a
/// workspace between stacking and tiling (the default stays stacking).
pub fn default_keys(mod_key: ModKey) -> Vec<KeyBinding> {
    let m = match mod_key {
        ModKey::Super => "super",
        ModKey::Alt => "alt",
    };
    // The secondary modifier for the few bindings that need a second modifier
    // (reload, lock screen, uncentred float toggle): the other of the two, so
    // `general.mod_key = "alt"` never builds `alt+alt+r`.
    let secondary = match mod_key {
        ModKey::Super => "alt",
        ModKey::Alt => "super",
    };

    let mut bindings: Vec<(String, String)> = Vec::new();
    let mut push = |keys: &str, action: &str| {
        bindings.push((format!("{m}+{keys}"), action.to_string()));
    };

    // Launching and the session.
    push("Return", "spawn:foot");
    push("d", "launcher");
    push("q", "close");
    push(&format!("{secondary}+l"), "spawn:maverick-lockscreen");
    push(&format!("{secondary}+r"), "reload");

    // Focus: arrows and hjkl, as both the i3 default and that config use them.
    for (key, action) in [
        ("Left", "focus:left"),
        ("Right", "focus:right"),
        ("Up", "focus:up"),
        ("Down", "focus:down"),
        ("h", "focus:left"),
        ("l", "focus:right"),
        ("k", "focus:up"),
        ("j", "focus:down"),
    ] {
        push(key, action);
    }

    // Move the focused container. In tiling it moves within the tree; a
    // floating window moves by the same amount as the i3 config's bindings.
    for (key, action) in [
        ("shift+Left", "move:left 360"),
        ("shift+Right", "move:right 360"),
        ("shift+Up", "move:up 245"),
        ("shift+Down", "move:down 245"),
        ("shift+h", "move:left 360"),
        ("shift+l", "move:right 360"),
        ("shift+k", "move:up 245"),
        ("shift+j", "move:down 245"),
    ] {
        push(key, action);
    }

    // Resize: `100 px or 15 ppt` in i3's language - a floating window changes
    // by pixels, a tiled one by 15 percentage points of its split container.
    for (key, action) in [
        ("ctrl+Left", "resize:shrink-width"),
        ("ctrl+Right", "resize:grow-width"),
        ("ctrl+Up", "resize:grow-height"),
        ("ctrl+Down", "resize:shrink-height"),
        ("ctrl+h", "resize:shrink-width"),
        ("ctrl+l", "resize:grow-width"),
        ("ctrl+k", "resize:grow-height"),
        ("ctrl+j", "resize:shrink-height"),
    ] {
        push(key, action);
    }

    // Container layout, split direction, fullscreen and floating.
    push("r", "layout:cycle");
    push("shift+r", "layout:reverse");
    push("z", "split:toggle");
    push("shift+f", "fullscreen:toggle");
    push("f", "fullscreen:toggle");
    push(
        "shift+space",
        "floating:toggle, resize:set 708 385, move:center",
    );
    push(&format!("{secondary}+space"), "floating:toggle");
    // `super+space` keeps its old job of switching a workspace between
    // stacking and tiling; the i3 config's `focus mode_toggle` is available as
    // `focus:mode` for a config that wants it on a key.
    push("space", "layout:toggle");

    // Scratchpad: park a window out of sight and bring it back floating.
    push("shift+x", "scratchpad:move");
    push("x", "scratchpad:show");

    // Workspaces: switch with the number row, move the focused window with it.
    for index in 1..=9 {
        push(&index.to_string(), &format!("workspace:{index}"));
        push(
            &format!("shift+{index}"),
            &format!("move:workspace:{index}"),
        );
    }
    push("0", "workspace:10");
    push("shift+0", "move:workspace:10");

    bindings
        .into_iter()
        .map(|(keys, action)| KeyBinding { keys, action })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_section_is_accepted_by_the_strict_parser() {
        let config: Config = toml::from_str(
            "[display]\nscale = \"auto\"\n[display.outputs.\"DP-1\"]\ndiagonal = 27.0\n",
        )
        .unwrap();
        assert!(config.display.is_some());
    }

    /// The two defaults have to agree with each other.
    ///
    /// A `top` dock is drawn by the bar, not by its own window, so the `dock`
    /// module has to be listed or the dock exists in the config and nowhere on
    /// screen. The clock is pushed right by being after the last spacer, so
    /// its place in the list is part of the layout rather than a preference.
    /// The shipped example config must document the defaults, not some older
    /// version of them: a user copying it should get what an empty file gives.
    #[test]
    fn the_example_config_is_the_default_configuration() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/config.toml");
        let text = std::fs::read_to_string(&path).expect("read examples/config.toml");
        let config: Config = toml::from_str(&text).expect("examples/config.toml must parse");
        let defaults = Config::default();

        assert_eq!(
            config.general.default_layout,
            defaults.general.default_layout
        );
        assert_eq!(config.general.workspaces, defaults.general.workspaces);
        assert_eq!(config.layouts.tiling, defaults.layouts.tiling);
        assert_eq!(config.layouts.stacking, defaults.layouts.stacking);
        assert_eq!(config.bar.modules, defaults.bar.modules);
        assert_eq!(config.dock.position, defaults.dock.position);
        assert_eq!(
            config.decorations.title_height,
            defaults.decorations.title_height
        );

        let actual: Vec<(String, String)> = config
            .keys
            .iter()
            .map(|binding| (binding.keys.clone(), binding.action.clone()))
            .collect();
        let expected: Vec<(String, String)> = default_keys(ModKey::Super)
            .iter()
            .map(|binding| (binding.keys.clone(), binding.action.clone()))
            .collect();
        assert_eq!(
            actual, expected,
            "the example key table is the default table"
        );
    }

    #[test]
    fn the_default_bar_shows_the_default_dock_and_ends_with_the_clock() {
        let bar = Bar::default();
        let dock = Dock::default();

        assert_eq!(dock.position, DockPosition::Top);
        assert!(
            bar.modules.iter().any(|name| name == "dock"),
            "a top dock is drawn by the bar, so the module must be in the list"
        );
        assert_eq!(bar.modules.last().map(String::as_str), Some("clock"));
    }

    /// Two spacers centre what is between them and right-align what follows.
    #[test]
    fn the_default_bar_has_exactly_two_spacers_around_the_dock() {
        let bar = Bar::default();
        let spacers: Vec<usize> = bar
            .modules
            .iter()
            .enumerate()
            .filter(|(_, name)| *name == "spacer")
            .map(|(index, _)| index)
            .collect();

        assert_eq!(spacers.len(), 2, "the layout is built around two spacers");

        let dock = bar
            .modules
            .iter()
            .position(|name| name == "dock")
            .expect("the dock module");
        assert!(
            dock > spacers[0] && dock < spacers[1],
            "the dock is centred, so it sits between the spacers"
        );
    }

    /// An empty file is a valid config and produces the defaults above.
    #[test]
    fn an_empty_config_is_the_default() {
        let config: Config = toml::from_str("").expect("an empty config must parse");

        assert_eq!(config.dock.position, DockPosition::Top);
        assert_eq!(config.bar.modules, Bar::default().modules);
    }

    /// Every dock position is spelled the way the documentation spells it.
    ///
    /// `serde` lowercases the variant names, so a new variant is silently
    /// accepted as whatever its identifier happens to be. Naming them here is
    /// what keeps `position = "right"` working in a user's config.
    #[test]
    fn every_dock_position_parses_from_its_lowercase_name() {
        for (name, expected) in [
            ("bottom", DockPosition::Bottom),
            ("left", DockPosition::Left),
            ("right", DockPosition::Right),
            ("top", DockPosition::Top),
        ] {
            let config: Dock = toml::from_str(&format!("position = \"{name}\""))
                .unwrap_or_else(|err| panic!("position = {name:?} must parse: {err}"));
            assert_eq!(config.position, expected, "position = {name:?}");
        }
    }

    /// The layout code only asks whether an edge is vertical.
    #[test]
    fn left_and_right_are_the_vertical_edges() {
        assert!(DockPosition::Left.is_vertical());
        assert!(DockPosition::Right.is_vertical());
        assert!(!DockPosition::Bottom.is_vertical());
        assert!(!DockPosition::Top.is_vertical());
    }

    /// A dock folds into the bar only when both name the same edge.
    #[test]
    fn the_dock_is_integrated_only_on_the_bars_edge() {
        let mut config: Config = toml::from_str("").unwrap();

        assert_eq!(config.bar.position, DockPosition::Top);
        assert_eq!(config.dock.position, DockPosition::Top);
        assert!(config.dock_integrated());

        for edge in [
            DockPosition::Bottom,
            DockPosition::Left,
            DockPosition::Right,
        ] {
            config.bar.position = edge;
            config.dock.position = edge;
            assert!(config.dock_integrated(), "{edge:?} should integrate");

            config.dock.position = DockPosition::Top;
            assert!(!config.dock_integrated(), "{edge:?} with a top dock");
        }
    }

    /// The dock module is what the bar draws; without it there is no owner.
    #[test]
    fn a_same_edge_dock_without_the_module_is_not_integrated() {
        let mut config: Config = toml::from_str("").unwrap();
        config.bar.position = DockPosition::Bottom;
        config.dock.position = DockPosition::Bottom;
        config.bar.modules.retain(|name| name != "dock");
        assert!(!config.dock_integrated());
    }

    /// All four positions parse on the bar as well as on the dock.
    #[test]
    fn every_bar_position_parses_from_its_lowercase_name() {
        for (name, expected) in [
            ("bottom", DockPosition::Bottom),
            ("left", DockPosition::Left),
            ("right", DockPosition::Right),
            ("top", DockPosition::Top),
        ] {
            let bar: Bar = toml::from_str(&format!("position = \"{name}\""))
                .unwrap_or_else(|err| panic!("bar position = {name:?} must parse: {err}"));
            assert_eq!(bar.position, expected, "bar position = {name:?}");
        }
    }

    /// An unknown position is a startup error, not a silently ignored key.
    #[test]
    fn an_unknown_dock_position_is_rejected() {
        let err = toml::from_str::<Dock>("position = \"middle\"").unwrap_err();
        assert!(
            err.to_string().contains("middle"),
            "the error should name the bad value, got: {err}"
        );
    }

    #[test]
    fn the_default_bindings_follow_the_i3_tiling_scheme() {
        let bindings = default_keys(ModKey::Super);
        let action = |keys: &str| {
            bindings
                .iter()
                .find(|binding| binding.keys == keys)
                .map(|binding| binding.action.as_str())
        };

        // `super+l` is focus right now, as in the i3 config's hjkl row; the
        // lock screen moved so the two do not collide.
        assert_eq!(action("super+l"), Some("focus:right"));
        assert_eq!(action("super+Right"), Some("focus:right"));
        assert_eq!(action("super+alt+l"), Some("spawn:maverick-lockscreen"));
        assert_eq!(action("super+alt+r"), Some("reload"));
        assert_eq!(action("super+d"), Some("launcher"));

        // Moving and resizing the focused container.
        assert_eq!(action("super+shift+l"), Some("move:right 360"));
        assert_eq!(action("super+shift+k"), Some("move:up 245"));
        assert_eq!(action("super+ctrl+l"), Some("resize:grow-width"));
        assert_eq!(action("super+ctrl+k"), Some("resize:grow-height"));
        assert_eq!(action("super+ctrl+j"), Some("resize:shrink-height"));

        // Layout cycling, split, fullscreen and floating.
        assert_eq!(action("super+r"), Some("layout:cycle"));
        assert_eq!(action("super+shift+r"), Some("layout:reverse"));
        assert_eq!(action("super+z"), Some("split:toggle"));
        assert_eq!(action("super+shift+f"), Some("fullscreen:toggle"));
        assert_eq!(
            action("super+shift+space"),
            Some("floating:toggle, resize:set 708 385, move:center")
        );
        assert_eq!(action("super+alt+space"), Some("floating:toggle"));
        // Stacking stays the default, so its toggle keeps its old key.
        assert_eq!(action("super+space"), Some("layout:toggle"));

        // Scratchpad and workspaces.
        assert_eq!(action("super+shift+x"), Some("scratchpad:move"));
        assert_eq!(action("super+x"), Some("scratchpad:show"));
        assert_eq!(action("super+1"), Some("workspace:1"));
        assert_eq!(action("super+0"), Some("workspace:10"));
        assert_eq!(action("super+shift+1"), Some("move:workspace:1"));
        assert_eq!(action("super+shift+0"), Some("move:workspace:10"));

        let mut keys: Vec<&str> = bindings
            .iter()
            .map(|binding| binding.keys.as_str())
            .collect();
        keys.sort_unstable();
        let unique = keys.len();
        keys.dedup();
        assert_eq!(keys.len(), unique, "default bindings must not repeat a key");

        // With alt as the main modifier the secondary modifier flips to super,
        // so no binding becomes `alt+alt+...`.
        let alt = default_keys(ModKey::Alt);
        let actions: Vec<&str> = alt.iter().map(|binding| binding.action.as_str()).collect();
        assert!(
            alt.iter()
                .any(|b| b.keys == "alt+r" && b.action == "layout:cycle")
        );
        assert!(
            alt.iter()
                .any(|b| b.keys == "alt+super+r" && b.action == "reload")
        );
        assert!(alt.iter().any(|b| b.keys == "alt+super+l"));
        assert!(alt.iter().any(|b| b.keys == "alt+super+space"));
        assert!(alt.iter().all(|binding| !binding.keys.contains("alt+alt")));
        assert!(actions.contains(&"layout:cycle"));
    }

    #[test]
    fn stacking_stays_the_default_and_tiling_is_opted_into() {
        let config = Config::default();
        // The default layout and its behaviour are unchanged: stacking keeps
        // the geometry the client was given, 4 workspaces.
        assert_eq!(config.general.default_layout, LayoutMode::Stacking);
        assert_eq!(config.general.workspaces, 4);
        // Stacking's own numbers, as they were before the tiling rework: no
        // clamping, a one-pixel cascade step, and the 6px placement margin.
        assert_eq!(config.layouts.stacking.cascade_step, 0);
        assert!(!config.layouts.stacking.clamp_to_work_area);
        assert_eq!(config.layouts.stacking.margin, 6);
        // Tiling's own numbers follow the i3 setup. Nothing turns tiling on by
        // itself; `super+space` (`layout:toggle`) does.
        assert_eq!(
            config.layouts.tiling.default_orientation,
            DefaultOrientation::Auto
        );
        assert_eq!(config.layouts.tiling.inner_gap, 12);
        assert_eq!(config.layouts.tiling.outer_gap, 0);
        let bindings = default_keys(ModKey::Super);
        assert!(
            bindings
                .iter()
                .any(|binding| binding.action == "layout:toggle")
        );
    }

    #[test]
    fn tiling_and_stacking_are_configured_separately() {
        let config: Config = toml::from_str(
            r#"
[layouts.tiling]
inner_gap = 20
outer_gap = 10
default_orientation = "vertical"

[layouts.stacking]
cascade_step = 40
clamp_to_work_area = true
margin = 3
"#,
        )
        .unwrap();
        assert_eq!(config.layouts.tiling.inner_gap, 20);
        assert_eq!(config.layouts.tiling.outer_gap, 10);
        assert_eq!(
            config.layouts.tiling.default_orientation,
            DefaultOrientation::Vertical
        );
        assert_eq!(config.layouts.stacking.cascade_step, 40);
        assert!(config.layouts.stacking.clamp_to_work_area);
        assert_eq!(config.layouts.stacking.margin, 3);

        // Setting one mode's options leaves the other mode at its defaults.
        let config: Config = toml::from_str("[layouts.tiling]\ninner_gap = 20\n").unwrap();
        assert_eq!(config.layouts.tiling.outer_gap, 0);
        assert_eq!(config.layouts.stacking.margin, 6);
        assert!(!config.layouts.stacking.clamp_to_work_area);

        // And a stacking option does not reach into the tiling gaps.
        let config: Config = toml::from_str("[layouts.stacking]\nmargin = 3\n").unwrap();
        assert_eq!(config.layouts.tiling.inner_gap, 12);
        assert_eq!(config.layouts.tiling.outer_gap, 0);

        // The old shared keys are gone, so a config still setting them is told
        // so instead of silently ignoring them.
        assert!(toml::from_str::<Config>("[general]\ninner_gap = 6\n").is_err());
        assert!(toml::from_str::<Config>("[general]\nouter_gap = 6\n").is_err());
    }

    #[test]
    fn login_and_lock_background_overrides_parse() {
        let config: Config = toml::from_str(
            r##"
[wallpaper]
enabled = true
image = "/wallpapers/wm.jpg"

[login.wallpaper]
image = "/wallpapers/login.jpg"

[lock.wallpaper]
image = "/wallpapers/lock.jpg"
scaling = "stretched"
"##,
        )
        .unwrap();

        let login = config.login.wallpaper.unwrap();
        assert_eq!(login.image.as_deref(), Some("/wallpapers/login.jpg"));
        let lock = config.lock.wallpaper.unwrap();
        assert_eq!(lock.image.as_deref(), Some("/wallpapers/lock.jpg"));
        assert_eq!(lock.scaling, Some(WallpaperScaling::Stretched));
    }

    /// The right-hand group runs tray, status icons, clock.
    ///
    /// The tray is first so that an item registering itself appears at a fixed
    /// spot: an icon that pops in at the end would shift every status icon and
    /// the clock sideways each time an application starts. The clock is last so
    /// it stays on the very right edge.
    #[test]
    fn the_tray_comes_before_the_status_icons_and_the_clock_comes_last() {
        let bar = Bar::default();

        let index = |name: &str| {
            bar.modules
                .iter()
                .position(|module| module == name)
                .unwrap_or_else(|| panic!("{name} is missing from the default bar"))
        };

        let second_spacer = bar
            .modules
            .iter()
            .enumerate()
            .filter(|(_, name)| *name == "spacer")
            .map(|(index, _)| index)
            .nth(1)
            .expect("the second spacer");

        assert_eq!(index("tray"), second_spacer + 1, "the tray opens the group");

        for status in ["ethernet", "sound", "status", "caffeine"] {
            assert!(
                index("tray") < index(status),
                "the tray must come before {status}"
            );
            assert!(
                index(status) < index("clock"),
                "the clock must come after {status}"
            );
        }

        assert_eq!(bar.modules.last().map(String::as_str), Some("clock"));
    }

    #[test]
    fn the_user_config_overrides_only_the_keys_it_sets() {
        let system: toml::Value = toml::from_str(
            r#"
[bar]
height = 40
modules = ["start", "clock"]

[dock]
position = "bottom"
pinned = ["reliabilitty"]
"#,
        )
        .unwrap();
        let user: toml::Value = toml::from_str(
            r#"
[dock]
pinned = ["other"]
"#,
        )
        .unwrap();

        let merged: Config = merge_tables(system, user).try_into().unwrap();

        // The user's array replaces the system one.
        assert_eq!(merged.dock.pinned, vec!["other"]);
        // Keys the user did not mention are inherited from the system config.
        assert_eq!(merged.dock.position, DockPosition::Bottom);
        assert_eq!(merged.bar.height, 40);
        assert_eq!(merged.bar.modules, vec!["start", "clock"]);
    }

    #[test]
    fn saving_pins_keeps_comments_and_other_keys() {
        let mut document = "# keep me\n[bar]\nheight = 40 # bar height\n"
            .parse::<toml_edit::DocumentMut>()
            .unwrap();

        set_pinned(&mut document, &["reliabilitty".to_string()]);
        let text = document.to_string();

        assert!(text.contains("# keep me"));
        assert!(text.contains("# bar height"));
        assert!(text.contains("pinned = [\"reliabilitty\"]"));

        let config: Config = toml::from_str::<toml::Value>(&text)
            .unwrap()
            .try_into()
            .unwrap();
        assert_eq!(config.dock.pinned, vec!["reliabilitty"]);
        assert_eq!(config.bar.height, 40);
    }
}
