// SPDX-License-Identifier: GPL-3.0-or-later
// QGSP and QuickTerm contributors, 2026.
#![cfg(feature = "native")]

fn compare(data: &[u8], rows: u16, cols: u16) {
    let mut bulk = vt100::Parser::new(rows, cols, 16);

    let mut single = vt100::Parser::new(rows, cols, 16);

    bulk.process(data);

    for byte in data {
        single.process(&[*byte]);
    }

    assert_eq!(
        bulk.screen().contents_formatted(),
        single.screen().contents_formatted()
    );

    assert_eq!(
        bulk.screen().cursor_position(),
        single.screen().cursor_position()
    );

    for offset in 0..=16 {
        bulk.screen_mut().set_scrollback(offset);
        single.screen_mut().set_scrollback(offset);

        assert_eq!(
            bulk.screen().contents_formatted(),
            single.screen().contents_formatted()
        );
    }
}

#[test]
fn ascii_wrapping_and_scrolling() {
    let text = "abcdefghijklmnopqrstuvwxyz0123456789\r\n".repeat(1000);

    compare(text.as_bytes(), 24, 80);
    compare(text.as_bytes(), 5, 17);
}

#[test]
fn unicode_and_combining_characters() {
    let text = "Hello 世界 café a\u{0301}\u{0302}\u{0303} Rust\r\n".repeat(100);

    compare(text.as_bytes(), 24, 80);
}

#[test]
fn ansi_and_overwriting_wide_cells() {
    let text = concat!(
        "\x1b[31mHello\x1b[m\r\n",
        "你好世界\r",
        "abcdef",
        "\x1b[2D",
        "123456",
        "\x1b[2K",
        "\r\n",
    )
    .repeat(100);

    compare(text.as_bytes(), 12, 40);
}

#[test]
fn long_escape_sequences() {
    let payload = "abcdefghijklmnopqrstuvwxyz0123456789;".repeat(220);

    let data = format!("before\x1b]6;{payload}\x07after\r\n");

    compare(data.as_bytes(), 24, 80);
}

#[test]
fn alternate_screen_scrolling() {
    let data = format!("\x1b[?1049h{}\x1b[?1049l", "1234567890\r\n".repeat(1000));

    compare(data.as_bytes(), 8, 20);
}

#[test]
fn recycled_scrollback_contents() {
    let mut parser = vt100::Parser::new(3, 5, 2);

    parser.process(b"a\r\nb\r\nc\r\nd\r\ne\r\nf");

    assert_eq!(parser.screen().contents(), "d\ne\nf");

    parser.screen_mut().set_scrollback(2);

    assert_eq!(parser.screen().contents(), "b\nc\nd");
}

#[test]
fn repeated_scrolling_after_resize() {
    let mut parser = vt100::Parser::new(4, 20, 8);

    for _ in 0..100 {
        parser.process(b"Rust QGSP\r\n");
    }

    parser.screen_mut().set_size(6, 40);

    for _ in 0..1000 {
        parser.process(b"QGSP Turbo II\r\n");
    }

    assert!(parser.screen().contents().contains("QGSP Turbo II"));
}
