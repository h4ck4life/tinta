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

## Native real-window frame timings (macOS Metal)

The headless numbers above exclude GPU work. A second benchmark build enables Rune's phase clocks
(`rune/frame-profile`) and wall-clock window-script tooling only for measurement; it is not part
of the shipped build:

```sh
cargo build --release --features native-perf --locked
python3 scripts/native-perf.py --bin target/release/tinta
```

`scripts/native-perf.py` opens a real release window at `1100×700` in dark theme on an isolated
workspace containing a 2,000-line text file, focuses the editor, types two bursts of text, undoes,
types again, and parses `RUNE_FRAME_LOG` from the Metal-backed live window. Recorded on
2026-12-26 with the same Apple M1 Pro / macOS 27.2.1 host:

```text
native-perf 1100x700 dark: frames=129 script_done=True
  cold_first_frame total=9.79ms build=6.32ms present=1.37ms
  warm total: n=128 p50=3.00ms p95=4.12ms max=23.81ms mean=3.10ms
  warm build: n=128 p50=2.61ms p95=3.71ms max=5.93ms mean=2.59ms
  warm present: n=128 p50=0.02ms p95=0.03ms max=0.05ms mean=0.02ms
  interactive total: n=110 p50=3.02ms p95=4.11ms max=4.74ms mean=3.18ms
  interactive build: n=110 p50=2.64ms p95=3.71ms max=4.25ms mean=2.80ms
  interactive present: n=110 p50=0.02ms p95=0.03ms max=0.03ms mean=0.02ms
```

Interactive frames are the frames whose Rune commit reason includes `input` or `route` (scripted
typing, focus and undo). `build` covers runtime view/commit/layout/text/paint/apply, while
`total` also includes drawable acquisition, upload/encode/submit and present. The single
23.81 ms warm `total` outlier was a startup/dirty frame, not an input frame (interactive max
4.74 ms). This is still scripted input replayed by Rune in a real window, not physical keyboard
hardware or OS event-queue latency, and it measures one host and one window size.

## Methodology and limits

- Headless timings are CPU-side measurements. They include Rune layout/paint preparation but not
  GPU submission, Metal presentation, VSync, or native window startup; the native section above
  covers those stages on macOS.
- Native real-window GPU frame timings are recorded only on macOS arm64; Windows GPU/frame timings
  and native Windows startup are not benchmarked.
- Process RSS is read with `ps` for the benchmark test process, so it includes the Rust test
  harness and benchmark fixture strings.
- The fixture is synthetic and local (warm page cache for repeated runs); large repositories,
  network filesystems, very long single lines, and multi-megabyte Markdown/Mermaid documents are
  not covered by these numbers.
- Only macOS arm64 is measured here. Windows builds and tests are covered by CI, but Windows
  performance has not been benchmarked; hosted `windows-latest` also cannot create a drawable
  Rune window for native window-script runs (see `docs/UI_AUDIT.md`).
- There are no automated performance regression thresholds yet; the ignored benchmark is meant
  for repeatable manual measurement.
