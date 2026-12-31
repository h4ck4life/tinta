# Development

You need [Rust](https://rustup.rs), Node.js 22, and on macOS the Xcode command line tools.

## Run

```sh
npm ci
npm run build
cargo run --release -- /path/to/folder
```

`npm run build` bundles `web/` into `dist/`. Commit both: `dist/` is in the repository so that `cargo build` works offline.

For a macOS app, run `scripts/bundle-macos.sh` and open `target/bundle/Tinta.app`.

## Test

```sh
cargo test
npm test
cargo check --release
```

- `npm test` needs Chrome, Chromium, Edge, or `npx playwright install chromium`.
- The macOS app uses WebKit, so there also run `npx playwright install webkit` once, then `TINTA_E2E_BROWSER=webkit npm test`.
- `TINTA_E2E_SLOW=6 npm test` imitates a slow machine in Chromium.

See also the [performance notes](PERFORMANCE.md) and the [UI checklist](UI_AUDIT.md).

## Release

`scripts/release.sh <version>` runs the checks and pushes a tag. GitHub Actions then builds for macOS (universal) and Windows (x64 and ARM64), publishes the release, and updates Homebrew and Scoop.

The macOS app is signed and notarized when the Apple secrets listed in `.github/workflows/release.yml` are set.
