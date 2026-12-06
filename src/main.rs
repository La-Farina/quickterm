// SPDX-License-Identifier: GPL-3.0-or-later
// QGSP and QuickTerm contributors, 2026.
mod native;

fn main() {
    match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => native::run(),
        [arg] if arg == "--version" => println!("QuickTerm {}", env!("CARGO_PKG_VERSION")),
        [arg] if arg == "--help" => {
            println!("QuickTerm {} - native QGSP terminal", env!("CARGO_PKG_VERSION"));
            println!("Usage: quickterm [--help | --version]");
            println!("Default: X11, 512 scrollback lines. Set QGSP_GPU=1 and QGSP_FONT for experimental OpenGL.");
        }
        _ => { eprintln!("Unknown argument. Run quickterm --help."); std::process::exit(2); }
    }
}
