//! Fetch, pull and push: the Git commands that talk to a server, so they can take long, be cancelled,
//! and fail in ways that need explaining.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;

use super::git::{action_result, could_not_run, git_command, git_stdout, parse_status, GitActionResult, GitFailure};
use crate::paths;

/// The running command of each folder, with the flag that stops it.
static RUNNING: Mutex<BTreeMap<PathBuf, Arc<AtomicBool>>> = Mutex::new(BTreeMap::new());

fn running() -> std::sync::MutexGuard<'static, BTreeMap<PathBuf, Arc<AtomicBool>>> {
    RUNNING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Runs a Git command that may use the network. `None` when it was cancelled.
pub(super) fn run_remote(root: &Path, args: &[String]) -> Option<Output> {
    if !crate::trust::is_trusted(root) {
        return Some(could_not_run("this folder is not trusted"));
    }
    let mut command = git_command(root);
    // Keep ssh from asking for a password, unless the user chose their own ssh command.
    if std::env::var_os("GIT_SSH_COMMAND").is_none()
        && std::env::var_os("GIT_SSH").is_none()
        && git_stdout(root, &["config", "core.sshCommand"]).is_none()
    {
        command.env("GIT_SSH_COMMAND", "ssh -oBatchMode=yes -oConnectTimeout=20");
    }
    command.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    // A group of its own, so that ssh and other helpers stop together with Git.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);

    let cancel = Arc::new(AtomicBool::new(false));
    running().insert(root.to_path_buf(), cancel.clone());
    let result = command.spawn().map(|child| wait(child, &cancel, None)).unwrap_or_else(|e| Some(could_not_run(e)));
    let mut jobs = running();
    if jobs.get(root).is_some_and(|job| Arc::ptr_eq(job, &cancel)) {
        jobs.remove(root);
    }
    result
}

/// Waits for a command. `None` when it was cancelled, or took longer than `limit`.
pub(super) fn wait(mut child: Child, cancel: &AtomicBool, limit: Option<Duration>) -> Option<Output> {
    let since = Instant::now();
    let stdout = collect(child.stdout.take());
    let stderr = collect(child.stderr.take());
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if cancel.load(Ordering::Relaxed) || limit.is_some_and(|limit| since.elapsed() > limit) => {
                stop(&mut child);
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(15)),
            Err(e) => return Some(could_not_run(e)),
        }
    };
    // Something Git left running may still hold the pipes, so do not wait for them forever.
    let read = |pipe: mpsc::Receiver<Vec<u8>>| pipe.recv_timeout(Duration::from_secs(3)).unwrap_or_default();
    Some(Output { status, stdout: read(stdout), stderr: read(stderr) })
}

fn collect(pipe: Option<impl Read + Send + 'static>) -> mpsc::Receiver<Vec<u8>> {
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        let _ = send.send(bytes);
    });
    receive
}

/// Asks Git and its helpers to stop, which lets Git remove its lock files, and insists after a while.
fn stop(child: &mut Child) {
    let id = child.id();
    let signal = |name: &str| {
        #[cfg(unix)]
        let _ = crate::proc::command("kill").args([name, "--", &format!("-{}", id)]).stderr(Stdio::null()).status();
        #[cfg(windows)]
        let _ = {
            let _ = name;
            crate::proc::command("taskkill").args(["/PID", &id.to_string(), "/T", "/F"]).output()
        };
    };
    signal("-TERM");
    let since = Instant::now();
    while since.elapsed() < Duration::from_secs(2) {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    signal("-KILL");
    let _ = child.kill();
    let _ = child.wait();
}

/// Stops the fetch, pull or push that is running in a folder. False when there is none.
#[tauri::command(async)]
pub fn git_cancel(root: String) -> bool {
    let job = running().get(&paths::canonicalize(&root)).cloned();
    job.inspect(|cancel| cancel.store(true, Ordering::Relaxed)).is_some()
}

/// Stops everything that is running, so that nothing is left behind when the app quits.
pub fn stop_all() {
    let since = Instant::now();
    loop {
        {
            let jobs = running();
            if jobs.is_empty() || since.elapsed() > Duration::from_secs(3) {
                return;
            }
            jobs.values().for_each(|cancel| cancel.store(true, Ordering::Relaxed));
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

/// Where the current branch is pulled from and pushed to.
struct Upstream {
    remote: String,
    /// The branch's name on the remote.
    branch: String,
    /// The local copy of it, such as `origin/main`.
    tracking: String,
    gone: bool,
}

fn line(root: &Path, args: &[&str]) -> Option<String> {
    git_stdout(root, args).map(|out| out.trim().to_string()).filter(|out| !out.is_empty())
}

fn current_branch(root: &Path) -> Option<String> {
    line(root, &["symbolic-ref", "--short", "-q", "HEAD"])
}

fn upstream(root: &Path, branch: &str) -> Option<Upstream> {
    let format = "--format=%(upstream:remotename)%09%(upstream:remoteref)%09%(upstream:short)%09%(upstream:track)";
    let out = git_stdout(root, &["for-each-ref", format, &format!("refs/heads/{branch}")])?;
    let mut parts = out.trim_end_matches(['\n', '\r']).split('\t');
    let mut next = || parts.next().unwrap_or_default().to_string();
    let (remote, remote_ref, tracking, track) = (next(), next(), next(), next());
    if remote.is_empty() || tracking.is_empty() {
        return None;
    }
    let branch = remote_ref.strip_prefix("refs/heads/").unwrap_or(&remote_ref).to_string();
    Some(Upstream { remote, branch, tracking, gone: track.contains("gone") })
}

/// The remote a new branch is published to.
fn default_remote(root: &Path) -> Option<String> {
    let remotes = git_stdout(root, &["remote"])?;
    let preferred = line(root, &["config", "remote.pushDefault"]);
    let known = |name: &str| remotes.lines().find(|r| *r == name).map(str::to_string);
    preferred.as_deref().and_then(known).or_else(|| known("origin")).or_else(|| remotes.lines().next().map(str::to_string))
}

fn count(root: &Path, range: &str) -> usize {
    line(root, &["rev-list", "--count", range, "--"]).and_then(|n| n.parse().ok()).unwrap_or(0)
}

fn commits(n: usize) -> String {
    format!("{n} commit{}", if n == 1 { "" } else { "s" })
}

/// True when everything on the remote was once on this branch: its commits were amended, rebased or
/// dropped here after they had been pushed.
fn rewrote_pushed(root: &Path, branch: &str, up: &Upstream) -> bool {
    let Some(tip) = line(root, &["rev-parse", "--verify", "-q", &format!("{}^{{commit}}", up.tracking)]) else {
        return false;
    };
    git_stdout(root, &["log", "-g", "--format=%H", &format!("refs/heads/{branch}"), "--"])
        .is_some_and(|log| log.lines().any(|hash| hash == tip))
}

fn problem(message: &str, guidance: impl Into<String>, recovery: &[&str]) -> GitFailure {
    let guidance = guidance.into();
    GitFailure {
        message: message.into(),
        stderr: String::new(),
        guidance,
        recovery: recovery.iter().map(|r| r.to_string()).collect(),
        cancelled: false,
    }
}

fn cancelled(context: &str) -> GitFailure {
    GitFailure { cancelled: true, ..problem(context, "", &[]) }
}

fn no_remote(context: &str) -> GitFailure {
    problem(context, "This repository has no remote yet. Add the address of the server it should use.", &["add-remote"])
}

fn detached(context: &str) -> GitFailure {
    problem(context, "No branch is checked out, so Git does not know which one to use. Create a branch here first.", &["new-branch"])
}

fn done(output: String) -> Result<GitActionResult, GitFailure> {
    Ok(GitActionResult { ok: true, output })
}

fn text(out: &Output) -> String {
    format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

#[tauri::command(async)]
pub fn git_fetch(root: String) -> Result<GitActionResult, GitFailure> {
    const CONTEXT: &str = "Fetch failed";
    let root = paths::canonicalize(&root);
    if git_stdout(&root, &["remote"]).is_some_and(|out| out.trim().is_empty()) {
        return Err(no_remote(CONTEXT));
    }
    let out = run_remote(&root, &["fetch".into(), "--prune".into()]).ok_or_else(|| cancelled(CONTEXT))?;
    if !out.status.success() {
        return Err(GitFailure::from_output(CONTEXT, &out));
    }
    let up = current_branch(&root).and_then(|branch| upstream(&root, &branch)).filter(|up| !up.gone);
    done(match (up, parse_status(&root).3) {
        (None, _) => "Fetched".into(),
        (Some(up), 0) => format!("Fetched; nothing new on {}", up.tracking),
        (Some(up), behind) => format!("Fetched; {} to pull from {}", commits(behind as usize), up.tracking),
    })
}

/// Pulls the current branch. `autostash` sets uncommitted changes aside meanwhile.
#[tauri::command(async)]
pub fn git_pull(root: String, mode: Option<String>, autostash: Option<bool>) -> Result<GitActionResult, GitFailure> {
    const CONTEXT: &str = "Pull failed";
    let root = paths::canonicalize(&root);
    let Some(branch) = current_branch(&root) else {
        return Err(detached(CONTEXT));
    };
    let up = match upstream(&root, &branch) {
        Some(up) if !up.gone => up,
        _ if default_remote(&root).is_none() => return Err(no_remote(CONTEXT)),
        Some(up) => return Err(problem(CONTEXT, format!("{} no longer exists on the server, so there is nothing to pull. Publish the branch to create it again.", up.tracking), &["publish"])),
        None => return Err(problem(CONTEXT, format!("{branch} is only on this computer, so there is nothing to pull. Publish it to put it on the server."), &["publish"])),
    };
    let mode = match mode.as_deref() {
        Some("rebase") => "--rebase",
        Some("merge") => "--no-rebase",
        _ => "--ff-only",
    };
    let mut args = vec!["pull".to_string(), mode.into()];
    if autostash == Some(true) {
        args.push("--autostash".into());
    }
    let head = || line(&root, &["rev-parse", "-q", "--verify", "HEAD"]);
    let before = head();
    let out = run_remote(&root, &args).ok_or_else(|| cancelled(CONTEXT))?;
    if out.status.success() {
        let range = before.as_ref().map_or("@{u}".to_string(), |before| format!("{before}..@{{u}}"));
        let pulled = count(&root, &range);
        let mut output = if pulled == 0 {
            format!("Already up to date with {}", up.tracking)
        } else {
            format!("Pulled {} from {}", commits(pulled), up.tracking)
        };
        if text(&out).contains("resulted in conflicts") {
            output += ". Your own changes conflict with them: fix the marked places. A copy is kept in Stashes.";
        }
        return done(output);
    }
    let mut error = GitFailure::from_output(CONTEXT, &out);
    let raw = text(&out).to_lowercase();
    if error.recovery.iter().any(|r| r == "pull-rebase") && rewrote_pushed(&root, &branch, &up) {
        error.explain(rewritten(&up), &["force-push"]);
    } else if raw.contains("untracked working tree files would be") {
        error.explain("New files in this folder have the same names as files that would be pulled. Move or rename them, then pull again.", &["retry"]);
    } else if error.recovery.iter().any(|r| r == "commit") {
        error.explain("You have uncommitted changes that the pull would touch. They can be set aside and put back afterwards.", &["pull-autostash", "commit"]);
    }
    Err(error)
}

fn rewritten(up: &Upstream) -> String {
    format!("Commits you had already pushed were changed here, for example by amending or rebasing. To keep your version, replace the one on {}.", up.tracking)
}

/// Pushes the current branch; a branch without an upstream is published under its own name.
///
/// `how` is `publish` (under its own name, tracked from now on), `upstream` (to the branch it tracks,
/// whatever that is called) or `force` (replacing `expect`, the commit the user agreed to replace).
#[tauri::command(async)]
pub fn git_push(
    root: String,
    options: Option<Vec<String>>,
    how: Option<String>,
    expect: Option<String>,
) -> Result<GitActionResult, GitFailure> {
    const CONTEXT: &str = "Push failed";
    let root = paths::canonicalize(&root);
    let Some(branch) = current_branch(&root) else {
        return Err(detached(CONTEXT));
    };
    let Some(remote) = default_remote(&root) else {
        return Err(no_remote(CONTEXT));
    };
    if line(&root, &["rev-parse", "-q", "--verify", "HEAD"]).is_none() {
        return Err(problem(CONTEXT, "There are no commits yet. Commit something first.", &["commit"]));
    }
    let up = upstream(&root, &branch).filter(|up| !up.gone);
    let mut args: Vec<String> = vec!["push".into(), "--no-follow-tags".into()];
    args.extend(options.unwrap_or_default().iter().map(|option| format!("--push-option={option}")));
    let output = match (how.as_deref(), &up) {
        (Some("force"), Some(up)) => {
            let expect = expect.filter(|hash| hash.len() >= 40 && hash.bytes().all(|b| b.is_ascii_hexdigit()));
            let Some(expect) = expect else {
                return Err(problem(CONTEXT, "The commit to replace is not known.", &[]));
            };
            args.extend([
                format!("--force-with-lease=refs/heads/{}:{expect}", up.branch),
                up.remote.clone(),
                format!("HEAD:refs/heads/{}", up.branch),
            ]);
            format!("Replaced {} with your version", up.tracking)
        }
        (Some("upstream"), Some(up)) => {
            args.extend([up.remote.clone(), format!("HEAD:refs/heads/{}", up.branch)]);
            format!("Pushed {} to {}", commits(count(&root, &format!("{}..HEAD", up.tracking))), up.tracking)
        }
        (None, Some(up)) => {
            // Where a plain push goes, which can be another remote than the one pulled from.
            let target = line(&root, &["for-each-ref", "--format=%(push:short)", &format!("refs/heads/{branch}")]);
            let target = target.unwrap_or_else(|| up.tracking.clone());
            match line(&root, &["rev-parse", "-q", "--verify", &target]) {
                Some(_) => format!("Pushed {} to {target}", commits(count(&root, &format!("{target}..HEAD")))),
                None => format!("Pushed to {target}"),
            }
        }
        _ => {
            args.extend(["--set-upstream".into(), remote.clone(), format!("refs/heads/{branch}:refs/heads/{branch}")]);
            format!("Published {branch} to {remote}")
        }
    };
    let out = run_remote(&root, &args).ok_or_else(|| cancelled(CONTEXT))?;
    if out.status.success() {
        let nothing = text(&out).contains("Everything up-to-date");
        return done(if nothing { "Nothing to push; the server already has every commit".into() } else { output });
    }
    let mut error = GitFailure::from_output(CONTEXT, &out);
    let raw = text(&out).to_lowercase();
    if raw.contains("stale info") {
        error.explain("Someone pushed since you last fetched, so nothing was replaced. Fetch, then look at what is new before trying again.", &["fetch"]);
    } else if let Some(up) = &up {
        if raw.contains("(non-fast-forward)") && rewrote_pushed(&root, &branch, up) {
            error.explain(rewritten(up), &["force-push"]);
        } else if raw.contains("does not match") && raw.contains("name of your current branch") {
            error.explain(
                format!("{branch} follows {}, which has another name. Choose where these commits should go.", up.tracking),
                &["publish", "push-upstream"],
            );
        }
    }
    Err(error)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ForcePushPreview {
    pub upstream: String,
    pub expect: String,
    /// The newest commits that exist only on the remote, and how many there are in all.
    pub lost: Vec<String>,
    pub lost_count: usize,
    pub ahead: usize,
}

/// What a force push would replace, so the user can decide with the facts in view.
#[tauri::command(async)]
pub fn git_force_push_preview(root: String) -> Result<ForcePushPreview, GitFailure> {
    const CONTEXT: &str = "Force push failed";
    let root = paths::canonicalize(&root);
    let branch = current_branch(&root).ok_or_else(|| detached(CONTEXT))?;
    let up = upstream(&root, &branch).filter(|up| !up.gone);
    let up = up.ok_or_else(|| problem(CONTEXT, format!("{branch} is not on the server yet, so there is nothing to replace."), &["publish"]))?;
    let expect = line(&root, &["rev-parse", "--verify", "-q", &format!("{}^{{commit}}", up.tracking)])
        .ok_or_else(|| problem(CONTEXT, "Fetch first, so it is known what would be replaced.", &["fetch"]))?;
    let only_there = format!("HEAD..{expect}");
    let lost = git_stdout(&root, &["log", "-n", "8", "--format=%h %s (%an)", &only_there, "--"]).unwrap_or_default();
    Ok(ForcePushPreview {
        lost: lost.lines().map(str::to_string).collect(),
        lost_count: count(&root, &only_there),
        ahead: count(&root, &format!("{expect}..HEAD")),
        upstream: up.tracking,
        expect,
    })
}

#[tauri::command(async)]
pub fn git_add_remote(root: String, url: String) -> Result<GitActionResult, GitFailure> {
    let url = url.trim();
    if url.is_empty() || url.starts_with('-') || url.contains(char::is_control) {
        return Err(problem("Add remote failed", "Enter an address such as git@example.com:me/project.git.", &[]));
    }
    action_result(&root, &["remote", "add", "--", "origin", url], "Add remote failed")?;
    done("Added the remote origin".into())
}

#[cfg(test)]
mod tests {
    use super::super::git::git_status;
    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = git_command(dir).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", text(&out));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn commit(dir: &Path, name: &str, content: &str) {
        std::fs::write(dir.join(name), content).unwrap();
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-qm", &format!("Change {name}")]);
    }

    /// A server and two clones, `a` and `b`, that share one commit on `main`.
    struct Lab {
        base: PathBuf,
        a: PathBuf,
        b: PathBuf,
        root: String,
    }

    impl Lab {
        fn new(name: &str) -> Self {
            let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let base = std::env::temp_dir().join(format!("tinta-sync-{name}-{}-{stamp}", std::process::id()));
            std::fs::create_dir_all(&base).unwrap();
            git(&base, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
            let clone = |to: &str| {
                git(&base, &["clone", "-q", "origin.git", to]);
                let dir = base.join(to);
                for (key, value) in [("user.name", to), ("user.email", "t@example.com"), ("core.autocrlf", "false"), ("commit.gpgsign", "false")] {
                    git(&dir, &["config", key, value]);
                }
                dir
            };
            let a = clone("a");
            git(&a, &["checkout", "-q", "-B", "main"]);
            commit(&a, "file.txt", "one\n");
            git(&a, &["push", "-q", "-u", "origin", "main"]);
            let b = clone("b");
            Lab { root: a.to_string_lossy().into_owned(), a, b, base }
        }
        fn push(&self, how: Option<&str>) -> Result<GitActionResult, GitFailure> {
            git_push(self.root.clone(), None, how.map(Into::into), None)
        }
        fn pull(&self, mode: &str, autostash: bool) -> Result<GitActionResult, GitFailure> {
            git_pull(self.root.clone(), Some(mode.into()), Some(autostash))
        }
        fn fetch(&self) -> Result<GitActionResult, GitFailure> {
            git_fetch(self.root.clone())
        }
        fn theirs(&self, name: &str, content: &str) {
            commit(&self.b, name, content);
            git(&self.b, &["push", "-q", "origin", "HEAD:main"]);
        }
        fn on_server(&self, branch: &str) -> String {
            git(&self.base.join("origin.git"), &["rev-parse", branch])
        }
    }

    impl Drop for Lab {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    #[test]
    fn results_say_what_moved() {
        let lab = Lab::new("results");
        assert_eq!(lab.fetch().unwrap().output, "Fetched; nothing new on origin/main");
        lab.theirs("file.txt", "two\n");
        assert_eq!(lab.fetch().unwrap().output, "Fetched; 1 commit to pull from origin/main");
        assert_eq!(git_status(lab.root.clone()).behind, 1);
        assert_eq!(lab.pull("ff-only", false).unwrap().output, "Pulled 1 commit from origin/main");
        assert_eq!(std::fs::read_to_string(lab.a.join("file.txt")).unwrap(), "two\n");
        assert_eq!(lab.pull("ff-only", false).unwrap().output, "Already up to date with origin/main");
        commit(&lab.a, "x", "1");
        commit(&lab.a, "y", "1");
        assert_eq!(lab.push(None).unwrap().output, "Pushed 2 commits to origin/main");
        assert_eq!(lab.on_server("main"), git(&lab.a, &["rev-parse", "HEAD"]));
        assert!(lab.push(None).unwrap().output.starts_with("Nothing to push"));
    }

    #[test]
    fn a_new_branch_is_published_and_a_deleted_one_can_be_again() {
        let lab = Lab::new("publish");
        git(&lab.a, &["checkout", "-q", "-b", "feat"]);
        let status = git_status(lab.root.clone());
        assert!(status.has_remote && status.upstream.is_empty());
        let error = lab.pull("ff-only", false).unwrap_err();
        assert_eq!(error.recovery, ["publish"]);
        assert_eq!(lab.push(None).unwrap().output, "Published feat to origin");
        assert_eq!(git_status(lab.root.clone()).upstream, "origin/feat");

        git(&lab.b, &["push", "-q", "origin", ":feat"]);
        lab.fetch().unwrap();
        assert!(git_status(lab.root.clone()).upstream_gone);
        assert_eq!(lab.pull("ff-only", false).unwrap_err().recovery, ["publish"]);
        lab.push(None).unwrap();
        assert!(!git_status(lab.root.clone()).upstream_gone);
    }

    #[test]
    fn a_branch_that_follows_another_name_asks_where_to_push() {
        let lab = Lab::new("names");
        git(&lab.a, &["config", "push.default", "simple"]);
        git(&lab.a, &["checkout", "-q", "-b", "feat", "--track", "origin/main"]);
        commit(&lab.a, "x", "1");
        assert_eq!(lab.push(None).unwrap_err().recovery, ["publish", "push-upstream"]);
        lab.push(Some("upstream")).unwrap();
        assert_eq!(lab.on_server("main"), git(&lab.a, &["rev-parse", "HEAD"]));
        lab.push(Some("publish")).unwrap();
        assert_eq!(git_status(lab.root.clone()).upstream, "origin/feat");
    }

    #[test]
    fn others_commits_are_pulled_but_your_own_rewrite_is_not() {
        let lab = Lab::new("rejected");
        lab.theirs("b.txt", "b\n");
        commit(&lab.a, "a.txt", "a\n");
        assert_eq!(lab.push(None).unwrap_err().recovery, ["pull-rebase-push", "pull-merge-push"]);
        lab.pull("rebase", false).unwrap();
        lab.push(None).unwrap();

        git(&lab.a, &["commit", "-q", "--amend", "-m", "Better words"]);
        assert_eq!(lab.push(None).unwrap_err().recovery, ["force-push"]);
        assert_eq!(lab.pull("ff-only", false).unwrap_err().recovery, ["force-push"]);

        let force = |expect: String| git_push(lab.root.clone(), None, Some("force".into()), Some(expect));
        let preview = git_force_push_preview(lab.root.clone()).unwrap();
        assert_eq!((preview.lost_count, preview.ahead, preview.lost.len()), (1, 1, 1));
        // Someone else pushes after the user looked: nothing of theirs may be lost, fetched or not.
        git(&lab.b, &["pull", "-q", "--ff-only", "origin", "main"]);
        lab.theirs("c.txt", "c\n");
        let theirs = lab.on_server("main");
        assert_eq!(force(preview.expect.clone()).unwrap_err().recovery, ["fetch"]);
        lab.fetch().unwrap();
        assert_eq!(force(preview.expect).unwrap_err().recovery, ["fetch"]);
        assert_eq!(lab.on_server("main"), theirs);
        // Their commit is no rewrite of ours, so the advice is to pull again.
        assert_eq!(lab.push(None).unwrap_err().recovery, ["pull-rebase-push", "pull-merge-push"]);

        let preview = git_force_push_preview(lab.root.clone()).unwrap();
        assert_eq!(preview.lost_count, 2);
        force(preview.expect).unwrap();
        assert_eq!(lab.on_server("main"), git(&lab.a, &["rev-parse", "HEAD"]));
        assert!(git_push(lab.root.clone(), None, Some("force".into()), None).is_err());
    }

    #[test]
    fn uncommitted_changes_can_be_set_aside_during_a_pull() {
        let lab = Lab::new("dirty");
        lab.theirs("file.txt", "one\ntwo\n");
        std::fs::write(lab.a.join("file.txt"), "zero\n").unwrap();
        for mode in ["ff-only", "merge", "rebase"] {
            assert_eq!(lab.pull(mode, false).unwrap_err().recovery, ["pull-autostash", "commit"], "{mode}");
        }
        assert_eq!(std::fs::read_to_string(lab.a.join("file.txt")).unwrap(), "zero\n");
        let output = lab.pull("ff-only", true).unwrap().output;
        assert!(output.contains("kept in Stashes"), "{output}");
        assert_eq!(git(&lab.a, &["stash", "list"]).lines().count(), 1);

        let lab = Lab::new("untracked");
        lab.theirs("new.txt", "theirs\n");
        std::fs::write(lab.a.join("new.txt"), "mine\n").unwrap();
        let error = lab.pull("ff-only", true).unwrap_err();
        assert!(error.guidance.contains("same names"), "{}", error.stderr);
        assert_eq!(std::fs::read_to_string(lab.a.join("new.txt")).unwrap(), "mine\n");
    }

    #[test]
    fn missing_pieces_are_named() {
        let lab = Lab::new("missing");
        git(&lab.a, &["checkout", "-q", "--detach"]);
        assert_eq!(lab.push(None).unwrap_err().recovery, ["new-branch"]);
        assert_eq!(lab.pull("ff-only", false).unwrap_err().recovery, ["new-branch"]);

        git(&lab.base, &["init", "-q", "-b", "main", "alone"]);
        let alone = lab.base.join("alone").to_string_lossy().into_owned();
        assert!(!git_status(alone.clone()).has_remote);
        assert_eq!(git_fetch(alone.clone()).unwrap_err().recovery, ["add-remote"]);
        assert_eq!(git_push(alone.clone(), None, None, None).unwrap_err().recovery, ["add-remote"]);
        assert!(git_add_remote(alone.clone(), "--upload-pack=x".into()).is_err());
        git_add_remote(alone.clone(), " ../origin.git ".into()).unwrap();
        assert!(git_status(alone.clone()).has_remote);
        assert_eq!(git_push(alone, None, None, None).unwrap_err().recovery, ["commit"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_stuck_server_can_be_left() {
        let lab = Lab::new("stuck");
        let marker = lab.base.join("helper");
        git(&lab.a, &["remote", "set-url", "origin", "ssh://nowhere.invalid/x.git"]);
        git(&lab.a, &["config", "core.sshCommand", &format!("sh -c 'echo $$ > \"{}\"; exec sleep 60' --", marker.display())]);
        let root = lab.root.clone();
        let fetch = std::thread::spawn(move || git_fetch(root));
        let since = Instant::now();
        while !std::fs::read_to_string(&marker).is_ok_and(|id| id.ends_with('\n')) {
            assert!(since.elapsed() < Duration::from_secs(20), "the helper never started");
            std::thread::sleep(Duration::from_millis(10));
        }
        let since = Instant::now();
        assert!(git_cancel(lab.root.clone()));
        assert!(fetch.join().unwrap().unwrap_err().cancelled);
        assert!(since.elapsed() < Duration::from_secs(10));
        // The helper went with it.
        let id = std::fs::read_to_string(&marker).unwrap();
        let alive = || crate::proc::command("kill").args(["-0", id.trim()]).stderr(Stdio::null()).status().unwrap().success();
        while alive() {
            assert!(since.elapsed() < Duration::from_secs(10), "the helper is still running");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!git_cancel(lab.root.clone()));
    }
}
