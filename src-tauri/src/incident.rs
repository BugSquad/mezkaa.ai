//! Incident reports and the run summary.
//!
//! A run stops only for a real reason, and every parked story is explained:
//! `write_story_incident` writes `<root>/.mezkaa/incidents/<ts_ms>-<story>.md`
//! for each park, `write_run_incident` one for a session that had to stop
//! (the run time limit, a machine that can't run checks, every engine needing
//! a login; spend is never a limit),
//! and `write_run_summary` one `<root>/.mezkaa/runs/<session>.md` per session.
//! Each says what happened, what Mezkaa tried, why nothing else was feasible and
//! what the user must do. Both directories are git-excluded locally and denied
//! to workers (`sandbox::MEZKAA_STATE`). A write failure returns `None`: a report
//! must never stop or panic the session.
//!
//! `check_report_path` is the pure gate behind the `read_report` command.

use std::path::{Path, PathBuf};

use crate::keepalive::OfflineSince;
use crate::orchestrator::{Phase, StoryLoop};
use crate::timeline::{split_attempts, TimelineEvent};

const INCIDENTS_DIR: &str = ".mezkaa/incidents";
const RUNS_DIR: &str = ".mezkaa/runs";

/// The halt label for a session that stopped with every engine needing a login.
pub const HALT_ENGINES_NEED_LOGIN: &str = "engines_need_login";

fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// `s` reduced to `[A-Za-z0-9._-]` (anything else becomes `_`), so an id can
/// name a file and nothing else.
pub fn sanitize(s: &str) -> String {
    let t: String = s
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' })
        .collect();
    // `..` would only ever be part of a longer name here, but keep names plain.
    let t = t.trim_start_matches('.').to_string();
    if t.is_empty() { "_".into() } else { t }
}

fn write_report(root: &Path, dir: &str, file: &str, text: &str) -> Option<PathBuf> {
    let d = root.join(dir);
    std::fs::create_dir_all(&d).ok()?;
    crate::git::exclude_locally(root, &format!("{dir}/"));
    let p = d.join(file);
    std::fs::write(&p, text).ok()?;
    Some(p)
}

fn bullets(items: &[String], none: &str) -> String {
    if items.is_empty() {
        format!("- {none}\n")
    } else {
        items.iter().map(|i| format!("- {i}\n")).collect()
    }
}

/// The fixed "why nothing else" line for a rule-park reason (no Orchestrator
/// `why`), or a generic one.
fn rule_why(reason: &str) -> &'static str {
    let r = reason.trim_start().to_lowercase();
    if r.starts_with("story time limit") || r.starts_with("story spend limit") || r.starts_with("budget") {
        "a guardrail you set"
    } else if r.starts_with("orchestrator unavailable") {
        "the Orchestrator could not be reached"
    } else if r.starts_with("decision cap") {
        "the worker kept asking for decisions"
    } else if r.starts_with("review/checks") {
        "The fix rounds allowed under Limits are used up, and the Orchestrator has no repair left for this problem."
    } else if r.starts_with("recurring review finding") {
        "The same finding came back after a fix, so another round would repeat it."
    } else {
        "no automatic recovery applied to this reason"
    }
}

/// The parts of a parked story's incident report.
pub struct StoryIncident<'a> {
    pub story: &'a str,
    pub title: &'a str,
    pub reason: &'a str,
    pub why: &'a str,
    pub tried: &'a [String],
    pub decisions: &'a [String],
    pub options: &'a [String],
}

/// The incident's Markdown (pure).
pub fn render_story_incident(i: &StoryIncident) -> String {
    let StoryIncident { story, title, reason, why, tried, decisions, options } = *i;
    let why = if why.trim().is_empty() { rule_why(reason).to_string() } else { why.trim().to_string() };
    // A park entry in the decision log is the park itself, not a decision.
    let decided: Vec<String> = decisions.iter().filter(|d| !d.contains("→ (parked")).cloned().collect();
    let decisions = if decided.is_empty() {
        String::new()
    } else {
        format!("## Decisions made for this story\n\n{}\n", bullets(&decided, ""))
    };
    format!(
        "# Incident: {story} {title}\n\n## What happened\n\n{reason}\n\n## What Mezkaa tried\n\n{}\n{decisions}## Why nothing else could be done\n\n{why}\n\n## What you need to do\n\n{}",
        bullets(tried, "nothing beyond the first attempt"),
        bullets(options, "set the story back to Ready to retry"),
    )
}

/// Write the incident for a parked story.
pub fn write_story_incident(root: &Path, i: &StoryIncident) -> Option<PathBuf> {
    let text = render_story_incident(i);
    write_report(root, INCIDENTS_DIR, &format!("{}-{}.md", unix_ms(), sanitize(i.story)), &text)
}

/// Why a feature's PR did not open and what the user does about it, from the
/// delivery error's text (`pr_failed`'s reason). Classified by keywords: the
/// reason is Mezkaa's or `gh`/`git`'s own error text, never worker prose.
pub(crate) fn pr_failed_advice(reason: &str) -> (&'static str, &'static str) {
    let r = reason.to_lowercase();
    let has = |ps: &[&str]| ps.iter().any(|p| r.contains(p));
    if has(&["401", "bad credentials", "gh auth", "authentication", "not logged", "token", "403"]) {
        (
            "GitHub refused Mezkaa's `gh` login (an expired or missing token, or one without access to the repo)",
            "Run `gh auth login` (or `gh auth refresh`) in a terminal, then press ▶; Mezkaa opens the PR on the next run",
        )
    } else if has(&["waits for"]) {
        (
            "the feature it is stacked on could not be delivered, and its PR would otherwise target the wrong branch",
            "Fix the feature it waits for (see its own incident), then press ▶",
        )
    } else if has(&["cycle"]) {
        (
            "the features depend on each other in a cycle, so none can be delivered first",
            "Edit the stories' depends_on so the features no longer form a cycle, then press ▶",
        )
    } else if has(&["nothing to deliver", "no stories finished"]) {
        (
            "no story of the feature finished, so there is nothing to open a PR for",
            "See the feature's parked stories and their incidents",
        )
    } else if has(&["push", "remote", "origin", "refusing"]) {
        (
            "Mezkaa pushes only feature branches, only to the project's trusted remote, and that push did not go through",
            "Check the remote and branch named above (and your git credentials), then press ▶",
        )
    } else {
        (
            "the delivery step failed for a reason Mezkaa can't fix on its own",
            "Fix what the reason above names, then press ▶; Mezkaa tries the PR again on the next run",
        )
    }
}

/// What a failed delivery did not do, as a title says it: a feature that
/// already has a PR (`existed`: a PR record is on disk) "was not updated";
/// one that has none "did not open".
pub(crate) fn pr_failed_words(existed: bool) -> &'static str {
    if existed {
        "was not updated"
    } else {
        "did not open"
    }
}

/// The incident for a feature whose PR did not open, or was not updated
/// (`existed`, as `pr_failed_words`) (spec §5.7; pure).
pub fn render_pr_incident(feature: &str, reason: &str, existed: bool) -> String {
    let (why, todo) = pr_failed_advice(reason);
    let words = pr_failed_words(existed);
    format!(
        "# Incident: the PR for {feature} {words}\n\n## What happened\n\n{reason}\n\n## What Mezkaa tried\n\n- Delivering the feature once this session (push, then open or update its PR); delivery is not retried within a session\n- Its stories stay in_review and their branches are kept\n\n## Why nothing else could be done\n\n{why}\n\n## What you need to do\n\n- {todo}\n"
    )
}

/// A feature's PR did not open, or (`existed`) was not updated (`pr_failed`):
/// write its incident and a notification pointing at it. A failed write is
/// just a missing path.
pub fn report_pr_failed(root: &Path, feature: &str, reason: &str, existed: bool) -> (Option<PathBuf>, crate::timeline::Notification) {
    let text = render_pr_incident(feature, reason, existed);
    let path = write_report(root, INCIDENTS_DIR, &format!("{}-pr-{}.md", unix_ms(), sanitize(feature)), &text);
    let (_, todo) = pr_failed_advice(reason);
    let n = crate::timeline::notify_pr_failed(
        root,
        feature,
        reason,
        vec![todo.to_string()],
        path.as_ref().map(|p| p.to_string_lossy().into_owned()),
        existed,
    );
    (path, n)
}

/// Whether a session ended for a real reason a human must act on. A
/// `"budget"` halt from an older run (a USD cap no longer used) is not one.
pub fn is_real_stop(halt: &str) -> bool {
    matches!(halt, "wall_clock" | "machine_not_ready" | HALT_ENGINES_NEED_LOGIN)
}

fn held_lines(board: &[StoryLoop]) -> Vec<String> {
    board
        .iter()
        .filter_map(|l| match &l.phase {
            Phase::MachineHeld { component, reason } => Some(format!("{} {}: held, {component} can't run its checks ({reason})", l.id, l.title)),
            Phase::Parked(r) => {
                let (head, why, _) = split_attempts(r);
                let why = if why.is_empty() { String::new() } else { format!(" (why: {why})") };
                Some(format!("{} {}: parked, {head}{why}", l.id, l.title))
            }
            Phase::Waiting { reason, .. } => Some(format!("{} {}: waiting, {reason}", l.id, l.title)),
            _ => None,
        })
        .collect()
}

/// The run incident's Markdown, or `None` when the halt is not a real stop.
/// The run time limit reached while an engine was offline (`offline`: the
/// fleet's earliest offline streak) also says the network or the API was
/// unreachable, since when, and what to do about it.
pub fn render_run_incident(session: &str, halt: &str, board: &[StoryLoop], offline: Option<&OfflineSince>) -> Option<String> {
    if !is_real_stop(halt) {
        return None;
    }
    let offline = offline.filter(|_| halt == "wall_clock");
    let (what, why, todo): (&str, &str, &[&str]) = match halt {
        "wall_clock" => (
            "The time limit you set was reached.",
            "a guardrail you set; Mezkaa never raises its own limits",
            &["Raise the run time under Limits in Settings, then press ▶ to continue"],
        ),
        "machine_not_ready" => (
            "A component can't run its checks on this machine, and nothing else was left to run.",
            "only the machine can fix this (a missing tool, library or setup); Mezkaa does not install system software on its own",
            &["Fix the machine as described under the held stories, then press ▶"],
        ),
        _ => (
            "Every enabled engine is paused for login.",
            "a login needs you; Mezkaa never signs in for you",
            &["Log in to an engine, then re-run its auth check in Settings and press ▶"],
        ),
    };
    let mut todo: Vec<String> = todo.iter().map(|s| s.to_string()).collect();
    let why = match offline {
        Some(o) => {
            todo.insert(
                0,
                "Check your internet connection (and the engine provider's status page), then press ▶; the waiting stories pick up where they stopped".into(),
            );
            format!(
                "{why}. The network or the engine's API was unreachable since {} ({}), so the stories waited and retried instead of running; no story was parked for it",
                crate::outcome::local_hhmm(o.since),
                o.reason
            )
        }
        None => why.to_string(),
    };
    Some(format!(
        "# Mezkaa stopped: session {session}\n\n## What happened\n\n{what} (halt: {halt})\n\n## Held or parked stories\n\n{}\n## Why nothing else could be done\n\n{why}\n\n## What you need to do\n\n{}",
        bullets(&held_lines(board), "none"),
        bullets(&todo, "see above"),
    ))
}

/// Write the run incident when `halt` is a real stop; otherwise `None`.
pub fn write_run_incident(
    root: &Path,
    session: &str,
    halt: &str,
    board: &[StoryLoop],
    offline: Option<&OfflineSince>,
) -> Option<PathBuf> {
    let text = render_run_incident(session, halt, board, offline)?;
    write_report(root, INCIDENTS_DIR, &format!("{}-run-{}.md", unix_ms(), sanitize(session)), &text)
}

const MARKER_FILE: &str = "active-run.json";

/// The run that was live when the marker was written.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
pub struct ActiveRun {
    pub group_id: i64,
    pub session: String,
    pub started_ms: u64,
    /// True when this run was itself started by the crash auto-resume.
    #[serde(default)]
    pub resumed: bool,
    /// The story ids Play started this run with, handed back to the resumed
    /// run; `None` (an old marker too) means every ready story.
    #[serde(default)]
    pub selection: Option<Vec<String>>,
}

/// A resumed run that died again within this long is not resumed once more.
pub const RESUME_LOOP_MS: u64 = 10 * 60 * 1000;

/// Whether a crashed run is auto-resumed: not when the run was itself a resume
/// and died again within `RESUME_LOOP_MS` of starting (a crash loop).
pub fn should_resume(run: &ActiveRun, now_ms: u64) -> bool {
    !(run.resumed && now_ms.saturating_sub(run.started_ms) < RESUME_LOOP_MS)
}

pub fn now_ms() -> u64 {
    unix_ms()
}

/// Record a live run in the app data dir (temp file, then rename, so a crash
/// mid-write never leaves a half marker). Failure is logged, never fatal.
pub fn mark_active(dir: &Path, run: &ActiveRun) {
    let write = || -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let tmp = dir.join(format!("{MARKER_FILE}.tmp"));
        let json = serde_json::to_string(run).map_err(std::io::Error::other)?;
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, dir.join(MARKER_FILE))
    };
    if let Err(e) = write() {
        eprintln!("mezkaa: could not write the crash marker: {e}");
    }
}

/// Remove the marker (a deliberate halt or quit). Absent is fine.
pub fn clear_active(dir: &Path) {
    let p = dir.join(MARKER_FILE);
    if let Err(e) = std::fs::remove_file(&p) {
        if e.kind() != std::io::ErrorKind::NotFound {
            // A directory squatting on the name, say.
            let _ = std::fs::remove_dir_all(&p);
        }
    }
}

/// Read and remove the marker. A corrupt or unreadable one counts as absent
/// (removed, one log line); this never panics.
pub fn take_active(dir: &Path) -> Option<ActiveRun> {
    let p = dir.join(MARKER_FILE);
    if !p.exists() {
        return None;
    }
    let parsed = std::fs::read_to_string(&p)
        .map_err(|e| e.to_string())
        .and_then(|t| serde_json::from_str::<ActiveRun>(&t).map_err(|e| e.to_string()));
    clear_active(dir);
    match parsed {
        Ok(r) => Some(r),
        Err(e) => {
            eprintln!("mezkaa: ignored an unreadable crash marker: {e}");
            None
        }
    }
}

/// Read the marker and leave it (the launch's answer pump looks whether a
/// crash resume is coming). A missing or unreadable one is `None`.
pub fn peek_active(dir: &Path) -> Option<ActiveRun> {
    serde_json::from_str(&std::fs::read_to_string(dir.join(MARKER_FILE)).ok()?).ok()
}

/// The session end guard's marker step: any halt, Stop included, clears it.
pub fn end_session_cleanup(dir: &Path) {
    clear_active(dir);
}

/// The incident for a run a crash or power loss interrupted.
pub fn write_crash_incident(root: &Path, session: &str, outcome: &str) -> Option<PathBuf> {
    let text = format!(
        "# Mezkaa stopped unexpectedly\n\n## What happened\n\nMezkaa stopped unexpectedly (crash or power loss) during session {session}; {outcome}.\n\n## What Mezkaa tried\n\n- Saved unfinished worktree work.\n\n## Why nothing else could be done\n\nThe process ended without a chance to stop cleanly.\n\n## What you need to do\n\n- If the run restarted, nothing; press Stop if you do not want that. If it says it is not resuming, press ▶ to start again.\n"
    );
    write_report(root, INCIDENTS_DIR, &format!("{}-crash-{}.md", unix_ms(), sanitize(session)), &text)
}

fn field(ev: &TimelineEvent, key: &str) -> String {
    ev.detail.get(key).and_then(|v| v.as_str()).unwrap_or("").to_string()
}

/// The session's summary (pure): the plan, PRs opened and those that did not
/// open (`pr_failed`, `pr_skipped`), stories ready for test, parked
/// stories with links to their incidents (`incident` events), and what the
/// Orchestrator did (splits and inferred dependencies from `plan`; grants and
/// repairs from `recovery`; `decision`s).
pub fn render_run_summary(session: &str, events: &[TimelineEvent], board: &[StoryLoop]) -> String {
    let mut start: Vec<String> = Vec::new();
    let mut span: Option<(u64, u64)> = None;
    for ev in events.iter().filter(|e| e.kind == "start_step") {
        let secs = ev.detail.get("secs").and_then(|v| v.as_u64()).unwrap_or(0);
        start.push(format!("{}: {}", field(ev, "label"), crate::start_steps::duration_text(secs)));
        let since = ev.ts_ms / 1000;
        span = Some((span.map_or(since, |(first, _)| first), since + secs));
    }
    if let Some((first, end)) = span {
        start.push(format!("total: {}", crate::start_steps::duration_text(end.saturating_sub(first))));
    }
    let mut plan = Vec::new();
    let mut prs = Vec::new();
    let mut not_opened = Vec::new();
    let mut actions = Vec::new();
    for ev in events {
        let reason = field(ev, "reason");
        let story = ev.story.clone().unwrap_or_default();
        match ev.kind.as_str() {
            "plan" => {
                plan.extend(reason.lines().filter(|l| !l.trim().is_empty()).map(String::from));
                actions.extend(reason.lines().filter(|l| !l.trim().is_empty()).map(|l| format!("plan: {l}")));
            }
            "plan_rejected" => plan.push(format!("No plan was applied: {reason}")),
            "pr_opened" => {
                let unchanged = ev.detail.get("unchanged").and_then(|v| v.as_bool()) == Some(true);
                let updated = if unchanged {
                    ", unchanged"
                } else if field(ev, "verdict") == "updated" {
                    ", updated"
                } else {
                    ""
                };
                prs.push(format!("{} ({}{}): {}", field(ev, "feature"), reason, updated, field(ev, "url")))
            }
            "pr_failed" => {
                let feature = field(ev, "feature");
                let link = events
                    .iter()
                    .find(|e| e.kind == "incident" && e.story.is_none() && field(e, "feature") == feature)
                    .map(|e| format!(" (incident: {})", field(e, "path")))
                    .unwrap_or_default();
                not_opened.push(format!("{feature}: {reason}{link}"));
            }
            "pr_skipped" => not_opened.push(format!("{} (skipped): {reason}", field(ev, "feature"))),
            "recovery"
                if reason.starts_with("orchestrator:")
                    || reason == "consult the Orchestrator"
                    || reason.ends_with("→ consult the Orchestrator") =>
            {
                actions.push(format!("{story}: {reason}"));
            }
            "decision" => {
                let flagged = if reason == "flagged" { ", flagged for review" } else { "" };
                actions.push(format!("{story}: decided ({}{flagged})", field(ev, "verdict")));
            }
            _ => {}
        }
    }
    let ready: Vec<String> = events
        .iter()
        .filter(|e| e.kind == "ready_for_test")
        .filter_map(|e| e.story.as_deref())
        .map(|id| match board.iter().find(|l| l.id == id) {
            Some(l) => format!("{} {}", l.id, l.title),
            None => id.to_string(),
        })
        .collect();
    let parked: Vec<String> = board
        .iter()
        .filter_map(|l| {
            let Phase::Parked(r) = &l.phase else { return None };
            let (head, _, _) = split_attempts(r);
            let link = events
                .iter()
                .rev()
                .find(|e| e.kind == "incident" && e.story.as_deref() == Some(l.id.as_str()))
                .map(|e| format!(" (incident: {})", field(e, "path")))
                .unwrap_or_default();
            Some(format!("{} {}: {head}{link}", l.id, l.title))
        })
        .collect();
    format!(
        "# Run summary: session {session}\n\n## Start\n\n{}\n## The plan\n\n{}\n## PRs opened\n\n{}\n## PRs that did not open\n\n{}\n## Ready for test\n\n{}\n## Parked stories\n\n{}\n## What the Orchestrator did\n\n{}",
        bullets(&start, "not recorded"),
        bullets(&plan, "no plan"),
        bullets(&prs, "none"),
        bullets(&not_opened, "none"),
        bullets(&ready, "none"),
        bullets(&parked, "none"),
        bullets(&actions, "nothing"),
    )
}

/// Write `<root>/.mezkaa/runs/<session>.md`.
pub fn write_run_summary(root: &Path, session: &str, text: &str) -> Option<PathBuf> {
    write_report(root, RUNS_DIR, &format!("{}.md", sanitize(session)), text)
}

/// `Ok(canonical path)` only when `requested` is a real file strictly inside
/// `<root>/.mezkaa/incidents` or `<root>/.mezkaa/runs`. Both sides are
/// canonicalised, so `..` and symlinks out of those directories are refused.
pub fn check_report_path(root: &Path, requested: &str) -> Result<PathBuf, String> {
    let refused = || "that file is not an incident or run report".to_string();
    let req = Path::new(requested).canonicalize().map_err(|_| refused())?;
    for dir in [INCIDENTS_DIR, RUNS_DIR] {
        if let Ok(allowed) = root.join(dir).canonicalize() {
            if req.starts_with(&allowed) && req != allowed {
                return Ok(req);
            }
        }
    }
    Err(refused())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mezkaa_inc_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn sl(id: &str, phase: Phase) -> StoryLoop {
        StoryLoop {
            id: id.into(), title: format!("title {id}"), file: String::new(), components: vec![], depends_on: vec![],
            priority: 1, order: 0, phase, iter: 0, author: None, prior_status: "ready".into(), decisions: 0,
            continuation: None, feature: String::new(), stacked_on: vec![], retry: Default::default(),
            attempts: vec![], avoid_engine: None, fix_issues: vec![], judge_pending: None, repairs: vec![],
            grants: vec![], consult_pending: None, spent_secs: 0, spent_usd: 0.0, findings: vec![], subagent: None,
            plan_rank: None, inferred: vec![], alone: false, conflicts: vec![], assigned_author: None,
            assigned_reviewer: None, merge_feature: false, consult_retried: false, owner_note: None, swap_engine: None, answer_grant: None, waiting_on: vec![], answered: false, feedback_round: None, shots: vec![],
        }
    }

    fn ev(kind: &str, story: Option<&str>, detail: serde_json::Value) -> TimelineEvent {
        TimelineEvent::now(kind, story.map(String::from), None, detail)
    }

    fn run(g: i64) -> ActiveRun {
        ActiveRun { group_id: g, session: "20260101-000000".into(), started_ms: 42, resumed: false, selection: None }
    }

    #[test]
    fn marker_round_trip_and_take_removes_it() {
        let d = tmp("marker");
        assert_eq!(take_active(&d), None);
        mark_active(&d, &run(7));
        assert!(d.join("active-run.json").exists());
        assert!(!d.join("active-run.json.tmp").exists(), "the temp file is renamed away");
        assert_eq!(take_active(&d), Some(run(7)));
        assert!(!d.join("active-run.json").exists());
        assert_eq!(take_active(&d), None);
    }

    #[test]
    fn corrupt_marker_is_absent_and_removed() {
        let d = tmp("marker_bad");
        std::fs::write(d.join("active-run.json"), "{ not json").unwrap();
        assert_eq!(take_active(&d), None);
        assert!(!d.join("active-run.json").exists());
        // A directory where the file should be is unreadable: still no panic.
        std::fs::create_dir_all(d.join("active-run.json")).unwrap();
        assert_eq!(take_active(&d), None);
    }

    #[test]
    fn a_resume_that_crashed_again_quickly_is_not_resumed() {
        let mut r = run(1);
        r.started_ms = 1_000_000;
        assert!(should_resume(&r, 1_000_000 + 3_600_000), "a plain crash resumes");
        r.resumed = true;
        assert!(!should_resume(&r, 1_000_000 + 9 * 60_000), "crash loop: died within 10 minutes");
        assert!(should_resume(&r, 1_000_000 + 3 * 3_600_000), "a second power cut hours later resumes");
        // An old marker without the field reads as not resumed.
        let old: ActiveRun = serde_json::from_str(r#"{"group_id":1,"session":"s","started_ms":5}"#).unwrap();
        assert!(!old.resumed);
    }

    #[test]
    fn active_run_round_trips_selection_and_old_marker_parses() {
        let d = tmp("marker_sel");
        let mut r = run(4);
        r.selection = Some(vec!["S-1".into(), "S-3".into()]);
        mark_active(&d, &r);
        assert_eq!(take_active(&d), Some(r), "the selection survives the restart");
        // A marker written before selections existed reads as every ready story.
        let old: ActiveRun =
            serde_json::from_str(r#"{"group_id":1,"session":"s","started_ms":5,"resumed":true}"#).unwrap();
        assert_eq!(old.selection, None);
        assert!(old.resumed);
    }

    #[test]
    fn clean_end_clears_the_marker() {
        let d = tmp("marker_end");
        mark_active(&d, &run(1));
        end_session_cleanup(&d);
        assert_eq!(take_active(&d), None);
        end_session_cleanup(&d); // idempotent
    }

    #[test]
    fn peeking_at_the_marker_leaves_it() {
        let d = tmp("marker_peek");
        assert_eq!(peek_active(&d), None);
        mark_active(&d, &run(1));
        assert_eq!(peek_active(&d), Some(run(1)));
        assert_eq!(take_active(&d), Some(run(1)), "still there for the resume");
    }

    #[test]
    fn crash_incident_names_the_session() {
        let root = tmp("crash_inc");
        let p = write_crash_incident(&root, "sess-1", "unfinished work was saved and the run restarts now").unwrap();
        assert!(p.starts_with(root.join(".mezkaa/incidents")));
        let t = std::fs::read_to_string(p).unwrap();
        assert!(t.contains("Mezkaa stopped unexpectedly (crash or power loss) during session sess-1"), "{t}");
        assert!(t.contains("the run restarts now"), "{t}");
        assert!(t.contains("## What Mezkaa tried\n\n- Saved unfinished worktree work.\n"), "{t}");
        assert!(!t.contains("requeued"), "nothing is requeued any more: {t}");
    }

    #[test]
    fn run_summary_includes_finalize_consults() {
        let events = vec![
            ev("recovery", Some("S1"), serde_json::json!({"reason": "finalize: merge conflict in a.rs → consult the Orchestrator"})),
            ev("recovery", Some("S2"), serde_json::json!({"reason": "author/claude: permission denied: X → consult the Orchestrator"})),
            ev("recovery", Some("S3"), serde_json::json!({"reason": "restart 2"})),
        ];
        let t = render_run_summary("s", &events, &[]);
        assert!(t.contains("S1: finalize: merge conflict in a.rs → consult the Orchestrator"), "{t}");
        assert!(t.contains("S2: author/claude: permission denied: X → consult the Orchestrator"), "{t}");
        assert!(!t.contains("restart 2"), "{t}");
    }

    #[test]
    fn story_incident_has_all_four_sections() {
        let root = tmp("story");
        let tried = vec!["14:02 author/claude: crashed → restart 1".to_string()];
        let options = vec!["Set the story back to Ready to retry".to_string()];
        let p = write_story_incident(&root, &StoryIncident { story: "S/1 x", title: "Login", reason: "permission denied: Bash", why: "a real security prompt", tried: &tried, decisions: &[], options: &options }).unwrap();
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        assert!(name.ends_with("-S_1_x.md"), "{name}");
        assert!(p.starts_with(root.join(".mezkaa/incidents")));
        let t = std::fs::read_to_string(&p).unwrap();
        for h in ["## What happened", "## What Mezkaa tried", "## Why nothing else could be done", "## What you need to do"] {
            assert!(t.contains(h), "{h} in {t}");
        }
        assert!(t.contains("permission denied: Bash") && t.contains("restart 1"));
        assert!(t.contains("a real security prompt") && t.contains("Set the story back to Ready to retry"));
        // Rule parks get their fixed line.
        for (reason, line) in [
            ("story spend limit ($5.00) reached", "a guardrail you set"),
            ("Orchestrator unavailable: x", "the Orchestrator could not be reached"),
            ("decision cap reached", "the worker kept asking for decisions"),
        ] {
            assert!(render_story_incident(&StoryIncident { story: "S", title: "t", reason: reason, why: "", tried: &[], decisions: &[], options: &[] }).contains(line), "{reason}");
        }
    }

    #[test]
    fn a_stuck_review_report_names_the_decisions_and_why_it_stopped() {
        let tried = vec!["1 fix round".to_string(), "14:31 orchestrator: repair → Rename the fixtures".to_string()];
        let decisions = vec![
            "Q: Two states or three? → Two (assumption ⚠️ NEEDS REVIEW)".to_string(),
            "Q: Which name? → (parked — needs human) (rule)".to_string(),
        ];
        let options = crate::timeline::options_for("review/checks still failing after 1 fix round: check `x` failed (exit 1)");
        let md = render_story_incident(&StoryIncident { story: "S-1", title: "A title", reason: "review/checks still failing after 1 fix round: check `x` failed (exit 1)", why: "", tried: &tried, decisions: &decisions, options: &options });
        assert!(md.contains("## What Mezkaa tried\n\n- 1 fix round\n- 14:31 orchestrator: repair → Rename the fixtures\n"), "{md}");
        assert!(md.contains("## Decisions made for this story\n\n- Q: Two states or three? → Two (assumption ⚠️ NEEDS REVIEW)\n\n## Why nothing else could be done\n\nThe fix rounds allowed under Limits are used up, and the Orchestrator has no repair left for this problem.\n"), "{md}");
        assert!(!md.contains("Which name?"), "a park entry is not a decision");
        assert!(md.contains("## What you need to do\n\n- See what is still failing above, then edit the story or fix the check\n- Set the story back to Ready to try again\n"), "{md}");
        // no decisions, and only a park entry: no section at all
        for d in [vec![], vec![decisions[1].clone()]] {
            let md = render_story_incident(&StoryIncident { story: "S-1", title: "A title", reason: "recurring review finding: x", why: "", tried: &[], decisions: &d, options: &options });
            assert!(!md.contains("Decisions made"), "{md}");
            assert!(md.contains("The same finding came back after a fix, so another round would repeat it."), "{md}");
        }
        // an Orchestrator's own why still wins
        assert!(render_story_incident(&StoryIncident { story: "S", title: "T", reason: "review/checks still failing after 1 fix round", why: "its own why", tried: &[], decisions: &[], options: &[] }).contains("\n\nits own why\n"));
    }

    #[test]
    fn a_written_report_with_decisions_still_gives_its_first_todo() {
        let root = tmp("decisions_todo");
        let decisions = vec!["Q: Two states or three? → Two (assumption)".to_string()];
        let reason = "review/checks still failing after 1 fix round: check `x` failed";
        let options = crate::timeline::options_for(reason);
        let p = write_story_incident(&root, &StoryIncident { story: "S", title: "t", reason: reason, why: "", tried: &[], decisions: &decisions, options: &options }).unwrap();
        let dir = root.join(".mezkaa/incidents");
        let stories = vec![crate::stories::ParsedStory {
            frontmatter: crate::stories::Frontmatter {
                id: "S".into(),
                title: "t".into(),
                status: Some("needs_human".into()),
                ..Default::default()
            },
            body: String::new(),
            file: "S.md".into(),
            error: None,
        }];
        let items = crate::attention::derive(&stories, None, &dir);
        assert_eq!(items[0].what_to_do, "See what is still failing above, then edit the story or fix the check", "{p:?}");
    }

    #[test]
    fn incidents_and_runs_are_git_excluded() {
        let root = tmp("exclude");
        std::fs::create_dir_all(root.join(".git/info")).unwrap();
        write_story_incident(&root, &StoryIncident { story: "S", title: "t", reason: "r", why: "", tried: &[], decisions: &[], options: &[] }).unwrap();
        write_run_summary(&root, "20260101-000000", "x").unwrap();
        let ex = std::fs::read_to_string(root.join(".git/info/exclude")).unwrap();
        assert!(ex.lines().any(|l| l == ".mezkaa/incidents/") && ex.lines().any(|l| l == ".mezkaa/runs/"), "{ex}");
    }

    #[test]
    fn run_incident_only_for_real_stops() {
        let root = tmp("run");
        let board = vec![sl("A", Phase::MachineHeld { component: "app".into(), reason: "no JDK".into() })];
        assert!(write_run_incident(&root, "s1", "drained", &board, None).is_none());
        assert!(write_run_incident(&root, "s1", "stopped", &board, None).is_none());
        let p = write_run_incident(&root, "s1", "machine_not_ready", &board, None).unwrap();
        let t = std::fs::read_to_string(p).unwrap();
        assert!(t.contains("no JDK") && t.contains("## What you need to do"), "{t}");
        for h in ["wall_clock", HALT_ENGINES_NEED_LOGIN] {
            assert!(write_run_incident(&root, "s1", h, &board, None).is_some(), "{h}");
        }
    }

    #[test]
    fn an_old_budget_halt_is_not_a_real_stop_and_no_incident_says_cost_limit() {
        let root = tmp("run_budget");
        let board = vec![sl("A", Phase::Ready)];
        assert!(!is_real_stop("budget"));
        assert!(write_run_incident(&root, "s1", "budget", &board, None).is_none());
        for h in ["wall_clock", "machine_not_ready", HALT_ENGINES_NEED_LOGIN] {
            let t = render_run_incident("s1", h, &board, None).unwrap();
            assert!(!t.to_lowercase().contains("cost limit") && !t.contains("budget"), "{h}: {t}");
        }
        let t = render_run_incident("s1", "wall_clock", &board, None).unwrap();
        assert!(t.contains("Limits in Settings") && !t.contains("first component"), "{t}");
    }

    #[test]
    fn run_incident_names_the_network_when_offline() {
        let root = tmp("run_offline");
        let since = 1_792_000_000;
        let off = OfflineSince { since, reason: "offline: API unreachable after 10 retries".into() };
        let waiting = sl("A", Phase::Waiting { step: crate::keepalive::Step::Author, until: since + 900, reason: off.reason.clone() });
        let board = vec![waiting];
        {
            let halt = "wall_clock";
            let t = render_run_incident("s1", halt, &board, Some(&off)).unwrap();
            let why = t.split("## Why nothing else could be done").nth(1).unwrap();
            let why = why.split("## What you need to do").next().unwrap();
            assert!(why.contains("network or the engine's API was unreachable"), "{halt}: {t}");
            assert!(why.contains(&format!("since {}", crate::outcome::local_hhmm(since))), "{halt}: {t}");
            assert!(why.contains("offline: API unreachable after 10 retries"), "{halt}: {t}");
            assert!(why.contains("no story was parked for it"), "{halt}: {t}");
            let todo = t.split("## What you need to do").nth(1).unwrap();
            assert!(todo.contains("Check your internet connection") && todo.contains("press ▶"), "{halt}: {t}");
            assert!(todo.contains("pick up where they stopped"), "{halt}: {t}");
            // The guardrail that stopped it is still named.
            assert!(t.contains(&format!("(halt: {halt})")), "{t}");
            assert!(t.contains("A title A: waiting, offline: API unreachable"), "the waiting story is listed: {t}");
        }
        // Without an outage, or on another halt, the wording is unchanged.
        let plain = render_run_incident("s1", "wall_clock", &board, None).unwrap();
        assert!(!plain.contains("unreachable since"), "{plain}");
        let login = render_run_incident("s1", HALT_ENGINES_NEED_LOGIN, &board, Some(&off)).unwrap();
        assert!(!login.contains("network or the engine's API"), "{login}");
        assert!(write_run_incident(&root, "s1", "stopped", &board, Some(&off)).is_none(), "a Stop writes no incident");
        let p = write_run_incident(&root, "s1", "wall_clock", &board, Some(&off)).unwrap();
        assert!(std::fs::read_to_string(p).unwrap().contains("unreachable since"));
    }

    #[test]
    fn run_summary_lists_prs_parks_and_orchestrator_actions() {
        let events = vec![
            ev("plan", None, serde_json::json!({"reason": "Plan: 2 stories\nsplit S3 into S3a, S3b\nS2 depends on S1 (inferred)"})),
            ev("pr_opened", None, serde_json::json!({"feature": "login", "reason": "app", "url": "https://x/pr/1"})),
            ev("pr_opened", None, serde_json::json!({"feature": "Maps", "reason": "app", "verdict": "updated", "url": "https://x/pr/2"})),
            ev("pr_opened", None, serde_json::json!({"feature": "Pay", "reason": "app", "verdict": "updated", "unchanged": true, "url": "https://x/pr/3"})),
            ev("recovery", Some("S1"), serde_json::json!({"reason": "orchestrator: granted write /Users/t/.konan → retry"})),
            ev("recovery", Some("S1"), serde_json::json!({"reason": "restart 1"})),
            ev("recovery", Some("S4"), serde_json::json!({"reason": "orchestrator: repair → fix the lockfile"})),
            ev("decision", Some("S2"), serde_json::json!({"verdict": "spec-derived", "reason": "flagged"})),
            ev("incident", Some("S5"), serde_json::json!({"path": "/r/.mezkaa/incidents/1-S5.md"})),
            ev("ready_for_test", Some("S1"), serde_json::json!({})),
        ];
        let board = vec![
            sl("S1", Phase::InReview),
            sl("S6", Phase::InReview),
            sl("S5", Phase::Parked("permission denied: X. Why: outside. Attempts: a".into())),
        ];
        let t = render_run_summary("sess", &events, &board);
        for want in [
            "split S3 into S3a, S3b", "S2 depends on S1 (inferred)", "login (app): https://x/pr/1", "Maps (app, updated): https://x/pr/2", "Pay (app, unchanged): https://x/pr/3", "S1 title S1",
            "S5 title S5: permission denied: X (incident: /r/.mezkaa/incidents/1-S5.md)",
            "S1: orchestrator: granted write /Users/t/.konan → retry", "S4: orchestrator: repair → fix the lockfile",
            "S2: decided (spec-derived, flagged for review)",
        ] {
            assert!(t.contains(want), "missing {want:?} in:\n{t}");
        }
        assert!(!t.contains("restart 1"), "plain restarts are not Orchestrator actions");
        assert!(!t.contains("S6 title S6"), "only stories made ready for test this session are listed:\n{t}");
        let root = tmp("summary");
        let p = write_run_summary(&root, "sess", &t).unwrap();
        assert_eq!(p, root.join(".mezkaa/runs/sess.md"));
    }

    #[test]
    fn run_summary_starts_with_the_start_steps() {
        use crate::timeline::TimelineEvent as T;
        let events = vec![
            T::start_step("engine sign-in", 100, 56),
            T::start_step("GitHub and tools", 156, 5),
            T::start_step("checks on the base", 161, 50),
            T::start_step("planning", 211, 12),
        ];
        let t = render_run_summary("s", &events, &[]);
        assert!(
            t.contains("## Start\n\n- engine sign-in: 56 s\n- GitHub and tools: 5 s\n- checks on the base: 50 s\n- planning: 12 s\n- total: 2 min 3 s\n"),
            "{t}"
        );
        assert!(t.find("## Start").unwrap() < t.find("## The plan").unwrap(), "{t}");
        let none = render_run_summary("s", &[], &[]);
        assert!(none.contains("## Start\n\n- not recorded\n"), "{none}");
    }

    #[test]
    fn a_pr_that_did_not_open_gets_an_incident_and_a_notification() {
        let root = tmp("pr_failed");
        let reason = "app: gh pr create failed: HTTP 401: Bad credentials (https://api.github.com/graphql)";
        let (path, n) = report_pr_failed(&root, "Trips", reason, false);
        let path = path.expect("an incident is written");
        assert!(path.starts_with(root.join(".mezkaa/incidents")), "{}", path.display());
        let t = std::fs::read_to_string(&path).unwrap();
        for h in ["## What happened", "## What Mezkaa tried", "## Why nothing else could be done", "## What you need to do"] {
            assert!(t.contains(h), "{h} in {t}");
        }
        assert!(t.contains("Trips") && t.contains(reason), "{t}");
        assert!(t.contains("gh auth login"), "an expired gh login says how to fix it: {t}");
        assert!(t.contains("in_review"), "its stories stay in review: {t}");
        assert_eq!(n.report.as_deref(), Some(path.to_string_lossy().as_ref()));
        let stored = crate::timeline::list_notifications(&root);
        assert_eq!(stored.len(), 1);
        assert!(stored[0].title.contains("Trips") && stored[0].reason == reason, "{:?}", stored[0]);
        assert_eq!(stored[0].report, n.report);
        // Other reasons get their own advice.
        assert!(render_pr_incident("Maps", "waits for feature/trips, whose delivery failed", false).contains("feature/trips"));
        assert!(render_pr_incident("Maps", "feature dependency cycle: a → b → a", false).contains("depends_on"));
        assert!(render_pr_incident("Maps", "something odd", false).contains("press ▶"));
        assert!(render_pr_incident("Maps", "something odd", false).starts_with("# Incident: the PR for Maps did not open\n"));
        // A feature that already has a PR: the update failed, and the titles say so.
        let root = tmp("pr_failed_update");
        let (path, n) = report_pr_failed(&root, "Trips", "app: push failed", true);
        assert_eq!(n.title, "The PR for Trips was not updated");
        let t = std::fs::read_to_string(path.unwrap()).unwrap();
        assert!(t.starts_with("# Incident: the PR for Trips was not updated\n"), "{t}");
        assert_eq!(crate::timeline::notice_feature(&n).as_deref(), Some("Trips"));
    }

    #[test]
    fn run_summary_lists_prs_that_did_not_open() {
        let events = vec![
            ev("pr_failed", None, serde_json::json!({"feature": "Trips", "reason": "app: gh pr create failed: HTTP 401"})),
            ev("incident", None, serde_json::json!({"path": "/r/.mezkaa/incidents/1-pr-Trips.md", "feature": "Trips"})),
            ev("pr_skipped", None, serde_json::json!({"feature": "Maps", "reason": "api: no changes to deliver"})),
            ev("pr_opened", None, serde_json::json!({"feature": "Maps", "reason": "app", "url": "https://x/pr/2"})),
        ];
        let t = render_run_summary("s", &events, &[]);
        let section = t.split("## PRs that did not open").nth(1).expect("the section").split("\n## ").next().unwrap();
        assert!(section.contains("Trips: app: gh pr create failed: HTTP 401 (incident: /r/.mezkaa/incidents/1-pr-Trips.md)"), "{section}");
        assert!(section.contains("Maps (skipped): api: no changes to deliver"), "{section}");
        assert!(!section.contains("https://x/pr/2"), "{section}");
        let empty = render_run_summary("s", &[], &[]);
        assert!(empty.contains("## PRs that did not open\n\n- none\n"), "{empty}");
    }

    #[test]
    fn read_report_refuses_paths_outside_reports() {
        let root = tmp("read");
        let inc = write_story_incident(&root, &StoryIncident { story: "S", title: "t", reason: "r", why: "", tried: &[], decisions: &[], options: &[] }).unwrap();
        let sum = write_run_summary(&root, "s", "x").unwrap();
        std::fs::write(root.join("secret.txt"), "s").unwrap();
        std::fs::write(root.join(".mezkaa/config.toml"), "c").unwrap();
        assert!(check_report_path(&root, &inc.to_string_lossy()).is_ok());
        assert!(check_report_path(&root, &sum.to_string_lossy()).is_ok());
        for bad in [
            root.join("secret.txt"),
            root.join(".mezkaa/config.toml"),
            root.join(".mezkaa/incidents/../config.toml"),
            root.join(".mezkaa/incidents/../../secret.txt"),
            root.join(".mezkaa/incidents"),
            root.join(".mezkaa/incidents/missing.md"),
        ] {
            assert!(check_report_path(&root, &bad.to_string_lossy()).is_err(), "{}", bad.display());
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("secret.txt"), root.join(".mezkaa/runs/link.md")).unwrap();
            assert!(check_report_path(&root, &root.join(".mezkaa/runs/link.md").to_string_lossy()).is_err());
        }
    }
}
