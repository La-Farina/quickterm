// SPDX-License-Identifier: GPL-3.0-or-later
// QGSP and QuickTerm contributors, 2026.
#![cfg(feature = "native")]
#[test]
fn nonvisual_osc_still_parses_and_does_not_dirty_screen() {
    let mut p = vt100::Parser::new(24, 80, 8);
    let before = p.screen().contents_formatted();
    assert!(!p.process_qgsp_activity(b"\x1b"));
    assert!(!p.process_qgsp_activity(b"]6;"));
    for _ in 0..12 {
        assert!(!p.process_qgsp_activity(&[b'x'; 8192]));
    }
    assert!(!p.process_qgsp_activity(b"\x07"));
    assert_eq!(p.screen().contents_formatted(), before);
    assert!(p.process_qgsp_activity(b"hello"));
    assert_eq!(p.screen().contents(), "hello");
    assert!(p.process_qgsp_activity(b"\x1b[2K"));
    assert_eq!(p.screen().contents(), "");
}
#[test]
fn all_control_boundaries_keep_real_parser_semantics() {
    let mut p = vt100::Parser::new(6, 80, 8);
    assert!(p.process_qgsp_activity(b"\x1b]6;a\x07text\x1b[31mred"));
    assert_eq!(p.screen().contents(), "textred");
    assert!(p.process_qgsp_activity(&[0xe2]));
    assert!(p.process_qgsp_activity(&[0x82, 0xac]));
    assert_eq!(p.screen().contents(), "textred€");
    assert!(p.process_qgsp_activity(b"\x1b[?25l"));
    assert!(p.screen().hide_cursor());
    assert!(p.process_qgsp_activity(b"\x1b[?25h"));
    assert!(!p.screen().hide_cursor());
}
#[test]
fn ascii_first_char_keeps_combining_contents() {
    let mut p = vt100::Parser::new(6, 80, 8);
    p.process("a\u{301}界".as_bytes());
    let a = p.screen().cell(0, 0).unwrap();
    assert_eq!(a.qgsp_first_char(), Some('a'));
    assert_eq!(a.contents(), "a\u{301}");
    assert_eq!(p.screen().cell(0, 1).unwrap().qgsp_first_char(), Some('界'));
}
