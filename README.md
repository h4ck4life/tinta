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
- **Jot**: notes that need no file, and are still there tomorrow.
- **Find**: any file, symbol or text in the folder, and replace with undo.
- **Understand code**: completion, errors, go to definition and rename, through language servers.
- **Use Git**: stage by line, commit, branch, pull, push, and resolve conflicts.
- **Review**: a whole branch or a GitHub pull request, file by file. Comment, approve and merge without leaving the editor.
- **Write Markdown**: live preview with diagrams and math, scrolling together.
- **Stay fast**: opens in about half a second, even in a folder of 30,000 files.

No AI, no telemetry, no terminal.

**Completion** shows what each suggestion is, with its description.

<img src="assets/screenshots/completion-dark.png" alt="Completion for a Rust value, listing its methods and fields beside a short description, in dark mode">

**Git changes** side by side, ready to stage piece by piece.

<img src="assets/screenshots/git-light.png" alt="A changed file, before and after, beside the lists of staged and unstaged files, in light mode">

**Pull requests** open beside your own work, which stays as it is. Comments are sent together when you finish the review.

<img src="assets/screenshots/review-dark.png" alt="A pull request with its changed files, a side by side comparison and a comment on a line, in dark mode">

Pull requests need GitHub's [`gh`](https://cli.github.com) tool, signed in with `gh auth login`.

## Shortcuts

| macOS | Windows | |
| --- | --- | --- |
| `⌘P` | `Ctrl+P` | Go to a file |
| `⌘N` | `Ctrl+N` | New note |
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
