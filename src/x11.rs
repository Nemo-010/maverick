//! Everything that touches the X server.
//!
//! `x11rb` is used directly: the WM speaks the protocol itself, with no
//! toolkit, no Xlib and no xcb underneath. What lives here is the connection,
//! the interned atoms, the per-output scale table, the ARGB visual lookup and
//! the keysym/keycode map; the policy is in `wm`.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::os::fd::AsRawFd;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::shm::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    self, AtomEnum, ConnectionExt as _, VisualClass, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

pub mod atoms;

pub use atoms::Atoms;

/// One output, with the scale that output asks for. `scale` is 1.0 unless
/// something published a `DPI` property for it.
#[derive(Debug, Clone, PartialEq)]
pub struct Output {
    /// RandR monitor name, e.g. `DP-1`; empty only for a synthesised output.
    pub name: String,
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
    /// The scale this monitor asks for: its `DPI` over 96, or the
    /// desktop-wide fallback when it publishes none. See [`crate::scale`].
    pub scale: f64,
    /// Vertical refresh of the mode currently driving the output. 60 when the
    /// server does not expose usable mode timings.
    pub refresh_hz: f32,
    pub primary: bool,
}

impl Output {
    pub fn contains(&self, px: i32, py: i32) -> bool {
        px >= i32::from(self.x)
            && py >= i32::from(self.y)
            && px < i32::from(self.x) + i32::from(self.width)
            && py < i32::from(self.y) + i32::from(self.height)
    }

    /// One display frame for this output.
    pub fn frame_interval(&self) -> Duration {
        let hz = if self.refresh_hz.is_finite() && self.refresh_hz >= 20.0 {
            self.refresh_hz
        } else {
            60.0
        };
        Duration::from_secs_f64(1.0 / f64::from(hz))
    }
}

/// Both directions of the keyboard mapping.
#[derive(Debug, Default)]
pub struct Keymap {
    pub sym_to_code: HashMap<u32, xproto::Keycode>,
    pub code_to_syms: HashMap<xproto::Keycode, (u32, u32)>,
}

/// Keep a few common surface sizes, so alternating between a bar frame and a
/// menu row does not tear down and re-map a segment on every upload.
const SHM_POOL: usize = 16;
/// Total shared-memory the pool may hold. A 4K wallpaper needs a segment of its
/// own size, so the cap is what stops a second copy of it from being mapped
/// just to skip one round trip.
const SHM_POOL_BYTES: usize = 8 * 1024 * 1024;
/// Below this, a plain PutImage is cheaper than a shared-memory round trip.
const SHM_MIN_BYTES: usize = 4096;

struct ShmSegment {
    id: shm::Seg,
    address: *mut u8,
    length: usize,
    width: u16,
    height: u16,
}

impl ShmSegment {
    fn new(connection: &RustConnection, width: u16, height: u16) -> Option<Self> {
        let length = usize::from(width)
            .checked_mul(usize::from(height))?
            .checked_mul(4)?;
        let id = connection.generate_id().ok()?;
        let reply = connection
            .shm_create_segment(id, length as u32, false)
            .ok()?
            .reply()
            .ok()?;
        let fd = reply.shm_fd;
        // SAFETY: the descriptor is valid for the mapping we request.
        let address = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                length,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if address == libc::MAP_FAILED {
            let _ = connection.shm_detach(id);
            return None;
        }
        tracing::debug!(width, height, "using MIT-SHM for image uploads");
        Some(Self {
            id,
            address: address as *mut u8,
            length,
            width,
            height,
        })
    }

    fn fits(&self, width: u16, height: u16) -> bool {
        self.width == width && self.height == height
    }

    fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: the mapping is valid for `length` bytes and not aliased
        // while this mutable borrow is alive.
        unsafe { std::slice::from_raw_parts_mut(self.address, self.length) }
    }

    fn destroy(&mut self, connection: &RustConnection) {
        if !self.address.is_null() {
            // SAFETY: address and length came from mmap.
            unsafe {
                libc::munmap(self.address as *mut libc::c_void, self.length);
            }
            self.address = std::ptr::null_mut();
        }
        let _ = connection.shm_detach(self.id);
    }
}

impl Drop for ShmSegment {
    fn drop(&mut self) {
        if !self.address.is_null() {
            // SAFETY: address and length came from mmap.
            unsafe {
                libc::munmap(self.address as *mut libc::c_void, self.length);
            }
        }
    }
}

pub struct X11 {
    pub conn: RustConnection,
    pub screen_num: usize,
    pub root: Window,
    pub atoms: Atoms,
    /// Depth and visual for windows that need an alpha channel: decorations with
    /// rounded corners and the bar. `None` when the server has no 32-bit
    /// TrueColor visual, in which case those windows are drawn opaque.
    pub argb: Option<(u8, u32)>,
    /// A colormap for the ARGB visual, created at startup.
    ///
    /// X11 requires `CWColormap` when a window's visual differs from its
    /// parent's, and the ARGB visual always differs from the root's. Without
    /// it the server answers `BadMatch` and the window is never created.
    pub argb_colormap: Option<u32>,
    /// Per-monitor scale, read once and re-read on every RandR event.
    pub monitor_dpi: crate::scale::MonitorDpi,
    pub width: u16,
    pub height: u16,
    shm: RefCell<Vec<ShmSegment>>,
    /// Segments whose `ShmPutImage` the server may not have read yet. The
    /// protocol only allows reuse after the request is processed, so a size
    /// that comes round again while still in flight is synchronised first.
    shm_inflight: RefCell<HashSet<shm::Seg>>,
    shm_failed: Cell<bool>,
    /// The first SHM upload is checked for a protocol error; later ones are
    /// fire-and-forget so a normal frame does not wait for a round trip.
    shm_verified: Cell<bool>,
    /// One GC per destination depth, created on first use and kept for the
    /// life of the connection. A GC is only valid for drawables of its own
    /// depth, and creating plus freeing one per damage rectangle used to cost
    /// two extra requests for every upload.
    gcs: RefCell<HashMap<u8, u32>>,
    uploads: Cell<u64>,
    uploaded_pixels: Cell<u64>,
}

/// Core-font cursors used while moving and resizing. `x11rb::NONE` means the
/// server keeps whatever cursor the window already has.
#[derive(Debug, Clone, Copy)]
pub struct Cursors {
    pub move_: u32,
    pub resize_h: u32,
    pub resize_v: u32,
    pub resize_diag: u32,
    /// The plain arrow, used to put a window back to "no special cursor".
    pub left_ptr: u32,
    /// The hand, for something clickable such as a slider or a button.
    pub hand: u32,
}

impl Cursors {
    pub fn none() -> Self {
        Self {
            move_: x11rb::NONE,
            resize_h: x11rb::NONE,
            resize_v: x11rb::NONE,
            resize_diag: x11rb::NONE,
            left_ptr: x11rb::NONE,
            hand: x11rb::NONE,
        }
    }
}

impl X11 {
    /// Load the classic cursor-font glyphs once. XC_* constants are glyph
    /// indices in the server's `cursor` font; the mask for a shape is the next
    /// glyph. White on black stays visible on both light and dark windows.
    pub fn create_cursors(&self) -> Result<Cursors> {
        let font = self.conn.generate_id()?;
        self.conn.open_font(font, b"cursor")?.check()?;

        let make = |glyph: u16| -> Result<u32> {
            let cursor = self.conn.generate_id()?;
            let mask = glyph.saturating_add(1);
            self.conn
                .create_glyph_cursor(
                    cursor, font, font, glyph, mask, 0xffff, 0xffff, 0xffff, 0x0000, 0x0000, 0x0000,
                )?
                .check()?;
            Ok(cursor)
        };

        // XC_left_ptr, XC_fleur, XC_sb_h_double_arrow, XC_sb_v_double_arrow,
        // XC_sizing.
        let cursors = Cursors {
            move_: make(52)?,
            resize_h: make(108)?,
            resize_v: make(116)?,
            resize_diag: make(120)?,
            // XC_left_ptr and XC_hand2: the two cursors a clickable surface
            // needs, so a slider says it can be dragged and a row says it can
            // be clicked.
            left_ptr: make(68)?,
            hand: make(60)?,
        };

        let _ = self.conn.close_font(font);
        Ok(cursors)
    }

    pub fn connect() -> Result<Self> {
        let (conn, screen_num) =
            RustConnection::connect(None).context("cannot open the X display (is DISPLAY set?)")?;

        let screen = &conn.setup().roots[screen_num];
        let root = screen.root;
        let width = screen.width_in_pixels;
        let height = screen.height_in_pixels;

        let atoms = Atoms::intern_all(&conn)?;
        let argb = find_argb_visual(&conn, screen_num);

        // A depth the screen lists is not proof that windows can be created
        // with it. Probe once, and fall back to the root depth with a message
        // rather than failing to start on a server that does not allow it.
        let (argb, argb_colormap) = match argb {
            Some((depth, visual)) => match probe_argb(&conn, root, depth, visual) {
                Ok(colormap) => (Some((depth, visual)), Some(colormap)),
                Err(err) => {
                    tracing::warn!(
                        depth,
                        visual,
                        %err,
                        "no usable 32-bit visual; frames and the bar will be opaque"
                    );
                    (None, None)
                }
            },
            None => {
                tracing::warn!("no 32-bit visual; frames and the bar will be opaque");
                (None, None)
            }
        };

        let monitor_dpi = crate::scale::MonitorDpi::read(&conn, root);

        Ok(Self {
            conn,
            screen_num,
            root,
            atoms,
            argb,
            argb_colormap,
            monitor_dpi,
            width,
            height,
            shm: RefCell::new(Vec::new()),
            shm_inflight: RefCell::new(HashSet::new()),
            shm_failed: Cell::new(false),
            shm_verified: Cell::new(false),
            gcs: RefCell::new(HashMap::new()),
            uploads: Cell::new(0),
            uploaded_pixels: Cell::new(0),
        })
    }

    /// Depth to create frame and bar windows with: 32 when an alpha channel
    /// is available, else the root depth.
    pub fn root_depth(&self) -> u8 {
        self.conn.setup().roots[self.screen_num].root_depth
    }

    pub fn frame_depth(&self) -> u8 {
        match self.argb {
            Some((depth, _)) => depth,
            None => self.conn.setup().roots[self.screen_num].root_depth,
        }
    }

    /// Visual to match [`Self::frame_depth`]. Zero means CopyFromParent.
    pub fn frame_visual(&self) -> u32 {
        self.argb.map_or(0, |(_, visual)| visual)
    }

    pub fn flush(&self) {
        let _ = self.conn.flush();
    }

    /// Flush queued requests and wait for the server to process them.
    fn sync(&self) {
        if let Ok(cookie) = self.conn.get_input_focus() {
            let _ = cookie.reply();
        }
    }

    /// Take `SUBSTRUCTURE_REDIRECT` on the root. This one call decides whether
    /// we are *the* window manager: it fails with `BadAccess` when another WM
    /// already holds it, which is what stops two WMs fighting over a display.
    pub fn acquire_wm(&self) -> Result<()> {
        use x11rb::protocol::xproto::{ChangeWindowAttributesAux, EventMask};

        let aux = ChangeWindowAttributesAux::new().event_mask(
            EventMask::SUBSTRUCTURE_REDIRECT
                | EventMask::SUBSTRUCTURE_NOTIFY
                | EventMask::PROPERTY_CHANGE
                | EventMask::STRUCTURE_NOTIFY
                | EventMask::FOCUS_CHANGE
                | EventMask::KEY_PRESS
                | EventMask::BUTTON_PRESS
                | EventMask::POINTER_MOTION
                | EventMask::EXPOSURE,
        );

        self.conn
            .change_window_attributes(self.root, &aux)?
            .check()
            .map_err(|err| {
                anyhow!(
                    "cannot become the window manager: {err}. Another window manager is running."
                )
            })
    }

    /// Re-read the monitor table and the scale each monitor asks for.
    ///
    /// Called at startup and on every RandR event that
    /// [`crate::scale::MonitorDpi::affects_layout`] accepts.
    pub fn reread_scale(&mut self) {
        self.monitor_dpi = crate::scale::MonitorDpi::read(&self.conn, self.root);
    }

    /// Every monitor, with the scale it asks for.
    ///
    /// The scale comes from the RandR output property `DPI` when the server
    /// publishes it, and from XSettings, X resources or the environment when it
    /// does not; see [`crate::scale`] for the whole chain.
    pub fn outputs(&self) -> Vec<Output> {
        let mut outputs: Vec<Output> = self
            .monitor_dpi
            .named_monitors()
            .map(|(name, bounds, dpi, refresh_hz)| Output {
                name: name.to_string(),
                x: bounds.x as i16,
                y: bounds.y as i16,
                width: bounds.width as u16,
                height: bounds.height as u16,
                scale: crate::scale::MonitorDpi::dpi_to_scale(dpi),
                refresh_hz: refresh_hz.unwrap_or(60.0),
                primary: false,
            })
            .collect();

        if self.monitor_dpi.is_empty() {
            // No RandR monitors at all: one output over the whole root at the
            // desktop-wide scale, which is still better than assuming 1x.
            outputs.push(Output {
                name: "screen".to_string(),
                x: 0,
                y: 0,
                width: self.width,
                height: self.height,
                scale: crate::scale::MonitorDpi::dpi_to_scale(self.monitor_dpi.startup_dpi()),
                refresh_hz: 60.0,
                primary: true,
            });
        }

        if !outputs.iter().any(|o| o.primary) {
            if let Some(first) = outputs.first_mut() {
                first.primary = true;
            }
        }

        outputs
    }

    /// Scale for a window rectangle, keeping `current` when the monitors it
    /// touches disagree.
    ///
    /// A window straddling a 1x and a 1.5x monitor has no correct single scale,
    /// so the caller's value survives instead of the window resizing twice as
    /// the pointer crosses the boundary.
    pub fn scale_for_window(&self, rect: crate::scale::Rect, current: f64) -> f64 {
        self.monitor_dpi.scale_for_window(rect, current)
    }

    /// The one scale every monitor agrees on, when they all do.
    pub fn uniform_scale(&self) -> Option<f64> {
        self.monitor_dpi
            .uniform_dpi()
            .map(crate::scale::MonitorDpi::dpi_to_scale)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_window(
        &self,
        parent: Window,
        depth: u8,
        visual: u32,
        x: i16,
        y: i16,
        width: u16,
        height: u16,
        aux: &xproto::CreateWindowAux,
    ) -> Result<Window> {
        let id = self.conn.generate_id()?;

        // A window whose visual differs from its parent's must carry a
        // colormap; the ARGB visual always does. Merging it here keeps every
        // caller from having to remember.
        let mut aux = *aux;
        if visual != 0 {
            aux.colormap = self.argb_colormap;
        }

        self.conn
            .create_window(
                depth,
                id,
                parent,
                x,
                y,
                width,
                height,
                0,
                WindowClass::INPUT_OUTPUT,
                visual,
                &aux,
            )
            .context("cannot create a window")?
            .check()
            .with_context(|| {
                format!(
                    "the server refused a {width}x{height} window at depth {depth} with visual {visual}"
                )
            })?;

        Ok(id)
    }

    /// Rasterise an RGBA buffer into a drawable.
    ///
    /// This is the only image path in the WM: SVG is rendered by us into a
    /// premultiplied RGBA buffer at the target scale, and that buffer goes to
    /// the server unchanged. Nothing is ever upscaled by the server.
    pub fn put_rgba(
        &self,
        drawable: u32,
        depth: u8,
        width: u16,
        height: u16,
        pixels: &[u8],
    ) -> Result<()> {
        self.put_rgba_region(drawable, depth, (0, 0), width, height, pixels)
    }

    /// Upload a rectangle at an offset inside a larger window. The decoration
    /// uses this to update only the title strip instead of re-uploading a
    /// full-screen frame behind a client that covers it anyway.
    pub fn put_rgba_region(
        &self,
        drawable: u32,
        depth: u8,
        origin: (i16, i16),
        width: u16,
        height: u16,
        pixels: &[u8],
    ) -> Result<()> {
        if width == 0 || height == 0 {
            return Ok(());
        }
        self.uploads.set(self.uploads.get().saturating_add(1));
        self.uploaded_pixels.set(
            self.uploaded_pixels
                .get()
                .saturating_add(u64::from(width) * u64::from(height)),
        );
        if !self.shm_failed.get() && std::env::var_os("MAVERICK_NO_SHM").is_none() {
            match self.try_shm(drawable, depth, origin, width, height, pixels) {
                Ok(true) => return Ok(()),
                Ok(false) => {}
                Err(err) => {
                    tracing::warn!(%err, "SHM upload failed; using PutImage");
                    self.shm_failed.set(true);
                }
            }
        }
        self.put_rgba_region_slow(drawable, depth, origin, width, height, pixels)
    }

    fn try_shm(
        &self,
        drawable: u32,
        depth: u8,
        origin: (i16, i16),
        width: u16,
        height: u16,
        pixels: &[u8],
    ) -> Result<bool> {
        if self
            .conn
            .extension_information(shm::X11_EXTENSION_NAME)?
            .is_none()
        {
            self.shm_failed.set(true);
            return Ok(false);
        }
        let expected = usize::from(width)
            .checked_mul(usize::from(height))
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| anyhow!("image dimensions overflow"))?;
        if pixels.len() < expected {
            return Err(anyhow!(
                "image buffer is {} bytes, expected {expected}",
                pixels.len()
            ));
        }
        if expected < SHM_MIN_BYTES {
            // Tiny damage rectangles are cheap enough over the socket, and
            // allocating a segment for a clock glyph is pure overhead.
            return Ok(false);
        }
        let index = {
            let mut pool = self.shm.borrow_mut();
            // Prefer a segment of the right size that the server has already
            // read. A second segment of a size that is in use is cheaper than a
            // round trip, so the pool may grow while it stays inside its byte
            // budget; only a size with every candidate still in flight has to
            // be synchronised.
            let idle = pool.iter().position(|segment| {
                segment.fits(width, height) && !self.shm_inflight.borrow().contains(&segment.id)
            });
            let index = match idle {
                Some(index) => index,
                None => {
                    let bytes = usize::from(width) * usize::from(height) * 4;
                    let used: usize = pool.iter().map(|segment| segment.length).sum();
                    let room = pool.len() < SHM_POOL && used + bytes <= SHM_POOL_BYTES;
                    let fresh = if room {
                        ShmSegment::new(&self.conn, width, height)
                    } else {
                        None
                    };
                    let fits = pool.iter().position(|segment| segment.fits(width, height));
                    match (fresh, fits) {
                        (Some(segment), _) => {
                            pool.push(segment);
                            pool.len() - 1
                        }
                        (None, Some(index)) => {
                            // Reusing a segment the server may still be reading
                            // would let the new pixels overwrite the old image,
                            // which shows up as duplicated or missing rows
                            // during scrolling.
                            self.sync();
                            self.shm_inflight.borrow_mut().clear();
                            index
                        }
                        (None, None) => {
                            // A size the pool has no room for. Drop the
                            // smallest segment that nobody is reading: it is
                            // the cheapest to map again, and a large one — a
                            // wallpaper, say — survives.
                            let mut victim = None;
                            let mut smallest = usize::MAX;
                            for (index, segment) in pool.iter().enumerate() {
                                if self.shm_inflight.borrow().contains(&segment.id) {
                                    continue;
                                }
                                if segment.length < smallest {
                                    smallest = segment.length;
                                    victim = Some(index);
                                }
                            }
                            let victim = match victim {
                                Some(index) => index,
                                None => {
                                    self.sync();
                                    self.shm_inflight.borrow_mut().clear();
                                    0
                                }
                            };
                            let Some(segment) = ShmSegment::new(&self.conn, width, height) else {
                                self.shm_failed.set(true);
                                return Ok(false);
                            };
                            let victim = victim.min(pool.len().saturating_sub(1));
                            let mut old = pool.remove(victim);
                            old.destroy(&self.conn);
                            pool.push(segment);
                            pool.len() - 1
                        }
                    }
                }
            };
            let segment = pool.remove(index);
            pool.push(segment);
            pool.len() - 1
        };

        let segment_id = self.shm.borrow()[index].id;
        let checked = !self.shm_verified.get();
        let gc = self.gc_for(depth, drawable)?;
        let result = {
            let mut pool = self.shm.borrow_mut();
            let segment = &mut pool[index];
            let bytes = segment.bytes();
            let row_bytes = usize::from(width) * 4;
            for (to_row, from_row) in bytes[..expected]
                .chunks_exact_mut(row_bytes)
                .zip(pixels[..expected].chunks_exact(row_bytes))
            {
                for (to, from) in to_row.chunks_exact_mut(4).zip(from_row.chunks_exact(4)) {
                    // RGBA to the server's BGRA order. One four-byte store
                    // per pixel with no index arithmetic per component.
                    to[0] = from[2];
                    to[1] = from[1];
                    to[2] = from[0];
                    to[3] = from[3];
                }
            }
            let sent = self.conn.shm_put_image(
                drawable,
                gc,
                width,
                height,
                0,
                0,
                width,
                height,
                origin.0,
                origin.1,
                depth,
                xproto::ImageFormat::Z_PIXMAP.into(),
                // Ask for a completion event instead of synchronising: the
                // server sends one when it has read the segment, so the next
                // upload of the same size can reuse it without a round trip.
                true,
                segment.id,
                0,
            );
            match sent {
                Ok(cookie) if !self.shm_verified.get() => {
                    cookie.check().map_err(|err| err.to_string())
                }
                Ok(_) => Ok(()),
                Err(err) => Err(err.to_string()),
            }
        };
        match result {
            Ok(()) => {
                self.shm_verified.set(true);
                if !checked {
                    self.shm_inflight.borrow_mut().insert(segment_id);
                }
                Ok(true)
            }
            Err(_) => {
                self.shm_failed.set(true);
                Ok(false)
            }
        }
    }

    /// A GC valid for drawables of `depth`, created once and reused.
    ///
    /// `CreateGC` needs a drawable only to take its root and depth from, which
    /// is why the first destination of a given depth becomes the template.
    fn gc_for(&self, depth: u8, drawable: u32) -> Result<u32> {
        if let Some(gc) = self.gcs.borrow().get(&depth) {
            return Ok(*gc);
        }
        let gc = self.conn.generate_id()?;
        self.conn
            .create_gc(gc, drawable, &xproto::CreateGCAux::new())?;
        self.gcs.borrow_mut().insert(depth, gc);
        Ok(gc)
    }

    /// Mark a shared-memory segment readable again, from the server's
    /// `ShmCompletion` event.
    ///
    /// Without this the pool only learned that a segment was free by
    /// synchronising, which put a round trip on every same-sized upload — and
    /// an animation redraws the same strip sixty times a second.
    pub fn release_shm_segment(&self, segment: shm::Seg) {
        self.shm_inflight.borrow_mut().remove(&segment);
    }

    /// Cumulative image-upload counters, for `MAVERICK_FRAME_STATS` and the
    /// performance notes. Pixels are the area actually sent, before clipping.
    pub fn upload_stats(&self) -> (u64, u64) {
        (self.uploads.get(), self.uploaded_pixels.get())
    }

    fn put_rgba_region_slow(
        &self,
        drawable: u32,
        depth: u8,
        origin: (i16, i16),
        width: u16,
        height: u16,
        pixels: &[u8],
    ) -> Result<()> {
        let gc = self.gc_for(depth, drawable)?;

        let width = usize::from(width);
        let height = usize::from(height);
        let expected = width
            .checked_mul(height)
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| anyhow!("image dimensions overflow"))?;
        if pixels.len() < expected {
            return Err(anyhow!(
                "image buffer is {} bytes, expected {expected}",
                pixels.len()
            ));
        }

        // A 4K root image is larger than one X request. Split it into row
        // bands (and, on an extremely wide screen, column bands) that fit the
        // connection's negotiated maximum. Without this the server rejects the
        // whole wallpaper with Maximum request length exceeded.
        let max_bytes = self
            .conn
            .maximum_request_bytes()
            .saturating_sub(1024)
            .max(4);
        let max_pixels = (max_bytes / 4).max(1);
        let mut col = 0;
        while col < width {
            let cols = (width - col).min(max_pixels);
            let rows = (max_pixels / cols).max(1);
            let mut row = 0;
            while row < height {
                let chunk_rows = (height - row).min(rows);
                let mut data = vec![0u8; cols * chunk_rows * 4];
                for (row_index, out_row) in data.chunks_exact_mut(cols * 4).enumerate() {
                    let source_row = (row + row_index) * width;
                    let source = &pixels[(source_row + col) * 4..(source_row + col + cols) * 4];
                    for (to, from) in out_row.chunks_exact_mut(4).zip(source.chunks_exact(4)) {
                        to[0] = from[2];
                        to[1] = from[1];
                        to[2] = from[0];
                        to[3] = from[3];
                    }
                }

                self.conn.put_image(
                    xproto::ImageFormat::Z_PIXMAP,
                    drawable,
                    gc,
                    cols as u16,
                    chunk_rows as u16,
                    origin.0.saturating_add(col as i16),
                    origin.1.saturating_add(row as i16),
                    0,
                    depth,
                    &data,
                )?;
                row += chunk_rows;
            }
            col += cols;
        }

        Ok(())
    }

    /// Read a window's pixels as RGBA. Used only for dock thumbnails, where the
    /// alternative would be a compositor dependency for a small preview.
    pub fn read_window_rgba(&self, window: Window) -> Option<(u16, u16, Vec<u8>)> {
        let geometry = self.conn.get_geometry(window).ok()?.reply().ok()?;
        if geometry.width == 0 || geometry.height == 0 {
            return None;
        }

        let reply = self
            .conn
            .get_image(
                xproto::ImageFormat::Z_PIXMAP,
                window,
                0,
                0,
                geometry.width,
                geometry.height,
                !0,
            )
            .ok()?
            .reply()
            .ok()?;

        let pixel_count = usize::from(geometry.width) * usize::from(geometry.height);
        if reply.data.len() < pixel_count * 4 {
            return None;
        }

        let mut rgba = Vec::with_capacity(pixel_count * 4);
        for pixel in reply.data.chunks_exact(4).take(pixel_count) {
            rgba.push(pixel[2]);
            rgba.push(pixel[1]);
            rgba.push(pixel[0]);
            // Thumbnails sit on an opaque menu surface; treating window alpha
            // as opaque avoids double-premultiplied edges from GetImage.
            rgba.push(0xff);
        }

        Some((geometry.width, geometry.height, rgba))
    }

    pub fn set_atoms(&self, window: Window, property: u32, values: &[u32]) -> Result<()> {
        self.conn.change_property32(
            xproto::PropMode::REPLACE,
            window,
            property,
            AtomEnum::ATOM,
            values,
        )?;
        Ok(())
    }

    /// Set a 32-bit property with an explicit type.
    ///
    /// ICCCM defines `WM_STATE` as a property of type `WM_STATE`, not
    /// `CARDINAL`; a client that reads it by type, and `xprop` itself, see a
    /// property it cannot decode when the type is wrong.
    pub fn set_property32_typed(
        &self,
        window: Window,
        property: u32,
        type_: u32,
        values: &[u32],
    ) -> Result<()> {
        self.conn
            .change_property32(xproto::PropMode::REPLACE, window, property, type_, values)?;
        Ok(())
    }

    pub fn set_cardinals(&self, window: Window, property: u32, values: &[u32]) -> Result<()> {
        self.conn.change_property32(
            xproto::PropMode::REPLACE,
            window,
            property,
            AtomEnum::CARDINAL,
            values,
        )?;
        Ok(())
    }

    pub fn set_string(&self, window: Window, property: u32, value: &str) -> Result<()> {
        self.conn.change_property8(
            xproto::PropMode::REPLACE,
            window,
            property,
            self.atoms.utf8_string,
            value.as_bytes(),
        )?;
        Ok(())
    }

    pub fn get_string(&self, window: Window, property: u32) -> Option<String> {
        let reply = self
            .conn
            .get_property(false, window, property, AtomEnum::ANY, 0, 4096)
            .ok()?
            .reply()
            .ok()?;
        if reply.value.is_empty() {
            return None;
        }
        Some(String::from_utf8_lossy(&reply.value).into_owned())
    }

    pub fn get_cardinals(&self, window: Window, property: u32) -> Option<Vec<u32>> {
        let reply = self
            .conn
            .get_property(false, window, property, AtomEnum::ANY, 0, 1024)
            .ok()?
            .reply()
            .ok()?;
        Some(reply.value32()?.collect())
    }

    /// The keyboard mapping, in both directions.
    ///
    /// Bindings are written as keysyms (`super+Return`) because keycodes differ
    /// between layouts. The reverse map is what turns a key press into the
    /// character the launcher needs to insert.
    pub fn keymap(&self) -> Result<Keymap> {
        let setup = self.conn.setup();
        let min = setup.min_keycode;
        let max = setup.max_keycode;
        let count = max - min + 1;

        let reply = self
            .conn
            .get_keyboard_mapping(min, count)?
            .reply()
            .context("cannot read the keyboard mapping")?;

        let per_code = usize::from(reply.keysyms_per_keycode).max(1);
        let mut sym_to_code = HashMap::new();
        let mut code_to_syms = HashMap::new();

        for (index, chunk) in reply.keysyms.chunks(per_code).enumerate() {
            let keycode = min + index as u8;

            let unshifted = chunk.first().copied().unwrap_or(0);
            let shifted = chunk.get(1).copied().unwrap_or(unshifted);
            code_to_syms.insert(keycode, (unshifted, shifted));

            for &keysym in chunk {
                // First match wins: the lower group is the layout in use.
                sym_to_code.entry(keysym).or_insert(keycode);
            }
        }

        Ok(Keymap {
            sym_to_code,
            code_to_syms,
        })
    }

    /// The character a key produces, if it produces one.
    pub fn char_for(&self, keymap: &Keymap, keycode: u8, shifted: bool) -> Option<char> {
        let (unshifted, shift) = *keymap.code_to_syms.get(&keycode)?;
        let keysym = if shifted { shift } else { unshifted };

        if (0x20..=0x7e).contains(&keysym) {
            return char::from_u32(keysym);
        }
        // Latin-1 keysyms are offset by 0x0100_0000.
        if (0x0100_0000..=0x0100_00ff).contains(&keysym) {
            return char::from_u32(keysym - 0x0100_0000);
        }

        None
    }

    pub fn send_client_message(&self, window: Window, type_: u32, data: [u32; 5]) -> Result<()> {
        use xproto::ClientMessageEvent;

        let event = ClientMessageEvent::new(32, window, type_, data);
        self.conn.send_event(
            false,
            self.root,
            xproto::EventMask::SUBSTRUCTURE_REDIRECT | xproto::EventMask::SUBSTRUCTURE_NOTIFY,
            event,
        )?;
        Ok(())
    }

    /// Ask a client to close itself, the polite way, then kill it if the client
    /// does not listen.
    pub fn ask_close(&self, window: Window) -> Result<()> {
        let protocols = self
            .conn
            .get_property(
                false,
                window,
                self.atoms.wm_protocols,
                AtomEnum::ATOM,
                0,
                32,
            )
            .ok()
            .and_then(|c| c.reply().ok());

        let supports_delete = protocols
            .as_ref()
            .and_then(|reply| reply.value32())
            .map(|mut atoms| atoms.any(|atom| atom == self.atoms.wm_delete_window))
            .unwrap_or(false);

        if supports_delete {
            let event = xproto::ClientMessageEvent::new(
                32,
                window,
                self.atoms.wm_protocols,
                [self.atoms.wm_delete_window, x11rb::CURRENT_TIME, 0, 0, 0],
            );
            self.conn
                .send_event(false, window, xproto::EventMask::NO_EVENT, event)?;
        } else {
            if let Ok(cookie) = self.conn.kill_client(window) {
                let _ = cookie.check();
            }
        }

        Ok(())
    }
}

/// Create and destroy a 1x1 ARGB window, returning its colormap on success.
///
/// X11 requires `CWColormap` when a window's visual differs from its parent's,
/// and it also refuses depths the screen root does not offer for windows. Both
/// failures are `BadMatch` and both are silent unless checked, so this asks the
/// server directly instead of assuming.
fn probe_argb(
    conn: &RustConnection,
    root: Window,
    depth: u8,
    visual: u32,
) -> std::result::Result<u32, String> {
    let colormap = conn
        .generate_id()
        .map_err(|err| format!("cannot allocate a colormap id: {err}"))?;

    conn.create_colormap(xproto::ColormapAlloc::NONE, colormap, root, visual)
        .map_err(|err| format!("cannot request a colormap: {err}"))?
        .check()
        .map_err(|err| format!("the server refused a colormap for visual {visual}: {err}"))?;

    let probe = conn
        .generate_id()
        .map_err(|err| format!("cannot allocate a window id: {err}"))?;

    let aux = xproto::CreateWindowAux::new()
        .override_redirect(1)
        .colormap(Some(colormap));

    let created = conn
        .create_window(
            depth,
            probe,
            root,
            -1,
            -1,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            visual,
            &aux,
        )
        .map_err(|err| format!("cannot request a window: {err}"))?
        .check();

    if let Err(err) = created {
        let _ = conn.free_colormap(colormap);
        return Err(format!(
            "the server refused a window at depth {depth} with visual {visual}: {err}"
        ));
    }

    let _ = conn.destroy_window(probe);
    let _ = conn.flush();

    Ok(colormap)
}

/// Find a 32-bit TrueColor visual, which is what a window with an alpha channel
/// needs.
fn find_argb_visual(conn: &RustConnection, screen_num: usize) -> Option<(u8, u32)> {
    let screen = &conn.setup().roots[screen_num];

    for depth in &screen.allowed_depths {
        if depth.depth != 32 {
            continue;
        }
        for visual in &depth.visuals {
            if visual.class == VisualClass::TRUE_COLOR {
                return Some((depth.depth, visual.visual_id));
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(refresh_hz: f32) -> Output {
        Output {
            name: "test".into(),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            scale: 1.0,
            refresh_hz,
            primary: true,
        }
    }

    #[test]
    fn frame_interval_tracks_refresh_and_falls_back() {
        assert!((output(60.0).frame_interval().as_secs_f64() - 1.0 / 60.0).abs() < 1e-9);
        assert!((output(144.0).frame_interval().as_secs_f64() - 1.0 / 144.0).abs() < 1e-9);
        assert!((output(0.0).frame_interval().as_secs_f64() - 1.0 / 60.0).abs() < 1e-9);
        assert!((output(f32::NAN).frame_interval().as_secs_f64() - 1.0 / 60.0).abs() < 1e-9);
    }
}
