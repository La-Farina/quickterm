# Third-party notices

Original QuickTerm code is licensed GPL-3.0-or-later. The QGSP library is also GPL-3.0-or-later. Third-party dependencies retain their upstream licenses and copyright notices.

## Modified vendored parser libraries

- `vendor/vt100`: vt100 0.16.2, Jesse Luehrs and contributors, MIT. Upstream: https://github.com/doy/vt100-rust. Original license: `vendor/vt100/LICENSE`.
- `vendor/vte`: vte 0.15.0, upstream authors and contributors, Apache-2.0 OR MIT. Upstream: https://github.com/alacritty/vte. Original licenses: `vendor/vte/LICENSE-APACHE` and `vendor/vte/LICENSE-MIT`.

These are modified forks used by QuickTerm, not pristine upstream releases. The modifications made during 2026-12-06 include bulk ASCII processing, Unicode width lookup, row reuse, specialized CSI/OSC processing and parser activity tracking. Original license texts, package metadata and notices are retained. The vendored files remain available under their respective upstream permissive licenses; the combined QuickTerm project is distributed under GPL-3.0-or-later.

Other registry dependencies are resolved by Cargo and are not bundled in this source repository. Review their licenses and corresponding-source obligations before distributing compiled binaries.
