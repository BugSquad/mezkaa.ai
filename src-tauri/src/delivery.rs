//! Delivery: the push gate and the linked per-repo GitHub PRs for a finished
//! feature. The codebase has exactly two push paths, both here. `push_feature`
//! pushes nothing but a `feature/*` branch, only to an explicit trusted URL
//! (captured by pre-flight before any worker runs) that strictly parses and is
//! one of the project's own remotes. `push_first_commit` pushes only a new
//! project's base branch right after a save from an idea made its first
//! commit: to a github.com URL, holding exactly that one commit and no
//! auto-run file, never forced, bounded in time. PRs go through `gh` behind the `Gh` trait; Mezkaa
//! opens and edits them but never merges. Everything read back from the repo
//! (PR records, config) is worker-writable and validated before use.

use crate::config;
use crate::features::feature_branch;
use crate::git;
use crate::pr_order::{self, Side};
use crate::pr_summary::{self, Outcome, TopState};
use crate::tools;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// ---- Push gate -------------------------------------------------------------

/// A user, host or path segment: non-empty ASCII alphanumerics plus `extra`.
fn is_plain_part(s: &str, extra: &[u8]) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || extra.contains(&b))
}

/// A port or PR number: non-empty ASCII digits, at most 12.
fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.len() <= 12 && s.bytes().all(|b| b.is_ascii_digit())
}

/// Strictly parse a remote URL into `(host, "owner/name")`, case kept. Accepts
/// only `https://host[:port]/owner/name[.git][/]`, `ssh://[git@]host[:port]/...`
/// the same way, and SCP `[git@]host:owner/name[.git]`. No credentials: an
/// https URL carries no user at all and an ssh one at most `git`, so a
/// token-bearing origin is never trusted. Refuses `#`, `?`, `\`, `%`,
/// whitespace, control and non-ASCII characters and more than one `@`, so the
/// host git connects to is always the host parsed here. Errors never echo the
/// URL, which may carry credentials.
pub fn parse_remote(url: &str) -> Result<(String, String), String> {
    let refuse = |why: &str| Err(format!("refusing remote URL: {why}"));
    if url.chars().any(|c| {
        !c.is_ascii() || c.is_ascii_control() || c.is_ascii_whitespace() || matches!(c, '#' | '?' | '\\' | '%')
    }) {
        return refuse("it contains #, ?, \\, %, whitespace, control or non-ASCII characters");
    }
    let (rest, https, scp) = if let Some(r) = url.strip_prefix("https://") {
        (r, true, false)
    } else if let Some(r) = url.strip_prefix("ssh://") {
        (r, false, false)
    } else if url.contains("://") {
        return refuse("only https://, ssh:// and scp-style URLs are allowed");
    } else {
        (url, false, true)
    };
    let (user, rest) = match rest.split_once('@') {
        Some((u, r)) => (Some(u), r),
        None => (None, rest),
    };
    if rest.contains('@') {
        return refuse("more than one @");
    }
    match user {
        Some(_) if https => return refuse("an https URL must not carry a user or token"),
        Some(u) if u != "git" => return refuse("the ssh user must be git"),
        _ => {}
    }
    let (host, path) = if scp {
        match rest.split_once(':') {
            Some(hp) => hp,
            None => return refuse("local paths are not allowed"),
        }
    } else {
        let Some((host_port, path)) = rest.split_once('/') else {
            return refuse("no repository path");
        };
        let host = match host_port.split_once(':') {
            Some((h, port)) if is_digits(port) => h,
            Some(_) => return refuse("the port must be digits"),
            None => host_port,
        };
        (host, path.strip_suffix('/').unwrap_or(path))
    };
    if !is_plain_part(host, b".-") || host.starts_with(['-', '.']) {
        return refuse("the host must be plain [A-Za-z0-9.-]");
    }
    let path = path.strip_suffix(".git").unwrap_or(path);
    let Some((owner, name)) = path.split_once('/') else {
        return refuse("the path must be exactly owner/name");
    };
    for seg in [owner, name] {
        if !is_plain_part(seg, b"._-") || seg == "." || seg == ".." {
            return refuse("the path must be exactly owner/name");
        }
    }
    Ok((host.to_string(), format!("{owner}/{name}")))
}

/// A comparable form of a remote URL, e.g. `github.com/owner/name`: scheme,
/// user, port and `.git` dropped, ASCII-lowercased. `None` if it doesn't
/// strictly parse.
pub fn normalize_remote(url: &str) -> Option<String> {
    let (host, path) = parse_remote(url).ok()?;
    Some(format!("{host}/{path}").to_ascii_lowercase())
}

/// `owner/name` (case kept) for a URL that strictly parses.
pub fn repo_slug(url: &str) -> Option<String> {
    parse_remote(url).ok().map(|(_, path)| path)
}

/// The `owner/name` slug of `url` if it strictly parses and is one of
/// `allowed`; otherwise why not. Messages show only the normalized form.
fn allowed_slug(url: &str, allowed: &[String]) -> Result<String, String> {
    let (host, slug) = parse_remote(url)?;
    let target = format!("{host}/{slug}").to_ascii_lowercase();
    if !allowed.iter().filter_map(|a| normalize_remote(a)).any(|a| a == target) {
        return Err(format!("`{target}` is not one of this project's remotes"));
    }
    Ok(slug)
}

/// Refuses unless `branch` is a well-formed `feature/*` branch and `remote_url`
/// strictly parses and is one of `allowed`.
pub fn check_push(branch: &str, remote_url: &str, allowed: &[String]) -> Result<(), String> {
    if !git::is_feature_branch(branch) {
        return Err(format!("refusing to push `{branch}`: Mezkaa only pushes feature/* branches"));
    }
    allowed_slug(remote_url, allowed)
        .map(|_| ())
        .map_err(|e| format!("refusing to push `{branch}`: {e}"))
}

/// The push path for build runs (the other is `push_first_commit`). Pushes `branch` (without force) to the
/// trusted `url` after `check_push`. The remote name `origin` and its config
/// are never consulted; `git::push_branch` refuses if the repo config holds
/// anything outside the allowlist. It also refuses a branch whose changes
/// since `base_ref` touch files that run code on their own (see
/// `refuse_auto_run_changes`).
pub fn push_feature(root: &Path, branch: &str, url: &str, allowed: &[String], base_ref: &str) -> Result<(), String> {
    check_push(branch, url, allowed)?;
    refuse_auto_run_changes(root, base_ref, branch)?;
    git::push_branch(root, url, branch)
}

/// The second push path, for one case only (spec §15.3): right after a save
/// from an idea made a repository's first commit, its base `branch` goes to
/// the project's github.com `url`. Refused, in words, unless `url` parses as
/// github.com, `branch` is a plain branch name, the branch holds exactly one
/// commit and none of its files is an auto-run path. Then `git::push_first_branch`
/// (no force, no hooks, the config allowlist, one try bounded in time). Called only by
/// `idea_project::save_from_chat` through its injected push.
pub fn push_first_commit(root: &Path, url: &str, branch: &str) -> Result<(), String> {
    let (host, _) = parse_remote(url).map_err(|e| format!("refusing to push the first commit: {e}"))?;
    if !host.eq_ignore_ascii_case("github.com") {
        return Err(format!("refusing to push the first commit: {host} is not github.com"));
    }
    push_one_commit(root, url, branch)
}

/// `push_first_commit` after its URL check: the branch, commit-count and
/// auto-run checks, then the push. Tests reach a local bare repository here.
fn push_one_commit(root: &Path, url: &str, branch: &str) -> Result<(), String> {
    let head = format!("refs/heads/{branch}");
    if !git::is_plain_branch(branch) || git::run_git(root, &["check-ref-format".into(), head.clone()]).is_err() {
        return Err(format!("refusing to push {branch:?}: not a plain branch name"));
    }
    let count = git::run_git(root, &["rev-list".into(), "--count".into(), head.clone()])
        .map_err(|e| format!("could not count the commits on {branch}: {e}"))?;
    if count.trim() != "1" {
        return Err(format!(
            "refusing to push {branch}: it holds {} commits, and Mezkaa pushes only a new project's first commit",
            count.trim()
        ));
    }
    let files = git::run_git(root, &["ls-tree".into(), "-r".into(), "--name-only".into(), "-z".into(), head])
        .map_err(|e| format!("could not list the files in {branch}: {e}"))?;
    let hits: Vec<&str> = files.split('\0').filter(|p| !p.is_empty() && is_auto_run_path(p)).collect();
    if !hits.is_empty() {
        return Err(format!(
            "{branch} holds auto-run files ({}); review them locally and push by hand",
            hits.join(", ")
        ));
    }
    git::push_first_branch(root, url, branch)
}

/// Paths that make code run without anyone choosing to run it: CI on push or
/// PR, editor/IDE tasks and run configs, git hooks and their managers, dev
/// containers and direnv, git attributes/submodules (filters, fetches), and the
/// engines' own settings folders, which the next engine run there loads (Claude's
/// `.claude/`, Codex's `.codex/`, Antigravity's `.agents/`: I2).
/// Entries ending in `/` match a folder of that name at any depth (the path
/// starts with it, or holds it right after a `/`); the rest match a file of that
/// name in any directory. Compared case-insensitively.
const AUTO_RUN_PATHS: &[&str] = &[
    ".github/workflows/",
    ".github/actions/",
    ".gitlab-ci.yml",
    ".circleci/",
    "Jenkinsfile",
    "azure-pipelines.yml",
    "bitbucket-pipelines.yml",
    ".vscode/",
    ".idea/runConfigurations/",
    ".husky/",
    ".githooks/",
    ".pre-commit-config.yaml",
    ".devcontainer/",
    ".envrc",
    ".gitattributes",
    ".gitmodules",
    ".claude/",
    ".codex/",
    ".agents/",
];

/// Whether changing `path` (repo-relative) can make code run on its own.
pub fn is_auto_run_path(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    AUTO_RUN_PATHS.iter().map(|d| d.to_ascii_lowercase()).any(|d| {
        if d.ends_with('/') {
            p.starts_with(&d) || p.contains(&format!("/{d}"))
        } else {
            p == d || p.ends_with(&format!("/{d}"))
        }
    })
}

/// Refuse to push `branch` when a file it adds, changes or deletes since
/// `base_ref` (`git diff base_ref...branch`) is an auto-run path: a worker's
/// CI workflow or hook edit must get a human's look before it reaches GitHub.
/// A diff git can't produce is refused too.
pub fn refuse_auto_run_changes(root: &Path, base_ref: &str, branch: &str) -> Result<(), String> {
    let range = format!("{base_ref}...refs/heads/{branch}");
    let out = git::run_git(root, &["diff".into(), "--name-only".into(), "--no-renames".into(), "-z".into(), range])
        .map_err(|e| format!("could not list the changes in {branch}: {e}"))?;
    let hits: Vec<&str> = out.split('\0').filter(|p| !p.is_empty() && is_auto_run_path(p)).collect();
    if hits.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "{branch} changes auto-run files ({}); review them locally and push by hand",
            hits.join(", ")
        ))
    }
}

// ---- PR records and bodies ---------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PrRecord {
    pub component: String,
    pub repo: String,
    pub url: String,
    pub base: String,
    pub incomplete: bool,
    /// The tickets the PR carried when it was written (older records lack it).
    #[serde(default)]
    pub tickets: Vec<PrTicket>,
    /// The PR's title as last written (older records lack it).
    #[serde(default)]
    pub title: String,
    /// The body's sections after `## Merge order` (`pr_body`'s output) as last
    /// written, so the body can be rebuilt without a feature report.
    #[serde(default)]
    pub body_rest: String,
    /// `body_hash` of the whole body last written to the PR.
    #[serde(default)]
    pub body_hash: String,
    /// The component's default branch at the last delivery (e.g. `main`): the
    /// summary job's merge order reads against `refs/remotes/origin/<it>`, as
    /// delivery does (older records lack it).
    #[serde(default)]
    pub default_base: String,
}

/// One ticket a PR carried: merged (`parked: None`) or parked with its short reason.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct PrTicket {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parked: Option<String>,
}

/// The report's merged tickets in order, then its parked ones.
pub fn pr_tickets(report: &FeatureReport) -> Vec<PrTicket> {
    let merged = report.merged.iter().map(|(id, title)| PrTicket { id: id.clone(), title: title.clone(), parked: None });
    let parked = report.parked.iter().map(|(id, title, reason)| PrTicket {
        id: id.clone(), title: title.clone(), parked: Some(crate::timeline::park_head(reason)) });
    merged.chain(parked).collect()
}

/// What delivery needs from pre-flight (`preflight` fills it). `allowed` holds
/// each component's `origin` URL; `base_names[root]` is e.g. `main` and
/// `base_refs[root]` e.g. `refs/remotes/origin/main`.
#[derive(Debug, Default, Clone)]
pub struct DeliveryContext {
    pub allowed: Vec<String>,
    pub base_names: HashMap<String, String>,
    pub base_refs: HashMap<String, String>,
    /// Component root → its `origin` URL as captured by pre-flight before any
    /// worker ran: the only URL a feature is pushed to. A component without
    /// an entry is never delivered.
    pub urls: HashMap<String, String>,
}

pub fn pr_record_path(root: &Path, slug: &str) -> PathBuf {
    root.join(".mezkaa").join("features").join(format!("{slug}.json"))
}

pub fn load_pr_record(root: &Path, slug: &str) -> Option<PrRecord> {
    let text = std::fs::read_to_string(pr_record_path(root, slug)).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn save_pr_record(root: &Path, slug: &str, rec: &PrRecord) -> Result<(), String> {
    let path = pr_record_path(root, slug);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }
    let json = serde_json::to_string_pretty(rec).map_err(|e| e.to_string())?;
    std::fs::write(&path, json).map_err(|e| format!("write {}: {e}", path.display()))
}

/// A delivered feature: merged stories and parked ones as `(id, title)` /
/// `(id, title, reason)`, and the slugs of the features it is stacked on.
#[derive(Clone, Debug, Default)]
pub struct FeatureReport {
    pub name: String,
    pub slug: String,
    pub merged: Vec<(String, String)>,
    pub parked: Vec<(String, String, String)>,
    pub stacked_on: Vec<String>,
    /// Base-branch test health per component (keyed like `pr_body`'s `component`).
    pub base_health: HashMap<String, BaseHealth>,
    /// Out-of-scope changes the Judge kept: `(story id, kept record)`.
    pub scope_kept: Vec<(String, crate::scope::ScopeKept)>,
    /// Rulings the owner has to confirm: (story id, question, answer).
    pub to_confirm: Vec<(String, String, String)>,
}

/// What a component's base branch already had wrong, and what the feature fixed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BaseHealth {
    pub base: String,
    pub still_failing: Vec<String>,
    pub fixed: Vec<String>,
}

pub fn pr_title(r: &FeatureReport) -> String {
    let name = one_line(&r.name);
    if r.parked.is_empty() {
        name
    } else {
        format!("[Incomplete] {name}")
    }
}

/// Card text on one line, so a multi-line title or reason can't break the list.
pub(crate) fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Free text made inert for a PR description: outside code spans, an `@` before a
/// letter, digit or `_` and a `#` before a digit get a zero-width space (as the
/// HTML entity `&#8203;`), so GitHub neither notifies a user nor links an issue.
/// A code span is a run of N backticks to the next run of exactly N backticks and
/// is copied as it is; an unclosed run is ordinary text.
pub(crate) fn inert(s: &str) -> String {
    let c: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < c.len() {
        if c[i] == '`' {
            let mut n = 1;
            while i + n < c.len() && c[i + n] == '`' {
                n += 1;
            }
            // Find the next run of exactly `n` backticks.
            let mut j = i + n;
            let mut close = None;
            while j < c.len() {
                if c[j] == '`' {
                    let mut m = 1;
                    while j + m < c.len() && c[j + m] == '`' {
                        m += 1;
                    }
                    if m == n {
                        close = Some(j + m);
                        break;
                    }
                    j += m;
                } else {
                    j += 1;
                }
            }
            match close {
                Some(end) => {
                    out.extend(&c[i..end]);
                    i = end;
                }
                None => {
                    out.extend(&c[i..i + n]);
                    i += n;
                }
            }
            continue;
        }
        out.push(c[i]);
        let next = c.get(i + 1).copied();
        match (c[i], next) {
            ('@', Some(n)) if n.is_ascii_alphanumeric() || n == '_' => out.push_str("&#8203;"),
            ('#', Some(n)) if n.is_ascii_digit() => out.push_str("&#8203;"),
            _ => {}
        }
        i += 1;
    }
    out
}

/// The PR description's sections after `## Merge order` (the "rest" that
/// `compose_body` appends and `PrRecord::body_rest` keeps). `siblings` are
/// `(component, url)` for the same feature's PRs in the other repos.
pub fn pr_body(r: &FeatureReport, component: &str, siblings: &[(String, String)]) -> String {
    let mut b = String::from("## Stories\n\n");
    if r.merged.is_empty() {
        b.push_str("None finished.\n");
    }
    for (id, title) in &r.merged {
        b.push_str(&format!("- {} {}\n", inert(&one_line(id)), inert(&one_line(title))));
    }
    if !r.parked.is_empty() {
        b.push_str("\n## Not finished\n\n");
        for (id, title, reason) in &r.parked {
            b.push_str(&format!("- {} {}: {}\n", inert(&one_line(id)), inert(&one_line(title)), inert(&one_line(&crate::timeline::park_head(reason)))));
        }
    }
    if !r.to_confirm.is_empty() {
        b.push_str("\n## Decisions to confirm\n\nMezkaa's Judge answered these during the unattended run. Check each one; if you disagree, say so on this PR.\n\n");
        for (id, q, a) in &r.to_confirm {
            b.push_str(&format!("- {}: {} → {}\n", inert(&one_line(id)), inert(&one_line(q)), inert(&one_line(a))));
        }
    }
    if let Some(h) = r.base_health.get(component).filter(|h| !h.still_failing.is_empty() || !h.fixed.is_empty()) {
        b.push_str(&format!(
            "\n## Already failing on `{}` (not caused by this feature)\n\n",
            one_line(&h.base)
        ));
        if h.still_failing.is_empty() {
            b.push_str("None any more.\n");
        }
        for id in &h.still_failing {
            b.push_str(&format!("- {}\n", inert(&one_line(id))));
        }
        if !h.fixed.is_empty() {
            b.push_str("\n### Fixed along the way\n\n");
            for id in &h.fixed {
                b.push_str(&format!("- {}\n", inert(&one_line(id))));
            }
        }
    }
    if !r.scope_kept.is_empty() {
        b.push_str("\n## Out-of-scope changes kept (Judge decision)\n\n");
        for (story, k) in &r.scope_kept {
            b.push_str(&format!(
                "- {}: {} — {}\n",
                inert(&one_line(story)),
                inert(&one_line(&k.finding)),
                inert(&one_line(&k.justification))
            ));
        }
    }
    if !siblings.is_empty() {
        b.push_str("\n## Linked PRs\n\n");
        for (component, url) in siblings {
            b.push_str(&format!("- {}: {url}\n", inert(&one_line(component))));
        }
    }
    b.push_str("\nBuilt by Mezkaa. Mezkaa never merges; please test and merge yourself.\n");
    b
}

// ---- The composed PR body ------------------------------------------------------

/// Serializes every write of a PR's body, so a body built from older inputs
/// never lands after a newer one. Delivery holds it around one PR's top
/// sections (`top_for`), compose, its `gh pr create`/`edit`/`ready` calls (and
/// the adopt's `gh pr view` when create finds the PR already there) and record
/// save; the summary job and the refresh pass hold it only around a record
/// reload, compose, their one `gh pr edit` and record save. The merge order's
/// reads (other PRs' `gh pr view` states, git) always come before it. Never
/// held with `OrchState` or `Db`, and never across an engine run.
pub static PR_BODY: Mutex<()> = Mutex::new(());

/// `PR_BODY`, taken even when a holder panicked (it guards no data).
pub(crate) fn pr_body_lock() -> MutexGuard<'static, ()> {
    PR_BODY.lock().unwrap_or_else(|e| e.into_inner())
}

/// The whole PR body: the top sections (`top_for`), the merge order
/// (`merge_order_for`), then the rest (`pr_body`).
pub fn compose_body(top: &str, order: &str, rest: &str) -> String {
    format!("{top}\n\n## Merge order\n\n{order}\n\n{rest}")
}

/// A hash of a written body that is the same on every build: its byte length
/// and its 64-bit FNV-1a, in hex (`std`'s `DefaultHasher` may change between
/// Rust versions).
pub fn body_hash(body: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in body.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{}-{h:016x}", body.len())
}

/// The top sections for the PR of feature `slug` in `root`, whose branch is at
/// `head`: a summary stored for that very head (written, or failed with its
/// reason); else the ticket text with the "Writing…" line when a summary run
/// will follow (`writing`); else the ticket text alone. The ticket text is
/// read for `tickets`' finished ones, skipping any whose file is gone.
pub fn top_for(root: &Path, slug: &str, head: &str, writing: bool, tickets: &[PrTicket]) -> String {
    let texts: Vec<pr_summary::TicketText> = tickets
        .iter()
        .filter(|t| t.parked.is_none())
        .filter_map(|t| pr_summary::ticket_text(root, &t.id))
        .collect();
    let stored = pr_summary::load(root, slug).filter(|s| !head.is_empty() && s.head == head);
    let state = match &stored {
        Some(s) => match &s.outcome {
            Outcome::Written(f) => TopState::Summary(f),
            Outcome::Failed(reason) => TopState::Failed(reason),
        },
        None if writing => TopState::Writing,
        None => TopState::Fallback,
    };
    pr_summary::top_sections(state, &texts)
}

/// A record's finished tickets.
fn finished(tickets: &[PrTicket]) -> Vec<String> {
    tickets.iter().filter(|t| t.parked.is_none()).map(|t| t.id.clone()).collect()
}

/// The keys `feature/<slug>` carries beyond `default_ref`; none, logged, when
/// git cannot say.
fn carried(root: &Path, slug: &str, default_ref: &str) -> Option<BTreeSet<String>> {
    match pr_order::tickets_carried(root, &format!("refs/heads/{}", feature_branch(slug)), default_ref) {
        Ok(keys) => Some(keys),
        Err(e) => {
            eprintln!("[mezkaa] merge order: could not read {}: {}", feature_branch(slug), one_line(&e));
            None
        }
    }
}

/// This PR as the merge order sees it. A PR not yet created has number 0.
/// `None` when git cannot read its branch: then no order can be worked out.
fn this_side(root: &Path, slug: &str, rec: &PrRecord, default_ref: &str) -> Option<Side> {
    Some(Side {
        number: pr_order::pr_number(&rec.url).unwrap_or(0),
        slug: slug.to_string(),
        own: finished(&rec.tickets),
        carries: carried(root, slug, default_ref)?,
    })
}

/// Every other open Mezkaa PR of `root`, from its saved records (as
/// `pulls::load_saved` lists them): only a record whose URL is a PR of `repo`
/// (this component's trusted `owner/name`) and whose `gh pr view` state is not
/// `MERGED` or `CLOSED`. A state that cannot be read counts as open (ruling
/// R13: a stale "merge after" at worst, never a wrong "Independent"), logged;
/// a branch git cannot read carries nothing, so the PR still counts by its own
/// tickets but names no cycle. Each state read is `Gh::read`, bounded in
/// production (`RealGh`: `GH_LIMIT`).
fn other_sides(root: &Path, slug: &str, repo: &str, default_ref: &str, gh: &dyn Gh) -> Vec<Side> {
    let Ok(rd) = std::fs::read_dir(root.join(".mezkaa").join("features")) else { return Vec::new() };
    let mut names: Vec<String> = rd.flatten().filter_map(|e| e.file_name().to_str().map(String::from)).collect();
    names.sort();
    let mut out = Vec::new();
    for name in names {
        let Some(other) = name.strip_suffix(".json").filter(|s| *s != slug) else { continue };
        let Some(rec) = load_pr_record(root, other) else { continue };
        if let Err(why) = validate_pr_url(&rec.url, repo) {
            eprintln!("[mezkaa] merge order: leaving out {other}: {why}");
            continue;
        }
        match gh.read(&gh_state_argv(&rec.url, repo)) {
            Ok(s) if one_line(&s) == "OPEN" => {}
            Ok(_) => continue,
            Err(e) => {
                eprintln!("[mezkaa] merge order: counting {} as open: gh pr view failed: {}", rec.url, one_line(&e));
            }
        }
        let Some(number) = pr_order::pr_number(&rec.url) else { continue };
        let carries = carried(root, other, default_ref).unwrap_or_default();
        out.push(Side { number, slug: other.to_string(), own: finished(&rec.tickets), carries });
    }
    out
}

/// The order's text for `this`, whose PR targets `base`; `pr_order::UNREAD`
/// when this PR's branch could not be read.
fn order_for(this: Option<&Side>, base: &str, others: &[Side]) -> String {
    match this {
        Some(this) => pr_order::order_text(&pr_order::merge_order(this, base.strip_prefix("feature/"), others)),
        None => pr_order::UNREAD.to_string(),
    }
}

/// The `## Merge order` text of feature `slug`'s PR `rec` in `root`: which
/// other open Mezkaa PRs of the same repository it must merge after, read from
/// the ticket merges each branch carries beyond `default_ref`
/// (`refs/remotes/origin/<default>`). Only reads: `gh pr view` states and
/// local git refs. Never fails: another PR whose state it cannot read counts
/// as open, and when this PR's own branch cannot be read the text says so
/// (`pr_order::UNREAD`).
pub fn merge_order_for(root: &Path, slug: &str, rec: &PrRecord, default_ref: &str, gh: &dyn Gh) -> String {
    let this = this_side(root, slug, rec, default_ref);
    order_for(this.as_ref(), &rec.base, &other_sides(root, slug, &rec.repo, default_ref, gh))
}

// ---- gh ----------------------------------------------------------------------

pub trait Gh {
    fn run(&self, args: &[String]) -> Result<String, String>;
    /// A read that must not hold its caller up for long (the merge order's
    /// sibling state reads). `RealGh` bounds it to `GH_LIMIT`; any other `Gh`
    /// is already bounded or a fake, and reads through `run`.
    fn read(&self, args: &[String]) -> Result<String, String> {
        self.run(args)
    }
}

/// The bound of one bounded `gh` call: the Pull requests screen's reads
/// (`pulls::TimedGh`) and delivery's sibling state reads (`RealGh::read`).
pub const GH_LIMIT: Duration = Duration::from_secs(15);

/// Run `cmd`, give up after `limit` (kill the child, reap it, return an `Err`).
/// Output is read on threads so a full pipe cannot stall the child.
pub(crate) fn run_limited(mut cmd: Command, limit: Duration) -> Result<String, String> {
    use std::io::Read;
    use std::process::Stdio;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn gh: {e}"))?;
    fn drain(mut pipe: impl Read + Send + 'static) -> std::sync::mpsc::Receiver<Vec<u8>> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            let _ = tx.send(buf);
        });
        rx
    }
    let out_rx = child.stdout.take().map(drain);
    let err_rx = child.stderr.take().map(drain);
    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("gh timed out after {limit:?}"));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(e) => return Err(format!("wait for gh: {e}")),
        }
    };
    let grab = |rx: Option<std::sync::mpsc::Receiver<Vec<u8>>>| {
        rx.and_then(|r| r.recv_timeout(Duration::from_secs(2)).ok()).map(|b| String::from_utf8_lossy(&b).trim().to_string()).unwrap_or_default()
    };
    let (out, err) = (grab(out_rx), grab(err_rx));
    if status.success() {
        Ok(out)
    } else {
        Err(if err.is_empty() { format!("gh exited with {status}") } else { err })
    }
}

/// Runs the real `gh` CLI, resolved like the other tools Mezkaa spawns. A call
/// that never reached GitHub is tried again (`git::retry_network`); a `read`
/// is one try bounded to `GH_LIMIT`.
pub struct RealGh;

impl Gh for RealGh {
    fn read(&self, args: &[String]) -> Result<String, String> {
        let mut cmd = Command::new(tools::resolve_tool_bin("gh"));
        cmd.args(args).env("PATH", tools::child_path());
        run_limited(cmd, GH_LIMIT)
    }

    fn run(&self, args: &[String]) -> Result<String, String> {
        git::retry_network(|| {
            let out = Command::new(tools::resolve_tool_bin("gh"))
                .args(args)
                .env("PATH", tools::child_path())
                .output()
                .map_err(|e| format!("spawn gh: {e}"))?;
            if out.status.success() {
                Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
            } else {
                let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                Err(if err.is_empty() { format!("gh exited with {}", out.status) } else { err })
            }
        })
    }
}

/// `repo` is the `owner/name` slug of the trusted URL, so gh never infers the
/// repo from a working directory.
pub fn gh_create_argv(
    repo: &str,
    base: &str,
    head: &str,
    title: &str,
    body_file: &Path,
    draft: bool,
) -> Vec<String> {
    let mut a: Vec<String> = vec![
        "pr".into(),
        "create".into(),
        "--repo".into(),
        repo.into(),
        "--base".into(),
        base.into(),
        "--head".into(),
        head.into(),
        "--title".into(),
        title.into(),
        "--body-file".into(),
        body_file.to_string_lossy().into(),
    ];
    if draft {
        a.push("--draft".into());
    }
    a
}

pub fn gh_edit_argv(url: &str, title: &str, body_file: &Path) -> Vec<String> {
    vec![
        "pr".into(),
        "edit".into(),
        url.into(),
        "--title".into(),
        title.into(),
        "--body-file".into(),
        body_file.to_string_lossy().into(),
    ]
}

/// The PR for `head` in `repo` as JSON (`url`, `isDraft`, `state`), for when
/// the local record was lost or rejected.
pub fn gh_view_argv(head: &str, repo: &str) -> Vec<String> {
    vec![
        "pr".into(),
        "view".into(),
        head.into(),
        "--repo".into(),
        repo.into(),
        "--json".into(),
        "url,isDraft,state".into(),
    ]
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrView {
    url: String,
    is_draft: bool,
    state: String,
}

/// Accept only `https://github.com/<slug>/pull/<digits>` for this component's
/// slug (GitHub names are case-insensitive). PR URLs come back from gh output
/// and from worker-writable records, and they are what `gh pr edit`/`ready`
/// act on, so anything else could point those commands at another repo's PR.
fn validate_pr_url(url: &str, slug: &str) -> Result<(), String> {
    // Match the slug as a prefix rather than splitting at the first `/pull/`,
    // which would reject an owner or repo named `pull`.
    let ok = url.strip_prefix("https://github.com/").is_some_and(|rest| {
        rest.get(..slug.len()).is_some_and(|s| s.eq_ignore_ascii_case(slug))
            && rest[slug.len()..].strip_prefix("/pull/").is_some_and(is_digits)
    });
    if ok {
        Ok(())
    } else {
        Err(format!("`{}` is not a PR URL for {slug}", one_line(url)))
    }
}

/// Owner, name and number of a `https://github.com/<owner>/<name>/pull/<digits>`
/// link, or `None` for anything else. Only for a link that `is_project_pr_url`
/// already passed: this is a split, not a trust check.
pub(crate) fn pr_parts(url: &str) -> Option<(String, String, u64)> {
    let mut it = url.strip_prefix("https://github.com/")?.split('/');
    let (owner, name, kind, number) = (it.next()?, it.next()?, it.next()?, it.next()?);
    if it.next().is_some() || owner.is_empty() || name.is_empty() || kind != "pull" || !is_digits(number) {
        return None;
    }
    Some((owner.to_string(), name.to_string(), number.parse().ok()?))
}

/// True when `url` is a PR of one of `slugs` (the same check delivery applies
/// before it acts on a PR link).
pub fn is_project_pr_url(url: &str, slugs: &[String]) -> bool {
    slugs.iter().any(|slug| validate_pr_url(url, slug).is_ok())
}

/// The PR URL on the last stdout line (gh prints progress lines before it).
fn pr_url(out: &str, slug: &str) -> Result<String, String> {
    let url = out.lines().last().unwrap_or("").trim();
    validate_pr_url(url, slug)?;
    Ok(url.to_string())
}

/// Mark a PR ready for review, or back to draft with `--undo`.
pub fn gh_ready_argv(url: &str, ready: bool) -> Vec<String> {
    let mut a: Vec<String> = vec!["pr".into(), "ready".into(), url.into()];
    if !ready {
        a.push("--undo".into());
    }
    a
}

static BODY_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Write `body` to a fresh file under the temp dir, run `f` on its path, and
/// remove the file whether `f` succeeded or not. `create_new` never follows or
/// reuses an existing path.
pub(crate) fn with_body_file<T>(body: &str, f: impl FnOnce(&Path) -> Result<T, String>) -> Result<T, String> {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let seq = BODY_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir()
        .join(format!("mezkaa-pr-body-{}-{nanos}-{seq}.md", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|e| format!("create PR body file {}: {e}", path.display()))?;
    let written = file.write_all(body.as_bytes());
    drop(file);
    let out = written.map_err(|e| format!("write PR body file: {e}")).and_then(|_| f(&path));
    let _ = std::fs::remove_file(&path);
    out
}

// ---- Delivery ----------------------------------------------------------------

/// Stack on the first dependency's feature branch once the remote has it;
/// until then (or when not stacked) target the component's default branch.
/// `has_branch` asks the remote; its errors propagate rather than silently
/// picking the default.
fn choose_base(
    r: &FeatureReport,
    default_base: &str,
    has_branch: impl Fn(&str) -> Result<bool, String>,
) -> Result<String, String> {
    if let Some(dep) = r.stacked_on.first() {
        let branch = feature_branch(dep);
        if has_branch(&branch)? {
            return Ok(branch);
        }
    }
    Ok(default_base.to_string())
}

/// The open PR for `head` in `slug`, adopted when `gh pr create` reports one
/// already exists: `(url, is_draft)`. Refuses a PR that isn't open or whose
/// URL isn't this repo's.
fn adopt_existing_pr(gh: &dyn Gh, head: &str, slug: &str) -> Result<(String, bool), String> {
    let out = gh.run(&gh_view_argv(head, slug)).map_err(|e| format!("gh pr view failed: {e}"))?;
    let view: PrView =
        serde_json::from_str(&out).map_err(|e| format!("gh pr view printed unexpected JSON: {e}"))?;
    if view.state != "OPEN" {
        return Err(format!("the existing PR for `{head}` is {}, not open; not adopting it", one_line(&view.state)));
    }
    validate_pr_url(&view.url, slug)?;
    Ok((view.url, view.is_draft))
}

/// The state (`OPEN`, `MERGED`, `CLOSED`) of the PR at `url` in `repo`.
pub fn gh_state_argv(url: &str, repo: &str) -> Vec<String> {
    vec![
        "pr".into(),
        "view".into(),
        url.into(),
        "--repo".into(),
        repo.into(),
        "--json".into(),
        "state".into(),
        "-q".into(),
        ".state".into(),
    ]
}

/// The title and body (JSON `{"title","body"}`) of the PR at `url` in `repo`:
/// a read, for an older record that lacks them (`pr_summary_run::recover_rest`).
pub fn gh_view_body_argv(url: &str, repo: &str) -> Vec<String> {
    vec![
        "pr".into(),
        "view".into(),
        url.into(),
        "--repo".into(),
        repo.into(),
        "--json".into(),
        "title,body".into(),
    ]
}

/// What `deliver_feature` did: the PRs it opened or updated, and a
/// `(component, why)` line for each component it deliberately left alone.
#[derive(Debug, Default)]
pub struct Delivery {
    pub records: Vec<PrRecord>,
    pub skipped: Vec<(String, String)>,
    /// The components whose PR existed before this delivery (edited or adopted, not created).
    pub updated: Vec<String>,
    /// The components whose PR this delivery did not change: the push moved
    /// nothing on origin, and the PR's tickets and incomplete mark are the
    /// saved record's. Their `pr_opened` is marked unchanged and raises no
    /// notice (`JudgeEvent::unchanged`).
    pub unchanged: Vec<String>,
}

/// Whether pushing `branch` in `root` moves origin's copy of it: the local
/// branch differs from `refs/remotes/origin/<branch>` as pre-flight's fetch left
/// it (a push to the trusted URL never updates that ref), or either is missing.
/// Read from local refs only, so no network call.
fn push_moves(root: &Path, branch: &str) -> bool {
    let tip = |r: String| git::run_git(root, &["rev-parse".into(), "--verify".into(), "--quiet".into(), r]).ok();
    match (tip(format!("refs/heads/{branch}")), tip(format!("refs/remotes/origin/{branch}"))) {
        (Some(local), Some(remote)) => local != remote,
        _ => true,
    }
}

/// Push the feature branch and open (or update) its PR in every component,
/// then link the PRs to each other. `comps` is `(root, default_base_branch,
/// trusted_url)`, the URL captured by pre-flight. Every URL must strictly parse
/// and be in `allowed` before anything is pushed; its `owner/name` is the
/// `--repo` for every gh call and the record's `repo`. `push(root, url,
/// branch, base_ref)` is `push_feature` in production; `base_ref` is what the
/// PR's changes are measured against (`refs/remotes/origin/<base>`, or the
/// dependency's local branch when stacked). `scan(root, base_ref, branch)` is
/// `refuse_auto_run_changes` in production: it runs for every component before
/// any is pushed, so one refused repo leaves the whole feature unpushed
/// (`push_feature` scans again, as a backstop). A saved PR record is only trusted
/// if its URL is this repo's PR URL; otherwise it is ignored (and logged).
/// A component is skipped, with nothing pushed or edited, when its recorded PR
/// is no longer open, or when it has no record and the feature branch is
/// already in `origin/<default_base>`.
/// Returns every record, or the first error; records saved so far stay saved.
/// A drifted base (e.g. the dependency merged) updates the record only; the
/// open PR's base is not edited.
/// Each body is `compose_body(top_for, merge order, pr_body)`, written under
/// `PR_BODY` with the record's save; the record keeps the title, the rest, the
/// written body's hash and the component's default base (`default_base`). The top carries the "Writing…" line unless the
/// delivery moved nothing (`Delivery::unchanged`) or a summary for the
/// branch's tip is stored. The merge order's reads never fail a delivery.
pub fn deliver_feature(
    report: &FeatureReport,
    comps: &[(String, String, String)],
    allowed: &[String],
    gh: &dyn Gh,
    scan: &dyn Fn(&Path, &str, &str) -> Result<(), String>,
    push: &dyn Fn(&Path, &str, &str, &str) -> Result<(), String>,
) -> Result<Delivery, String> {
    let head = feature_branch(&report.slug);
    let title = pr_title(report);
    let incomplete = !report.parked.is_empty();
    let tickets = pr_tickets(report);
    let component_of = |root: &Path| {
        root.file_name()
            .map_or_else(|| root.to_string_lossy().to_string(), |n| n.to_string_lossy().to_string())
    };
    let mut slugs = Vec::new();
    for (root, _, url) in comps {
        let slug = allowed_slug(url, allowed).map_err(|e| format!("{}: {e}", component_of(Path::new(root))))?;
        slugs.push(slug);
    }
    // First decide every component: skipped, or pushed against `base_ref`.
    let mut skipped: Vec<(String, String)> = Vec::new();
    let mut planned = Vec::new();
    for ((root, default_base, url), slug) in comps.iter().zip(slugs) {
        let root = Path::new(root);
        let component = component_of(root);
        let prev = load_pr_record(root, &report.slug).filter(|prev| {
            match validate_pr_url(&prev.url, &slug) {
                Ok(()) => true,
                Err(why) => {
                    eprintln!("[mezkaa] {component}: ignoring saved PR record for {head}: {why}");
                    false
                }
            }
        });
        // A merged or closed PR is finished: never push to it or edit it.
        if let Some(prev) = &prev {
            let state = gh
                .run(&gh_state_argv(&prev.url, &slug))
                .map_err(|e| format!("{component}: gh pr view failed: {e}"))?;
            let state = one_line(&state);
            if state != "OPEN" {
                let state = if state.is_empty() { "in an unknown state".to_string() } else { state };
                skipped.push((component, format!("PR {} is {state}; not updated", prev.url)));
                continue;
            }
        } else if git::is_ancestor(root, &format!("refs/heads/{head}"), &format!("refs/remotes/origin/{default_base}")) {
            skipped.push((component, format!("{head} is already in {default_base}; nothing to deliver")));
            continue;
        }
        let base = choose_base(report, default_base, |b| git::remote_has_branch(root, url, b))
            .map_err(|e| format!("{component}: {e}"))?;
        let base_ref = if &base == default_base {
            format!("refs/remotes/origin/{base}")
        } else {
            format!("refs/heads/{base}")
        };
        planned.push((root, component, url, slug, prev, base, base_ref, default_base));
    }
    // Then scan them all before pushing any: a multi-repo feature is never
    // half-delivered because one repo touches auto-run files.
    for (root, component, _, _, _, _, base_ref, _) in &planned {
        scan(root, base_ref, &head).map_err(|e| format!("{component}: {e}"))?;
    }
    let mut records: Vec<PrRecord> = Vec::new();
    // Per record, what its linking edit rebuilds the body from: the root, the
    // branch tip, whether a summary run follows, and the merge order text.
    let mut composed: Vec<(&Path, String, bool, String)> = Vec::new();
    let mut updated: Vec<String> = Vec::new();
    let mut unchanged: Vec<String> = Vec::new();
    for (root, component, url, slug, prev, base, base_ref, default_base) in planned {
        // Read before the push: a PR is unchanged when the push moves nothing
        // and its saved record already holds these tickets and this mark.
        let same = !push_moves(root, &head)
            && prev.as_ref().is_some_and(|p| p.tickets == tickets && p.incomplete == incomplete);
        push(root, url, &head, &base_ref).map_err(|e| format!("{component}: {e}"))?;
        if same {
            unchanged.push(component.clone());
        }
        let tip = git::run_git(root, &["rev-parse".into(), "--verify".into(), "--quiet".into(), format!("refs/heads/{head}")])
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        // A delivery that moved nothing starts no summary run: no "Writing…" line.
        let writing = !same;
        let default_ref = format!("refs/remotes/origin/{default_base}");
        let mut rec = PrRecord {
            component: component.clone(),
            repo: slug.clone(),
            url: prev.as_ref().map(|p| p.url.clone()).unwrap_or_default(),
            base: base.clone(),
            incomplete,
            tickets: tickets.clone(),
            title: title.clone(),
            body_rest: pr_body(report, &component, &[]),
            body_hash: String::new(),
            default_base: default_base.clone(),
        };
        // The merge order's reads (other PRs' states, git) come before the lock.
        let others = other_sides(root, &report.slug, &slug, &default_ref, gh);
        let this = this_side(root, &report.slug, &rec, &default_ref);
        let mut order = order_for(this.as_ref(), &base, &others);
        let body_lock = pr_body_lock();
        let top = top_for(root, &report.slug, &tip, writing, &tickets);
        let body = compose_body(&top, &order, &rec.body_rest);
        let edit_body = |url: &str, body: &str| -> Result<(), String> {
            with_body_file(body, |f| gh.run(&gh_edit_argv(url, &title, f)))
                .map(|_| ())
                .map_err(|e| format!("{component}: gh pr edit failed: {e}"))
        };
        // Update an existing PR's title and body, and match its draft state.
        let edit_pr = |url: &str, was_draft: bool| -> Result<(), String> {
            edit_body(url, &body)?;
            if was_draft != incomplete {
                gh.run(&gh_ready_argv(url, !incomplete))
                    .map_err(|e| format!("{component}: gh pr ready failed: {e}"))?;
            }
            Ok(())
        };
        rec.url = match prev {
            Some(prev) => {
                edit_pr(&prev.url, prev.incomplete)?;
                updated.push(component.clone());
                prev.url
            }
            None => {
                let created = with_body_file(&body, |f| {
                    gh.run(&gh_create_argv(&slug, &base, &head, &title, f, incomplete))
                });
                match created {
                    Ok(out) => pr_url(&out, &slug).map_err(|e| format!("{component}: gh pr create: {e}"))?,
                    // The PR exists but our record of it was lost or rejected:
                    // adopt it (if open and ours) and carry on as an edit.
                    Err(e) if e.contains("already exists") => {
                        let (url, was_draft) =
                            adopt_existing_pr(gh, &head, &slug).map_err(|e| format!("{component}: {e}"))?;
                        edit_pr(&url, was_draft)?;
                        updated.push(component.clone());
                        url
                    }
                    Err(e) => return Err(format!("{component}: gh pr create failed: {e}")),
                }
            }
        };
        // Saved first: the PR now exists on GitHub, whatever happens next.
        rec.body_hash = body_hash(&body);
        save_pr_record(root, &report.slug, &rec)?;
        // The order was written before this PR's number was known: a cycle
        // line names it, so write the body again when the number changes it.
        // A failed rewrite keeps the saved record and never fails the delivery.
        let known = this.map(|this| Side { number: pr_order::pr_number(&rec.url).unwrap_or(0), ..this });
        let renumbered = order_for(known.as_ref(), &base, &others);
        if renumbered != order {
            let again = compose_body(&top, &renumbered, &rec.body_rest);
            match edit_body(&rec.url, &again) {
                Ok(()) => {
                    rec.body_hash = body_hash(&again);
                    if let Err(e) = save_pr_record(root, &report.slug, &rec) {
                        eprintln!("[mezkaa] {component}: could not save the PR record after renumbering: {}", one_line(&e));
                    }
                }
                Err(e) => eprintln!("[mezkaa] could not rewrite the merge order with the PR's number: {}", one_line(&e)),
            }
            // The linking edit, if any, writes the right number either way.
            order = renumbered;
        }
        drop(body_lock);
        records.push(rec);
        composed.push((root, tip, writing, order));
    }
    let links: Vec<(String, String)> = records.iter().map(|r| (r.component.clone(), r.url.clone())).collect();
    for (i, (rec, (root, tip, writing, order))) in records.iter_mut().zip(&composed).enumerate() {
        let siblings: Vec<(String, String)> =
            links.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, l)| l.clone()).collect();
        if siblings.is_empty() {
            continue;
        }
        // Held to the end of this PR's linking edit and record save.
        let _body_lock = pr_body_lock();
        let rest = pr_body(report, &rec.component, &siblings);
        let body = compose_body(&top_for(root, &report.slug, tip, *writing, &rec.tickets), order, &rest);
        with_body_file(&body, |f| gh.run(&gh_edit_argv(&rec.url, &title, f)))
            .map_err(|e| format!("{}: gh pr edit (linking) failed: {e}", rec.component))?;
        rec.body_rest = rest;
        rec.body_hash = body_hash(&body);
        save_pr_record(root, &report.slug, rec)?;
    }
    Ok(Delivery { records, skipped, updated, unchanged })
}

// ---- Pre-flight --------------------------------------------------------------

/// True for a `viewerPermission` that can push a branch: `ADMIN`, `MAINTAIN`
/// or `WRITE`.
pub fn parse_permission(s: &str) -> bool {
    matches!(s.trim().to_ascii_uppercase().as_str(), "ADMIN" | "MAINTAIN" | "WRITE")
}

/// `slug`'s permission for the logged-in user, pinned to github.com so gh
/// never resolves the repo against another configured host.
pub fn gh_permission_argv(slug: &str) -> Vec<String> {
    vec![
        "repo".into(),
        "view".into(),
        format!("github.com/{slug}"),
        "--json".into(),
        "viewerPermission".into(),
        "--jq".into(),
        ".viewerPermission".into(),
    ]
}

/// The network half of pre-flight, behind a trait so tests can fetch from a
/// local bare repo instead of GitHub.
trait Origin {
    fn fetch(&self, root: &Path, url: &str) -> Result<(), String>;
    fn default_branch(&self, root: &Path, url: &str) -> Result<String, String>;
    fn has_branch(&self, root: &Path, url: &str, branch: &str) -> Result<bool, String>;
}

struct RealOrigin;

impl Origin for RealOrigin {
    fn fetch(&self, root: &Path, url: &str) -> Result<(), String> {
        git::fetch_origin(root, url)
    }
    fn default_branch(&self, root: &Path, url: &str) -> Result<String, String> {
        git::origin_default_branch(root, url)
    }
    fn has_branch(&self, root: &Path, url: &str, branch: &str) -> Result<bool, String> {
        git::remote_has_branch(root, url, branch)
    }
}

/// `url` on one line with any `userinfo@` hidden, in both the `scheme://` and
/// the SCP (`user@host:path`) form, for an issue about an untrusted origin.
fn redact_url(url: &str) -> String {
    let (scheme, rest) = match url.split_once("://") {
        Some((s, r)) => (format!("{s}://"), r),
        None => (String::new(), url),
    };
    // The userinfo ends at the last `@` before the path's first `/`.
    let authority = &rest[..rest.find('/').unwrap_or(rest.len())];
    let shown = match authority.rfind('@') {
        Some(at) => format!("{scheme}***@{}", &rest[at + 1..]),
        None => url.to_string(),
    };
    one_line(&shown)
}

/// `url` without its `userinfo@` (the last `@` before the path's first `/`),
/// or `None` when it has none.
fn strip_userinfo(url: &str) -> Option<String> {
    let (scheme, rest) = match url.split_once("://") {
        Some((s, r)) => (format!("{s}://"), r),
        None => (String::new(), url),
    };
    let at = rest[..rest.find('/').unwrap_or(rest.len())].rfind('@')?;
    Some(format!("{scheme}{}", &rest[at + 1..]))
}

/// For an origin refused only because of its userinfo (without it, it is a
/// trusted github.com URL): how to fix it, naming the repo.
fn userinfo_hint(url: &str) -> Option<String> {
    let (host, slug) = parse_remote(&strip_userinfo(url)?).ok()?;
    if !host.eq_ignore_ascii_case("github.com") {
        return None;
    }
    Some(format!(
        " — remove the user/token from the URL (e.g. git remote set-url origin https://github.com/{slug}.git) \
         and use gh or the keychain for auth"
    ))
}

/// A component's display name: its config `name`, else its folder name.
pub(crate) fn component_name(root: &str, cfg: &config::ProjectConfig) -> String {
    match cfg.name.trim() {
        "" => Path::new(root).file_name().map_or_else(|| root.to_string(), |n| n.to_string_lossy().to_string()),
        n => n.to_string(),
    }
}

/// One run-log line per component a successful pre-flight captured, in
/// `components` order: `pre-flight: <name> → <url> (base <base>)`.
pub fn preflight_log(components: &[String], ctx: &DeliveryContext) -> Vec<String> {
    components
        .iter()
        .filter_map(|root| {
            let (url, base) = (ctx.urls.get(root)?, ctx.base_names.get(root)?);
            let name = component_name(root, &config::load(Path::new(root)).unwrap_or_default());
            Some(format!("pre-flight: {name} → {url} (base {base})"))
        })
        .collect()
}

/// Start-of-run checks for delivery, run before any worker touches a repo.
/// `components` are component roots exactly as the run keys them (see
/// `orchestrator::resolve_component_root`), and every map in the returned
/// context is keyed by them; `needs_checks` are the roots that must have
/// `[checks] commands`. Per component it captures the trusted `origin` URL
/// (once, here: it must be a github.com https/ssh URL), refuses repo-local git
/// config outside the network allowlist, fetches, settles the base branch
/// (`[git] base_branch` or origin's default) and confirms
/// `refs/remotes/origin/<base>` exists (the stored base ref), and asks gh for
/// push permission. Collects every issue, not just
/// the first. A missing `.mezkaa/config.toml` counts as the default config;
/// one that exists but doesn't load is an issue (the run would error on it).
pub fn preflight(
    components: &[String],
    needs_checks: &HashSet<String>,
    gh: &dyn Gh,
) -> Result<DeliveryContext, Vec<String>> {
    preflight_with(components, needs_checks, gh, &RealOrigin)
}

fn preflight_with(
    components: &[String],
    needs_checks: &HashSet<String>,
    gh: &dyn Gh,
    origin: &dyn Origin,
) -> Result<DeliveryContext, Vec<String>> {
    let mut issues = Vec::new();
    let auth = ["auth", "status", "--hostname", "github.com"].map(String::from);
    let logged_in = match gh.run(&auth) {
        Ok(_) => true,
        Err(e) => {
            issues.push(format!("gh is not logged in to github.com; run `gh auth login` ({})", one_line(&e)));
            false
        }
    };
    let mut ctx = DeliveryContext::default();
    for root in components {
        let root_p = Path::new(root);
        let (cfg, invalid) = match config::load(root_p) {
            Ok(c) => (c, None),
            Err(e) if config::config_path(root_p).exists() => (Default::default(), Some(e)),
            Err(_) => (Default::default(), None),
        };
        let name = component_name(root, &cfg);
        // An invalid config is the only config issue reported: its checks
        // can't be read, so "no check commands" would be misleading.
        if let Some(e) = &invalid {
            issues.push(format!("{name}: .mezkaa/config.toml is invalid: {}", one_line(e)));
        }
        if invalid.is_none() && needs_checks.contains(root) && cfg.checks.commands.is_empty() {
            issues.push(format!("{name}: no check commands. Open {name}'s Config and fill in Checks"));
        }
        if !root_p.is_dir() {
            issues.push(format!("{name}: component folder {root} not found"));
            continue;
        }
        // The trusted URL: read from config exactly once, before any worker
        // runs, and only kept if it strictly parses as a github.com repo.
        let url = git::remote_url(root_p).ok();
        let trusted = url.as_deref().and_then(|u| match parse_remote(u) {
            Ok((host, slug)) if host.eq_ignore_ascii_case("github.com") => Some((u.to_string(), slug)),
            _ => None,
        });
        if trusted.is_none() {
            let got = url.as_deref().map_or_else(|| "no origin remote".to_string(), redact_url);
            let hint = url.as_deref().and_then(userinfo_hint).unwrap_or_default();
            issues.push(format!("{name}: origin must be a github.com https/ssh URL (got {got}){hint}"));
        }
        let bad_config = git::disallowed_config(root_p);
        for key in &bad_config {
            issues.push(format!("{name}: remove repo-local git config {key} (Mezkaa refuses network git with it)"));
        }
        let Some((url, slug)) = trusted else { continue };
        if logged_in {
            match gh.run(&gh_permission_argv(&slug)) {
                Ok(p) if parse_permission(&p) => {}
                Ok(p) => issues.push(format!(
                    "{name}: you need write access to {slug} (gh reports {})",
                    if p.trim().is_empty() { "none".to_string() } else { one_line(&p) }
                )),
                Err(e) => issues.push(format!("{name}: could not check access to {slug}: {}", one_line(&e))),
            }
        }
        // Network git refuses to run with disallowed config anyway; skip it.
        if !bad_config.is_empty() {
            continue;
        }
        if let Err(e) = origin.fetch(root_p, &url) {
            issues.push(format!("{name}: fetching origin failed: {}", one_line(&e)));
            continue;
        }
        let base = match cfg.git.base_branch.as_deref().map(str::trim).filter(|b| !b.is_empty()) {
            Some(b) => b.to_string(),
            None => match origin.default_branch(root_p, &url) {
                Ok(b) => b,
                Err(e) => {
                    issues.push(format!("{name}: {}", one_line(&e)));
                    continue;
                }
            },
        };
        // `show-ref --verify` takes only an exact ref name, so a base like
        // `main^` can't resolve as a revision expression.
        let fetched = format!("refs/remotes/origin/{base}");
        if git::run_git(root_p, &["show-ref".into(), "--verify".into(), "--quiet".into(), fetched.clone()]).is_err() {
            issues.push(format!("{name}: base branch {base} not found on origin"));
            continue;
        }
        ctx.allowed.push(url.clone());
        ctx.urls.insert(root.clone(), url);
        // Fully qualified, so a local branch named `origin/<base>` can't shadow it.
        ctx.base_refs.insert(root.clone(), fetched);
        ctx.base_names.insert(root.clone(), base);
    }
    if issues.is_empty() {
        Ok(ctx)
    } else {
        Err(issues)
    }
}

/// One issue per `(component root, feature slug)` in `features` whose
/// `feature/<slug>` already exists, here or on the component's trusted origin
/// (`ctx.urls`, when pre-flight captured one), without the marker Mezkaa
/// writes when it creates that branch (`git::feature_marker_path`). Building
/// on, merging into or pushing a branch the user made could bury their work,
/// so the run doesn't start. An origin that can't be asked is an issue too.
pub fn foreign_feature_branches(features: &[(String, String)], ctx: &DeliveryContext) -> Vec<String> {
    foreign_feature_branches_with(features, ctx, &RealOrigin)
}

fn foreign_feature_branches_with(
    features: &[(String, String)],
    ctx: &DeliveryContext,
    origin: &dyn Origin,
) -> Vec<String> {
    let mut issues = Vec::new();
    for (root, slug) in features {
        let root_p = Path::new(root);
        let branch = feature_branch(slug);
        if git::feature_marker_path(root_p, &branch).is_some_and(|m| m.is_file()) {
            continue;
        }
        let name = component_name(root, &config::load(root_p).unwrap_or_default());
        let local = git::run_git(
            root_p,
            &["show-ref".into(), "--verify".into(), "--quiet".into(), format!("refs/heads/{branch}")],
        )
        .is_ok();
        let exists = local
            || match ctx.urls.get(root) {
                Some(url) => match origin.has_branch(root_p, url, &branch) {
                    Ok(found) => found,
                    Err(e) => {
                        issues.push(format!("{name}: could not check origin for {branch}: {}", one_line(&e)));
                        continue;
                    }
                },
                None => false,
            };
        if exists {
            issues.push(format!(
                "{name}: {branch} already exists and wasn't created by Mezkaa — rename the feature or delete that branch \
                 (if Mezkaa created it, e.g. from another clone, adopt it by creating .mezkaa/features/{slug}.branch)"
            ));
        }
    }
    issues
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::run_git;

    const URL: &str = "https://github.com/o/r.git";

    fn allowed() -> Vec<String> {
        vec![URL.to_string()]
    }

    #[test]
    fn check_push_normalizes_remote_forms_and_refuses_foreign_repos() {
        let allowed = vec!["https://github.com/BugSquad/lumen-cmp.git".to_string()];
        for url in ["git@github.com:BugSquad/lumen-cmp.git", "https://github.com/bugsquad/lumen-cmp",
                    "https://github.com/BugSquad/lumen-cmp/", "ssh://git@github.com/BugSquad/lumen-cmp.git",
                    "ssh://github.com:22/BugSquad/lumen-cmp", "github.com:BugSquad/lumen-cmp"] {
            assert!(check_push("feature/trips", url, &allowed).is_ok(), "{url}");
        }
        assert!(check_push("feature/trips", "https://github.com/BugSquad/other.git", &allowed).unwrap_err().contains("other"));
        for b in ["main", "master", "develop", "agent/S1", "feature", "refs/heads/main"] {
            assert!(check_push(b, "https://github.com/BugSquad/lumen-cmp", &allowed).is_err(), "{b}");
        }
        assert_eq!(repo_slug("git@github.com:BugSquad/lumen-cmp.git").as_deref(), Some("BugSquad/lumen-cmp"));
    }

    #[test]
    fn parse_remote_refuses_host_confusion_and_anything_but_https_ssh_or_scp() {
        let allowed = vec!["https://github.com/BugSquad/lumen-cmp".to_string()];
        for url in [
            // C1: forms where the parsed host and git's host would differ.
            "https://evil.example#@github.com/BugSquad/lumen-cmp.git",
            "https://evil.example?@github.com/BugSquad/lumen-cmp.git",
            "https://evil.example\\@github.com/BugSquad/lumen-cmp.git",
            "https://evil.example%23@github.com/BugSquad/lumen-cmp.git",
            "https://evil.example%40github.com/BugSquad/lumen-cmp.git",
            "https://evil/@github.com/BugSquad/lumen-cmp",
            "https://github.com:443@evil/BugSquad/lumen-cmp",
            "https://a@b@github.com/BugSquad/lumen-cmp",
            "https://user:token@github.com/BugSquad/lumen-cmp",
            // Credentials: no user on https, only `git` on ssh/scp.
            "https://user@github.com/BugSquad/lumen-cmp/",
            "https://ghp_x@github.com/BugSquad/lumen-cmp",
            "https://git@github.com/BugSquad/lumen-cmp",
            "ssh://ghp_x@github.com/BugSquad/lumen-cmp.git",
            "ssh://git:pw@github.com/BugSquad/lumen-cmp.git",
            "deploy@github.com:BugSquad/lumen-cmp.git",
            "-oProxyCommand=x@github.com:BugSquad/lumen-cmp",
            // Schemes, local paths and malformed parts.
            "http://github.com/BugSquad/lumen-cmp",
            "file:///github.com/BugSquad/lumen-cmp",
            "git://github.com/BugSquad/lumen-cmp",
            "/github.com/BugSquad/lumen-cmp",
            "github.com/BugSquad/lumen-cmp",
            "./BugSquad/lumen-cmp",
            "ssh://git@github.com:22x/BugSquad/lumen-cmp",
            "https://github.com/BugSquad/lumen-cmp/extra",
            "https://github.com/BugSquad",
            "https://github.com/../lumen-cmp",
            "https://-oProxyCommand=x/BugSquad/lumen-cmp",
            "-oProxyCommand=x:BugSquad/lumen-cmp",
            "git@github.com:/BugSquad/lumen-cmp",
            "https://github.com/BugSquad/lumen-cmp ",
            "https://g\u{ed}thub.com/BugSquad/lumen-cmp",
            "",
        ] {
            assert!(parse_remote(url).is_err(), "{url:?}");
            assert!(check_push("feature/x", url, &allowed).is_err(), "{url:?}");
            assert_eq!(normalize_remote(url), None, "{url:?}");
        }
        assert!(!parse_remote("https://user:s3cret@github.com/o/r").unwrap_err().contains("s3cret"));
        assert!(!parse_remote("https://ghp_tok@github.com/o/r").unwrap_err().contains("ghp_tok"));
        assert!(!parse_remote("tok@github.com:o/r").unwrap_err().contains("tok@"));
        assert_eq!(parse_remote("git@github.com:O/R.git"), Ok(("github.com".into(), "O/R".into())));
        assert_eq!(normalize_remote("ssh://git@GitHub.com:22/O/R.git/").as_deref(), Some("github.com/o/r"));
        assert!(check_push("feature/x", "ssh://git@github.com:22/O/R.git", &["https://github.com/O/R".into()]).is_ok());
    }

    #[test]
    fn check_push_refuses_malformed_feature_branches_and_empty_remotes() {
        let allowed = vec!["https://github.com/o/r".to_string()];
        for b in ["feature/", "feature/a:main", "feature/a b", "feature/../main", "feature/-f",
                  "feature/+x", "feature/a@{1}", "feature/a\nb"] {
            assert!(check_push(b, "https://github.com/o/r", &allowed).unwrap_err().contains("feature/"), "{b:?}");
        }
        assert!(check_push("feature/x", "", &[String::new()]).is_err());
        assert!(check_push("feature/x", "https://github.com/o/r", &[]).is_err());
        assert_eq!(repo_slug("/tmp/some/bare"), None);
    }

    fn tmp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mezkaa_deliv_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// `deliver_feature`'s scan for roots that aren't git repos.
    fn no_scan(_: &Path, _: &str, _: &str) -> Result<(), String> {
        Ok(())
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        run_git(dir, &args.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap()
    }

    #[test]
    fn push_feature_refuses_before_any_push() {
        let nowhere = Path::new("/nonexistent");
        let local = std::env::temp_dir().join("mezkaa_bare").to_string_lossy().to_string();
        assert!(push_feature(nowhere, "feature/x", &local, std::slice::from_ref(&local), "HEAD").unwrap_err().contains("refusing"));
        assert!(push_feature(nowhere, "feature/x", "https://github.com/o/other.git", &allowed(), "HEAD").unwrap_err().contains("o/other"));
        assert!(push_feature(nowhere, "main", URL, &allowed(), "HEAD").unwrap_err().contains("feature/*"));
        // An allowed URL in a repo whose config holds a disallowed key is
        // refused by the config check, before git touches the network. The
        // `.invalid` host could never resolve even if that check failed open.
        let work = tmp_dir("cfg");
        git(&work, &["init", "-q"]);
        git(&work, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "base"]);
        git(&work, &["branch", "feature/x"]);
        let url = "https://github.invalid/o/r.git".to_string();
        for (key, value) in [("core.hooksPath", "/tmp/evil-hooks"), ("credential.helper", "!evil"), ("push.followTags", "true")] {
            git(&work, &["config", key, value]);
            let err = push_feature(&work, "feature/x", &url, std::slice::from_ref(&url), "HEAD").unwrap_err();
            assert!(err.contains(&key.to_ascii_lowercase()), "{err}");
            git(&work, &["config", "--unset", key]);
        }
    }

    /// A repo on `main` with one commit of `files`. Its config carries
    /// `core.hooksPath`, outside the allowlist, so even a check that failed
    /// open could never reach github.com: the push would be refused anyway.
    fn first_commit_repo(tag: &str, files: &[&str]) -> PathBuf {
        let work = tmp_dir(tag);
        git(&work, &["init", "-q", "-b", "main"]);
        for f in files {
            let p = work.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "x\n").unwrap();
        }
        git(&work, &["add", "-A"]);
        git(&work, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "Start"]);
        work
    }

    fn guard(work: &Path) {
        git(work, &["config", "core.hooksPath", "/nonexistent-hooks"]);
    }

    #[test]
    fn push_first_commit_refuses_a_non_github_url() {
        let nowhere = Path::new("/nonexistent");
        for url in ["https://gitlab.com/o/r", "/srv/repos/r.git", "file:///srv/r.git", "https://tok@github.com/o/r",
                    "git@example.com:o/r.git", "not a url", "https://github.com/o", "-u https://github.com/o/r"] {
            let err = push_first_commit(nowhere, url, "main").unwrap_err();
            assert!(err.starts_with("refusing to push the first commit: "), "{url}: {err}");
            assert!(!err.contains("tok@") && !err.contains(url), "never echoes the URL: {err}");
        }
        assert_eq!(push_first_commit(nowhere, "https://gitlab.com/o/r", "main").unwrap_err(),
                   "refusing to push the first commit: gitlab.com is not github.com");
    }

    #[test]
    fn push_first_commit_refuses_more_than_one_commit() {
        let work = first_commit_repo("firsttwo", &["README.md"]);
        git(&work, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "more"]);
        guard(&work);
        let err = push_first_commit(&work, "https://github.com/o/r.git", "main").unwrap_err();
        assert_eq!(err, "refusing to push main: it holds 2 commits, and Mezkaa pushes only a new project's first commit");
        // A branch that does not exist has no commit to count.
        let err = push_first_commit(&work, "https://github.com/o/r.git", "nope").unwrap_err();
        assert!(err.starts_with("could not count the commits on nope"), "{err}");
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn push_first_commit_refuses_auto_run_files() {
        let work = first_commit_repo("firstauto", &["README.md", ".gitattributes", ".github/workflows/ci.yml"]);
        guard(&work);
        let err = push_first_commit(&work, "https://github.com/o/r.git", "main").unwrap_err();
        assert_eq!(err, "main holds auto-run files (.gitattributes, .github/workflows/ci.yml); review them locally and push by hand");
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn push_first_commit_refuses_an_odd_branch_name() {
        let work = first_commit_repo("firstodd", &["README.md"]);
        guard(&work);
        // `x/.hidden` passes the plain-name rule; `git check-ref-format` refuses it.
        for b in ["", "-f", "--force", "+main", "main..x", "a b", "refs/heads/main", "HEAD", "main:other", "x/.hidden", "a@{1}"] {
            let err = push_first_commit(&work, "https://github.com/o/r.git", b).unwrap_err();
            assert!(err.ends_with("not a plain branch name"), "{b:?}: {err}");
        }
        let _ = std::fs::remove_dir_all(&work);
    }

    fn bare(tag: &str) -> PathBuf {
        let b = tmp_dir(tag);
        git(&b, &["init", "-q", "--bare"]);
        b
    }

    /// Below the URL check: the one commit reaches an empty remote; a remote
    /// that already holds a different `main` (a non-empty GitHub repository)
    /// rejects it and keeps its own, since the push is never forced.
    #[test]
    fn the_first_commit_reaches_an_empty_remote_and_is_never_forced() {
        let work = first_commit_repo("firstok", &["README.md"]);
        let empty = bare("firstokbare");
        push_one_commit(&work, &empty.to_string_lossy(), "main").unwrap();
        assert_eq!(git(&empty, &["rev-parse", "refs/heads/main"]), git(&work, &["rev-parse", "HEAD"]));

        let taken = bare("firsttaken");
        let other = first_commit_repo("firstother", &["LICENSE"]);
        git(&other, &["push", "-q", &taken.to_string_lossy(), "main:main"]);
        let theirs = git(&taken, &["rev-parse", "refs/heads/main"]);
        let err = push_one_commit(&work, &taken.to_string_lossy(), "main").unwrap_err();
        assert!(err.contains("rejected") || err.contains("fetch first"), "{err}");
        assert_eq!(git(&taken, &["rev-parse", "refs/heads/main"]), theirs, "their main is kept");
        for d in [work, empty, taken, other] {
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    /// The code that is not a test of `src-tauri/src/<file>`, by file name.
    fn production_sources() -> Vec<(String, String)> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut out = Vec::new();
        for e in std::fs::read_dir(&dir).unwrap() {
            let p = e.unwrap().path();
            if p.extension().is_some_and(|x| x == "rs") {
                let text = std::fs::read_to_string(&p).unwrap();
                let code = text.split("#[cfg(test)]\nmod tests").next().unwrap().to_string();
                out.push((p.file_name().unwrap().to_string_lossy().into_owned(), code));
            }
        }
        out
    }

    /// Safety invariant: two push paths. `git::push_branch` is called only by
    /// `push_feature`, `git::push_first_branch` only by `push_one_commit`
    /// (behind `push_first_commit`), and `push_first_commit` is handed only
    /// to the idea save (`idea_save` in `lib.rs`). No other code builds a push.
    #[test]
    fn only_two_push_paths_reach_git_push() {
        let calls = |needle: &str| -> Vec<String> {
            production_sources()
                .iter()
                .flat_map(|(f, code)| code.match_indices(needle).map(move |(i, _)| (f.clone(), code[..i].lines().count())))
                .map(|(f, l)| format!("{f}:{l}"))
                .collect()
        };
        let in_fn = |file: &str, fun: &str, needle: &str| {
            let (_, code) = production_sources().into_iter().find(|(f, _)| f == file).unwrap();
            let at = code.find(&format!("fn {fun}(")).unwrap();
            let end = code[at..].find("\n}\n").map(|e| at + e).unwrap();
            code[at..end].contains(needle)
        };
        // Each name appears once for its definition and once for its one call.
        assert_eq!(calls("push_branch(").len(), 2, "{:?}", calls("push_branch("));
        assert!(in_fn("delivery.rs", "push_feature", "git::push_branch(root, url, branch)"));
        assert_eq!(calls("push_first_branch(").len(), 2, "{:?}", calls("push_first_branch("));
        assert!(in_fn("delivery.rs", "push_one_commit", "git::push_first_branch(root, url, branch)"));
        let direct: Vec<String> = calls("push_first_commit(").into_iter().filter(|c| !c.starts_with("delivery.rs:")).collect();
        assert!(direct.is_empty(), "push_first_commit called outside delivery.rs: {direct:?}");
        assert_eq!(calls("&delivery::push_first_commit").len(), 1, "{:?}", calls("&delivery::push_first_commit"));
        assert!(in_fn("lib.rs", "idea_save", "&delivery::push_first_commit"));
        // `push_argv` is built only by the two git push functions.
        assert_eq!(calls("push_argv(").len(), 3, "{:?}", calls("push_argv("));
        assert!(in_fn("git.rs", "push_branch", "push_argv(") && in_fn("git.rs", "push_first_branch", "push_argv("));
        // Inside delivery.rs too, `push_first_commit(` is only its definition.
        let (_, own) = production_sources().into_iter().find(|(f, _)| f == "delivery.rs").unwrap();
        assert_eq!(own.matches("push_first_commit(").count(), 1, "a second push_first_commit( call in delivery.rs");
        // No other way to build a push: a file that reaches the network git
        // runner holds no "push" literal, except git.rs's one in `push_argv`.
        for (f, code) in production_sources() {
            let pushes = code.matches("\"push\"").count();
            if f == "git.rs" {
                assert_eq!(pushes, 1, "git.rs builds a push outside push_argv");
                assert!(in_fn("git.rs", "push_argv", "\"push\""));
            } else if code.contains("run_git_credentialed") {
                assert_eq!(pushes, 0, "{f} reaches run_git_credentialed and holds a \"push\" literal");
            }
        }
    }

    /// Lock order: `PR_BODY` is never held with `OrchState` or `Db`. Delivery
    /// reaches neither, so no body write can hold them.
    #[test]
    fn delivery_takes_no_run_or_db_lock() {
        let (_, own) = production_sources().into_iter().find(|(f, _)| f == "delivery.rs").unwrap();
        let own: String = own.lines().filter(|l| !l.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n");
        for needle in ["OrchState", "db::", "Db"] {
            assert!(!own.contains(needle), "delivery.rs names {needle}");
        }
        assert_eq!(own.matches("PR_BODY.lock()").count(), 1, "PR_BODY is taken only through pr_body_lock");
    }

    /// Ruling R8: the merge order's gh and git reads happen before `PR_BODY`
    /// is taken; under it only `top_for`, compose, the write and the save.
    #[test]
    fn merge_order_reads_come_before_the_body_lock() {
        let (_, own) = production_sources().into_iter().find(|(f, _)| f == "delivery.rs").unwrap();
        let at = own.find("pub fn deliver_feature(").unwrap();
        let body = &own[at..at + own[at..].find("\n}\n").unwrap()];
        let lock = body.find("pr_body_lock()").unwrap();
        for read in ["other_sides(", "this_side(", "order_for(this.as_ref()"] {
            assert!(body.find(read).unwrap() < lock, "{read} is read under PR_BODY");
        }
        assert_eq!(body.matches("other_sides(").count(), 1, "the other PRs are read once per PR");
        assert_eq!(body.matches("this_side(").count(), 1);
    }

    #[test]
    fn auto_run_paths_match_by_prefix_or_file_name_case_insensitively() {
        for p in [".github/workflows/ci.yml", ".GitHub/Actions/x/action.yml", ".gitlab-ci.yml", "app/Jenkinsfile",
                  ".circleci/config.yml", ".vscode/tasks.json", ".idea/runConfigurations/App.xml", ".husky/pre-commit",
                  ".githooks/pre-push", "sub/.pre-commit-config.yaml", ".devcontainer/devcontainer.json", "web/.envrc",
                  ".gitattributes", "lib/.gitattributes", ".gitmodules", "azure-pipelines.yml", "bitbucket-pipelines.yml"] {
            assert!(is_auto_run_path(p), "{p}");
        }
        for p in ["src/github/workflows.kt", "docs/.github-notes.md", "my.envrc", "Jenkinsfile.md", ".idea/misc.xml",
                  "app/src/main/AndroidManifest.xml", "x.github/workflows/ci.yml", "a/my.vscode/tasks.json"] {
            assert!(!is_auto_run_path(p), "{p}");
        }
        // A folder entry matches at any depth (I2): at the root or right after a `/`.
        for p in ["x/.github/workflows/ci.yml", "pkg/.vscode/tasks.json", "a/b/.husky/pre-commit"] {
            assert!(is_auto_run_path(p), "{p}");
        }
    }

    /// I2: an engine's own settings folders are auto-run files. A worker run there loads them
    /// (Claude's `.claude/settings*.json`, Codex's `.codex/config.toml`, Antigravity's
    /// `.agents/hooks.json`), so a branch that changes one waits for a human, at any depth.
    #[test]
    fn auto_run_paths_cover_agent_settings() {
        for p in [".claude/settings.json", ".codex/config.toml", ".agents/hooks.json", "pkg/.claude/x",
                  ".claude/settings.local.json", ".Claude/Agents/x.md", "a/b/.codex/hooks.json", "web/.agents/mcp_config.json"] {
            assert!(is_auto_run_path(p), "{p}");
        }
        for p in ["claude/settings.json", "docs/.claude-notes.md", "my.codex/config.toml", "CLAUDE.md", "AGENTS.md",
                  "src/.agentsrc", "x.claude/y"] {
            assert!(!is_auto_run_path(p), "{p}");
        }
    }

    #[test]
    fn push_feature_refuses_a_branch_that_changes_auto_run_files() {
        let work = tmp_dir("autorun");
        let commit = |msg: &str| git(&work, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", msg]);
        git(&work, &["init", "-q"]);
        std::fs::write(work.join("README.md"), "x\n").unwrap();
        git(&work, &["add", "-A"]);
        commit("base");
        git(&work, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        git(&work, &["checkout", "-q", "-b", "feature/ok"]);
        std::fs::create_dir_all(work.join("src")).unwrap();
        std::fs::write(work.join("src/a.kt"), "fun a() {}\n").unwrap();
        git(&work, &["add", "-A"]);
        commit("story");
        assert_eq!(refuse_auto_run_changes(&work, "refs/remotes/origin/main", "feature/ok"), Ok(()));

        git(&work, &["checkout", "-q", "-b", "feature/ci"]);
        std::fs::create_dir_all(work.join(".github/workflows")).unwrap();
        std::fs::write(work.join(".github/workflows/ci.yml"), "on: push\n").unwrap();
        std::fs::write(work.join(".envrc"), "export X=1\n").unwrap();
        git(&work, &["add", "-A"]);
        commit("sneaky");
        // A stacked branch is measured against its dependency's branch instead.
        assert_eq!(refuse_auto_run_changes(&work, "refs/heads/feature/ci", "feature/ci"), Ok(()));
        // The `.invalid` host could never be reached even if the scan failed open.
        let url = "https://github.invalid/o/r.git".to_string();
        let err = push_feature(&work, "feature/ci", &url, std::slice::from_ref(&url), "refs/remotes/origin/main").unwrap_err();
        assert_eq!(err, "feature/ci changes auto-run files (.envrc, .github/workflows/ci.yml); review them locally and push by hand");
        assert!(refuse_auto_run_changes(&work, "refs/remotes/origin/nope", "feature/ci").is_err(), "no diff, no push");
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn deliver_scans_every_component_before_pushing_any() {
        let repo = |tag: &str, file: &str| {
            let d = tmp_dir(tag);
            let commit = |msg: &str| git(&d, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", msg]);
            git(&d, &["init", "-q"]);
            std::fs::write(d.join("README.md"), "x\n").unwrap();
            git(&d, &["add", "-A"]);
            commit("base");
            git(&d, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
            git(&d, &["checkout", "-q", "-b", "feature/trips"]);
            let f = d.join(file);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(&f, "x\n").unwrap();
            git(&d, &["add", "-A"]);
            commit("story");
            d
        };
        let (a, b) = (repo("scanA", "src/a.kt"), repo("scanB", ".github/workflows/x.yml"));
        let (url_a, url_b) = ("https://github.com/o/a.git".to_string(), "https://github.com/o/b.git".to_string());
        let comps = [(a.to_string_lossy().to_string(), "main".to_string(), url_a.clone()),
                     (b.to_string_lossy().to_string(), "main".to_string(), url_b.clone())];
        let gh = FakeGh(Default::default());
        let pushed = std::sync::Mutex::new(vec![]);
        let err = deliver_feature(&report(false, &[]), &comps, &[url_a, url_b], &gh, &refuse_auto_run_changes,
            &|p, _, _, _| { pushed.lock().unwrap().push(p.to_path_buf()); Ok(()) }).unwrap_err();
        let b_name = b.file_name().unwrap().to_string_lossy().to_string();
        assert_eq!(err, format!("{b_name}: feature/trips changes auto-run files (.github/workflows/x.yml); \
                                 review them locally and push by hand"));
        assert!(pushed.lock().unwrap().is_empty(), "A is not pushed either");
        assert!(gh.0.lock().unwrap().is_empty(), "no PR opened");
        for d in [a, b] { let _ = std::fs::remove_dir_all(d); }
    }

    #[test]
    fn pr_title_and_body_mark_incomplete_link_siblings_and_state_merge_order() {
        let r = FeatureReport { name: "Trips".into(), slug: "trips".into(),
            merged: vec![("S1".into(), "List".into())],
            parked: vec![("S2".into(), "Detail".into(), "merge conflict".into())],
            stacked_on: vec!["destinations".into()], ..Default::default() };
        assert_eq!(pr_title(&r), "[Incomplete] Trips");
        let b = pr_body(&r, "api", &[("lumen-admin-go".into(), "https://github.com/o/go/pull/4".into())]);
        for needle in ["S1 List", "S2 Detail: merge conflict", "https://github.com/o/go/pull/4", "Mezkaa never merges"] {
            assert!(b.contains(needle), "{needle}\n{b}");
        }
    }

    /// The merge order comes from git now (`merge_order_for`), written by
    /// `compose_body`; `pr_body` is only the rest.
    #[test]
    fn pr_body_no_longer_writes_merge_order() {
        let b = pr_body(&report(true, &["destinations"]), "api", &[]);
        assert!(!b.contains("## Merge order"), "{b}");
        assert!(!b.contains("feature/destinations"), "{b}");
        assert!(b.starts_with("## Stories\n\n"), "{b}");
    }

    #[test]
    fn compose_body_orders_sections() {
        assert_eq!(
            compose_body("## What changed\n\n- x\n\n## Why\n\nw\n\n## How to test\n\nt", "Merge after #9.", "## Stories\n\n- S1 L\n"),
            "## What changed\n\n- x\n\n## Why\n\nw\n\n## How to test\n\nt\n\n## Merge order\n\nMerge after #9.\n\n## Stories\n\n- S1 L\n"
        );
    }

    /// FNV-1a 64 over the bytes, with the byte length: the same on every build.
    #[test]
    fn body_hash_is_stable() {
        assert_eq!(body_hash(""), "0-cbf29ce484222325");
        assert_eq!(body_hash("a"), "1-af63dc4c8601ec8c");
        assert_eq!(body_hash("foobar"), "6-85944171f73967e8");
        assert_ne!(body_hash("ab"), body_hash("ba"));
    }

    #[test]
    fn pr_body_omits_empty_sections_and_complete_title_is_plain_one_line() {
        let r = FeatureReport { name: "Trips\n  now".into(), slug: "trips".into(),
            merged: vec![("S1".into(), "List".into())], parked: vec![], stacked_on: vec![], ..Default::default() };
        assert_eq!(pr_title(&r), "Trips now");
        let b = pr_body(&r, "api", &[]);
        for absent in ["## Not finished", "## Linked PRs", "## Merge order"] {
            assert!(!b.contains(absent), "{absent}\n{b}");
        }
        assert!(b.contains("## Stories") && b.contains("Mezkaa never merges"));
        let r = FeatureReport { parked: vec![("S2".into(), "D".into(), "stuck: x. Attempts: 1 fix round; 14:31 orchestrator: repair → y".into())], ..r };
        let b = pr_body(&r, "api", &[]);
        assert!(b.contains("- S2 D: stuck: x\n"), "{b}");
        assert!(!b.contains("Attempts"), "{b}");
    }

    #[test]
    fn inert_breaks_mentions_and_issue_refs_outside_code_spans() {
        assert_eq!(inert("ask @MainActor about it"), "ask @&#8203;MainActor about it");
        assert_eq!(inert("fixes #12, not #abc"), "fixes #&#8203;12, not #abc");
        assert_eq!(inert("use `@MainActor` here, not @Published"), "use `@MainActor` here, not @&#8203;Published");
        assert_eq!(inert("``a ` @b`` then @c"), "``a ` @b`` then @&#8203;c");
        assert_eq!(inert("an `unclosed @name and #7"), "an `unclosed @&#8203;name and #&#8203;7");
        assert_eq!(inert("mail a@b.co"), "mail a@&#8203;b.co");
        assert_eq!(inert("ends with @"), "ends with @");
        assert_eq!(inert("@ alone, # alone, @_x"), "@ alone, # alone, @&#8203;_x");
        assert_eq!(inert("→ @x ✓"), "→ @&#8203;x ✓");
        assert_eq!(inert("no marks at all"), "no marks at all");
    }

    /// A feedback round that changed nothing parks with the worker's words
    /// (`orchestrator::no_change_reason`); the PR body's "Not finished" line
    /// carries none of them, only the park's head.
    #[test]
    fn a_no_change_park_puts_none_of_the_workers_words_in_the_pr_body() {
        let reason = crate::orchestrator::no_change_reason("The arrow already points up;\nask @octocat about [it](https://example.invalid)");
        let r = FeatureReport { name: "Trips".into(), slug: "trips".into(),
            merged: vec![("S1".into(), "Feedback round 1: Trips".into())],
            parked: vec![("S2".into(), "Feedback round 2: Trips".into(), reason)],
            ..Default::default() };
        let b = pr_body(&r, "api", &[]);
        assert!(b.contains("\n## Not finished\n\n- S2 Feedback round 2: Trips: No change was made\n"), "{b}");
        for word in ["arrow", "points", "octocat", "example", "worker", "Why"] {
            assert!(!b.contains(word), "{word}\n{b}");
        }
        assert_eq!(pr_tickets(&r)[1].parked.as_deref(), Some("No change was made"), "the PR record too");
    }

    #[test]
    fn pr_body_makes_free_text_inert() {
        let mut r = FeatureReport { name: "Trips".into(), slug: "trips".into(),
            merged: vec![("S1".into(), "the `@State` wrapper".into())],
            parked: vec![("S2".into(), "D".into(), "ask @octocat, fixes #3".into())],
            to_confirm: vec![("S1".into(), "which wrapper?".into(), "use @MainActor".into())],
            ..Default::default() };
        r.base_health.insert("api".into(), BaseHealth { base: "main".into(),
            still_failing: vec!["t::a @x".into()], fixed: vec!["t::b #4".into()] });
        let b = pr_body(&r, "api", &[("web @team".into(), "https://github.com/o/w/pull/4".into())]);
        for want in ["ask @&#8203;octocat, fixes #&#8203;3", "use @&#8203;MainActor", "the `@State` wrapper",
                     "t::a @&#8203;x", "t::b #&#8203;4", "web @&#8203;team: https://github.com/o/w/pull/4"] {
            assert!(b.contains(want), "{want}\n{b}");
        }
        assert!(!b.contains("@octocat") && !b.contains("#3"), "{b}");
    }

    fn health_report() -> FeatureReport {
        let mut r = FeatureReport { name: "Trips".into(), slug: "trips".into(),
            merged: vec![("S1".into(), "List".into())], ..Default::default() };
        r.base_health.insert("api".into(), BaseHealth { base: "main".into(),
            still_failing: vec!["t::a".into()], fixed: vec!["t::b".into()] });
        r
    }

    #[test]
    fn pr_body_lists_decisions_to_confirm_after_not_finished_and_before_already_failing() {
        let mut r = health_report();
        r.parked = vec![("S2".into(), "D".into(), "stuck: x".into())];
        r.to_confirm = vec![("S1".into(), "Decimal or\nbinary?".into(), "A — decimal".into())];
        let b = pr_body(&r, "api", &[]);
        let section = "## Decisions to confirm\n\nMezkaa's Judge answered these during the unattended run. Check each one; if you disagree, say so on this PR.\n\n- S1: Decimal or binary? → A — decimal\n";
        assert!(b.contains(&format!("\n{section}")), "{b}");
        let (nf, dc, af) = (b.find("## Not finished"), b.find("## Decisions to confirm"), b.find("## Already failing"));
        assert!(nf.is_some() && dc.is_some() && af.is_some(), "{b}");
        assert!(nf < dc && dc < af, "{b}");
        r.to_confirm.clear();
        assert!(!pr_body(&r, "api", &[]).contains("Decisions to confirm"));
    }

    #[test]
    fn pr_body_lists_already_failing_and_fixed_per_component() {
        let r = health_report();
        let b = pr_body(&r, "api", &[]);
        for needle in ["## Already failing on `main` (not caused by this feature)\n\n- t::a\n",
                       "\n### Fixed along the way\n\n- t::b\n"] {
            assert!(b.contains(needle), "{needle}\n{b}");
        }
        let other = pr_body(&r, "web", &[]);
        assert!(!other.contains("Already failing") && !other.contains("t::a"), "{other}");
        let mut r2 = r.clone();
        r2.base_health.get_mut("api").unwrap().still_failing.clear();
        let none = pr_body(&r2, "api", &[]);
        assert!(none.contains("None any more.\n") && !none.contains("- t::a"), "{none}");
        let mut r3 = r.clone();
        r3.parked.push(("S2".into(), "Detail".into(), "conflict".into()));
        let b3 = pr_body(&r3, "api", &[]);
        assert!(b3.find("## Not finished").unwrap() < b3.find("## Already failing").unwrap(), "{b3}");
    }

    #[test]
    fn pr_body_omits_base_sections_for_a_clean_component() {
        let mut r = health_report();
        r.base_health.insert("api".into(), BaseHealth { base: "main".into(), ..Default::default() });
        let b = pr_body(&r, "api", &[]);
        assert!(!b.contains("Already failing") && !b.contains("Fixed along"), "{b}");
        assert!(!b.contains("Out-of-scope"), "{b}");
    }

    #[test]
    fn pr_body_lists_kept_scope_changes_with_justification() {
        let mut r = health_report();
        r.scope_kept.push(("S1".into(), crate::scope::ScopeKept {
            finding: "touched util.rs".into(), justification: "needed for the fix".into() }));
        let b = pr_body(&r, "api", &[]);
        assert!(b.contains("\n## Out-of-scope changes kept (Judge decision)\n\n- S1: touched util.rs — needed for the fix\n"), "{b}");
    }

    #[test]
    fn gh_argv_builders() {
        let f = Path::new("/t/body.md");
        assert_eq!(
            gh_create_argv("o/r", "main", "feature/x", "T", f, true),
            vec!["pr", "create", "--repo", "o/r", "--base", "main", "--head", "feature/x",
                 "--title", "T", "--body-file", "/t/body.md", "--draft"]
        );
        assert!(!gh_create_argv("o/r", "main", "feature/x", "T", f, false).contains(&"--draft".to_string()));
        assert_eq!(gh_edit_argv("u", "T", f), vec!["pr", "edit", "u", "--title", "T", "--body-file", "/t/body.md"]);
        assert_eq!(gh_ready_argv("u", true), vec!["pr", "ready", "u"]);
        assert_eq!(gh_ready_argv("u", false), vec!["pr", "ready", "u", "--undo"]);
        assert_eq!(gh_view_argv("feature/x", "o/r"),
            vec!["pr", "view", "feature/x", "--repo", "o/r", "--json", "url,isDraft,state"]);
        assert_eq!(gh_view_body_argv("u", "o/r"), vec!["pr", "view", "u", "--repo", "o/r", "--json", "title,body"]);
    }

    #[test]
    fn pr_urls_must_be_this_repos_github_pull_urls() {
        assert!(validate_pr_url("https://github.com/o/r/pull/9", "o/r").is_ok());
        assert!(validate_pr_url("https://github.com/O/R/pull/9", "o/r").is_ok());
        assert!(validate_pr_url("https://github.com/pull/pull/pull/7", "pull/pull").is_ok());
        assert!(validate_pr_url("https://github.com/o/r/pull/7x", "o/r").is_err());
        assert!(validate_pr_url("https://github.com/o/rr/pull/7", "o/r").is_err());
        assert!(validate_pr_url("https://github.com/o/r", "o/r").is_err());
        assert!(validate_pr_url("https://github.com/\u{e9}/r/pull/7", "o/r").is_err(), "no panic on a non-ASCII boundary");
        for bad in ["https://github.com/evil/x/pull/1", "http://github.com/o/r/pull/9", "https://github.com/o/r/pull/9?x",
                    "https://github.com/o/r/pull/9/files", "https://github.com/o/r/pull/", "https://github.com/o/r/pull/9a",
                    "https://github.com/o/r/issues/9", "https://github.com/o/r/pull/../../evil/x/pull/1",
                    "https://evil.example/o/r/pull/9", "https://github.com/o/r/pull/ 9"] {
            assert!(validate_pr_url(bad, "o/r").is_err(), "{bad}");
        }
    }

    fn report(parked: bool, stacked_on: &[&str]) -> FeatureReport {
        FeatureReport { name: "Trips".into(), slug: "trips".into(), merged: vec![("S1".into(), "L".into())],
            parked: if parked { vec![("S2".into(), "D".into(), "why".into())] } else { vec![] },
            stacked_on: stacked_on.iter().map(|s| s.to_string()).collect(), ..Default::default() }
    }

    #[test]
    fn choose_base_stacks_only_when_the_remote_has_the_dependency_and_propagates_errors() {
        let asked = std::sync::Mutex::new(vec![]);
        let has = |yes: bool| move |b: &str| -> Result<bool, String> { let _ = b; Ok(yes) };
        assert_eq!(choose_base(&report(false, &[]), "main", |b| { asked.lock().unwrap().push(b.to_string()); Ok(true) }), Ok("main".into()));
        assert!(asked.lock().unwrap().is_empty(), "not stacked: the remote is not asked");
        assert_eq!(choose_base(&report(false, &["destinations"]), "main", has(true)), Ok("feature/destinations".into()));
        assert_eq!(choose_base(&report(false, &["destinations"]), "main", has(false)), Ok("main".into()));
        assert_eq!(choose_base(&report(false, &["destinations"]), "main", |_| Err("refusing network git".into())),
            Err("refusing network git".to_string()));
    }

    struct FakeGh(std::sync::Mutex<Vec<Vec<String>>>);
    impl Gh for FakeGh {
        fn run(&self, args: &[String]) -> Result<String, String> {
            self.0.lock().unwrap().push(args.to_vec());
            Ok(if args.get(1).map(String::as_str) == Some("create") { "https://github.com/o/r/pull/9".into() }
               else if args.ends_with(&[".state".to_string()]) { "OPEN".into() } else { String::new() })
        }
    }

    #[test]
    fn deliver_creates_then_links_and_records() {
        let root = std::env::temp_dir().join(format!("mezkaa_deliv_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let r = FeatureReport { name: "Trips".into(), slug: "trips".into(), merged: vec![("S1".into(), "L".into())], parked: vec![], stacked_on: vec![], ..Default::default() };
        let gh = FakeGh(Default::default());
        let pushed = std::sync::Mutex::new(vec![]);
        let recs = deliver_feature(&r, &[(root.to_string_lossy().into(), "main".into(), URL.into())], &allowed(), &gh, &no_scan,
            &|p, u, b, base| { pushed.lock().unwrap().push((p.to_path_buf(), b.to_string(), u.to_string(), base.to_string())); Ok(()) }).unwrap().records;
        assert_eq!(recs[0].url, "https://github.com/o/r/pull/9");
        assert_eq!(recs[0].base, "main");
        assert_eq!(recs[0].repo, "o/r");
        assert_eq!(pushed.lock().unwrap()[0].1, "feature/trips");
        assert_eq!(pushed.lock().unwrap()[0].2, URL);
        assert_eq!(pushed.lock().unwrap()[0].3, "refs/remotes/origin/main", "changes are measured against origin's base");
        let calls = gh.0.lock().unwrap();
        assert_eq!(calls[0][..2], ["pr".to_string(), "create".to_string()]);
        assert_eq!(calls[0][2..4], ["--repo".to_string(), "o/r".to_string()]);
        assert!(!calls[0].contains(&"--draft".to_string()));
        assert_eq!(load_pr_record(&root, "trips").unwrap().url, "https://github.com/o/r/pull/9");
    }

    #[test]
    fn deliver_edits_existing_pr_instead_of_creating() {
        let root = std::env::temp_dir().join(format!("mezkaa_deliv2_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        save_pr_record(&root, "trips", &PrRecord { component: "r".into(), repo: "o/r".into(),
            url: "https://github.com/o/r/pull/9".into(), base: "main".into(), incomplete: true, tickets: vec![], title: String::new(), body_rest: String::new(), body_hash: String::new(), default_base: String::new() }).unwrap();
        let r = FeatureReport { name: "Trips".into(), slug: "trips".into(), merged: vec![("S1".into(), "L".into())], parked: vec![], stacked_on: vec![], ..Default::default() };
        let gh = FakeGh(Default::default());
        deliver_feature(&r, &[(root.to_string_lossy().into(), "main".into(), URL.into())], &allowed(), &gh, &no_scan, &|_, _, _, _| Ok(())).unwrap();
        let calls = gh.0.lock().unwrap();
        assert!(calls.iter().all(|c| c.get(1).map(String::as_str) != Some("create")));
        assert!(calls.iter().any(|c| c[..2] == ["pr".to_string(), "ready".to_string()] && !c.contains(&"--undo".to_string())),
            "was incomplete, now complete → marked ready");
        assert!(!load_pr_record(&root, "trips").unwrap().incomplete);
    }

    /// Answers the PR-state query with `state`; records every call.
    struct StateGh { calls: std::sync::Mutex<Vec<Vec<String>>>, state: &'static str }
    impl Gh for StateGh {
        fn run(&self, args: &[String]) -> Result<String, String> {
            self.calls.lock().unwrap().push(args.to_vec());
            Ok(if args.ends_with(&[".state".to_string()]) { self.state.into() } else { String::new() })
        }
    }

    #[test]
    fn deliver_leaves_a_merged_or_closed_pr_alone_and_updates_an_open_one() {
        for state in ["MERGED", "CLOSED", "OPEN"] {
            let root = tmp_dir(&format!("state{state}"));
            let rec = PrRecord { component: "r".into(), repo: "o/r".into(),
                url: "https://github.com/o/r/pull/9".into(), base: "main".into(), incomplete: true, tickets: vec![], title: String::new(), body_rest: String::new(), body_hash: String::new(), default_base: String::new() };
            save_pr_record(&root, "trips", &rec).unwrap();
            let gh = StateGh { calls: Default::default(), state };
            let pushed = std::sync::Mutex::new(0);
            let done = deliver_feature(&report(false, &[]), &[(root.to_string_lossy().into(), "main".into(), URL.into())],
                &allowed(), &gh, &no_scan, &|_, _, _, _| { *pushed.lock().unwrap() += 1; Ok(()) }).unwrap();
            let calls = gh.calls.lock().unwrap();
            assert_eq!(calls[0], gh_state_argv("https://github.com/o/r/pull/9", "o/r"), "{state}: asked first");
            if state == "OPEN" {
                assert_eq!(*pushed.lock().unwrap(), 1);
                assert!(calls.iter().any(|c| c[1] == "edit"), "an open PR is updated as before");
                assert_eq!(done.records.len(), 1);
                assert!(done.skipped.is_empty());
            } else {
                assert_eq!(*pushed.lock().unwrap(), 0, "{state}: nothing pushed");
                assert_eq!(calls.len(), 1, "{state}: no edit or ready");
                assert!(done.records.is_empty());
                let file = root.file_name().unwrap().to_string_lossy().to_string();
                assert_eq!(done.skipped, vec![(file, format!("PR https://github.com/o/r/pull/9 is {state}; not updated"))]);
                assert_eq!(load_pr_record(&root, "trips").unwrap(), rec, "record unchanged");
            }
        }
    }

    /// A repo whose `feature/trips` is one commit past `origin/main`, with origin's
    /// copy of `feature/trips` at the same commit (as pre-flight's fetch left it).
    fn delivered_repo(tag: &str) -> PathBuf {
        let root = tmp_dir(tag);
        let commit = |msg: &str| git(&root, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", msg]);
        git(&root, &["init", "-q"]);
        commit("base");
        git(&root, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        git(&root, &["checkout", "-q", "-b", "feature/trips"]);
        commit("S1");
        git(&root, &["update-ref", "refs/remotes/origin/feature/trips", "HEAD"]);
        root
    }

    #[test]
    fn deliver_marks_a_pr_unchanged_only_when_branch_tickets_and_incomplete_mark_are_as_saved() {
        let saved = |root: &Path, r: &FeatureReport| save_pr_record(root, "trips", &PrRecord { component: "r".into(),
            repo: "o/r".into(), url: "https://github.com/o/r/pull/9".into(), base: "main".into(),
            incomplete: !r.parked.is_empty(), tickets: pr_tickets(r), title: String::new(), body_rest: String::new(), body_hash: String::new(), default_base: String::new() }).unwrap();
        let deliver = |root: &Path, r: &FeatureReport| {
            let gh = FakeGh(Default::default());
            let done = deliver_feature(r, &[(root.to_string_lossy().into(), "main".into(), URL.into())], &allowed(), &gh,
                &no_scan, &|_, _, _, _| Ok(())).unwrap();
            assert_eq!(done.records.len(), 1);
            let component = root.file_name().unwrap().to_string_lossy().to_string();
            (done.unchanged.contains(&component), done.updated.contains(&component))
        };

        // Re-delivered as it was: the push moves nothing and the record matches.
        let root = delivered_repo("same");
        saved(&root, &report(true, &[]));
        assert_eq!(deliver(&root, &report(true, &[])), (true, true), "unchanged, still an update");
        assert_eq!(deliver(&root, &report(true, &[])), (true, true), "the record it saved matches again");

        // A new commit on the feature branch moves origin's copy.
        git(&root, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "S3"]);
        assert_eq!(deliver(&root, &report(true, &[])), (false, true), "a new commit");
        let _ = std::fs::remove_dir_all(&root);

        // A ticket added.
        let root = delivered_repo("added");
        saved(&root, &report(false, &[]));
        let mut more = report(false, &[]);
        more.merged.push(("S3".into(), "M".into()));
        assert_eq!(deliver(&root, &more), (false, true), "a ticket added");
        let _ = std::fs::remove_dir_all(&root);

        // Parked → not parked: the incomplete mark and the ticket's park both change.
        let root = delivered_repo("unparked");
        saved(&root, &report(true, &[]));
        let mut done = report(false, &[]);
        done.merged.push(("S2".into(), "D".into()));
        assert_eq!(deliver(&root, &done), (false, true), "parked → not parked");
        let _ = std::fs::remove_dir_all(&root);

        // Origin does not have the branch yet: the push creates it.
        let root = delivered_repo("nobranch");
        git(&root, &["update-ref", "-d", "refs/remotes/origin/feature/trips"]);
        saved(&root, &report(false, &[]));
        assert_eq!(deliver(&root, &report(false, &[])), (false, true), "the branch is new on origin");
        let _ = std::fs::remove_dir_all(&root);

        // A PR opened now, with no record before it.
        let root = delivered_repo("opened");
        assert_eq!(deliver(&root, &report(false, &[])), (false, false), "newly opened");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn deliver_skips_a_feature_branch_already_in_its_base_when_no_pr_is_recorded() {
        let root = tmp_dir("inbase");
        git(&root, &["init", "-q"]);
        git(&root, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "base"]);
        git(&root, &["branch", "feature/trips"]);
        git(&root, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        let gh = StateGh { calls: Default::default(), state: "OPEN" };
        let pushed = std::sync::Mutex::new(0);
        let done = deliver_feature(&report(false, &[]), &[(root.to_string_lossy().into(), "main".into(), URL.into())],
            &allowed(), &gh, &no_scan, &|_, _, _, _| { *pushed.lock().unwrap() += 1; Ok(()) }).unwrap();
        assert_eq!(*pushed.lock().unwrap(), 0);
        assert!(gh.calls.lock().unwrap().is_empty(), "no PR created");
        assert_eq!(done.skipped[0].1, "feature/trips is already in main; nothing to deliver");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn deliver_refuses_urls_that_are_not_allowed_or_do_not_parse_before_pushing_anything() {
        let (a, b) = (tmp_dir("refA"), tmp_dir("refB"));
        let local = b.to_string_lossy().to_string();
        for (url, allowed, needle) in [
            ("https://github.com/o/other.git".to_string(), allowed(), "not one of this project's remotes"),
            (local.clone(), vec![URL.to_string(), local.clone()], "refusing remote URL"),
        ] {
            let gh = FakeGh(Default::default());
            let pushed = std::sync::Mutex::new(0);
            let comps = [(a.to_string_lossy().to_string(), "main".to_string(), URL.to_string()),
                         (b.to_string_lossy().to_string(), "main".to_string(), url)];
            let err = deliver_feature(&report(false, &[]), &comps, &allowed, &gh, &no_scan,
                &|_, _, _, _| { *pushed.lock().unwrap() += 1; Ok(()) }).unwrap_err();
            assert!(err.contains(needle), "{err}");
            assert_eq!(*pushed.lock().unwrap(), 0, "nothing pushed, not even the valid component");
            assert!(gh.0.lock().unwrap().is_empty());
        }
    }

    /// `create` numbers PRs per call and answers in the `--repo` given; every
    /// `--body-file` is read at call time so tests can see the body and that
    /// the file is gone afterwards.
    /// `held` records, for each `--body-file` call, whether `PR_BODY` was held then.
    struct SeqGh { calls: std::sync::Mutex<Vec<Vec<String>>>, bodies: std::sync::Mutex<Vec<(PathBuf, String)>>, fail: bool,
        held: std::sync::Mutex<Vec<bool>> }
    impl SeqGh {
        fn new(fail: bool) -> Self { SeqGh { calls: Default::default(), bodies: Default::default(), fail, held: Default::default() } }
        /// The body of the `n`-th call that wrote one.
        fn body(&self, n: usize) -> String { self.bodies.lock().unwrap()[n].1.clone() }
        fn last_body(&self) -> String { self.bodies.lock().unwrap().last().unwrap().1.clone() }
    }
    impl Gh for SeqGh {
        fn run(&self, args: &[String]) -> Result<String, String> {
            if let Some(i) = args.iter().position(|a| a == "--body-file") {
                let p = PathBuf::from(&args[i + 1]);
                let body = std::fs::read_to_string(&p).unwrap();
                self.bodies.lock().unwrap().push((p, body));
                let held = matches!(PR_BODY.try_lock(), Err(std::sync::TryLockError::WouldBlock));
                self.held.lock().unwrap().push(held);
            }
            let mut calls = self.calls.lock().unwrap();
            calls.push(args.to_vec());
            if self.fail {
                return Err("gh: boom".into());
            }
            let n = calls.iter().filter(|c| c[1] == "create").count();
            Ok(if args.ends_with(&[".state".to_string()]) {
                "OPEN".into()
            } else if args[1] == "create" {
                let repo = &args[args.iter().position(|a| a == "--repo").unwrap() + 1];
                format!("Creating pull request\nhttps://github.com/{repo}/pull/{n}")
            } else {
                String::new()
            })
        }
    }

    #[test]
    fn deliver_links_each_pr_to_its_siblings_only() {
        let base = tmp_dir("sibs");
        let (go, cmp) = (base.join("go"), base.join("cmp"));
        std::fs::create_dir_all(&go).unwrap();
        std::fs::create_dir_all(&cmp).unwrap();
        let gh = SeqGh::new(false);
        let (go_url, cmp_url) = ("https://github.com/o/go.git".to_string(), "git@github.com:o/cmp.git".to_string());
        let comps = [(go.to_string_lossy().to_string(), "main".to_string(), go_url.clone()),
                     (cmp.to_string_lossy().to_string(), "develop".to_string(), cmp_url.clone())];
        let recs = deliver_feature(&report(true, &[]), &comps, &[go_url, cmp_url], &gh, &no_scan, &|_, _, _, _| Ok(())).unwrap().records;
        assert_eq!((recs[0].component.as_str(), recs[0].url.as_str()), ("go", "https://github.com/o/go/pull/1"));
        assert_eq!((recs[1].component.as_str(), recs[1].url.as_str()), ("cmp", "https://github.com/o/cmp/pull/2"));
        assert_eq!((recs[0].repo.as_str(), recs[1].repo.as_str(), recs[1].base.as_str()), ("o/go", "o/cmp", "develop"));
        assert!(recs.iter().all(|r| r.incomplete));
        let calls = gh.calls.lock().unwrap();
        assert!(calls[0].contains(&"--draft".to_string()), "incomplete → draft");
        let bodies = gh.bodies.lock().unwrap();
        let edit_body = |url: &str| {
            let i = calls.iter().position(|c| c[1] == "edit" && c[2] == url).unwrap();
            let file = &calls[i][calls[i].iter().position(|a| a == "--body-file").unwrap() + 1];
            bodies.iter().find(|(p, _)| p.to_string_lossy() == file.as_str()).unwrap().1.clone()
        };
        let b1 = edit_body("https://github.com/o/go/pull/1");
        assert!(b1.contains("- cmp: https://github.com/o/cmp/pull/2") && !b1.contains("- go:"), "{b1}");
        let b2 = edit_body("https://github.com/o/cmp/pull/2");
        assert!(b2.contains("- go: https://github.com/o/go/pull/1") && !b2.contains("- cmp:"), "{b2}");
        assert!(bodies.iter().all(|(p, _)| !p.exists()), "body files removed");
        assert_eq!(bodies.iter().map(|(p, _)| p).collect::<std::collections::HashSet<_>>().len(), bodies.len(), "unique paths");
    }

    #[test]
    fn deliver_removes_the_body_file_when_gh_fails_and_stops_at_the_first_error() {
        let root = tmp_dir("ghfail");
        let comps = [(root.to_string_lossy().to_string(), "main".to_string(), URL.to_string())];
        let gh = SeqGh::new(true);
        let err = deliver_feature(&report(false, &[]), &comps, &allowed(), &gh, &no_scan, &|_, _, _, _| Ok(())).unwrap_err();
        assert!(err.contains("boom"), "{err}");
        assert!(gh.bodies.lock().unwrap().iter().all(|(p, _)| !p.exists()));
        assert!(load_pr_record(&root, "trips").is_none());
        // A refused push stops before any gh call.
        let gh = SeqGh::new(false);
        let err = deliver_feature(&report(false, &[]), &comps, &allowed(), &gh, &no_scan,
            &|_, _, _, _| Err("refusing to push".into())).unwrap_err();
        assert!(err.contains("refusing"), "{err}");
        assert!(gh.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn deliver_updates_a_drifted_base_on_the_record_without_editing_the_pr_base() {
        let root = tmp_dir("drift");
        save_pr_record(&root, "trips", &PrRecord { component: "drift".into(), repo: "o/r".into(),
            url: "https://github.com/o/r/pull/3".into(), base: "feature/destinations".into(), incomplete: false, tickets: vec![], title: String::new(), body_rest: String::new(), body_hash: String::new(), default_base: String::new() }).unwrap();
        let gh = SeqGh::new(false);
        let recs = deliver_feature(&report(true, &[]), &[(root.to_string_lossy().into(), "main".into(), URL.into())],
            &allowed(), &gh, &no_scan, &|_, _, _, _| Ok(())).unwrap().records;
        assert_eq!(recs[0].base, "main");
        assert_eq!(load_pr_record(&root, "trips").unwrap().base, "main");
        let calls = gh.calls.lock().unwrap();
        assert!(calls.iter().all(|c| !c.contains(&"--base".to_string())));
        assert!(calls.iter().any(|c| c == &["pr", "ready", "https://github.com/o/r/pull/3", "--undo"]), "now incomplete → back to draft");
    }

    #[test]
    fn deliver_ignores_a_saved_record_whose_url_is_not_this_repos_pr() {
        for bad in ["https://github.com/evil/x/pull/1", "https://github.com/o/r/pull/9?x", "http://github.com/o/r/pull/9"] {
            let root = tmp_dir("badrec");
            save_pr_record(&root, "trips", &PrRecord { component: "r".into(), repo: "o/r".into(),
                url: bad.into(), base: "main".into(), incomplete: true, tickets: vec![], title: String::new(), body_rest: String::new(), body_hash: String::new(), default_base: String::new() }).unwrap();
            let gh = SeqGh::new(false);
            let recs = deliver_feature(&report(false, &[]), &[(root.to_string_lossy().into(), "main".into(), URL.into())],
                &allowed(), &gh, &no_scan, &|_, _, _, _| Ok(())).unwrap().records;
            let calls = gh.calls.lock().unwrap();
            assert_eq!(calls[0][1], "create", "{bad}: treated as missing");
            assert!(calls.iter().all(|c| !c.contains(&bad.to_string())), "{bad}: never edited");
            assert_eq!(recs[0].url, "https://github.com/o/r/pull/1");
            assert_eq!(load_pr_record(&root, "trips").unwrap().url, "https://github.com/o/r/pull/1");
        }
    }

    #[test]
    fn parse_permission_accepts_write_or_better_only() {
        for ok in ["ADMIN", "maintain\n", " WRITE "] { assert!(parse_permission(ok), "{ok}"); }
        for no in ["READ", "TRIAGE", "", "none"] { assert!(!parse_permission(no), "{no}"); }
    }

    #[test]
    fn preflight_reports_every_issue_for_a_component_without_a_remote() {
        let d = std::env::temp_dir().join(format!("mezkaa_pf_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::process::Command::new("git").args(["init", "-q"]).current_dir(&d).status().unwrap();
        struct NoGh;
        impl Gh for NoGh { fn run(&self, _a: &[String]) -> Result<String, String> { Err("not logged in".into()) } }
        let root = d.to_string_lossy().to_string();
        let needs: HashSet<String> = [root.clone()].into();
        let issues = preflight(&[root], &needs, &NoGh).unwrap_err();
        assert!(issues.iter().any(|i| i.contains("gh")), "{issues:?}");
        assert!(issues.iter().any(|i| i.contains("origin")), "{issues:?}");
        assert!(issues.iter().any(|i| i.contains("no check commands")), "{issues:?}");
    }

    /// gh that is logged in (or not) and reports `perm` for every repo.
    struct PfGh { calls: std::sync::Mutex<Vec<Vec<String>>>, logged_in: bool, perm: &'static str }
    impl PfGh {
        fn new(logged_in: bool, perm: &'static str) -> Self { PfGh { calls: Default::default(), logged_in, perm } }
    }
    impl Gh for PfGh {
        fn run(&self, args: &[String]) -> Result<String, String> {
            self.calls.lock().unwrap().push(args.to_vec());
            match (args[0].as_str(), self.logged_in) {
                ("auth", false) => Err("You are not logged into any GitHub hosts".into()),
                ("auth", true) => Ok(String::new()),
                _ => Ok(format!("{}\n", self.perm)),
            }
        }
    }

    /// Fetches from a local bare repo in place of the trusted URL, and reports
    /// `main` as origin's default branch. Records each fetched root.
    struct LocalOrigin { bare: PathBuf, fetched: std::sync::Mutex<Vec<PathBuf>> }
    impl Origin for LocalOrigin {
        fn fetch(&self, root: &Path, _url: &str) -> Result<(), String> {
            self.fetched.lock().unwrap().push(root.to_path_buf());
            git(root, &["fetch", "-q", &self.bare.to_string_lossy(), "+refs/heads/*:refs/remotes/origin/*"]);
            Ok(())
        }
        fn default_branch(&self, _root: &Path, _url: &str) -> Result<String, String> { Ok("main".into()) }
        fn has_branch(&self, root: &Path, _url: &str, branch: &str) -> Result<bool, String> {
            let want = format!("refs/heads/{branch}");
            let out = git(root, &["ls-remote", "--heads", &self.bare.to_string_lossy(), &want]);
            Ok(out.lines().any(|l| l.split('\t').nth(1) == Some(want.as_str())))
        }
    }

    #[test]
    fn preflight_refuses_a_feature_branch_mezkaa_did_not_create() {
        let url = "https://github.com/o/comp.git";
        let (origin, comp) = pf_setup("foreign", url);
        let root = comp.to_string_lossy().to_string();
        let ctx = preflight_with(std::slice::from_ref(&root), &HashSet::new(), &PfGh::new(true, "WRITE"), &origin).unwrap();
        let issue = |slug: &str| format!(
            "comp: feature/{slug} already exists and wasn't created by Mezkaa — rename the feature or delete that branch \
             (if Mezkaa created it, e.g. from another clone, adopt it by creating .mezkaa/features/{slug}.branch)");
        let check = |slugs: &[&str]| {
            let f: Vec<(String, String)> = slugs.iter().map(|s| (root.clone(), s.to_string())).collect();
            foreign_feature_branches_with(&f, &ctx, &origin)
        };
        assert!(check(&["fresh"]).is_empty(), "a branch that doesn't exist yet is fine");

        // The user's own local branch, and one that exists only on origin.
        git(&comp, &["branch", "feature/mine", "refs/remotes/origin/main"]);
        git(&comp, &["push", "-q", &origin.bare.to_string_lossy(), "refs/remotes/origin/main:refs/heads/feature/remote"]);
        assert_eq!(check(&["mine", "remote", "fresh"]), vec![issue("mine"), issue("remote")]);

        // One Mezkaa created (marked) passes, locally and on origin.
        let wt = comp.join(".mezkaa/wt/feature-ours");
        git::ensure_feature_branch(&comp, "feature/ours", "refs/remotes/origin/main", &wt).unwrap();
        git(&comp, &["push", "-q", &origin.bare.to_string_lossy(), "feature/ours:feature/ours"]);
        assert!(check(&["ours"]).is_empty());
        // Without a trusted URL only the local branch can be checked.
        let no_ctx = DeliveryContext::default();
        let f = vec![(root.clone(), "remote".to_string()), (root.clone(), "mine".to_string())];
        assert_eq!(foreign_feature_branches_with(&f, &no_ctx, &origin), vec![issue("mine")]);
    }

    /// A bare repo with one commit on `main`, and a component repo whose
    /// origin is `url` and whose config sets `[checks] commands`.
    fn pf_setup(tag: &str, url: &str) -> (LocalOrigin, PathBuf) {
        let base = tmp_dir(&format!("pf_{tag}"));
        let (seed, bare, comp) = (base.join("seed"), base.join("bare.git"), base.join("comp"));
        for d in [&seed, &comp] {
            std::fs::create_dir_all(d).unwrap();
            git(d, &["init", "-q", "-b", "main"]);
        }
        git(&base, &["init", "-q", "--bare", &bare.to_string_lossy()]);
        std::fs::write(seed.join("README.md"), "seed\n").unwrap();
        git(&seed, &["add", "-A"]);
        git(&seed, &["-c", "user.email=t@t.dev", "-c", "user.name=T", "commit", "-q", "-m", "seed"]);
        git(&seed, &["push", "-q", &bare.to_string_lossy(), "main:main"]);
        git(&comp, &["remote", "add", "origin", url]);
        let mut cfg = config::ProjectConfig { name: "comp".into(), ..Default::default() };
        cfg.checks.commands = vec!["true".into()];
        config::save(&comp, &cfg).unwrap();
        (LocalOrigin { bare, fetched: Default::default() }, comp)
    }

    #[test]
    fn preflight_captures_the_trusted_origin_and_base_keyed_by_root() {
        let url = "git@github.com:o/comp.git";
        let (origin, comp) = pf_setup("ok", url);
        let root = comp.to_string_lossy().to_string();
        let gh = PfGh::new(true, "WRITE");
        let ctx = preflight_with(std::slice::from_ref(&root), &[root.clone()].into(), &gh, &origin).unwrap();
        assert_eq!(ctx.urls.get(&root).map(String::as_str), Some(url));
        assert_eq!(ctx.allowed, vec![url.to_string()]);
        assert_eq!(ctx.base_names.get(&root).map(String::as_str), Some("main"));
        assert_eq!(ctx.base_refs.get(&root).map(String::as_str), Some("refs/remotes/origin/main"));
        assert!(gh.calls.lock().unwrap().contains(&gh_permission_argv("o/comp")));
        assert_eq!(gh_permission_argv("o/comp")[2], "github.com/o/comp", "pinned to github.com");
        assert_eq!(preflight_log(&[root.clone(), "/elsewhere".into()], &ctx),
            vec![format!("pre-flight: comp → {url} (base main)")], "one line per captured component");
        // `[git] base_branch` wins over origin's default and must exist there.
        let mut cfg = config::load(&comp).unwrap();
        cfg.git.base_branch = Some("mian".into());
        config::save(&comp, &cfg).unwrap();
        let issues = preflight_with(std::slice::from_ref(&root), &HashSet::new(), &gh, &origin).unwrap_err();
        assert_eq!(issues, vec!["comp: base branch mian not found on origin".to_string()]);
        cfg.git.base_branch = Some("main^".into());
        config::save(&comp, &cfg).unwrap();
        let issues = preflight_with(std::slice::from_ref(&root), &HashSet::new(), &gh, &origin).unwrap_err();
        assert_eq!(issues, vec!["comp: base branch main^ not found on origin".to_string()], "a revision expression is not a branch");
    }

    #[test]
    fn preflight_refuses_disallowed_config_before_fetching() {
        let (origin, comp) = pf_setup("cfg", "https://github.com/o/comp.git");
        git(&comp, &["config", "core.hooksPath", "/tmp/evil-hooks"]);
        let root = comp.to_string_lossy().to_string();
        let issues = preflight_with(std::slice::from_ref(&root), &HashSet::new(), &PfGh::new(true, "ADMIN"), &origin).unwrap_err();
        assert_eq!(issues, vec!["comp: remove repo-local git config core.hookspath (Mezkaa refuses network git with it)".to_string()]);
        assert!(origin.fetched.lock().unwrap().is_empty(), "no fetch with disallowed config");
    }

    #[test]
    fn preflight_needs_a_github_origin_and_hides_credentials() {
        let hint = " — remove the user/token from the URL (e.g. git remote set-url origin \
                    https://github.com/O/Comp.git) and use gh or the keychain for auth";
        for (url, shown, hint) in [
            ("https://gitlab.com/o/comp.git", "https://gitlab.com/o/comp.git", ""),
            // Wrong in more than the userinfo: no hint.
            ("https://tok@gitlab.com/o/comp.git", "https://***@gitlab.com/o/comp.git", ""),
            ("https://tok@github.com/O/Comp/extra", "https://***@github.com/O/Comp/extra", ""),
            // Refused only for the userinfo: the hint names the repo, case kept.
            ("https://me:s3cret@github.com/O/Comp.git", "https://***@github.com/O/Comp.git", hint),
            ("https://ghp_x@github.com/O/Comp", "https://***@github.com/O/Comp", hint),
            ("ssh://deploy@github.com:22/O/Comp.git", "ssh://***@github.com:22/O/Comp.git", hint),
            ("tok@github.com:O/Comp.git", "***@github.com:O/Comp.git", hint),
        ] {
            let (origin, comp) = pf_setup("host", url);
            let root = comp.to_string_lossy().to_string();
            let gh = PfGh::new(true, "WRITE");
            let issues = preflight_with(std::slice::from_ref(&root), &HashSet::new(), &gh, &origin).unwrap_err();
            assert_eq!(issues, vec![format!("comp: origin must be a github.com https/ssh URL (got {shown}){hint}")]);
            assert!(origin.fetched.lock().unwrap().is_empty(), "{url}: nothing fetched");
            assert!(gh.calls.lock().unwrap().iter().all(|c| c[0] == "auth"), "{url}: no repo view");
        }
    }

    #[test]
    fn preflight_reports_a_config_that_exists_but_does_not_load() {
        let (origin, comp) = pf_setup("badcfg", "https://github.com/o/comp.git");
        std::fs::write(config::config_path(&comp), "name = [unclosed\n").unwrap();
        let root = comp.to_string_lossy().to_string();
        // The root needs checks, but only the invalid config is reported.
        let needs: HashSet<String> = [root.clone()].into();
        let issues = preflight_with(std::slice::from_ref(&root), &needs, &PfGh::new(true, "WRITE"), &origin).unwrap_err();
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert!(issues[0].starts_with("comp: .mezkaa/config.toml is invalid: invalid config.toml"), "{issues:?}");
        // A missing config is the default one, not an issue.
        std::fs::remove_file(config::config_path(&comp)).unwrap();
        assert!(preflight_with(std::slice::from_ref(&root), &HashSet::new(), &PfGh::new(true, "WRITE"), &origin).is_ok());
    }

    #[test]
    fn preflight_lists_component_issues_even_when_gh_is_logged_out_and_checks_permission() {
        let (origin, comp) = pf_setup("gh", "https://github.com/o/comp.git");
        let root = comp.to_string_lossy().to_string();
        let mut cfg = config::load(&comp).unwrap();
        cfg.checks.commands.clear();
        config::save(&comp, &cfg).unwrap();
        let needs: HashSet<String> = [root.clone()].into();
        let gh = PfGh::new(false, "WRITE");
        let issues = preflight_with(std::slice::from_ref(&root), &needs, &gh, &origin).unwrap_err();
        assert_eq!(issues.len(), 2, "{issues:?}");
        assert!(issues[0].starts_with("gh is not logged in"), "{issues:?}");
        assert_eq!(issues[1], "comp: no check commands. Open comp's Config and fill in Checks");
        assert!(gh.calls.lock().unwrap().iter().all(|c| c[0] == "auth"), "no repo view while logged out");
        assert_eq!(origin.fetched.lock().unwrap().len(), 1, "the origin is still fetched and checked");

        let issues = preflight_with(std::slice::from_ref(&root), &HashSet::new(), &PfGh::new(true, "READ"), &origin).unwrap_err();
        assert_eq!(issues, vec!["comp: you need write access to o/comp (gh reports READ)".to_string()]);
    }

    /// `create` fails because the PR exists; `view` returns `view_json`.
    struct ExistingPrGh { calls: std::sync::Mutex<Vec<Vec<String>>>, view_json: String }
    impl Gh for ExistingPrGh {
        fn run(&self, args: &[String]) -> Result<String, String> {
            self.calls.lock().unwrap().push(args.to_vec());
            match args[1].as_str() {
                "create" => Err("a pull request for branch \"feature/trips\" into branch \"main\" already exists:\nhttps://github.com/o/r/pull/7".into()),
                "view" => Ok(self.view_json.clone()),
                _ => Ok(String::new()),
            }
        }
    }

    fn existing_gh(url: &str, draft: bool, state: &str) -> ExistingPrGh {
        ExistingPrGh { calls: Default::default(),
            view_json: format!("{{\"url\":\"{url}\",\"isDraft\":{draft},\"state\":\"{state}\"}}") }
    }

    #[test]
    fn deliver_adopts_an_open_existing_pr_and_matches_its_draft_state() {
        let root = tmp_dir("lostrec");
        let gh = existing_gh("https://github.com/o/r/pull/7", true, "OPEN");
        let recs = deliver_feature(&report(false, &[]), &[(root.to_string_lossy().into(), "main".into(), URL.into())],
            &allowed(), &gh, &no_scan, &|_, _, _, _| Ok(())).unwrap().records;
        assert_eq!(recs[0].url, "https://github.com/o/r/pull/7");
        assert_eq!(load_pr_record(&root, "trips").unwrap().url, "https://github.com/o/r/pull/7");
        let calls = gh.calls.lock().unwrap();
        let verbs: Vec<&str> = calls.iter().map(|c| c[1].as_str()).collect();
        assert_eq!(verbs, ["create", "view", "edit", "ready"]);
        assert_eq!(calls[1], ["pr", "view", "feature/trips", "--repo", "o/r", "--json", "url,isDraft,state"]);
        assert_eq!(calls[2][2], "https://github.com/o/r/pull/7");
        assert_eq!(calls[3], ["pr", "ready", "https://github.com/o/r/pull/7"], "draft → ready, since now complete");
    }

    #[test]
    fn deliver_refuses_to_adopt_a_closed_pr_or_another_repos_url() {
        for (url, state, needle) in [("https://github.com/o/r/pull/7", "MERGED", "MERGED"),
                                     ("https://github.com/evil/x/pull/7", "OPEN", "not a PR URL for o/r")] {
            let root = tmp_dir("adoptbad");
            let gh = existing_gh(url, false, state);
            let err = deliver_feature(&report(false, &[]), &[(root.to_string_lossy().into(), "main".into(), URL.into())],
                &allowed(), &gh, &no_scan, &|_, _, _, _| Ok(())).unwrap_err();
            assert!(err.contains(needle), "{err}");
            let calls = gh.calls.lock().unwrap();
            assert!(calls.iter().all(|c| c[1] != "edit" && c[1] != "ready"));
            assert!(load_pr_record(&root, "trips").is_none());
        }
    }

    #[test]
    fn a_delivery_says_which_prs_already_existed() {
        // First delivery: created.
        let root = tmp_dir("upd1");
        let comps = [(root.to_string_lossy().to_string(), "main".to_string(), URL.to_string())];
        let name = root.file_name().unwrap().to_string_lossy().to_string();
        let done = deliver_feature(&report(false, &[]), &comps, &allowed(), &SeqGh::new(false), &no_scan, &|_, _, _, _| Ok(())).unwrap();
        assert!(done.updated.is_empty(), "{:?}", done.updated);
        // Second delivery: the record exists, so the PR is edited.
        let done = deliver_feature(&report(false, &[]), &comps, &allowed(), &SeqGh::new(false), &no_scan, &|_, _, _, _| Ok(())).unwrap();
        assert_eq!(done.updated, vec![name]);
        // No record, create says "already exists": adopted.
        let root = tmp_dir("upd2");
        let name = root.file_name().unwrap().to_string_lossy().to_string();
        let gh = existing_gh("https://github.com/o/r/pull/7", false, "OPEN");
        let done = deliver_feature(&report(false, &[]), &[(root.to_string_lossy().to_string(), "main".to_string(), URL.to_string())],
            &allowed(), &gh, &no_scan, &|_, _, _, _| Ok(())).unwrap();
        assert_eq!(done.updated, vec![name]);
        // Two components, only the first has a record.
        let base = tmp_dir("upd3");
        let (go, cmp) = (base.join("go"), base.join("cmp"));
        std::fs::create_dir_all(&go).unwrap();
        std::fs::create_dir_all(&cmp).unwrap();
        save_pr_record(&go, "trips", &PrRecord { component: "go".into(), repo: "o/go".into(),
            url: "https://github.com/o/go/pull/5".into(), base: "main".into(), incomplete: false, tickets: vec![], title: String::new(), body_rest: String::new(), body_hash: String::new(), default_base: String::new() }).unwrap();
        let (go_url, cmp_url) = ("https://github.com/o/go.git".to_string(), "git@github.com:o/cmp.git".to_string());
        let comps = [(go.to_string_lossy().to_string(), "main".to_string(), go_url.clone()),
                     (cmp.to_string_lossy().to_string(), "main".to_string(), cmp_url.clone())];
        let done = deliver_feature(&report(false, &[]), &comps, &[go_url, cmp_url], &SeqGh::new(false), &no_scan, &|_, _, _, _| Ok(())).unwrap();
        assert_eq!(done.updated, vec!["go".to_string()]);
        assert_eq!(done.records.len(), 2);
        let want = pr_tickets(&report(false, &[]));
        assert_eq!(load_pr_record(&go, "trips").unwrap().tickets, want);
        assert_eq!(load_pr_record(&cmp, "trips").unwrap().tickets, want);
    }

    #[test]
    fn a_record_without_tickets_still_loads() {
        let rec: PrRecord = serde_json::from_str(
            r#"{"component":"app","repo":"o/r","url":"https://github.com/o/r/pull/9","base":"main","incomplete":false}"#).unwrap();
        assert!(rec.tickets.is_empty());
        assert_eq!((rec.title.as_str(), rec.body_rest.as_str(), rec.body_hash.as_str()), ("", "", ""),
            "an old record loads with no title, rest or hash (a later pass recovers them)");
    }

    /// The story file `ticket_text` reads for the fallback.
    fn story(root: &Path, id: &str, summary: &str, why: &str, criterion: &str) {
        let dir = root.join(".mezkaa/stories");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{id}.md")), format!(
            "---\nid: {id}\ntitle: T\n---\n\n## User Story\n\n{summary}\n\n## Context\n\n{why}\n\n## Acceptance Criteria\n\n- [ ] {criterion}\n"))
            .unwrap();
    }

    fn summary_fields(changed: &str) -> pr_summary::SummaryFields {
        let step = |a: &str| pr_summary::TestStep { act: a.into(), expect: "it works".into() };
        pr_summary::SummaryFields { changed: vec![changed.into()], why: "Users asked.".into(),
            test: vec![step("Open"), step("Click"), step("Close")], not_done: vec![] }
    }

    fn save_summary(root: &Path, head: &str, outcome: Outcome) {
        pr_summary::save(root, "trips", &pr_summary::StoredSummary { head: head.into(), engine: "codex".into(), at_ms: 1, outcome })
            .unwrap();
    }

    fn tip(root: &Path, branch: &str) -> String {
        git(root, &["rev-parse", &format!("refs/heads/{branch}")]).trim().to_string()
    }

    /// Every gh call is one of the four existing kinds: create, edit, ready, or
    /// a `gh pr view` read (state, or adopt's view).
    fn only_known_gh_calls(calls: &[Vec<String>]) {
        for c in calls {
            assert!(matches!(c[1].as_str(), "create" | "edit" | "ready" | "view"), "{c:?}");
        }
    }

    #[test]
    fn deliver_writes_the_composed_body_and_stores_title_and_rest() {
        let root = tmp_dir("composed");
        story(&root, "S1", "As a user I list trips. More.", "Trips are hidden today.", "the list shows");
        let r = report(false, &[]);
        let gh = SeqGh::new(false);
        let recs = deliver_feature(&r, &[(root.to_string_lossy().into(), "main".into(), URL.into())], &allowed(), &gh,
            &no_scan, &|_, _, _, _| Ok(())).unwrap().records;
        let calls = gh.calls.lock().unwrap().clone();
        assert_eq!(calls[0][1], "create");
        only_known_gh_calls(&calls);
        let body = gh.body(0);
        assert!(body.starts_with("## What changed\n\n_Writing the description…_\n\n- S1: As a user I list trips.\n"), "{body}");
        assert!(body.contains("\n## Why\n\nTrips are hidden today.\n"), "{body}");
        assert!(body.contains("\n## How to test\n\n- [ ] the list shows\n"), "{body}");
        // Not a git repository: the order says it could not read the branch (ruling R13).
        let (order, stories) = (body.find(&format!("## Merge order\n\n{}\n", pr_order::UNREAD)).unwrap(), body.find("## Stories").unwrap());
        assert!(order < stories, "{body}");
        let component = root.file_name().unwrap().to_string_lossy().to_string();
        let saved = load_pr_record(&root, "trips").unwrap();
        assert_eq!(saved.title, pr_title(&r));
        assert_eq!(saved.body_rest, pr_body(&r, &component, &[]));
        assert!(body.ends_with(&saved.body_rest), "{body}");
        assert_eq!(saved.body_hash, body_hash(&body));
        assert_eq!(recs[0], saved);
        assert_eq!(*gh.held.lock().unwrap(), vec![true], "PR_BODY is held around the create");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn deliver_uses_a_stored_summary_for_the_same_head() {
        let deliver = |root: &Path| {
            let gh = SeqGh::new(false);
            deliver_feature(&report(false, &[]), &[(root.to_string_lossy().into(), "main".into(), URL.into())], &allowed(), &gh,
                &no_scan, &|_, _, _, _| Ok(())).unwrap();
            gh.last_body()
        };
        // Written for this head: the summary's bullets, no Writing line.
        let root = delivered_repo("sumhead");
        save_summary(&root, &tip(&root, "feature/trips"), Outcome::Written(summary_fields("Adds the trip list")));
        let body = deliver(&root);
        assert!(body.starts_with("## What changed\n\n- Adds the trip list\n"), "{body}");
        assert!(body.contains(pr_summary::SCENARIO_LABEL) && !body.contains("_Writing"), "{body}");
        // Failed for this head: the fallback with the failed line.
        save_summary(&root, &tip(&root, "feature/trips"), Outcome::Failed("it timed out".into()));
        let body = deliver(&root);
        assert!(body.starts_with("## What changed\n\n_Mezkaa could not write a summary for this version: it timed out_\n"), "{body}");
        let _ = std::fs::remove_dir_all(&root);
        // Written for an older head: never shown; the push moves the branch, so Writing.
        let root = delivered_repo("sumstale");
        save_summary(&root, "0000000000000000000000000000000000000000", Outcome::Written(summary_fields("Adds the trip list")));
        let body = deliver(&root);
        assert!(body.starts_with("## What changed\n\n_Writing the description…_\n"), "{body}");
        assert!(!body.contains("Adds the trip list"), "{body}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_unchanged_delivery_writes_no_writing_line() {
        let root = delivered_repo("nowriting");
        let r = report(false, &[]);
        save_pr_record(&root, "trips", &PrRecord { component: "r".into(), repo: "o/r".into(),
            url: "https://github.com/o/r/pull/9".into(), base: "main".into(), incomplete: false, tickets: pr_tickets(&r),
            title: String::new(), body_rest: String::new(), body_hash: String::new(), default_base: String::new() }).unwrap();
        let gh = SeqGh::new(false);
        let done = deliver_feature(&r, &[(root.to_string_lossy().into(), "main".into(), URL.into())], &allowed(), &gh,
            &no_scan, &|_, _, _, _| Ok(())).unwrap();
        assert_eq!(done.unchanged.len(), 1, "the push moved nothing");
        let body = gh.last_body();
        assert!(body.starts_with("## What changed\n\n- No finished ticket text is available.\n"), "{body}");
        assert!(!body.contains("_Writing"), "{body}");
        assert_eq!(*gh.held.lock().unwrap(), vec![true], "PR_BODY is held around the edit");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A repo whose `origin/main` is one commit and whose feature branches hold
    /// only ticket-merge commits with the given subjects.
    fn order_repo(tag: &str, branches: &[(&str, &[&str])]) -> PathBuf {
        let root = tmp_dir(tag);
        let commit = |msg: &str| git(&root, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", msg]);
        git(&root, &["init", "-q"]);
        commit("base");
        git(&root, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        for (branch, subjects) in branches {
            git(&root, &["checkout", "-q", "-b", branch, "refs/remotes/origin/main"]);
            for s in *subjects {
                commit(s);
            }
        }
        root
    }

    fn rec_for(url: &str, own: &[&str]) -> PrRecord {
        PrRecord { component: "r".into(), repo: "o/r".into(), url: url.into(), base: "main".into(), incomplete: false,
            tickets: own.iter().map(|id| PrTicket { id: id.to_string(), title: "t".into(), parked: None }).collect(),
            title: String::new(), body_rest: String::new(), body_hash: String::new(), default_base: String::new() }
    }

    /// Answers a state read by the PR's URL; records every call.
    struct MapGh { calls: std::sync::Mutex<Vec<Vec<String>>>, states: HashMap<String, Result<String, String>> }
    impl Gh for MapGh {
        fn run(&self, args: &[String]) -> Result<String, String> {
            self.calls.lock().unwrap().push(args.to_vec());
            self.states.get(&args[2]).cloned().unwrap_or_else(|| Err(format!("unexpected call {args:?}")))
        }
    }

    /// Ruling R13: a merged or closed PR drops out; a PR whose state cannot be read counts as
    /// open (a stale "merge after" at worst, never a wrong "Independent"); a PR whose branch git
    /// cannot read still counts by its own tickets.
    #[test]
    fn merge_order_for_skips_closed_prs_and_counts_unread_ones_as_open() {
        let root = order_repo("order", &[
            ("feature/b", &["merge B-1: b"]),
            ("feature/c", &["merge C-1: c"]),
            ("feature/d", &["merge D-1: d"]),
            ("feature/a", &["merge B-1: b", "merge C-1: c", "merge D-1: d", "merge E-1: e", "merge F-1: f", "merge A-1: a"]),
        ]);
        let pr = |n: u64| format!("https://github.com/o/r/pull/{n}");
        save_pr_record(&root, "b", &rec_for(&pr(2), &["B-1"])).unwrap();
        save_pr_record(&root, "c", &rec_for(&pr(3), &["C-1"])).unwrap();
        save_pr_record(&root, "d", &rec_for(&pr(4), &["D-1"])).unwrap();
        // Open, but its branch is not here: it still counts by its own tickets.
        save_pr_record(&root, "f", &rec_for(&pr(6), &["F-1"])).unwrap();
        // Another repo's PR, and a record that does not load: never asked about.
        save_pr_record(&root, "e", &rec_for("https://github.com/evil/x/pull/5", &["E-1"])).unwrap();
        std::fs::write(root.join(".mezkaa/features/junk.json"), "{not json").unwrap();
        save_summary(&root, "x", Outcome::Failed("x".into()));
        let gh = MapGh { calls: Default::default(), states: HashMap::from([
            (pr(2), Ok("MERGED".to_string())),
            (pr(3), Err("gh timed out".to_string())),
            (pr(4), Ok("OPEN\n".to_string())),
            (pr(6), Ok("OPEN".to_string())),
        ]) };
        let this = rec_for(&pr(1), &["A-1"]);
        let text = merge_order_for(&root, "a", &this, "refs/remotes/origin/main", &gh);
        assert_eq!(
            text,
            "Merge after #3, #4 and #6.\nAlso carries C-1 from #3.\nAlso carries D-1 from #4.\nAlso carries F-1 from #6."
        );
        let calls = gh.calls.lock().unwrap().clone();
        assert_eq!(
            calls,
            vec![gh_state_argv(&pr(2), "o/r"), gh_state_argv(&pr(3), "o/r"), gh_state_argv(&pr(4), "o/r"), gh_state_argv(&pr(6), "o/r")]
        );
        // A stacked PR's own base is not named under "Also carries".
        let stacked = PrRecord { base: "feature/d".into(), ..this.clone() };
        assert_eq!(
            merge_order_for(&root, "a", &stacked, "refs/remotes/origin/main", &gh),
            "Merge after #3, #4 and #6.\nAlso carries C-1 from #3.\nAlso carries F-1 from #6."
        );
        // This branch's commits unreadable: never "Independent", never an error.
        let none = MapGh { calls: Default::default(), states: HashMap::new() };
        assert_eq!(merge_order_for(&root, "gone", &this, "refs/remotes/origin/main", &none), pr_order::UNREAD);
        assert_eq!(pr_order::UNREAD, "Mezkaa could not read the branches to work out a merge order.");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Ruling R13: a delivery whose own branch git cannot read writes the "could not read"
    /// line, never "Independent", and the record keeps the component's default base.
    #[test]
    fn a_delivery_that_cannot_read_its_branch_says_so_and_keeps_the_default_base() {
        let root = tmp_dir("unreadorder");
        let gh = SeqGh::new(false);
        let done = deliver_feature(&report(false, &[]), &[(root.to_string_lossy().into(), "trunk".into(), URL.into())],
            &allowed(), &gh, &no_scan, &|_, _, _, _| Ok(())).unwrap();
        let body = gh.last_body();
        assert!(body.contains(&format!("\n## Merge order\n\n{}\n", pr_order::UNREAD)), "{body}");
        assert!(!body.contains("Independent"), "{body}");
        assert_eq!(done.records[0].default_base, "trunk");
        assert_eq!(load_pr_record(&root, "trips").unwrap().default_base, "trunk");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// An older record without `default_base` still loads, with it empty.
    #[test]
    fn an_old_record_loads_without_a_default_base() {
        let json = r#"{"component":"r","repo":"o/r","url":"https://github.com/o/r/pull/1","base":"main","incomplete":false}"#;
        let rec: PrRecord = serde_json::from_str(json).unwrap();
        assert_eq!(rec.default_base, "");
    }

    /// Ruling R16: the sibling state reads go through `Gh::read`, which `RealGh` bounds to
    /// `GH_LIMIT` (15 s); a fake's `read` is its `run`.
    #[test]
    fn sibling_state_reads_are_bounded() {
        let src = include_str!("delivery.rs");
        let own = src.split("#[cfg(test)]\nmod tests").next().unwrap();
        let at = own.find("fn other_sides(").unwrap();
        let other = &own[at..at + own[at..].find("\n}\n").unwrap()];
        assert!(other.contains("gh.read(&gh_state_argv("), "{other}");
        assert!(!other.contains("gh.run("), "{other}");
        let real = &own[own.find("impl Gh for RealGh {").unwrap()..];
        let real = &real[..real.find("\n}\n").unwrap()];
        assert!(real.contains("fn read(") && real.contains("run_limited(") && real.contains("GH_LIMIT"), "{real}");
        assert_eq!(GH_LIMIT, std::time::Duration::from_secs(15));
        let gh = MapGh { calls: Default::default(), states: HashMap::from([("u".to_string(), Ok("OPEN".to_string()))]) };
        assert_eq!(gh.read(&["pr".into(), "view".into(), "u".into()]), Ok("OPEN".to_string()));
    }

    #[test]
    fn a_failed_read_of_another_pr_never_fails_the_delivery() {
        let root = tmp_dir("otherfail");
        save_pr_record(&root, "other", &rec_for("https://github.com/o/r/pull/5", &["X-1"])).unwrap();
        struct FailOther(std::sync::Mutex<Vec<Vec<String>>>);
        impl Gh for FailOther {
            fn run(&self, args: &[String]) -> Result<String, String> {
                self.0.lock().unwrap().push(args.to_vec());
                match args[1].as_str() {
                    "view" => Err("gh: network down".into()),
                    "create" => Ok("https://github.com/o/r/pull/9".into()),
                    _ => Ok(String::new()),
                }
            }
        }
        let gh = FailOther(Default::default());
        let done = deliver_feature(&report(false, &[]), &[(root.to_string_lossy().into(), "main".into(), URL.into())],
            &allowed(), &gh, &no_scan, &|_, _, _, _| Ok(())).unwrap();
        assert_eq!(done.records[0].url, "https://github.com/o/r/pull/9");
        let calls = gh.0.lock().unwrap();
        assert_eq!(calls[0], gh_state_argv("https://github.com/o/r/pull/5", "o/r"), "the other PR's state is read first");
        assert_eq!(calls[1][1], "create");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A new PR's number is known only after `gh pr create`; a cycle line
    /// written before it would say `#0`, so the body is written again.
    #[test]
    fn a_new_pr_in_a_cycle_names_its_own_number() {
        let root = order_repo("cycle", &[
            ("feature/d", &["merge D-1: d", "merge S1: L"]),
            ("feature/trips", &["merge D-1: d", "merge S1: L"]),
        ]);
        save_pr_record(&root, "d", &rec_for("https://github.com/o/r/pull/4", &["D-1"])).unwrap();
        let gh = SeqGh::new(false);
        deliver_feature(&report(false, &[]), &[(root.to_string_lossy().into(), "main".into(), URL.into())], &allowed(), &gh,
            &no_scan, &|_, _, _, _| Ok(())).unwrap();
        let body = gh.last_body();
        assert!(body.contains("\n## Merge order\n\nMerge after #4.\nAlso carries D-1 from #4.\n#1 and #4 contain each other's work: merge them back to back.\n"), "{body}");
        let calls = gh.calls.lock().unwrap().clone();
        let verbs: Vec<&str> = calls.iter().map(|c| c[1].as_str()).collect();
        assert_eq!(verbs, ["view", "create", "edit"], "one state read, the create, one corrected edit");
        assert_eq!(calls[2][2], "https://github.com/o/r/pull/1");
        assert_eq!(load_pr_record(&root, "trips").unwrap().body_hash, body_hash(&body));
        assert_eq!(*gh.held.lock().unwrap(), vec![true, true]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The renumber edit comes after the record is saved: when it fails, the
    /// PR GitHub now has is still recorded and the delivery goes on.
    #[test]
    fn a_failed_renumber_edit_keeps_the_saved_record() {
        let root = order_repo("cyclefail", &[
            ("feature/d", &["merge D-1: d", "merge S1: L"]),
            ("feature/trips", &["merge D-1: d", "merge S1: L"]),
        ]);
        save_pr_record(&root, "d", &rec_for("https://github.com/o/r/pull/4", &["D-1"])).unwrap();
        struct EditFails { calls: std::sync::Mutex<Vec<Vec<String>>>, bodies: std::sync::Mutex<Vec<String>> }
        impl Gh for EditFails {
            fn run(&self, args: &[String]) -> Result<String, String> {
                self.calls.lock().unwrap().push(args.to_vec());
                if let Some(i) = args.iter().position(|a| a == "--body-file") {
                    self.bodies.lock().unwrap().push(std::fs::read_to_string(&args[i + 1]).unwrap());
                }
                match args[1].as_str() {
                    "view" => Ok("OPEN".into()),
                    "create" => Ok("https://github.com/o/r/pull/1".into()),
                    "edit" => Err("gh: network down".into()),
                    _ => Ok(String::new()),
                }
            }
        }
        let gh = EditFails { calls: Default::default(), bodies: Default::default() };
        let done = deliver_feature(&report(false, &[]), &[(root.to_string_lossy().into(), "main".into(), URL.into())],
            &allowed(), &gh, &no_scan, &|_, _, _, _| Ok(())).unwrap();
        assert_eq!(done.records.len(), 1);
        let verbs: Vec<String> = gh.calls.lock().unwrap().iter().map(|c| c[1].clone()).collect();
        assert_eq!(verbs, ["view", "create", "edit"], "the renumber edit was tried");
        let saved = load_pr_record(&root, "trips").unwrap();
        assert_eq!(saved.url, "https://github.com/o/r/pull/1");
        assert_eq!(saved.body_hash, body_hash(&gh.bodies.lock().unwrap()[0]), "the hash of the body GitHub has: the created one");
        assert_eq!(done.records[0], saved);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The sibling-linking edit rewrites the whole body: the same top and
    /// order, the rest with "Linked PRs", and stores that rest and hash.
    #[test]
    fn the_linking_edit_stores_the_linked_rest() {
        let base = tmp_dir("linkrest");
        let (go, cmp) = (base.join("go"), base.join("cmp"));
        std::fs::create_dir_all(&go).unwrap();
        std::fs::create_dir_all(&cmp).unwrap();
        let gh = SeqGh::new(false);
        let (go_url, cmp_url) = ("https://github.com/o/go.git".to_string(), "git@github.com:o/cmp.git".to_string());
        let comps = [(go.to_string_lossy().to_string(), "main".to_string(), go_url.clone()),
                     (cmp.to_string_lossy().to_string(), "main".to_string(), cmp_url.clone())];
        let r = report(false, &[]);
        let recs = deliver_feature(&r, &comps, &[go_url, cmp_url], &gh, &no_scan, &|_, _, _, _| Ok(())).unwrap().records;
        let saved = load_pr_record(&go, "trips").unwrap();
        assert_eq!(recs[0], saved);
        let rest = pr_body(&r, "go", &[("cmp".into(), "https://github.com/o/cmp/pull/2".into())]);
        assert_eq!(saved.body_rest, rest);
        let calls = gh.calls.lock().unwrap().clone();
        let i = calls.iter().position(|c| c[1] == "edit" && c[2] == "https://github.com/o/go/pull/1").unwrap();
        let body = gh.body(i);
        assert!(body.starts_with("## What changed\n\n_Writing the description…_\n") && body.ends_with(&rest), "{body}");
        // Not git repositories here: the branch cannot be read, and the order says so.
        assert!(body.contains(&format!("\n## Merge order\n\n{}\n", pr_order::UNREAD)), "{body}");
        assert_eq!(saved.body_hash, body_hash(&body));
        assert!(gh.held.lock().unwrap().iter().all(|h| *h), "PR_BODY is held around every write");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn pr_tickets_lists_merged_then_parked_with_the_short_reason() {
        let r = FeatureReport { merged: vec![("S1".into(), "One".into())],
            parked: vec![("S2".into(), "Two".into(), "checks still failing. Why: x. Attempts: 1 fix round".into())], ..Default::default() };
        assert_eq!(pr_tickets(&r), vec![
            PrTicket { id: "S1".into(), title: "One".into(), parked: None },
            PrTicket { id: "S2".into(), title: "Two".into(), parked: Some("checks still failing".into()) }]);
    }

    #[test]
    fn is_project_pr_url_accepts_only_a_pr_of_a_listed_repo() {
        let slugs = vec!["BugSquad/tidepool".to_string()];
        assert!(is_project_pr_url("https://github.com/bugsquad/tidepool/pull/2", &slugs));
        for bad in ["https://github.com/other/repo/pull/2", "https://github.com/BugSquad/tidepool/pull/2/files",
                    "http://github.com/BugSquad/tidepool/pull/2", "https://evil.example/BugSquad/tidepool/pull/2", ""] {
            assert!(!is_project_pr_url(bad, &slugs), "{bad}");
        }
        assert!(!is_project_pr_url("https://github.com/BugSquad/tidepool/pull/2", &[]));
    }
}
