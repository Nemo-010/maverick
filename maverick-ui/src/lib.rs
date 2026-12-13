//! Shared visual primitives for Maverick's WM, greeter and lock screen.
//!
//! Keeping the theme loader, palette, cursor, text rasteriser and
//! squircle/rounded paths here means all three binaries agree on the same
//! colours, fonts and geometry instead of carrying three copies.

pub mod cursor;
pub mod display;
pub mod metrics;
pub mod shape;
pub mod text;
pub mod theme;
pub mod wallpaper;

pub use metrics::Metrics;
pub use theme::ThemeConfig;
