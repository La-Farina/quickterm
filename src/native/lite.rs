// SPDX-License-Identifier: GPL-3.0-or-later
// QGSP and QuickTerm contributors, 2026.
#[path = "damage.rs"]
mod damage;
#[path = "selection.rs"]
mod selection;
#[path = "shm_upload.rs"]
mod shm_upload;

use super::engine::{Graphic, Wake};
use super::{Terminal, marker_at};
use qgsp::image::Image;
use x11rb::protocol::shm::ConnectionExt as _;

use std::collections::BTreeMap;
use std::error::Error;
use std::io::Read;
use std::os::unix::net::UnixStream;
use std::sync::Arc;

use miniquad::EventHandler;
use rustix::event::{PollFd, PollFlags, poll};

use x11rb::connection::Connection;
use x11rb::protocol::render::{self as xr, ConnectionExt as _};
use x11rb::protocol::{Event, xproto::*};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[inline] fn theme_bg() -> u32 { crate::theme::active().bg }
#[inline] fn theme_fg() -> u32 { crate::theme::active().fg }

struct CachedImage {
    shm_segment: Option<u32>,
    pixmap: Pixmap,
    picture: xr::Picture,
    source: Arc<Image>,
    revision: u64,
    // Animated pixmaps have a reusable GC. Static images still use the
    // original direct-mapped MIT-SHM fast path.
    update_gc: Option<Gcontext>,
}

struct Display {
    damage: damage::Damage,
    damage_enabled: bool,
    qgsp_bulk_threshold: usize,
    selection: selection::Selection,
    clipboard: selection::Clipboard,
    shm_pixmaps: Option<bool>,
    conn: RustConnection,
    window: Window,
    gc: Gcontext,

    back: Pixmap,
    picture: xr::Picture,

    depth: u8,
    format: xr::Pictformat,
    argb: xr::Pictformat,

    width: u16,
    height: u16,

    cell_w: u32,
    cell_h: u32,
    ascent: i16,

    images: BTreeMap<u64, CachedImage>,
    gif_rgba_scratch: Vec<u8>,
    gif_packed_scratch: Vec<u8>,

    wm_protocols: Atom,
    wm_delete: Atom,

    key_min: u8,
    key_stride: usize,
    keysyms: Vec<u32>,
}

impl Display {
    fn new() -> Result<Self> {
        let (conn, screen_num) = x11rb::connect(None)?;
        let screen = &conn.setup().roots[screen_num];

        let root = screen.root;
        let depth = screen.root_depth;
        let visual = screen.root_visual;

        conn.render_query_version(0, 11)?.reply()?;

        let formats = conn.render_query_pict_formats()?.reply()?;

        let format = formats.screens[screen_num]
            .depths
            .iter()
            .flat_map(|d| d.visuals.iter())
            .find(|v| v.visual == visual)
            .ok_or("Missing root picture format")?
            .format;

        let argb = formats
            .formats
            .iter()
            .find(|f| {
                f.depth == 32
                    && f.direct.alpha_shift == 24
                    && f.direct.red_shift == 16
                    && f.direct.green_shift == 8
                    && f.direct.blue_shift == 0
                    && f.direct.alpha_mask == 255
                    && f.direct.red_mask == 255
                    && f.direct.green_mask == 255
                    && f.direct.blue_mask == 255
            })
            .ok_or("ARGB32 unavailable")?
            .id;

        let window = conn.generate_id()?;
        let gc = conn.generate_id()?;
        let font = conn.generate_id()?;

        // X11 core fonts need a Unicode character encoding for PolyText16.
        // Keep explicit user font settings, and fall back to fixed if the
        // Unicode bitmap font package is not installed on this X server.
        let font_name = std::env::var("QGSP_XFONT").unwrap_or_else(|_| {
            [
                "-misc-fixed-medium-r-semicondensed--13-120-75-75-c-60-iso10646-1",
                "-misc-fixed-medium-r-normal--13-120-75-75-c-70-iso10646-1",
            ]
            .into_iter()
            .find(|name| {
                conn.list_fonts(1, name.as_bytes())
                    .ok()
                    .and_then(|cookie| cookie.reply().ok())
                    .is_some_and(|reply| !reply.names.is_empty())
            })
            .unwrap_or("fixed")
            .to_owned()
        });
        if std::env::var_os("QGSP_TRACE").is_some() {
            eprintln!("QuickTerm X11 font: {font_name}");
        }

        conn.open_font(font, font_name.as_bytes())?.check()?;

        let metrics = conn.query_font(font)?.reply()?;

        let cell_w = metrics.max_bounds.character_width.max(1) as u32;

        let cell_h = (metrics.font_ascent + metrics.font_descent).max(1) as u32;

        let ascent = metrics.font_ascent;

        let width = 1000;
        let height = 700;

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
            visual,
            &CreateWindowAux::new().background_pixel(theme_bg()).event_mask(
                EventMask::EXPOSURE
                    | EventMask::KEY_PRESS
                    | EventMask::BUTTON_PRESS
                    | EventMask::BUTTON_RELEASE
                    | EventMask::BUTTON_MOTION
                    | EventMask::PROPERTY_CHANGE
                    | EventMask::STRUCTURE_NOTIFY,
            ),
        )?
        .check()?;

        conn.create_gc(
            gc,
            window,
            &CreateGCAux::new()
                .font(font)
                .graphics_exposures(0)
                .foreground(theme_fg())
                .background(theme_bg()),
        )?
        .check()?;

        conn.close_font(font)?;

        conn.change_property8(
            PropMode::REPLACE,
            window,
            AtomEnum::WM_NAME,
            AtomEnum::STRING,
            b"QuickTerm",
        )?;

        let wm_protocols = conn.intern_atom(false, b"WM_PROTOCOLS")?.reply()?.atom;

        let wm_delete = conn.intern_atom(false, b"WM_DELETE_WINDOW")?.reply()?.atom;

        conn.change_property32(
            PropMode::REPLACE,
            window,
            wm_protocols,
            AtomEnum::ATOM,
            &[wm_delete],
        )?;

        let key_min = conn.setup().min_keycode;
        let key_max = conn.setup().max_keycode;

        let keys = conn
            .get_keyboard_mapping(key_min, key_max - key_min + 1)?
            .reply()?;

        let back = conn.generate_id()?;
        let picture = conn.generate_id()?;

        conn.create_pixmap(depth, back, window, width, height)?
            .check()?;

        conn.render_create_picture(picture, back, format, &xr::CreatePictureAux::default())?
            .check()?;

        conn.map_window(window)?;
        conn.flush()?;

        let clipboard = selection::Clipboard::new(&conn)?;
        let damage_enabled = std::env::var_os("QGSP_FULL_REDRAW").is_none()
            && metrics.max_bounds.ascent <= metrics.font_ascent
            && metrics.max_bounds.descent <= metrics.font_descent;
        if std::env::var_os("QGSP_TRACE").is_some() {
            eprintln!("QGSP text damage: {damage_enabled}");
        }
        Ok(Self {
            damage: damage::Damage::default(),
            damage_enabled,
            qgsp_bulk_threshold: std::env::var("QGSP_FRAME_BULK")
                .ok()
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(32768)
                .max(1024),
            selection: selection::Selection::default(),
            clipboard,
            conn,
            window,
            gc,
            back,
            picture,
            depth,
            format,
            argb,
            width,
            height,
            cell_w,
            cell_h,
            ascent,
            images: BTreeMap::new(),
            gif_rgba_scratch: Vec::new(),
            gif_packed_scratch: Vec::new(),
            shm_pixmaps: None,
            wm_protocols,
            wm_delete,
            key_min,
            key_stride: keys.keysyms_per_keycode as usize,
            keysyms: keys.keysyms,
        })
    }

    fn resize(&mut self, w: u16, h: u16) -> Result<()> {
        if w == 0 || h == 0 || (w, h) == (self.width, self.height) {
            return Ok(());
        }

        let back = self.conn.generate_id()?;
        let picture = self.conn.generate_id()?;

        self.conn
            .create_pixmap(self.depth, back, self.window, w, h)?
            .check()?;

        self.conn
            .render_create_picture(picture, back, self.format, &xr::CreatePictureAux::default())?
            .check()?;

        self.conn.render_free_picture(self.picture)?;
        self.conn.free_pixmap(self.back)?;

        self.back = back;
        self.picture = picture;
        self.width = w;
        self.height = h;
        self.damage.valid = false;

        Ok(())
    }

    fn sync_images(&mut self, graphics: &[Graphic]) -> Result<()> {
        let stale: Vec<u64> = self
            .images
            .iter()
            .filter(|(id, cached)| {
                !graphics
                    .iter()
                    .any(|g| g.id == **id && Arc::ptr_eq(&g.image, &cached.source))
            })
            .map(|(id, _)| *id)
            .collect();

        let qgsp_last_image_removed = !stale.is_empty() && graphics.is_empty();
        for id in stale {
            let image = self.images.remove(&id).unwrap();

            if let Some(gc) = image.update_gc { self.conn.free_gc(gc)?; }
            self.conn.render_free_picture(image.picture)?;

            self.conn.free_pixmap(image.pixmap)?;

            if let Some(segment) = image.shm_segment {
                self.conn.shm_detach(segment)?.check()?;
            }
        }

        if !graphics.iter().any(|g| g.image.revision() != 0) {
            self.gif_rgba_scratch = Vec::new();
            self.gif_packed_scratch = Vec::new();
        }
        if qgsp_last_image_removed {
            qgsp_trim_after_images();
        }
        for graphic in graphics {
            if let Some(cached) = self.images.get(&graphic.id) {
                if cached.revision != graphic.image.revision() {
                    self.update_gif(graphic)?;
                }
            } else {
                self.upload(graphic)?;
            }
        }

        Ok(())
    }

    fn update_gif(&mut self, graphic: &Graphic) -> Result<()> {
        let cached = self.images.get_mut(&graphic.id).ok_or("Missing GIF pixmap")?;
        let gc = cached.update_gc.ok_or("Missing GIF graphics context")?;
        let pixels = graphic.image.rgba()?;
        let (revision, rect) = graphic.image.region_since(cached.revision);
        if revision == cached.revision { return Ok(()); }
        let stride = graphic.image.width as usize * 4;
        let row_bytes = usize::from(rect.w) * 4;
        let start = usize::from(rect.y) * stride + usize::from(rect.x) * 4;
        let max_request = self.conn.setup().maximum_request_length as usize * 4;
        let limit = max_request.saturating_sub(64).min(128 * 1024);
        if row_bytes == 0 || row_bytes > limit { return Err("GIF row exceeds X11 request limit".into()); }
        let chunk_rows = (limit / row_bytes).max(1);
        let little = self.conn.setup().image_byte_order == ImageOrder::LSB_FIRST;
        let table = shm_upload::alpha_table(graphic.alpha);
        let mut y = 0usize;
        while y < usize::from(rect.h) {
            let rows = chunk_rows.min(usize::from(rect.h) - y);
            let source = if row_bytes == stride {
                &pixels[start + y*stride..start + (y+rows)*stride]
            } else {
                self.gif_rgba_scratch.clear();
                for r in y..y+rows {
                    self.gif_rgba_scratch.extend_from_slice(&pixels[start+r*stride..start+r*stride+row_bytes]);
                }
                &self.gif_rgba_scratch[..]
            };
            shm_upload::pack_pixels(source, &mut self.gif_packed_scratch, &table, little);
            self.conn.put_image(ImageFormat::Z_PIXMAP, cached.pixmap, gc, rect.w, rows as u16,
                rect.x as i16, (usize::from(rect.y)+y) as i16, 0, 32, &self.gif_packed_scratch)?;
            y += rows;
        }
        cached.revision = revision;
        // PutImage and the following XRender composite are ordered on the
        // same connection. No writable shared-pixmap race and no round-trip
        // per frame. If the renderer skips frames, region_since uses full.
        Ok(())
    }

    fn upload(&mut self, graphic: &Graphic) -> Result<()> {
        let started = std::time::Instant::now();

        let image = &graphic.image;
        let pixels = image.rgba()?;
        let revision = image.revision();
        let mut update_gc = None;

        let pixmap = self.conn.generate_id()?;
        let picture = self.conn.generate_id()?;

        let w = image.width as u16;
        let h = image.height as u16;

        let mut shm_segment = None;

        let supported = if revision != 0 { false } else { match self.shm_pixmaps {
            Some(value) => value,

            None => {
                let value = shm_upload::supported(&self.conn);

                self.shm_pixmaps = Some(value);

                if std::env::var_os("QGSP_TRACE").is_some() {
                    eprintln!("MIT-SHM shared pixmaps: {value}");
                }

                value
            }
        }};

        if supported {
            match shm_upload::create_pixmap(
                &self.conn,
                self.window,
                pixmap,
                w,
                h,
                &pixels,
                graphic.alpha,
            ) {
                Ok(segment) => {
                    shm_segment = Some(segment);
                }

                Err(error) => {
                    eprintln!(
                        "MIT-SHM unavailable: {error}; \
                         using normal X11 upload"
                    );

                    self.shm_pixmaps = Some(false);
                }
            }
        }

        if shm_segment.is_none() {
            let gc = self.conn.generate_id()?;

            self.conn
                .create_pixmap(32, pixmap, self.window, w, h)?
                .check()?;

            self.conn
                .create_gc(gc, pixmap, &CreateGCAux::default())?
                .check()?;

            let row_bytes = image.width as usize * 4;

            let max_request = self.conn.setup().maximum_request_length as usize * 4;

            let limit = max_request.saturating_sub(64).min(128 * 1024);

            if row_bytes > limit {
                return Err("Image row exceeds X11 request limit".into());
            }

            let rows_per_chunk = (limit / row_bytes).max(1);

            let mut buffer = Vec::with_capacity(rows_per_chunk * row_bytes);

            let little_endian = self.conn.setup().image_byte_order == ImageOrder::LSB_FIRST;

            let table = shm_upload::alpha_table(graphic.alpha);

            let mut y = 0usize;

            while y < image.height as usize {
                let rows = rows_per_chunk.min(image.height as usize - y);

                shm_upload::pack_pixels(
                    &pixels[y * row_bytes..(y + rows) * row_bytes],
                    &mut buffer,
                    &table,
                    little_endian,
                );

                self.conn.put_image(
                    ImageFormat::Z_PIXMAP,
                    pixmap,
                    gc,
                    w,
                    rows as u16,
                    0,
                    y as i16,
                    0,
                    32,
                    &buffer,
                )?;

                y += rows;
            }

            if revision != 0 { update_gc = Some(gc); } else { self.conn.free_gc(gc)?; }
        }

        self.conn
            .render_create_picture(picture, pixmap, self.argb, &xr::CreatePictureAux::default())?
            .check()?;

        self.conn
            .render_set_picture_filter(picture, b"bilinear", &[])?;

        self.conn.flush()?;

        drop(pixels);

        let released = image.release_pixels();

        if std::env::var_os("QGSP_TRACE").is_some() {
            // Synchronize with X11 before recording the time.
            self.conn.get_input_focus()?.reply()?;

            let elapsed = started.elapsed();

            let bytes = u64::from(image.width) * u64::from(image.height) * 4;

            let rate = bytes as f64 / elapsed.as_secs_f64() / 1_000_000.0;

            eprintln!(
                "UPLOAD id={} backend={} bytes={} \
                 time={:.3}ms rate={:.1}MB/s released={}",
                graphic.id,
                if shm_segment.is_some() {
                    "MIT-SHM"
                } else {
                    "X11"
                },
                bytes,
                elapsed.as_secs_f64() * 1000.0,
                rate,
                released,
            );
        }

        self.images.insert(
            graphic.id,
            CachedImage {
                pixmap,
                picture,
                source: Arc::clone(image),
                shm_segment,
                revision,
                update_gc,
            },
        );

        Ok(())
    }

    fn fill(&self, color: u32, x: i16, y: i16, w: u16, h: u16) -> Result<()> {
        self.conn
            .change_gc(self.gc, &ChangeGCAux::new().foreground(color))?;

        self.conn.poly_fill_rectangle(
            self.back,
            self.gc,
            &[Rectangle {
                x,
                y,
                width: w,
                height: h,
            }],
        )?;

        Ok(())
    }

    fn composite(
        &self,
        image: &CachedImage,
        x: i32,
        y: i32,
        w: u32,
        h: u32,
        full_h: u32,
        offset: u32,
    ) -> Result<()> {
        let left = i64::from(x).max(0);
        let top = i64::from(y).max(0);

        let right = (i64::from(x) + i64::from(w)).min(i64::from(self.width));

        let bottom = (i64::from(y) + i64::from(h)).min(i64::from(self.height));

        if left >= right || top >= bottom {
            return Ok(());
        }

        let sx = ((u64::from(image.source.width) << 16) / u64::from(w)) as i32;

        let sy = ((u64::from(image.source.height) << 16) / u64::from(full_h)) as i32;

        self.conn.render_set_picture_transform(
            image.picture,
            xr::Transform {
                matrix11: sx,
                matrix12: 0,
                matrix13: 0,

                matrix21: 0,
                matrix22: sy,
                matrix23: 0,

                matrix31: 0,
                matrix32: 0,
                matrix33: 65536,
            },
        )?;

        self.conn.render_composite(
            xr::PictOp::OVER,
            image.picture,
            0u32,
            self.picture,
            (left - i64::from(x)) as i16,
            (top - i64::from(y) + i64::from(offset)) as i16,
            0,
            0,
            left as i16,
            top as i16,
            (right - left) as u16,
            (bottom - top) as u16,
        )?;

        Ok(())
    }

    fn render(&mut self, terminal: &Terminal) -> Result<()> {
        self.selection.invalidate(terminal.selection_epoch);

        if !terminal.graphics.is_empty()
            || !self.damage_enabled
            || terminal.qgsp_frame_bytes >= self.qgsp_bulk_threshold
        {
            self.damage.valid = false;
            return self.render_full(terminal);
        }
        self.sync_images(&terminal.graphics)?;
        self.render_text_damage(terminal)
    }
    #[inline]
    fn damage_colors(&self, screen: &vt100::Screen, row: u16, col: u16) -> (u32, u32) {
        self.selection_colors(screen, row, col)
    }
    fn render_full(&mut self, terminal: &Terminal) -> Result<()> {
        self.selection.invalidate(terminal.selection_epoch);
        let screen = terminal.parser.screen();
        let graphics = &terminal.graphics;

        self.sync_images(graphics)?;

        self.fill(theme_bg(), 0, 0, self.width, self.height)?;

        let (rows, cols) = screen.size();

        // Backgrounds: group adjacent cells by color.
        for row in 0..rows {
            let mut col = 0;

            while col < cols {
                let (_, bg) = self.selection_colors(screen, row, col);
                let start = col;

                col += 1;

                while col < cols && self.selection_colors(screen, row, col).1 == bg {
                    col += 1;
                }

                if bg != theme_bg() {
                    self.fill(
                        bg,
                        (u32::from(start) * self.cell_w) as i16,
                        (u32::from(row) * self.cell_h) as i16,
                        (u32::from(col - start) * self.cell_w) as u16,
                        self.cell_h as u16,
                    )?;
                }
            }
        }

        // Images are composited on the X server.
        for graphic in graphics.iter() {
            let Some(image) = self.images.get(&graphic.id) else {
                continue;
            };

            if graphic.inline() {
                for row in 0..rows {
                    let Some(token) = marker_at(screen, row) else {
                        continue;
                    };

                    let Some(anchor) = terminal.anchors.get(&token) else {
                        continue;
                    };

                    if anchor.id != graphic.id {
                        continue;
                    }

                    let Some(source) = anchor.image.upgrade() else {
                        continue;
                    };

                    if !Arc::ptr_eq(&source, &graphic.image) {
                        continue;
                    }

                    let h = (anchor.height - anchor.offset).min(self.cell_h);

                    self.composite(
                        image,
                        0,
                        (u32::from(row) * self.cell_h) as i32,
                        anchor.width,
                        h,
                        anchor.height,
                        anchor.offset,
                    )?;
                }
            } else {
                self.composite(
                    image,
                    graphic.x,
                    graphic.y,
                    graphic.width,
                    graphic.height,
                    graphic.height,
                    0,
                )?;
            }
        }

        // Render text in runs, using X11 server-side fonts.
        for row in 0..rows {
            let marker = marker_at(screen, row);
            let mut col = 0;

            while col < cols {
                let (fg, _) = self.selection_colors(screen, row, col);
                let start = col;

                let mut text = [0u8; 510];
                let mut count = 0usize;
                let mut nonblank = false;

                while col < cols && count < 254 && self.selection_colors(screen, row, col).0 == fg {
                    let c = if marker.is_some() && col < 2 {
                        ' '
                    } else {
                        screen
                            .cell(row, col)
                            .and_then(|cell| cell.qgsp_first_char())
                            .unwrap_or(' ')
                    };

                    let c = u16::try_from(c as u32).unwrap_or(b'?' as u16);

                    let bytes = c.to_be_bytes();

                    text[2 + count * 2] = bytes[0];
                    text[3 + count * 2] = bytes[1];

                    nonblank |= c != 32;

                    count += 1;
                    col += 1;
                }

                text[0] = count as u8;
                text[1] = 0;

                if nonblank {
                    self.conn
                        .change_gc(self.gc, &ChangeGCAux::new().foreground(fg))?;

                    self.conn.poly_text16(
                        self.back,
                        self.gc,
                        (u32::from(start) * self.cell_w) as i16,
                        (u32::from(row) * self.cell_h) as i16 + self.ascent,
                        &text[..2 + count * 2],
                    )?;
                }
            }
        }

        if !screen.hide_cursor() && screen.scrollback() == 0 {
            let (r, c) = screen.cursor_position();

            self.fill(
                crate::theme::active().cursor,
                (u32::from(c) * self.cell_w) as i16,
                (u32::from(r + 1) * self.cell_h - 2) as i16,
                self.cell_w as u16,
                2,
            )?;
        }

        // Present the server-side framebuffer.
        self.conn.copy_area(
            self.back,
            self.window,
            self.gc,
            0,
            0,
            0,
            0,
            self.width,
            self.height,
        )?;

        self.conn.flush()?;

        Ok(())
    }

    #[inline]
    fn selection_colors(&self, screen: &vt100::Screen, row: u16, col: u16) -> (u32, u32) {
        if self.selection.contains(row, col) {
            (crate::theme::active().selection_fg, crate::theme::active().selection_bg)
        } else {
            colors(screen, row, col)
        }
    }

    fn pointer_cell(&self, terminal: &Terminal, x: i16, y: i16) -> (u16, u16) {
        let (rows, cols) = terminal.parser.screen().size();
        let row = (i32::from(y).max(0) as u32 / self.cell_h.max(1))
            .min(u32::from(rows.saturating_sub(1)));
        // Horizontal endpoints are boundaries between cells, not cell centers.
        let col = ((i32::from(x).max(0) as u32 + self.cell_w / 2) / self.cell_w.max(1))
            .min(u32::from(cols));
        (row as u16, col as u16)
    }

    fn clipboard_key(&mut self, terminal: &mut Terminal, event: KeyPressEvent) -> Result<bool> {
        let state = u16::from(event.state);
        if state & 5 != 5 {
            return Ok(false);
        }
        let Some(index) = event.detail.checked_sub(self.key_min) else {
            return Ok(false);
        };
        let symbol = *self
            .keysyms
            .get(index as usize * self.key_stride)
            .unwrap_or(&0);
        match symbol {
            0x63 | 0x43 => {
                self.clipboard
                    .copy(&self.conn, self.window, self.selection.text(), event.time)?;
                Ok(true)
            }
            0x76 | 0x56 => {
                if let Some(text) = self.clipboard.paste(&self.conn, self.window, event.time)? {
                    selection::insert_paste(terminal, &text);
                }
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn key(&self, terminal: &mut Terminal, event: KeyPressEvent) {
        let state = u16::from(event.state);

        let shift = state & 1 != 0;
        let caps = state & 2 != 0;
        let ctrl = state & 4 != 0;
        let alt = state & 8 != 0;

        let Some(index) = event.detail.checked_sub(self.key_min) else {
            return;
        };

        let index = index as usize * self.key_stride;

        let base = *self.keysyms.get(index).unwrap_or(&0);
        let mut symbol = base;

        if shift {
            let upper = *self.keysyms.get(index + 1).unwrap_or(&0);

            if upper != 0 && self.key_stride > 1 {
                symbol = upper;
            }
        }

        if (97..=122).contains(&base) {
            symbol = if shift ^ caps { base - 32 } else { base };
        }

        if ctrl && (65..=90).contains(&symbol) {
            terminal.input(&[(symbol - 64) as u8]);
            return;
        }

        if ctrl && (97..=122).contains(&symbol) {
            terminal.input(&[(symbol - 96) as u8]);
            return;
        }

        let app = terminal.parser.screen().application_cursor();

        let special: Option<&[u8]> = match symbol {
            0xff0d | 0xff8d => Some(b"\r"),
            0xff08 => Some(b"\x7f"),
            0xff09 => Some(b"\t"),
            0xff1b => Some(b"\x1b"),

            0xff51 if app => Some(b"\x1bOD"),
            0xff52 if app => Some(b"\x1bOA"),
            0xff53 if app => Some(b"\x1bOC"),
            0xff54 if app => Some(b"\x1bOB"),

            0xff51 => Some(b"\x1b[D"),
            0xff52 => Some(b"\x1b[A"),
            0xff53 => Some(b"\x1b[C"),
            0xff54 => Some(b"\x1b[B"),

            0xff50 => Some(b"\x1b[H"),
            0xff57 => Some(b"\x1b[F"),
            0xffff => Some(b"\x1b[3~"),
            0xff55 => Some(b"\x1b[5~"),
            0xff56 => Some(b"\x1b[6~"),
            _ => None,
        };

        if let Some(bytes) = special {
            terminal.input(bytes);
            return;
        }

        let unicode = if (32..=255).contains(&symbol) {
            symbol
        } else if symbol & 0xff000000 == 0x01000000 {
            symbol & 0x00ffffff
        } else {
            return;
        };

        if let Some(c) = char::from_u32(unicode) {
            if alt {
                terminal.input(b"\x1b");
            }

            let mut bytes = [0u8; 4];

            terminal.input(c.encode_utf8(&mut bytes).as_bytes());
        }
    }

    fn event(&mut self, terminal: &mut Terminal, event: Event) -> Result<bool> {
        self.selection.invalidate(terminal.selection_epoch);
        match event {
            Event::Expose(_) => {
                self.damage.present_all = true;
            }
            Event::ConfigureNotify(e) => {
                self.resize(e.width, e.height)?;

                terminal.resize_event(f32::from(e.width), f32::from(e.height));
            }

            Event::KeyPress(e) => match self.clipboard_key(terminal, e) {
                Ok(false) => self.key(terminal, e),
                Ok(true) => {}
                Err(error) => eprintln!("Clipboard: {error}"),
            },
            Event::ButtonPress(e) if e.detail == 1 => {
                let p = self.pointer_cell(terminal, e.event_x, e.event_y);
                self.selection.begin(p, terminal.selection_epoch);
            }
            Event::MotionNotify(e) => {
                let p = self.pointer_cell(terminal, e.event_x, e.event_y);
                self.selection.extend(p, terminal.parser.screen());
            }
            Event::ButtonRelease(e) if e.detail == 1 => {
                let p = self.pointer_cell(terminal, e.event_x, e.event_y);
                self.selection.finish(p, terminal.parser.screen());
            }
            Event::SelectionClear(e) => self.clipboard.clear(e),
            Event::SelectionRequest(e) => {
                if let Err(error) = self.clipboard.request(&self.conn, e) {
                    eprintln!("Clipboard request: {error}");
                }
            }
            Event::SelectionNotify(e) => match self.clipboard.notify(&self.conn, self.window, e) {
                Ok(Some(text)) => selection::insert_paste(terminal, &text),
                Ok(None) => {}
                Err(error) => eprintln!("Clipboard paste: {error}"),
            },
            Event::PropertyNotify(e) => match self.clipboard.property(&self.conn, self.window, e) {
                Ok(Some(text)) => selection::insert_paste(terminal, &text),
                Ok(None) => {}
                Err(error) => eprintln!("Clipboard property: {error}"),
            },

            Event::ButtonPress(e) if e.detail == 4 => {
                terminal.mouse_wheel_event(0.0, 1.0);
            }

            Event::ButtonPress(e) if e.detail == 5 => {
                terminal.mouse_wheel_event(0.0, -1.0);
            }

            Event::ClientMessage(e)
                if e.type_ == self.wm_protocols && e.data.as_data32()[0] == self.wm_delete =>
            {
                return Ok(false);
            }

            Event::DestroyNotify(e) if e.window == self.window => return Ok(false),
            Event::DestroyNotify(e) => self.clipboard.destroyed(e.window),

            Event::Error(e) => {
                return Err(format!("X11 error: {e:?}").into());
            }

            _ => {}
        }

        Ok(true)
    }
}

fn colors(screen: &vt100::Screen, row: u16, col: u16) -> (u32, u32) {
    let Some(cell) = screen.cell(row, col) else {
        return (theme_fg(), theme_bg());
    };

    let mut fg = rgb(cell.fgcolor(), theme_fg());
    let mut bg = rgb(cell.bgcolor(), theme_bg());

    if cell.inverse() {
        std::mem::swap(&mut fg, &mut bg);
    }

    (fg, bg)
}

fn rgb(color: vt100::Color, default: u32) -> u32 { crate::theme::color(color, default) }

pub(super) fn run() -> Result<()> {
    let mut display = Display::new()?;

    let (mut reader, writer) = UnixStream::pair()?;

    reader.set_nonblocking(true)?;
    writer.set_nonblocking(true)?;

    let wake = Arc::new(Wake::with_pipe(writer));

    let mut terminal = Terminal::new_with(
        None,
        f32::from(display.width),
        f32::from(display.height),
        display.cell_w,
        display.cell_h,
        wake,
    );

    let mut pending = None;

    let mut next_frame = std::time::Instant::now();

    let frame_interval = std::time::Duration::from_millis(8);

    loop {
        let mut bytes = [0u8; 256];

        while matches!(reader.read(&mut bytes), Ok(n) if n > 0) {}

        terminal.update();

        if terminal.closed {
            break;
        }

        if let Some(event) = pending.take() {
            terminal.dirty = true;
            if !display.event(&mut terminal, event)? {
                break;
            }
        }

        while let Some(event) = display.conn.poll_for_event()? {
            terminal.dirty = true;
            if !display.event(&mut terminal, event)? {
                return Ok(());
            }
        }

        let now = std::time::Instant::now();

        let sync = terminal
            .parser
            .callbacks()
            .sync_until
            .filter(|deadline| *deadline > now);

        if terminal.dirty && sync.is_none() && now >= next_frame {
            display.render(&terminal)?;

            terminal.dirty = false;
            terminal.qgsp_frame_bytes = 0;

            next_frame = std::time::Instant::now() + frame_interval;
        }

        // Do not miss events buffered by X11 replies.
        if let Some(event) = display.conn.poll_for_event()? {
            pending = Some(event);
            continue;
        }

        let mut fds = [
            PollFd::new(display.conn.stream(), PollFlags::IN),
            PollFd::new(&reader, PollFlags::IN),
        ];

        let timeout = if terminal.dirty {
            let deadline = sync.unwrap_or(next_frame).max(next_frame);

            let duration = deadline.saturating_duration_since(std::time::Instant::now());

            Some(rustix::event::Timespec {
                tv_sec: duration.as_secs() as _,
                tv_nsec: duration.subsec_nanos() as _,
            })
        } else {
            None
        };

        match poll(&mut fds, timeout.as_ref()) {
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => {}
            Err(e) => return Err(e.into()),
        }
    }

    Ok(())
}

// Diagnostic only. Do not trim every frame or every allocation.
fn qgsp_trim_after_images() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        if std::env::var_os("QGSP_TRIM").is_none() {
            return;
        }
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> std::ffi::c_int;
        }
        let started = std::time::Instant::now();
        // SAFETY: GNU libc documents malloc_trim as thread-safe. It accepts
        // a size_t padding argument, releases only free allocator pages,
        // and does not invalidate any live Rust allocation.
        let released = unsafe { malloc_trim(0) };
        eprintln!(
            "QGSP_TRIM: released_pages={} time_us={}",
            released != 0,
            started.elapsed().as_micros(),
        );
    }
}
