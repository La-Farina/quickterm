# Performance methodology

The following historical results were recorded from the Turbo IX controlled comparison, in which the older Turbo VIII Full PGO executable won. They describe the development predecessor, not a newly measured result of this separated 0.1.0 package.

Environment: AArch64 Gentoo Linux, X11/i3; fixed 36-row by 133-column terminal geometry; medians of three trials per workload, using Kitty's `kitten __benchmark__` utility as a text workload generator. Rendering-enabled and parsing modes were both tested by the tuner. The table shows parsing-mode throughput in decimal MB/s.

| Workload | VIII Full PGO |
|---|---:|
| ASCII | 216.8 MB/s |
| Unicode | 236.1 MB/s |
| Multi-codepoint | 342.1 MB/s |
| CSI | 255.4 MB/s |
| Long escapes | 587.6 MB/s |

Idle PSS 3930 KiB, post-benchmark PSS 4874 KiB, peak terminal RSS 6256 KiB (6.11 MiB). These measurements exclude the shared X server. Peak memory in arbitrary graphics workloads is not bounded by the text benchmark budget. A separate earlier direct-mapped image upload experiment reached 4.61 GB/s peak for the upload stage, excluding decoding and final presentation; this is not an end-to-end KGP comparison.

## Reproduction

Build both comparison binaries with known compiler versions and record flags, profiles, fonts, terminal dimensions and scrollback capacity. Use identical input workloads, alternate execution order and take medians of multiple runs. Do not compare parser-only and rendering-enabled rates as if they were the same metric.

Inside each terminal, run the text workloads:

```sh
kitten __benchmark__ ascii unicode unique_unicode csi long_escape_codes
kitten __benchmark__ --render ascii unicode unique_unicode csi long_escape_codes
```

The benchmark utility is optional and does not form part of QuickTerm's runtime. Its KGP image workload is not supported by the native QGSP protocol, so it must not be used to claim QGSP image throughput. Test the native graphics commands separately with equivalent encoded formats, dimensions, transfer and completion semantics.

The repository also includes an independent Rust parser probe:

```sh
cargo run --locked --profile turbo --example parser_probe -- --verify
cargo run --locked --profile turbo --example parser_probe -- --bench
```

On Linux, capture process memory with `/proc/<pid>/smaps_rollup` and `/proc/<pid>/status` (`VmHWM`). Measure idle and post-workload PSS, peak RSS, CPU time, and the incremental X server memory where possible. Record whether allocator tunables, native CPU flags and PGO were enabled. The ordinary Cargo build does not inherit the predecessor's PGO profile automatically.
