#!/usr/bin/env python3
"""Measure native real-window frame timings for Tinta using Rune's `RUNE_FRAME_LOG`.

Requires a binary built with the benchmark-only `native-perf` feature (which enables
Rune's `frame-profile` phase clocks and `--window-script` tooling in optimized builds):

    cargo build --release --features native-perf --locked
    python3 scripts/native-perf.py --bin target/release/tinta

The script opens a real window on an isolated workspace, replays a burst of typing and an
undo, and reports frame stage timings in milliseconds from the live window's frame log.
"""

import argparse
import json
import os
from pathlib import Path
import shutil
import statistics
import subprocess
import sys
import tempfile
import threading
import time


def percentile(values, p):
    if not values:
        return float("nan")
    ordered = sorted(values)
    idx = max(0, min(len(ordered) - 1, int(round((p / 100.0) * (len(ordered) - 1)))))
    return ordered[idx]


def stats(name, values_ms):
    if not values_ms:
        print(f"  {name}: no frames")
        return
    p50 = statistics.median(values_ms)
    p95 = percentile(values_ms, 95)
    print(
        f"  {name}: n={len(values_ms)} p50={p50:.2f}ms p95={p95:.2f}ms "
        f"max={max(values_ms):.2f}ms mean={statistics.mean(values_ms):.2f}ms"
    )


def window_script():
    return [
        {"t": 0.5, "focus_key": "editor", "ring": False},
        {"t": 1.0, "type": "type", "text": "The quick brown fox jumps over the lazy dog. ", "every": 0.012},
        {"t": 1.3, "type": "type", "text": "Native frame timing exercise 0123456789 abcdefghijklmnopqrstuvwxyz.", "every": 0.012},
        {"t": 2.6, "type": "key", "name": "z", "cmd": True},
        {"t": 3.0, "type": "type", "text": "Tinta native perf", "every": 0.012},
        {"t": 3.6, "type": "mark", "name": "done"},
    ]


def main():
    parser = argparse.ArgumentParser()
    default_bin = "target/release/tinta.exe" if sys.platform == "win32" else "target/release/tinta"
    parser.add_argument("--bin", default=default_bin)
    parser.add_argument("--size", default="1100x700")
    parser.add_argument("--theme", default="dark")
    parser.add_argument("--timeout", type=float, default=30.0)
    parser.add_argument("--keep", action="store_true")
    args = parser.parse_args()

    if sys.platform not in ("darwin", "win32"):
        print("native-perf: skipped (requires macOS or Windows)")
        return 0
    binary = Path(args.bin)
    if not binary.is_file():
        print(f"native-perf: binary not found: {binary} (build with --features native-perf)", file=sys.stderr)
        return 2

    base = Path(tempfile.mkdtemp(prefix="tinta-native-perf-"))
    workspace = base / "workspace"
    workspace.mkdir()
    lines = [f"line {i:04d} native frame timing baseline text for Tinta" for i in range(1, 2001)]
    (workspace / "note.txt").write_text("\n".join(lines) + "\n")
    script_path = base / "window-script.json"
    script_path.write_text(json.dumps(window_script(), indent=2))
    config = base / "state.conf"
    frame_log = base / "frames.jsonl"

    env = os.environ.copy()
    env.pop("TINTA_DEMO", None)
    env.update(
        TINTA_ROOT=str(workspace),
        TINTA_OPEN="note.txt",
        TINTA_CONFIG=str(config),
        RUNE_PERF_WARN="0",
        RUNE_FRAME_LOG=str(frame_log),
    )
    proc = subprocess.Popen(
        [str(binary), "--window-script", str(script_path), "--size", args.size, "--theme", args.theme],
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        bufsize=1,
    )
    out, err = [], []

    def drain(stream, sink):
        try:
            for line in stream:
                sink.append(line)
        except Exception:
            pass

    threads = [
        threading.Thread(target=drain, args=(proc.stdout, out), daemon=True),
        threading.Thread(target=drain, args=(proc.stderr, err), daemon=True),
    ]
    for t in threads:
        t.start()

    deadline = time.time() + args.timeout
    finished = False
    while time.time() < deadline:
        if any(("rune-script-done" in line) or ("rune-script-error" in line) for line in out):
            finished = True
            break
        if proc.poll() is not None:
            break
        time.sleep(0.05)
    time.sleep(0.4)
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
    for t in threads:
        t.join(timeout=1)

    stdout = "".join(out)
    stderr = "".join(err)
    frames = []
    if frame_log.exists():
        for line in frame_log.read_text().splitlines():
            try:
                frames.append(json.loads(line))
            except json.JSONDecodeError:
                continue

    ok = finished and "rune-script-done" in stdout and frames
    print(f"native-perf {args.size} {args.theme}: frames={len(frames)} script_done={'rune-script-done' in stdout}")
    if not ok:
        print("  FAILED: no usable native frame log or replay did not complete")
        if stdout.strip():
            print("  stdout tail:")
            print(stdout[-2000:])
        if stderr.strip():
            print("  stderr tail:")
            print(stderr[-2000:])
        if args.keep:
            print(f"  kept session: {base}")
        else:
            shutil.rmtree(base, ignore_errors=True)
        return 1

    ns_to_ms = lambda v: float(v) / 1_000_000.0
    cold, warm = frames[0], frames[1:]
    # Window-script events arrive as `wakes`; frames that handled input (typing, undo, focus)
    # carry `input` or `route` in Rune's commit reason list.
    input_frames = [
        f for f in warm if any(w in f.get("why", []) for w in ("input", "route"))
    ]

    print(f"  cold_first_frame total={ns_to_ms(cold.get('total', 0)):.2f}ms build={ns_to_ms(cold.get('build', 0)):.2f}ms present={ns_to_ms(cold.get('present', 0)):.2f}ms")
    stats("warm total", [ns_to_ms(f.get("total", 0)) for f in warm])
    stats("warm build", [ns_to_ms(f.get("build", 0)) for f in warm])
    stats("warm present", [ns_to_ms(f.get("present", 0)) for f in warm])
    stats("interactive total", [ns_to_ms(f.get("total", 0)) for f in input_frames])
    stats("interactive build", [ns_to_ms(f.get("build", 0)) for f in input_frames])
    stats("interactive present", [ns_to_ms(f.get("present", 0)) for f in input_frames])

    if args.keep:
        print(f"  frame log: {frame_log}")
        print(f"  kept session: {base}")
    else:
        shutil.rmtree(base, ignore_errors=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
