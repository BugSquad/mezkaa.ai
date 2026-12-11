//! The persisted session timeline and the crash reconcile.
//!
//! Everything a session does is written down, one JSON object per line, in
//! `<root>/.mezkaa/timeline/<session_id>.jsonl` (the group's first component
//! root, which also owns the budgets). The UI replays the latest file on load.
//! A write failure is swallowed and counted, never fatal: the timeline must
//! never stop or slow the session loop.
//!
//! `reconcile_group` is the other half of "nothing silently dead": after a
//! crash it WIP-commits any dirty Mezkaa story worktree to its own branch
//! (never deleting a branch or force-removing a worktree) and prunes stale
//! worktree admin entries. It leaves story statuses alone: an `in_progress`
//! story stays `in_progress` and is picked up by ▶ or the crash auto-resume.
//!
//! A parked notice also stores what the park offers (`answers::Offer`) and the
//! answer given to it; `mark_answered` and `latest_parked` read and set those.
//!
//! Outside a run, a check of a PR's comments writes a "New comments" notice
//! (`notify_pr_comments`) and one line on the project's newest session
//! (`append_latest`), never a session of its own; so do a feedback round's
//! Send, its summary and its drop. Those lines (`FROM_OUTSIDE`) never give a run its
//! start or last time. A "PR updated" notice names the feedback round the
//! update carried (`PrReady.round`).
//!
//! A roadmap generation writes three notices of its own under the project's
//! first component (`notify_roadmap_understanding`, `notify_roadmap_ready`,
//! `notify_roadmap_stopped`), and a ticket writing one more
//! (`notify_roadmap_tickets`; its stop is a `roadmap_stopped`), with no story
//! and no options; none of them is a source of "needs you".

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TimelineEvent {
    pub ts_ms: u64,
    pub kind: String,
    pub story: Option<String>,
    pub engine: Option<String>,
    pub detail: serde_json::Value,
}

impl TimelineEvent {
    /// An event stamped now.
    pub fn now(kind: &str, story: Option<String>, engine: Option<String>, detail: serde_json::Value) -> Self {
        TimelineEvent { ts_ms: unix_ms(), kind: kind.into(), story, engine, detail }
    }

    /// A Judge event, carried whole as `detail`.
    pub fn from_judge(ev: &crate::orchestrator::JudgeEvent) -> Self {
        Self::now(&ev.kind, ev.story.clone(), ev.engine.clone(), serde_json::to_value(ev).unwrap_or_default())
    }

    /// A Start step: kind `start_step`, `ts_ms` = `since_s * 1000`, no story, no engine,
    /// detail `{"label": name, "secs": secs}`.
    pub fn start_step(name: &str, since_s: u64, secs: u64) -> Self {
        TimelineEvent {
            ts_ms: since_s * 1000,
            kind: "start_step".into(),
            story: None,
            engine: None,
            detail: serde_json::json!({"label": name, "secs": secs}),
        }
    }

    /// A run's agent event as `agent_<kind>`, or `None` for a `log` line.
    pub fn from_agent(ev: &crate::runtime::AgentEvent) -> Option<Self> {
        if ev.kind == "log" {
            return None;
        }
        Some(Self::now(
            &format!("agent_{}", ev.kind),
            Some(ev.story_id.clone()),
            Some(ev.engine.clone()),
            serde_json::to_value(ev).unwrap_or_default(),
        ))
    }
}

fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub struct Timeline {
    file: Mutex<std::fs::File>,
    errors: AtomicU64,
}

pub fn timeline_dir(root: &Path) -> PathBuf {
    root.join(".mezkaa").join("timeline")
}

impl Timeline {
    /// Open (append) `<root>/.mezkaa/timeline/<session_id>.jsonl`, keeping the
    /// directory out of the user's commits.
    pub fn open(root: &Path, session_id: &str) -> Result<Timeline, String> {
        let dir = timeline_dir(root);
        std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        crate::git::exclude_locally(root, ".mezkaa/timeline/");
        let path = dir.join(format!("{session_id}.jsonl"));
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
        Ok(Timeline { file: Mutex::new(file), errors: AtomicU64::new(0) })
    }

    /// Write one line and flush. Failures are counted, never returned.
    pub fn append(&self, ev: &TimelineEvent) {
        let ok = (|| {
            let mut line = serde_json::to_string(ev).ok()?;
            line.push('\n');
            let mut f = self.file.lock().unwrap_or_else(|p| p.into_inner());
            f.write_all(line.as_bytes()).ok()?;
            f.flush().ok()
        })();
        if ok.is_none() {
            self.errors.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// How many appends failed.
    #[allow(dead_code)]
    pub fn write_errors(&self) -> u64 {
        self.errors.load(Ordering::Relaxed)
    }
}

/// Session ids under `root`, newest first (ids sort chronologically).
pub fn sessions(root: &Path) -> Vec<String> {
    let mut ids: Vec<String> = std::fs::read_dir(timeline_dir(root))
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| e.file_name().to_str().and_then(|n| n.strip_suffix(".jsonl")).map(String::from))
                .collect()
        })
        .unwrap_or_default();
    ids.sort_by(|a, b| b.cmp(a));
    ids
}

/// Append `ev` to the newest session of `root` (a run's own file, from outside
/// the run: one line, appended). Nothing when there is no session; false when
/// nothing was written.
pub fn append_latest(root: &Path, ev: &TimelineEvent) -> bool {
    let Some(id) = sessions(root).into_iter().next() else { return false };
    let Ok(mut line) = serde_json::to_string(ev) else { return false };
    line.push('\n');
    // One `write_all` of one line to a file opened for appending (never
    // created here): a run writing the same file keeps whole lines.
    let path = timeline_dir(root).join(format!("{id}.jsonl"));
    match std::fs::OpenOptions::new().append(true).open(&path) {
        Ok(mut f) => f.write_all(line.as_bytes()).and_then(|_| f.flush()).is_ok(),
        Err(_) => false,
    }
}

/// Every well-formed event of a session, in order; malformed lines are skipped.
pub fn read(root: &Path, session_id: &str) -> Vec<TimelineEvent> {
    // The id names a file inside the timeline dir and nothing else.
    if session_id.is_empty() || session_id.contains(['/', '\\']) || session_id.contains("..") {
        return Vec::new();
    }
    let Ok(text) = std::fs::read_to_string(timeline_dir(root).join(format!("{session_id}.jsonl"))) else {
        return Vec::new();
    };
    text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

/// `YYYYMMDD-HHMMSS` of the current local time.
pub fn new_session_id() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    session_id_at(now)
}

#[cfg(unix)]
fn session_id_at(unix: u64) -> String {
    let t = libc::time_t::try_from(unix).unwrap_or(0);
    // SAFETY: `localtime_r` writes only into `tm`, a zeroed plain-data struct we
    // own; it reads `t` by pointer and keeps neither pointer.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return utc_session_id(unix);
    }
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec
    )
}

#[cfg(not(unix))]
fn session_id_at(unix: u64) -> String {
    utc_session_id(unix)
}

/// UTC fallback (civil-from-days).
fn utc_session_id(unix: u64) -> String {
    let days = (unix / 86_400) as i64;
    let secs = unix % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}{m:02}{d:02}-{:02}{:02}{:02}", secs / 3600, secs % 3600 / 60, secs % 60)
}

/// One Mezkaa story worktree of the repo at `root`: `(path, canonical path,
/// branch, run_id)`. A story worktree sits under `<root>/.mezkaa/wt/<run_id>`
/// (a single-component run) or under the project root's run dir,
/// `<root>/../.mezkaa/wt/<run_id>/<component>` (`git::run_dir_worktrees`, a
/// multi-component run). Paths are compared canonically; `feature-*` dirs are
/// feature worktrees, never a story's. `run_id` is the first path part under
/// whichever prefix matched.
fn story_worktrees(root: &Path) -> Vec<(PathBuf, PathBuf, String, String)> {
    let Ok(out) = crate::git::run_git(root, &["worktree".into(), "list".into(), "--porcelain".into()]) else {
        return Vec::new();
    };
    let root_c = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let wt_roots: Vec<PathBuf> = std::iter::once(root_c.as_path())
        .chain(root_c.parent())
        .map(|r| r.join(".mezkaa").join("wt"))
        .collect();
    let mut found = Vec::new();
    let (mut path, mut branch): (Option<PathBuf>, Option<String>) = (None, None);
    let mut flush = |path: &mut Option<PathBuf>, branch: &mut Option<String>| {
        if let (Some(p), Some(b)) = (path.take(), branch.take()) {
            let pc = p.canonicalize().unwrap_or_else(|_| p.clone());
            let run_id = wt_roots
                .iter()
                .find_map(|w| pc.strip_prefix(w).ok())
                .and_then(|rel| rel.components().next())
                .map(|c| c.as_os_str().to_string_lossy().to_string());
            // Feature worktrees (`feature-*`) are not story worktrees.
            if let Some(run_id) = run_id.filter(|r| !r.starts_with("feature-")) {
                found.push((p, pc, b, run_id));
            }
        }
        *path = None;
        *branch = None;
    };
    for line in out.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            flush(&mut path, &mut branch);
            path = Some(PathBuf::from(p));
        } else if let Some(b) = line.strip_prefix("branch refs/heads/") {
            branch = Some(b.to_string());
        }
    }
    flush(&mut path, &mut branch);
    found
}

/// After a crash or restart (caller guarantees no session is running):
/// 1. WIP-commit every dirty Mezkaa story worktree to its own branch, leaving
///    in place (and reporting) any whose commit fails;
/// 2. prune stale worktree admin entries (`git worktree prune`).
///
/// Story statuses are left alone: an `in_progress` story stays `in_progress`,
/// and ▶ or the crash auto-resume picks it up. Returns one line per change.
/// Never deletes a branch or force-removes a tree.
pub fn reconcile_group(component_paths: &[String]) -> Vec<String> {
    use crate::git::{GitOps, RealGit};
    let mut lines = Vec::new();
    // Each worktree is handled once, even when two component roots list it.
    let mut seen: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    for p in component_paths {
        let root = Path::new(p);
        for (wt, canonical, branch, run_id) in story_worktrees(root) {
            if !seen.insert(canonical) || !RealGit.has_uncommitted_changes(&wt) {
                continue;
            }
            let story = branch.strip_prefix("agent/").unwrap_or(&branch).to_string();
            match RealGit.commit_all(&wt, &format!("WIP({run_id}) unfinished: {story}")) {
                Ok(n) => lines.push(format!("saved unfinished work of {story}: {n} file(s) committed to {branch}")),
                Err(e) => lines.push(format!(
                    "could not save unfinished work of {story} ({e}); worktree left in place: {}",
                    wt.display()
                )),
            }
        }
        let _ = crate::git::prune_worktrees(root);
    }
    lines
}

// ---- parking notifications -------------------------------------------------

/// One thing a human must look at: a parked story, or every engine needing a
/// login. Stored beside the timeline in `<root>/.mezkaa/notifications.jsonl`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Notification {
    pub id: String,
    pub ts_ms: u64,
    /// The story id; empty for a notification about the session.
    pub story: String,
    pub title: String,
    pub reason: String,
    pub tried: Vec<String>,
    pub options: Vec<String>,
    pub read: bool,
    /// The incident report's path (`incident.rs`), when one was written.
    #[serde(default)]
    pub report: Option<String>,
    /// What kind of notice this is (`notice_kind`); empty on lines written before kinds existed.
    #[serde(default)]
    pub kind: String,
    /// The feature a PR notice is about.
    #[serde(default)]
    pub feature: Option<String>,
    /// The PR's link, on `pr_ready`.
    #[serde(default)]
    pub url: Option<String>,
    /// The run (session id) a `run_stopped` or `run_finished` notice belongs to.
    #[serde(default)]
    pub session: Option<String>,
    /// The path "Allow once" would allow, on a `parked` notice.
    #[serde(default)]
    pub allow_path: Option<String>,
    /// The engines "Use ... instead" offers, at most 2.
    #[serde(default)]
    pub engines: Vec<String>,
    /// Tickets to answer first; non-empty = no answers.
    #[serde(default)]
    pub waits_for: Vec<String>,
    /// The answer given to this notice, once there is one.
    #[serde(default)]
    pub answered: Option<crate::answers::Answered>,
    /// On `run_stopped`: the tickets of the run's board that had not reached
    /// review when it stopped (`answer_run::unfinished`), the selection of its
    /// "Start again". Empty on lines written before it existed.
    #[serde(default)]
    pub unfinished: Vec<String>,
}

const NOTIFICATIONS_FILE: &str = ".mezkaa/notifications.jsonl";

/// Serialises appends and the read-modify-write of `mark_read` (several park
/// events and the UI can race).
static NOTIFY_LOCK: Mutex<()> = Mutex::new(());
static NOTIFY_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) fn notifications_path(root: &Path) -> PathBuf {
    root.join(NOTIFICATIONS_FILE)
}

/// The lock every write of `notifications.jsonl` and `dismissed.json` holds, for the
/// one-time key rename's rewrite of both (`rekey.rs`).
pub(crate) fn notices_guard() -> std::sync::MutexGuard<'static, ()> {
    NOTIFY_LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

/// Split a park reason into `(head, why, tried)`: the Orchestrator's
/// `". Why: "` (`with_why`) and the attempt history `". Attempts: "`
/// (`with_attempts`), each optional. `why` is `""` when absent.
pub fn split_attempts(reason: &str) -> (String, String, Vec<String>) {
    let (rest, tried) = match reason.split_once(". Attempts: ") {
        Some((head, tail)) => (head, tail.split("; ").map(String::from).collect()),
        None => (reason, Vec::new()),
    };
    match rest.split_once(". Why: ") {
        Some((head, why)) => (head.to_string(), why.to_string(), tried),
        None => (rest.to_string(), String::new(), tried),
    }
}

/// A park reason without its `Why:` and `Attempts:` parts.
pub fn park_head(reason: &str) -> String {
    split_attempts(reason).0
}

/// The fixed options for a park reason (given without its attempts tail).
pub fn options_for(reason: &str) -> Vec<String> {
    // Classified by the reason's leading words only: a review finding's text can
    // mention anything ("no rate limit on login").
    let r = reason.trim_start().to_lowercase();
    let starts = |ps: &[&str]| ps.iter().any(|p| r.starts_with(p));
    let opts: &[&str] = if starts(&["permission denied", "blocked by hook"]) {
        &["Change the story so it doesn't need that action", "Run that step yourself, then set the story back to Ready"]
    } else if starts(&["story time limit", "story spend limit", "budget"]) {
        &["Raise the time per story under Limits in Settings, then set the story back to Ready"]
    } else if starts(&["recurring review finding", "review/checks", "checks still failing"]) {
        &["See what is still failing above, then edit the story or fix the check", "Set the story back to Ready to try again"]
    } else if starts(&["needs the owner"]) {
        &["Make the change the ruling asks for", "Set the story back to Ready to try again"]
    } else {
        &["Set the story back to Ready to retry", "Exclude it"]
    };
    opts.iter().map(|s| s.to_string()).collect()
}

/// The extra fields a notice may carry besides its text.
#[derive(Default)]
struct Extra {
    feature: Option<String>,
    url: Option<String>,
    session: Option<String>,
    offer: crate::answers::Offer,
    unfinished: Vec<String>,
}

#[allow(clippy::too_many_arguments)]
fn push_notification(
    root: &Path,
    kind: &str,
    extra: Extra,
    story: &str,
    title: &str,
    reason: &str,
    tried: &[String],
    options: Vec<String>,
    report: Option<String>,
) -> Notification {
    let ts_ms = unix_ms();
    let n = Notification {
        id: format!("{ts_ms}-{}", NOTIFY_SEQ.fetch_add(1, Ordering::Relaxed)),
        ts_ms,
        story: story.into(),
        title: title.into(),
        reason: reason.into(),
        tried: tried.to_vec(),
        options,
        read: false,
        report,
        kind: kind.into(),
        feature: extra.feature,
        url: extra.url,
        session: extra.session,
        allow_path: extra.offer.allow_path,
        engines: extra.offer.engines,
        waits_for: extra.offer.waits_for,
        answered: None,
        unfinished: extra.unfinished,
    };
    // A failed write must never disturb the session loop: the notification is
    // still returned (and sent to the OS) by the caller.
    let _ = (|| -> Option<()> {
        let _g = NOTIFY_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        std::fs::create_dir_all(root.join(".mezkaa")).ok()?;
        crate::git::exclude_locally(root, NOTIFICATIONS_FILE);
        crate::git::exclude_locally(root, &format!("{NOTIFICATIONS_FILE}.tmp"));
        let mut line = serde_json::to_string(&n).ok()?;
        line.push('\n');
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(notifications_path(root)).ok()?;
        f.write_all(line.as_bytes()).ok()
    })();
    n
}

/// Record that `story` parked: why, what was tried, and what the user can do.
pub fn notify_parked(
    root: &Path,
    story: &str,
    title: &str,
    reason: &str,
    tried: &[String],
    report: Option<String>,
    offer: &crate::answers::Offer,
) -> Notification {
    let extra = Extra { offer: offer.clone(), ..Extra::default() };
    push_notification(root, "parked", extra, story, title, reason, tried, options_for(reason), report)
}

/// Record that the session itself stopped for a real reason (no story);
/// `report` is the run incident's path, `unfinished` the tickets its "Start
/// again" starts (`answer_run::unfinished`).
pub fn notify_run_stopped(
    root: &Path,
    title: &str,
    reason: &str,
    options: Vec<String>,
    report: Option<String>,
    session: &str,
    unfinished: Vec<String>,
) -> Notification {
    let extra = Extra { session: Some(session.to_string()), unfinished, ..Extra::default() };
    push_notification(root, "run_stopped", extra, "", title, reason, &[], options, report)
}

/// Record that a feature's PR did not open, or (`existed`) was not updated
/// (no story: the feature's stories stay in review); `report` is its
/// incident's path.
pub fn notify_pr_failed(root: &Path, feature: &str, reason: &str, options: Vec<String>, report: Option<String>, existed: bool) -> Notification {
    let extra = Extra { feature: Some(feature.to_string()), ..Extra::default() };
    let title = format!("The PR for {feature} {}", crate::incident::pr_failed_words(existed));
    push_notification(root, "pr_failed", extra, "", &title, reason, &[], options, report)
}

/// Record that every enabled engine is paused for login (no story).
pub fn notify_all_auth_paused(root: &Path, engines: &[String]) -> Notification {
    push_notification(
        root,
        "engines_login",
        Extra::default(),
        "",
        "Every engine needs a login",
        &format!("Every enabled engine is paused for login ({}); nothing can run until one is logged in", engines.join(", ")),
        &[],
        vec!["Log in to an engine, then re-run its auth check in Settings".to_string()],
        None,
    )
}

/// Record that the base is already red in some components (one per session,
/// however many): `lines` are their run-log lines (`baseline::red_base_line`).
pub fn notify_red_base(root: &Path, lines: &[String]) -> Notification {
    push_notification(
        root,
        "red_base",
        Extra::default(),
        "",
        "The base is already red",
        &lines.join("\n"),
        &[],
        vec!["Fix it on the base branch yourself; Mezkaa only reports it".to_string()],
        None,
    )
}

/// Record that `component`'s checks can't run on this machine (no story: the
/// whole component is held); `reason` says what to fix.
pub fn notify_machine_paused(root: &Path, component: &str, reason: &str) -> Notification {
    push_notification(
        root,
        "machine_paused",
        Extra::default(),
        "",
        &format!("{component} can't run its checks"),
        reason,
        &[],
        vec!["Fix the machine, then press ▶".to_string()],
        None,
    )
}

/// What a "New comments" notice is built from: the feature, the link of its
/// first PR that gained a point, the title and the lines (`feedback::notice_title`
/// and `notice_lines`).
pub struct PrComments<'a> {
    pub feature: &'a str,
    pub url: &'a str,
    pub title: &'a str,
    pub lines: &'a [String],
}

/// Record that a check found new GitHub comments on a feature's PR (no story,
/// no options): the lines, joined by line breaks, are its reason.
pub fn notify_pr_comments(root: &Path, c: &PrComments) -> Notification {
    let extra = Extra { feature: Some(c.feature.to_string()), url: Some(c.url.to_string()), ..Extra::default() };
    push_notification(root, "pr_comments", extra, "", c.title, &c.lines.join("\n"), &[], Vec::new(), None)
}

/// Record that a roadmap generation reached its first stop: the user reads what Mezkaa
/// understood (no story, no options).
pub fn notify_roadmap_understanding(root: &Path) -> Notification {
    push_notification(
        root,
        "roadmap_understanding",
        Extra::default(),
        "",
        "Roadmap: check what Mezkaa understood",
        "Mezkaa studied the project. Read what it understood and correct it; the features come after.",
        &[],
        Vec::new(),
        None,
    )
}

/// Record that a roadmap generation reached its second stop with `features` new features.
pub fn notify_roadmap_ready(root: &Path, features: usize) -> Notification {
    let title = match features {
        0 => "Roadmap ready: no new features".to_string(),
        1 => "Roadmap ready: 1 feature".to_string(),
        n => format!("Roadmap ready: {n} features"),
    };
    push_notification(root, "roadmap_ready", Extra::default(), "", &title, "Keep, drop or edit them on the Roadmap screen.", &[], Vec::new(), None)
}

/// Record that a ticket writing finished with drafts for `features` features.
pub fn notify_roadmap_tickets(root: &Path, features: usize) -> Notification {
    let title = match features {
        1 => "Tickets written for 1 feature".to_string(),
        n => format!("Tickets written for {n} features"),
    };
    push_notification(
        root,
        "roadmap_tickets",
        Extra::default(),
        "",
        &title,
        "Read them, edit them and approve them on the Roadmap screen.",
        &[],
        Vec::new(),
        None,
    )
}

/// The most characters of a stop's reason in a "Roadmap stopped" title.
const ROADMAP_STOP_TITLE_MAX: usize = 80;

/// Record that a roadmap generation stopped for a reason other than the user's Stop: the
/// title carries the reason cut to 80 characters, the notice's reason the full one.
pub fn notify_roadmap_stopped(root: &Path, reason: &str) -> Notification {
    let cut: String = reason.chars().take(ROADMAP_STOP_TITLE_MAX).collect();
    let title = format!("Roadmap stopped: {}", cut.trim_end());
    push_notification(root, "roadmap_stopped", Extra::default(), "", &title, reason, &[], Vec::new(), None)
}

/// Records that a project's ticket keys wait for its running tickets (project keys spec §4.1):
/// `text` is the whole notice. Not again while an unread one says the same.
pub fn notify_keys_waiting(root: &Path, text: &str) -> Option<Notification> {
    notify_once(root, text)
}

/// Records that a project's ticket keys could not be switched (project keys spec §4.4): `text`
/// is the whole notice, with the reason. Not again while an unread one says the same.
pub fn notify_keys_failed(root: &Path, text: &str) -> Option<Notification> {
    notify_once(root, text)
}

/// A news notice whose title is `text`, unless an unread one has that title.
fn notify_once(root: &Path, text: &str) -> Option<Notification> {
    if list_notifications(root).iter().any(|n| !n.read && n.title == text) {
        return None;
    }
    Some(push_notification(root, "news", Extra::default(), "", text, "", &[], Vec::new(), None))
}

/// The kinds a stored notice can have.
const NOTICE_KINDS: [&str; 14] = [
    "parked",
    "run_stopped",
    "pr_failed",
    "pr_ready",
    "pr_comments",
    "run_finished",
    "engines_login",
    "machine_paused",
    "red_base",
    "roadmap_understanding",
    "roadmap_ready",
    "roadmap_tickets",
    "roadmap_stopped",
    "news",
];

/// What kind of notice `n` is: its stored kind when known, else read from its
/// story and title (lines written before kinds existed).
pub fn notice_kind(n: &Notification) -> &'static str {
    if let Some(k) = NOTICE_KINDS.iter().find(|k| **k == n.kind) {
        return k;
    }
    let t = n.title.as_str();
    if !n.story.is_empty() {
        "parked"
    } else if t.starts_with("The PR for ") {
        "pr_failed"
    } else if t.starts_with("Mezkaa stopped") {
        "run_stopped"
    } else if t == "Every engine needs a login" {
        "engines_login"
    } else if t.ends_with(" can't run its checks") {
        "machine_paused"
    } else if t == "The base is already red" {
        "red_base"
    } else {
        "news"
    }
}

/// The feature a notice is about: the stored one, else a PR failure's name
/// read from its title.
pub fn notice_feature(n: &Notification) -> Option<String> {
    if n.feature.is_some() {
        return n.feature.clone();
    }
    if notice_kind(n) != "pr_failed" {
        return None;
    }
    let rest = n.title.strip_prefix("The PR for ")?;
    // Either wording a failed delivery's title can have (`incident::pr_failed_words`).
    [false, true].iter().find_map(|existed| {
        let tail = format!(" {}", crate::incident::pr_failed_words(*existed));
        rest.strip_suffix(tail.as_str()).or_else(|| rest.split_once(tail.as_str()).map(|(a, _)| a)).map(String::from)
    })
}

/// What a "PR ready" notice is built from.
pub struct PrReady<'a> {
    pub feature: &'a str,
    pub component: &'a str,
    pub url: &'a str,
    pub updated: bool,
    pub incomplete: bool,
    /// The ids of the parked tickets.
    pub parked: &'a [String],
    /// The feature's feedback round this update carried (its ticket is
    /// among the PR's tickets), if any.
    pub round: Option<u32>,
}

/// Record that a feature's PR was opened (or updated) and is ready to test.
pub fn notify_pr_ready(root: &Path, pr: &PrReady) -> Notification {
    let title = format!("{}: {}", if pr.updated { "PR updated" } else { "PR ready" }, pr.feature);
    let mut reason = if pr.incomplete {
        format!("{} \u{b7} Incomplete: {} parked", pr.component, pr.parked.join(", "))
    } else {
        pr.component.to_string()
    };
    if let Some(n) = pr.round {
        reason.push_str(&format!(" \u{b7} feedback round {n}"));
    }
    let extra = Extra { feature: Some(pr.feature.to_string()), url: Some(pr.url.to_string()), session: None, offer: Default::default(), unfinished: vec![] };
    push_notification(root, "pr_ready", extra, "", &title, &reason, &[], vec!["Test it, then merge the PR on GitHub".to_string()], None)
}

/// What a run produced, counted from its events.
#[derive(Debug, PartialEq, Eq)]
pub struct RunCounts {
    pub ready: usize,
    pub parked: usize,
    pub prs_opened: usize,
    pub prs_updated: usize,
}

/// Distinct tickets that reached `ready_for_test`, distinct tickets parked and
/// distinct PR links opened or updated in `events`. A `pr_opened` marked
/// `unchanged` (delivery changed nothing) counts as neither.
pub fn run_counts(events: &[TimelineEvent]) -> RunCounts {
    use std::collections::HashSet;
    let stories = |kind: &str| -> usize {
        events.iter().filter(|e| e.kind == kind).filter_map(|e| e.story.as_deref()).collect::<HashSet<_>>().len()
    };
    // A link is opened when any of its `pr_opened` events has a `verdict`
    // (the `JudgeEvent`, carried whole as `detail`) other than "updated".
    let mut links: std::collections::HashMap<&str, bool> = std::collections::HashMap::new();
    let unchanged = |e: &TimelineEvent| e.detail.get("unchanged").and_then(|v| v.as_bool()) == Some(true);
    for e in events.iter().filter(|e| e.kind == "pr_opened" && !unchanged(e)) {
        let Some(url) = e.detail.get("url").and_then(|u| u.as_str()) else { continue };
        let opened = e.detail.get("verdict").and_then(|v| v.as_str()) != Some("updated");
        *links.entry(url).or_insert(false) |= opened;
    }
    let prs_opened = links.values().filter(|o| **o).count();
    RunCounts { ready: stories("ready_for_test"), parked: stories("parked"), prs_opened, prs_updated: links.len() - prs_opened }
}

/// Record that a run ended cleanly; `summary` is the run summary's path.
pub fn notify_run_finished(root: &Path, session: &str, c: &RunCounts, summary: Option<String>) -> Notification {
    let prs = |n: usize, verb: &str| format!("{n} {} {verb}", if n == 1 { "PR" } else { "PRs" });
    let mut reason = format!(
        "{} {} ready for test \u{b7} {} parked",
        c.ready,
        if c.ready == 1 { "ticket" } else { "tickets" },
        c.parked,
    );
    if c.prs_opened > 0 || c.prs_updated == 0 {
        reason.push_str(&format!(" \u{b7} {}", prs(c.prs_opened, "opened")));
    }
    if c.prs_updated > 0 {
        reason.push_str(&format!(" \u{b7} {}", prs(c.prs_updated, "updated")));
    }
    let extra = Extra { session: Some(session.to_string()), ..Extra::default() };
    push_notification(root, "run_finished", extra, "", "Run finished", &reason, &[], Vec::new(), summary)
}

/// A run ended cleanly when its queue drained and no incident was written.
pub fn finished_cleanly(reason: &str, incident_written: bool) -> bool {
    reason == "drained" && !incident_written
}

/// One run in the list: its id, when it started and last did something, how
/// it ended and how many events it has.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct RunInfo {
    pub id: String,
    pub started_ms: Option<u64>,
    pub last_ms: Option<u64>,
    pub end: Option<String>,
    pub events: usize,
}

/// The kinds written into a run's file from outside the run (`append_latest`),
/// possibly long after the run ended.
pub const FROM_OUTSIDE: [&str; 4] = ["comments_found", "feedback_sent", "feedback_posted", "feedback_dropped"];

/// A run's summary line. `start_step` events carry seconds since the start,
/// not a clock time, so they never give a time; nor does an event appended
/// from outside the run (`FROM_OUTSIDE`), so a run keeps its own end time.
pub fn run_info(id: &str, events: &[TimelineEvent]) -> RunInfo {
    let gives_time = |e: &&TimelineEvent| e.kind != "start_step" && !FROM_OUTSIDE.contains(&e.kind.as_str());
    let timed = || events.iter().filter(gives_time);
    let started_ms = events
        .iter()
        .find(|e| e.kind == "started")
        .or_else(|| timed().next())
        .map(|e| e.ts_ms);
    let last_ms = timed().next_back().map(|e| e.ts_ms);
    let end = events
        .iter()
        .rev()
        .find(|e| e.kind == "session_end")
        .and_then(|e| e.detail.get("reason").and_then(|r| r.as_str()).map(String::from));
    RunInfo { id: id.into(), started_ms, last_ms, end, events: events.len() }
}

/// The newest `limit` runs of `root`, newest first.
pub fn runs(root: &Path, limit: usize) -> Vec<RunInfo> {
    sessions(root).into_iter().take(limit).map(|id| run_info(&id, &read(root, &id))).collect()
}

/// Every stored notification, oldest first; malformed lines are skipped.
pub fn list_notifications(root: &Path) -> Vec<Notification> {
    let _g = NOTIFY_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let Ok(text) = std::fs::read_to_string(notifications_path(root)) else { return Vec::new() };
    text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

/// `all` without the notices whose story is not in `story_ids`. A notice about
/// the session (empty story) is kept.
pub fn notices_for_stories(all: Vec<Notification>, story_ids: &[String]) -> Vec<Notification> {
    all.into_iter().filter(|n| n.story.is_empty() || story_ids.contains(&n.story)).collect()
}

/// The latest stored `parked` notice of `story`, if any.
pub fn latest_parked(root: &Path, story: &str) -> Option<Notification> {
    list_notifications(root).into_iter().rev().find(|n| n.story == story && notice_kind(n) == "parked")
}

/// Sets `answered` on the stored notice `id` if it has none. true = this call set it.
pub fn mark_answered(root: &Path, id: &str, a: &crate::answers::Answered) -> bool {
    let _g = NOTIFY_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let path = notifications_path(root);
    let Ok(text) = std::fs::read_to_string(&path) else { return false };
    let mut out = String::new();
    let mut set = false;
    for line in text.lines() {
        match serde_json::from_str::<Notification>(line) {
            Ok(mut n) => {
                if !set && n.id == id && n.answered.is_none() {
                    n.answered = Some(a.clone());
                    set = true;
                }
                out.push_str(&serde_json::to_string(&n).unwrap_or_else(|_| line.to_string()));
            }
            Err(_) => out.push_str(line),
        }
        out.push('\n');
    }
    if !set {
        return false;
    }
    let tmp = path.with_extension("jsonl.tmp");
    if std::fs::write(&tmp, out).is_ok() && std::fs::rename(&tmp, &path).is_ok() {
        return true;
    }
    let _ = std::fs::remove_file(&tmp);
    false
}

/// Takes the `answered` mark off notice `id` again (a "Start again" whose Start
/// was refused). true = this call wrote.
pub fn clear_answered(root: &Path, id: &str) -> bool {
    let _g = NOTIFY_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let path = notifications_path(root);
    let Ok(text) = std::fs::read_to_string(&path) else { return false };
    let mut out = String::new();
    let mut cleared = false;
    for line in text.lines() {
        match serde_json::from_str::<Notification>(line) {
            Ok(mut n) => {
                if !cleared && n.id == id && n.answered.is_some() {
                    n.answered = None;
                    cleared = true;
                }
                out.push_str(&serde_json::to_string(&n).unwrap_or_else(|_| line.to_string()));
            }
            Err(_) => out.push_str(line),
        }
        out.push('\n');
    }
    if !cleared {
        return false;
    }
    let tmp = path.with_extension("jsonl.tmp");
    if std::fs::write(&tmp, out).is_ok() && std::fs::rename(&tmp, &path).is_ok() {
        return true;
    }
    let _ = std::fs::remove_file(&tmp);
    false
}

/// Mark the notifications with these ids read. Unknown ids are ignored.
pub fn mark_read(root: &Path, ids: &[String]) {
    let _g = NOTIFY_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let path = notifications_path(root);
    let Ok(text) = std::fs::read_to_string(&path) else { return };
    let mut out = String::new();
    for line in text.lines() {
        match serde_json::from_str::<Notification>(line) {
            Ok(mut n) => {
                if ids.contains(&n.id) {
                    n.read = true;
                }
                out.push_str(&serde_json::to_string(&n).unwrap_or_else(|_| line.to_string()));
            }
            Err(_) => out.push_str(line),
        }
        out.push('\n');
    }
    // Write beside the original and rename over it: a kill mid-write must not
    // lose the history.
    let tmp = path.with_extension("jsonl.tmp");
    if std::fs::write(&tmp, out).is_ok() && std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

const DISMISSED_FILE: &str = ".mezkaa/dismissed.json";
const DISMISSED_CAP: usize = 500;

pub fn dismissed_path(root: &Path) -> PathBuf {
    root.join(DISMISSED_FILE)
}

/// The dismissed Needs-you keys of a component, oldest first. A missing or
/// unreadable file reads as empty; a read never writes.
pub fn dismissed(root: &Path) -> Vec<String> {
    std::fs::read_to_string(dismissed_path(root)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// Add keys to the dismissed list (no duplicates, newest last, the oldest
/// dropped past 500). Written beside the file and renamed over it.
pub fn dismiss(root: &Path, keys: &[String]) {
    let _g = NOTIFY_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut all = dismissed(root);
    for k in keys {
        if !all.contains(k) {
            all.push(k.clone());
        }
    }
    if all.len() > DISMISSED_CAP {
        all.drain(..all.len() - DISMISSED_CAP);
    }
    let path = dismissed_path(root);
    let Ok(text) = serde_json::to_string(&all) else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, text).is_ok() && std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// Watches the session's engine pause/resume events and says, once per
/// transition, when every enabled engine is paused for auth.
pub struct AuthWatch {
    engines: Vec<String>,
    down: std::collections::HashSet<String>,
    announced: bool,
}

impl AuthWatch {
    pub fn new(engines: &[String]) -> Self {
        AuthWatch { engines: engines.to_vec(), down: Default::default(), announced: false }
    }

    /// Feed one Judge event. Returns true exactly when this event completes the
    /// "every enabled engine is auth-paused" state; it must then recover (some
    /// engine resumes) before it can return true again.
    pub fn observe(&mut self, ev: &crate::orchestrator::JudgeEvent) -> bool {
        let Some(engine) = ev.engine.as_ref() else { return false };
        match ev.kind.as_str() {
            "engine_paused" if ev.reason.as_deref().is_some_and(|r| r.starts_with("auth failure")) => {
                self.down.insert(engine.clone());
            }
            "engine_resumed" => {
                self.down.remove(engine);
            }
            _ => return false,
        }
        let all_down = !self.engines.is_empty() && self.engines.iter().all(|e| self.down.contains(e));
        if !all_down {
            self.announced = false;
            return false;
        }
        !std::mem::replace(&mut self.announced, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::{run_git, GitOps, RealGit};

    #[test]
    fn notices_for_stories_drops_notices_of_missing_stories_and_keeps_session_ones() {
        let n = |id: &str, story: &str| Notification {
            id: id.into(), ts_ms: 0, story: story.into(), title: String::new(), reason: String::new(),
            tried: vec![], options: vec![], read: false, report: None,
            kind: String::new(), feature: None, url: None, session: None,
            allow_path: None, engines: vec![], waits_for: vec![], answered: None, unfinished: vec![],
        };
        let out = notices_for_stories(vec![n("a", "S1"), n("b", "S9"), n("c", ""), n("d", "S1")], &["S1".to_string()]);
        assert_eq!(out.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), vec!["a", "c", "d"]);
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mezkaa_tl_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn repo(name: &str) -> PathBuf {
        let d = tmp(name);
        init_repo(&d);
        d
    }

    /// A git repo with one commit, at `d` (created if missing).
    fn init_repo(d: &Path) {
        std::fs::create_dir_all(d).unwrap();
        let g = |a: &[&str]| run_git(d, &a.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap();
        g(&["init", "-q", "-b", "main"]);
        g(&["config", "user.email", "t@t"]);
        g(&["config", "user.name", "t"]);
        std::fs::write(d.join("a.txt"), "a\n").unwrap();
        g(&["add", "-A"]);
        g(&["commit", "-q", "-m", "init"]);
    }

    fn ev(kind: &str) -> TimelineEvent {
        TimelineEvent { ts_ms: 1, kind: kind.into(), story: Some("S1".into()), engine: None, detail: serde_json::json!({"k": kind}) }
    }

    fn story(root: &Path, id: &str, status: &str) -> PathBuf {
        let dir = crate::config::stories_path(root);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join(format!("{id}.md"));
        std::fs::write(&f, format!("---\nid: {id}\ntitle: T\nstatus: {status}\n---\nbody\n")).unwrap();
        f
    }

    fn status_of(root: &Path, id: &str) -> String {
        crate::stories::parse_stories(crate::config::stories_path(root).to_string_lossy().to_string())
            .unwrap()
            .into_iter()
            .find(|s| s.frontmatter.id == id)
            .unwrap()
            .frontmatter
            .status
            .unwrap_or_default()
    }

    #[test]
    fn timeline_round_trips_and_skips_malformed_lines() {
        let root = tmp("rt");
        let t = Timeline::open(&root, "20260101-000000").unwrap();
        t.append(&ev("one"));
        t.append(&ev("two"));
        let path = timeline_dir(&root).join("20260101-000000.jsonl");
        let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(b"not json\n{\"half\":\n").unwrap();
        t.append(&ev("three"));
        let got = read(&root, "20260101-000000");
        let kinds: Vec<_> = got.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(kinds, ["one", "two", "three"]);
        assert_eq!(got[0].detail["k"], "one");
        assert_eq!(t.write_errors(), 0);
        assert!(read(&root, "../x").is_empty());
    }

    #[test]
    fn a_start_step_event_carries_its_begin_time_and_survives_a_round_trip() {
        let e = TimelineEvent::start_step("planning", 200, 12);
        assert_eq!((e.ts_ms, e.kind.as_str()), (200_000, "start_step"));
        assert!(e.story.is_none() && e.engine.is_none());
        assert_eq!((e.detail["label"].as_str(), e.detail["secs"].as_u64()), (Some("planning"), Some(12)));
        let back: TimelineEvent = serde_json::from_str(&serde_json::to_string(&e).unwrap()).unwrap();
        assert_eq!((back.ts_ms, back.kind.as_str(), back.detail["label"].as_str()), (200_000, "start_step", Some("planning")));
        assert_eq!(back.detail["secs"], 12);
    }

    #[test]
    fn sessions_are_listed_newest_first() {
        let root = tmp("sess");
        for id in ["20260101-000000", "20260301-120000", "20260201-000000"] {
            Timeline::open(&root, id).unwrap();
        }
        assert_eq!(sessions(&root), ["20260301-120000", "20260201-000000", "20260101-000000"]);
        assert!(sessions(&tmp("sess_none")).is_empty());
    }

    #[test]
    fn session_id_has_the_documented_shape() {
        let id = new_session_id();
        assert_eq!(id.len(), 15);
        assert_eq!(id.as_bytes()[8], b'-');
        assert_eq!(utc_session_id(0), "19700101-000000");
        assert_eq!(utc_session_id(1_700_000_000), "20231114-221320");
    }

    #[test]
    fn timeline_dir_is_excluded_from_git() {
        let root = repo("excl");
        Timeline::open(&root, "20260101-000000").unwrap().append(&ev("x"));
        assert!(std::fs::read_to_string(root.join(".git/info/exclude")).unwrap().lines().any(|l| l == ".mezkaa/timeline/"));
        let porcelain = run_git(&root, &["status".into(), "--porcelain".into()]).unwrap();
        assert!(!porcelain.contains("timeline"), "{porcelain}");
    }

    #[test]
    fn agent_log_lines_are_not_recorded() {
        let log = crate::runtime::AgentEvent::new("r", "S1", "claude", "log");
        assert!(TimelineEvent::from_agent(&log).is_none());
        let done = crate::runtime::AgentEvent::new("r", "S1", "claude", "done");
        assert_eq!(TimelineEvent::from_agent(&done).unwrap().kind, "agent_done");
    }

    #[test]
    fn reconcile_group_leaves_in_progress_stories_alone() {
        let root = repo("rec");
        story(&root, "S-IP", "in_progress");
        story(&root, "S-NH", "needs_human");
        story(&root, "S-IR", "in_review");
        story(&root, "S-EX", "excluded");
        let paths = vec![root.to_string_lossy().to_string()];
        let lines = reconcile_group(&paths);
        assert!(lines.is_empty(), "no line for the story: {lines:?}");
        assert_eq!(status_of(&root, "S-IP"), "in_progress");
        assert_eq!(status_of(&root, "S-NH"), "needs_human");
        assert_eq!(status_of(&root, "S-IR"), "in_review");
        assert_eq!(status_of(&root, "S-EX"), "excluded");
        assert!(reconcile_group(&paths).is_empty(), "a second call changes nothing");
    }

    #[test]
    fn reconcile_saves_a_crashed_storys_dirty_worktree_and_deletes_no_branch() {
        let root = repo("wip");
        story(&root, "S1", "in_progress");
        let wt = root.join(".mezkaa/wt/run-1");
        run_git(&root, &["worktree".into(), "add".into(), wt.to_string_lossy().to_string(), "-b".into(), "agent/S1".into()]).unwrap();
        std::fs::write(wt.join("work.txt"), "unfinished\n").unwrap();
        let branches_before = run_git(&root, &["branch".into(), "--format=%(refname:short)".into()]).unwrap();

        let lines = reconcile_group(&[root.to_string_lossy().to_string()]);

        assert!(lines.iter().any(|l| l.contains("saved unfinished work of S1")), "{lines:?}");
        let shown = run_git(&root, &["show".into(), "agent/S1:work.txt".into()]).unwrap();
        assert_eq!(shown, "unfinished");
        let msg = run_git(&root, &["log".into(), "-1".into(), "--format=%s".into(), "agent/S1".into()]).unwrap();
        assert_eq!(msg, "WIP(run-1) unfinished: S1");
        assert!(!RealGit.has_uncommitted_changes(&wt));
        assert!(wt.exists(), "the worktree is never removed");
        let branches_after = run_git(&root, &["branch".into(), "--format=%(refname:short)".into()]).unwrap();
        assert_eq!(branches_before, branches_after);
        assert_eq!(status_of(&root, "S1"), "in_progress", "the status is left alone");
        assert!(!lines.iter().any(|l| l.contains("set back to ready")), "{lines:?}");
    }

    #[test]
    fn reconcile_saves_a_multi_component_run_dir_worktree_once() {
        // C6: `edit_run_multi` puts a component's worktree under the PROJECT
        // root's run dir (`<project>/.mezkaa/wt/<run_id>/<component>`), not
        // under the component root's own `.mezkaa/wt`.
        let project = tmp("c6_multi");
        let (comp, comp2) = (project.join("comp"), project.join("comp2"));
        let mut branches_before = Vec::new();
        for c in [&comp, &comp2] {
            init_repo(c);
            let name = c.file_name().unwrap().to_string_lossy().to_string();
            let wt = project.join(".mezkaa/wt/story-M1").join(&name);
            run_git(c, &["worktree".into(), "add".into(), wt.to_string_lossy().to_string(), "-b".into(), "agent/M1".into()]).unwrap();
            std::fs::write(wt.join("work.txt"), format!("unfinished {name}\n")).unwrap();
            // A feature worktree in the same run-dir layout is never a story's.
            let fwt = project.join(".mezkaa/wt/feature-x").join(&name);
            run_git(c, &["worktree".into(), "add".into(), fwt.to_string_lossy().to_string(), "-b".into(), "feature/x".into()]).unwrap();
            std::fs::write(fwt.join("f.txt"), "feature\n").unwrap();
            branches_before.push(run_git(c, &["branch".into(), "--format=%(refname:short)".into()]).unwrap());
        }
        story(&comp, "M1", "in_progress");
        let p = comp.to_string_lossy().to_string();
        // Listed twice (two components sharing one repo): still saved once.
        let lines = reconcile_group(&[p.clone(), comp2.to_string_lossy().to_string(), p]);

        let saved = lines.iter().filter(|l| l.contains("saved unfinished work of M1")).count();
        assert_eq!(saved, 2, "once per component repo: {lines:?}");
        for (i, c) in [&comp, &comp2].into_iter().enumerate() {
            let name = c.file_name().unwrap().to_string_lossy().to_string();
            let shown = run_git(c, &["show".into(), "agent/M1:work.txt".into()]).unwrap();
            assert_eq!(shown, format!("unfinished {name}"));
            let msg = run_git(c, &["log".into(), "-1".into(), "--format=%s".into(), "agent/M1".into()]).unwrap();
            assert_eq!(msg, "WIP(story-M1) unfinished: M1");
            let wt = project.join(".mezkaa/wt/story-M1").join(&name);
            assert!(!RealGit.has_uncommitted_changes(&wt));
            assert!(wt.exists(), "the worktree is never removed");
            assert!(RealGit.has_uncommitted_changes(&project.join(".mezkaa/wt/feature-x").join(&name)), "feature worktree untouched");
            let after = run_git(c, &["branch".into(), "--format=%(refname:short)".into()]).unwrap();
            assert_eq!(branches_before[i], after, "no branch deleted");
        }
        assert_eq!(status_of(&comp, "M1"), "in_progress", "the status is left alone");
    }

    #[test]
    fn reconcile_prunes_stale_admin_entries_and_keeps_the_branch() {
        let root = repo("prune");
        let wt = root.join(".mezkaa/wt/run-2");
        run_git(&root, &["worktree".into(), "add".into(), wt.to_string_lossy().to_string(), "-b".into(), "agent/S2".into()]).unwrap();
        std::fs::remove_dir_all(&wt).unwrap();
        reconcile_group(&[root.to_string_lossy().to_string()]);
        let list = run_git(&root, &["worktree".into(), "list".into()]).unwrap();
        assert!(!list.contains("run-2"), "{list}");
        assert!(run_git(&root, &["rev-parse".into(), "--verify".into(), "agent/S2".into()]).is_ok());
    }

    // ---- notifications -------------------------------------------------

    fn jev(kind: &str, engine: &str, reason: Option<&str>) -> crate::orchestrator::JudgeEvent {
        let mut e = crate::orchestrator::JudgeEvent::engine_paused(engine, reason.unwrap_or(""));
        e.kind = kind.into();
        e
    }

    #[test]
    fn parking_writes_a_notification_with_attempts_and_options() {
        let root = repo("notify");
        let tried = vec!["author/claude: stalled (no output for 25 min) → restart 1".to_string(), "author/codex: crashed".to_string()];
        let n = notify_parked(&root, "S1", "Login screen", "story time limit (30 min) reached", &tried, None, &Default::default());
        assert_eq!((n.story.as_str(), n.title.as_str(), n.read), ("S1", "Login screen", false));
        assert_eq!(n.tried, tried);
        assert_eq!(n.options, ["Raise the time per story under Limits in Settings, then set the story back to Ready"]);
        let got = list_notifications(&root);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].id, n.id);
        assert_eq!(got[0].reason, "story time limit (30 min) reached");
        // Kept out of the user's commits.
        let ex = std::fs::read_to_string(root.join(".git/info/exclude")).unwrap();
        assert!(ex.lines().any(|l| l.trim() == ".mezkaa/notifications.jsonl"));
    }

    #[test]
    fn options_follow_the_reason_class() {
        let limit = ["Raise the time per story under Limits in Settings, then set the story back to Ready"];
        let perm = ["Change the story so it doesn't need that action", "Run that step yourself, then set the story back to Ready"];
        let review = ["See what is still failing above, then edit the story or fix the check", "Set the story back to Ready to try again"];
        let other = ["Set the story back to Ready to retry", "Exclude it"];
        // Real reason strings from the orchestrator and keepalive.
        let cases: [(&str, &[&str]); 9] = [
            ("story time limit (30 min) reached", &limit),
            ("story spend limit ($5.00) reached", &limit),
            ("budget", &limit),
            ("permission denied: Bash(rm)", &perm),
            ("blocked by hook: pre-commit", &perm),
            ("recurring review finding: missing null check", &review),
            ("review/checks still failing after 3 fix rounds", &review),
            ("decision cap reached", &other),
            ("stalled (no output for 25 min) after 2 restarts", &other),
        ];
        for (reason, want) in cases {
            assert_eq!(options_for(reason), want, "{reason}");
        }
        // The attempts tail never decides the class.
        let (head, _, tried) = split_attempts("decision cap reached. Attempts: a: permission denied; b: story time limit");
        assert_eq!(head, "decision cap reached");
        assert_eq!(tried, ["a: permission denied", "b: story time limit"]);
        assert_eq!(options_for(&head), other);
        assert_eq!(split_attempts("plain"), ("plain".to_string(), String::new(), Vec::<String>::new()));
    }

    #[test]
    fn split_attempts_reads_why_and_attempts_in_either_order_present() {
        let both = split_attempts("permission denied: X. Why: outside the project. Attempts: a; b");
        assert_eq!(both, ("permission denied: X".to_string(), "outside the project".to_string(), vec!["a".to_string(), "b".to_string()]));
        let why_only = split_attempts("permission denied: X. Why: outside the project");
        assert_eq!(why_only, ("permission denied: X".to_string(), "outside the project".to_string(), Vec::<String>::new()));
        let attempts_only = split_attempts("decision cap reached. Attempts: a");
        assert_eq!(attempts_only, ("decision cap reached".to_string(), String::new(), vec!["a".to_string()]));
    }

    #[test]
    fn a_park_head_is_the_reason_without_its_why_and_attempts() {
        assert_eq!(park_head("review/checks still failing after 1 fix round: check `x` failed (exit 1). Attempts: 1 fix round; 14:31 orchestrator: repair → y"),
            "review/checks still failing after 1 fix round: check `x` failed (exit 1)");
        assert_eq!(park_head("permission denied: X. Why: outside the project. Attempts: a; b"), "permission denied: X");
        assert_eq!(park_head("plain"), "plain");
        assert_eq!(park_head(""), "");
    }

    #[test]
    fn dismissed_store_adds_dedups_caps_and_survives_a_bad_file() {
        let root = tmp("dismissed");
        assert!(dismissed(&root).is_empty());
        assert!(!dismissed_path(&root).exists(), "a read writes nothing");
        dismiss(&root, &["a".into(), "b".into()]);
        dismiss(&root, &["b".into(), "c".into()]);
        assert_eq!(dismissed(&root), ["a", "b", "c"]);
        let many: Vec<String> = (0..600).map(|i| format!("k{i}")).collect();
        dismiss(&root, &many);
        let got = dismissed(&root);
        assert_eq!(got.len(), 500);
        assert_eq!(got.last().unwrap(), "k599");
        assert_eq!(got[0], "k100");
        let bad = tmp("dismissed_bad");
        std::fs::create_dir_all(bad.join(".mezkaa")).unwrap();
        std::fs::write(dismissed_path(&bad), "not json").unwrap();
        assert!(dismissed(&bad).is_empty());
        assert_eq!(std::fs::read_to_string(dismissed_path(&bad)).unwrap(), "not json");
        dismiss(&bad, &["x".into()]);
        assert_eq!(dismissed(&bad), ["x"]);
        let left: Vec<_> = std::fs::read_dir(bad.join(".mezkaa")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        assert!(left.iter().all(|n| !n.ends_with(".tmp")), "{left:?}");
    }

    #[test]
    fn mark_read_persists() {
        let root = repo("markread");
        let a = notify_parked(&root, "A", "a", "decision cap reached", &[], None, &Default::default());
        let b = notify_parked(&root, "B", "b", "decision cap reached", &[], None, &Default::default());
        assert_ne!(a.id, b.id);
        mark_read(&root, &[a.id.clone(), "nope".into()]);
        let got = list_notifications(&root);
        assert_eq!(got.iter().map(|n| n.read).collect::<Vec<_>>(), [true, false]);
        assert!(list_notifications(&tmp("empty")).is_empty());
        // Atomic replace: content kept, no temp file left.
        assert_eq!(got[1].reason, "decision cap reached");
        let left: Vec<_> = std::fs::read_dir(root.join(".mezkaa")).unwrap().flatten()
            .map(|e| e.file_name().to_string_lossy().to_string()).collect();
        assert!(left.iter().all(|n| !n.ends_with(".tmp")), "{left:?}");
        let ex = std::fs::read_to_string(root.join(".git/info/exclude")).unwrap();
        assert!(ex.lines().any(|l| l.trim() == ".mezkaa/notifications.jsonl.tmp"));
    }

    #[test]
    fn a_stuck_review_tells_the_user_where_to_look() {
        for r in ["review/checks still failing after 1 fix round: check `x` failed", "recurring review finding: x", "checks still failing: check `x` failed (exit 1)"] {
            assert_eq!(options_for(r), vec![
                "See what is still failing above, then edit the story or fix the check".to_string(),
                "Set the story back to Ready to try again".to_string(),
            ]);
        }
    }

    #[test]
    fn a_review_finding_that_mentions_limits_keeps_the_review_options() {
        let review = ["See what is still failing above, then edit the story or fix the check", "Set the story back to Ready to try again"];
        for r in [
            "recurring review finding: no rate limit on the login endpoint",
            "recurring review finding: exceeds the budget for retries, time limit ignored",
            "review/checks still failing after 3 fix rounds",
        ] {
            assert_eq!(options_for(r), review, "{r}");
        }
        assert_eq!(options_for("permission denied: writes beyond the limit"), ["Change the story so it doesn't need that action", "Run that step yourself, then set the story back to Ready"]);
    }

    #[test]
    fn a_needs_the_owner_reason_gets_its_own_options() {
        assert_eq!(options_for("needs the owner: remove the check"),
            ["Make the change the ruling asks for", "Set the story back to Ready to try again"]);
        assert_eq!(options_for("  Needs the owner: x. Attempts: 1 fix round"),
            ["Make the change the ruling asks for", "Set the story back to Ready to try again"]);
    }

    #[test]
    fn all_engines_auth_paused_notifies_once_per_transition() {
        let mut w = AuthWatch::new(&["claude".to_string(), "codex".to_string()]);
        let auth = Some("auth failure: expired");
        assert!(!w.observe(&jev("engine_paused", "claude", auth)), "one of two is not every engine");
        assert!(w.observe(&jev("engine_paused", "codex", auth)), "the transition notifies");
        assert!(!w.observe(&jev("engine_paused", "codex", auth)), "not again while still down");
        assert!(!w.observe(&jev("parked", "", None)), "unrelated events do nothing");
        assert!(!w.observe(&jev("engine_resumed", "claude", None)));
        assert!(!w.observe(&jev("engine_paused", "claude", Some("rate-limited"))), "a non-auth pause is not auth");
        assert!(w.observe(&jev("engine_paused", "claude", auth)), "all down again after a recovery");
        assert!(!w.observe(&jev("engine_paused", "claude", auth)));
    }

    #[test]
    fn engine_paced_is_not_read_by_the_auth_watch() {
        use crate::orchestrator::JudgeEvent;
        let mut w = AuthWatch::new(&["claude".to_string(), "codex".to_string()]);
        let auth = Some("auth failure: expired");
        assert!(!w.observe(&JudgeEvent::engine_paced("claude", "stopped", Some(99), Some(1))));
        assert!(!w.observe(&jev("engine_paused", "claude", auth)));
        assert!(!w.observe(&JudgeEvent::engine_paced("codex", "stopped", Some(99), Some(1))));
        assert!(w.observe(&jev("engine_paused", "codex", auth)), "the all-down verdict is unchanged");
    }

    #[test]
    fn the_auth_notification_has_no_story() {
        let root = repo("authnote");
        let n = notify_all_auth_paused(&root, &["claude".to_string()]);
        assert!(n.story.is_empty());
        assert!(n.reason.contains("claude"));
        assert_eq!(list_notifications(&root).len(), 1);
    }

    #[test]
    fn the_red_base_notification_lists_every_red_component_once() {
        let root = repo("rednote");
        let lines = vec!["⚠ api: main already fails 1 test: p.T".to_string(), "⚠ app: main already fails 2 tests: A.t, B.t".to_string()];
        let n = notify_red_base(&root, &lines);
        assert_eq!((n.title.as_str(), n.story.as_str()), ("The base is already red", ""));
        assert_eq!(n.reason, lines.join("\n"));
        assert_eq!(n.options, vec!["Fix it on the base branch yourself; Mezkaa only reports it".to_string()]);
        assert_eq!(list_notifications(&root).len(), 1);
    }

    #[test]
    fn the_machine_paused_notification_names_the_component_and_asks_for_a_fixed_machine() {
        let root = repo("machinenote");
        let n = notify_machine_paused(&root, "api", "`go test` can't run on this machine: exit 127");
        assert_eq!((n.title.as_str(), n.story.as_str()), ("api can't run its checks", ""));
        assert_eq!(n.reason, "`go test` can't run on this machine: exit 127");
        assert_eq!(n.options, vec!["Fix the machine, then press ▶".to_string()]);
        assert_eq!(list_notifications(&root).len(), 1);
    }

    fn line(json: serde_json::Value) -> Notification {
        let mut base = serde_json::json!({"id": "1", "ts_ms": 0, "story": "", "title": "", "reason": "", "tried": [], "options": [], "read": false});
        for (k, v) in json.as_object().unwrap() {
            base[k] = v.clone();
        }
        serde_json::from_value(base).unwrap()
    }

    #[test]
    fn a_line_without_a_kind_is_classified_from_what_it_has() {
        let k = |v: serde_json::Value| notice_kind(&line(v));
        assert_eq!(k(serde_json::json!({"story": "S1", "title": "x"})), "parked");
        assert_eq!(k(serde_json::json!({"title": "The PR for Maps did not open"})), "pr_failed");
        assert_eq!(k(serde_json::json!({"title": "Mezkaa stopped: time limit reached"})), "run_stopped");
        assert_eq!(k(serde_json::json!({"title": "Every engine needs a login"})), "engines_login");
        assert_eq!(k(serde_json::json!({"title": "app can't run its checks"})), "machine_paused");
        assert_eq!(k(serde_json::json!({"title": "The base is already red"})), "red_base");
        assert_eq!(k(serde_json::json!({"title": "Something else"})), "news");
        assert_eq!(k(serde_json::json!({"title": "Mezkaa stopped: a component can't run its checks"})), "run_stopped");
        assert_eq!(k(serde_json::json!({"title": "x", "kind": "pr_ready"})), "pr_ready");
    }

    #[test]
    fn every_writer_stores_its_kind() {
        let root = tmp("kinds");
        notify_parked(&root, "S1", "T", "r", &[], None, &Default::default());
        notify_run_stopped(&root, "Mezkaa stopped: x", "r", vec![], None, "20260101-000000", vec!["S1".into(), "S2".into()]);
        notify_pr_failed(&root, "checkout", "r", vec![], None, false);
        notify_all_auth_paused(&root, &["claude".to_string()]);
        notify_red_base(&root, &["l".to_string()]);
        notify_machine_paused(&root, "app", "r");
        notify_pr_ready(&root, &PrReady { feature: "F", component: "app", url: "u", updated: false, incomplete: false, parked: &[], round: None });
        notify_run_finished(&root, "20260101-000000", &RunCounts { ready: 1, parked: 0, prs_opened: 1, prs_updated: 0 }, None);
        notify_pr_comments(&root, &PrComments { feature: "F", url: "u", title: "1 new comment: F", lines: &[] });
        let all = list_notifications(&root);
        let kinds: Vec<&str> = all.iter().map(|n| n.kind.as_str()).collect();
        assert_eq!(
            kinds,
            vec!["parked", "run_stopped", "pr_failed", "engines_login", "red_base", "machine_paused", "pr_ready", "run_finished", "pr_comments"]
        );
        assert!(all.iter().all(|n| notice_kind(n) == n.kind), "every kind written is a known kind");
        assert_eq!(all[1].session.as_deref(), Some("20260101-000000"));
        assert_eq!(all[1].unfinished, vec!["S1".to_string(), "S2".to_string()], "a run's unfinished tickets are stored");
        assert!(all.iter().enumerate().all(|(i, n)| i == 1 || n.unfinished.is_empty()), "no other writer stores any");
        assert_eq!(all[2].feature.as_deref(), Some("checkout"));
        assert_eq!(all[7].session.as_deref(), Some("20260101-000000"));
    }

    #[test]
    fn a_line_without_unfinished_reads_as_empty_and_one_with_it_round_trips() {
        let old = line(serde_json::json!({"title": "Mezkaa stopped: time limit reached", "kind": "run_stopped", "session": "s"}));
        assert!(old.unfinished.is_empty());
        let mut n = old;
        n.unfinished = vec!["A".into(), "B-1".into()];
        let text = serde_json::to_string(&n).unwrap();
        let back: Notification = serde_json::from_str(&text).unwrap();
        assert_eq!(back.unfinished, n.unfinished);
        assert_eq!(serde_json::to_value(&back).unwrap()["unfinished"], serde_json::json!(["A", "B-1"]));
        // A build without the field reads the line too: it ignores what it does not know.
        #[derive(serde::Deserialize)]
        #[allow(dead_code)]
        struct Older {
            id: String,
            kind: String,
            session: Option<String>,
        }
        let older: Older = serde_json::from_str(&text).unwrap();
        assert_eq!(older.session.as_deref(), Some("s"));
    }

    #[test]
    fn notice_feature_reads_the_title_of_an_old_line() {
        let n = line(serde_json::json!({"title": "The PR for Maps v2 did not open"}));
        assert_eq!(notice_feature(&n), Some("Maps v2".to_string()));
        let n = line(serde_json::json!({"title": "The PR for Maps v2 was not updated"}));
        assert_eq!(notice_feature(&n), Some("Maps v2".to_string()));
        assert_eq!(notice_feature(&line(serde_json::json!({"story": "S1", "title": "T"}))), None);
    }

    #[test]
    fn pr_ready_texts() {
        let root = tmp("prready");
        let parked = vec!["S2".to_string(), "S3".to_string()];
        let mk = |updated, incomplete| {
            notify_pr_ready(&root, &PrReady { feature: "Trips", component: "app", url: "https://x/pull/1", updated, incomplete, parked: &parked, round: None })
        };
        let a = mk(false, false);
        assert_eq!((a.title.as_str(), a.reason.as_str()), ("PR ready: Trips", "app"));
        let b = mk(true, false);
        assert_eq!((b.title.as_str(), b.reason.as_str()), ("PR updated: Trips", "app"));
        let c = mk(false, true);
        assert_eq!((c.title.as_str(), c.reason.as_str()), ("PR ready: Trips", "app \u{b7} Incomplete: S2, S3 parked"));
        let d = mk(true, true);
        assert_eq!((d.title.as_str(), d.reason.as_str()), ("PR updated: Trips", "app \u{b7} Incomplete: S2, S3 parked"));
        assert_eq!(a.options, vec!["Test it, then merge the PR on GitHub".to_string()]);
        assert_eq!((a.kind.as_str(), a.feature.as_deref(), a.url.as_deref()), ("pr_ready", Some("Trips"), Some("https://x/pull/1")));
    }

    #[test]
    fn a_comments_notice_has_its_kind_and_no_options() {
        let root = tmp("prcomments");
        let lines = vec!["ann: fix the arrow".to_string(), "bob: why".to_string()];
        let c = PrComments { feature: "Sort by size", url: "https://x/pull/7", title: "2 new comments: Sort by size", lines: &lines };
        let n = notify_pr_comments(&root, &c);
        assert_eq!((n.kind.as_str(), n.story.as_str()), ("pr_comments", ""));
        assert_eq!((n.title.as_str(), n.reason.as_str()), ("2 new comments: Sort by size", "ann: fix the arrow\nbob: why"));
        assert_eq!((n.feature.as_deref(), n.url.as_deref()), (Some("Sort by size"), Some("https://x/pull/7")));
        assert!(n.options.is_empty() && n.tried.is_empty() && !n.read);
        let stored = list_notifications(&root);
        assert_eq!(stored.len(), 1);
        assert_eq!((stored[0].id.as_str(), notice_kind(&stored[0])), (n.id.as_str(), "pr_comments"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_roadmap_notices_have_their_kinds_and_titles() {
        let root = tmp("roadmap");
        let u = notify_roadmap_understanding(&root);
        assert_eq!(
            (u.kind.as_str(), u.title.as_str(), u.reason.as_str()),
            (
                "roadmap_understanding",
                "Roadmap: check what Mezkaa understood",
                "Mezkaa studied the project. Read what it understood and correct it; the features come after."
            )
        );
        let ready = "Keep, drop or edit them on the Roadmap screen.";
        for (n, title) in [(1, "Roadmap ready: 1 feature"), (0, "Roadmap ready: no new features"), (3, "Roadmap ready: 3 features")] {
            let r = notify_roadmap_ready(&root, n);
            assert_eq!((r.kind.as_str(), r.title.as_str(), r.reason.as_str()), ("roadmap_ready", title, ready));
        }
        let long = format!("{}{}", "é".repeat(80), "the rest of the reason");
        let s = notify_roadmap_stopped(&root, &long);
        assert_eq!(s.kind, "roadmap_stopped");
        assert_eq!(s.title, format!("Roadmap stopped: {}", "é".repeat(80)));
        assert_eq!(s.reason, long, "the reason is the full reason");
        let short = notify_roadmap_stopped(&root, "Understanding: took longer than 20 minutes");
        assert_eq!(short.title, "Roadmap stopped: Understanding: took longer than 20 minutes");
        let tickets = "Read them, edit them and approve them on the Roadmap screen.";
        for (n, title) in [(1, "Tickets written for 1 feature"), (0, "Tickets written for 0 features"), (4, "Tickets written for 4 features")] {
            let t = notify_roadmap_tickets(&root, n);
            assert_eq!((t.kind.as_str(), t.title.as_str(), t.reason.as_str()), ("roadmap_tickets", title, tickets));
        }
        let stored = list_notifications(&root);
        assert_eq!(stored.len(), 9);
        for n in &stored {
            assert_eq!(notice_kind(n), n.kind, "{} is a known kind", n.kind);
            assert!(n.story.is_empty() && n.options.is_empty() && n.tried.is_empty(), "{}", n.kind);
            assert!(n.feature.is_none() && n.url.is_none() && n.session.is_none(), "{}", n.kind);
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn append_latest_writes_to_the_newest_session_only() {
        let root = tmp("appendlatest");
        let ev = TimelineEvent::now("comments_found", None, None, serde_json::json!({"feature": "F", "count": 2}));
        assert!(!append_latest(&root, &ev), "no session: nothing written");
        assert!(!timeline_dir(&root).exists(), "no session: no folder made");
        Timeline::open(&root, "20260101-000000").unwrap().append(&TimelineEvent::now("started", None, None, serde_json::json!({})));
        Timeline::open(&root, "20260102-000000").unwrap();
        assert!(append_latest(&root, &ev));
        assert_eq!(read(&root, "20260101-000000").len(), 1);
        let newest = read(&root, "20260102-000000");
        assert_eq!(newest.len(), 1);
        assert_eq!((newest[0].kind.as_str(), newest[0].detail["count"].as_u64()), ("comments_found", Some(2)));
        let _ = std::fs::remove_dir_all(&root);
    }

    fn tev(kind: &str, story: Option<&str>, url: Option<&str>, ts: u64) -> TimelineEvent {
        TimelineEvent {
            ts_ms: ts,
            kind: kind.into(),
            story: story.map(String::from),
            engine: None,
            detail: url.map(|u| serde_json::json!({"url": u})).unwrap_or(serde_json::Value::Null),
        }
    }

    #[test]
    fn run_counts_counts_distinct_tickets_and_links() {
        let events = vec![
            tev("ready_for_test", Some("S1"), None, 1),
            tev("ready_for_test", Some("S1"), None, 2),
            tev("ready_for_test", Some("S2"), None, 3),
            tev("parked", Some("S3"), None, 4),
            tev("pr_opened", None, Some("https://x/pull/1"), 5),
            tev("pr_opened", None, Some("https://x/pull/1"), 6),
            tev("pr_opened", None, Some("https://x/pull/2"), 7),
        ];
        assert_eq!(run_counts(&events), RunCounts { ready: 2, parked: 1, prs_opened: 2, prs_updated: 0 });
    }

    #[test]
    fn run_finished_text_uses_singular_and_plural() {
        let root = tmp("finished");
        let a = notify_run_finished(&root, "s", &RunCounts { ready: 1, parked: 0, prs_opened: 1, prs_updated: 0 }, None);
        assert_eq!(a.title, "Run finished");
        assert_eq!(a.reason, "1 ticket ready for test \u{b7} 0 parked \u{b7} 1 PR opened");
        let b = notify_run_finished(&root, "s", &RunCounts { ready: 3, parked: 1, prs_opened: 2, prs_updated: 0 }, Some("p".into()));
        assert_eq!(b.reason, "3 tickets ready for test \u{b7} 1 parked \u{b7} 2 PRs opened");
        assert_eq!(b.report.as_deref(), Some("p"));
        assert!(b.options.is_empty());
    }

    #[test]
    fn run_finished_text_says_opened_or_updated() {
        let root = tmp("finished2");
        let t = |o, u| notify_run_finished(&root, "s", &RunCounts { ready: 1, parked: 0, prs_opened: o, prs_updated: u }, None).reason;
        let head = "1 ticket ready for test \u{b7} 0 parked";
        assert_eq!(t(1, 0), format!("{head} \u{b7} 1 PR opened"));
        assert_eq!(t(0, 1), format!("{head} \u{b7} 1 PR updated"));
        assert_eq!(t(0, 3), format!("{head} \u{b7} 3 PRs updated"));
        assert_eq!(t(1, 2), format!("{head} \u{b7} 1 PR opened \u{b7} 2 PRs updated"));
        assert_eq!(t(0, 0), format!("{head} \u{b7} 0 PRs opened"));
    }

    #[test]
    fn run_counts_separates_opened_from_updated_links() {
        let with = |url: &str, verdict: Option<&str>, ts| {
            let mut e = tev("pr_opened", None, Some(url), ts);
            if let Some(v) = verdict {
                e.detail["verdict"] = serde_json::json!(v);
            }
            e
        };
        let events = vec![
            with("https://x/pull/1", None, 1),
            with("https://x/pull/1", Some("updated"), 2),
            with("https://x/pull/2", Some("updated"), 3),
        ];
        let c = run_counts(&events);
        assert_eq!((c.prs_opened, c.prs_updated), (1, 1));
    }

    #[test]
    fn run_counts_leaves_out_prs_delivery_did_not_change() {
        let mut quiet = tev("pr_opened", None, Some("https://x/pull/3"), 4);
        quiet.detail["verdict"] = serde_json::json!("updated");
        quiet.detail["unchanged"] = serde_json::json!(true);
        let mut changed = tev("pr_opened", None, Some("https://x/pull/4"), 5);
        changed.detail["verdict"] = serde_json::json!("updated");
        let c = run_counts(&[quiet.clone(), changed]);
        assert_eq!((c.prs_opened, c.prs_updated), (0, 1));
        let c = run_counts(&[quiet]);
        assert_eq!((c.prs_opened, c.prs_updated), (0, 0));
    }

    #[test]
    fn finished_cleanly_only_for_drained_without_an_incident() {
        assert!(finished_cleanly("drained", false));
        assert!(!finished_cleanly("drained", true));
        assert!(!finished_cleanly("stopped", false));
        assert!(!finished_cleanly("wall_clock", false));
    }

    #[test]
    fn run_info_ignores_start_step_times() {
        let t0 = 1_795_000_000_000;
        let mut end = tev("session_end", None, None, t0 + 9000);
        end.detail = serde_json::json!({"reason": "drained"});
        let events = vec![
            TimelineEvent::start_step("a", 0, 1),
            TimelineEvent::start_step("b", 12, 1),
            tev("started", None, None, t0),
            tev("dispatch", None, None, t0 + 5000),
            end,
        ];
        let i = run_info("r1", &events);
        assert_eq!(i.started_ms, Some(t0));
        assert_eq!(i.last_ms, Some(t0 + 9000));
        assert_eq!(i.end.as_deref(), Some("drained"));
        assert_eq!(i.events, 5);
        let only = run_info("r2", &events[..2]);
        assert_eq!((only.started_ms, only.last_ms, only.end), (None, None, None));
    }

    #[test]
    fn a_run_keeps_its_end_time_after_an_event_appended_from_outside() {
        let t0 = 1_795_000_000_000;
        let mut end = tev("session_end", None, None, t0 + 9000);
        end.detail = serde_json::json!({"reason": "drained"});
        let mut events = vec![tev("started", None, None, t0), tev("dispatch", None, None, t0 + 5000), end];
        // Days later, from outside the run (`append_latest`).
        for (i, kind) in ["feedback_posted", "comments_found", "feedback_dropped", "feedback_sent"].iter().enumerate() {
            events.push(tev(kind, None, None, t0 + 86_400_000 * (i as u64 + 2)));
        }
        let i = run_info("r1", &events);
        assert_eq!((i.started_ms, i.last_ms, i.end.as_deref()), (Some(t0), Some(t0 + 9000), Some("drained")));
        assert_eq!(i.events, 7, "the events are still counted and listed");
        // A session holding only such an event has no time of its own.
        let only = run_info("r2", &events[3..4]);
        assert_eq!((only.started_ms, only.last_ms), (None, None));
    }

    #[test]
    fn runs_are_newest_first_and_limited() {
        let root = tmp("runs");
        for id in ["20260101-000001", "20260101-000003", "20260101-000002"] {
            let tl = Timeline::open(&root, id).unwrap();
            tl.append(&tev("started", None, None, 5));
        }
        let r = runs(&root, 2);
        assert_eq!(r.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), vec!["20260101-000003", "20260101-000002"]);
    }

    fn ans(note: &str) -> crate::answers::Answered {
        crate::answers::Answered {
            kind: crate::answers::Kind::Retry,
            note: Some(note.into()),
            from: crate::answers::Source::App,
            ts_ms: 1,
        }
    }

    #[test]
    fn mark_answered_sets_it_once() {
        let root = tmp("mark_answered");
        let n = notify_parked(&root, "S1", "T", "r", &[], None, &Default::default());
        assert!(mark_answered(&root, &n.id, &ans("first")));
        assert!(!mark_answered(&root, &n.id, &ans("second")));
        assert!(!mark_answered(&root, "nope", &ans("x")));
        let stored = list_notifications(&root);
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].answered, Some(ans("first")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn latest_parked_is_the_last_parked_line_of_that_story() {
        let root = tmp("latest_parked");
        let a1 = notify_parked(&root, "S1", "T", "r", &[], None, &Default::default());
        let a2 = notify_parked(&root, "S1", "T", "r2", &[], None, &Default::default());
        notify_parked(&root, "S2", "T", "r", &[], None, &Default::default());
        notify_run_finished(&root, "sess", &RunCounts { ready: 0, parked: 0, prs_opened: 0, prs_updated: 0 }, None);
        assert_ne!(a1.id, a2.id);
        assert_eq!(latest_parked(&root, "S1").map(|n| n.id), Some(a2.id));
        assert!(latest_parked(&root, "S9").is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn notify_parked_stores_the_offer() {
        let root = tmp("offer");
        let offer = crate::answers::Offer {
            allow_path: Some("/p/x".into()),
            engines: vec!["codex".into()],
            waits_for: vec!["S0".into()],
        };
        notify_parked(&root, "S1", "T", "r", &[], None, &offer);
        let n = &list_notifications(&root)[0];
        assert_eq!(n.allow_path.as_deref(), Some("/p/x"));
        assert_eq!(n.engines, vec!["codex".to_string()]);
        assert_eq!(n.waits_for, vec!["S0".to_string()]);
        assert!(n.answered.is_none());
        let _ = std::fs::remove_dir_all(&root);
    }
}
