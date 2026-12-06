// SPDX-License-Identifier: GPL-3.0-or-later
// QGSP and QuickTerm contributors, 2026.
mod engine;
mod gpu;
#[cfg(feature = "lite")]
mod lite;

use engine::{Engine, Snapshot, Wake};
use gpu::Gpu;

use qgsp::image::Image;

use miniquad::{EventHandler, KeyCode, KeyMods};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::sync::{Arc, Weak, mpsc};
use std::thread;

const PREFIX: &[u8] = b"\x1b]777;QGSP;";
const TOKEN_LIMIT: u32 = 2048 * 2048;

pub(super) struct Anchor {
    id: u64,
    image: Weak<Image>,
    width: u32,
    height: u32,
    offset: u32,
}

struct Replies {
    input: mpsc::Sender<Vec<u8>>,
    sync_until: Option<std::time::Instant>,
}

impl vt100::Callbacks for Replies {
    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        i1: Option<u8>,
        i2: Option<u8>,
        params: &[&[u16]],
        command: char,
    ) {
        if i1.is_none() && i2.is_none() && command == 'n' && params.len() == 1 {
            match params[0] {
                [5] => {
                    let _ = self.input.send(b"\x1b[0n".to_vec());
                }

                [6] => {
                    let (row, col) = screen.cursor_position();

                    let (_, cols) = screen.size();

                    let response = format!("\x1b[{};{}R", row + 1, col.min(cols - 1) + 1,);

                    let _ = self.input.send(response.into_bytes());
                }

                _ => {}
            }
        }

        if i1 == Some(b'?') && params.iter().any(|p| *p == [2026]) {
            match command {
                'h' => {
                    self.sync_until =
                        Some(std::time::Instant::now() + std::time::Duration::from_secs(1));
                }

                'l' => self.sync_until = None,

                _ => {}
            }
        }
    }
}

enum PtyEvent {
    Data(Vec<u8>, usize),
    Closed,
}

struct Pty {
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
    input: mpsc::Sender<Vec<u8>>,
    output: mpsc::Receiver<PtyEvent>,
    recycle: mpsc::SyncSender<Vec<u8>>,
}

impl Pty {
    fn new(size: PtySize, socket: &std::path::Path, wake: Arc<Wake>) -> Self {
        let pair = native_pty_system()
            .openpty(size)
            .expect("PTY initialization failed");

        let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/bash".into());

        let mut command = CommandBuilder::new(shell);

        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        command.env("TERM_PROGRAM", "quickterm");
        command.env("QGSP_SOCKET", socket.as_os_str());
        command.env("QGSP_NATIVE", "1");

        let exe = std::env::current_exe().unwrap();

        let old_path = std::env::var_os("PATH").unwrap_or_default();

        let paths = std::iter::once(exe.parent().unwrap().to_path_buf())
            .chain(std::env::split_paths(&old_path));

        command.env("PATH", std::env::join_paths(paths).unwrap());

        let child = pair
            .slave
            .spawn_command(command)
            .expect("Unable to start shell");

        drop(pair.slave);

        let mut reader = pair.master.try_clone_reader().expect("Unable to read PTY");

        let mut writer = pair.master.take_writer().expect("Unable to write PTY");

        const CHUNK: usize = 16384;

        let (out_tx, output) = mpsc::sync_channel(8);

        let (recycle, recycled) = mpsc::sync_channel::<Vec<u8>>(9);

        let (input, in_rx) = mpsc::channel::<Vec<u8>>();

        thread::spawn(move || {
            loop {
                let mut buffer = recycled.try_recv().unwrap_or_else(|_| vec![0u8; CHUNK]);

                let n = loop {
                    match reader.read(&mut buffer) {
                        Ok(n) => break n,

                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                            continue;
                        }

                        Err(_) => break 0,
                    }
                };

                if n == 0 {
                    break;
                }

                if out_tx.send(PtyEvent::Data(buffer, n)).is_err() {
                    return;
                }

                wake.notify();
            }

            let _ = out_tx.send(PtyEvent::Closed);
            wake.notify();
        });

        thread::spawn(move || {
            while let Ok(bytes) = in_rx.recv() {
                if writer.write_all(&bytes).is_err() {
                    break;
                }
            }
        });

        Self {
            master: pair.master,
            child,
            input,
            output,
            recycle,
        }
    }

    fn send(&self, bytes: &[u8]) {
        let _ = self.input.send(bytes.to_vec());
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

struct Terminal {
    gpu: Option<Gpu>,
    cell_w: u32,
    cell_h: u32,
    closed: bool,
    dirty: bool,
    qgsp_frame_bytes: usize,
    selection_epoch: u64,
    engine: Engine,
    graphics: Snapshot,
    parser: vt100::Parser<Replies>,
    pty: Pty,
    wake: Arc<Wake>,

    anchors: HashMap<u32, Anchor>,
    next_token: u32,
    pending: Vec<u8>,

    _directory: tempfile::TempDir,
}

impl Terminal {
    fn new(font: fontdue::Font, size: f32) -> Self {
        let gpu = Gpu::new(font, size);
        let (w, h) = miniquad::window::screen_size();

        let cw = gpu.cell_w;
        let ch = gpu.cell_h;

        Self::new_with(Some(gpu), w, h, cw, ch, Arc::new(Wake::default()))
    }

    fn new_with(
        gpu: Option<Gpu>,
        w: f32,
        h: f32,
        cell_w: u32,
        cell_h: u32,
        wake: Arc<Wake>,
    ) -> Self {
        let directory = tempfile::Builder::new()
            .prefix("qgsp-native-")
            .tempdir()
            .expect("Socket directory creation failed");

        let socket = directory.path().join("qgsp.sock");

        let listener = UnixListener::bind(&socket).expect("QGSP socket creation failed");

        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).unwrap();

        let engine = Engine::start(listener, Arc::clone(&wake));

        let size = pty_size(w, h, cell_w, cell_h);

        let pty = Pty::new(size, &socket, Arc::clone(&wake));

        let parser = vt100::Parser::new_with_callbacks(
            size.rows,
            size.cols,
            std::env::var("QGSP_SCROLLBACK")
                .ok()
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(512)
                .min(65536),
            Replies {
                input: pty.input.clone(),
                sync_until: None,
            },
        );

        Self {
            graphics: engine.snapshot(),
            engine,
            gpu,
            cell_w,
            cell_h,
            closed: false,
            dirty: true,
            qgsp_frame_bytes: 0,
            selection_epoch: 0,
            parser,
            pty,
            wake,
            anchors: HashMap::new(),
            next_token: 0,
            pending: Vec::new(),
            _directory: directory,
        }
    }

    fn refresh_graphics(&mut self) {
        let next = self.engine.snapshot();

        if Arc::ptr_eq(&next, &self.graphics) {
            return;
        }

        self.anchors.retain(|_, anchor| {
            next.iter().any(|graphic| {
                graphic.id == anchor.id
                    && graphic.inline()
                    && anchor
                        .image
                        .upgrade()
                        .is_some_and(|image| Arc::ptr_eq(&image, &graphic.image))
            })
        });

        self.graphics = next;
        self.dirty = true;
    }

    fn insert_inline(&mut self, id: u64) {
        self.refresh_graphics();

        let Some(graphic) = self
            .graphics
            .iter()
            .find(|g| g.id == id && g.inline())
            .cloned()
        else {
            return;
        };

        if self.anchors.values().any(|a| a.id == id) {
            return;
        }

        let (rows, cols) = self.parser.screen().size();

        let (width, height) = fit_inside(
            graphic.width,
            graphic.height,
            u32::from(cols) * self.cell_w,
            u32::from(rows - 1) * self.cell_h,
        );

        let lines = height.div_ceil(self.cell_h);

        if self.next_token + lines > TOKEN_LIMIT {
            return;
        }

        self.parser.screen_mut().set_scrollback(0);

        if self.parser.screen().cursor_position().1 != 0 {
            self.parser.process(b"\r\n");
        }

        for line in 0..lines {
            let token = self.next_token;
            self.next_token += 1;

            let (a, b) = encode_marker(token);

            self.anchors.insert(
                token,
                Anchor {
                    id,
                    image: Arc::downgrade(&graphic.image),
                    width,
                    height,
                    offset: line * self.cell_h,
                },
            );

            let text = format!("\r\x1b[2K{a}{b}\r\n");

            self.parser.process(text.as_bytes());
        }
    }

    fn feed(&mut self, bytes: &[u8]) {
        if self.pending.is_empty() && memchr::memchr(0x1b, bytes).is_none() {
            self.qgsp_feed_parser(bytes);
            return;
        }

        if self.pending.is_empty() {
            self.feed_slice(bytes);
        } else {
            let mut data = std::mem::take(&mut self.pending);

            data.extend_from_slice(bytes);

            self.feed_slice(&data);
        }
    }

    fn feed_slice(&mut self, mut rest: &[u8]) {
        static FINDER: std::sync::OnceLock<memchr::memmem::Finder<'static>> =
            std::sync::OnceLock::new();
        let finder = FINDER.get_or_init(|| memchr::memmem::Finder::new(PREFIX));

        loop {
            let marker = finder.find(rest);

            if let Some(at) = marker {
                self.qgsp_feed_parser(&rest[..at]);

                rest = &rest[at..];

                let tail = &rest[PREFIX.len()..];

                if let Some(end) = memchr::memchr(7, tail) {
                    if end <= 20 {
                        if let Ok(value) = std::str::from_utf8(&tail[..end]) {
                            if let Ok(id) = value.parse::<u64>() {
                                self.dirty = true;
                                self.selection_epoch = self.selection_epoch.wrapping_add(1);
                                self.insert_inline(id);
                            }
                        }
                    }

                    rest = &tail[end + 1..];
                } else if tail.len() <= 20 {
                    self.pending.extend_from_slice(rest);
                    return;
                } else {
                    self.qgsp_feed_parser(&rest[..1]);
                    rest = &rest[1..];
                }
            } else {
                let keep = (1..PREFIX.len())
                    .rev()
                    .find(|n| rest.ends_with(&PREFIX[..*n]))
                    .unwrap_or(0);

                let end = rest.len() - keep;

                self.qgsp_feed_parser(&rest[..end]);

                self.pending.extend_from_slice(&rest[end..]);

                return;
            }
        }
    }

    #[inline]
    fn qgsp_feed_parser(&mut self, bytes: &[u8]) {
        if self.parser.process_qgsp_activity(bytes) {
            self.dirty = true;
            self.qgsp_frame_bytes = self.qgsp_frame_bytes.saturating_add(bytes.len());
            self.selection_epoch = self.selection_epoch.wrapping_add(1);
        }
    }
    fn input(&mut self, bytes: &[u8]) {
        self.dirty = true;
        self.parser.screen_mut().set_scrollback(0);
        self.pty.send(bytes);
        self.wake.notify();
    }
}

impl EventHandler for Terminal {
    fn update(&mut self) {
        self.wake.reset();
        self.refresh_graphics();

        for i in 0..64 {
            match self.pty.output.try_recv() {
                Ok(PtyEvent::Data(bytes, n)) => {
                    self.feed(&bytes[..n]);

                    let _ = self.pty.recycle.try_send(bytes);
                }

                Ok(PtyEvent::Closed) => {
                    self.closed = true;
                    if self.gpu.is_some() {
                        miniquad::window::quit();
                    }
                    break;
                }

                Err(_) => break,
            }

            if i == 63 {
                self.wake.notify();
            }
        }
    }

    fn draw(&mut self) {
        if let Some(gpu) = self.gpu.as_mut() {
            gpu.render(self.parser.screen(), &self.graphics, &self.anchors);
        }
    }

    fn resize_event(&mut self, w: f32, h: f32) {
        self.selection_epoch = self.selection_epoch.wrapping_add(1);
        self.dirty = true;
        if w <= 0.0 || h <= 0.0 {
            return;
        }

        let size = pty_size(w, h, self.cell_w, self.cell_h);

        self.parser.screen_mut().set_size(size.rows, size.cols);

        let _ = self.pty.master.resize(size);

        self.wake.notify();
    }

    fn char_event(&mut self, c: char, mods: KeyMods, _: bool) {
        if mods.ctrl || c.is_control() {
            return;
        }

        let mut buffer = [0u8; 4];
        let text = c.encode_utf8(&mut buffer);

        if mods.alt {
            self.input(b"\x1b");
        }

        self.input(text.as_bytes());
    }

    fn key_down_event(&mut self, key: KeyCode, mods: KeyMods, _: bool) {
        use KeyCode::*;

        if mods.ctrl {
            let value = key as u16;

            if (65..=90).contains(&value) {
                self.input(&[(value - 64) as u8]);
                return;
            }
        }

        let app = self.parser.screen().application_cursor();

        let bytes: &[u8] = match key {
            Enter | KpEnter => b"\r",
            Backspace => b"\x7f",
            Tab if mods.shift => b"\x1b[Z",
            Tab => b"\t",
            Escape => b"\x1b",

            Up if app => b"\x1bOA",
            Down if app => b"\x1bOB",
            Right if app => b"\x1bOC",
            Left if app => b"\x1bOD",

            Up => b"\x1b[A",
            Down => b"\x1b[B",
            Right => b"\x1b[C",
            Left => b"\x1b[D",

            Home => b"\x1b[H",
            End => b"\x1b[F",
            Insert => b"\x1b[2~",
            Delete => b"\x1b[3~",
            PageUp => b"\x1b[5~",
            PageDown => b"\x1b[6~",

            F1 => b"\x1bOP",
            F2 => b"\x1bOQ",
            F3 => b"\x1bOR",
            F4 => b"\x1bOS",

            _ => return,
        };

        self.input(bytes);
    }

    fn mouse_wheel_event(&mut self, _: f32, y: f32) {
        self.selection_epoch = self.selection_epoch.wrapping_add(1);
        self.dirty = true;
        let old = self.parser.screen().scrollback();

        let next = if y > 0.0 {
            old.saturating_add(3)
        } else {
            old.saturating_sub(3)
        };

        self.parser.screen_mut().set_scrollback(next);

        self.wake.notify();
    }
}

fn pty_size(w: f32, h: f32, cw: u32, ch: u32) -> PtySize {
    PtySize {
        rows: (h as u32 / ch).clamp(2, 512) as u16,
        cols: (w as u32 / cw).clamp(3, 512) as u16,
        pixel_width: w as u16,
        pixel_height: h as u16,
    }
}

fn fit_inside(mut w: u32, mut h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if w > max_w {
        h = (u64::from(h) * u64::from(max_w) / u64::from(w)).max(1) as u32;

        w = max_w;
    }

    if h > max_h {
        w = (u64::from(w) * u64::from(max_h) / u64::from(h)).max(1) as u32;

        h = max_h;
    }

    (w, h)
}

fn encode_marker(token: u32) -> (char, char) {
    (
        char::from_u32(0xE000 + token / 2048).unwrap(),
        char::from_u32(0xE800 + token % 2048).unwrap(),
    )
}

fn decode_marker(a: char, b: char) -> Option<u32> {
    let a = a as u32;
    let b = b as u32;

    if !(0xE000..0xE800).contains(&a) || !(0xE800..0xF000).contains(&b) {
        return None;
    }

    Some((a - 0xE000) * 2048 + b - 0xE800)
}

pub(super) fn marker_at(screen: &vt100::Screen, row: u16) -> Option<u32> {
    let a = screen.cell(row, 0)?.contents().chars().next()?;

    let b = screen.cell(row, 1)?.contents().chars().next()?;

    decode_marker(a, b)
}

pub(super) fn uses_x11() -> bool {
    cfg!(feature = "lite")
        && (std::env::var_os("QGSP_LITE").is_some()
            || std::env::var_os("QGSP_GPU").is_none())
}

pub fn run() {
    #[cfg(feature = "lite")]
    if uses_x11() {
        if let Err(e) = lite::run() {
            eprintln!("QGSP Lite: {e}");
            std::process::exit(1);
        }

        return;
    }

    let font_path = std::env::var_os("QGSP_FONT").expect("Set QGSP_FONT to a monospace font file");

    let font = fontdue::Font::from_bytes(
        std::fs::read(font_path).expect("Cannot read font"),
        fontdue::FontSettings::default(),
    )
    .expect("Cannot parse font");

    let size = std::env::var("QGSP_FONT_SIZE")
        .ok()
        .and_then(|s| s.parse::<f32>().ok())
        .filter(|s| s.is_finite())
        .unwrap_or(16.0)
        .clamp(10.0, 40.0);

    let mut conf = miniquad::conf::Conf {
        window_title: "QuickTerm (OpenGL)".into(),
        window_width: 1000,
        window_height: 700,
        sample_count: 1,
        ..Default::default()
    };

    conf.platform.blocking_event_loop = true;
    conf.platform.swap_interval = Some(1);

    conf.platform.linux_backend = miniquad::conf::LinuxBackend::X11Only;

    miniquad::start(conf, move || Box::new(Terminal::new(font, size)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_roundtrip() {
        for token in [0, 1, 2048, TOKEN_LIMIT - 1] {
            let (a, b) = encode_marker(token);

            assert_eq!(decode_marker(a, b), Some(token));
        }
    }

    #[test]
    fn aspect_ratio() {
        assert_eq!(fit_inside(1920, 1080, 960, 600), (960, 540));

        assert_eq!(fit_inside(64, 64, 960, 600), (64, 64));
    }
}
