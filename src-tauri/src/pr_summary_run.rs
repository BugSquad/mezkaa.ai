//! The PR summary job: for one PR, the project's Orchestrator engine reads the PR's tickets and
//! its diff in one read-only run (`SummaryDeps::run`), the outcome is stored, failures included
//! by their kind alone (`pr_summary::save`, `FailKind`), and the PR's body is rebuilt and edited
//! once. Plus the launch / Refresh pass (`refresh_project`): it brings older PR records to the
//! composed body (`recover_rest`), queues a job for every open PR with no stored outcome for its
//! branch head (and, on the user's Refresh only, a stored failure), and rewrites any other body
//! only when it changed.
//!
//! Side effects sit behind `SummaryDeps` (`AppSummary` in `lib.rs` is its one production
//! construction). This module itself runs only local `git` reads and `gh` through
//! `SummaryDeps::gh`: `gh pr view` reads, and `gh pr edit` with a body file as its one write.
//!
//! Locks: the job queue's mutex is a leaf, never held while anything else runs or is locked.
//! `delivery::PR_BODY` is held only around one PR's record reload, head check, compose, edit and
//! record save (and the recovery's record save); the merge order's reads and the recovery's
//! `gh pr view` come before it. No lock is held across the engine run. One job runs at a time in
//! the whole app; a job whose branch moved while it ran drops its result, and the newer
//! delivery's job writes.

use crate::delivery::{self, one_line, PrRecord, PrTicket};
use crate::features::feature_branch;
use crate::pr_summary::{self, Outcome, StoredSummary, SummaryFields, TicketText};
use serde::Deserialize;
use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

const TEMPLATE: &str = include_str!("../prompts/pr_summary.md");

/// The diff (and the stat) shown to the run is cut at this many bytes, at a line.
pub const DIFF_CAP: usize = 200_000;
pub const CUT_NOTE: &str = "[diff cut at 200,000 bytes]";

/// One PR: feature `slug`'s record in component `root` of project `group_id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrKey {
    pub group_id: i64,
    pub root: PathBuf,
    pub slug: String,
}

/// What a stored and shown failure says: its kind alone (ruling R15). The detail (a path, a
/// time, an engine's stderr) goes only to the local `[mezkaa]` log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailKind {
    TimedOut,
    Stalled,
    /// Any other failed end of a run that started.
    Crashed,
    /// The run never started (a missing binary, the MCP gate, Antigravity's guard), or the
    /// PR's diff could not be read for it.
    CouldNotStart,
    /// The run ended, but its answer had no usable `mezkaa-pr-summary` block.
    Unreadable,
}

impl FailKind {
    pub fn text(self) -> &'static str {
        match self {
            FailKind::TimedOut => "timed out",
            FailKind::Stalled => "stalled",
            FailKind::Crashed => "crashed",
            FailKind::CouldNotStart => "could not start",
            FailKind::Unreadable => "the answer had no readable summary",
        }
    }
}

/// Why a summary run gave no reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunError {
    /// Mezkaa is closing, the run was stopped (only a quit stops it) or the UI test copy
    /// refused it: nothing is stored and the PR is not edited; the next launch's pass rewrites
    /// the body (ruling R14).
    Quit(String),
    /// A blip that says nothing about the PR (a rate limit, the network, a sign-in, the
    /// Orchestrator lookup, no app data folder): nothing is stored, and the body is written
    /// again with the ticket text and no status line, so "Writing…" never sticks (rulings R9,
    /// R14, R15); the next launch or Refresh tries again.
    Transient(String),
    /// The run's own outcome: stored as `Failed` with the kind's text only and shown in the
    /// PR's body; the detail is logged locally.
    Failed(FailKind, String),
}

pub trait SummaryDeps: Send + Sync {
    /// The project's Orchestrator engine. Any `Err` is transient: no outcome is stored, and
    /// the body is rewritten without its "Writing…" line.
    fn orchestrator(&self, group_id: i64) -> Result<String, String>;
    /// One read-only, closed run of `engine` on `prompt` in an empty folder: the reply text, or
    /// why there is none, transient or the run's own outcome.
    fn run(&self, engine: &str, prompt: &str) -> Result<String, RunError>;
    fn gh(&self) -> &dyn delivery::Gh;
    /// Every component's records whose state is `OPEN`.
    fn open_prs(&self, group_id: i64) -> Vec<PrKey>;
    fn now_ms(&self) -> u64;
    /// The working line's entry for one drain of the queue: the handle's drop removes it, and
    /// `set(done, total)` moves its count. Taken before the first job of a drain.
    fn busy(&self) -> Box<dyn SummaryBusy>;
}

/// A drain's entry on the app's working line (`AppSummary::busy` holds a `BusyGuard` in it).
pub trait SummaryBusy: Send {
    fn set(&self, done: u32, total: u32);
}

// ---- The queue ---------------------------------------------------------------

#[derive(Default)]
struct QueueState {
    waiting: VecDeque<PrKey>,
    running: Option<PrKey>,
    /// A thread is draining the queue.
    worker: bool,
}

/// The waiting jobs and the one running. Its mutex is a leaf: taken only for a few field
/// changes, never across a job, a `git` or `gh` call, or another lock.
pub(crate) struct Queue(Mutex<QueueState>);

fn same(a: &PrKey, root: &Path, slug: &str) -> bool {
    a.root == root && a.slug == slug
}

impl Queue {
    const fn new() -> Self {
        Queue(Mutex::new(QueueState { waiting: VecDeque::new(), running: None, worker: false }))
    }

    fn state(&self) -> MutexGuard<'_, QueueState> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Adds every key not already waiting (a running key is queued again: its branch may have
    /// moved, and the running job will drop its result). True when the caller must drain the
    /// queue: work is waiting and no thread drains it yet.
    fn push(&self, keys: Vec<PrKey>) -> bool {
        let mut s = self.state();
        for k in keys {
            if !s.waiting.iter().any(|w| same(w, &k.root, &k.slug)) {
                s.waiting.push_back(k);
            }
        }
        if s.worker || s.waiting.is_empty() {
            return false;
        }
        s.worker = true;
        true
    }

    /// The next job, marked running; `None` frees the worker in the same step, so a key pushed
    /// later always finds a worker or becomes one.
    fn next(&self) -> Option<PrKey> {
        let mut s = self.state();
        s.running = s.waiting.pop_front();
        if s.running.is_none() {
            s.worker = false;
        }
        s.running.clone()
    }

    /// A worker that could not start: frees the flag, the keys stay waiting for the next start.
    fn give_up(&self) {
        self.state().worker = false;
    }

    /// Waiting or running.
    fn has(&self, root: &Path, slug: &str) -> bool {
        let s = self.state();
        s.running.as_ref().is_some_and(|k| same(k, root, slug)) || s.waiting.iter().any(|k| same(k, root, slug))
    }

    /// How many jobs wait (the running one not counted).
    fn waiting(&self) -> u32 {
        self.state().waiting.len() as u32
    }

    #[cfg(test)]
    fn idle(&self) -> bool {
        let s = self.state();
        !s.worker && s.running.is_none() && s.waiting.is_empty()
    }
}

static QUEUE: Queue = Queue::new();

/// Runs every waiting job, one at a time, on the calling thread. A job's error is logged (its
/// outcome is already stored when it got that far); a panic is caught and logged, and the queue
/// goes on.
fn drain(q: &Queue, d: &dyn SummaryDeps) {
    // The line's entry lives for the whole drain and goes with the handle, on every exit.
    let mut line: Option<Box<dyn SummaryBusy>> = None;
    let mut done = 0u32;
    while let Some(key) = q.next() {
        let total = done + 1 + q.waiting();
        line.get_or_insert_with(|| d.busy()).set(done, total);
        let name = format!("{} in {}", feature_branch(&key.slug), key.root.display());
        match catch_unwind(AssertUnwindSafe(|| summarize(d, &key))) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => eprintln!("[mezkaa] PR summary for {name}: {}", one_line(&e)),
            Err(_) => eprintln!("[mezkaa] PR summary for {name} stopped unexpectedly"),
        }
        done += 1;
    }
}

/// Queues `keys` (a key already waiting is not added twice) and starts the one worker thread
/// when none runs. Never blocks on a job.
pub fn start(d: Arc<dyn SummaryDeps>, keys: Vec<PrKey>) {
    start_on(&QUEUE, d, keys)
}

fn start_on(q: &'static Queue, d: Arc<dyn SummaryDeps>, keys: Vec<PrKey>) {
    if !q.push(keys) {
        return;
    }
    let spawned = std::thread::Builder::new().name("mezkaa-pr-summary".into()).spawn(move || drain(q, &*d));
    if let Err(e) = spawned {
        q.give_up();
        eprintln!("[mezkaa] PR summary: could not start its thread: {e}");
    }
}

// ---- git -----------------------------------------------------------------------

fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    crate::git::run_git(root, &args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
}

/// The tip of `feature/<slug>` in `root`.
fn head_of(root: &Path, slug: &str) -> Result<String, String> {
    let r = format!("refs/heads/{}", feature_branch(slug));
    match git(root, &["rev-parse", "--verify", "--quiet", &r]) {
        Ok(h) if !h.trim().is_empty() => Ok(h.trim().to_string()),
        _ => Err(format!("cannot read {}", feature_branch(slug))),
    }
}

/// What the PR's diff is taken against: the local stacked parent for a `feature/…` base, else
/// origin's copy of the base branch (delivery's own rule).
fn diff_base_ref(base: &str) -> String {
    if base.starts_with("feature/") {
        format!("refs/heads/{base}")
    } else {
        format!("refs/remotes/origin/{base}")
    }
}

/// The default branch's ref for the merge order (ruling R13): `refs/remotes/origin/<it>` for
/// the default base delivery recorded, as delivery reads it; for an older record without one,
/// `refs/remotes/origin/HEAD`'s target when it resolves, else `origin/main`.
fn default_ref(root: &Path, default_base: &str) -> String {
    const ORIGIN: &str = "refs/remotes/origin/";
    if !default_base.is_empty() {
        return format!("{ORIGIN}{default_base}");
    }
    if let Ok(t) = git(root, &["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"]) {
        let t = t.trim();
        if t.len() > ORIGIN.len() && t.starts_with(ORIGIN) && git(root, &["rev-parse", "--verify", "--quiet", t]).is_ok() {
            return t.to_string();
        }
    }
    format!("{ORIGIN}main")
}

/// `text` cut to at most `cap` bytes at the end of a line (mid-character never), and whether
/// it was cut. A first line longer than `cap` is cut at a character.
fn cap_diff(text: &str, cap: usize) -> (String, bool) {
    if text.len() <= cap {
        return (text.to_string(), false);
    }
    let mut end = cap;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let end = text[..end].rfind('\n').filter(|i| *i > 0).unwrap_or(end);
    (text[..end].to_string(), true)
}

/// The PR's component must have its `origin` on GitHub as `rec.repo`, and `rec.url` must be a
/// PR of it: nothing is read from or written to any other repository's PR.
fn trusted(root: &Path, rec: &PrRecord) -> Result<(), String> {
    let own = crate::git::remote_url(root)
        .ok()
        .and_then(|u| delivery::repo_slug(&u))
        .ok_or("this component has no GitHub origin")?;
    if own.eq_ignore_ascii_case(&rec.repo) && delivery::is_project_pr_url(&rec.url, &[own]) {
        Ok(())
    } else {
        Err(format!("`{}` is not a PR of this component's repository", one_line(&rec.url)))
    }
}

// ---- The prompt ------------------------------------------------------------------

/// `template` with each `{key}` of `vals` replaced in one pass: inserted text is never filled
/// again, so a ticket or diff holding `{diff}` stays as it is.
fn fill(template: &str, vals: &[(&str, String)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let hit = vals.iter().find(|(k, _)| {
            tail.strip_prefix('{').and_then(|t| t.strip_prefix(*k)).is_some_and(|t| t.starts_with('}'))
        });
        match hit {
            Some((k, v)) => {
                out.push_str(v);
                rest = &tail[k.len() + 2..];
            }
            None => {
                out.push('{');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn ticket_block(rec: &PrRecord, t: &TicketText) -> String {
    let title = rec.tickets.iter().find(|p| p.id == t.id).map(|p| one_line(&p.title)).unwrap_or_default();
    let mut b = if title.is_empty() { format!("### {}", t.id) } else { format!("### {}: {title}", t.id) };
    for (label, text) in [("Summary", &t.summary), ("Why", &t.why)] {
        if !text.trim().is_empty() {
            b.push_str(&format!("\n\n{label}: {}", text.trim()));
        }
    }
    if !t.criteria.is_empty() {
        b.push_str("\n\nAcceptance criteria:");
        for c in &t.criteria {
            b.push_str(&format!("\n- {}", one_line(c)));
        }
    }
    b
}

/// The summary run's prompt: `prompts/pr_summary.md` with the PR's name, its finished tickets'
/// text, the not-finished tickets, the diff's stat and the diff (with the cut note when `cut`).
pub fn prompt(rec: &PrRecord, tickets: &[TicketText], parked: &[PrTicket], stat: &str, diff: &str, cut: bool) -> String {
    let name = one_line(&rec.title);
    let tickets = if tickets.is_empty() {
        "(No finished ticket's text is available.)".to_string()
    } else {
        tickets.iter().map(|t| ticket_block(rec, t)).collect::<Vec<_>>().join("\n\n")
    };
    let not_finished = if parked.is_empty() {
        "(None.)".to_string()
    } else {
        parked.iter().map(|p| format!("- {}: {}", p.id, one_line(&p.title))).collect::<Vec<_>>().join("\n")
    };
    let diff = if cut { format!("{diff}\n\n{CUT_NOTE}") } else { diff.to_string() };
    fill(
        TEMPLATE,
        &[
            ("name", if name.is_empty() { "(No title.)".to_string() } else { name }),
            ("tickets", tickets),
            ("not_finished", not_finished),
            ("stat", stat.to_string()),
            ("diff", diff),
        ],
    )
}

// ---- The job ---------------------------------------------------------------------

/// The summary of feature `key.slug`'s PR for its branch's current tip: stored (written or
/// failed) and shown in the PR's body. Stops at once when a written summary for this tip is
/// stored. Drops its result when the branch moved during the run. A blip never reaches the PR:
/// a quit (`RunError::Quit`) stores nothing and edits nothing; any other transient error
/// stores nothing and writes the body again with the ticket text and no status line, so
/// "Writing…" never sticks (ruling R14); the next launch or Refresh tries again. A failure
/// is stored and shown by its kind alone, its detail logged (ruling R15). An `Err` means no
/// outcome was stored (transient, no record, no branch) or the outcome is stored but the body
/// was not edited.
pub fn summarize(d: &dyn SummaryDeps, key: &PrKey) -> Result<(), String> {
    let (root, slug) = (key.root.as_path(), key.slug.as_str());
    let rec = delivery::load_pr_record(root, slug).ok_or_else(|| format!("no PR record for {slug}"))?;
    let head = head_of(root, slug)?;
    if pr_summary::load(root, slug).is_some_and(|s| s.head == head && matches!(s.outcome, Outcome::Written(_))) {
        return Ok(());
    }
    let mut engine = String::new();
    let outcome = match ask(d, key, &rec, &head, &mut engine) {
        Ok(fields) => Outcome::Written(fields),
        Err(RunError::Failed(kind, detail)) => {
            eprintln!("[mezkaa] PR summary for {}: {}: {}", feature_branch(slug), kind.text(), one_line(&detail));
            Outcome::Failed(kind.text().to_string())
        }
        Err(RunError::Quit(e)) => {
            return Err(format!("not written this time ({}); the next launch tries again", one_line(&e)));
        }
        Err(RunError::Transient(e)) => {
            let shown = match write_body(d, key, &head, false, true) {
                Ok(()) => String::new(),
                Err(w) => format!("; the body still shows the last one written: {}", one_line(&w)),
            };
            return Err(format!("not written this time ({}); the next launch or Refresh tries again{shown}", one_line(&e)));
        }
    };
    if head_of(root, slug).ok().as_deref() != Some(head.as_str()) {
        eprintln!("[mezkaa] PR summary for {}: the branch moved while it ran; result dropped", feature_branch(slug));
        return Ok(());
    }
    pr_summary::save(root, slug, &StoredSummary { head: head.clone(), engine, at_ms: d.now_ms(), outcome })?;
    write_body(d, key, &head, false, false)
}

/// The diff and the run: the fields, or why there are none. An unreadable diff is a run that
/// could not start, an unreadable answer its own kind (both `Failed`); a failed Orchestrator
/// lookup is transient.
fn ask(d: &dyn SummaryDeps, key: &PrKey, rec: &PrRecord, head: &str, engine: &mut String) -> Result<SummaryFields, RunError> {
    let root = key.root.as_path();
    let range = format!("{}...{head}", diff_base_ref(&rec.base));
    let diff_of = |extra: &[&str]| {
        let mut args = vec!["diff", "--no-color", "--no-ext-diff", "--no-textconv"];
        args.extend_from_slice(extra);
        args.push(range.as_str());
        git(root, &args)
            .map_err(|e| RunError::Failed(FailKind::CouldNotStart, format!("could not read the PR's diff: {}", one_line(&e))))
    };
    let (stat, stat_cut) = cap_diff(&diff_of(&["--stat"])?, DIFF_CAP);
    let stat = if stat_cut { format!("{stat}\n\n[list cut at 200,000 bytes]") } else { stat };
    let (diff, cut) = cap_diff(&diff_of(&[])?, DIFF_CAP);
    let tickets: Vec<TicketText> = rec
        .tickets
        .iter()
        .filter(|t| t.parked.is_none())
        .filter_map(|t| pr_summary::ticket_text(root, &t.id))
        .collect();
    let parked: Vec<PrTicket> = rec.tickets.iter().filter(|t| t.parked.is_some()).cloned().collect();
    *engine = d.orchestrator(key.group_id).map_err(|e| RunError::Transient(format!("no Orchestrator engine: {}", one_line(&e))))?;
    let reply = d.run(engine, &prompt(rec, &tickets, &parked, &stat, &diff, cut))?;
    pr_summary::read_answer(&reply).map_err(|e| RunError::Failed(FailKind::Unreadable, e))
}

fn incomplete(rec: &PrRecord) -> bool {
    rec.title.trim().is_empty() || rec.body_rest.trim().is_empty()
}

/// Rebuilds the PR's body for branch tip `head` and edits it, saving the written body's hash on
/// the record. With `only_if_changed`, a body equal to the last one written is not sent. The
/// merge order's reads and a recovery come first; under `PR_BODY` the record is read again and
/// the branch must still be at `head` (else a newer delivery owns the body and nothing is
/// written). A record with no title or rest is never written: that would wipe the description.
fn write_body(d: &dyn SummaryDeps, key: &PrKey, head: &str, writing: bool, only_if_changed: bool) -> Result<(), String> {
    let (root, slug) = (key.root.as_path(), key.slug.as_str());
    let mut rec = delivery::load_pr_record(root, slug).ok_or_else(|| format!("no PR record for {slug}"))?;
    if incomplete(&rec) {
        recover_rest(d, key)?;
        rec = delivery::load_pr_record(root, slug).ok_or_else(|| format!("no PR record for {slug}"))?;
    }
    trusted(root, &rec)?;
    let order = delivery::merge_order_for(root, slug, &rec, &default_ref(root, &rec.default_base), d.gh());
    let checked_url = rec.url.clone();
    let _body = delivery::pr_body_lock();
    let mut rec = delivery::load_pr_record(root, slug).ok_or_else(|| format!("no PR record for {slug}"))?;
    if head_of(root, slug).ok().as_deref() != Some(head) {
        return Ok(());
    }
    if rec.url != checked_url {
        return Err(format!("the PR record of {slug} changed while its body was built"));
    }
    if incomplete(&rec) {
        return Err(format!("the PR record of {slug} has no title or description to keep"));
    }
    let top = delivery::top_for(root, slug, head, writing, &rec.tickets);
    let body = delivery::compose_body(&top, &order, &rec.body_rest);
    let hash = delivery::body_hash(&body);
    if only_if_changed && hash == rec.body_hash {
        return Ok(());
    }
    delivery::with_body_file(&body, |f| d.gh().run(&delivery::gh_edit_argv(&rec.url, &rec.title, f)))
        .map_err(|e| format!("gh pr edit failed: {}", one_line(&e)))?;
    rec.body_hash = hash;
    delivery::save_pr_record(root, slug, &rec)
}

/// The sections of a PR body from its first `## Stories` line on, without a `## Merge order`
/// section (up to the next heading or Mezkaa's closing line). A body with no `## Stories` line
/// is kept whole.
fn rest_of(body: &str) -> String {
    let lines: Vec<&str> = body.lines().collect();
    let Some(start) = lines.iter().position(|l| l.trim_end() == "## Stories") else {
        return body.to_string();
    };
    let mut kept: Vec<&str> = Vec::new();
    let mut skipping = false;
    for l in &lines[start..] {
        let t = l.trim_end();
        if t == "## Merge order" {
            skipping = true;
            continue;
        }
        if skipping && (t.starts_with("# ") || t.starts_with("## ") || t.starts_with("Built by Mezkaa.")) {
            skipping = false;
        }
        if !skipping {
            kept.push(t);
        }
    }
    format!("{}\n", kept.join("\n").trim_end())
}

#[derive(Deserialize)]
struct BodyView {
    #[serde(default)]
    title: String,
    #[serde(default)]
    body: String,
}

/// For a record with no title or no rest (written before they were kept): reads the PR's title
/// and body from GitHub (`gh pr view --json title,body`, a read) and saves the missing ones, the
/// rest from the body's `## Stories` line on without its merge order. A failed or empty read
/// saves nothing; a field the record already has is kept.
pub fn recover_rest(d: &dyn SummaryDeps, key: &PrKey) -> Result<(), String> {
    let (root, slug) = (key.root.as_path(), key.slug.as_str());
    let rec = delivery::load_pr_record(root, slug).ok_or_else(|| format!("no PR record for {slug}"))?;
    if !incomplete(&rec) {
        return Ok(());
    }
    trusted(root, &rec)?;
    let out = d
        .gh()
        .run(&delivery::gh_view_body_argv(&rec.url, &rec.repo))
        .map_err(|e| format!("gh pr view failed: {}", one_line(&e)))?;
    let view: BodyView =
        serde_json::from_str(&out).map_err(|e| format!("gh pr view printed unexpected JSON: {e}"))?;
    let title = one_line(&view.title);
    let rest = rest_of(&view.body);
    let _body = delivery::pr_body_lock();
    let mut rec = delivery::load_pr_record(root, slug).ok_or_else(|| format!("no PR record for {slug}"))?;
    if rec.title.trim().is_empty() {
        if title.is_empty() {
            return Err(format!("the PR at {} has no title", rec.url));
        }
        rec.title = title;
    }
    if rec.body_rest.trim().is_empty() {
        if rest.trim().is_empty() {
            return Err(format!("the PR at {} has an empty description", rec.url));
        }
        rec.body_rest = rest;
    }
    delivery::save_pr_record(root, slug, &rec)
}

/// The launch and Refresh pass over project `group_id`'s open PRs: recovers an older record's
/// title and rest, queues a job for a PR with no stored outcome for its branch tip (and, with
/// `retry_failed`, the user's Refresh, one with a stored failure: ruling R16), and rewrites
/// every other body only when it changed (its merge order, say). Then runs the queue on this
/// thread unless a worker already does.
pub fn refresh_project(d: &dyn SummaryDeps, group_id: i64, retry_failed: bool) {
    refresh_on(&QUEUE, d, group_id, retry_failed)
}

fn refresh_on(q: &Queue, d: &dyn SummaryDeps, group_id: i64, retry_failed: bool) {
    let mut jobs = Vec::new();
    for key in d.open_prs(group_id) {
        let (root, slug) = (key.root.as_path(), key.slug.as_str());
        let Some(rec) = delivery::load_pr_record(root, slug) else { continue };
        if incomplete(&rec) {
            if let Err(e) = recover_rest(d, &key) {
                eprintln!("[mezkaa] PR refresh: {}: {}", feature_branch(slug), one_line(&e));
                continue;
            }
        }
        let head = match head_of(root, slug) {
            Ok(h) => h,
            Err(e) => {
                eprintln!("[mezkaa] PR refresh: {}", one_line(&e));
                continue;
            }
        };
        let settled = pr_summary::load(root, slug).is_some_and(|s| {
            s.head == head && (matches!(s.outcome, Outcome::Written(_)) || (!retry_failed && matches!(s.outcome, Outcome::Failed(_))))
        });
        if !settled {
            jobs.push(key);
            continue;
        }
        let writing = q.has(root, slug);
        if let Err(e) = write_body(d, &key, &head, writing, true) {
            eprintln!("[mezkaa] PR refresh: {}: {}", feature_branch(slug), one_line(&e));
        }
    }
    if q.push(jobs) {
        drain(q, d);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pr_summary::{self, Outcome, StoredSummary, SummaryFields, TestStep};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    const URL_F: &str = "https://github.com/o/r/pull/5";
    const URL_G: &str = "https://github.com/o/r/pull/6";

    fn g(d: &Path, args: &[&str]) -> String {
        crate::git::run_git(d, &args.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap()
    }

    /// A component repo: `main` (also `origin/main`, `origin/HEAD`), with
    /// `feature/f` and `feature/g` one ticket merge each beyond it, an
    /// `origin` on github.com, and a story file for TIDE-1.
    fn repo(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mezkaa_prsr_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        g(&d, &["init", "-q", "-b", "main"]);
        g(&d, &["config", "user.email", "t@t.dev"]);
        g(&d, &["config", "user.name", "Test"]);
        g(&d, &["config", "commit.gpgsign", "false"]);
        g(&d, &["remote", "add", "origin", "https://github.com/o/r.git"]);
        std::fs::write(d.join("a.txt"), "one\n").unwrap();
        g(&d, &["add", "a.txt"]);
        g(&d, &["commit", "-q", "-m", "seed"]);
        g(&d, &["update-ref", "refs/remotes/origin/main", "main"]);
        g(&d, &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main"]);
        for (branch, file, key) in [("feature/f", "scan.txt", "TIDE-1"), ("feature/g", "list.txt", "TIDE-3")] {
            g(&d, &["checkout", "-q", "-b", branch, "main"]);
            std::fs::write(d.join(file), format!("{key} work\n")).unwrap();
            g(&d, &["add", file]);
            g(&d, &["commit", "-q", "-m", &format!("merge {key}: work")]);
        }
        g(&d, &["checkout", "-q", "main"]);
        let stories = d.join(".mezkaa/stories");
        std::fs::create_dir_all(&stories).unwrap();
        std::fs::write(
            stories.join("TIDE-1.md"),
            "---\nid: TIDE-1\ntitle: Scan\n---\n\n## User Story\n\nAs a user I scan a folder.\n\n## Context\n\nScans are slow.\n\n## Acceptance Criteria\n\n- [ ] scan runs\n",
        )
        .unwrap();
        d
    }

    fn record(url: &str, title: &str, rest: &str) -> PrRecord {
        PrRecord {
            component: "app".into(),
            repo: "o/r".into(),
            url: url.into(),
            base: "main".into(),
            incomplete: false,
            tickets: vec![
                PrTicket { id: "TIDE-1".into(), title: "Scan".into(), parked: None },
                PrTicket { id: "TIDE-2".into(), title: "Export".into(), parked: Some("No change was made".into()) },
            ],
            title: title.into(),
            body_rest: rest.into(),
            body_hash: String::new(),
            default_base: String::new(),
        }
    }

    const REST: &str = "## Stories\n\n- TIDE-1 Scan\n\nBuilt by Mezkaa. Mezkaa never merges; please test and merge yourself.\n";

    fn key(root: &Path, slug: &str) -> PrKey {
        PrKey { group_id: 1, root: root.to_path_buf(), slug: slug.into() }
    }

    fn head(root: &Path, slug: &str) -> String {
        g(root, &["rev-parse", &format!("refs/heads/feature/{slug}")])
    }

    fn good_reply() -> String {
        format!(
            "Done.\n```{}\n{}\n```\n",
            pr_summary::BLOCK,
            r#"{"changed":["Adds a scan"],"why":"Scans were slow.","test":[{"do":"Open","expect":"opens"},{"do":"Scan","expect":"scans"},{"do":"Close","expect":"closes"}],"not_done":[]}"#
        )
    }

    type Reply = Box<dyn Fn(&str) -> Result<String, RunError> + Send + Sync>;

    struct FakeGh {
        calls: Mutex<Vec<Vec<String>>>,
        edits: Mutex<Vec<(String, String)>>,
        view: Mutex<Result<String, String>>,
    }
    impl delivery::Gh for FakeGh {
        fn run(&self, args: &[String]) -> Result<String, String> {
            self.calls.lock().unwrap().push(args.to_vec());
            if args.get(1).map(String::as_str) == Some("edit") {
                let at = args.iter().position(|a| a == "--body-file").unwrap();
                let body = std::fs::read_to_string(&args[at + 1]).unwrap();
                self.edits.lock().unwrap().push((args[2].clone(), body));
                return Ok(String::new());
            }
            if args.contains(&"title,body".to_string()) {
                return self.view.lock().unwrap().clone();
            }
            if args.ends_with(&[".state".to_string()]) {
                return Ok("OPEN".into());
            }
            Err(format!("unexpected gh call {args:?}"))
        }
    }

    struct Fake {
        reply: Reply,
        runs: Mutex<Vec<(String, String)>>,
        gh: FakeGh,
        prs: Vec<PrKey>,
        orch: Result<String, String>,
        busy_log: Arc<Mutex<Vec<String>>>,
    }
    impl Fake {
        fn new(reply: Reply) -> Fake {
            Fake {
                reply,
                runs: Mutex::new(vec![]),
                gh: FakeGh { calls: Mutex::new(vec![]), edits: Mutex::new(vec![]), view: Mutex::new(Err("no view".into())) },
                prs: vec![],
                orch: Ok("codex".into()),
                busy_log: Arc::new(Mutex::new(vec![])),
            }
        }
        fn edits(&self) -> Vec<(String, String)> {
            self.gh.edits.lock().unwrap().clone()
        }
        fn runs(&self) -> Vec<(String, String)> {
            self.runs.lock().unwrap().clone()
        }
        fn calls(&self) -> Vec<Vec<String>> {
            self.gh.calls.lock().unwrap().clone()
        }
    }
    impl SummaryDeps for Fake {
        fn orchestrator(&self, _group_id: i64) -> Result<String, String> {
            self.orch.clone()
        }
        fn run(&self, engine: &str, prompt: &str) -> Result<String, RunError> {
            self.runs.lock().unwrap().push((engine.to_string(), prompt.to_string()));
            (self.reply)(prompt)
        }
        fn gh(&self) -> &dyn delivery::Gh {
            &self.gh
        }
        fn open_prs(&self, _group_id: i64) -> Vec<PrKey> {
            self.prs.clone()
        }
        fn now_ms(&self) -> u64 {
            42
        }
        fn busy(&self) -> Box<dyn SummaryBusy> {
            Box::new(FakeBusy(self.busy_log.clone()))
        }
    }

    struct FakeBusy(Arc<Mutex<Vec<String>>>);
    impl SummaryBusy for FakeBusy {
        fn set(&self, done: u32, total: u32) {
            self.0.lock().unwrap().push(format!("{done}/{total}"));
        }
    }
    impl Drop for FakeBusy {
        fn drop(&mut self) {
            self.0.lock().unwrap().push("end".into());
        }
    }

    fn fields() -> SummaryFields {
        SummaryFields {
            changed: vec!["Adds a scan".into()],
            why: "Slow.".into(),
            test: (1..=3).map(|i| TestStep { act: format!("d{i}"), expect: format!("e{i}") }).collect(),
            not_done: vec![],
        }
    }

    fn leaked_queue() -> &'static Queue {
        Box::leak(Box::new(Queue::new()))
    }

    fn wait_idle(q: &Queue) {
        let t = Instant::now();
        while !q.idle() {
            assert!(t.elapsed() < Duration::from_secs(20), "the queue never went idle");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn summarize_writes_and_edits_once() {
        let root = repo("writes");
        delivery::save_pr_record(&root, "f", &record(URL_F, "Scan", REST)).unwrap();
        let d = Fake::new(Box::new(|_| Ok(good_reply())));
        summarize(&d, &key(&root, "f")).unwrap();
        let stored = pr_summary::load(&root, "f").unwrap();
        assert_eq!(stored.head, head(&root, "f"));
        assert_eq!(stored.engine, "codex");
        assert_eq!(stored.at_ms, 42);
        assert!(matches!(stored.outcome, Outcome::Written(_)), "{stored:?}");
        let edits = d.edits();
        assert_eq!(edits.len(), 1, "{edits:?}");
        assert_eq!(edits[0].0, URL_F);
        let body = &edits[0].1;
        assert!(body.starts_with("## What changed"), "{body}");
        assert!(body.contains(pr_summary::SCENARIO_LABEL), "{body}");
        assert!(body.contains("## Merge order\n\n"), "{body}");
        assert!(body.ends_with(REST), "{body}");
        let edit = d.calls().into_iter().find(|c| c[1] == "edit").unwrap();
        assert_eq!(edit[3..5], ["--title".to_string(), "Scan".to_string()]);
        let rec = delivery::load_pr_record(&root, "f").unwrap();
        assert_eq!(rec.body_hash, delivery::body_hash(body));
        // The prompt carried the diff, the ticket text and the parked ticket.
        let runs = d.runs();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].0, "codex");
        for needle in ["scan.txt", "TIDE-1 work", "As a user I scan a folder.", "TIDE-2", "Export"] {
            assert!(runs[0].1.contains(needle), "{needle} missing from the prompt");
        }
        assert!(!runs[0].1.contains("list.txt"), "another feature's diff leaked into the prompt");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_moved_head_drops_the_result() {
        let root = repo("moved");
        delivery::save_pr_record(&root, "f", &record(URL_F, "Scan", REST)).unwrap();
        let r = root.clone();
        let d = Fake::new(Box::new(move |_| {
            g(&r, &["update-ref", "refs/heads/feature/f", "refs/heads/feature/g"]);
            Ok(good_reply())
        }));
        summarize(&d, &key(&root, "f")).unwrap();
        assert!(pr_summary::load(&root, "f").is_none(), "a result for an old head was saved");
        assert!(d.edits().is_empty(), "a result for an old head was written to the PR");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Which exit wins a race: a delivery that moved the branch after the
    /// job's last check owns the body; the job's edit re-reads the head
    /// under `PR_BODY` and writes nothing for an older head.
    #[test]
    fn the_edit_is_skipped_for_an_older_head() {
        let root = repo("older");
        delivery::save_pr_record(&root, "f", &record(URL_F, "Scan", REST)).unwrap();
        let d = Fake::new(Box::new(|_| Ok(good_reply())));
        let old = head(&root, "g");
        write_body(&d, &key(&root, "f"), &old, false, false).unwrap();
        assert!(d.edits().is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_failed_run_is_stored_and_shown() {
        let root = repo("failed");
        delivery::save_pr_record(&root, "f", &record(URL_F, "Scan", REST)).unwrap();
        let d = Fake::new(Box::new(|_| Err(RunError::Failed(FailKind::TimedOut, "timed out after 600 s".into()))));
        summarize(&d, &key(&root, "f")).unwrap();
        let stored = pr_summary::load(&root, "f").unwrap();
        assert_eq!(stored.outcome, Outcome::Failed("timed out".into()));
        assert_eq!(stored.head, head(&root, "f"));
        let edits = d.edits();
        assert_eq!(edits.len(), 1);
        assert!(
            edits[0].1.contains("_Mezkaa could not write a summary for this version: timed out_"),
            "{}",
            edits[0].1
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Ruling R14: a quit (Mezkaa closing, the run stopped, the UI test copy's refusal) stores
    /// nothing and edits nothing; the next launch's pass rewrites the body.
    #[test]
    fn a_quit_stores_nothing_and_edits_nothing() {
        let root = repo("quit");
        delivery::save_pr_record(&root, "f", &record(URL_F, "Scan", REST)).unwrap();
        let d = Fake::new(Box::new(|_| Err(RunError::Quit("Mezkaa is closing".into()))));
        let e = summarize(&d, &key(&root, "f")).unwrap_err();
        assert!(e.contains("Mezkaa is closing") && e.contains("tries again"), "{e}");
        assert!(pr_summary::load(&root, "f").is_none(), "a quit was stored");
        assert!(d.edits().is_empty(), "a quit reached the PR");
        assert!(d.calls().is_empty(), "{:?}", d.calls());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Rulings R9 and R14: a blip (a rate limit, the network, a sign-in, the Orchestrator lookup)
    /// stores nothing, and the body is written again with the ticket text and no status line,
    /// so "Writing…" never sticks. The next pass, with the engine back, writes the summary.
    #[test]
    fn a_blip_stores_nothing_and_clears_the_writing_line() {
        let root = repo("blip");
        delivery::save_pr_record(&root, "f", &record(URL_F, "Scan", REST)).unwrap();
        let d = Fake::new(Box::new(|_| Err(RunError::Transient("rate-limited until 14:05".into()))));
        let e = summarize(&d, &key(&root, "f")).unwrap_err();
        assert!(e.contains("tries again"), "{e}");
        assert!(pr_summary::load(&root, "f").is_none(), "a blip was stored");
        let edits = d.edits();
        assert_eq!(edits.len(), 1, "{edits:?}");
        let body = &edits[0].1;
        assert!(body.starts_with("## What changed\n\n- TIDE-1: As a user I scan a folder.\n\n## Why"), "{body}");
        for gone in [pr_summary::WRITING_LINE, "could not write", "14:05", "rate"] {
            assert!(!body.contains(gone), "{gone} in {body}");
        }
        // A failed Orchestrator lookup: no run, nothing stored, the same fallback body.
        let mut d = Fake::new(Box::new(|_| Ok(good_reply())));
        d.orch = Err("No engine the Engine roles name is signed in".into());
        let e = summarize(&d, &key(&root, "f")).unwrap_err();
        assert!(e.contains("no Orchestrator engine"), "{e}");
        assert!(d.runs().is_empty());
        assert!(pr_summary::load(&root, "f").is_none());
        assert!(d.edits().is_empty(), "the body is already the fallback: not sent again");
        // The next pass, with the engine back, writes.
        d.orch = Ok("codex".into());
        summarize(&d, &key(&root, "f")).unwrap();
        assert!(matches!(pr_summary::load(&root, "f").unwrap().outcome, Outcome::Written(_)));
        assert_eq!(d.edits().len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A quit during the refresh pass leaves an earlier stored failure, and the PR, as they
    /// were; a real run outcome (a stall) is still stored and shown, by its kind alone.
    #[test]
    fn a_quit_keeps_the_stored_failure_untouched() {
        let root = repo("keepfail");
        delivery::save_pr_record(&root, "f", &record(URL_F, "Scan", REST)).unwrap();
        let failed = StoredSummary { head: head(&root, "f"), engine: "codex".into(), at_ms: 1, outcome: Outcome::Failed("timed out".into()) };
        pr_summary::save(&root, "f", &failed).unwrap();
        let mut d = Fake::new(Box::new(|_| Err(RunError::Quit("the summary run was stopped".into()))));
        d.prs = vec![key(&root, "f")];
        let q = leaked_queue();
        refresh_on(q, &d, 1, true);
        wait_idle(q);
        assert_eq!(d.runs().len(), 1, "the failure was retried");
        assert_eq!(pr_summary::load(&root, "f").unwrap(), failed);
        assert!(d.edits().is_empty());
        let mut d = Fake::new(Box::new(|_| Err(RunError::Failed(FailKind::Stalled, "stalled (no output for 3 min)".into()))));
        d.prs = vec![key(&root, "f")];
        refresh_on(q, &d, 1, true);
        wait_idle(q);
        assert_eq!(pr_summary::load(&root, "f").unwrap().outcome, Outcome::Failed("stalled".into()));
        assert_eq!(d.edits().len(), 1, "a real outcome is shown");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Ruling R15: a stored and shown failure is its kind alone, one of five fixed texts; the
    /// detail (a path, a time, stderr) stays in the local log.
    #[test]
    fn a_failure_is_stored_and_shown_by_its_kind_only() {
        assert_eq!(
            [FailKind::TimedOut, FailKind::Stalled, FailKind::Crashed, FailKind::CouldNotStart, FailKind::Unreadable].map(FailKind::text),
            ["timed out", "stalled", "crashed", "could not start", "the answer had no readable summary"]
        );
        let root = repo("reason");
        delivery::save_pr_record(&root, "f", &record(URL_F, "Scan", REST)).unwrap();
        let detail = "crashed: /Users/me/.codex/log at 14:05\nError: token sk-123 rejected";
        let d = Fake::new(Box::new(move |_| Err(RunError::Failed(FailKind::Crashed, detail.into()))));
        summarize(&d, &key(&root, "f")).unwrap();
        let Outcome::Failed(reason) = pr_summary::load(&root, "f").unwrap().outcome else { panic!("not failed") };
        assert_eq!(reason, "crashed");
        let body = &d.edits()[0].1;
        assert!(body.contains("_Mezkaa could not write a summary for this version: crashed_"), "{body}");
        for leak in ["/Users", "14:05", "sk-123", "Error:"] {
            assert!(!reason.contains(leak) && !body.contains(leak), "{leak} reached the PR");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_unreadable_answer_is_stored_as_failed() {
        let root = repo("unreadable");
        delivery::save_pr_record(&root, "f", &record(URL_F, "Scan", REST)).unwrap();
        let d = Fake::new(Box::new(|_| Ok("no block at all".into())));
        summarize(&d, &key(&root, "f")).unwrap();
        assert_eq!(pr_summary::load(&root, "f").unwrap().outcome, Outcome::Failed("the answer had no readable summary".into()));
        assert_eq!(d.edits().len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_same_head_is_not_summarized_twice() {
        let root = repo("twice");
        delivery::save_pr_record(&root, "f", &record(URL_F, "Scan", REST)).unwrap();
        let d = Fake::new(Box::new(|_| Ok(good_reply())));
        summarize(&d, &key(&root, "f")).unwrap();
        summarize(&d, &key(&root, "f")).unwrap();
        assert_eq!(d.runs().len(), 1);
        assert_eq!(d.edits().len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Never wipe a description: with no title or rest and no way to recover
    /// them, the job stores its outcome and edits nothing.
    #[test]
    fn no_edit_without_a_title_and_a_rest() {
        let root = repo("nowipe");
        delivery::save_pr_record(&root, "f", &record(URL_F, "", "")).unwrap();
        let d = Fake::new(Box::new(|_| Ok(good_reply())));
        assert!(summarize(&d, &key(&root, "f")).is_err());
        assert!(d.edits().is_empty());
        assert!(pr_summary::load(&root, "f").is_some(), "the outcome is still stored");
        let rec = delivery::load_pr_record(&root, "f").unwrap();
        assert_eq!((rec.title.as_str(), rec.body_rest.as_str()), ("", ""));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_pr_of_another_repository_is_never_read_or_edited() {
        let root = repo("foreign");
        let mut rec = record("https://github.com/evil/x/pull/5", "Scan", "");
        rec.repo = "evil/x".into();
        delivery::save_pr_record(&root, "f", &rec).unwrap();
        let d = Fake::new(Box::new(|_| Ok(good_reply())));
        *d.gh.view.lock().unwrap() = Ok(serde_json::json!({ "title": "T", "body": "## Stories\n\nx\n" }).to_string());
        assert!(recover_rest(&d, &key(&root, "f")).is_err());
        assert!(summarize(&d, &key(&root, "f")).is_err());
        assert!(d.calls().is_empty(), "{:?}", d.calls());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn refresh_retries_failed_and_missing_and_recovers_old_records() {
        let root = repo("refresh");
        // f: an old record (no title, no rest) and no stored outcome.
        delivery::save_pr_record(&root, "f", &record(URL_F, "", "")).unwrap();
        // g: a stored failure for its current head.
        delivery::save_pr_record(&root, "g", &record(URL_G, "List", REST)).unwrap();
        let failed = StoredSummary { head: head(&root, "g"), engine: "codex".into(), at_ms: 1, outcome: Outcome::Failed("timed out".into()) };
        pr_summary::save(&root, "g", &failed).unwrap();
        let mut d = Fake::new(Box::new(|_| Ok(good_reply())));
        d.prs = vec![key(&root, "f"), key(&root, "g")];
        let old_body = "Some words.\n\n## Stories\n\n- TIDE-1 Scan\n\n## Merge order\n\nMerge after the PRs for `feature/x`\n\nBuilt by Mezkaa. Mezkaa never merges; please test and merge yourself.\n";
        *d.gh.view.lock().unwrap() = Ok(serde_json::json!({ "title": "Scan", "body": old_body }).to_string());
        let q = leaked_queue();
        refresh_on(q, &d, 1, true);
        wait_idle(q);
        let calls = d.calls();
        let view = calls.iter().position(|c| c.contains(&"title,body".to_string())).expect("no gh pr view read");
        assert_eq!(calls[view], delivery::gh_view_body_argv(URL_F, "o/r"));
        let first_edit = calls.iter().position(|c| c[1] == "edit").unwrap();
        assert!(view < first_edit, "the record was recovered before any edit");
        let rec = delivery::load_pr_record(&root, "f").unwrap();
        assert_eq!(rec.title, "Scan");
        assert_eq!(
            rec.body_rest,
            "## Stories\n\n- TIDE-1 Scan\n\nBuilt by Mezkaa. Mezkaa never merges; please test and merge yourself.\n"
        );
        assert_eq!(d.runs().len(), 2, "both the missing and the failed summary ran");
        for slug in ["f", "g"] {
            let s = pr_summary::load(&root, slug).unwrap();
            assert!(matches!(s.outcome, Outcome::Written(_)), "{slug}: {s:?}");
        }
        assert_eq!(d.edits().len(), 2);
        // A second pass finds both written for their heads: nothing runs again.
        refresh_on(q, &d, 1, true);
        wait_idle(q);
        assert_eq!(d.runs().len(), 2);
        assert_eq!(d.calls().iter().filter(|c| c.contains(&"title,body".to_string())).count(), 1, "recovered once");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn refresh_edits_only_when_the_body_changed() {
        let root = repo("changed");
        delivery::save_pr_record(&root, "f", &record(URL_F, "Scan", REST)).unwrap();
        let s = StoredSummary { head: head(&root, "f"), engine: "codex".into(), at_ms: 1, outcome: Outcome::Written(fields()) };
        pr_summary::save(&root, "f", &s).unwrap();
        let mut d = Fake::new(Box::new(|_| panic!("no run expected")));
        d.prs = vec![key(&root, "f")];
        let q = leaked_queue();
        refresh_on(q, &d, 1, false);
        assert_eq!(d.edits().len(), 1, "a body never written is written once");
        refresh_on(q, &d, 1, false);
        assert_eq!(d.edits().len(), 1, "the same body is not written again");
        // A parent PR appears whose ticket this branch carries: the order changes.
        let mut parent = record(URL_G, "List", REST);
        parent.tickets = vec![PrTicket { id: "TIDE-1".into(), title: "Scan".into(), parked: None }];
        delivery::save_pr_record(&root, "g", &parent).unwrap();
        refresh_on(q, &d, 1, false);
        let edits = d.edits();
        assert_eq!(edits.len(), 2, "a changed merge order is written");
        assert!(edits[1].1.contains("Merge after #6."), "{}", edits[1].1);
        assert!(d.runs().is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn diff_is_capped_at_a_line_with_the_note() {
        let line = format!("+{}\n", "x".repeat(99));
        let big = line.repeat(2_500); // 250,000 bytes
        let (cut, was_cut) = cap_diff(&big, DIFF_CAP);
        assert!(was_cut);
        assert!(cut.len() <= DIFF_CAP);
        assert!(big.starts_with(&cut));
        assert!(cut.len() + 1 > DIFF_CAP - line.len(), "cut far below the cap: {}", cut.len());
        assert_eq!(&big[cut.len()..cut.len() + 1], "\n", "cut mid-line");
        assert_eq!(cap_diff("small\n", DIFF_CAP), ("small\n".to_string(), false));
        let rec = record(URL_F, "Scan", REST);
        let p = prompt(&rec, &[], &[], "stat", &cut, true);
        assert!(p.contains(CUT_NOTE));
        assert_eq!(CUT_NOTE, "[diff cut at 200,000 bytes]");
        assert!(!prompt(&rec, &[], &[], "stat", "small", false).contains(CUT_NOTE));
        // A multi-byte character at the cap is never split.
        let wide = "é".repeat(150_000);
        let (cut, was_cut) = cap_diff(&wide, DIFF_CAP);
        assert!(was_cut && cut.len() <= DIFF_CAP && wide.starts_with(&cut));
    }

    #[test]
    fn prompt_fills_every_placeholder() {
        let rec = record(URL_F, "Scan", REST);
        let t = TicketText { id: "TIDE-1".into(), summary: "Scans".into(), why: "Slow".into(), criteria: vec!["runs".into()] };
        let parked = [PrTicket { id: "TIDE-2".into(), title: "Export".into(), parked: Some("x".into()) }];
        let p = prompt(&rec, std::slice::from_ref(&t), &parked, "a.txt | 1 +", "+one", false);
        for ph in ["{name}", "{tickets}", "{not_finished}", "{stat}", "{diff}"] {
            assert!(!p.contains(ph), "{ph} left in the prompt");
        }
        for needle in ["mezkaa-pr-summary", "TIDE-1: Scan", "Summary: Scans", "Why: Slow", "- runs", "- TIDE-2: Export",
                       "a.txt | 1 +", "+one"] {
            assert!(p.contains(needle), "{needle} missing");
        }
        // Text from the inputs is inserted once, never filled again.
        let sneaky = TicketText { summary: "Scans {stat}".into(), ..t };
        let p = prompt(&record(URL_F, "Scan {diff}", REST), &[sneaky], &parked, "STAT", "DIFF", false);
        assert!(p.contains("Scan {diff}") && p.contains("Scans {stat}"), "{p}");
        assert_eq!((p.matches("STAT").count(), p.matches("DIFF").count()), (1, 1));
        let template = include_str!("../prompts/pr_summary.md");
        let mut rest = template;
        let mut seen = vec![];
        while let Some(i) = rest.find('{') {
            let tail = &rest[i + 1..];
            if let Some(j) = tail.find('}') {
                let name = &tail[..j];
                if !name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase() || c == '_') {
                    seen.push(name.to_string());
                }
            }
            rest = tail;
        }
        seen.sort();
        assert_eq!(seen, ["diff", "name", "not_finished", "stat", "tickets"]);
    }

    #[test]
    fn the_prompt_states_the_rules() {
        let p = include_str!("../prompts/pr_summary.md");
        for needle in ["test this pull request and then merge it", "not what the tickets asked", "`not_done`",
                       "1–6 numbered steps", "exactly one fenced block named `mezkaa-pr-summary`", "Do not run or change anything"] {
            assert!(p.contains(needle), "{needle}");
        }
    }

    #[test]
    fn rest_keeps_from_stories_without_the_merge_order() {
        let body = "## What changed\n\n- x\n\n## Merge order\n\nIndependent: can merge on its own.\n\n## Stories\n\n- A\n\n## Merge order\n\nMerge after the PRs for `feature/x`\n\nBuilt by Mezkaa. Mezkaa never merges; please test and merge yourself.\n";
        assert_eq!(rest_of(body), "## Stories\n\n- A\n\nBuilt by Mezkaa. Mezkaa never merges; please test and merge yourself.\n");
        let crlf = "Intro\r\n\r\n## Stories\r\n\r\n- A\r\n\r\n## Linked PRs\r\n\r\n- b\r\n";
        assert_eq!(rest_of(crlf), "## Stories\n\n- A\n\n## Linked PRs\n\n- b\n");
        let mid = "## Stories\n\n- A\n\n## Merge order\n\nafter\n\n## Linked PRs\n\n- b\n";
        assert_eq!(rest_of(mid), "## Stories\n\n- A\n\n## Linked PRs\n\n- b\n");
    }

    #[test]
    fn a_body_with_no_stories_is_kept_whole() {
        assert_eq!(rest_of("Hand-written words.\n\nMore.\n"), "Hand-written words.\n\nMore.\n");
    }

    #[test]
    fn recover_rest_fills_only_what_is_missing_and_survives_a_failed_read() {
        let root = repo("recover");
        delivery::save_pr_record(&root, "f", &record(URL_F, "Local title", "")).unwrap();
        let d = Fake::new(Box::new(|_| Ok(good_reply())));
        assert!(recover_rest(&d, &key(&root, "f")).is_err(), "the view read fails");
        assert_eq!(delivery::load_pr_record(&root, "f").unwrap(), record(URL_F, "Local title", ""));
        *d.gh.view.lock().unwrap() = Ok(serde_json::json!({ "title": "GitHub title", "body": "## Stories\n\n- A\n" }).to_string());
        recover_rest(&d, &key(&root, "f")).unwrap();
        let rec = delivery::load_pr_record(&root, "f").unwrap();
        assert_eq!(rec.title, "Local title");
        assert_eq!(rec.body_rest, "## Stories\n\n- A\n");
        // Complete now: no second read.
        recover_rest(&d, &key(&root, "f")).unwrap();
        assert_eq!(d.calls().len(), 2);
        // An empty body on GitHub saves nothing.
        delivery::save_pr_record(&root, "g", &record(URL_G, "", "")).unwrap();
        *d.gh.view.lock().unwrap() = Ok(r#"{"title":"","body":""}"#.into());
        assert!(recover_rest(&d, &key(&root, "g")).is_err());
        assert_eq!(delivery::load_pr_record(&root, "g").unwrap(), record(URL_G, "", ""));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn diff_base_ref_follows_the_record_base() {
        assert_eq!(diff_base_ref("main"), "refs/remotes/origin/main");
        assert_eq!(diff_base_ref("feature/parent"), "refs/heads/feature/parent");
    }

    /// Ruling R13: the merge order reads against the default base delivery recorded; an older
    /// record without one falls back to `origin/HEAD`'s target, then `origin/main`.
    #[test]
    fn default_ref_uses_the_recorded_default_base() {
        let root = repo("defref");
        g(&root, &["update-ref", "refs/remotes/origin/trunk", "main"]);
        g(&root, &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/trunk"]);
        assert_eq!(default_ref(&root, "develop"), "refs/remotes/origin/develop");
        assert_eq!(default_ref(&root, ""), "refs/remotes/origin/trunk");
        g(&root, &["symbolic-ref", "--delete", "refs/remotes/origin/HEAD"]);
        assert_eq!(default_ref(&root, ""), "refs/remotes/origin/main");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The job's merge order uses the record's default base: a sibling's ticket that is already
    /// in that base is not "carried", so no "merge after" is named for it.
    #[test]
    fn the_job_reads_the_order_against_the_recorded_default_base() {
        let root = repo("jobbase");
        // `release` already holds feature/g's TIDE-3 merge; `main` (origin/HEAD) does not.
        g(&root, &["update-ref", "refs/remotes/origin/release", "refs/heads/feature/g"]);
        g(&root, &["checkout", "-q", "-b", "feature/h", "feature/g"]);
        g(&root, &["commit", "-q", "--allow-empty", "-m", "merge TIDE-9: more"]);
        g(&root, &["checkout", "-q", "main"]);
        let mut sibling = record(URL_G, "List", REST);
        sibling.tickets = vec![PrTicket { id: "TIDE-3".into(), title: "List".into(), parked: None }];
        delivery::save_pr_record(&root, "g", &sibling).unwrap();
        let mut rec = record("https://github.com/o/r/pull/7", "More", REST);
        rec.default_base = "release".into();
        delivery::save_pr_record(&root, "h", &rec).unwrap();
        let d = Fake::new(Box::new(|_| Ok(good_reply())));
        summarize(&d, &key(&root, "h")).unwrap();
        let body = &d.edits()[0].1;
        assert!(body.contains("## Merge order\n\nIndependent: can merge on its own.\n"), "{body}");
        // Against origin/main (an older record), TIDE-3 is carried: merge after #6.
        rec.default_base = String::new();
        delivery::save_pr_record(&root, "h", &rec).unwrap();
        let _ = std::fs::remove_file(pr_summary::store_path(&root, "h"));
        summarize(&d, &key(&root, "h")).unwrap();
        let body = &d.edits()[1].1;
        assert!(body.contains("## Merge order\n\nMerge after #6.\n"), "{body}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Ruling R16: the launch pass fills a missing summary but leaves a stored failure for the
    /// branch's tip alone (it only rewrites the body when it changed); the user's Refresh
    /// retries it.
    #[test]
    fn a_stored_failure_is_retried_only_by_refresh() {
        let root = repo("retryfail");
        delivery::save_pr_record(&root, "f", &record(URL_F, "Scan", REST)).unwrap();
        delivery::save_pr_record(&root, "g", &record(URL_G, "List", REST)).unwrap();
        let failed = StoredSummary { head: head(&root, "f"), engine: "codex".into(), at_ms: 1, outcome: Outcome::Failed("timed out".into()) };
        pr_summary::save(&root, "f", &failed).unwrap();
        let mut d = Fake::new(Box::new(|_| Ok(good_reply())));
        d.prs = vec![key(&root, "f"), key(&root, "g")];
        let q = leaked_queue();
        refresh_on(q, &d, 1, false);
        wait_idle(q);
        assert_eq!(d.runs().len(), 1, "the launch pass runs only the missing summary");
        assert_eq!(pr_summary::load(&root, "f").unwrap(), failed, "the failure stays");
        assert!(matches!(pr_summary::load(&root, "g").unwrap().outcome, Outcome::Written(_)));
        let f_edit = d.edits().into_iter().find(|(u, _)| u == URL_F).expect("f's body is written once");
        assert!(f_edit.1.contains("_Mezkaa could not write a summary for this version: timed out_"), "{}", f_edit.1);
        refresh_on(q, &d, 1, false);
        wait_idle(q);
        assert_eq!(d.runs().len(), 1, "a second launch pass retries nothing");
        refresh_on(q, &d, 1, true);
        wait_idle(q);
        assert_eq!(d.runs().len(), 2, "Refresh retries the failure");
        assert!(matches!(pr_summary::load(&root, "f").unwrap().outcome, Outcome::Written(_)));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// One job at a time app-wide; a key already waiting is not queued twice;
    /// a waiting or running key reads as running.
    #[test]
    fn start_runs_one_job_at_a_time_and_dedupes() {
        let root = repo("queue");
        delivery::save_pr_record(&root, "f", &record(URL_F, "Scan", REST)).unwrap();
        delivery::save_pr_record(&root, "g", &record(URL_G, "List", REST)).unwrap();
        static ACTIVE: AtomicUsize = AtomicUsize::new(0);
        static MAX: AtomicUsize = AtomicUsize::new(0);
        let d: Arc<Fake> = Arc::new(Fake::new(Box::new(|_| {
            let now = ACTIVE.fetch_add(1, Ordering::SeqCst) + 1;
            MAX.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(100));
            ACTIVE.fetch_sub(1, Ordering::SeqCst);
            Ok(good_reply())
        })));
        let q = leaked_queue();
        start_on(q, d.clone(), vec![key(&root, "f"), key(&root, "g"), key(&root, "f")]);
        assert!(q.has(&root, "g"), "a waiting key reads as running");
        start_on(q, d.clone(), vec![key(&root, "g")]);
        wait_idle(q);
        assert_eq!(MAX.load(Ordering::SeqCst), 1, "two summary runs at once");
        assert_eq!(d.runs().len(), 2, "f and g once each");
        assert!(!q.has(&root, "f") && !q.has(&root, "g"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A job that panics is logged; the worker goes on and the queue frees.
    #[test]
    fn a_panicking_job_does_not_stop_the_queue() {
        let root = repo("panic");
        delivery::save_pr_record(&root, "f", &record(URL_F, "Scan", REST)).unwrap();
        delivery::save_pr_record(&root, "g", &record(URL_G, "List", REST)).unwrap();
        let d: Arc<Fake> = Arc::new(Fake::new(Box::new(|p| {
            if p.contains("scan.txt") {
                panic!("boom");
            }
            Ok(good_reply())
        })));
        let q = leaked_queue();
        start_on(q, d.clone(), vec![key(&root, "f"), key(&root, "g")]);
        wait_idle(q);
        assert_eq!(d.runs().len(), 2);
        assert!(matches!(pr_summary::load(&root, "g").unwrap().outcome, Outcome::Written(_)));
        start_on(q, d.clone(), vec![key(&root, "f")]);
        wait_idle(q);
        assert_eq!(d.runs().len(), 3, "the queue still takes work after a panic");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// One drain holds one working-line entry, counts its jobs, and lets it go at the end
    /// (a panicking job included).
    #[test]
    fn a_drain_holds_one_busy_entry_with_its_count() {
        let root = repo("busy");
        delivery::save_pr_record(&root, "f", &record(URL_F, "Scan", REST)).unwrap();
        delivery::save_pr_record(&root, "g", &record(URL_G, "List", REST)).unwrap();
        let d = Fake::new(Box::new(|p| {
            if p.contains("scan.txt") {
                panic!("boom");
            }
            Ok(good_reply())
        }));
        let q = Queue::new();
        assert!(q.push(vec![key(&root, "f"), key(&root, "g")]));
        drain(&q, &d);
        assert_eq!(*d.busy_log.lock().unwrap(), vec!["0/2", "1/2", "end"]);
        // No work, no entry.
        drain(&q, &d);
        assert_eq!(d.busy_log.lock().unwrap().len(), 3);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn production() -> String {
        let src = include_str!("pr_summary_run.rs");
        src.split("#[cfg(test)]\nmod tests").next().unwrap().to_string()
    }

    fn body_of<'a>(src: &'a str, sig: &str) -> &'a str {
        let at = src.find(sig).unwrap_or_else(|| panic!("{sig} not found"));
        &src[at..at + src[at..].find("\n}\n").unwrap()]
    }

    /// Lock rules: no lock is held across the engine run or a `gh` read. The
    /// merge order's reads and the recovery come before `PR_BODY`; the head
    /// is re-read under it, so an older head never overwrites a newer body.
    #[test]
    fn no_lock_is_held_across_the_run_or_a_gh_read() {
        let src = production();
        let w = body_of(&src, "fn write_body(");
        let lock = w.find("pr_body_lock()").expect("write_body takes PR_BODY");
        for read in ["merge_order_for(", "recover_rest("] {
            assert!(w.find(read).unwrap() < lock, "{read} runs under PR_BODY");
        }
        assert!(w[lock..].contains("head_of("), "the head is not re-checked under PR_BODY");
        assert!(!w[lock..].contains("d.run("), "an engine run under PR_BODY");
        for f in ["pub fn summarize(", "fn ask("] {
            let b = body_of(&src, f);
            assert!(!b.contains("pr_body_lock") && !b.contains(".state()"), "{f} takes a lock");
        }
        assert_eq!(src.matches("pr_body_lock()").count(), 2, "PR_BODY: the body write and the recovery's save only");
        assert!(!src.contains("PR_BODY.lock()"), "PR_BODY is taken only through delivery::pr_body_lock");
    }

    /// GitHub: only `gh pr view` reads and `gh pr edit` with a body file.
    #[test]
    fn the_job_writes_github_only_through_gh_pr_edit() {
        let src = production();
        for argv in ["gh_create_argv", "gh_ready_argv", "feedback_gh", "Command::new"] {
            assert!(!src.contains(argv), "{argv} in the summary job");
        }
        assert_eq!(src.matches("gh_edit_argv(").count(), 1);
    }
}
