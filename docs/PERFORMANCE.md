# Performance notes

Tinta runs as a Tauri 2 desktop app with a Rust backend and a CodeMirror 6 frontend.

## Checks

```sh
cargo test --release --locked
npm test
cargo check --release --locked
```

## Design choices that keep the app lean

- File reads, workspace search, Git commands and formatting run in the Rust backend; heavy
  operations are explicit commands so the webview only receives what it renders.
- Workspace search skips files over 512 KB, defaults to 3,000 files / 200 hits, and exposes
  both caps in preferences.
- Text files are capped at 8 MB, workspace symbols index at most 2,000 files under 128 KB,
  and explorer listings cap at 20,000 files / 10,000 folders.
- Coverage reports are capped at 32 MB and parsed without loading files outside the workspace.
- The built frontend is committed in `dist/`, so release builds do not need a Node toolchain
  to embed the UI.
