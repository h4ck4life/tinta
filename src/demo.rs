//! In-memory demo workspace used for headless snapshots and `TINTA_DEMO=1` previews.

use std::path::PathBuf;

use rune::TextEdit;
use rune_kit::diff::{DiffState, FileDiff};

use crate::app::{build_tree_with_dirs, App, ChangedEntry, DocKind, Tab, ViewMode};

const README: &str = r#"# Tinta

A lean, keyboard-first text editor: **file tree**, **git working-tree diffs**, and a
**Markdown preview with native Mermaid diagrams**. Built with Rust and [Rune](https://github.com/anomalyco/rune).

> Small enough to read in one sitting. Fast enough to open with a keystroke.

## Why Tinta?

- **Keyboard first** — `⌘P` jumps to a file, `⌘⇧P` runs a command, `⌘⇧G` shows changes.
- **Native** — one GPU-rendered window, no webview, no telemetry.
- **Markdown + Mermaid** — diagram fences render natively; `.mmd` files get a Pele-style studio.
- **Working-tree diffs** — unified or split, with syntax colour and word-level highlights.

## Flow

```mermaid
flowchart LR
  A[Open folder] --> B{Choose a file}
  B -->|⌘P| C[Edit source]
  B -->|tree| D[Preview Markdown]
  C --> E[Save with ⌘S]
  D --> F[Mermaid diagram]
  E --> G[Working-tree diff]
  F --> G
```

## Sequence

```mermaid
sequenceDiagram
  participant You
  participant Editor as Tinta
  participant Git
  You->>Editor: ⌘⇧G
  Editor->>Git: git status --porcelain -z
  Git-->>Editor: changed paths
  Editor->>Git: git show HEAD:path
  Editor-->>You: unified or split diff
```

## Shortcuts

| Action | Shortcut |
| --- | --- |
| Jump to file | `⌘P` |
| Command palette | `⌘⇧P` |
| Save | `⌘S` |
| Close tab | `⌘W` |
| Toggle sidebar | `⌘B` |
| Working-tree changes | `⌘⇧G` |

## Example

```rust
fn main() {
    let style = MarkdownStyle::from_kit(kit);
    let preview = Markdown::new(&source).style(style).selectable(true).build(&kit);
    println!("rendered {} bytes", source.len());
}
```

- [x] File tree with fuzzy filter
- [x] Tabs, undo/redo, multi-caret editing
- [x] Git working-tree diff (unified + split)
- [x] Markdown preview with Mermaid
- [ ] Plugins (maybe never)
"#;

const ARCH_MMD: &str = r#"flowchart TD
  subgraph Input
    A[Keyboard] --> P[Command palette]
    T[File tree] --> O[Open tab]
    P --> O
  end
  subgraph Model
    O --> B[TextEdit buffer]
    B --> S[Saved snapshot]
    B --> M[Markdown / Mermaid]
  end
  subgraph Output
    B --> D[Diff vs HEAD]
    M --> R[Rendered preview]
    S --> G[git status]
    G --> D
  end
  D --> W[Working-tree view]
  R --> W
"#;

const GUIDE_MD: &str = r#"# Diagram studio

Open any `.mmd` or `.mermaid` file (or a Markdown tab's Mermaid fences in **Preview**).
The studio keeps the source on the left and the rendered diagram on the right, live as you type.

## Styles

Switch between **Default**, **Paper**, **Ocean**, **Forest** and **Sunset** from the header
chips, then export the current diagram as a standalone `.svg` next to the source file.

## State machine

```mermaid
stateDiagram-v2
  [*] --> Editing
  Editing --> Preview: open .mmd
  Preview --> Editing: edit source
  Editing --> Saved: ⌘S
  Saved --> Editing
  Saved --> [*]
```
"#;

const MAIN_RS: &str = r#"use std::path::PathBuf;

/// Entry point for the Tinta editor.
fn main() {
    let root = std::env::args_os().nth(1).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    let app = tinta::App::load(root);
    app.run();
}
"#;

const OLD_MAIN_RS: &str = r#"use std::path::PathBuf;

fn main() {
    let root = PathBuf::from(".");
    let app = tinta::App::load(root);
    app.run();
}
"#;

const DEMO_PY: &str = r#""""Small demo module shown with Python syntax highlighting."""
from dataclasses import dataclass
from typing import Iterable


@dataclass
class Task:
    title: str
    done: bool = False


def pending(tasks: Iterable[Task]) -> list[Task]:
    # Keep unfinished work, ordered by title.
    return sorted((t for t in tasks if not t.done), key=lambda t: t.title.lower())


if __name__ == "__main__":
    items = [Task("Write docs"), Task("Ship editor", True)]
    for n, task in enumerate(pending(items), start=1):
        print(f"{n}. {task.title!r}")
"#;

const DEMO_TS: &str = r#"import { readFile } from "node:fs/promises";

type Change = { path: string; staged: boolean };

export async function changed(paths: string[]): Promise<Change[]> {
  const ignore = await readFile(".gitignore", "utf8").catch(() => "");
  return paths.map((path, index) => ({
    path,
    staged: index % 2 === 0 && !ignore.includes(path),
  }));
}

const count = (xs: Change[]) => xs.reduce((n, c) => n + (c.staged ? 1 : 0), 0);
console.log(`${count(await changed(["src/app.ts", "README.md"]))} staged`);
"#;

/// Tiny 16x16 checker PNG embedded for the demo raster-image tab.
pub(crate) const DEMO_PNG: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 16, 0, 0, 0, 16, 8,
    6, 0, 0, 0, 31, 243, 255, 97, 0, 0, 0, 50, 73, 68, 65, 84, 120, 218, 99, 144, 80, 48, 248,
    79, 9, 102, 160, 154, 1, 22, 123, 127, 128, 177, 106, 242, 107, 20, 12, 19, 71, 151, 167,
    190, 1, 132, 52, 160, 203, 15, 71, 3, 6, 62, 22, 70, 211, 193, 0, 230, 70, 0, 218, 50, 31,
    159, 215, 16, 175, 19, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

pub(crate) const BADGE_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="240" height="160" viewBox="0 0 240 160">
  <defs>
    <linearGradient id="g" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0" stop-color="#38bdf8"/>
      <stop offset="1" stop-color="#6366f1"/>
    </linearGradient>
  </defs>
  <rect width="240" height="160" rx="20" fill="#0f172a"/>
  <circle cx="78" cy="80" r="44" fill="url(#g)"/>
  <rect x="132" y="44" width="76" height="14" rx="7" fill="#e2e8f0"/>
  <rect x="132" y="72" width="54" height="12" rx="6" fill="#94a3b8"/>
  <rect x="132" y="96" width="66" height="12" rx="6" fill="#64748b"/>
</svg>
"##;

const NEW_NOTE: &str = "# Changelog\n\n- Added the diagram studio with five colour presets.\n- Working-tree diffs now refresh when files change on disk.\n";

pub fn demo_app() -> App {
    let root = PathBuf::from("/demo/tinta");
    let files: Vec<String> = [
        "README.md",
        "Cargo.toml",
        "docs/architecture.mmd",
        "docs/guide.md",
        "assets/logo.png",
        "assets/badge.svg",
        "src/main.rs",
        "src/app.rs",
        "src/ui.rs",
        "src/theme.rs",
        "scripts/demo.py",
        "web/app.ts",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let folders: Vec<String> = ["docs/notes", "drafts", "assets"].iter().map(|s| s.to_string()).collect();
    let tree = build_tree_with_dirs(&files, &folders);
    let mut app = App::skeleton(root, files, tree);
    app.folders = folders;
    app.project_name = "workspace".to_string();
    app.branch = "main".to_string();
    app.demo = true;
    app.demo_images.insert("assets/logo.png".to_string(), DEMO_PNG.to_vec());

    let mut readme = TextEdit::new(README);
    readme.focused = false;
    app.tabs.push(Tab {
        rel: "README.md".to_string(),
        edit: readme,
        saved: README.to_string(),
        kind: DocKind::Markdown,
        view: ViewMode::Split,
        diagram_style: 0,
        mtime: None,
        disk_conflict: false,
        layout: rune_kit::CodeLayoutHandle::new(),
        scroll_line: None,
        pending_scroll: None,
        preview_scroll_y: None,
        pending_preview_restore: false,
        image_view: Default::default(),
    });
    app.tabs.push(Tab {
        rel: "docs/architecture.mmd".to_string(),
        edit: TextEdit::new(ARCH_MMD),
        saved: ARCH_MMD.to_string(),
        kind: DocKind::Mermaid,
        view: ViewMode::Split,
        diagram_style: 0,
        mtime: None,
        disk_conflict: false,
        layout: rune_kit::CodeLayoutHandle::new(),
        scroll_line: None,
        pending_scroll: None,
        preview_scroll_y: None,
        pending_preview_restore: false,
        image_view: Default::default(),
    });
    app.tabs.push(Tab {
        rel: "docs/guide.md".to_string(),
        edit: TextEdit::new(GUIDE_MD),
        saved: GUIDE_MD.to_string(),
        kind: DocKind::Markdown,
        view: ViewMode::Preview,
        diagram_style: 0,
        mtime: None,
        disk_conflict: false,
        layout: rune_kit::CodeLayoutHandle::new(),
        scroll_line: None,
        pending_scroll: None,
        preview_scroll_y: None,
        pending_preview_restore: false,
        image_view: Default::default(),
    });
    let mut main_edit = TextEdit::new(MAIN_RS);
    main_edit.set_caret(MAIN_RS.len());
    app.tabs.push(Tab {
        rel: "src/main.rs".to_string(),
        edit: main_edit,
        saved: MAIN_RS.to_string(),
        kind: DocKind::Code,
        view: ViewMode::Source,
        diagram_style: 0,
        mtime: None,
        disk_conflict: false,
        layout: rune_kit::CodeLayoutHandle::new(),
        scroll_line: None,
        pending_scroll: None,
        preview_scroll_y: None,
        pending_preview_restore: false,
        image_view: Default::default(),
    });
    app.tabs.push(Tab {
        rel: "scripts/demo.py".to_string(),
        edit: TextEdit::new(DEMO_PY),
        saved: DEMO_PY.to_string(),
        kind: DocKind::Code,
        view: ViewMode::Source,
        diagram_style: 0,
        mtime: None,
        disk_conflict: false,
        layout: rune_kit::CodeLayoutHandle::new(),
        scroll_line: None,
        pending_scroll: None,
        preview_scroll_y: None,
        pending_preview_restore: false,
        image_view: Default::default(),
    });
    app.tabs.push(Tab {
        rel: "web/app.ts".to_string(),
        edit: TextEdit::new(DEMO_TS),
        saved: DEMO_TS.to_string(),
        kind: DocKind::Code,
        view: ViewMode::Source,
        diagram_style: 0,
        mtime: None,
        disk_conflict: false,
        layout: rune_kit::CodeLayoutHandle::new(),
        scroll_line: None,
        pending_scroll: None,
        preview_scroll_y: None,
        pending_preview_restore: false,
        image_view: Default::default(),
    });
    app.active = 0;

    let main_diff = FileDiff::between(
        Some("src/main.rs".to_string()),
        Some("src/main.rs".to_string()),
        OLD_MAIN_RS,
        MAIN_RS,
    );
    let note_diff = FileDiff::between(None, Some("docs/changelog.md".to_string()), "", NEW_NOTE);
    app.staged = vec![ChangedEntry {
        rel: "src/main.rs".to_string(),
        status: 'M',
        added: main_diff.additions(),
        deleted: main_diff.deletions(),
        binary: false,
    }];
    app.unstaged = vec![ChangedEntry {
        rel: "docs/changelog.md".to_string(),
        status: 'U',
        added: note_diff.additions(),
        deleted: note_diff.deletions(),
        binary: false,
    }];
    app.branches = vec![
        crate::app::BranchInfo { name: "main".to_string(), current: true, remote: false },
        crate::app::BranchInfo { name: "feat/diagram-studio".to_string(), current: false, remote: false },
        crate::app::BranchInfo { name: "origin/main".to_string(), current: false, remote: true },
    ];
    app.history = vec![
        crate::app::CommitInfo {
            hash: "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678".into(),
            short: "a1b2c3d".into(),
            parents: vec![
                "b2c3d4e5f60718293a4b5c6d7e8f90123456789a".into(),
                "e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0c1d2e3f4".into(),
            ],
            author: "Tinta".into(),
            date: "2026-12-23".into(),
            refs: "HEAD -> main, origin/main".into(),
            subject: "Merge pull request #42 from feat/review-notes".into(),
        },
        crate::app::CommitInfo {
            hash: "b2c3d4e5f60718293a4b5c6d7e8f90123456789a".into(),
            short: "b2c3d4e".into(),
            parents: vec!["c3d4e5f60718293a4b5c6d7e8f90123456789ab2".into()],
            author: "Tinta".into(),
            date: "2026-12-22".into(),
            refs: String::new(),
            subject: "Add repo-local PR review notes and conflict triage".into(),
        },
        crate::app::CommitInfo {
            hash: "e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0c1d2e3f4".into(),
            short: "e5f6a7b".into(),
            parents: vec!["c3d4e5f60718293a4b5c6d7e8f90123456789ab2".into()],
            author: "Maya".into(),
            date: "2026-12-22".into(),
            refs: "feat/review-notes".into(),
            subject: "Polish conflict triage and review copy".into(),
        },
        crate::app::CommitInfo {
            hash: "c3d4e5f60718293a4b5c6d7e8f90123456789ab2".into(),
            short: "c3d4e5f".into(),
            parents: vec!["f6a7b8c9d0e1f2a3b4c5d6e7f8a90123456789abc".into()],
            author: "Tinta".into(),
            date: "2026-12-21".into(),
            refs: "tag: v0.1.0".into(),
            subject: "Polish markdown preview and diagram studio".into(),
        },
        crate::app::CommitInfo {
            hash: "f6a7b8c9d0e1f2a3b4c5d6e7f8a90123456789abc".into(),
            short: "f6a7b8c".into(),
            parents: Vec::new(),
            author: "Tinta".into(),
            date: "2026-12-20".into(),
            refs: String::new(),
            subject: "Initial commit".into(),
        },
    ];
    app.demo_history = app.history.clone();
    app.is_git = true;
    app.diff = DiffState::new(vec![main_diff.clone(), note_diff.clone()]);
    app.diff_all = vec![main_diff.clone(), note_diff.clone()];
    app.diff_staged = vec![main_diff];
    app.diff_unstaged = vec![note_diff];
    app.recompute_all_folds();
    app
}
