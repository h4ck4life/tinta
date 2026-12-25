# Performance benchmarks

Tinta benchmarks the core editor engine through Rune's headless runtime using the release
profile. The benchmark is an ignored unit test so regular test runs stay fast:

```sh
cargo test --release --locked benchmark_core_workflows -- --ignored --nocapture
```

## Environment

- **Host:** Apple M1 Pro, 32 GB memory, macOS 27.2.1 (arm64)
- **Build:** `--release --locked` (`opt-level = "s"`, thin LTO, stripped)
- **Fixture:** synthetic workspace with 260 Rust files (80 lines each, ~1.6 MB total), one
  1 MiB text file, and one 120-section Markdown document (~17 KB)
- **Date:** 2026-12-26

## Results

| Metric | Result |
| --- | ---: |
| Workspace load (`App::load`: scan tree, open initial tab, Git probe) | 54.2 ms |
| First headless frame (runtime creation + first layout/paint) | 26.9 ms |
| Open 1 MiB file (`open_file`) | 0.63 ms |
| First layout frame after opening the 1 MiB file | 7.0 ms |
| Typing latency on 1 MiB buffer (key dispatch + frame) | 3.42 ms avg / 4.47 ms p95 |
| Code editor scroll frame | 0.23 ms avg / 0.70 ms p95 |
| Markdown split scroll frame (layout + two-way sync) | 2.96 ms avg / 3.43 ms p95 |
| Workspace search (200 matching files, hit cap 200) | 12.8 ms |
| Process RSS, benchmark harness baseline | 10.3 MiB |
| Process RSS after workspace + first frame | 36.4 MiB |
| Process RSS after opening the 1 MiB file | 44.4 MiB |

The non-Git workspace load path skips redundant Git status/operation/branch subprocess probes
after the initial repository check. Before that change the same workspace load measured
277–305 ms; it is now ~54 ms. A regression test (`non_git_workspace_clears_stale_git_state_on_rebuild`)
covers clearing stale Git state when rebuilding changes in a plain folder.

## Methodology and limits

- Timings are CPU-side headless measurements. They include Rune layout/paint preparation but not
  GPU submission, Metal presentation, VSync, or native window startup.
- Process RSS is read with `ps` for the benchmark test process, so it includes the Rust test
  harness and benchmark fixture strings.
- The fixture is synthetic and local (warm page cache for repeated runs); large repositories,
  network filesystems, very long single lines, and multi-megabyte Markdown/Mermaid documents are
  not covered by these numbers.
- Only macOS arm64 is measured here. Windows builds and tests are covered by CI, but Windows
  performance has not been benchmarked.
- There are no automated performance regression thresholds yet; the ignored benchmark is meant
  for repeatable manual measurement.
