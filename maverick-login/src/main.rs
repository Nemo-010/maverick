//! Minimal graphical greeter for greetd.
//!
//! greetd owns PAM, the session and the X server lifetime. This process only
//! draws the login UI, talks the length-prefixed JSON protocol and asks greetd
//! to start the selected session.

use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use maverick_ui::text::TextEngine;
use maverick_ui::theme::{Raster, Rgba, Theme, ThemeConfig};
use maverick_ui::wallpaper::{Wallpaper, WallpaperRenderer, WallpaperTarget};
use serde::{Deserialize, Serialize};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::Event;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xproto::{
    ConnectionExt as _, CreateWindowAux, EventMask, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;

const DEFAULT_SESSION: &str = "maverick";
const CLICK_FLASH_DURATION: Duration = Duration::from_millis(360);

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Request {
    CreateSession { username: String },
    PostAuthMessageResponse { response: Option<String> },
    StartSession { cmd: Vec<String>, env: Vec<String> },
    CancelSession,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Response {
    Success,
    Error {
        error_type: ErrorType,
        description: String,
    },
    AuthMessage {
        auth_message_type: AuthMessageType,
        auth_message: String,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ErrorType {
    Error,
    AuthError,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum AuthMessageType {
    Visible,
    Secret,
    Info,
    Error,
    #[serde(other)]
    Other,
}

struct Greetd {
    stream: UnixStream,
}

impl Greetd {
    fn connect() -> Result<Self> {
        let path = std::env::var("GREETD_SOCK").context("GREETD_SOCK is not set")?;
        let stream = UnixStream::connect(path).context("cannot connect to greetd")?;
        Ok(Self { stream })
    }

    fn request(&mut self, request: &Request) -> Result<Response> {
        let body = serde_json::to_vec(request)?;
        let length = u32::try_from(body.len()).context("greetd message too large")?;
        self.stream.write_all(&length.to_ne_bytes())?;
        self.stream.write_all(&body)?;
        self.stream.flush()?;

        let mut length = [0u8; 4];
        self.stream.read_exact(&mut length)?;
        let length = u32::from_ne_bytes(length) as usize;
        let mut body = vec![0u8; length];
        self.stream.read_exact(&mut body)?;
        serde_json::from_slice(&body).context("cannot decode greetd response")
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Screen {
    Users,
    Password,
}

/// Local login accounts: regular users with a usable shell.
fn user_list() -> Vec<String> {
    let Ok(text) = fs::read_to_string("/etc/passwd") else {
        return Vec::new();
    };
    let mut users: Vec<String> = text
        .lines()
        .filter_map(|line| {
            let mut fields = line.split(':');
            let name = fields.next()?;
            let _password = fields.next()?;
            let uid: u32 = fields.next()?.parse().ok()?;
            let _gid = fields.next()?;
            let _gecos = fields.next()?;
            let _home = fields.next()?;
            let shell = fields.next().unwrap_or("");
            if !(1000..60000).contains(&uid) {
                return None;
            }
            if shell.ends_with("nologin") || shell.ends_with("false") {
                return None;
            }
            Some(name.to_string())
        })
        .collect();
    users.sort();
    users
}

struct Login {
    users: Vec<String>,
    selected: usize,
    username: String,
    password: String,
    screen: Screen,
    message: String,
    session: String,
    greetd: Option<Greetd>,
    retrying: bool,
}

impl Login {
    fn new() -> Self {
        let users = user_list();
        let mut login = Self {
            users,
            selected: 0,
            username: String::new(),
            password: String::new(),
            screen: Screen::Users,
            message: String::new(),
            session: session_command(),
            greetd: None,
            retrying: false,
        };
        match login.users.len() {
            0 => login.message = "No local users found".into(),
            1 => {
                login.username = login.users[0].clone();
                login.screen = Screen::Password;
                login.create_session();
            }
            _ => {}
        }
        login
    }

    fn enter(&mut self) {
        match self.screen {
            Screen::Users => self.choose(),
            Screen::Password => self.answer_auth(),
        }
    }

    fn select(&mut self, delta: isize) {
        if self.users.is_empty() {
            return;
        }
        let len = self.users.len() as isize;
        self.selected = (self.selected as isize + delta).rem_euclid(len) as usize;
    }

    fn select_first(&mut self) {
        self.selected = 0;
    }

    fn select_last(&mut self) {
        self.selected = self.users.len().saturating_sub(1);
    }

    fn choose(&mut self) {
        let Some(username) = self.users.get(self.selected).cloned() else {
            self.message = "No user selected".into();
            return;
        };
        self.username = username;
        self.password.clear();
        self.screen = Screen::Password;
        self.create_session();
    }

    fn back(&mut self) {
        if self.screen == Screen::Password && self.users.len() > 1 {
            self.cancel();
            self.password.clear();
            self.message.clear();
            self.screen = Screen::Users;
        }
    }

    fn create_session(&mut self) {
        if self.username.is_empty() {
            self.message = "No user selected".into();
            return;
        }
        let mut greetd = match Greetd::connect() {
            Ok(greetd) => greetd,
            Err(err) => {
                self.message = format!("{err:#}");
                return;
            }
        };
        let request = Request::CreateSession {
            username: self.username.clone(),
        };
        match greetd.request(&request) {
            Ok(response) => {
                self.greetd = Some(greetd);
                self.handle_response(response);
            }
            Err(err) => self.message = format!("{err:#}"),
        }
    }

    fn answer_auth(&mut self) {
        let Some(greetd) = self.greetd.as_mut() else {
            self.message = "No authentication session".into();
            return;
        };
        let request = Request::PostAuthMessageResponse {
            response: Some(self.password.clone()),
        };
        match greetd.request(&request) {
            Ok(response) => {
                self.password.clear();
                self.handle_response(response);
            }
            Err(err) => self.message = format!("{err:#}"),
        }
    }

    fn handle_response(&mut self, response: Response) {
        match response {
            Response::Success => self.start_session(),
            Response::Error {
                error_type,
                description,
            } => {
                self.screen = Screen::Password;
                self.message = description;
                if matches!(error_type, ErrorType::AuthError) {
                    // greetd ends the authentication session on a failed
                    // attempt, so start a fresh one for the retry. Guard the
                    // recreate to avoid recursing if CreateSession also fails.
                    self.password.clear();
                    self.greetd = None;
                    if !self.retrying {
                        self.retrying = true;
                        self.create_session();
                        self.retrying = false;
                    }
                }
            }
            Response::AuthMessage {
                auth_message_type,
                auth_message,
            } => {
                self.screen = Screen::Password;
                self.message = auth_message;
                if matches!(
                    auth_message_type,
                    AuthMessageType::Secret | AuthMessageType::Visible
                ) {
                    self.password.clear();
                }
            }
        }
    }

    fn cancel(&mut self) {
        if let Some(greetd) = self.greetd.as_mut() {
            let _ = greetd.request(&Request::CancelSession);
        }
        self.greetd = None;
    }

    fn start_session(&mut self) {
        let Some(mut greetd) = self.greetd.take() else {
            self.message = "No greetd session".into();
            return;
        };
        let request = Request::StartSession {
            cmd: vec![self.session.clone()],
            env: vec![
                "XDG_SESSION_TYPE=x11".into(),
                "XDG_SESSION_DESKTOP=maverick".into(),
                "DESKTOP_SESSION=maverick".into(),
                "XDG_CURRENT_DESKTOP=Maverick".into(),
            ],
        };
        match greetd.request(&request) {
            Ok(Response::Success) => std::process::exit(0),
            Ok(Response::Error { description, .. }) => self.message = description,
            Ok(_) => self.message = "Unexpected greetd response".into(),
            Err(err) => self.message = format!("{err:#}"),
        }
    }
}

fn session_command() -> String {
    let path = "/usr/share/xsessions/maverick.desktop";
    let Ok(text) = fs::read_to_string(path) else {
        return DEFAULT_SESSION.into();
    };
    text.lines()
        .find_map(|line| line.strip_prefix("Exec="))
        .map(str::trim)
        .filter(|exec| !exec.is_empty())
        .unwrap_or(DEFAULT_SESSION)
        .to_string()
}

struct App {
    width: u16,
    height: u16,
    scale: f64,
    theme: Theme,
    text: TextEngine,
    wallpaper: Wallpaper,
    background: WallpaperRenderer,
    background_canvas: Option<Raster>,
    login: Login,
    hover_button: bool,
    flash: Option<(i32, i32, Instant)>,
    field_focused: bool,
}

impl App {
    fn new(width: u16, height: u16, scale: f64) -> Result<Self> {
        let theme = Theme::load(&ThemeConfig::default(), (9.0 * scale).round() as u16, false)?;
        let text = TextEngine::new("")?;
        let wallpaper = Wallpaper::load_system_for(WallpaperTarget::Login).unwrap_or_else(|err| {
            tracing::warn!(%err, "cannot load system wallpaper, using the theme background");
            Wallpaper::default()
        });
        Ok(Self {
            width,
            height,
            scale,
            theme,
            text,
            wallpaper,
            background: WallpaperRenderer::default(),
            background_canvas: None,
            login: Login::new(),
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
                        a: 0x55,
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
        let field_width = (width * 0.34).clamp(260.0 * scale, 460.0 * scale);
        let field_height = 48.0 * scale;
        let field_left = (width - field_width) / 2.0;
        let title_px = 34.0 * scale;
        let label_px = 12.0 * scale;
        let value_px = 16.0 * scale;

        let (title_width, _) = self.text.measure_bold("Maverick", title_px);
        let title_baseline = self.text.baseline_for("Maverick", height * 0.28, title_px);
        self.text.draw_bold(
            &mut canvas,
            "Maverick",
            (width - title_width) / 2.0,
            title_baseline,
            title_px,
            self.theme.bar_foreground,
        );

        let message_y = match self.login.screen {
            Screen::Users => {
                const MAX_VISIBLE: usize = 6;
                let users = self.login.users.clone();
                let selected = self.login.selected;
                let row_height = 42.0 * scale;
                let gap = 8.0 * scale;
                let visible = users.len().min(MAX_VISIBLE);
                let offset = if selected < visible {
                    0
                } else {
                    selected + 1 - visible
                };
                let list_height =
                    visible as f32 * row_height + visible.saturating_sub(1) as f32 * gap;
                let start_y = (height - list_height) / 2.0;
                for (index, name) in users.iter().enumerate().skip(offset).take(visible) {
                    let row_y = start_y + (index - offset) as f32 * (row_height + gap);
                    self.draw_user_row(
                        &mut canvas,
                        name,
                        field_left,
                        row_y,
                        field_width,
                        row_height,
                        index == selected,
                        value_px,
                    );
                }
                if users.is_empty() {
                    height * 0.5
                } else {
                    start_y + list_height + 24.0 * scale
                }
            }
            Screen::Password => {
                let gap = 14.0 * scale;
                let group_width = field_width + gap + field_height;
                let left = (width - group_width) / 2.0;
                let username_y = height * 0.43;
                let username = self.login.username.clone();
                self.draw_field(
                    &mut canvas,
                    "Username",
                    &username,
                    left,
                    username_y,
                    field_width,
                    field_height,
                    label_px,
                    value_px,
                    false,
                );
                let password_y = username_y + field_height + 18.0 * scale;
                let password = "*".repeat(self.login.password.chars().count());
                self.draw_field(
                    &mut canvas,
                    "Password",
                    &password,
                    left,
                    password_y,
                    field_width,
                    field_height,
                    label_px,
                    value_px,
                    true,
                );
                self.draw_caret(&mut canvas, &password, value_px);
                password_y + field_height + 32.0
            }
        };

        if let Some((x, y, width, height)) = self.button_rect() {
            self.draw_button(&mut canvas, x, y, width, height);
        }

        if !self.login.message.is_empty() {
            let px = 12.0 * scale;
            let (message_width, _) = self.text.measure(&self.login.message, px);
            let baseline = self.text.baseline_for(&self.login.message, message_y, px);
            self.text.draw(
                &mut canvas,
                &self.login.message,
                (width - message_width) / 2.0,
                baseline,
                px,
                self.theme.menu_foreground.with_alpha(0xc0),
            );
        }

        let hint = match self.login.screen {
            Screen::Users if self.login.users.len() > 1 => {
                "Up/Down select  ·  Enter continue  ·  Esc to quit"
            }
            Screen::Users => "Enter to continue  ·  Esc to quit",
            Screen::Password if self.login.users.len() > 1 => {
                "Enter or click the arrow  ·  Esc to go back"
            }
            Screen::Password => "Enter or click the arrow  ·  Esc to quit",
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
        if self.login.screen != Screen::Password {
            return Vec::new();
        }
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
        let field_height = 48.0 * scale;
        let username_y = height * 0.43;
        let password_y = username_y + field_height + 18.0 * scale;
        regions.push(Rect {
            x: 0,
            y: (password_y + field_height + 16.0 * scale) as i32,
            w: width as i32,
            h: (48.0 * scale) as i32,
        });
        regions
    }

    fn password_rect(&self) -> Option<(f32, f32, f32, f32)> {
        if self.login.screen != Screen::Password {
            return None;
        }
        let width = f32::from(self.width);
        let height = f32::from(self.height);
        let scale = self.scale as f32;
        let field_width = (width * 0.34).clamp(260.0 * scale, 460.0 * scale);
        let field_height = 48.0 * scale;
        let gap = 14.0 * scale;
        let button_size = field_height;
        let group_width = field_width + gap + button_size;
        let left = (width - group_width) / 2.0;
        let username_y = height * 0.43;
        let password_y = username_y + field_height + 18.0 * scale;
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

    #[allow(clippy::too_many_arguments)]
    fn draw_field(
        &mut self,
        canvas: &mut Raster,
        label: &str,
        value: &str,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        label_px: f32,
        value_px: f32,
        focused: bool,
    ) {
        let colour = if focused {
            self.theme.hover_background
        } else {
            self.theme.hover_background.with_alpha(0x18)
        };
        fill_squircle(canvas, &self.theme, x, y, width, height, colour);

        let scale = self.scale as f32;
        let label_colour = self.theme.menu_foreground.with_alpha(0x90);
        self.text.draw(
            canvas,
            label,
            x + 18.0 * scale,
            self.text.baseline_for(label, y + 15.0 * scale, label_px),
            label_px,
            label_colour,
        );
        self.text.draw(
            canvas,
            value,
            x + 18.0 * scale,
            self.text
                .baseline_for(value, y + height - 14.0 * scale, value_px),
            value_px,
            self.theme.bar_foreground,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_user_row(
        &mut self,
        canvas: &mut Raster,
        name: &str,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        selected: bool,
        value_px: f32,
    ) {
        let colour = if selected {
            self.theme.hover_background
        } else {
            self.theme.hover_background.with_alpha(0x18)
        };
        fill_squircle(canvas, &self.theme, x, y, width, height, colour);
        let scale = self.scale as f32;
        let text_colour = if selected {
            self.theme.bar_foreground
        } else {
            self.theme.menu_foreground.with_alpha(0xb0)
        };
        self.text.draw(
            canvas,
            name,
            x + 18.0 * scale,
            self.text.baseline_for(name, y + height / 2.0, value_px),
            value_px,
            text_colour,
        );
    }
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
    if app.button_rect().is_none() {
        return Ok(());
    }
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

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("maverick-login: {err:#}");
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
            .event_mask(
                EventMask::EXPOSURE
                    | EventMask::KEY_PRESS
                    | EventMask::KEY_RELEASE
                    | EventMask::BUTTON_PRESS
                    | EventMask::POINTER_MOTION
                    | EventMask::LEAVE_WINDOW,
            ),
    )?;
    let title = b"maverick-login";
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
    if let Err(err) = maverick_ui::display::apply(&conn, screen.root, false) {
        tracing::warn!(%err, "cannot apply the display DPI settings");
    }
    let scale = display_scale(&conn, screen);
    let cursor_size = (24.0 * scale).round().max(1.0) as u32;
    if let Err(err) = maverick_ui::cursor::install_with_size(&conn, window, root, cursor_size) {
        tracing::warn!(%err, "cannot install the cursor theme");
    }
    conn.set_input_focus(
        x11rb::protocol::xproto::InputFocus::POINTER_ROOT,
        window,
        x11rb::CURRENT_TIME,
    )?;
    conn.flush()?;

    let min_keycode = conn.setup().min_keycode;
    let count = conn.setup().max_keycode - min_keycode + 1;
    let mapping = conn.get_keyboard_mapping(min_keycode, count)?.reply()?;
    let mut app = App::new(width, height, scale)?;

    loop {
        let event = conn.wait_for_event()?;
        match event {
            Event::Expose(event) if event.window == window => {
                present(&mut app, &conn, window, depth, width, height, true)?;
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
                    app.login.enter();
                    present(&mut app, &conn, window, depth, width, height, true)?;
                } else if app.password_at(x, y) {
                    conn.set_input_focus(
                        x11rb::protocol::xproto::InputFocus::POINTER_ROOT,
                        window,
                        x11rb::CURRENT_TIME,
                    )?;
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
                let screen_before = app.login.screen;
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
                match sym {
                    0xff1b => {
                        if app.login.screen == Screen::Password && app.login.users.len() > 1 {
                            app.login.back();
                        } else {
                            app.login.cancel();
                            break;
                        }
                    }
                    0xff0d => {
                        if let Some(point) = app.button_center() {
                            animate_button(&mut app, &conn, window, depth, width, height, point)?;
                        }
                        app.login.enter();
                    }
                    0xff50 => {
                        if app.login.screen == Screen::Users {
                            app.login.select_first();
                        }
                    }
                    0xff57 => {
                        if app.login.screen == Screen::Users {
                            app.login.select_last();
                        }
                    }
                    0xff52 | 0xfe20 => {
                        if app.login.screen == Screen::Users {
                            app.login.select(-1);
                        }
                    }
                    0xff54 | 0xff09 => {
                        if app.login.screen == Screen::Users {
                            app.login.select(1);
                        }
                    }
                    0xff08 => {
                        if app.login.screen == Screen::Password {
                            app.login.password.pop();
                        }
                    }
                    _ => {
                        if app.login.screen == Screen::Password {
                            if let Some(ch) = key_to_char(
                                &mapping.keysyms,
                                min_keycode,
                                mapping.keysyms_per_keycode,
                                keycode,
                                state.into(),
                            ) {
                                app.login.password.push(ch);
                            }
                        }
                    }
                }
                let full = screen_before != app.login.screen || app.login.screen == Screen::Users;
                present(&mut app, &conn, window, depth, width, height, full)?;
            }
            _ => {}
        }
    }

    let _ = conn.destroy_window(window);
    conn.flush()?;
    Ok(())
}
