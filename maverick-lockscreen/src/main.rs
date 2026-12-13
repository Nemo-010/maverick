//! X11 lock screen with PAM authentication.
//!
//! The process runs as the logged-in user. It covers the root window,
//! grabs the keyboard and pointer, and only exits after PAM accepts the
//! current user's password. Power management is deliberately out of scope:
//! DPMS, suspend and brightness belong to `maverick-power-management`.

use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use maverick_ui::text::TextEngine;
use maverick_ui::theme::{Raster, Rgba, Theme, ThemeConfig};
use maverick_ui::wallpaper::{Wallpaper, WallpaperRenderer, WallpaperTarget};
use pam::Client;
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::Event;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xproto::{
    ConfigureWindowAux, ConnectionExt as _, CreateWindowAux, EventMask, GrabMode, GrabStatus,
    InputFocus, StackMode, Visibility, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use zeroize::{Zeroize, Zeroizing};

const PAM_SERVICE: &str = "maverick-lockscreen";
const CLICK_FLASH_DURATION: Duration = Duration::from_millis(360);

#[derive(Debug)]
struct Args {
    preview: bool,
    user: Option<String>,
}

impl Args {
    fn parse() -> Result<Self> {
        let mut args = Self {
            preview: false,
            user: None,
        };
        let mut iter = std::env::args().skip(1);
        while let Some(arg) = iter.next() {
            match arg.as_str() {
                "--preview" => args.preview = true,
                "--user" => {
                    args.user = Some(iter.next().context("--user needs a username")?);
                }
                "-h" | "--help" => {
                    println!(
                        "usage: maverick-lockscreen [--preview] [--user NAME]\n\n\
                         --preview  show the lock UI without grabbing input or using PAM\n\
                         --user     authenticate as NAME instead of $USER"
                    );
                    std::process::exit(0);
                }
                other => bail!("unknown argument {other:?}"),
            }
        }
        Ok(args)
    }
}

struct App {
    width: u16,
    height: u16,
    scale: f64,
    preview: bool,
    user: String,
    password: Zeroizing<String>,
    message: String,
    theme: Theme,
    text: TextEngine,
    wallpaper: Wallpaper,
    background: WallpaperRenderer,
    background_canvas: Option<Raster>,
    hover_button: bool,
    flash: Option<(i32, i32, Instant)>,
    field_focused: bool,
}

impl App {
    fn new(width: u16, height: u16, scale: f64, preview: bool, user: String) -> Result<Self> {
        let theme = Theme::load(&ThemeConfig::default(), (9.0 * scale).round() as u16, false)?;
        let text = TextEngine::new("")?;
        let wallpaper = Wallpaper::load_user_for(WallpaperTarget::Lock).unwrap_or_else(|err| {
            tracing::warn!(%err, "cannot load lock wallpaper, using the theme background");
            Wallpaper::default()
        });
        Ok(Self {
            width,
            height,
            scale,
            preview,
            user,
            password: Zeroizing::new(String::new()),
            message: String::new(),
            theme,
            text,
            wallpaper,
            background: WallpaperRenderer::default(),
            background_canvas: None,
            hover_button: false,
            flash: None,
            field_focused: true,
        })
    }

    fn draw(&mut self) -> Result<Raster> {
        let width = f32::from(self.width);
        let height = f32::from(self.height);
        let mut canvas = if let Some(background) = &self.background_canvas {
            background.clone()
        } else {
            let use_wallpaper = self.wallpaper.enabled && self.wallpaper.has_source();
            let background = if use_wallpaper {
                let mut canvas = self
                    .background
                    .render(&self.wallpaper, self.width, self.height);
                fill_rounded(
                    &mut canvas,
                    0.0,
                    0.0,
                    width,
                    height,
                    0.0,
                    Rgba {
                        r: 0,
                        g: 0,
                        b: 0,
                        a: 0x66,
                    },
                );
                canvas
            } else {
                self.theme
                    .image("menu", self.width, self.height)
                    .unwrap_or_else(|| Raster::new(self.width, self.height))
            };
            self.background_canvas = Some(background.clone());
            background
        };

        let scale = self.scale as f32;
        let field_width = (width * 0.32).clamp(250.0 * scale, 420.0 * scale);
        let field_height = 48.0 * scale;
        let gap = 14.0 * scale;
        let group_width = field_width + gap + field_height;
        let left = (width - group_width) / 2.0;

        let title = if self.preview {
            "Lock preview"
        } else {
            "Locked"
        };
        let title_px = 34.0 * scale;
        let (title_width, _) = self.text.measure_bold(title, title_px);
        let title_baseline = self.text.baseline_for(title, height * 0.27, title_px);
        self.text.draw_bold(
            &mut canvas,
            title,
            (width - title_width) / 2.0,
            title_baseline,
            title_px,
            self.theme.bar_foreground,
        );

        let user_px = 14.0 * scale;
        let (user_width, _) = self.text.measure(&self.user, user_px);
        let user_baseline =
            self.text
                .baseline_for(&self.user, height * 0.27 + 42.0 * scale, user_px);
        self.text.draw(
            &mut canvas,
            &self.user,
            (width - user_width) / 2.0,
            user_baseline,
            user_px,
            self.theme.menu_foreground.with_alpha(0xa0),
        );

        let password_y = height * 0.46;
        let label_px = 12.0 * scale;
        let value_px = 16.0 * scale;
        let password = "*".repeat(self.password.chars().count());
        fill_rounded(
            &mut canvas,
            left,
            password_y,
            field_width,
            field_height,
            field_height / 2.0,
            self.theme.hover_background,
        );
        self.text.draw(
            &mut canvas,
            "Password",
            left + 18.0 * scale,
            self.text
                .baseline_for("Password", password_y + 15.0 * scale, label_px),
            label_px,
            self.theme.menu_foreground.with_alpha(0x90),
        );
        self.text.draw(
            &mut canvas,
            &password,
            left + 18.0 * scale,
            self.text.baseline_for(
                &password,
                password_y + field_height - 14.0 * scale,
                value_px,
            ),
            value_px,
            self.theme.bar_foreground,
        );

        self.draw_caret(&mut canvas, &password, value_px);

        if let Some((x, y, width, height)) = self.button_rect() {
            self.draw_button(&mut canvas, x, y, width, height);
        }

        if !self.message.is_empty() {
            let px = 12.0 * scale;
            let (message_width, _) = self.text.measure(&self.message, px);
            let baseline =
                self.text
                    .baseline_for(&self.message, password_y + field_height + 32.0 * scale, px);
            self.text.draw(
                &mut canvas,
                &self.message,
                (width - message_width) / 2.0,
                baseline,
                px,
                self.theme.menu_foreground.with_alpha(0xc0),
            );
        }

        let hint = if self.preview {
            "Preview only  ·  Esc to quit"
        } else {
            "Enter or click the arrow"
        };
        let px = 11.0 * scale;
        let (hint_width, _) = self.text.measure(hint, px);
        let baseline = self.text.baseline_for(hint, height - 34.0 * scale, px);
        self.text.draw(
            &mut canvas,
            hint,
            (width - hint_width) / 2.0,
            baseline,
            px,
            self.theme.menu_foreground.with_alpha(0x80),
        );

        if let Some((x, y, started)) = self.flash {
            let progress = started.elapsed().as_secs_f32() / CLICK_FLASH_DURATION.as_secs_f32();
            if progress < 1.0 {
                draw_click_flash(&mut canvas, (x, y), self.scale, progress, self.theme.accent);
            }
        }

        Ok(canvas)
    }

    fn dirty_regions(&self) -> Vec<Rect> {
        let scale = self.scale as f32;
        let mut regions = Vec::new();
        if let Some((x, y, width, height)) = self.password_rect() {
            regions.push(Rect::from_f32(x, y, width, height));
        }
        if let Some((x, y, width, height)) = self.button_rect() {
            let pad = (30.0 * scale) as i32;
            regions.push(Rect {
                x: x as i32 - pad,
                y: y as i32 - pad,
                w: width as i32 + 2 * pad,
                h: height as i32 + 2 * pad,
            });
        }
        let width = f32::from(self.width);
        let height = f32::from(self.height);
        let field_width = (width * 0.32).clamp(250.0 * scale, 420.0 * scale);
        let field_height = 48.0 * scale;
        let gap = 14.0 * scale;
        let group_width = field_width + gap + field_height;
        let left = (width - group_width) / 2.0;
        let password_y = height * 0.46;
        let _ = left;
        regions.push(Rect {
            x: 0,
            y: (password_y + field_height + 16.0 * scale) as i32,
            w: width as i32,
            h: (48.0 * scale) as i32,
        });
        regions
    }

    fn password_rect(&self) -> Option<(f32, f32, f32, f32)> {
        let width = f32::from(self.width);
        let height = f32::from(self.height);
        let scale = self.scale as f32;
        let field_width = (width * 0.32).clamp(250.0 * scale, 420.0 * scale);
        let field_height = 48.0 * scale;
        let gap = 14.0 * scale;
        let button_size = field_height;
        let group_width = field_width + gap + button_size;
        let left = (width - group_width) / 2.0;
        let password_y = height * 0.46;
        Some((left, password_y, field_width, field_height))
    }

    fn password_at(&self, x: f32, y: f32) -> bool {
        self.password_rect()
            .is_some_and(|(left, top, width, height)| {
                x >= left && x < left + width && y >= top && y < top + height
            })
    }

    fn focus_password(&mut self) {
        self.field_focused = true;
    }

    fn button_rect(&self) -> Option<(f32, f32, f32, f32)> {
        let (left, password_y, field_width, field_height) = self.password_rect()?;
        let gap = 14.0 * self.scale as f32;
        let button_size = field_height;
        Some((
            left + field_width + gap,
            password_y,
            button_size,
            field_height,
        ))
    }

    fn button_at(&self, x: f32, y: f32) -> bool {
        self.button_rect()
            .is_some_and(|(left, top, width, height)| {
                x >= left && x < left + width && y >= top && y < top + height
            })
    }

    fn button_center(&self) -> Option<(i32, i32)> {
        self.button_rect().map(|(left, top, width, height)| {
            ((left + width / 2.0) as i32, (top + height / 2.0) as i32)
        })
    }

    fn pointer_motion(&mut self, x: f32, y: f32) -> bool {
        let hover = self.button_at(x, y);
        if hover == self.hover_button {
            return false;
        }
        self.hover_button = hover;
        true
    }

    fn pointer_leave(&mut self) -> bool {
        if !self.hover_button {
            return false;
        }
        self.hover_button = false;
        true
    }

    fn start_flash(&mut self, point: (i32, i32)) {
        self.flash = Some((point.0, point.1, Instant::now()));
    }

    fn finish_flash(&mut self) {
        self.flash = None;
    }

    fn flash_progress(&self) -> Option<f32> {
        self.flash.map(|(_, _, started)| {
            (started.elapsed().as_secs_f32() / CLICK_FLASH_DURATION.as_secs_f32()).clamp(0.0, 1.0)
        })
    }

    fn draw_caret(&self, canvas: &mut Raster, text: &str, px: f32) {
        if !self.field_focused {
            return;
        }
        let Some((x, y, _width, height)) = self.password_rect() else {
            return;
        };
        let scale = self.scale as f32;
        let (text_width, _) = self.text.measure(text, px);
        let caret_width = (2.0 * scale).max(1.0);
        let caret_height = (px * 1.15).max(4.0);
        let caret_x = x + 18.0 * scale + text_width + 2.0 * scale;
        let caret_y = y + height - 14.0 * scale - caret_height + 2.0 * scale;
        fill_rounded(
            canvas,
            caret_x,
            caret_y,
            caret_width,
            caret_height,
            caret_width / 2.0,
            self.theme.accent,
        );
    }

    fn draw_button(&self, canvas: &mut Raster, x: f32, y: f32, width: f32, height: f32) {
        let fill = if self.hover_button {
            self.theme.hover_background
        } else {
            self.theme.hover_background.with_alpha(0x28)
        };
        fill_squircle(canvas, &self.theme, x, y, width, height, fill);

        let colour = if self.hover_button {
            self.theme.bar_foreground
        } else {
            self.theme.menu_foreground.with_alpha(0xb0)
        };
        draw_arrow(canvas, x, y, width, height, self.scale, colour);
    }

    fn authenticate(&mut self) -> bool {
        if self.preview {
            self.message = "Preview only".into();
            return false;
        }
        if self.password.is_empty() {
            self.message = "Enter your password".into();
            return false;
        }

        let service =
            std::env::var("MAVERICK_LOCK_PAM_SERVICE").unwrap_or_else(|_| PAM_SERVICE.into());
        let mut client = match Client::with_password(&service) {
            Ok(client) => client,
            Err(err) => {
                tracing::error!(%err, "cannot start PAM");
                self.message = "Cannot start authentication".into();
                return false;
            }
        };
        client
            .conversation_mut()
            .set_credentials(self.user.clone(), self.password.as_str());

        let result = client.authenticate();
        self.password.zeroize();

        match result {
            Ok(()) => true,
            Err(err) => {
                tracing::warn!(%err, user = %self.user, "lock screen authentication failed");
                self.message = "Authentication failed".into();
                false
            }
        }
    }

    fn handle_key(&mut self, key: Key) -> bool {
        match key {
            Key::Enter => return self.authenticate(),
            Key::Backspace => {
                self.password.pop();
                self.message.clear();
            }
            Key::Escape if self.preview => return true,
            Key::Escape => {}
            Key::Character(ch) => {
                self.password.push(ch);
                self.message.clear();
            }
            Key::Other => {}
        }
        false
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Key {
    Enter,
    Backspace,
    Escape,
    Character(char),
    Other,
}

fn draw_arrow(
    canvas: &mut Raster,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    scale: f64,
    colour: Rgba,
) {
    let centre_x = x + width / 2.0;
    let centre_y = y + height / 2.0;
    let arm = width.min(height) * 0.18;
    let thickness = (2.4 * scale as f32).max(1.0);
    let left = centre_x - arm * 1.5;
    let right = centre_x + arm * 1.5;
    let head_x = right - arm * 0.6;
    let head_y = arm * 0.65;
    let mut builder = resvg::tiny_skia::PathBuilder::new();
    builder.move_to(left, centre_y);
    builder.line_to(right, centre_y);
    builder.move_to(head_x, centre_y - head_y);
    builder.line_to(right, centre_y);
    builder.line_to(head_x, centre_y + head_y);
    let Some(path) = builder.finish() else {
        return;
    };
    let Some(mut pixmap) = canvas.pixmap() else {
        return;
    };
    let mut paint = resvg::tiny_skia::Paint::default();
    paint.set_color(resvg::tiny_skia::Color::from_rgba8(
        colour.r, colour.g, colour.b, colour.a,
    ));
    paint.anti_alias = true;
    let stroke = resvg::tiny_skia::Stroke {
        width: thickness,
        line_cap: resvg::tiny_skia::LineCap::Round,
        line_join: resvg::tiny_skia::LineJoin::Round,
        ..Default::default()
    };
    pixmap.stroke_path(
        &path,
        &paint,
        &stroke,
        resvg::tiny_skia::Transform::identity(),
        None,
    );
}

fn fill_squircle(
    canvas: &mut Raster,
    theme: &maverick_ui::theme::Theme,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    colour: Rgba,
) {
    let Some(path) = maverick_ui::theme::squircle_rect(x, y, width, height, theme.roundness())
    else {
        return;
    };
    let Some(mut pixmap) = canvas.pixmap() else {
        return;
    };
    let mut paint = resvg::tiny_skia::Paint::default();
    paint.set_color(resvg::tiny_skia::Color::from_rgba8(
        colour.r, colour.g, colour.b, colour.a,
    ));
    paint.anti_alias = true;
    pixmap.fill_path(
        &path,
        &paint,
        resvg::tiny_skia::FillRule::Winding,
        resvg::tiny_skia::Transform::identity(),
        None,
    );
}

fn fill_rounded(
    canvas: &mut Raster,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    radius: f32,
    colour: Rgba,
) {
    let Some(path) = maverick_ui::theme::rounded_rect(x, y, width, height, radius) else {
        return;
    };
    let Some(mut pixmap) = canvas.pixmap() else {
        return;
    };
    let mut paint = resvg::tiny_skia::Paint::default();
    paint.set_color(resvg::tiny_skia::Color::from_rgba8(
        colour.r, colour.g, colour.b, colour.a,
    ));
    paint.anti_alias = true;
    pixmap.fill_path(
        &path,
        &paint,
        resvg::tiny_skia::FillRule::Winding,
        resvg::tiny_skia::Transform::identity(),
        None,
    );
}

fn animate_button(
    app: &mut App,
    conn: &RustConnection,
    window: Window,
    depth: u8,
    width: u16,
    height: u16,
    point: (i32, i32),
) -> Result<()> {
    app.start_flash(point);
    loop {
        present(app, conn, window, depth, width, height, false)?;
        if app.flash_progress().unwrap_or(1.0) >= 1.0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(16));
    }
    app.finish_flash();
    Ok(())
}

fn draw_click_flash(
    canvas: &mut Raster,
    point: (i32, i32),
    scale: f64,
    progress: f32,
    accent: Rgba,
) {
    let progress = progress.clamp(0.0, 1.0);
    let fade = (1.0 - progress).powf(1.4);
    let alpha = (150.0 * fade) as u8;
    let radius = ((4.0 + 21.0 * progress) * scale as f32).max(1.0);
    let Some(mut pixmap) = canvas.pixmap() else {
        return;
    };
    let Some(path) =
        resvg::tiny_skia::PathBuilder::from_circle(point.0 as f32, point.1 as f32, radius)
    else {
        return;
    };

    let mut paint = resvg::tiny_skia::Paint::default();
    paint.set_color(resvg::tiny_skia::Color::from_rgba8(
        accent.r, accent.g, accent.b, alpha,
    ));
    paint.anti_alias = true;
    pixmap.fill_path(
        &path,
        &paint,
        resvg::tiny_skia::FillRule::Winding,
        resvg::tiny_skia::Transform::identity(),
        None,
    );
}

fn present(
    app: &mut App,
    conn: &RustConnection,
    window: Window,
    depth: u8,
    width: u16,
    height: u16,
    full: bool,
) -> Result<()> {
    let full = full || app.background_canvas.is_none();
    let canvas = app.draw()?;
    if full {
        put_rgba(conn, window, depth, width, height, &canvas.data)?;
    } else {
        for region in app.dirty_regions() {
            put_rgba_region(conn, window, depth, width, height, region, &canvas.data)?;
        }
    }
    conn.flush()?;
    Ok(())
}

#[derive(Clone, Copy)]
struct Rect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl Rect {
    fn from_f32(x: f32, y: f32, w: f32, h: f32) -> Self {
        let left = x.floor() as i32;
        let top = y.floor() as i32;
        let right = (x + w).ceil() as i32;
        let bottom = (y + h).ceil() as i32;
        Self {
            x: left,
            y: top,
            w: right - left,
            h: bottom - top,
        }
    }
}

fn put_rgba_region(
    conn: &RustConnection,
    window: Window,
    depth: u8,
    screen_width: u16,
    screen_height: u16,
    region: Rect,
    pixels: &[u8],
) -> Result<()> {
    let left = region.x.max(0);
    let top = region.y.max(0);
    let right = (region.x + region.w).min(i32::from(screen_width));
    let bottom = (region.y + region.h).min(i32::from(screen_height));
    if right <= left || bottom <= top {
        return Ok(());
    }
    let width = (right - left) as usize;
    let height = (bottom - top) as usize;
    let stride = usize::from(screen_width);
    let base_x = left as usize;
    let base_y = top as usize;
    let gc = conn.generate_id()?;
    conn.create_gc(gc, window, &x11rb::protocol::xproto::CreateGCAux::new())?;

    let max_bytes = conn.maximum_request_bytes().saturating_sub(1024).max(4);
    let max_pixels = (max_bytes / 4).max(1);
    let mut col = 0;
    while col < width {
        let cols = (width - col).min(max_pixels);
        let rows = (max_pixels / cols).max(1);
        let mut row = 0;
        while row < height {
            let chunk_rows = (height - row).min(rows);
            let mut data = Vec::with_capacity(cols * chunk_rows * 4);
            for y in row..row + chunk_rows {
                for x in col..col + cols {
                    let at = ((base_y + y) * stride + (base_x + x)) * 4;
                    data.push(pixels[at + 2]);
                    data.push(pixels[at + 1]);
                    data.push(pixels[at]);
                    data.push(pixels[at + 3]);
                }
            }
            conn.put_image(
                x11rb::protocol::xproto::ImageFormat::Z_PIXMAP,
                window,
                gc,
                cols as u16,
                chunk_rows as u16,
                (base_x + col) as i16,
                (base_y + row) as i16,
                0,
                depth,
                &data,
            )?;
            row += chunk_rows;
        }
        col += cols;
    }
    conn.free_gc(gc)?;
    Ok(())
}

fn put_rgba(
    conn: &RustConnection,
    window: Window,
    depth: u8,
    width: u16,
    height: u16,
    pixels: &[u8],
) -> Result<()> {
    let gc = conn.generate_id()?;
    conn.create_gc(gc, window, &x11rb::protocol::xproto::CreateGCAux::new())?;

    let max_bytes = conn.maximum_request_bytes().saturating_sub(1024).max(4);
    let max_pixels = (max_bytes / 4).max(1);
    let width = usize::from(width);
    let height = usize::from(height);

    let mut col = 0;
    while col < width {
        let cols = (width - col).min(max_pixels);
        let rows = (max_pixels / cols).max(1);
        let mut row = 0;
        while row < height {
            let chunk_rows = (height - row).min(rows);
            let mut data = Vec::with_capacity(cols * chunk_rows * 4);
            for y in row..row + chunk_rows {
                for x in col..col + cols {
                    let at = (y * width + x) * 4;
                    data.push(pixels[at + 2]);
                    data.push(pixels[at + 1]);
                    data.push(pixels[at]);
                    data.push(pixels[at + 3]);
                }
            }
            conn.put_image(
                x11rb::protocol::xproto::ImageFormat::Z_PIXMAP,
                window,
                gc,
                cols as u16,
                chunk_rows as u16,
                col as i16,
                row as i16,
                0,
                depth,
                &data,
            )?;
            row += chunk_rows;
        }
        col += cols;
    }

    conn.free_gc(gc)?;
    conn.flush()?;
    Ok(())
}

fn xft_dpi(conn: &RustConnection, root: Window) -> Option<f64> {
    let reply = conn
        .get_property(
            false,
            root,
            x11rb::protocol::xproto::AtomEnum::RESOURCE_MANAGER,
            x11rb::protocol::xproto::AtomEnum::STRING,
            0,
            1 << 20,
        )
        .ok()?
        .reply()
        .ok()?;
    let text = std::str::from_utf8(&reply.value).ok()?;
    text.lines().find_map(|line| {
        let value = line.trim().strip_prefix("Xft.dpi:")?;
        value.trim().parse::<f64>().ok().filter(|dpi| *dpi > 0.0)
    })
}

fn output_dpi(conn: &RustConnection, root: Window) -> Option<f64> {
    let atom = conn.intern_atom(false, b"DPI").ok()?.reply().ok()?.atom;
    if atom == x11rb::NONE {
        return None;
    }
    let integer = u32::from(x11rb::protocol::xproto::AtomEnum::INTEGER);
    let read = |output| -> Option<f64> {
        let reply = conn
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
        let dpi = i32::from_ne_bytes(reply.data.as_slice().try_into().ok()?);
        (dpi > 0).then(|| (f64::from(dpi)).clamp(48.0, 384.0))
    };
    if let Some(reply) = conn
        .randr_get_monitors(root, true)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
    {
        for monitor in reply.monitors {
            for output in monitor.outputs {
                if let Some(dpi) = read(output) {
                    return Some(dpi);
                }
            }
        }
    }
    let resources = conn
        .randr_get_screen_resources_current(root)
        .ok()?
        .reply()
        .ok()?;
    resources.outputs.into_iter().find_map(read)
}

fn display_scale(conn: &RustConnection, screen: &x11rb::protocol::xproto::Screen) -> f64 {
    let dpi = output_dpi(conn, screen.root)
        .or_else(|| xft_dpi(conn, screen.root))
        .or_else(|| std::env::var("XFT_DPI").ok()?.parse().ok())
        .or_else(|| {
            std::env::var("GDK_SCALE")
                .ok()?
                .parse::<f64>()
                .ok()
                .map(|s| s * 96.0)
        })
        .or_else(|| {
            let mm = screen.width_in_millimeters;
            (mm > 0).then(|| f64::from(screen.width_in_pixels) * 25.4 / f64::from(mm))
        })
        .unwrap_or(96.0);
    (dpi / 96.0).clamp(1.0, 4.0)
}

fn key_to_char(
    keysyms: &[u32],
    min_keycode: u8,
    per_keycode: u8,
    keycode: u8,
    state: u16,
) -> Option<char> {
    let shift = u32::from(state & 1);
    let offset =
        usize::from(keycode.checked_sub(min_keycode)?) * usize::from(per_keycode) + shift as usize;
    let keysym = *keysyms.get(offset)?;
    match keysym {
        0x20..=0x7e => char::from_u32(keysym),
        _ => None,
    }
}

fn current_user(explicit: Option<&str>) -> String {
    explicit
        .map(str::to_string)
        .or_else(|| std::env::var("USER").ok())
        .or_else(|| std::env::var("LOGNAME").ok())
        .unwrap_or_else(|| "user".into())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("maverick-lockscreen: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    use tracing_subscriber::EnvFilter;
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")),
        )
        .try_init();

    let args = Args::parse()?;
    let user = current_user(args.user.as_deref());
    let (conn, screen_num) = RustConnection::connect(None).context("cannot open the X display")?;
    let screen = &conn.setup().roots[screen_num];
    let root = screen.root;
    let width = screen.width_in_pixels;
    let height = screen.height_in_pixels;
    let depth = screen.root_depth;

    let window = conn.generate_id()?;
    conn.create_window(
        depth,
        window,
        root,
        0,
        0,
        width,
        height,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new()
            .background_pixel(0)
            .override_redirect(1)
            .cursor(x11rb::NONE)
            .event_mask(
                EventMask::EXPOSURE
                    | EventMask::KEY_PRESS
                    | EventMask::KEY_RELEASE
                    | EventMask::BUTTON_PRESS
                    | EventMask::POINTER_MOTION
                    | EventMask::LEAVE_WINDOW
                    | EventMask::VISIBILITY_CHANGE,
            ),
    )?;
    let title = b"maverick-lockscreen";
    conn.change_property(
        x11rb::protocol::xproto::PropMode::REPLACE,
        window,
        x11rb::protocol::xproto::AtomEnum::WM_NAME,
        x11rb::protocol::xproto::AtomEnum::STRING,
        8,
        title.len() as u32,
        title,
    )?;
    conn.map_window(window)?;
    if let Err(err) = maverick_ui::display::apply(&conn, screen.root, true) {
        tracing::warn!(%err, "cannot apply the display DPI settings");
    }
    let scale = display_scale(&conn, screen);
    let cursor_size = (24.0 * scale).round().max(1.0) as u32;
    if let Err(err) = maverick_ui::cursor::install_with_size(&conn, window, root, cursor_size) {
        tracing::warn!(%err, "cannot install the cursor theme");
    }
    conn.configure_window(
        window,
        &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE),
    )?;
    conn.set_input_focus(InputFocus::POINTER_ROOT, window, x11rb::CURRENT_TIME)?;
    conn.flush()?;

    let mut keyboard_grabbed = false;
    let mut pointer_grabbed = false;
    if !args.preview {
        let mut last_status = None;
        let mut keyboard_ok = false;
        for _ in 0..20 {
            let reply = conn
                .grab_keyboard(
                    false,
                    window,
                    x11rb::CURRENT_TIME,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                )?
                .reply()?;
            if reply.status == GrabStatus::SUCCESS {
                keyboard_ok = true;
                break;
            }
            last_status = Some(reply.status);
            if !matches!(
                reply.status,
                GrabStatus::ALREADY_GRABBED | GrabStatus::FROZEN
            ) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if !keyboard_ok {
            bail!("cannot grab the keyboard: {:?}", last_status);
        }
        keyboard_grabbed = true;

        let mut last_status = None;
        let mut pointer_ok = false;
        for _ in 0..20 {
            let reply = conn
                .grab_pointer(
                    false,
                    window,
                    EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                    window,
                    x11rb::NONE,
                    x11rb::CURRENT_TIME,
                )?
                .reply()?;
            if reply.status == GrabStatus::SUCCESS {
                pointer_ok = true;
                break;
            }
            last_status = Some(reply.status);
            if !matches!(
                reply.status,
                GrabStatus::ALREADY_GRABBED | GrabStatus::FROZEN
            ) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if !pointer_ok {
            let _ = conn.ungrab_keyboard(x11rb::CURRENT_TIME);
            bail!("cannot grab the pointer: {:?}", last_status);
        }
        pointer_grabbed = true;
    }

    let min_keycode = conn.setup().min_keycode;
    let count = conn.setup().max_keycode - min_keycode + 1;
    let mapping = conn.get_keyboard_mapping(min_keycode, count)?.reply()?;
    let mut app = App::new(width, height, scale, args.preview, user)?;

    'event: loop {
        let event = conn.wait_for_event()?;
        match event {
            Event::Expose(event) if event.window == window => {
                present(&mut app, &conn, window, depth, width, height, true)?;
            }
            Event::VisibilityNotify(event)
                if event.window == window && event.state != Visibility::UNOBSCURED =>
            {
                conn.configure_window(
                    window,
                    &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE),
                )?;
                conn.flush()?;
            }
            Event::ButtonPress(event) if event.event == window && event.detail == 1 => {
                let x = f32::from(event.event_x);
                let y = f32::from(event.event_y);
                if app.button_at(x, y) {
                    animate_button(
                        &mut app,
                        &conn,
                        window,
                        depth,
                        width,
                        height,
                        (i32::from(event.event_x), i32::from(event.event_y)),
                    )?;
                    if app.handle_key(Key::Enter) {
                        break 'event;
                    }
                    present(&mut app, &conn, window, depth, width, height, false)?;
                } else if app.password_at(x, y) {
                    conn.set_input_focus(InputFocus::POINTER_ROOT, window, x11rb::CURRENT_TIME)?;
                    app.focus_password();
                    present(&mut app, &conn, window, depth, width, height, false)?;
                }
            }
            Event::MotionNotify(event) if event.event == window => {
                if app.pointer_motion(f32::from(event.event_x), f32::from(event.event_y)) {
                    present(&mut app, &conn, window, depth, width, height, false)?;
                }
            }
            Event::LeaveNotify(event) if event.event == window => {
                if app.pointer_leave() {
                    present(&mut app, &conn, window, depth, width, height, false)?;
                }
            }
            Event::KeyPress(event) if event.event == window => {
                let keycode = event.detail;
                let state = event.state;
                let sym = keycode
                    .checked_sub(min_keycode)
                    .and_then(|offset| {
                        mapping
                            .keysyms
                            .get(usize::from(offset) * usize::from(mapping.keysyms_per_keycode))
                    })
                    .copied()
                    .unwrap_or(0);
                let key = match sym {
                    0xff0d => Key::Enter,
                    0xff08 => Key::Backspace,
                    0xff1b => Key::Escape,
                    _ => key_to_char(
                        &mapping.keysyms,
                        min_keycode,
                        mapping.keysyms_per_keycode,
                        keycode,
                        state.into(),
                    )
                    .map(Key::Character)
                    .unwrap_or(Key::Other),
                };
                if key == Key::Enter
                    && let Some(point) = app.button_center()
                {
                    animate_button(&mut app, &conn, window, depth, width, height, point)?;
                }
                if app.handle_key(key) {
                    break 'event;
                }
                present(&mut app, &conn, window, depth, width, height, false)?;
            }
            _ => {}
        }
    }

    if pointer_grabbed {
        let _ = conn.ungrab_pointer(x11rb::CURRENT_TIME);
    }
    if keyboard_grabbed {
        let _ = conn.ungrab_keyboard(x11rb::CURRENT_TIME);
    }
    if let Ok(cookie) = conn.intern_atom(false, b"_MAVERICK_LOCK_ENDED")
        && let Ok(reply) = cookie.reply()
    {
        let event = x11rb::protocol::xproto::ClientMessageEvent {
            response_type: x11rb::protocol::xproto::CLIENT_MESSAGE_EVENT,
            format: 32,
            sequence: 0,
            window: root,
            type_: reply.atom,
            data: x11rb::protocol::xproto::ClientMessageData::from([0u32; 5]),
        };
        if let Err(err) = conn.send_event(false, root, EventMask::SUBSTRUCTURE_NOTIFY, event) {
            tracing::warn!(%err, "cannot notify the WM that the lock ended");
        }
    }
    let _ = conn.destroy_window(window);
    conn.flush()?;
    Ok(())
}
