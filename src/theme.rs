// SPDX-License-Identifier: GPL-3.0-or-later
use std::{io::{self, Write}, path::PathBuf, sync::OnceLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Theme {
    pub fg: u32,
    pub bg: u32,
    pub cursor: u32,
    pub selection_fg: u32,
    pub selection_bg: u32,
    pub ansi: [u32; 16],
}
const THEMES: &[(&str, Theme)] = &[
    ("quickterm", Theme { fg:0xe0e4ea, bg:0x101114, cursor:0xe0e4ea, selection_fg:0xffffff, selection_bg:0x345d9d, ansi:[0x000000,0xcd3131,0x0dbc79,0xe5e510,0x2472c8,0xbc3fbc,0x11a8cd,0xe5e5e5,0x666666,0xf14c4c,0x23d18b,0xf5f543,0x3b8eea,0xd670d6,0x29b8db,0xffffff] }),
    ("forest", Theme { fg:0xd9ead8, bg:0x101a14, cursor:0xa8e6a3, selection_fg:0xf0fff0, selection_bg:0x355a42, ansi:[0x18251d,0xda7775,0x87bd80,0xd2c078,0x83a6bf,0xb79ac7,0x78b8ad,0xd9ead8,0x607365,0xf09b99,0xa8e6a3,0xf1dc95,0xa9c8e3,0xd9b7e7,0x9fe0d4,0xffffff] }),
    ("midnight", Theme { fg:0xd5deef, bg:0x101522, cursor:0x9ebdff, selection_fg:0xffffff, selection_bg:0x354b78, ansi:[0x1b2334,0xe07888,0x86c99b,0xe2c17c,0x83a5ee,0xb99ce4,0x76c7d4,0xd5deef,0x596880,0xff9ca7,0xb2e9b9,0xffdd9b,0xabc5ff,0xd8b9ff,0xa5e6f0,0xffffff] }),
    ("amber", Theme { fg:0xf2c887, bg:0x1b140e, cursor:0xffcb70, selection_fg:0xffefcf, selection_bg:0x654820, ansi:[0x261d15,0xd97c68,0x9caf72,0xe4b65f,0x93a5b1,0xc58fa9,0x8db5a8,0xe5d1ac,0x74604b,0xff9a83,0xc1d18c,0xffd681,0xb5c9d4,0xe9b1d0,0xaed8c8,0xfff0d7] }),
    ("paper", Theme { fg:0x302e29, bg:0xf5f1e8, cursor:0x302e29, selection_fg:0x202020, selection_bg:0xc2d5e8, ansi:[0x282620,0xa32d36,0x38683c,0x85630b,0x315e9d,0x855189,0x226c72,0x57534a,0x6d695f,0xbb4248,0x467c4b,0x96720e,0x416eae,0x995a9c,0x287c84,0x48443d] }),
    ("mono", Theme { fg:0xe0e0e0, bg:0x101010, cursor:0xffffff, selection_fg:0xffffff, selection_bg:0x505050, ansi:[0x181818,0x999999,0xb0b0b0,0xc0c0c0,0xa0a0a0,0xb8b8b8,0xc8c8c8,0xd8d8d8,0x707070,0xb5b5b5,0xd0d0d0,0xe0e0e0,0xc0c0c0,0xd8d8d8,0xe8e8e8,0xffffff] }),
];
static ACTIVE: OnceLock<Theme> = OnceLock::new();
pub(crate) fn active() -> &'static Theme { ACTIVE.get_or_init(|| THEMES[0].1) }
fn path() -> io::Result<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME").filter(|p| !p.is_empty()).map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))
        .ok_or_else(|| io::Error::other("HOME not set"))?;
    Ok(base.join("quickterm/theme.conf"))
}
fn named(name: &str) -> io::Result<Theme> {
    THEMES.iter().find(|(n,_)| *n == name).map(|(_,t)| *t)
        .ok_or_else(|| io::Error::other(format!("Unknown theme: {name}")))
}
fn parse(s: &str) -> io::Result<Theme> {
    let mut t = THEMES[0].1;
    let mut seen = 0u32;
    for (i,line) in s.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') { continue; }
        let (key,value) = line.split_once('=').ok_or_else(|| io::Error::other(format!("Invalid theme line {}",i+1)))?;
        let key = key.trim(); let value = value.trim().strip_prefix('#').unwrap_or(value.trim());
        if value.len()!=6 || !value.bytes().all(|b| b.is_ascii_hexdigit()) { return Err(io::Error::other(format!("Invalid color on line {}",i+1))); }
        let rgb = u32::from_str_radix(value,16).map_err(io::Error::other)?;
        let (slot,bit) = match key {
            "foreground" => (&mut t.fg,0), "background" => (&mut t.bg,1), "cursor" => (&mut t.cursor,2),
            "selection_foreground" => (&mut t.selection_fg,3), "selection_background" => (&mut t.selection_bg,4),
            _ => { let n = key.strip_prefix("color").and_then(|v| v.parse::<usize>().ok()).filter(|n| *n<16).ok_or_else(|| io::Error::other(format!("Unknown key {key}")))?; (&mut t.ansi[n],5+n) }
        };
        if seen & (1<<bit) != 0 { return Err(io::Error::other(format!("Duplicate key {key}"))); }
        seen |= 1<<bit; *slot = rgb;
    }
    Ok(t)
}
fn serialize(t: Theme) -> String {
    let mut s = format!("foreground = #{:06x}\nbackground = #{:06x}\ncursor = #{:06x}\nselection_foreground = #{:06x}\nselection_background = #{:06x}\n", t.fg,t.bg,t.cursor,t.selection_fg,t.selection_bg);
    for (i,c) in t.ansi.iter().enumerate() { s.push_str(&format!("color{i} = #{c:06x}\n")); }
    s
}
fn read(p: &std::path::Path) -> io::Result<Theme> {
    use std::io::Read;
    let mut s=String::new(); std::fs::File::open(p)?.take(16385).read_to_string(&mut s)?;
    if s.len()>16384 { return Err(io::Error::other("Theme file too large")); } parse(&s)
}
pub(crate) fn init() -> io::Result<()> {
    let t = if let Ok(n)=std::env::var("QUICKTERM_THEME") { named(&n)? } else {
        match read(&path()?) { Ok(t)=>t, Err(e) if e.kind()==io::ErrorKind::NotFound=>THEMES[0].1, Err(e)=>return Err(e) }
    }; let _=ACTIVE.set(t); Ok(())
}
fn save(t:Theme)->io::Result<()> {
    let p=path()?; let dir=p.parent().unwrap(); std::fs::create_dir_all(dir)?;
    let mut f=tempfile::NamedTempFile::new_in(dir)?; f.write_all(serialize(t).as_bytes())?; f.persist(&p).map_err(|e| e.error)?;
    println!("Saved {}. Reopen QuickTerm to apply.",p.display()); Ok(())
}
fn rgb(c:u32)->String { format!("{};{};{}",c>>16,(c>>8)&255,c&255) }
pub(crate) fn list() { for (n,_) in THEMES { println!("{n}"); } }
pub(crate) fn pick()->io::Result<()> {
    println!("QuickTerm themes (0 = cancel)\n");
    for (i,(n,t)) in THEMES.iter().enumerate() {
        print!("{:2}. {:12} \x1b[48;2;{}m\x1b[38;2;{}m QuickTerm ",i+1,n,rgb(t.bg),rgb(t.fg));
        for c in t.ansi { print!("\x1b[48;2;{}m  ",rgb(c)); } println!("\x1b[0m");
    }
    print!("Choose theme number: "); io::stdout().flush()?; let mut s=String::new(); io::stdin().read_line(&mut s)?;
    if s.trim()=="0" || s.trim().is_empty() { return Ok(()); }
    let i=s.trim().parse::<usize>().ok().and_then(|i|i.checked_sub(1)).filter(|i|*i<THEMES.len()).ok_or_else(||io::Error::other("Invalid selection"))?; save(THEMES[i].1)
}
pub(crate) fn select(n:&str)->io::Result<()> { save(named(n)?) }
pub(crate) fn import(p:&str)->io::Result<()> { save(read(std::path::Path::new(p))?) }
pub(crate) fn show()->io::Result<()> { init()?; print!("{}",serialize(*active())); Ok(()) }
#[inline] pub(crate) fn color(c:vt100::Color,default:u32)->u32 {
    match c { vt100::Color::Default=>default,vt100::Color::Rgb(r,g,b)=>(r as u32)<<16|(g as u32)<<8|b as u32,
        vt100::Color::Idx(i) if i<16=>active().ansi[i as usize], vt100::Color::Idx(i) if i<232=>{let n=(i-16) as usize;let l=[0u32,95,135,175,215,255];l[n/36]<<16|l[n/6%6]<<8|l[n%6]},
        vt100::Color::Idx(i)=>{let g=8+(i as u32-232)*10;g*0x010101} }
}
#[cfg(test)] mod tests { use super::*; #[test] fn roundtrip(){for (_,t) in THEMES {assert_eq!(parse(&serialize(*t)).unwrap(),*t);}} #[test] fn rejects_invalid(){assert!(parse("color16=#ffffff").is_err());assert!(parse("foreground=#123").is_err());assert!(parse("color1=ffffff\ncolor1=000000").is_err());} #[test] fn truecolor(){assert_eq!(color(vt100::Color::Rgb(1,2,3),0),0x010203);assert_eq!(color(vt100::Color::Idx(231),0),0xffffff);assert_eq!(color(vt100::Color::Idx(255),0),0xeeeeee);} }
