# QuickTerm

**Version 0.1.1 · Experimental · Rust · GPL-3.0-or-later**

QuickTerm is a lightweight terminal emulator for Linux/X11 with built-in [QGSP](https://github.com/La-Farina/qgsp) graphics. Its reference implementation comes from the Turbo VIII Full optimization work, with streaming GIF support.

## Features

- Native shell PTY, ANSI/VT parsing, 256-color and true-color text state, and scrollback.
- Direct X11/XRender text and graphics rendering without loading OpenGL in the default path.
- MIT-SHM shared pixmaps, ARM64 NEON pixel conversion, bounded image resources and reusable graphics buffers.
- Inline PNG, JPEG and animated GIF display with native QGSP control.
- Left-drag text selection and Ctrl+Shift+C / Ctrl+Shift+V clipboard operations.
- Event-driven rendering, adaptive text damage handling and no periodic idle redraw loop.

The parser and PTY implementation use modified `vt100` and `vte` dependencies. They are included with their original licenses. QuickTerm uses the QGSP library at a pinned Git commit; the CLI is a separate executable.

## Build and install

Prerequisites: Linux with an X11 server (or XWayland), the XRender extension, a core X11 font such as `fixed`, and a current Rust toolchain supporting edition 2024. The tested development platform is AArch64 Gentoo Linux, Rust 1.98.1. MIT-SHM is optional and ordinary X11 image upload is the fallback. Other Linux setups and architectures still require testing.

Install [QGSP](https://github.com/La-Farina/qgsp) first, then:

```sh
git clone https://github.com/La-Farina/quickterm.git
cd quickterm
cargo test --locked --all-features
cargo install --locked --path . --profile turbo
```

Ensure `$HOME/.cargo/bin` is on PATH. Launch:

```sh
quickterm
```

The default renderer is X11. The shell automatically receives the private `QGSP_SOCKET`. From inside QuickTerm:

```sh
qgsp --caps
qgsp --image picture.png
qgsp --gif animation.gif --loop
```

## Low-memory settings

The default scrollback is 512 lines; override with `QGSP_SCROLLBACK`. On glibc-based Linux, the following launch configuration reproduces the allocator tuning used during development:

```sh
GLIBC_TUNABLES=glibc.malloc.hugetlb=0:glibc.malloc.mmap_threshold=131072:glibc.malloc.trim_threshold=131072 quickterm
```

For the experimental OpenGL renderer instead, set `QGSP_GPU=1` and `QGSP_FONT` to a monospace font file. The OpenGL path is not the low-memory benchmark configuration.

## Themes

Run `quickterm --themes` for the interactive palette picker, or use:

```sh
quickterm --list-themes
quickterm --theme forest
quickterm --show-theme
quickterm --theme-file my-theme.conf
```

Six built-in themes are included: quickterm, forest, midnight, amber, paper and mono. Custom themes can set foreground, background, cursor, selection colors and all 16 ANSI colors. The configuration is saved to `$XDG_CONFIG_HOME/quickterm/theme.conf` (default: `~/.config/quickterm/theme.conf`). Open a new QuickTerm window to apply a saved theme; live switching is not supported yet.

## Terminal compatibility

QuickTerm accepts both CUP (`CSI H`) and HVP (`CSI f`) cursor positioning and ANSI cursor save/restore (`CSI s/u`). These changes address repeated and misplaced output in full-screen TUIs such as btop. The X11 renderer prefers a Unicode-encoded core font when available. Full mouse reporting and complex Unicode shaping remain limitations.

## Performance

See [benchmark methodology and development measurements](docs/BENCHMARKS.md). Historical measurements were collected on AArch64 Gentoo with i3/X11 using Turbo VIII Full PGO. They are not measurements of this newly split release build. Active graphics, decoder scratch allocations, and the shared X server can exceed the 10 MiB text-workload memory target.

## Limitations

QuickTerm is an early terminal emulator, not a complete xterm replacement. The core X11 text renderer has basic font and Unicode rendering; complex shaping, full keyboard/input-method compatibility, native Wayland, Windows and macOS support are not promised. The OpenGL fallback and optional legacy host are experimental. Local graphics uploads are not a standalone benchmark of another terminal graphics protocol.

## License

Original QuickTerm code is licensed under the GNU General Public License, version 3 or (at your option) any later version. See [LICENSE](LICENSE) and [third-party notices](THIRD_PARTY_NOTICES.md) for the modified parser dependencies. There is no warranty.
