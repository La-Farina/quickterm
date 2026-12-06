// SPDX-License-Identifier: GPL-3.0-or-later
// QGSP and QuickTerm contributors, 2026.
use super::{Result, Terminal, marker_at};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

// Limits apply only to clipboard transfers; no buffers allocated at idle.
const LIMIT: usize = 4 * 1024 * 1024;
const STRING: Atom = 31;

type Point = (u16, u16);

#[derive(Default)]
pub(super) struct Selection {
    anchor: Option<Point>,
    range: Option<(Point, Point)>,
    dragging: bool,
    epoch: u64,
    text: String,
}

impl Selection {
    pub fn invalidate(&mut self, epoch: u64) {
        if self.epoch != epoch {
            self.range = None;
            self.anchor = None;
            self.dragging = false;
            self.epoch = epoch;
        }
    }

    pub fn begin(&mut self, p: Point, epoch: u64) {
        self.epoch = epoch;
        self.anchor = Some(p);
        self.range = None;
        self.dragging = true;
        self.text = String::new();
    }

    pub fn extend(&mut self, p: Point, screen: &vt100::Screen) {
        if !self.dragging {
            return;
        }
        let Some(anchor) = self.anchor else {
            return;
        };
        let cols = u32::from(screen.size().1);
        if cols == 0 {
            self.range = None;
            return;
        }
        let linear = |p: Point| u32::from(p.0) * cols + u32::from(p.1);
        let a = linear(anchor);
        let b = linear(p);
        if a == b {
            self.range = None;
            return;
        }
        let point = |n: u32| ((n / cols) as u16, (n % cols) as u16);
        let mut start = point(a.min(b));
        let mut end = point(a.max(b) - 1);
        if start.1 > 0
            && screen
                .cell(start.0, start.1)
                .is_some_and(|c| c.is_wide_continuation())
        {
            start.1 -= 1;
        }
        if end.1 + 1 < screen.size().1 && screen.cell(end.0, end.1).is_some_and(|c| c.is_wide()) {
            end.1 += 1;
        }
        self.range = Some((start, end));
    }

    pub fn finish(&mut self, p: Point, screen: &vt100::Screen) {
        if !self.dragging {
            return;
        }
        self.extend(p, screen);
        self.dragging = false;
        self.text = self
            .range
            .map_or_else(String::new, |(a, b)| extract(screen, a, b));
    }

    #[inline]
    pub fn contains(&self, row: u16, col: u16) -> bool {
        self.range
            .is_some_and(|(a, b)| a <= (row, col) && (row, col) <= b)
    }

    pub fn text(&self) -> &str {
        &self.text
    }
}

fn extract(screen: &vt100::Screen, a: Point, b: Point) -> String {
    let (_, cols) = screen.size();
    let mut result = String::new();
    for row in a.0..=b.0 {
        let start = if row == a.0 { a.1 } else { 0 };
        let end = if row == b.0 { b.1 } else { cols - 1 };
        let hidden = marker_at(screen, row).is_some();
        let line_start = result.len();
        for col in start..=end {
            if hidden && col < 2 {
                result.push(' ');
                continue;
            }
            match screen.cell(row, col) {
                Some(c) if c.is_wide_continuation() => {}
                Some(c) if c.has_contents() => result.push_str(c.contents()),
                _ => result.push(' '),
            }
            if result.len() > LIMIT {
                return String::new();
            }
        }
        // Preserve soft wraps without inserting a newline.
        if row == b.0 || !screen.row_wrapped(row) {
            let len = line_start + result[line_start..].trim_end_matches(' ').len();
            result.truncate(len);
            if row != b.0 {
                result.push('\n');
            }
        }
    }
    result
}

#[derive(Clone, Copy)]
struct Atoms {
    clipboard: Atom,
    utf8: Atom,
    targets: Atom,
    text: Atom,
    timestamp: Atom,
    incr: Atom,
    property: Atom,
}

struct Incoming {
    target: Atom,
    time: Timestamp,
    incremental: bool,
    rejected: bool,
    bytes: Vec<u8>,
    started: std::time::Instant,
}
struct Outgoing {
    window: Window,
    property: Atom,
    kind: Atom,
    bytes: Vec<u8>,
    offset: usize,
}

pub(super) struct Clipboard {
    atoms: Atoms,
    owned: String,
    time: Timestamp,
    incoming: Option<Incoming>,
    outgoing: Option<Outgoing>,
}

impl Clipboard {
    pub fn new(conn: &RustConnection) -> Result<Self> {
        let atom =
            |name: &[u8]| -> Result<Atom> { Ok(conn.intern_atom(false, name)?.reply()?.atom) };
        Ok(Self {
            atoms: Atoms {
                clipboard: atom(b"CLIPBOARD")?,
                utf8: atom(b"UTF8_STRING")?,
                targets: atom(b"TARGETS")?,
                text: atom(b"TEXT")?,
                timestamp: atom(b"TIMESTAMP")?,
                incr: atom(b"INCR")?,
                property: atom(b"QGSP_CLIPBOARD")?,
            },
            owned: String::new(),
            time: 0,
            incoming: None,
            outgoing: None,
        })
    }

    pub fn copy(
        &mut self,
        conn: &RustConnection,
        window: Window,
        text: &str,
        time: Timestamp,
    ) -> Result<()> {
        if text.is_empty() || text.len() > LIMIT {
            return Ok(());
        }
        conn.set_selection_owner(window, self.atoms.clipboard, time)?
            .check()?;
        if conn
            .get_selection_owner(self.atoms.clipboard)?
            .reply()?
            .owner
            == window
        {
            self.owned = text.to_owned();
            self.time = time;
        }
        Ok(())
    }

    pub fn clear(&mut self, e: SelectionClearEvent) {
        if e.selection == self.atoms.clipboard {
            self.owned = String::new();
        }
    }

    fn chunk_size(conn: &RustConnection) -> usize {
        (usize::from(conn.setup().maximum_request_length) * 4)
            .saturating_sub(64)
            .clamp(1, 64 * 1024)
    }

    fn stop_outgoing(&mut self, conn: &RustConnection) {
        if let Some(old) = self.outgoing.take() {
            if let Ok(cookie) = conn.change_window_attributes(
                old.window,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::NO_EVENT),
            ) {
                let _ = cookie.check();
            }
        }
    }

    pub fn request(&mut self, conn: &RustConnection, e: SelectionRequestEvent) -> Result<()> {
        let a = self.atoms;
        let prop = if e.property == 0 {
            e.target
        } else {
            e.property
        };
        let mut notify = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: e.time,
            requestor: e.requestor,
            selection: e.selection,
            target: e.target,
            property: 0,
        };
        if e.selection == a.clipboard && !self.owned.is_empty() {
            let written = (|| -> Result<bool> {
                if e.target == a.targets {
                    conn.change_property32(
                        PropMode::REPLACE,
                        e.requestor,
                        prop,
                        AtomEnum::ATOM,
                        &[a.targets, a.utf8, a.text, STRING, a.timestamp],
                    )?
                    .check()?;
                } else if e.target == a.timestamp {
                    conn.change_property32(
                        PropMode::REPLACE,
                        e.requestor,
                        prop,
                        AtomEnum::INTEGER,
                        &[self.time],
                    )?
                    .check()?;
                } else if e.target == a.utf8 || e.target == a.text || e.target == STRING {
                    let kind = if e.target == STRING { STRING } else { a.utf8 };
                    let bytes = if kind == STRING {
                        self.owned
                            .chars()
                            .map(|c| u8::try_from(c as u32).unwrap_or(b'?'))
                            .collect::<Vec<_>>()
                    } else {
                        self.owned.as_bytes().to_vec()
                    };
                    if bytes.len() <= Self::chunk_size(conn) {
                        conn.change_property8(PropMode::REPLACE, e.requestor, prop, kind, &bytes)?
                            .check()?;
                    } else {
                        if self.outgoing.is_some() || e.requestor == e.owner {
                            return Ok(false);
                        }
                        conn.change_window_attributes(
                            e.requestor,
                            &ChangeWindowAttributesAux::new().event_mask(
                                EventMask::PROPERTY_CHANGE | EventMask::STRUCTURE_NOTIFY,
                            ),
                        )?
                        .check()?;
                        self.outgoing = Some(Outgoing {
                            window: e.requestor,
                            property: prop,
                            kind,
                            bytes,
                            offset: 0,
                        });
                        let len = self.outgoing.as_ref().unwrap().bytes.len() as u32;
                        if let Err(err) = conn
                            .change_property32(
                                PropMode::REPLACE,
                                e.requestor,
                                prop,
                                a.incr,
                                &[len],
                            )?
                            .check()
                        {
                            self.stop_outgoing(conn);
                            return Err(err.into());
                        }
                    }
                } else {
                    return Ok(false);
                }
                Ok(true)
            })();
            if matches!(written, Ok(true)) {
                notify.property = prop;
            }
        }
        conn.send_event(false, e.requestor, EventMask::NO_EVENT, notify)?
            .check()?;
        conn.flush()?;
        Ok(())
    }

    pub fn destroyed(&mut self, window: Window) {
        if self.outgoing.as_ref().is_some_and(|o| o.window == window) {
            self.outgoing = None;
        }
    }

    pub fn paste(
        &mut self,
        conn: &RustConnection,
        window: Window,
        time: Timestamp,
    ) -> Result<Option<String>> {
        if self
            .incoming
            .as_ref()
            .is_some_and(|p| p.started.elapsed().as_secs() < 5)
        {
            return Ok(None);
        }
        self.incoming = None;
        let owner = conn
            .get_selection_owner(self.atoms.clipboard)?
            .reply()?
            .owner;
        if owner == 0 {
            return Ok(None);
        }
        if owner == window {
            return Ok(Some(self.owned.clone()));
        }
        self.ask(conn, window, self.atoms.utf8, time)?;
        Ok(None)
    }

    fn ask(
        &mut self,
        conn: &RustConnection,
        window: Window,
        target: Atom,
        time: Timestamp,
    ) -> Result<()> {
        conn.delete_property(window, self.atoms.property)?.check()?;
        conn.convert_selection(
            window,
            self.atoms.clipboard,
            target,
            self.atoms.property,
            time,
        )?
        .check()?;
        self.incoming = Some(Incoming {
            target,
            time,
            incremental: false,
            rejected: false,
            bytes: Vec::new(),
            started: std::time::Instant::now(),
        });
        conn.flush()?;
        Ok(())
    }

    pub fn notify(
        &mut self,
        conn: &RustConnection,
        window: Window,
        e: SelectionNotifyEvent,
    ) -> Result<Option<String>> {
        let Some(p) = self.incoming.as_ref() else {
            return Ok(None);
        };
        if e.requestor != window
            || e.selection != self.atoms.clipboard
            || e.target != p.target
            || e.time != p.time
        {
            return Ok(None);
        }
        if e.property == 0 {
            self.incoming = None;
            if e.target != STRING {
                self.ask(conn, window, STRING, e.time)?;
            }
            return Ok(None);
        }
        if e.property != self.atoms.property {
            self.incoming = None;
            return Ok(None);
        }
        let reply = conn
            .get_property(
                false,
                window,
                e.property,
                AtomEnum::ANY,
                0,
                (LIMIT / 4) as u32,
            )?
            .reply()?;
        if reply.type_ == self.atoms.incr {
            if let Some(p) = self.incoming.as_mut() {
                p.incremental = true;
            }
            conn.delete_property(window, e.property)?.check()?;
            conn.flush()?;
            return Ok(None);
        }
        self.incoming = None;
        conn.delete_property(window, e.property)?.check()?;
        if reply.bytes_after != 0
            || reply.format != 8
            || (reply.type_ != self.atoms.utf8 && reply.type_ != STRING)
        {
            return Ok(None);
        }
        Ok(Some(decode(reply.type_, &reply.value)))
    }

    pub fn property(
        &mut self,
        conn: &RustConnection,
        window: Window,
        e: PropertyNotifyEvent,
    ) -> Result<Option<String>> {
        if e.state == Property::DELETE
            && self
                .outgoing
                .as_ref()
                .is_some_and(|o| o.window == e.window && o.property == e.atom)
        {
            let o = self.outgoing.as_mut().unwrap();
            let end = (o.offset + Self::chunk_size(conn)).min(o.bytes.len());
            let complete = end == o.offset;
            let result = conn
                .change_property8(
                    PropMode::REPLACE,
                    o.window,
                    o.property,
                    o.kind,
                    &o.bytes[o.offset..end],
                )?
                .check();
            o.offset = end;
            if complete || result.is_err() {
                self.stop_outgoing(conn);
            }
            result?;
            conn.flush()?;
        }
        if e.state != Property::NEW_VALUE
            || e.window != window
            || e.atom != self.atoms.property
            || !self.incoming.as_ref().is_some_and(|p| p.incremental)
        {
            return Ok(None);
        }
        let reply = conn
            .get_property(true, window, e.atom, AtomEnum::ANY, 0, (LIMIT / 4) as u32)?
            .reply()?;
        if reply.bytes_after != 0 {
            conn.delete_property(window, e.atom)?.check()?;
        }
        let p = self.incoming.as_mut().unwrap();
        if reply.format != 8
            || reply.bytes_after != 0
            || reply.type_ != p.target
            || p.bytes.len().saturating_add(reply.value.len()) > LIMIT
        {
            p.rejected = true;
            p.bytes = Vec::new();
        }
        if reply.value.is_empty() && reply.bytes_after == 0 {
            let p = self.incoming.take().unwrap();
            conn.flush()?;
            return Ok((!p.rejected).then(|| decode(p.target, &p.bytes)));
        }
        if !p.rejected {
            p.bytes.extend_from_slice(&reply.value);
        }
        conn.flush()?;
        Ok(None)
    }
}

fn decode(kind: Atom, bytes: &[u8]) -> String {
    if kind == STRING {
        bytes.iter().map(|&b| char::from(b)).collect()
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

pub(super) fn insert_paste(terminal: &mut Terminal, text: &str) {
    if text.is_empty() || text.len() > LIMIT {
        return;
    }
    let bracketed = terminal.parser.screen().bracketed_paste();
    let mut output = Vec::with_capacity(text.len() + 12);
    if bracketed {
        output.extend_from_slice(b"\x1b[200~");
    }
    let mut previous_cr = false;
    for c in text.chars() {
        match c {
            '\r' => output.push(b'\r'),
            '\n' if !previous_cr => output.push(b'\r'),
            '\n' => {}
            '\t' => output.push(b'\t'),
            c if !c.is_control() => output.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
            _ => {} // Never inject terminal controls from clipboard text.
        }
        previous_cr = c == '\r';
    }
    if bracketed {
        output.extend_from_slice(b"\x1b[201~");
    }
    terminal.input(&output);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn multiline_selection() {
        let mut p = vt100::Parser::new(4, 10, 0);
        p.process(b"hello\r\nworld");
        assert_eq!(extract(p.screen(), (0, 1), (1, 3)), "ello\nworl");
    }
    #[test]
    fn reverse_drag_and_click() {
        let mut p = vt100::Parser::new(4, 10, 0);
        p.process(b"hello\r\nworld");
        let mut s = Selection::default();
        s.begin((1, 4), 0);
        s.finish((0, 1), p.screen());
        assert_eq!(s.text(), "ello\nworl");
        assert!(s.contains(0, 2));
        s.begin((0, 0), 0);
        s.finish((0, 0), p.screen());
        assert!(!s.contains(0, 0));
        assert!(s.text().is_empty());
    }
}
