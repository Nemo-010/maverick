//! maverick — an X11 stacking and tiling window manager.
//!
//! Built directly on `x11rb`: the protocol is spoken here, with no toolkit and
//! no Xlib. Everything the WM paints (bar, menus, decorations) is vector art
//! rasterised at the output's own scale factor, so a 1.5x or 2x output gets
//! sharp edges instead of a stretched 1x bitmap.

mod alphabet;
mod appmenu;
mod bar;
mod caffeine;
mod client;
mod config;
mod damage;
mod decor;
mod desktop;
mod dock;
mod icons;
mod layout;
mod network;
mod panel;
mod plugins;
mod popup;
mod scale;
mod search;
mod sound;
mod spawn;
mod sync;
mod tabbar;
mod text;
mod theme;
mod tiling;
mod translit;
mod tray;
mod wallpaper;
mod wm;
mod x11;
mod xembed;

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

struct Cli {
    config: Option<PathBuf>,
    log: Option<String>,
    list_plugins: bool,
}

fn parse_args() -> std::result::Result<Cli, String> {
    let mut cli = Cli {
        config: None,
        log: None,
        list_plugins: false,
    };

    let mut args = std::env::args().skip(1);

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_help();
                std::process::exit(0);
            }
            "-v" | "--version" => {
                println!("maverick {VERSION}");
                std::process::exit(0);
            }
            "--list-plugins" => cli.list_plugins = true,
            "-c" | "--config" => {
                cli.config = Some(PathBuf::from(args.next().ok_or("--config needs a path")?));
            }
            "--log" => {
                cli.log = Some(args.next().ok_or("--log needs a filter")?);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    Ok(cli)
}

fn print_help() {
    println!(
        "maverick {VERSION}
An X11 stacking and tiling window manager, built on x11rb.

USAGE:
    maverick [OPTIONS]

OPTIONS:
    -c, --config <FILE>   Configuration file
                          (default: $XDG_CONFIG_HOME/maverick/config.toml,
                          else /etc/maverick/config.toml)
        --log <FILTER>    Log filter, for example `warn` or `maverick=debug`
                          (default: $MAVERICK_LOG, else `warn`)
        --list-plugins    List the bar modules and WM plugins that exist
    -v, --version         Print the version
    -h, --help            Print this help

The scale of each output is read from the RandR output property `DPI`, where
96 means 1x. Servers that publish it (phoenix, XLibre, yserver) give per-output
scaling; on stock Xorg every output is 1x and nothing changes."
    );
}

fn init_logging(filter: Option<String>) {
    use tracing_subscriber::{EnvFilter, fmt};

    let filter = filter
        .or_else(|| std::env::var("MAVERICK_LOG").ok())
        .unwrap_or_else(|| "warn".to_string());

    let env = EnvFilter::try_new(&filter).unwrap_or_else(|_| EnvFilter::new("warn"));

    let _ = fmt()
        .with_env_filter(env)
        .with_target(false)
        .with_writer(std::io::stderr)
        .try_init();
}

fn main() -> ExitCode {
    let cli = match parse_args() {
        Ok(cli) => cli,
        Err(error) => {
            eprintln!("maverick: {error}");
            eprintln!("Try `maverick --help`.");
            return ExitCode::from(2);
        }
    };

    init_locale();
    init_logging(cli.log);

    if cli.list_plugins {
        print!("{}", plugins::describe());
        return ExitCode::SUCCESS;
    }

    match run(cli.config) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("maverick: {error:#}");
            ExitCode::FAILURE
        }
    }
}

/// Make `strftime` follow the session locale. Distrobox often has the base
/// locale generated without the `.UTF-8` suffix the host exports, so try the
/// stripped form too instead of silently falling back to English.
fn init_locale() {
    let raw = ["LC_ALL", "LC_TIME", "LANG"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
        .unwrap_or_default();
    if raw.is_empty() || raw == "C" || raw == "POSIX" {
        return;
    }

    let mut candidates = vec![raw.clone()];
    if let Some((base, modifier)) = raw.split_once('@') {
        let without_encoding = base.split('.').next().unwrap_or(base);
        candidates.push(format!("{without_encoding}@{modifier}"));
        candidates.push(without_encoding.to_string());
    } else {
        let without_encoding = raw.split('.').next().unwrap_or(&raw);
        candidates.push(without_encoding.to_string());
        candidates.push(format!("{without_encoding}.UTF-8"));
    }
    if let Some(language) = raw.split(['.', '_']).next() {
        candidates.push(language.to_string());
    }
    candidates.push("C.UTF-8".to_string());

    for candidate in candidates {
        let Ok(candidate) = std::ffi::CString::new(candidate) else {
            continue;
        };
        let applied = unsafe { libc::setlocale(libc::LC_TIME, candidate.as_ptr()) };
        if !applied.is_null() {
            return;
        }
    }
}

fn run(config_path: Option<PathBuf>) -> Result<()> {
    let config = config::Config::load(config_path.as_deref())?;

    plugins::report_unknown(&config.bar.modules);

    let mut wm = wm::Wm::new(config)?;
    wm.run()
}
