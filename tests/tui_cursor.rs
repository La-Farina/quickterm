// SPDX-License-Identifier: GPL-3.0-or-later
// Cursor positioning regression tests for full-screen terminal applications.

#[test]
fn hvp_matches_cup_at_every_input_boundary() {
    let input = b"\x1b[3;7fX\x1b[0;0fY\x1b[fZ\x1b[999;999f!";
    let reference = b"\x1b[3;7HX\x1b[0;0HY\x1b[HZ\x1b[999;999H!";
    let mut expected = vt100::Parser::new(12, 40, 16);
    expected.process(reference);
    for split in 0..=input.len() {
        let mut actual = vt100::Parser::new(12, 40, 16);
        actual.process(&input[..split]);
        actual.process(&input[split..]);
        assert_eq!(actual.screen().contents_formatted(), expected.screen().contents_formatted(), "split {split}");
        assert_eq!(actual.screen().cursor_position(), expected.screen().cursor_position(), "split {split}");
    }
    assert_eq!(expected.screen().cell(2, 6).unwrap().contents(), "X");
    assert_eq!(expected.screen().cell(0, 0).unwrap().contents(), "Z");
}

#[test]
fn ansi_save_restore_cursor() {
    let mut parser = vt100::Parser::new(10, 30, 0);
    parser.process(b"\x1b[4;6f\x1b[s\x1b[9;2fX\x1b[uY");
    assert_eq!(parser.screen().cell(3, 5).unwrap().contents(), "Y");
    assert_eq!(parser.screen().cell(8, 1).unwrap().contents(), "X");
    assert_eq!(parser.screen().cursor_position(), (3, 6));
}

#[test]
fn repeated_tui_frames_overwrite_instead_of_scrolling() {
    let mut parser = vt100::Parser::new(10, 40, 64);
    parser.process(b"shell prompt\x1b[?1049h\x1b[2J");
    for frame in 0..200 {
        let data = format!("\x1b[1;1fCPU {frame:03}\x1b[3;4fMEMORY\x1b[6;1fPROCESS LIST\x1b[s\x1b[8;10f42\x1b[u");
        // Match ordinary PTY boundaries, including split escapes.
        for chunk in data.as_bytes().chunks(7) {
            parser.process(chunk);
        }
    }
    assert_eq!(parser.screen().cell(0, 0).unwrap().contents(), "C");
    assert_eq!(parser.screen().cell(0, 4).unwrap().contents(), "1");
    assert_eq!(parser.screen().cell(0, 5).unwrap().contents(), "9");
    assert_eq!(parser.screen().cell(0, 6).unwrap().contents(), "9");
    assert_eq!(parser.screen().cell(2, 3).unwrap().contents(), "M");
    assert_eq!(parser.screen().cell(5, 0).unwrap().contents(), "P");
    assert_eq!(parser.screen().cell(7, 9).unwrap().contents(), "4");
    assert_eq!(parser.screen().cursor_position(), (5, 12));
    parser.process(b"\x1b[?1049l");
    assert_eq!(parser.screen().contents(), "shell prompt");
}
