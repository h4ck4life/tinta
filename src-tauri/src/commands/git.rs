//! Git integration commands. All operations shell out to the user's `git` binary.

use std::path::Path;
use std::process::Command;

use serde::Serialize;

use crate::commands::fs::is_git_repo;
use crate::paths;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitFailure {
    pub message: String,
    pub stderr: String,
    pub guidance: String,
    pub recovery: Vec<String>,
}

impl GitFailure {
    fn from_output(context: &str, out: &std::process::Output) -> Self {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let raw = if stderr.is_empty() { stdout.clone() } else { stderr.clone() };
        let (guidance, recovery) = classify_git_failure(&raw, context);
        let message = if raw.is_empty() {
            format!("{context} failed with status {}", out.status)
        } else {
            format!("{context}: {}", raw.lines().next().unwrap_or(&raw))
        };
        GitFailure { message, stderr: if stderr.is_empty() { stdout } else { stderr }, guidance, recovery }
    }
}

pub fn classify_git_failure(raw: &str, context: &str) -> (String, Vec<String>) {
    let lower = raw.to_lowercase();
    let mentions_conflict = lower.contains("conflict")
        || lower.contains("could not apply")
        || lower.contains("needs merge")
        || lower.contains("unmerged paths")
        || lower.contains("you have not concluded your merge");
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
            "The branches diverged. Pull with rebase or merge to reconcile them.".into(),
            vec!["pull-rebase".into(), "pull-merge".into()],
        );
    }
    if lower.contains("fetch first") || lower.contains("non-fast-forward") || lower.contains("updates were rejected") {
        return (
            "The remote has commits you do not have. Pull with rebase, then push again.".into(),
            vec!["pull-rebase".into(), "pull-merge".into()],
        );
    }
    if lower.contains("authentication failed")
        || lower.contains("permission denied")
        || lower.contains("could not read username")
        || lower.contains("could not read password")
        || lower.contains("terminal prompts disabled")
    {
        return (
            "Git could not authenticate. Check your credentials, SSH keys or remote URL.".into(),
            vec!["retry".into()],
        );
    }
    if lower.contains("please commit your changes")
        || lower.contains("would be overwritten")
        || lower.contains("your local changes")
        || lower.contains("cannot pull with rebase")
    {
        return (
            "Commit or stash your local changes before running this Git operation.".into(),
            vec!["commit".into(), "retry".into()],
        );
    }
    if lower.contains("no configured push option validation") || lower.contains("push option") {
        return (
            "The remote server rejected the push option.".into(),
            vec!["retry".into()],
        );
    }
    let _ = context;
    (String::new(), Vec::new())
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
}

#[derive(Clone, Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct GitStatus {
    pub is_repo: bool,
    pub branch: String,
    pub detached: bool,
    pub ahead: u32,
    pub behind: u32,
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

fn run_git(root: &Path, args: &[&str]) -> std::process::Output {
    match Command::new("git").arg("-C").arg(root).args(args).output() {
        Ok(out) => out,
        Err(e) => {
            let mut fail = Command::new("git").arg("--definitely-invalid-flag").output();
            if fail.is_err() {
                #[cfg(unix)]
                {
                    fail = Command::new("false").output();
                }
                #[cfg(windows)]
                {
                    fail = Command::new("cmd").args(["/C", "exit", "1"]).output();
                }
            }
            match fail {
                Ok(mut out) => {
                    out.stdout.clear();
                    out.stderr = format!("Could not run git: {e}").into_bytes();
                    out
                }
                Err(err) => panic!("unable to create failed process status: {err}"),
            }
        }
    }
}

fn git_stdout(root: &Path, args: &[&str]) -> Option<String> {
    let out = run_git(root, args);
    if out.status.success() {
        Some(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        None
    }
}

fn action_result(root: &str, args: &[&str], context: &str) -> Result<GitActionResult, GitFailure> {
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

fn parse_status(root: &Path) -> (String, bool, u32, u32, Vec<GitChange>) {
    let out = run_git(root, &["status", "--porcelain=v1", "-b", "-z"]);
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
    while let Some(item) = parts.next() {
        if item.is_empty() {
            continue;
        }
        if first && item.starts_with("## ") {
            first = false;
            let header = &item[3..];
            if header.starts_with("HEAD (no branch)") {
                detached = true;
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
        let rel = item[3..].replace('\\', "/");
        let mut old_rel = None;
        let mut change_rel = rel.clone();
        if xy.starts_with('R') || xy.starts_with('C') {
            if let Some(old) = parts.next() {
                old_rel = Some(old.replace('\\', "/"));
                // In porcelain -z, the order is "XY new\0old\0": item holds new, next holds old.
            }
        } else if xy.ends_with('R') || xy.ends_with('C') {
            if let Some(new_rel) = parts.next() {
                change_rel = new_rel.replace('\\', "/");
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
            staged: staged || (x == '?' && false),
            unstaged,
            conflicted,
        });
    }
    (branch, detached, ahead, behind, changes)
}

fn list_branches(root: &Path) -> Vec<GitBranch> {
    let mut branches = Vec::new();
    if let Some(out) = git_stdout(root, &["branch", "--format=%(refname:short)%09%(HEAD)%09%(objectname:short)%09%(subject)"]) {
        for line in out.lines() {
            let parts: Vec<&str> = line.splitn(4, '\t').collect();
            if parts.len() < 4 {
                continue;
            }
            branches.push(GitBranch {
                name: parts[0].to_string(),
                current: parts[1].trim() == "*",
                short_hash: parts[2].to_string(),
                subject: parts[3].to_string(),
            });
        }
    }
    branches
}

fn detect_operation(root: &Path) -> (String, Vec<String>) {
    let git_dir = root.join(".git");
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

#[tauri::command]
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
    let (operation, todo) = detect_operation(&root_path);
    status.operation = operation;
    status.rebase_todo = todo;
    status.changes = changes;
    status
}

#[tauri::command]
pub fn git_diff(root: String, rel: String, staged: bool) -> Result<String, GitFailure> {
    let root_path = paths::canonicalize(&root);
    let rel_norm = rel.replace('\\', "/");
    let args: Vec<&str> = if staged {
        vec!["diff", "--cached", "--no-color", "--", &rel_norm]
    } else {
        vec!["diff", "--no-color", "--", &rel_norm]
    };
    let out = run_git(&root_path, &args);
    if !out.status.success() {
        return Err(GitFailure::from_output("Diff failed", &out));
    }
    let mut patch = String::from_utf8_lossy(&out.stdout).into_owned();
    if patch.trim().is_empty() && !staged {
        // Untracked file: synthesize a unified diff against /dev/null.
        let path = root_path.join(&rel_norm);
        if path.is_file() {
            if let Ok(text) = std::fs::read_to_string(&path) {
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

#[tauri::command]
pub fn git_diff_all(root: String, staged: bool) -> Result<String, GitFailure> {
    let root_path = paths::canonicalize(&root);
    let args: Vec<&str> = if staged {
        vec!["diff", "--cached", "--no-color"]
    } else {
        vec!["diff", "--no-color"]
    };
    let out = run_git(&root_path, &args);
    if !out.status.success() {
        return Err(GitFailure::from_output("Diff failed", &out));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[tauri::command]
pub fn git_stage(root: String, rels: Vec<String>) -> Result<GitActionResult, GitFailure> {
    let mut args = vec!["add", "--"];
    let normalized: Vec<String> = rels.iter().map(|r| r.replace('\\', "/")).collect();
    for rel in &normalized {
        args.push(rel);
    }
    action_result(&root, &args, "Stage failed")
}

#[tauri::command]
pub fn git_unstage(root: String, rels: Vec<String>) -> Result<GitActionResult, GitFailure> {
    let normalized: Vec<String> = rels.iter().map(|r| r.replace('\\', "/")).collect();
    let mut args = vec!["restore", "--staged", "--"];
    for rel in &normalized {
        args.push(rel);
    }
    let root_path = paths::canonicalize(&root);
    let out = run_git(&root_path, &args);
    if out.status.success() {
        return Ok(GitActionResult { ok: true, output: String::from_utf8_lossy(&out.stdout).trim().to_string() });
    }
    // Unborn HEAD has nothing to restore from; fall back to `git rm --cached`.
    let mut rm_args = vec!["rm", "--cached", "--"];
    for rel in &normalized {
        rm_args.push(rel);
    }
    action_result(&root, &rm_args, "Unstage failed")
}

#[tauri::command]
pub fn git_discard(root: String, rel: String) -> Result<GitActionResult, GitFailure> {
    let rel_norm = rel.replace('\\', "/");
    let root_path = paths::canonicalize(&root);
    let out = run_git(&root_path, &["restore", "--worktree", "--", &rel_norm]);
    if out.status.success() {
        return Ok(GitActionResult { ok: true, output: String::from_utf8_lossy(&out.stdout).into_owned() });
    }
    action_result(&root, &["checkout", "--", &rel_norm], "Discard failed")
}

#[tauri::command]
pub fn git_commit(root: String, message: String, amend: bool) -> Result<GitActionResult, GitFailure> {
    let mut args = vec!["commit"];
    if amend {
        args.push("--amend");
    }
    if !message.trim().is_empty() {
        args.push("-m");
        args.push(message.trim());
    }
    action_result(&root, &args, "Commit failed")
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

#[tauri::command]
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

#[tauri::command]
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
    let patch = git_stdout(&root_path, &["show", "--no-color", "--format=", &hash]).unwrap_or_default();
    let mut files = Vec::new();
    if let Some(names) = git_stdout(
        &root_path,
        &["diff-tree", "--no-commit-id", "--name-status", "-r", "-z", "--root", &hash],
    ) {
        let parts: Vec<&str> = names.split('\0').filter(|s| !s.is_empty()).collect();
        let mut i = 0;
        while i < parts.len() {
            let status = parts[i];
            if status.starts_with('R') || status.starts_with('C') {
                if i + 2 < parts.len() {
                    files.push(GitChange {
                        rel: parts[i + 2].to_string(),
                        old_rel: Some(parts[i + 1].to_string()),
                        status: status.chars().next().unwrap_or('M').to_string(),
                        staged: true,
                        unstaged: false,
                        conflicted: false,
                    });
                }
                i += 3;
            } else {
                if i + 1 < parts.len() {
                    files.push(GitChange {
                        rel: parts[i + 1].to_string(),
                        old_rel: None,
                        status: status.chars().next().unwrap_or('M').to_string(),
                        staged: true,
                        unstaged: false,
                        conflicted: false,
                    });
                }
                i += 2;
            }
        }
    }
    Ok(GitCommitDetail { commit, patch, files })
}

#[tauri::command]
pub fn git_commit_file_diff(root: String, hash: String, rel: String) -> Result<String, GitFailure> {
    let root_path = paths::canonicalize(&root);
    let out = run_git(&root_path, &["show", "--no-color", "--format=", &hash, "--", &rel]);
    if !out.status.success() {
        return Err(GitFailure::from_output("Could not load file diff", &out));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[tauri::command]
pub fn git_file_at_rev(root: String, rev: String, rel: String) -> Result<Option<String>, GitFailure> {
    let root_path = paths::canonicalize(&root);
    let spec = format!("{rev}:{rel}");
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

#[tauri::command]
pub fn git_file_history(root: String, rel: String, limit: Option<usize>) -> Vec<GitCommit> {
    let root_path = paths::canonicalize(&root);
    let n = format!("-n{}", limit.unwrap_or(100));
    let out = run_git(&root_path, &["log", LOG_FORMAT, &n, "--", &rel]);
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout).lines().filter_map(parse_commit_record).collect()
}

#[tauri::command]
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
    for line in text.lines() {
        if let Some(content) = line.strip_prefix('\t') {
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
            author.clear();
            timestamp = 0;
            summary.clear();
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

#[tauri::command]
pub fn git_branches(root: String) -> Vec<GitBranch> {
    list_branches(&paths::canonicalize(&root))
}

#[tauri::command]
pub fn git_checkout(root: String, branch: String) -> Result<GitActionResult, GitFailure> {
    action_result(&root, &["checkout", &branch], "Checkout failed")
}

#[tauri::command]
pub fn git_create_branch(root: String, name: String) -> Result<GitActionResult, GitFailure> {
    action_result(&root, &["checkout", "-b", &name], "Create branch failed")
}

#[tauri::command]
pub fn git_fetch(root: String) -> Result<GitActionResult, GitFailure> {
    action_result(&root, &["fetch", "--prune"], "Fetch failed")
}

#[tauri::command]
pub fn git_pull(root: String, mode: Option<String>) -> Result<GitActionResult, GitFailure> {
    match mode.as_deref().unwrap_or("ff-only") {
        "rebase" => action_result(&root, &["pull", "--rebase"], "Pull failed"),
        "merge" => action_result(&root, &["pull", "--no-rebase"], "Pull failed"),
        _ => action_result(&root, &["pull", "--ff-only"], "Pull failed"),
    }
}

#[tauri::command]
pub fn git_push(root: String, options: Option<String>) -> Result<GitActionResult, GitFailure> {
    let mut args: Vec<String> = vec!["push".into()];
    if let Some(opts) = options {
        for opt in opts.split_whitespace() {
            args.push(format!("-o{opt}"));
        }
    }
    let arg_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    action_result(&root, &arg_refs, "Push failed")
}

#[tauri::command]
pub fn git_merge(root: String, branch: String) -> Result<GitActionResult, GitFailure> {
    action_result(&root, &["merge", &branch], "Merge failed")
}

#[tauri::command]
pub fn git_rebase(root: String, onto: String) -> Result<GitActionResult, GitFailure> {
    action_result(&root, &["rebase", &onto], "Rebase failed")
}

#[tauri::command]
pub fn git_cherry_pick(root: String, hash: String) -> Result<GitActionResult, GitFailure> {
    action_result(&root, &["cherry-pick", &hash], "Cherry-pick failed")
}

#[tauri::command]
pub fn git_revert(root: String, hash: String) -> Result<GitActionResult, GitFailure> {
    action_result(&root, &["revert", "--no-edit", &hash], "Revert failed")
}

#[tauri::command]
pub fn git_continue(root: String) -> Result<GitActionResult, GitFailure> {
    let root_path = paths::canonicalize(&root);
    let (operation, _) = detect_operation(&root_path);
    let env_args = match operation.as_str() {
        "merge" => vec!["commit", "--no-edit"],
        "cherry-pick" => vec!["cherry-pick", "--continue"],
        "revert" => vec!["revert", "--continue"],
        _ => vec!["rebase", "--continue"],
    };
    let out = Command::new("git")
        .arg("-C")
        .arg(&root_path)
        .args(&env_args)
        .env("GIT_EDITOR", "true")
        .output()
        .map_err(|e| GitFailure { message: format!("Could not run git: {e}"), stderr: String::new(), guidance: String::new(), recovery: Vec::new() })?;
    if out.status.success() {
        Ok(GitActionResult { ok: true, output: String::from_utf8_lossy(&out.stdout).trim().to_string() })
    } else {
        Err(GitFailure::from_output("Continue failed", &out))
    }
}

#[tauri::command]
pub fn git_abort(root: String) -> Result<GitActionResult, GitFailure> {
    let root_path = paths::canonicalize(&root);
    let (operation, _) = detect_operation(&root_path);
    let args = match operation.as_str() {
        "merge" => vec!["merge", "--abort"],
        "cherry-pick" => vec!["cherry-pick", "--abort"],
        "revert" => vec!["revert", "--abort"],
        _ => vec!["rebase", "--abort"],
    };
    action_result(&root, &args, "Abort failed")
}

#[tauri::command]
pub fn git_rebase_todo(root: String) -> Vec<String> {
    let root_path = paths::canonicalize(&root);
    detect_operation(&root_path).1
}

#[tauri::command]
pub fn git_write_rebase_todo(root: String, lines: Vec<String>) -> Result<(), GitFailure> {
    let root_path = paths::canonicalize(&root);
    let git_dir = root_path.join(".git");
    let todo = if git_dir.join("rebase-merge/git-rebase-todo").exists() {
        git_dir.join("rebase-merge/git-rebase-todo")
    } else {
        git_dir.join("rebase-apply/git-rebase-todo")
    };
    if todo.parent().is_none_or(|p| !p.is_dir()) {
        return Err(GitFailure {
            message: "No interactive rebase is in progress".into(),
            stderr: String::new(),
            guidance: "Start an interactive rebase first.".into(),
            recovery: Vec::new(),
        });
    }
    std::fs::write(&todo, lines.join("\n") + "\n").map_err(|e| GitFailure {
        message: format!("Could not update rebase todo: {e}"),
        stderr: e.to_string(),
        guidance: String::new(),
        recovery: Vec::new(),
    })
}

#[tauri::command]
pub fn git_rev_parse(root: String, rev: String) -> Option<String> {
    git_stdout(&paths::canonicalize(&root), &["rev-parse", "--verify", &rev]).map(|s| s.trim().to_string())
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
        for (k, v) in [("user.name", "Tinta Test"), ("user.email", "tinta@example.com")] {
            let _ = Command::new("git").arg("-C").arg(&dir).args(["config", k, v]).status();
        }
        dir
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
    fn branch_create_checkout_merge_conflict_continue_and_abort() {
        let repo = temp_repo("conflict");
        let root = repo.to_string_lossy().into_owned();
        write_commit(&repo, &root, "shared.txt", "base\n", "Base");
        git_create_branch(root.clone(), "feature".into()).unwrap();
        assert_eq!(git_status(root.clone()).branch, "feature");
        write_commit(&repo, &root, "feature.txt", "feature\n", "Feature file");
        git_checkout(root.clone(), "main".into()).unwrap();
        assert_eq!(git_status(root.clone()).branch, "main");
        git_merge(root.clone(), "feature".into()).unwrap();
        assert!(repo.join("feature.txt").is_file());

        git_create_branch(root.clone(), "conflict-a".into()).unwrap();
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

        git_create_branch(root.clone(), "conflict-b".into()).unwrap();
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
        git_create_branch(root.clone(), "work".into()).unwrap();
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
        git_create_branch(root.clone(), "feature".into()).unwrap();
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

    fn git_ok(dir: &std::path::Path, args: &[&str]) {
        let out = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}\n{}",
            args,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn fetch_pull_and_push_roundtrip_with_local_origin() {
        let base = std::env::temp_dir().join(format!(
            "tinta-remote-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let origin = base.join("origin.git");
        let a = base.join("a");
        let b = base.join("b");
        let _ = Command::new("git").args(["init", "--bare", "-q", "-b", "main"]).arg(&origin).status();
        git_ok(&base, &["clone", origin.to_str().unwrap(), a.to_str().unwrap()]);
        let _ = Command::new("git").arg("-C").arg(&a).args(["config", "user.name", "A"]).status();
        let _ = Command::new("git").arg("-C").arg(&a).args(["config", "user.email", "a@example.com"]).status();
        let root_a = a.to_string_lossy().into_owned();
        write_commit(&a, &root_a, "file.txt", "one\n", "Initial");
        git_ok(&a, &["push", "-u", "origin", "main"]);
        git_ok(&base, &["clone", origin.to_str().unwrap(), b.to_str().unwrap()]);
        let _ = Command::new("git").arg("-C").arg(&b).args(["config", "user.name", "B"]).status();
        let _ = Command::new("git").arg("-C").arg(&b).args(["config", "user.email", "b@example.com"]).status();
        let root_b = b.to_string_lossy().into_owned();
        write_commit(&b, &root_b, "file.txt", "two\n", "From B");
        git_ok(&b, &["push", "origin", "main"]);

        git_fetch(root_a.clone()).unwrap();
        let status_after_fetch = git_status(root_a.clone());
        assert_eq!(status_after_fetch.behind, 1);
        git_pull(root_a.clone(), Some("ff-only".into())).unwrap();
        assert_eq!(std::fs::read_to_string(a.join("file.txt")).unwrap(), "two\n");
        assert_eq!(git_status(root_a.clone()).behind, 0);

        write_commit(&a, &root_a, "file.txt", "three\n", "From A");
        git_push(root_a.clone(), None).unwrap();
        let origin_head = Command::new("git")
            .arg("-C")
            .arg(&origin)
            .args(["rev-parse", "main"])
            .output()
            .unwrap();
        let local_head = Command::new("git").arg("-C").arg(&a).args(["rev-parse", "HEAD"]).output().unwrap();
        assert_eq!(origin_head.stdout, local_head.stdout);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn classify_errors_provides_recovery() {
        let (g, r) = classify_git_failure("CONFLICT (content): Merge conflict in a.txt", "Merge failed");
        assert!(g.contains("Resolve"));
        assert!(r.contains(&"continue".to_string()));
        let (g, r) = classify_git_failure("fatal: Not possible to fast-forward, aborting.", "Pull failed");
        assert!(g.contains("diverged"));
        assert!(r.contains(&"pull-rebase".to_string()));
        let (g, _) = classify_git_failure("fatal: Authentication failed for 'https://example.com'", "Push failed");
        assert!(g.contains("authenticate"));
    }
}

/// Diffs two revisions (or a revision against the working tree when `to` is omitted).
#[tauri::command]
pub fn git_diff_range(
    root: String,
    from: String,
    to: Option<String>,
    rel: Option<String>,
) -> Result<String, GitFailure> {
    let root_path = paths::canonicalize(&root);
    let mut args: Vec<&str> = vec!["diff", "--no-color", &from];
    if let Some(to) = to.as_deref() {
        if !to.is_empty() {
            args.push(to);
        }
    }
    if let Some(rel) = rel.as_deref() {
        if !rel.is_empty() {
            args.push("--");
            args.push(rel);
        }
    }
    let out = run_git(&root_path, &args);
    if !out.status.success() {
        return Err(GitFailure::from_output("Diff failed", &out));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}
