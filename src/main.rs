// SPDX-License-Identifier: GPL-3.0-or-later
// QGSP and QuickTerm contributors, 2026.
mod native;
mod theme;

fn checked(result: std::io::Result<()>) { if let Err(e) = result { eprintln!("QuickTerm theme: {e}"); std::process::exit(1); } }

fn main() {
    match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => { checked(theme::init()); native::run(); },
        [arg] if arg == "--themes" => checked(theme::pick()),
        [arg] if arg == "--list-themes" => theme::list(),
        [arg] if arg == "--show-theme" => checked(theme::show()),
        [arg, name] if arg == "--theme" => checked(theme::select(name)),
        [arg, path] if arg == "--theme-file" => checked(theme::import(path)),
        [arg] if arg == "--version" => println!("QuickTerm {}", env!("CARGO_PKG_VERSION")),
        [arg] if arg == "--help" => {
            println!("QuickTerm {} - native QGSP terminal", env!("CARGO_PKG_VERSION"));
            println!("Usage: quickterm [--help | --version | --themes | --list-themes | --theme NAME | --theme-file FILE | --show-theme]");
            println!("Default: X11, 512 scrollback lines. Set QGSP_GPU=1 and QGSP_FONT for experimental OpenGL.");
        }
        _ => { eprintln!("Unknown argument. Run quickterm --help."); std::process::exit(2); }
    }
}
