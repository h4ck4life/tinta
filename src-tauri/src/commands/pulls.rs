//! Pull requests on GitHub, through its own command-line tool. `gh` keeps the sign-in, so Tinta
//! never sees a password and stores no token.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::git::{git_stdout, repo_prefix};
use super::git_sync::{run_remote, wait};
use crate::explain::detailed;
use crate::{paths, settings};

/// Why something about pull requests did not work. `kind` is for what the interface offers next.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PullFailure {
    pub kind: &'static str,
    pub message: String,
}

fn failed(kind: &'static str, message: impl Into<String>) -> PullFailure {
    PullFailure { kind, message: message.into() }
}

/// A repository on GitHub.com or on a company's own GitHub.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Repo {
    pub host: String,
    pub owner: String,
    pub name: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PullPlace {
    pub repo: Repo,
    /// The remote it was found by.
    pub remote: String,
    /// Where the open folder is inside the repository, such as `packages/app/`.
    pub prefix: String,
}

fn valid_host(host: &str) -> bool {
    !host.starts_with(['-', '.']) && host.contains('.') && host.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && !matches!(name, "." | "..") && !name.starts_with('-') && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

impl Repo {
    /// Reads the address of a remote, in any of the forms Git takes.
    fn from_url(url: &str) -> Option<Repo> {
        let (address, path) = match url.split_once("://") {
            Some((scheme, rest)) if matches!(scheme, "https" | "http" | "ssh" | "git") => rest.split_once('/')?,
            Some(_) => return None,
            None => url.split_once(':')?, // git@host:owner/name
        };
        let host = address.rsplit('@').next()?.split(':').next()?.to_ascii_lowercase();
        let host = match host.as_str() {
            "ssh.github.com" | "www.github.com" => "github.com".to_string(),
            _ => host,
        };
        let mut parts = path.trim_matches('/').split('/');
        let (owner, name) = (parts.next()?, parts.next()?);
        let repo = Repo { host, owner: owner.into(), name: name.strip_suffix(".git").unwrap_or(name).into() };
        (parts.next().is_none() && repo.valid()).then_some(repo)
    }

    fn valid(&self) -> bool {
        valid_host(&self.host) && valid_name(&self.owner) && valid_name(&self.name)
    }
}

/// The remotes that are on some server, the one pull requests most likely go to first: a fork calls
/// the repository it came from `upstream`.
fn remotes(list: &str, chosen: Option<&str>) -> Vec<(String, Repo)> {
    let mut found: Vec<(String, Repo)> = list
        .lines()
        .filter_map(|line| line.strip_suffix(" (fetch)")?.split_once('\t'))
        .filter_map(|(name, url)| Some((name.to_string(), Repo::from_url(url)?)))
        .collect();
    let rank = |name: &str| match name {
        _ if Some(name) == chosen => 0,
        "upstream" => 1,
        "github" => 2,
        "origin" => 3,
        _ => 4,
    };
    found.sort_by_key(|(name, _)| rank(name));
    found
}

fn gh() -> std::process::Command {
    let mut command = crate::proc::command("gh");
    command
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("NO_COLOR", "1")
        .env_remove("GH_DEBUG")
        .env_remove("GH_REPO")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn no_gh() -> PullFailure {
    failed("no-gh", "Tinta reads pull requests with GitHub's own tool, gh, which is not installed.")
}

fn signed_out(host: &str) -> PullFailure {
    failed("signed-out", format!("You are not signed in to {host}."))
}

/// Whether `gh` can speak to a host. This asks no server.
fn signed_in(host: &str) -> Result<bool, PullFailure> {
    // The answer is the token itself, so it goes nowhere.
    match gh().args(["auth", "token", "--hostname", host]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status() {
        Ok(status) => Ok(status.success()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(no_gh()),
        Err(e) => Err(failed("other", detailed("GitHub's tool, gh, could not be started.", e))),
    }
}

/// Where the pull requests of the open folder are. `None` when it does not come from GitHub.
#[tauri::command(async)]
pub fn pull_place(root: String) -> Result<Option<PullPlace>, PullFailure> {
    let root = paths::canonicalize(&root);
    let Some(list) = git_stdout(&root, &["remote", "-v"]) else { return Ok(None) };
    // What `gh repo set-default` remembers.
    let chosen = git_stdout(&root, &["config", "--get-regexp", r"^remote\..*\.gh-resolved$"]);
    let chosen = chosen.as_deref().and_then(|line| line.strip_prefix("remote.")?.split_once(".gh-resolved ").map(|(name, _)| name));
    let mut problem = None;
    for (remote, repo) in remotes(&list, chosen) {
        // Any other server is only GitHub if gh knows it. One that says so in its name gets a hint.
        let known = repo.host == "github.com";
        match signed_in(&repo.host) {
            Ok(true) => return Ok(Some(PullPlace { repo, remote, prefix: repo_prefix(&root) })),
            Ok(false) if known || repo.host.contains("github") => problem = problem.or_else(|| Some(signed_out(&repo.host))),
            Err(e) if known || repo.host.contains("github") => problem = problem.or(Some(e)),
            _ => {}
        }
    }
    problem.map_or(Ok(None), Err)
}

/// Turns what `gh` or GitHub said into what the user can do about it.
fn explain(host: &str, text: &str) -> PullFailure {
    let low = text.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| low.contains(word));
    if has(&["gh auth login", "http 401", "bad credentials"]) {
        signed_out(host)
    } else if has(&["saml", "single sign-on"]) {
        failed("other", detailed("This organization asks for its own sign-in first. Run gh auth refresh in a terminal, then try again.", text))
    } else if has(&["error connecting", "no such host", "dial tcp", "timeout", "connection refused", "network is unreachable", "tls handshake"]) {
        failed("offline", detailed(&format!("{host} cannot be reached. Check your internet connection."), text))
    } else if has(&["rate limit"]) {
        failed("other", "GitHub asks for a pause after so many requests. Try again in a few minutes.")
    } else if has(&["could not resolve to a repository"]) {
        failed("missing", "This repository is not on GitHub, or your account may not see it.")
    } else if has(&["could not resolve to a pullrequest"]) {
        failed("missing", "There is no pull request with this number.")
    } else if has(&["required scopes", "resource not accessible", "must have push access", "http 403"]) {
        failed("other", detailed("Your account is not allowed to do this here.", text))
    } else {
        failed("other", detailed("GitHub did not accept this.", text))
    }
}

/// The error messages of an answer, one per line.
fn problems(answer: &Value) -> Option<String> {
    let list = answer.get("errors")?.as_array()?;
    let texts: Vec<&str> = list.iter().filter_map(|e| e.get("message")?.as_str()).collect();
    (!list.is_empty()).then(|| texts.join("\n"))
}

/// Asks GitHub something. The whole answer comes back even when a part of it failed.
fn ask(host: &str, query: &str, variables: Value) -> Result<Value, PullFailure> {
    if !valid_host(host) {
        return Err(failed("other", "This is not the address of a server."));
    }
    let mut command = gh();
    command.args(["api", "graphql", "--hostname", host, "--input", "-"]).stdin(Stdio::piped());
    let mut child = command.spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => no_gh(),
        _ => failed("other", detailed("GitHub's tool, gh, could not be started.", e)),
    })?;
    // Written on the side, so that a long text cannot block while gh waits to be read.
    if let Some(mut stdin) = child.stdin.take() {
        let body = json!({ "query": query, "variables": variables }).to_string();
        std::thread::spawn(move || stdin.write_all(body.as_bytes()));
    }
    let stop = AtomicBool::new(false);
    let out = wait(child, &stop, Some(Duration::from_secs(45)))
        .ok_or_else(|| failed("offline", format!("{host} takes too long to answer. Try again in a moment.")))?;
    match serde_json::from_slice::<Value>(&out.stdout) {
        Ok(answer) if answer.get("data").is_some() || answer.get("errors").is_some() => Ok(answer),
        _ => Err(explain(host, String::from_utf8_lossy(&out.stderr).trim())),
    }
}

/// Asks for something that is only useful whole.
fn ask_all(host: &str, query: &str, variables: Value) -> Result<Value, PullFailure> {
    let mut answer = ask(host, query, variables)?;
    match problems(&answer) {
        Some(text) => Err(explain(host, &text)),
        None => Ok(answer["data"].take()),
    }
}

const LIST: &str = "
fragment Row on PullRequest { number title isDraft updatedAt author { login } reviewDecision viewerDidAuthor }
query($owner: String!, $name: String!, $waiting: String!, $mine: String!) {
  viewer { login }
  repository(owner: $owner, name: $name) {
    parent { name owner { login } }
    pullRequests(states: OPEN, first: 50, orderBy: { field: UPDATED_AT, direction: DESC }) { totalCount nodes { ...Row } }
  }
  waiting: search(type: ISSUE, first: 30, query: $waiting) { nodes { ...Row } }
  mine: search(type: ISSUE, first: 30, query: $mine) { nodes { ...Row } }
}";

/// The open pull requests: those waiting for the user's review, their own, and all.
#[tauri::command(async)]
pub fn pull_list(repo: Repo) -> Result<Value, PullFailure> {
    let of = |who: &str| format!("repo:{}/{} is:pr is:open archived:false sort:updated-desc {who}:@me", repo.owner, repo.name);
    let data = ask_all(&repo.host, LIST, json!({ "owner": repo.owner, "name": repo.name, "waiting": of("review-requested"), "mine": of("author") }))?;
    let all = &data["repository"]["pullRequests"];
    let parent = &data["repository"]["parent"];
    Ok(json!({
        "viewer": data["viewer"]["login"],
        "waiting": data["waiting"]["nodes"],
        "mine": data["mine"]["nodes"],
        "open": all["nodes"],
        "total": all["totalCount"],
        // A fork's pull requests are where it came from.
        "parent": parent["name"].as_str().map(|name| json!({ "host": repo.host, "owner": parent["owner"]["login"], "name": name })),
    }))
}

const DETAIL: &str = "
query($owner: String!, $name: String!, $number: Int!) {
  viewer { login }
  repository(owner: $owner, name: $name) {
    viewerPermission mergeCommitAllowed squashMergeAllowed rebaseMergeAllowed viewerDefaultMergeMethod
    pullRequest(number: $number) {
      id number title body url state isDraft createdAt author { login }
      baseRefName baseRefOid headRefName headRefOid headRepositoryOwner { login }
      viewerDidAuthor reviewDecision mergeable mergeStateStatus
      comments(last: 100) { totalCount nodes { id author { login } body createdAt } }
      reviews(last: 100) { nodes { id author { login } body state submittedAt } }
      commits(last: 1) { nodes { commit { statusCheckRollup { state contexts(first: 100) { nodes {
        __typename
        ... on CheckRun { name status conclusion detailsUrl }
        ... on StatusContext { context state targetUrl }
      } } } } } }
    }
  }
}";

const THREADS: &str = "
query($id: ID!, $after: String) {
  node(id: $id) { ... on PullRequest { reviewThreads(first: 50, after: $after) {
    pageInfo { hasNextPage endCursor }
    nodes {
      id isResolved isOutdated viewerCanResolve viewerCanUnresolve viewerCanReply
      path line startLine originalLine diffSide startDiffSide subjectType
      comments(first: 100) { nodes { id author { login } body createdAt state diffHunk } }
    }
  } } }
}";

/// Everything about one pull request except its files, which Git reads.
#[tauri::command(async)]
pub fn pull_detail(repo: Repo, number: u32) -> Result<Value, PullFailure> {
    let mut data = ask_all(&repo.host, DETAIL, json!({ "owner": repo.owner, "name": repo.name, "number": number }))?;
    let viewer = data["viewer"]["login"].take();
    let mut about = data["repository"].take();
    let mut pull = about["pullRequest"].take();
    if pull.is_null() {
        return Err(failed("missing", "There is no pull request with this number."));
    }
    let mut threads: Vec<Value> = Vec::new();
    let mut after = Value::Null;
    loop {
        let mut page = ask_all(&repo.host, THREADS, json!({ "id": pull["id"], "after": after }))?["node"]["reviewThreads"].take();
        if let Value::Array(nodes) = page["nodes"].take() {
            threads.extend(nodes);
        }
        if page["pageInfo"]["hasNextPage"] != true || threads.len() >= 1000 {
            break;
        }
        after = page["pageInfo"]["endCursor"].take();
    }
    pull["threads"] = threads.into();
    pull["checks"] = pull["commits"]["nodes"][0]["commit"]["statusCheckRollup"].take();
    pull["commits"] = Value::Null;
    pull["viewer"] = viewer;
    pull["mayMerge"] = matches!(about["viewerPermission"].as_str(), Some("ADMIN" | "MAINTAIN" | "WRITE")).into();
    let methods = [("mergeCommitAllowed", "MERGE"), ("squashMergeAllowed", "SQUASH"), ("rebaseMergeAllowed", "REBASE")];
    pull["methods"] = methods.iter().filter(|(key, _)| about[*key] == true).map(|(_, method)| *method).collect();
    pull["method"] = about["viewerDefaultMergeMethod"].take();
    Ok(pull)
}

fn is_commit_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The address to fetch `repo` from, in the same form as the remote it was found by.
fn fetch_url(remote_url: &str, repo: &Repo) -> String {
    let path = format!("{}/{}.git", repo.owner, repo.name);
    match remote_url.split_once("://") {
        Some((scheme, rest)) => format!("{scheme}://{}/{path}", rest.split('/').next().unwrap_or(&repo.host)),
        None => format!("{}:{path}", remote_url.split(':').next().unwrap_or(&repo.host)),
    }
}

/// Gets the commits of a pull request. No branch, tag or file changes: they are just there to read.
#[tauri::command(async)]
pub fn pull_fetch(root: String, repo: Repo, remote: String, base: String, head: String) -> Result<(), PullFailure> {
    let root = paths::canonicalize(&root);
    if !repo.valid() || !is_commit_id(&base) || !is_commit_id(&head) {
        return Err(failed("other", "GitHub's answer about this pull request makes no sense."));
    }
    let here = |hash: &str| git_stdout(&root, &["cat-file", "-e", &format!("{hash}^{{commit}}")]).is_some();
    if here(&base) && here(&head) {
        return Ok(());
    }
    let url = git_stdout(&root, &["remote", "get-url", "--", &remote]).ok_or_else(|| failed("other", "The remote of this repository is gone."))?;
    let args = [
        // Signed in the way gh is, which works without setting up Git as well.
        "-c".to_string(), format!("credential.https://{}.helper=", repo.host),
        "-c".to_string(), format!("credential.https://{}.helper=!gh auth git-credential", repo.host),
        "fetch".into(), "--no-tags".into(), "--no-write-fetch-head".into(), "--no-recurse-submodules".into(), "--no-auto-maintenance".into(),
        "--".into(), fetch_url(url.trim(), &repo), base, head,
    ];
    let out = run_remote(&root, &args).ok_or_else(|| failed("cancelled", "Stopped."))?;
    if out.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let (known, _) = super::git::classify_git_failure(&text, "Fetch failed");
    let why = if known.is_empty() { "The changes of this pull request could not be downloaded.".to_string() } else { known };
    Err(failed("other", detailed(&why, text)))
}

/// A comment on one or more lines, as GitHub counts them. `side` is LEFT for a removed line.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LineComment {
    path: String,
    line: u32,
    side: String,
    start_line: Option<u32>,
    start_side: Option<String>,
    body: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Reply {
    thread: String,
    body: String,
}

/// Adds every comment and reply to a review that nobody else sees yet, in one request.
fn additions(review: &str, comments: &[LineComment], replies: &[Reply]) -> Option<(String, Value)> {
    let mut takes = Vec::new();
    let mut parts = Vec::new();
    let mut variables = serde_json::Map::new();
    for (i, c) in comments.iter().enumerate() {
        takes.push(format!("$c{i}: AddPullRequestReviewThreadInput!"));
        parts.push(format!("c{i}: addPullRequestReviewThread(input: $c{i}) {{ thread {{ comments(first: 1) {{ nodes {{ id }} }} }} }}"));
        let mut input = json!({ "pullRequestReviewId": review, "path": c.path, "line": c.line, "side": c.side, "body": c.body });
        if let Some(start) = c.start_line.filter(|start| *start != c.line || c.start_side.as_deref().is_some_and(|s| s != c.side)) {
            input["startLine"] = start.into();
            input["startSide"] = c.start_side.clone().unwrap_or_else(|| c.side.clone()).into();
        }
        variables.insert(format!("c{i}"), input);
    }
    for (i, r) in replies.iter().enumerate() {
        takes.push(format!("$r{i}: AddPullRequestReviewThreadReplyInput!"));
        parts.push(format!("r{i}: addPullRequestReviewThreadReply(input: $r{i}) {{ comment {{ id }} }}"));
        variables.insert(format!("r{i}"), json!({ "pullRequestReviewId": review, "pullRequestReviewThreadId": r.thread, "body": r.body }));
    }
    (!parts.is_empty()).then(|| (format!("mutation({}) {{ {} }}", takes.join(", "), parts.join(" ")), variables.into()))
}

/// The comments that did get added, and whether that was all of them. GitHub can leave one out
/// without calling it an error, when it finds no such line.
fn added(answer: &Value, wanted: usize) -> (Vec<String>, bool) {
    let ids: Vec<String> = answer["data"]
        .as_object()
        .into_iter()
        .flat_map(|data| data.values())
        .filter_map(|one| one["comment"]["id"].as_str().or_else(|| one["thread"]["comments"]["nodes"][0]["id"].as_str()))
        .map(str::to_string)
        .collect();
    let all = ids.len() == wanted;
    (ids, all)
}

const BEFORE_REVIEW: &str = "
query($id: ID!) { node(id: $id) { ... on PullRequest { headRefOid reviews(first: 1, states: PENDING) { nodes { id } } } } }";
const START_REVIEW: &str = "
mutation($input: AddPullRequestReviewInput!) { addPullRequestReview(input: $input) { pullRequestReview { id } } }";
const SEND_REVIEW: &str = "
mutation($input: SubmitPullRequestReviewInput!) { submitPullRequestReview(input: $input) { pullRequestReview { id } } }";
const DROP_REVIEW: &str = "
mutation($input: DeletePullRequestReviewInput!) { deletePullRequestReview(input: $input) { clientMutationId } }";
const DROP_COMMENT: &str = "
mutation($input: DeletePullRequestReviewCommentInput!) { deletePullRequestReviewComment(input: $input) { clientMutationId } }";

/// Sends a review with all its comments, or nothing at all. `head` is the commit that was read;
/// if there are newer ones, nothing is sent unless `anyway`.
#[tauri::command(async)]
#[allow(clippy::too_many_arguments)]
pub fn pull_send_review(
    host: String, id: String, head: String, event: String, body: String, comments: Vec<LineComment>, replies: Vec<Reply>, anyway: bool,
) -> Result<(), PullFailure> {
    if !matches!(event.as_str(), "COMMENT" | "APPROVE" | "REQUEST_CHANGES") {
        return Err(failed("other", "A review is a comment, an approval or a request for changes."));
    }
    let now = ask_all(&host, BEFORE_REVIEW, json!({ "id": id }))?["node"].take();
    if !anyway && now["headRefOid"].as_str() != Some(&head) {
        return Err(failed("moved", "There are new commits since you started reading."));
    }
    // One started on the website is finished here, as there can only be one.
    let started = now["reviews"]["nodes"][0]["id"].as_str().map(str::to_string);
    let review = match &started {
        Some(review) => review.clone(),
        None => ask_all(&host, START_REVIEW, json!({ "input": { "pullRequestId": id, "commitOID": head } }))?["addPullRequestReview"]["pullRequestReview"]["id"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| failed("other", "GitHub did not start the review."))?,
    };
    let mut done = Vec::new();
    let mut send = || {
        if let Some((query, variables)) = additions(&review, &comments, &replies) {
            let answer = ask(&host, &query, variables)?;
            let all;
            (done, all) = added(&answer, comments.len() + replies.len());
            if let Some(text) = problems(&answer) {
                return Err(explain(&host, &text));
            }
            if !all {
                return Err(failed("other", "GitHub does not find one of the lines you commented on. Refresh the pull request, then try again."));
            }
        }
        ask_all(&host, SEND_REVIEW, json!({ "input": { "pullRequestReviewId": review, "event": event, "body": body } })).map(|_| ())
    };
    let result = send();
    if result.is_err() {
        // Take back what is there already, so that trying again does not say everything twice.
        if started.is_none() {
            let _ = ask(&host, DROP_REVIEW, json!({ "input": { "pullRequestReviewId": review } }));
        } else {
            for comment in done {
                let _ = ask(&host, DROP_COMMENT, json!({ "input": { "id": comment } }));
            }
        }
    }
    result
}

#[tauri::command(async)]
pub fn pull_resolve(host: String, thread: String, resolved: bool) -> Result<(), PullFailure> {
    let query = if resolved {
        "mutation($id: ID!) { resolveReviewThread(input: { threadId: $id }) { thread { id } } }"
    } else {
        "mutation($id: ID!) { unresolveReviewThread(input: { threadId: $id }) { thread { id } } }"
    };
    ask_all(&host, query, json!({ "id": thread })).map(|_| ())
}

/// Merges, unless there are commits after `head` that were not seen.
#[tauri::command(async)]
pub fn pull_merge(host: String, id: String, head: String, method: String) -> Result<(), PullFailure> {
    let query = "mutation($input: MergePullRequestInput!) { mergePullRequest(input: $input) { pullRequest { merged } } }";
    let input = json!({ "pullRequestId": id, "expectedHeadOid": head, "mergeMethod": method });
    let answer = ask(&host, query, json!({ "input": input }))?;
    match problems(&answer) {
        None => Ok(()),
        Some(text) if text.to_lowercase().contains("head") && text.to_lowercase().contains("modified") => {
            Err(failed("moved", "There are new commits since you started reading."))
        }
        Some(text) => Err(explain(&host, &text)),
    }
}

/// Comments that are written but not sent, one file for each pull request.
fn draft_path(dir: &Path, repo: &Repo, number: u32) -> Result<PathBuf, PullFailure> {
    if !repo.valid() {
        return Err(failed("other", "This is not the name of a repository."));
    }
    // A comma cannot be in any of the names. Their case makes no difference to GitHub.
    Ok(dir.join(format!("{},{},{},{number}.json", repo.host, repo.owner, repo.name).to_lowercase()))
}

fn drafts_dir() -> Option<PathBuf> {
    Some(settings::default_path()?.with_file_name("reviews"))
}

fn write_draft(dir: &Path, repo: &Repo, number: u32, draft: Option<&Value>) -> Result<(), PullFailure> {
    let path = draft_path(dir, repo, number)?;
    let problem = |e: std::io::Error| failed("other", crate::explain::why(&e));
    let Some(draft) = draft else {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(problem(e)),
            _ => Ok(()),
        };
    };
    std::fs::create_dir_all(dir).map_err(problem)?;
    super::fs::write_atomic(&path, draft.to_string().as_bytes()).map_err(problem)
}

/// Keeps a review that is being written; without a `draft`, forgets it.
#[tauri::command(async)]
pub fn pull_save_draft(repo: Repo, number: u32, draft: Option<Value>) -> Result<(), PullFailure> {
    let dir = drafts_dir().ok_or_else(|| failed("other", "There is no settings folder to keep the review in."))?;
    write_draft(&dir, &repo, number, draft.as_ref())
}

#[tauri::command(async)]
pub fn pull_load_draft(repo: Repo, number: u32) -> Option<Value> {
    let path = draft_path(&drafts_dir()?, &repo, number).ok()?;
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(host: &str, owner: &str, name: &str) -> Repo {
        Repo { host: host.into(), owner: owner.into(), name: name.into() }
    }

    #[test]
    fn remotes_are_read_in_every_form() {
        let ours = Some(repo("github.com", "me", "app.js"));
        for url in [
            "https://github.com/me/app.js.git",
            "https://github.com/me/app.js",
            "https://me:secret@github.com/me/app.js/",
            "git@github.com:me/app.js.git",
            "ssh://git@github.com/me/app.js.git",
            "ssh://git@ssh.github.com:443/me/app.js.git",
            "git@GitHub.com:/me/app.js",
        ] {
            assert_eq!(Repo::from_url(url), ours, "{url}");
        }
        assert_eq!(Repo::from_url("git@git.corp.example:team/app.git"), Some(repo("git.corp.example", "team", "app")));
        for url in ["/srv/git/app.git", "../app", "C:\\code\\app", "file:///srv/me/app", "https://gitlab.com/a/b/c", "-oProxy=x:me/app", "https://github.com/me", "https://github.com/../x"] {
            assert_eq!(Repo::from_url(url), None, "{url}");
        }
    }

    #[test]
    fn the_repository_a_fork_came_from_goes_first() {
        let list = "origin\tgit@github.com:me/app.git (fetch)\norigin\tgit@github.com:me/app.git (push)\nupstream\thttps://github.com/team/app (fetch)\n";
        let names = |chosen| remotes(list, chosen).into_iter().map(|(name, _)| name).collect::<Vec<_>>();
        assert_eq!(names(None), ["upstream", "origin"]);
        assert_eq!(names(Some("origin")), ["origin", "upstream"]);
    }

    #[test]
    fn a_fork_fetches_from_its_parent_the_same_way() {
        let parent = repo("github.com", "team", "app");
        for (from, to) in [
            ("https://github.com/me/app.git", "https://github.com/team/app.git"),
            ("git@github.com:me/app.git", "git@github.com:team/app.git"),
            ("ssh://git@ssh.github.com:443/me/app", "ssh://git@ssh.github.com:443/team/app.git"),
        ] {
            assert_eq!(fetch_url(from, &parent), to);
        }
    }

    #[test]
    fn problems_say_what_to_do() {
        assert_eq!(explain("github.com", "To get started with GitHub CLI, please run:  gh auth login").kind, "signed-out");
        assert_eq!(explain("github.com", "error connecting to api.github.com").kind, "offline");
        assert_eq!(explain("github.com", "Could not resolve to a PullRequest with the number of 9.").kind, "missing");
        let other = explain("github.com", "Pull request is in unstable status");
        assert_eq!(other.message, "GitHub did not accept this.\nDetails: Pull request is in unstable status");
        assert_eq!(problems(&json!({ "data": {}, "errors": [{ "message": "a" }, { "message": "b" }] })).as_deref(), Some("a\nb"));
        assert_eq!(problems(&json!({ "data": {} })), None);
    }

    #[test]
    fn comments_and_replies_go_in_one_request() {
        let one = |line, start| LineComment { path: "a \"b\".rs".into(), line, side: "RIGHT".into(), start_line: start, start_side: None, body: "Why?".into() };
        let replies = [Reply { thread: "T1".into(), body: "Done".into() }];
        let (query, vars) = additions("R1", &[one(4, None), one(9, Some(7)), one(3, Some(3))], &replies).unwrap();
        assert!(query.starts_with("mutation($c0: AddPullRequestReviewThreadInput!, $c1:"));
        assert!(!query.contains("Why?"), "text travels as variables only");
        assert_eq!(vars["c0"], json!({ "pullRequestReviewId": "R1", "path": "a \"b\".rs", "line": 4, "side": "RIGHT", "body": "Why?" }));
        assert_eq!((&vars["c1"]["startLine"], &vars["c1"]["startSide"]), (&json!(7), &json!("RIGHT")));
        assert_eq!(vars["c2"].get("startLine"), None, "one line is not a range");
        assert_eq!(vars["r0"]["pullRequestReviewThreadId"], "T1");
        assert!(additions("R1", &[], &[]).is_none());
        let answer = json!({ "data": { "c0": { "thread": { "comments": { "nodes": [{ "id": "C1" }] } } }, "c1": { "thread": null }, "r0": { "comment": { "id": "C2" } } } });
        assert_eq!(added(&answer, 3), (vec!["C1".to_string(), "C2".to_string()], false));
    }

    #[test]
    fn drafts_have_a_file_for_each_pull_request() {
        let dir = std::env::temp_dir().join(format!("tinta-reviews-{}", std::process::id()));
        let draft = json!({ "comments": [{ "body": "é" }] });
        let app = repo("github.com", "Me", "app");
        write_draft(&dir, &app, 7, Some(&draft)).unwrap();
        let path = draft_path(&dir, &repo("github.com", "me", "App"), 7).unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&std::fs::read(&path).unwrap()).unwrap(), draft);
        write_draft(&dir, &app, 7, None).unwrap();
        write_draft(&dir, &app, 7, None).unwrap();
        assert!(!path.exists());
        assert!(draft_path(&dir, &repo("github.com", "..", "x"), 1).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Tries everything on a real pull request: `TINTA_PULL=<folder>,<number> cargo test a_real_pull -- --ignored`.
    #[test]
    #[ignore = "writes to GitHub"]
    fn a_real_pull_request() {
        let given = std::env::var("TINTA_PULL").unwrap();
        let (root, number) = given.rsplit_once(',').unwrap();
        let number: u32 = number.parse().unwrap();
        let place = pull_place(root.into()).unwrap().unwrap();
        let Repo { host, .. } = place.repo.clone();
        assert_ne!(pull_list(place.repo.clone()).unwrap()["total"], 0);
        let read = || pull_detail(place.repo.clone(), number).unwrap();
        let pull = read();
        println!("{pull:#}");
        let text = |key: &str| pull[key].as_str().unwrap().to_string();
        pull_fetch(root.into(), place.repo.clone(), place.remote.clone(), text("baseRefOid"), text("headRefOid")).unwrap();
        let comment = |line, start_line: Option<u32>, side: &str, body: &str| LineComment {
            path: "cart.js".into(), line, side: side.into(), start_line, start_side: None, body: body.into(),
        };
        let send = |comments: Vec<LineComment>, replies: Vec<Reply>, head: String, event: &str, body: &str| {
            pull_send_review(host.clone(), text("id"), head, event.into(), body.into(), comments, replies, false)
        };
        let before = pull["threads"].as_array().unwrap().len();
        // A line that is not there: nothing at all is sent.
        let wrong = send(vec![comment(2, None, "RIGHT", "kept back"), comment(900, None, "RIGHT", "nowhere")], vec![], text("headRefOid"), "COMMENT", "");
        println!("wrong line: {wrong:?}");
        assert!(wrong.is_err());
        assert_eq!(read()["threads"].as_array().unwrap().len(), before, "nothing is left behind");
        assert_eq!(send(vec![], vec![], "0".repeat(40), "COMMENT", "old").unwrap_err().kind, "moved");
        let three = vec![
            comment(2, None, "RIGHT", "Is it a **share** or a percentage?"),
            comment(7, Some(5), "RIGHT", "Three lines"),
            comment(2, None, "LEFT", "A removed line"),
        ];
        send(three, vec![], text("headRefOid"), "COMMENT", "Looks good overall.").unwrap();
        let now = read();
        let threads = now["threads"].as_array().unwrap();
        assert_eq!(threads.len(), before + 3);
        println!("{:#}", now["threads"]);
        let id = threads.last().unwrap()["id"].as_str().unwrap().to_string();
        send(vec![], vec![Reply { thread: id.clone(), body: "A reply".into() }], text("headRefOid"), "COMMENT", "").unwrap();
        pull_resolve(host.clone(), id.clone(), true).unwrap();
        let now = read();
        let last = now["threads"].as_array().unwrap().iter().find(|t| t["id"] == id.as_str()).unwrap().clone();
        assert_eq!((&last["isResolved"], last["comments"]["nodes"].as_array().unwrap().len()), (&json!(true), 2));
        println!("{:#}", now["reviews"]);
        println!("own approval: {:?}", send(vec![], vec![], text("headRefOid"), "APPROVE", ""));
    }
}
