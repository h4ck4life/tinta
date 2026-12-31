//! Git integration commands. All operations shell out to the user's `git` binary.

use std::path::Path;
use std::process::{Command, Stdio};

use serde::Serialize;

use crate::commands::fs::is_git_repo;
use crate::conflict;
use crate::paths;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitFailure {
    pub message: String,
    pub stderr: String,
    pub guidance: String,
    pub recovery: Vec<String>,
    /// The user stopped it, so there is nothing to explain.
    pub cancelled: bool,
}

impl GitFailure {
    /// Replaces the general advice with advice for the case at hand.
    pub(super) fn explain(&mut self, guidance: impl Into<String>, recovery: &[&str]) {
        self.guidance = guidance.into();
        self.recovery = recovery.iter().map(|r| r.to_string()).collect();
    }

    pub(super) fn from_output(context: &str, out: &std::process::Output) -> Self {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let raw = if stderr.is_empty() { stdout.clone() } else { stderr.clone() };
        let (guidance, recovery) = classify_git_failure(&raw, context);
        let message = if raw.is_empty() {
            format!("{context} failed with status {}", out.status)
        } else {
            // The line that says what went wrong, which is rarely the first one when a server is involved.
            let telling = raw.lines().find(|l| ["fatal: ", "error: ", "ERROR: "].iter().any(|p| l.starts_with(p)));
            format!("{context}: {}", telling.or(raw.lines().next()).unwrap_or(&raw))
        };
        GitFailure { message, stderr: if stderr.is_empty() { stdout } else { stderr }, guidance, recovery, cancelled: false }
    }
}

pub fn classify_git_failure(raw: &str, context: &str) -> (String, Vec<String>) {
    let lower = raw.to_lowercase();
    // A push merges nothing, but what the server prints may mention conflicts.
    let mentions_conflict = !context.starts_with("Push") && (lower.contains("conflict")
        || lower.contains("could not apply")
        || lower.contains("needs merge")
        || lower.contains("unmerged paths")
        || lower.contains("you have not concluded your merge"));
    if mentions_conflict {
        return (
            "Resolve the conflicts in the editor, stage the resolved files, then continue the operation.".into(),
            vec!["continue".into(), "abort".into(), "open-conflicts".into()],
        );
    }
    if lower.contains("not possible to fast-forward")
        || lower.contains("divergent branches")
        || lower.contains("need to specify how to reconcile")
    {
        return (
            "You and the server both have new commits, so the branches diverged. Rebase puts your commits after theirs; merge joins the two.".into(),
            vec!["pull-rebase".into(), "pull-merge".into()],
        );
    }
    if lower.contains("fetch first") || lower.contains("non-fast-forward") || lower.contains("updates were rejected") {
        return (
            "The server has commits you do not have yet. Pull them, then your commits can be pushed.".into(),
            vec!["pull-rebase-push".into(), "pull-merge-push".into()],
        );
    }
    if lower.contains("remote host identification has changed") {
        return (
            "This server's SSH key is not the one it had before. Someone may be intercepting the connection. Check the new key with whoever runs the server before you accept it in a terminal.".into(),
            Vec::new(),
        );
    }
    if lower.contains("host key verification failed") {
        return (
            "This computer does not know the server's SSH key yet. Connect to it once with ssh in a terminal, check the key and accept it, then retry.".into(),
            vec!["retry".into()],
        );
    }
    if [
        "could not resolve host", "connection refused", "connection timed out", "operation timed out", "network is unreachable",
        "failed to connect", "couldn't connect", "no route to host", "connection reset",
    ]
    .iter()
    .any(|sign| lower.contains(sign))
    {
        return ("The server could not be reached. Check your internet connection, VPN or the remote's address.".into(), vec!["retry".into()]);
    }
    if lower.contains("protected branch") || lower.contains("hook declined") {
        return (
            "The server does not accept this push. The branch may be protected: push to a new branch instead, or see the details.".into(),
            vec!["new-branch".into()],
        );
    }
    if lower.contains("no such ref was fetched") {
        return (
            "The branch no longer exists on the server, so there is nothing to pull. Publish it to create it again.".into(),
            vec!["publish".into()],
        );
    }
    if lower.contains("authentication failed")
        || lower.contains("permission denied")
        || lower.contains("could not read username")
        || lower.contains("could not read password")
        || lower.contains("terminal prompts disabled")
    {
        return (
            "The server did not accept your sign-in, so Git could not authenticate. Check your password, token or SSH key, and the address of the remote.".into(),
            vec!["retry".into()],
        );
    }
    if lower.contains("please commit your changes")
        || lower.contains("would be overwritten")
        || lower.contains("your local changes")
        || lower.contains("cannot pull with rebase")
    {
        return (
            "This would overwrite changes you have not committed. Commit or stash them first.".into(),
            vec!["stash".into(), "commit".into(), "retry".into()],
        );
    }
    if lower.contains("no configured push option validation") || lower.contains("push option") {
        return (
            "The server does not support the push options in Settings. Remove them, then try again.".into(),
            vec!["retry".into()],
        );
    }
    if lower.contains("repository not found") || lower.contains("does not appear to be a git repository") {
        return ("There is no repository at the remote's address, or you do not have access to it.".into(), vec!["retry".into()]);
    }
    let known = [
        (&["not a valid branch name", "not a valid ref"][..], "This name is not allowed for a branch. Use letters, numbers, dashes and slashes, without spaces."),
        (&["a branch named"][..], "There is already a branch with this name. Choose another one."),
        (&["please tell me who you are", "empty ident name", "unable to auto-detect email"][..], "Git does not know who you are yet. In a terminal, set your name and email with git config --global user.name and user.email."),
        (&["index.lock", "another git process"][..], "Another Git program is using this repository. Wait until it is done, then try again. If none is running, delete the lock file named in the details."),
        (&["dubious ownership"][..], "This folder belongs to another user, so Git does not trust it. The details say how to allow it."),
        (&["nothing to commit", "no changes added to commit", "nothing added to commit"][..], "There is nothing to commit. Stage some changes first."),
        (&["the previous cherry-pick is now empty"][..], "These changes are already on this branch. Skip this commit to go on."),
        (&["checked out at", "used by worktree"][..], "This branch is in use, here or in another copy of the repository. Switch to another branch there first."),
        (&["is a merge but no -m option"][..], "This is a merge commit, which Tinta cannot apply or revert on its own."),
        (&["unknown revision", "bad revision", "did not match any file(s) known to git", "ambiguous argument", "not something we can merge", "invalid upstream"][..], "Git cannot find this branch or commit. It may have been renamed or deleted."),
        (&["no space left on device"][..], "The disk is full. Free some space, then try again."),
        (&["could not run git"][..], "Git could not be started. Check that it is installed, then restart Tinta."),
        (&["gpg failed to sign", "failed to write commit object"][..], "The commit could not be signed. Check your signing key, or turn signing off in Git's settings."),
    ];
    let guidance = known.iter().find(|(signs, _)| signs.iter().any(|sign| lower.contains(sign))).map_or("", |(_, text)| text);
    (guidance.into(), Vec::new())
}

#[derive(Clone, Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct GitChange {
    pub rel: String,
    pub old_rel: Option<String>,
    pub status: String,
    pub staged: bool,
    pub unstaged: bool,
    pub conflicted: bool,
}

#[derive(Clone, Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct GitBranch {
    pub name: String,
    pub current: bool,
    pub short_hash: String,
    pub subject: String,
    #[serde(skip)]
    pub upstream: String,
    #[serde(skip)]
    pub upstream_gone: bool,
}

#[derive(Clone, Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct GitStatus {
    pub is_repo: bool,
    pub branch: String,
    pub detached: bool,
    pub ahead: u32,
    pub behind: u32,
    /// Such as `origin/main`; empty for a branch that is only on this computer.
    pub upstream: String,
    pub upstream_gone: bool,
    pub has_remote: bool,
    /// When the last fetch or pull was, in milliseconds since 1970.
    pub last_fetch: Option<u64>,
    pub changes: Vec<GitChange>,
    pub staged: Vec<GitChange>,
    pub unstaged: Vec<GitChange>,
    pub conflicts: Vec<GitChange>,
    pub operation: String,
    pub branches: Vec<GitBranch>,
    pub rebase_todo: Vec<String>,
    pub root: String,
}

#[derive(Clone, Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct GitCommit {
    pub hash: String,
    pub short: String,
    pub author: String,
    pub email: String,
    pub date: String,
    pub subject: String,
    pub parents: Vec<String>,
    pub refs: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHistory {
    pub commits: Vec<GitCommit>,
    pub has_more: bool,
    pub query: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitCommitDetail {
    pub commit: GitCommit,
    /// The message below its first line.
    pub body: String,
    pub patch: String,
    pub files: Vec<GitChange>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlameLine {
    pub line: usize,
    pub hash: String,
    pub short: String,
    pub author: String,
    pub date: String,
    pub summary: String,
    pub code: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitActionResult {
    pub ok: bool,
    pub output: String,
}

/// A git invocation that can never stop to ask for input: there is no terminal to answer in.
pub(super) fn git_command(root: &Path) -> Command {
    let mut command = crate::proc::command("git");
    command.arg("-C").arg(root).args(["-c", "credential.interactive=false", "-c", "core.quotePath=false"]);
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_PREFIX",
    ] {
        command.env_remove(key);
    }
    command
        // File names are names, not patterns: `[id].tsx` must not also mean `i.tsx`.
        .env("GIT_LITERAL_PATHSPECS", "1")
        // Failures are recognized by their English text.
        .env("LANGUAGE", "en")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .env("GIT_EDITOR", "true")
        .env("GIT_SEQUENCE_EDITOR", "true")
        .stdin(Stdio::null());
    command
}

fn run_git(root: &Path, args: &[&str]) -> std::process::Output {
    if !crate::trust::is_trusted(root) {
        return could_not_run("this folder is not trusted");
    }
    let mut command = git_command(root);
    // Stash names no files here, and passes a pattern of its own to the commands it runs: read
    // literally, new files would stay behind.
    if args.first() == Some(&"stash") {
        command.env_remove("GIT_LITERAL_PATHSPECS");
    }
    command.args(args).output().unwrap_or_else(could_not_run)
}

pub(super) fn could_not_run(error: impl std::fmt::Display) -> std::process::Output {
    #[cfg(unix)]
    use std::os::unix::process::ExitStatusExt;
    #[cfg(windows)]
    use std::os::windows::process::ExitStatusExt;
    std::process::Output {
        status: std::process::ExitStatus::from_raw(1),
        stdout: Vec::new(),
        stderr: format!("Could not run git: {error}").into_bytes(),
    }
}

fn failure(message: impl Into<String>, guidance: &str) -> GitFailure {
    let message = message.into();
    GitFailure { stderr: message.clone(), message, guidance: guidance.into(), recovery: Vec::new(), cancelled: false }
}

/// The open folder's path inside its repository, `""` at the top or `"sub/dir/"` below it.
pub(super) fn repo_prefix(root: &Path) -> String {
    git_stdout(root, &["rev-parse", "--show-prefix"]).unwrap_or_default().trim_end_matches(['\n', '\r']).to_string()
}

/// Rewrites a repository-relative path so it is relative to the open folder.
fn relative_to_prefix(path: &str, prefix: &str) -> String {
    if prefix.is_empty() {
        return path.to_string();
    }
    let mut base = prefix;
    let mut up = String::new();
    loop {
        if let Some(rest) = path.strip_prefix(base) {
            return up + rest;
        }
        up.push_str("../");
        base = match base.trim_end_matches('/').rfind('/') {
            Some(cut) => &base[..=cut],
            None => "",
        };
    }
}

/// This checkout's own git directory, which is not `<root>/.git` in worktrees and submodules.
fn git_dir(root: &Path) -> std::path::PathBuf {
    git_stdout(root, &["rev-parse", "--absolute-git-dir"])
        .map(|out| std::path::PathBuf::from(out.trim_end_matches(['\n', '\r'])))
        .unwrap_or_else(|| root.join(".git"))
}

const DIFF: [&str; 6] = ["diff", "--no-color", "--no-ext-diff", "--no-textconv", "--src-prefix=a/", "--dst-prefix=b/"];

pub(super) fn git_stdout(root: &Path, args: &[&str]) -> Option<String> {
    let out = run_git(root, args);
    if out.status.success() {
        Some(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        None
    }
}

pub(super) fn action_result(root: &str, args: &[&str], context: &str) -> Result<GitActionResult, GitFailure> {
    let root_path = paths::canonicalize(root);
    let out = run_git(&root_path, args);
    if out.status.success() {
        Ok(GitActionResult {
            ok: true,
            output: String::from_utf8_lossy(&out.stdout).trim().to_string(),
        })
    } else {
        Err(GitFailure::from_output(context, &out))
    }
}

pub(super) fn parse_status(root: &Path) -> (String, bool, u32, u32, Vec<GitChange>) {
    let out = run_git(
        root,
        &["--no-optional-locks", "status", "--porcelain=v1", "-b", "-z", "--untracked-files=all"],
    );
    if !out.status.success() {
        return (String::new(), false, 0, 0, Vec::new());
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let mut parts = raw.split('\0');
    let mut branch = String::new();
    let mut detached = false;
    let mut ahead = 0u32;
    let mut behind = 0u32;
    let mut changes: Vec<GitChange> = Vec::new();
    let mut first = true;
    let prefix = repo_prefix(root);
    while let Some(item) = parts.next() {
        if item.is_empty() {
            continue;
        }
        if first && item.starts_with("## ") {
            first = false;
            let header = &item[3..];
            if header.starts_with("HEAD (no branch)") {
                detached = true;
            } else if let Some(unborn) = header.strip_prefix("No commits yet on ") {
                branch = unborn.split("...").next().unwrap_or(unborn).to_string();
            } else if let Some((left, right)) = header.split_once("...") {
                branch = left.to_string();
                if let Some(rest) = right.split_once(' ') {
                    for token in rest.1.split([' ', ',']) {
                        if let Some(n) = token.strip_prefix("ahead") {
                            ahead = n.trim().parse().unwrap_or(0);
                        }
                        if let Some(n) = token.strip_prefix("behind") {
                            behind = n.trim().parse().unwrap_or(0);
                        }
                    }
                }
            } else {
                branch = header.split(' ').next().unwrap_or(header).to_string();
            }
            // ahead/behind may appear as [ahead 1, behind 2]
            if let Some(start) = header.find('[') {
                if let Some(end) = header[start..].find(']') {
                    let inside = &header[start + 1..start + end];
                    for part in inside.split(',') {
                        let part = part.trim();
                        if let Some(n) = part.strip_prefix("ahead ") {
                            ahead = n.parse().unwrap_or(ahead);
                        }
                        if let Some(n) = part.strip_prefix("behind ") {
                            behind = n.parse().unwrap_or(behind);
                        }
                    }
                }
            }
            continue;
        }
        first = false;
        if item.len() < 3 {
            continue;
        }
        let xy = &item[..2];
        let rel = relative_to_prefix(&item[3..], &prefix);
        let mut old_rel = None;
        let mut change_rel = rel.clone();
        if xy.starts_with('R') || xy.starts_with('C') {
            if let Some(old) = parts.next() {
                old_rel = Some(relative_to_prefix(old, &prefix));
                // In porcelain -z, the order is "XY new\0old\0": item holds new, next holds old.
            }
        } else if xy.ends_with('R') || xy.ends_with('C') {
            if let Some(new_rel) = parts.next() {
                change_rel = relative_to_prefix(new_rel, &prefix);
                old_rel = Some(rel.clone());
            } else {
                old_rel = Some(rel.clone());
            }
        }
        let x = xy.chars().next().unwrap_or(' ');
        let y = xy.chars().nth(1).unwrap_or(' ');
        let conflicted = matches!(xy, "DD" | "AU" | "UD" | "UA" | "DU" | "AA" | "UU");
        let staged = x != ' ' && x != '?' && x != '!';
        let unstaged = y != ' ' && y != '!';
        changes.push(GitChange {
            rel: change_rel,
            old_rel,
            status: xy.trim().to_string(),
            staged,
            unstaged,
            conflicted,
        });
    }
    (branch, detached, ahead, behind, changes)
}

fn list_branches(root: &Path) -> Vec<GitBranch> {
    let mut branches = Vec::new();
    if let Some(out) = git_stdout(root, &["branch", "--format=%(refname:short)%09%(HEAD)%09%(objectname:short)%09%(upstream:short)%09%(upstream:track)%09%(subject)"]) {
        for line in out.lines() {
            let parts: Vec<&str> = line.splitn(6, '\t').collect();
            if parts.len() < 6 {
                continue;
            }
            branches.push(GitBranch {
                name: parts[0].to_string(),
                current: parts[1].trim() == "*",
                short_hash: parts[2].to_string(),
                upstream: parts[3].to_string(),
                upstream_gone: parts[4].contains("gone"),
                subject: parts[5].to_string(),
            });
        }
    }
    branches
}

fn detect_operation(git_dir: &Path) -> (String, Vec<String>) {
    let mut operation = String::new();
    if git_dir.join("rebase-merge").is_dir() || git_dir.join("rebase-apply").is_dir() {
        let dir = if git_dir.join("rebase-merge").is_dir() { "rebase-merge" } else { "rebase-apply" };
        operation = if git_dir.join(dir).join("interactive").exists() {
            "rebase-interactive"
        } else {
            "rebase"
        }
        .into();
    } else if git_dir.join("MERGE_HEAD").exists() {
        operation = "merge".into();
    } else if git_dir.join("CHERRY_PICK_HEAD").exists() {
        operation = "cherry-pick".into();
    } else if git_dir.join("REVERT_HEAD").exists() {
        operation = "revert".into();
    }
    let mut todo = Vec::new();
    if operation.starts_with("rebase") {
        let todo_path = if git_dir.join("rebase-merge/git-rebase-todo").exists() {
            git_dir.join("rebase-merge/git-rebase-todo")
        } else {
            git_dir.join("rebase-apply/git-rebase-todo")
        };
        if let Ok(text) = std::fs::read_to_string(todo_path) {
            todo = text.lines().map(|s| s.to_string()).collect();
        }
    }
    (operation, todo)
}

#[tauri::command(async)]
pub fn git_status(root: String) -> GitStatus {
    let root_path = paths::canonicalize(&root);
    let mut status = GitStatus { root: root_path.to_string_lossy().into_owned(), ..Default::default() };
    if !is_git_repo(&root_path) {
        return status;
    }
    status.is_repo = true;
    let (branch, detached, ahead, behind, changes) = parse_status(&root_path);
    status.branch = branch;
    status.detached = detached;
    status.ahead = ahead;
    status.behind = behind;
    status.branches = list_branches(&root_path);
    if let Some(current) = status.branches.iter().find(|b| b.current && !detached) {
        status.upstream = current.upstream.clone();
        status.upstream_gone = current.upstream_gone;
    }
    status.has_remote =
        !status.upstream.is_empty() || git_stdout(&root_path, &["remote"]).is_some_and(|out| !out.trim().is_empty());
    for change in &changes {
        if change.conflicted {
            status.conflicts.push(change.clone());
        } else {
            if change.staged {
                status.staged.push(change.clone());
            }
            if change.unstaged {
                status.unstaged.push(change.clone());
            }
        }
    }
    let git_dir = git_dir(&root_path);
    let fetched = std::fs::metadata(git_dir.join("FETCH_HEAD")).and_then(|m| m.modified()).ok();
    status.last_fetch = fetched.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64);
    let (operation, todo) = detect_operation(&git_dir);
    status.operation = operation;
    status.rebase_todo = todo;
    status.changes = changes;
    status
}

#[tauri::command(async)]
pub fn git_diff(root: String, rel: String, staged: bool) -> Result<String, GitFailure> {
    let root_path = paths::canonicalize(&root);
    let rel_norm = rel.replace('\\', "/");
    let mut args = DIFF.to_vec();
    if staged {
        args.push("--cached");
    }
    args.extend(["--", &rel_norm]);
    let out = run_git(&root_path, &args);
    if !out.status.success() {
        return Err(GitFailure::from_output("Diff failed", &out));
    }
    let mut patch = String::from_utf8_lossy(&out.stdout).into_owned();
    if patch.trim().is_empty() && !staged {
        // Untracked file: synthesize a unified diff against /dev/null.
        let path = root_path.join(&rel_norm);
        if path.is_file() {
            if let Ok(text) = std::fs::read_to_string(&path).map(|t| if t.contains('\0') { String::new() } else { t }) {
                let lines: Vec<&str> = text.lines().collect();
                patch.push_str(&format!("diff --git a/{rel_norm} b/{rel_norm}\nnew file mode 100644\n--- /dev/null\n+++ b/{rel_norm}\n@@ -0,0 +1,{} @@\n", lines.len()));
                for line in lines {
                    patch.push('+');
                    patch.push_str(line);
                    patch.push('\n');
                }
            }
        }
    }
    Ok(patch)
}

#[tauri::command(async)]
pub fn git_stage(root: String, rels: Vec<String>) -> Result<GitActionResult, GitFailure> {
    let mut args = vec!["add", "--"];
    let normalized: Vec<String> = rels.iter().map(|r| r.replace('\\', "/")).collect();
    for rel in &normalized {
        args.push(rel);
    }
    action_result(&root, &args, "Stage failed")
}

/// Adds the old name of any staged rename, so both halves move together.
fn with_rename_sources(root: &Path, rels: &[String]) -> Vec<String> {
    let mut out: Vec<String> = rels.iter().map(|r| r.replace('\\', "/")).collect();
    for change in parse_status(root).4 {
        if let Some(old) = change.old_rel {
            if change.staged && change.status.starts_with('R') && out.contains(&change.rel) && !out.contains(&old) {
                out.push(old);
            }
        }
    }
    out
}

#[tauri::command(async)]
pub fn git_unstage(root: String, rels: Vec<String>) -> Result<GitActionResult, GitFailure> {
    let root_path = paths::canonicalize(&root);
    let normalized = with_rename_sources(&root_path, &rels);
    let unborn = git_stdout(&root_path, &["rev-parse", "--verify", "-q", "HEAD"]).is_none();
    // Unborn HEAD has nothing to restore from.
    let mut args = if unborn { vec!["rm", "--cached", "-r", "-q", "--"] } else { vec!["restore", "--staged", "--"] };
    args.extend(normalized.iter().map(String::as_str));
    action_result(&root, &args, "Unstage failed")
}

/// Drops the unstaged changes to a file. Untracked files go to the system trash instead.
#[tauri::command(async)]
pub fn git_discard(root: String, rel: String) -> Result<GitActionResult, GitFailure> {
    let rel_norm = rel.replace('\\', "/");
    let root_path = paths::canonicalize(&root);
    if git_stdout(&root_path, &["ls-files", "--error-unmatch", "--", &rel_norm]).is_none() {
        let path = root_path.join(&rel_norm);
        if !path.exists() {
            return Err(failure(format!("{rel_norm} does not exist"), ""));
        }
        crate::trash::move_to_trash(&path).map_err(|e| failure(format!("Discard failed: {e}"), ""))?;
        return Ok(GitActionResult { ok: true, output: String::new() });
    }
    action_result(&root, &["restore", "--worktree", "--", &rel_norm], "Discard failed")
}

/// Drops every unstaged change, moving untracked files to the trash. Conflicts are left alone.
#[tauri::command(async)]
pub fn git_discard_all(root: String) -> Result<GitActionResult, GitFailure> {
    let root_path = paths::canonicalize(&root);
    let (tracked, untracked): (Vec<_>, Vec<_>) = parse_status(&root_path)
        .4
        .into_iter()
        .filter(|c| c.unstaged && !c.conflicted)
        .partition(|c| c.status != "??");
    for chunk in tracked.chunks(200) {
        let mut args = vec!["restore", "--worktree", "--"];
        args.extend(chunk.iter().map(|c| c.rel.as_str()));
        action_result(&root, &args, "Discard failed")?;
    }
    for change in untracked {
        crate::trash::move_to_trash(&root_path.join(&change.rel))
            .map_err(|e| failure(format!("Could not discard {}: {e}", change.rel), ""))?;
    }
    Ok(GitActionResult { ok: true, output: String::new() })
}

/// Builds a patch holding only the chosen lines (indexes into `patch`'s lines). With `reverse` the
/// patch will be un-applied, so lines left out must match the new side rather than the old one.
fn select_patch_lines(patch: &str, chosen: &std::collections::HashSet<usize>, reverse: bool) -> Option<String> {
    let lines: Vec<&str> = patch.split_inclusive('\n').collect();
    let first = lines.iter().position(|l| l.starts_with("@@ "))?;
    // Part of a new or deleted file is an ordinary edit of a file that exists on both sides.
    let all_chosen = lines[first..]
        .iter()
        .enumerate()
        .all(|(i, l)| !l.starts_with(['+', '-']) || chosen.contains(&(first + i)));
    let mut out = String::new();
    for line in &lines[..first] {
        if !all_chosen && (line.starts_with("new file mode") || line.starts_with("deleted file mode")) {
            continue;
        }
        let name = |prefix: &str| {
            let other = lines[..first].iter().find(|l| l.starts_with(prefix) && !l.contains("/dev/null"))?;
            Some(other[prefix.len()..].to_string())
        };
        match line.trim_end() {
            "--- /dev/null" if !all_chosen => out.push_str(&format!("--- {}", name("+++ ")?.replacen("b/", "a/", 1))),
            "+++ /dev/null" if !all_chosen => out.push_str(&format!("+++ {}", name("--- ")?.replacen("a/", "b/", 1))),
            _ if !all_chosen && line.starts_with("index ") => {}
            _ => out.push_str(line),
        }
    }
    let (keep_unchosen, drop_unchosen) = if reverse { ('+', '-') } else { ('-', '+') };
    let (mut index, mut shift, mut any) = (first, 0i64, false);
    while index < lines.len() {
        let mut ranges = lines[index].split(' ').skip(1);
        let start = |part: Option<&str>| part?[1..].split(',').next()?.parse::<i64>().ok();
        let (old_start, new_start) = (start(ranges.next())?, start(ranges.next())?);
        index += 1;
        let (mut body, mut old, mut new, mut picked, mut kept) = (String::new(), 0i64, 0i64, false, true);
        while index < lines.len() && !lines[index].starts_with("@@ ") {
            let line = lines[index];
            let sign = line.chars().next().unwrap_or(' ');
            match sign {
                '\\' => {
                    if kept {
                        body.push_str(line);
                    }
                }
                '+' | '-' if chosen.contains(&index) => {
                    picked = true;
                    kept = true;
                    if sign == '+' { new += 1 } else { old += 1 }
                    body.push_str(line);
                }
                sign if sign == drop_unchosen => kept = false,
                sign => {
                    debug_assert!(sign == ' ' || sign == keep_unchosen);
                    kept = true;
                    old += 1;
                    new += 1;
                    body.push(' ');
                    body.push_str(&line[1..]);
                }
            }
            index += 1;
        }
        if picked {
            any = true;
            // The side being patched keeps its line numbers; the other follows from the counts.
            let (from, to) = if reverse { (new_start - shift, new_start) } else { (old_start, old_start + shift) };
            let line = |start: i64, count: i64| start.max(i64::from(count > 0));
            out.push_str(&format!("@@ -{},{old} +{},{new} @@\n", line(from, old), line(to, new)));
            shift += new - old;
            out.push_str(&body);
        }
    }
    any.then_some(out)
}

/// Stages, unstages or discards individual lines of a file's diff. `patch` is the diff the user was
/// looking at: if the file changed since, nothing is applied.
#[tauri::command(async)]
pub fn git_apply_lines(
    root: String,
    rel: String,
    staged: bool,
    discard: bool,
    lines: Vec<usize>,
    patch: String,
) -> Result<GitActionResult, GitFailure> {
    use std::io::Write;
    let root_path = paths::canonicalize(&root);
    let mut args = DIFF.to_vec();
    if staged {
        args.push("--cached");
    }
    args.extend(["--", &rel]);
    let current = run_git(&root_path, &args);
    let current = String::from_utf8(current.stdout)
        .map_err(|_| failure("The lines of this file cannot be staged one by one, because it is not UTF-8 text.", "Stage the whole file."))?;
    if current != patch {
        return Err(failure("The file changed in the meantime.", "Refresh the diff, then try again."));
    }
    let reverse = staged || discard;
    let selected = select_patch_lines(&current, &lines.into_iter().collect(), reverse)
        .ok_or_else(|| failure("Select at least one changed line first.", ""))?;
    let top = git_stdout(&root_path, &["rev-parse", "--show-toplevel"])
        .map(|t| std::path::PathBuf::from(t.trim_end_matches(['\n', '\r'])))
        .unwrap_or(root_path);
    let mut command = git_command(&top);
    command.args(["apply", "--whitespace=nowarn", "--unidiff-zero"]);
    if !discard {
        command.arg("--cached");
    }
    if reverse {
        command.arg("--reverse");
    }
    let run = command
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(selected.as_bytes())?;
            }
            child.wait_with_output()
        });
    let out = run.unwrap_or_else(could_not_run);
    if out.status.success() {
        Ok(GitActionResult { ok: true, output: String::new() })
    } else {
        Err(GitFailure::from_output("Could not apply the selected lines", &out))
    }
}

#[tauri::command(async)]
pub fn git_commit(root: String, message: String, amend: bool) -> Result<GitActionResult, GitFailure> {
    let mut args = vec!["commit"];
    if amend {
        args.push("--amend");
    }
    if !message.trim().is_empty() {
        args.extend(["-m", message.trim()]);
    } else if amend {
        args.push("--no-edit");
    } else {
        return Err(failure("Enter a commit message first.", ""));
    }
    action_result(&root, &args, "Commit failed")
}

/// Full message of the latest commit, used to prefill an amend.
#[tauri::command(async)]
pub fn git_head_message(root: String) -> Option<String> {
    git_stdout(&paths::canonicalize(&root), &["log", "-1", "--format=%B"]).map(|m| m.trim_end().to_string())
}

/// Settles a conflicted file with one side, or both sides of every conflict block, and stages it.
#[tauri::command(async)]
pub fn git_resolve_conflict(root: String, rel: String, choice: String) -> Result<GitActionResult, GitFailure> {
    let root_path = paths::canonicalize(&root);
    let stages = git_stdout(&root_path, &["ls-files", "-u", "--", &rel]).unwrap_or_default();
    let has = |stage: &str| {
        stages.lines().any(|l| l.split('\t').next().is_some_and(|m| m.split_whitespace().nth(2) == Some(stage)))
    };
    if stages.trim().is_empty() {
        return Err(failure(format!("No unresolved conflict for {rel}"), ""));
    }
    let (abs, rel) = crate::commands::fs::workspace_path(&root, &rel).map_err(|e| failure(e, ""))?;
    let original = std::fs::read_to_string(&abs).ok();
    if let Some(resolved) = original
        .as_deref()
        .map(|text| conflict::resolve(text, &choice))
        .transpose()
        .map_err(|e| failure(format!("Could not parse conflict markers in {rel}: {e}"), "Resolve this file by hand."))?
        .flatten()
    {
        crate::commands::fs::write_atomic(&abs, resolved.as_bytes())
            .map_err(|e| failure(format!("Could not write {rel}: {e}"), ""))?;
        return action_result(&root, &["add", "--", &rel], "Could not stage the resolved file");
    }
    let side = match (choice.as_str(), has("2"), has("3")) {
        ("both", true, true) => {
            return Err(failure(format!("No conflict markers found in {rel}"), "Resolve it by hand, or keep one side."));
        }
        ("ours" | "both", true, _) => "--ours",
        ("theirs", _, true) | ("both", _, true) => "--theirs",
        _ => return action_result(&root, &["rm", "-f", "-q", "--", &rel], "Could not delete the file"),
    };
    action_result(&root, &["checkout", side, "--", &rel], "Could not take that version")?;
    action_result(&root, &["add", "--", &rel], "Could not stage the resolved file")
}

fn parse_commit_record(line: &str) -> Option<GitCommit> {
    let parts: Vec<&str> = line.split('\x1f').collect();
    if parts.len() < 8 {
        return None;
    }
    let parents: Vec<String> = if parts[5].trim().is_empty() {
        Vec::new()
    } else {
        parts[5].split_whitespace().map(|s| s.to_string()).collect()
    };
    Some(GitCommit {
        hash: parts[0].to_string(),
        short: parts[1].to_string(),
        author: parts[2].to_string(),
        email: parts[3].to_string(),
        date: parts[4].to_string(),
        parents,
        refs: parts[6].trim().trim_start_matches(" (").trim_end_matches(')').to_string(),
        subject: parts[7].to_string(),
    })
}

const LOG_FORMAT: &str = "--format=%H%x1f%h%x1f%an%x1f%ae%x1f%aI%x1f%P%x1f%D%x1f%s";

fn all_history(root: &Path, limit: usize) -> Vec<GitCommit> {
    let n = format!("-n{limit}");
    let out = run_git(root, &["log", LOG_FORMAT, &n]);
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(parse_commit_record)
        .collect()
}

#[tauri::command(async)]
pub fn git_history(root: String, query: Option<String>, skip: Option<usize>, limit: Option<usize>) -> GitHistory {
    let root_path = paths::canonicalize(&root);
    let limit = limit.unwrap_or(60).clamp(1, 500);
    let skip = skip.unwrap_or(0);
    let query = query.unwrap_or_default();
    let trimmed = query.trim();
    if trimmed.is_empty() {
        let n = format!("-n{limit}");
        let s = format!("--skip={skip}");
        let out = run_git(&root_path, &["log", LOG_FORMAT, &n, &s]);
        let commits: Vec<GitCommit> = if out.status.success() {
            String::from_utf8_lossy(&out.stdout).lines().filter_map(parse_commit_record).collect()
        } else {
            Vec::new()
        };
        let has_more = commits.len() == limit;
        return GitHistory { commits, has_more, query };
    }
    let terms: Vec<String> = trimmed.split_whitespace().map(|t| t.to_lowercase()).collect();
    let all = all_history(&root_path, 10_000);
    let filtered: Vec<GitCommit> = all
        .into_iter()
        .filter(|c| {
            let hay = format!("{} {} {} {}", c.subject, c.author, c.email, c.hash).to_lowercase();
            terms.iter().all(|t| hay.contains(t))
        })
        .collect();
    let page: Vec<GitCommit> = filtered.into_iter().skip(skip).take(limit).collect();
    let has_more = page.len() == limit;
    GitHistory { commits: page, has_more, query }
}

#[tauri::command(async)]
pub fn git_commit_detail(root: String, hash: String) -> Result<GitCommitDetail, GitFailure> {
    let root_path = paths::canonicalize(&root);
    let out = run_git(&root_path, &["show", "-s", LOG_FORMAT, &hash]);
    if !out.status.success() {
        return Err(GitFailure::from_output("Could not load commit", &out));
    }
    let commit = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .and_then(parse_commit_record)
        .unwrap_or_default();
    let body = git_stdout(&root_path, &["show", "-s", "--format=%b", &hash]).unwrap_or_default().trim().to_string();
    let base = commit_base(&root_path, &hash);
    let diff = |extra: &[&str]| {
        let mut args = DIFF.to_vec();
        args.push("-M");
        args.extend(extra);
        args.extend([base.as_str(), hash.as_str()]);
        git_stdout(&root_path, &args).unwrap_or_default()
    };
    let files = parse_name_status(&diff(&["--name-status", "-z"]), &repo_prefix(&root_path));
    Ok(GitCommitDetail { commit, body, patch: diff(&[]), files })
}

/// What a commit is compared with: its (first) parent, or nothing at all for the first commit.
fn commit_base(root: &Path, hash: &str) -> String {
    const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
    git_stdout(root, &["rev-parse", "--verify", "-q", "--end-of-options", &format!("{hash}^1")])
        .map_or_else(|| EMPTY_TREE.to_string(), |out| out.trim().to_string())
}

/// Reads `--name-status -z`.
fn parse_name_status(text: &str, prefix: &str) -> Vec<GitChange> {
    let mut files = Vec::new();
    let mut parts = text.split('\0');
    while let Some(status) = parts.next().filter(|s| !s.is_empty()) {
        let Some(first) = parts.next() else { break };
        let moved = status.starts_with(['R', 'C']);
        let (old, new) = if moved { (Some(first), parts.next().unwrap_or(first)) } else { (None, first) };
        files.push(GitChange {
            rel: relative_to_prefix(new, prefix),
            old_rel: old.map(|path| relative_to_prefix(path, prefix)),
            status: status[..1].to_string(),
            staged: true,
            unstaged: false,
            conflicted: false,
        });
    }
    files
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewFile {
    pub rel: String,
    pub old_rel: Option<String>,
    pub status: String,
    /// Lines added and removed; none for a binary file.
    pub added: Option<usize>,
    pub removed: Option<usize>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Review {
    /// Where the two sides split, which is what `to` is compared with.
    pub base: String,
    /// The commit of `to`, when it is not the files on disk.
    pub head: Option<String>,
    /// The message below its first line, when one commit is reviewed.
    pub body: String,
    pub files: Vec<ReviewFile>,
    pub commits: Vec<GitCommit>,
}

/// Everything `to` (the files on disk when omitted) brings since it split from `from`.
/// Without `from`, only what the commit `to` itself changed.
#[tauri::command(async)]
pub fn git_review(root: String, from: Option<String>, to: Option<String>) -> Result<Review, String> {
    let root_path = paths::canonicalize(&root);
    let commit = |rev: &str| {
        git_stdout(&root_path, &["rev-parse", "--verify", "-q", "--end-of-options", &format!("{rev}^{{commit}}")])
            .map(|out| out.trim().to_string())
            .ok_or_else(|| format!("There is no branch, tag or commit called {rev}."))
    };
    let head = to.as_deref().map(commit).transpose()?;
    let tip = match &head {
        Some(hash) => hash.clone(),
        None => commit("HEAD")?,
    };
    // Histories that never met have no such point; then the two are compared as they are.
    let base = match &from {
        Some(from) => {
            let start = commit(from)?;
            git_stdout(&root_path, &["merge-base", &start, &tip]).map_or(start, |out| out.trim().to_string())
        }
        None => commit_base(&root_path, &tip),
    };
    let diff = |kind: &str| -> Result<String, String> {
        let mut args = DIFF.to_vec();
        args.extend(["-M", "-z", kind, base.as_str()]);
        args.extend(head.as_deref());
        git_stdout(&root_path, &args).ok_or_else(|| "Git could not compare them.".to_string())
    };
    let prefix = repo_prefix(&root_path);
    let counts = parse_numstat(&diff("--numstat")?);
    let mut files: Vec<ReviewFile> = parse_name_status(&diff("--name-status")?, &prefix)
        .into_iter()
        .zip(counts)
        .map(|(c, (added, removed))| ReviewFile { rel: c.rel, old_rel: c.old_rel, status: c.status, added, removed })
        .collect();
    if head.is_none() {
        // Git leaves out new files it does not follow yet.
        let new = git_stdout(&root_path, &["ls-files", "--others", "--exclude-standard", "-z"]).unwrap_or_default();
        for rel in new.split('\0').filter(|rel| !rel.is_empty() && !rel.ends_with('/')) {
            let path = root_path.join(rel);
            let small = path.metadata().is_ok_and(|m| m.len() < 4_000_000);
            let lines = if small { std::fs::read_to_string(&path).ok().filter(|t| !t.contains('\0')).map(|t| t.lines().count()) } else { None };
            files.push(ReviewFile { rel: rel.to_string(), old_rel: None, status: "?".into(), added: lines, removed: lines.map(|_| 0) });
        }
        files.sort_by(|a, b| a.rel.cmp(&b.rel));
    }
    let range = if from.is_some() { format!("{base}..{tip}") } else { tip.clone() };
    let body = if from.is_some() { None } else { git_stdout(&root_path, &["show", "-s", "--format=%b", &tip]) };
    let commits = git_stdout(&root_path, &["log", LOG_FORMAT, if from.is_some() { "-n200" } else { "-n1" }, &range])
        .unwrap_or_default()
        .lines()
        .filter_map(parse_commit_record)
        .collect();
    Ok(Review { base, head, body: body.unwrap_or_default().trim().to_string(), files, commits })
}

/// Reads `--numstat -z`, which lists the same files in the same order as `--name-status`.
fn parse_numstat(text: &str) -> Vec<(Option<usize>, Option<usize>)> {
    let mut counts = Vec::new();
    let mut parts = text.split('\0');
    while let Some(entry) = parts.next().filter(|s| !s.is_empty()) {
        let mut fields = entry.splitn(3, '\t');
        let mut number = || fields.next().and_then(|n| n.parse().ok());
        counts.push((number(), number()));
        // A moved file has no name here; its old and new names follow.
        if fields.next().is_none_or(str::is_empty) {
            parts.next();
            parts.next();
        }
    }
    counts
}

/// The branch that others start from, to compare the current one with.
#[tauri::command(async)]
pub fn git_default_base(root: String) -> Option<String> {
    let root_path = paths::canonicalize(&root);
    let exists = |name: &str| git_stdout(&root_path, &["rev-parse", "--verify", "-q", "--end-of-options", &format!("{name}^{{commit}}")]).is_some();
    git_stdout(&root_path, &["symbolic-ref", "-q", "--short", "refs/remotes/origin/HEAD"])
        .map(|out| out.trim().to_string())
        .into_iter()
        .chain(["origin/main", "origin/master", "main", "master"].map(String::from))
        .find(|name| exists(name))
}

#[tauri::command(async)]
pub fn git_commit_file_diff(root: String, hash: String, rel: String, old_rel: Option<String>) -> Result<String, GitFailure> {
    let base = commit_base(&paths::canonicalize(&root), &hash);
    git_diff_range(root, base, Some(hash), Some(rel), None, old_rel, None)
}

#[tauri::command(async)]
pub fn git_file_at_rev(root: String, rev: String, rel: String) -> Result<Option<String>, GitFailure> {
    let root_path = paths::canonicalize(&root);
    let spec = format!("{rev}:./{rel}");
    let out = run_git(&root_path, &["show", &spec]);
    if out.status.success() {
        Ok(Some(String::from_utf8_lossy(&out.stdout).into_owned()))
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).to_lowercase();
        if stderr.contains("exists on disk, but not in") || stderr.contains("does not exist in") || stderr.contains("unknown revision") || stderr.contains("invalid object name") {
            Ok(None)
        } else {
            Err(GitFailure::from_output("Could not read file at revision", &out))
        }
    }
}

#[tauri::command(async)]
pub fn git_file_history(root: String, rel: String, limit: Option<usize>, rev: Option<String>) -> Vec<GitCommit> {
    let root_path = paths::canonicalize(&root);
    let n = format!("-n{}", limit.unwrap_or(100));
    let out = run_git(&root_path, &["log", LOG_FORMAT, &n, "--end-of-options", rev.as_deref().unwrap_or("HEAD"), "--", &rel]);
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout).lines().filter_map(parse_commit_record).collect()
}

#[tauri::command(async)]
pub fn git_blame(root: String, rel: String) -> Result<Vec<BlameLine>, GitFailure> {
    let root_path = paths::canonicalize(&root);
    let out = run_git(&root_path, &["blame", "--porcelain", "--", &rel]);
    if !out.status.success() {
        return Err(GitFailure::from_output("Blame failed", &out));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut result = Vec::new();
    let mut hash = String::new();
    let mut final_line = 0usize;
    let mut author = String::new();
    let mut timestamp: i64 = 0;
    let mut summary = String::new();
    // Git describes a commit once, at the first of its lines.
    let mut known: std::collections::HashMap<String, (String, i64, String)> = std::collections::HashMap::new();
    for line in text.lines() {
        if let Some(content) = line.strip_prefix('\t') {
            known.entry(hash.clone()).or_insert_with(|| (author.clone(), timestamp, summary.clone()));
            let date = format_unix_date(timestamp);
            result.push(BlameLine {
                line: final_line,
                hash: hash.clone(),
                short: hash.chars().take(7).collect(),
                author: author.clone(),
                date,
                summary: summary.clone(),
                code: content.to_string(),
            });
            continue;
        }
        let mut parts = line.split(' ');
        let first = parts.next().unwrap_or("");
        if first.len() == 40 && first.chars().all(|c| c.is_ascii_hexdigit()) {
            hash = first.to_string();
            let _orig = parts.next();
            final_line = parts.next().and_then(|n| n.parse().ok()).unwrap_or(0);
            (author, timestamp, summary) = known.get(&hash).cloned().unwrap_or_default();
        } else if let Some(rest) = line.strip_prefix("author ") {
            author = rest.to_string();
        } else if let Some(rest) = line.strip_prefix("author-time ") {
            timestamp = rest.parse().unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("summary ") {
            summary = rest.to_string();
        }
    }
    Ok(result)
}

fn format_unix_date(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let _ = days;
    // Format as YYYY-MM-DD using civil-from-days algorithm so we avoid a chrono dependency.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

#[tauri::command(async)]
pub fn git_checkout(root: String, branch: String) -> Result<GitActionResult, GitFailure> {
    action_result(&root, &["checkout", &branch, "--"], "Checkout failed")
}

#[tauri::command(async)]
pub fn git_create_branch(
    root: String,
    name: String,
    from: Option<String>,
    switch: Option<bool>,
) -> Result<GitActionResult, GitFailure> {
    let from = from.filter(|f| !f.is_empty());
    if name.starts_with('-') || from.as_deref().is_some_and(|f| f.starts_with('-')) {
        return Err(failure("A branch name cannot start with a dash.".to_string(), ""));
    }
    let mut args = if switch.unwrap_or(true) { vec!["checkout"] } else { vec!["branch"] };
    // A branch started from a remote one is still its own branch, so its first push publishes it.
    if from.is_some() {
        args.push("--no-track");
    }
    if args[0] == "checkout" {
        args.push("-b");
    }
    args.push(&name);
    args.extend(from.as_deref());
    action_result(&root, &args, "Create branch failed")
}

/// Remote branches as `remote/name`, newest first.
#[tauri::command(async)]
pub fn git_remote_branches(root: String) -> Vec<String> {
    git_stdout(
        &paths::canonicalize(&root),
        &["for-each-ref", "--sort=-committerdate", "--format=%(refname:lstrip=2)%09%(symref)", "refs/remotes"],
    )
    .unwrap_or_default()
    .lines()
    .filter_map(|line| line.split_once('\t').filter(|(_, symref)| symref.is_empty()).map(|(name, _)| name.to_string()))
    .collect()
}

/// Tags, newest first.
#[tauri::command(async)]
pub fn git_tags(root: String) -> Vec<String> {
    git_stdout(&paths::canonicalize(&root), &["for-each-ref", "--sort=-creatordate", "--format=%(refname:lstrip=2)", "refs/tags"])
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// Checks out the local branch for a remote one, creating it with tracking when needed.
#[tauri::command(async)]
pub fn git_checkout_remote(root: String, branch: String) -> Result<GitActionResult, GitFailure> {
    let local = branch.split_once('/').map_or(branch.as_str(), |(_, name)| name);
    let exists = git_stdout(
        &paths::canonicalize(&root),
        &["rev-parse", "--verify", "-q", &format!("refs/heads/{local}")],
    );
    if exists.is_some() {
        return action_result(&root, &["checkout", local, "--"], "Checkout failed");
    }
    action_result(&root, &["checkout", "-b", local, "--track", &branch], "Checkout failed")
}

#[tauri::command(async)]
pub fn git_rename_branch(root: String, from: String, to: String) -> Result<GitActionResult, GitFailure> {
    action_result(&root, &["branch", "-m", "--", &from, &to], "Rename branch failed")
}

#[tauri::command(async)]
pub fn git_delete_branch(root: String, name: String, force: bool) -> Result<GitActionResult, GitFailure> {
    let flag = if force { "-D" } else { "-d" };
    action_result(&root, &["branch", flag, "--", &name], "Delete branch failed")
}

/// Starts an interactive rebase that pauses before its first step, so the todo can be edited here.
#[tauri::command(async)]
pub fn git_rebase_interactive(root: String, onto: String) -> Result<GitActionResult, GitFailure> {
    let root_path = paths::canonicalize(&root);
    if !detect_operation(&git_dir(&root_path)).0.is_empty() {
        return Err(failure("Another Git operation is not finished yet. Continue or abort it first.", ""));
    }
    if onto.starts_with('-') || git_stdout(&root_path, &["rev-parse", "--verify", "-q", &format!("{onto}^{{commit}}")]).is_none() {
        return Err(failure(format!("There is no branch or commit called {onto}."), ""));
    }
    if git_stdout(&root_path, &["rev-list", "--count", &format!("{onto}..HEAD")]).is_none_or(|n| n.trim() == "0") {
        return Err(failure(format!("No commits to rebase onto {onto}"), ""));
    }
    let out = git_command(&root_path)
        .args(["rebase", "-i", &onto])
        .env("GIT_SEQUENCE_EDITOR", r#"f() { { echo break; cat "$1"; } > "$1.tinta" && mv "$1.tinta" "$1"; }; f"#)
        .output()
        .unwrap_or_else(could_not_run);
    if out.status.success() {
        Ok(GitActionResult { ok: true, output: String::new() })
    } else {
        Err(GitFailure::from_output("Interactive rebase failed", &out))
    }
}

/// Skips the current commit of a rebase, cherry-pick or revert.
#[tauri::command(async)]
pub fn git_skip(root: String) -> Result<GitActionResult, GitFailure> {
    let command = match detect_operation(&git_dir(&paths::canonicalize(&root))).0.as_str() {
        "cherry-pick" => "cherry-pick",
        "revert" => "revert",
        _ => "rebase",
    };
    action_result(&root, &[command, "--skip"], "Skip failed")
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitStash {
    pub hash: String,
    pub message: String,
    pub date: String,
}

/// Puts all uncommitted changes aside.
#[tauri::command(async)]
pub fn git_stash(root: String, message: String, untracked: bool) -> Result<GitActionResult, GitFailure> {
    let mut args = vec!["stash", "push"];
    if untracked {
        args.push("--include-untracked");
    }
    let message = message.trim();
    if !message.is_empty() {
        args.extend(["-m", message]);
    }
    action_result(&root, &args, "Stash failed")
}

#[tauri::command(async)]
pub fn git_stash_list(root: String) -> Vec<GitStash> {
    git_stdout(&paths::canonicalize(&root), &["stash", "list", "-z", "--format=%H%x1f%cI%x1f%gs"])
        .unwrap_or_default()
        .split('\0')
        .filter_map(|entry| {
            let mut fields = entry.splitn(3, '\x1f').map(str::to_string);
            Some(GitStash { hash: fields.next()?, date: fields.next()?, message: fields.next()? })
        })
        .collect()
}

/// Stashes are numbered from the newest, so a number seen earlier may now mean another one.
fn stash_name(root: &str, hash: &str) -> Result<String, GitFailure> {
    git_stash_list(root.to_string())
        .iter()
        .position(|stash| stash.hash == hash)
        .map(|n| format!("stash@{{{n}}}"))
        .ok_or_else(|| failure("This stash no longer exists.", ""))
}

/// The files a stash holds, new ones included.
#[tauri::command(async)]
pub fn git_stash_files(root: String, hash: String) -> Vec<String> {
    let root_path = paths::canonicalize(&root);
    let names = |args: &[&str]| -> Vec<String> {
        git_stdout(&root_path, args).unwrap_or_default().split('\0').filter(|n| !n.is_empty()).map(str::to_string).collect()
    };
    let mut files = names(&["diff", "--name-only", "--no-renames", "-z", &format!("{hash}^1"), &hash]);
    // New files are kept in a third parent, which most stashes do not have.
    files.extend(names(&["ls-tree", "-r", "--full-tree", "--name-only", "-z", &format!("{hash}^3")]));
    files
}

/// Brings a stash back. With `remove` it is deleted afterwards, unless there were conflicts.
#[tauri::command(async)]
pub fn git_stash_restore(root: String, hash: String, remove: bool) -> Result<GitActionResult, GitFailure> {
    let name = stash_name(&root, &hash)?;
    let action = if remove { "pop" } else { "apply" };
    action_result(&root, &["stash", action, &name], "Could not bring back the stash").map_err(|mut error| {
        // There is no operation to continue or abort, unlike after a merge.
        if error.recovery.iter().any(|r| r == "continue") {
            error.recovery.retain(|r| r == "open-conflicts");
            error.guidance = "Resolve the conflicts in the editor and stage the files. The stash was kept.".into();
        }
        error
    })
}

#[tauri::command(async)]
pub fn git_stash_drop(root: String, hash: String) -> Result<GitActionResult, GitFailure> {
    let name = stash_name(&root, &hash)?;
    action_result(&root, &["stash", "drop", &name], "Could not delete the stash")
}

#[tauri::command(async)]
pub fn git_merge(root: String, branch: String) -> Result<GitActionResult, GitFailure> {
    action_result(&root, &["merge", &branch], "Merge failed")
}

#[tauri::command(async)]
pub fn git_rebase(root: String, onto: String) -> Result<GitActionResult, GitFailure> {
    action_result(&root, &["rebase", &onto], "Rebase failed")
}

#[tauri::command(async)]
pub fn git_cherry_pick(root: String, hash: String) -> Result<GitActionResult, GitFailure> {
    action_result(&root, &["cherry-pick", &hash], "Cherry-pick failed")
}

#[tauri::command(async)]
pub fn git_revert(root: String, hash: String) -> Result<GitActionResult, GitFailure> {
    action_result(&root, &["revert", "--no-edit", &hash], "Revert failed")
}

#[tauri::command(async)]
pub fn git_continue(root: String) -> Result<GitActionResult, GitFailure> {
    let root_path = paths::canonicalize(&root);
    let (operation, _) = detect_operation(&git_dir(&root_path));
    let env_args = match operation.as_str() {
        "merge" => vec!["commit", "--no-edit"],
        "cherry-pick" => vec!["cherry-pick", "--continue"],
        "revert" => vec!["revert", "--continue"],
        _ => vec!["rebase", "--continue"],
    };
    action_result(&root, &env_args, "Continue failed")
}

#[tauri::command(async)]
pub fn git_abort(root: String) -> Result<GitActionResult, GitFailure> {
    let root_path = paths::canonicalize(&root);
    let (operation, _) = detect_operation(&git_dir(&root_path));
    let args = match operation.as_str() {
        "merge" => vec!["merge", "--abort"],
        "cherry-pick" => vec!["cherry-pick", "--abort"],
        "revert" => vec!["revert", "--abort"],
        _ => vec!["rebase", "--abort"],
    };
    action_result(&root, &args, "Abort failed")
}

#[tauri::command(async)]
pub fn git_rebase_todo(root: String) -> Vec<String> {
    let root_path = paths::canonicalize(&root);
    detect_operation(&git_dir(&root_path)).1
}

#[tauri::command(async)]
pub fn git_write_rebase_todo(root: String, lines: Vec<String>) -> Result<(), GitFailure> {
    let root_path = paths::canonicalize(&root);
    let git_dir = git_dir(&root_path);
    let todo = if git_dir.join("rebase-merge/git-rebase-todo").exists() {
        git_dir.join("rebase-merge/git-rebase-todo")
    } else {
        git_dir.join("rebase-apply/git-rebase-todo")
    };
    if todo.parent().is_none_or(|p| !p.is_dir()) {
        return Err(GitFailure {
            message: "No interactive rebase is in progress.".into(),
            stderr: String::new(),
            guidance: "Start an interactive rebase first.".into(),
            recovery: Vec::new(),
            cancelled: false,
        });
    }
    std::fs::write(&todo, lines.join("\n") + "\n").map_err(|e| GitFailure {
        message: format!("The list of steps could not be saved. {}", crate::explain::why(&e)),
        stderr: String::new(),
        guidance: String::new(),
        recovery: Vec::new(),
        cancelled: false,
    })
}

#[tauri::command(async)]
pub fn git_rev_parse(root: String, rev: String) -> Option<String> {
    git_stdout(&paths::canonicalize(&root), &["rev-parse", "--verify", "--end-of-options", &rev]).map(|s| s.trim().to_string())
}

/// Diffs two revisions (or a revision against the working tree when `to` is omitted).
/// `reverse` shows how to get from the second back to the first.
#[tauri::command(async)]
pub fn git_diff_range(
    root: String,
    from: String,
    to: Option<String>,
    rel: Option<String>,
    reverse: Option<bool>,
    old_rel: Option<String>,
    ignore_space: Option<bool>,
) -> Result<String, GitFailure> {
    let root_path = paths::canonicalize(&root);
    let mut args = DIFF.to_vec();
    args.push("-M");
    if reverse == Some(true) {
        args.push("-R");
    }
    if ignore_space == Some(true) {
        args.extend(["-w", "--ignore-blank-lines"]);
    }
    args.push(&from);
    if let Some(to) = to.as_deref() {
        if !to.is_empty() {
            args.push(to);
        }
    }
    if let Some(rel) = rel.as_deref() {
        if !rel.is_empty() {
            args.push("--");
            args.push(rel);
            args.extend(old_rel.as_deref()); // both names, or a moved file looks new
        }
    }
    let out = run_git(&root_path, &args);
    if !out.status.success() {
        return Err(GitFailure::from_output("Diff failed", &out));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    fn temp_repo(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tinta-git-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ok = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["init", "-q", "-b", "main"])
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            let _ = Command::new("git").arg("-C").arg(&dir).args(["init", "-q"]).status();
            let _ = Command::new("git").arg("-C").arg(&dir).args(["checkout", "-q", "-b", "main"]).status();
        }
        for (k, v) in [("user.name", "Tinta Test"), ("user.email", "tinta@example.com"), ("core.autocrlf", "false")] {
            let _ = Command::new("git").arg("-C").arg(&dir).args(["config", k, v]).status();
        }
        dir
    }

    #[test]
    fn a_branch_is_reviewed_from_where_it_split() {
        let repo = temp_repo("review");
        let r = repo.to_string_lossy().into_owned();
        let git = |args: &[&str]| assert!(run_git(&repo, args).status.success(), "{args:?}");
        let write = |name: &str, text: &str| std::fs::write(repo.join(name), text).unwrap();
        let long = "a line\nof text\nthat stays\nthe same\n";
        write("keep.txt", "one\ntwo\n");
        write("old.txt", long);
        write("gone.txt", "bye\n");
        git(&["add", "."]);
        git(&["commit", "-qm", "first"]);
        let first = git_rev_parse(r.clone(), "HEAD".into()).unwrap();
        git(&["checkout", "-qb", "topic"]);
        git(&["mv", "old.txt", "new.txt"]);
        git(&["rm", "-q", "gone.txt"]);
        write("keep.txt", "one\n2\nthree\n");
        std::fs::write(repo.join("logo.bin"), [0u8, 159, 1, 2]).unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "change things", "-m", "Because they were old.\n\nAnd dusty."]);
        git(&["checkout", "-q", "main"]);
        write("main.txt", "only on main\n");
        git(&["add", "."]);
        git(&["commit", "-qm", "main moves on"]);

        let list = |review: &Review| -> Vec<String> {
            review.files.iter().map(|f| format!("{} {} {:?} {:?}", f.status, f.rel, f.added, f.removed)).collect()
        };
        let review = git_review(r.clone(), Some("main".into()), Some("topic".into())).unwrap();
        assert_eq!(review.base, first);
        assert_eq!(review.commits.iter().map(|c| c.subject.as_str()).collect::<Vec<_>>(), ["change things"]);
        let expected = ["D gone.txt Some(0) Some(1)", "M keep.txt Some(2) Some(1)", "A logo.bin None None", "R new.txt Some(0) Some(0)"];
        assert_eq!(list(&review), expected);
        assert_eq!(review.files[3].old_rel.as_deref(), Some("old.txt"));
        assert!(git_review(r.clone(), Some("nowhere".into()), None).unwrap_err().contains("nowhere"));
        assert_eq!(git_default_base(r.clone()).as_deref(), Some("main"));

        // One commit alone, even the first.
        let review = git_review(r.clone(), None, Some("topic".into())).unwrap();
        assert_eq!((review.files.len(), review.commits.len(), review.body.as_str()), (4, 1, "Because they were old.\n\nAnd dusty."));
        assert_eq!(git_review(r.clone(), None, Some(first.clone())).unwrap().files.len(), 3);

        // A commit has its whole message, and a moved file is shown as moved.
        let topic = git_rev_parse(r.clone(), "topic".into()).unwrap();
        let detail = git_commit_detail(r.clone(), topic.clone()).unwrap();
        assert_eq!(detail.body, "Because they were old.\n\nAnd dusty.");
        assert!(git_commit_file_diff(r.clone(), topic, "new.txt".into(), Some("old.txt".into())).unwrap().contains("rename from old.txt"));
        assert_eq!(git_commit_detail(r.clone(), first).unwrap().files.len(), 3, "the first commit adds everything");

        // A merge brings what the other branch changed.
        git(&["merge", "-q", "--no-edit", "topic"]);
        let merge = git_commit_detail(r.clone(), git_rev_parse(r.clone(), "HEAD".into()).unwrap()).unwrap();
        assert_eq!(merge.files.len(), 4);
        assert!(merge.patch.contains("+three"));

        // The files on disk count new ones too.
        write("fresh.txt", "a\nb\n");
        write("keep.txt", "one\n  2\nthree\n");
        let review = git_review(r.clone(), Some("main".into()), None).unwrap();
        assert_eq!(list(&review), ["? fresh.txt Some(2) Some(0)", "M keep.txt Some(1) Some(1)"]);
        let quiet = git_diff_range(r.clone(), "main".into(), None, Some("keep.txt".into()), None, None, Some(true)).unwrap();
        assert!(!quiet.contains("+  2"), "only the spacing changed");

        // Each line knows its author and day, not just the first one of a commit.
        let blame = git_blame(r.clone(), "new.txt".into()).unwrap();
        assert_eq!(blame.len(), 4);
        assert!(blame.iter().all(|l| l.author == "Tinta Test" && l.summary == "first" && !l.date.starts_with("1970")), "{blame:?}");
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn versions_of_a_file_compare_both_ways() {
        let repo = temp_repo("versions");
        let r = repo.to_string_lossy().into_owned();
        let commit = |name: &str, text: &str| {
            std::fs::write(repo.join(name), text).unwrap();
            git_stage(r.clone(), vec![name.into()]).unwrap();
            git_commit(r.clone(), text.trim().into(), false).unwrap();
            git_rev_parse(r.clone(), "HEAD".into()).unwrap()
        };
        let one = commit("a.txt", "one\n");
        let other = commit("b.txt", "other\n");
        commit("a.txt", "two\n");
        std::fs::write(repo.join("a.txt"), "three\n").unwrap();
        let changed = |from: &str, to: Option<&str>, reverse| -> Vec<String> {
            let patch = git_diff_range(r.clone(), from.into(), to.map(Into::into), Some("a.txt".into()), reverse, None, None).unwrap();
            patch.lines().skip_while(|l| !l.starts_with("@@")).skip(1).map(Into::into).collect()
        };
        assert_eq!(changed(&one, None, None), ["-one", "+three"]);
        assert_eq!(changed(&one, None, Some(true)), ["-three", "+one"]);
        assert_eq!(changed(&one, Some("HEAD"), None), ["-one", "+two"]);
        let subjects = |rev: Option<String>| -> Vec<String> { git_file_history(r.clone(), "a.txt".into(), None, rev).into_iter().map(|c| c.subject).collect() };
        assert_eq!(subjects(None), ["two", "one"]);
        assert_eq!(subjects(Some(other)), ["one"], "as seen from a commit that left the file alone");
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn tags_are_listed_by_name() {
        let repo = temp_repo("tags");
        let r = repo.to_string_lossy().into_owned();
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        git_stage(r.clone(), vec!["a.txt".into()]).unwrap();
        git_commit(r.clone(), "first".into(), false).unwrap();
        assert!(git_tags(r.clone()).is_empty());
        for tag in ["v1.0", "release/two"] {
            assert!(run_git(&repo, &["tag", tag]).status.success());
        }
        let mut tags = git_tags(r);
        tags.sort();
        assert_eq!(tags, ["release/two", "v1.0"]);
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn stashes_are_kept_apart_and_come_back() {
        let repo = temp_repo("stash");
        let r = repo.to_string_lossy().into_owned();
        let write = |name: &str, text: &str| std::fs::write(repo.join(name), text).unwrap();
        let read = |name: &str| std::fs::read_to_string(repo.join(name)).ok();
        write("a.txt", "one\n");
        git_stage(r.clone(), vec!["a.txt".into()]).unwrap();
        git_commit(r.clone(), "first".into(), false).unwrap();
        assert!(git_stash_list(r.clone()).is_empty());

        write("a.txt", "two\n");
        write("new.txt", "new\n");
        git_stash(r.clone(), "with new".into(), true).unwrap();
        assert_eq!((read("a.txt").as_deref(), read("new.txt")), (Some("one\n"), None));
        write("a.txt", "three\n");
        git_stash(r.clone(), String::new(), false).unwrap();
        let list = git_stash_list(r.clone());
        assert_eq!(list.len(), 2);
        assert!(list[1].message.ends_with("with new"), "{:?}", list[1]);
        assert_eq!(git_stash_files(r.clone(), list[1].hash.clone()), ["a.txt", "new.txt"]);
        assert_eq!(git_stash_files(r.clone(), list[0].hash.clone()), ["a.txt"]);

        // The older one is still found by its hash after the newer one is gone.
        git_stash_drop(r.clone(), list[0].hash.clone()).unwrap();
        assert!(git_stash_drop(r.clone(), list[0].hash.clone()).is_err());
        git_stash_restore(r.clone(), list[1].hash.clone(), false).unwrap();
        assert_eq!((read("a.txt").as_deref(), read("new.txt").as_deref()), (Some("two\n"), Some("new\n")));
        assert_eq!(git_stash_list(r.clone()).len(), 1);

        // A conflict keeps the stash and does not offer to continue an operation.
        std::fs::remove_file(repo.join("new.txt")).unwrap();
        write("a.txt", "four\n");
        git_stage(r.clone(), vec!["a.txt".into()]).unwrap();
        git_commit(r.clone(), "second".into(), false).unwrap();
        let error = git_stash_restore(r.clone(), list[1].hash.clone(), true).unwrap_err();
        assert_eq!(error.recovery, ["open-conflicts"], "{error:?}");
        assert_eq!(git_stash_list(r.clone()).len(), 1);
        assert_eq!(git_status(r).conflicts.len(), 1);
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn the_staged_version_of_a_file_can_be_read() {
        let repo = temp_repo("index");
        let r = repo.to_string_lossy().into_owned();
        std::fs::write(repo.join("a.txt"), "staged\n").unwrap();
        assert_eq!(git_file_at_rev(r.clone(), String::new(), "a.txt".into()).unwrap(), None);
        git_stage(r.clone(), vec!["a.txt".into()]).unwrap();
        std::fs::write(repo.join("a.txt"), "edited\n").unwrap();
        assert_eq!(git_file_at_rev(r, String::new(), "a.txt".into()).unwrap().as_deref(), Some("staged\n"));
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn file_names_are_not_patterns() {
        let repo = temp_repo("names");
        let r = repo.to_string_lossy().into_owned();
        for name in ["[id].tsx", "i.tsx"] {
            std::fs::write(repo.join(name), "old\n").unwrap();
        }
        git_stage(r.clone(), vec!["[id].tsx".into(), "i.tsx".into()]).unwrap();
        git_commit(r.clone(), "one".into(), false).unwrap();
        for name in ["[id].tsx", "i.tsx"] {
            std::fs::write(repo.join(name), "new\n").unwrap();
        }
        git_stage(r.clone(), vec!["[id].tsx".into()]).unwrap();
        assert_eq!(git_status(r.clone()).staged.len(), 1);
        git_unstage(r.clone(), vec!["[id].tsx".into()]).unwrap();
        git_discard(r, "[id].tsx".into()).unwrap();
        assert_eq!(std::fs::read_to_string(repo.join("[id].tsx")).unwrap(), "old\n");
        assert_eq!(std::fs::read_to_string(repo.join("i.tsx")).unwrap(), "new\n");
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[cfg(unix)]
    #[test]
    fn nothing_from_an_untrusted_folder_runs() {
        use std::os::unix::fs::PermissionsExt;
        let outer = temp_repo("trust");
        let repo = outer.join("untrusted");
        std::fs::create_dir_all(&repo).unwrap();
        let ran = outer.join("ran");
        let script = outer.join("hook.sh");
        std::fs::write(&script, format!("#!/bin/sh\ntouch '{}'\n", ran.display())).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        for args in [vec!["init", "-q"], vec!["config", "core.fsmonitor", script.to_str().unwrap()]] {
            assert!(Command::new("git").arg("-C").arg(&repo).args(args).status().unwrap().success());
        }
        std::fs::write(repo.join("a.txt"), "a").unwrap();
        let r = repo.to_string_lossy().into_owned();
        assert!(!git_status(r.clone()).is_repo);
        assert!(git_stage(r.clone(), vec!["a.txt".into()]).is_err());
        assert!(git_history(r.clone(), None, None, None).commits.is_empty());
        assert!(crate::commands::fs::build_tree(&repo).iter().any(|e| e.rel == "a.txt"));
        assert!(crate::commands::editor::format_document(r, "a.py".into(), "x=1".into(), None, None, None).is_err());
        assert!(!ran.exists());
        // The script does run once Git is let in, so the checks above mean something.
        let _ = Command::new("git").arg("-C").arg(&repo).args(["status"]).output();
        assert!(ran.exists());
        let _ = std::fs::remove_dir_all(&outer);
    }

    #[test]
    fn single_lines_can_be_staged_unstaged_and_discarded() {
        let repo = temp_repo("lines");
        let root = repo.to_string_lossy().into_owned();
        write_commit(&repo, &root, "a.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\n", "base");
        std::fs::write(repo.join("a.txt"), "one\n2\n3\n4\n5\n6\n7\n8\nnine\nten\n").unwrap();
        let pick = |patch: &str, wanted: &[&str]| -> Vec<usize> {
            patch.lines().enumerate().filter(|(_, l)| wanted.contains(l)).map(|(i, _)| i).collect()
        };
        let apply = |staged, discard, wanted: &[&str]| {
            let patch = git_diff(root.clone(), "a.txt".into(), staged).unwrap();
            git_apply_lines(root.clone(), "a.txt".into(), staged, discard, pick(&patch, wanted), patch)
        };
        let index = || git_file_at_rev(root.clone(), "".into(), "a.txt".into()).unwrap().unwrap();
        apply(false, false, &["-9", "+nine", "+ten"]).unwrap();
        assert_eq!(index(), "1\n2\n3\n4\n5\n6\n7\n8\nnine\nten\n");
        apply(true, false, &["+ten"]).unwrap();
        assert_eq!(index(), "1\n2\n3\n4\n5\n6\n7\n8\nnine\n");
        apply(false, true, &["-1", "+one"]).unwrap();
        assert_eq!(std::fs::read_to_string(repo.join("a.txt")).unwrap(), "1\n2\n3\n4\n5\n6\n7\n8\nnine\nten\n");
        assert!(git_apply_lines(root.clone(), "a.txt".into(), false, false, vec![5], "stale".into()).is_err());
        // Taking one line back out of a file that was staged as new.
        std::fs::write(repo.join("new.txt"), "x\ny\n").unwrap();
        git_stage(root.clone(), vec!["new.txt".into()]).unwrap();
        let patch = git_diff(root.clone(), "new.txt".into(), true).unwrap();
        git_apply_lines(root.clone(), "new.txt".into(), true, false, pick(&patch, &["+y"]), patch).unwrap();
        assert_eq!(git_file_at_rev(root.clone(), "".into(), "new.txt".into()).unwrap().unwrap(), "x\n");
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn subfolders_worktrees_and_renames_report_usable_paths() {
        let repo = temp_repo("paths");
        let root = repo.to_string_lossy().into_owned();
        std::fs::create_dir_all(repo.join("sub/deep")).unwrap();
        write_commit(&repo, &root, "sub/a.txt", "alpha\nbeta\ngamma\n", "base");
        write_commit(&repo, &root, "top.txt", "top\n", "top");
        std::fs::write(repo.join("sub/a.txt"), "changed\n").unwrap();
        std::fs::write(repo.join("top.txt"), "changed\n").unwrap();
        std::fs::write(repo.join("sub/deep/new.txt"), "new\n").unwrap();
        let sub = repo.join("sub").to_string_lossy().into_owned();
        let status = git_status(sub.clone());
        let rels: Vec<_> = status.unstaged.iter().map(|c| c.rel.as_str()).collect();
        assert_eq!(rels, ["a.txt", "../top.txt", "deep/new.txt"]);
        git_stage(sub.clone(), vec!["a.txt".into(), "../top.txt".into()]).unwrap();
        git_commit(sub.clone(), "both".into(), false).unwrap();
        assert_eq!(git_file_at_rev(sub, "HEAD".into(), "a.txt".into()).unwrap().unwrap(), "changed\n");

        assert!(run_git(&repo, &["mv", "sub/a.txt", "sub/b.txt"]).status.success());
        git_unstage(root.clone(), vec!["sub/b.txt".into()]).unwrap();
        assert!(git_status(root.clone()).staged.is_empty(), "both halves of the rename are unstaged");

        git_commit(root.clone(), "".into(), true).unwrap();
        assert_eq!(git_head_message(root.clone()).unwrap(), "both");
        assert!(run_git(&repo, &["checkout", "-q", "-f", "main"]).status.success());
        let tree = repo.join("wt");
        assert!(run_git(&repo, &["worktree", "add", "-q", "-b", "other", &tree.to_string_lossy(), "HEAD~1"]).status.success());
        let wt = tree.to_string_lossy().into_owned();
        write_commit(&tree, &wt, "top.txt", "conflict\n", "other");
        assert!(git_merge(wt.clone(), "main".into()).is_err());
        assert_eq!(git_status(wt.clone()).operation, "merge");
        git_resolve_conflict(wt.clone(), "top.txt".into(), "both".into()).unwrap();
        assert_eq!(std::fs::read_to_string(tree.join("top.txt")).unwrap(), "conflict\nchanged\n");
        git_continue(wt.clone()).unwrap();
        assert_eq!(git_status(wt).operation, "");
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn interactive_rebase_pauses_for_the_todo_to_be_edited() {
        let repo = temp_repo("irebase");
        let root = repo.to_string_lossy().into_owned();
        for name in ["base", "one", "two"] {
            write_commit(&repo, &root, &format!("{name}.txt"), "x\n", name);
        }
        git_rebase_interactive(root.clone(), "HEAD~2".into()).unwrap();
        let status = git_status(root.clone());
        assert_eq!(status.operation, "rebase-interactive");
        let todo: Vec<String> = status.rebase_todo.into_iter().filter(|l| !l.contains("one")).collect();
        assert!(todo.iter().any(|l| l.contains("two")));
        git_write_rebase_todo(root.clone(), todo).unwrap();
        git_continue(root.clone()).unwrap();
        let subjects: Vec<_> = git_history(root.clone(), None, None, None).commits.into_iter().map(|c| c.subject).collect();
        assert_eq!(subjects, ["two", "base"]);
        git_create_branch(root.clone(), "topic".into(), None, None).unwrap();
        git_rename_branch(root.clone(), "topic".into(), "renamed".into()).unwrap();
        git_checkout(root.clone(), "main".into()).unwrap();
        git_delete_branch(root.clone(), "renamed".into(), false).unwrap();
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn status_stage_commit_and_history_flow() {
        let repo = temp_repo("flow");
        let root = repo.to_string_lossy().into_owned();
        assert!(git_status(root.clone()).is_repo);
        std::fs::write(repo.join("alpha.txt"), "one\n").unwrap();
        let status = git_status(root.clone());
        assert_eq!(status.unstaged.len(), 1);
        assert_eq!(status.unstaged[0].rel, "alpha.txt");
        git_stage(root.clone(), vec!["alpha.txt".into()]).unwrap();
        let status = git_status(root.clone());
        assert_eq!(status.staged.len(), 1);
        git_commit(root.clone(), "Initial commit".into(), false).unwrap();
        let status = git_status(root.clone());
        assert!(status.staged.is_empty());
        let history = git_history(root.clone(), None, None, None);
        assert_eq!(history.commits.len(), 1);
        assert_eq!(history.commits[0].subject, "Initial commit");
        std::fs::write(repo.join("alpha.txt"), "two\n").unwrap();
        let diff = git_diff(root.clone(), "alpha.txt".into(), false).unwrap();
        assert!(diff.contains("-one") && diff.contains("+two"));
        git_stage(root.clone(), vec!["alpha.txt".into()]).unwrap();
        git_commit(root.clone(), "Second commit".into(), false).unwrap();
        let search = git_history(root.clone(), Some("first".into()), None, None);
        assert_eq!(search.commits.len(), 0);
        let search = git_history(root.clone(), Some("second".into()), None, None);
        assert_eq!(search.commits.len(), 1);
        let detail = git_commit_detail(root.clone(), search.commits[0].hash.clone()).unwrap();
        assert!(detail.patch.contains("+two"));
        let blame = git_blame(root, "alpha.txt".into()).unwrap();
        assert_eq!(blame.len(), 1);
        assert_eq!(blame[0].summary, "Second commit");
        let _ = std::fs::remove_dir_all(&repo);
    }

    fn write_commit(repo: &std::path::Path, root: &str, rel: &str, content: &str, msg: &str) {
        std::fs::write(repo.join(rel), content).unwrap();
        git_stage(root.to_string(), vec![rel.to_string()]).unwrap();
        git_commit(root.to_string(), msg.to_string(), false).unwrap();
    }

    #[test]
    fn branches_start_anywhere_with_or_without_switching() {
        let repo = temp_repo("new-branch");
        let root = repo.to_string_lossy().into_owned();
        write_commit(&repo, &root, "a.txt", "1\n", "First");
        let first = git_stdout(&repo, &["rev-parse", "HEAD"]).unwrap().trim().to_string();
        write_commit(&repo, &root, "a.txt", "2\n", "Second");
        git_stdout(&repo, &["update-ref", "refs/remotes/origin/topic", &first]).unwrap();
        let at = |name: &str| git_stdout(&repo, &["rev-parse", name]).unwrap().trim().to_string();

        git_create_branch(root.clone(), "stay".into(), Some(first.clone()), Some(false)).unwrap();
        assert_eq!(git_status(root.clone()).branch, "main");
        assert_eq!(at("stay"), first);

        git_create_branch(root.clone(), "mine".into(), Some("origin/topic".into()), Some(true)).unwrap();
        assert_eq!(git_status(root.clone()).branch, "mine");
        assert_eq!(at("HEAD"), first);
        assert!(git_stdout(&repo, &["rev-parse", "mine@{u}"]).is_none(), "it does not track the branch it started from");

        assert!(git_create_branch(root.clone(), "stay".into(), None, None).is_err());
        assert!(git_create_branch(root.clone(), "--detach".into(), None, None).is_err());
        assert!(git_create_branch(root.clone(), "x".into(), Some("--force".into()), None).is_err());
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn branch_create_checkout_merge_conflict_continue_and_abort() {
        let repo = temp_repo("conflict");
        let root = repo.to_string_lossy().into_owned();
        write_commit(&repo, &root, "shared.txt", "base\n", "Base");
        git_create_branch(root.clone(), "feature".into(), None, None).unwrap();
        assert_eq!(git_status(root.clone()).branch, "feature");
        write_commit(&repo, &root, "feature.txt", "feature\n", "Feature file");
        git_checkout(root.clone(), "main".into()).unwrap();
        assert_eq!(git_status(root.clone()).branch, "main");
        git_merge(root.clone(), "feature".into()).unwrap();
        assert!(repo.join("feature.txt").is_file());

        git_create_branch(root.clone(), "conflict-a".into(), None, None).unwrap();
        write_commit(&repo, &root, "shared.txt", "left\n", "Left side");
        git_checkout(root.clone(), "main".into()).unwrap();
        write_commit(&repo, &root, "shared.txt", "right\n", "Right side");
        let failure = git_merge(root.clone(), "conflict-a".into()).unwrap_err();
        assert!(failure.guidance.contains("Resolve"));
        assert!(failure.recovery.contains(&"continue".to_string()));
        let status = git_status(root.clone());
        assert_eq!(status.operation, "merge");
        assert!(status.conflicts.iter().any(|c| c.rel == "shared.txt"));
        std::fs::write(repo.join("shared.txt"), "resolved\n").unwrap();
        git_stage(root.clone(), vec!["shared.txt".into()]).unwrap();
        git_continue(root.clone()).unwrap();
        let status = git_status(root.clone());
        assert_eq!(status.operation, "");
        assert!(status.conflicts.is_empty());
        assert_eq!(std::fs::read_to_string(repo.join("shared.txt")).unwrap(), "resolved\n");

        git_create_branch(root.clone(), "conflict-b".into(), None, None).unwrap();
        write_commit(&repo, &root, "shared.txt", "b-side\n", "B side");
        git_checkout(root.clone(), "main".into()).unwrap();
        write_commit(&repo, &root, "shared.txt", "main-side\n", "Main side");
        assert!(git_merge(root.clone(), "conflict-b".into()).is_err());
        assert_eq!(git_status(root.clone()).operation, "merge");
        git_abort(root.clone()).unwrap();
        assert_eq!(git_status(root.clone()).operation, "");
        assert_eq!(std::fs::read_to_string(repo.join("shared.txt")).unwrap(), "main-side\n");
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn rebase_conflict_can_be_aborted_and_rebased_after_resolution() {
        let repo = temp_repo("rebase");
        let root = repo.to_string_lossy().into_owned();
        write_commit(&repo, &root, "shared.txt", "base\n", "Base");
        git_create_branch(root.clone(), "work".into(), None, None).unwrap();
        write_commit(&repo, &root, "shared.txt", "work\n", "Work change");
        git_checkout(root.clone(), "main".into()).unwrap();
        write_commit(&repo, &root, "shared.txt", "main\n", "Main change");
        git_checkout(root.clone(), "work".into()).unwrap();
        assert!(git_rebase(root.clone(), "main".into()).is_err());
        let status = git_status(root.clone());
        assert!(status.operation.starts_with("rebase"), "operation was {}", status.operation);
        assert!(status.conflicts.iter().any(|c| c.rel == "shared.txt"));
        git_abort(root.clone()).unwrap();
        assert_eq!(git_status(root.clone()).operation, "");
        assert_eq!(git_status(root.clone()).branch, "work");
        assert_eq!(std::fs::read_to_string(repo.join("shared.txt")).unwrap(), "work\n");
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn cherry_pick_and_revert_update_working_tree() {
        let repo = temp_repo("pick");
        let root = repo.to_string_lossy().into_owned();
        write_commit(&repo, &root, "base.txt", "base\n", "Base");
        git_create_branch(root.clone(), "feature".into(), None, None).unwrap();
        write_commit(&repo, &root, "picked.txt", "picked\n", "Add picked file");
        let feature_hash = git_history(root.clone(), None, None, Some(1)).commits[0].hash.clone();
        git_checkout(root.clone(), "main".into()).unwrap();
        git_cherry_pick(root.clone(), feature_hash).unwrap();
        assert_eq!(std::fs::read_to_string(repo.join("picked.txt")).unwrap(), "picked\n");
        let head = git_history(root.clone(), None, None, Some(1)).commits[0].hash.clone();
        git_revert(root.clone(), head).unwrap();
        assert!(!repo.join("picked.txt").exists());
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn classify_errors_provides_recovery() {
        let (g, r) = classify_git_failure("CONFLICT (content): Merge conflict in a.txt", "Merge failed");
        assert!(g.contains("Resolve"));
        assert!(r.contains(&"continue".to_string()));
        let (g, r) = classify_git_failure("fatal: Not possible to fast-forward, aborting.", "Pull failed");
        assert!(g.contains("diverged"));
        assert!(r.contains(&"pull-rebase".to_string()));
        let (g, r) = classify_git_failure("remote: CONFLICT ignored\n ! [rejected] main -> main (fetch first)", "Push failed");
        assert!(g.contains("server has commits"));
        assert_eq!(r, ["pull-rebase-push", "pull-merge-push"]);
        let (g, r) = classify_git_failure("ssh: Could not resolve hostname x: nodename\nfatal: Could not read from remote repository.", "Fetch failed");
        assert!(g.contains("could not be reached"), "{g}");
        assert_eq!(r, ["retry"]);
        let (g, r) = classify_git_failure("@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @\nHost key verification failed.", "Push failed");
        assert!(g.contains("intercepting") && r.is_empty());
        let (g, _) = classify_git_failure("Host key verification failed.", "Push failed");
        assert!(g.contains("ssh"));
        for (raw, says) in [
            ("fatal: 'a b' is not a valid branch name", "not allowed"),
            ("fatal: a branch named 'x' already exists", "already a branch"),
            ("fatal: Unable to create '/r/.git/index.lock': File exists.", "Another Git program"),
            ("Author identity unknown\n\n*** Please tell me who you are.", "who you are"),
            ("Could not run git: No such file or directory (os error 2)", "installed"),
        ] {
            let (g, _) = classify_git_failure(raw, "Commit failed");
            assert!(g.contains(says), "{raw}: {g}");
        }
        let (g, _) = classify_git_failure("fatal: Authentication failed for 'https://example.com'", "Push failed");
        assert!(g.contains("authenticate"));
    }
}
