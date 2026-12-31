# Tinta

A fast, quiet text editor for code and Markdown, for macOS and Windows.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/dark.png">
  <img src="assets/screenshots/light.png" alt="Tinta with a Markdown file beside its preview">
</picture>

## Install

**macOS**

```sh
brew tap h4ck4life/tinta
brew trust h4ck4life/tinta
brew install --cask tinta
```

**Windows**

```powershell
scoop bucket add tinta https://github.com/h4ck4life/scoop-tinta
scoop install tinta/tinta-editor
```

Or download it from the [releases page](https://github.com/h4ck4life/tinta/releases).

## What it does

- **Edit**: tabs, split view, multiple cursors, and drafts that survive a crash.
- **Find**: any file, symbol or text in the folder, and replace with undo.
- **Understand code**: completion, errors, go to definition and rename, through language servers.
- **Use Git**: stage by line, commit, branch, pull, push, and resolve conflicts.
- **Write Markdown**: live preview with diagrams and math, scrolling together.
- **Stay fast**: opens in about half a second, even in a folder of 30,000 files.

No AI, no telemetry, no terminal.

**Completion** shows what each suggestion is, with its description.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/completion-dark.png">
  <img src="assets/screenshots/completion-light.png" alt="Completion for a Rust value, listing its methods and fields beside a short description">
</picture>

**Git changes** side by side, ready to stage piece by piece.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/git-dark.png">
  <img src="assets/screenshots/git-light.png" alt="A changed file, before and after, beside the lists of staged and unstaged files">
</picture>

## Shortcuts

| macOS | Windows | |
| --- | --- | --- |
| `⌘P` | `Ctrl+P` | Go to a file |
| `⇧⌘P` | `Ctrl+Shift+P` | All commands |
| `⇧⌘F` | `Ctrl+Shift+F` | Search in the folder |
| `⌃Tab` | `Ctrl+Tab` | Last used file |
| `F12` | `F12` | Go to definition |
| `⌘,` | `Ctrl+,` | Settings |

## More

- [Reference](docs/REFERENCE.md): every feature, shortcut, setting and limit
- [Development](docs/DEVELOPMENT.md): build, test and release

## License

[MIT](LICENSE). The Geist fonts are under the [SIL Open Font License](licenses/Geist-OFL.txt).
