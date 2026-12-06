// SPDX-License-Identifier: GPL-3.0-or-later
// QGSP and QuickTerm contributors, 2026.
//! Independent parser probe. Built once against IV, then against V.
//! Synthetic workloads deliberately include real cells, controls, and callbacks.
#[cfg(not(feature = "native"))]
fn main() {
    eprintln!("Build with --features native or lite");
}
#[cfg(feature = "native")]
mod native {
    use std::hint::black_box;
    use std::time::Instant;
    const OFFSET: u64 = 0xcbf29ce484222325;
    fn add(h: &mut u64, b: &[u8]) {
        for &x in b {
            *h ^= u64::from(x);
            *h = h.wrapping_mul(0x100000001b3);
        }
    }
    fn number(h: &mut u64, n: u64) {
        add(h, &n.to_le_bytes());
    }
    struct Trace(u64);
    impl Default for Trace {
        fn default() -> Self {
            Self(OFFSET)
        }
    }
    impl vt100::Callbacks for Trace {
        fn unhandled_csi(
            &mut self,
            _: &mut vt100::Screen,
            a: Option<u8>,
            b: Option<u8>,
            p: &[&[u16]],
            c: char,
        ) {
            add(&mut self.0, &[1, a.unwrap_or(0), b.unwrap_or(0)]);
            number(&mut self.0, c as u32 as u64);
            number(&mut self.0, p.len() as u64);
            for x in p {
                number(&mut self.0, x.len() as u64);
                for n in *x {
                    number(&mut self.0, u64::from(*n));
                }
            }
        }
        fn unhandled_osc(&mut self, _: &mut vt100::Screen, p: &[&[u8]]) {
            add(&mut self.0, &[2]);
            number(&mut self.0, p.len() as u64);
            for x in p {
                number(&mut self.0, x.len() as u64);
                add(&mut self.0, x);
            }
        }
        fn set_window_title(&mut self, _: &mut vt100::Screen, s: &[u8]) {
            add(&mut self.0, &[3]);
            add(&mut self.0, s);
        }
        fn copy_to_clipboard(&mut self, _: &mut vt100::Screen, ty: &[u8], data: &[u8]) {
            add(&mut self.0, &[4]);
            add(&mut self.0, ty);
            add(&mut self.0, data);
        }
        fn unhandled_control(&mut self, _: &mut vt100::Screen, b: u8) {
            add(&mut self.0, &[5, b]);
        }
        fn unhandled_char(&mut self, _: &mut vt100::Screen, c: char) {
            add(&mut self.0, &[6]);
            number(&mut self.0, c as u32 as u64);
        }
    }
    fn cases() -> Vec<(&'static str, Vec<u8>)> {
        let ascii = "The quick brown fox jumps over 0123456789. Rust terminal output.\r\n"
            .repeat(1024)
            .into_bytes();
        let unicode = "Rust: Ελληνικά 中文 日本語 café naïve 한글 العربية λ Ω 🐈\r\n"
            .repeat(768)
            .into_bytes();
        let mut combining = String::new();
        for i in 0..16384u32 {
            combining.push('a');
            for n in [i % 112, (i / 112) % 112, (i / 12544) % 112] {
                combining.push(char::from_u32(0x300 + n).unwrap());
            }
        }
        let csi = concat!(
            "\x1b[m\x1b[?1h\x1b[H",
            "\x1b[1;2;3;31mdata",
            "\x1b[38;2;30;80;150mtext",
            "\x1b[58;5;44m",
            "\x1b[2K\x1b[3E\x1b[10A",
            "\x1b[?1l\x1b[6n\x1b[39m"
        )
        .repeat(768)
        .into_bytes();
        let mut osc = Vec::new();
        for n in 0..32usize {
            osc.extend_from_slice(b"\x1b]6;");
            for i in 0..8024usize {
                osc.push(32 + ((i * 37 + n * 13) % 95) as u8);
            }
            osc.push(7);
        }
        let mut edges = Vec::new();
        for n in [
            1, 2, 7, 15, 16, 17, 31, 32, 33, 63, 64, 65, 127, 128, 129, 255, 256, 257,
        ] {
            edges.extend(std::iter::repeat(b'x').take(n));
            edges.extend_from_slice("界a\u{301}🌙\r\n\x1b[2DAB\x1b[2K".as_bytes());
            edges.extend_from_slice(b"\x1b]2;");
            edges.extend(std::iter::repeat(b't').take(n));
            edges.extend_from_slice(b";s\x07\x1b]52;c;dGVzdA==\x1b\\");
            edges.extend_from_slice(b"\x1b]6;test\x18\x1b]6;data\x1a");
        }
        edges.extend_from_slice(b"\x1b[?1049h\x1b[Htest\r\n\x1b[?1049l\x1b[?2004h\x1b[?25l");
        edges.extend_from_slice(&[0x7f, 0x80, 0xff, 0xe2, 0x82, 0xac, 0x1b, b'[', b'm']);
        let mut mixed = Vec::new();
        let patterns: &[&[u8]] = &[
            b"abcdefghijklmnop", "界語a\u{301}🙂".as_bytes(),
            b"\r", b"\r\n", b"\x1b[2D", b"\x1b[2C", b"\x1b[1;1H",
            b"\x1b[2K", b"\x1b[1K", b"\x1b[0K", b"\x1b[3X", b"\x1b[0m",
            b"\x1b[38;2;120;50;5m", b"\x1b[38:2:1:2:3m", b"\x1b[?25l", b"\x1b[?25h",
            b"\x1b[?2004h", b"\x1b[?2004l", b"\x1b[6n", b"\x1b[?9999h",
            b"\x1b[99999999m", b"\x1b[1;2;3;4;5;6;7;8;9;10;11;12;13;14;15;16;17;18;19;20;21;22;23;24;25;26;27;28;29;30;31;32;33m",
            b"\x1b[1\x18", b"\x1b[31\x7fm", b"\x1b]6;long;payload\x07", b"\x1b]2;title\x1b\\",
            b"\x1b[4;20r", b"\x1b[r", b"\x1b[?1049h", b"\x1b[?1049l",
        ];
        let mut seed = 0xd1b54a32d192ed03u64;
        for _ in 0..2048 {
            seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17;
            mixed.extend_from_slice(patterns[(seed as usize) % patterns.len()]);
        }
        mixed.extend_from_slice(b"\x1b[?1049l");
        vec![
            ("ASCII", ascii),
            ("Unicode", unicode),
            ("Combining", combining.into_bytes()),
            ("CSI", csi),
            ("OSC", osc),
            ("Edges", edges),
            ("Mixed", mixed),
        ]
    }
    fn snapshot(p: &mut vt100::Parser<Trace>) -> u64 {
        let mut h = p.callbacks().0;
        let s = p.screen();
        let (r, c) = s.cursor_position();
        number(&mut h, u64::from(r));
        number(&mut h, u64::from(c));
        add(
            &mut h,
            &[
                s.hide_cursor() as u8,
                s.application_cursor() as u8,
                s.application_keypad() as u8,
                s.bracketed_paste() as u8,
            ],
        );
        let (rows, cols) = s.size();
        for offset in 0..=32 {
            p.screen_mut().set_scrollback(offset);
            let s = p.screen();
            number(&mut h, s.scrollback() as u64);
            add(&mut h, &s.contents_formatted());
            for row in 0..rows {
                for col in 0..cols {
                    if let Some(cell) = s.cell(row, col) {
                        number(&mut h, cell.contents().len() as u64);
                        add(&mut h, cell.contents().as_bytes());
                        add(
                            &mut h,
                            &[
                                cell.is_wide() as u8,
                                cell.is_wide_continuation() as u8,
                                cell.bold() as u8,
                                cell.inverse() as u8,
                                cell.dim() as u8,
                                cell.italic() as u8,
                                cell.underline() as u8,
                            ],
                        );
                        add(
                            &mut h,
                            format!("{:?}{:?}", cell.fgcolor(), cell.bgcolor()).as_bytes(),
                        );
                    } else {
                        add(&mut h, &[0xff]);
                    }
                }
            }
        }
        h
    }
    fn verify() {
        for (name, data) in cases() {
            for chunk in [1, 3, 7, 16, 63, 64, 65, 257, 4096, 16384] {
                let mut p = vt100::Parser::new_with_callbacks(24, 80, 32, Trace::default());
                let mut h = OFFSET;
                for (i, block) in data.chunks(chunk).enumerate() {
                    p.process(block);
                    if i % 997 == 0 {
                        number(&mut h, snapshot(&mut p));
                        p.screen_mut().set_scrollback(0);
                    }
                }
                number(&mut h, snapshot(&mut p));
                println!("{name} {chunk:5} {h:016x}");
            }
        }
    }
    // Linux process CPU ticks (user + system). Coarse, but measured outside
    // the timed parser loop and comparable on the same host.
    fn cpu_ticks() -> Option<u64> {
        let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
        let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
        let u = fields.nth(11)?.parse::<u64>().ok()?;
        let s = fields.next()?.parse::<u64>().ok()?;
        Some(u + s)
    }
    fn bench() {
        println!(
            "Cell size: {} bytes; rates are decimal MB/s; median of 3 runs",
            std::mem::size_of::<vt100::Cell>()
        );
        for (name, data) in cases().into_iter().take(5) {
            let n = (32 * 1024 * 1024 / data.len()).max(1);
            let mut rates = [0f64; 3];
            let mut cpu = [f64::NAN; 3];
            for (index, rate) in rates.iter_mut().enumerate() {
                let mut parser = vt100::Parser::new(24, 80, 512);
                for block in data.chunks(16384) {
                    parser.process(block);
                }
                let cpu_start = cpu_ticks();
                let t = Instant::now();
                for _ in 0..n {
                    for block in data.chunks(16384) {
                        parser.process(black_box(block));
                    }
                }
                let elapsed = t.elapsed().as_secs_f64();
                if let (Some(a), Some(b)) = (cpu_start, cpu_ticks()) {
                    cpu[index] =
                        (b.saturating_sub(a)) as f64 * 1073741824.0 / (n * data.len()) as f64;
                }
                black_box(parser.screen());
                *rate = (n * data.len()) as f64 / elapsed / 1e6;
            }
            rates.sort_by(|a, b| a.total_cmp(b));
            cpu.sort_by(|a, b| a.total_cmp(b));
            println!(
                "{name:12} {:8.1} MB/s (range {:.1} - {:.1}); {:.0} CPU ticks/GiB",
                rates[1], rates[0], rates[2], cpu[1]
            );
        }
    }
    pub fn run() {
        if std::env::args().any(|a| a == "--bench") {
            bench();
        } else {
            verify();
        }
    }
}
#[cfg(feature = "native")]
fn main() {
    native::run();
}
