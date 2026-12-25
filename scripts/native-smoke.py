#!/usr/bin/env python3
"""Native interactive smoke test for Tinta on macOS and Windows.

Launches the real Tinta window with Rune's `--window-script` input replay and verifies:
- the window opens and receives window-script input
- editor focus, typing, save, undo, redo-by-retyping and save again
- the New File dialog validates focus and creates/opens/saves a file
- the command palette toggles the theme and persists the preference
- text-scale changes are accepted by the native runtime
- pointer clicking the status cursor opens the Go to Line dialog, which accepts input

Usage:
    cargo build
    python3 scripts/native-smoke.py [--bin target/debug/tinta[.exe]] [--keep]
"""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import threading
import time

EXPECTED_MARKS = [
    "saved-alpha",
    "saved-beta",
    "dialog-created",
    "dialog-saved",
    "theme-toggled",
    "scale-125",
    "scale-reset",
    "goto-dialog-open",
    "goto-dialog-submitted",
    "close-guard-open",
    "close-guard-saved",
    "done",
]


def window_script():
    return [
        {"t": 0.4, "focus_key": "editor", "ring": False},
        {"t": 0.8, "type": "type", "text": "alpha", "every": 0.02},
        {"t": 1.2, "type": "key", "name": "s", "cmd": True},
        {"t": 1.5, "type": "mark", "name": "saved-alpha"},
        {"t": 1.8, "type": "key", "name": "z", "cmd": True},
        {"t": 2.1, "type": "type", "text": "beta", "every": 0.02},
        {"t": 2.6, "type": "key", "name": "s", "cmd": True},
        {"t": 2.9, "type": "mark", "name": "saved-beta"},
        {"t": 3.1, "type": "key", "name": "n", "cmd": True},
        {"t": 3.4, "type": "type", "text": "dialog-note.md", "every": 0.02},
        {"t": 3.9, "type": "key", "name": "Enter"},
        {"t": 4.2, "type": "mark", "name": "dialog-created"},
        {"t": 4.4, "type": "type", "text": "# Native smoke", "every": 0.02},
        {"t": 5.0, "type": "key", "name": "s", "cmd": True},
        {"t": 5.3, "type": "mark", "name": "dialog-saved"},
        {"t": 5.6, "type": "key", "name": "p", "cmd": True, "shift": True},
        {"t": 5.9, "type": "type", "text": "Toggle light / dark theme", "every": 0.02},
        {"t": 6.8, "type": "key", "name": "Enter"},
        {"t": 7.1, "type": "mark", "name": "theme-toggled"},
        {"t": 7.4, "text_scale": 1.25},
        {"t": 7.7, "type": "mark", "name": "scale-125"},
        {"t": 8.0, "text_scale": 1.0},
        {"t": 8.3, "type": "mark", "name": "scale-reset"},
        {"t": 8.5, "type": "tap", "key": "status-cursor"},
        {"t": 8.9, "type": "mark", "name": "goto-dialog-open"},
        {"t": 9.1, "type": "type", "text": "1:99", "every": 0.02},
        {"t": 9.4, "type": "key", "name": "Enter"},
        {"t": 9.7, "type": "mark", "name": "goto-dialog-submitted"},
        {"t": 10.0, "focus_key": "editor", "ring": False},
        {"t": 10.2, "type": "type", "text": " updated", "every": 0.02},
        {"t": 10.6, "type": "key", "name": "w", "cmd": True},
        {"t": 10.9, "type": "mark", "name": "close-guard-open"},
        {"t": 11.2, "type": "key", "name": "Enter"},
        {"t": 11.6, "type": "mark", "name": "close-guard-saved"},
        {"t": 11.9, "type": "mark", "name": "done"},
    ]


def run_session(binary, size, theme, timeout, keep):
    width, height = (int(x) for x in size.split("x", 1))
    base = Path(tempfile.mkdtemp(prefix="tinta-native-smoke-"))
    workspace = base / "workspace"
    workspace.mkdir()
    note = workspace / "note.txt"
    note.write_text("start\n")
    script_path = base / "window-script.json"
    script_path.write_text(json.dumps(window_script(), indent=2))
    config = base / "state.conf"

    env = os.environ.copy()
    env.pop("TINTA_DEMO", None)
    env.update(
        TINTA_ROOT=str(workspace),
        TINTA_OPEN="note.txt",
        TINTA_CONFIG=str(config),
        RUNE_PERF_WARN="0",
    )
    cmd = [
        str(binary),
        "--window-script",
        str(script_path),
        "--size",
        size,
        "--theme",
        theme,
    ]
    proc = subprocess.Popen(
        cmd,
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

    deadline = time.time() + timeout
    finished = False
    while time.time() < deadline:
        if any(("rune-script-done" in line) or ("rune-script-error" in line) for line in out):
            finished = True
            break
        if proc.poll() is not None:
            break
        time.sleep(0.05)

    # Allow settings persistence a moment before ending the replay process.
    time.sleep(0.9)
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
    failures = []

    if not finished:
        failures.append("window script did not complete before timeout/exit")
    if "rune-script-window main" not in stdout:
        failures.append("native main window did not open")
    if "rune-script-error" in stdout:
        failures.append("window script reported an error")
    if "rune-script-done" not in stdout:
        failures.append("missing rune-script-done")
    for mark in EXPECTED_MARKS:
        if f"rune-mark {mark} " not in stdout:
            failures.append(f"missing mark {mark}")

    note_text = note.read_text() if note.exists() else None
    if note_text != "start\nbeta":
        failures.append(f"note.txt content expected 'start\\\\nbeta', got {note_text!r}")
    dialog = workspace / "dialog-note.md"
    dialog_text = dialog.read_text() if dialog.exists() else None
    if dialog_text != "# Native smoke updated":
        failures.append(f"dialog-note.md content expected '# Native smoke updated', got {dialog_text!r}")

    state_text = config.read_text() if config.exists() else ""
    if "open_file=dialog-note.md" in state_text or "active_file=note.txt" not in state_text:
        failures.append("dirty close guard should save and close dialog-note.md, leaving note.txt active")
    expected_dark = "true" if theme == "light" else "false"
    if f"dark_override={expected_dark}" not in state_text:
        failures.append(f"theme preference dark_override={expected_dark} not persisted")

    placement_line = next(
        (line for line in state_text.splitlines() if line.startswith("window_placement=")),
        None,
    )
    scale = None
    if placement_line:
        parts = placement_line.split("=", 1)[1].split(",")
        if len(parts) >= 7:
            try:
                scale = float(parts[4])
                pw = int(parts[2])
                ph = int(parts[3])
                if scale <= 0:
                    failures.append(f"invalid window scale {scale}")
                if abs(pw / scale - width) > 2 or abs(ph / scale - height) > 2:
                    failures.append(
                        f"native window size {pw}x{ph} @ {scale}x does not match requested {width}x{height}"
                    )
            except ValueError:
                failures.append(f"unparsable window placement: {placement_line}")
        else:
            failures.append(f"incomplete window placement: {placement_line}")
    else:
        failures.append("window placement not persisted")

    print(f"native smoke {size} {theme}:")
    print(f"  marks: {', '.join(EXPECTED_MARKS) if not failures else 'see failures'}")
    print(f"  window_placement: {placement_line}")
    print(f"  note.txt: {note_text!r}")
    print(f"  dialog-note.md: {dialog_text!r}")
    print(f"  theme persisted: {f'dark_override={expected_dark}' in state_text}")
    if failures:
        print("  FAILURES:")
        for f in failures:
            print(f"    - {f}")
        if stderr.strip():
            print("  stderr tail:")
            print(stderr[-2000:])
        if stdout.strip():
            print("  stdout tail:")
            print(stdout[-3000:])
    else:
        print("  PASS")

    if keep:
        print(f"  kept workspace: {base}")
    else:
        shutil.rmtree(base, ignore_errors=True)
    return not failures


def main():
    parser = argparse.ArgumentParser()
    default_bin = "target/debug/tinta.exe" if sys.platform == "win32" else "target/debug/tinta"
    parser.add_argument("--bin", default=default_bin)
    parser.add_argument("--timeout", type=float, default=25.0)
    parser.add_argument("--keep", action="store_true")
    args = parser.parse_args()

    if sys.platform not in ("darwin", "win32"):
        print("native-smoke: skipped (requires macOS or Windows)")
        return 0
    binary = Path(args.bin)
    if not binary.is_file():
        print(f"native-smoke: binary not found: {binary} (run `cargo build`)", file=sys.stderr)
        return 2

    sessions = [("900x560", "dark"), ("1100x700", "light")]
    ok = True
    for size, theme in sessions:
        ok = run_session(binary, size, theme, args.timeout, args.keep) and ok
    if ok:
        print(f"native-smoke: PASS ({len(sessions)} native window sessions)")
        return 0
    print("native-smoke: FAIL", file=sys.stderr)
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
