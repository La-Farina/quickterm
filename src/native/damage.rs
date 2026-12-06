// SPDX-License-Identifier: GPL-3.0-or-later
// QGSP and QuickTerm contributors, 2026.
//! Exact visual cell cache for the core-font X11 renderer. Graphics frames
//! use the original compositor, and invalidate this cache.
use super::*;

// 8 bytes per visible cell, bounded independently of scrollback.
const MAX_CELLS: usize = 32768;

#[derive(Default)]
pub(super) struct Damage {
    pub valid: bool,
    pub present_all: bool,
    rows: u16,
    cols: u16,
    cells: Vec<u64>,
    scratch: Vec<u64>,
    cursor: Option<(u16, u16)>,
}

#[inline]
fn pack(c: u16, fg: u32, bg: u32) -> u64 {
    u64::from(c) | (u64::from(fg & 0xffffff) << 16) | (u64::from(bg & 0xffffff) << 40)
}
#[inline]
fn glyph(v: u64) -> u16 {
    v as u16
}
#[inline]
fn foreground(v: u64) -> u32 {
    ((v >> 16) & 0xffffff) as u32
}
#[inline]
fn background(v: u64) -> u32 {
    (v >> 40) as u32
}

impl super::Display {
    pub(super) fn render_text_damage(&mut self, terminal: &Terminal) -> Result<()> {
        let screen = terminal.parser.screen();
        let (rows, cols) = screen.size();
        if usize::from(rows) * usize::from(cols) > MAX_CELLS || rows == 0 || cols == 0 {
            self.damage = Damage::default();
            return self.render_full(terminal);
        }
        // Move the small cache out so drawing can borrow self without aliasing it.
        let mut d = std::mem::take(&mut self.damage);
        let result = self.draw_damage(screen, &mut d);
        if result.is_err() {
            d.valid = false;
        }
        self.damage = d;
        result
    }

    fn draw_damage(&self, screen: &vt100::Screen, d: &mut Damage) -> Result<()> {
        let (rows, cols) = screen.size();
        let cols_us = usize::from(cols);
        let reset = !d.valid || d.rows != rows || d.cols != cols;
        let full_present = reset || d.present_all;
        let cursor = if !screen.hide_cursor() && screen.scrollback() == 0 {
            let (r, c) = screen.cursor_position();
            if r < rows { Some((r, c)) } else { None }
        } else {
            None
        };
        if reset {
            d.cells.resize(usize::from(rows) * cols_us, 0);
            self.fill(theme_bg(), 0, 0, self.width, self.height)?;
        }
        d.scratch.resize(cols_us, 0);
        let mut pending = None;
        for row in 0..rows {
            let hidden = marker_at(screen, row).is_some();
            for col in 0..cols {
                let (fg, bg) = self.damage_colors(screen, row, col);
                let c = if hidden && col < 2 {
                    ' '
                } else {
                    screen
                        .cell(row, col)
                        .and_then(|cell| cell.qgsp_first_char())
                        .unwrap_or(' ')
                };
                let c = u16::try_from(c as u32).unwrap_or(b'?' as u16);
                d.scratch[usize::from(col)] = pack(c, fg, bg);
            }
            let start = usize::from(row) * cols_us;
            let old = &mut d.cells[start..start + cols_us];
            let changed_cursor = d.cursor != cursor
                && (d.cursor.is_some_and(|p| p.0 == row) || cursor.is_some_and(|p| p.0 == row));
            if reset || changed_cursor || &*old != d.scratch.as_slice() {
                self.draw_text_row(row, &d.scratch, reset)?;
                if let Some((r, c)) = cursor {
                    if r == row {
                        self.fill(
                            crate::theme::active().cursor,
                            (u32::from(c) * self.cell_w) as i16,
                            (u32::from(r + 1) * self.cell_h).saturating_sub(2) as i16,
                            self.cell_w as u16,
                            2,
                        )?;
                    }
                }
                old.copy_from_slice(&d.scratch);
                if !full_present && pending.is_none() {
                    pending = Some(row);
                }
            } else if let Some(first) = pending.take() {
                self.present_rows(first, row)?;
            }
        }
        if full_present {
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
        } else if let Some(first) = pending {
            self.present_rows(first, rows)?;
        }
        self.conn.flush()?;
        d.rows = rows;
        d.cols = cols;
        d.cursor = cursor;
        d.valid = true;
        d.present_all = false;
        Ok(())
    }

    fn present_rows(&self, first: u16, end: u16) -> Result<()> {
        let y = (u32::from(first) * self.cell_h).min(u32::from(self.height));
        let bottom = (u32::from(end) * self.cell_h).min(u32::from(self.height));
        if bottom > y {
            self.conn.copy_area(
                self.back,
                self.window,
                self.gc,
                0,
                y as i16,
                0,
                y as i16,
                self.width,
                (bottom - y) as u16,
            )?;
        }
        Ok(())
    }

    fn draw_text_row(&self, row: u16, cells: &[u64], reset: bool) -> Result<()> {
        let y = (u32::from(row) * self.cell_h) as i16;
        let mut start = 0;
        if !reset {
            self.fill(theme_bg(), 0, y, self.width, self.cell_h as u16)?;
        }
        // Exact color runs: restore backgrounds before any foreground glyphs.
        while start < cells.len() {
            let bg = background(cells[start]);
            let mut end = start + 1;
            while end < cells.len() && background(cells[end]) == bg {
                end += 1;
            }
            if bg != theme_bg() {
                self.fill(
                    bg,
                    (start as u32 * self.cell_w) as i16,
                    y,
                    ((end - start) as u32 * self.cell_w) as u16,
                    self.cell_h as u16,
                )?;
            }
            start = end;
        }
        start = 0;
        let mut text = [0u8; 510];
        while start < cells.len() {
            let fg = foreground(cells[start]);
            let mut count = 0;
            let mut nonblank = false;
            while start + count < cells.len()
                && count < 254
                && foreground(cells[start + count]) == fg
            {
                let c = glyph(cells[start + count]);
                let offset = 2 + count * 2;
                text[offset..offset + 2].copy_from_slice(&c.to_be_bytes());
                nonblank |= c != 32;
                count += 1;
            }
            if nonblank {
                text[0] = count as u8;
                text[1] = 0;
                self.conn
                    .change_gc(self.gc, &ChangeGCAux::new().foreground(fg))?;
                self.conn.poly_text16(
                    self.back,
                    self.gc,
                    (start as u32 * self.cell_w) as i16,
                    y + self.ascent,
                    &text[..2 + count * 2],
                )?;
            }
            start += count;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn visual_key_is_lossless() {
        for (c, fg, bg) in [
            (0, 0, 0),
            (0xffff, 0xffffff, 0xffffff),
            (0x7f, 0x112233, 0xabcdef),
            (32, 0xffffff, 0),
        ] {
            let key = pack(c, fg, bg);
            assert_eq!((glyph(key), foreground(key), background(key)), (c, fg, bg));
        }
        assert_ne!(pack(32, 0, 0), pack(33, 0, 0));
        assert_ne!(pack(32, 0, 0), pack(32, 1, 0));
        assert_ne!(pack(32, 0, 0), pack(32, 0, 1));
    }
}
