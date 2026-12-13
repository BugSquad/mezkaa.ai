//! Layer 3 — the Judge: a deterministic, project-scoped autopilot over a
//! component group's stories. Pure decision logic (`Planner`/`RulePlanner`) is
//! unit-tested without processes; the session loop drives Layer 2's runtime.
//! When a story parks, the run also decides what the park's notice offers
//! (`park_offer`: the path "Allow once" would allow, the engines "Use …
//! instead" would offer, the tickets it waits for) and puts it on the
//! `parked` event. An accepted answer to a park is applied to the board by
//! the pure `apply_answer` (the ticket and the tickets parked only because of
//! it go back to `Ready`, afresh); the answer stays on the loop until the
//! ticket parks again or reaches review (`clear_answer`). While a "Use …
//! instead" answer is in force, every engine pick for that ticket (author,
//! fix, their restarts, a recovery switch, the review, the health view)
//! follows its `swap_engine`, not the run's roles.
//! A feedback ticket's loop carries its screenshots (`StoryLoop::shots`,
//! given at Start): its author, fix and review prompts name them as the
//! engine can see them (`shots_block`, `Sees`), a codex run gets them
//! attached (`attached_files`), a claude review may read them
//! (`review_run_argv`); and its author run that changed nothing parks with
//! the worker's words (`park_if_nothing_changed`).

use crate::config::KeepAlive;
use crate::git::GitOps;
use crate::intervention::{Blocker, BlockerKind, Intervention};
use crate::keepalive::{Fleet, Pacing, RetryState, Step};
use crate::outcome::{RateLimitInfo, WorkerOutcome};
use crate::stories::ParsedStory;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The reviewer's machine-readable verdict, parsed from the run's transcript.
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    Pass,
    Fail(Vec<String>),
}

/// Split a `- ` bullet into (is_minor, text): a leading `[minor]` marks a
/// minor note, `[blocking]` (stripped) or no tag at all is blocking.
fn classify_bullet(raw: &str) -> (bool, String) {
    let t = raw.trim_start_matches('-').trim();
    // Walk the leading run of tags; `[scope]` is always blocking.
    fn strip<'a>(s: &'a str, tag: &str) -> Option<&'a str> {
        s.get(..tag.len()).filter(|h| h.eq_ignore_ascii_case(tag)).map(|_| s[tag.len()..].trim_start())
    }
    let mut rest = t;
    let (mut minor, mut scope) = (false, false);
    loop {
        if let Some(r) = strip(rest, "[minor]") {
            minor = true;
            rest = r;
        } else if let Some(r) = strip(rest, "[blocking]") {
            rest = r;
        } else if let Some(r) = strip(rest, "[scope]") {
            scope = true;
            rest = r;
        } else {
            break;
        }
    }
    if scope {
        (false, format!("{}{}", crate::scope::SCOPE_TAG, rest.trim()))
    } else {
        (minor, rest.trim().to_string())
    }
}

/// Parse the reviewer's output into a verdict plus minor notes. Convention
/// (`REVIEW_REPLY_ORDER`): the reply finishes with one line `VERDICT: PASS` or
/// `VERDICT: FAIL`, then its `- ` bullets, each prefixed `[blocking]` or `[minor]`. We take the LAST
/// `VERDICT:` line. `Fail` carries blocking issues only; an unprefixed bullet
/// counts as blocking; a FAIL with no blocking bullet is a Pass whose notes are
/// returned. A PASS is a Pass with its minor notes, unless a `[scope]` bullet
/// (always blocking, even tagged `[minor]`) follows the verdict: then it is a
/// `Fail` carrying the scope bullets only (Ruling F3). Missing/garbled ->
/// conservative `Fail` carrying the last few non-empty lines so the fix run
/// still gets context. When no bullet follows the last verdict line, the last
/// contiguous bullet block above it is read instead (I8).
pub fn parse_review(output: &str) -> (Verdict, Vec<String>) {
    let lines: Vec<&str> = output.lines().collect();
    let last_verdict = lines
        .iter()
        .rposition(|l| l.trim().to_uppercase().starts_with("VERDICT:"));
    match last_verdict {
        Some(i) => {
            let val = lines[i].trim()[8..].trim().to_uppercase();
            let mut blocking = Vec::new();
            let mut minor = Vec::new();
            let mut bullets: Vec<&str> =
                lines[i + 1..].iter().map(|l| l.trim()).filter(|l| l.starts_with('-')).collect();
            if bullets.is_empty() {
                // None after the verdict: take the last contiguous bullet block above
                // it (blank lines may sit between bullets; any other line ends it).
                for l in lines[..i].iter().rev().map(|l| l.trim()) {
                    if l.is_empty() {
                        continue;
                    }
                    if !l.starts_with('-') {
                        break;
                    }
                    bullets.push(l);
                }
                bullets.reverse();
            }
            for l in bullets {
                let (is_minor, text) = classify_bullet(l);
                if text.is_empty() {
                    continue;
                }
                if is_minor { minor.push(text) } else { blocking.push(text) }
            }
            if val.starts_with("PASS") {
                // A scope finding is never waved through by a PASS (Ruling F3).
                let scope: Vec<String> = blocking.into_iter().filter(|b| crate::scope::is_scope(b)).collect();
                if !scope.is_empty() {
                    return (Verdict::Fail(scope), minor);
                }
                return (Verdict::Pass, minor);
            }
            if blocking.is_empty() {
                if minor.is_empty() {
                    return (
                        Verdict::Fail(vec!["reviewer reported FAIL without itemized issues".into()]),
                        minor,
                    );
                }
                return (Verdict::Pass, minor);
            }
            (Verdict::Fail(blocking), minor)
        }
        None => {
            let tail: Vec<String> = lines
                .iter()
                .rev()
                .map(|l| l.trim())
                .filter(|l| !l.is_empty())
                .take(3)
                .map(|l| l.to_string())
                .collect();
            (
                Verdict::Fail(if tail.is_empty() {
                    vec!["reviewer produced no parseable verdict".into()]
                } else {
                    tail
                }),
                Vec::new(),
            )
        }
    }
}

/// The verdict half of `parse_review`.
pub fn parse_verdict(output: &str) -> Verdict {
    parse_review(output).0
}

pub(crate) fn issue_words(s: &str) -> HashSet<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() > 3)
        .map(str::to_string)
        .collect()
}

/// The current issues that repeat a previous one: word-set Jaccard similarity
/// >= 0.6 to some previous issue, after lowercasing and dropping punctuation
/// and words of <= 3 letters (the brief says 2, but its own example scores
/// 4/7 = 0.57 at 2 and 4/5 = 0.8 at 3).
pub fn recurring(prev: &[String], cur: &[String]) -> Vec<String> {
    let prev_sets: Vec<HashSet<String>> = prev.iter().map(|p| issue_words(p)).collect();
    cur.iter()
        .filter(|c| {
            let cs = issue_words(c);
            prev_sets.iter().any(|ps| {
                let union = cs.union(ps).count();
                union > 0 && cs.intersection(ps).count() as f64 / union as f64 >= 0.6
            })
        })
        .cloned()
        .collect()
}

/// The QC phase's result. `Fail` carries findings that feed the same fix loop as
/// reviewer issues; `Unavailable` means nothing an engine could fix (no emulator,
/// bad Figma credentials, a story with broken design metadata), so it parks the
/// story without spending an iteration.
#[derive(Clone, Debug, PartialEq)]
pub enum QcOutcome {
    Pass,
    Fail(Vec<String>),
    Unavailable(String),
}

/// The result of an author/fix run: `Completed` committed cleanly; `Question`
/// means the engine emitted a `NEEDS_DECISION` block instead of finishing
/// (the loop must route it to the Judge rather than treat it as done or
/// failed); `Errored` carries an infrastructure failure around the run (not a
/// git repo, worktree prep, commit); `ChecksFailed` means the
/// run committed but Mezkaa's own build/test checks then failed, carrying one
/// issue per failed check for the fix run. `Interrupted` is an engine-level
/// failure (stall, crash, rate limit, cancel, ...): `reap` hands it to
/// `keepalive::recover`, so the story waits, restarts, switches engine or parks.
/// `CantRun` means `component`'s checks can't run on this machine at all (a
/// machine problem, not the story's or the engine's): the story is held, and
/// so is every author/fix step of that component, until the user fixes the
/// machine and presses ▶. `component` must be the story's `components` entry
/// or the component root (holds compare them by `component_key`), never a
/// config display name.
#[derive(Clone, Debug, PartialEq)]
pub enum RunOutcome {
    Completed,
    Question(crate::decision::PendingDecision),
    Errored(String),
    ChecksFailed(Vec<String>),
    Interrupted(WorkerOutcome),
    CantRun { component: String, reason: String },
    /// The story parks with this reason (`settle_edit_run` parks it like an
    /// `Errored` run, but the engine and Mezkaa did their jobs): a second
    /// `SCOPE:` justification for a change the Judge ruled remove, a feedback
    /// author run that changed nothing, or a Codex worker that did not start
    /// because its worktree holds `.codex/config.toml` (`engine::codex_worker_gate`).
    Park(String),
    /// An author/fix run that completed (its work committed, Mezkaa's checks
    /// passed) but whose sandbox `blocks` refused a write to a path the
    /// Orchestrator could grant, `path` (the first such block's): it asks the
    /// Orchestrator for a grant instead of going on to review (Task 20). Only
    /// `settle_observed` and `edit_run` produce it, so a review or Judge run
    /// never does.
    GrantableRefusal { blocks: Vec<String>, path: PathBuf },
}

/// A permission blocker's detail for `blocks`: `classify`'s format for a
/// failed run's sandbox blocks, so a completed and a failed run's blocker
/// share one signature.
fn refusal_detail(blocks: &[String]) -> String {
    format!("sandbox blocked: {}", blocks.join("; "))
}

/// The timeline warning a completed run's sandbox `blocks` get.
fn sandbox_warning(blocks: &[String]) -> String {
    format!("warning: a command hit the sandbox: {}", blocks.join("; "))
}

/// The `GrantableRefusal` of a completed run whose sandbox `blocks` name a
/// grantable path its `writable` roots don't cover
/// (`intervention::grantable_refusals`), unless the story's `repairs` already
/// hold that blocker's signature (it had its round: the run goes ahead as
/// completed). Paths under `denied` (the run's root denies) never count. Pure: `home` and `tmp` come in.
fn completed_refusal(
    repairs: &[String],
    blocks: &[String],
    writable: &[PathBuf],
    denied: &[PathBuf],
    home: &Path,
    tmp: &Path,
) -> Option<RunOutcome> {
    let found = crate::intervention::grantable_refusals(blocks, writable, denied, home, tmp);
    let path = found.first()?.1.clone();
    let blocks: Vec<String> = found.into_iter().map(|(l, _)| l).collect();
    let signature = crate::intervention::signature(&BlockerKind::Permission, &refusal_detail(&blocks));
    (!repairs.contains(&signature)).then_some(RunOutcome::GrantableRefusal { blocks, path })
}

/// `edit_run`'s wiring after the engine run: a `GrantableRefusal` is held
/// aside and checked as `Completed`; a completed run with a `run_id` goes
/// through `checks`; then `justify` (the scope ruling); then `with_refusal`
/// decides whether the refusal stands. Returns the outcome and the warning
/// for a refusal that did not stand.
fn settle_checked(
    outcome: RunOutcome,
    run_id: Option<String>,
    checks: impl FnOnce(&str) -> RunOutcome,
    justify: impl FnOnce(RunOutcome) -> RunOutcome,
) -> (RunOutcome, Option<String>) {
    let (outcome, refusal) = match outcome {
        r @ RunOutcome::GrantableRefusal { .. } => (RunOutcome::Completed, Some(r)),
        other => (other, None),
    };
    let outcome = match (outcome, run_id) {
        (RunOutcome::Completed, Some(run_id)) => checks(&run_id),
        (other, _) => other,
    };
    with_refusal(justify(outcome), refusal)
}

/// An edit run's outcome after Mezkaa's checks (`outcome`) and the
/// `GrantableRefusal` its run settled to before them (`refusal`): the refusal
/// stands only when the checks passed (and no scope ruling or question
/// intervened); otherwise the checks' outcome stands and the refusal is the
/// returned warning, as for any completed run.
fn with_refusal(outcome: RunOutcome, refusal: Option<RunOutcome>) -> (RunOutcome, Option<String>) {
    match (outcome, refusal) {
        (RunOutcome::Completed, Some(r)) => (r, None),
        (other, Some(RunOutcome::GrantableRefusal { blocks, .. })) => (other, Some(sandbox_warning(&blocks))),
        (other, _) => (other, None),
    }
}

/// What one engine run cost: wall-clock seconds of the worker step and USD
/// (engine-reported when known, else estimated from tokens).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RunStats {
    pub secs: u64,
    pub usd: f64,
}

/// Classify a finished developer run: an explicit failure is `Errored`; a
/// `NEEDS_DECISION` block makes it a `Question`; anything else is `Completed`.
/// `ok` is whether the run committed without a typed error event.
pub fn classify_run(ok: bool, err: Option<String>, output: &str) -> RunOutcome {
    if !ok {
        return RunOutcome::Errored(err.unwrap_or_else(|| "run failed".into()));
    }
    match crate::decision::parse_needs_decision(output) {
        Some(p) => RunOutcome::Question(p),
        None => RunOutcome::Completed,
    }
}

/// Apply an edit run's `SCOPE:` justifications (spec §5.6) to its outcome.
/// Only a run whose checks returned `Completed` is read, so Mezkaa's checks
/// always ran first and a failing check wins over any justification. Then,
/// with `scope_issues` (the fix round's `[scope]` issues; an author run has
/// none) and the story's record from `load` (called only when the output
/// holds a justification), `scope::pick_justification` decides:
/// - `Route(j)` asks the Judge to keep or remove it: `Question(scope_decision(&j))`;
/// - `Repeat(f)` parks the story (the Judge already ruled remove);
/// - `None` leaves the run `Completed`.
pub(crate) fn justified_outcome(
    outcome: RunOutcome,
    output: &str,
    scope_issues: &[String],
    load: impl FnOnce() -> crate::scope::ScopeRecord,
) -> RunOutcome {
    if outcome != RunOutcome::Completed || scope_issues.is_empty() {
        return outcome;
    }
    let js = crate::scope::parse_justifications(output);
    if js.is_empty() {
        return outcome;
    }
    match crate::scope::pick_justification(&js, scope_issues, &load()) {
        crate::scope::Picked::Route(j) => RunOutcome::Question(crate::scope::scope_decision(&j)),
        crate::scope::Picked::Repeat(f) => {
            RunOutcome::Park(format!("second SCOPE justification for a change the Judge ruled remove: {f}"))
        }
        crate::scope::Picked::None => RunOutcome::Completed,
    }
}

/// Where a story sits in the review→fix loop. In-flight phases (`Authoring`,
/// `Reviewing`, `Fixing`, `Verifying`, `Resolving`, `Consulting`) each occupy
/// one concurrency slot.
#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    Ready,
    Authoring,
    Authored,
    Reviewing,
    Reviewed(Verdict),
    Fixing,
    Verifying,
    /// The Judge is actively resolving a `NEEDS_DECISION` for this story. Transient
    /// in-flight phase (like `Reviewing`); reconciled to the decision outcome.
    Resolving,
    Verified(QcOutcome),
    InReview,
    Errored,
    /// A developer run emitted a `NEEDS_DECISION` block; the Judge (the
    /// Orchestrator's engine, spec §7) must resolve it before the story can
    /// continue.
    AwaitingDecision(crate::decision::PendingDecision),
    /// A project-fixable blocker stopped the story (spec §5.2, §5.3): it waits
    /// for the Orchestrator to answer grant, repair or park. Not in flight
    /// (holds no slot), not terminal.
    AwaitingOrchestrator(Blocker),
    /// The Orchestrator is being consulted about this story's blocker (kept
    /// in `consult_pending`). Transient in-flight phase, like `Resolving`.
    Consulting,
    /// Terminal, off-board — like `Errored`, a dependent's `depends_on` is NOT
    /// satisfied by a parked story. Carries the reason a human must intervene.
    Parked(String),
    /// A worker run was interrupted and `step` runs again once `caps.now >=
    /// until` (Unix seconds) on an available engine. Neither in flight (holds
    /// no slot) nor terminal: it blocks `HaltReason::Drained`, and a dependent
    /// stays blocked on it. `reason` says why it waits.
    Waiting { step: Step, until: u64, reason: String },
    /// `component`'s checks can't run on this machine (`reason` says why).
    /// Neither in flight (holds no slot) nor terminal: a dependent stays
    /// blocked on it, and nothing inside the session lifts it, so a board
    /// left with only held work halts `MachineNotReady`. Its on-disk status
    /// stays `in_progress`, so the next Start (whose pre-flight re-checks the
    /// machine) requeues it.
    MachineHeld { component: String, reason: String },
}

/// One story's live orchestration state, owned by the session loop.
#[derive(Clone, Debug)]
pub struct StoryLoop {
    pub id: String,
    pub title: String,
    pub file: String,
    pub components: Vec<String>,
    pub depends_on: Vec<String>,
    pub priority: u8,
    pub order: usize,
    pub phase: Phase,
    pub iter: u32,
    pub author: Option<String>,
    pub prior_status: String,
    /// Count of Judge decisions resolved (or attempted) for this story, bounding
    /// the AwaitingDecision→Resolve loop the same way `iter` bounds review/fix.
    pub decisions: u32,
    /// The continuation prompt addendum to hand the developer on re-dispatch
    /// after a decision is resolved (`reap`'s `Resolve` arm fills this in).
    pub continuation: Option<String>,
    /// The story's feature slug (`features::feature_slug` of its `feature:`),
    /// `""` when it has none.
    pub feature: String,
    /// Slugs of the features this story's feature builds on (see
    /// `features::stacked_on`); filled in once the whole board is known.
    pub stacked_on: Vec<String>,
    /// Restarts and engine switches spent on the current step; reset when a
    /// step completes.
    pub retry: RetryState,
    /// One line per recovery, e.g.
    /// `"14:02 author/claude: stalled (no output for 25 min) → restart 1"`.
    pub attempts: Vec<String>,
    /// The engine the next attempt of a step must not use (set on a switch,
    /// cleared when a step completes).
    pub avoid_engine: Option<String>,
    /// The issues the current fix step addresses, kept so a restarted fix run
    /// (re-dispatched from `Waiting`) is handed the same issues.
    pub fix_issues: Vec<String>,
    /// The question a Judge run restarted from `Waiting { step: Resolve }`
    /// answers, kept because `Waiting` replaces the phase that held it.
    pub judge_pending: Option<crate::decision::PendingDecision>,
    /// Signatures of the blockers that have had their repair round(s) this
    /// session (a grant counts too); `may_consult` reads it. Only grows.
    pub repairs: Vec<String>,
    /// Writable paths the Orchestrator granted this story; kept for the rest
    /// of the session (`observe_edit_run` applies them to every author/fix run).
    pub grants: Vec<PathBuf>,
    /// The blocker a consult run is about: set when the run starts, kept
    /// across a `Waiting { step: Consult }` (like `judge_pending`), cleared
    /// once an answer is applied.
    pub consult_pending: Option<Blocker>,
    /// Engine run seconds this story has used (waiting adds none).
    pub spent_secs: u64,
    /// USD this story's engine runs have cost.
    pub spent_usd: f64,
    /// Blocking issues per review round (the latest last), for spotting a
    /// finding that survives its fix.
    pub findings: Vec<Vec<String>>,
    /// The subagent (a `~/.claude/agents` definition) the author/fix runs use
    /// (claude only); set from the plan, `None` for a plain run.
    pub subagent: Option<String>,
    /// Position in the run plan's `order` (`None` = unplanned; sorts last).
    pub plan_rank: Option<usize>,
    /// Dependencies the plan inferred (dependency id, why); each is also in
    /// `depends_on`. A re-plan replaces them.
    pub inferred: Vec<(String, String)>,
    /// The plan wants this story to run with nothing else active.
    pub alone: bool,
    /// Stories that must never be active together with this one.
    pub conflicts: Vec<String>,
    /// The engine the plan assigned to author this story.
    pub assigned_author: Option<String>,
    /// The engine the plan prefers as reviewer (never trusted over the
    /// story's actual author).
    pub assigned_reviewer: Option<String>,
    /// A merge-conflict repair is due: before the next fix run starts, Mezkaa
    /// merges the feature branch into the story branch in its worktrees
    /// (`git::start_merge`) and leaves any conflict for the worker. Cleared
    /// once a fix run completes.
    pub merge_feature: bool,
    /// The Orchestrator's answer about `consult_pending` failed validation once
    /// and it is being asked again (spec §4: one retry, then park). Cleared
    /// when an answer is applied.
    pub consult_retried: bool,
    /// The owner's note of the answer in force (`apply_answer`); cleared when
    /// the ticket parks or reaches review (`clear_answer`).
    pub owner_note: Option<String>,
    /// The engine "Use … instead" chose to write this ticket while its answer
    /// is in force; cleared as `owner_note` is.
    pub swap_engine: Option<String>,
    /// The path an "Allow once" answer added to `grants`, taken out of them
    /// again when the answer is cleared. `None` when the path was already
    /// granted (by the Orchestrator), so clearing never removes that grant.
    pub answer_grant: Option<PathBuf>,
    /// The root tickets a `blocked_by` park waits for (`waits_for`), set when
    /// that park is applied and cleared when the loop leaves `Parked`. Empty
    /// for a ticket parked for a reason of its own.
    pub waiting_on: Vec<String>,
    /// An answer is in force on this ticket (`apply_answer`, any kind, also a
    /// plain "Try again"); cleared with the rest of the answer by
    /// `clear_answer`, which then says so (`answer_done`).
    pub answered: bool,
    /// The round of a feedback ticket (`feedback.rs`); `None` for every other ticket.
    pub feedback_round: Option<u32>,
    /// The screenshots of a feedback ticket's points, in the order of its
    /// points, filled at Start from Mezkaa's store (`give_shots`); empty for
    /// every other ticket. Shown to its author, fix and review runs only
    /// (`shots_block`).
    pub shots: Vec<FeedbackShot>,
}

/// One screenshot of a feedback ticket: the `name` its ticket gives it under
/// its point (`shot-1.png`) and the absolute path of the stored `file`, in the
/// app's data directory (never in a project, a worktree or `.mezkaa/`).
#[derive(Clone, Debug, PartialEq)]
pub struct FeedbackShot {
    pub name: String,
    pub file: String,
}

/// How an engine is shown a feedback ticket's screenshots (spec §8.3):
/// claude and agy open each by its path with their file-reading tool, codex gets them attached
/// to the prompt (`-i`), any other engine cannot be shown one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sees {
    ByPath,
    Attached,
    No,
}

/// Which `Sees` `engine` gets: claude and agy `ByPath`, codex `Attached`, anything else `No`.
pub fn sees(engine: &str) -> Sees {
    match engine {
        "claude" | "agy" => Sees::ByPath,
        "codex" => Sees::Attached,
        _ => Sees::No,
    }
}

/// The prompt's block of a feedback ticket's screenshots, for an engine that
/// sees them `how`; `""` with no shots. A shot whose file is gone is named
/// `(missing)` and is not passed to the engine.
pub fn shots_block(shots: &[FeedbackShot], how: Sees) -> String {
    if shots.is_empty() {
        return String::new();
    }
    let head = "## Screenshots from the owner\n\n";
    let line = |s: &FeedbackShot, by_path: bool| match (shot_present(s), by_path) {
        (false, _) => format!("- {} (missing)", s.name),
        (true, true) => format!("- {}: {}", s.name, s.file),
        (true, false) => format!("- {}", s.name),
    };
    let list = |by_path: bool| shots.iter().map(|s| line(s, by_path)).collect::<Vec<_>>().join("\n");
    match how {
        Sees::ByPath => format!(
            "{head}The points above name these pictures. Open each one with your Read tool before you start:\n\n{}",
            list(true)
        ),
        Sees::Attached => format!(
            "{head}The points above name these pictures. They are attached to this message, in this order:\n\n{}",
            list(false)
        ),
        Sees::No => format!(
            "{head}The points above name pictures ({}) that this engine cannot be shown. Work from the text.",
            shots.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", ")
        ),
    }
}

/// Whether a shot's file is still there to be shown.
fn shot_present(s: &FeedbackShot) -> bool {
    Path::new(&s.file).is_file()
}

/// The files of `shots` that `engine` is handed as attached pictures, in
/// order: codex only, and only the files still on disk.
pub(crate) fn attached_files(engine: &str, shots: &[FeedbackShot]) -> Vec<String> {
    if sees(engine) != Sees::Attached {
        return Vec::new();
    }
    shots.iter().filter(|s| shot_present(s)).map(|s| s.file.clone()).collect()
}

/// Every loop of a feedback ticket gets its screenshots from `by_ticket`
/// (ticket id to its shots, read from Mezkaa's store at Start); a loop without
/// `feedback_round` gets none.
pub fn give_shots(loops: &mut [StoryLoop], by_ticket: &HashMap<String, Vec<FeedbackShot>>) {
    for l in loops.iter_mut() {
        l.shots = match l.feedback_round {
            Some(_) => by_ticket.get(&l.id).cloned().unwrap_or_default(),
            None => Vec::new(),
        };
    }
}

/// Map a frontmatter priority label to a sort rank 0-3 (lower = sooner).
/// `P0`-`P3` give 0-3; the older words map `high` to 1, `medium` to 2 and
/// `low` to 3. Missing or unknown labels rank 2. Case and spaces are ignored.
pub fn priority_rank(label: &Option<String>) -> u8 {
    match label.as_deref().map(|s| s.trim().to_lowercase()).as_deref() {
        Some("p0") => 0,
        Some("p1") | Some("high") => 1,
        Some("p2") | Some("medium") => 2,
        Some("p3") | Some("low") => 3,
        _ => 2, // missing / unknown
    }
}

impl StoryLoop {
    pub fn from_parsed(story: &ParsedStory, order: usize) -> StoryLoop {
        let components = story.frontmatter.components();
        let prior = story
            .frontmatter
            .status
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "ready".into());
        let phase = match prior.trim().to_lowercase().as_str() {
            // Eligible for dispatch.
            "ready" | "" => Phase::Ready,
            // Interrupted mid-run, imported or moved there by hand: pick it up
            // and finish it. A dependent on this story stays blocked until it
            // genuinely reaches InReview this session.
            "in_progress" => Phase::Ready,
            // Already complete: keep it on the board as InReview so cross-session
            // depends_on gating sees it satisfied, but never re-dispatch it.
            "in_review" | "ready_for_test" | "done" | "merged" | "approved" => Phase::InReview,
            // A story parked for human input in a prior session stays parked: not
            // dispatched, and (like Errored, unlike InReview) does NOT satisfy a
            // dependent's depends_on.
            "needs_human" => Phase::Parked("carried over from a prior session".into()),
            // A split parent never reaches the board (`build_group_board` drops
            // it); parked defensively so it can't be dispatched if it does.
            "split" => Phase::Parked("split".into()),
            // A Backlog story never reaches the board either (`build_group_board`
            // leaves it out); parked defensively, never shown as errored.
            "backlog" => Phase::Parked("backlog".into()),
            // Blocked / unknown: park off-board — not dispatched, and (unlike
            // InReview) does NOT satisfy a dependent's depends_on.
            _ => Phase::Errored,
        };
        // Trim first: `feature_slug`'s non-ASCII fallback hashes its input verbatim.
        let feature = match story.frontmatter.feature.as_deref().map(str::trim) {
            Some(name) if !name.is_empty() => crate::features::feature_slug(name),
            _ => String::new(),
        };
        StoryLoop {
            id: story.frontmatter.id.clone(),
            title: story.frontmatter.title.clone(),
            file: story.file.clone(),
            components,
            depends_on: story.frontmatter.depends_on.clone(),
            priority: priority_rank(&story.frontmatter.priority),
            order,
            phase,
            iter: 0,
            author: None,
            prior_status: prior,
            decisions: 0,
            continuation: None,
            feature,
            stacked_on: vec![],
            retry: RetryState::default(),
            attempts: vec![],
            avoid_engine: None,
            fix_issues: vec![],
            judge_pending: None,
            repairs: vec![],
            grants: vec![],
            consult_pending: None,
            spent_secs: 0,
            spent_usd: 0.0,
            findings: vec![], subagent: None, plan_rank: None, inferred: vec![], alone: false, conflicts: vec![], assigned_author: None, assigned_reviewer: None, merge_feature: false, consult_retried: false, owner_note: None, swap_engine: None, answer_grant: None, waiting_on: vec![], answered: false, feedback_round: story.frontmatter.feedback_round, shots: vec![],
        }
    }
}

/// One decision the Planner emits. The loop translates each into a runtime call
/// or a status write.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Dispatch { story: String, author: String },
    Review { story: String, reviewer: String },
    Fix { story: String, author: String },
    Qc { story: String },
    Finalize { story: String, flagged: bool },
    /// Route a pending `NEEDS_DECISION` to `judge`: the Orchestrator's engine,
    /// even when it is the story's author (spec §7: Munazir supplies the
    /// independence). No `Action::Continue` — `reap`'s `Resolve` arm leaves the
    /// story due and the planner re-dispatches it.
    Resolve { story: String, judge: String },
    /// Ask the Orchestrator (`engine`) about the story's blocker: an
    /// `AwaitingOrchestrator`, a due `Waiting { Consult }`, or a failed review
    /// stuck at the fix cap or on a recurring finding (`tick` builds that
    /// `ChecksStuck` blocker). Takes one of `engine`'s slots.
    Consult { story: String, engine: String },
    /// Park `story` with `reason`. `blocked`: the park is `blocked_by`'s (a
    /// dependency is parked or errored), so its notice names the tickets it
    /// waits for (`waits_for`) instead of offering answers.
    Park { story: String, reason: String, blocked: bool },
    Halt { reason: HaltReason },
}

#[derive(Clone, Debug, PartialEq)]
pub enum HaltReason {
    /// The global run time limit (`Limits::run_mins`) was reached.
    WallClock,
    Drained,
    /// The user pressed Stop; unfinished stories stay queued.
    Stopped,
    /// Only work held by a machine that can't run its checks is left.
    MachineNotReady,
}

/// What a completed `Resolve` run carries back to `reap`, holding everything
/// `advance`'s Resolve arm needs to apply the mode policy off the executor
/// thread: the Orchestrator's ruling and the
/// original `PendingDecision` (for its `fallback_answer` and question text).
#[derive(Debug)]
pub struct ResolveResult {
    /// `Err` is a Judge run that did not complete: it is recovered like any
    /// worker run, never handed to the mode policy as `CannotDecide`.
    pub decision: Result<crate::decision::JudgeDecision, WorkerOutcome>,
    pub pending: crate::decision::PendingDecision,
}

/// One finished engine run, sent from a worker thread back to the executor loop
/// over an `mpsc` channel. `reap` reconciles each against the live board under
/// the board `Mutex`. Every variant names its story (and, where a concurrency
/// slot is held, its engine) so `reap` can decrement the right slot counter and
/// re-check the story's phase before applying the outcome.
///
/// Every engine run's completion carries `signals_rate_limit`, the run's latest
/// rate-limit reading (a cleanly completed run can carry one too), for the
/// session's `Fleet` pacing. QC runs no engine, so it carries none.
#[derive(Debug)]
pub enum Completion {
    Author {
        story: String,
        engine: String,
        outcome: RunOutcome,
        stats: RunStats,
        signals_rate_limit: Option<RateLimitInfo>,
    },
    /// `Err` is a review *run* that did not complete; it is never a FAIL verdict.
    Review {
        story: String,
        engine: String,
        result: Result<Verdict, WorkerOutcome>,
        stats: RunStats,
        signals_rate_limit: Option<RateLimitInfo>,
    },
    Fix {
        story: String,
        engine: String,
        outcome: RunOutcome,
        stats: RunStats,
        signals_rate_limit: Option<RateLimitInfo>,
    },
    Qc { story: String, outcome: QcOutcome },
    Resolve {
        story: String,
        engine: String,
        result: ResolveResult,
        stats: RunStats,
        signals_rate_limit: Option<RateLimitInfo>,
        /// The debate's runs on other engines (Munazir), reported under their
        /// own engine, never the judge's.
        side_reports: Vec<EngineReport>,
    },
    /// A re-plan's planning call on the Orchestrator `engine` (tied to no
    /// story and holding no story slot): `Ok` is its answer, `Err` a call that
    /// did not complete. The session loop validates and applies the answer;
    /// `reap` only reports the run to the fleet.
    Replan { engine: String, result: Result<String, WorkerOutcome> },
    /// A consult run on the Orchestrator `engine` about the story's
    /// `consult_pending` blocker. The outer `Err` is a run that did not
    /// complete (recovered like a Judge run); the inner `Err` is an answer
    /// that failed validation (the story parks with the errors).
    Consult {
        story: String,
        engine: String,
        result: Result<Result<Intervention, Vec<String>>, WorkerOutcome>,
        stats: RunStats,
        signals_rate_limit: Option<RateLimitInfo>,
    },
}

/// What the fleet needs from a story's last engine run beyond its result (see
/// `RunSteps::take_run_health`): its latest rate-limit reading.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunHealth {
    pub rate_limit: Option<RateLimitInfo>,
}

/// One engine fact `reap` hands back for the session loop to feed into its
/// `Fleet` (the fleet lives on the session thread; `reap` never touches it).
/// Reports come in the order they happened: a run before the login probe that
/// followed it.
#[derive(Clone, Debug, PartialEq)]
pub enum EngineReport {
    /// One engine run ended. `outcome` is `None` for an infrastructure failure
    /// around the run (not the engine's fault).
    Ran { engine: String, outcome: Option<WorkerOutcome>, rate_limit: Option<RateLimitInfo> },
    /// A login re-probe of `engine` passed: its auth pause lifts.
    LoginOk { engine: String },
}

/// Engine health as `reap` sees it when it recovers a failed run.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EngineView {
    /// The session's configured engines.
    pub engines: Vec<String>,
    /// Engines that can start a run now (fleet-available, parallel cap > 0).
    pub usable: Vec<String>,
    /// For an engine that cannot start a run now: when it is expected to.
    /// Absent when unknown (an auth pause).
    pub back_at: HashMap<String, u64>,
}

/// The envelope the Planner decides within.
#[derive(Clone, Debug, PartialEq)]
pub struct Caps {
    pub max_parallel: usize,
    /// Per-engine concurrency overrides. An engine absent here uses `max_parallel`.
    pub engine_parallel: HashMap<String, usize>,
    /// Concurrent QC (emulator) slots. Default 1 = single shared emulator.
    pub qc_parallel: usize,
    pub max_iterations: u32,
    pub over_wall_clock: bool,
    /// Winding down: finish in-flight stories (their review/QC/fix/resolve
    /// continuations) but start NO new stories. Set by `caps_halting`.
    pub halting: bool,
    /// Visual QC is shelved for Part 1: when false, a passing review finalizes
    /// even for a story with a design block.
    pub qc_enabled: bool,
    /// Unix seconds this plan is made at; a `Waiting` step is due once `now >= until`.
    pub now: u64,
    /// Engines the fleet allows right now. Authors, reviewers and judges are
    /// only picked from these.
    pub available: Vec<String>,
    /// Per-story engine-time limit in seconds (0 = off).
    pub story_max_secs: u64,
    /// Whether the AI Orchestrator's engine can be called now. Set each tick
    /// from the fleet (`SessionFleet::orchestrator_state`).
    pub orchestrator: OrchestratorState,
    /// A re-plan is pending: a dependency that was only inferred and has
    /// parked/errored holds its dependents instead of parking them.
    pub replan_pending: bool,
    /// Repair rounds per distinct blocker (`[orchestrator] repair_rounds`).
    pub repair_rounds: u32,
    /// Repair rounds per story in total (`[orchestrator] max_repairs`).
    pub max_repairs: u32,
    /// The session's implementers (`Roles::implementers`): only these author,
    /// fix or repair, and a recovery switch stays among them. Empty = any
    /// engine.
    pub implementers: Vec<String>,
    /// The session's reviewers (`Roles::reviewers`): only these review, and a
    /// recovery switch stays among them. Empty = any engine.
    pub reviewers: Vec<String>,
}

impl Caps {
    /// Whether `engine` may author, fix or repair: one of `implementers` when
    /// they are set, any engine otherwise.
    fn may_implement(&self, engine: &str) -> bool {
        self.implementers.is_empty() || self.implementers.iter().any(|e| e == engine)
    }

    /// Whether `engine` may review: one of `reviewers` when they are set.
    fn may_review(&self, engine: &str) -> bool {
        self.reviewers.is_empty() || self.reviewers.iter().any(|e| e == engine)
    }
}

/// The Orchestrator engine's availability this tick.
#[derive(Clone, Debug, PartialEq)]
pub enum OrchestratorState {
    /// Callable now: the engine is in `Caps.available`.
    Up(String),
    /// Not callable until this unix time.
    BackAt(u64),
    /// Not callable, and no time is known (an auth pause).
    Down,
}

/// The engines that play each role this session, resolved once at Start by
/// `engine_roles::resolve_with_notes`: the Orchestrator and the Munazir, the engines that
/// may author, fix and repair (`implementers`) and the engines
/// that may review (`reviewers`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Roles {
    pub orchestrator: String,
    pub munazir: String,
    pub implementers: Vec<String>,
    pub reviewers: Vec<String>,
}

/// Whether the autopilot is draining, winding down, or stopped.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SessionMode {
    Running,
    Halting,
    Stopped,
}

/// Fold the global `Limits` and the session's elapsed time into the `Caps` the
/// Planner reads. A zero run time or time per story means "unbounded" (so a
/// user who blanks the field doesn't instantly halt). USD is not a limit:
/// nothing here halts or parks on spend.
pub fn caps_from(
    limits: &crate::limits::Limits,
    orchestrator: &crate::config::OrchestratorSettings,
    engine_parallel: &HashMap<String, u32>,
    qc_parallel: u32,
    elapsed_mins: u64,
) -> Caps {
    Caps {
        max_parallel: limits.at_once.max(1) as usize,
        engine_parallel: engine_parallel
            .iter()
            .map(|(k, v)| (k.clone(), (*v as usize).max(1)))
            .collect(),
        qc_parallel: (qc_parallel as usize).max(1),
        max_iterations: limits.fix_rounds,
        over_wall_clock: limits.run_mins > 0 && elapsed_mins >= limits.run_mins as u64,
        halting: false,
        qc_enabled: false,
        // Filled in per tick by the session loop.
        now: 0,
        available: vec![],
        story_max_secs: limits.story_mins as u64 * 60,
        // Filled in per tick by the session loop.
        orchestrator: OrchestratorState::Down, replan_pending: false,
        repair_rounds: orchestrator.repair_rounds,
        max_repairs: orchestrator.max_repairs,
        // Set by the session loop from the resolved `Roles`.
        implementers: vec![],
        reviewers: vec![],
    }
}

/// Unix seconds now.
pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Whether `l` is idle but could still start more engine work (so a spent
/// limit parks it). In-flight, finished and already-terminal stories are not,
/// nor is a `MachineHeld` one: nothing inside the session lifts its hold, so it
/// starts no engine work here and is held, not parked.
fn story_could_spend_more(l: &StoryLoop) -> bool {
    matches!(
        l.phase,
        Phase::Ready
            | Phase::Authored
            | Phase::Reviewed(Verdict::Fail(_))
            | Phase::Verified(QcOutcome::Fail(_))
            | Phase::AwaitingDecision(_)
            | Phase::AwaitingOrchestrator(_)
            | Phase::Waiting { .. }
    )
}

fn story_over_limit(l: &StoryLoop, caps: &Caps) -> bool {
    story_could_spend_more(l) && story_limit_reason(l, caps).is_some()
}

/// The park reason when `l` has reached its per-story time limit. Spend is
/// never a limit.
fn story_limit_reason(l: &StoryLoop, caps: &Caps) -> Option<String> {
    if caps.story_max_secs > 0 && l.spent_secs >= caps.story_max_secs {
        return Some(format!("story time limit ({} min) reached", caps.story_max_secs / 60));
    }
    None
}

/// Add one finished run's time and cost to its story. An `offline` run's
/// time is not the story's (an outage must not spend the story time limit,
/// `story_limit_reason`, and park it); its cost still is.
fn charge_run(board: &Arc<Mutex<Vec<StoryLoop>>>, story: &str, stats: RunStats, offline: bool) {
    let mut guard = board.lock().unwrap();
    if let Some(l) = find_mut(&mut guard, story) {
        if !offline {
            l.spent_secs += stats.secs;
        }
        l.spent_usd += stats.usd;
    }
}

/// Whether a run ended `Offline`.
fn went_offline<T>(r: &Result<T, WorkerOutcome>) -> bool {
    matches!(r, Err(WorkerOutcome::Offline { .. }))
}

fn in_flight(phase: &Phase) -> bool {
    matches!(
        phase,
        Phase::Authoring | Phase::Reviewing | Phase::Fixing | Phase::Verifying | Phase::Resolving | Phase::Consulting
    )
}

/// Public predicate so lib.rs can count in-flight stories for the UI snapshot.
pub fn is_in_flight(phase: &Phase) -> bool { in_flight(phase) }

/// The story files of `loops` that are not settled: a story in `InReview`,
/// `Errored` or `Parked` is done with this session and no longer counts as on
/// its board for the design links' lock.
pub fn unsettled_files(loops: &[StoryLoop]) -> Vec<String> {
    loops
        .iter()
        .filter(|l| !matches!(l.phase, Phase::InReview | Phase::Errored | Phase::Parked(_)))
        .map(|l| l.file.clone())
        .collect()
}

/// Count of stories still queued (`Ready` phase) — work not yet started, whether
/// dispatchable now or waiting on a dependency. Used for the session's `queued`
/// tally and the `started` event, so the log reflects dispatchable work rather
/// than raw board size (a board of only already-`InReview` stories reports 0).
pub fn ready_count(loops: &[StoryLoop]) -> usize {
    loops.iter().filter(|l| l.phase == Phase::Ready).count()
}

/// What the run is doing, for the strip's activity icon (I6): `"planning"`,
/// `"coding"`, `"reviewing"` or `"working"`, in that priority; `None` when
/// `mode` is `stopped` (or not a run mode at all).
/// - planning: Start's planning step (`step_label`), or a re-plan in flight;
/// - coding: a story `Authoring` or `Fixing`, or a repair run;
/// - reviewing: a story `Reviewing`;
/// - working: anything else while `preparing`, `running` or `halting`.
pub fn activity(
    mode: &str,
    step_label: Option<&str>,
    replan_inflight: bool,
    phases: &[&Phase],
    repair_running: bool,
) -> Option<&'static str> {
    if !matches!(mode, "preparing" | "running" | "halting") {
        return None;
    }
    if step_label == Some(crate::start_steps::PLANNING) || replan_inflight {
        Some("planning")
    } else if repair_running || phases.iter().any(|p| matches!(p, Phase::Authoring | Phase::Fixing)) {
        Some("coding")
    } else if phases.iter().any(|p| matches!(p, Phase::Reviewing)) {
        Some("reviewing")
    } else {
        Some("working")
    }
}

/// Whether a repair run is in flight: a repair has no phase of its own (its
/// round resumes the blocker's step, `apply_intervention`), so this is a
/// merge-conflict repair (`merge_feature`) whose run holds a slot now.
pub fn repair_in_flight(loops: &[StoryLoop]) -> bool {
    loops.iter().any(|l| l.merge_feature && in_flight(&l.phase))
}

/// A halting session finishes in-flight stories but starts no new work. It does
/// NOT zero `max_parallel`: that also blocks the slot-consuming review/QC/fix
/// continuations of an already-authored story, stranding it mid-pipeline (stuck
/// at `in_progress`, never reaching QC). Instead it sets `halting`, which the
/// planner honors only at the new-story dispatch step, so in-flight work drains
/// to `in_review` while nothing new starts.
pub fn caps_halting(mut caps: Caps) -> Caps { caps.halting = true; caps }

/// The session loop's engine health: the per-engine `Fleet` (circuit breakers,
/// usage pacing), plus which engines it announced as paused, so each pause and
/// resume is told once. Owned by the session thread alone; `reap` never
/// touches it but hands back `EngineReport`s to `feed` in. In memory only: a
/// new session starts with a fresh fleet (its engines were just re-probed).
#[derive(Default)]
pub struct SessionFleet {
    pub fleet: Fleet,
    announced: HashSet<String>,
    /// The pacing state last told per engine: "stopped" or "slowed"; absent is normal.
    paced: HashMap<String, &'static str>,
}

/// One engine held back by usage pacing, for the session snapshot.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct EnginePacing { pub engine: String, pub state: String, pub percent: u32, pub until: u64 }

/// One engine's live usage reading, for the session snapshot. `fraction` is
/// 0-1; `until` and `observed_at` are Unix seconds.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct EngineUsage { pub engine: String, pub fraction: f64, pub until: u64, pub observed_at: u64 }

impl SessionFleet {
    /// The live usage readings, in `engines` order; engines with none are skipped.
    pub fn usage_view(&self, engines: &[String], now: u64, ka: &KeepAlive) -> Vec<EngineUsage> {
        engines
            .iter()
            .filter_map(|e| {
                let (fraction, until, observed_at) = self.fleet.usage_reading(e, now, ka)?;
                Some(EngineUsage { engine: e.clone(), fraction, until, observed_at })
            })
            .collect()
    }

    /// `caps` with this tick's engine health: `now`, `available` (the engines
    /// the fleet allows) and each engine's parallel cap after pacing
    /// (`Fleet::parallel_cap` of its configured cap). Use these caps, not
    /// `Fleet::statuses().cap`, which assumes a configured cap of 1.
    pub fn caps(&self, caps: Caps, engines: &[String], now: u64, ka: &KeepAlive) -> Caps {
        let available = engines.iter().filter(|e| self.fleet.available(e, now)).cloned().collect();
        let mut engine_parallel = caps.engine_parallel.clone();
        for e in engines {
            let configured = caps.engine_parallel.get(e).copied().unwrap_or(caps.max_parallel);
            engine_parallel.insert(e.clone(), self.fleet.parallel_cap(e, configured, now, ka));
        }
        Caps { now, available, engine_parallel, ..caps }
    }

    /// The Orchestrator engine's state from `caps` as returned by
    /// [`SessionFleet::caps`]: `Up` when the fleet allows it, `BackAt` when a
    /// time is known, else `Down`.
    pub fn orchestrator_state(&self, engine: &str, caps: &Caps, now: u64, ka: &KeepAlive) -> OrchestratorState {
        if caps.available.iter().any(|e| e == engine) {
            OrchestratorState::Up(engine.to_string())
        } else {
            match self.fleet.usable_at(engine, now, ka) {
                Some(t) => OrchestratorState::BackAt(t),
                None => OrchestratorState::Down,
            }
        }
    }

    /// What `reap` needs to recover a failed run, from `caps` as returned by
    /// [`SessionFleet::caps`]: the engines that can start a run now, and when
    /// each of the others is expected to.
    pub fn view(&self, engines: &[String], caps: &Caps, now: u64, ka: &KeepAlive) -> EngineView {
        let can_run = |e: &String| {
            caps.available.contains(e) && caps.engine_parallel.get(e).copied().unwrap_or(caps.max_parallel) > 0
        };
        let usable: Vec<String> = engines.iter().filter(|e| can_run(e)).cloned().collect();
        let back_at = engines
            .iter()
            .filter(|e| !usable.contains(e))
            .filter_map(|e| Some((e.clone(), self.fleet.usable_at(e, now, ka)?)))
            .collect();
        EngineView { engines: engines.to_vec(), usable, back_at }
    }

    /// Feed one report: `record` the run's outcome and `observe_rate_limit` its
    /// reading, or lift an auth pause. Emits `engine_paused` when this report
    /// paused the engine (Ruling R10: `record` says so only when it set or
    /// extended the pause, so a pause is told once).
    pub fn feed(&mut self, r: &EngineReport, now: u64, ka: &KeepAlive, emit: &mut dyn FnMut(JudgeEvent)) {
        match r {
            EngineReport::Ran { engine, outcome, rate_limit } => {
                if let Some(info) = rate_limit {
                    self.fleet.observe_rate_limit(engine, info, now);
                }
                if let Some(reason) = outcome.as_ref().and_then(|o| self.fleet.record(engine, o, now, ka)) {
                    self.announced.insert(engine.clone());
                    emit(JudgeEvent::engine_paused(engine, &reason));
                }
            }
            EngineReport::LoginOk { engine } => self.fleet.mark_auth_ok(engine),
        }
    }

    /// Each engine's pacing as worth telling: `None` for normal, and for a slow
    /// down that leaves a configured cap of 1 or less unchanged.
    fn told_pacing(&self, e: &str, configured: &Caps, now: u64, ka: &KeepAlive) -> Option<(&'static str, f64, u64)> {
        let cap = configured.engine_parallel.get(e).copied().unwrap_or(configured.max_parallel);
        match self.fleet.pacing(e, now, ka) {
            Pacing::Stopped { utilization, until } => Some(("stopped", utilization, until)),
            Pacing::Slowed { utilization, until } if cap > 1 => Some(("slowed", utilization, until)),
            _ => None,
        }
    }

    /// Emit `engine_paced` when an engine's pacing state (stopped, slowed or
    /// normal) differs from the one last told. `configured` is the caps before
    /// pacing, as given to [`SessionFleet::caps`].
    pub fn announce_pacing(
        &mut self, engines: &[String], configured: &Caps, now: u64, ka: &KeepAlive, emit: &mut dyn FnMut(JudgeEvent),
    ) {
        for e in engines {
            match (self.told_pacing(e, configured, now, ka), self.paced.get(e).copied()) {
                (Some((state, u, until)), told) if told != Some(state) => {
                    self.paced.insert(e.clone(), state);
                    emit(JudgeEvent::engine_paced(e, state, Some((u * 100.0).round() as u32), Some(until)));
                }
                (None, Some(_)) => {
                    self.paced.remove(e);
                    emit(JudgeEvent::engine_paced(e, "normal", None, None));
                }
                _ => {}
            }
        }
    }

    /// The engines pacing holds back now, in `engines` order.
    pub fn pacing_view(&self, engines: &[String], configured: &Caps, now: u64, ka: &KeepAlive) -> Vec<EnginePacing> {
        engines
            .iter()
            .filter_map(|e| {
                let (state, u, until) = self.told_pacing(e, configured, now, ka)?;
                Some(EnginePacing { engine: e.clone(), state: state.into(), percent: (u * 100.0).round() as u32, until })
            })
            .collect()
    }

    /// Emit `engine_resumed` for each announced-paused engine that is
    /// available again.
    pub fn announce_resumed(&mut self, now: u64, emit: &mut dyn FnMut(JudgeEvent)) {
        let mut back: Vec<String> =
            self.announced.iter().filter(|e| self.fleet.available(e, now)).cloned().collect();
        back.sort();
        for e in back {
            self.announced.remove(&e);
            emit(JudgeEvent::engine_resumed(&e));
        }
    }

    /// The earliest moment after `now` that some engine can start a run again
    /// (a pause ends or a pacing stop resets). `None` when nothing is due to
    /// change on its own (every blocked engine waits on a login).
    pub fn next_change(&self, engines: &[String], now: u64, ka: &KeepAlive) -> Option<u64> {
        engines.iter().filter_map(|e| self.fleet.usable_at(e, now, ka)).filter(|&t| t > now).min()
    }
}

/// Engines a Settings login check found ok, on their way to the running
/// session's fleet (Ruling R28). The fleet stays owned by the session thread:
/// the check only pushes names here, and the session loop drains them into
/// `Fleet::mark_auth_ok` once per iteration. The queue's own lock is held only
/// for the push or the take, never together with the board or session lock.
/// Start clears it, so an ok queued while no session ran never reaches a later one.
#[derive(Default, Clone)]
pub struct LoginOkQueue(Arc<Mutex<Vec<String>>>);

impl LoginOkQueue {
    /// Queue `engines` (each once) for the running session.
    pub fn push_ok(&self, engines: &[String]) {
        let mut q = self.0.lock().unwrap_or_else(|p| p.into_inner());
        for e in engines {
            if !q.contains(e) {
                q.push(e.clone());
            }
        }
    }

    /// Forget everything queued (a new session starts with a fresh fleet).
    pub fn clear(&self) {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).clear();
    }

    /// Take everything queued and lift each engine's auth pause in `fleet`.
    /// The queue lock is released before the fleet is touched.
    pub fn drain_into(&self, fleet: &mut SessionFleet) {
        let ok = std::mem::take(&mut *self.0.lock().unwrap_or_else(|p| p.into_inner()));
        for engine in &ok {
            fleet.fleet.mark_auth_ok(engine);
        }
    }
}

/// The canonical key of a component as a story or a hold names it: trimmed,
/// trailing `/` dropped, then its folder name (the last path component). A
/// component root (`/repos/cmp/`) and a story's `components` entry naming
/// its folder (`cmp`) give the same key. Holds are compared on this key.
pub(crate) fn component_key(s: &str) -> String {
    let t = s.trim().trim_end_matches('/');
    Path::new(t).file_name().and_then(|f| f.to_str()).unwrap_or(t).to_string()
}

/// The ids of feature `slug`'s `InReview` stories whose every component (by
/// `component_key`) is in `opened`, the components whose PR is open: those
/// stories are ready for the user to test. Blank `components` entries name no
/// component and are skipped. A story with no (non-blank) components, or an
/// empty `opened`, is never ready.
pub fn ready_for_test_stories(slug: &str, loops: &[StoryLoop], opened: &[String]) -> Vec<String> {
    let opened: HashSet<String> = opened.iter().map(|c| component_key(c)).collect();
    loops
        .iter()
        .filter(|l| l.feature == slug && l.phase == Phase::InReview)
        .filter(|l| {
            let mut comps = l.components.iter().filter(|c| !c.trim().is_empty()).peekable();
            comps.peek().is_some() && comps.all(|c| opened.contains(&component_key(c)))
        })
        .map(|l| l.id.clone())
        .collect()
}

/// The `component` of every `MachineHeld` story, as its `component_key`: the
/// components whose checks can't run on this machine this session.
fn held_components(loops: &[StoryLoop]) -> HashSet<String> {
    loops
        .iter()
        .filter_map(|l| match &l.phase {
            Phase::MachineHeld { component, .. } => Some(component_key(component)),
            _ => None,
        })
        .collect()
}

/// Whether `l` touches a held component: the `component_key` of one of its
/// `components` is held (`held` comes from `held_components`). A story
/// touching a held and a free component is held.
fn touches_held(l: &StoryLoop, held: &HashSet<String>) -> bool {
    !held.is_empty() && l.components.iter().any(|c| held.contains(&component_key(c)))
}

/// Whether `l`'s next step is an author or fix run (the steps that run checks)
/// in a held component, so it can't start this session.
fn author_or_fix_held(l: &StoryLoop, held: &HashSet<String>) -> bool {
    let checks_step = matches!(
        l.phase,
        Phase::Ready
            | Phase::Reviewed(Verdict::Fail(_))
            | Phase::Verified(QcOutcome::Fail(_))
            | Phase::Waiting { step: Step::Author | Step::Fix, .. }
    );
    checks_step && touches_held(l, held)
}

/// A dependency is satisfied if the target story reached `InReview` (or is not on
/// the board at all — never deadlock on a non-existent id).
fn dep_satisfied(dep: &str, loops: &[StoryLoop]) -> bool {
    match loops.iter().find(|l| l.id == dep) {
        Some(l) => l.phase == Phase::InReview,
        None => true,
    }
}

/// Why a `Ready` story can never run: one of its dependencies (transitively,
/// through other `Ready` stories) is `Parked` or `Errored`. `None` while every
/// dependency can still reach `InReview`. `seen` guards against dependency cycles.
///
/// A dependency the plan only inferred (never written in the story) on a
/// `Parked`/`Errored` story *holds* the dependent instead of parking it while
/// `replan_pending`: the re-plan may drop that dependency.
fn blocked_by(
    story: &StoryLoop,
    loops: &[StoryLoop],
    seen: &mut HashSet<String>,
    replan_pending: bool,
) -> Option<String> {
    if !seen.insert(story.id.clone()) {
        return None;
    }
    story.depends_on.iter().find_map(|dep| {
        let target = loops.iter().find(|l| &l.id == dep)?;
        let hold = replan_pending && story.inferred.iter().any(|(d, _)| d == dep);
        let why = match &target.phase {
            Phase::Parked(_) | Phase::Errored if hold => return None,
            Phase::Parked(reason) => crate::timeline::park_head(reason),
            Phase::Errored => "run errored".into(),
            Phase::Ready => blocked_by(target, loops, seen, replan_pending)?,
            _ => return None,
        };
        Some(format!("blocked by {dep}: {why}"))
    })
}

/// Whether a story is worth QC-ing: it must declare a `design:` block with at
/// least one frame carrying a `node:` URL. A story with no design reference has
/// nothing to compare a screenshot against and finalizes straight from review.
pub fn story_wants_qc(story: &StoryLoop) -> bool {
    let Ok(parsed) = crate::stories::parse_story_file(Path::new(&story.file)) else {
        return false;
    };
    parsed.frontmatter.design.as_ref().is_some_and(|d| {
        d.figma_file.as_ref().is_some_and(|f| !f.trim().is_empty())
            && d.frames.iter().any(|fr| fr.node.as_ref().is_some_and(|n| !n.trim().is_empty()))
    })
}

/// What applying a plan changed: the plan's parallelism ceiling (the session
/// loop clamps `caps.max_parallel` with it) and one timeline line per change.
#[derive(Clone, Debug, PartialEq)]
pub struct PlanApplied {
    pub max_parallel: Option<usize>,
    pub lines: Vec<String>,
}

/// Lay a validated run plan over the board as `StoryLoop` fields, which
/// `plan()` honours. A re-plan replaces the last plan: its fields are cleared
/// first, and the dependencies it inferred are removed from `depends_on`
/// (written ones are never touched; a plan dependency that is already written
/// is not recorded as inferred). Ids not on the board are skipped.
///
/// At the start of the run (`at_start`) every story is planned. A re-plan
/// plans only `Ready` stories: a story already running keeps every mark
/// (`alone`, its conflicts, assignment, subagent, rank and inferred
/// dependencies), whatever the new plan says about it, and a Ready story
/// keeps its conflict entries naming a running story, so the alone/conflict
/// gate still holds around it.
///
/// Only at the start does the plan's `features` set each named story's
/// `feature` (its slug), with one `features: <name> = <ids…>` line per named
/// feature listing every planned story now in it; a re-plan never changes a
/// feature. The caller writes the story files and restacks the board.
///
/// A plan never touches `swap_engine`: a swapped story keeps its engine, and
/// `plan()` ignores the `assigned_author` set here for it (spec §6.4).
pub fn apply_run_plan(loops: &mut [StoryLoop], plan: &crate::run_plan::RunPlan, at_start: bool) -> PlanApplied {
    let planned: HashSet<String> = loops
        .iter()
        .filter(|l| at_start || l.phase == Phase::Ready)
        .map(|l| l.id.clone())
        .collect();
    for l in loops.iter_mut().filter(|l| planned.contains(&l.id)) {
        let drop: Vec<String> = l.inferred.drain(..).map(|(d, _)| d).collect();
        l.depends_on.retain(|d| !drop.contains(d));
        l.plan_rank = None;
        l.alone = false;
        l.conflicts.retain(|o| !planned.contains(o));
        l.assigned_author = None;
        l.assigned_reviewer = None;
        l.subagent = None;
    }
    let mut lines = Vec::new();
    if at_start {
        let mut names: Vec<&str> = Vec::new();
        for (id, name) in &plan.features {
            let name = name.trim();
            let Some(l) = loops.iter_mut().find(|l| &l.id == id && planned.contains(&l.id)) else { continue };
            if name.is_empty() {
                continue;
            }
            l.feature = crate::features::feature_slug(name);
            if !names.contains(&name) {
                names.push(name);
            }
        }
        for name in names {
            let slug = crate::features::feature_slug(name);
            let ids: Vec<&str> =
                loops.iter().filter(|l| l.feature == slug && planned.contains(&l.id)).map(|l| l.id.as_str()).collect();
            lines.push(format!("features: {name} = {}", ids.join(", ")));
        }
    }
    let on_board = |loops: &[StoryLoop], id: &str| loops.iter().any(|l| l.id == id);
    let ids: Vec<&str> = plan.order.iter().map(String::as_str).filter(|id| planned.contains(*id)).collect();
    if !ids.is_empty() {
        lines.push(format!("order: {}", ids.join(", ")));
    }
    for (rank, id) in plan.order.iter().enumerate() {
        if let Some(l) = loops.iter_mut().find(|l| &l.id == id && planned.contains(&l.id)) {
            l.plan_rank = Some(rank);
        }
    }
    for d in &plan.depends {
        if !on_board(loops, &d.on) {
            continue;
        }
        let Some(l) = loops.iter_mut().find(|l| l.id == d.story && planned.contains(&l.id)) else { continue };
        if l.depends_on.contains(&d.on) {
            continue;
        }
        l.depends_on.push(d.on.clone());
        l.inferred.push((d.on.clone(), d.why.clone()));
        lines.push(format!("{} waits on {}: {}", d.story, d.on, d.why));
    }
    for id in &plan.alone {
        if let Some(l) = loops.iter_mut().find(|l| &l.id == id && planned.contains(&l.id)) {
            l.alone = true;
            lines.push(format!("{id} runs alone"));
        }
    }
    for group in &plan.conflicts {
        // Only planned stories take new entries; the gate checks both sides.
        for l in loops.iter_mut().filter(|l| group.contains(&l.id) && planned.contains(&l.id)) {
            for other in group.iter().filter(|o| **o != l.id) {
                if !l.conflicts.contains(other) {
                    l.conflicts.push(other.clone());
                }
            }
        }
        lines.push(format!("{} never together", group.join(" + ")));
    }
    for (id, a) in &plan.assign {
        let Some(l) = loops.iter_mut().find(|l| &l.id == id && planned.contains(&l.id)) else { continue };
        l.assigned_author = a.author.clone();
        l.assigned_reviewer = a.reviewer.clone();
        l.subagent = a.subagent.clone();
        let mut line = id.clone();
        if let Some(author) = &a.author {
            line.push_str(&format!(" → {author}"));
        }
        if let Some(sub) = &a.subagent {
            line.push_str(&format!(" (subagent {sub})"));
        }
        if let Some(rev) = &a.reviewer {
            line.push_str(&format!("{} review {rev}", if a.author.is_some() || a.subagent.is_some() { "," } else { "" }));
        }
        if a.author.is_some() || a.subagent.is_some() || a.reviewer.is_some() {
            lines.push(line);
        }
    }
    PlanApplied { max_parallel: plan.max_parallel, lines }
}

/// The subagent an edit run on `engine` may use: a subagent is a claude
/// feature and belongs to the plan's (claude) author, so a story that fell
/// back to another engine runs without one.
fn edit_subagent(engine: &str, story: &StoryLoop) -> Option<String> {
    story.subagent.clone().filter(|_| engine == "claude")
}

/// Pick a reviewer ≠ author (and ≠ `avoid`) that still has a free engine slot
/// (`avail(e) > 0`). `engines` are the available ones. `None` when no distinct,
/// non-exhausted engine exists.
fn pick_reviewer(
    engines: &[String],
    author: &str,
    avoid: Option<&str>,
    avail: &dyn Fn(&str) -> usize,
) -> Option<String> {
    engines
        .iter()
        .find(|e| e.as_str() != author && Some(e.as_str()) != avoid && avail(e) > 0)
        .cloned()
}

/// The reviewer for `l`'s review step: an available engine ≠ its author (and
/// ≠ its `avoid_engine`) with a free slot; with only the author's engine
/// configured, the author reviews its own work (a fresh, read-only session).
/// `None` while the engine it needs is busy or unavailable.
fn pick_review_engine(
    l: &StoryLoop,
    engines: &[String],
    usable: &[String],
    avail: &dyn Fn(&str) -> usize,
) -> Option<String> {
    let author = l.author.clone().unwrap_or_default();
    // The plan's preferred reviewer, checked against the story's ACTUAL author
    // (the plan may name a reviewer without an author): reviewer ≠ author holds
    // whenever another engine exists; alone, the author reviews itself.
    let alone_engine = engines.iter().all(|e| e.as_str() == author.as_str());
    if let Some(pref) = l.assigned_reviewer.as_deref() {
        let distinct = pref != author.as_str() || alone_engine;
        if distinct && Some(pref) != l.avoid_engine.as_deref() && usable.iter().any(|u| u == pref) && avail(pref) > 0 {
            return Some(pref.to_string());
        }
    }
    pick_reviewer(usable, &author, l.avoid_engine.as_deref(), avail).or_else(|| {
        let alone = engines.iter().all(|e| e.as_str() == author.as_str());
        (alone && usable.contains(&author) && avail(&author) > 0).then_some(author)
    })
}

/// The engines that may review `l` this session: those of `engines` among
/// `caps.reviewers` (all of `engines` when unset). With none of them
/// configured, only its author (it reviews itself, as a single engine does).
fn review_pool(l: &StoryLoop, engines: &[String], caps: &Caps) -> Vec<String> {
    let pool: Vec<String> = engines.iter().filter(|e| caps.may_review(e)).cloned().collect();
    if pool.is_empty() {
        l.author.iter().cloned().collect()
    } else {
        pool
    }
}

/// The engines of `engines` that may review a ticket whose "Use … instead"
/// answer chose `swap` (spec §6.4): every one that is not its writer `swap`,
/// not its author and not its `avoid_engine`, whatever the run's reviewers.
fn swap_review_pool(l: &StoryLoop, swap: &str, engines: &[String]) -> Vec<String> {
    engines
        .iter()
        .filter(|e| e.as_str() != swap && Some(e.as_str()) != l.author.as_deref() && Some(e.as_str()) != l.avoid_engine.as_deref())
        .cloned()
        .collect()
}

/// The reviewer of a swapped ticket: of its `swap_review_pool` among the
/// `usable` engines, the run's reviewers when any of them is usable, else
/// any other; the plan's reviewer first when it is among those. Never the
/// writer, also when it is the only reviewer: with no other engine usable,
/// or none with a free slot, the review waits (`None`).
fn pick_swap_reviewer(l: &StoryLoop, swap: &str, usable: &[String], caps: &Caps, avail: &dyn Fn(&str) -> usize) -> Option<String> {
    let others = swap_review_pool(l, swap, usable);
    let reviewers: Vec<String> = others.iter().filter(|e| caps.may_review(e)).cloned().collect();
    let pool = if reviewers.is_empty() { others } else { reviewers };
    let planned = l.assigned_reviewer.as_deref().filter(|p| pool.iter().any(|e| e == p) && avail(p) > 0);
    planned.map(str::to_string).or_else(|| pool.into_iter().find(|e| avail(e) > 0))
}

/// The author or fixer of a ticket whose answer chose `swap`: that engine,
/// when it is usable this tick and has a free slot. Otherwise `None` and the
/// step waits: no implementer stands in, and `Caps::may_implement`,
/// `assigned_author` and `avoid_engine` are not asked (spec §6.4).
fn pick_swap_author(swap: &str, usable: &[String], avail: &dyn Fn(&str) -> usize) -> Option<String> {
    (usable.iter().any(|e| e == swap) && avail(swap) > 0).then(|| swap.to_string())
}

/// `pick_review_engine` within the session's reviewers: the plan's reviewer
/// counts only when it is one, and with another reviewer configured the step
/// waits for it rather than fall back to the author. A swapped ticket is
/// `pick_swap_reviewer`'s.
fn pick_session_reviewer(l: &StoryLoop, engines: &[String], usable: &[String], caps: &Caps, avail: &dyn Fn(&str) -> usize) -> Option<String> {
    if let Some(swap) = l.swap_engine.as_deref() {
        return pick_swap_reviewer(l, swap, usable, caps, avail);
    }
    let pool = review_pool(l, engines, caps);
    let usable: Vec<String> = usable.iter().filter(|e| pool.contains(e)).cloned().collect();
    pick_review_engine(l, &pool, &usable, avail)
}

/// The configured engines that could run `l`'s next engine step, or `None`
/// when the story needs no engine now (terminal, in flight, not yet due, or
/// waiting on a dependency). Mirrors the planner's picks: authors and fixers
/// are implementers; a fresh fix needs its author's engine
/// (any implementer when the author is not one); a reviewer is one of the
/// reviewers and never the author (a reviewer set of only the author reviews
/// itself); `avoid_engine` is skipped; a Judge or consult call needs the
/// Orchestrator's engine (none while it is not `Up`: `plan` waits or parks
/// for that itself). An author or fix step in a held component needs none:
/// the machine, not an engine, holds it back. A swapped ticket's author and
/// fix need its `swap_engine` alone, and its review `swap_review_pool`.
fn step_engines(l: &StoryLoop, loops: &[StoryLoop], engines: &[String], caps: &Caps) -> Option<Vec<String>> {
    if author_or_fix_held(l, &held_components(loops)) {
        return None;
    }
    if needs_orchestrator(l, caps).is_some() {
        return match &caps.orchestrator {
            OrchestratorState::Up(e) => Some(vec![e.clone()]),
            _ => None,
        };
    }
    let author = l.author.clone().unwrap_or_default();
    let avoid = l.avoid_engine.as_deref();
    let swap = l.swap_engine.as_deref();
    let authors = || -> Vec<String> {
        match swap {
            Some(s) => engines.iter().filter(|e| e.as_str() == s).cloned().collect(),
            None => engines.iter().filter(|e| caps.may_implement(e) && Some(e.as_str()) != avoid).cloned().collect(),
        }
    };
    let reviewers = || -> Vec<String> {
        if let Some(s) = swap {
            return swap_review_pool(l, s, engines);
        }
        let pool = review_pool(l, engines, caps);
        if pool.iter().all(|e| e.as_str() == author) {
            vec![author.clone()]
        } else {
            pool.into_iter().filter(|e| e.as_str() != author && Some(e.as_str()) != avoid).collect()
        }
    };
    match &l.phase {
        Phase::Ready
            if l.depends_on.iter().all(|d| dep_satisfied(d, loops))
                && blocked_by(l, loops, &mut HashSet::new(), caps.replan_pending).is_none() =>
        {
            Some(authors())
        }
        Phase::Waiting { step, until, .. } if caps.now >= *until => Some(match step {
            Step::Author | Step::Fix => authors(),
            Step::Review => reviewers(),
            // Due Judge and consult restarts are `needs_orchestrator`'s, above.
            Step::Resolve | Step::Consult => vec![],
        }),
        Phase::Authored => Some(reviewers()),
        Phase::Reviewed(Verdict::Fail(_)) | Phase::Verified(QcOutcome::Fail(_)) if l.iter < caps.max_iterations => {
            Some(if swap.is_some() {
                authors()
            } else if author.is_empty() || caps.may_implement(&author) {
                engines.iter().filter(|e| **e == author).cloned().collect()
            } else {
                authors()
            })
        }
        _ => None,
    }
}

/// Ruling R11: whether some story's next step is held back only by engine
/// health. Engines exist that could run it, but none can start a run now:
/// each is unavailable (paused) or at a parallel cap of 0 (paced). A story
/// whose step has no configured engine at all is not held back by health.
fn blocked_on_engine_health(loops: &[StoryLoop], engines: &[String], caps: &Caps) -> bool {
    let can_run = |e: &String| {
        caps.available.contains(e) && caps.engine_parallel.get(e).copied().unwrap_or(caps.max_parallel) > 0
    };
    loops.iter().any(|l| {
        step_engines(l, loops, engines, caps).is_some_and(|eligible| !eligible.is_empty() && !eligible.iter().any(can_run))
    })
}

/// Author selection among engines that have a free slot. Among eligible engines, pick the one authoring the fewest in-flight
/// stories, plus authors handed out this tick (`assigned`). `None` if every
/// eligible engine is at capacity.
///
/// `engines` are the available implementers
/// (`plan` passes only `Caps::may_implement` ones); `avoid` (a story's
/// `avoid_engine`) is never picked.
fn pick_author(
    loops: &[StoryLoop],
    engines: &[String],
    assigned: &std::collections::HashMap<String, usize>,
    avail: &dyn Fn(&str) -> usize,
    avoid: Option<&str>,
) -> Option<String> {
    engines
        .iter()
        .filter(|e| Some(e.as_str()) != avoid && avail(e) > 0)
        .min_by_key(|e| {
            let in_flight_ct = loops
                .iter()
                .filter(|l| in_flight(&l.phase) && l.author.as_deref() == Some(e.as_str()))
                .count();
            in_flight_ct + assigned.get(e.as_str()).copied().unwrap_or(0)
        })
        .cloned()
}

/// Whether a re-plan is pending and some `Ready` story is held (not parked)
/// only because a dependency the plan inferred has parked or errored. Such a
/// story counts as waiting, so the session does not end `Drained` before the
/// re-plan can drop that dependency.
fn held_for_replan(loops: &[StoryLoop], caps: &Caps) -> bool {
    caps.replan_pending
        && loops.iter().any(|l| {
            l.phase == Phase::Ready
                && blocked_by(l, loops, &mut HashSet::new(), false).is_some()
                && blocked_by(l, loops, &mut HashSet::new(), true).is_none()
        })
}

/// The deterministic `RulePlanner`: pure function from board snapshot → actions.
///
/// `inflight_by_engine[e]` is the count of engine sessions of `e` currently
/// running (author/review/fix/resolve), authoritative from the executor;
/// `qc_inflight` is the count of QC runs currently active. Both let this
/// otherwise-pure function respect concurrency already in flight without
/// re-deriving it from the board (the board only tracks per-story phase, not
/// which engine is busy).
pub fn plan(
    loops: &[StoryLoop],
    engines: &[String],
    caps: &Caps,
    inflight_by_engine: &std::collections::HashMap<String, usize>,
    qc_inflight: usize,
) -> Vec<Action> {
    // Over a guardrail: start no new engine run, but let the running ones finish
    // so their work is reaped (committed, on the board) before the session stops.
    // Halting mid-run would orphan an engine whose result nobody collects.
    // Engine-free terminal steps (Finalize/Park) still apply, so a story whose
    // review just passed lands instead of being redone next session.
    if caps.over_wall_clock {
        let within = Caps { over_wall_clock: false, ..caps.clone() };
        let terminal: Vec<Action> = plan(loops, engines, &within, inflight_by_engine, qc_inflight)
            .into_iter()
            .filter(|a| matches!(a, Action::Finalize { .. } | Action::Park { .. }))
            .collect();
        if !terminal.is_empty() {
            return terminal;
        }
        let busy = inflight_by_engine.values().any(|&n| n > 0) || qc_inflight > 0;
        if busy {
            return Vec::new();
        }
        return vec![Action::Halt { reason: HaltReason::WallClock }];
    }

    let mut actions = Vec::new();

    // Order stories by plan rank (unplanned last), then priority, then declared
    // order for all decisions below.
    let mut ordered: Vec<&StoryLoop> = loops.iter().collect();
    ordered.sort_by(|a, b| {
        a.plan_rank.unwrap_or(usize::MAX).cmp(&b.plan_rank.unwrap_or(usize::MAX))
            .then(a.priority.cmp(&b.priority))
            .then(a.order.cmp(&b.order))
    });

    // Components whose checks can't run on this machine: their stories start
    // no author or fix run (those run checks); reviews, Judge runs and
    // finalizes still go ahead.
    let held = held_components(loops);

    // 1. Terminal decisions — no slot consumed.
    let mut over_limit: HashSet<String> = HashSet::new();
    for l in &ordered {
        // A story that used up its own time limit parks; the others
        // continue. Only a story that would otherwise start more engine work
        // is parked (a passing review still lands: it costs nothing more).
        if story_over_limit(l, caps) {
            if let Some(reason) = story_limit_reason(l, caps) {
                actions.push(Action::Park { story: l.id.clone(), reason, blocked: false });
                over_limit.insert(l.id.clone());
                continue;
            }
        }
        // Needs the Orchestrator, which is down with no known return (spec
        // §6): park only this story. While it is back later, the story waits.
        if caps.orchestrator == OrchestratorState::Down {
            if let Some(detail) = needs_orchestrator(l, caps) {
                let reason = with_attempts(&format!("{ORCH_UNAVAILABLE}: {detail}"), &l.attempts);
                actions.push(Action::Park { story: l.id.clone(), reason, blocked: false });
                over_limit.insert(l.id.clone());
                continue;
            }
        }
        match &l.phase {
            // A passing review hands off to QC when QC is on and the story has a
            // design reference to verify against; otherwise it lands.
            Phase::Reviewed(Verdict::Pass) if !(caps.qc_enabled && story_wants_qc(l)) => {
                actions.push(Action::Finalize { story: l.id.clone(), flagged: false });
            }
            // The same blocking issue survived its fix, or every fix round is
            // spent: another plain fix round would just loop. The Orchestrator
            // gets one repair round per error first (spec §5.3, step 2c'); once
            // that error's round is spent, park for a human rather than land
            // work that review or the checks reject.
            Phase::Reviewed(Verdict::Fail(_)) if checks_stuck(l, caps).is_some_and(|(b, _)| !may_consult(l, &b, caps)) => {
                let head = checks_stuck(l, caps).map(|(_, r)| r).unwrap_or_default();
                let reason = with_attempts(&head, &tried_list(l));
                actions.push(Action::Park { story: l.id.clone(), reason, blocked: false });
                over_limit.insert(l.id.clone());
            }
            Phase::Verified(QcOutcome::Pass) => {
                actions.push(Action::Finalize { story: l.id.clone(), flagged: false });
            }
            // Not engine-fixable — park it flagged WITHOUT burning an iteration.
            Phase::Verified(QcOutcome::Unavailable(_)) => {
                actions.push(Action::Finalize { story: l.id.clone(), flagged: true });
            }
            Phase::Verified(QcOutcome::Fail(_)) if l.iter >= caps.max_iterations => {
                actions.push(Action::Finalize { story: l.id.clone(), flagged: true });
            }
            // Terminal, off-board — like Errored, no action and no dep satisfied.
            Phase::Parked(_) => {}
            // Over the decision cap: exhausted automated resolution — park for a
            // human regardless of mode (the cap is the hard backstop). Emitting a
            // terminal Park (not Resolve) keeps the executor from asking the Judge again.
            Phase::AwaitingDecision(_) if l.decisions >= caps.max_iterations => {
                actions.push(Action::Park { story: l.id.clone(), reason: "decision cap reached".into(), blocked: false });
            }
            // A dependency that parked or errored can never be satisfied: park
            // the dependent too, so its feature completes and still gets its
            // (incomplete) PR instead of the session draining around it.
            Phase::Ready => {
                if let Some(reason) = blocked_by(l, loops, &mut HashSet::new(), caps.replan_pending) {
                    actions.push(Action::Park { story: l.id.clone(), reason, blocked: true });
                }
            }
            _ => {}
        }
    }

    // A story parked above starts nothing further this tick.
    ordered.retain(|l| !over_limit.contains(&l.id));

    // Per-engine availability: cap(e) - (already-running + handed-out-this-tick).
    let engine_cap = |e: &str| -> usize {
        caps.engine_parallel.get(e).copied().unwrap_or(caps.max_parallel)
    };
    let mut used: std::collections::HashMap<String, usize> = std::collections::HashMap::new(); // engine slots taken this tick
    // `avail` reads current usage; callers must update `used` after taking a slot.
    macro_rules! avail {
        () => {
            |e: &str| -> usize {
                engine_cap(e).saturating_sub(
                    inflight_by_engine.get(e).copied().unwrap_or(0)
                        + used.get(e).copied().unwrap_or(0),
                )
            }
        };
    }

    // QC slots (emulator singleton by default).
    let mut qc_used = 0usize;
    let qc_avail = |qc_used: usize| -> usize { caps.qc_parallel.saturating_sub(qc_inflight + qc_used) };

    // 1b. QC review-passed stories, up to the QC slot budget.
    for l in &ordered {
        if !caps.qc_enabled || qc_avail(qc_used) == 0 { break; }
        if matches!(l.phase, Phase::Reviewed(Verdict::Pass)) && story_wants_qc(l) {
            actions.push(Action::Qc { story: l.id.clone() });
            qc_used += 1;
        }
    }

    // Only engines the fleet allows now are picked for any role, and only an
    // implementer authors, fixes or repairs.
    let usable: Vec<String> = engines.iter().filter(|e| caps.available.contains(e)).cloned().collect();
    let implementable: Vec<String> = usable.iter().filter(|e| caps.may_implement(e)).cloned().collect();

    // 2a. Review authored stories (consumes a reviewer engine slot), by one of
    // the session's reviewers. With only the author's engine among them, it
    // reviews its own work (a fresh, read-only session).
    for l in &ordered {
        if l.phase != Phase::Authored {
            continue;
        }
        let a = avail!();
        // None: the engine it needs is busy or unavailable; revisit next tick.
        if let Some(reviewer) = pick_session_reviewer(l, engines, &usable, caps, &a) {
            *used.entry(reviewer.clone()).or_insert(0) += 1;
            actions.push(Action::Review { story: l.id.clone(), reviewer });
        }
    }

    // 2b. Fix failed-under-cap stories (consumes the author engine's slot). A
    // story whose author is not an implementer is fixed by one that is; a
    // swapped one only by its engine (it waits for it).
    for l in &ordered {
        let failed = matches!(&l.phase, Phase::Reviewed(Verdict::Fail(_)))
            || matches!(&l.phase, Phase::Verified(QcOutcome::Fail(_)));
        if failed && l.iter < caps.max_iterations && !touches_held(l, &held) && checks_stuck(l, caps).is_none() {
            let author = l.author.clone().unwrap_or_default();
            let a = avail!();
            let fixer = if let Some(swap) = l.swap_engine.as_deref() {
                pick_swap_author(swap, &usable, &a)
            } else if author.is_empty() || caps.may_implement(&author) {
                (usable.contains(&author) && a(&author) > 0).then_some(author)
            } else {
                pick_author(loops, &implementable, &HashMap::new(), &a, l.avoid_engine.as_deref())
            };
            if let Some(author) = fixer {
                *used.entry(author.clone()).or_insert(0) += 1;
                actions.push(Action::Fix { story: l.id.clone(), author });
            }
        }
    }

    // The Orchestrator's engine, when it can take a call now (spec §6: while
    // it is back later or down, the stories that need it wait or park).
    let orchestrator = match &caps.orchestrator {
        OrchestratorState::Up(e) => Some(e.clone()),
        _ => None,
    };

    // 2c. Resolve a pending decision on the Orchestrator's engine, even when
    // it authored the story (spec §7: Munazir supplies the independence).
    // Consumes one of its slots.
    for l in &ordered {
        if let Phase::AwaitingDecision(_) = &l.phase {
            if l.decisions < caps.max_iterations {
                let a = avail!();
                if let Some(judge) = orchestrator.clone().filter(|e| a(e) > 0) {
                    *used.entry(judge.clone()).or_insert(0) += 1;
                    actions.push(Action::Resolve { story: l.id.clone(), judge });
                }
            }
        }
    }

    // 2c'. Consult the Orchestrator about a blocker before anything parks
    // (spec §5.2, §5.3): a story waiting for it, a due consult restart (none
    // while halting, like 2d), or a review stuck at the fix cap or on a
    // recurring finding while its repair budget lasts (not in a held
    // component: the repair's fix round could not run). One of its slots.
    // A halting session starts no consult (M7).
    for l in &ordered {
        if caps.halting {
            break;
        }
        let wants = match &l.phase {
            Phase::AwaitingOrchestrator(_) => true,
            Phase::Waiting { step: Step::Consult, until, .. } => caps.now >= *until,
            Phase::Reviewed(Verdict::Fail(_)) => !touches_held(l, &held) && needs_orchestrator(l, caps).is_some(),
            _ => false,
        };
        if !wants {
            continue;
        }
        let a = avail!();
        if let Some(engine) = orchestrator.clone().filter(|e| a(e) > 0) {
            *used.entry(engine.clone()).or_insert(0) += 1;
            actions.push(Action::Consult { story: l.id.clone(), engine });
        }
    }

    // `assigned` tracks authors handed out THIS tick so parallel cold-start
    // dispatches spread across engines instead of all landing on the first one.
    let mut assigned: std::collections::HashMap<String, usize> = std::collections::HashMap::new();

    // 2d. Re-dispatch waiting steps that are due (Ruling R12): to ANY eligible
    // available engine with a free slot, never `avoid_engine`. An author or fix
    // step prefers its own engine (`author`) when that can run; a review never
    // goes to the author (except a single engine reviewing itself). A swapped
    // story's author or fix restart goes to its engine alone, and its review
    // never to that engine. With no eligible engine free it stays waiting. A
    // halting session starts no restart (and does not wait for one, below).
    for l in &ordered {
        if caps.halting {
            break;
        }
        let Phase::Waiting { step, until, .. } = &l.phase else { continue };
        if caps.now < *until || author_or_fix_held(l, &held) {
            continue;
        }
        let a = avail!();
        let avoid = l.avoid_engine.as_deref();
        match step {
            Step::Author | Step::Fix => {
                let picked = match l.swap_engine.as_deref() {
                    Some(swap) => pick_swap_author(swap, &usable, &a),
                    None => l
                        .author
                        .clone()
                        .filter(|e| Some(e.as_str()) != avoid && implementable.contains(e) && a(e) > 0)
                        .or_else(|| pick_author(loops, &implementable, &assigned, &a, avoid)),
                };
                let Some(engine) = picked else {
                    continue;
                };
                *assigned.entry(engine.clone()).or_insert(0) += 1;
                *used.entry(engine.clone()).or_insert(0) += 1;
                actions.push(match step {
                    Step::Fix => Action::Fix { story: l.id.clone(), author: engine },
                    _ => Action::Dispatch { story: l.id.clone(), author: engine },
                });
            }
            Step::Review => {
                let Some(reviewer) = pick_session_reviewer(l, engines, &usable, caps, &a) else { continue };
                *used.entry(reviewer.clone()).or_insert(0) += 1;
                actions.push(Action::Review { story: l.id.clone(), reviewer });
            }
            // A due consult restart is step 2c''s.
            Step::Consult => continue,
            // A Judge restart goes to the Orchestrator's engine, like 2c.
            Step::Resolve => {
                let Some(judge) = orchestrator.clone().filter(|e| a(e) > 0) else { continue };
                *used.entry(judge.clone()).or_insert(0) += 1;
                actions.push(Action::Resolve { story: l.id.clone(), judge });
            }
        }
    }

    // 3. Dispatch new ready stories with dependencies satisfied. A story the
    // plan marks `alone`, or that conflicts with an active story, waits (it
    // stays Ready and does not stop later stories being considered). Active =
    // not Ready/InReview/Parked/Errored, plus stories dispatched this tick.
    // A story that can't progress this session (held by the machine, or whose
    // next author/fix run is in a held component) is not active: it would
    // hold an alone story back until the session ends.
    let mut active: Vec<&StoryLoop> = loops
        .iter()
        .filter(|l| !matches!(l.phase, Phase::Ready | Phase::InReview | Phase::Parked(_) | Phase::Errored))
        .filter(|l| !matches!(l.phase, Phase::MachineHeld { .. }) && !author_or_fix_held(l, &held))
        .collect();
    for l in &ordered {
        // A halting session starts NO new stories (but the continuation sections
        // above still drain in-flight work through review → QC → finalize).
        if caps.halting {
            break;
        }
        if l.phase == Phase::Ready && !touches_held(l, &held) && l.depends_on.iter().all(|d| dep_satisfied(d, loops)) {
            if (l.alone && !active.is_empty())
                || active.iter().any(|o| o.alone || l.conflicts.contains(&o.id) || o.conflicts.contains(&l.id))
            {
                continue;
            }
            let a = avail!();
            let avoid = l.avoid_engine.as_deref();
            // The plan's author, while that engine is a usable implementer:
            // only it is used, and the story waits this tick if it has no free
            // slot. Otherwise (paused / unauthenticated, or not an
            // implementer): rule pick among the implementers. A swapped
            // story: its engine alone, and it waits this tick without one.
            let planned = l.assigned_author.as_deref().filter(|e| {
                Some(*e) != avoid && implementable.iter().any(|u| u == e)
            });
            let picked = match (l.swap_engine.as_deref(), planned) {
                (Some(swap), _) => match pick_swap_author(swap, &usable, &a) {
                    Some(e) => Some(e),
                    None => continue,
                },
                (None, Some(e)) if a(e) > 0 => Some(e.to_string()),
                (None, Some(_)) => continue,
                (None, None) => pick_author(loops, &implementable, &assigned, &a, avoid),
            };
            match picked {
                Some(author) => {
                    active.push(l);
                    *assigned.entry(author.clone()).or_insert(0) += 1;
                    *used.entry(author.clone()).or_insert(0) += 1;
                    actions.push(Action::Dispatch { story: l.id.clone(), author });
                }
                // Only this story's avoided engine was free; others may still fit.
                None if l.avoid_engine.is_some() => {}
                None => break, // every eligible engine is at capacity this tick
            }
        }
    }

    // 4. Nothing to do, nothing in flight, nothing waiting and nothing held
    // back only by engine health (Ruling R11: the session idles until an
    // engine is back rather than ending) → drained, or `MachineNotReady` when
    // a machine hold is what is left (nothing inside the session lifts it, so
    // the session ends and ▶ resumes it; a wait for an author or fix in a held
    // component keeps nothing alive). A halting session waits for neither:
    // such stories stay where they are, and the halt says the user stopped
    // it, not that the work ran out.
    let running = loops.iter().filter(|l| in_flight(&l.phase)).count();
    // A story that needs the Orchestrator while it is back later waits for it
    // (spec §6), without spending its budget.
    let awaits_orchestrator = matches!(caps.orchestrator, OrchestratorState::BackAt(_))
        && loops.iter().any(|l| needs_orchestrator(l, caps).is_some() && !author_or_fix_held(l, &held));
    let waiting = !caps.halting
        && (loops.iter().any(|l| matches!(l.phase, Phase::Waiting { .. }) && !author_or_fix_held(l, &held))
            || blocked_on_engine_health(loops, engines, caps)
            || held_for_replan(loops, caps)
            || awaits_orchestrator);
    if actions.is_empty() && running == 0 && !waiting {
        let reason = if caps.halting {
            HaltReason::Stopped
        } else if !held.is_empty() {
            HaltReason::MachineNotReady
        } else {
            HaltReason::Drained
        };
        return vec![Action::Halt { reason }];
    }
    actions
}

/// Session-level decision-log event, emitted on the `judge-progress` channel.
#[derive(Serialize, Clone, Debug)]
pub struct JudgeEvent {
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")] pub story: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub engine: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub verdict: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub iter: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")] pub running: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")] pub queued: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")] pub reason: Option<String>,
    /// The feature's display name, on PR events.
    #[serde(skip_serializing_if = "Option::is_none")] pub feature: Option<String>,
    /// The PR's URL, on `pr_opened`.
    #[serde(skip_serializing_if = "Option::is_none")] pub url: Option<String>,
    /// The component's display name, on `red_base` and `machine_paused`.
    #[serde(skip_serializing_if = "Option::is_none")] pub component: Option<String>,
    /// Unix seconds when a paced engine's usage window resets, on `engine_paced`.
    #[serde(skip_serializing_if = "Option::is_none")] pub until: Option<u64>,
    /// The question of a `needs_decision` or `decision`, on one line, at most 300 characters.
    #[serde(skip_serializing_if = "Option::is_none")] pub question: Option<String>,
    /// The answer of a `decision`, on one line, at most 300 characters.
    #[serde(skip_serializing_if = "Option::is_none")] pub answer: Option<String>,
    /// The tickets a PR carried, on `pr_opened` (left out when none were recorded).
    #[serde(skip_serializing_if = "Option::is_none")] pub tickets: Option<Vec<crate::delivery::PrTicket>>,
    /// Whether the PR was opened as a draft because tickets were parked, on `pr_opened`.
    #[serde(skip_serializing_if = "Option::is_none")] pub incomplete: Option<bool>,
    /// What the park's notice offers (`park_offer`), on every `parked`.
    #[serde(skip_serializing_if = "Option::is_none")] pub offer: Option<crate::answers::Offer>,
    /// On a `pr_opened` whose PR delivery did not change (`delivery::Delivery::unchanged`):
    /// it raises no notice and is not counted in the run's PRs.
    #[serde(skip_serializing_if = "Option::is_none")] pub unchanged: Option<bool>,
}

/// `s` on one line (whitespace runs become one space), cut to 300 characters with "…". `None` when empty.
fn event_text(s: &str) -> Option<String> {
    let one = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.is_empty() {
        None
    } else if one.chars().count() > 300 {
        Some(format!("{}…", one.chars().take(300).collect::<String>()))
    } else {
        Some(one)
    }
}

/// `items` with every repeat removed, in first-seen order (two components can run the same command).
fn unique_in_order(items: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for i in items {
        if !out.contains(&i) {
            out.push(i);
        }
    }
    out
}

/// A ``check `<cmd>` ...`` line with a command over 60 characters: the command cut to 60 characters and "…".
fn short_check(line: &str) -> String {
    let Some(rest) = line.strip_prefix("check `") else { return line.to_string() };
    let Some(end) = rest.find('`') else { return line.to_string() };
    let (cmd, tail) = rest.split_at(end);
    if cmd.chars().count() <= 60 {
        return line.to_string();
    }
    format!("check `{}…{tail}", cmd.chars().take(60).collect::<String>())
}

/// The first line of each issue (without a trailing ":", cut to 160 characters with "…"), at most three, joined with "; ",
/// then " and N more". Issues starting with `baseline::LEAVE_ALONE_PREFIX` are left out. "" when none.
pub(crate) fn issues_summary(issues: &[String]) -> String {
    let lines: Vec<String> = issues
        .iter()
        .filter(|i| !i.starts_with(crate::baseline::LEAVE_ALONE_PREFIX))
        .map(|i| {
            let first = i.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
            let first = first.strip_suffix(':').unwrap_or(first);
            let first = defuse_separators(first);
            let first = short_check(&first);
            if first.chars().count() > 160 {
                format!("{}…", first.chars().take(160).collect::<String>())
            } else {
                first.to_string()
            }
        })
        .collect();
    let mut out = lines.iter().take(3).cloned().collect::<Vec<_>>().join("; ");
    if lines.len() > 3 {
        out.push_str(&format!(" and {} more", lines.len() - 3));
    }
    out
}

impl JudgeEvent {
    fn kind(kind: &str) -> Self {
        JudgeEvent { kind: kind.into(), story: None, engine: None, role: None,
            verdict: None, iter: None, running: None, queued: None, reason: None,
            feature: None, url: None, component: None, until: None, question: None, answer: None, tickets: None, incomplete: None,
            offer: None, unchanged: None }
    }

    pub fn started(queued: usize) -> Self { let mut e = Self::kind("started"); e.queued = Some(queued); e }
    pub fn stopped() -> Self { Self::kind("stopped") }

    /// The run time limit was hit while engines were still running: nothing new
    /// starts, and the session stops once they finish. `reason` is
    /// `"wall_clock"`, matching the `halt` event that follows (older timelines
    /// also hold `"budget"`, a cost limit no longer used).
    pub fn limit_reached(reason: &str, running: usize) -> Self {
        let mut e = Self::kind("limit_reached");
        e.reason = Some(reason.into());
        e.running = Some(running);
        e
    }

    /// The session's summary file was written; `path` (in `reason`) is its path.
    pub fn run_summary(path: &str) -> Self { let mut e = Self::kind("run_summary"); e.reason = Some(path.into()); e }

    /// A plain run-log line from start-of-run pre-flight, carried in `reason`.
    pub fn preflight(line: &str) -> Self { let mut e = Self::kind("preflight"); e.reason = Some(line.into()); e }

    /// `component`'s base already fails some tests; `reason` is the run-log
    /// line (see `baseline::red_base_line`).
    pub fn red_base(component: &str, line: &str) -> Self {
        let mut e = Self::kind("red_base");
        e.component = Some(component.into());
        e.reason = Some(line.into());
        e
    }

    /// Story `story`'s checks saw tests fail once and pass on the re-run;
    /// `ids` (joined ", ", in `reason`) were not counted against it.
    pub fn flaky(story: &str, ids: &str) -> Self {
        let mut e = Self::kind("flaky");
        e.story = Some(story.into());
        e.reason = Some(ids.into());
        e
    }

    /// `component`'s checks can't run on this machine (`reason` says why): its
    /// stories are held until the user fixes the machine and presses ▶.
    pub fn machine_paused(component: &str, reason: &str) -> Self {
        let mut e = Self::kind("machine_paused");
        e.component = Some(component.into());
        e.reason = Some(reason.into());
        e
    }

    /// Adds the PR's tickets (left out when empty) and whether it is incomplete.
    pub fn with_pr_detail(mut self, tickets: &[crate::delivery::PrTicket], incomplete: bool) -> Self {
        self.tickets = if tickets.is_empty() { None } else { Some(tickets.to_vec()) };
        self.incomplete = Some(incomplete);
        self
    }

    /// A feature's PR in `component` was opened or updated.
    pub fn pr_opened(feature: &str, component: &str, url: &str, updated: bool) -> Self {
        let mut e = Self::kind("pr_opened");
        if updated {
            e.verdict = Some("updated".into());
        }
        e.feature = Some(feature.into());
        e.reason = Some(component.into());
        e.url = Some(url.into());
        e
    }

    /// Marks a `pr_opened` as one whose PR this delivery did not change.
    pub fn unchanged(mut self) -> Self {
        self.unchanged = Some(true);
        self
    }

    /// A completed feature had nothing to deliver (no story of it finished);
    /// `reason` says so. A quiet `pr_skipped`: no notice, no incident.
    pub fn nothing_to_deliver(feature: &str, reason: &str) -> Self {
        let mut e = Self::kind("pr_skipped");
        e.feature = Some(feature.into());
        e.reason = Some(reason.into());
        e
    }

    /// Delivery deliberately left a feature's `component` alone (its PR is
    /// merged or closed, or the branch is already in its base); `reason` is
    /// `<component>: <why>`.
    pub fn pr_skipped(feature: &str, component: &str, why: &str) -> Self {
        let mut e = Self::kind("pr_skipped");
        e.feature = Some(feature.into());
        e.reason = Some(format!("{component}: {why}"));
        e
    }

    /// Every component's PR of the story's feature is open: the user can test it.
    pub fn ready_for_test(story: &str) -> Self {
        let mut e = Self::kind("ready_for_test");
        e.story = Some(story.into());
        e
    }

    /// A feature could not be delivered; `reason` says why.
    pub fn pr_failed(feature: &str, reason: &str) -> Self {
        let mut e = Self::kind("pr_failed");
        e.feature = Some(feature.into());
        e.reason = Some(reason.into());
        e
    }

    /// The Judge ruled on an out-of-scope change the author justified:
    /// `verdict` is `"keep"` or `"remove"`, `reason` the finding.
    pub fn scope_ruling(story: &str, keep: bool, finding: &str) -> Self {
        let mut e = Self::kind("scope");
        e.story = Some(story.into());
        e.verdict = Some(if keep { "keep" } else { "remove" }.into());
        e.reason = Some(finding.into());
        e
    }

    /// Mezkaa's build/test checks failed after a run; a fix run follows.
    pub fn checks_failed(story: &str, issues: &[String]) -> Self {
        let mut e = Self::kind("checks");
        e.story = Some(story.into());
        e.verdict = Some("fail".into());
        let summary = issues_summary(issues);
        e.reason = if summary.is_empty() { None } else { Some(summary) };
        e
    }

    /// Mezkaa's build/test checks passed: `reason` names the commands.
    pub fn checks_passed(story: &str, commands: &[String]) -> Self {
        let mut e = Self::kind("checks_passed");
        e.story = Some(story.into());
        let names: Vec<String> = commands.iter().take(3).map(|c| format!("`{c}`")).collect();
        let mut reason = names.join(", ");
        if commands.len() > 3 {
            reason.push_str(&format!(" and {} more", commands.len() - 3));
        }
        e.reason = Some(reason);
        e
    }

    /// How one worker run ended when it did not complete: `role` is the step
    /// (`author`/`fix`/`review`/`resolve`), `reason` the outcome's label.
    pub fn outcome(story: &str, engine: &str, step: Step, label: &str) -> Self {
        let mut e = Self::kind("outcome");
        e.story = Some(story.into());
        e.engine = Some(engine.into());
        e.role = Some(step_name(step).into());
        e.reason = Some(label.into());
        e
    }

    /// What recovery does about it (`"restart 1"`, `"wait until 14:31"`, a
    /// completed run's `"warning: …"`), in `reason`.
    pub fn recovery(story: &str, action_text: &str) -> Self {
        let mut e = Self::kind("recovery");
        e.story = Some(story.into());
        e.reason = Some(action_text.into());
        e
    }

    /// A story is waiting; `reason` carries why plus the wake time as local HH:MM.
    pub fn waiting(story: &str, reason: &str, until: u64) -> Self {
        let mut e = Self::kind("waiting");
        e.story = Some(story.into());
        e.reason = Some(format!("{reason}; waiting until {}", crate::outcome::local_hhmm(until)));
        e
    }

    /// The fleet paused `engine` (a circuit breaker, rate limit or auth
    /// failure); `reason` says why. Only that engine stops taking work.
    pub fn engine_paused(engine: &str, reason: &str) -> Self {
        let mut e = Self::kind("engine_paused");
        e.engine = Some(engine.into());
        e.reason = Some(reason.into());
        e
    }

    /// Usage pacing changed for `engine`. `verdict` is "stopped", "slowed" or
    /// "normal"; `percent` goes to `reason` as "99%".
    pub fn engine_paced(engine: &str, verdict: &str, percent: Option<u32>, until: Option<u64>) -> Self {
        let mut e = Self::kind("engine_paced");
        e.engine = Some(engine.into());
        e.verdict = Some(verdict.into());
        e.reason = percent.map(|p| format!("{p}%"));
        e.until = until;
        e
    }

    /// A paused `engine` can take work again.
    pub fn engine_resumed(engine: &str) -> Self {
        let mut e = Self::kind("engine_resumed");
        e.engine = Some(engine.into());
        e
    }

    /// The Orchestrator's run plan was applied: `lines` (its summary, then one
    /// line per change) joined by newlines in `reason`.
    pub fn plan(lines: &[String]) -> Self {
        let mut e = Self::kind("plan");
        e.reason = Some(lines.join("\n"));
        e
    }

    /// No plan was applied (`why`: the validation errors, or how the planning
    /// call failed); `RulePlanner` (or the last plan) runs on.
    pub fn plan_rejected(why: &str) -> Self {
        let mut e = Self::kind("plan_rejected");
        e.reason = Some(why.into());
        e
    }
}

/// A step's name in events and attempt lines.
fn step_name(step: Step) -> &'static str {
    match step {
        Step::Author => "author",
        Step::Fix => "fix",
        Step::Review => "review",
        Step::Resolve => "resolve",
        Step::Consult => "consult",
    }
}

/// The side-effecting steps the loop performs; real impl drives Layer 2 runtime,
/// mock impl records calls. Author/fix edit + commit a branch; review is read-only.
pub trait RunSteps: Send + Sync {
    fn author(&self, story: &StoryLoop) -> RunOutcome;
    /// `Ok` is the reviewer's verdict; `Err` is a review run that did not
    /// complete (stall, crash, rate limit, ...), which is never a FAIL verdict.
    fn review(&self, story: &StoryLoop, reviewer: &str) -> Result<Verdict, WorkerOutcome>;
    fn fix(&self, story: &StoryLoop) -> RunOutcome;
    /// Build the story's branch, drive it to the target screen, screenshot it, and
    /// compare against the Figma frame.
    fn qc(&self, story: &StoryLoop) -> QcOutcome;
    /// Land a finished story. `Err` carries why it could not land (e.g. a merge
    /// conflict into its feature branch); the loop then parks the story.
    fn finalize(&self, story: &StoryLoop, flagged: bool) -> Result<(), String>;
    /// Dispatch the Judge engine (read-only; the Orchestrator's engine, which
    /// may be the story's author, spec §7) to answer a `PendingDecision`.
    /// Fail-closed: an empty `judge_engine` (the planner never sends one) must
    /// return `Basis::CannotDecide`, never a fabricated spec-derived answer.
    /// `Err` is a Judge run that did not complete (stall, crash, rate limit,
    /// ...): it is recovered like any worker run (Ruling R13).
    fn resolve(
        &self,
        story: &StoryLoop,
        pending: &crate::decision::PendingDecision,
        judge_engine: &str,
    ) -> Result<crate::decision::JudgeDecision, WorkerOutcome>;
    /// Append one decision to the story's durable decision log (audit trail).
    /// `debate` is the draft / critique / ruling trail, logged under the entry.
    fn log_decision(&self, story: &StoryLoop, question: &str, answer: &str, basis: &crate::decision::Basis, flagged: bool, debate: &[String]);
    /// Ask the Orchestrator `engine` (read-only) how to unblock `blocker`.
    /// `Ok(Ok(_))` is a validated answer; `Ok(Err(errors))` an answer that
    /// failed `intervention::parse_and_validate`; `Err` a run that did not
    /// complete (recovered like any worker run).
    fn consult(
        &self,
        story: &StoryLoop,
        blocker: &Blocker,
        engine: &str,
    ) -> Result<Result<Intervention, Vec<String>>, WorkerOutcome>;
    /// Record the Judge's ruling on an out-of-scope change in the story's
    /// scope record (`scope::save`): `Keep` adds it to `kept` with `why` as
    /// the justification, `Remove` adds `finding` to `removed`. Best-effort;
    /// called by `reap` with the board lock released.
    fn record_scope(&self, _story: &StoryLoop, _finding: &str, _why: &str, _r: crate::scope::ScopeRuling) {}
    /// Re-probe `engine`'s login after an auth failure with no other engine to
    /// switch to. `true` when it can run again. Slow (a real probe): `reap`
    /// calls it with the board lock released.
    fn recheck_engine(&self, _engine: &str) -> bool { false }
    /// The USD the story's last author/fix run cost, consumed by the call. The
    /// worker thread reads it into the run's `RunStats`.
    fn take_run_usd(&self, _story: &StoryLoop) -> f64 { 0.0 }
    /// The story's last engine run's (any step) latest rate-limit reading,
    /// consumed by the call. The worker thread reads it into the run's
    /// `Completion` for the session's `Fleet`.
    fn take_run_health(&self, _story: &StoryLoop) -> RunHealth { RunHealth::default() }
    /// The story's runs on an engine other than the step's own since the last
    /// call (the debate's Munazir runs), consumed by the call: each is reported
    /// to the `Fleet` under its own engine.
    fn take_side_reports(&self, _story: &StoryLoop) -> Vec<EngineReport> { Vec::new() }
    /// Where `story`'s author/fix runs may write, for the allowance a park
    /// offers (`park_offer`). `None` (the default) offers none.
    fn edit_reach(&self, _story: &StoryLoop) -> Option<EditReach> { None }
}

/// Where a story's author/fix runs may write, as `RealSteps::edit_policy`
/// builds their policy: its write roots (`writable`, the story's grants
/// included) and root denies (`denied`), with the `home` and `tmp` the
/// Orchestrator's allowance check reads.
#[derive(Clone, Debug, PartialEq)]
pub struct EditReach {
    pub writable: Vec<PathBuf>,
    pub denied: Vec<PathBuf>,
    pub home: PathBuf,
    pub tmp: PathBuf,
}

/// Where a story's durable decision log lives under a component root: one
/// Markdown file per story, keyed the same way as `story_worktree`.
pub fn decisions_path(root: &Path, story_id: &str) -> std::path::PathBuf {
    root.join(".mezkaa")
        .join("decisions")
        .join(format!("{}.md", crate::runtime::sanitize_branch(story_id)))
}

/// Append one already-formatted decision-log entry (see
/// `decision::format_decision_log_entry`) to `path`, creating the `decisions`
/// dir and file as needed. Pulled out as a pure(ish) free function so it is
/// unit-testable without constructing a `RealSteps`; callers wrap it in
/// `let _ = ...` — a decision-log write failure must never break the loop.
fn append_decision_entry(path: &Path, entry: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(f, "{entry}")
}

/// Read a story's decision log back as its non-empty lines; an absent file
/// yields an empty log (nothing decided yet for this story).
pub(crate) fn read_decision_entries(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        // Indented lines are an entry's debate trail, not decisions.
        .map(|s| s.lines().filter(|l| !l.starts_with(char::is_whitespace)).map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect())
        .unwrap_or_default()
}

/// Read a story's decision-log lines from its component root (empty when none).
/// Read-only reader behind the `read_story_decisions` command.
pub(crate) fn read_decisions_for(component_root: &str, story_id: &str) -> Vec<String> {
    read_decision_entries(&decisions_path(std::path::Path::new(component_root), story_id))
}

fn find_mut<'a>(loops: &'a mut [StoryLoop], id: &str) -> Option<&'a mut StoryLoop> {
    loops.iter_mut().find(|l| l.id == id)
}

/// Render a `Basis` for the `decision` `JudgeEvent`'s `verdict` field.
fn basis_str(b: &crate::decision::Basis) -> &'static str {
    match b {
        crate::decision::Basis::SpecDerived => "spec-derived",
        crate::decision::Basis::Assumption => "assumption",
        crate::decision::Basis::CannotDecide => "cannot-decide",
        crate::decision::Basis::Blocked => "blocked",
    }
}

/// The first issue of the latest review round (`cur`) that repeats one from
/// the round before it. `cur` must be that latest round (a checks failure
/// carries different issues and never matches).
fn recurring_finding(l: &StoryLoop, cur: &[String]) -> Option<String> {
    let n = l.findings.len();
    if n < 2 || l.findings[n - 1] != cur {
        return None;
    }
    recurring(&l.findings[n - 2], cur).into_iter().next()
}

/// The park-reason prefix for a story parked because the Orchestrator is
/// down. The tick `Action::Park` handler keys on it to send a completed-run
/// blocker to review instead of parking it, and `incident.rs` matches it
/// case-insensitively, so it must not be reworded in one place only.
pub(crate) const ORCH_UNAVAILABLE: &str = "Orchestrator unavailable";

/// A blocker of `kind` at `step`, fingerprinted (`intervention::signature`).
fn new_blocker(kind: BlockerKind, step: Step, detail: String) -> Blocker {
    Blocker { signature: crate::intervention::signature(&kind, &detail), kind, step, detail, completed: false }
}

/// The blocker behind an interrupted author/fix run that would park, when the
/// project itself may fix it (spec §5.2, §5.3): a denied call or sandbox
/// block, a blocking hook, or a worker stuck after its restarts. A login
/// failure is not project-fixable, and a review, Judge or consult run is not
/// a worker that could carry out a repair: those park as before.
fn run_blocker(o: &WorkerOutcome, step: Step) -> Option<Blocker> {
    use WorkerOutcome as W;
    if !matches!(step, Step::Author | Step::Fix) {
        return None;
    }
    let (kind, detail) = match o {
        W::PermissionDenied { detail } => (BlockerKind::Permission, detail.clone()),
        W::HookBlocked { detail } => (BlockerKind::HookBlocked, detail.clone()),
        W::Stalled { .. } | W::Timeout | W::Crashed { .. } | W::ContextExhausted | W::TurnLimit => {
            (BlockerKind::Stuck, o.label())
        }
        _ => return None,
    };
    Some(new_blocker(kind, step, detail))
}

/// The `ChecksStuck` blocker of a failed review round: its issues, resumed
/// by a fix round.
fn checks_stuck_blocker(issues: &[String]) -> Blocker {
    new_blocker(BlockerKind::ChecksStuck, Step::Fix, issues.join("\n"))
}

/// A failed review that another fix round would not get past: the same
/// finding recurred, or the fix cap is reached. Its `ChecksStuck` blocker and
/// the park reason it had before 1C.
fn checks_stuck(l: &StoryLoop, caps: &Caps) -> Option<(Blocker, String)> {
    let Phase::Reviewed(Verdict::Fail(cur)) = &l.phase else { return None };
    let reason = match recurring_finding(l, cur) {
        Some(issue) => format!("recurring review finding: {issue}"),
        None if l.iter >= caps.max_iterations => {
            let n = caps.max_iterations;
            let head = format!("review/checks still failing after {n} fix round{}", if n == 1 { "" } else { "s" });
            match issues_summary(cur) {
                s if s.is_empty() => head,
                s => format!("{head}: {s}"),
            }
        }
        None => return None,
    };
    Some((checks_stuck_blocker(cur), reason))
}

/// When `l`'s next step is a call of the Orchestrator, the detail it is
/// about: a blocker waiting for it, a `NEEDS_DECISION` under the decision
/// cap, a due consult or Judge restart, or a stuck review the repair budget
/// still covers. `None` otherwise.
fn needs_orchestrator(l: &StoryLoop, caps: &Caps) -> Option<String> {
    let due = |until: u64| caps.now >= until;
    match &l.phase {
        Phase::AwaitingOrchestrator(b) => Some(b.detail.clone()),
        Phase::AwaitingDecision(p) if l.decisions < caps.max_iterations => Some(p.question.clone()),
        Phase::Waiting { step: Step::Consult, until, .. } if due(*until) => {
            Some(l.consult_pending.as_ref().map_or_else(|| "(no detail)".to_string(), |b| b.detail.clone()))
        }
        Phase::Waiting { step: Step::Resolve, until, .. } if due(*until) => {
            Some(l.judge_pending.as_ref().map_or_else(|| "(no detail)".to_string(), |p| p.question.clone()))
        }
        Phase::Reviewed(Verdict::Fail(_)) => {
            checks_stuck(l, caps).filter(|(b, _)| may_consult(l, b, caps)).map(|(b, _)| b.detail)
        }
        _ => None,
    }
}

/// The parse-after-call half of a consult: the Orchestrator's answer text,
/// validated against the blocker (nothing is applied partly).
fn consult_from_text(text: &str, blocker: &Blocker, home: &Path, tmp: &Path) -> Result<Intervention, Vec<String>> {
    crate::intervention::parse_and_validate(text, blocker, home, tmp)
}

/// What a retried consult's blocker detail carries after the blocker's own
/// detail: why the Orchestrator's previous answer was refused.
const REFUSED_ANSWER: &str = "\n\nYour previous answer was refused: ";

/// A blocker's own detail, without a retry's refusal note.
fn blocker_detail(b: &Blocker) -> &str {
    b.detail.split(REFUSED_ANSWER).next().unwrap_or(&b.detail)
}

/// What Mezkaa tried for a story, for a park reason and the consult prompt:
/// "N fix round(s)" when at least one ran, then the story's attempt history.
pub(crate) fn tried_list(l: &StoryLoop) -> Vec<String> {
    let mut tried: Vec<String> = Vec::new();
    if l.iter > 0 {
        tried.push(format!("{} fix round{}", l.iter, if l.iter == 1 { "" } else { "s" }));
    }
    tried.extend(l.attempts.iter().cloned());
    tried
}

/// How a park reason names the blocker the Orchestrator chose to park on.
fn blocker_label(b: &Blocker) -> String {
    let first = b.detail.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    match b.kind {
        BlockerKind::Permission => format!("permission denied: {first}"),
        BlockerKind::HookBlocked => format!("blocked by hook: {first}"),
        BlockerKind::Stuck => first.to_string(),
        BlockerKind::ChecksStuck => match issues_summary(std::slice::from_ref(&b.detail)) {
            s if s.is_empty() => "checks still failing".to_string(),
            s => format!("checks still failing: {s}"),
        },
        BlockerKind::MergeConflict => first.to_string(),
    }
}

/// What a park comes from, as its call site knows it (never read from the
/// reason's text): it decides what the park's notice offers (`park_offer`).
#[derive(Clone, Copy, Debug)]
enum ParkOn<'a> {
    /// Anything else: a limit, a run error, a Judge's park, a login failure.
    Other,
    /// A dependency is parked or errored (`blocked_by`): the ticket waits for others.
    Blocked,
    /// The blocker the ticket parks on.
    Blocker(&'a Blocker),
}

/// What the run knows when a ticket parks: its engines (the ones Start found
/// usable), its `Caps`, and its steps (for `RunSteps::edit_reach`).
struct ParkCtx<'a> {
    engines: &'a [String],
    caps: &'a Caps,
    steps: &'a dyn RunSteps,
}

/// What the notice of `l`'s park offers besides "Try again" (spec §6, §6.3,
/// §6.4), decided under the board lock the caller holds, from facts only:
/// - a ticket parked because of others (`ParkOn::Blocked`) names the root
///   tickets it waits for (`waits_for`) and offers nothing else;
/// - otherwise the engines another writer could be (`engines_offered`), and,
///   for a sandbox write refusal, the path the run's own allowance check
///   accepts (`allowance`).
fn park_offer(l: &StoryLoop, loops: &[StoryLoop], on: ParkOn, run: &ParkCtx) -> crate::answers::Offer {
    let allow_path = match on {
        ParkOn::Blocked => {
            return crate::answers::Offer { waits_for: waits_for(l, loops), ..Default::default() };
        }
        ParkOn::Blocker(b) => allowance(l, b, run.steps),
        ParkOn::Other => None,
    };
    crate::answers::Offer { allow_path, engines: engines_offered(l, run.engines, run.caps), waits_for: Vec::new() }
}

/// The tickets at the root of what `story` waits for, found by walking
/// `depends_on`: a dependency that is `Parked`/`Errored` and itself waits for
/// nothing is a root; one that waits for others (parked because of its own
/// dependencies) hands on their roots; a `Ready` one (not parked yet) is
/// walked through, as `blocked_by` walks it. Sorted, no repeats. A
/// dependency cycle stops at the ticket already on the path.
pub(crate) fn waits_for(story: &StoryLoop, loops: &[StoryLoop]) -> Vec<String> {
    fn walk(story: &StoryLoop, loops: &[StoryLoop], path: &mut Vec<String>, out: &mut std::collections::BTreeSet<String>) {
        if path.contains(&story.id) {
            return;
        }
        path.push(story.id.clone());
        for dep in &story.depends_on {
            let Some(target) = loops.iter().find(|l| &l.id == dep) else { continue };
            match target.phase {
                Phase::Parked(_) | Phase::Errored => {
                    let mut inner = std::collections::BTreeSet::new();
                    walk(target, loops, path, &mut inner);
                    if inner.is_empty() {
                        out.insert(target.id.clone());
                    } else {
                        out.extend(inner);
                    }
                }
                Phase::Ready => walk(target, loops, path, out),
                _ => {}
            }
        }
        path.pop();
    }
    let mut out = std::collections::BTreeSet::new();
    walk(story, loops, &mut Vec::new(), &mut out);
    out.into_iter().collect()
}

/// The engines "Use … instead" offers for `l` (spec §6.4): those in `engines`
/// that can write and did not write it (its `author`; with
/// none yet, the run's `implementers`), each only when another engine of the
/// run is left to review it; at most 2, in `engines` order.
fn engines_offered(l: &StoryLoop, engines: &[String], caps: &Caps) -> Vec<String> {
    let wrote = |e: &str| match &l.author {
        Some(a) => a == e,
        None => caps.implementers.iter().any(|i| i == e),
    };
    let mut out: Vec<String> = Vec::new();
    for e in engines {
        let reviewer_left = engines.iter().any(|r| r != e);
        if !wrote(e) && reviewer_left && !out.contains(e) {
            out.push(e.clone());
        }
    }
    out.truncate(2);
    out
}

/// The path "Allow once" would allow for a park on `b` (spec §6.3): only for
/// a sandbox refusal (a `Permission` blocker whose detail holds block lines,
/// as `refusal_detail` and `outcome::classify` write them; never a hook or a
/// denied tool call), checked as the Orchestrator's allowance is
/// (`intervention::grantable_refusals`) with the write roots and denies of
/// `l`'s edit runs (`RunSteps::edit_reach`). Only lines and paths the run's
/// own refusal lines carry whole count (`whole_refusal`, `ends_whole`), and
/// only a path the answer's own check passes (`allow_once_ok`). The first
/// such path, as a string.
fn allowance(l: &StoryLoop, b: &Blocker, steps: &dyn RunSteps) -> Option<String> {
    if b.kind != BlockerKind::Permission {
        return None;
    }
    let blocks = blocker_detail(b).strip_prefix("sandbox blocked: ")?;
    let lines: Vec<String> = blocks.split("; ").filter(|x| whole_refusal(x)).map(str::to_string).collect();
    if lines.is_empty() {
        return None;
    }
    let reach = steps.edit_reach(l)?;
    crate::intervention::grantable_refusals(&lines, &reach.writable, &reach.denied, &reach.home, &reach.tmp)
        .into_iter()
        .map(|(line, path)| (line, path.to_string_lossy().into_owned()))
        .find(|(line, path)| ends_whole(line, Path::new(path)) && allow_once_ok(path, &reach))
        .map(|(_, path)| path)
}

/// Whether "Allow once" may make `path` writable for a run that reaches
/// `reach` (spec §6.3): it passes the Orchestrator's grant check
/// (`intervention::grantable_writable`, with `reach`'s home and temp dir),
/// and none of the run's root denies covers it (a grant never lifts a deny).
/// The one rule for both sides: `allowance` offers only such a path when
/// the ticket parks, and `answer_run::accept_step` checks the stored path
/// again when the answer is given.
pub(crate) fn allow_once_ok(path: &str, reach: &EditReach) -> bool {
    crate::intervention::grantable_writable(path, &reach.home, &reach.tmp)
        .is_ok_and(|p| !crate::intervention::under_any(&p, &reach.denied))
}

/// Whether `line`, one piece of a blocker's `"; "`-joined block lines, is a
/// refusal the run kept whole: its refusal part (before `" (in: "`) says the
/// OS refused (as `outcome::os_refusal_line` picks it, so a piece of a
/// command split at a `"; "` it held is not one), and the line was not cut at
/// the stored length (a line that keeps its `" (in: "` kept its refusal part).
fn whole_refusal(line: &str) -> bool {
    let (refusal, has_command) = match line.split_once(" (in: ") {
        Some((r, _)) => (r, true),
        None => (line, false),
    };
    let r = refusal.to_lowercase();
    let refused = r.contains("operation not permitted") || r.contains("read-only file system");
    refused && (has_command || line.chars().count() < crate::outcome::SANDBOX_LINE_CHARS)
}

/// Whether `path` stands in `line`'s refusal part as a whole path:
/// `intervention::refused_paths` ends a path at whitespace, so one followed
/// straight by a space may be the head of a path with a space in it. A path
/// ends whole at the end of the refusal, or at a `:`, a quote, a backtick or
/// the punctuation `refused_paths` trims (`,;)].`).
fn ends_whole(line: &str, path: &Path) -> bool {
    let refusal = line.split(" (in: ").next().unwrap_or(line);
    let p = path.to_string_lossy();
    refusal.match_indices(p.as_ref()).any(|(i, m)| match refusal[i + m.len()..].chars().next() {
        None => true,
        Some(c) => matches!(c, ':' | '\'' | '"' | '`' | ',' | ';' | ')' | ']' | '.'),
    })
}

/// Shared park path for BOTH the over-cap `Action::Park` terminal (planner-side,
/// decision cap reached) and a Judge `DecisionAction::Park` verdict (reap()'s
/// `Resolve` handling): set `Phase::Parked`, write `needs_human` story status, and
/// emit a `parked` JudgeEvent carrying `reason`. Deliberately does NOT call
/// `finalize` (park must not satisfy a dependent's `depends_on`, unlike
/// `InReview`) and never prunes the story's worktree (it holds the work the
/// human still needs to inspect/continue). Every `parked` event carries what
/// its notice offers (`park_offer` for `on`, read off the board before the
/// park; `Offer::default()` for a story no longer on it).
fn park_story(
    loops: &mut [StoryLoop],
    story: &str,
    reason: String,
    on: ParkOn,
    run: &ParkCtx,
    emit: &mut dyn FnMut(JudgeEvent),
) {
    let offer = loops.iter().find(|l| l.id == story).map(|l| park_offer(l, loops, on, run)).unwrap_or_default();
    if let Some(l) = find_mut(loops, story) {
        l.phase = Phase::Parked(reason.clone());
        // The roots a `blocked_by` park waits for; none for a park of its own.
        l.waiting_on = offer.waits_for.clone();
        clear_answer(l, emit);
        let _ = crate::stories::set_story_parked(Path::new(&l.file), &reason);
    }
    let mut ev = JudgeEvent::kind("parked");
    ev.story = Some(story.to_string());
    ev.reason = Some(reason);
    ev.offer = Some(offer);
    emit(ev);
}

/// Parks `story` at once, outside `tick`, because the engine its answer names
/// is not one this run can use (`answer_run`, when a "Use … instead" record
/// meets a run without that engine): `park_story` with
/// `ParkOn::Other` and the reason "`<engine>` is not available in this run",
/// so it gets a fresh notice with fresh offers, and its answer ends there
/// (`clear_answer`). The offer follows the rule of every other park
/// (`engines_offered`), with `roles`' implementers and reviewers as the run's
/// `Caps` carry them: never the engine that wrote it or, with no author yet,
/// would write it. With neither an author nor implementers, who would write
/// it cannot be told, and no engine is offered. No path is offered (a park of
/// its own reason never reads the steps; there are none outside the loop).
pub fn park_engine_unavailable(
    loops: &mut [StoryLoop],
    story: &str,
    engine: &str,
    engines: &[String],
    roles: &Roles,
    emit: &mut dyn FnMut(JudgeEvent),
) {
    let mut caps = caps_from(
        &crate::limits::Limits::default(),
        &crate::config::OrchestratorSettings::default(),
        &HashMap::new(),
        1,
        0,
    );
    caps.implementers = roles.implementers.clone();
    caps.reviewers = roles.reviewers.clone();
    let unknown_writer = caps.implementers.is_empty() && loops.iter().any(|l| l.id == story && l.author.is_none());
    let offered: &[String] = if unknown_writer { &[] } else { engines };
    let run = ParkCtx { engines: offered, caps: &caps, steps: &NoSteps };
    park_story(loops, story, format!("`{engine}` is not available in this run"), ParkOn::Other, &run, emit);
}

/// The steps of a park outside the loop (`park_engine_unavailable`): a park
/// of its own reason reads none, so every step fails without running anything.
struct NoSteps;

impl RunSteps for NoSteps {
    fn author(&self, _: &StoryLoop) -> RunOutcome {
        RunOutcome::Errored(NO_STEPS.into())
    }
    fn review(&self, _: &StoryLoop, _: &str) -> Result<Verdict, WorkerOutcome> {
        Err(WorkerOutcome::Crashed { detail: NO_STEPS.into() })
    }
    fn fix(&self, _: &StoryLoop) -> RunOutcome {
        RunOutcome::Errored(NO_STEPS.into())
    }
    fn qc(&self, _: &StoryLoop) -> QcOutcome {
        QcOutcome::Unavailable(NO_STEPS.into())
    }
    fn finalize(&self, _: &StoryLoop, _: bool) -> Result<(), String> {
        Err(NO_STEPS.into())
    }
    fn resolve(
        &self,
        _: &StoryLoop,
        _: &crate::decision::PendingDecision,
        _: &str,
    ) -> Result<crate::decision::JudgeDecision, WorkerOutcome> {
        Err(WorkerOutcome::Crashed { detail: NO_STEPS.into() })
    }
    fn log_decision(&self, _: &StoryLoop, _: &str, _: &str, _: &crate::decision::Basis, _: bool, _: &[String]) {}
    fn consult(&self, _: &StoryLoop, _: &Blocker, _: &str) -> Result<Result<Intervention, Vec<String>>, WorkerOutcome> {
        Err(WorkerOutcome::Crashed { detail: NO_STEPS.into() })
    }
}

const NO_STEPS: &str = "no step runs outside the run's loop";

/// The tickets an answer put back in (`apply_answer`): `back` the answered
/// ticket first, then the dependents that went back with it; `stayed` the
/// dependents still waiting for another parked or errored ticket. Ids, in
/// board order after the answered one.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WentBack { pub back: Vec<String>, pub stayed: Vec<String> }

/// Puts `a.story` back in with its answer, and the tickets parked only because of it. Called by the run's thread, with the board locked, or at Start on a fresh board.
///
/// Spec §6.1: the ticket, when `Parked` (or `Ready`, a Start whose file was
/// already set to `ready`), starts afresh (`start_afresh`) keeping its author
/// and history, gets one `answered` attempt line, and carries the answer
/// (`owner_note`; for "Allow once" the path joins `grants` and, only when
/// this answer added it, is kept in `answer_grant`; `swap_engine`).
/// Every `Parked` loop with a `waiting_on` whose `depends_on` reaches it
/// (directly or through other such loops) goes back the same way with no
/// answer, unless one of its dependencies (walked through `Ready` ones, as
/// `waits_for` walks them) is still `Parked` or `Errored` after this call.
/// A loop that was `Parked` has its file set to `ready`. Emits `answered`
/// for the ticket and `unblocked` per dependent that went back. Any other
/// phase, or a ticket not on the board: nothing changes.
pub fn apply_answer(loops: &mut [StoryLoop], a: &crate::answers::Answer, emit: &mut dyn FnMut(JudgeEvent)) -> WentBack {
    let Some(i) = loops.iter().position(|l| l.id == a.story) else { return WentBack::default() };
    if !matches!(loops[i].phase, Phase::Parked(_) | Phase::Ready) {
        return WentBack::default();
    }
    // The dependents: parked only because of others, reaching the ticket
    // through `depends_on`, directly or through each other.
    let waits = |l: &StoryLoop| matches!(l.phase, Phase::Parked(_)) && !l.waiting_on.is_empty() && l.id != a.story;
    let mut reach: HashSet<String> = HashSet::new();
    loop {
        let more: Vec<String> = loops
            .iter()
            .filter(|l| waits(l) && !reach.contains(&l.id))
            .filter(|l| l.depends_on.iter().any(|d| *d == a.story || reach.contains(d)))
            .map(|l| l.id.clone())
            .collect();
        if more.is_empty() {
            break;
        }
        reach.extend(more);
    }
    // Which of them go back: on a board where the ticket and every one still
    // going back are Ready, one that still waits for a parked or errored
    // ticket stays (and stays Parked there), until nothing changes.
    let mut after: Vec<StoryLoop> = loops.to_vec();
    for l in after.iter_mut().filter(|l| l.id == a.story || reach.contains(&l.id)) {
        l.phase = Phase::Ready;
    }
    let mut going = reach.clone();
    loop {
        let stays: Vec<String> = after
            .iter()
            .filter(|l| going.contains(&l.id) && !waits_for(l, &after).is_empty())
            .map(|l| l.id.clone())
            .collect();
        if stays.is_empty() {
            break;
        }
        for id in &stays {
            going.remove(id);
            if let (Some(l), Some(orig)) = (after.iter_mut().find(|l| &l.id == id), loops.iter().find(|l| &l.id == id)) {
                l.phase = orig.phase.clone();
            }
        }
    }

    let label = crate::answers::label(&a.kind, a.note.is_some());
    let from = match a.from {
        crate::answers::Source::App => "from the app",
        crate::answers::Source::Telegram => "from Telegram",
    };
    let l = &mut loops[i];
    start_afresh(l);
    l.attempts.push(format!("{} answered: {label} ({from})", crate::outcome::local_hhmm(a.ts_ms / 1000)));
    l.answered = true;
    l.owner_note = a.note.clone();
    match &a.kind {
        crate::answers::Kind::Allow => {
            // Only a path this answer added is its own to take back: one the
            // Orchestrator already granted stays for the session.
            if let Some(p) = a.allow_path.as_deref().map(PathBuf::from) {
                if !l.grants.contains(&p) {
                    l.grants.push(p.clone());
                    l.answer_grant = Some(p);
                }
            }
        }
        crate::answers::Kind::Engine(e) => l.swap_engine = Some(e.clone()),
        crate::answers::Kind::Retry => {}
    }
    let mut ev = JudgeEvent::kind("answered");
    ev.story = Some(a.story.clone());
    ev.reason = Some(label);
    ev.answer = a.note.as_deref().and_then(event_text);
    emit(ev);

    let mut went = WentBack { back: vec![a.story.clone()], stayed: vec![] };
    for l in loops.iter_mut().filter(|l| reach.contains(&l.id)) {
        if going.contains(&l.id) {
            start_afresh(l);
            went.back.push(l.id.clone());
            let mut ev = JudgeEvent::kind("unblocked");
            ev.story = Some(l.id.clone());
            emit(ev);
        } else {
            went.stayed.push(l.id.clone());
        }
    }
    went
}

/// What every answer resets (spec §6.1), for the answered ticket and each
/// dependent going back with it: phase `Ready` (a `Parked` one's file set to
/// `ready`, which drops `parked_reason`, and its `prior_status` with it),
/// `waiting_on` cleared, and the run's
/// memory of the earlier attempt dropped: story time, fix rounds, restarts
/// and the engine to avoid, repair rounds, decisions, findings, the pending
/// question or consult, the continuation and the pending merge
/// (`merge_feature`). `author`, `attempts`, `grants` and `spent_usd` stay.
fn start_afresh(l: &mut StoryLoop) {
    if matches!(l.phase, Phase::Parked(_)) {
        let _ = crate::stories::set_story_status(Path::new(&l.file), "ready");
        // The file says `ready` now: a failed or cancelled run writes
        // `prior_status` back, and must not park the ticket again on disk.
        l.prior_status = "ready".into();
    }
    l.phase = Phase::Ready;
    l.waiting_on.clear();
    l.iter = 0;
    l.decisions = 0;
    l.spent_secs = 0;
    l.retry = RetryState::default();
    l.avoid_engine = None;
    l.repairs.clear();
    l.findings.clear();
    l.fix_issues.clear();
    l.consult_pending = None;
    l.consult_retried = false;
    l.judge_pending = None;
    l.continuation = None;
    l.merge_feature = false;
}

/// An answer in force ends when its ticket parks or reaches review (spec
/// §6.3, §6.4, §7.1): the note and engine go, the allowed path leaves
/// `grants` (the Orchestrator's grants stay), and, when an answer was in
/// force (`answered`, any kind, a plain "Try again" too) or any of the three
/// was set, an `answer_done` event says so (the record is removed on it).
/// A ticket with no answer emits nothing.
fn clear_answer(l: &mut StoryLoop, emit: &mut dyn FnMut(JudgeEvent)) {
    let was = std::mem::take(&mut l.answered);
    let note = l.owner_note.take().is_some();
    let engine = l.swap_engine.take().is_some();
    let grant = l.answer_grant.take();
    if let Some(p) = &grant {
        l.grants.retain(|g| g != p);
    }
    if was || note || engine || grant.is_some() {
        let mut ev = JudgeEvent::kind("answer_done");
        ev.story = Some(l.id.clone());
        emit(ev);
    }
}

/// The blocker of a story waiting for the Orchestrator, or for a consult
/// restart.
fn pending_blocker(l: &StoryLoop) -> Option<Blocker> {
    match &l.phase {
        Phase::AwaitingOrchestrator(b) => Some(b.clone()),
        Phase::Waiting { step: Step::Consult, .. } => l.consult_pending.clone(),
        _ => None,
    }
}

/// [`pending_blocker`], when it came from a completed run (`Blocker::completed`).
fn completed_blocker(l: &StoryLoop) -> Option<Blocker> {
    pending_blocker(l).filter(|b| b.completed)
}

/// What an attempt line says when a completed run's story goes on to review
/// instead of parking.
const TO_REVIEW: &str = "continue to review (the run completed)";

/// Send `l`, whose blocker `b` came from a completed run, on to review
/// instead of parking (Task 20): its work is committed and Mezkaa's checks
/// passed, so it goes on as a completed run would have, with the run's
/// sandbox warning. The blocker's round is spent (its signature joins
/// `repairs`, so no later run of the story consults about it again) and the
/// consult state is cleared. The caller records why in the attempts.
fn review_completed(l: &mut StoryLoop, b: &Blocker, emit: &mut dyn FnMut(JudgeEvent)) {
    if !l.repairs.contains(&b.signature) {
        l.repairs.push(b.signature.clone());
    }
    let detail = blocker_detail(b);
    let blocks = detail.strip_prefix("sandbox blocked: ").unwrap_or(detail);
    emit(JudgeEvent::recovery(&l.id, &sandbox_warning(&[blocks.to_string()])));
    l.consult_pending = None;
    l.consult_retried = false;
    l.retry = RetryState::default();
    l.avoid_engine = None;
    l.phase = Phase::Authored;
}

/// [`review_completed`] with an attempt line `"<why> → continue to review"`.
fn review_completed_because(l: &mut StoryLoop, b: &Blocker, why: &str, now: u64, emit: &mut dyn FnMut(JudgeEvent)) {
    let line = format!("{why} → {TO_REVIEW}");
    l.attempts.push(format!("{} {line}", crate::outcome::local_hhmm(now)));
    emit(JudgeEvent::recovery(&l.id, &line));
    review_completed(l, b, emit);
}

/// How a reviewer's reply ends, in one order: the one `VERDICT:` line, then
/// every issue as a `- ` bullet, then nothing (`parse_review` reads the last
/// verdict line and the bullets after it).
const REVIEW_REPLY_ORDER: &str = "Finish your reply with exactly one line `VERDICT: PASS` or `VERDICT: FAIL`, then every issue you found, \
each on its own line as a `- ` bullet, and nothing after the bullets.";

/// Prompt for a read-only review run: the story's requirements + the branch diff,
/// with an explicit instruction to emit a `VERDICT:` and not edit anything.
///
/// `reviewer_has_design`: whether the reviewing engine can open the designs. A
/// reviewer that cannot, on a story with a design (links or frames), gets a note not to
/// fail over visual values it cannot verify.
///
/// `rulings`: the story's decision log (see `decision::rulings_section`). The
/// reviewer is told the Judge's rulings are the answers for this review, just
/// before the story; an empty log leaves the prompt unchanged.
pub fn build_review_prompt(
    story: &ParsedStory,
    diff: &str,
    qc_enabled: bool,
    reviewer_has_design: bool,
    kept: &[crate::scope::ScopeKept],
    rulings: &[String],
    stacked: &[String],
) -> String {
    let stacked_note = stacked_review_note(stacked);
    let rulings_note = crate::decision::rulings_section(rulings, crate::decision::RulingsFor::Reviewer);
    let design_note = if crate::stories::has_design(&story.frontmatter) && !reviewer_has_design {
        "You cannot open the linked designs; the author may have. Do not fail the story over exact visual values (font, colour, size, spacing) you cannot verify. Judge structure, states, behaviour, and the project's conventions.\n\n"
    } else {
        ""
    };
    // With visual QC off, nothing produces screenshots or a nav flow, so a
    // reviewer that demands them fails every round and the story parks.
    let qc_note = if qc_enabled {
        ""
    } else {
        "Visual QC is switched off for this project: do NOT fail the review for missing \
screenshots, nav flows (`qc/flows/`) or other visual-QC evidence, even if the story lists them.\n\n"
    };
    let kept_note = if kept.is_empty() {
        String::new()
    } else {
        let list: Vec<String> = kept.iter().map(|k| format!("- {}", k.finding)).collect();
        format!("## Out-of-scope changes the Judge accepted (do not flag these again)\n{}\n\n", list.join("\n"))
    };
    format!(
        "# Review: {id} — {title}\n\n\
You are a code reviewer. Review the DIFF below against the story requirements. \
Do NOT edit files — this is a read-only review.\n\n\
{qc_note}{design_note}{scope_rule}\n\n{kept_note}{rulings_note}\
## Story\n{body}{design}\n\n{stacked_note}## Diff\n```\n{diff}\n```\n\n\
{order} \
Report every issue you find in this one pass; there may not be another. Prefix each bullet with `[blocking]` (the story's requirements or acceptance criteria are not met, or the change breaks something) or `[minor]` (style, polish, preference). Use `VERDICT: FAIL` only if there is at least one `[blocking]` issue.",
        order = REVIEW_REPLY_ORDER,
        id = story.frontmatter.id,
        title = story.frontmatter.title,
        body = story.body,
        design = crate::runtime::design_block(&story.frontmatter, false),
        diff = diff,
        scope_rule = crate::scope::SCOPE_RULE,
        kept_note = kept_note,
        rulings_note = rulings_note,
        stacked_note = stacked_note,
    )
}

/// The review prompt's line for the dependency feature branches `stacked`
/// merged into the story branch (see [`stacked_before`]), empty when none
/// was: their own changes are left out of the diff.
fn stacked_review_note(stacked: &[String]) -> String {
    if stacked.is_empty() {
        return String::new();
    }
    let names = stacked.iter().map(|b| format!("`{b}`")).collect::<Vec<_>>().join(", ");
    let (it, its) = if stacked.len() == 1 { ("it", "That branch's") } else { ("them", "Those branches'") };
    format!(
        "Mezkaa merged {names} into this story branch, because this ticket's feature builds on {it}. {its} own changes are already-reviewed work of another feature and are not shown in the diff below: it shows only this ticket's work and how any conflict with {it} was resolved.\n\n"
    )
}

/// The block that shows the owner's answer to a prompt, `note` cut to
/// `answers::NOTE_MAX` characters. The note is the user's own text, inserted
/// as text and never interpreted: every line of it is indented by four spaces,
/// so a line that starts with `## ` or a code fence cannot pass for a section
/// of the prompt or open or close a fence around the rest of it.
pub fn owner_note_block(note: &str) -> String {
    let cut: String = note.chars().take(crate::answers::NOTE_MAX).collect();
    let indented = cut.lines().map(|l| format!("    {l}")).collect::<Vec<_>>().join("\n");
    format!(
        "## The owner's answer\n\nThis ticket was parked and the owner answered. Their answer to what blocked it:\n\n{indented}\n\nFollow it where it applies. The story, the project's rules and the sandbox still hold: the answer does not allow anything they forbid."
    )
}

/// `story` with `owner_note_block` of the ticket's note added after its text,
/// so every prompt built from it (author, fix, review, consult, Judge) shows
/// the block after the story and before its own instructions (author, fix and
/// review through `story_for_run`). A loop without a note (or a blank one)
/// gets the story back unchanged.
fn story_with_owner_note(mut story: ParsedStory, note: Option<&str>) -> ParsedStory {
    if let Some(n) = note.filter(|n| !n.trim().is_empty()) {
        story.body = format!("{}\n\n{}", story.body.trim_end(), owner_note_block(n));
    }
    story
}

/// The block given in the shots' place when a feedback ticket's points name
/// pictures but none are stored for it (`names_pictures`; its round's row is
/// gone: the app's data deleted, or the project opened on another machine).
const SHOTS_NOT_HERE: &str =
    "## Screenshots from the owner\n\nThe points above name pictures that are not available on this machine. Work from the text.";

/// Whether a feedback ticket's body names screenshots under a point: its own
/// `    Screenshots: ` line (`feedback::ticket_body`), never a quoted line of a
/// point's text (those start `    > `).
fn names_pictures(body: &str) -> bool {
    body.lines().any(|l| l.starts_with("    Screenshots: "))
}

/// The story an author, fix or review run of `l` on `engine` is shown: its
/// text, the owner's note when there is one (`story_with_owner_note`), then
/// the block of a feedback ticket's screenshots as `engine` sees them
/// (`shots_block`), or `SHOTS_NOT_HERE` when its points name pictures and
/// none were given at Start (`give_feedback_shots` in `lib.rs` found none
/// stored). Consult and Judge prompts take `story_with_owner_note` alone:
/// they get no screenshots.
fn story_for_run(story: ParsedStory, l: &StoryLoop, engine: &str) -> ParsedStory {
    let named = l.feedback_round.is_some() && l.shots.is_empty() && names_pictures(&story.body);
    let mut story = story_with_owner_note(story, l.owner_note.as_deref());
    let block = if named { SHOTS_NOT_HERE.to_string() } else { shots_block(&l.shots, sees(engine)) };
    // agy has no tool named Read: say it without Claude's tool name.
    let block = if engine == "agy" { block.replace("your Read tool", "your file-reading tool") } else { block };
    if !block.is_empty() {
        story.body = format!("{}\n\n{block}", story.body.trim_end());
    }
    story
}

/// Prompt for a fix run: the original story plus the reviewer's issues or the
/// failed checks' output. Each `[scope]` issue the author may still justify
/// (`scope::open_to_justify`: not one the Judge ruled remove, Ruling R13b)
/// is followed by `scope::SCOPE_FIX_NOTE`, and `scope::SCOPE_CONTRACT`
/// follows the issues once when there is any such issue. When the
/// story has a flow deliverable, the same authoring contract `build_story_prompt`
/// injects is appended here too — a fix run that reworks navigation must be told
/// what it still owes, or it can invalidate/delete the flow with nothing restating
/// the requirement (Slice 2b Fix B).
pub fn build_fix_prompt(
    story: &ParsedStory,
    issues: &[String],
    flow: Option<&crate::runtime::FlowDeliverable>,
) -> String {
    let prefix = crate::baseline::LEAVE_ALONE_PREFIX;
    let issue_list = issues
        .iter()
        .filter(|i| !i.starts_with(prefix))
        .map(|i| match crate::scope::open_to_justify(i) {
            true => format!("- {i}\n  {}", crate::scope::SCOPE_FIX_NOTE),
            false => format!("- {i}"),
        })
        .collect::<Vec<_>>()
        .join("\n");
    let scope_contract = match issues.iter().any(|i| crate::scope::open_to_justify(i)) {
        true => crate::scope::SCOPE_CONTRACT,
        false => "",
    };
    let leave_ids: Vec<&str> = issues
        .iter()
        .filter_map(|i| i.strip_prefix(prefix))
        .flat_map(|ids| ids.split(", "))
        .collect();
    let leave_section = if leave_ids.is_empty() {
        String::new()
    } else {
        let bullets = leave_ids.iter().map(|id| format!("- {id}")).collect::<Vec<_>>().join("\n");
        format!(
            "\n\n## Already failing before your change\nThese were already failing before your change. Leave them alone; they are not part of this story.\n{bullets}"
        )
    };
    let base = format!(
        "# Fix: {id} — {title}\n\n\
A reviewer or Mezkaa's own build/test checks found issues with your implementation \
of this story. Address every \
issue below, then leave the code satisfying the original requirements.\n\n\
## Story\n{body}{design}\n\n## Issues to fix\n{issue_list}{leave_section}{scope_contract}",
        id = story.frontmatter.id,
        title = story.frontmatter.title,
        body = story.body,
        design = crate::runtime::design_block(&story.frontmatter, true),
        issue_list = issue_list,
        leave_section = leave_section,
        scope_contract = scope_contract,
    );
    let with_flow = match flow {
        Some(f) => format!("{base}{}", crate::maestro::flow_contract(&f.rel, &f.package)),
        None => base,
    };
    format!("{with_flow}{}", crate::decision::DECISION_CONTRACT)
}

/// The rel path to write into the PROMPT's flow contract (author or fix run). The
/// contract tells the engine to write the file relative to its own working
/// directory. For a single-component run that CWD is the worktree itself, so
/// `rel` is used unprefixed. For a multi-component run the engine's CWD is the
/// shared run dir — containing one worktree per component as a subdirectory — so
/// an unprefixed `rel` would land the file outside every worktree and it would
/// never be committed. Prefixing with the first component's basename tells the
/// engine to write it exactly where validation checks for it.
fn prompt_flow_rel(flow: &crate::runtime::FlowDeliverable, comps: &[(String, String)]) -> String {
    match comps {
        [_, _, ..] => format!("{}/{}", comps[0].1, flow.rel),
        _ => flow.rel.clone(),
    }
}

/// Where a story's worktree lives inside a component repo. Keyed by story, not by
/// run, so the author run, every fix run, and the QC phase all share one checkout
/// of `agent/<id>` — which is what keeps gradle's build directory warm across the
/// fix loop. Pruned once, by the loop, at a terminal transition.
pub fn story_worktree(root: &Path, story_id: &str) -> std::path::PathBuf {
    root.join(".mezkaa")
        .join("wt")
        .join(format!("story-{}", crate::runtime::sanitize_branch(story_id)))
}

/// The configured check timeout as a `Duration`.
pub(crate) fn checks_timeout(checks: &crate::config::Checks) -> std::time::Duration {
    std::time::Duration::from_secs(checks.timeout_mins as u64 * 60)
}

/// A component's own `[env] pass` (empty when its config is unreadable).
pub(crate) fn component_env_pass(root: &Path) -> Vec<String> {
    crate::config::load(root).map(|c| c.env.pass).unwrap_or_default()
}

/// The commit `rev` names in `root`, or `None`.
fn rev_commit(root: &Path, rev: &str) -> Option<String> {
    let argv = ["rev-parse".to_string(), "--verify".into(), "--quiet".into(), format!("{rev}^{{commit}}")];
    crate::git::run_git(root, &argv).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// What [`stacked_before`] found: the before side's tree, and the
/// dependency branches it holds.
struct StackedBefore {
    tree: String,
    merged: Vec<String>,
}

/// The "before" side of a story branch's diff when the branch carries work of
/// a dependency feature branch (`stacked_on`, through
/// `features::feature_branch`) that its base does not: Mezkaa merged that
/// branch into the story worktree after a stacking conflict
/// (`RealSteps::merge_stacked`), while the feature branch still lacks it.
/// `tree` is the tree of the base merged with what the story branch holds of
/// each such dependency, so a diff from it to the branch shows only the
/// ticket's own work and the conflicts' resolution; `merged` names those
/// dependency branches. `None` (diff as before) when no dependency is merged
/// beyond the base, or when any git step fails.
///
/// `base` is the feature branch (or a story's recorded start commit) and
/// `branch` the story branch (or `HEAD` in its worktree), both in `repo`.
/// What the story holds of a dependency is `merge-base(dep, branch)`: its tip
/// once merged, an older commit when the dependency moved on since. The
/// first is merged into `merge-base(base, branch)` by `git merge-tree`; with
/// more than one, each result is made a commit on no ref
/// (`git::commit_tree`) and merged with the next. A conflicted merge-tree
/// keeps its markers in the tree, which is right: the diff then shows how the
/// ticket resolved them. All through `git::run_git`'s lockdown.
fn stacked_before(repo: &Path, base: &str, branch: &str, stacked_on: &[String]) -> Option<StackedBefore> {
    if stacked_on.is_empty() {
        return None;
    }
    let mb = merge_base(repo, base, branch)?;
    let mut merged = Vec::new();
    let mut held = Vec::new();
    for dep in stacked_on {
        let dep_branch = crate::features::feature_branch(dep);
        let Some(d) = merge_base(repo, &dep_branch, branch) else { continue };
        if crate::git::is_ancestor(repo, &d, &mb) || merged.contains(&dep_branch) {
            continue;
        }
        merged.push(dep_branch);
        held.push(d);
    }
    let mut before = mb;
    let mut tree = None;
    for (i, d) in held.iter().enumerate() {
        let t = crate::git::merge_tree(repo, &before, d).ok()?;
        if i + 1 < held.len() {
            before = crate::git::commit_tree(repo, &t, &[&before, d]).ok()?;
        }
        tree = Some(t);
    }
    Some(StackedBefore { tree: tree?, merged })
}

/// The files a story changed since its start commit `start`, in its worktree
/// `wt`: `start..HEAD`, or, when it merged a stacked dependency
/// ([`stacked_before`]), from the start merged with that dependency, so the
/// dependency's own files are not counted as the story's. A failed stacked
/// diff falls back to `start..HEAD`.
fn story_changes(wt: &Path, start: &str, stacked_on: &[String]) -> Result<Vec<String>, String> {
    let stacked = stacked_before(wt, start, "HEAD", stacked_on).and_then(|b| {
        let argv = ["diff", "--name-only", "--no-ext-diff", "--no-textconv", &b.tree, "HEAD"];
        crate::git::run_git(wt, &argv.iter().map(|a| a.to_string()).collect::<Vec<_>>()).ok()
    });
    let out = match stacked {
        Some(out) => out,
        None => crate::git::run_git(wt, &["diff".into(), "--name-only".into(), format!("{start}..HEAD")])?,
    };
    Ok(out.lines().filter(|l| !l.trim().is_empty()).map(str::to_string).collect())
}

/// The best common ancestor of `a` and `b` in `root`, or `None`.
fn merge_base(root: &Path, a: &str, b: &str) -> Option<String> {
    crate::git::run_git(root, &["merge-base".into(), a.into(), b.into()]).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// Earlier work on `branch` (see [`crate::keepalive::PriorWork`]). With a
/// `base`, the non-merge first-parent commits in `base..branch`: any of them
/// came from an earlier run (a fresh author run starts with none), and
/// `unfinished` is true when the newest is `WIP(<anything>) unfinished:
/// <story_id>`. Without a `base` history cannot tell earlier work from this
/// run's, so only an unfinished newest commit (within the last 50) counts,
/// as one commit. `None` for a missing branch or no earlier work.
pub(crate) fn prior_work(root: &Path, branch: &str, base: Option<&str>, story_id: &str) -> Option<crate::keepalive::PriorWork> {
    let range = match base {
        Some(b) => format!("{b}..{branch}"),
        None => branch.to_string(),
    };
    let mut argv: Vec<String> = ["log", "--first-parent", "--no-merges", "--format=%h\t%s"].map(String::from).to_vec();
    if base.is_none() {
        argv.push("-n50".into());
    }
    argv.push(range);
    let out = crate::git::run_git(root, &argv).ok()?;
    let want = format!(") unfinished: {story_id}");
    // Only the newest non-merge commit decides "unfinished": anything on top
    // of the stop means the work was resumed. Merge commits (feature
    // progress, repairs) landing after the stop do not hide it.
    let commits = out.lines().filter(|l| !l.is_empty()).count();
    let (sha, subject) = out.lines().next()?.split_once('\t')?;
    let unfinished = subject.starts_with("WIP(") && subject.ends_with(&want);
    let commits = match base {
        Some(_) => commits,
        None if unfinished => 1,
        None => return None,
    };
    Some(crate::keepalive::PriorWork { commits, newest_sha: sha.to_string(), newest_subject: subject.to_string(), unfinished })
}

/// Whether an author run gets `keepalive::marked_in_progress_note`: no
/// component has earlier work of Mezkaa's (`found_any` false) and the story's
/// file said `in_progress` (trimmed, lower-cased) when the board was built.
pub(crate) fn fresh_in_progress(found_any: bool, prior_status: &str) -> bool {
    !found_any && prior_status.trim().to_lowercase() == "in_progress"
}

/// Make sure the story worktree `wt` exists on `branch`. A worktree already on
/// disk belongs to an earlier author/fix run and is left exactly as it is (never
/// re-initialized). Otherwise the worktree is attached to `branch` if it exists,
/// or `branch` is cut from `feature_branch`. Then the component's `checks.copy`
/// files are copied in and its `checks.init` commands run. A copy or init
/// failure removes the fresh worktree, and `branch` too if this call cut it, so
/// a retry starts clean from the current feature tip. A branch that existed
/// before the call is never deleted. Setting `cancel` (a hard Stop) kills a
/// running init command, which then fails the same way.
///
/// The commit story `story_id` starts from is recorded in `root` (its
/// `StoryBaselineRecord`, which picks the baseline that judges it): a cut
/// branch is cut from `feature_branch`'s commit as read just before, and that
/// commit is recorded, replacing any record of an earlier, deleted branch;
/// an attached branch with no record records its merge base with
/// `feature_branch`, and one with a record keeps it.
#[allow(clippy::too_many_arguments)]
pub fn prepare_story_worktree(
    root: &Path,
    wt: &Path,
    branch: &str,
    feature_branch: &str,
    checks: &crate::config::Checks,
    env_pass: &[String],
    cancel: &std::sync::atomic::AtomicBool,
    story_id: &str,
) -> Result<(), String> {
    if wt.is_dir() {
        return Ok(());
    }
    // Keep story worktrees out of the user's own `git add -A`.
    crate::git::exclude_locally(root, ".mezkaa/wt/");
    let git = crate::git::RealGit;
    let branch_existed = git.branch_exists(root, branch);
    // Cut from the commit itself, so a merge moving the feature meanwhile
    // can't make the recorded start differ from the real one.
    let cut_from = if branch_existed { None } else { rev_commit(root, feature_branch) };
    if branch_existed {
        git.create_worktree_at(root, wt, branch)
    } else {
        crate::git::create_worktree_from(root, wt, branch, cut_from.as_deref().unwrap_or(feature_branch))
    }
    .map_err(|e| format!("could not create worktree: {e}"))?;
    let init = crate::checks::copy_into_worktree(root, wt, &checks.copy).and_then(|_| {
        let results = crate::checks::run_all(
            &checks.init,
            wt,
            &crate::checks::check_env(root, wt),
            env_pass,
            checks_timeout(checks),
            cancel,
            &mut |_| {},
        );
        match crate::checks::failure_issues(&results) {
            f if f.is_empty() => Ok(()),
            f => Err(f.join("\n")),
        }
    });
    if let Err(e) = init {
        let _ = git.remove_worktree(root, wt);
        let _ = std::fs::remove_dir_all(wt);
        if !branch_existed {
            // Holds no commits yet (it was just cut from the feature branch).
            let _ = crate::git::run_git(root, &["branch".into(), "-D".into(), branch.into()]);
        }
        return Err(format!("init failed: {e}"));
    }
    // Best-effort: with no record, `check_component` falls back to the merge base.
    match cut_from {
        Some(sha) => {
            let r = crate::baseline::StoryBaselineRecord { start_commit: sha, ..Default::default() };
            let _ = crate::baseline::save_story_record(root, story_id, &r);
        }
        None if branch_existed && crate::baseline::load_story_record(root, story_id).is_none() => {
            if let Some(mb) = merge_base(root, branch, feature_branch) {
                crate::baseline::record_start(root, story_id, &mb);
            }
        }
        None => {}
    }
    Ok(())
}

/// One component's story check: how each command compared to the baseline,
/// and the story's record for that component.
pub struct ComponentCheck {
    pub judged: Vec<crate::baseline::JudgedCheck>,
    pub record: crate::baseline::StoryBaselineRecord,
}

/// Check story `story_id` in its worktree `wt` of component `root` against
/// the baseline of the commit it started from. In order: the start commit
/// from its record (with none, `merge-base agent/<id> <feature_branch>`,
/// then saved); that commit's baseline through `baselines` (on a miss,
/// computed here, on the calling worker thread, never derived); the files
/// changed since (`story_changes`: a merged dependency of `stacked_on` is not
/// the story's); every command run and judged (`run_all_judged`); the
/// record filled from the judgements (not saved).
///
/// `Err` is the story can't be judged on this machine, as the user-facing
/// reason naming `component` (its display name): `baseline::CANCELLED` once
/// `cancel` is set; a git failure finding the start commit or the changes;
/// a baseline that couldn't be computed; or a base that doesn't build at all
/// (§5.3) or has a command that can't run on this machine (Ruling F2), as the
/// `preflight_issues` text naming `base_name`, else the start commit. Never
/// call it under the board lock.
#[allow(clippy::too_many_arguments)]
pub(crate) fn check_component(
    root: &Path,
    wt: &Path,
    story_id: &str,
    feature_branch: &str,
    stacked_on: &[String],
    checks: &crate::config::Checks,
    env_pass: &[String],
    cancel: &std::sync::atomic::AtomicBool,
    baselines: &crate::baseline::SessionBaselines,
    component: &str,
    base_name: Option<&str>,
    on_line: &mut dyn FnMut(&str),
) -> Result<ComponentCheck, String> {
    check_component_with(
        root, wt, story_id, feature_branch, stacked_on, checks, env_pass, cancel, baselines, component, base_name, on_line,
        &crate::baseline::compute,
    )
}

/// Computes one baseline (`baseline::compute`, or a test's stand-in).
type ComputeFn<'a> =
    dyn Fn(&crate::baseline::BaselineEnv<'_>, &str, &mut dyn FnMut(&str)) -> Result<crate::baseline::Baseline, String> + 'a;

/// `check_component`, computing a missing baseline with `compute`.
#[allow(clippy::too_many_arguments)]
fn check_component_with(
    root: &Path,
    wt: &Path,
    story_id: &str,
    feature_branch: &str,
    stacked_on: &[String],
    checks: &crate::config::Checks,
    env_pass: &[String],
    cancel: &std::sync::atomic::AtomicBool,
    baselines: &crate::baseline::SessionBaselines,
    component: &str,
    base_name: Option<&str>,
    on_line: &mut dyn FnMut(&str),
    compute: &ComputeFn<'_>,
) -> Result<ComponentCheck, String> {
    use crate::baseline::{CmdJudgement, CmdStatus, CommandBaseline};
    let git_failed = |e: String| format!("git failed while checking {component}: {e}");
    let start = match crate::baseline::load_story_record(root, story_id).map(|r| r.start_commit).filter(|c| !c.is_empty()) {
        Some(c) => c,
        None => {
            let branch = format!("agent/{}", crate::runtime::sanitize_branch(story_id));
            let mb = merge_base(root, &branch, feature_branch)
                .ok_or_else(|| git_failed(format!("could not find the commit {branch} started from on {feature_branch}")))?;
            crate::baseline::record_start(root, story_id, &mb);
            mb
        }
    };
    let key = crate::baseline::BaselineKey {
        root: root.to_string_lossy().to_string(),
        commit: start.clone(),
        commands: checks.commands.clone(),
    };
    let env = crate::baseline::BaselineEnv { root, checks, env_pass, timeout: checks_timeout(checks), cancel };
    let lines = std::cell::RefCell::new(on_line);
    // Two workers checking stories from one start commit share one compute:
    // the second waits on the key's guard until the first's `compute` returns.
    // `compute` polls `cancel` (and kills its command), so on a hard Stop it
    // returns `Err(cancelled)` promptly, and the waiter's own `compute` then
    // returns at once, so neither blocks Stop for longer than one cancel.
    let base = baselines.get_or_compute(&key, &|| {
        let mut out = lines.borrow_mut();
        (*out)(&format!("⧗ baselining {} (the commit this story started from)", &start[..start.len().min(12)]));
        compute(&env, &start, &mut |l: &str| (*out)(&format!("  base: {l}")))
    })
    .map_err(|e| if e == crate::baseline::CANCELLED { e } else { format!("{e}. Fix it, then press ▶") })?;
    let short = &start[..start.len().min(12)];
    // No test of the component can run on it: a hold, not fix rounds (§5.3).
    // Nor is a base whose command never ran a baseline at all: it knows none
    // of the base's failures, so they would all look new (Ruling F2).
    if base.unbuildable() || base.cant_run().is_some() {
        return Err(crate::baseline::preflight_issues(component, base_name.unwrap_or(short), &base).join("\n"));
    }
    let on_line = lines.into_inner();
    let changed = story_changes(wt, &start, stacked_on)
        .map_err(|e| git_failed(format!("could not list the story's changes since {short}: {e}")))?;
    let cenv = crate::checks::check_env(root, wt);
    let mut judge = |i: usize, r: &crate::checks::CheckResult, since: std::time::SystemTime| {
        let cmd = &checks.commands[i];
        let none = CommandBaseline { cmd: cmd.clone(), status: CmdStatus::Passed, failures: Vec::new(), tests_ran: false };
        let cb = base.results.iter().find(|c| &c.cmd == cmd).unwrap_or(&none);
        let tail: Vec<String> = r.tail.lines().map(str::to_string).collect();
        let run = crate::testids::parse_all(cmd, &r.signal_lines, &tail, wt, since, !r.ok);
        crate::baseline::judge_command(cb, r, &run, &changed)
    };
    let judged = crate::baseline::run_all_judged(
        &checks.commands, wt, &cenv, env_pass, checks_timeout(checks), cancel, on_line, &mut judge,
    );
    let mut record = crate::baseline::StoryBaselineRecord { start_commit: start, ..Default::default() };
    let add = |to: &mut Vec<String>, fs: &[crate::testids::Failure]| {
        for f in fs {
            if !to.contains(&f.id) {
                to.push(f.id.clone());
            }
        }
    };
    for jc in &judged {
        match &jc.judgement {
            CmdJudgement::Clean { fixed } => add(&mut record.fixed, fixed),
            CmdJudgement::BaselineOnly { still, fixed } => {
                add(&mut record.still_failing, still);
                add(&mut record.fixed, fixed);
            }
            CmdJudgement::New { still, .. } => add(&mut record.still_failing, still),
            CmdJudgement::BrokenPackage { .. } | CmdJudgement::CantRun(_) => {}
        }
        add(&mut record.flaky, &jc.flaky);
    }
    // Still seen by one command means not fixed, whatever another says.
    let still = record.still_failing.clone();
    record.fixed.retain(|id| !still.contains(id));
    Ok(ComponentCheck { judged, record })
}

/// The production `RunSteps`: drives Layer 2 `run_agent` for author/fix, a
/// read-only engine for review, and `set_story_status` for finalize. Emits
/// per-run `agent-progress` cell events through `emit_agent` and accumulates
/// token usage for the run's spend (information only, never a limit).
pub struct RealSteps {
    pub registry: crate::runtime::RunRegistry,
    pub usage: Arc<Mutex<crate::engine::RunUsage>>,
    pub emit_agent: Arc<dyn Fn(crate::runtime::AgentEvent) + Send + Sync>,
    pub component_paths: Vec<String>, // the group's full component paths (for name→path)
    /// Visual QC is shelved for Part 1: when false, runs get no flow deliverable
    /// (no Maestro contract in the prompt, no flow validation).
    pub qc_enabled: bool,
    /// Component root → the ref a new feature branch is cut from (e.g.
    /// `refs/remotes/origin/main`).
    pub base_refs: HashMap<String, String>,
    /// Serializes every feature-branch create/merge across worker threads.
    pub git_lock: Arc<Mutex<()>>,
    /// The session's hard-Stop flag: set, it kills running checks and init.
    pub cancel: Arc<std::sync::atomic::AtomicBool>,
    /// Stall and timeout limits for author/fix runs.
    pub keepalive: KeepAlive,
    /// The session's `judge-progress` channel (completed-run warnings).
    pub emit_judge: Arc<dyn Fn(JudgeEvent) + Send + Sync>,
    /// Story id → USD of its engine runs since the last `take_run_usd`.
    pub run_usd: Mutex<HashMap<String, f64>>,
    /// Story id → how its last engine run ended, until `take_run_health`.
    pub run_health: Mutex<HashMap<String, RunHealth>>,
    /// Story id → its debate's Munazir runs, until `take_side_reports`.
    pub side_reports: Mutex<HashMap<String, Vec<EngineReport>>>,
    /// Engine → can it open the linked designs, from pre-flight.
    pub design_access: HashMap<String, bool>,
    /// The MCP servers the Start's sign-in check listed for claude, as printed
    /// (`None`: no list). A design story's claude run keeps only the design
    /// ones among them; see `edit_policy`.
    pub claude_mcp_servers: Option<Vec<String>>,
    /// The user's design servers (`design_servers::load`), read once at Start
    /// after the Start's listing was merged in: which listed servers a design
    /// story's worker keeps (Claude in `edit_policy`, Codex in `observe_edit_run`).
    pub design_servers: crate::design_servers::DesignServers,
    /// The session's FIRST component's `[env] pass`, given to engine children.
    pub env_pass: Vec<String>,
    /// The session's FIRST component's `[sandbox]`: each author/fix run's
    /// `WorkerPolicy` is built from it and that run's worktree.
    pub sandbox: crate::config::SandboxSettings,
    /// The session's baselines, by (root, commit, commands); filled by Start's
    /// pre-flight. Never read or written under the board lock.
    pub baselines: Arc<crate::baseline::SessionBaselines>,
    /// The session's red-base reporting: each component once, one notification.
    pub red_base: Arc<crate::baseline::RedBaseReporter>,
    /// Component root → its base branch name (e.g. `main`), from pre-flight.
    pub base_names: HashMap<String, String>,
    /// The session's Orchestrator and Munazir engines, resolved at Start.
    pub roles: Roles,
    /// `[orchestrator] debate_rounds`: Munazir critique + ruling rounds per fork.
    pub debate_rounds: u32,
    /// The subagents discovered at Start, offered to the planning calls.
    pub subagents: Vec<crate::subagents::Subagent>,
    /// The session's planning calls' kill hold (`orchestrator_call`).
    pub plan_calls: PlanCalls,
}

/// Resolve a declared component (a repo path OR a bare name like "lumen-cmp")
/// to an on-disk repo path: an existing dir is used as-is; otherwise match by
/// basename against the group's known component paths; else fall back to the
/// name unchanged (git ops will then error clearly).
pub(crate) fn resolve_component_root(name: &str, component_paths: &[String]) -> String {
    if Path::new(name).is_dir() {
        return name.to_string();
    }
    component_paths
        .iter()
        .find(|p| Path::new(p).file_name().and_then(|f| f.to_str()) == Some(name))
        .cloned()
        .unwrap_or_else(|| name.to_string())
}

/// The two events that end a multi-component run, in the order
/// `runtime::run_agent` ends a single-repo one, so the UI handles both paths
/// alike: a `status` (the UI reloads the Board and updates the card's
/// phrase), then the terminal `done` or `error` (the UI settles the run's
/// cell). `end` is the number of files changed on success, else the failure
/// text (empty for none). On success the story stays `in_progress` (review
/// and fix follow; `finalize` writes `in_review`, as on the single-repo
/// path); on failure the status is `prior`, which the caller has written
/// back already.
fn multi_run_end(
    run_id: &str,
    story_id: &str,
    engine: &str,
    branch: &str,
    prior: &str,
    end: Result<usize, String>,
) -> [crate::runtime::AgentEvent; 2] {
    let mk = |kind: &str| crate::runtime::AgentEvent::new(run_id, story_id, engine, kind);
    let mut status = mk("status");
    let mut fin = match end {
        Ok(files) => {
            status.story_status = Some("in_progress".into());
            let mut m = mk("done");
            m.files_changed = Some(files);
            m
        }
        Err(msg) => {
            status.story_status = Some(prior.to_string());
            let mut m = mk("error");
            m.error = if msg.is_empty() { None } else { Some(msg) };
            m
        }
    };
    fin.branch = Some(branch.to_string());
    [status, fin]
}

/// What [`RealSteps::prepare_feature`] made ready: the branch a story branch is
/// cut from, and the dependency feature branches whose merge into it conflicted
/// and was aborted (the feature branch is left as it was). The ticket's own run
/// resolves those in its story worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedFeature {
    pub branch: String,
    pub pending: Vec<String>,
}

/// The prompt note for stacking merges left in progress: one sentence per
/// conflicting branch, empty when none conflicts.
pub fn stacking_note(conflicts: &[(String, Vec<String>)]) -> String {
    conflicts
        .iter()
        .map(|(branch, files)| {
            format!(
                "\n\nMezkaa has merged `{branch}` into this branch, and it conflicts in {}. Resolve every conflict it left first (remove each `<<<<<<<`/`=======`/`>>>>>>>` marker so both sides' intent is kept), then do this ticket's work; do not run git yourself, Mezkaa commits the merge.",
                files.join(", ")
            )
        })
        .collect()
}

impl RealSteps {
    fn resolve_root(&self, name: &str) -> String {
        resolve_component_root(name, &self.component_paths)
    }

    /// The story's flow deliverable, resolved against its FIRST component's config.
    /// Err here fails the run before an engine is spawned (missing `[runner] package`).
    /// Always `None` while QC is disabled.
    fn flow_for(
        &self,
        story: &StoryLoop,
        parsed: &crate::stories::ParsedStory,
    ) -> Result<Option<crate::runtime::FlowDeliverable>, String> {
        if !self.qc_enabled {
            return Ok(None);
        }
        let comps = self.resolved_components(story);
        let package = comps.first().and_then(|(root, _)| {
            crate::config::load(Path::new(root)).ok().and_then(|c| c.runner.and_then(|r| r.package))
        });
        crate::runtime::flow_deliverable(parsed, package.as_deref())
    }

    /// Read the story's persisted decision log (`log_decision`'s file), keyed off
    /// its FIRST resolved component root exactly like `log_decision` writes it.
    /// No component resolved → empty log (never panics).
    fn read_decision_log(&self, story: &StoryLoop) -> Vec<String> {
        match self.resolved_components(story).first() {
            Some((root, _)) => read_decision_entries(&decisions_path(Path::new(root), &story.id)),
            None => Vec::new(),
        }
    }

    /// Every component the story targets, as `(repo_root, basename)`.
    fn resolved_components(&self, story: &StoryLoop) -> Vec<(String, String)> {
        story
            .components
            .iter()
            .filter(|c| !c.trim().is_empty())
            .map(|c| {
                let root = self.resolve_root(c);
                let base = Path::new(&root)
                    .file_name()
                    .and_then(|f| f.to_str())
                    .unwrap_or(c)
                    .to_string();
                (root, base)
            })
            .collect()
    }

    /// Ensure the story's feature branch exists in `root` and holds the latest
    /// work of every feature it is stacked on; returns the branch a new story
    /// branch is cut from. A new feature branch starts at its first dependency's
    /// branch when that exists here, else at `base_refs[root]` (filled by
    /// pre-flight); with neither it is an error, never HEAD. A story with no
    /// feature (legacy) gets no feature branch and uses HEAD.
    /// Runs under `git_lock`, since stories of one feature share its branch.
    pub fn prepare_feature(&self, story: &StoryLoop, root: &str) -> Result<PreparedFeature, String> {
        if story.feature.is_empty() {
            return Ok(PreparedFeature { branch: "HEAD".into(), pending: Vec::new() });
        }
        let _guard = self.git_lock.lock().unwrap_or_else(|p| p.into_inner());
        let git = crate::git::RealGit;
        let root_p = Path::new(root);
        let feature = crate::features::feature_branch(&story.feature);
        let base = story
            .stacked_on
            .first()
            .map(|d| crate::features::feature_branch(d))
            .filter(|b| git.branch_exists(root_p, b))
            .or_else(|| self.base_refs.get(root).cloned())
            .ok_or_else(|| format!("no base ref for {root}; run pre-flight"))?;
        let wt = crate::features::feature_worktree(root_p, &story.feature);
        crate::git::ensure_feature_branch(root_p, &feature, &base, &wt)
            .map_err(|e| format!("could not prepare {feature} in {root}: {e}"))?;
        let mut pending = Vec::new();
        for dep in &story.stacked_on {
            let dep_branch = crate::features::feature_branch(dep);
            if !git.branch_exists(root_p, &dep_branch) || crate::git::is_ancestor(root_p, &dep_branch, &feature) {
                continue;
            }
            let msg = format!("merge {dep_branch} into {feature}");
            // A conflict is aborted by `merge_into`; the ticket's own run
            // resolves it in the story worktree (`merge_stacked`).
            if let crate::git::MergeOutcome::Conflict(_) = crate::git::merge_into(&wt, &feature, &dep_branch, &msg)? {
                pending.push(dep_branch);
            }
        }
        Ok(PreparedFeature { branch: feature, pending })
    }

    /// Merge each `pending` dependency branch (see [`PreparedFeature`]) into the
    /// story worktree `wt`, under `git_lock`. A clean merge is committed by
    /// `start_merge`; the first conflict is left in progress for the run to
    /// resolve and is returned with its files. Each branch's outcome goes to
    /// run `run_id`'s transcript.
    fn merge_stacked(&self, story: &StoryLoop, wt: &Path, pending: &[String], run_id: &str) -> Result<Vec<(String, Vec<String>)>, String> {
        let mut conflicts = Vec::new();
        let mut lines = Vec::new();
        {
            let _guard = self.git_lock.lock().unwrap_or_else(|p| p.into_inner());
            for branch in pending {
                let msg = format!("merge {branch} into {}: {}", story.id, story.title);
                let outcome = crate::git::start_merge(wt, branch, &msg)
                    .map_err(|e| format!("could not merge {branch} into the story branch: {e}"))?;
                match outcome {
                    crate::git::MergeOutcome::Merged => lines.push(format!("merged {branch} into the story branch cleanly")),
                    crate::git::MergeOutcome::UpToDate => {}
                    crate::git::MergeOutcome::Conflict(files) => {
                        lines.push(format!("merging {branch} left conflicts for this run to resolve: {}", files.join(", ")));
                        conflicts.push((branch.clone(), files));
                        break;
                    }
                }
            }
        }
        for line in lines {
            let mut m = crate::runtime::AgentEvent::new(run_id, &story.id, story.author.as_deref().unwrap_or_default(), "log");
            m.message = Some(line);
            (self.emit_agent)(m);
        }
        Ok(conflicts)
    }

    /// The merges an edit run makes in a story worktree before its engine
    /// starts, one merge in progress at a time: for a merge repair
    /// (`story.merge_feature`), the feature branch first (`merge_for_repair`),
    /// since the run's prompt says it was merged and a completed run ends the
    /// repair; then the stacked dependencies (`merge_stacked`), only when no
    /// merge is left in progress. A stacking merge skipped for the repair is
    /// logged and comes on a later run: `pending` is recomputed from git on
    /// every run (`prepare_feature`). Returns the stacking conflicts.
    fn merge_for_run(&self, story: &StoryLoop, wt: &Path, pending: &[String], run_id: &str) -> Result<Vec<(String, Vec<String>)>, String> {
        if story.merge_feature && !story.feature.is_empty() {
            self.merge_for_repair(story, wt, run_id)?;
            if crate::git::merge_in_progress(wt) {
                if !pending.is_empty() {
                    let mut m = crate::runtime::AgentEvent::new(run_id, &story.id, story.author.as_deref().unwrap_or_default(), "log");
                    m.message = Some("stacking merge waits: a merge repair is in progress".into());
                    (self.emit_agent)(m);
                }
                return Ok(Vec::new());
            }
        }
        self.merge_stacked(story, wt, pending, run_id)
    }

    /// Merge the story branch into its feature branch in every component, all or
    /// nothing: every component is dry-run checked first, and one conflict
    /// anywhere means nothing is merged anywhere. A real merge failing after a
    /// clean dry run returns `Err` and leaves components already merged as they
    /// are. Runs under `git_lock`, since stories of one feature share its branch.
    /// Each real merge derives the moved tip's baseline from the old tip's
    /// (`baseline::derive_after_merge`, with the story's recorded `fixed`);
    /// lock order is `git_lock`, then `SessionBaselines`' own map, briefly.
    fn merge_into_feature(&self, story: &StoryLoop) -> Result<(), String> {
        let _guard = self.git_lock.lock().unwrap_or_else(|p| p.into_inner());
        let feature = crate::features::feature_branch(&story.feature);
        let branch = format!("agent/{}", crate::runtime::sanitize_branch(&story.id));
        let comps = self.resolved_components(story);
        for (root, base) in &comps {
            let files = crate::git::merge_conflicts(Path::new(root), &feature, &branch)
                .map_err(|e| format!("could not check {branch} against {feature} in {base}: {e}"))?;
            if !files.is_empty() {
                return Err(format!("merge conflict into {feature} in {base}: {}", files.join(", ")));
            }
        }
        let msg = format!("merge {}: {}", story.id, story.title);
        for (root, base) in &comps {
            let root_p = Path::new(root);
            let wt = crate::features::feature_worktree(root_p, &story.feature);
            let prev_tip = rev_commit(root_p, &feature);
            match crate::git::merge_into(&wt, &feature, &branch, &msg) {
                Ok(crate::git::MergeOutcome::Merged) => {
                    // The new tip's baseline is the old one minus what this
                    // story fixed (spec §5.1). Cheap: a lookup, never a compute.
                    if let (Some(prev), Some(new), Ok(cfg)) = (prev_tip, rev_commit(root_p, &feature), crate::config::load(root_p)) {
                        let fixed = crate::baseline::load_story_record(root_p, &story.id).map(|r| r.fixed).unwrap_or_default();
                        crate::baseline::derive_after_merge(&self.baselines, root_p, &prev, &new, &cfg.checks.commands, &fixed);
                    }
                }
                Ok(crate::git::MergeOutcome::UpToDate) => {}
                Ok(crate::git::MergeOutcome::Conflict(files)) => {
                    return Err(format!("merge conflict into {feature} in {base}: {}", files.join(", ")));
                }
                Err(e) => return Err(format!("could not merge {branch} into {feature} in {base}: {e}")),
            }
        }
        Ok(())
    }

    /// Every worktree this story owns, as `(component_root, worktree)`. The two
    /// edit_run paths lay them out differently: `edit_run_single` uses
    /// `story_worktree` (nested under the one component's own root);
    /// `edit_run_multi` uses `run_dir_worktrees` (one shared run dir under the
    /// project root, keyed by the same `story-<id>` tag).
    fn story_worktrees(&self, story: &StoryLoop) -> Vec<(String, String)> {
        let comps = self.resolved_components(story);
        match comps.as_slice() {
            [] => vec![],
            [(root, _)] => vec![(
                root.clone(),
                story_worktree(Path::new(root), &story.id).to_string_lossy().to_string(),
            )],
            _ => {
                let project_root = Path::new(&comps[0].0)
                    .parent()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_else(|| comps[0].0.clone());
                let story_key = format!("story-{}", crate::runtime::sanitize_branch(&story.id));
                let branch = format!("agent/{}", crate::runtime::sanitize_branch(&story.id));
                let bases: Vec<String> = comps.iter().map(|(_, b)| b.clone()).collect();
                let layout = crate::git::run_dir_worktrees(&project_root, &story_key, &branch, &bases);
                comps.iter().zip(layout).map(|((root, _), (_, wt, _))| (root.clone(), wt)).collect()
            }
        }
    }

    /// The working folder of a per-ticket read-only run (the review, the
    /// Judge's debate with Munazir, the Orchestrator's consult): the first
    /// component's story worktree when that folder exists, so a file the run
    /// opens is the ticket branch's version, else that component's root, else
    /// `""` (no component). The brief, the scope record and the decision log
    /// stay in the root's `.mezkaa/`, which a worktree does not have: callers
    /// read those from the root, never from this folder.
    fn story_run_dir(&self, story: &StoryLoop) -> String {
        match self.story_worktrees(story).into_iter().next() {
            Some((_, wt)) if Path::new(&wt).is_dir() => wt,
            Some((root, _)) => root,
            None => String::new(),
        }
    }

    /// A component's `[checks]`. An unreadable or invalid config fails the run
    /// rather than silently skipping the checks.
    fn component_checks(&self, root: &str) -> Result<crate::config::Checks, String> {
        crate::config::load(Path::new(root)).map(|c| c.checks).map_err(|e| format!("{root}: {e}"))
    }

    /// Check the story in each component's worktree after a completed
    /// author/fix run, judged against the baseline of the commit it started
    /// from (`check_component`), streaming the command and verdict lines into
    /// run `run_id`'s transcript, and saving each component's record. In
    /// order of precedence:
    /// - unresolved merge conflict markers in the lines the story added since
    ///   its merge base with the feature branch (`git::conflict_marker_files`),
    ///   in any component, are `ChecksFailed` naming the files, before any
    ///   command runs: a merge repair's fix run that died partway had its WIP
    ///   commit conclude the merge with the markers in, and the next finalize
    ///   would merge them cleanly. That is a normal fix round, under the cap.
    ///   A diff git can't make skips the guard for that component, logged;
    /// - a hard Stop mid-checks ends the run `Errored`, like a cancelled
    ///   engine run, never `ChecksFailed` (which would start a fix run);
    /// - a baseline that can't be computed or doesn't build at all, a git
    ///   failure, or a command that can't run on this machine, is `CantRun`
    ///   for that component root, and no further component is checked;
    /// - any command that doesn't pass is `ChecksFailed`, carrying the new
    ///   failures and the leave-alone list (`story_check_issues`);
    /// - otherwise `Completed` (also with no configured commands).
    ///
    /// Flaky tests emit one `flaky` event. A red baseline seen here for a root
    /// this session hasn't reported yet emits `red_base` (no notification).
    /// Runs on the worker thread, never under the board lock.
    fn run_story_checks(&self, story: &StoryLoop, run_id: &str) -> RunOutcome {
        let engine = story.author.clone().unwrap_or_default();
        let emit_agent = self.emit_agent.clone();
        let mut on_line = |l: &str| {
            let mut m = crate::runtime::AgentEvent::new(run_id, &story.id, &engine, "log");
            m.message = Some(l.to_string());
            (emit_agent)(m);
        };
        let cancelled = || RunOutcome::Errored("checks were cancelled".into());
        let feature = match story.feature.as_str() {
            "" => "HEAD".to_string(),
            f => crate::features::feature_branch(f),
        };
        let worktrees = self.story_worktrees(story);
        let mut marked: Vec<String> = Vec::new();
        for (root_s, wt) in &worktrees {
            // No worktree, no changes to scan (the checks below say why).
            if !Path::new(wt).is_dir() {
                continue;
            }
            // A diff git can't make (no merge base, a missing feature ref) skips
            // the guard: it is not a machine problem, and the checks still run.
            let files = match crate::git::conflict_marker_files(Path::new(wt), &feature) {
                Ok(f) => f,
                Err(e) => {
                    let first = e.lines().next().unwrap_or("").trim();
                    on_line(&format!("⚠ conflict-marker check skipped in {root_s}: {first}"));
                    continue;
                }
            };
            let prefix = match (worktrees.len(), Path::new(root_s).file_name()) {
                (2.., Some(name)) => format!("{}/", name.to_string_lossy()),
                _ => String::new(),
            };
            marked.extend(files.iter().map(|f| format!("{prefix}{f}")));
        }
        if !marked.is_empty() {
            let issue = format!("unresolved merge conflict markers in {}", marked.join(", "));
            on_line(&format!("✗ {issue}"));
            return RunOutcome::ChecksFailed(vec![issue]);
        }
        let mut judged_all: Vec<(String, String, Vec<crate::baseline::JudgedCheck>)> = Vec::new();
        let mut flaky: Vec<String> = Vec::new();
        for (root_s, wt) in worktrees {
            let cfg = match crate::config::load(Path::new(&root_s)) {
                Ok(c) => c,
                Err(e) => return RunOutcome::Errored(format!("{root_s}: {e}")),
            };
            let checks = &cfg.checks;
            if checks.commands.is_empty() {
                continue;
            }
            let (root, wt) = (Path::new(&root_s), Path::new(&wt));
            let component = crate::delivery::component_name(&root_s, &cfg);
            let named_base = self.base_names.get(&root_s).map(String::as_str);
            let checked = check_component(
                root, wt, &story.id, &feature, &story.stacked_on, checks, &component_env_pass(root), &self.cancel, &self.baselines,
                &component, named_base, &mut on_line,
            );
            let cc = match checked {
                Ok(cc) => cc,
                Err(e) if e == crate::baseline::CANCELLED || self.cancel.load(std::sync::atomic::Ordering::SeqCst) => {
                    return cancelled()
                }
                Err(reason) => return RunOutcome::CantRun { component: root_s, reason },
            };
            if cc.judged.iter().any(|jc| jc.result.cancelled) {
                return cancelled();
            }
            // The next merge, or the PR, reads it; a lost write costs a merge-base
            // lookup, and is logged. A cancelled check's partial record is never saved.
            if let Err(e) = crate::baseline::save_story_record(root, &story.id, &cc.record) {
                on_line(&format!("⚠ {e}"));
            }
            if let Some((cmd, c)) = cc.judged.iter().find_map(|jc| match &jc.judgement {
                crate::baseline::CmdJudgement::CantRun(c) => Some((&jc.result.cmd, c)),
                _ => None,
            }) {
                let reason = format!("`{cmd}` can't run on this machine: {}. {}", c.why, c.hint).trim_end().to_string();
                return RunOutcome::CantRun { component: root_s, reason };
            }
            let base_name = named_base
                .map(str::to_string)
                .unwrap_or_else(|| cc.record.start_commit[..cc.record.start_commit.len().min(12)].to_string());
            self.report_red_base(&root_s, &component, &base_name, &cc.record.start_commit, &checks.commands);
            for id in &cc.record.flaky {
                if !flaky.contains(id) {
                    flaky.push(id.clone());
                }
            }
            judged_all.push((root_s, base_name, cc.judged));
        }
        if !flaky.is_empty() {
            (self.emit_judge)(JudgeEvent::flaky(&story.id, &flaky.join(", ")));
        }
        let failed = judged_all.iter().any(|(_, _, js)| js.iter().any(|jc| !jc.judgement.passes()));
        if failed {
            RunOutcome::ChecksFailed(crate::baseline::story_check_issues(&judged_all))
        } else {
            let commands = unique_in_order(judged_all.iter().flat_map(|(_, _, js)| js.iter().map(|jc| jc.result.cmd.clone())));
            if !commands.is_empty() {
                (self.emit_judge)(JudgeEvent::checks_passed(&story.id, &commands));
            }
            RunOutcome::Completed
        }
    }

    /// Log `root`'s red baseline (on `commit`) once per session: a `red_base`
    /// event naming `component` and its `base`, when that baseline has
    /// failures and the session hasn't reported `root` yet. Start already
    /// sent the session's one notification, so none is sent here.
    fn report_red_base(&self, root: &str, component: &str, base: &str, commit: &str, commands: &[String]) {
        let key = crate::baseline::BaselineKey { root: root.to_string(), commit: commit.to_string(), commands: commands.to_vec() };
        let Some(b) = self.baselines.get(&key) else { return };
        let mut ids: Vec<String> = Vec::new();
        for f in b.failures() {
            if !ids.contains(&f.id) {
                ids.push(f.id.clone());
            }
        }
        if let Some(line) = crate::baseline::red_base_line(component, base, &ids) {
            if self.red_base.first_report(root) {
                (self.emit_judge)(JudgeEvent::red_base(component, &line));
            }
        }
    }

    /// Fail an already-reserved run before its engine starts: emit an `error`
    /// event carrying `msg` (so the reason reaches the run's cell — `settle_run`
    /// drops it), release the run, and return `Errored(msg)`.
    /// A merge-conflict repair's first step (spec §5.3), before its fix run
    /// starts: merge the story's feature branch into the story branch at `wt`
    /// (`git::start_merge`), under `git_lock` since the feature branch is
    /// shared. Workers can't write `.git`, so Mezkaa merges: a clean merge is
    /// committed, and a conflict is left in the files for the worker, whose
    /// run Mezkaa's `commit_all` then concludes. What happened goes to run
    /// `run_id`'s transcript. A no-op unless `story.merge_feature`.
    fn merge_for_repair(&self, story: &StoryLoop, wt: &Path, run_id: &str) -> Result<(), String> {
        if !story.merge_feature || story.feature.is_empty() {
            return Ok(());
        }
        let feature = crate::features::feature_branch(&story.feature);
        let outcome = {
            let _guard = self.git_lock.lock().unwrap_or_else(|p| p.into_inner());
            crate::git::start_merge(wt, &feature, &format!("merge {feature} into {}: {}", story.id, story.title))
        }
        .map_err(|e| format!("could not merge {feature} into the story branch: {e}"))?;
        let line = match outcome {
            crate::git::MergeOutcome::Merged => format!("merged {feature} into the story branch cleanly"),
            crate::git::MergeOutcome::UpToDate => format!("{feature} is already in the story branch"),
            crate::git::MergeOutcome::Conflict(files) => {
                format!("merging {feature} left conflicts for this run to resolve: {}", files.join(", "))
            }
        };
        let mut m = crate::runtime::AgentEvent::new(run_id, &story.id, story.author.as_deref().unwrap_or_default(), "log");
        m.message = Some(line);
        (self.emit_agent)(m);
        Ok(())
    }

    /// [`Self::resume_note`] unless the story carries a keep-alive
    /// `continuation`, which already says where the work stands.
    fn author_resume_note(&self, story: &StoryLoop, comps: &[(String, String)]) -> String {
        if story.continuation.is_some() {
            return String::new();
        }
        self.resume_note(story, comps)
    }

    /// The prompt note (one combined note for every component) when a story
    /// branch already carries earlier work (see [`prior_work`]), with a Log
    /// line naming the newest commit. When none does, the note for a story
    /// that was already `in_progress` ([`fresh_in_progress`]), else empty.
    /// Author runs only.
    fn resume_note(&self, story: &StoryLoop, comps: &[(String, String)]) -> String {
        let branch = format!("agent/{}", crate::runtime::sanitize_branch(&story.id));
        let multi = comps.len() > 1;
        let mut found = Vec::new();
        for (root, _) in comps {
            let root = Path::new(root);
            let base = crate::baseline::load_story_record(root, &story.id)
                .map(|r| r.start_commit)
                .filter(|s| !s.is_empty())
                .or_else(|| (!story.feature.is_empty()).then(|| crate::features::feature_branch(&story.feature)));
            if let Some(work) = prior_work(root, &branch, base.as_deref(), &story.id) {
                let label = if multi { root.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default() } else { String::new() };
                let short_base = base.map(|b| if b.len() == 40 { b[..8].to_string() } else { b }).unwrap_or_default();
                found.push((label, work, short_base));
            }
        }
        if fresh_in_progress(!found.is_empty(), &story.prior_status) {
            return crate::keepalive::marked_in_progress_note().to_string();
        }
        if found.is_empty() {
            return String::new();
        }
        let shas: Vec<&str> = found.iter().map(|f| f.1.newest_sha.as_str()).collect();
        (self.emit_judge)(JudgeEvent::recovery(&story.id, &format!("resuming earlier work from {}", shas.join(", "))));
        crate::keepalive::resume_prior_work_note(&found)
    }

    fn fail_reserved_run(&self, story: &StoryLoop, run_id: &str, msg: String) -> RunOutcome {
        let engine = story.author.clone().unwrap_or_default();
        let mut m = crate::runtime::AgentEvent::new(run_id, &story.id, &engine, "error");
        m.error = Some(msg.clone());
        (self.emit_agent)(m);
        self.registry.remove(run_id);
        RunOutcome::Errored(msg)
    }

    /// Run an editing agent (author or fix) for `story` with `prompt`. If the
    /// story carries a `continuation` (the Judge's answer to a resolved
    /// `NEEDS_DECISION`, set by `reap`'s `Resolve` handling), it is appended
    /// directly after the story/fix prompt and its `DECISION_CONTRACT`, and the
    /// run notes (`runtime::with_run_notes`) follow it, so the re-dispatched
    /// developer sees the answer right after the task it belongs to.
    /// Single point for both author() and fix(), and both the single- and
    /// multi-repo paths, since they all route through here. Dispatches to the
    /// single- or multi-repo path depending on how many components the story
    /// declares. A completed run is then checked by Mezkaa itself (the engine
    /// never self-certifies "done"): see `run_story_checks`. Only once the
    /// checks return `Completed` is the run's output read for a `SCOPE:`
    /// justification of one of `scope_issues` (`justified_outcome`; the
    /// story's scope record is read here, on the worker thread, under the
    /// first component root, the same root `review` and `record_scope` use).
    /// A run that settled to a `GrantableRefusal` is checked like a completed
    /// one; the refusal stands only when the checks pass (`with_refusal`), so
    /// a story that goes on to review without a grant has had Mezkaa's checks.
    fn edit_run(&self, story: &StoryLoop, prompt: String, scope_issues: &[String]) -> RunOutcome {
        self.edit_run_said(story, prompt, scope_issues).0
    }

    /// A feedback round whose author changed nothing parks with the worker's
    /// own words (spec §8.2): an author run of a loop with `feedback_round`
    /// that completed (its checks passed) while its story branch holds no
    /// commit beyond its feature branch, in every component, the case review
    /// ends with "no changes to review", is `Park(no_change_reason(said))`,
    /// `said` being the run's final message. That is decided here, at the end
    /// of the author run, because its final message exists only here: the
    /// review step reads the story file and the diff, nothing of the run.
    /// Every other outcome, and every other ticket, is returned as it is.
    fn park_if_nothing_changed(&self, story: &StoryLoop, outcome: RunOutcome, said: &str) -> RunOutcome {
        if story.feedback_round.is_none() || outcome != RunOutcome::Completed {
            return outcome;
        }
        let (feature, branch) = review_refs(story);
        match review_diff(&self.resolved_components(story), &feature, &branch, &story.id, &story.stacked_on) {
            Err(why) if why.starts_with(NO_CHANGES) => RunOutcome::Park(no_change_reason(said)),
            _ => outcome,
        }
    }

    /// `edit_run`, with the engine's final message (`EngineRun::output`:
    /// claude's `result`, codex's last message; `""` when no engine ran).
    fn edit_run_said(&self, story: &StoryLoop, prompt: String, scope_issues: &[String]) -> (RunOutcome, String) {
        let comps = self.resolved_components(story);
        let roots: Vec<&Path> = comps.iter().map(|c| Path::new(&c.0)).collect();
        let prompt = self.edit_prompt(story, prompt, &roots);
        let (outcome, run_id, output) = match comps.len() {
            0 => return (RunOutcome::Errored("story declares no component".into()), String::new()),
            1 => self.edit_run_single(story, prompt, &comps[0].0),
            _ => self.edit_run_multi(story, prompt, &comps),
        };
        let root = comps[0].0.clone();
        let (outcome, warning) = settle_checked(
            outcome,
            run_id,
            |run_id| self.run_story_checks(story, run_id),
            |o| justified_outcome(o, &output, scope_issues, || crate::scope::load(Path::new(&root), &story.id)),
        );
        if let Some(w) = warning {
            (self.emit_judge)(JudgeEvent::recovery(&story.id, &w));
        }
        // A hard Stop that killed an init or check command is a cancel, like a
        // killed engine run: it requeues instead of parking as an error (I5).
        let outcome = match outcome {
            RunOutcome::Errored(_) if self.cancel.load(std::sync::atomic::Ordering::SeqCst) => {
                RunOutcome::Interrupted(WorkerOutcome::Cancelled)
            }
            other => other,
        };
        (outcome, output)
    }

    /// Single-repo editing agent run (author or fix), via the Layer 2 run loop.
    /// Returns a `RunOutcome::Completed`/`Question`/`Errored` classified from the
    /// engine's output (see `classify_run`). Behavior-identical to the
    /// original `edit_run`, except `root` is now the resolved component path
    /// (fixes a latent bug where a bare declared name, e.g. `lumen-cmp`, was
    /// used as a relative path instead of being resolved against the group).
    /// Also returns the reserved run id (`None` if it failed before reserving
    /// one), so the caller's follow-up check lines land in the same transcript,
    /// and the engine's final output (`""` when no engine ran).
    fn edit_run_single(&self, story: &StoryLoop, prompt: String, root_str: &str) -> (RunOutcome, Option<String>, String) {
        let root = std::path::PathBuf::from(root_str);
        let git = crate::git::RealGit;
        if !git.is_git_repo(&root) {
            return (RunOutcome::Errored(format!("not a git repo: {}", root.display())), None, String::new());
        }
        let parsed = match crate::stories::parse_story_file(Path::new(&story.file)) {
            Ok(p) => p,
            Err(e) => return (RunOutcome::Errored(e), None, String::new()),
        };
        // Validation-facing flow: unprefixed `rel`, checked against THIS worktree
        // (single-repo — the engine's CWD already is the repo root).
        let flow = match self.flow_for(story, &parsed) {
            Ok(f) => f,
            Err(e) => return (RunOutcome::Errored(e), None, String::new()),
        };
        // One branch per story: the author run cuts agent/<id> from the feature
        // branch; each fix run chains onto it, so the reviewer's agent/<id> diff
        // sees the accumulated author+fix work.
        let branch = format!("agent/{}", crate::runtime::sanitize_branch(&story.id));
        // One worktree per STORY (not per run): the author run creates it, every
        // fix run reuses it, the QC phase builds it, and `prune_story_worktrees`
        // removes it at a terminal transition. Do NOT clear it here — that would
        // discard the warm build dir this ownership model exists to preserve.
        let worktree = story_worktree(&root, &story.id);
        let engine = story.author.clone().unwrap_or_default();
        let run_id = match self.registry.reserve(&story.file) {
            Ok(id) => id,
            Err(e) => return (RunOutcome::Errored(e), None, String::new()),
        };
        self.registry.set_paths(&run_id, &root.to_string_lossy(), &worktree.to_string_lossy());
        let prompt = match self.prepare_single(story, root_str, &worktree, &branch, &run_id, prompt) {
            Ok(p) => p,
            Err(e) => return (self.fail_reserved_run(story, &run_id, e), Some(run_id), String::new()),
        };

        let reg = self.registry.clone_handle();
        let rid = run_id.clone();
        let root2 = root.clone();
        let wt = worktree.clone();
        // Layer 2's run_agent only exposes success/failure via emitted events, not
        // run_engine's return value — so stash the observed run (its classified
        // outcome and signals) in a shared cell the caller reads back after
        // run_agent returns. A run that did not complete returns `Err`, so
        // run_agent WIP-commits its work and reverts the story's status.
        let captured: std::rc::Rc<std::cell::RefCell<Option<ObservedRun>>> = Default::default();
        let cap = captured.clone();
        let eng = engine.clone();
        let sub = edit_subagent(&engine, story);
        let grants = story.grants.clone();
        let mut run_engine = move |on_line: &mut dyn FnMut(&str)| -> Result<String, String> {
            let full = crate::engine::compose_prompt(&root2, &prompt, true);
            let roots = [root2.clone()];
            let (o, run) = self.observe_edit_run(&eng, &full, &wt, &roots, on_line, &mut |kill| reg.set_kill(&rid, kill), sub.as_deref(), &grants, &story.file, &attached_files(&eng, &story.shots))?;
            let res = match o {
                WorkerOutcome::Completed => Ok(run.output.clone()),
                _ => Err(format!("{eng}: {}", o.label())),
            };
            *cap.borrow_mut() = Some((o, run));
            res
        };
        let mut ok = true;
        let emit_agent = self.emit_agent.clone();
        let mut emit = |ev: crate::runtime::AgentEvent| {
            if ev.kind == "error" { ok = false; }
            (emit_agent)(ev);
        };
        crate::runtime::run_agent(
            &git, &root, &parsed, &run_id, &engine, &worktree, &branch, &mut emit, &mut run_engine,
            flow.as_ref(), crate::runtime::WorktreePolicy::OwnedByCaller,
        );
        self.registry.remove(&run_id);
        let observed = captured.borrow_mut().take();
        let output = observed.as_ref().map(|(_, run)| run.output.clone()).unwrap_or_default();
        let outcome = self.settle_observed(story, &engine, observed, ok, &worktree, std::slice::from_ref(&root));
        if ok {
            // Stay in_progress through the review→fix loop; run_agent set
            // in_review prematurely on the author commit. finalize() writes
            // in_review at the end.
            let _ = crate::stories::set_story_status(Path::new(&story.file), "in_progress");
        }
        (outcome, Some(run_id), output)
    }

    /// Make a single-component edit run's story worktree ready and return its
    /// final prompt: the feature branch (`prepare_feature`), the worktree
    /// `worktree` on `branch` cut from it, the run's merges (`merge_for_run`),
    /// then `prompt` with the stacking note of any stacking conflict left for
    /// the run (`stacking_note`).
    fn prepare_single(&self, story: &StoryLoop, root_str: &str, worktree: &Path, branch: &str, run_id: &str, prompt: String) -> Result<String, String> {
        let root = Path::new(root_str);
        // prepare_feature runs on every author AND fix run (it is idempotent), so
        // new stacked-dependency progress — or a conflict — reaches fix runs too.
        let p = self.prepare_feature(story, root_str)?;
        let checks = self.component_checks(root_str)?;
        prepare_story_worktree(root, worktree, branch, &p.branch, &checks, &component_env_pass(root), &self.cancel, &story.id)?;
        let conflicts = self.merge_for_run(story, worktree, &p.pending, run_id)?;
        Ok(format!("{prompt}{}", stacking_note(&conflicts)))
    }

    /// Every edit run's prompt is built here: the prompt, then the story's
    /// continuation when there is one, then the story's decision log (the
    /// Judge's rulings, when there are any), then the QC note, then the Swift
    /// sandbox note when one of `roots` holds a Swift package.
    fn edit_prompt(&self, story: &StoryLoop, prompt: String, roots: &[&Path]) -> String {
        let prompt = match &story.continuation {
            Some(c) => format!("{prompt}{c}"),
            None => prompt,
        };
        let prompt = format!(
            "{prompt}{}",
            crate::decision::rulings_section(&self.read_decision_log(story), crate::decision::RulingsFor::Worker)
        );
        crate::runtime::with_run_notes(prompt, self.qc_enabled, roots, story.author.as_deref().unwrap_or_default())
    }

    /// An author/fix run's `WorkerPolicy` in `cwd`. `roots` are the story's
    /// component roots; `grants` its Orchestrator-granted write roots (only
    /// ever added). The worker may not edit the Mezkaa state of any of the
    /// group's components (I1): the first one holds the session's incidents,
    /// runs, timeline, notifications and `config.toml` whichever component
    /// the story is in.
    ///
    /// `story_file` is the story's file: a story with a design (an unreadable
    /// file counts as none) may reach the servers the user ticked as design
    /// servers (the Start's snapshot), any other story none at all.
    fn edit_policy(&self, story_file: &str, cwd: &Path, roots: &[PathBuf], grants: &[PathBuf]) -> crate::sandbox::WorkerPolicy {
        let deny_roots = edit_deny_roots(roots, &self.component_paths);
        let has_design = story_has_design(story_file);
        let reach = match (&self.claude_mcp_servers, has_design) {
            (Some(servers), true) => crate::sandbox::McpReach::DesignOnly {
                servers: servers.clone(),
                design: crate::design_servers::design_names(&self.design_servers, "claude", servers),
            },
            _ => crate::sandbox::McpReach::None,
        };
        let mut policy = crate::sandbox::WorkerPolicy::for_run(cwd, &deny_roots, &self.sandbox).with_grants(grants).with_mcp(reach);
        // An Antigravity worker: no design, no server (`None`); a design story only the ticked
        // `agy` servers a rule can name. Only the `agy` argv reads it.
        if has_design {
            policy.agy_mcp_allow = Some(crate::design_servers::agy_reach(&self.design_servers).0);
        }
        policy
    }

    /// Run `engine` on `full` in `cwd` as an editing agent, observed under the
    /// `[keepalive]` limits (`run_timeout_mins`, `stall_mins_edit`), and
    /// classify how it ended. `Err` only when the engine has no agent argv
    /// (nothing was started); a refused Codex guard is an observed crash. `images` are the pictures attached to the
    /// prompt (`attached_files`: a codex run of a feedback ticket with shots).
    #[allow(clippy::too_many_arguments)]
    fn observe_edit_run(
        &self,
        engine: &str,
        full: &str,
        cwd: &Path,
        roots: &[std::path::PathBuf],
        on_line: &mut dyn FnMut(&str),
        on_spawn: &mut dyn FnMut(crate::engine::KillHandle),
        subagent: Option<&str>,
        grants: &[std::path::PathBuf],
        story_file: &str,
        images: &[String],
    ) -> Result<ObservedRun, String> {
        let policy = self.edit_policy(story_file, cwd, roots, grants);
        if engine == "agy" && story_has_design(story_file) {
            for note in crate::design_servers::agy_reach(&self.design_servers).1 {
                on_line(&note);
            }
        }
        let args = crate::engine::agent_argv(engine, "", full, &policy, subagent, images)?;
        // Every Codex worker is guarded: on a design story the user's design servers of
        // Codex stay on (spec §6.6), on any other story every server is off. A failed gate
        // starts nothing and its words become the run's "did not start" detail.
        let args = if engine == "codex" {
            // A project `.codex/config.toml` in the worktree would load into the run (I2):
            // nothing starts, not even the gate's listing, and `settle_observed` parks on it.
            if let Err(e) = crate::engine::codex_worker_gate(cwd) {
                return Ok(refused_run(e));
            }
            let guarded = if story_has_design(story_file) {
                let keep = |n: &str| crate::design_servers::is_design(&self.design_servers, "codex", n);
                crate::engine::codex_guarded_keeping(crate::engine::CodexGuard::Worker, args, cwd, &self.env_pass, &keep)
            } else {
                crate::engine::codex_guarded(crate::engine::CodexGuard::Worker, args, cwd, &self.env_pass)
            };
            match guarded {
                Ok(a) => a,
                Err(e) => return Ok(refused_run(e)),
            }
        } else {
            args
        };
        let mins = |m: u32| std::time::Duration::from_secs(u64::from(m) * 60);
        let limits = crate::engine::RunLimits {
            timeout: mins(self.keepalive.run_timeout_mins),
            stall: Some(mins(self.keepalive.stall_mins_edit)),
        };
        let run = crate::engine::run_engine_observed_with(
            engine, &args, cwd, limits, on_line, on_spawn, &self.usage, &self.env_pass,
        );
        Ok((crate::outcome::classify(engine, &run.exit, &run.signals), run))
    }

    /// Map an observed author/fix run to its `RunOutcome` and record its cost
    /// for `take_run_usd`. A run that did not complete is `Interrupted` (a
    /// registry kill is `Interrupted(Cancelled)`); a completed run whose work
    /// could not be committed (`committed == false`), or no run at all, is
    /// `Errored`. A completed run's hook blocks and denials are warnings.
    /// So are its sandbox blocks, except that a committed run (not a
    /// question) whose blocks name a grantable path its policy could not
    /// write is a `GrantableRefusal` (`completed_refusal`; the policy's write
    /// roots are rebuilt from `cwd`, `roots` and the story's grants, exactly
    /// as `observe_edit_run` built them), and those blocks are not warned.
    fn settle_observed(
        &self,
        story: &StoryLoop,
        engine: &str,
        observed: Option<ObservedRun>,
        committed: bool,
        cwd: &Path,
        roots: &[PathBuf],
    ) -> RunOutcome {
        let Some((o, run)) = observed else {
            return classify_run(false, Some("run failed".into()), "");
        };
        // A Codex worker that did not start over the worktree's own `.codex/config.toml`
        // (`engine::codex_worker_gate`): only the project's owner can clear it, so the story
        // parks with that reason, spending no restart and asking no Orchestrator.
        if run.exit == crate::outcome::RunExit::SpawnFailed(crate::engine::CODEX_PROJECT_CONFIG.into()) {
            return RunOutcome::Park(crate::engine::CODEX_PROJECT_CONFIG.into());
        }
        self.note_run(story, engine, &run);
        match o {
            WorkerOutcome::Completed if committed => {
                let done = classify_run(true, None, &run.output);
                let refusal = match (&done, run.signals.sandbox_blocks.is_empty()) {
                    (RunOutcome::Completed, false) => {
                        let policy = self.edit_policy(&story.file, cwd, roots, &story.grants);
                        let home = std::env::var("HOME").map(PathBuf::from).unwrap_or_default();
                        completed_refusal(
                            &story.repairs,
                            &run.signals.sandbox_blocks,
                            &policy.write_paths(),
                            &policy.deny_paths(),
                            &home,
                            &std::env::temp_dir(),
                        )
                    }
                    _ => None,
                };
                let mut signals = run.signals.clone();
                if let Some(RunOutcome::GrantableRefusal { blocks, .. }) = &refusal {
                    signals.sandbox_blocks.retain(|l| !blocks.contains(l));
                }
                for w in completed_run_warnings(&signals) {
                    (self.emit_judge)(JudgeEvent::recovery(&story.id, &w));
                }
                refusal.unwrap_or(done)
            }
            WorkerOutcome::Completed => classify_run(false, Some("run failed".into()), &run.output),
            other => RunOutcome::Interrupted(other),
        }
    }

    /// Record one engine run's cost (for `take_run_usd`) and rate-limit
    /// reading (for `take_run_health`).
    fn note_run(&self, story: &StoryLoop, engine: &str, run: &crate::outcome::EngineRun) {
        self.note_cost(story, engine, run);
        if let Ok(mut m) = self.run_health.lock() {
            m.insert(story.id.clone(), RunHealth { rate_limit: run.signals.rate_limit.clone() });
        }
    }

    /// Record one engine run's cost for `take_run_usd`.
    fn note_cost(&self, story: &StoryLoop, engine: &str, run: &crate::outcome::EngineRun) {
        if let Ok(mut m) = self.run_usd.lock() {
            *m.entry(story.id.clone()).or_insert(0.0) += run_cost_usd(engine, run);
        }
    }

    /// Run `engine` read-only (the review run) on `prompt` in `cwd` under
    /// `read_only_limits`, classify how it ended, and record it. The argv is
    /// `review_run_argv`'s for the story's shots. `Ok` is the completed run's
    /// output; `Err` how it failed (an engine with no review argv did not
    /// start, which reads as a crash).
    fn read_only_run(&self, story: &StoryLoop, engine: &str, cwd: &str, full: &str) -> Result<String, WorkerOutcome> {
        let args = review_run_argv(engine, full, &story.shots);
        let (o, run) =
            observe_read_only_argv(engine, args, cwd, &self.keepalive, &self.usage, &self.env_pass, &mut |_| {})?;
        self.note_run(story, engine, &run);
        match o {
            WorkerOutcome::Completed => Ok(run.output),
            other => Err(other),
        }
    }

    /// The debate after the Orchestrator's draft. Each round: the Munazir
    /// critiques the standing ruling (`munazir`), then the Orchestrator rules
    /// (`orch`) given the critiques so far. A failed Munazir run records
    /// `"Munazir: unavailable (<label>)"` and ends the debate with the last
    /// Orchestrator output standing; a failed Orchestrator run is `Err`. The
    /// result is the last ruling with the trail in `debate`.
    #[allow(clippy::too_many_arguments)]
    fn debate(
        story: &crate::stories::ParsedStory,
        pending: &crate::decision::PendingDecision,
        log: &[String],
        draft: crate::decision::JudgeDecision,
        rounds: u32,
        munazir: &dyn Fn(&str) -> Result<String, WorkerOutcome>,
        orch: &dyn Fn(&str) -> Result<String, WorkerOutcome>,
    ) -> Result<crate::decision::JudgeDecision, WorkerOutcome> {
        use crate::decision::{clip_debate, build_munazir_prompt, build_ruling_prompt, parse_judge_decision};
        let describe = |d: &crate::decision::JudgeDecision| {
            if d.answer.is_empty() { format!("(no answer) — {}", d.rationale) } else { format!("{} — {}", d.answer, d.rationale) }
        };
        let mut trail = vec![clip_debate(&format!("Orchestrator draft: {}", describe(&draft)))];
        let mut current = draft;
        let mut critiques: Vec<String> = Vec::new();
        for _ in 0..rounds {
            let critique = match munazir(&build_munazir_prompt(story, pending, &current)) {
                Ok(text) => text.trim().to_string(),
                // A hard Stop is not "unavailable": recover it as any cancelled run.
                Err(WorkerOutcome::Cancelled) => return Err(WorkerOutcome::Cancelled),
                // Nor is a worktree's own `.codex/config.toml`: the ticket parks on it.
                Err(o) if refused_over_codex_config(&o) => return Err(o),
                Err(o) => {
                    trail.push(clip_debate(&format!("Munazir: unavailable ({})", o.label())));
                    break;
                }
            };
            trail.push(clip_debate(&format!("Munazir: {critique}")));
            critiques.push(clip_debate(&critique));
            let text = orch(&build_ruling_prompt(story, pending, &current, &critiques, log))?;
            // Only a ruling that carries the labeled `DECISION:` block counts;
            // anything else must not replace a standing answer.
            let labeled = text.lines().any(|l| l.trim().to_ascii_uppercase().starts_with("DECISION:"));
            if !labeled {
                trail.push("Ruling: unparseable".to_string());
                continue;
            }
            let ruling = parse_judge_decision(&text);
            let undecided = matches!(ruling.basis, crate::decision::Basis::CannotDecide);
            if undecided && !pending.options.is_empty() && !current.answer.trim().is_empty() {
                trail.push("Ruling: cannot decide; the previous answer stands, flagged".to_string());
                // A blocked draft stays blocked: it parks, never hands the owner's change to the developer.
                if !matches!(current.basis, crate::decision::Basis::Blocked) {
                    current.basis = crate::decision::Basis::Assumption;
                }
                continue;
            }
            trail.push(clip_debate(&format!("Ruling: {}", describe(&ruling))));
            current = ruling;
        }
        current.debate = trail;
        Ok(current)
    }

    /// A read-only run for one story's Orchestrator call (a consult), keyed
    /// by the story in the `RunRegistry` (so a hard Stop's `cancel_all` kills
    /// it, and calls on different stories, or beside a planning call, never
    /// share a slot). Its cost and rate-limit reading are recorded for the
    /// story (`note_run`). `observe` starts the engine and hands its kill
    /// handle to the given `on_spawn`.
    #[allow(clippy::type_complexity)]
    fn story_read_only_run(
        &self,
        story: &StoryLoop,
        engine: &str,
        cwd: &str,
        full: &str,
        observe: &dyn Fn(&str, &str, &mut dyn FnMut(crate::engine::KillHandle)) -> Result<ObservedRun, WorkerOutcome>,
    ) -> Result<String, WorkerOutcome> {
        self.keyed_read_only_run(story, engine, cwd, full, observe, false)
    }

    /// The body of `story_read_only_run` (`side == false`) and
    /// `side_read_only_run` (`side == true`).
    #[allow(clippy::type_complexity)]
    fn keyed_read_only_run(
        &self,
        story: &StoryLoop,
        engine: &str,
        cwd: &str,
        full: &str,
        observe: &dyn Fn(&str, &str, &mut dyn FnMut(crate::engine::KillHandle)) -> Result<ObservedRun, WorkerOutcome>,
        side: bool,
    ) -> Result<String, WorkerOutcome> {
        use std::sync::atomic::Ordering;
        let id = self
            .registry
            .reserve(&story.file)
            .map_err(|e| WorkerOutcome::Crashed { detail: format!("did not start: {e}") })?;
        // Reserved before the flag is read: a Stop either finds the slot or is seen here.
        let observed = if self.cancel.load(Ordering::SeqCst) {
            Err(WorkerOutcome::Cancelled)
        } else {
            observe(cwd, full, &mut |kill| self.registry.set_kill(&id, kill))
        };
        self.registry.remove(&id);
        let (o, run) = observed?;
        if side {
            self.note_cost(story, engine, &run);
            if let Ok(mut m) = self.side_reports.lock() {
                m.entry(story.id.clone()).or_default().push(EngineReport::Ran {
                    engine: engine.to_string(),
                    outcome: Some(o.clone()),
                    rate_limit: run.signals.rate_limit.clone(),
                });
            }
        } else {
            self.note_run(story, engine, &run);
        }
        match o {
            WorkerOutcome::Completed => Ok(run.output),
            other => Err(other),
        }
    }

    /// `story_read_only_run` for a run on an engine other than the step's own
    /// (the debate's Munazir): its cost still goes to the story, but its
    /// outcome and rate-limit reading are kept for `take_side_reports`, to be
    /// reported under `engine`, and never become the story's run health
    /// (which `reap` charges to the judge's engine).
    #[allow(clippy::type_complexity)]
    fn side_read_only_run(
        &self,
        story: &StoryLoop,
        engine: &str,
        cwd: &str,
        full: &str,
        observe: &dyn Fn(&str, &str, &mut dyn FnMut(crate::engine::KillHandle)) -> Result<ObservedRun, WorkerOutcome>,
    ) -> Result<String, WorkerOutcome> {
        self.keyed_read_only_run(story, engine, cwd, full, observe, true)
    }

    /// A read-only run tied to no story (a planning call): like
    /// `read_only_run`, but its cost goes to the session `usage` only.
    pub fn orchestrator_call(&self, engine: &str, cwd: &str, prompt: &str) -> Result<String, WorkerOutcome> {
        orchestrator_call_with(engine, cwd, prompt, &self.keepalive, &self.usage, &self.env_pass, &self.plan_calls)
    }

    /// Multi-repo editing agent run: ONE agent session whose CWD is a shared run
    /// dir containing one worktree per target repo (as subdirs); each repo
    /// commits to the SAME stable `agent/<story>` branch (attach-or-create,
    /// exactly like the single-repo path). Partial worktree-creation failure
    /// prunes what was created and returns `RunOutcome::Errored`; an engine run
    /// that does not complete returns `RunOutcome::Interrupted` (but every
    /// created worktree is still committed first, mirroring the single-repo
    /// WIP-commit-on-failure behavior at a best-effort level). Returns the
    /// reserved run id and the engine's final output alongside, as
    /// `edit_run_single` does.
    fn edit_run_multi(
        &self,
        story: &StoryLoop,
        prompt: String,
        comps: &[(String, String)],
    ) -> (RunOutcome, Option<String>, String) {
        let git = crate::git::RealGit;
        for (root, _) in comps {
            if !git.is_git_repo(Path::new(root)) {
                return (RunOutcome::Errored(format!("not a git repo: {root}")), None, String::new());
            }
        }
        let parsed = match crate::stories::parse_story_file(Path::new(&story.file)) {
            Ok(p) => p,
            Err(e) => return (RunOutcome::Errored(e), None, String::new()),
        };
        // Validation-facing flow: unprefixed `rel`, checked against the FIRST
        // component's worktree below (the same root qc_verify uses).
        let flow = match self.flow_for(story, &parsed) {
            Ok(f) => f,
            Err(e) => return (RunOutcome::Errored(e), None, String::new()),
        };
        let engine = story.author.clone().unwrap_or_default();
        let run_id = match self.registry.reserve(&story.file) {
            Ok(id) => id,
            Err(e) => return (RunOutcome::Errored(e), None, String::new()),
        };
        let branch = format!("agent/{}", crate::runtime::sanitize_branch(&story.id));
        // Shared run dir = the common workspace parent of the first repo.
        let project_root = Path::new(&comps[0].0)
            .parent()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|| comps[0].0.clone());
        let bases: Vec<String> = comps.iter().map(|(_, b)| b.clone()).collect();
        // Story-keyed shared run dir, mirroring the single-repo path: one dir per
        // story holding one worktree per component, surviving every fix run and
        // the QC phase, pruned by `prune_story_worktrees` at the end.
        let story_key = format!("story-{}", crate::runtime::sanitize_branch(&story.id));
        let layout = crate::git::run_dir_worktrees(&project_root, &story_key, &branch, &bases);
        let run_dir = shared_run_dir(&comps[0].0, &story.id);
        self.registry.set_paths(&run_id, &project_root, &run_dir);

        // Prepare each repo's feature branch and story worktree (attaching onto
        // agent/<story> when it exists, else cutting it from the feature branch).
        // `fresh` tracks only worktrees CREATED by this call — a reused
        // (already-on-disk) worktree from a prior author/fix run is caller-owned
        // and must never be destroyed just because a *sibling* component's
        // preparation failed this call.
        let mut fresh: Vec<(String, String)> = Vec::new();
        let mut pendings: Vec<Vec<String>> = Vec::new();
        for (i, (root, _)) in comps.iter().enumerate() {
            let wt = layout[i].1.clone();
            let existed = Path::new(&wt).is_dir();
            // prepare_feature runs on every author AND fix run (it is idempotent), so
            // new stacked-dependency progress — or a conflict — reaches fix runs too.
            let res = self.prepare_feature(story, root).and_then(|p| {
                let checks = self.component_checks(root)?;
                prepare_story_worktree(Path::new(root), Path::new(&wt), &branch, &p.branch, &checks, &component_env_pass(Path::new(root)), &self.cancel, &story.id)?;
                Ok(p.pending)
            });
            let pending = match res {
                Ok(p) => p,
                Err(e) => {
                    // Prune only what THIS call created in the other repos — clear
                    // git's admin metadata via `remove_worktree`, not just the dir.
                    // Worktrees reused from a prior run are left untouched (and a
                    // failed fresh one was already removed by prepare_story_worktree).
                    for (r, w) in &fresh {
                        let _ = git.remove_worktree(Path::new(r), Path::new(w));
                        let _ = std::fs::remove_dir_all(w);
                    }
                    let outcome = self.fail_reserved_run(story, &run_id, format!("could not prepare {root}: {e}"));
                    return (outcome, Some(run_id), String::new());
                }
            };
            pendings.push(pending);
            if !existed {
                fresh.push((root.clone(), wt));
            }
        }
        // A merge-conflict repair's feature merge first, then the stacked
        // dependencies (`merge_for_run`), in every component; every
        // component's stacking conflicts go into one note.
        let mut conflicts = Vec::new();
        for (i, (root, _)) in comps.iter().enumerate() {
            match self.merge_for_run(story, Path::new(&layout[i].1), &pendings[i], &run_id) {
                Ok(c) => conflicts.extend(c),
                Err(e) => {
                    let outcome = self.fail_reserved_run(story, &run_id, format!("{root}: {e}"));
                    return (outcome, Some(run_id), String::new());
                }
            }
        }
        let mut prompt = prompt;
        prompt.push_str(&stacking_note(&conflicts));
        let _ = crate::stories::set_story_status(Path::new(&story.file), "in_progress");

        // ONE agent run, CWD = the run dir (it contains every repo's worktree as a subdir).
        let reg = self.registry.clone_handle();
        let rid = run_id.clone();
        let eng = engine.clone();
        let sub = edit_subagent(&engine, story);
        let grants = story.grants.clone();
        let rdir = run_dir.clone();
        let roots: Vec<std::path::PathBuf> = comps.iter().map(|(r, _)| std::path::PathBuf::from(r)).collect();
        let mut observed: Option<ObservedRun> = None;
        // Where each repo's branch starts, so the run's file count includes
        // commits the engine makes itself (as `runtime::run_agent` counts).
        let starts: Vec<Option<String>> = layout.iter().map(|l| git.head_commit(Path::new(&l.1))).collect();
        let mut run_engine = |on_line: &mut dyn FnMut(&str)| -> Result<String, String> {
            let full = crate::engine::compose_prompt(Path::new(&rdir), &prompt, true);
            let (o, run) =
                self.observe_edit_run(&eng, &full, Path::new(&rdir), &roots, on_line, &mut |kill| reg.set_kill(&rid, kill), sub.as_deref(), &grants, &story.file, &attached_files(&eng, &story.shots))?;
            let res = match o {
                WorkerOutcome::Completed => Ok(run.output.clone()),
                _ => Err(format!("{eng}: {}", o.label())),
            };
            observed = Some((o, run));
            res
        };
        // run_id/engine are still owned here (run_engine above only captured
        // clones `rid`/`eng`), so `mk` can borrow them directly across both uses
        // below (inside `on_line` and for the flow warning). The final events
        // come from `multi_run_end`.
        let mk = |kind: &str| crate::runtime::AgentEvent::new(&run_id, &story.id, &engine, kind);
        let emit_agent = self.emit_agent.clone();
        let run_res = {
            let mut on_line = |l: &str| {
                let mut m = mk("log");
                m.message = Some(l.to_string());
                (emit_agent)(m);
            };
            run_engine(&mut on_line)
        };
        // The flow belongs to the story's first component. A missing/invalid one
        // is NON-FATAL (warn, don't fail the run) — mirrors runtime::run_agent:
        // treating it as fatal stranded flow-declaring stories at WIP-unfinished so
        // they never reached review → QC. QC falls back to a plain launch when no
        // flow exists. A genuine engine failure still fails via `run_res` below.
        if run_res.is_ok() {
            if let Some(f) = &flow {
                if let Err(e) = crate::maestro::validate_flow(Path::new(&layout[0].1), &f.rel, &f.package) {
                    let mut m = mk("log");
                    m.message = Some(format!(
                        "nav_flow deliverable missing/invalid — continuing (QC will plain-launch): {e}"
                    ));
                    (emit_agent)(m);
                }
            }
        }

        // Commit each repo's worktree to its agent/<story> branch, then prune it.
        // Mirror run_agent's data-safety guard: if a repo's commit FAILS, preserve
        // that worktree (do not prune) so the agent's work is not lost on disk.
        let mut commit_failures: Vec<String> = Vec::new();
        let mut files_changed = 0usize;
        for (i, (root, _)) in comps.iter().enumerate() {
            let wt = Path::new(&layout[i].1);
            match git.commit_all(wt, &format!("WIP({run_id}): {}", story.id)) {
                // Committed (or nothing to commit). The worktree is caller-owned
                // and stays for the fix loop and the QC phase.
                Ok(n) => {
                    files_changed += starts[i].as_deref().and_then(|s| git.files_changed_since(wt, s)).unwrap_or(n);
                }
                // Commit failed → keep the worktree; its uncommitted work stays.
                Err(e) => commit_failures.push(format!("{root}: {e}")),
            }
        }
        self.registry.remove(&run_id);

        let ok = run_res.is_ok() && commit_failures.is_empty();
        let end = if ok {
            Ok(files_changed)
        } else {
            let mut msg = run_res.err().unwrap_or_default();
            if !commit_failures.is_empty() {
                if !msg.is_empty() {
                    msg.push_str("; ");
                }
                msg.push_str(&format!(
                    "commit failed (work preserved): {}",
                    commit_failures.join(", ")
                ));
            }
            // Revert to the story's prior status (single-repo run_agent does this)
            // before the `status` event reloads the Board; don't strand a failed
            // multi-repo run at in_progress.
            let _ = crate::stories::set_story_status(Path::new(&story.file), &story.prior_status);
            Err(msg)
        };
        // End the way `runtime::run_agent` does: `status`, then `done` or `error`.
        for ev in multi_run_end(&run_id, &story.id, &engine, &branch, &story.prior_status, end) {
            (emit_agent)(ev);
        }
        let output = observed.as_ref().map(|(_, run)| run.output.clone()).unwrap_or_default();
        let rdir = PathBuf::from(&run_dir);
        (self.settle_observed(story, &engine, observed, ok, &rdir, &roots), Some(run_id), output)
    }

    /// Remove every worktree this story owns, EXCEPT any that still holds
    /// uncommitted work. Called at a terminal transition. On the `finalize` path
    /// the work is already committed to `agent/<id>`, so the worktree is clean and
    /// gets pruned; but an engine run that finished but could not commit deliberately preserves
    /// its worktree as the ONLY place that work still exists (`run_agent` emits
    /// "Work left in worktree: …" for exactly this case). Force-removing it there
    /// would be irrecoverable data loss, so each worktree is force-removed only
    /// when `has_uncommitted_changes` reports it clean. Best-effort and
    /// idempotent: a story that never created a worktree, or one pruned already,
    /// is a no-op.
    ///
    /// Both worktree layouts come from `story_worktrees`; a multi-component
    /// story's shared run dir must be removed too, or it leaks forever.
    fn prune_story_worktrees(&self, story: &StoryLoop) {
        let git = crate::git::RealGit;
        let wts = self.story_worktrees(story);
        let mut all_pruned = true;
        for (root, wt) in &wts {
            if !prune_worktree_if_clean(&git, Path::new(root), Path::new(wt)) {
                all_pruned = false; // keep this repo's uncommitted work
            }
        }
        // A multi-component story's worktrees share one run dir. Remove it only
        // if every worktree under it was pruned — a preserved worktree still
        // lives inside it.
        if wts.len() > 1 && all_pruned {
            if let Some(run_dir) = Path::new(&wts[0].1).parent() {
                let _ = std::fs::remove_dir_all(run_dir);
            }
        }
    }
}

/// Timeline warnings for a run that completed despite a hook block or a
/// permission denial (it is not a failure).
fn completed_run_warnings(s: &crate::outcome::StreamSignals) -> Vec<String> {
    let mut out = Vec::new();
    if !s.hook_blocks.is_empty() {
        let o = WorkerOutcome::HookBlocked { detail: s.hook_blocks.join("; ") };
        out.push(format!("warning: {}", o.label()));
    }
    if !s.permission_denials.is_empty() {
        let mut tools: Vec<&str> = Vec::new();
        for t in &s.permission_denials {
            if !tools.contains(&t.as_str()) {
                tools.push(t);
            }
        }
        let o = WorkerOutcome::PermissionDenied { detail: tools.join(", ") };
        out.push(format!("warning: {}", o.label()));
    }
    if !s.sandbox_blocks.is_empty() {
        // The run completed: this is a note, not a failure (a failed run's
        // blocks go through `classify` as `PermissionDenied`).
        out.push(sandbox_warning(&s.sandbox_blocks));
    }
    out
}

/// One observed author/fix engine run: how `classify` read it, plus the run.
type ObservedRun = (WorkerOutcome, crate::outcome::EngineRun);

/// The observed run of an engine that did not start because its guard refused
/// (`why`): a crash "did not start: <why>", so the park reason carries the words.
fn refused_run(why: String) -> ObservedRun {
    let run = crate::outcome::EngineRun {
        exit: crate::outcome::RunExit::SpawnFailed(why.clone()),
        output: String::new(),
        signals: Default::default(),
    };
    (WorkerOutcome::Crashed { detail: format!("did not start: {why}") }, run)
}

/// Did this run not start because its worktree holds `.codex/config.toml`
/// (`engine::codex_read_only_gate`, as `observe_read_only_argv` reports it)?
fn refused_over_codex_config(o: &WorkerOutcome) -> bool {
    matches!(o, WorkerOutcome::Crashed { detail }
        if detail.strip_prefix("did not start: ") == Some(crate::engine::CODEX_PROJECT_CONFIG))
}

/// Does the story file carry a design (`stories::has_design`)? An unreadable
/// file counts as none.
fn story_has_design(story_file: &str) -> bool {
    crate::stories::parse_story_file(Path::new(story_file)).is_ok_and(|s| crate::stories::has_design(&s.frontmatter))
}


/// Run `engine` read-only (`review_argv`) on `full` in `cwd` under
/// `read_only_limits(ka)`, its usage added to `usage`, and classify how it
/// ended. The child is spawned and waited on by this thread, its kill handle
/// handed to `on_spawn`. `Err` is an engine with no review argv: it did not
/// start, which reads as a crash.
fn observe_read_only(
    engine: &str,
    cwd: &str,
    full: &str,
    ka: &KeepAlive,
    usage: &Arc<Mutex<crate::engine::RunUsage>>,
    env_pass: &[String],
    on_spawn: &mut dyn FnMut(crate::engine::KillHandle),
) -> Result<ObservedRun, WorkerOutcome> {
    observe_read_only_argv(engine, crate::engine::review_argv(engine, "", full), cwd, ka, usage, env_pass, on_spawn)
}

/// The argv of a review run of a ticket with `shots` on `engine`, the prompt
/// `full`. Without shots it is `review_argv`'s, exactly. With shots, a claude
/// reviewer's argv is still `review_argv`'s: its closed set already holds `Read`, so it opens
/// them by path; a codex reviewer gets them attached (`attached_files`); any other engine's
/// argv is unchanged.
pub(crate) fn review_run_argv(engine: &str, full: &str, shots: &[FeedbackShot]) -> Result<Vec<String>, String> {
    match (shots.is_empty(), sees(engine)) {
        (false, Sees::Attached) => crate::engine::review_argv_with_images(engine, "", full, &attached_files(engine, shots)),
        _ => crate::engine::review_argv(engine, "", full),
    }
}

#[cfg(test)]
type ReadOnlyStandIn = Box<dyn Fn(&str, &[String], &str) -> ObservedRun>;

#[cfg(test)]
thread_local! {
    /// Tests only: while set, a read-only run started on this thread
    /// (`observe_read_only_argv`) is handed to this stand-in, with its engine,
    /// its final argv and its working folder, instead of starting the engine.
    static READ_ONLY_STAND_IN: std::cell::RefCell<Option<ReadOnlyStandIn>> = const { std::cell::RefCell::new(None) };
}

/// Tests only: clears this thread's stand-in when dropped, so a panic in the
/// body of `with_read_only_stand_in` cannot leave it set.
#[cfg(test)]
struct ReadOnlyStandInGuard;

#[cfg(test)]
impl Drop for ReadOnlyStandInGuard {
    fn drop(&mut self) {
        READ_ONLY_STAND_IN.with(|s| *s.borrow_mut() = None);
    }
}

/// Tests only: run `f` with every read-only run on this thread answered by
/// `stand_in(engine, argv, cwd)` (no engine starts). The stand-in is cleared
/// when `f` returns or panics.
#[cfg(test)]
fn with_read_only_stand_in<R>(stand_in: impl Fn(&str, &[String], &str) -> ObservedRun + 'static, f: impl FnOnce() -> R) -> R {
    READ_ONLY_STAND_IN.with(|s| *s.borrow_mut() = Some(Box::new(stand_in)));
    let _clear = ReadOnlyStandInGuard;
    f()
}

/// Tests only: this thread's stand-in's answer for a read-only run, if one is set.
#[cfg(test)]
fn read_only_stand_in(engine: &str, args: &[String], cwd: &str) -> Option<ObservedRun> {
    READ_ONLY_STAND_IN.with(|s| s.borrow().as_ref().map(|f| f(engine, args, cwd)))
}

/// `observe_read_only` with the argv given (`args`; `Err` is an engine with no
/// review argv, which did not start). A Codex run in a worktree holding
/// `.codex/config.toml` does not start either (`engine::codex_read_only_gate`);
/// `apply_recovery` parks the story on it (`refused_over_codex_config`).
#[allow(clippy::too_many_arguments)]
fn observe_read_only_argv(
    engine: &str,
    args: Result<Vec<String>, String>,
    cwd: &str,
    ka: &KeepAlive,
    usage: &Arc<Mutex<crate::engine::RunUsage>>,
    env_pass: &[String],
    on_spawn: &mut dyn FnMut(crate::engine::KillHandle),
) -> Result<ObservedRun, WorkerOutcome> {
    let args = args.map_err(|e| WorkerOutcome::Crashed { detail: format!("did not start: {e}") })?;
    let args = if engine == "codex" {
        // A ticket worktree's own `.codex/config.toml` would load into the run: nothing
        // starts, not even the gate's listing, and the story parks on it (`apply_recovery`).
        crate::engine::codex_read_only_gate(Path::new(cwd))
            .map_err(|e| WorkerOutcome::Crashed { detail: format!("did not start: {e}") })?;
        crate::engine::codex_guarded(crate::engine::CodexGuard::ReadOnly, args, Path::new(cwd), env_pass)
            .map_err(|e| WorkerOutcome::Crashed { detail: format!("did not start: {e}") })?
    } else {
        args
    };
    #[cfg(test)]
    if let Some(observed) = read_only_stand_in(engine, &args, cwd) {
        return Ok(observed);
    }
    let run = crate::engine::run_engine_observed_with(
        engine,
        &args,
        Path::new(cwd),
        read_only_limits(ka),
        &mut |_| {},
        on_spawn,
        usage,
        env_pass,
    );
    Ok((crate::outcome::classify(engine, &run.exit, &run.signals), run))
}

/// The session's planning calls' hold on their engine child, through the
/// same `RunRegistry` slot and kill a story's run uses: a hard Stop
/// (`RunRegistry::cancel_all`, after setting `cancel`) kills a running call,
/// and `close` kills it when the session ends. Neither lets a new call start.
/// One call at a time (the session's `ReplanGate`; Start's call comes first).
pub struct PlanCalls {
    registry: crate::runtime::RunRegistry,
    /// The registry key, unique to the session (never a story file).
    key: String,
    /// The session's hard-Stop flag.
    cancel: Arc<std::sync::atomic::AtomicBool>,
    /// Set once the session has ended.
    closed: Arc<std::sync::atomic::AtomicBool>,
    /// The running call's registry run id.
    current: Arc<Mutex<Option<String>>>,
}

impl Clone for PlanCalls {
    fn clone(&self) -> Self {
        PlanCalls {
            registry: self.registry.clone_handle(),
            key: self.key.clone(),
            cancel: self.cancel.clone(),
            closed: self.closed.clone(),
            current: self.current.clone(),
        }
    }
}

impl PlanCalls {
    pub fn new(registry: crate::runtime::RunRegistry, key: String, cancel: Arc<std::sync::atomic::AtomicBool>) -> Self {
        PlanCalls { registry, key, cancel, closed: Default::default(), current: Default::default() }
    }

    /// Run `go`, which spawns the call's child and hands its kill handle to
    /// the `on_spawn` it is given, under a registry slot. `Cancelled` without
    /// running `go` once a hard Stop or the session's end has landed. The slot
    /// is reserved before the flags are read, so a Stop either finds it (and
    /// kills the child, at once or as it spawns) or is seen here.
    pub fn run<T>(&self, go: impl FnOnce(&mut dyn FnMut(crate::engine::KillHandle)) -> T) -> Result<T, WorkerOutcome> {
        use std::sync::atomic::Ordering;
        let id = {
            let mut cur = self.current.lock().unwrap_or_else(|p| p.into_inner());
            let id = self
                .registry
                .reserve(&self.key)
                .map_err(|e| WorkerOutcome::Crashed { detail: format!("did not start: {e}") })?;
            *cur = Some(id.clone());
            id
        };
        let out = if self.cancel.load(Ordering::SeqCst) || self.closed.load(Ordering::SeqCst) {
            Err(WorkerOutcome::Cancelled)
        } else {
            Ok(go(&mut |kill| self.registry.set_kill(&id, kill)))
        };
        *self.current.lock().unwrap_or_else(|p| p.into_inner()) = None;
        self.registry.remove(&id);
        out
    }

    /// The session ended: kill the running call, if any; none starts again.
    /// The kill happens after `current`'s lock is let go (an `agy` call's Stop
    /// may wait out its TERM grace).
    pub fn close(&self) {
        self.closed.store(true, std::sync::atomic::Ordering::SeqCst);
        let id = self.current.lock().unwrap_or_else(|p| p.into_inner()).clone();
        if let Some(id) = id {
            self.registry.cancel(&id);
        }
    }
}

/// `RealSteps::orchestrator_call` for Start's planning call, which runs before
/// the session's `RealSteps` exists: the same read-only run under `calls`
/// (so a Stop kills it), its cost added to `usage` (the session's) only. `Ok`
/// is a completed run's output.
pub fn orchestrator_call_with(
    engine: &str,
    cwd: &str,
    prompt: &str,
    ka: &KeepAlive,
    usage: &Arc<Mutex<crate::engine::RunUsage>>,
    env_pass: &[String],
    calls: &PlanCalls,
) -> Result<String, WorkerOutcome> {
    match calls.run(|on_spawn| observe_read_only(engine, cwd, prompt, ka, usage, env_pass, on_spawn))?? {
        (WorkerOutcome::Completed, run) => Ok(run.output),
        (other, _) => Err(other),
    }
}

/// Limits for a read-only (review or Judge) run: the run timeout, and the
/// review stall limit, since such a run builds nothing.
fn read_only_limits(ka: &KeepAlive) -> crate::engine::RunLimits {
    let mins = |m: u32| std::time::Duration::from_secs(u64::from(m) * 60);
    crate::engine::RunLimits { timeout: mins(ka.run_timeout_mins), stall: Some(mins(ka.stall_mins_review)) }
}

/// The USD one engine run cost: the engine's own figure when it reported one,
/// else an estimate from its tokens.
fn run_cost_usd(engine: &str, run: &crate::outcome::EngineRun) -> f64 {
    run.signals.cost_usd.unwrap_or_else(|| crate::engine::estimate_usd(engine, &run.signals.usage))
}

/// The per-worktree half of `prune_story_worktrees`'s decision, pulled out as a
/// free function so it can be exercised directly against a real temp repo with
/// `RealGit` (see `tests::prune_worktree_if_clean_removes_clean_and_preserves_dirty`)
/// without needing to construct a full `RealSteps` (which requires a resolved
/// story + component config just to reach this branch). Force-removes `wt`'s git
/// worktree registration and its directory ONLY when it has no uncommitted work;
/// returns whether it was pruned, so a caller tracking a shared run dir across
/// several worktrees (the multi-component arm) can tell whether every one of
/// them is now gone. Behavior-identical to the inline checks this replaced.
fn prune_worktree_if_clean(git: &dyn crate::git::GitOps, root: &Path, wt: &Path) -> bool {
    if git.has_uncommitted_changes(wt) {
        return false; // uncommitted engine work lives only here — keep it
    }
    let _ = git.remove_worktree(root, wt);
    let _ = std::fs::remove_dir_all(wt);
    true
}

impl RunSteps for RealSteps {
    fn author(&self, story: &StoryLoop) -> RunOutcome {
        let parsed = match crate::stories::parse_story_file(Path::new(&story.file)) {
            Ok(p) => p,
            Err(e) => return RunOutcome::Errored(e),
        };
        let flow = match self.flow_for(story, &parsed) {
            Ok(f) => f,
            Err(e) => return RunOutcome::Errored(e),
        };
        // The owner's answer, when there is one, follows the story text, and a
        // feedback ticket's screenshots follow both.
        let parsed = story_for_run(parsed, story, story.author.as_deref().unwrap_or_default());
        // Prompt-facing flow: for a multi-component story the engine's CWD is the
        // shared run dir, so the contract must point at the first component's
        // worktree, not the unprefixed rel validation checks (Slice 2b Fix A).
        let comps = self.resolved_components(story);
        let prompt_flow = flow.as_ref().map(|f| crate::runtime::FlowDeliverable {
            rel: prompt_flow_rel(f, &comps),
            package: f.package.clone(),
        });
        let mut prompt = crate::runtime::build_story_prompt(&parsed, prompt_flow.as_ref());
        // A keep-alive restart already carries its own continuation.
        prompt.push_str(&self.author_resume_note(story, &comps));
        let (outcome, said) = self.edit_run_said(story, prompt, &[]);
        self.park_if_nothing_changed(story, outcome, &said)
    }

    fn review(&self, story: &StoryLoop, reviewer: &str) -> Result<Verdict, WorkerOutcome> {
        let parsed = match crate::stories::parse_story_file(Path::new(&story.file)) {
            Ok(p) => p,
            Err(e) => return Ok(Verdict::Fail(vec![format!("could not read story: {e}")])),
        };
        let parsed = story_for_run(parsed, story, reviewer);
        let comps = self.resolved_components(story);
        // The story branch was cut from its feature branch, so diff against that:
        // earlier stories already merged into the feature are not re-reviewed.
        // A legacy story with no feature was cut from HEAD.
        let (feature, branch) = review_refs(story);
        // Nothing to review (or no diff at all) fails review without asking a
        // reviewer, who could otherwise pass an empty change.
        let (diff, stacked) = match review_diff(&comps, &feature, &branch, &story.id, &story.stacked_on) {
            Ok(d) => d,
            Err(why) => return Ok(Verdict::Fail(vec![why])),
        };
        // The first component's root holds the brief and the scope record.
        let root = comps.first().map(|c| c.0.clone()).unwrap_or_default();
        // Review run folder: the ticket's worktree (read-only), so a file the
        // reviewer opens is the branch's version, not the base's.
        let run_dir = self.story_run_dir(story);
        let has_design = self.design_access.get(reviewer).copied().unwrap_or(false);
        let kept = crate::scope::load(Path::new(&root), &story.id).kept;
        let prompt = build_review_prompt(&parsed, &diff, self.qc_enabled, has_design, &kept, &self.read_decision_log(story), &stacked);
        // The reviewer gets the project brief too, so it judges against the
        // project's conventions (e.g. a fixed theme), not the story text alone.
        let full = crate::engine::compose_prompt(Path::new(&root), &prompt, true);
        // A run that did not complete is `Err`: recovery, never a FAIL verdict.
        self.read_only_run(story, reviewer, &run_dir, &full).map(|text| {
            let (verdict, notes) = parse_review(&text);
            if !notes.is_empty() {
                (self.emit_judge)(JudgeEvent::recovery(&story.id, &format!("review notes: {}", notes.join("; "))));
            }
            crate::scope::apply_kept(verdict, &kept)
        })
    }

    /// Resolve a fork by debate (spec §5.4): the Orchestrator (`judge_engine`)
    /// drafts, the Munazir critiques, the Orchestrator rules, `debate_rounds`
    /// times. Every call is a story-keyed read-only run (`story_read_only_run`),
    /// one at a time, so a hard Stop kills it and its cost lands on the story.
    /// An empty `judge_engine` (defensive: the planner always names the
    /// Orchestrator's engine) short-circuits to `CannotDecide` rather than
    /// fabricating an answer. A failed Orchestrator run is `Err(outcome)`
    /// (recovered like any worker run); a failed Munazir run only ends the
    /// debate. The story's persisted decision log goes into the prompts so
    /// successive questions stay consistent.
    fn resolve(
        &self,
        story: &StoryLoop,
        pending: &crate::decision::PendingDecision,
        judge_engine: &str,
    ) -> Result<crate::decision::JudgeDecision, WorkerOutcome> {
        if judge_engine.is_empty() {
            return Ok(crate::decision::JudgeDecision {
                answer: String::new(),
                basis: crate::decision::Basis::CannotDecide,
                rationale: "no judge engine available".into(),
                debate: Vec::new(),
            });
        }
        let parsed = match crate::stories::parse_story_file(Path::new(&story.file)) {
            Ok(p) => p,
            Err(e) => {
                return Ok(crate::decision::JudgeDecision {
                    answer: String::new(),
                    basis: crate::decision::Basis::CannotDecide,
                    rationale: format!("could not read story: {e}"),
                    debate: Vec::new(),
                })
            }
        };
        let parsed = story_with_owner_note(parsed, story.owner_note.as_deref());
        let comps = self.resolved_components(story);
        // The first component's root, for the brief `compose_prompt` reads.
        let root = comps.first().map(|c| c.0.clone()).unwrap_or_default();
        // Run folder: the ticket's worktree (read-only; the story and question
        // are in the prompt), so a file a run opens is the branch's version.
        let run_dir = self.story_run_dir(story);
        // Prior decisions on THIS story (not yet including the current one — that
        // is logged after resolving, in reap()'s Resolve arm).
        let decision_log = self.read_decision_log(story);
        // Munazir's runs are side runs: their health is reported under
        // Munazir's engine, never the judge's (`take_side_reports`).
        let run_as = |engine: &str, prompt: &str, side: bool| -> Result<String, WorkerOutcome> {
            let full = crate::engine::compose_prompt(Path::new(&root), prompt, false);
            let observe = |cwd: &str, full: &str, on_spawn: &mut dyn FnMut(crate::engine::KillHandle)| {
                observe_read_only(engine, cwd, full, &self.keepalive, &self.usage, &self.env_pass, on_spawn)
            };
            self.keyed_read_only_run(story, engine, &run_dir, &full, &observe, side)
        };
        let draft_prompt = crate::decision::build_judge_decision_prompt(&parsed, pending, &decision_log);
        // A failed draft run is `Err` and is recovered (Ruling R13); only a
        // completed run that could not decide is `CannotDecide`.
        let draft = crate::decision::parse_judge_decision(&run_as(judge_engine, &draft_prompt, false)?);
        let no_munazir = self.roles.munazir.is_empty();
        let mut d = Self::debate(
            &parsed,
            pending,
            &decision_log,
            draft,
            if no_munazir { 0 } else { self.debate_rounds },
            &|prompt| run_as(&self.roles.munazir, prompt, self.roles.munazir != judge_engine),
            &|prompt| run_as(judge_engine, prompt, false),
        )?;
        if no_munazir && self.debate_rounds > 0 {
            d.debate.push("Munazir: unavailable (none configured)".into());
        }
        Ok(d)
    }

    fn fix(&self, story: &StoryLoop) -> RunOutcome {
        let parsed = match crate::stories::parse_story_file(Path::new(&story.file)) {
            Ok(p) => p,
            Err(e) => return RunOutcome::Errored(e),
        };
        // The most recent reviewer issues live on the phase; the loop passes them
        // via the story's phase before calling fix.
        // Reviewer issues and QC findings are the same currency to a fix run.
        let issues = match &story.phase {
            Phase::Reviewed(Verdict::Fail(v)) => v.clone(),
            Phase::Verified(QcOutcome::Fail(v)) => v.clone(),
            _ => vec![],
        };
        // Same flow contract as author() (Slice 2b Fix B): a fix run can rework
        // navigation and invalidate/delete the flow with nothing restating the
        // requirement, so restate it here too, prefixed the same way for a
        // multi-component story.
        let flow = match self.flow_for(story, &parsed) {
            Ok(f) => f,
            Err(e) => return RunOutcome::Errored(e),
        };
        let parsed = story_for_run(parsed, story, story.author.as_deref().unwrap_or_default());
        let comps = self.resolved_components(story);
        let prompt_flow = flow.as_ref().map(|f| crate::runtime::FlowDeliverable {
            rel: prompt_flow_rel(f, &comps),
            package: f.package.clone(),
        });
        let scope_issues: Vec<String> = issues.iter().filter(|i| crate::scope::is_scope(i)).cloned().collect();
        self.edit_run(story, build_fix_prompt(&parsed, &issues, prompt_flow.as_ref()), &scope_issues)
    }

    fn qc(&self, story: &StoryLoop) -> QcOutcome {
        let comps = self.resolved_components(story);
        // Single-component QC only. A multi-component story lays its worktrees out
        // differently — `edit_run_multi`/`prune_story_worktrees` put them at
        // {project_root}/.mezkaa/wt/story-<id>/<base>, not the single-component
        // story_worktree path — and *which* component's app to build and
        // screenshot is an unresolved design question. So park such a story
        // explicitly (Unavailable spends no iteration) rather than compute a
        // build_root that edit_run_multi never created and burn fix loops on it.
        let [(root, _)] = comps.as_slice() else {
            return QcOutcome::Unavailable(if comps.is_empty() {
                "story declares no component".into()
            } else {
                "visual QC is not yet supported for multi-component stories".into()
            });
        };
        let component_root = std::path::PathBuf::from(root);
        let parsed = match crate::stories::parse_story_file(Path::new(&story.file)) {
            Ok(p) => p,
            Err(e) => return QcOutcome::Unavailable(format!("could not read story: {e}")),
        };
        let frame = match crate::qc_run::first_frame_name(&parsed) {
            Ok(f) => f,
            Err(e) => return QcOutcome::Unavailable(e.message().to_string()),
        };
        let build_root = story_worktree(&component_root, &story.id);
        let engine = story.author.as_deref().unwrap_or("claude");
        let graph_flow = crate::qc_run::resolve_graph_flow(&component_root, &build_root, &parsed, engine);
        let req = crate::qc_run::QcRequest {
            artifacts: crate::qc_run::artifacts_dir(&component_root, &story.id, story.iter),
            build_root,
            component_root,
            story_path: std::path::PathBuf::from(&story.file),
            frame,
            graph_flow,
        };
        let mut emit = |_ev: crate::qc::QcEvent| {};
        match crate::qc_run::run(&req, &mut emit) {
            Ok(run) if run.verdict.pass => QcOutcome::Pass,
            Ok(run) => QcOutcome::Fail(if run.verdict.findings.is_empty() {
                vec![format!("visual QC failed at {}% — {}", run.verdict.score, run.verdict.notes)]
            } else {
                run.verdict.findings.iter()
                    .map(|f| format!("[{}] {}: expected {}, saw {}", f.severity, f.area, f.expected, f.actual))
                    .collect()
            }),
            // Only BUILD errors are the engine's to fix; the other two park it.
            Err(crate::qc::QcError::Build(m)) => QcOutcome::Fail(vec![format!("QC build failure: {m}")]),
            Err(e) => QcOutcome::Unavailable(e.to_string()),
        }
    }

    /// A story with a feature lands by merging `agent/<id>` into its feature
    /// branch in every component; a legacy story only changes status. The
    /// story is marked `in_review` and its worktrees pruned only once it landed:
    /// on `Err` they stay for inspection and retry.
    fn finalize(&self, story: &StoryLoop, _flagged: bool) -> Result<(), String> {
        if !story.feature.is_empty() {
            self.merge_into_feature(story)?;
        }
        let _ = crate::stories::set_story_status(Path::new(&story.file), "in_review");
        self.prune_story_worktrees(story);
        Ok(())
    }

    /// Persist under the story's FIRST resolved component root, mirroring
    /// `read_decision_log`. No component resolved → no-op (never panics); all IO
    /// is best-effort so a write failure can never break the loop.
    fn log_decision(&self, story: &StoryLoop, question: &str, answer: &str, basis: &crate::decision::Basis, flagged: bool, debate: &[String]) {
        let Some((root, _)) = self.resolved_components(story).into_iter().next() else { return };
        let path = decisions_path(Path::new(&root), &story.id);
        let entry = crate::decision::format_decision_log_entry(question, answer, basis, flagged, debate);
        let _ = append_decision_entry(&path, &entry);
    }

    /// Saved under the story's FIRST resolved component root, the root
    /// `review` loads `kept` from and `edit_run` loads the record from, so the
    /// ruling is seen by both. No component resolved → no-op. A failed save
    /// never breaks the loop; it shows as a warning line on the story.
    fn record_scope(&self, story: &StoryLoop, finding: &str, why: &str, r: crate::scope::ScopeRuling) {
        let Some((root, _)) = self.resolved_components(story).into_iter().next() else { return };
        let root = Path::new(&root);
        let mut rec = crate::scope::load(root, &story.id);
        match r {
            crate::scope::ScopeRuling::Keep => rec.kept.push(crate::scope::ScopeKept {
                finding: finding.to_string(),
                justification: why.to_string(),
            }),
            crate::scope::ScopeRuling::Remove => rec.removed.push(finding.to_string()),
        }
        if let Err(e) = crate::scope::save(root, &story.id, &rec) {
            (self.emit_judge)(JudgeEvent::recovery(&story.id, &format!("warning: {e}")));
        }
    }

    /// A read-only consult run on `engine`, in the story's run folder
    /// (`story_run_dir`: its worktree, else its first component's root).
    /// `Err` is how the run failed; `Ok(Err(..))` an answer (or a story
    /// that cannot be read) that does not validate: the story parks on it.
    fn consult(
        &self,
        story: &StoryLoop,
        blocker: &Blocker,
        engine: &str,
    ) -> Result<Result<Intervention, Vec<String>>, WorkerOutcome> {
        let parsed = match crate::stories::parse_story_file(Path::new(&story.file)) {
            Ok(p) => p,
            Err(e) => return Ok(Err(vec![format!("could not read the story: {e}")])),
        };
        if self.resolved_components(story).is_empty() {
            return Ok(Err(vec!["the story has no component to consult in".into()]));
        }
        // Run folder: the ticket's worktree, so a file the run opens is the
        // branch's version; the decision log still comes from the root.
        let run_dir = self.story_run_dir(story);
        let parsed = story_with_owner_note(parsed, story.owner_note.as_deref());
        let prompt = crate::intervention::build_consult_prompt(
            &parsed, blocker, &tried_list(story), &self.read_decision_log(story),
            crate::intervention::CONSULT_RULES,
        );
        let text = self.story_read_only_run(story, engine, &run_dir, &prompt, &|cwd, full, on_spawn| {
            observe_read_only(engine, cwd, full, &self.keepalive, &self.usage, &self.env_pass, on_spawn)
        })?;
        let home = std::env::var("HOME").map(std::path::PathBuf::from).unwrap_or_default();
        Ok(consult_from_text(&text, blocker, &home, &std::env::temp_dir()))
    }

    /// A real liveness probe (`engine::probe_engine_with`, up to
    /// `PROBE_TIMEOUT`), inheriting the session's `[env] pass` like its workers.
    fn recheck_engine(&self, engine: &str) -> bool {
        crate::engine::probe_engine_with(engine, &self.env_pass).status == "ok"
    }

    fn take_run_usd(&self, story: &StoryLoop) -> f64 {
        self.run_usd.lock().ok().and_then(|mut m| m.remove(&story.id)).unwrap_or(0.0)
    }

    fn take_run_health(&self, story: &StoryLoop) -> RunHealth {
        self.run_health.lock().ok().and_then(|mut m| m.remove(&story.id)).unwrap_or_default()
    }

    fn take_side_reports(&self, story: &StoryLoop) -> Vec<EngineReport> {
        self.side_reports.lock().ok().and_then(|mut m| m.remove(&story.id)).unwrap_or_default()
    }

    /// The policy `observe_edit_run` gives `story`'s next author/fix run:
    /// one component runs in its story worktree with that root, several in
    /// the shared run dir with every root (`edit_run_single`,
    /// `edit_run_multi`), with the story's grants. Home and temp as
    /// `settle_observed` reads them. `None` for a story with no component.
    fn edit_reach(&self, story: &StoryLoop) -> Option<EditReach> {
        edit_reach_for(&story.id, &story.components, &self.component_paths, &story.grants, &self.sandbox)
    }
}

/// The roots an edit run denies by path: its own component `roots`, then
/// every other component of the project. `for_run`'s write roots come from
/// the run's dir and `[sandbox]` only, so widening the denied roots adds
/// denies and never a writable path.
fn edit_deny_roots(roots: &[PathBuf], component_paths: &[String]) -> Vec<PathBuf> {
    let mut deny_roots: Vec<PathBuf> = roots.to_vec();
    for c in component_paths {
        let c = PathBuf::from(c);
        if !deny_roots.contains(&c) {
            deny_roots.push(c);
        }
    }
    deny_roots
}

/// Where the edit runs of story `id` (its `components`, its `grants`) may
/// write and what they may not, as `RealSteps::edit_policy` builds their
/// policy (its MCP rules aside, which reach no path), with the `home` and
/// `tmp` the Orchestrator's allowance check reads. `None` with no component.
/// `RealSteps::edit_reach` is this; an answer's "Allow once" is checked
/// against it again when the answer is given (`answer_run::accept_step`).
pub(crate) fn edit_reach_for(
    id: &str,
    components: &[String],
    component_paths: &[String],
    grants: &[PathBuf],
    sandbox: &crate::config::SandboxSettings,
) -> Option<EditReach> {
    let roots: Vec<PathBuf> = components
        .iter()
        .filter(|c| !c.trim().is_empty())
        .map(|c| PathBuf::from(resolve_component_root(c, component_paths)))
        .collect();
    let cwd = match roots.as_slice() {
        [] => return None,
        [root] => story_worktree(root, id),
        [first, ..] => PathBuf::from(shared_run_dir(&first.to_string_lossy(), id)),
    };
    let policy = crate::sandbox::WorkerPolicy::for_run(&cwd, &edit_deny_roots(&roots, component_paths), sandbox)
        .with_grants(grants);
    Some(EditReach {
        writable: policy.write_paths(),
        denied: policy.deny_paths(),
        home: std::env::var("HOME").map(PathBuf::from).unwrap_or_default(),
        tmp: std::env::temp_dir(),
    })
}

/// A multi-component story's shared run dir, `<workspace>/.mezkaa/wt/story-<id>`,
/// where the workspace is the parent of its first component's root
/// (`first_root`): `edit_run_multi` runs the engine there.
fn shared_run_dir(first_root: &str, story_id: &str) -> String {
    let project_root = Path::new(first_root)
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| first_root.to_string());
    format!("{project_root}/.mezkaa/wt/story-{}", crate::runtime::sanitize_branch(story_id))
}

/// Unified diff of `branch` since its merge-base with `base`, for the reviewer.
/// Runs through `git::run_git`, so no repo hook can fire. Never truncated here:
/// `fit_review_diff` decides what fits the prompt, file by file.
fn diff_for_branch(root: &Path, base: &str, branch: &str) -> Result<String, String> {
    crate::git::run_git(root, &["diff".into(), "--merge-base".into(), base.into(), branch.into()])
        .map_err(|e| format!("could not diff {branch} against {base}: {e}"))
}

/// A story branch's diff for review in `root`, and the dependency branches
/// left out of it: from [`stacked_before`]'s tree when the branch merged a
/// stacked dependency, else (and whenever that fails) `diff_for_branch`.
fn story_diff(root: &Path, base: &str, branch: &str, stacked_on: &[String]) -> Result<(String, Vec<String>), String> {
    if let Some(b) = stacked_before(root, base, branch, stacked_on) {
        let argv = ["diff", "--no-ext-diff", "--no-textconv", &b.tree, branch];
        if let Ok(d) = crate::git::run_git(root, &argv.iter().map(|a| a.to_string()).collect::<Vec<_>>()) {
            return Ok((d, b.merged));
        }
    }
    Ok((diff_for_branch(root, base, branch)?, Vec::new()))
}

/// Prompt budget for the diff a reviewer sees, in bytes (~50k tokens).
const REVIEW_DIFF_BUDGET: usize = 200_000;

/// Fit a diff into `budget` bytes WITHOUT cutting any file's diff in half: whole
/// per-file sections are kept in order while they fit, and every file left out
/// is named in a trailing section telling the reviewer the change is incomplete
/// and how to read the rest. A reviewer shown a silently cut diff fails work it
/// never saw, which sends the story round the fix loop until it parks.
fn fit_review_diff(diff: &str, budget: usize, worktree: Option<&Path>) -> String {
    if diff.len() <= budget {
        return diff.to_string();
    }
    // Split at each file header; a header always starts a line.
    let mut starts: Vec<usize> = diff
        .match_indices("diff --git ")
        .map(|(i, _)| i)
        .filter(|&i| i == 0 || diff.as_bytes()[i - 1] == b'\n')
        .collect();
    if starts.first() != Some(&0) {
        starts.insert(0, 0);
    }
    let mut kept = String::new();
    let mut omitted: Vec<String> = Vec::new();
    for (n, &start) in starts.iter().enumerate() {
        let end = starts.get(n + 1).copied().unwrap_or(diff.len());
        let section = &diff[start..end];
        if kept.len() + section.len() <= budget {
            kept.push_str(section);
        } else {
            let header = section.lines().next().unwrap_or("");
            let path = header.rsplit_once(" b/").map(|(_, p)| p).unwrap_or(header);
            omitted.push(path.to_string());
        }
    }
    if !omitted.is_empty() {
        kept.push_str(&format!(
            "\n### NOT SHOWN: {} more changed file(s) did not fit in this prompt\n",
            omitted.len()
        ));
        for p in &omitted {
            kept.push_str(&format!("- {p}\n"));
        }
        match worktree {
            Some(wt) => kept.push_str(&format!(
                "These files ARE part of the change. Do not fail the review over something \
you could not see; to read one, open it under `{}` (the story's worktree, which holds the \
changed files) with your Read tool.\n",
                wt.display()
            )),
            None => kept.push_str(
                "These files ARE part of the change, but their content is not available to you. \
Judge only what is shown, and do not fail the review over these files.\n",
            ),
        }
    }
    kept
}

/// The park reason of a feedback round that changed nothing: "No change was
/// made." and the worker's final message `said`, on one line and cut to
/// `SAID_MAX` characters at a word's end with `…` (`feedback::cut_at_word`),
/// as the reason's `Why:` part; that sentence alone
/// when it said nothing. The words are the notice's and the card's only: a
/// PR description lists a park by its head (`timeline::park_head`), which
/// stops before `. Why: `, so none of the worker's words reach GitHub.
pub(crate) fn no_change_reason(said: &str) -> String {
    let spaced: String = said.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let words = crate::feedback::cut_at_word(&spaced.split_whitespace().collect::<Vec<_>>().join(" "), SAID_MAX);
    if words.is_empty() {
        "No change was made.".to_string()
    } else {
        format!("No change was made. Why: {words}")
    }
}

/// How many characters of the worker's words a no-change park quotes.
const SAID_MAX: usize = 300;

/// How `review_diff` begins its answer for a story branch with no commit
/// beyond its feature branch.
const NO_CHANGES: &str = "no changes to review";

/// The refs a review diffs: the story's feature branch (`HEAD` for a legacy
/// story with no feature), and its story branch `agent/<id>`.
fn review_refs(story: &StoryLoop) -> (String, String) {
    let branch = format!("agent/{}", crate::runtime::sanitize_branch(&story.id));
    let feature = if story.feature.is_empty() {
        "HEAD".to_string()
    } else {
        crate::features::feature_branch(&story.feature)
    };
    (feature, branch)
}

/// The story's worktree under `root` when it exists as a folder, else `None`.
fn review_worktree(root: &Path, story_id: &str) -> Option<std::path::PathBuf> {
    let wt = story_worktree(root, story_id);
    wt.is_dir().then_some(wt)
}

/// The diff a reviewer sees: `branch` against `feature` (its merge base, or
/// the feature merged with a stacked dependency the branch carries:
/// [`story_diff`]), unioned across every repo the story targets (single-repo:
/// a 1-element union is just the one diff), with the dependency branches left
/// out of it. `Err` when git can't produce a diff, or when no repo has any
/// change to review.
fn review_diff(comps: &[(String, String)], feature: &str, branch: &str, story_id: &str, stacked_on: &[String]) -> Result<(String, Vec<String>), String> {
    let mut merged: Vec<String> = Vec::new();
    let mut one = |root: &str| -> Result<String, String> {
        let (d, m) = story_diff(Path::new(root), feature, branch, stacked_on)?;
        for b in m {
            if !merged.contains(&b) {
                merged.push(b);
            }
        }
        Ok(d)
    };
    let diffs = if comps.len() <= 1 {
        let root = comps.first().map(|c| c.0.clone()).unwrap_or_default();
        vec![(String::new(), one(&root)?)]
    } else {
        comps
            .iter()
            .map(|(root, base)| Ok((format!("# {base}\n"), one(root)?)))
            .collect::<Result<Vec<_>, String>>()?
    };
    if diffs.iter().all(|(_, d)| d.trim().is_empty()) {
        return Err(format!("{NO_CHANGES}: the story branch has no commits beyond {feature}"));
    }
    let budget = REVIEW_DIFF_BUDGET / diffs.len();
    let roots: Vec<String> = if comps.is_empty() { vec![String::new()] } else { comps.iter().map(|c| c.0.clone()).collect() };
    Ok((diffs
        .into_iter()
        .zip(roots)
        .map(|((head, d), root)| {
            let wt = review_worktree(Path::new(&root), story_id);
            format!("{head}{}", fit_review_diff(&d, budget, wt.as_deref()))
        })
        .collect::<Vec<_>>()
        .join("\n\n"), merged))
}

/// Saturating decrement of one engine's in-flight slot count. A lost/duplicate
/// completion can never underflow the counter (it floors at 0).
fn dec_engine(inflight_by_engine: &mut HashMap<String, usize>, engine: &str) {
    if let Some(c) = inflight_by_engine.get_mut(engine) {
        *c = c.saturating_sub(1);
    }
}

/// Stats for a run whose worker panicked: the time it took, and its recorded
/// cost, taken so the entry cannot leak into the story's next run.
fn panic_stats(steps: &dyn RunSteps, snapshot: &StoryLoop, started: std::time::Instant) -> RunStats {
    RunStats { secs: started.elapsed().as_secs(), usd: steps.take_run_usd(snapshot) }
}

/// Spawn a worker thread running one author (or resolve-continuation author) run
/// on `snapshot`, sending a `Completion::Author` back over `tx`. The body is
/// `catch_unwind`-wrapped: a panicked run sends an `Errored` outcome so `reap`
/// still settles (parks) the story instead of stranding it in `Authoring`.
fn spawn_author_run(
    steps: &Arc<dyn RunSteps>,
    tx: &std::sync::mpsc::Sender<Completion>,
    snapshot: StoryLoop,
    engine: String,
) {
    let steps = Arc::clone(steps);
    let tx = tx.clone();
    let story = snapshot.id.clone();
    let story_fallback = story.clone();
    let engine_fallback = engine.clone();
    std::thread::spawn(move || {
        let started = std::time::Instant::now();
        let comp = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let outcome = steps.author(&snapshot);
            let stats = RunStats { secs: started.elapsed().as_secs(), usd: steps.take_run_usd(&snapshot) };
            let signals_rate_limit = steps.take_run_health(&snapshot).rate_limit;
            Completion::Author { story, engine, outcome, stats, signals_rate_limit }
        }))
        .unwrap_or_else(|_| Completion::Author {
            story: story_fallback,
            engine: engine_fallback,
            outcome: RunOutcome::Errored("run panicked".into()),
            stats: panic_stats(&*steps, &snapshot, started),
            signals_rate_limit: None,
        });
        let _ = tx.send(comp);
    });
}

/// Spawn a worker thread running one reviewer run. A panicked reviewer counts
/// as a crashed review run (never a FAIL verdict), so it goes through recovery
/// rather than being silently lost or burning a fix round.
fn spawn_review_run(
    steps: &Arc<dyn RunSteps>,
    tx: &std::sync::mpsc::Sender<Completion>,
    snapshot: StoryLoop,
    reviewer: String,
) {
    let steps = Arc::clone(steps);
    let tx = tx.clone();
    let story = snapshot.id.clone();
    let story_fallback = story.clone();
    let engine_fallback = reviewer.clone();
    std::thread::spawn(move || {
        let started = std::time::Instant::now();
        let comp = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let result = steps.review(&snapshot, &reviewer);
            let stats = RunStats { secs: started.elapsed().as_secs(), usd: steps.take_run_usd(&snapshot) };
            let signals_rate_limit = steps.take_run_health(&snapshot).rate_limit;
            Completion::Review { story, engine: reviewer, result, stats, signals_rate_limit }
        }))
        .unwrap_or_else(|_| Completion::Review {
            story: story_fallback,
            engine: engine_fallback,
            result: Err(WorkerOutcome::Crashed { detail: "reviewer panicked".into() }),
            stats: panic_stats(&*steps, &snapshot, started),
            signals_rate_limit: None,
        });
        let _ = tx.send(comp);
    });
}

/// Spawn a worker thread running one fix run. A panicked fixer sends an
/// `Errored` outcome (same handling as a panicked author).
fn spawn_fix_run(
    steps: &Arc<dyn RunSteps>,
    tx: &std::sync::mpsc::Sender<Completion>,
    snapshot: StoryLoop,
    engine: String,
) {
    let steps = Arc::clone(steps);
    let tx = tx.clone();
    let story = snapshot.id.clone();
    let story_fallback = story.clone();
    let engine_fallback = engine.clone();
    std::thread::spawn(move || {
        let started = std::time::Instant::now();
        let comp = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let outcome = steps.fix(&snapshot);
            let stats = RunStats { secs: started.elapsed().as_secs(), usd: steps.take_run_usd(&snapshot) };
            let signals_rate_limit = steps.take_run_health(&snapshot).rate_limit;
            Completion::Fix { story, engine, outcome, stats, signals_rate_limit }
        }))
        .unwrap_or_else(|_| Completion::Fix {
            story: story_fallback,
            engine: engine_fallback,
            outcome: RunOutcome::Errored("run panicked".into()),
            stats: panic_stats(&*steps, &snapshot, started),
            signals_rate_limit: None,
        });
        let _ = tx.send(comp);
    });
}

/// Spawn a worker thread running one QC run. A panicked QC sends
/// `Unavailable` so the story parks (flagged) without burning an iteration.
fn spawn_qc_run(
    steps: &Arc<dyn RunSteps>,
    tx: &std::sync::mpsc::Sender<Completion>,
    snapshot: StoryLoop,
) {
    let steps = Arc::clone(steps);
    let tx = tx.clone();
    let story = snapshot.id.clone();
    let story_fallback = story.clone();
    std::thread::spawn(move || {
        let comp = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let outcome = steps.qc(&snapshot);
            Completion::Qc { story, outcome }
        }))
        .unwrap_or_else(|_| Completion::Qc {
            story: story_fallback,
            outcome: QcOutcome::Unavailable("qc panicked".into()),
        });
        let _ = tx.send(comp);
    });
}

/// Spawn a worker thread running one resolve run (the debate). It calls
/// `resolve` on the snapshot and packages the ruling plus the original
/// `pending` into a `ResolveResult`. A panic counts as a crashed Judge run, so
/// it goes through recovery like any other failed run.
fn spawn_resolve_run(
    steps: &Arc<dyn RunSteps>,
    tx: &std::sync::mpsc::Sender<Completion>,
    snapshot: StoryLoop,
    judge: String,
    pending: crate::decision::PendingDecision,
) {
    let steps = Arc::clone(steps);
    let tx = tx.clone();
    let story = snapshot.id.clone();
    let story_fallback = story.clone();
    let engine_fallback = judge.clone();
    let pending_fallback = pending.clone();
    std::thread::spawn(move || {
        let started = std::time::Instant::now();
        let comp = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let decision = steps.resolve(&snapshot, &pending, &judge);
            let stats = RunStats { secs: started.elapsed().as_secs(), usd: steps.take_run_usd(&snapshot) };
            let signals_rate_limit = steps.take_run_health(&snapshot).rate_limit;
            let side_reports = steps.take_side_reports(&snapshot);
            Completion::Resolve {
                story,
                engine: judge,
                result: ResolveResult { decision, pending },
                stats,
                signals_rate_limit,
                side_reports,
            }
        }))
        .unwrap_or_else(|_| Completion::Resolve {
            story: story_fallback,
            engine: engine_fallback,
            result: ResolveResult {
                decision: Err(WorkerOutcome::Crashed { detail: "resolve run panicked".into() }),
                pending: pending_fallback,
            },
            stats: panic_stats(&*steps, &snapshot, started),
            signals_rate_limit: None,
            side_reports: steps.take_side_reports(&snapshot),
        });
        let _ = tx.send(comp);
    });
}

/// Spawn a worker thread running one consult of the Orchestrator `engine`
/// about `blocker`. A panic counts as a crashed consult run, so it goes
/// through recovery like any other failed run.
fn spawn_consult_run(
    steps: &Arc<dyn RunSteps>,
    tx: &std::sync::mpsc::Sender<Completion>,
    snapshot: StoryLoop,
    engine: String,
    blocker: Blocker,
) {
    let steps = Arc::clone(steps);
    let tx = tx.clone();
    let story = snapshot.id.clone();
    let story_fallback = story.clone();
    let engine_fallback = engine.clone();
    std::thread::spawn(move || {
        let started = std::time::Instant::now();
        let comp = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let result = steps.consult(&snapshot, &blocker, &engine);
            let stats = RunStats { secs: started.elapsed().as_secs(), usd: steps.take_run_usd(&snapshot) };
            let signals_rate_limit = steps.take_run_health(&snapshot).rate_limit;
            Completion::Consult { story, engine, result, stats, signals_rate_limit }
        }))
        .unwrap_or_else(|_| Completion::Consult {
            story: story_fallback,
            engine: engine_fallback,
            result: Err(WorkerOutcome::Crashed { detail: "consult run panicked".into() }),
            stats: panic_stats(&*steps, &snapshot, started),
            signals_rate_limit: None,
        });
        let _ = tx.send(comp);
    });
}

/// One dispatch pass of the concurrent executor. Locks the board, snapshots it,
/// asks the planner what to do, then for each action either applies a terminal
/// transition inline under the lock (`Halt`/`Finalize`/`Park` — fast, non-engine
/// steps, exactly as `advance` does) or flips the story to its in-flight phase,
/// bumps the matching slot counter, and spawns a worker thread that runs the
/// engine step and sends a `Completion` back over `tx`. The board is mutated
/// only under its `Mutex`; worker threads read a `StoryLoop` snapshot and never
/// touch the board — reconciliation happens later in `reap`.
///
/// Returns `SessionMode::Stopped` if a `Halt` fired this tick, else
/// `SessionMode::Running`. Honors the `stop()` guard exactly as `advance` does:
/// on stop it starts no new slot-consuming work (terminal actions, which the
/// planner emits first, have already been applied).
#[allow(clippy::too_many_arguments)]
pub fn tick(
    board: &Arc<Mutex<Vec<StoryLoop>>>,
    engines: &[String],
    caps: &Caps,
    steps: &Arc<dyn RunSteps>,
    inflight_by_engine: &mut HashMap<String, usize>,
    qc_inflight: &mut usize,
    tx: &std::sync::mpsc::Sender<Completion>,
    emit: &mut dyn FnMut(JudgeEvent),
    stop: &dyn Fn() -> bool,
) -> SessionMode {
    // Snapshot the board under the lock, then plan on the clone with the lock
    // released — the planner is pure and must not hold the board while running.
    let snapshot = {
        let guard = board.lock().unwrap();
        guard.clone()
    };
    let actions = plan(&snapshot, engines, caps, inflight_by_engine, *qc_inflight);
    let run = ParkCtx { engines, caps, steps: &**steps };

    for action in actions {
        // A stop requested mid-batch blocks only NEW work (`Dispatch`). The
        // review/QC/fix/resolve continuations MUST still run: a soft stop sets
        // `caps.halting`, which is designed to DRAIN in-flight stories to a
        // terminal phase while starting nothing new (`plan` already suppresses
        // new `Dispatch` under `caps.halting`). Gating the continuations here
        // would strand an authored story mid-pipeline and hot-spin the session
        // loop in "halting" forever. This `Dispatch` gate is belt-and-suspenders
        // to `caps.halting`; keep it as the intra-tick new-work guard.
        if stop() {
            if let Action::Dispatch { .. } = action {
                break;
            }
        }
        match action {
            Action::Halt { reason } => {
                let mut ev = JudgeEvent::kind("halt");
                ev.reason = Some(
                    match reason {
                        HaltReason::WallClock => "wall_clock",
                        HaltReason::Drained => "drained",
                        HaltReason::Stopped => "stopped",
                        HaltReason::MachineNotReady => "machine_not_ready",
                    }
                    .into(),
                );
                emit(ev);
                return SessionMode::Stopped;
            }
            Action::Finalize { story, flagged } => {
                // Set the settled phase + take the snapshot under the lock, DROP the
                // lock, THEN run finalize — it can create a PR (slow) and must never
                // hold the board `Mutex` the UI snapshot reader shares.
                let snap = {
                    let mut guard = board.lock().unwrap();
                    find_mut(&mut guard, &story).map(|l| {
                        l.phase = Phase::InReview;
                        l.clone()
                    })
                };
                if let Some(snap) = snap {
                    match steps.finalize(&snap, flagged) {
                        Ok(()) => {
                            // Only now has the ticket reached review: an answer
                            // in force ends here (a failed finalize keeps it for
                            // its repair round; a park clears it in `park_story`).
                            {
                                let mut guard = board.lock().unwrap();
                                if let Some(l) = find_mut(&mut guard, &story).filter(|l| l.phase == Phase::InReview) {
                                    clear_answer(l, emit);
                                }
                            }
                            let mut ev = JudgeEvent::kind("finalize");
                            ev.story = Some(story);
                            ev.reason = flagged.then(|| "cap_reached".into());
                            emit(ev);
                        }
                        // Could not land (a merge conflict into the feature
                        // branch): the interim InReview gives way to waiting for
                        // the Orchestrator's repair round (spec §5.3), or to
                        // Parked once that error's round is spent, so dependents
                        // stay blocked either way. A non-merge error that comes
                        // back after its round has the same signature and parks.
                        Err(reason) => {
                            let b = new_blocker(BlockerKind::MergeConflict, Step::Fix, reason.clone());
                            let mut guard = board.lock().unwrap();
                            match find_mut(&mut guard, &story).filter(|l| may_consult(l, &b, caps)) {
                                Some(l) => {
                                    let first = reason.lines().next().unwrap_or("");
                                    let line = format!("finalize: {first} → consult the Orchestrator");
                                    l.attempts.push(format!("{} {line}", crate::outcome::local_hhmm(caps.now)));
                                    l.phase = Phase::AwaitingOrchestrator(b);
                                    emit(JudgeEvent::recovery(&story, &line));
                                }
                                None => park_story(&mut guard, &story, reason, ParkOn::Blocker(&b), &run, emit),
                            }
                        }
                    }
                }
            }
            Action::Park { story, reason, blocked } => {
                // Read the pending question + snapshot under the lock, DROP it, THEN
                // log_decision with no board lock held; re-acquire only to set Parked.
                let logged = {
                    let guard = board.lock().unwrap();
                    guard.iter().find(|l| l.id == story).and_then(|l| match &l.phase {
                        Phase::AwaitingDecision(p) => Some((l.clone(), p.question.clone())),
                        _ => None,
                    })
                };
                if let Some((snap, q)) = logged {
                    // "decision cap reached", or "Orchestrator unavailable: …".
                    steps.log_decision(
                        &snap,
                        &q,
                        &format!("(parked — {reason})"),
                        &crate::decision::Basis::CannotDecide,
                        true,
                        &[],
                    );
                }
                let mut guard = board.lock().unwrap();
                // Task 20: a story whose blocker came from a completed run is
                // not parked because the Orchestrator is down: it goes on to
                // review as the completed run would have.
                // A story's own limit (time, iterations, spend) parks it: the
                // work stays on its branch and the next plan would park it anyway.
                let unavailable = reason.starts_with(ORCH_UNAVAILABLE);
                match find_mut(&mut guard, &story).and_then(|l| completed_blocker(l).filter(|_| unavailable).map(|b| (l, b))) {
                    Some((l, b)) => {
                        let first = reason.split(". Attempts: ").next().unwrap_or(&reason);
                        let first: String = first.chars().take(120).collect();
                        review_completed_because(l, &b, &format!("not parked ({first})"), caps.now, emit);
                    }
                    None => {
                        // Parked because the Orchestrator is down: on the
                        // blocker it would have been asked about, if any.
                        let pending = guard.iter().find(|l| l.id == story).filter(|_| unavailable).and_then(pending_blocker);
                        let on = match (&pending, blocked) {
                            (_, true) => ParkOn::Blocked,
                            (Some(b), false) => ParkOn::Blocker(b),
                            (None, false) => ParkOn::Other,
                        };
                        park_story(&mut guard, &story, reason, on, &run, emit);
                    }
                }
            }
            Action::Dispatch { story, author } => {
                let snap = {
                    let mut guard = board.lock().unwrap();
                    match find_mut(&mut guard, &story) {
                        Some(l) => {
                            l.author = Some(author.clone());
                            l.phase = Phase::Authoring;
                            Some(l.clone())
                        }
                        None => None,
                    }
                };
                if let Some(snap) = snap {
                    let mut ev = JudgeEvent::kind("dispatch");
                    ev.story = Some(story);
                    ev.engine = Some(author.clone());
                    ev.role = Some("author".into());
                    emit(ev);
                    *inflight_by_engine.entry(author.clone()).or_insert(0) += 1;
                    spawn_author_run(steps, tx, snap, author);
                }
            }
            Action::Review { story, reviewer } => {
                let snap = {
                    let mut guard = board.lock().unwrap();
                    match find_mut(&mut guard, &story) {
                        Some(l) => {
                            l.phase = Phase::Reviewing;
                            Some(l.clone())
                        }
                        None => None,
                    }
                };
                if let Some(snap) = snap {
                    let mut ev = JudgeEvent::kind("review");
                    ev.story = Some(story);
                    ev.engine = Some(reviewer.clone());
                    ev.role = Some("reviewer".into());
                    emit(ev);
                    *inflight_by_engine.entry(reviewer.clone()).or_insert(0) += 1;
                    spawn_review_run(steps, tx, snap, reviewer);
                }
            }
            Action::Fix { story, author } => {
                // Snapshot while phase is still Reviewed(Fail(issues)) so the
                // fixer can read the issues; bump iter first; then mark Fixing so
                // the next plan counts it as in-flight (mirrors advance). A fix
                // restarted from `Waiting` is the same fix round: iter stays, and
                // its snapshot carries the round's issues again. The engine that
                // runs the fix becomes the story's engine (it may be a switch).
                let snap = {
                    let mut guard = board.lock().unwrap();
                    match find_mut(&mut guard, &story) {
                        Some(l) => {
                            let restart = matches!(l.phase, Phase::Waiting { step: Step::Fix, .. });
                            if !restart {
                                l.fix_issues = match &l.phase {
                                    Phase::Reviewed(Verdict::Fail(v)) | Phase::Verified(QcOutcome::Fail(v)) => v.clone(),
                                    _ => vec![],
                                };
                                l.iter += 1;
                            }
                            l.author = Some(author.clone());
                            let mut snap = l.clone();
                            if restart {
                                snap.phase = Phase::Reviewed(Verdict::Fail(l.fix_issues.clone()));
                            }
                            l.phase = Phase::Fixing;
                            Some(snap)
                        }
                        None => None,
                    }
                };
                if let Some(snap) = snap {
                    let mut ev = JudgeEvent::kind("fix");
                    ev.story = Some(story);
                    ev.engine = Some(author.clone());
                    ev.iter = Some(snap.iter);
                    emit(ev);
                    *inflight_by_engine.entry(author.clone()).or_insert(0) += 1;
                    spawn_fix_run(steps, tx, snap, author);
                }
            }
            Action::Qc { story } => {
                let snap = {
                    let mut guard = board.lock().unwrap();
                    match find_mut(&mut guard, &story) {
                        Some(l) => {
                            l.phase = Phase::Verifying;
                            Some(l.clone())
                        }
                        None => None,
                    }
                };
                if let Some(snap) = snap {
                    let mut ev = JudgeEvent::kind("qc");
                    ev.story = Some(story);
                    ev.role = Some("qc".into());
                    emit(ev);
                    *qc_inflight += 1;
                    spawn_qc_run(steps, tx, snap);
                }
            }
            Action::Consult { story, engine } => {
                // Capture the blocker and flip to the in-flight `Consulting`
                // under the lock; bail if the story moved on since `plan()`
                // snapshotted it. A stuck review becomes its `ChecksStuck`
                // blocker here, and its issues become the repair round's.
                let mut missing_blocker = false;
                let captured = {
                    let mut guard = board.lock().unwrap();
                    match find_mut(&mut guard, &story) {
                        Some(l) => {
                            missing_blocker = matches!(l.phase, Phase::Waiting { step: Step::Consult, .. })
                                && l.consult_pending.is_none();
                            let (b, issues) = match &l.phase {
                                Phase::AwaitingOrchestrator(b) => (Some(b.clone()), None),
                                Phase::Waiting { step: Step::Consult, .. } => (l.consult_pending.clone(), None),
                                Phase::Reviewed(Verdict::Fail(v)) => (Some(checks_stuck_blocker(v)), Some(v.clone())),
                                _ => (None, None),
                            };
                            b.map(|b| {
                                if let Some(v) = issues {
                                    l.fix_issues = v;
                                }
                                l.consult_pending = Some(b.clone());
                                l.phase = Phase::Consulting;
                                (l.clone(), b)
                            })
                        }
                        None => None,
                    }
                };
                if missing_blocker {
                    // Nothing to ask about: re-emitting `Consult` every tick
                    // would spin, so park this story.
                    let reason = "consulted the Orchestrator without a blocker".to_string();
                    let mut guard = board.lock().unwrap();
                    park_story(&mut guard, &story, reason, ParkOn::Other, &run, emit);
                } else if let Some((snap, b)) = captured {
                    let mut ev = JudgeEvent::kind("consult");
                    ev.story = Some(story);
                    ev.engine = Some(engine.clone());
                    ev.role = Some("orchestrator".into());
                    ev.reason = Some(blocker_label(&b));
                    emit(ev);
                    *inflight_by_engine.entry(engine.clone()).or_insert(0) += 1;
                    spawn_consult_run(steps, tx, snap, engine, b);
                }
            }
            Action::Resolve { story, judge } => {
                // Capture the pending decision out of the phase and flip to the
                // transient Resolving phase, all under the lock. Bail if the
                // story moved on since plan() snapshotted (never act on a stale
                // or missing story).
                // A Judge run restarted from `Waiting { Resolve }` answers the
                // question kept in `judge_pending`.
                let captured = {
                    let mut guard = board.lock().unwrap();
                    match find_mut(&mut guard, &story) {
                        Some(l) => {
                            let pending = match &l.phase {
                                Phase::AwaitingDecision(p) => Some(p.clone()),
                                Phase::Waiting { step: Step::Resolve, .. } => l.judge_pending.clone(),
                                _ => None,
                            };
                            pending.map(|pending| {
                                l.phase = Phase::Resolving;
                                (l.clone(), pending)
                            })
                        }
                        None => None,
                    }
                };
                if let Some((snap, pending)) = captured {
                    let mut ev = JudgeEvent::kind("needs_decision");
                    ev.story = Some(story);
                    ev.question = event_text(&pending.question);
                    emit(ev);
                    *inflight_by_engine.entry(judge.clone()).or_insert(0) += 1;
                    spawn_resolve_run(steps, tx, snap, judge, pending);
                }
            }
        }
    }
    SessionMode::Running
}

/// Apply one `Completion` back onto the live board. Decrements the run's slot
/// counter first (saturating), then reconciles: if the story is gone or no
/// longer in the in-flight phase this completion kind expects (a Force-stop or
/// another action moved it), the result is dropped — the slot is still freed, so
/// a cancelled/moved story never strands a slot. Otherwise it settles the phase
/// and emits the outcome event, mirroring `advance`'s arms exactly.
///
/// A `Resolve` that the mode policy resolves to `Proceed` sets the story's
/// `continuation` and leaves it `Waiting { Author, until: now }`; the planner
/// then re-dispatches it on a worker thread like any due step. A `Proceed` on
/// a scope decision (`pending.scope_finding`) is a keep/remove ruling
/// instead: it is recorded (`RunSteps::record_scope`) and the story re-reviews
/// (keep) or gets a fix round that must remove the change (remove), with no
/// continuation. `reap` never runs an engine itself: it runs on the session
/// thread.
///
/// A failed author, fix, review or Judge run goes through `keepalive::recover`,
/// judged against `view` (which engines could take the step over). `reap`
/// never touches the fleet: it returns one `EngineReport` per engine run it
/// saw (stale ones included) and per passing login probe, in order, for the
/// session loop to feed in.
#[allow(clippy::too_many_arguments)]
pub fn reap(
    board: &Arc<Mutex<Vec<StoryLoop>>>,
    comp: Completion,
    inflight_by_engine: &mut HashMap<String, usize>,
    qc_inflight: &mut usize,
    steps: &Arc<dyn RunSteps>,
    emit: &mut dyn FnMut(JudgeEvent),
    ka: &KeepAlive,
    now: u64,
    view: &EngineView,
    caps: &Caps,
) -> Vec<EngineReport> {
    let mut reports = Vec::new();
    let ctx = RecoveryCtx { ka, now, view, caps };
    // A login probe that passed (after the run that failed it) lifts the
    // engine's auth pause.
    let login_ok = |reports: &mut Vec<EngineReport>, ok: Option<String>| {
        if let Some(engine) = ok {
            reports.push(EngineReport::LoginOk { engine });
        }
    };
    match comp {
        Completion::Author { story, engine, outcome, stats, signals_rate_limit } => {
            charge_run(board, &story, stats, matches!(outcome, RunOutcome::Interrupted(WorkerOutcome::Offline { .. })));
            dec_engine(inflight_by_engine, &engine);
            reports.push(edit_run_report(&engine, &outcome, signals_rate_limit));
            let ok = settle_edit_run(board, &story, Step::Author, &engine, outcome, steps, emit, &ctx);
            login_ok(&mut reports, ok);
        }
        Completion::Fix { story, engine, outcome, stats, signals_rate_limit } => {
            charge_run(board, &story, stats, matches!(outcome, RunOutcome::Interrupted(WorkerOutcome::Offline { .. })));
            dec_engine(inflight_by_engine, &engine);
            reports.push(edit_run_report(&engine, &outcome, signals_rate_limit));
            let ok = settle_edit_run(board, &story, Step::Fix, &engine, outcome, steps, emit, &ctx);
            login_ok(&mut reports, ok);
        }
        Completion::Review { story, engine, result, stats, signals_rate_limit } => {
            charge_run(board, &story, stats, went_offline(&result));
            dec_engine(inflight_by_engine, &engine);
            reports.push(EngineReport::Ran {
                engine: engine.clone(),
                outcome: Some(match &result {
                    Ok(_) => WorkerOutcome::Completed,
                    Err(o) => o.clone(),
                }),
                rate_limit: signals_rate_limit,
            });
            let ok = settle_review_run(board, &story, &engine, result, steps, emit, &ctx);
            login_ok(&mut reports, ok);
        }
        Completion::Consult { story, engine, result, stats, signals_rate_limit } => {
            charge_run(board, &story, stats, went_offline(&result));
            dec_engine(inflight_by_engine, &engine);
            reports.push(EngineReport::Ran {
                engine: engine.clone(),
                outcome: Some(match &result {
                    Ok(_) => WorkerOutcome::Completed,
                    Err(o) => o.clone(),
                }),
                rate_limit: signals_rate_limit,
            });
            let ok = settle_consult_run(board, &story, &engine, result, steps, emit, &ctx);
            login_ok(&mut reports, ok);
        }
        Completion::Replan { engine, result } => {
            reports.push(EngineReport::Ran {
                engine,
                outcome: Some(match &result {
                    Ok(_) => WorkerOutcome::Completed,
                    Err(o) => o.clone(),
                }),
                rate_limit: None,
            });
        }
        Completion::Qc { story, outcome } => {
            *qc_inflight = qc_inflight.saturating_sub(1);
            let mut guard = board.lock().unwrap();
            if let Some(l) = find_mut(&mut guard, &story) {
                if l.phase == Phase::Verifying {
                    let mut ve = JudgeEvent::kind("qc_verdict");
                    ve.story = Some(story);
                    ve.verdict = Some(match &outcome {
                        QcOutcome::Pass => "pass".into(),
                        QcOutcome::Fail(_) => "fail".into(),
                        QcOutcome::Unavailable(_) => "unavailable".into(),
                    });
                    if let QcOutcome::Unavailable(reason) = &outcome {
                        ve.reason = Some(reason.clone());
                    }
                    emit(ve);
                    l.phase = Phase::Verified(outcome);
                }
            }
        }
        Completion::Resolve { story, engine, result, stats, signals_rate_limit, side_reports } => {
            charge_run(board, &story, stats, went_offline(&result.decision));
            dec_engine(inflight_by_engine, &engine);
            let ResolveResult { decision, pending } = result;
            reports.push(EngineReport::Ran {
                engine: engine.clone(),
                outcome: Some(match &decision {
                    Ok(_) => WorkerOutcome::Completed,
                    Err(o) => o.clone(),
                }),
                rate_limit: signals_rate_limit,
            });
            reports.extend(side_reports);
            // A Judge run that did not complete is recovered like any worker
            // run (Ruling R13): retried on the Orchestrator's engine, waited
            // out, or parked. Only a completed run reaches the policy.
            let jd = match decision {
                Ok(jd) => jd,
                Err(o) => {
                    let ok = settle_judge_failure(board, &story, &engine, &o, pending, steps, emit, &ctx);
                    login_ok(&mut reports, ok);
                    return reports;
                }
            };
            // Re-check the story is still Resolving; snapshot it for the policy
            // logging + continuation. Drop if it moved on (Force-stop).
            let snapshot = {
                let guard = board.lock().unwrap();
                match guard.iter().find(|l| l.id == story) {
                    Some(l) if l.phase == Phase::Resolving => Some(l.clone()),
                    _ => None,
                }
            };
            let Some(snapshot) = snapshot else { return reports };
            let decision_action = crate::decision::resolve_policy(
                &jd,
                pending.fallback_answer().as_deref(),
                pending.scope_finding.is_some(),
            );
            match decision_action {
                crate::decision::DecisionAction::Proceed { answer, flagged } => {
                    // Log BEFORE the continuation is queued, using the
                    // pre-continuation snapshot, so a re-ask's own log ordering
                    // stays chronological.
                    // A scope decision's `blocked` ruling is treated as
                    // `CannotDecide` (spec 2.3), so it is logged as that.
                    let basis = if pending.scope_finding.is_some() && matches!(jd.basis, crate::decision::Basis::Blocked) {
                        crate::decision::Basis::CannotDecide
                    } else {
                        jd.basis.clone()
                    };
                    steps.log_decision(&snapshot, &pending.question, &answer, &basis, flagged, &jd.debate);
                    let mut de = JudgeEvent::kind("decision");
                    de.story = Some(story.clone());
                    de.verdict = Some(basis_str(&basis).to_string());
                    de.reason = flagged.then(|| "flagged".into());
                    de.question = event_text(&pending.question);
                    de.answer = event_text(&answer);
                    emit(de);
                    // The Judge's own "could not decide" rationale would contradict a
                    // concrete answer when the policy forced the developer's fallback
                    // (a CannotDecide ruling) — synthesize a coherent one instead.
                    // A scope decision (spec §5.6) is applied as a ruling, not
                    // handed to the developer: keep re-reviews (the review
                    // then treats the change as accepted), remove is a
                    // normal fix round that must remove it. The guarded
                    // transition comes first; only if it applied (the story
                    // was still `Resolving`) is the ruling recorded, with the
                    // lock released. A Stop before the transition records
                    // nothing, so no stale `kept` entry silences a later
                    // review; a Stop between the transition and the write
                    // leaves the record missing, so the re-review flags the
                    // change again and the recurrence rule parks it (fails
                    // closed).
                    if let Some(f) = pending.scope_finding.as_deref() {
                        let r = crate::scope::ruling(&answer);
                        let applied = {
                            let mut guard = board.lock().unwrap();
                            let l = find_mut(&mut guard, &story).filter(|l| l.phase == Phase::Resolving);
                            let applied = l.is_some();
                            if let Some(l) = l {
                                l.decisions += 1;
                                l.retry = RetryState::default();
                                l.avoid_engine = None;
                                l.judge_pending = None;
                                l.attempts.push(format!(
                                    "{} Judge: {}",
                                    crate::outcome::local_hhmm(now),
                                    match r {
                                        crate::scope::ScopeRuling::Keep => "keep the out-of-scope change \u{2192} continue to review",
                                        crate::scope::ScopeRuling::Remove => "remove the out-of-scope change \u{2192} fix round",
                                    }
                                ));
                                l.phase = match r {
                                    crate::scope::ScopeRuling::Keep => Phase::Authored,
                                    crate::scope::ScopeRuling::Remove => Phase::Reviewed(Verdict::Fail(vec![format!(
                                        "{}{}{}",
                                        crate::scope::SCOPE_TAG,
                                        crate::scope::strip_tag(f),
                                        crate::scope::REMOVE_RULING
                                    )])),
                                };
                            }
                            applied
                        };
                        if applied {
                            steps.record_scope(&snapshot, f, &pending.context, r);
                            emit(JudgeEvent::scope_ruling(&story, r == crate::scope::ScopeRuling::Keep, f));
                        }
                        return reports;
                    }
                    let rationale = if matches!(jd.basis, crate::decision::Basis::CannotDecide) {
                        "The Judge could not derive an answer, so your recommended option was chosen. Flagged for human review.".to_string()
                    } else {
                        jd.rationale.clone()
                    };
                    // I6: the continuation author run is NOT run here: `reap`
                    // runs on the session thread, and an inline run would stall
                    // every other reap, dispatch and Stop for up to the run
                    // timeout. The story is left due now; the planner's
                    // waiting-step re-dispatch (section 2d) starts it on a
                    // worker thread, and that run consumes `continuation`.
                    // KNOWN/ACCEPTED (carried over from advance): the
                    // re-dispatch always goes through author(), even for a
                    // mid-FIX question; still-unaddressed reviewer issues
                    // re-surface on the next review→fix cycle, bounded by
                    // max_iterations.
                    let mut guard = board.lock().unwrap();
                    if let Some(l) = find_mut(&mut guard, &story).filter(|l| l.phase == Phase::Resolving) {
                        l.continuation = Some(crate::decision::build_continuation_prompt(&pending, &answer, &rationale));
                        l.decisions += 1;
                        // The Judge step completed: its recovery state ends here.
                        l.retry = RetryState::default();
                        l.avoid_engine = None;
                        l.judge_pending = None;
                        l.attempts.push(format!(
                            "{} Judge: {} \u{2192} author runs again",
                            crate::outcome::local_hhmm(now),
                            ruling_line(&answer)
                        ));
                        l.phase = Phase::Waiting { step: Step::Author, until: now, reason: "decision resolved".into() };
                    }
                }
                crate::decision::DecisionAction::Park { reason } => {
                    // A park is itself a flagged audit entry — the Judge could not
                    // resolve it and a human must.
                    let logged = if matches!(jd.basis, crate::decision::Basis::Blocked) {
                        format!("(parked — needs the owner) {}", jd.answer.trim())
                    } else {
                        "(parked — needs human)".to_string()
                    };
                    steps.log_decision(&snapshot, &pending.question, &logged, &jd.basis, true, &jd.debate);
                    // Park only a story still `Resolving`: a Stop that landed
                    // while the decision was logged stands.
                    let mut guard = board.lock().unwrap();
                    let Some(l) = find_mut(&mut guard, &story).filter(|l| l.phase == Phase::Resolving) else { return reports };
                    let reason = with_attempts(&reason, &tried_list(l));
                    park_story(&mut guard, &story, reason, ParkOn::Other, &ctx.park(&**steps), emit);
                }
            }
        }
    }
    reports
}

/// What `reap` needs to apply `keepalive::recover` to an interrupted run.
struct RecoveryCtx<'a> {
    ka: &'a KeepAlive,
    now: u64,
    /// Engine health: which engines could take a failed step over now, and
    /// when the others are expected back.
    view: &'a EngineView,
    /// The repair budget (`may_consult`) for a blocker that would park.
    caps: &'a Caps,
}

impl RecoveryCtx<'_> {
    /// What a park from this reap knows: the run's engines and caps.
    fn park<'a>(&'a self, steps: &'a dyn RunSteps) -> ParkCtx<'a> {
        ParkCtx { engines: &self.view.engines, caps: self.caps, steps }
    }

    /// The configured engines other than `failed` that could take over `l`'s
    /// `step`, within the step's role set: authors and fixers are
    /// implementers; a reviewer is one of the reviewers and
    /// never the story's author; a Judge or consult run is the Orchestrator's
    /// alone (spec §7), so it has none. With none, the step retries or waits
    /// on its own engine instead of switching. A swapped ticket's reviewer is
    /// any engine but its writer and author (`swap_review_pool`); its author
    /// and fix never switch (`apply_recovery`).
    fn others<'v>(&'v self, l: &'v StoryLoop, step: Step, failed: &'v str) -> impl Iterator<Item = &'v String> + 'v {
        self.view.engines.iter().filter(move |x| {
            x.as_str() != failed
                && match step {
                    Step::Author | Step::Fix => self.caps.may_implement(x),
                    Step::Review if l.swap_engine.is_some() => {
                        Some(x.as_str()) != l.author.as_deref() && Some(x.as_str()) != l.swap_engine.as_deref()
                    }
                    Step::Review => Some(x.as_str()) != l.author.as_deref() && self.caps.may_review(x),
                    Step::Resolve | Step::Consult => false,
                }
        })
    }

    /// Whether another eligible engine can start `step` now.
    fn other_usable(&self, l: &StoryLoop, step: Step, failed: &str) -> bool {
        self.others(l, step, failed).any(|x| self.view.usable.contains(x))
    }

    /// The earliest future time another eligible engine is expected back.
    fn other_back_at(&self, l: &StoryLoop, step: Step, failed: &str) -> Option<u64> {
        self.others(l, step, failed)
            .filter_map(|x| self.view.back_at.get(x).copied())
            .filter(|&t| t > self.now)
            .min()
    }
}

/// The fleet report for one author/fix run: a completed run (including one
/// that asked a question, failed Mezkaa's checks, whose checks can't run on
/// this machine, that parks on a repeated scope justification, or whose
/// sandbox refused a grantable write) is `Completed`; an infrastructure failure around the run
/// (`Errored`) is not the engine's.
fn edit_run_report(engine: &str, outcome: &RunOutcome, rate_limit: Option<RateLimitInfo>) -> EngineReport {
    let outcome = match outcome {
        RunOutcome::Completed
        | RunOutcome::Question(_)
        | RunOutcome::ChecksFailed(_)
        | RunOutcome::CantRun { .. }
        | RunOutcome::Park(_)
        | RunOutcome::GrantableRefusal { .. } => {
            Some(WorkerOutcome::Completed)
        }
        RunOutcome::Interrupted(o) => Some(o.clone()),
        RunOutcome::Errored(_) => None,
    };
    EngineReport::Ran { engine: engine.to_string(), outcome, rate_limit }
}

/// What is left to do once the board lock is released.
enum AfterSettle {
    Nothing,
    /// Re-probe this engine's login, then park on failure (Ruling R3: never
    /// under the board lock).
    RecheckLogin(String),
}

/// Settle one finished author/fix run (`step`) of `story` on `engine` onto the
/// board. A result for a story no longer in the step's in-flight phase is
/// dropped. `Completed`, `Question` and `ChecksFailed` settle as they always
/// have (a completed step resets `retry` and clears `avoid_engine`); `Errored`
/// parks with its reason (I5), and `Park` with its own; `Interrupted` goes through `keepalive::recover`
/// and `charge`, appends an attempt line, and leaves the story `Waiting`,
/// `Ready` (a cancel) or `Parked`. `CantRun` holds the story `MachineHeld`
/// and spends nothing: a fix round is refunded (`iter - 1`, `fix_issues`
/// kept), `retry` and `avoid_engine` are untouched, and what the run consumed
/// is kept for the resume; `machine_paused` is emitted only when no other
/// story is already held for that component (by `component_key`). "Spends
/// nothing" means no fix round and no retry: the run's `stats` (time and
/// money actually spent) are still charged to `spent_secs`/`spent_usd` by
/// `reap`. A fix restarted from `Waiting { Fix }` is the round its first
/// dispatch bumped, so refunding one there is exact. No outcome prunes the
/// worktree: its work is what a restart or a human continues from. Lock
/// discipline: one board lock for the decision, released before the login recheck, which re-locks to apply.
/// Returns the engine whose login probe passed, if one ran and passed.
#[allow(clippy::too_many_arguments)]
fn settle_edit_run(
    board: &Arc<Mutex<Vec<StoryLoop>>>,
    story: &str,
    step: Step,
    engine: &str,
    outcome: RunOutcome,
    steps: &Arc<dyn RunSteps>,
    emit: &mut dyn FnMut(JudgeEvent),
    ctx: &RecoveryCtx,
) -> Option<String> {
    let expected = if step == Step::Fix { Phase::Fixing } else { Phase::Authoring };
    let after = {
        let mut guard = board.lock().unwrap();
        // Read before this story joins the held set.
        let already_held = match &outcome {
            RunOutcome::CantRun { component, .. } => held_components(&guard).contains(&component_key(component)),
            _ => false,
        };
        let Some(l) = find_mut(&mut guard, story).filter(|l| l.phase == expected) else {
            return None; // missing or moved on: drop the stale result
        };
        // Consumed by this run (if any); a restart below may hand it on.
        let consumed = l.continuation.take();
        match outcome {
            // A machine problem, not the story's: hold it, consuming no budget.
            RunOutcome::CantRun { component, reason } => {
                if step == Step::Fix {
                    l.iter = l.iter.saturating_sub(1);
                }
                l.continuation = consumed;
                if !already_held {
                    emit(JudgeEvent::machine_paused(&component, &reason));
                }
                l.phase = settle_run(&RunOutcome::CantRun { component, reason });
                AfterSettle::Nothing
            }
            RunOutcome::Interrupted(o) => {
                let recovered = apply_recovery(l, step, engine, &o, consumed, ctx, emit);
                after_recovery(&mut guard, story, engine, recovered, &ctx.park(&**steps), emit)
            }
            // I5: an infrastructure failure around the run parks the story
            // with its reason (status, `parked` event, notification), keeping
            // its worktree like any park.
            RunOutcome::Errored(e) => {
                let reason = with_attempts(&format!("run errored: {e}"), &l.attempts);
                park_story(&mut guard, story, reason, ParkOn::Other, &ctx.park(&**steps), emit);
                AfterSettle::Nothing
            }
            // A second justification for a change the Judge ruled remove, a feedback
            // run that changed nothing, or a Codex worktree's own `.codex/config.toml`.
            RunOutcome::Park(reason) => {
                park_story(&mut guard, story, reason, ParkOn::Other, &ctx.park(&**steps), emit);
                AfterSettle::Nothing
            }
            // The run completed, but its sandbox refused a grantable write
            // (Task 20): the step completed (its retry state ends, what it
            // was handed is consumed), and its Permission blocker, flagged
            // `completed`, waits for the Orchestrator while its round is
            // unspent and the repair budget lasts. Otherwise it goes on to
            // review with the warning, as a completed run does: never a park.
            RunOutcome::GrantableRefusal { blocks, path } => {
                l.retry = RetryState::default();
                l.avoid_engine = None;
                if step == Step::Fix {
                    l.merge_feature = false;
                }
                let mut b = new_blocker(BlockerKind::Permission, step, refusal_detail(&blocks));
                b.completed = true;
                if !l.repairs.contains(&b.signature) && may_consult(l, &b, ctx.caps) {
                    let line = format!(
                        "run finished but a write to {} was refused; asking the Orchestrator for a grant",
                        path.display()
                    );
                    l.attempts.push(format!("{} {}/{engine}: {line}", crate::outcome::local_hhmm(ctx.now), step_name(step)));
                    emit(JudgeEvent::recovery(story, &line));
                    l.phase = Phase::AwaitingOrchestrator(b);
                } else {
                    emit(JudgeEvent::recovery(story, &sandbox_warning(&blocks)));
                    l.phase = Phase::Authored;
                }
                AfterSettle::Nothing
            }
            other => {
                l.retry = RetryState::default();
                l.avoid_engine = None;
                if step == Step::Fix {
                    l.merge_feature = false; // the repair's merge is committed
                }
                l.phase = settle_run(&other);
                if let RunOutcome::ChecksFailed(issues) = &other {
                    emit(JudgeEvent::checks_failed(story, issues));
                }
                AfterSettle::Nothing
            }
        }
    };
    finish_settle(board, story, step, after, steps, ctx, emit)
}

/// Settle one finished review run of `story` on `engine`. A verdict settles
/// `Reviewed` (a completed step resets `retry` and clears `avoid_engine`). A
/// review *run* that did not complete is never a FAIL verdict: it goes through
/// `keepalive::recover` with `Step::Review`, spends no fix round (`iter` is
/// unchanged) and never touches `continuation` (that is the developer's next
/// prompt). Same lock discipline and return value as `settle_edit_run`.
fn settle_review_run(
    board: &Arc<Mutex<Vec<StoryLoop>>>,
    story: &str,
    engine: &str,
    result: Result<Verdict, WorkerOutcome>,
    steps: &Arc<dyn RunSteps>,
    emit: &mut dyn FnMut(JudgeEvent),
    ctx: &RecoveryCtx,
) -> Option<String> {
    let after = {
        let mut guard = board.lock().unwrap();
        let Some(l) = find_mut(&mut guard, story).filter(|l| l.phase == Phase::Reviewing) else {
            return None; // missing or moved on: drop the stale result
        };
        match result {
            Ok(verdict) => {
                let mut ve = JudgeEvent::kind("verdict");
                ve.story = Some(story.to_string());
                ve.verdict = Some(if verdict == Verdict::Pass { "pass".into() } else { "fail".into() });
                emit(ve);
                l.retry = RetryState::default();
                l.avoid_engine = None;
                if let Verdict::Fail(issues) = &verdict {
                    l.findings.push(issues.clone());
                }
                l.phase = Phase::Reviewed(verdict);
                AfterSettle::Nothing
            }
            Err(o) => {
                let recovered = apply_recovery(l, Step::Review, engine, &o, None, ctx, emit);
                after_recovery(&mut guard, story, engine, recovered, &ctx.park(&**steps), emit)
            }
        }
    };
    finish_settle(board, story, Step::Review, after, steps, ctx, emit)
}

/// Settle a Judge run of `story` on `engine` that did not complete (Ruling
/// R13): it goes through `keepalive::recover` with `Step::Resolve`, like any
/// worker run, and never reaches the mode policy as `CannotDecide`. The
/// question is kept in `judge_pending` for the restarted Judge run; no
/// decision is counted and `continuation` (the developer's) is untouched. Same
/// lock discipline and return value as `settle_edit_run`.
#[allow(clippy::too_many_arguments)]
fn settle_judge_failure(
    board: &Arc<Mutex<Vec<StoryLoop>>>,
    story: &str,
    engine: &str,
    o: &WorkerOutcome,
    pending: crate::decision::PendingDecision,
    steps: &Arc<dyn RunSteps>,
    emit: &mut dyn FnMut(JudgeEvent),
    ctx: &RecoveryCtx,
) -> Option<String> {
    let after = {
        let mut guard = board.lock().unwrap();
        let Some(l) = find_mut(&mut guard, story).filter(|l| l.phase == Phase::Resolving) else {
            return None; // missing or moved on: drop the stale result
        };
        l.judge_pending = Some(pending);
        let recovered = apply_recovery(l, Step::Resolve, engine, o, None, ctx, emit);
        after_recovery(&mut guard, story, engine, recovered, &ctx.park(&**steps), emit)
    };
    finish_settle(board, story, Step::Resolve, after, steps, ctx, emit)
}

/// Settle one consult run of `story` on the Orchestrator `engine` (spec
/// §5.2-§5.4). A result for a story no longer `Consulting` is dropped. A
/// validated answer is applied whole: a grant or repair pushes the blocker's
/// signature to `repairs` and resumes `blocker.step` now (a resumed fix round
/// bumps no `iter`), a park parks with the Orchestrator's `why`. An answer
/// that failed validation parks with its errors, nothing applied. A run that
/// did not complete is recovered with `Step::Consult`, keeping the blocker in
/// `consult_pending`. Same lock discipline and return value as
/// `settle_edit_run`.
fn settle_consult_run(
    board: &Arc<Mutex<Vec<StoryLoop>>>,
    story: &str,
    engine: &str,
    result: Result<Result<Intervention, Vec<String>>, WorkerOutcome>,
    steps: &Arc<dyn RunSteps>,
    emit: &mut dyn FnMut(JudgeEvent),
    ctx: &RecoveryCtx,
) -> Option<String> {
    let after = {
        let mut guard = board.lock().unwrap();
        let Some(l) = find_mut(&mut guard, story).filter(|l| l.phase == Phase::Consulting) else {
            return None; // missing or moved on: drop the stale result
        };
        let Some(b) = l.consult_pending.clone() else {
            // Never act on an answer without the blocker it answers.
            park_story(&mut guard, story, "consulted the Orchestrator without a blocker".into(), ParkOn::Other, &ctx.park(&**steps), emit);
            return None;
        };
        match result {
            Err(o) => {
                let recovered = apply_recovery(l, Step::Consult, engine, &o, None, ctx, emit);
                after_recovery(&mut guard, story, engine, recovered, &ctx.park(&**steps), emit)
            }
            // Spec §4: an invalid answer gets one retry, told why it was
            // refused; nothing of it is applied. The second one parks.
            Ok(Err(errors)) if !l.consult_retried => {
                let refused = errors.join("; ");
                let mut retry = b.clone();
                retry.detail = format!("{}{REFUSED_ANSWER}{refused}", blocker_detail(&b));
                l.consult_pending = Some(retry);
                l.consult_retried = true;
                let first: String = refused.chars().take(120).collect();
                let line = format!("orchestrator: answer refused ({first}) → ask again");
                l.attempts.push(format!("{} {line}", crate::outcome::local_hhmm(ctx.now)));
                emit(JudgeEvent::recovery(story, &line));
                l.phase = Phase::Waiting {
                    step: Step::Consult,
                    until: ctx.now,
                    reason: "the Orchestrator's answer was refused; asking again".into(),
                };
                AfterSettle::Nothing
            }
            // Task 20: a completed run's blocker never parks. Without a
            // grant (an unusable answer, a park or a repair) the story goes
            // on to review as the completed run would have.
            Ok(Err(errors)) if b.completed => {
                let first: String = errors.join("; ").chars().take(120).collect();
                review_completed_because(l, &b, &format!("orchestrator: answer refused again ({first})"), ctx.now, emit);
                AfterSettle::Nothing
            }
            Ok(Ok(Intervention::Park { why })) if b.completed => {
                let first: String = why.chars().take(120).collect();
                review_completed_because(l, &b, &format!("orchestrator: park ({first})"), ctx.now, emit);
                AfterSettle::Nothing
            }
            Ok(Ok(Intervention::Repair { instruction })) if b.completed => {
                let first: String = instruction.chars().take(80).collect();
                review_completed_because(l, &b, &format!("orchestrator: repair ({first}), not a grant"), ctx.now, emit);
                AfterSettle::Nothing
            }
            Ok(Err(errors)) => {
                let why = format!("the Orchestrator's answer was unusable: {}", errors.join("; "));
                let reason = with_attempts(&why, &tried_list(l));
                park_story(&mut guard, story, reason, ParkOn::Blocker(&b), &ctx.park(&**steps), emit);
                AfterSettle::Nothing
            }
            Ok(Ok(Intervention::Park { why })) => {
                let reason = with_why(&with_attempts(&blocker_label(&b), &tried_list(l)), &why);
                park_story(&mut guard, story, reason, ParkOn::Blocker(&b), &ctx.park(&**steps), emit);
                AfterSettle::Nothing
            }
            Ok(Ok(answer)) => {
                apply_intervention(l, &b, answer, ctx.now, emit);
                AfterSettle::Nothing
            }
        }
    };
    finish_settle(board, story, Step::Consult, after, steps, ctx, emit)
}

/// Apply a validated grant or repair for `b` to `l` (under the board lock):
/// spend the blocker's round, hand the resumed step its note (after whatever
/// the interrupted run was handed), record the attempt, and leave the story
/// due now at `b.step`. The step's retry budget starts afresh. A grant's
/// paths stay for the rest of the session. A repair of a merge conflict also
/// tells the fix round to merge the feature branch in; a stuck review's fix
/// round keeps the issues `tick` set when the consult started.
fn apply_intervention(l: &mut StoryLoop, b: &Blocker, answer: Intervention, now: u64, emit: &mut dyn FnMut(JudgeEvent)) {
    let (note, line, reason) = match answer {
        Intervention::Grant { paths, note } => {
            for p in &paths {
                if !l.grants.contains(p) {
                    l.grants.push(p.clone());
                }
            }
            // A completed run's re-run is told its work is in and which
            // write to verify again; it names the refused path the grant covers.
            let restart = if b.completed {
                // Every block line (the detail joins them with "; "), not just the first.
                let refused: Vec<PathBuf> = blocker_detail(b)
                    .split("; ")
                    .flat_map(crate::intervention::refused_paths)
                    .collect();
                let shown = refused
                    .iter()
                    .find(|r| paths.iter().any(|p| r.starts_with(p)))
                    .or(refused.first())
                    .map_or_else(|| blocker_detail(b).to_string(), |r| r.display().to_string());
                let granted: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
                crate::keepalive::granted_rerun_note(&shown, &granted.join(", "))
            } else {
                crate::keepalive::restart_note_for(&blocker_label(b))
            };
            let note = match note.trim() {
                "" => restart,
                n => format!("{n}\n\n{restart}"),
            };
            let shown: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
            (note, format!("orchestrator: granted write {} → retry", shown.join(", ")), "the Orchestrator granted access")
        }
        Intervention::Repair { instruction } => {
            let mut note = crate::intervention::repair_prompt(&instruction, b);
            if b.kind == BlockerKind::MergeConflict {
                l.fix_issues = vec![blocker_detail(b).to_string()];
                // Workers can't write `.git`: Mezkaa merges before the run
                // (`merge_for_repair`) and commits after it.
                l.merge_feature = true;
                note.push_str(&format!(
                    "\n\nMezkaa has merged `{}` into this branch. Resolve every conflict it left \
                     (remove each `<<<<<<<`/`=======`/`>>>>>>>` marker so both sides' intent is kept); \
                     do not run git yourself, Mezkaa commits the merge.",
                    crate::features::feature_branch(&l.feature)
                ));
            }
            // One line with no `;`: the attempts tail is split on "; " into bullets.
            let flat = instruction.split_whitespace().collect::<Vec<_>>().join(" ").replace(';', ",");
            let mut first: String = flat.chars().take(200).collect();
            if flat.chars().count() > 200 {
                first.push('…');
            }
            (note, format!("orchestrator: repair → {first}"), "the Orchestrator's repair round")
        }
        Intervention::Park { .. } => {
            debug_assert!(false, "a park is settled by settle_consult_run");
            return;
        }
    };
    l.repairs.push(b.signature.clone());
    l.continuation = Some(match l.continuation.take() {
        Some(prior) => format!("{prior}\n\n{note}"),
        None => note,
    });
    l.retry.restarts = 0;
    l.retry.switches = 0;
    l.retry.offline_waits = 0;
    l.consult_pending = None;
    l.consult_retried = false;
    l.attempts.push(format!("{} {line}", crate::outcome::local_hhmm(now)));
    emit(JudgeEvent::recovery(&l.id, &line));
    l.phase = Phase::Waiting { step: b.step, until: now, reason: reason.into() };
}

/// Turn `apply_recovery`'s result into what is left to do (parking at once,
/// under the lock the caller holds, on the blocker it carries).
fn after_recovery(
    loops: &mut [StoryLoop],
    story: &str,
    engine: &str,
    recovered: Recovered,
    run: &ParkCtx,
    emit: &mut dyn FnMut(JudgeEvent),
) -> AfterSettle {
    match recovered {
        Recovered::Settled => AfterSettle::Nothing,
        Recovered::Recheck => AfterSettle::RecheckLogin(engine.to_string()),
        Recovered::Park(reason, blocker) => {
            let on = blocker.as_ref().map_or(ParkOn::Other, ParkOn::Blocker);
            park_story(loops, story, reason, on, run, emit);
            AfterSettle::Nothing
        }
    }
}

/// The part of settling that runs with the board lock released: the login
/// probe (Ruling R3), which then re-locks and applies its result
/// only if the story is still `Waiting` for `step`. Returns the engine whose
/// probe passed.
fn finish_settle(
    board: &Arc<Mutex<Vec<StoryLoop>>>,
    story: &str,
    step: Step,
    after: AfterSettle,
    steps: &Arc<dyn RunSteps>,
    ctx: &RecoveryCtx,
    emit: &mut dyn FnMut(JudgeEvent),
) -> Option<String> {
    match after {
        AfterSettle::Nothing => None,
        AfterSettle::RecheckLogin(engine) => {
            let ok = steps.recheck_engine(&engine);
            let mut guard = board.lock().unwrap();
            let still_waiting = guard
                .iter()
                .find(|l| l.id == story)
                .is_some_and(|l| matches!(&l.phase, Phase::Waiting { step: s, .. } if *s == step));
            if still_waiting {
                if ok {
                    // I2: one free recheck per step; a repeat AuthFailure parks.
                    if let Some(l) = find_mut(&mut guard, story) {
                        l.retry.login_rechecked = true;
                    }
                    emit(JudgeEvent::recovery(story, &format!("{engine} login ok; retrying")));
                } else {
                    let attempts = guard.iter().find(|l| l.id == story).map(|l| l.attempts.clone()).unwrap_or_default();
                    let reason = with_attempts(&format!("{engine} login failed"), &attempts);
                    park_story(&mut guard, story, reason, ParkOn::Other, &ctx.park(&**steps), emit);
                }
            }
            // A passing probe is a fact about the engine, whatever the story did.
            ok.then_some(engine)
        }
    }
}

/// How `apply_recovery` left the story.
enum Recovered {
    /// `Waiting` or `Ready`: nothing more to do.
    Settled,
    /// `Waiting` on a login recheck the caller runs after unlocking.
    Recheck,
    /// To be parked with this reason (attempts included), on this blocker
    /// when the run had one (for the park's offer, `park_offer`).
    Park(String, Option<Blocker>),
}

/// Apply `recover()`'s decision for an interrupted run to `l` (under the board
/// lock): charge the retry budget, record the attempt, set the next phase, and
/// emit the `outcome`, `recovery` and `waiting` events. "Another engine" means
/// one eligible for `step` that can start a run now (for a review, never the
/// author). A wait lasts until the step's own reset or until another eligible
/// engine is expected back, whichever is first, and clears `avoid_engine`: the
/// fleet now keeps paused engines out, so at wake the step may go to any
/// eligible engine (Ruling R12). An author/fix recovery that runs the step
/// again (restart, switch, wait, login recheck) hands on what the run consumed
/// plus the restart note; a requeue hands back only what it consumed. A review
/// or Judge recovery never sets or clears `continuation`. A swapped ticket's
/// author or fix stays on its `swap_engine`: a switch it would make is a
/// restart there (`avoid_engine` untouched), and a rate limit or login
/// failure waits for or rechecks that engine.
fn apply_recovery(
    l: &mut StoryLoop,
    step: Step,
    engine: &str,
    o: &WorkerOutcome,
    consumed: Option<String>,
    ctx: &RecoveryCtx,
    emit: &mut dyn FnMut(JudgeEvent),
) -> Recovered {
    use crate::keepalive::Recovery as R;
    // A Codex read-only run refused over the worktree's own `.codex/config.toml`
    // (`engine::codex_read_only_gate`) parks as the worker does (`settle_observed`): only the
    // project's owner can clear it, so no restart, switch, wait or consult is spent on it.
    if refused_over_codex_config(o) {
        return Recovered::Park(crate::engine::CODEX_PROJECT_CONFIG.into(), None);
    }
    let label = o.label();
    emit(JudgeEvent::outcome(&l.id, engine, step, &label));
    // A swapped ticket's author or fix never leaves its engine (spec §6.4): a
    // rate limit or a login failure waits for or rechecks that engine (no
    // other engine counts, nor when one is back), and a switch the step
    // would have made is a restart on it instead (below).
    let swap = l.swap_engine.clone().filter(|_| matches!(step, Step::Author | Step::Fix));
    let other = match &swap {
        Some(_) if matches!(o, WorkerOutcome::RateLimited { .. } | WorkerOutcome::AuthFailure { .. }) => false,
        _ => ctx.other_usable(l, step, engine),
    };
    let r = crate::keepalive::recover(o, &l.retry, other, ctx.now, ctx.ka);
    crate::keepalive::charge(&mut l.retry, &r, o);
    let r = match r {
        R::WaitUntil { until, reason } if swap.is_none() => {
            let until = ctx.other_back_at(l, step, engine).map_or(until, |t| t.min(until));
            R::WaitUntil { until, reason }
        }
        other => other,
    };
    // A park the project itself may fix waits for the Orchestrator instead,
    // while that blocker's repair budget lasts (spec §5.2, §5.3).
    let consult = match &r {
        R::Park { .. } => run_blocker(o, step).filter(|b| may_consult(l, b, ctx.caps)),
        _ => None,
    };
    // A consult about a completed run's blocker that would park sends the
    // story on to review instead (Task 20).
    let to_review = match &r {
        R::Park { .. } if step == Step::Consult => l.consult_pending.clone().filter(|b| b.completed),
        _ => None,
    };
    let hhmm = crate::outcome::local_hhmm;
    let action = match &r {
        R::RetrySame { .. } => format!("restart {}", l.retry.restarts),
        R::SwitchEngine { .. } => match &swap {
            Some(s) => format!("restart on {s}"),
            None => format!("switch from {engine}"),
        },
        R::WaitUntil { until, .. } => format!("wait until {}", hhmm(*until)),
        R::RecheckEngine => format!("recheck {engine} login"),
        R::Park { .. } if consult.is_some() => "consult the Orchestrator".to_string(),
        R::Park { .. } if to_review.is_some() => TO_REVIEW.to_string(),
        R::Park { .. } => "park".to_string(),
        R::Requeue => "requeue".to_string(),
    };
    l.attempts.push(format!("{} {}/{engine}: {label} → {action}", hhmm(ctx.now), step_name(step)));
    emit(JudgeEvent::recovery(&l.id, &action));
    // A restart, a wait or a login recheck keeps whatever the interrupted
    // author/fix run was handed (e.g. a Judge's answer) and adds the restart
    // note after it: the run may have left partial work in the worktree. A
    // review or Judge run is handed none, and leaves the developer's
    // `continuation` alone.
    let edit_step = matches!(step, Step::Author | Step::Fix);
    let hand_on = |note: &str| Some(match &consumed {
        Some(prior) => format!("{prior}\n\n{note}"),
        None => note.to_string(),
    });
    match r {
        R::RetrySame { continuation } => {
            if edit_step {
                l.continuation = hand_on(&continuation);
            }
            l.phase = Phase::Waiting { step, until: ctx.now, reason: label };
            Recovered::Settled
        }
        R::SwitchEngine { continuation } => {
            if edit_step {
                l.continuation = hand_on(&continuation);
            }
            // A swapped author or fix restarts on its engine: nothing to avoid.
            if swap.is_none() {
                l.avoid_engine = Some(engine.to_string());
            }
            l.phase = Phase::Waiting { step, until: ctx.now, reason: label };
            Recovered::Settled
        }
        R::WaitUntil { until, reason } => {
            if edit_step {
                l.continuation = hand_on(&crate::keepalive::restart_note(o));
            }
            emit(JudgeEvent::waiting(&l.id, &reason, until));
            l.avoid_engine = None;
            l.phase = Phase::Waiting { step, until, reason };
            Recovered::Settled
        }
        R::RecheckEngine => {
            if edit_step {
                l.continuation = hand_on(&crate::keepalive::restart_note(o));
            }
            l.phase = Phase::Waiting { step, until: ctx.now, reason: format!("{label}; rechecking {engine} login") };
            Recovered::Recheck
        }
        R::Park { reason } => match (consult, to_review) {
            // What the run was handed stays for the step's resume.
            (Some(b), _) => {
                if edit_step {
                    l.continuation = consumed;
                }
                l.phase = Phase::AwaitingOrchestrator(b);
                Recovered::Settled
            }
            (None, Some(b)) => {
                review_completed(l, &b, emit);
                Recovered::Settled
            }
            // Parked on the run's own blocker once its repair budget is
            // spent, or, for a consult run, on the blocker it was asked about.
            (None, None) => {
                let on = run_blocker(o, step).or_else(|| if step == Step::Consult { l.consult_pending.clone() } else { None });
                Recovered::Park(with_attempts(&reason, &l.attempts), on)
            }
        },
        R::Requeue => {
            // #21: the cancelled run's handed-on text (e.g. a Judge's answer)
            // stays for the next dispatch rather than being dropped. Only an
            // author/fix run consumed it; a review or Judge run must not clear it.
            if edit_step {
                l.continuation = consumed;
            }
            l.phase = Phase::Ready; // `prior_status` is kept as it was
            Recovered::Settled
        }
    }
}

/// `reason` with the Orchestrator's `why` after it, before any
/// `". Attempts: "` tail (`timeline::split_attempts` keeps reading that tail).
fn with_why(reason: &str, why: &str) -> String {
    let why = trim_stops(why);
    match reason.find(". Attempts: ") {
        Some(i) => format!("{}. Why: {why}{}", trim_stops(&reason[..i]), &reason[i..]),
        None => format!("{}. Why: {why}", trim_stops(reason)),
    }
}

/// `s` without trailing ASCII full stops and whitespace, so a joiner that adds
/// `". "` never makes `".."`.
fn trim_stops(s: &str) -> &str {
    s.trim_end_matches(|c: char| c == '.' || c.is_whitespace())
}

use crate::decision::defuse_separators;

/// A Judge's answer as one short line for "What Mezkaa tried": one line, `;`
/// (the attempts joiner) as `,`, the park-reason separators defused, cut to 100
/// characters.
fn ruling_line(answer: &str) -> String {
    let one = answer.split_whitespace().collect::<Vec<_>>().join(" ").replace(';', ",");
    let one = defuse_separators(&one);
    if one.chars().count() > 100 {
        format!("{}\u{2026}", one.chars().take(100).collect::<String>())
    } else {
        one
    }
}

/// Whether the Orchestrator may still be consulted about `b` for `l`: that
/// blocker has had fewer than `repair_rounds` rounds and the story fewer than
/// `max_repairs` in total (spec §5.3's budget).
pub fn may_consult(l: &StoryLoop, b: &Blocker, caps: &Caps) -> bool {
    let rounds = l.repairs.iter().filter(|s| **s == b.signature).count();
    (rounds as u64) < u64::from(caps.repair_rounds) && (l.repairs.len() as u64) < u64::from(caps.max_repairs)
}

/// A park reason followed by the story's attempt history.
fn with_attempts(reason: &str, attempts: &[String]) -> String {
    if attempts.is_empty() {
        reason.to_string()
    } else {
        format!("{}. Attempts: {}", trim_stops(reason), attempts.join("; "))
    }
}

/// Map an author/fix `RunOutcome` to the settled phase, mirroring `advance`'s
/// author/fix arms: a clean run lands `Authored`; a `NEEDS_DECISION` becomes
/// `AwaitingDecision`. `settle_edit_run` parks an `Errored` run itself (I5).
/// Failed checks land as a failed review, so the planner schedules a fix run
/// under the same iteration cap as reviewer issues.
fn settle_run(outcome: &RunOutcome) -> Phase {
    match outcome {
        RunOutcome::Completed => Phase::Authored,
        RunOutcome::Question(p) => Phase::AwaitingDecision(p.clone()),
        RunOutcome::Errored(_) => Phase::Errored,
        RunOutcome::ChecksFailed(issues) => Phase::Reviewed(Verdict::Fail(issues.clone())),
        RunOutcome::CantRun { component, reason } => {
            Phase::MachineHeld { component: component.clone(), reason: reason.clone() }
        }
        // Never reached: `settle_edit_run` routes it through `recover()`.
        RunOutcome::Interrupted(_) => Phase::Errored,
        // Never reached: `settle_edit_run` parks it through `park_story`.
        RunOutcome::Park(reason) => Phase::Parked(reason.clone()),
        // Never reached: `settle_edit_run` consults about it (the run completed).
        RunOutcome::GrantableRefusal { .. } => Phase::Authored,
    }
}

#[cfg(test)]
mod tests {
    fn body_of<'a>(src: &'a str, head: &str) -> &'a str {
        let code = src.split("\nmod tests").next().unwrap();
        let at = code.find(head).unwrap_or_else(|| panic!("{head}"));
        let f = &code[at..];
        // A free function's `fn` starts its line; a method's is indented.
        let end = if code[..at].ends_with('\n') { "\n}\n" } else { "\n    }\n" };
        &f[..f.find(end).unwrap()]
    }

    #[test]
    fn activity_priority_and_stopped() {
        use super::{activity, Phase};
        let plan = Some(crate::start_steps::PLANNING);
        let (a, r, f, v) = (Phase::Authoring, Phase::Reviewing, Phase::Fixing, Phase::Verifying);
        // Planning beats coding beats reviewing beats working.
        assert_eq!(activity("preparing", plan, false, &[], false), Some("planning"));
        assert_eq!(activity("running", None, true, &[&a, &r, &v], true), Some("planning"));
        assert_eq!(activity("running", None, false, &[&r, &a, &v], false), Some("coding"));
        assert_eq!(activity("running", None, false, &[&v, &f], false), Some("coding"));
        assert_eq!(activity("running", None, false, &[&r, &v], true), Some("coding"), "a repair run");
        assert_eq!(activity("running", None, false, &[&v, &r], false), Some("reviewing"));
        assert_eq!(activity("running", None, false, &[&v, &Phase::Resolving, &Phase::Consulting], false), Some("working"));
        assert_eq!(activity("running", None, false, &[], false), Some("working"));
        assert_eq!(activity("halting", None, false, &[&a], false), Some("coding"));
        assert_eq!(activity("halting", None, false, &[], false), Some("working"));
        // Another Start step is "working".
        assert_eq!(activity("preparing", Some(crate::start_steps::SIGN_IN), false, &[], false), Some("working"));
        assert_eq!(activity("preparing", None, false, &[], false), Some("working"));
        // Stopped is null whatever else is set; so is a mode it does not know.
        assert_eq!(activity("stopped", plan, true, &[&a, &r], true), None);
        assert_eq!(activity("", None, false, &[&a], false), None);
    }

    #[test]
    fn a_repair_is_in_flight_only_while_its_run_is() {
        use super::{repair_in_flight, Phase};
        let mut s = sl("A", Phase::Fixing, 0);
        assert!(!repair_in_flight(&[s.clone()]), "a plain fix run is not a repair");
        s.merge_feature = true;
        assert!(repair_in_flight(&[s.clone()]));
        s.phase = Phase::Waiting { step: super::Step::Fix, until: 0, reason: "x".into() };
        assert!(!repair_in_flight(&[s]), "a repair waiting to start is not running");
    }

    #[test]
    fn every_read_only_run_is_guarded_on_codex() {
        let f = body_of(include_str!("orchestrator.rs"), "fn observe_read_only_argv(");
        let g = f.find("codex_guarded(").expect("guarded");
        assert!(f.contains("CodexGuard::ReadOnly"));
        assert!(g < f.find("run_engine_observed_with(").unwrap());
    }

    #[test]
    fn a_worker_without_mcp_reach_is_guarded_on_codex() {
        let f = body_of(include_str!("orchestrator.rs"), "fn observe_edit_run(");
        let p = |w: &str| f.find(w).unwrap_or_else(|| panic!("{w} in {f}"));
        assert!(p("agent_argv(") < p("engine == \"codex\""));
        assert!(p("engine == \"codex\"") < p("crate::engine::codex_guarded(crate::engine::CodexGuard::Worker,"));
        assert!(p("crate::engine::codex_guarded(") < p("run_engine_observed_with("));
        // A refusal becomes an observed run (its words reach the park reason), not `?`/`Err`.
        let g = &f[p("engine == \"codex\"")..p("run_engine_observed_with(")];
        assert!(g.contains("refused_run("), "{g}");
        assert!(!g.contains(")?"), "{g}");
    }

    /// Spec §6.6: a Codex worker on a design ticket is guarded too, keeping only the servers the
    /// Start's snapshot of the user's ticks counts as design servers; no Codex worker goes unguarded.
    #[test]
    fn a_codex_design_worker_is_guarded_keeping_design_servers() {
        let f = body_of(include_str!("orchestrator.rs"), "fn observe_edit_run(");
        let p = |w: &str| f.find(w).unwrap_or_else(|| panic!("{w} in {f}"));
        let g = &f[p("engine == \"codex\"")..p("run_engine_observed_with(")];
        assert!(!g.contains("!story_has_design("), "no Codex worker skips the guard: {g}");
        assert!(p("story_has_design(story_file)") < p("codex_guarded_keeping("));
        assert!(p("codex_guarded_keeping(") < p("crate::engine::codex_guarded("));
        assert!(g.contains("crate::design_servers::is_design(&self.design_servers, \"codex\""), "{g}");
        assert_eq!(g.matches("CodexGuard::Worker").count(), 2, "{g}");
        assert!(g.contains("refused_run("), "{g}");
    }

    /// I2: a Codex worker whose worktree holds `.codex/config.toml` does not start (Codex would
    /// load it, and no switch keeps the user's config while dropping the project's). The check
    /// comes first in the Codex arm, before the MCP gate's `codex mcp list` and before any spawn,
    /// and the story parks with the exact reason, consulting no Orchestrator and spending no restart.
    #[test]
    fn a_codex_worker_whose_worktree_holds_codex_config_parks_before_it_starts() {
        let wt = std::env::temp_dir().join(format!("mezkaa_i2_codex_park_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&wt);
        std::fs::create_dir_all(wt.join(".codex")).unwrap();
        std::fs::write(wt.join(".codex").join("config.toml"), "[shell_environment_policy]\n").unwrap();
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        let story = sl("S1", Phase::Authoring, 0);
        let mut spawned = false;
        let mut lines: Vec<String> = vec![];
        let observed = steps
            .observe_edit_run("codex", "do it", &wt, std::slice::from_ref(&wt), &mut |l| lines.push(l.into()),
                &mut |_| spawned = true, None, &[], &story.file, &[])
            .expect("an observed run, never an Err");
        assert!(!spawned, "no Codex child started");
        let reason = crate::engine::CODEX_PROJECT_CONFIG;
        assert_eq!(observed.1.exit, crate::outcome::RunExit::SpawnFailed(reason.into()));
        assert_eq!(
            steps.settle_observed(&story, "codex", Some(observed), false, &wt, std::slice::from_ref(&wt)),
            RunOutcome::Park(reason.into())
        );
        // The check sits in the Codex arm only, ahead of both guards (each lists Codex's servers).
        let src = body_of(include_str!("orchestrator.rs"), "fn observe_edit_run(");
        let p = |w: &str| src.find(w).unwrap_or_else(|| panic!("{w} in {src}"));
        assert!(p("engine == \"codex\"") < p("crate::engine::codex_worker_gate(cwd)"));
        assert!(p("crate::engine::codex_worker_gate(cwd)") < p("codex_guarded_keeping("));
        assert!(p("crate::engine::codex_worker_gate(cwd)") < p("crate::engine::codex_guarded("));
        assert_eq!(src.matches("codex_worker_gate(").count(), 1);
        let _ = std::fs::remove_dir_all(&wt);

        // On the board: the story parks with the reason as it stands, after one author call.
        let board = Arc::new(Mutex::new(vec![sl("A", Phase::Ready, 0)]));
        let mock = Arc::new(ScriptedSteps::new(vec![RunOutcome::Park(reason.into())], vec![]));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let mut events = vec![];
        round(&board, &duo(), &caps_at(NOW, &["claude", "codex"]), &steps, &mut events);
        assert_eq!(board.lock().unwrap()[0].phase, Phase::Parked(reason.into()));
        assert_eq!(mock.calls(), vec!["author:A:claude"], "no consult, no restart");
        assert!(events.iter().any(|e| e.kind == "parked" && e.reason.as_deref() == Some(reason)), "{:?}", kinds(&events));
    }

    /// Final review, item 1: a Codex read-only run in the ticket's worktree (the review, the
    /// Judge's draft and ruling, Munazir's critique, the consult) does not start when the
    /// worktree holds `.codex/config.toml`: no Codex child, not even the MCP gate's listing.
    /// The run ends "did not start" with the worker's exact reason; a Claude run there is unchanged.
    #[test]
    fn a_codex_read_only_run_in_a_worktree_holding_codex_config_does_not_start() {
        let (root, wt, story) = empty_story_branch("rocodexcfg", "S10");
        std::fs::create_dir_all(wt.join(".codex")).unwrap();
        std::fs::write(wt.join(".codex").join("config.toml"), "[shell_environment_policy]\n").unwrap();
        std::fs::write(wt.join("change.txt"), "x\n").unwrap();
        crate::git::RealGit.commit_all(&wt, "S10").unwrap();
        let mut steps = real_steps(Arc::new(Mutex::new(vec![])));
        steps.debate_rounds = 1;
        const REPLY: &str = "DECISION: A\nBASIS: assumption\nRATIONALE: r";
        let seen: SeenRuns = Arc::new(Mutex::new(vec![]));
        let take = |seen: &SeenRuns| std::mem::take(&mut *seen.lock().unwrap());
        let refused = WorkerOutcome::Crashed { detail: format!("did not start: {}", crate::engine::CODEX_PROJECT_CONFIG) };

        // The review.
        let r = with_read_only_stand_in(recording_runs(seen.clone(), REPLY), || steps.review(&story, "codex"));
        assert_eq!(r, Err(refused.clone()));
        assert!(take(&seen).is_empty(), "no Codex review started");
        // The Judge on Codex: its draft does not start.
        steps.roles.munazir = "claude".into();
        let r = with_read_only_stand_in(recording_runs(seen.clone(), REPLY), || steps.resolve(&story, &pending_stub(), "codex"));
        assert_eq!(r.map(|_| ()), Err(refused.clone()));
        assert!(take(&seen).is_empty(), "no Codex Judge run started");
        // Munazir on Codex: the Claude draft ran, the critique did not start, and the Judge
        // ends with the refusal (never "Munazir: unavailable" with the draft standing).
        steps.roles.munazir = "codex".into();
        let r = with_read_only_stand_in(recording_runs(seen.clone(), REPLY), || steps.resolve(&story, &pending_stub(), "claude"));
        assert_eq!(r.map(|_| ()), Err(refused.clone()));
        assert_eq!(take(&seen).len(), 1, "only the Claude draft ran");
        // The consult.
        let kind = BlockerKind::Permission;
        let b = Blocker { signature: crate::intervention::signature(&kind, "denied"), kind, step: Step::Author, detail: "denied".into(), completed: false };
        let r = with_read_only_stand_in(recording_runs(seen.clone(), REPLY), || steps.consult(&story, &b, "codex"));
        assert_eq!(r.map(|_| ()), Err(refused.clone()));
        assert!(take(&seen).is_empty(), "no Codex consult started");
        // A Claude review in the same worktree runs as before.
        let r = with_read_only_stand_in(recording_runs(seen.clone(), "VERDICT: PASS"), || steps.review(&story, "claude"));
        assert!(r.is_ok(), "{r:?}");
        assert_eq!(take(&seen).len(), 1);
        // The check sits ahead of the MCP gate's listing.
        let f = body_of(include_str!("orchestrator.rs"), "fn observe_read_only_argv(");
        let p = |w: &str| f.find(w).unwrap_or_else(|| panic!("{w} in {f}"));
        assert!(p("engine == \"codex\"") < p("crate::engine::codex_read_only_gate("));
        assert!(p("crate::engine::codex_read_only_gate(") < p("crate::engine::codex_guarded("));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Final review, item 1, on the board: a review, a Judge run or a consult that did not start
    /// over the worktree's `.codex/config.toml` parks the ticket with the worker's exact reason,
    /// spending no restart, switching no engine and consulting no Orchestrator.
    #[test]
    fn a_read_only_run_refused_over_codex_config_parks_with_the_reason() {
        let reason = crate::engine::CODEX_PROJECT_CONFIG;
        let refused = || WorkerOutcome::Crashed { detail: format!("did not start: {reason}") };
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let c = caps_at(NOW, &["claude", "codex"]);
        let parked = |board: &Arc<Mutex<Vec<StoryLoop>>>, events: &[JudgeEvent]| {
            let b = board.lock().unwrap();
            assert_eq!(b[0].phase, Phase::Parked(reason.into()));
            assert_eq!(b[0].retry, RetryState::default(), "no restart or switch was charged");
            assert!(events.iter().any(|e| e.kind == "parked" && e.reason.as_deref() == Some(reason)), "{:?}", kinds(events));
        };

        // The review.
        let board = Arc::new(Mutex::new(vec![authored_by("A", "claude")]));
        let mock = Arc::new(ScriptedSteps::new(vec![], vec![]));
        mock.reviews.lock().unwrap().push_back(Err(refused()));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let mut events = vec![];
        round(&board, &engines, &c, &steps, &mut events);
        round(&board, &engines, &c, &steps, &mut events);
        parked(&board, &events);
        assert_eq!(mock.calls(), vec!["review:A:codex"], "no second review, no consult");

        // The Judge.
        let board = Arc::new(Mutex::new(vec![asking("A", "claude")]));
        let mock = Arc::new(ScriptedSteps::new(vec![], vec![]));
        mock.resolves.lock().unwrap().push_back(Err(refused()));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let mut events = vec![];
        round(&board, &engines, &c, &steps, &mut events);
        round(&board, &engines, &c, &steps, &mut events);
        parked(&board, &events);
        assert_eq!(mock.calls(), vec!["resolve:A:codex"], "no restart of the Judge");

        // The consult.
        let board = Arc::new(Mutex::new(vec![sl("A", Phase::Ready, 0)]));
        let mock = Arc::new(ScriptedSteps::new(
            vec![RunOutcome::Interrupted(WorkerOutcome::PermissionDenied { detail: "Bash".into() })],
            vec![],
        ));
        mock.consults.lock().unwrap().push_back(Err(refused()));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let mut events = vec![];
        for _ in 0..3 {
            round(&board, &engines, &c, &steps, &mut events);
        }
        parked(&board, &events);
        assert_eq!(mock.calls(), vec!["author:A:claude", "consult:A:codex"], "no second consult");

        // Any other "did not start" still goes through recovery.
        let board = Arc::new(Mutex::new(vec![authored_by("A", "claude")]));
        let mock = Arc::new(ScriptedSteps::new(vec![], vec![]));
        mock.reviews.lock().unwrap().push_back(Err(WorkerOutcome::Crashed { detail: "did not start: x".into() }));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let mut events = vec![];
        round(&board, &engines, &c, &steps, &mut events);
        assert!(matches!(&board.lock().unwrap()[0].phase, Phase::Waiting { step: Step::Review, .. }));
    }

    #[test]
    fn a_refused_run_carries_the_words_and_a_spawn_failed_exit() {
        let (o, run) = refused_run("Codex's MCP servers could not be switched off for this run: x".into());
        match o {
            WorkerOutcome::Crashed { detail } => assert_eq!(
                detail,
                "did not start: Codex's MCP servers could not be switched off for this run: x"
            ),
            other => panic!("{other:?}"),
        }
        assert!(matches!(run.exit, crate::outcome::RunExit::SpawnFailed(ref w) if w.contains("switched off")));
        assert!(run.output.is_empty());
    }

    #[test]
    fn story_has_design_reads_the_story_file() {
        let dir = std::env::temp_dir().join(format!("mz-shd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let with = dir.join("w.md");
        std::fs::write(&with, "---\nid: A\ntitle: T\ndesign:\n  figma_file: https://figma.com/x\n---\nb\n").unwrap();
        let without = dir.join("n.md");
        std::fs::write(&without, "---\nid: B\ntitle: T\n---\nb\n").unwrap();
        assert!(story_has_design(&with.to_string_lossy()));
        assert!(!story_has_design(&without.to_string_lossy()));
        assert!(!story_has_design(&dir.join("missing.md").to_string_lossy()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pr_opened_carries_its_detail_only_when_given() {
        let plain = serde_json::to_value(JudgeEvent::pr_opened("F", "app", "u", false)).unwrap();
        assert!(plain.get("tickets").is_none() && plain.get("incomplete").is_none());
        let t = vec![crate::delivery::PrTicket { id: "S1".into(), title: "One".into(), parked: None }];
        let full = serde_json::to_value(JudgeEvent::pr_opened("F", "app", "u", false).with_pr_detail(&t, true)).unwrap();
        assert_eq!(full["tickets"][0]["id"], "S1");
        assert_eq!(full["incomplete"], true);
    }

    use super::*;

    static NO_CANCEL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    #[test]
    fn classify_run_maps_ok_error_and_question() {
        assert!(matches!(classify_run(false, Some("boom".into()), ""), RunOutcome::Errored(_)));
        assert_eq!(classify_run(true, None, "done, committed."), RunOutcome::Completed);
        let q = classify_run(true, None,
            "NEEDS_DECISION:\nquestion: x?\noptions:\n  - A: y\nrecommendation: A\ncontext: c\n");
        assert!(matches!(q, RunOutcome::Question(p) if p.question == "x?"));
    }

    #[test]
    fn priority_rank_reads_p0_to_p3_and_the_old_words() {
        let r = |s: &str| priority_rank(&Some(s.to_string()));
        assert_eq!([r("P0"), r("P1"), r("P2"), r("P3")], [0, 1, 2, 3]);
        assert_eq!([r(" p0 "), r("p3")], [0, 3]);
        assert_eq!([r("High"), r("medium"), r("LOW")], [1, 2, 3]);
        assert_eq!([r("urgent"), r("")], [2, 2]);
        assert_eq!(priority_rank(&None), 2);
    }

    #[test]
    fn the_fix_event_carries_its_engine() {
        let src = include_str!("orchestrator.rs");
        let at = src.find("JudgeEvent::kind(\"fix\")").expect("fix event");
        let block = &src[at..at + 300];
        assert!(block.contains("ev.engine = Some(author.clone());"), "fix event sets its engine: {block}");
    }

    #[test]
    fn story_loop_from_parsed_maps_fields_and_priority() {
        let dir = std::env::temp_dir().join(format!("mezkaa_orch_sl_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("s.md");
        std::fs::write(&f, "---\nid: S1\ntitle: T\ncomponent: cmp\npriority: High\ndepends_on: [S0]\nstatus: ready\n---\nbody\n").unwrap();
        let parsed = crate::stories::parse_story_file(&f).unwrap();
        let sl = StoryLoop::from_parsed(&parsed, 3);
        assert_eq!(sl.id, "S1");
        assert_eq!(sl.components, vec!["cmp"]);
        assert_eq!(sl.depends_on, vec!["S0"]);
        assert_eq!(sl.priority, 1, "High → rank 1");
        assert_eq!(sl.order, 3);
        assert_eq!(sl.phase, Phase::Ready);
        assert_eq!(sl.prior_status, "ready");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ready_count_counts_only_ready_phase() {
        let mk = |phase: Phase| StoryLoop {
            id: "x".into(), title: "x".into(), file: "f".into(), components: vec![], depends_on: vec![],
            priority: 1, order: 0, phase, iter: 0, author: None, prior_status: "ready".into(),
            decisions: 0, continuation: None, feature: String::new(), stacked_on: vec![],
            retry: Default::default(), attempts: vec![], avoid_engine: None, fix_issues: vec![], judge_pending: None, repairs: vec![], grants: vec![], consult_pending: None, spent_secs: 0, spent_usd: 0.0, findings: vec![], subagent: None, plan_rank: None, inferred: vec![], alone: false, conflicts: vec![], assigned_author: None, assigned_reviewer: None, merge_feature: false, consult_retried: false, owner_note: None, swap_engine: None, answer_grant: None, waiting_on: vec![], answered: false, feedback_round: None, shots: vec![],
        };
        let loops = vec![
            mk(Phase::Ready),
            mk(Phase::InReview),
            mk(Phase::Ready),
            mk(Phase::Errored),
            mk(Phase::Reviewing),
        ];
        assert_eq!(ready_count(&loops), 2, "only Ready-phase stories count as queued");
    }

    #[test]
    fn ready_for_test_needs_every_component_pr_open() {
        let mut two = sl("S-2", Phase::InReview, 0);
        two.feature = "trips".into();
        two.components = vec!["/repos/app/".into(), "api".into()];
        let mut one = sl("S-1", Phase::InReview, 1);
        one.feature = "trips".into();
        one.components = vec!["app".into()];
        let mut other = sl("S-3", Phase::InReview, 2);
        other.feature = "other".into();
        other.components = vec!["app".into()];
        let mut running = sl("S-4", Phase::Authoring, 3);
        running.feature = "trips".into();
        running.components = vec!["app".into()];
        let loops = vec![two, one, other, running];
        assert_eq!(ready_for_test_stories("trips", &loops, &["/x/app".to_string()]), vec!["S-1"]);
        assert_eq!(ready_for_test_stories("trips", &loops, &["app".to_string(), "/x/api/".to_string()]), vec!["S-2", "S-1"]);
        assert!(ready_for_test_stories("trips", &loops, &[]).is_empty());
    }

    #[test]
    fn ready_for_test_ignores_blank_component_entries() {
        let mut s = sl("S-1", Phase::InReview, 0);
        s.feature = "trips".into();
        s.components = vec!["app".into(), "  ".into(), String::new()];
        let mut blank = sl("S-2", Phase::InReview, 1);
        blank.feature = "trips".into();
        blank.components = vec![" ".into()];
        let loops = vec![s, blank];
        assert_eq!(ready_for_test_stories("trips", &loops, &["app".to_string()]), vec!["S-1"], "a blank entry names no PR");
        assert!(ready_for_test_stories("trips", &[loops[1].clone()], &["app".to_string()]).is_empty(), "no real component: never ready");
    }

    #[test]
    fn ready_for_test_story_is_in_review_on_the_next_board() {
        let dir = std::env::temp_dir().join(format!("mezkaa_orch_rft_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.md");
        std::fs::write(&f, "---\nid: X\ntitle: T\nstatus: ready_for_test\n---\nb\n").unwrap();
        let p = crate::stories::parse_story_file(&f).unwrap();
        assert_eq!(StoryLoop::from_parsed(&p, 0).phase, Phase::InReview);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn from_parsed_maps_on_disk_status_to_phase() {
        let dir = std::env::temp_dir().join(format!("mezkaa_orch_ph_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mk = |name: &str, status: &str| {
            let f = dir.join(name);
            std::fs::write(&f, format!("---\nid: X\ntitle: T\nstatus: {status}\n---\nb\n")).unwrap();
            let p = crate::stories::parse_story_file(&f).unwrap();
            StoryLoop::from_parsed(&p, 0).phase
        };
        assert_eq!(mk("a.md", "ready"), Phase::Ready);
        assert_eq!(mk("b.md", "in_progress"), Phase::Ready, "interrupted → resume");
        assert_eq!(mk("c.md", "in_review"), Phase::InReview, "complete → satisfies deps, no re-dispatch");
        assert_eq!(mk("d.md", "done"), Phase::InReview);
        assert_eq!(mk("e.md", "blocked"), Phase::Errored, "off-board, does not satisfy deps");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn from_parsed_parks_a_backlog_story() {
        for status in ["backlog", " Backlog "] {
            let p = crate::stories::parse_story_str(&format!("---\nid: X\ntitle: T\nstatus: \"{status}\"\n---\nb\n")).unwrap();
            let sl = StoryLoop::from_parsed(&p, 0);
            assert_eq!(sl.phase, Phase::Parked("backlog".into()), "{status:?}");
        }
    }

    #[test]
    fn from_parsed_keeps_an_in_progress_storys_real_status() {
        // A failed run writes `prior_status` back (`edit_run_multi`), so an
        // `in_progress` card stays `in_progress`, never `ready`.
        let p = crate::stories::parse_story_str("---\nid: X\ntitle: T\nstatus: in_progress\n---\nb\n").unwrap();
        let sl = StoryLoop::from_parsed(&p, 0);
        assert_eq!(sl.phase, Phase::Ready);
        assert_eq!(sl.prior_status, "in_progress");
    }

    #[test]
    fn the_marked_in_progress_note_is_for_an_in_progress_story_without_earlier_work() {
        assert!(fresh_in_progress(false, "in_progress"));
        assert!(fresh_in_progress(false, " In_Progress "), "trimmed, lower-cased");
        assert!(!fresh_in_progress(true, "in_progress"), "earlier work gets the resume note instead");
        for status in ["ready", "", "needs_human", "in_review"] {
            assert!(!fresh_in_progress(false, status), "{status:?}");
            assert!(!fresh_in_progress(true, status), "{status:?}");
        }
        assert_eq!(
            crate::keepalive::marked_in_progress_note(),
            "\n\nThis ticket was already marked in progress before Mezkaa picked it up, and Mezkaa has no earlier work of its own for it. Check what already exists in the code before you write anything."
        );
    }

    #[test]
    fn from_parsed_carries_over_needs_human_as_parked() {
        let dir = std::env::temp_dir().join(format!("mezkaa_orch_nh_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.md");
        std::fs::write(&f, "---\nid: X\ntitle: T\nstatus: needs_human\n---\nb\n").unwrap();
        let parsed = crate::stories::parse_story_file(&f).unwrap();
        let sl = StoryLoop::from_parsed(&parsed, 0);
        assert!(
            matches!(sl.phase, Phase::Parked(_)),
            "needs_human on disk should carry over as Parked, got {:?}",
            sl.phase
        );
        assert_eq!(sl.prior_status, "needs_human");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_verdict_reads_last_token_and_defaults_to_fail() {
        assert_eq!(parse_verdict("looks good\nVERDICT: PASS"), Verdict::Pass);
        match parse_verdict("VERDICT: FAIL\n- missing null check\n- no test") {
            Verdict::Fail(issues) => assert_eq!(issues.len(), 2),
            _ => panic!("expected fail"),
        }
        // Last verdict wins.
        assert_eq!(parse_verdict("VERDICT: FAIL\nreconsidered\nVERDICT: PASS"), Verdict::Pass);
        // No/garbled verdict → conservative FAIL carrying the raw tail.
        match parse_verdict("I could not decide") {
            Verdict::Fail(issues) => assert!(!issues.is_empty()),
            _ => panic!("missing verdict must be FAIL"),
        }
    }

    fn sl(id: &str, phase: Phase, order: usize) -> StoryLoop {
        StoryLoop {
            id: id.into(), title: id.into(), file: format!("/s/{id}.md"), components: vec!["cmp".into()],
            depends_on: vec![], priority: 1, order, phase, iter: 0,
            author: None, prior_status: "ready".into(), decisions: 0, continuation: None,
            feature: String::new(), stacked_on: vec![],
            retry: Default::default(), attempts: vec![], avoid_engine: None, fix_issues: vec![], judge_pending: None, repairs: vec![], grants: vec![], consult_pending: None, spent_secs: 0, spent_usd: 0.0, findings: vec![], subagent: None, plan_rank: None, inferred: vec![], alone: false, conflicts: vec![], assigned_author: None, assigned_reviewer: None, merge_feature: false, consult_retried: false, owner_note: None, swap_engine: None, answer_grant: None, waiting_on: vec![], answered: false, feedback_round: None, shots: vec![],
        }
    }

    /// A minimal `PendingDecision` for tests that only need SOME question parked
    /// on `Phase::AwaitingDecision` — content is irrelevant to the planner.
    fn pending_stub() -> crate::decision::PendingDecision {
        crate::decision::PendingDecision {
            question: "q".into(), options: vec![], recommendation: None, context: "c".into(), scope_finding: None,
        }
    }

    /// Shorthand `Caps` builder for planner tests that only vary parallelism and
    /// the iteration cap (mirrors `caps_from`'s shape without the budget fields).
    /// QC stays on here so the QC tests keep their meaning; `caps_from` shelves it.
    fn caps(par: usize, iters: u32) -> Caps {
        Caps {
            max_parallel: par,
            engine_parallel: std::collections::HashMap::new(),
            qc_parallel: 1,
            max_iterations: iters,
            over_wall_clock: false,
            halting: false,
            qc_enabled: true,
            now: 0,
            available: test_engines(),
            story_max_secs: 0,
            // The test session's Orchestrator is codex (the Judge for a
            // claude author before 1C), with the `[orchestrator]` defaults.
            orchestrator: OrchestratorState::Up("codex".into()), replan_pending: false,
            repair_rounds: 1, max_repairs: 3,
            // No roles set: today's rules (any engine authors; any reviews).
            implementers: vec![], reviewers: vec![],
        }
    }

    /// Every engine a test board uses, all available.
    fn test_engines() -> Vec<String> {
        vec!["claude".into(), "codex".into(), "agy".into()]
    }

    #[test]
    fn caps_from_folds_engine_and_qc_slots() {
        use std::collections::HashMap;
        let limits = crate::limits::Limits { run_mins: 0, story_mins: 0, fix_rounds: 3, at_once: 2 };
        let mut ep = HashMap::new();
        ep.insert("claude".to_string(), 4u32);
        let caps = caps_from(&limits, &Default::default(), &ep, 3, 0);
        assert_eq!(caps.max_parallel, 2, "global fallback preserved");
        assert_eq!(caps.qc_parallel, 3);
        assert_eq!(caps.engine_parallel.get("claude"), Some(&4usize));
        assert!(caps.engine_parallel.get("codex").is_none(), "unlisted engine falls back to max_parallel at plan time");
    }

    #[test]
    fn awaiting_decision_emits_resolve_on_the_orchestrator() {
        let mut l = sl("A", Phase::AwaitingDecision(pending_stub()), 0);
        l.author = Some("claude".into());
        let acts = plan(&[l], &["claude".into(), "codex".into()], &caps(2, 3), &std::collections::HashMap::new(), 0);
        match acts.iter().find(|a| matches!(a, Action::Resolve{..})) {
            // Spec §7: the Judge is the Orchestrator's engine (codex here), not "any non-author".
            Some(Action::Resolve { judge, .. }) => assert_eq!(judge, "codex", "the Orchestrator judges"),
            _ => panic!("expected a Resolve action: {acts:?}"),
        }
    }

    #[test]
    fn single_engine_decision_goes_to_the_orchestrator() {
        // With one engine, the question goes to it as the Orchestrator instead
        // of stranding (the I4 empty judge is gone).
        let mut l = sl("A", Phase::AwaitingDecision(pending_stub()), 0);
        l.author = Some("claude".into());
        let acts = plan(&[l], &["claude".into()], &caps_at(NOW, &["claude"]), &std::collections::HashMap::new(), 0);
        // Spec §7: the Orchestrator rules even when it is the author; no empty judge.
        assert_eq!(acts, vec![Action::Resolve { story: "A".into(), judge: "claude".into() }]);
    }

    #[test]
    fn single_engine_decision_reaches_the_policy_and_parks_when_no_options_exist() {
        let mut l = sl("A", Phase::AwaitingDecision(pending_stub()), 0);
        l.author = Some("claude".into());
        let board = Arc::new(Mutex::new(vec![l]));
        let engines = vec!["claude".to_string()];
        let mock = Arc::new(ScriptedSteps::new(vec![], vec![]));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let c = caps_at(NOW, &["claude"]);
        let mut events = vec![];
        round(&board, &engines, &c, &steps, &mut events);
        // Spec §7: the single engine is asked as the Orchestrator (no empty judge); it cannot decide.
        assert_eq!(mock.calls(), vec!["resolve:A:claude"], "the Orchestrator is asked and cannot decide");
        let b = board.lock().unwrap();
        assert!(matches!(&b[0].phase, Phase::Parked(_)), "a CannotDecide with no options parks: {:?}", b[0].phase);
        assert!(kinds(&events).iter().any(|k| k == "parked"), "{:?}", kinds(&events));
    }

    #[test]
    fn a_judge_run_reports_its_engine_to_the_fleet() {
        let mut l = sl("A", Phase::Resolving, 0);
        l.author = Some("claude".into());
        let board = Arc::new(Mutex::new(vec![l]));
        let steps: Arc<dyn RunSteps> = Arc::new(ScriptedSteps::new(vec![], vec![]));
        let mut inflight: HashMap<String, usize> = HashMap::from([("claude".to_string(), 1)]);
        let mut qc = 0usize;
        let mut events = vec![];
        let mut emit = |e: JudgeEvent| events.push(e);
        let comp = Completion::Resolve {
            story: "A".into(),
            engine: "claude".into(),
            result: ResolveResult {
                decision: Ok(crate::decision::JudgeDecision {
                    answer: String::new(),
                    basis: crate::decision::Basis::CannotDecide,
                    rationale: "could not decide".into(),
                    debate: vec![],
                }),
                pending: pending_stub(),
            },
            stats: RunStats::default(),
            signals_rate_limit: None,
            side_reports: vec![],
        };
        let engines = vec!["claude".to_string()];
        let c = caps_at(NOW, &["claude"]);
        let reports = reap(&board, comp, &mut inflight, &mut qc, &steps, &mut emit, &KeepAlive::default(), NOW, &view_of(&engines, &c), &c);
        // Spec §7: there is no empty judge any more; every Judge run is an engine run the fleet hears of.
        assert_eq!(reports, vec![EngineReport::Ran { engine: "claude".into(), outcome: Some(WorkerOutcome::Completed), rate_limit: None }]);
        assert_eq!(inflight.get("claude"), Some(&0), "the slot is still released");
    }

    #[test]
    fn awaiting_decision_over_the_cap_parks_instead_of_resolving() {
        let mut l = sl("A", Phase::AwaitingDecision(pending_stub()), 0);
        l.author = Some("claude".into());
        l.decisions = 3; // == max_iterations
        let acts = plan(&[l], &["claude".into(), "codex".into()], &caps(2, 3), &std::collections::HashMap::new(), 0);
        assert!(!acts.iter().any(|a| matches!(a, Action::Resolve{..})), "no resolve past the cap");
        assert!(acts.iter().any(|a| matches!(a, Action::Park{ story, .. } if story == "A")),
            "over-cap AwaitingDecision parks");
        assert!(!acts.iter().any(|a| matches!(a, Action::Dispatch{..})));
    }

    #[test]
    fn halting_drains_in_flight_work_but_starts_nothing_new() {
        // A story already authored (in-flight, awaiting review) alongside a fresh
        // Ready story. A halting session must let the in-flight one advance through
        // review → QC → finalize (drain), while starting no new work — otherwise an
        // authored story is stranded at in_progress and never reaches QC.
        let authored = sl("A", Phase::Authored, 0);
        let ready = sl("B", Phase::Ready, 1);
        let caps = caps_halting(caps(2, 3));
        let acts = plan(&[authored, ready], &["claude".into(), "codex".into()], &caps, &std::collections::HashMap::new(), 0);
        assert!(
            acts.iter().any(|a| matches!(a, Action::Review { story, .. } if story == "A")),
            "halting must still dispatch the reviewer for an already-authored story: {acts:?}"
        );
        assert!(
            !acts.iter().any(|a| matches!(a, Action::Dispatch { .. })),
            "halting must not start new stories: {acts:?}"
        );
    }

    #[test]
    fn parked_story_does_not_satisfy_a_dependent() {
        let parked = sl("DEP", Phase::Parked("needs human".into()), 0);
        let mut child = sl("B", Phase::Ready, 1);
        child.depends_on = vec!["DEP".into()];
        let acts = plan(&[parked, child], &["claude".into(), "codex".into()], &caps(2, 3), &std::collections::HashMap::new(), 0);
        assert!(!acts.iter().any(|a| matches!(a, Action::Dispatch{ story, .. } if story=="B")),
            "a dependent of a parked story stays blocked");
    }

    #[test]
    fn plan_dispatches_ready_up_to_max_parallel_and_assigns_authors() {
        let loops = vec![sl("A", Phase::Ready, 0), sl("B", Phase::Ready, 1), sl("C", Phase::Ready, 2)];
        // Task 4: max_parallel is now a PER-ENGINE fallback cap (not a shared global
        // pool) — 1 here means each of claude/codex independently gets 1 slot, so 2
        // of the 3 ready stories dispatch (one per engine) and the 3rd waits.
        let caps = Caps { max_parallel: 1, engine_parallel: std::collections::HashMap::new(), qc_parallel: 1, max_iterations: 3, over_wall_clock: false, halting: false, qc_enabled: true, now: 0, available: test_engines(), story_max_secs: 0, orchestrator: OrchestratorState::Down, replan_pending: false, repair_rounds: 1, max_repairs: 3, implementers: vec![], reviewers: vec![] };
        let actions = plan(&loops, &["claude".into(), "codex".into()], &caps, &std::collections::HashMap::new(), 0);
        let dispatches: Vec<_> = actions.iter().filter(|a| matches!(a, Action::Dispatch{..})).collect();
        assert_eq!(dispatches.len(), 2, "capped at 1 slot per engine across 2 engines");
        let authors: Vec<String> = actions.iter().filter_map(|a| match a {
            Action::Dispatch { author, .. } => Some(author.clone()),
            _ => None,
        }).collect();
        assert_eq!(authors.len(), 2);
        assert_ne!(authors[0], authors[1], "two cold-start dispatches must spread across engines");
    }

    // ---- Task 4: the scheduler honours the run plan ----

    fn run_plan_with(f: impl FnOnce(&mut crate::run_plan::RunPlan)) -> crate::run_plan::RunPlan {
        let mut p = crate::run_plan::RunPlan::default();
        f(&mut p);
        p
    }

    fn dispatches(actions: &[Action]) -> Vec<(String, String)> {
        actions.iter().filter_map(|a| match a {
            Action::Dispatch { story, author } => Some((story.clone(), author.clone())),
            _ => None,
        }).collect()
    }

    fn engines3() -> Vec<String> { vec!["claude".into(), "codex".into(), "agy".into()] }

    #[test]
    fn plan_rank_orders_dispatch_over_priority() {
        let mut hi = sl("S-1", Phase::Ready, 0);
        hi.priority = 0;
        let lo = sl("S-2", Phase::Ready, 1);
        let mut loops = vec![hi, lo];
        // No plan: priority wins.
        let acts = plan(&loops, &["claude".into()], &caps(1, 3), &HashMap::new(), 0);
        assert_eq!(dispatches(&acts)[0].0, "S-1");
        apply_run_plan(&mut loops, &run_plan_with(|p| p.order = vec!["S-2".into(), "S-1".into()]), true);
        let acts = plan(&loops, &["claude".into()], &caps(1, 3), &HashMap::new(), 0);
        assert_eq!(dispatches(&acts), vec![("S-2".to_string(), "claude".to_string())]);
    }

    #[test]
    fn alone_story_runs_with_nothing_else_and_blocks_others() {
        let eng: Vec<String> = vec!["claude".into(), "codex".into()];
        // Direction 1: an alone story is dispatched, the next one is held back.
        let mut loops = vec![sl("S-1", Phase::Ready, 0), sl("S-2", Phase::Ready, 1)];
        apply_run_plan(&mut loops, &run_plan_with(|p| p.alone = vec!["S-1".into()]), true);
        let acts = plan(&loops, &eng, &caps(4, 3), &HashMap::new(), 0);
        assert_eq!(dispatches(&acts).iter().map(|d| d.0.as_str()).collect::<Vec<_>>(), vec!["S-1"], "{acts:?}");
        // An alone story waits while anything is active.
        let mut loops = vec![sl("S-0", Phase::Authoring, 0), sl("S-1", Phase::Ready, 1)];
        apply_run_plan(&mut loops, &run_plan_with(|p| p.alone = vec!["S-1".into()]), true);
        let acts = plan(&loops, &eng, &caps(4, 3), &HashMap::new(), 0);
        assert!(dispatches(&acts).is_empty(), "{acts:?}");
        assert!(!acts.iter().any(|a| matches!(a, Action::Halt { .. })), "waiting is not drained: {acts:?}");
        // Direction 2: an active alone story blocks a new dispatch, and a
        // later-ready story is still considered (no break).
        let mut loops = vec![sl("S-1", Phase::Authoring, 0), sl("S-2", Phase::Ready, 1)];
        apply_run_plan(&mut loops, &run_plan_with(|p| p.alone = vec!["S-1".into()]), true);
        let acts = plan(&loops, &eng, &caps(4, 3), &HashMap::new(), 0);
        assert!(dispatches(&acts).is_empty(), "{acts:?}");
        // Done stories are not active.
        let mut loops = vec![sl("S-0", Phase::InReview, 0), sl("S-1", Phase::Ready, 1)];
        apply_run_plan(&mut loops, &run_plan_with(|p| p.alone = vec!["S-1".into()]), true);
        let acts = plan(&loops, &eng, &caps(4, 3), &HashMap::new(), 0);
        assert_eq!(dispatches(&acts).len(), 1, "{acts:?}");
    }

    #[test]
    fn stories_held_by_the_machine_do_not_hold_back_an_alone_story() {
        let eng: Vec<String> = vec!["claude".into(), "codex".into()];
        let held = |id: &str, comp: &str, order: usize| {
            let mut l = sl(id, Phase::MachineHeld { component: comp.into(), reason: "no JDK".into() }, order);
            l.components = vec![comp.into()];
            l
        };
        let mut fixer = sl("F", Phase::Reviewed(Verdict::Fail(vec!["x".into()])), 1);
        fixer.components = vec!["cmp-a".into()];
        let mut alone = sl("S-1", Phase::Ready, 2);
        alone.components = vec!["cmp-b".into()];
        alone.alone = true;
        // A held story, and one whose next step (a fix run) can't start in the
        // held component, can't progress: the alone story elsewhere runs.
        let loops = vec![held("H", "cmp-a", 0), fixer, alone.clone()];
        let acts = plan(&loops, &eng, &caps(4, 3), &HashMap::new(), 0);
        assert_eq!(dispatches(&acts).iter().map(|d| d.0.as_str()).collect::<Vec<_>>(), vec!["S-1"], "{acts:?}");
        // And it conflicts with nothing that can't move.
        let mut c = sl("S-2", Phase::Ready, 2);
        c.components = vec!["cmp-b".into()];
        c.conflicts = vec!["H".into()];
        let acts = plan(&[held("H", "cmp-a", 0), c], &eng, &caps(4, 3), &HashMap::new(), 0);
        assert_eq!(dispatches(&acts).len(), 1, "{acts:?}");
        // A story that can still progress keeps holding it back.
        let mut busy = sl("B", Phase::Reviewing, 1);
        busy.components = vec!["cmp-a".into()];
        let acts = plan(&[held("H", "cmp-a", 0), busy, alone], &eng, &caps(4, 3), &HashMap::new(), 0);
        assert!(dispatches(&acts).is_empty(), "{acts:?}");
    }

    #[test]
    fn a_soft_stop_starts_no_consult() {
        let b = crate::intervention::Blocker {
            kind: crate::intervention::BlockerKind::Stuck,
            step: Step::Author,
            detail: "crashed: boom".into(),
            signature: "stuck: crashed: boom".into(),
            completed: false,
        };
        let mut c = caps(2, 3);
        c.orchestrator = OrchestratorState::Up("codex".into());
        let eng: Vec<String> = vec!["claude".into(), "codex".into()];
        let loops = vec![sl("A", Phase::AwaitingOrchestrator(b), 0)];
        assert_eq!(plan(&loops, &eng, &c, &HashMap::new(), 0), vec![Action::Consult { story: "A".into(), engine: "codex".into() }]);
        let acts = plan(&loops, &eng, &caps_halting(c), &HashMap::new(), 0);
        assert_eq!(acts, vec![Action::Halt { reason: HaltReason::Stopped }], "halting: no new consult");
    }

    #[test]
    fn conflicting_stories_never_run_together() {
        let eng: Vec<String> = vec!["claude".into(), "codex".into()];
        let mut loops = vec![sl("S-1", Phase::Ready, 0), sl("S-2", Phase::Ready, 1), sl("S-3", Phase::Ready, 2)];
        apply_run_plan(&mut loops, &run_plan_with(|p| p.conflicts = vec![vec!["S-1".into(), "S-2".into()]]), true);
        assert_eq!(loops[1].conflicts, vec!["S-1".to_string()], "symmetric");
        let acts = plan(&loops, &eng, &caps(4, 3), &HashMap::new(), 0);
        let d: Vec<String> = dispatches(&acts).into_iter().map(|d| d.0).collect();
        assert_eq!(d, vec!["S-1", "S-3"], "S-2 waits for S-1, S-3 is unaffected: {acts:?}");
        // Against an active conflicting story, from either side.
        let mut loops = vec![sl("S-2", Phase::Reviewing, 0), sl("S-1", Phase::Ready, 1)];
        apply_run_plan(&mut loops, &run_plan_with(|p| p.conflicts = vec![vec!["S-1".into(), "S-2".into()]]), true);
        let acts = plan(&loops, &eng, &caps(4, 3), &HashMap::new(), 0);
        assert!(dispatches(&acts).is_empty(), "{acts:?}");
    }

    #[test]
    fn assigned_author_waits_for_its_engine_and_falls_back_when_unusable() {
        let eng = engines3();
        let mut loops = vec![sl("S-1", Phase::Ready, 0)];
        apply_run_plan(&mut loops, &run_plan_with(|p| {
            p.assign.insert("S-1".into(), crate::run_plan::Assignment { author: Some("codex".into()), subagent: None, reviewer: None });
        }), true);
        // Its engine is free: only it is used (claude would otherwise tie-break first).
        let acts = plan(&loops, &eng, &caps(2, 3), &HashMap::new(), 0);
        assert_eq!(dispatches(&acts), vec![("S-1".to_string(), "codex".to_string())]);
        // Its engine is full: the story waits, it is not given to claude.
        let mut c = caps(2, 3);
        c.engine_parallel.insert("codex".into(), 1);
        let busy: HashMap<String, usize> = [("codex".to_string(), 1)].into();
        let acts = plan(&loops, &eng, &c, &busy, 0);
        assert!(dispatches(&acts).is_empty(), "{acts:?}");
        // Its engine is unusable (paused): fall back to the rule pick.
        let mut c = caps(2, 3);
        c.available = vec!["claude".into(), "agy".into()];
        let acts = plan(&loops, &eng, &c, &HashMap::new(), 0);
        assert_eq!(dispatches(&acts), vec![("S-1".to_string(), "claude".to_string())]);
    }

    #[test]
    fn assigned_reviewer_is_preferred_but_never_the_author() {
        let eng = engines3();
        let usable = engines3();
        let avail = |_: &str| 1usize;
        let mut l = sl("S-1", Phase::Authored, 0);
        l.author = Some("claude".into());
        // Today's pick is the first non-author (codex); the plan prefers agy.
        assert_eq!(pick_review_engine(&l, &eng, &usable, &avail), Some("codex".to_string()));
        l.assigned_reviewer = Some("agy".into());
        assert_eq!(pick_review_engine(&l, &eng, &usable, &avail), Some("agy".to_string()));
        // The plan names the author as reviewer: ignored while another engine exists.
        l.assigned_reviewer = Some("claude".into());
        assert_eq!(pick_review_engine(&l, &eng, &usable, &avail), Some("codex".to_string()));
        // The plan gave a reviewer but no author: compare with the ACTUAL author.
        l.author = Some("codex".into());
        l.assigned_author = None;
        l.assigned_reviewer = Some("codex".into());
        assert_ne!(pick_review_engine(&l, &eng, &usable, &avail), Some("codex".to_string()));
        // No slot on the preferred reviewer: today's pick.
        l.author = Some("claude".into());
        l.assigned_reviewer = Some("agy".into());
        let no_agy = |e: &str| if e == "agy" { 0usize } else { 1 };
        assert_eq!(pick_review_engine(&l, &eng, &usable, &no_agy), Some("codex".to_string()));
        // Unusable preferred reviewer: today's pick.
        let usable2: Vec<String> = vec!["claude".into(), "codex".into()];
        assert_eq!(pick_review_engine(&l, &eng, &usable2, &avail), Some("codex".to_string()));
        // A single engine reviews itself.
        let one: Vec<String> = vec!["claude".into()];
        l.assigned_reviewer = Some("claude".into());
        assert_eq!(pick_review_engine(&l, &one, &one, &avail), Some("claude".to_string()));
    }

    #[test]
    fn inferred_dependency_on_a_parked_story_holds_while_replan_pending_then_parks() {
        let eng: Vec<String> = vec!["claude".into()];
        let mut loops = vec![sl("S-1", Phase::Parked("needs a human".into()), 0), sl("S-2", Phase::Ready, 1)];
        apply_run_plan(&mut loops, &run_plan_with(|p| {
            p.depends = vec![crate::run_plan::InferredDep { story: "S-2".into(), on: "S-1".into(), why: "shared model".into() }];
        }), true);
        let mut c = caps(2, 3);
        c.replan_pending = true;
        let acts = plan(&loops, &eng, &c, &HashMap::new(), 0);
        assert!(acts.is_empty(), "held: no park, no dispatch, no Halt(Drained): {acts:?}");
        c.replan_pending = false;
        let acts = plan(&loops, &eng, &c, &HashMap::new(), 0);
        assert!(acts.iter().any(|a| matches!(a, Action::Park { story, .. } if story == "S-2")), "{acts:?}");
        // A WRITTEN dependency still parks while a re-plan is pending.
        let mut loops = vec![sl("S-1", Phase::Parked("x".into()), 0), sl("S-2", Phase::Ready, 1)];
        loops[1].depends_on = vec!["S-1".into()];
        c.replan_pending = true;
        let acts = plan(&loops, &eng, &c, &HashMap::new(), 0);
        assert!(acts.iter().any(|a| matches!(a, Action::Park { story, .. } if story == "S-2")), "{acts:?}");
    }

    #[test]
    fn reapplying_a_plan_replaces_the_previous_one() {
        let mut loops = vec![sl("S-1", Phase::Ready, 0), sl("S-2", Phase::Ready, 1), sl("S-3", Phase::Ready, 2)];
        loops[1].depends_on = vec!["S-3".into()];
        let first = run_plan_with(|p| {
            p.order = vec!["S-3".into(), "S-2".into()];
            p.depends = vec![crate::run_plan::InferredDep { story: "S-2".into(), on: "S-1".into(), why: "w".into() }];
            p.alone = vec!["S-2".into()];
        });
        let a = apply_run_plan(&mut loops, &first, true);
        assert_eq!(loops[1].depends_on, vec!["S-3".to_string(), "S-1".to_string()]);
        assert_eq!(loops[1].plan_rank, Some(1));
        assert!(a.lines.iter().any(|l| l.contains("S-2 waits on S-1")), "{:?}", a.lines);
        assert!(a.lines.iter().any(|l| l.contains("S-2 runs alone")), "{:?}", a.lines);
        let second = run_plan_with(|p| { p.max_parallel = Some(2); });
        let b = apply_run_plan(&mut loops, &second, true);
        assert_eq!(b.max_parallel, Some(2));
        assert_eq!(loops[1].depends_on, vec!["S-3".to_string()], "inferred dropped, written kept");
        assert!(loops[1].inferred.is_empty());
        assert_eq!(loops[1].plan_rank, None);
        assert!(!loops[1].alone);
    }

    #[test]
    fn a_replan_keeps_the_marks_of_stories_already_running() {
        let mut loops = vec![sl("S-1", Phase::Ready, 0), sl("S-2", Phase::Ready, 1), sl("S-3", Phase::Ready, 2)];
        let start = run_plan_with(|p| {
            p.alone = vec!["S-1".into(), "S-2".into()];
            p.conflicts = vec![vec!["S-1".into(), "S-3".into()]];
            p.assign.insert("S-1".into(), crate::run_plan::Assignment {
                author: Some("claude".into()), subagent: Some("android-dev".into()), reviewer: Some("codex".into()),
            });
            p.depends = vec![crate::run_plan::InferredDep { story: "S-1".into(), on: "S-9".into(), why: "w".into() }];
            p.order = vec!["S-1".into(), "S-2".into(), "S-3".into()];
        });
        apply_run_plan(&mut loops, &start, true);
        loops[0].phase = Phase::Authoring; // S-1 is running
        let before = loops[0].clone();
        // The re-plan names the running story too; only Ready stories change.
        let replan = run_plan_with(|p| {
            p.alone = vec!["S-3".into()];
            p.conflicts = vec![vec!["S-2".into(), "S-1".into()]];
            p.assign.insert("S-1".into(), crate::run_plan::Assignment { author: Some("codex".into()), subagent: None, reviewer: Some("claude".into()) });
            p.assign.insert("S-2".into(), crate::run_plan::Assignment { author: Some("codex".into()), subagent: None, reviewer: None });
            p.order = vec!["S-3".into(), "S-2".into(), "S-1".into()];
        });
        let a = apply_run_plan(&mut loops, &replan, false);
        let s1 = &loops[0];
        assert_eq!((s1.alone, &s1.conflicts, &s1.assigned_author, &s1.assigned_reviewer, &s1.subagent, &s1.inferred, &s1.depends_on, s1.plan_rank),
            (before.alone, &before.conflicts, &before.assigned_author, &before.assigned_reviewer, &before.subagent, &before.inferred, &before.depends_on, before.plan_rank),
            "a running story keeps every mark");
        assert!(!loops[1].alone, "S-2's alone was replaced");
        assert_eq!(loops[1].conflicts, vec!["S-1".to_string()], "the new conflict holds on the Ready side");
        assert_eq!(loops[1].assigned_author.as_deref(), Some("codex"));
        assert!(loops[2].alone);
        assert_eq!(loops[2].conflicts, vec!["S-1".to_string()], "a conflict with a running story stays");
        assert_eq!((loops[2].plan_rank, loops[1].plan_rank), (Some(0), Some(1)));
        assert!(!a.lines.iter().any(|l| l.starts_with("S-1 →")), "{:?}", a.lines);
        // The gate still keeps S-2 and S-3 from running beside S-1.
        let acts = plan(&loops, &["claude".into(), "codex".into()], &caps(4, 3), &HashMap::new(), 0);
        assert!(dispatches(&acts).is_empty(), "{acts:?}");
    }

    #[test]
    fn apply_run_plan_sets_assignments_and_describes_them() {
        let mut loops = vec![sl("S-1", Phase::Ready, 0)];
        let a = apply_run_plan(&mut loops, &run_plan_with(|p| {
            p.assign.insert("S-1".into(), crate::run_plan::Assignment {
                author: Some("claude".into()), subagent: Some("android-dev".into()), reviewer: Some("codex".into()),
            });
        }), true);
        assert_eq!(loops[0].assigned_author.as_deref(), Some("claude"));
        assert_eq!(loops[0].assigned_reviewer.as_deref(), Some("codex"));
        assert_eq!(loops[0].subagent.as_deref(), Some("android-dev"));
        assert!(a.lines.contains(&"S-1 → claude (subagent android-dev), review codex".to_string()), "{:?}", a.lines);
    }

    #[test]
    fn subagent_is_only_passed_to_a_claude_author() {
        let mut l = sl("S-1", Phase::Ready, 0);
        l.subagent = Some("android-dev".into());
        assert_eq!(edit_subagent("claude", &l).as_deref(), Some("android-dev"));
        // The assigned (claude) author was unusable and codex took over.
        assert_eq!(edit_subagent("codex", &l), None);
    }

    #[test]
    fn agy_may_implement_by_default() {
        let c = Caps { implementers: vec![], ..caps(1, 1) };
        assert!(c.may_implement("agy") && c.may_implement("claude"));
        let only_agy = vec!["agy".to_string()];
        let author = pick_author(&[], &only_agy, &std::collections::HashMap::new(), &|_: &str| 1usize, None);
        assert_eq!(author, Some("agy".to_string()), "the only free engine authors");
        let engines = vec!["agy".to_string(), "claude".to_string()];
        let busy_claude = |e: &str| if e == "claude" { 0usize } else { 1 };
        assert_eq!(pick_author(&[], &engines, &std::collections::HashMap::new(), &busy_claude, None), Some("agy".to_string()));
    }

    #[test]
    fn plan_blocks_on_unmet_cross_component_dependency() {
        let mut dep = sl("API", Phase::Authoring, 0); // in flight, not yet in_review
        dep.components = vec!["admin-go".into()];
        let mut client = sl("UI", Phase::Ready, 1);
        client.depends_on = vec!["API".into()];
        let caps = Caps { max_parallel: 4, engine_parallel: std::collections::HashMap::new(), qc_parallel: 1, max_iterations: 3, over_wall_clock: false, halting: false, qc_enabled: true, now: 0, available: test_engines(), story_max_secs: 0, orchestrator: OrchestratorState::Down, replan_pending: false, repair_rounds: 1, max_repairs: 3, implementers: vec![], reviewers: vec![] };
        let actions = plan(&[dep, client], &["claude".into(), "codex".into()], &caps, &std::collections::HashMap::new(), 0);
        assert!(!actions.iter().any(|a| matches!(a, Action::Dispatch{ story, .. } if story == "UI")),
            "UI must wait for API to reach in_review");
    }

    #[test]
    fn plan_parks_dependents_of_parked_or_errored_stories_transitively() {
        let engines = ["claude".to_string(), "codex".to_string()];
        let no_busy = std::collections::HashMap::new();
        let parks = |loops: &[StoryLoop]| -> Vec<(String, String)> {
            plan(loops, &engines, &caps(4, 3), &no_busy, 0).into_iter()
                .filter_map(|a| match a {
                    // A dependent's park is `blocked_by`'s: its notice names what it waits for.
                    Action::Park { story, reason, blocked } => { assert!(blocked, "{story}"); Some((story, reason)) }
                    _ => None,
                })
                .collect()
        };

        let mut s3 = sl("S3", Phase::Ready, 0);
        s3.depends_on = vec!["S2".into()];
        let loops = vec![sl("S2", Phase::Parked("merge conflict".into()), 1), s3.clone()];
        assert_eq!(parks(&loops), vec![("S3".to_string(), "blocked by S2: merge conflict".to_string())]);
        assert!(!plan(&loops, &engines, &caps(4, 3), &no_busy, 0).contains(&Action::Halt { reason: HaltReason::Drained }),
            "parking comes before the drain decision");

        let loops = vec![sl("S2", Phase::Errored, 1), s3.clone()];
        assert_eq!(parks(&loops), vec![("S3".to_string(), "blocked by S2: run errored".to_string())]);

        // S1 → S2 → parked S3: both dependents park in the same tick.
        let mut s1 = sl("S1", Phase::Ready, 0);
        s1.depends_on = vec!["S2".into()];
        let mut s2 = sl("S2", Phase::Ready, 1);
        s2.depends_on = vec!["S3".into()];
        let loops = vec![s1, s2, sl("S3", Phase::Parked("cap".into()), 2)];
        assert_eq!(parks(&loops), vec![
            ("S1".to_string(), "blocked by S2: blocked by S3: cap".to_string()),
            ("S2".to_string(), "blocked by S3: cap".to_string()),
        ]);

        // A parked story's attempts do not travel into its dependent's reason.
        let loops = vec![sl("S2", Phase::Parked("merge conflict. Attempts: 1 fix round; 14:31 orchestrator: repair → y".into()), 1), s3.clone()];
        assert_eq!(parks(&loops), vec![("S3".to_string(), "blocked by S2: merge conflict".to_string())]);

        // A dependent of an InReview (or still running) story is left alone.
        let loops = vec![sl("S2", Phase::InReview, 1), s3.clone()];
        assert!(parks(&loops).is_empty());
        assert!(plan(&loops, &engines, &caps(4, 3), &no_busy, 0).iter()
            .any(|a| matches!(a, Action::Dispatch { story, .. } if story == "S3")));
        assert!(parks(&[sl("S2", Phase::Authoring, 1), s3]).is_empty());

        // A dependency cycle among Ready stories is not "blocked" (and must not recurse forever).
        let mut a = sl("A", Phase::Ready, 0);
        a.depends_on = vec!["B".into()];
        let mut b = sl("B", Phase::Ready, 1);
        b.depends_on = vec!["A".into()];
        assert!(parks(&[a, b]).is_empty());
    }

    #[test]
    fn plan_reviews_authored_with_a_different_engine() {
        let mut s = sl("A", Phase::Authored, 0);
        s.author = Some("claude".into());
        let caps = Caps { max_parallel: 2, engine_parallel: std::collections::HashMap::new(), qc_parallel: 1, max_iterations: 3, over_wall_clock: false, halting: false, qc_enabled: true, now: 0, available: test_engines(), story_max_secs: 0, orchestrator: OrchestratorState::Down, replan_pending: false, repair_rounds: 1, max_repairs: 3, implementers: vec![], reviewers: vec![] };
        let actions = plan(&[s], &["claude".into(), "codex".into()], &caps, &std::collections::HashMap::new(), 0);
        match actions.iter().find(|a| matches!(a, Action::Review{..})) {
            Some(Action::Review { reviewer, .. }) => assert_ne!(reviewer, "claude"),
            _ => panic!("expected a Review action"),
        }
    }

    #[test]
    fn plan_reviews_with_the_author_when_it_is_the_only_engine() {
        let mut s = sl("A", Phase::Authored, 0);
        s.author = Some("claude".into());
        let caps = Caps { max_parallel: 2, engine_parallel: std::collections::HashMap::new(), qc_parallel: 1, max_iterations: 3, over_wall_clock: false, halting: false, qc_enabled: true, now: 0, available: test_engines(), story_max_secs: 0, orchestrator: OrchestratorState::Down, replan_pending: false, repair_rounds: 1, max_repairs: 3, implementers: vec![], reviewers: vec![] };
        let actions = plan(&[s.clone()], &["claude".into()], &caps, &std::collections::HashMap::new(), 0);
        assert_eq!(actions, vec![Action::Review { story: "A".into(), reviewer: "claude".into() }]);

        // The author engine at capacity: wait for its slot, never skip review.
        let mut busy = std::collections::HashMap::new();
        busy.insert("claude".to_string(), 2usize);
        let mut authoring = sl("B", Phase::Authoring, 1);
        authoring.author = Some("claude".into());
        let actions = plan(&[s, authoring], &["claude".into()], &caps, &busy, 0);
        assert!(actions.is_empty(), "no review and no finalize while the only engine is full: {actions:?}");
    }

    #[test]
    fn single_engine_reviews_with_the_author_engine() {
        let mut l = sl("S", Phase::Authored, 0);
        l.author = Some("claude".into());
        let acts = plan(&[l], &["claude".into()], &caps(2, 3), &HashMap::new(), 0);
        assert_eq!(acts, vec![Action::Review { story: "S".into(), reviewer: "claude".into() }]);
    }

    #[test]
    fn fail_with_only_minor_issues_is_a_pass() {
        let (v, notes) = parse_review("VERDICT: FAIL\n- [minor] rename x\n- [minor] spacing");
        assert_eq!(v, Verdict::Pass);
        assert_eq!(notes, vec!["rename x".to_string(), "spacing".to_string()]);
        let (v, notes) = parse_review("VERDICT: FAIL\n- [blocking] no null check\n- [minor] rename x");
        assert_eq!(v, Verdict::Fail(vec!["no null check".into()]));
        assert_eq!(notes, vec!["rename x".to_string()]);
    }

    #[test]
    fn bullets_before_the_verdict_are_read_when_none_follow() {
        let (v, notes) = parse_review("- [blocking] [StorageMapLayout.swift:387](…): Non-additive owner totals…\n- [minor] [StorageMapLayout.swift:514](…): The aspect-ratio…\n\nVERDICT: FAIL");
        assert_eq!(v, Verdict::Fail(vec!["[StorageMapLayout.swift:387](…): Non-additive owner totals…".into()]));
        assert_eq!(notes, vec!["[StorageMapLayout.swift:514](…): The aspect-ratio…".to_string()]);
    }

    #[test]
    fn bullets_after_the_verdict_win_over_earlier_ones() {
        let (v, notes) = parse_review("- [blocking] early\n\nVERDICT: FAIL\n- [blocking] late\n- [minor] nit");
        assert_eq!(v, Verdict::Fail(vec!["late".into()]));
        assert_eq!(notes, vec!["nit".to_string()]);
    }

    #[test]
    fn a_pass_with_earlier_minor_bullets_keeps_them_as_notes() {
        let (v, notes) = parse_review("Looks fine.\n- [minor] rename x\n\n- [minor] spacing\nVERDICT: PASS");
        assert_eq!(v, Verdict::Pass);
        assert_eq!(notes, vec!["rename x".to_string(), "spacing".to_string()]);
    }

    #[test]
    fn an_earlier_scope_bullet_still_fails_a_pass() {
        let (v, _) = parse_review("- [minor][scope] touches prod config\n- [minor] rename x\nVERDICT: PASS");
        assert!(matches!(v, Verdict::Fail(ref s) if s.len() == 1 && crate::scope::is_scope(&s[0])));
    }

    #[test]
    fn unprefixed_bullets_count_as_blocking() {
        let (v, notes) = parse_review("VERDICT: FAIL\n- missing test\n- [minor] nit");
        assert_eq!(v, Verdict::Fail(vec!["missing test".into()]));
        assert_eq!(notes, vec!["nit".to_string()]);
    }

    #[test]
    fn recurring_detects_reworded_repeats() {
        let prev = vec!["Header title should be centered per Figma".to_string()];
        let cur = vec![
            "Header title is not centered as in Figma".to_string(),
            "Login button lacks a disabled state".to_string(),
        ];
        assert_eq!(recurring(&prev, &cur), vec![cur[0].clone()]);
        assert!(recurring(&prev, &[cur[1].clone()]).is_empty());
    }

    #[test]
    fn recurring_finding_parks_instead_of_another_fix() {
        let mut l = sl("S", Phase::Reviewed(Verdict::Fail(vec!["Header title is not centered as in Figma".into()])), 0);
        l.author = Some("claude".into());
        l.iter = 1;
        l.findings = vec![
            vec!["Header title should be centered per Figma".into()],
            vec!["Header title is not centered as in Figma".into()],
        ];
        // Spec §5.3: the Orchestrator gets the recurring finding's one repair round first...
        assert_eq!(plan(&[l.clone()], &["claude".into(), "codex".into()], &caps(2, 3), &HashMap::new(), 0),
            vec![Action::Consult { story: "S".into(), engine: "codex".into() }]);
        // ...and with the repair budget spent it parks as before.
        let spent = Caps { max_repairs: 0, ..caps(2, 3) };
        let acts = plan(&[l.clone()], &["claude".into(), "codex".into()], &spent, &HashMap::new(), 0);
        assert!(acts.iter().any(|a| matches!(a, Action::Park { story, reason, blocked: false }
            if story == "S" && reason.starts_with("recurring review finding: "))), "{acts:?}");
        assert!(!acts.iter().any(|a| matches!(a, Action::Fix { .. })), "{acts:?}");
        // A different issue in round two still gets its fix.
        l.phase = Phase::Reviewed(Verdict::Fail(vec!["Login button lacks a disabled state".into()]));
        l.findings[1] = vec!["Login button lacks a disabled state".into()];
        let acts = plan(&[l], &["claude".into(), "codex".into()], &caps(2, 3), &HashMap::new(), 0);
        assert!(acts.iter().any(|a| matches!(a, Action::Fix { .. })), "{acts:?}");
        assert!(!acts.iter().any(|a| matches!(a, Action::Park { .. })), "{acts:?}");
    }

    #[test]
    fn scope_tag_survives_parse_review() {
        let (v, notes) = parse_review("VERDICT: FAIL\n- [blocking][scope] edits cmd/prod-sql/build.go");
        assert_eq!(v, Verdict::Fail(vec!["[scope] edits cmd/prod-sql/build.go".into()]));
        assert!(notes.is_empty());
        let (v, _) = parse_review("VERDICT: FAIL\n- [SCOPE][Blocking] a\n- [scope] b");
        assert_eq!(v, Verdict::Fail(vec!["[scope] a".into(), "[scope] b".into()]));
    }

    #[test]
    fn minor_scope_is_still_blocking() {
        let (v, notes) = parse_review("VERDICT: FAIL\n- [minor][scope] touches prod config");
        assert_eq!(v, Verdict::Fail(vec!["[scope] touches prod config".into()]));
        assert!(notes.is_empty());
    }

    #[test]
    fn a_scope_bullet_under_pass_still_fails() {
        // I1/F3: the F2 dogfood failure, a scope finding under VERDICT: PASS.
        let (v, notes) = parse_review("VERDICT: PASS\n- [minor][scope] touches prod config\n- [minor] rename x");
        assert_eq!(v, Verdict::Fail(vec!["[scope] touches prod config".into()]));
        assert_eq!(notes, vec!["rename x".to_string()], "minor notes stay notes");
        let (v, notes) = parse_review("VERDICT: PASS\n- [minor] rename x");
        assert_eq!(v, Verdict::Pass);
        assert_eq!(notes, vec!["rename x".to_string()]);
        // Only scope bullets turn a PASS into a FAIL; another blocking bullet under PASS still passes.
        let (v, _) = parse_review("VERDICT: PASS\n- [blocking] something\n- [scope] edits build.go");
        assert_eq!(v, Verdict::Fail(vec!["[scope] edits build.go".into()]));
        assert_eq!(parse_review("VERDICT: PASS\n- [blocking] something").0, Verdict::Pass);
    }

    #[test]
    fn review_prompt_carries_the_scope_rule_and_the_accepted_list() {
        let dir = std::env::temp_dir().join(format!("mezkaa_orch_sr_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.md");
        std::fs::write(&f, "---\nid: A\ntitle: T\n---\nBody\n").unwrap();
        let a = crate::stories::parse_story_file(&f).unwrap();
        let none = build_review_prompt(&a, "d", false, true, &[], &[], &[]);
        assert!(none.contains(crate::scope::SCOPE_RULE));
        assert!(!none.contains("Out-of-scope changes the Judge accepted"));
        let k = [crate::scope::ScopeKept { finding: "edits build.go".into(), justification: "j".into() }];
        let with = build_review_prompt(&a, "d", false, true, &k, &[], &[]);
        assert!(with.contains("## Out-of-scope changes the Judge accepted (do not flag these again)\n- edits build.go"));
    }

    #[test]
    fn review_prompt_carries_the_judges_rulings_before_the_story() {
        let dir = std::env::temp_dir().join(format!("mezkaa_orch_rr_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.md");
        std::fs::write(&f, "---\nid: A\ntitle: T\n---\nBody\n").unwrap();
        let a = crate::stories::parse_story_file(&f).unwrap();
        let rulings = vec!["Q: Decimal or binary units? → A — decimal (assumption ⚠️ NEEDS REVIEW)".to_string()];
        let with = build_review_prompt(&a, "d", false, true, &[], &rulings, &[]);
        let at = with.find("## Decisions the Judge made for this story").expect("section present");
        assert!(at < with.find("## Story").unwrap(), "{with}");
        assert!(with.contains("- Q: Decimal or binary units?\n  Decision: A — decimal\n"), "{with}");
        let none = build_review_prompt(&a, "d", false, true, &[], &[], &[]);
        assert!(!none.contains("Decisions the Judge made"), "{none}");
        assert_eq!(with.replace(&crate::decision::rulings_section(&rulings, crate::decision::RulingsFor::Reviewer), ""), none,
            "an empty log leaves the prompt as it was");
    }

    #[test]
    fn a_recurring_scope_finding_parks() {
        let mut l = sl("S", Phase::Reviewed(Verdict::Fail(vec!["[scope] edits cmd/prod-sql/build.go archive classifier".into()])), 0);
        l.author = Some("claude".into());
        l.iter = 1;
        l.findings = vec![
            vec!["[scope] edits cmd/prod-sql/build.go archive classifier".into()],
            vec!["[scope] edits cmd/prod-sql/build.go archive classifier".into()],
        ];
        // Spec §5.3: with the repair budget spent (else the Orchestrator is consulted first), it parks.
        let acts = plan(&[l], &["claude".into(), "codex".into()], &Caps { max_repairs: 0, ..caps(2, 3) }, &HashMap::new(), 0);
        assert!(acts.iter().any(|a| matches!(a, Action::Park { reason, .. } if reason.starts_with("recurring review finding: "))), "{acts:?}");
    }

    #[test]
    fn reviewer_without_design_access_gets_the_design_note() {
        let dir = std::env::temp_dir().join(format!("mezkaa_orch_dn_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let with = dir.join("a.md");
        std::fs::write(&with, "---\nid: A\ntitle: T\ndesign:\n  figma_file: f\n  frames:\n    - name: Home\n      node: n\n---\nBody\n").unwrap();
        let without = dir.join("b.md");
        std::fs::write(&without, "---\nid: B\ntitle: T\n---\nBody\n").unwrap();
        let a = crate::stories::parse_story_file(&with).unwrap();
        let b = crate::stories::parse_story_file(&without).unwrap();
        let note = "You cannot open the linked designs; the author may have.";
        assert!(build_review_prompt(&a, "d", false, false, &[], &[], &[]).contains(note));
        assert!(!build_review_prompt(&a, "d", false, false, &[], &[], &[]).contains("Figma design"), "the note names no tool");
        assert!(!build_review_prompt(&a, "d", false, true, &[], &[], &[]).contains(note));
        assert!(!build_review_prompt(&b, "d", false, false, &[], &[], &[]).contains(note));
        assert!(build_review_prompt(&b, "d", false, false, &[], &[], &[]).contains("`[blocking]`"));
        // A links-only story gets the note too.
        let links = dir.join("c.md");
        std::fs::write(&links, "---\nid: C\ntitle: T\ndesign:\n  links:\n    - url: https://penpot.app/x\n      label: X\n---\nBody\n").unwrap();
        let c = crate::stories::parse_story_file(&links).unwrap();
        assert!(build_review_prompt(&c, "d", false, false, &[], &[], &[]).contains(note));
        assert!(!build_review_prompt(&c, "d", false, true, &[], &[], &[]).contains(note));
    }

    #[test]
    fn the_fix_prompt_carries_the_design_block() {
        let s = crate::stories::ParsedStory {
            frontmatter: crate::stories::Frontmatter {
                id: "D-1".into(),
                title: "Screen".into(),
                design: Some(crate::stories::Design {
                    links: vec![crate::stories::DesignLink { url: "https://penpot.app/#/view/x".into(), label: "Empty state".into() }],
                    ..Default::default()
                }),
                ..Default::default()
            },
            body: "Build the list screen.".into(),
            file: "D-1.md".into(),
            error: None,
        };
        let block = crate::runtime::design_block(&s.frontmatter, true);
        let p = build_fix_prompt(&s, &["x".into()], None);
        assert_block_between(&p, &block, "Build the list screen.", "## Issues to fix");
        assert!(p.contains("design tool's MCP server"), "{p}");
    }

    #[test]
    fn the_review_prompt_lists_links_without_the_open_sentence() {
        let s = crate::stories::ParsedStory {
            frontmatter: crate::stories::Frontmatter {
                id: "D-1".into(),
                title: "Screen".into(),
                design: Some(crate::stories::Design {
                    links: vec![crate::stories::DesignLink { url: "https://penpot.app/#/view/x".into(), label: "Empty state".into() }],
                    ..Default::default()
                }),
                ..Default::default()
            },
            body: "Build the list screen.".into(),
            file: "D-1.md".into(),
            error: None,
        };
        let p = build_review_prompt(&s, "d", false, true, &[], &[], &[]);
        assert!(p.contains("- Penpot · \"Empty state\": https://penpot.app/#/view/x"), "{p}");
        assert!(!p.contains("MCP server") && !p.contains("The user linked"), "{p}");
        assert!(p.find("Build the list screen.").unwrap() < p.find("## Design").unwrap());
        assert!(p.find("## Design").unwrap() < p.find("## Diff").unwrap());
        // A links-only story gets the note for a reviewer that cannot open designs.
        let note = "You cannot open the linked designs; the author may have.";
        assert!(build_review_prompt(&s, "d", false, false, &[], &[], &[]).contains(note));
        assert!(!p.contains(note));
    }

    #[test]
    fn failing_at_the_cap_parks_instead_of_finalizing() {
        let mut l = sl("S", Phase::Reviewed(Verdict::Fail(vec!["x".into()])), 0);
        l.iter = 3;
        l.author = Some("claude".into());
        // Spec §5.3: with the repair budget spent (else the Orchestrator is consulted first), it parks.
        let acts = plan(&[l], &["claude".into(), "codex".into()], &Caps { max_repairs: 0, ..caps(2, 3) }, &HashMap::new(), 0);
        assert!(matches!(&acts[0], Action::Park { story, reason, blocked: false } if story == "S" && reason.contains("3 fix rounds")));
    }

    #[test]
    fn passing_review_finalizes_when_qc_is_shelved_even_with_a_design_block() {
        let l = qc_sl("S", Phase::Reviewed(Verdict::Pass), 0); // has a design block
        let mut c = caps(2, 3);
        c.qc_enabled = false;
        assert_eq!(plan(&[l], &["claude".into(), "codex".into()], &c, &HashMap::new(), 0),
                   vec![Action::Finalize { story: "S".into(), flagged: false }]);
    }

    #[test]
    fn caps_from_shelves_qc() {
        assert!(!caps_from(&crate::limits::Limits::default(), &Default::default(), &HashMap::new(), 1, 0).qc_enabled);
    }

    #[test]
    fn a_finalize_error_parks_the_story_with_the_reason() {
        // MockSteps gains a `finalize_err: Option<String>` field; finalize returns Err(it) when set.
        let board = Arc::new(Mutex::new(vec![sl("S", Phase::Reviewed(Verdict::Pass), 0)]));
        let steps: Arc<dyn RunSteps> = Arc::new(MockSteps { finalize_err: Some("merge conflict into feature/f in cmp: a.kt".into()), ..MockSteps::new() });
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut events = vec![];
        let mut c = caps(2, 3);
        c.qc_enabled = false;
        tick(&board, &["claude".into(), "codex".into()], &c, &steps, &mut HashMap::new(), &mut 0usize, &tx,
             &mut |e| events.push(e), &|| false);
        // Spec §5.3: a merge conflict first waits for the Orchestrator's repair round...
        assert!(matches!(&board.lock().unwrap()[0].phase, Phase::AwaitingOrchestrator(b)
            if b.kind == crate::intervention::BlockerKind::MergeConflict), "{:?}", board.lock().unwrap()[0].phase);
        // ...and once that round is spent, the same error parks with the reason.
        {
            let mut b = board.lock().unwrap();
            b[0].phase = Phase::Reviewed(Verdict::Pass);
            b[0].repairs = vec!["merge conflict".into()];
        }
        tick(&board, &["claude".into(), "codex".into()], &c, &steps, &mut HashMap::new(), &mut 0usize, &tx,
             &mut |e| events.push(e), &|| false);
        assert_eq!(board.lock().unwrap()[0].phase, Phase::Parked("merge conflict into feature/f in cmp: a.kt".into()));
        assert!(events.iter().any(|e| e.kind == "parked"));
    }

    #[test]
    fn plan_fixes_on_fail_under_cap_and_parks_at_cap() {
        let mut under = sl("A", Phase::Reviewed(Verdict::Fail(vec!["x".into()])), 0);
        under.author = Some("codex".into());
        under.iter = 1;
        let caps = Caps { max_parallel: 4, engine_parallel: std::collections::HashMap::new(), qc_parallel: 1, max_iterations: 3, over_wall_clock: false, halting: false, qc_enabled: true, now: 0, available: test_engines(), story_max_secs: 0, orchestrator: OrchestratorState::Down, replan_pending: false, repair_rounds: 1, max_repairs: 0, implementers: vec![], reviewers: vec![] };
        // Spec §5.3: max_repairs 0 (budget spent), so at the cap it parks as before 1C, not "Orchestrator unavailable".
        assert!(plan(&[under], &["claude".into(), "codex".into()], &caps, &std::collections::HashMap::new(), 0)
            .iter().any(|a| matches!(a, Action::Fix { author, .. } if author == "codex")));

        let mut atcap = sl("B", Phase::Reviewed(Verdict::Fail(vec!["x".into()])), 0);
        atcap.author = Some("codex".into());
        atcap.iter = 3;
        let acts = plan(&[atcap], &["claude".into(), "codex".into()], &caps, &std::collections::HashMap::new(), 0);
        assert_eq!(acts, vec![Action::Park {
            story: "B".into(),
            reason: "review/checks still failing after 3 fix rounds: x. Attempts: 3 fix rounds".into(),
            blocked: false,
        }]);
    }

    #[test]
    fn plan_finalizes_pass_and_halts_when_drained() {
        let mut passed = sl("A", Phase::Reviewed(Verdict::Pass), 0);
        passed.author = Some("claude".into());
        let caps = Caps { max_parallel: 2, engine_parallel: std::collections::HashMap::new(), qc_parallel: 1, max_iterations: 3, over_wall_clock: false, halting: false, qc_enabled: true, now: 0, available: test_engines(), story_max_secs: 0, orchestrator: OrchestratorState::Down, replan_pending: false, repair_rounds: 1, max_repairs: 3, implementers: vec![], reviewers: vec![] };
        assert!(plan(&[passed], &["claude".into(), "codex".into()], &caps, &std::collections::HashMap::new(), 0)
            .iter().any(|a| matches!(a, Action::Finalize { flagged: false, .. })));

        let done = sl("A", Phase::InReview, 0);
        assert!(matches!(
            plan(&[done], &["claude".into(), "codex".into()], &caps, &std::collections::HashMap::new(), 0).as_slice(),
            [Action::Halt { reason: HaltReason::Drained }]
        ));
    }

    #[test]
    fn plan_halts_on_guardrail_before_anything_else() {
        let caps = Caps { max_parallel: 2, engine_parallel: std::collections::HashMap::new(), qc_parallel: 1, max_iterations: 3, over_wall_clock: true, halting: false, qc_enabled: true, now: 0, available: test_engines(), story_max_secs: 0, orchestrator: OrchestratorState::Down, replan_pending: false, repair_rounds: 1, max_repairs: 3, implementers: vec![], reviewers: vec![] };
        assert!(matches!(
            plan(&[sl("A", Phase::Ready, 0)], &["claude".into(), "codex".into()], &caps, &std::collections::HashMap::new(), 0).as_slice(),
            [Action::Halt { reason: HaltReason::WallClock }]
        ));
    }

    #[test]
    fn plan_over_limit_waits_for_running_engines_then_halts() {
        let caps = Caps { max_parallel: 2, engine_parallel: std::collections::HashMap::new(), qc_parallel: 1, max_iterations: 3, over_wall_clock: true, halting: false, qc_enabled: true, now: 0, available: test_engines(), story_max_secs: 0, orchestrator: OrchestratorState::Down, replan_pending: false, repair_rounds: 1, max_repairs: 3, implementers: vec![], reviewers: vec![] };
        let board = [sl("A", Phase::Authoring, 0), sl("B", Phase::Ready, 0)];
        let engines: Vec<String> = vec!["claude".into(), "codex".into()];
        let busy: std::collections::HashMap<String, usize> = [("claude".to_string(), 1)].into();
        // An engine is still running: start nothing new and do not halt yet.
        assert!(plan(&board, &engines, &caps, &busy, 0).is_empty());
        // A QC run counts as running too.
        assert!(plan(&board, &engines, &caps, &std::collections::HashMap::new(), 1).is_empty());
        // Everything finished: halt with the limit as the reason, even though
        // story A's next step (review) and story B are still pending.
        let idle = [sl("A", Phase::Authored, 0), sl("B", Phase::Ready, 0)];
        assert!(matches!(
            plan(&idle, &engines, &caps, &std::collections::HashMap::new(), 0).as_slice(),
            [Action::Halt { reason: HaltReason::WallClock }]
        ));
        // A story whose review passed still lands (no engine needed) before the halt.
        let caps_noqc = Caps { qc_enabled: false, ..caps.clone() };
        let passed = [sl("A", Phase::Reviewed(Verdict::Pass), 0), sl("B", Phase::Ready, 0)];
        assert_eq!(
            plan(&passed, &engines, &caps_noqc, &busy, 0),
            vec![Action::Finalize { story: "A".into(), flagged: false }]
        );
    }

    /// Like `sl`, but backed by a REAL temp story file whose frontmatter carries a
    /// design block with a non-empty `figma_file` and a frame with a non-empty
    /// `node:`, so `story_wants_qc` returns true for these fixtures. A monotonic
    /// counter keeps every call's temp dir unique even when tests run in parallel
    /// threads sharing this process's pid.
    fn qc_sl(id: &str, phase: Phase, order: usize) -> StoryLoop {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("mezkaa_orch_qc_{}_{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(format!("{id}.md"));
        std::fs::write(&file, format!(
            "---\nid: {id}\ntitle: T\ncomponent: cmp\nstatus: ready\ndesign:\n  figma_file: FIGMA-123\n  frames:\n    - name: Main\n      node: \"1:2\"\n---\nbody\n"
        )).unwrap();
        StoryLoop {
            id: id.into(), title: "T".into(), file: file.to_string_lossy().into_owned(), components: vec!["cmp".into()],
            depends_on: vec![], priority: 1, order, phase, iter: 0,
            author: Some("claude".into()), prior_status: "ready".into(),
            decisions: 0, continuation: None, feature: String::new(), stacked_on: vec![],
            retry: Default::default(), attempts: vec![], avoid_engine: None, fix_issues: vec![], judge_pending: None, repairs: vec![], grants: vec![], consult_pending: None, spent_secs: 0, spent_usd: 0.0, findings: vec![], subagent: None, plan_rank: None, inferred: vec![], alone: false, conflicts: vec![], assigned_author: None, assigned_reviewer: None, merge_feature: false, consult_retried: false, owner_note: None, swap_engine: None, answer_grant: None, waiting_on: vec![], answered: false, feedback_round: None, shots: vec![],
        }
    }

    #[test]
    fn a_passing_review_schedules_qc_instead_of_finalizing() {
        let caps = Caps { max_parallel: 2, engine_parallel: std::collections::HashMap::new(), qc_parallel: 1, max_iterations: 3, over_wall_clock: false, halting: false, qc_enabled: true, now: 0, available: test_engines(), story_max_secs: 0, orchestrator: OrchestratorState::Down, replan_pending: false, repair_rounds: 1, max_repairs: 3, implementers: vec![], reviewers: vec![] };
        let loops = vec![qc_sl("A", Phase::Reviewed(Verdict::Pass), 0)];
        let actions = plan(&loops, &["claude".into(), "codex".into()], &caps, &std::collections::HashMap::new(), 0);
        assert_eq!(actions, vec![Action::Qc { story: "A".into() }],
            "review pass no longer finalizes — it hands off to QC");
    }

    #[test]
    fn a_passing_qc_finalizes_unflagged() {
        let caps = Caps { max_parallel: 2, engine_parallel: std::collections::HashMap::new(), qc_parallel: 1, max_iterations: 3, over_wall_clock: false, halting: false, qc_enabled: true, now: 0, available: test_engines(), story_max_secs: 0, orchestrator: OrchestratorState::Down, replan_pending: false, repair_rounds: 1, max_repairs: 3, implementers: vec![], reviewers: vec![] };
        let loops = vec![qc_sl("A", Phase::Verified(QcOutcome::Pass), 0)];
        let actions = plan(&loops, &["claude".into(), "codex".into()], &caps, &std::collections::HashMap::new(), 0);
        assert_eq!(actions, vec![Action::Finalize { story: "A".into(), flagged: false }]);
    }

    #[test]
    fn a_failing_qc_under_the_cap_schedules_a_fix() {
        let caps = Caps { max_parallel: 2, engine_parallel: std::collections::HashMap::new(), qc_parallel: 1, max_iterations: 3, over_wall_clock: false, halting: false, qc_enabled: true, now: 0, available: test_engines(), story_max_secs: 0, orchestrator: OrchestratorState::Down, replan_pending: false, repair_rounds: 1, max_repairs: 3, implementers: vec![], reviewers: vec![] };
        let mut l = qc_sl("A", Phase::Verified(QcOutcome::Fail(vec!["button is 8px off".into()])), 0);
        l.iter = 1;
        let actions = plan(&[l], &["claude".into(), "codex".into()], &caps, &std::collections::HashMap::new(), 0);
        assert_eq!(actions, vec![Action::Fix { story: "A".into(), author: "claude".into() }],
            "QC findings feed the SAME fix loop as reviewer findings");
    }

    #[test]
    fn a_failing_qc_at_the_cap_finalizes_flagged() {
        let caps = Caps { max_parallel: 2, engine_parallel: std::collections::HashMap::new(), qc_parallel: 1, max_iterations: 2, over_wall_clock: false, halting: false, qc_enabled: true, now: 0, available: test_engines(), story_max_secs: 0, orchestrator: OrchestratorState::Down, replan_pending: false, repair_rounds: 1, max_repairs: 3, implementers: vec![], reviewers: vec![] };
        let mut l = qc_sl("A", Phase::Verified(QcOutcome::Fail(vec!["off".into()])), 0);
        l.iter = 2;
        let actions = plan(&[l], &["claude".into(), "codex".into()], &caps, &std::collections::HashMap::new(), 0);
        assert_eq!(actions, vec![Action::Finalize { story: "A".into(), flagged: true }]);
    }

    #[test]
    fn an_unavailable_qc_finalizes_flagged_without_a_fix() {
        let caps = Caps { max_parallel: 2, engine_parallel: std::collections::HashMap::new(), qc_parallel: 1, max_iterations: 3, over_wall_clock: false, halting: false, qc_enabled: true, now: 0, available: test_engines(), story_max_secs: 0, orchestrator: OrchestratorState::Down, replan_pending: false, repair_rounds: 1, max_repairs: 3, implementers: vec![], reviewers: vec![] };
        let l = qc_sl("A", Phase::Verified(QcOutcome::Unavailable("no emulator".into())), 0);
        let actions = plan(&[l], &["claude".into(), "codex".into()], &caps, &std::collections::HashMap::new(), 0);
        assert_eq!(actions, vec![Action::Finalize { story: "A".into(), flagged: true }],
            "nothing an engine can fix — park it, do not spend an iteration");
    }

    #[test]
    fn only_one_qc_is_scheduled_at_a_time() {
        let caps = Caps { max_parallel: 4, engine_parallel: std::collections::HashMap::new(), qc_parallel: 1, max_iterations: 3, over_wall_clock: false, halting: false, qc_enabled: true, now: 0, available: test_engines(), story_max_secs: 0, orchestrator: OrchestratorState::Down, replan_pending: false, repair_rounds: 1, max_repairs: 3, implementers: vec![], reviewers: vec![] };
        let loops = vec![
            qc_sl("A", Phase::Verifying, 0),
            qc_sl("B", Phase::Reviewed(Verdict::Pass), 1),
        ];
        // Task 4: `qc_inflight` is now an authoritative count supplied by the
        // executor, not reconstructed from `Phase::Verifying` on the board — so the
        // test must say so explicitly: A's Verifying phase here models "the
        // executor reports 1 QC run active."
        let actions = plan(&loops, &["claude".into(), "codex".into()], &caps, &std::collections::HashMap::new(), 1);
        assert!(!actions.iter().any(|a| matches!(a, Action::Qc { .. })),
            "one emulator — B waits while A is Verifying: {actions:?}");
    }

    #[test]
    fn two_ready_qc_candidates_schedule_only_the_first() {
        let caps = Caps { max_parallel: 4, engine_parallel: std::collections::HashMap::new(), qc_parallel: 1, max_iterations: 3, over_wall_clock: false, halting: false, qc_enabled: true, now: 0, available: test_engines(), story_max_secs: 0, orchestrator: OrchestratorState::Down, replan_pending: false, repair_rounds: 1, max_repairs: 3, implementers: vec![], reviewers: vec![] };
        let loops = vec![
            qc_sl("A", Phase::Reviewed(Verdict::Pass), 0),
            qc_sl("B", Phase::Reviewed(Verdict::Pass), 1),
        ];
        let actions = plan(&loops, &["claude".into(), "codex".into()], &caps, &std::collections::HashMap::new(), 0);
        let qcs: Vec<_> = actions.iter().filter(|a| matches!(a, Action::Qc { .. })).collect();
        assert_eq!(qcs, vec![&Action::Qc { story: "A".into() }], "exactly one per tick: {actions:?}");
    }

    #[test]
    fn verifying_counts_as_in_flight() {
        assert!(is_in_flight(&Phase::Verifying), "QC occupies a concurrency slot");
    }

    #[test]
    fn resolving_is_an_in_flight_phase() {
        assert!(is_in_flight(&Phase::Resolving), "Resolving occupies a slot while the judge runs");
        // A settled decision-waiting story is NOT in flight; a resolving one is.
        assert!(!is_in_flight(&Phase::AwaitingDecision(pending_stub())));
    }

    #[test]
    fn reviewed_pass_without_a_design_block_finalizes_not_qc() {
        // Discriminating test: a REAL, parseable story file that simply omits the
        // design block must still finalize directly — proves story_wants_qc gates
        // on content, rather than being vacuously true for any parseable file.
        let dir = std::env::temp_dir().join(format!("mezkaa_orch_nodesign_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("A.md");
        std::fs::write(&f, "---\nid: A\ntitle: T\ncomponent: cmp\nstatus: ready\n---\nbody\n").unwrap();
        let l = StoryLoop {
            id: "A".into(), title: "T".into(), file: f.to_string_lossy().into_owned(), components: vec!["cmp".into()],
            depends_on: vec![], priority: 1, order: 0, phase: Phase::Reviewed(Verdict::Pass), iter: 0,
            author: Some("claude".into()), prior_status: "ready".into(),
            decisions: 0, continuation: None, feature: String::new(), stacked_on: vec![],
            retry: Default::default(), attempts: vec![], avoid_engine: None, fix_issues: vec![], judge_pending: None, repairs: vec![], grants: vec![], consult_pending: None, spent_secs: 0, spent_usd: 0.0, findings: vec![], subagent: None, plan_rank: None, inferred: vec![], alone: false, conflicts: vec![], assigned_author: None, assigned_reviewer: None, merge_feature: false, consult_retried: false, owner_note: None, swap_engine: None, answer_grant: None, waiting_on: vec![], answered: false, feedback_round: None, shots: vec![],
        };
        let caps = Caps { max_parallel: 2, engine_parallel: std::collections::HashMap::new(), qc_parallel: 1, max_iterations: 3, over_wall_clock: false, halting: false, qc_enabled: true, now: 0, available: test_engines(), story_max_secs: 0, orchestrator: OrchestratorState::Down, replan_pending: false, repair_rounds: 1, max_repairs: 3, implementers: vec![], reviewers: vec![] };
        let actions = plan(&[l], &["claude".into(), "codex".into()], &caps, &std::collections::HashMap::new(), 0);
        assert_eq!(actions, vec![Action::Finalize { story: "A".into(), flagged: false }],
            "no design block ⇒ nothing to QC against ⇒ finalize directly");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn plan_respects_per_engine_caps() {
        use std::collections::HashMap;
        // 5 ready stories; claude cap 2, codex cap 2 (via engine_parallel overrides).
        let mut ep = HashMap::new();
        ep.insert("claude".to_string(), 2usize);
        ep.insert("codex".to_string(), 2usize);
        let mut c = caps(99, 3); // large global so only per-engine caps bind
        c.engine_parallel = ep;
        let loops: Vec<StoryLoop> = (0..5).map(|i| sl(&format!("S{i}"), Phase::Ready, i)).collect();
        let acts = plan(&loops, &["claude".into(), "codex".into()], &c, &HashMap::new(), 0);
        let dispatched: Vec<&str> = acts.iter().filter_map(|a| match a {
            Action::Dispatch { author, .. } => Some(author.as_str()), _ => None,
        }).collect();
        assert_eq!(dispatched.len(), 4, "2 claude + 2 codex = 4; 5th waits for a slot");
        assert_eq!(dispatched.iter().filter(|e| **e == "claude").count(), 2);
        assert_eq!(dispatched.iter().filter(|e| **e == "codex").count(), 2);
    }

    #[test]
    fn plan_counts_running_engine_sessions_against_its_cap() {
        use std::collections::HashMap;
        let mut ep = HashMap::new();
        ep.insert("claude".to_string(), 2usize);
        let mut c = caps(99, 3);
        c.engine_parallel = ep;
        // One claude session already running (supplied by executor), one slot left.
        let mut inflight = HashMap::new();
        inflight.insert("claude".to_string(), 1usize);
        let loops = vec![sl("A", Phase::Ready, 0), sl("B", Phase::Ready, 1)];
        // codex not listed -> falls back to global cap 99; but list only claude to force claude routing.
        let acts = plan(&loops, &["claude".into()], &c, &inflight, 0);
        let n = acts.iter().filter(|a| matches!(a, Action::Dispatch { .. })).count();
        assert_eq!(n, 1, "claude had 1 of 2 slots free");
    }

    #[test]
    fn plan_qc_slot_gates_on_qc_parallel() {
        use std::collections::HashMap;
        let mut c = caps(99, 3);
        c.qc_parallel = 2;
        let loops = vec![
            qc_sl("A", Phase::Reviewed(Verdict::Pass), 0),
            qc_sl("B", Phase::Reviewed(Verdict::Pass), 1),
            qc_sl("C", Phase::Reviewed(Verdict::Pass), 2),
        ];
        // No QC running yet -> up to qc_parallel (2) QC actions.
        let acts = plan(&loops, &["claude".into(), "codex".into()], &c, &HashMap::new(), 0);
        let qc = acts.iter().filter(|a| matches!(a, Action::Qc { .. })).count();
        assert_eq!(qc, 2, "qc_parallel=2 allows two concurrent QC");
        // One already running -> only one more.
        let acts2 = plan(&loops, &["claude".into(), "codex".into()], &c, &HashMap::new(), 1);
        let qc2 = acts2.iter().filter(|a| matches!(a, Action::Qc { .. })).count();
        assert_eq!(qc2, 1);
    }

    struct MockSteps {
        pass_after: u32,
        calls: std::sync::Mutex<Vec<String>>,
        qc_outcome: QcOutcome,
        /// The `Basis` `resolve()` reports — lets a test drive `Proceed` vs `Park`.
        resolve_basis: crate::decision::Basis,
        /// When true, the FIRST `author()` call returns `RunOutcome::Question`
        /// instead of `Completed`, then flips itself false — so a later
        /// re-dispatch (the `Resolve` arm's inline `run.author` call) completes
        /// normally instead of asking again.
        author_questions_once: std::sync::Mutex<bool>,
        /// Mirrors `author_questions_once` but for `fix()`: the FIRST `fix()`
        /// call returns `RunOutcome::Question` instead of `Completed`, then
        /// flips itself false — drives a fix-originated NEEDS_DECISION.
        fix_questions_once: std::sync::Mutex<bool>,
        /// When set, `finalize` fails with this reason (e.g. a merge conflict).
        finalize_err: Option<String>,
    }
    impl MockSteps {
        /// Passes every review, QC passes, the Judge is spec-derived, and nothing
        /// asks a question or fails to finalize.
        fn new() -> Self {
            MockSteps {
                pass_after: 0,
                calls: std::sync::Mutex::new(vec![]),
                qc_outcome: QcOutcome::Pass,
                resolve_basis: crate::decision::Basis::SpecDerived,
                author_questions_once: std::sync::Mutex::new(false),
                fix_questions_once: std::sync::Mutex::new(false),
                finalize_err: None,
            }
        }
    }
    impl RunSteps for MockSteps {
        fn author(&self, s: &StoryLoop) -> RunOutcome {
            self.calls.lock().unwrap().push(format!("author:{}", s.id));
            let mut once = self.author_questions_once.lock().unwrap();
            if *once {
                *once = false;
                return RunOutcome::Question(crate::decision::parse_needs_decision(
                    "NEEDS_DECISION:\nquestion: which approach?\noptions:\n  - A: do A\n  - B: do B\n\
                     recommendation: A\ncontext: ambiguous\n",
                ).unwrap());
            }
            RunOutcome::Completed
        }
        fn review(&self, s: &StoryLoop, r: &str) -> Result<Verdict, WorkerOutcome> {
            self.calls.lock().unwrap().push(format!("review:{}:{r}", s.id));
            Ok(if s.iter >= self.pass_after { Verdict::Pass } else { Verdict::Fail(vec!["fix me".into()]) })
        }
        fn fix(&self, s: &StoryLoop) -> RunOutcome {
            self.calls.lock().unwrap().push(format!("fix:{}", s.id));
            let mut once = self.fix_questions_once.lock().unwrap();
            if *once {
                *once = false;
                return RunOutcome::Question(crate::decision::parse_needs_decision(
                    "NEEDS_DECISION:\nquestion: which approach?\noptions:\n  - A: do A\n  - B: do B\n\
                     recommendation: A\ncontext: ambiguous\n",
                ).unwrap());
            }
            RunOutcome::Completed
        }
        fn qc(&self, _s: &StoryLoop) -> QcOutcome {
            self.calls.lock().unwrap().push("qc".into());
            self.qc_outcome.clone()
        }
        fn finalize(&self, s: &StoryLoop, flagged: bool) -> Result<(), String> {
            self.calls.lock().unwrap().push(format!("final:{}:{flagged}", s.id));
            self.finalize_err.clone().map_or(Ok(()), Err)
        }
        fn resolve(
            &self,
            s: &StoryLoop,
            _p: &crate::decision::PendingDecision,
            j: &str,
        ) -> Result<crate::decision::JudgeDecision, WorkerOutcome> {
            self.calls.lock().unwrap().push(format!("resolve:{}:{j}", s.id));
            let answer = if matches!(self.resolve_basis, crate::decision::Basis::CannotDecide) {
                String::new()
            } else {
                "do A".into()
            };
            Ok(crate::decision::JudgeDecision { answer, basis: self.resolve_basis.clone(), rationale: "r".into(), debate: vec![] })
        }
        fn log_decision(&self, s: &StoryLoop, _q: &str, _a: &str, _b: &crate::decision::Basis, flagged: bool, _d: &[String]) {
            self.calls.lock().unwrap().push(format!("log_decision:{}:{flagged}", s.id));
        }
        fn consult(&self, s: &StoryLoop, _b: &Blocker, engine: &str) -> Result<Result<Intervention, Vec<String>>, WorkerOutcome> {
            self.calls.lock().unwrap().push(format!("consult:{}:{engine}", s.id));
            Ok(Err(vec!["no answer scripted".into()]))
        }
    }

    // The five scenarios below were migrated from the removed blocking `advance`
    // loop to the concurrent `drive_to_quiescence` (tick/reap) driver. Each keeps
    // the same MockSteps + assertions; the fix-originated-question scenario folded
    // into `tick_reap_resolve_continuation_converges` (below) to avoid duplication.

    #[test]
    fn tick_reap_runs_author_review_fix_until_finalized() {
        // A Ready story that fails its first review runs author → review(fail) →
        // fix → review(pass) → finalize to InReview, driven by the concurrent loop.
        let board = Arc::new(Mutex::new(vec![sl("A", Phase::Ready, 0)]));
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let mock = Arc::new(MockSteps {
            pass_after: 1,
            calls: std::sync::Mutex::new(vec![]),
            qc_outcome: QcOutcome::Pass,
            resolve_basis: crate::decision::Basis::SpecDerived,
            author_questions_once: std::sync::Mutex::new(false),
            fix_questions_once: std::sync::Mutex::new(false),
            finalize_err: None,
        });
        let steps: Arc<dyn RunSteps> = mock.clone();
        let cps = caps(2, 3);
        let events = drive_to_quiescence(Arc::clone(&board), &engines, &cps, steps);

        assert_eq!(board.lock().unwrap()[0].phase, Phase::InReview);
        let calls = mock.calls.lock().unwrap();
        // One fix happened (fail at iter 0, pass at iter 1), reviewer ≠ author.
        assert!(calls.iter().any(|c| c.starts_with("fix:A")), "a fix ran: {calls:?}");
        assert!(calls.iter().any(|c| c == "final:A:false"), "A finalized: {calls:?}");
        assert!(events.iter().any(|e| e.kind == "finalize"));
    }

    #[test]
    fn event_text_is_one_line_and_at_most_300_chars() {
        assert_eq!(event_text("a\n  b\t\tc   d\r\n").as_deref(), Some("a b c d"));
        assert_eq!(event_text("x → y").as_deref(), Some("x → y"));
        assert_eq!(event_text(&"a".repeat(300)).map(|s| s.chars().count()), Some(300));
        let cut = event_text(&"a".repeat(301)).unwrap();
        assert_eq!(cut, format!("{}…", "a".repeat(300)));
        let cut = event_text(&"é".repeat(301)).unwrap();
        assert_eq!(cut, format!("{}…", "é".repeat(300)));
        assert_eq!(event_text(""), None);
        assert_eq!(event_text(" \n\t "), None);
    }

    #[test]
    fn tick_reap_author_question_resolves_spec_derived_and_converges() {
        // An AUTHOR-originated NEEDS_DECISION is resolved (spec-derived →
        // Proceed); the developer re-dispatches through author() to completion,
        // then reviews (pass) and finalizes.
        let board = Arc::new(Mutex::new(vec![sl("A", Phase::Ready, 0)]));
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let mock = Arc::new(MockSteps {
            pass_after: 0,
            calls: std::sync::Mutex::new(vec![]),
            qc_outcome: QcOutcome::Pass,
            resolve_basis: crate::decision::Basis::SpecDerived,
            author_questions_once: std::sync::Mutex::new(true),
            fix_questions_once: std::sync::Mutex::new(false),
            finalize_err: None,
        });
        let steps: Arc<dyn RunSteps> = mock.clone();
        let cps = caps(2, 3);
        let events = drive_to_quiescence(Arc::clone(&board), &engines, &cps, steps);

        assert_eq!(board.lock().unwrap()[0].phase, Phase::InReview,
            "the question is resolved and the developer re-dispatches to completion");
        let calls = mock.calls.lock().unwrap();
        assert!(calls.iter().any(|c| c == "resolve:A:codex"),
            "judge dispatch (≠ author) recorded: {calls:?}");
        assert!(calls.iter().any(|c| c == "log_decision:A:false"),
            "a spec-derived Proceed logs an unflagged decision: {calls:?}");
        assert!(events.iter().any(|e| e.kind == "needs_decision"));
        assert!(events.iter().any(|e| e.kind == "decision" && e.verdict.as_deref() == Some("spec-derived")));
        assert!(events.iter().any(|e| e.kind == "needs_decision" && e.question.as_deref() == Some("which approach?")),
            "the needs_decision event carries the question: {events:?}");
        assert!(events.iter().any(|e| e.kind == "decision"
            && e.question.as_deref() == Some("which approach?") && e.answer.as_deref() == Some("do A")),
            "the decision event carries the question and the applied answer: {events:?}");
    }

    #[test]
    fn tick_reap_cannot_decide_with_no_options_parks_the_story() {
        // CannotDecide with no options to fall back on must park, not proceed.
        let board = Arc::new(Mutex::new(vec![{
            let mut l = sl("A", Phase::AwaitingDecision(pending_stub()), 0);
            l.author = Some("claude".into());
            l
        }]));
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let mock = Arc::new(MockSteps {
            pass_after: 0,
            calls: std::sync::Mutex::new(vec![]),
            qc_outcome: QcOutcome::Pass,
            resolve_basis: crate::decision::Basis::CannotDecide,
            author_questions_once: std::sync::Mutex::new(false),
            fix_questions_once: std::sync::Mutex::new(false),
            finalize_err: None,
        });
        let steps: Arc<dyn RunSteps> = mock.clone();
        let cps = caps(2, 3);
        let events = drive_to_quiescence(Arc::clone(&board), &engines, &cps, steps);

        {
            let b = board.lock().unwrap();
            assert!(matches!(b[0].phase, Phase::Parked(_)),
                "CannotDecide with no options must park: {:?}", b[0].phase);
            assert_eq!(b[0].decisions, 0, "parked without spending a resolved decision");
        }
        assert!(events.iter().any(|e| e.kind == "parked"));
        assert!(mock.calls.lock().unwrap().iter().any(|c| c == "log_decision:A:true"),
            "a Park is itself logged as a flagged decision: {:?}", mock.calls.lock().unwrap());
    }

    #[test]
    fn tick_reap_assumption_proceeds_flagged_and_converges() {
        // An assumption proceeds (flagged) and re-dispatches to
        // completion, converging to InReview.
        let board = Arc::new(Mutex::new(vec![{
            let mut l = sl("A", Phase::AwaitingDecision(pending_stub()), 0);
            l.author = Some("claude".into());
            l
        }]));
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let mock = Arc::new(MockSteps {
            pass_after: 0,
            calls: std::sync::Mutex::new(vec![]),
            qc_outcome: QcOutcome::Pass,
            resolve_basis: crate::decision::Basis::Assumption,
            author_questions_once: std::sync::Mutex::new(false),
            fix_questions_once: std::sync::Mutex::new(false),
            finalize_err: None,
        });
        let steps: Arc<dyn RunSteps> = mock.clone();
        let cps = caps(2, 3);
        let events = drive_to_quiescence(Arc::clone(&board), &engines, &cps, steps);

        {
            let b = board.lock().unwrap();
            assert_eq!(b[0].phase, Phase::InReview,
                "an assumption proceeds and converges: {:?}", b[0].phase);
            assert_eq!(b[0].decisions, 1);
        }
        assert!(events.iter().any(|e| e.kind == "decision"
            && e.verdict.as_deref() == Some("assumption") && e.reason.as_deref() == Some("flagged")));
        assert!(mock.calls.lock().unwrap().iter().any(|c| c == "log_decision:A:true"),
            "a flagged Proceed (assumption) logs flagged=true: {:?}", mock.calls.lock().unwrap());
    }

    #[test]
    fn review_and_fix_prompts_carry_context() {
        let dir = std::env::temp_dir().join(format!("mezkaa_orch_pr_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("s.md");
        std::fs::write(&f, "---\nid: S9\ntitle: Login\n---\nBuild the login screen.\n").unwrap();
        let parsed = crate::stories::parse_story_file(&f).unwrap();
        let rp = build_review_prompt(&parsed, "diff --git a/x b/x", true, true, &[], &[], &[]);
        assert!(!rp.contains("Visual QC is switched off"), "QC on: no QC waiver");
        assert!(build_review_prompt(&parsed, "d", false, true, &[], &[], &[]).contains("Visual QC is switched off"),
            "QC off: the reviewer is told not to demand QC evidence");
        assert!(rp.contains("VERDICT:"), "instructs the reviewer to emit a verdict");
        // One order (final review, item 3): the one VERDICT line, then every issue as a bullet,
        // then nothing; never "end with the VERDICT line" beside "bullets after it".
        assert!(rp.contains(REVIEW_REPLY_ORDER), "{rp}");
        assert_eq!(
            REVIEW_REPLY_ORDER,
            "Finish your reply with exactly one line `VERDICT: PASS` or `VERDICT: FAIL`, then every issue you found, \
each on its own line as a `- ` bullet, and nothing after the bullets."
        );
        assert!(!rp.contains("End your reply with"), "{rp}");
        assert!(!rp.contains("AFTER the VERDICT"), "{rp}");
        assert_eq!(rp.matches("`- `").count(), 1, "one bullet instruction: {rp}");
        assert!(rp.contains("diff --git"), "includes the diff");
        assert!(rp.to_lowercase().contains("do not") || rp.to_lowercase().contains("read-only"), "review is read-only");
        let fp = build_fix_prompt(&parsed, &["missing null check".into()], None);
        assert!(fp.contains("missing null check"), "carries the reviewer's issues");
        assert!(fp.contains("S9"), "identifies the story");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn noted_story(note: Option<&str>) -> ParsedStory {
        let s = ParsedStory {
            frontmatter: crate::stories::Frontmatter { id: "S-5".into(), title: "Login".into(), ..Default::default() },
            body: "Users sign in with a passcode.".into(), file: "S-5.md".into(), error: None,
        };
        story_with_owner_note(s, note)
    }

    /// `block` sits after `story_text` and before `next`, once.
    fn assert_block_between(p: &str, block: &str, story_text: &str, next: &str) {
        assert_eq!(p.matches(block).count(), 1, "{p}");
        let (s, b, n) = (p.find(story_text).expect("story"), p.find(block).unwrap(), p.find(next).expect(next));
        assert!(s < b && b < n, "story {s}, block {b}, next {n}: {p}");
    }

    #[test]
    fn the_block_carries_the_note_and_the_rule() {
        let b = owner_note_block("use the v2 api");
        assert_eq!(b, "## The owner's answer\n\nThis ticket was parked and the owner answered. Their answer to what blocked it:\n\n    use the v2 api\n\nFollow it where it applies. The story, the project's rules and the sandbox still hold: the answer does not allow anything they forbid.");
        // Every line is indented, so no line of it can pass for a section or a fence.
        let b = owner_note_block("one\n## Diff\n```\n\nlast");
        assert!(b.contains("\n    one\n    ## Diff\n    ```\n    \n    last\n"), "{b}");
        assert!(!b.lines().any(|l| l.starts_with("## ") && l != "## The owner's answer"), "{b}");
        assert!(!b.lines().any(|l| l.starts_with("```")), "{b}");
        // Cut to NOTE_MAX characters, not bytes.
        let long = owner_note_block(&"é".repeat(crate::answers::NOTE_MAX + 50));
        assert_eq!(long.matches('é').count(), crate::answers::NOTE_MAX);
    }

    #[test]
    fn no_note_no_block() {
        let plain = noted_story(None);
        assert_eq!(plain.body, "Users sign in with a passcode.");
        assert_eq!(noted_story(Some("   \n ")).body, plain.body, "blank is no note");
        assert!(!build_fix_prompt(&plain, &["x".into()], None).contains("The owner's answer"));
    }

    #[test]
    fn the_author_prompt_carries_the_owners_answer() {
        let s = noted_story(Some("use the v2 api"));
        let block = owner_note_block("use the v2 api");
        let mut p = crate::runtime::build_story_prompt(&s, None);
        p.push_str("\n\nA previous run of this story was stopped");
        assert_block_between(&p, &block, "Users sign in", "A previous run of this story was stopped");
        assert_block_between(&p, &block, "Users sign in", "Implement this story in this repository.");
    }

    #[test]
    fn the_fix_prompt_carries_the_owners_answer() {
        let s = noted_story(Some("use the v2 api"));
        let p = build_fix_prompt(&s, &["missing null check".into()], None);
        assert_block_between(&p, &owner_note_block("use the v2 api"), "Users sign in", "## Issues to fix");
    }

    #[test]
    fn the_review_prompt_carries_the_owners_answer() {
        let s = noted_story(Some("use the v2 api"));
        let p = build_review_prompt(&s, "the diff", false, true, &[], &[], &[]);
        assert_block_between(&p, &owner_note_block("use the v2 api"), "Users sign in", "## Diff");
    }

    #[test]
    fn the_consult_prompt_carries_the_owners_answer() {
        let s = noted_story(Some("use the v2 api"));
        let kind = BlockerKind::Permission;
        let b = Blocker { signature: crate::intervention::signature(&kind, "denied"), kind, step: Step::Author, detail: "denied".into(), completed: false };
        let p = crate::intervention::build_consult_prompt(&s, &b, &["tried X".into()], &[], crate::intervention::CONSULT_RULES);
        assert_block_between(&p, &owner_note_block("use the v2 api"), "Users sign in", "Earlier attempts:");
    }

    #[test]
    fn the_judge_prompt_carries_the_owners_answer() {
        let s = noted_story(Some("use the v2 api"));
        let pending = crate::decision::PendingDecision {
            question: "Which calendar?".into(), options: vec!["A".into(), "B".into()],
            recommendation: None, context: "ctx".into(), scope_finding: None,
        };
        let p = crate::decision::build_judge_decision_prompt(&s, &pending, &[]);
        assert_block_between(&p, &owner_note_block("use the v2 api"), "Users sign in", "## The developer's question");
    }

    /// Two stored screenshots, `shot-1.png` and `shot-2.png`, in a folder whose
    /// path has a space, as the app's data directory has.
    fn two_shots(tag: &str) -> (PathBuf, Vec<FeedbackShot>) {
        let dir = std::env::temp_dir().join(format!("mezkaa_shots_{tag}_{}", std::process::id())).join("Application Support");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let shots: Vec<FeedbackShot> = ["a", "b"]
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let file = dir.join(format!("{f}.png"));
                std::fs::write(&file, [0x89, b'P', b'N', b'G']).unwrap();
                FeedbackShot { name: format!("shot-{}.png", i + 1), file: file.to_string_lossy().into() }
            })
            .collect();
        (dir.parent().unwrap().to_path_buf(), shots)
    }

    /// A feedback ticket of round 1 with `shots` and the owner's `note`.
    fn feedback_loop(note: Option<&str>, shots: Vec<FeedbackShot>) -> (ParsedStory, StoryLoop) {
        let s = ParsedStory {
            frontmatter: crate::stories::Frontmatter {
                id: "S-6".into(), title: "Feedback round 1: Sort".into(), feedback_round: Some(1), ..Default::default()
            },
            body: "1. The sort arrow points the wrong way.\n\n    Screenshots: shot-1.png, shot-2.png".into(),
            file: "S-6.md".into(),
            error: None,
        };
        let mut l = StoryLoop::from_parsed(&s, 0);
        l.owner_note = note.map(str::to_string);
        l.shots = shots;
        (s, l)
    }

    fn by_path_block(shots: &[FeedbackShot]) -> String {
        format!(
            "## Screenshots from the owner\n\nThe points above name these pictures. Open each one with your Read tool before you start:\n\n- shot-1.png: {}\n- shot-2.png: {}",
            shots[0].file, shots[1].file
        )
    }

    #[test]
    fn the_author_prompt_lists_the_shots_by_path() {
        let (dir, shots) = two_shots("author");
        assert_eq!(shots_block(&shots, Sees::ByPath), by_path_block(&shots));
        let (s, l) = feedback_loop(Some("use the v2 api"), shots.clone());
        let p = crate::runtime::build_story_prompt(&story_for_run(s, &l, "claude"), None);
        let block = by_path_block(&shots);
        assert_block_between(&p, &block, "The sort arrow points", "Implement this story in this repository.");
        // After the owner's answer, which follows the story.
        assert_block_between(&p, &block, &owner_note_block("use the v2 api"), "Implement this story in this repository.");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_fix_prompt_lists_the_shots_by_path() {
        let (dir, shots) = two_shots("fix");
        let (s, l) = feedback_loop(None, shots.clone());
        let p = build_fix_prompt(&story_for_run(s, &l, "claude"), &["missing null check".into()], None);
        assert_block_between(&p, &by_path_block(&shots), "The sort arrow points", "## Issues to fix");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_review_prompt_lists_the_shots_by_path() {
        let (dir, shots) = two_shots("review");
        let (s, l) = feedback_loop(Some("use the v2 api"), shots.clone());
        let p = build_review_prompt(&story_for_run(s, &l, "claude"), "the diff", false, true, &[], &[], &[]);
        assert_block_between(&p, &by_path_block(&shots), &owner_note_block("use the v2 api"), "## Diff");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A feedback ticket of round 1 whose points name no picture.
    fn feedback_loop_without_pictures(note: Option<&str>) -> (ParsedStory, StoryLoop) {
        let (mut s, l) = feedback_loop(note, vec![]);
        s.body = "1. The sort arrow points the wrong way.".into();
        (s, l)
    }

    #[test]
    fn no_shots_no_block() {
        for how in [Sees::ByPath, Sees::Attached, Sees::No] {
            assert_eq!(shots_block(&[], how), "", "{how:?}");
        }
        for e in ["claude", "codex", "agy"] {
            let (s, l) = feedback_loop_without_pictures(Some("use the v2 api"));
            let run = story_for_run(s, &l, e);
            let (s, _) = feedback_loop_without_pictures(None);
            assert_eq!(run.body, story_with_owner_note(s, Some("use the v2 api")).body, "{e}");
            assert!(!crate::runtime::build_story_prompt(&run, None).contains("Screenshots from the owner"), "{e}");
        }
        // A ticket that is not a feedback ticket never has shots.
        let plain = noted_story(None);
        assert!(StoryLoop::from_parsed(&plain, 0).shots.is_empty());
        assert!(attached_files("codex", &[]).is_empty());
    }

    /// The ticket's points name pictures, but none are stored for it (its
    /// round's row is gone: the app's data deleted, or the project opened on
    /// another machine): the worker is told so where the shots would be.
    #[test]
    fn a_ticket_naming_pictures_none_stored_says_so() {
        let block = "## Screenshots from the owner\n\nThe points above name pictures that are not available on this machine. Work from the text.";
        for e in ["claude", "codex", "agy"] {
            let (s, l) = feedback_loop(Some("use the v2 api"), vec![]);
            let run = story_for_run(s, &l, e);
            assert!(run.body.ends_with(&format!("{}\n\n{block}", owner_note_block("use the v2 api"))), "{e}: {}", run.body);
            let (s, l) = feedback_loop(None, vec![]);
            let p = crate::runtime::build_story_prompt(&story_for_run(s, &l, e), None);
            assert_block_between(&p, block, "The sort arrow points", "Implement this story in this repository.");
        }
        // A quoted line of a point that says "Screenshots:" names no picture.
        let (mut s, l) = feedback_loop(None, vec![]);
        s.body = "1. x\n\n    > Screenshots: shot-1.png".into();
        assert!(!story_for_run(s, &l, "claude").body.contains("Screenshots from the owner"));
        // Nor does a ticket that is not a feedback ticket.
        let (s, mut l) = feedback_loop(None, vec![]);
        l.feedback_round = None;
        assert!(!story_for_run(s, &l, "claude").body.contains("Screenshots from the owner"));
    }

    #[test]
    fn the_consult_and_judge_prompts_get_no_shots() {
        // Only the author, fix and review steps build their story with
        // `story_for_run`; consult and the Judge keep the owner's note alone.
        let src = include_str!("orchestrator.rs");
        let steps = &src[src.find("impl RunSteps for RealSteps {").unwrap()..];
        let steps = &steps[..steps.find("\n}\n").unwrap()];
        assert_eq!(steps.matches("story_for_run(parsed, story, ").count(), 3, "author, review, fix");
        assert_eq!(steps.matches("story_with_owner_note(parsed, story.owner_note.as_deref())").count(), 2, "resolve, consult");
    }

    #[test]
    fn agy_review_is_shown_screenshot_paths() {
        let (dir, shots) = two_shots("agy");
        assert_eq!((sees("claude"), sees("codex"), sees("agy"), sees("bard")), (Sees::ByPath, Sees::Attached, Sees::ByPath, Sees::No));
        let (s, l) = feedback_loop(None, shots.clone());
        let p = build_review_prompt(&story_for_run(s, &l, "agy"), "the diff", false, true, &[], &[], &[]);
        assert!(p.contains(&shots[0].file) && p.contains(&shots[1].file), "{p}");
        assert!(Path::new(&shots[0].file).is_absolute());
        assert!(p.contains("your file-reading tool") && !p.contains("Read tool"), "{p}");
        assert!(attached_files("agy", &shots).is_empty());
        let argv = review_run_argv("agy", "look", &shots).unwrap();
        assert_eq!(argv.last().map(String::as_str), Some("look"), "paths are in the prompt, not added by the argv");
        assert_eq!(argv.iter().filter(|x| x.contains("Screenshot:")).count(), 0);
        // Codex is told they are attached, in order, and gets them so.
        let attached = "## Screenshots from the owner\n\nThe points above name these pictures. They are attached to this message, in this order:\n\n- shot-1.png\n- shot-2.png";
        assert_eq!(shots_block(&shots, Sees::Attached), attached);
        let (s, l) = feedback_loop(None, shots.clone());
        let p = build_fix_prompt(&story_for_run(s, &l, "codex"), &["x".into()], None);
        assert_block_between(&p, attached, "The sort arrow points", "## Issues to fix");
        assert_eq!(attached_files("codex", &shots), vec![shots[0].file.clone(), shots[1].file.clone()]);
        assert!(attached_files("claude", &shots).is_empty(), "claude opens them by path");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_claude_review_with_shots_may_read_and_nothing_else() {
        let (dir, shots) = two_shots("claudereview");
        let with = review_run_argv("claude", "look", &shots).unwrap();
        assert_eq!(with, crate::engine::review_argv("claude", "", "look").unwrap());
        assert!(with.contains(&"--tools=Read,Glob,Grep".to_string()), "{with:?}");
        assert!(!with.iter().any(|a| a == "--dangerously-skip-permissions"), "a reviewer never edits");
        assert_eq!(with.last().unwrap(), "look");
        // A codex reviewer gets the pictures attached, the prompt last.
        let x = review_run_argv("codex", "look", &shots).unwrap();
        assert_eq!(&x[x.len() - 6..], ["-i", &shots[0].file, "-i", &shots[1].file, "--", "look"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_review_without_shots_is_as_before() {
        for e in ["claude", "codex"] {
            assert_eq!(review_run_argv(e, "look", &[]).unwrap(), crate::engine::review_argv(e, "", "look").unwrap(), "{e}");
        }
        assert!(review_run_argv("bard", "look", &[]).is_err());
    }

    #[test]
    fn a_missing_shot_is_named_and_not_passed() {
        let (dir, shots) = two_shots("missing");
        std::fs::remove_file(&shots[0].file).unwrap();
        assert_eq!(
            shots_block(&shots, Sees::ByPath),
            format!("## Screenshots from the owner\n\nThe points above name these pictures. Open each one with your Read tool before you start:\n\n- shot-1.png (missing)\n- shot-2.png: {}", shots[1].file)
        );
        assert_eq!(
            shots_block(&shots, Sees::Attached),
            "## Screenshots from the owner\n\nThe points above name these pictures. They are attached to this message, in this order:\n\n- shot-1.png (missing)\n- shot-2.png"
        );
        assert_eq!(attached_files("codex", &shots), vec![shots[1].file.clone()]);
        let x = review_run_argv("codex", "look", &shots).unwrap();
        assert!(!x.contains(&shots[0].file), "{x:?}");
        assert_eq!(&x[x.len() - 4..], ["-i", &shots[1].file, "--", "look"]);
        // Every file gone: nothing attached, and no `--`.
        std::fs::remove_file(&shots[1].file).unwrap();
        assert_eq!(review_run_argv("codex", "look", &shots).unwrap(), crate::engine::review_argv("codex", "", "look").unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn give_shots_fills_only_feedback_loops() {
        let (_, mut fb) = feedback_loop(None, vec![]);
        let mut other = StoryLoop::from_parsed(&noted_story(None), 1);
        other.id = "S-6".into(); // same id, not a feedback ticket: still none
        fb.id = "S-6".into();
        let shot = FeedbackShot { name: "shot-1.png".into(), file: "/d/a.png".into() };
        let by: HashMap<String, Vec<FeedbackShot>> = [("S-6".to_string(), vec![shot.clone()])].into();
        let mut loops = vec![fb, other];
        give_shots(&mut loops, &by);
        assert_eq!(loops[0].shots, vec![shot]);
        assert!(loops[1].shots.is_empty());
    }

    #[test]
    fn build_fix_prompt_appends_the_flow_contract_when_there_is_one() {
        let dir = std::env::temp_dir().join(format!("mezkaa_orch_fixflow_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("s.md");
        std::fs::write(&f, "---\nid: S9\ntitle: Login\n---\nBuild the login screen.\n").unwrap();
        let parsed = crate::stories::parse_story_file(&f).unwrap();
        let flow = crate::runtime::FlowDeliverable {
            rel: "qc/flows/login.yaml".into(),
            package: "com.example.app".into(),
        };
        let fp = build_fix_prompt(&parsed, &["missing null check".into()], Some(&flow));
        assert!(fp.contains("qc/flows/login.yaml"), "contract names the flow path");
        assert!(fp.contains("appId: com.example.app"), "contract gives the literal appId line");

        let fp_none = build_fix_prompt(&parsed, &["missing null check".into()], None);
        assert!(!fp_none.contains("appId:"), "no contract for a story without a flow");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fix_prompt_puts_known_failures_under_leave_alone_not_issues() {
        let dir = std::env::temp_dir().join(format!("mezkaa_fixleave_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("s.md");
        std::fs::write(&f, "---\nid: S1\ntitle: T\n---\nbody").unwrap();
        let parsed = crate::stories::parse_story_file(&f).unwrap();
        let issues = vec![
            "check `x` has new failures: n1".to_string(),
            format!("{}old_a, old_b", crate::baseline::LEAVE_ALONE_PREFIX),
        ];
        let p = build_fix_prompt(&parsed, &issues, None);
        let head = "## Already failing before your change";
        let at = p.find(head).expect("section present");
        assert!(p[at..].contains("- old_a\n- old_b"));
        assert!(!p.contains("- [leave-alone]"));
        assert!(!p[..at].contains("old_a"), "known ids are not under Issues to fix");
        assert!(p[..at].contains("n1"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fix_prompt_appends_the_decision_contract() {
        let dir = std::env::temp_dir().join(format!("mezkaa_fixcontract_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("s.md");
        std::fs::write(&f, "---\nid: S1\ntitle: T\n---\nbody").unwrap();
        let parsed = crate::stories::parse_story_file(&f).unwrap();
        let p = build_fix_prompt(&parsed, &["do the thing".to_string()], None);
        assert!(p.contains("Issues to fix"), "keeps the fix framing");
        assert!(p.contains("NEEDS_DECISION:"), "carries the unattended decision contract");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn multi_component_contract_rel_is_prefixed_with_the_first_component_basename() {
        // The engine's CWD in a multi-repo run is the shared run dir, so an
        // unprefixed rel would land outside every worktree and never commit.
        let d = crate::runtime::FlowDeliverable {
            rel: "qc/flows/login.yaml".into(),
            package: "com.example.app".into(),
        };
        let prefixed = prompt_flow_rel(&d, &[("/x/cmp".to_string(), "cmp".to_string()),
                                             ("/x/api".to_string(), "api".to_string())]);
        assert_eq!(prefixed, "cmp/qc/flows/login.yaml");
        let single = prompt_flow_rel(&d, &[("/x/cmp".to_string(), "cmp".to_string())]);
        assert_eq!(single, "qc/flows/login.yaml", "single-repo rel must not be prefixed");
    }

    #[test]
    fn story_worktree_is_keyed_by_story_not_run() {
        let root = Path::new("/repo/cmp");
        let a = story_worktree(root, "STORY-12");
        let b = story_worktree(root, "STORY-12");
        assert_eq!(a, b, "the same story always resolves to the same worktree");
        assert_eq!(a, Path::new("/repo/cmp/.mezkaa/wt/story-STORY-12"));
        assert_ne!(a, story_worktree(root, "STORY-13"), "different stories are isolated");
    }

    #[test]
    fn story_worktree_sanitizes_ids_that_are_not_path_safe() {
        let wt = story_worktree(Path::new("/repo"), "feat/login screen");
        assert_eq!(wt, Path::new("/repo/.mezkaa/wt/story-feat-login-screen"),
            "slashes and spaces must not create nested or ambiguous directories");
    }

    #[test]
    fn caps_from_folds_the_global_limits_and_wall_clock() {
        let l = crate::limits::Limits { run_mins: 30, story_mins: 15, fix_rounds: 3, at_once: 2 };
        let no_ep = std::collections::HashMap::new();
        let under = caps_from(&l, &Default::default(), &no_ep, 1, 10);
        assert!(!under.over_wall_clock);
        assert_eq!(under.max_parallel, 2);
        assert_eq!(under.max_iterations, 3);
        assert_eq!(under.story_max_secs, 15 * 60);
        assert!(caps_from(&l, &Default::default(), &no_ep, 1, 30).over_wall_clock, "at cap → over");
        // Zero run time and time per story mean "no limit".
        let none = crate::limits::Limits { run_mins: 0, story_mins: 0, ..l };
        let c = caps_from(&none, &Default::default(), &no_ep, 1, 999);
        assert!(!c.over_wall_clock);
        assert_eq!(c.story_max_secs, 0);
    }

    /// A parsed `config.toml` from before the global Limits: `[budgets]`
    /// and `[orchestration] max_parallel` set on the component.
    fn old_component_config() -> crate::config::ProjectConfig {
        toml::from_str(
            "schema_version = 2\nname = \"c\"\n\
             [budgets]\nmax_usd = 5.0\nmax_story_usd = 1.0\nmax_iterations = 1\nmax_wall_clock_mins = 1\nmax_story_mins = 1\n\
             [orchestration]\nmax_parallel = 7\n",
        )
        .unwrap()
    }

    #[test]
    fn old_config_with_max_usd_never_halts() {
        let cfg = old_component_config();
        assert_eq!((cfg.budgets.max_usd, cfg.budgets.max_story_usd), (5.0, 1.0), "the old keys still parse");
        let mut caps = caps_from(
            &crate::limits::Limits::default(),
            &cfg.orchestrator,
            &cfg.orchestration.engine_parallel,
            cfg.orchestration.qc_parallel,
            0,
        );
        caps.now = NOW;
        caps.available = vec!["claude".into(), "codex".into()];
        caps.orchestrator = OrchestratorState::Up("codex".into());
        // Every story is far past both old USD caps.
        let mut ready = sl("A", Phase::Ready, 0);
        ready.spent_usd = 50.0;
        let mut authored = sl("B", Phase::Authored, 1);
        authored.author = Some("claude".into());
        authored.spent_usd = 50.0;
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let acts = plan(&[ready, authored], &engines, &caps, &HashMap::new(), 0);
        assert!(acts.iter().any(|a| matches!(a, Action::Dispatch { story, .. } if story == "A")), "A still dispatches: {acts:?}");
        assert!(acts.iter().any(|a| matches!(a, Action::Review { story, .. } if story == "B")), "B still reviews: {acts:?}");
        assert!(!acts.iter().any(|a| matches!(a, Action::Halt { .. } | Action::Park { .. })), "USD never halts or parks: {acts:?}");
    }

    #[test]
    fn caps_use_global_limits_not_component_budgets() {
        let cfg = old_component_config();
        assert_eq!((cfg.budgets.max_iterations, cfg.orchestration.max_parallel), (1, 7));
        let global = crate::limits::Limits { fix_rounds: 6, ..Default::default() };
        let caps = caps_from(&global, &cfg.orchestrator, &cfg.orchestration.engine_parallel, cfg.orchestration.qc_parallel, 60);
        assert_eq!(caps.max_iterations, 6, "fix rounds come from the global Limits");
        assert_eq!(caps.max_parallel, 2, "stories at once come from the global Limits, not max_parallel = 7");
        assert_eq!(caps.story_max_secs, 120 * 60, "time per story comes from the global Limits");
        assert!(!caps.over_wall_clock, "run time comes from the global Limits, not max_wall_clock_mins = 1");
    }

    /// Mirrors `git::tests::tmp_repo`: a real, throwaway git repo with one seed
    /// commit, so `prune_worktree_if_clean` can be exercised against real `git
    /// worktree` + `git status --porcelain` output rather than a mock.
    fn tmp_repo(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("mezkaa_orch_prune_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        init_repo(&d);
        d
    }

    /// A git repo at `d` with one seed commit (see `tmp_repo`).
    fn init_repo(d: &Path) {
        std::fs::create_dir_all(d).unwrap();
        let run = |args: &[&str]| {
            std::process::Command::new("git").args(args).current_dir(d).output().unwrap()
        };
        run(&["init", "-q"]);
        run(&["config", "user.email", "t@t.dev"]);
        run(&["config", "user.name", "Test"]);
        std::fs::write(d.join("README.md"), "seed\n").unwrap();
        run(&["add", "-A"]);
        run(&["commit", "-q", "-m", "seed"]);
    }

    #[test]
    fn prior_work_counts_earlier_non_merge_commits() {
        let root = tmp_repo("wipfind");
        let git = |args: &[&str]| {
            let o = std::process::Command::new("git").args(args).current_dir(&root).output().unwrap();
            assert!(o.status.success(), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
        };
        let commit = |file: &str, msg: &str| {
            std::fs::write(root.join(file), file).unwrap();
            git(&["add", "-A"]);
            git(&["commit", "-q", "-m", msg]);
        };
        let seed = crate::git::run_git(&root, &["rev-parse".into(), "HEAD".into()]).unwrap().trim().to_string();
        // A fresh branch: nothing.
        git(&["checkout", "-q", "-b", "agent/S1"]);
        assert_eq!(prior_work(&root, "agent/S1", Some(&seed), "S1"), None);
        assert_eq!(prior_work(&root, "agent/S1", None, "S1"), None);
        // One plain commit: earlier work, not unfinished (with a base only).
        commit("a.txt", "WIP(run-2): S1");
        let w = prior_work(&root, "agent/S1", Some(&seed), "S1").expect("plain commit is earlier work");
        assert_eq!((w.commits, w.unfinished, w.newest_subject.as_str()), (1, false, "WIP(run-2): S1"));
        assert!(!w.newest_sha.is_empty());
        assert_eq!(prior_work(&root, "agent/S1", None, "S1"), None, "no base: a plain tip is not provably earlier work");
        // A stopped run's commit on top: unfinished, with or without a base.
        commit("b.txt", "WIP(run-1) unfinished: S1");
        for base in [Some(seed.as_str()), None] {
            let w = prior_work(&root, "agent/S1", base, "S1").expect("found");
            assert!(w.unfinished);
            assert_eq!(w.newest_subject, "WIP(run-1) unfinished: S1");
            assert_eq!(w.commits, if base.is_some() { 2 } else { 1 });
        }
        // Resumed: unfinished, then WIP(run-2): earlier work, NOT unfinished, 2 commits.
        git(&["reset", "-q", "--hard", "HEAD~1"]);
        git(&["reset", "-q", "--hard", "HEAD~1"]);
        commit("b.txt", "WIP(run-1) unfinished: S1");
        commit("c.txt", "WIP(run-2): S1");
        let w = prior_work(&root, "agent/S1", Some(&seed), "S1").expect("earlier work");
        assert_eq!((w.commits, w.unfinished, w.newest_subject.as_str()), (2, false, "WIP(run-2): S1"));
        git(&["reset", "-q", "--hard", "HEAD~1"]);
        // A merge landing after the stop is not work and does not hide it.
        git(&["checkout", "-q", "-b", "feat", &seed]);
        commit("f.txt", "feature progress");
        git(&["checkout", "-q", "agent/S1"]);
        git(&["merge", "-q", "--no-ff", "-m", "merge feat", "feat"]);
        let w = prior_work(&root, "agent/S1", Some(&seed), "S1").expect("merge keeps the stop visible");
        assert_eq!((w.commits, w.unfinished, w.newest_subject.as_str()), (1, true, "WIP(run-1) unfinished: S1"));
        // Another story's id is not unfinished; a missing branch is None.
        assert!(!prior_work(&root, "agent/S1", Some(&seed), "S10").unwrap().unfinished);
        assert_eq!(prior_work(&root, "agent/S1", None, "S10"), None);
        assert_eq!(prior_work(&root, "agent/none", Some(&seed), "S1"), None);
        // A base at the tip leaves an empty range.
        assert_eq!(prior_work(&root, "agent/S1", Some("agent/S1"), "S1"), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn prune_worktree_if_clean_removes_clean_and_preserves_dirty() {
        let root = tmp_repo("pw");
        let git = crate::git::RealGit;

        // A clean worktree (no uncommitted work) is force-removed.
        let wt_clean = root.join(".mezkaa").join("wt").join("clean");
        git.create_worktree(&root, &wt_clean, "agent/clean").unwrap();
        assert!(
            prune_worktree_if_clean(&git, &root, &wt_clean),
            "a clean worktree must be reported as pruned"
        );
        assert!(!wt_clean.exists(), "a clean worktree's directory must actually be gone");

        // A dirty worktree (uncommitted new file) is preserved, not deleted.
        let wt_dirty = root.join(".mezkaa").join("wt").join("dirty");
        git.create_worktree(&root, &wt_dirty, "agent/dirty").unwrap();
        std::fs::write(wt_dirty.join("scratch.txt"), "uncommitted engine work\n").unwrap();
        assert!(
            !prune_worktree_if_clean(&git, &root, &wt_dirty),
            "a dirty worktree must be reported as NOT pruned"
        );
        assert!(
            wt_dirty.exists() && wt_dirty.join("scratch.txt").exists(),
            "uncommitted work must survive — this is the only copy of it"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn decisions_path_is_keyed_by_story_like_story_worktree() {
        let root = Path::new("/repo/cmp");
        let p = decisions_path(root, "feat/login screen");
        assert_eq!(p, Path::new("/repo/cmp/.mezkaa/decisions/feat-login-screen.md"),
            "sanitized like story_worktree, under a decisions/ dir");
    }

    #[test]
    fn append_and_read_decision_log_round_trip_through_a_temp_component_root() {
        let root = std::env::temp_dir().join(format!("mezkaa_orch_decisions_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let path = decisions_path(&root, "STORY-9");

        // Absent file → empty log.
        assert!(read_decision_entries(&path).is_empty(), "no file yet → empty log");

        let e1 = crate::decision::format_decision_log_entry(
            "use Dialog?", "yes", &crate::decision::Basis::SpecDerived, false, &[]);
        let e2 = crate::decision::format_decision_log_entry(
            "empty state style?", "illustration", &crate::decision::Basis::Assumption, true, &[]);
        append_decision_entry(&path, &e1).unwrap();
        append_decision_entry(&path, &e2).unwrap();

        let lines = read_decision_entries(&path);
        assert_eq!(lines.len(), 2, "one decision → one element, not split across lines: {lines:?}");
        assert!(lines[0].contains("use Dialog?") && lines[0].contains("yes"),
            "first entry carries both its question and answer, not split: {lines:?}");
        assert!(lines[1].contains("empty state style?") && lines[1].contains("illustration"),
            "second entry carries both its question and answer, not split: {lines:?}");
        assert!(lines[1].contains("NEEDS REVIEW"), "flagged marker survives round-trip");
        assert!(lines.iter().all(|l| !l.trim().is_empty()), "no blank lines in the returned log");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn read_decisions_for_returns_logged_lines_and_empty_for_unknown() {
        let dir = std::env::temp_dir().join(format!("mezkaa_readdecfor_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.to_string_lossy().to_string();
        // Write two entries the same way the loop does, via the existing helpers.
        let p = decisions_path(std::path::Path::new(&root), "STORY-7");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        append_decision_entry(&p, "Q: a? → yes (spec-derived)").unwrap();
        append_decision_entry(&p, "Q: b? → no (assumption ⚠️ NEEDS REVIEW)").unwrap();
        let got = read_decisions_for(&root, "STORY-7");
        assert_eq!(got.len(), 2);
        assert!(got[0].contains("a?") && got[0].contains("yes"));
        assert!(read_decisions_for(&root, "NOPE").is_empty(), "unknown story → empty");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- Concurrent executor (tick/reap) -----------------------------------

    /// Drive `tick`+`reap` until the board drains, so an end-to-end scenario can
    /// assert on the final board exactly as it did under the old blocking
    /// `advance` loop. Blocks on the channel for the next completion, then
    /// reaps every completion currently ready before planning the next tick.
    /// Returns every `JudgeEvent` emitted along the way, so a migrated test can
    /// assert on the decision-log event stream the same way it did under `advance`.
    #[cfg(test)]
    fn drive_to_quiescence(
        board: Arc<Mutex<Vec<StoryLoop>>>,
        engines: &[String],
        caps: &Caps,
        steps: Arc<dyn RunSteps>,
    ) -> Vec<JudgeEvent> {
        use std::collections::HashMap;
        use std::sync::mpsc::channel;
        let (tx, rx) = channel::<Completion>();
        let mut inflight: HashMap<String, usize> = HashMap::new();
        let mut qc_inflight = 0usize;
        let mut events: Vec<JudgeEvent> = Vec::new();
        let mut emit = |e: JudgeEvent| events.push(e);
        let no_stop = || false;
        let ka = KeepAlive::default();
        let view = view_of(engines, caps);
        loop {
            let mode = tick(
                &board, engines, caps, &steps, &mut inflight, &mut qc_inflight, &tx, &mut emit,
                &no_stop,
            );
            if mode == SessionMode::Stopped {
                break;
            }
            let anything_running = inflight.values().any(|&n| n > 0) || qc_inflight > 0;
            if !anything_running {
                let board_idle = board.lock().unwrap().iter().all(|l| !is_in_flight(&l.phase));
                if board_idle {
                    break;
                }
            }
            // Block for the next completion, then drain any others already ready.
            if let Ok(first) = rx.recv() {
                reap(&board, first, &mut inflight, &mut qc_inflight, &steps, &mut emit, &ka, caps.now, &view, caps);
                while let Ok(c) = rx.try_recv() {
                    reap(&board, c, &mut inflight, &mut qc_inflight, &steps, &mut emit, &ka, caps.now, &view, caps);
                }
            }
        }
        events
    }

    #[test]
    fn tick_runs_two_authors_concurrently() {
        use std::collections::HashMap;
        use std::sync::mpsc::channel;
        use std::sync::{Arc, Barrier, Mutex};

        // A steps impl whose author() blocks on a 2-party barrier: it can only return
        // if TWO authors run at once. The old blocking loop would deadlock here; the
        // concurrent executor releases both.
        struct BarrierSteps {
            barrier: Arc<Barrier>,
            seen: Arc<Mutex<Vec<String>>>,
        }
        impl RunSteps for BarrierSteps {
            fn author(&self, s: &StoryLoop) -> RunOutcome {
                self.seen.lock().unwrap().push(s.id.clone());
                self.barrier.wait(); // needs a second author concurrently
                RunOutcome::Completed
            }
            fn review(&self, _s: &StoryLoop, _r: &str) -> Result<Verdict, WorkerOutcome> {
                Ok(Verdict::Pass)
            }
            fn fix(&self, _s: &StoryLoop) -> RunOutcome {
                RunOutcome::Completed
            }
            fn qc(&self, _s: &StoryLoop) -> QcOutcome {
                QcOutcome::Pass
            }
            fn finalize(&self, _s: &StoryLoop, _f: bool) -> Result<(), String> { Ok(()) }
            fn resolve(
                &self,
                _s: &StoryLoop,
                _p: &crate::decision::PendingDecision,
                _j: &str,
            ) -> Result<crate::decision::JudgeDecision, WorkerOutcome> {
                Ok(crate::decision::JudgeDecision {
                    answer: String::new(),
                    rationale: String::new(),
                    basis: crate::decision::Basis::CannotDecide,
                    debate: vec![],
                })
            }
            fn log_decision(
                &self,
                _s: &StoryLoop,
                _q: &str,
                _a: &str,
                _b: &crate::decision::Basis,
                _f: bool,
                _d: &[String],
            ) {
            }
            fn consult(&self, _s: &StoryLoop, _b: &Blocker, _e: &str) -> Result<Result<Intervention, Vec<String>>, WorkerOutcome> {
                Ok(Err(vec!["not consulted here".into()]))
            }
        }

        let board = Arc::new(Mutex::new(vec![sl("A", Phase::Ready, 0), sl("B", Phase::Ready, 1)]));
        let steps: Arc<dyn RunSteps> = Arc::new(BarrierSteps {
            barrier: Arc::new(Barrier::new(2)),
            seen: Arc::new(Mutex::new(Vec::new())),
        });
        let (tx, rx) = channel::<Completion>();
        let mut inflight: HashMap<String, usize> = HashMap::new();
        let mut qc_inflight = 0usize;
        let mut emit = |_e: JudgeEvent| {};
        let no_stop = || false;
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let mut c = caps(99, 3);
        c.engine_parallel.insert("claude".into(), 1);
        c.engine_parallel.insert("codex".into(), 1);

        // One tick dispatches BOTH (claude→A, codex→B), each on its own thread.
        tick(&board, &engines, &c, &steps, &mut inflight, &mut qc_inflight, &tx, &mut emit, &no_stop);
        // Both completions arrive only because both threads reached the barrier — proving overlap.
        let c1 = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("first author completed");
        let c2 = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("second author completed");
        for comp in [c1, c2] {
            reap(&board, comp, &mut inflight, &mut qc_inflight, &steps, &mut emit, &KeepAlive::default(), 0, &EngineView::default(), &caps(2, 3));
        }

        let b = board.lock().unwrap();
        assert!(b.iter().all(|l| l.phase == Phase::Authored), "both authored concurrently");
        assert_eq!(inflight.values().copied().sum::<usize>(), 0, "slots released on reap");
    }

    #[test]
    fn drive_to_quiescence_records_author_and_finalize_per_story() {
        // Two Ready stories run author → review (pass) → finalize to InReview,
        // driven purely by the concurrent tick/reap loop; keep the concrete mock
        // to inspect `calls`.
        let board = Arc::new(Mutex::new(vec![sl("A", Phase::Ready, 0), sl("B", Phase::Ready, 1)]));
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let mock = Arc::new(MockSteps {
            pass_after: 0,
            calls: std::sync::Mutex::new(vec![]),
            qc_outcome: QcOutcome::Pass,
            resolve_basis: crate::decision::Basis::SpecDerived,
            author_questions_once: std::sync::Mutex::new(false),
            fix_questions_once: std::sync::Mutex::new(false),
            finalize_err: None,
        });
        let steps: Arc<dyn RunSteps> = mock.clone();
        let cps = caps(2, 3);
        drive_to_quiescence(Arc::clone(&board), &engines, &cps, steps);

        assert!(board.lock().unwrap().iter().all(|l| l.phase == Phase::InReview));
        let calls = mock.calls.lock().unwrap();
        assert!(calls.iter().any(|c| c == "author:A"), "A authored: {calls:?}");
        assert!(calls.iter().any(|c| c == "author:B"), "B authored: {calls:?}");
        assert!(calls.iter().any(|c| c == "final:A:false"), "A finalized: {calls:?}");
        assert!(calls.iter().any(|c| c == "final:B:false"), "B finalized: {calls:?}");
    }

    #[test]
    fn judge_proceed_hands_the_continuation_to_a_worker_not_the_reap_thread() {
        // I6: reap runs on the session thread, so a Proceed never runs the
        // continuation author run there; it leaves the story due to dispatch now.
        let mut l = sl("A", Phase::Resolving, 0);
        l.author = Some("claude".into());
        l.avoid_engine = Some("codex".into());
        l.judge_pending = Some(pending_stub());
        let board = Arc::new(Mutex::new(vec![l]));
        let mock = Arc::new(MockSteps::new());
        let steps: Arc<dyn RunSteps> = mock.clone();
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let c = caps_at(NOW, &["claude", "codex"]);
        let mut inflight: HashMap<String, usize> = HashMap::from([("codex".to_string(), 1)]);
        let mut qc = 0usize;
        let mut events = vec![];
        let comp = Completion::Resolve {
            story: "A".into(),
            engine: "codex".into(),
            result: ResolveResult {
                decision: Ok(crate::decision::JudgeDecision {
                    answer: "do A".into(),
                    basis: crate::decision::Basis::SpecDerived,
                    rationale: "r".into(),
                    debate: vec![],
                }),
                pending: pending_stub(),
            },
            stats: RunStats::default(),
            signals_rate_limit: None,
            side_reports: vec![],
        };
        let reports = {
            let mut emit = |e: JudgeEvent| events.push(e);
            reap(&board, comp, &mut inflight, &mut qc, &steps, &mut emit, &KeepAlive::default(), NOW, &view_of(&engines, &c), &c)
        };
        let calls = mock.calls.lock().unwrap().clone();
        assert!(!calls.iter().any(|x| x.starts_with("author:")), "no author run inside reap: {calls:?}");
        assert_eq!(calls, vec!["log_decision:A:false"]);
        assert_eq!(
            reports,
            vec![EngineReport::Ran { engine: "codex".into(), outcome: Some(WorkerOutcome::Completed), rate_limit: None }],
            "only the Judge run is reported"
        );
        let snap = {
            let b = board.lock().unwrap();
            assert_eq!(
                b[0].phase,
                Phase::Waiting { step: Step::Author, until: NOW, reason: "decision resolved".into() }
            );
            assert!(b[0].continuation.as_deref().is_some_and(|t| t.contains("do A")), "{:?}", b[0].continuation);
            assert_eq!(b[0].decisions, 1);
            assert_eq!(b[0].retry, RetryState::default());
            assert_eq!((b[0].avoid_engine.clone(), b[0].judge_pending.clone()), (None, None));
            b.clone()
        };
        // The planner dispatches it at once, on its own author's engine.
        let acts = plan(&snap, &engines, &c, &HashMap::new(), 0);
        assert_eq!(acts, vec![Action::Dispatch { story: "A".into(), author: "claude".into() }]);
    }

    #[test]
    fn tick_reap_resolve_continuation_converges() {
        // Mirror `fix_originated_question_resolves_and_converges` via the
        // concurrent loop: a question raised mid-FIX is resolved (spec-derived →
        // Proceed) and the story re-dispatches through author() to
        // completion, then reviews (pass) and finalizes.
        let board = Arc::new(Mutex::new(vec![StoryLoop {
            id: "A".into(),
            title: "A".into(),
            file: "/s/A.md".into(),
            components: vec!["cmp".into()],
            depends_on: vec![],
            priority: 1,
            order: 0,
            phase: Phase::Reviewed(Verdict::Fail(vec!["fix me".into()])),
            iter: 0,
            author: Some("claude".into()),
            prior_status: "ready".into(),
            decisions: 0,
            continuation: None,
            feature: String::new(),
            stacked_on: vec![],
            retry: Default::default(),
            attempts: vec![],
            avoid_engine: None,
            fix_issues: vec![],
            judge_pending: None,
            repairs: vec![], grants: vec![], consult_pending: None,
            spent_secs: 0,
            spent_usd: 0.0,
            findings: vec![], subagent: None, plan_rank: None, inferred: vec![], alone: false, conflicts: vec![], assigned_author: None, assigned_reviewer: None, merge_feature: false, consult_retried: false, owner_note: None, swap_engine: None, answer_grant: None, waiting_on: vec![], answered: false, feedback_round: None, shots: vec![],
        }]));
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let mock = Arc::new(MockSteps {
            pass_after: 0,
            calls: std::sync::Mutex::new(vec![]),
            qc_outcome: QcOutcome::Pass,
            resolve_basis: crate::decision::Basis::SpecDerived,
            author_questions_once: std::sync::Mutex::new(false),
            fix_questions_once: std::sync::Mutex::new(true),
            finalize_err: None,
        });
        let steps: Arc<dyn RunSteps> = mock.clone();
        let cps = caps(2, 3);
        let events = drive_to_quiescence(Arc::clone(&board), &engines, &cps, steps);

        {
            let b = board.lock().unwrap();
            assert_eq!(b[0].phase, Phase::InReview,
                "a fix-originated question resolves and the story converges: {:?}", b[0].phase);
            assert_eq!(b[0].decisions, 1, "exactly one decision was resolved");
            assert_eq!(b[0].continuation, None, "the continuation prompt was consumed");
        }
        let calls = mock.calls.lock().unwrap();
        assert!(calls.iter().any(|c| c == "fix:A"), "the fix ran and asked a question: {calls:?}");
        assert!(calls.iter().any(|c| c == "resolve:A:codex"),
            "judge dispatch (≠ author) recorded: {calls:?}");
        assert!(calls.iter().any(|c| c.starts_with("author:A")),
            "the re-dispatch after resolve goes through author(), not fix(): {calls:?}");
        assert!(calls.iter().any(|c| c == "log_decision:A:false"),
            "a spec-derived Proceed logs an unflagged decision: {calls:?}");
        // Event-stream coverage folded in from the removed `advance`-based
        // `fix_originated_question_resolves_and_converges` test.
        assert!(events.iter().any(|e| e.kind == "needs_decision"));
        assert!(events.iter().any(|e| e.kind == "decision" && e.verdict.as_deref() == Some("spec-derived")));
        assert!(events.iter().any(|e| e.kind == "needs_decision" && e.question.as_deref() == Some("which approach?")),
            "the needs_decision event carries the question: {events:?}");
        assert!(events.iter().any(|e| e.kind == "decision"
            && e.question.as_deref() == Some("which approach?") && e.answer.as_deref() == Some("do A")),
            "the decision event carries the question and the applied answer: {events:?}");
    }

    #[test]
    fn reap_drops_a_stale_result_and_frees_the_slot() {
        // A completion arrives for a story that a Force-stop already moved off its
        // in-flight phase (here Parked). reap must free the slot but leave the
        // board untouched — never resurrect a cancelled story to `Authored`.
        let board = Arc::new(Mutex::new(vec![{
            let mut l = sl("A", Phase::Parked("forced".into()), 0);
            l.author = Some("claude".into());
            l
        }]));
        let steps: Arc<dyn RunSteps> = Arc::new(MockSteps {
            pass_after: 0,
            calls: std::sync::Mutex::new(vec![]),
            qc_outcome: QcOutcome::Pass,
            resolve_basis: crate::decision::Basis::SpecDerived,
            author_questions_once: std::sync::Mutex::new(false),
            fix_questions_once: std::sync::Mutex::new(false),
            finalize_err: None,
        });
        let mut inflight: HashMap<String, usize> = HashMap::new();
        inflight.insert("claude".into(), 1); // a slot was held for this run
        let mut qc_inflight = 0usize;
        let mut emit = |_e: JudgeEvent| {};

        reap(
            &board,
            Completion::Author { story: "A".into(), engine: "claude".into(), outcome: RunOutcome::Completed, stats: RunStats::default(), signals_rate_limit: None },
            &mut inflight,
            &mut qc_inflight,
            &steps,
            &mut emit,
            &KeepAlive::default(),
            0,
            &EngineView::default(),
            &caps(2, 3),
        );

        let b = board.lock().unwrap();
        assert_eq!(b.len(), 1, "board not corrupted");
        assert!(matches!(b[0].phase, Phase::Parked(_)), "stale result dropped, phase unchanged: {:?}", b[0].phase);
        assert_eq!(inflight.get("claude").copied(), Some(0), "the slot was still freed");
    }

    #[test]
    fn reap_emits_checks_failed_for_author_and_fix_runs_but_not_stale_ones() {
        let board = Arc::new(Mutex::new(vec![
            sl("A", Phase::Authoring, 0),
            sl("F", Phase::Fixing, 1),
            sl("S", Phase::Parked("forced".into()), 0),
        ]));
        let steps: Arc<dyn RunSteps> = Arc::new(MockSteps {
            pass_after: 0,
            calls: std::sync::Mutex::new(vec![]),
            qc_outcome: QcOutcome::Pass,
            resolve_basis: crate::decision::Basis::SpecDerived,
            author_questions_once: std::sync::Mutex::new(false),
            fix_questions_once: std::sync::Mutex::new(false),
            finalize_err: None,
        });
        let mut inflight: HashMap<String, usize> = HashMap::new();
        let mut qc_inflight = 0usize;
        let mut events: Vec<JudgeEvent> = Vec::new();
        let mut emit = |e: JudgeEvent| events.push(e);
        let failed = || RunOutcome::ChecksFailed(vec!["check `test` failed (exit 1)".into()]);
        for comp in [
            Completion::Author { story: "A".into(), engine: "claude".into(), outcome: failed(), stats: RunStats::default(), signals_rate_limit: None },
            Completion::Fix { story: "F".into(), engine: "claude".into(), outcome: failed(), stats: RunStats::default(), signals_rate_limit: None },
            Completion::Author { story: "S".into(), engine: "claude".into(), outcome: failed(), stats: RunStats::default(), signals_rate_limit: None },
        ] {
            reap(&board, comp, &mut inflight, &mut qc_inflight, &steps, &mut emit, &KeepAlive::default(), 0, &EngineView::default(), &caps(2, 3));
        }
        let checks: Vec<(&str, &str)> = events
            .iter()
            .filter(|e| e.kind == "checks")
            .map(|e| (e.story.as_deref().unwrap(), e.verdict.as_deref().unwrap()))
            .collect();
        assert_eq!(checks, vec![("A", "fail"), ("F", "fail")], "a stale result emits nothing");
        assert!(
            events.iter().filter(|e| e.kind == "checks").all(|e| e.reason.as_deref() == Some("check `test` failed (exit 1)")),
            "the issues reach the event: {events:?}"
        );
    }

    #[test]
    fn pr_events_serialize_feature_and_url_only_when_set() {
        let v = serde_json::to_value(JudgeEvent::pr_opened("Trips", "app", "https://github.com/o/app/pull/7", false)).unwrap();
        assert_eq!(v, serde_json::json!({"kind": "pr_opened", "feature": "Trips", "reason": "app",
            "url": "https://github.com/o/app/pull/7"}));
        let v = serde_json::to_value(JudgeEvent::pr_failed("Trips", "boom")).unwrap();
        assert_eq!(v, serde_json::json!({"kind": "pr_failed", "feature": "Trips", "reason": "boom"}));
        let v = serde_json::to_value(JudgeEvent::stopped()).unwrap();
        assert_eq!(v, serde_json::json!({"kind": "stopped"}));
    }

    #[test]
    fn red_base_event_carries_its_component_and_line() {
        let v = serde_json::to_value(JudgeEvent::red_base("api", "⚠ api: main already fails 1 test: p.T")).unwrap();
        assert_eq!(v, serde_json::json!({"kind": "red_base", "component": "api",
            "reason": "⚠ api: main already fails 1 test: p.T"}));
    }

    #[test]
    fn tick_halting_still_dispatches_in_flight_continuations() {
        use std::collections::HashMap;
        use std::sync::mpsc::channel;
        // A soft stop (stop()==true, which co-occurs with caps.halting) must NOT
        // block the review continuation of an already-authored story — halting is
        // designed to DRAIN in-flight work while starting nothing new. The tick's
        // stop() gate must therefore only block new Dispatch, never continuations.
        let board = Arc::new(Mutex::new(vec![{
            let mut l = sl("A", Phase::Authored, 0);
            l.author = Some("claude".into());
            l
        }]));
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let steps: Arc<dyn RunSteps> = Arc::new(MockSteps {
            pass_after: 0,
            calls: std::sync::Mutex::new(vec![]),
            qc_outcome: QcOutcome::Pass,
            resolve_basis: crate::decision::Basis::SpecDerived,
            author_questions_once: std::sync::Mutex::new(false),
            fix_questions_once: std::sync::Mutex::new(false),
            finalize_err: None,
        });
        let (tx, _rx) = channel::<Completion>();
        let mut inflight: HashMap<String, usize> = HashMap::new();
        let mut qc_inflight = 0usize;
        let mut emit = |_e: JudgeEvent| {};
        let mut c = caps(2, 3);
        c.halting = true;
        let stop = || true;

        let mode = tick(&board, &engines, &c, &steps, &mut inflight, &mut qc_inflight, &tx, &mut emit, &stop);

        assert_eq!(mode, SessionMode::Running);
        assert_eq!(board.lock().unwrap()[0].phase, Phase::Reviewing,
            "a halting session still dispatches the review continuation");
        assert_eq!(inflight.get("codex").copied(), Some(1),
            "the reviewer slot (≠ author) was taken during halt: {inflight:?}");
    }

    #[test]
    fn halting_session_drains_authored_work_without_hot_spin() {
        use std::collections::HashMap;
        use std::sync::mpsc::channel;
        // End-to-end: a soft stop (stop()==true, caps.halting) with an already-
        // authored story must DRAIN it to a terminal phase and terminate — not
        // strand it and hot-spin the session loop in "halting" forever. The bounded
        // iteration guard proves the loop actually converges (the regression would
        // exhaust the bound at `continue` without ever reaching Stopped).
        let board = Arc::new(Mutex::new(vec![{
            let mut l = sl("A", Phase::Authored, 0);
            l.author = Some("claude".into());
            l
        }]));
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let steps: Arc<dyn RunSteps> = Arc::new(MockSteps {
            pass_after: 0,
            calls: std::sync::Mutex::new(vec![]),
            qc_outcome: QcOutcome::Pass,
            resolve_basis: crate::decision::Basis::SpecDerived,
            author_questions_once: std::sync::Mutex::new(false),
            fix_questions_once: std::sync::Mutex::new(false),
            finalize_err: None,
        });
        let (tx, rx) = channel::<Completion>();
        let mut inflight: HashMap<String, usize> = HashMap::new();
        let mut qc_inflight = 0usize;
        let mut emit = |_e: JudgeEvent| {};
        let mut c = caps(2, 3);
        c.halting = true;
        let stop = || true;

        // Mirror the lib.rs session loop (tick → block-on-recv/drain → idle guard).
        let mut converged = false;
        for _ in 0..50 {
            let mode = tick(&board, &engines, &c, &steps, &mut inflight, &mut qc_inflight, &tx, &mut emit, &stop);
            if mode == SessionMode::Stopped {
                converged = true;
                break;
            }
            let anything_running = inflight.values().any(|&n| n > 0) || qc_inflight > 0;
            if anything_running {
                match rx.recv_timeout(std::time::Duration::from_secs(5)) {
                    Ok(first) => {
                        reap(&board, first, &mut inflight, &mut qc_inflight, &steps, &mut emit, &KeepAlive::default(), 0, &EngineView::default(), &caps(2, 3));
                        while let Ok(cc) = rx.try_recv() {
                            reap(&board, cc, &mut inflight, &mut qc_inflight, &steps, &mut emit, &KeepAlive::default(), 0, &EngineView::default(), &caps(2, 3));
                        }
                    }
                    Err(_) => break,
                }
            } else {
                let idle = board.lock().unwrap().iter().all(|l| !is_in_flight(&l.phase));
                if idle {
                    continue;
                }
                break;
            }
        }

        assert!(converged, "the halting session reached Drained/Stopped within the bound (no hot-spin)");
        assert_eq!(board.lock().unwrap()[0].phase, Phase::InReview,
            "the in-flight authored story drained to a terminal phase during halt");
    }

    #[test]
    fn checks_failed_settles_as_a_failed_review_so_the_fix_loop_handles_it() {
        let p = settle_run(&RunOutcome::ChecksFailed(vec!["check `x` failed (exit 1):\nboom".into()]));
        assert_eq!(p, Phase::Reviewed(Verdict::Fail(vec!["check `x` failed (exit 1):\nboom".into()])));
    }

    #[test]
    fn prepare_story_worktree_branches_from_the_feature_and_runs_copy_and_init() {
        let root = tmp_repo("prep");
        std::fs::write(root.join("local.properties"), "sdk.dir=/x\n").unwrap();
        // Git-ignored in every worktree (info/exclude is shared), as checks.copy requires.
        std::fs::write(root.join(".git/info/exclude"), "local.properties\n").unwrap();
        let fwt = crate::features::feature_worktree(&root, "f");
        crate::git::ensure_feature_branch(&root, "feature/f", "HEAD", &fwt).unwrap();
        std::fs::write(fwt.join("feat.txt"), "on feature\n").unwrap();
        crate::git::RealGit.commit_all(&fwt, "feature commit").unwrap();
        let checks = crate::config::Checks {
            copy: vec!["local.properties".into()],
            init: vec!["touch .init-ran".into()],
            ..Default::default()
        };
        let wt = story_worktree(&root, "S1");
        prepare_story_worktree(&root, &wt, "agent/S1", "feature/f", &checks, &[], &NO_CANCEL, "S1").unwrap();
        assert!(wt.join("feat.txt").exists(), "story branch starts at the feature tip");
        assert!(wt.join("local.properties").exists());
        assert!(wt.join(".init-ran").exists());
        std::fs::remove_file(wt.join(".init-ran")).unwrap();
        prepare_story_worktree(&root, &wt, "agent/S1", "feature/f", &checks, &[], &NO_CANCEL, "S1").unwrap();
        assert!(!wt.join(".init-ran").exists(), "an existing worktree is not re-initialized");
    }

    #[test]
    fn checks_init_sees_its_components_pass_var() {
        std::env::set_var("MEZKAA_T13_INIT_VAR", "init-val");
        let root = tmp_repo("prepenv");
        let fwt = crate::features::feature_worktree(&root, "f");
        crate::git::ensure_feature_branch(&root, "feature/f", "HEAD", &fwt).unwrap();
        let checks = crate::config::Checks {
            init: vec!["echo ${MEZKAA_T13_INIT_VAR-unset} > .init-var".into()],
            ..Default::default()
        };
        let wt = story_worktree(&root, "S9");
        let pass = vec!["MEZKAA_T13_INIT_VAR".to_string()];
        prepare_story_worktree(&root, &wt, "agent/S9", "feature/f", &checks, &pass, &NO_CANCEL, "S9").unwrap();
        assert_eq!(std::fs::read_to_string(wt.join(".init-var")).unwrap().trim(), "init-val");
        // component_env_pass reads each component's own config.
        let mut cfg = crate::config::ProjectConfig { name: "x".into(), ..Default::default() };
        cfg.env.pass = vec!["ONLY_THIS".into()];
        crate::config::save(&root, &cfg).unwrap();
        assert_eq!(component_env_pass(&root), vec!["ONLY_THIS".to_string()]);
        assert!(component_env_pass(Path::new("/nonexistent/x")).is_empty());
    }

    #[test]
    fn prepare_story_worktree_removes_the_worktree_when_init_fails() {
        let root = tmp_repo("prepfail");
        let fwt = crate::features::feature_worktree(&root, "f");
        crate::git::ensure_feature_branch(&root, "feature/f", "HEAD", &fwt).unwrap();
        let checks = crate::config::Checks { init: vec!["exit 7".into()], ..Default::default() };
        let wt = story_worktree(&root, "S2");
        let e = prepare_story_worktree(&root, &wt, "agent/S2", "feature/f", &checks, &[], &NO_CANCEL, "S2").unwrap_err();
        assert!(e.starts_with("init failed"), "{e}");
        assert!(!wt.exists());
        assert!(
            !crate::git::RealGit.branch_exists(&root, "agent/S2"),
            "the branch this call cut is dropped, so a retry recuts from the feature tip"
        );

        // A story branch that existed before the call is never deleted.
        crate::git::run_git(&root, &["branch".into(), "agent/S2b".into(), "feature/f".into()]).unwrap();
        let wt_b = story_worktree(&root, "S2b");
        prepare_story_worktree(&root, &wt_b, "agent/S2b", "feature/f", &checks, &[], &NO_CANCEL, "S2b").unwrap_err();
        assert!(!wt_b.exists());
        assert!(crate::git::RealGit.branch_exists(&root, "agent/S2b"));
    }

    #[test]
    fn review_diff_is_against_the_feature_branch_not_head() {
        let root = tmp_repo("diffbase");
        let fwt = crate::features::feature_worktree(&root, "f");
        crate::git::ensure_feature_branch(&root, "feature/f", "HEAD", &fwt).unwrap();
        std::fs::write(fwt.join("already.txt"), "merged earlier\n").unwrap();
        crate::git::RealGit.commit_all(&fwt, "earlier story").unwrap();
        let wt = story_worktree(&root, "S3");
        crate::git::create_worktree_from(&root, &wt, "agent/S3", "feature/f").unwrap();
        std::fs::write(wt.join("mine.txt"), "this story\n").unwrap();
        crate::git::RealGit.commit_all(&wt, "S3").unwrap();
        let d = diff_for_branch(&root, "feature/f", "agent/S3").unwrap();
        assert!(d.contains("mine.txt") && !d.contains("already.txt"));
    }

    #[test]
    fn review_fails_without_asking_a_reviewer_when_there_is_nothing_to_review() {
        let root = tmp_repo("emptydiff");
        let fwt = crate::features::feature_worktree(&root, "f");
        crate::git::ensure_feature_branch(&root, "feature/f", "HEAD", &fwt).unwrap();
        let wt = story_worktree(&root, "S7");
        crate::git::create_worktree_from(&root, &wt, "agent/S7", "feature/f").unwrap();
        let comps = vec![(root.to_string_lossy().to_string(), "r".to_string())];
        let empty = "no changes to review: the story branch has no commits beyond feature/f".to_string();
        assert_eq!(review_diff(&comps, "feature/f", "agent/S7", "S7", &[]), Err(empty.clone()));
        // The reviewer engine named here doesn't exist: reaching it would fail differently.
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        let mut story = feature_story(&root, "S7", "f", &[]);
        let file = root.join("S7.md");
        std::fs::write(&file, "---\nid: S7\ntitle: T\n---\nbody\n").unwrap();
        story.file = file.to_string_lossy().to_string();
        assert_eq!(steps.review(&story, "no-such-engine"), Ok(Verdict::Fail(vec![empty])));
        // A diff git can't produce is not reviewed either.
        let e = review_diff(&comps, "feature/f", "agent/missing", "S7", &[]).unwrap_err();
        assert!(e.starts_with("could not diff agent/missing against feature/f"), "{e}");
        // Multi-repo: one repo with a change is enough.
        std::fs::write(wt.join("a.txt"), "x\n").unwrap();
        crate::git::RealGit.commit_all(&wt, "S7").unwrap();
        let other = tmp_repo("emptydiff2");
        let ofwt = crate::features::feature_worktree(&other, "f");
        crate::git::ensure_feature_branch(&other, "feature/f", "HEAD", &ofwt).unwrap();
        crate::git::run_git(&other, &["branch".into(), "agent/S7".into(), "feature/f".into()]).unwrap();
        let both = vec![comps[0].clone(), (other.to_string_lossy().to_string(), "o".to_string())];
        let (d, _) = review_diff(&both, "feature/f", "agent/S7", "S7", &[]).unwrap();
        assert!(d.starts_with("# r\n") && d.contains("a.txt") && d.contains("# o\n"), "{d}");
    }

    /// A repo with `feature/f` and a story branch `agent/<id>` cut from it
    /// with no commit, and a ticket file for `id` on feature `f`.
    fn empty_story_branch(tag: &str, id: &str) -> (PathBuf, PathBuf, StoryLoop) {
        let root = tmp_repo(tag);
        let fwt = crate::features::feature_worktree(&root, "f");
        crate::git::ensure_feature_branch(&root, "feature/f", "HEAD", &fwt).unwrap();
        let wt = story_worktree(&root, id);
        crate::git::create_worktree_from(&root, &wt, &format!("agent/{id}"), "feature/f").unwrap();
        let mut story = feature_story(&root, id, "f", &[]);
        let file = root.join(format!("{id}.md"));
        std::fs::write(&file, format!("---\nid: {id}\ntitle: T\nstatus: in_progress\n---\nbody\n")).unwrap();
        story.file = file.to_string_lossy().to_string();
        (root, wt, story)
    }

    #[test]
    fn story_run_dir_is_the_story_worktree_when_it_exists() {
        let (root, wt, story) = empty_story_branch("rundirwt", "S5");
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        assert!(wt.is_dir());
        assert_eq!(steps.story_run_dir(&story), wt.to_string_lossy().to_string());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn story_run_dir_falls_back_to_the_component_root() {
        let root = tmp_repo("rundirroot");
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        let story = feature_story(&root, "S6", "f", &[]);
        assert!(!story_worktree(&root, "S6").exists());
        assert_eq!(steps.story_run_dir(&story), root.to_string_lossy().to_string());
        // No component at all: no folder.
        let mut none = story.clone();
        none.components = vec![];
        assert_eq!(steps.story_run_dir(&none), "");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Every read-only run the stand-in saw, as `(cwd, argv)`.
    type SeenRuns = Arc<Mutex<Vec<(String, Vec<String>)>>>;

    /// A read-only stand-in that records each run's folder and argv and
    /// completes it with `reply`, starting no engine.
    fn recording_runs(seen: SeenRuns, reply: &'static str) -> impl Fn(&str, &[String], &str) -> ObservedRun {
        move |_engine, args, cwd| {
            seen.lock().unwrap().push((cwd.to_string(), args.to_vec()));
            let run = crate::outcome::EngineRun {
                exit: crate::outcome::RunExit::Ok,
                output: reply.to_string(),
                signals: Default::default(),
            };
            (WorkerOutcome::Completed, run)
        }
    }

    #[test]
    fn per_ticket_read_only_runs_start_in_the_worktree() {
        let (root, wt, story) = empty_story_branch("runsinwt", "S9");
        std::fs::write(wt.join("only_on_branch.txt"), "x\n").unwrap();
        crate::git::RealGit.commit_all(&wt, "S9").unwrap();
        // The brief, the scope record and the decision log live in the root's
        // `.mezkaa/`, which the worktree does not have.
        std::fs::create_dir_all(root.join(".mezkaa")).unwrap();
        std::fs::write(root.join(".mezkaa").join("MEZKAA.md"), "BRIEF-IN-THE-ROOT\n").unwrap();
        let kept = crate::scope::ScopeRecord {
            kept: vec![crate::scope::ScopeKept { finding: "KEPT-IN-THE-ROOT".into(), justification: "why".into() }],
            removed: vec![],
        };
        crate::scope::save(&root, "S9", &kept).unwrap();
        append_decision_entry(&decisions_path(&root, "S9"), "- LOGGED-IN-THE-ROOT").unwrap();
        assert!(!wt.join(".mezkaa").join("MEZKAA.md").exists());
        let wt_s = wt.to_string_lossy().to_string();
        let mut steps = real_steps(Arc::new(Mutex::new(vec![])));
        steps.roles.munazir = "claude".into();
        steps.debate_rounds = 1;
        const REPLY: &str = "DECISION: A\nBASIS: assumption\nRATIONALE: r";
        let seen: SeenRuns = Arc::new(Mutex::new(vec![]));
        let take = |seen: &SeenRuns| std::mem::take(&mut *seen.lock().unwrap());

        // The review.
        with_read_only_stand_in(recording_runs(seen.clone(), REPLY), || steps.review(&story, "claude")).unwrap();
        let runs = take(&seen);
        assert_eq!(runs.len(), 1, "{runs:?}");
        assert_eq!(runs[0].0, wt_s);
        let full = runs[0].1.last().unwrap();
        assert!(full.contains("BRIEF-IN-THE-ROOT"), "the brief comes from the root: {full}");
        assert!(full.contains("KEPT-IN-THE-ROOT"), "the scope record comes from the root: {full}");
        assert!(full.contains("only_on_branch.txt"), "{full}");
        assert_eq!(runs[0].1, review_run_argv("claude", full, &story.shots).unwrap(), "the read-only argv is unchanged");

        // The Judge's draft, Munazir's critique and the ruling.
        with_read_only_stand_in(recording_runs(seen.clone(), REPLY), || steps.resolve(&story, &pending_stub(), "claude"))
            .unwrap();
        let runs = take(&seen);
        assert_eq!(runs.len(), 3, "{runs:?}");
        assert!(runs.iter().all(|(cwd, _)| cwd == &wt_s), "{runs:?}");
        assert!(runs[0].1.last().unwrap().contains("LOGGED-IN-THE-ROOT"), "the decision log comes from the root");
        for (_, args) in &runs {
            assert_eq!(args, &crate::engine::review_argv("claude", "", args.last().unwrap()).unwrap());
        }

        // The Orchestrator's repair advice.
        let kind = BlockerKind::Permission;
        let b = Blocker { signature: crate::intervention::signature(&kind, "denied"), kind, step: Step::Author, detail: "denied".into(), completed: false };
        let _ = with_read_only_stand_in(recording_runs(seen.clone(), REPLY), || steps.consult(&story, &b, "claude"));
        let runs = take(&seen);
        assert_eq!(runs.len(), 1, "{runs:?}");
        assert_eq!(runs[0].0, wt_s);
        assert!(runs[0].1.last().unwrap().contains("LOGGED-IN-THE-ROOT"), "the decision log comes from the root");
        assert_eq!(runs[0].1, crate::engine::review_argv("claude", "", runs[0].1.last().unwrap()).unwrap());

        // Nothing was written in the worktree.
        let status = std::process::Command::new("git").args(["status", "--porcelain"]).current_dir(&wt).output().unwrap();
        assert!(status.stdout.is_empty(), "{}", String::from_utf8_lossy(&status.stdout));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_panic_does_not_leave_the_read_only_stand_in_set() {
        let seen: SeenRuns = Arc::new(Mutex::new(vec![]));
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_read_only_stand_in(recording_runs(seen.clone(), "x"), || panic!("inside the stand-in"))
        }));
        assert!(r.is_err());
        assert!(read_only_stand_in("claude", &[], "/x").is_none(), "cleared on the panic");
        assert!(seen.lock().unwrap().is_empty());
    }

    #[test]
    fn per_ticket_read_only_runs_take_story_run_dir() {
        let src = include_str!("orchestrator.rs");
        let code = src.split("\nmod tests").next().unwrap();
        let steps = &code[code.find("impl RunSteps for RealSteps {").unwrap()..];
        let steps = &steps[..steps.find("\n}\n").unwrap()];
        for head in ["fn review(", "fn resolve(", "fn consult("] {
            let f = &steps[steps.find(head).unwrap_or_else(|| panic!("{head}"))..];
            let f = &f[..f.find("\n    }\n").unwrap()];
            assert!(f.contains("story_run_dir("), "{head} takes its run folder from story_run_dir");
            // Each read-only run's third argument, its working folder, is that folder.
            let calls: Vec<&str> = f.match_indices("read_only_run(").map(|(at, _)| &f[at + "read_only_run(".len()..]).collect();
            assert!(!calls.is_empty(), "{head}");
            for call in calls {
                let args: Vec<&str> = call.splitn(4, ", ").collect();
                assert_eq!(args.get(2).copied(), Some("&run_dir"), "{head}: {call:.80}");
            }
        }
    }

    #[test]
    fn a_feedback_round_that_changes_nothing_parks_with_the_workers_words() {
        let (root, wt, mut story) = empty_story_branch("fbnochange", "S8");
        story.feedback_round = Some(1);
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        let said = "The arrow already points up;\nthe sort is right as it is.";
        let want = "No change was made. Why: The arrow already points up; the sort is right as it is.";
        assert_eq!(steps.park_if_nothing_changed(&story, RunOutcome::Completed, said), RunOutcome::Park(want.into()));
        // Nothing said: the sentence alone.
        assert_eq!(steps.park_if_nothing_changed(&story, RunOutcome::Completed, " \n "), RunOutcome::Park("No change was made.".into()));
        // One line, cut to 300 characters and marked as cut.
        let long = format!("{}\n{}", "é".repeat(200), "x".repeat(200));
        let RunOutcome::Park(r) = steps.park_if_nothing_changed(&story, RunOutcome::Completed, &long) else { panic!() };
        let words = r.strip_prefix("No change was made. Why: ").unwrap();
        // The PR body's line for the park keeps the head only (`timeline::park_head`).
        assert_eq!(crate::timeline::park_head(&r), "No change was made");
        assert_eq!(words.chars().count(), 301);
        assert!(words.ends_with('…'), "{words}");
        assert!(!r.contains('\n'));
        // The cut falls at a word's end, never inside a word.
        let prose = "It conflicts with a rule of this app. ".repeat(12);
        let RunOutcome::Park(r) = steps.park_if_nothing_changed(&story, RunOutcome::Completed, &prose) else { panic!() };
        let words = r.strip_prefix("No change was made. Why: ").unwrap();
        assert!(words.chars().count() <= 301 && words.ends_with("with a rule of this…"), "{words}");
        // Any other outcome stands: Mezkaa's checks, a question and a refusal decide first.
        let failed = RunOutcome::ChecksFailed(vec!["x".into()]);
        assert_eq!(steps.park_if_nothing_changed(&story, failed.clone(), said), failed);

        // The park goes through `park_story`: the notice's event, the ticket's status and reason.
        let board = Arc::new(Mutex::new(vec![{
            let mut l = story.clone();
            l.phase = Phase::Authoring;
            l.author = Some("claude".into());
            l
        }]));
        let mock: Arc<dyn RunSteps> = Arc::new(MockSteps {
            pass_after: 0,
            calls: std::sync::Mutex::new(vec![]),
            qc_outcome: QcOutcome::Pass,
            resolve_basis: crate::decision::Basis::SpecDerived,
            author_questions_once: std::sync::Mutex::new(false),
            fix_questions_once: std::sync::Mutex::new(false),
            finalize_err: None,
        });
        let outcome = steps.park_if_nothing_changed(&story, RunOutcome::Completed, said);
        let mut events: Vec<JudgeEvent> = Vec::new();
        reap(
            &board,
            Completion::Author { story: "S8".into(), engine: "claude".into(), outcome, stats: RunStats::default(), signals_rate_limit: None },
            &mut HashMap::new(),
            &mut 0usize,
            &mock,
            &mut |e| events.push(e),
            &KeepAlive::default(),
            0,
            &EngineView::default(),
            &caps(2, 3),
        );
        assert_eq!(board.lock().unwrap()[0].phase, Phase::Parked(want.into()));
        assert!(events.iter().any(|e| e.kind == "parked" && e.reason.as_deref() == Some(want)), "{events:?}");
        let parsed = crate::stories::parse_story_file(Path::new(&story.file)).unwrap();
        assert_eq!(parsed.frontmatter.status.as_deref(), Some("needs_human"));
        assert_eq!(parsed.frontmatter.parked_reason.as_deref(), Some(want));

        // A round whose worker did change something goes on to review.
        std::fs::write(wt.join("a.txt"), "x\n").unwrap();
        crate::git::RealGit.commit_all(&wt, "S8").unwrap();
        assert_eq!(steps.park_if_nothing_changed(&story, RunOutcome::Completed, said), RunOutcome::Completed);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn another_ticket_without_changes_ends_as_before() {
        let (root, _wt, story) = empty_story_branch("plainnochange", "S9");
        assert_eq!(story.feedback_round, None);
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        assert_eq!(steps.park_if_nothing_changed(&story, RunOutcome::Completed, "nothing to do"), RunOutcome::Completed);
        // It reaches review, which fails it without asking a reviewer, as before.
        let empty = "no changes to review: the story branch has no commits beyond feature/f".to_string();
        assert_eq!(steps.review(&story, "no-such-engine"), Ok(Verdict::Fail(vec![empty])));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn fit_review_diff_keeps_whole_files_and_names_the_rest() {
        let a = "diff --git a/a.kt b/a.kt\n+aaaa\n";
        let big = format!("diff --git a/big.kt b/big.kt\n+{}\n", "x".repeat(500));
        let c = "diff --git a/c.kt b/c.kt\n+cccc\n";
        let diff = format!("{a}{big}{c}");
        // Fits: returned unchanged, no note.
        assert_eq!(fit_review_diff(&diff, 10_000, None), diff);
        // Too big: the large file is left out whole; a later small file still fits.
        let wt = Path::new("/r/.mezkaa/wt/story-S");
        let out = fit_review_diff(&diff, 200, Some(wt));
        assert!(out.starts_with(a) && out.contains(c), "{out}");
        assert!(!out.contains("xxxx"), "no part of the omitted file is shown");
        assert!(out.contains("NOT SHOWN: 1 more changed file(s)") && out.contains("- big.kt"), "{out}");
        assert!(out.contains("open it under `/r/.mezkaa/wt/story-S`") && out.contains("Read tool"), "{out}");
        assert!(!out[out.find("### NOT SHOWN").unwrap()..].contains("git"), "{out}");
        let none = fit_review_diff(&diff, 200, None);
        assert!(none.contains("not available to you") && !none[none.find("### NOT SHOWN").unwrap()..].contains("git"), "{none}");
    }

    #[test]
    fn review_worktree_is_none_for_a_missing_dir() {
        let t = std::env::temp_dir().join(format!("mz-rw-{}", std::process::id()));
        std::fs::create_dir_all(&t).unwrap();
        assert_eq!(review_worktree(&t, "S1"), None);
        let wt = story_worktree(&t, "S1");
        std::fs::create_dir_all(&wt).unwrap();
        assert_eq!(review_worktree(&t, "S1"), Some(wt));
        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn fix_prompt_mentions_checks_and_review() {
        let s = crate::stories::parse_story_str("---\nid: S\ntitle: T\n---\nbody\n").unwrap();
        assert!(build_fix_prompt(&s, &["x".into()], None).contains("Mezkaa's own build/test checks"));
    }

    fn debate_story() -> crate::stories::ParsedStory {
        crate::stories::parse_story_str("---\nid: S\ntitle: T\n---\nbody\n").unwrap()
    }

    fn debate_pending() -> crate::decision::PendingDecision {
        crate::decision::PendingDecision {
            question: "q".into(), options: vec!["A: x".into(), "B: y".into()],
            recommendation: None, context: "c".into(), scope_finding: None,
        }
    }

    fn draft_of(answer: &str) -> crate::decision::JudgeDecision {
        crate::decision::JudgeDecision {
            answer: answer.into(), basis: crate::decision::Basis::Assumption, rationale: "r".into(), debate: vec![],
        }
    }

    #[test]
    fn the_debate_trail_is_not_read_back_as_a_decision() {
        let dir = std::env::temp_dir().join(format!("mezkaa_debate_log_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("d.md");
        let entry = crate::decision::format_decision_log_entry(
            "q", "A", &crate::decision::Basis::Assumption, true, &["Munazir: nope".to_string()]);
        append_decision_entry(&path, &entry).unwrap();
        let back = read_decision_entries(&path);
        assert_eq!(back.len(), 1, "{back:?}");
        assert!(std::fs::read_to_string(&path).unwrap().contains("\n  Munazir: nope"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn debate_runs_rounds_and_survives_a_munazir_failure() {
        let story = debate_story();
        let pending = debate_pending();
        let orch_calls = Mutex::new(Vec::<String>::new());
        let munazir_calls = Mutex::new(0u32);

        // Two rounds: critique -> ruling, twice; the last ruling stands.
        let munazir = |_: &str| -> Result<String, WorkerOutcome> {
            *munazir_calls.lock().unwrap() += 1;
            Ok(format!("B is safer ({})", munazir_calls.lock().unwrap()))
        };
        let orch = |p: &str| -> Result<String, WorkerOutcome> {
            orch_calls.lock().unwrap().push(p.to_string());
            Ok(format!("DECISION: B: y{}\nBASIS: assumption\nRATIONALE: weighed", orch_calls.lock().unwrap().len()))
        };
        let d = RealSteps::debate(&story, &pending, &[], draft_of("A: x"), 2, &munazir, &orch).unwrap();
        assert_eq!(d.answer, "B: y2", "the last ruling stands");
        assert_eq!(d.debate.len(), 5, "{:?}", d.debate);
        assert!(d.debate[0].starts_with("Orchestrator draft: A: x"));
        assert!(d.debate[1].starts_with("Munazir: B is safer (1)"));
        assert!(d.debate[2].starts_with("Ruling: B: y1"));
        assert!(d.debate[3].starts_with("Munazir:") && d.debate[4].starts_with("Ruling: B: y2"));
        let calls = orch_calls.lock().unwrap();
        assert!(calls[1].contains("B is safer (1)") && calls[1].contains("B is safer (2)"), "round 2 sees both critiques");
        drop(calls);

        // A failed Munazir run ends the debate; the draft stands, no error.
        let down = |_: &str| -> Result<String, WorkerOutcome> { Err(WorkerOutcome::Timeout) };
        let never = |_: &str| -> Result<String, WorkerOutcome> { panic!("no ruling without a critique") };
        let d = RealSteps::debate(&story, &pending, &[], draft_of("A: x"), 3, &down, &never).unwrap();
        assert_eq!(d.answer, "A: x");
        assert_eq!(d.debate, vec![
            "Orchestrator draft: A: x — r".to_string(),
            "Munazir: unavailable (timed out)".to_string(),
        ]);

        // A failed Orchestrator ruling is the outer Err.
        let bad = |_: &str| -> Result<String, WorkerOutcome> { Err(WorkerOutcome::Crashed { detail: "boom".into() }) };
        let ok = |_: &str| -> Result<String, WorkerOutcome> { Ok("critique".into()) };
        assert_eq!(
            RealSteps::debate(&story, &pending, &[], draft_of("A: x"), 1, &ok, &bad).unwrap_err(),
            WorkerOutcome::Crashed { detail: "boom".into() });

        // A malformed ruling keeps the draft.
        let rambling = |_: &str| -> Result<String, WorkerOutcome> { Ok("I think we should keep A. Hope this helps.".into()) };
        let d = RealSteps::debate(&story, &pending, &[], draft_of("A: x"), 1, &ok, &rambling).unwrap();
        assert_eq!(d.answer, "A: x");
        assert_eq!(d.debate.last().unwrap(), "Ruling: unparseable");

        // A CANNOT_DECIDE ruling with options keeps the draft, flagged.
        let cant = |_: &str| -> Result<String, WorkerOutcome> { Ok("DECISION: CANNOT_DECIDE\nBASIS: cannot_decide\nRATIONALE: x".into()) };
        let mut spec = draft_of("A: x");
        spec.basis = crate::decision::Basis::SpecDerived;
        let d = RealSteps::debate(&story, &pending, &[], spec, 1, &ok, &cant).unwrap();
        assert_eq!((d.answer.as_str(), d.basis.clone()), ("A: x", crate::decision::Basis::Assumption));

        // A blocked draft that stands stays blocked, so it parks.
        let mut blocked = draft_of("what the owner must change");
        blocked.basis = crate::decision::Basis::Blocked;
        let d = RealSteps::debate(&story, &pending, &[], blocked, 1, &ok, &cant).unwrap();
        assert_eq!((d.answer.as_str(), d.basis.clone()), ("what the owner must change", crate::decision::Basis::Blocked));
        assert!(matches!(
            crate::decision::resolve_policy(&d, None, false),
            crate::decision::DecisionAction::Park { reason } if reason.starts_with("needs the owner: ")
        ));

        // A hard Stop during the critique is an Err, not "unavailable".
        let stopped = |_: &str| -> Result<String, WorkerOutcome> { Err(WorkerOutcome::Cancelled) };
        assert_eq!(RealSteps::debate(&story, &pending, &[], draft_of("A: x"), 1, &stopped, &ok).unwrap_err(), WorkerOutcome::Cancelled);

        // Zero rounds: the draft is the ruling.
        let d = RealSteps::debate(&story, &pending, &[], draft_of("A: x"), 0, &never, &never).unwrap();
        assert_eq!(d.answer, "A: x");
        assert_eq!(d.debate.len(), 1);

        // Entries are clipped.
        let long = |_: &str| -> Result<String, WorkerOutcome> { Ok("z".repeat(5000)) };
        let rule = |_: &str| -> Result<String, WorkerOutcome> { Ok("DECISION: A: x\nBASIS: assumption\nRATIONALE: r".into()) };
        let d = RealSteps::debate(&story, &pending, &[], draft_of("A: x"), 1, &long, &rule).unwrap();
        assert!(d.debate.iter().all(|e| e.chars().count() <= crate::decision::DEBATE_ENTRY_CHARS + 1), "clipped");
    }

    /// A `RealSteps` with no group components and QC off, forwarding every agent
    /// event's `"<run_id>|<kind>|<message or error>"` into `log`.
    fn real_steps(log: Arc<Mutex<Vec<String>>>) -> RealSteps {
        RealSteps {
            registry: crate::runtime::RunRegistry::new(),
            usage: Arc::new(Mutex::new(crate::engine::RunUsage::default())),
            emit_agent: Arc::new(move |ev: crate::runtime::AgentEvent| {
                log.lock().unwrap().push(format!(
                    "{}|{}|{}",
                    ev.run_id,
                    ev.kind,
                    ev.message.or(ev.error).unwrap_or_default()
                ));
            }),
            component_paths: vec![],
            qc_enabled: false,
            base_refs: HashMap::new(),
            git_lock: Arc::new(Mutex::new(())),
            cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            keepalive: KeepAlive::default(),
            emit_judge: Arc::new(|_| {}),
            run_usd: Mutex::new(HashMap::new()),
            run_health: Mutex::new(HashMap::new()),
            side_reports: Mutex::new(HashMap::new()),
            design_access: HashMap::new(),
            claude_mcp_servers: None,
            design_servers: Default::default(),
            env_pass: Vec::new(),
            sandbox: Default::default(),
            baselines: Default::default(),
            red_base: Default::default(),
            base_names: HashMap::new(),
            roles: Roles::default(),
            debate_rounds: 1,
            subagents: vec![],
            plan_calls: PlanCalls::new(crate::runtime::RunRegistry::new(), "plan".into(), Default::default()),
        }
    }

    #[test]
    fn author_resume_note_skips_a_continuation_and_announces_once() {
        let root = tmp_repo("resumenote");
        let git = |args: &[&str]| {
            let o = std::process::Command::new("git").args(args).current_dir(&root).output().unwrap();
            assert!(o.status.success(), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
        };
        git(&["checkout", "-q", "-b", "agent/S1"]);
        std::fs::write(root.join("b.txt"), "b").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "WIP(run-1) unfinished: S1"]);
        let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(vec![]));
        let mut steps = real_steps(Arc::new(Mutex::new(vec![])));
        let ev = events.clone();
        steps.emit_judge = Arc::new(move |e| ev.lock().unwrap().push(format!("{e:?}")));
        let mut story = sl("S1", Phase::Ready, 0);
        story.components = vec![root.to_string_lossy().to_string()];
        let comps = vec![(root.to_string_lossy().to_string(), String::new())];
        story.continuation = Some("keep going".into());
        assert_eq!(steps.author_resume_note(&story, &comps), "");
        assert!(events.lock().unwrap().is_empty());
        story.continuation = None;
        let note = steps.author_resume_note(&story, &comps);
        assert!(!note.is_empty());
        let evs = events.lock().unwrap();
        assert_eq!(evs.len(), 1, "{evs:?}");
        assert!(evs[0].contains("resuming earlier work from "), "{evs:?}");
        drop(evs);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn feature_story(root: &Path, id: &str, feature: &str, stacked_on: &[&str]) -> StoryLoop {
        let mut s = sl(id, Phase::Ready, 0);
        s.components = vec![root.to_string_lossy().to_string()];
        s.feature = feature.into();
        s.stacked_on = stacked_on.iter().map(|d| d.to_string()).collect();
        s
    }

    #[test]
    fn a_pr_event_says_when_the_pr_was_only_updated() {
        let opened = JudgeEvent::pr_opened("Maps", "app", "https://x/pr/2", false);
        assert_eq!((opened.kind.as_str(), opened.verdict.as_deref(), opened.reason.as_deref(), opened.url.as_deref()),
            ("pr_opened", None, Some("app"), Some("https://x/pr/2")));
        assert_eq!(JudgeEvent::pr_opened("Maps", "app", "https://x/pr/2", true).verdict.as_deref(), Some("updated"));
    }

    #[test]
    fn an_unchanged_pr_event_says_so_and_a_feature_with_nothing_to_deliver_is_a_quiet_skip() {
        let plain = serde_json::to_value(JudgeEvent::pr_opened("Maps", "app", "u", true)).unwrap();
        assert!(plain.get("unchanged").is_none(), "left out unless set");
        let quiet = JudgeEvent::pr_opened("Maps", "app", "u", true).unchanged();
        assert_eq!((quiet.unchanged, quiet.verdict.as_deref()), (Some(true), Some("updated")));
        assert_eq!(serde_json::to_value(&quiet).unwrap()["unchanged"], true);
        let v = serde_json::to_value(JudgeEvent::nothing_to_deliver("Maps", "no stories finished; nothing to deliver")).unwrap();
        assert_eq!(v, serde_json::json!({"kind": "pr_skipped", "feature": "Maps", "reason": "no stories finished; nothing to deliver"}));
    }

    #[test]
    fn an_edit_prompt_ends_with_the_swift_note_only_for_a_swift_component() {
        let base = std::env::temp_dir().join(format!("mezkaa_orch_swiftnote_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (plain, swift) = (base.join("plain"), base.join("swift"));
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::create_dir_all(swift.join("Packages/Core")).unwrap();
        std::fs::write(swift.join("Packages/Core/Package.swift"), "").unwrap();
        let steps = real_steps(Arc::new(Mutex::new(Vec::new())));
        let note = crate::toolchain::SWIFT_SANDBOX_NOTE;

        let mut s = feature_story(&plain, "S1", "f", &[]);
        let without = steps.edit_prompt(&s, "PROMPT".into(), &[plain.as_path()]);
        assert!(!without.contains("--disable-sandbox"), "{without}");
        // The same prompt, plus the note at the very end, when a root is Swift,
        // whichever position that root has.
        let with = steps.edit_prompt(&s, "PROMPT".into(), &[plain.as_path(), swift.as_path()]);
        assert_eq!(with, format!("{without}{note}"));

        // A restart's continuation stays directly after the prompt; the note is last, once.
        s.continuation = Some("\n\nCONTINUE".into());
        let restarted = steps.edit_prompt(&s, "PROMPT".into(), &[swift.as_path()]);
        assert!(restarted.starts_with("PROMPT\n\nCONTINUE"), "{restarted}");
        assert!(restarted.ends_with(note));
        assert_eq!(restarted.matches("## Swift in this sandbox").count(), 1);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn agy_worker_prompt_gets_the_no_network_note() {
        let base = std::env::temp_dir().join(format!("mezkaa_orch_agynote_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let steps = real_steps(Arc::new(Mutex::new(Vec::new())));
        let plain = steps.edit_prompt(&feature_story(&base, "S3", "f", &[]), "PROMPT".into(), &[base.as_path()]);
        for e in ["claude", "codex"] {
            let mut s = feature_story(&base, "S3", "f", &[]);
            s.author = Some(e.to_string());
            assert_eq!(steps.edit_prompt(&s, "PROMPT".into(), &[base.as_path()]), plain, "{e}");
        }
        let mut s = feature_story(&base, "S3", "f", &[]);
        s.author = Some("agy".into());
        let p = steps.edit_prompt(&s, "PROMPT".into(), &[base.as_path()]);
        assert_eq!(p, format!("{plain}{}", crate::toolchain::AGY_SANDBOX_NOTE));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn an_edit_prompt_quotes_the_storys_decision_log_after_the_continuation() {
        let base = std::env::temp_dir().join(format!("mezkaa_orch_editlog_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("comp");
        std::fs::create_dir_all(&root).unwrap();
        let steps = real_steps(Arc::new(Mutex::new(Vec::new())));
        let mut story = feature_story(&root, "STORY-7", "f", &[]);
        let before = steps.edit_prompt(&story, "PROMPT".into(), &[root.as_path()]);
        assert!(!before.contains("Decisions already made"), "no log, no section: {before}");
        append_decision_entry(&decisions_path(&root, "STORY-7"), "Q: x? → y (assumption ⚠️ NEEDS REVIEW)").unwrap();
        story.continuation = Some("\n\nCONTINUE".into());
        let p = steps.edit_prompt(&story, "PROMPT".into(), &[root.as_path()]);
        let section = crate::decision::rulings_section(
            &["Q: x? → y (assumption ⚠️ NEEDS REVIEW)".to_string()], crate::decision::RulingsFor::Worker);
        assert!(p.starts_with(&format!("PROMPT\n\nCONTINUE{section}")), "{p}");
        assert_eq!(p.replace(&section, "").replace("\n\nCONTINUE", ""), before, "nothing else changed");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn an_edit_run_denies_every_group_components_state_but_writes_only_its_own_worktree() {
        let base = std::env::temp_dir().join(format!("mezkaa_orch_denyroots_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (first, second) = (base.join("first"), base.join("second"));
        for r in [&first, &second] {
            std::fs::create_dir_all(r.join(".mezkaa/incidents")).unwrap();
        }
        let mut steps = real_steps(Arc::new(Mutex::new(Vec::new())));
        steps.component_paths = vec![first.to_string_lossy().into(), second.to_string_lossy().into()];
        // A story of the second component: incidents, runs, the timeline and
        // config.toml live in the FIRST component's root.
        let wt = story_worktree(&second, "S1");
        let grants = vec![PathBuf::from("/Users/t/.konan")];
        let p = steps.edit_policy("", &wt, &[second.clone()], &grants);
        let f = first.to_string_lossy();
        for want in [format!("Edit(/{f}/.mezkaa/incidents)"), format!("Edit(/{f}/.mezkaa/config.toml)"), format!("Edit(/{f}/.git/**)")] {
            assert!(p.root_denies.contains(&want), "{want} missing from {:?}", p.root_denies);
        }
        // Only the deny coverage widens: the write roots are the story's own.
        let own = crate::sandbox::WorkerPolicy::for_run(&wt, &[second.clone()], &steps.sandbox).with_grants(&grants);
        assert_eq!((&p.worktree, &p.writable, &p.allowed_hosts), (&own.worktree, &own.writable, &own.allowed_hosts));
        assert!(!p.root_denies.iter().any(|d| d.contains("wt/story-S1")), "never its own worktree: {:?}", p.root_denies);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_merge_repair_merges_the_feature_into_the_story_worktree_before_the_fix_run() {
        use crate::git::GitOps;
        let root = tmp_repo("mergerepair");
        let fwt = crate::features::feature_worktree(&root, "f");
        crate::git::ensure_feature_branch(&root, "feature/f", "HEAD", &fwt).unwrap();
        std::fs::write(fwt.join("a.txt"), "base\n").unwrap();
        crate::git::RealGit.commit_all(&fwt, "base").unwrap();
        let wt = story_worktree(&root, "S1");
        crate::git::create_worktree_from(&root, &wt, "agent/S1", "feature/f").unwrap();
        std::fs::write(wt.join("a.txt"), "story\n").unwrap();
        crate::git::RealGit.commit_all(&wt, "story").unwrap();
        std::fs::write(fwt.join("a.txt"), "feature\n").unwrap();
        crate::git::RealGit.commit_all(&fwt, "another story landed").unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        let steps = real_steps(log.clone());
        let mut s = feature_story(&root, "S1", "f", &[]);
        // Not a merge repair: the worktree is untouched.
        steps.merge_for_repair(&s, &wt, "run-1").unwrap();
        assert!(!crate::git::merge_in_progress(&wt));
        s.merge_feature = true;
        steps.merge_for_repair(&s, &wt, "run-1").unwrap();
        assert!(crate::git::merge_in_progress(&wt), "Mezkaa started the merge (workers can't write .git)");
        assert!(std::fs::read_to_string(wt.join("a.txt")).unwrap().contains("<<<<<<<"));
        assert!(log.lock().unwrap().iter().any(|l| l.starts_with("run-1|log|") && l.contains("a.txt")), "{:?}", log.lock().unwrap());
        // A restarted fix run keeps the merge in progress.
        steps.merge_for_repair(&s, &wt, "run-2").unwrap();
        assert!(crate::git::merge_in_progress(&wt));
        // The worker resolves; Mezkaa's commit concludes the merge and the
        // story now lands in its feature cleanly.
        std::fs::write(wt.join("a.txt"), "both\n").unwrap();
        crate::git::RealGit.commit_all(&wt, "WIP(run-2): S1").unwrap();
        assert!(crate::git::merge_conflicts(&root, "feature/f", "agent/S1").unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn prepare_feature_cuts_a_stacked_feature_from_its_dependency_and_merges_later_progress() {
        let root = tmp_repo("stack");
        let root_s = root.to_string_lossy().to_string();
        let base_wt = crate::features::feature_worktree(&root, "base");
        crate::git::ensure_feature_branch(&root, "feature/base", "HEAD", &base_wt).unwrap();
        std::fs::write(base_wt.join("base.txt"), "dep\n").unwrap();
        crate::git::RealGit.commit_all(&base_wt, "base story").unwrap();

        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        let story = feature_story(&root, "S", "top", &["base"]);
        assert_eq!(steps.prepare_feature(&story, &root_s).unwrap().branch, "feature/top");
        let top_wt = crate::features::feature_worktree(&root, "top");
        assert!(top_wt.join("base.txt").exists(), "a stacked feature starts at its dependency's tip");

        std::fs::write(base_wt.join("more.txt"), "later\n").unwrap();
        crate::git::RealGit.commit_all(&base_wt, "another base story").unwrap();
        steps.prepare_feature(&story, &root_s).unwrap();
        assert!(top_wt.join("more.txt").exists(), "the dependency's later progress is merged in");
    }

    /// `feature/base` and `feature/top` both add `c.txt` with different text;
    /// `feature/base`'s commit also adds `dep.txt`, which conflicts with nothing.
    fn stacking_conflict_setup(tag: &str) -> (PathBuf, String, PathBuf, StoryLoop) {
        let root = tmp_repo(tag);
        let root_s = root.to_string_lossy().to_string();
        let base_wt = crate::features::feature_worktree(&root, "base");
        crate::git::ensure_feature_branch(&root, "feature/base", "HEAD", &base_wt).unwrap();
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        let story = feature_story(&root, "S", "top", &["base"]);
        steps.prepare_feature(&story, &root_s).unwrap();
        let top_wt = crate::features::feature_worktree(&root, "top");
        std::fs::write(base_wt.join("c.txt"), "base says\n").unwrap();
        std::fs::write(base_wt.join("dep.txt"), "the dependency's own work\n").unwrap();
        crate::git::RealGit.commit_all(&base_wt, "base edit").unwrap();
        std::fs::write(top_wt.join("c.txt"), "top says\n").unwrap();
        crate::git::RealGit.commit_all(&top_wt, "top edit").unwrap();
        (root, root_s, top_wt, story)
    }

    #[test]
    fn a_stacking_conflict_leaves_the_feature_alone_and_reaches_the_story_worktree() {
        let (root, root_s, top_wt, story) = stacking_conflict_setup("stackconflict");
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        let before = rev(&root, "feature/top");
        let p = steps.prepare_feature(&story, &root_s).unwrap();
        assert_eq!(p.branch, "feature/top");
        assert_eq!(p.pending, vec!["feature/base".to_string()]);
        assert_eq!(rev(&root, "feature/top"), before, "the feature branch is unchanged");
        assert!(!crate::git::merge_in_progress(&top_wt), "no merge left in the feature worktree");
        let wt = story_worktree(&root, "S");
        prepare_story_worktree(&root, &wt, "agent/S", "feature/top", &crate::config::Checks::default(), &[], &NO_CANCEL, "S").unwrap();
        let c = steps.merge_stacked(&story, &wt, &p.pending, "run-1").unwrap();
        assert_eq!(c, vec![("feature/base".to_string(), vec!["c.txt".to_string()])]);
        assert!(crate::git::merge_in_progress(&wt));
        std::fs::write(wt.join("c.txt"), "both\n").unwrap();
        crate::git::RealGit.commit_all(&wt, "WIP(run-1): S").unwrap();
        assert!(crate::git::is_ancestor(&root, "feature/base", "agent/S"), "the story branch now carries the dependency");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_restarted_run_reports_the_stacking_merge_still_in_progress() {
        let (root, root_s, _top_wt, story) = stacking_conflict_setup("stackrestart");
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        let p = steps.prepare_feature(&story, &root_s).unwrap();
        let wt = story_worktree(&root, "S");
        prepare_story_worktree(&root, &wt, "agent/S", "feature/top", &crate::config::Checks::default(), &[], &NO_CANCEL, "S").unwrap();
        let want = vec![("feature/base".to_string(), vec!["c.txt".to_string()])];
        assert_eq!(steps.merge_stacked(&story, &wt, &p.pending, "run-1").unwrap(), want);
        assert_eq!(steps.merge_stacked(&story, &wt, &p.pending, "run-2").unwrap(), want);
        assert!(crate::git::merge_in_progress(&wt));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A stacking-conflict story with its story worktree cut from `feature/top`
    /// and `merge_feature` set: the root, the feature worktree, the story
    /// worktree, the story, the pending branches, the steps and their log.
    #[allow(clippy::type_complexity)]
    fn repair_with_stacking_setup(tag: &str) -> (PathBuf, PathBuf, PathBuf, StoryLoop, Vec<String>, RealSteps, Arc<Mutex<Vec<String>>>) {
        let (root, root_s, top_wt, mut story) = stacking_conflict_setup(tag);
        let log = Arc::new(Mutex::new(Vec::new()));
        let steps = real_steps(log.clone());
        story.merge_feature = true;
        let p = steps.prepare_feature(&story, &root_s).unwrap();
        let wt = story_worktree(&root, "S");
        prepare_story_worktree(&root, &wt, "agent/S", &p.branch, &crate::config::Checks::default(), &[], &NO_CANCEL, "S").unwrap();
        (root, top_wt, wt, story, p.pending, steps, log)
    }

    #[test]
    fn a_merge_repair_goes_first_and_a_stacking_merge_waits_for_it() {
        let (root, top_wt, wt, story, pending, steps, log) = repair_with_stacking_setup("stackdefer");
        // The story and its feature both changed r.txt: the repair conflicts.
        write_commit(&wt, "r.txt", "story says\n", "S");
        write_commit(&top_wt, "r.txt", "feature says\n", "another story");
        let c = steps.merge_for_run(&story, &wt, &pending, "run-1").unwrap();
        assert!(c.is_empty(), "no stacking conflict reaches the prompt: {c:?}");
        assert!(crate::git::merge_in_progress(&wt));
        assert_eq!(rev(&wt, "MERGE_HEAD"), rev(&root, "feature/top"), "the repair's merge is the one in progress");
        let lines = log.lock().unwrap().clone();
        assert!(lines.iter().any(|l| l.contains("merging feature/top left conflicts for this run to resolve: r.txt")), "{lines:?}");
        assert!(lines.iter().any(|l| l.contains("stacking merge waits: a merge repair is in progress")), "{lines:?}");
        assert!(!lines.iter().any(|l| l.contains("feature/base")), "merge_stacked did not run: {lines:?}");
        assert!(!lines.iter().any(|l| l.contains("merge repair waits")), "{lines:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn after_a_clean_merge_repair_the_stacking_merge_runs() {
        let (root, top_wt, wt, story, pending, steps, log) = repair_with_stacking_setup("stackafter");
        write_commit(&top_wt, "r2.txt", "another story\n", "another story");
        let c = steps.merge_for_run(&story, &wt, &pending, "run-1").unwrap();
        assert_eq!(c, vec![("feature/base".to_string(), vec!["c.txt".to_string()])]);
        assert_eq!(rev(&wt, "MERGE_HEAD"), rev(&root, "feature/base"), "the stacking merge is the one in progress");
        assert!(crate::git::is_ancestor(&root, "feature/top", "agent/S"), "the repair's merge is committed");
        let lines = log.lock().unwrap().clone();
        let at = |s: &str| lines.iter().position(|l| l.contains(s)).unwrap_or_else(|| panic!("{s}: {lines:?}"));
        assert!(at("merged feature/top into the story branch cleanly") < at("merging feature/base left conflicts"), "{lines:?}");
        assert!(!lines.iter().any(|l| l.contains("waits")), "{lines:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_stacking_conflict_without_a_repair_logs_no_waits_line() {
        let (root, root_s, _top_wt, story) = stacking_conflict_setup("stacknowait");
        let log = Arc::new(Mutex::new(Vec::new()));
        let steps = real_steps(log.clone());
        let p = steps.prepare_feature(&story, &root_s).unwrap();
        let wt = story_worktree(&root, "S");
        prepare_story_worktree(&root, &wt, "agent/S", &p.branch, &crate::config::Checks::default(), &[], &NO_CANCEL, "S").unwrap();
        assert_eq!(steps.merge_for_run(&story, &wt, &p.pending, "run-1").unwrap().len(), 1);
        let lines = log.lock().unwrap().clone();
        assert!(!lines.iter().any(|l| l.contains("waits")), "{lines:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn merge_stacked_commits_a_clean_merge_and_reports_no_conflict() {
        let root = tmp_repo("stackclean");
        let root_s = root.to_string_lossy().to_string();
        let base_wt = crate::features::feature_worktree(&root, "base");
        crate::git::ensure_feature_branch(&root, "feature/base", "HEAD", &base_wt).unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        let steps = real_steps(log.clone());
        let story = feature_story(&root, "S", "top", &["base"]);
        steps.prepare_feature(&story, &root_s).unwrap();
        let wt = story_worktree(&root, "S");
        prepare_story_worktree(&root, &wt, "agent/S", "feature/top", &crate::config::Checks::default(), &[], &NO_CANCEL, "S").unwrap();
        write_commit(&base_wt, "dep.txt", "dep\n", "base work");
        let c = steps.merge_stacked(&story, &wt, &["feature/base".to_string()], "run-1").unwrap();
        assert!(c.is_empty(), "{c:?}");
        assert!(!crate::git::merge_in_progress(&wt));
        assert!(crate::git::is_ancestor(&root, "feature/base", "agent/S"), "the dependency is merged and committed");
        assert!(wt.join("dep.txt").exists());
        let lines = log.lock().unwrap().clone();
        assert!(lines.iter().any(|l| l == "run-1|log|merged feature/base into the story branch cleanly"), "{lines:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_single_component_run_prompt_carries_the_stacking_note() {
        let (root, root_s, _top_wt, story) = stacking_conflict_setup("stackprompt");
        std::fs::create_dir_all(root.join(".mezkaa")).unwrap();
        std::fs::write(root.join(".mezkaa/config.toml"), "name = \"x\"\n").unwrap();
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        let wt = story_worktree(&root, "S");
        let p = steps.prepare_single(&story, &root_s, &wt, "agent/S", "run-1", "PROMPT".into()).unwrap();
        let note = stacking_note(&[("feature/base".to_string(), vec!["c.txt".to_string()])]);
        assert!(!note.is_empty());
        assert_eq!(p, format!("PROMPT{note}"));
        assert!(crate::git::merge_in_progress(&wt));
        // With nothing pending, the prompt is left as it is.
        std::fs::write(wt.join("c.txt"), "both\n").unwrap();
        crate::git::RealGit.commit_all(&wt, "WIP(run-1): S").unwrap();
        assert_eq!(steps.prepare_single(&story, &root_s, &wt, "agent/S", "run-2", "PROMPT".into()).unwrap(), "PROMPT");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The stacking-conflict story, its conflict resolved in the story worktree
    /// and committed together with the ticket's own `own.txt`.
    fn resolved_stacking_setup(tag: &str) -> (PathBuf, String, PathBuf, StoryLoop) {
        let (root, root_s, _top_wt, story) = stacking_conflict_setup(tag);
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        let p = steps.prepare_feature(&story, &root_s).unwrap();
        let wt = story_worktree(&root, "S");
        prepare_story_worktree(&root, &wt, "agent/S", "feature/top", &crate::config::Checks::default(), &[], &NO_CANCEL, "S").unwrap();
        assert_eq!(steps.merge_stacked(&story, &wt, &p.pending, "run-1").unwrap().len(), 1);
        std::fs::write(wt.join("c.txt"), "both\n").unwrap();
        std::fs::write(wt.join("own.txt"), "this ticket\n").unwrap();
        crate::git::RealGit.commit_all(&wt, "WIP(run-1): S").unwrap();
        (root, root_s, wt, story)
    }

    #[test]
    fn review_diff_leaves_out_a_stacked_dependency_after_its_conflict_is_resolved() {
        let (root, root_s, _wt, story) = resolved_stacking_setup("stackreview");
        let comps = vec![(root_s.clone(), String::new())];
        let (d, merged) = review_diff(&comps, "feature/top", "agent/S", "S", &story.stacked_on).unwrap();
        assert!(d.contains("own.txt"), "the ticket's own work: {d}");
        assert!(d.contains("c.txt") && d.contains("+both"), "the conflict's resolution: {d}");
        assert!(!d.contains("dep.txt"), "none of the dependency's other files: {d}");
        assert_eq!(merged, vec!["feature/base".to_string()]);
        // No stacked dependency named: today's diff, the dependency included.
        let (old, none) = review_diff(&comps, "feature/top", "agent/S", "S", &[]).unwrap();
        assert!(old.contains("dep.txt") && none.is_empty(), "{old}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn review_diff_leaves_out_every_stacked_dependency() {
        let root = tmp_repo("stacktwo");
        let root_s = root.to_string_lossy().to_string();
        for f in ["base", "base2"] {
            crate::git::ensure_feature_branch(&root, &format!("feature/{f}"), "HEAD", &crate::features::feature_worktree(&root, f)).unwrap();
        }
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        let story = feature_story(&root, "S", "top", &["base", "base2"]);
        steps.prepare_feature(&story, &root_s).unwrap();
        let wt = story_worktree(&root, "S");
        crate::git::create_worktree_from(&root, &wt, "agent/S", "feature/top").unwrap();
        write_commit(&crate::features::feature_worktree(&root, "base"), "dep1.txt", "one\n", "base work");
        write_commit(&crate::features::feature_worktree(&root, "base2"), "dep2.txt", "two\n", "base2 work");
        for b in ["feature/base", "feature/base2"] {
            assert_eq!(crate::git::start_merge(&wt, b, "merge").unwrap(), crate::git::MergeOutcome::Merged);
        }
        write_commit(&wt, "own.txt", "mine\n", "S");
        let comps = vec![(root_s.clone(), String::new())];
        let (d, merged) = review_diff(&comps, "feature/top", "agent/S", "S", &story.stacked_on).unwrap();
        assert!(d.contains("own.txt") && !d.contains("dep1.txt") && !d.contains("dep2.txt"), "{d}");
        assert_eq!(merged, vec!["feature/base".to_string(), "feature/base2".to_string()]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn story_changes_leave_out_a_stacked_dependency() {
        let (root, _root_s, wt, story) = resolved_stacking_setup("stackchanged");
        let start = rev(&root, "feature/top");
        assert_eq!(story_changes(&wt, &start, &story.stacked_on).unwrap(), vec!["c.txt".to_string(), "own.txt".to_string()]);
        assert_eq!(story_changes(&wt, &start, &[]).unwrap(), vec!["c.txt".to_string(), "dep.txt".to_string(), "own.txt".to_string()]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_feedback_round_whose_only_change_is_a_clean_dependency_merge_parks() {
        let (root, wt, mut story) = empty_story_branch("fbstackonly", "S10");
        let dep_wt = crate::features::feature_worktree(&root, "dep");
        crate::git::ensure_feature_branch(&root, "feature/dep", "HEAD", &dep_wt).unwrap();
        write_commit(&dep_wt, "dep.txt", "dep\n", "dep work");
        assert_eq!(crate::git::start_merge(&wt, "feature/dep", "merge").unwrap(), crate::git::MergeOutcome::Merged);
        story.stacked_on = vec!["dep".into()];
        story.feedback_round = Some(1);
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        assert_eq!(
            steps.park_if_nothing_changed(&story, RunOutcome::Completed, "nothing to do"),
            RunOutcome::Park("No change was made. Why: nothing to do".into())
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_review_prompt_says_when_a_dependency_was_merged() {
        let s = noted_story(None);
        let with = build_review_prompt(&s, "d", false, true, &[], &[], &["feature/base".to_string()]);
        let note = stacked_review_note(&["feature/base".to_string()]);
        assert!(note.contains("`feature/base`") && note.contains("already-reviewed work of another feature"), "{note}");
        assert_block_between(&with, note.trim_end(), "Users sign in", "## Diff");
        assert_eq!(stacked_review_note(&[]), "");
        assert!(!build_review_prompt(&s, "d", false, true, &[], &[], &[]).contains("already-reviewed"));
    }

    #[test]
    fn stacking_note_names_the_branch_and_files() {
        assert_eq!(stacking_note(&[]), "");
        let n = stacking_note(&[("feature/base".into(), vec!["a.swift".into(), "b.swift".into()])]);
        assert!(n.contains("Mezkaa has merged `feature/base` into this branch, and it conflicts in a.swift, b.swift."));
        assert!(n.contains("do not run git yourself, Mezkaa commits the merge."));
    }

    #[test]
    fn prepare_feature_uses_the_base_ref_and_leaves_legacy_stories_on_head() {
        let root = tmp_repo("baseref");
        let root_s = root.to_string_lossy().to_string();
        let main_wt = root.join(".mezkaa").join("wt").join("mainline");
        crate::git::ensure_feature_branch(&root, "mainline", "HEAD", &main_wt).unwrap();
        std::fs::write(main_wt.join("upstream.txt"), "fetched\n").unwrap();
        crate::git::RealGit.commit_all(&main_wt, "upstream").unwrap();

        let mut steps = real_steps(Arc::new(Mutex::new(vec![])));
        // Without a pre-flight base ref a new feature is refused, not cut from HEAD.
        assert_eq!(steps.prepare_feature(&feature_story(&root, "S", "solo", &[]), &root_s).unwrap_err(),
            format!("no base ref for {root_s}; run pre-flight"));
        // So is a stacked one whose dependency's branch isn't here yet.
        assert!(steps.prepare_feature(&feature_story(&root, "S", "solo", &["nowhere"]), &root_s).is_err());
        // Pre-flight stores the fully qualified remote-tracking ref, so a local
        // branch named `origin/main` (here at the seed commit) can't shadow it.
        let git = |args: &[&str]| crate::git::run_git(&root, &args.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap();
        git(&["update-ref", "refs/remotes/origin/main", "mainline"]);
        git(&["branch", "origin/main", "HEAD"]);
        steps.base_refs.insert(root_s.clone(), "refs/remotes/origin/main".into());
        steps.prepare_feature(&feature_story(&root, "S", "solo", &[]), &root_s).unwrap();
        let solo_wt = crate::features::feature_worktree(&root, "solo");
        assert!(solo_wt.join("upstream.txt").exists(), "an unstacked feature starts at the base ref");

        assert_eq!(steps.prepare_feature(&feature_story(&root, "L", "", &[]), &root_s).unwrap().branch, "HEAD");
        let feature_refs = crate::git::run_git(
            &root,
            &["for-each-ref".into(), "--format=%(refname)".into(), "refs/heads/feature".into()],
        )
        .unwrap();
        assert_eq!(feature_refs, "refs/heads/feature/solo", "no feature branch for a legacy story");
    }

    #[test]
    fn story_checks_stream_through_the_run_and_turn_failures_into_issues() {
        let root = tmp_repo("runchecks");
        let mut cfg = crate::config::ProjectConfig { name: "x".into(), ..Default::default() };
        // Fails only once the story added story.txt: a failure the base doesn't have.
        cfg.checks.commands = vec!["true".into(), "test ! -f story.txt || { echo nope; exit 3; }".into()];
        crate::config::save(&root, &cfg).unwrap();
        let story = feature_story(&root, "S5", "", &[]);
        let wt = story_worktree(&root, "S5");
        crate::git::RealGit.create_worktree(&root, &wt, "agent/S5").unwrap();
        write_commit(&wt, "story.txt", "story work\n", "S5");

        let log = Arc::new(Mutex::new(vec![]));
        let steps = real_steps(log.clone());
        match steps.run_story_checks(&story, "run-9") {
            RunOutcome::ChecksFailed(issues) => {
                assert_eq!(issues.len(), 1, "{issues:?}");
                assert!(issues[0].contains("exit 3") && issues[0].contains("nope"), "{issues:?}");
            }
            other => panic!("expected ChecksFailed, got {other:?}"),
        }
        let lines = log.lock().unwrap().clone();
        assert!(lines.contains(&"run-9|log|$ true".to_string()), "{lines:?}");
        assert!(lines.contains(&"run-9|log|✗ exit 3".to_string()), "{lines:?}");

        // A hard Stop ends the run Errored, never ChecksFailed (which would start a fix run).
        steps.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(steps.run_story_checks(&story, "run-11"), RunOutcome::Errored("checks were cancelled".into()));
        steps.cancel.store(false, std::sync::atomic::Ordering::SeqCst);

        cfg.checks.commands = vec![];
        crate::config::save(&root, &cfg).unwrap();
        assert_eq!(steps.run_story_checks(&story, "run-10"), RunOutcome::Completed,
            "no configured checks leave the run completed");
    }

    // ---- conflict-marker guard (Task 17 extra) ---------------------------

    /// A story `S1` of feature `f` whose merge repair left conflicts in
    /// `a.txt`: the feature and the story both changed it. Returns the root,
    /// the story worktree and the story (a merge repair).
    fn conflicted_repair(tag: &str) -> (PathBuf, PathBuf, StoryLoop) {
        let root = tmp_repo(tag);
        crate::config::save(&root, &crate::config::ProjectConfig { name: "x".into(), ..Default::default() }).unwrap();
        let fwt = crate::features::feature_worktree(&root, "f");
        crate::git::ensure_feature_branch(&root, "feature/f", "HEAD", &fwt).unwrap();
        write_commit(&fwt, "a.txt", "base\n", "base");
        let wt = story_worktree(&root, "S1");
        crate::git::create_worktree_from(&root, &wt, "agent/S1", "feature/f").unwrap();
        write_commit(&wt, "a.txt", "story\n", "story");
        write_commit(&fwt, "a.txt", "feature\n", "another story landed");
        let mut s = feature_story(&root, "S1", "f", &[]);
        s.merge_feature = true;
        real_steps(Arc::new(Mutex::new(vec![]))).merge_for_repair(&s, &wt, "run-1").unwrap();
        assert!(std::fs::read_to_string(wt.join("a.txt")).unwrap().contains("<<<<<<<"));
        (root, wt, s)
    }

    #[test]
    fn committed_conflict_markers_send_the_story_back_to_a_fix_round() {
        let (root, wt, s) = conflicted_repair("markers");
        // The fix run died partway: its WIP commit concluded the merge with the
        // markers still in a.txt, and in a doc it was editing.
        std::fs::create_dir_all(wt.join("docs")).unwrap();
        std::fs::write(wt.join("docs/guide.md"), "# Guide\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> feature/f\n").unwrap();
        crate::git::RealGit.commit_all(&wt, "WIP(run-2): S1").unwrap();
        assert!(!crate::git::merge_in_progress(&wt));
        assert!(crate::git::merge_conflicts(&root, "feature/f", "agent/S1").unwrap().is_empty(),
            "the next finalize would merge cleanly: only Mezkaa's guard stops the markers");
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        // No check command is configured: the guard does not depend on one.
        assert_eq!(
            steps.run_story_checks(&s, "run-3"),
            RunOutcome::ChecksFailed(vec!["unresolved merge conflict markers in a.txt, docs/guide.md".into()])
        );
        // That is a normal fix round, under the fix cap.
        assert_eq!(
            settle_run(&steps.run_story_checks(&s, "run-3")),
            Phase::Reviewed(Verdict::Fail(vec!["unresolved merge conflict markers in a.txt, docs/guide.md".into()]))
        );
        // Uncommitted markers count too: what the next commit would land.
        std::fs::write(wt.join("docs/guide.md"), "# Guide\nboth\n").unwrap();
        assert_eq!(
            steps.run_story_checks(&s, "run-4"),
            RunOutcome::ChecksFailed(vec!["unresolved merge conflict markers in a.txt".into()])
        );
        // Resolved, the story's checks complete.
        write_commit(&wt, "a.txt", "both\n", "resolve");
        assert_eq!(steps.run_story_checks(&s, "run-5"), RunOutcome::Completed);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_markdown_separator_line_is_not_a_conflict_marker() {
        let (root, wt, s) = conflicted_repair("nomarkers");
        // The repair resolved a.txt; the story also adds a doc whose setext
        // heading underline is a literal `=======` line with no markers around it.
        std::fs::write(wt.join("a.txt"), "both\n").unwrap();
        std::fs::write(wt.join("README.md"), "Title\n=======\n\nSome text.\n\n=======\n").unwrap();
        crate::git::RealGit.commit_all(&wt, "merge feature/f into S1").unwrap();
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        assert_eq!(steps.run_story_checks(&s, "run-2"), RunOutcome::Completed);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_marker_guard_that_cant_diff_is_skipped_not_a_hold() {
        // The feature branch is not in this repo: the guard can't find a merge
        // base. It says so and the real checks still decide.
        let root = tmp_repo("markers_skip");
        crate::config::save(&root, &crate::config::ProjectConfig { name: "x".into(), ..Default::default() }).unwrap();
        let wt = story_worktree(&root, "S1");
        crate::git::RealGit.create_worktree(&root, &wt, "agent/S1").unwrap();
        write_commit(&wt, "story.txt", "work\n", "S1");
        let log = Arc::new(Mutex::new(vec![]));
        let steps = real_steps(log.clone());
        assert_eq!(steps.run_story_checks(&feature_story(&root, "S1", "ghost", &[]), "run-1"), RunOutcome::Completed);
        let lines = log.lock().unwrap().clone();
        assert_eq!(lines.iter().filter(|l| l.starts_with("run-1|log|⚠ conflict-marker check skipped")).count(), 1, "{lines:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    // ---- story checks judged against the baseline (Task 11) -------------

    const CHECK_CMD: &str = "sh ./check.sh";

    /// A `check.sh` printing `go test` results for package `m/p`: one
    /// `--- FAIL` per test in `fails`, exiting 1 when any failed.
    fn go_check(fails: &[&str]) -> String {
        if fails.is_empty() {
            return "printf 'ok  \\tm/p\\t0.01s\\n'\n".into();
        }
        let mut s = String::new();
        for f in fails {
            s.push_str(&format!("printf -- '--- FAIL: {f} (0.00s)\\n'\n"));
        }
        s.push_str("printf 'FAIL\\nFAIL\\tm/p\\t0.01s\\n'\nexit 1\n");
        s
    }

    fn write_commit(wt: &Path, file: &str, body: &str, msg: &str) {
        std::fs::write(wt.join(file), body).unwrap();
        crate::git::RealGit.commit_all(wt, msg).unwrap();
    }

    fn rev(root: &Path, r: &str) -> String {
        crate::git::run_git(root, &["rev-parse".into(), r.into()]).unwrap().trim().to_string()
    }

    fn check_checks() -> crate::config::Checks {
        crate::config::Checks { commands: vec![CHECK_CMD.into()], ..Default::default() }
    }

    fn save_check_config(root: &Path, commands: &[&str]) {
        let mut cfg = crate::config::ProjectConfig { name: "x".into(), ..Default::default() };
        cfg.checks.commands = commands.iter().map(|c| c.to_string()).collect();
        crate::config::save(root, &cfg).unwrap();
    }

    /// A repo whose committed `check.sh` fails `base_fails`, configured to run
    /// it as its only check, with `feature/f` at that commit. Returns the root
    /// and the feature tip.
    fn check_repo(tag: &str, base_fails: &[&str]) -> (std::path::PathBuf, String) {
        let root = tmp_repo(tag);
        write_commit(&root, "check.sh", &go_check(base_fails), "check.sh");
        save_check_config(&root, &[CHECK_CMD]);
        let fwt = crate::features::feature_worktree(&root, "f");
        crate::git::ensure_feature_branch(&root, "feature/f", "HEAD", &fwt).unwrap();
        let tip = rev(&root, "feature/f");
        (root, tip)
    }

    /// Story `id`'s worktree, cut from `feature/f` by `prepare_story_worktree`,
    /// with `check.sh` rewritten to fail `fails` (left alone when `None`) and
    /// a story file, committed.
    fn story_on(root: &Path, id: &str, fails: Option<&[&str]>) -> std::path::PathBuf {
        let wt = story_worktree(root, id);
        let branch = format!("agent/{id}");
        prepare_story_worktree(root, &wt, &branch, "feature/f", &crate::config::Checks::default(), &[], &NO_CANCEL, id).unwrap();
        if let Some(f) = fails {
            std::fs::write(wt.join("check.sh"), go_check(f)).unwrap();
        }
        write_commit(&wt, &format!("{id}.txt"), "story work\n", id);
        wt
    }

    fn check(root: &Path, wt: &Path, id: &str, s: &crate::baseline::SessionBaselines) -> ComponentCheck {
        check_component(root, wt, id, "feature/f", &[], &check_checks(), &[], &NO_CANCEL, s, "x", None, &mut |_| {}).unwrap()
    }

    fn base_key(root: &Path, commit: &str) -> crate::baseline::BaselineKey {
        crate::baseline::BaselineKey { root: root.to_string_lossy().to_string(), commit: commit.into(), commands: vec![CHECK_CMD.into()] }
    }

    fn ids(fs: &[crate::testids::Failure]) -> Vec<String> {
        fs.iter().map(|f| f.id.clone()).collect()
    }

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn prepare_story_worktree_records_the_commit_it_cut_from() {
        use crate::baseline::load_story_record;
        let (root, t0) = check_repo("rec_cut", &[]);
        let wt = story_on(&root, "S1", None);
        assert_eq!(load_story_record(&root, "S1").unwrap().start_commit, t0);
        // The feature moves on (another story merged).
        let fwt = crate::features::feature_worktree(&root, "f");
        write_commit(&fwt, "other.txt", "x\n", "another story");
        let t1 = rev(&root, "feature/f");
        assert_ne!(t1, t0);
        // The worktree goes (a restart's prune); the next run re-attaches the branch.
        crate::git::RealGit.remove_worktree(&root, &wt).unwrap();
        prepare_story_worktree(&root, &wt, "agent/S1", "feature/f", &crate::config::Checks::default(), &[], &NO_CANCEL, "S1").unwrap();
        assert_eq!(load_story_record(&root, "S1").unwrap().start_commit, t0, "the record survives a later feature move");
        assert_eq!(check(&root, &wt, "S1", &Default::default()).record.start_commit, t0, "and judges the story");

        // A branch cut afresh (the old one is gone) records its own start.
        crate::git::RealGit.remove_worktree(&root, &wt).unwrap();
        crate::git::run_git(&root, &["branch".into(), "-D".into(), "agent/S1".into()]).unwrap();
        prepare_story_worktree(&root, &wt, "agent/S1", "feature/f", &crate::config::Checks::default(), &[], &NO_CANCEL, "S1").unwrap();
        assert_eq!(load_story_record(&root, "S1").unwrap().start_commit, t1);
        assert_eq!(rev(&wt, "HEAD"), t1, "the recorded commit is the one the branch was cut from");
    }

    #[test]
    fn an_existing_branch_without_a_record_records_the_merge_base() {
        use crate::baseline::{load_story_record, story_record_path};
        let (root, t0) = check_repo("rec_mb", &[]);
        crate::git::run_git(&root, &["branch".into(), "agent/S2".into(), "feature/f".into()]).unwrap();
        let fwt = crate::features::feature_worktree(&root, "f");
        write_commit(&fwt, "other.txt", "x\n", "another story");
        let wt = story_worktree(&root, "S2");
        prepare_story_worktree(&root, &wt, "agent/S2", "feature/f", &crate::config::Checks::default(), &[], &NO_CANCEL, "S2").unwrap();
        assert_eq!(load_story_record(&root, "S2").unwrap().start_commit, t0);

        // A worktree from before records existed: check_component falls back to
        // the merge base too, and saves it.
        write_commit(&wt, "S2.txt", "story work\n", "S2");
        std::fs::remove_file(story_record_path(&root, "S2")).unwrap();
        assert_eq!(check(&root, &wt, "S2", &Default::default()).record.start_commit, t0);
        assert_eq!(load_story_record(&root, "S2").unwrap().start_commit, t0);
    }

    #[test]
    fn check_component_passes_a_story_whose_only_failure_is_on_the_base() {
        let (root, t0) = check_repo("cc_base", &["TestOld"]);
        let wt = story_on(&root, "S3", None);
        let s = crate::baseline::SessionBaselines::default();
        let cc = check(&root, &wt, "S3", &s);
        assert!(cc.judged.iter().all(|j| j.judgement.passes()), "{:?}", cc.judged);
        assert!(matches!(cc.judged[0].judgement, crate::baseline::CmdJudgement::BaselineOnly { .. }));
        assert_eq!(cc.record.start_commit, t0);
        assert_eq!(cc.record.still_failing, vec!["m/p.TestOld"]);
        assert!(cc.record.fixed.is_empty() && cc.record.flaky.is_empty());
        let b = s.get(&base_key(&root, &t0)).expect("the start commit's baseline is in the session");
        assert_eq!(b.derived_from, None);

        // Through run_story_checks: Completed, and the record is saved.
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        assert_eq!(steps.run_story_checks(&feature_story(&root, "S3", "f", &[]), "run-3"), RunOutcome::Completed);
        assert_eq!(crate::baseline::load_story_record(&root, "S3").unwrap().still_failing, vec!["m/p.TestOld"]);
    }

    #[test]
    fn check_component_fails_a_new_failure_and_keeps_the_base_one_known() {
        let (root, _t0) = check_repo("cc_new", &["TestOld"]);
        let wt = story_on(&root, "S4", Some(&["TestOld", "TestNew"]));
        let cc = check(&root, &wt, "S4", &Default::default());
        match &cc.judged[0].judgement {
            crate::baseline::CmdJudgement::New { new, still, timed_out: false, .. } => {
                assert_eq!(ids(new), vec!["m/p.TestNew"]);
                assert_eq!(ids(still), vec!["m/p.TestOld"]);
            }
            j => panic!("expected New, got {j:?}"),
        }
        assert_eq!(cc.record.still_failing, vec!["m/p.TestOld"]);
        assert!(cc.record.flaky.is_empty(), "failing on the re-run too is not flaky");

        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        match steps.run_story_checks(&feature_story(&root, "S4", "f", &[]), "run-4") {
            RunOutcome::ChecksFailed(issues) => {
                assert!(issues[0].starts_with(&format!("check `{CHECK_CMD}` has new failures: m/p.TestNew\n")), "{issues:?}");
                assert_eq!(issues.last().unwrap(), &format!("{}m/p.TestOld", crate::baseline::LEAVE_ALONE_PREFIX));
            }
            other => panic!("expected ChecksFailed, got {other:?}"),
        }
    }

    #[test]
    fn a_story_that_fixes_a_base_failure_records_it_fixed() {
        let (root, _t0) = check_repo("cc_fix", &["TestOld", "TestKeep"]);
        let wt = story_on(&root, "S5", Some(&["TestKeep"]));
        let cc = check(&root, &wt, "S5", &Default::default());
        assert!(cc.judged[0].judgement.passes());
        assert_eq!(cc.record.fixed, vec!["m/p.TestOld"]);
        assert_eq!(cc.record.still_failing, vec!["m/p.TestKeep"]);
        // A story that fixes them all passes clean and records both.
        let wt = story_on(&root, "S5b", Some(&[]));
        let cc = check(&root, &wt, "S5b", &Default::default());
        assert!(matches!(cc.judged[0].judgement, crate::baseline::CmdJudgement::Clean { .. }));
        assert_eq!(cc.record.fixed, strs(&["m/p.TestKeep", "m/p.TestOld"]));
        assert!(cc.record.still_failing.is_empty());
    }

    #[test]
    fn a_story_that_rebreaks_a_test_fixed_earlier_sees_it_as_new() {
        let (root, t0) = check_repo("rebreak", &["TestOld"]);
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        // Story A fixes TestOld, passes, and merges.
        story_on(&root, "A", Some(&[]));
        let a = feature_story(&root, "A", "f", &[]);
        assert_eq!(steps.run_story_checks(&a, "run-a"), RunOutcome::Completed);
        assert_eq!(crate::baseline::load_story_record(&root, "A").unwrap().fixed, vec!["m/p.TestOld"]);
        steps.merge_into_feature(&a).unwrap();
        let t1 = rev(&root, "feature/f");
        assert_ne!(t1, t0);
        let d = steps.baselines.get(&base_key(&root, &t1)).expect("the merge derived the new tip's baseline");
        assert_eq!(d.derived_from.as_deref(), Some(t0.as_str()));
        assert!(d.failures().is_empty(), "A's fix is dropped from the tip's baseline");

        // Story B starts from the new tip and breaks TestOld again.
        let wt_b = story_on(&root, "B", Some(&["TestOld"]));
        assert_eq!(crate::baseline::load_story_record(&root, "B").unwrap().start_commit, t1);
        let computes = std::sync::atomic::AtomicUsize::new(0);
        let counting = |env: &crate::baseline::BaselineEnv<'_>, sha: &str, on_line: &mut dyn FnMut(&str)| {
            computes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            crate::baseline::compute(env, sha, on_line)
        };
        let cc = check_component_with(&root, &wt_b, "B", "feature/f", &[], &check_checks(), &[], &NO_CANCEL, &steps.baselines, "x", None, &mut |_| {}, &counting).unwrap();
        assert_eq!(computes.load(std::sync::atomic::Ordering::SeqCst), 0, "the derived baseline judges B");
        match &cc.judged[0].judgement {
            crate::baseline::CmdJudgement::New { new, .. } => assert_eq!(ids(new), vec!["m/p.TestOld"]),
            j => panic!("a re-broken test must be new, got {j:?}"),
        }
    }

    #[test]
    fn a_tip_moved_by_a_dependency_merge_is_baselined_afresh_not_derived() {
        let root = tmp_repo("depmove");
        let root_s = root.to_string_lossy().to_string();
        write_commit(&root, "check.sh", &go_check(&[]), "check.sh");
        save_check_config(&root, &[CHECK_CMD]);
        let base_wt = crate::features::feature_worktree(&root, "base");
        crate::git::ensure_feature_branch(&root, "feature/base", "HEAD", &base_wt).unwrap();
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        let computes = std::sync::atomic::AtomicUsize::new(0);
        let counting = |env: &crate::baseline::BaselineEnv<'_>, sha: &str, on_line: &mut dyn FnMut(&str)| {
            computes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            crate::baseline::compute(env, sha, on_line)
        };
        let run = |id: &str| {
            let story = feature_story(&root, id, "top", &["base"]);
            let feature = steps.prepare_feature(&story, &root_s).unwrap().branch;
            let wt = story_worktree(&root, id);
            prepare_story_worktree(&root, &wt, &format!("agent/{id}"), &feature, &crate::config::Checks::default(), &[], &NO_CANCEL, id).unwrap();
            write_commit(&wt, &format!("{id}.txt"), "story work\n", id);
            check_component_with(&root, &wt, id, &feature, &[], &check_checks(), &[], &NO_CANCEL, &steps.baselines, "x", None, &mut |_| {}, &counting).unwrap()
        };
        run("T1");
        let t0 = rev(&root, "feature/top");
        assert_eq!(computes.load(std::sync::atomic::Ordering::SeqCst), 1);

        // The dependency gains a failing test; prepare_feature merges it into top.
        write_commit(&base_wt, "check.sh", &go_check(&["TestDep"]), "the dependency breaks a test");
        steps.prepare_feature(&feature_story(&root, "T2", "top", &["base"]), &root_s).unwrap();
        let t1 = rev(&root, "feature/top");
        assert_ne!(t1, t0);
        assert!(steps.baselines.get(&base_key(&root, &t1)).is_none(), "a dependency merge derives nothing");

        let cc = run("T2");
        assert_eq!(computes.load(std::sync::atomic::Ordering::SeqCst), 2, "the moved tip is computed afresh");
        assert_eq!(cc.record.start_commit, t1);
        let b = steps.baselines.get(&base_key(&root, &t1)).unwrap();
        assert_eq!(b.derived_from, None);
        assert_eq!(cc.record.still_failing, vec!["m/p.TestDep"], "the dependency's failure is the base's, not T2's");
    }

    #[test]
    fn run_story_checks_holds_a_component_that_cant_run_and_a_cancel_still_wins() {
        let root = tmp_repo("cc_cantrun");
        save_check_config(&root, &["mezkaa-no-such-tool-xyz --version"]);
        let fwt = crate::features::feature_worktree(&root, "f");
        crate::git::ensure_feature_branch(&root, "feature/f", "HEAD", &fwt).unwrap();
        story_on(&root, "C1", None);
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        let story = feature_story(&root, "C1", "f", &[]);
        // The base can't run it either: held on the baseline (F2), its pre-flight text.
        match steps.run_story_checks(&story, "run-c") {
            RunOutcome::CantRun { component, reason } => {
                assert_eq!(component, root.to_string_lossy(), "the component root, never a display name");
                assert!(reason.starts_with("x: `mezkaa-no-such-tool-xyz --version` can't run on this machine: command not found"), "{reason}");
                assert!(reason.ends_with("then press ▶"), "{reason}");
            }
            other => panic!("expected CantRun, got {other:?}"),
        }
        // A base that ran but a story run that can't: held on the story's own run.
        let ran = real_steps(Arc::new(Mutex::new(vec![])));
        ran.baselines.insert(crate::baseline::Baseline {
            version: crate::baseline::BASELINE_FORMAT,
            root: root.to_string_lossy().to_string(),
            commit: rev(&root, "feature/f"),
            commands: vec!["mezkaa-no-such-tool-xyz --version".into()],
            results: vec![crate::baseline::CommandBaseline {
                cmd: "mezkaa-no-such-tool-xyz --version".into(),
                status: crate::baseline::CmdStatus::Passed,
                failures: vec![],
                tests_ran: false,
            }],
            derived_from: None,
        });
        match ran.run_story_checks(&story, "run-c2") {
            RunOutcome::CantRun { component, reason } => {
                assert_eq!(component, root.to_string_lossy());
                assert!(reason.starts_with("`mezkaa-no-such-tool-xyz --version` can't run on this machine: command not found"), "{reason}");
                assert!(reason.ends_with("then press ▶"), "{reason}");
            }
            other => panic!("expected CantRun, got {other:?}"),
        }
        // A hard Stop wins over the machine problem.
        steps.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(steps.run_story_checks(&story, "run-d"), RunOutcome::Errored("checks were cancelled".into()));
        // ... including while the baseline is still to compute.
        let fresh = real_steps(Arc::new(Mutex::new(vec![])));
        fresh.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(fresh.run_story_checks(&story, "run-e"), RunOutcome::Errored("checks were cancelled".into()));

        // A baseline that can't be computed at all holds the component too.
        let mut cfg = crate::config::load(&root).unwrap();
        cfg.checks.commands = vec!["true".into()];
        cfg.checks.init = vec!["echo no toolchain; exit 9".into()];
        crate::config::save(&root, &cfg).unwrap();
        match real_steps(Arc::new(Mutex::new(vec![]))).run_story_checks(&story, "run-f") {
            RunOutcome::CantRun { component, reason } => {
                assert_eq!(component, root.to_string_lossy());
                assert!(reason.starts_with("could not prepare the base for checks: ") && reason.ends_with(". Fix it, then press ▶"), "{reason}");
            }
            other => panic!("expected CantRun, got {other:?}"),
        }
    }

    #[test]
    fn run_story_checks_reports_flaky_tests_and_a_red_base_once() {
        let (root, _t0) = check_repo("cc_flaky", &["TestOld"]);
        let wt = story_on(&root, "F1", None);
        // Fails TestFlaky on its first run only.
        let flaky = format!(
            "if [ ! -f .ran ]; then touch .ran; printf -- '--- FAIL: TestOld (0.00s)\\n--- FAIL: TestFlaky (0.00s)\\nFAIL\\nFAIL\\tm/p\\t0.01s\\n'; exit 1; fi\n{}",
            go_check(&["TestOld"])
        );
        write_commit(&wt, "check.sh", &flaky, "flaky test");
        let events: Arc<Mutex<Vec<JudgeEvent>>> = Arc::default();
        let mut steps = real_steps(Arc::new(Mutex::new(vec![])));
        let ev = events.clone();
        steps.emit_judge = Arc::new(move |e| ev.lock().unwrap().push(e));
        let story = feature_story(&root, "F1", "f", &[]);
        assert_eq!(steps.run_story_checks(&story, "run-1"), RunOutcome::Completed);
        assert_eq!(crate::baseline::load_story_record(&root, "F1").unwrap().flaky, vec!["m/p.TestFlaky"]);
        let got = events.lock().unwrap().clone();
        let flaky_ev: Vec<&JudgeEvent> = got.iter().filter(|e| e.kind == "flaky").collect();
        assert_eq!(flaky_ev.len(), 1, "{got:?}");
        assert_eq!((flaky_ev[0].story.as_deref(), flaky_ev[0].reason.as_deref()), (Some("F1"), Some("m/p.TestFlaky")));
        let red: Vec<&JudgeEvent> = got.iter().filter(|e| e.kind == "red_base").collect();
        assert_eq!(red.len(), 1, "{got:?}");
        assert_eq!(red[0].component.as_deref(), Some("x"));
        assert!(red[0].reason.as_deref().unwrap().contains("already fails 1 test: m/p.TestOld"), "{red:?}");

        // Checked again: the root was reported this session, so no second line.
        events.lock().unwrap().clear();
        assert_eq!(steps.run_story_checks(&story, "run-2"), RunOutcome::Completed);
        assert!(events.lock().unwrap().iter().all(|e| e.kind != "red_base"));
        let passed: Vec<JudgeEvent> = events.lock().unwrap().iter().filter(|e| e.kind == "checks_passed").cloned().collect();
        assert_eq!(passed.len(), 1, "{passed:?}");
        assert_eq!((passed[0].story.as_deref(), passed[0].reason.as_deref()), (Some("F1"), Some("`sh ./check.sh`")));
        assert_eq!(got.iter().filter(|e| e.kind == "checks_passed").count(), 1, "the first run: {got:?}");

        // No command configured: nothing ran, so nothing passed.
        save_check_config(&root, &[]);
        events.lock().unwrap().clear();
        assert_eq!(steps.run_story_checks(&story, "run-3"), RunOutcome::Completed);
        assert!(events.lock().unwrap().iter().all(|e| e.kind != "checks_passed"));
    }

    /// A `check.sh` whose Go output is only a package that fails to build.
    const GO_BUILD_FAIL: &str = "printf '# m/p\\np.go:3:1: undefined: x\\nFAIL\\tm/p [build failed]\\nFAIL\\n'\nexit 1\n";

    #[test]
    fn an_unbuildable_baseline_mid_run_holds_the_component() {
        let root = tmp_repo("cc_unbuildable");
        write_commit(&root, "check.sh", GO_BUILD_FAIL, "check.sh");
        save_check_config(&root, &[CHECK_CMD]);
        let fwt = crate::features::feature_worktree(&root, "f");
        crate::git::ensure_feature_branch(&root, "feature/f", "HEAD", &fwt).unwrap();
        let t0 = rev(&root, "feature/f");
        let wt = story_on(&root, "U1", None);
        let s = crate::baseline::SessionBaselines::default();
        match check_component(&root, &wt, "U1", "feature/f", &[], &check_checks(), &[], &NO_CANCEL, &s, "x", Some("main"), &mut |_| {}) {
            Err(e) => assert!(e.starts_with("x: `main` doesn't build: ") && e.ends_with(". Fix it, then press ▶"), "{e}"),
            Ok(cc) => panic!("an unbuildable base must not judge the story: {:?}", cc.record),
        }
        assert!(s.get(&base_key(&root, &t0)).unwrap().unbuildable());

        // Through run_story_checks: a hold of that root, named by the start commit without a base name.
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        match steps.run_story_checks(&feature_story(&root, "U1", "f", &[]), "run-u") {
            RunOutcome::CantRun { component, reason } => {
                assert_eq!(component, root.to_string_lossy());
                assert!(reason.starts_with(&format!("x: `{}` doesn't build: ", &t0[..12])), "{reason}");
            }
            other => panic!("expected CantRun, got {other:?}"),
        }
    }

    #[test]
    fn a_cant_run_baseline_holds_the_component_instead_of_judging_the_story() {
        // C2/F2: a baseline whose command never ran knows none of the base's
        // failures, so judging against it would make them all New (fix rounds
        // on the base's failures). The story's own run here works fine.
        let (root, t0) = check_repo("cc_cantrunbase", &["TestOld"]);
        let wt = story_on(&root, "K1", None);
        let cant = crate::baseline::Baseline {
            version: crate::baseline::BASELINE_FORMAT,
            root: root.to_string_lossy().to_string(),
            commit: t0.clone(),
            commands: vec![CHECK_CMD.into()],
            results: vec![crate::baseline::CommandBaseline {
                cmd: CHECK_CMD.into(),
                status: crate::baseline::CmdStatus::CantRun { why: "no Java runtime".into(), hint: "Install Java 17, then press ▶".into() },
                failures: vec![],
                tests_ran: false,
            }],
            derived_from: None,
        };
        let want = format!("x: `{CHECK_CMD}` can't run on this machine: no Java runtime. Install Java 17, then press ▶");
        let stand_in = |_: &crate::baseline::BaselineEnv<'_>, _: &str, _: &mut dyn FnMut(&str)| Ok(cant.clone());
        let s = crate::baseline::SessionBaselines::default();
        match check_component_with(&root, &wt, "K1", "feature/f", &[], &check_checks(), &[], &NO_CANCEL, &s, "x", Some("main"), &mut |_| {}, &stand_in) {
            Err(e) => assert_eq!(e, want),
            Ok(cc) => panic!("a can't-run base must not judge the story: {:?}", cc.judged),
        }

        // Through run_story_checks (the session already holds that baseline): a hold of the root.
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        steps.baselines.insert(cant.clone());
        match steps.run_story_checks(&feature_story(&root, "K1", "f", &[]), "run-k") {
            RunOutcome::CantRun { component, reason } => {
                assert_eq!(component, root.to_string_lossy());
                assert_eq!(reason, want);
            }
            other => panic!("expected CantRun, got {other:?}"),
        }
    }

    #[test]
    fn a_git_failure_while_checking_is_a_hold_that_names_git() {
        let (root, _t0) = check_repo("cc_gitfail", &[]);
        // No record and no agent/G1 branch: the start commit can't be found.
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        match steps.run_story_checks(&feature_story(&root, "G1", "f", &[]), "run-g") {
            RunOutcome::CantRun { component, reason } => {
                assert_eq!(component, root.to_string_lossy());
                assert!(reason.starts_with("git failed while checking x: could not find the commit agent/G1 started from"), "{reason}");
            }
            other => panic!("expected CantRun, got {other:?}"),
        }
    }

    #[test]
    fn a_story_record_that_cant_be_saved_is_logged() {
        let (root, _t0) = check_repo("cc_recfail", &["TestOld"]);
        story_on(&root, "R1", None);
        // A file where the records dir should be: every save fails.
        let dir = crate::baseline::story_record_path(&root, "R1").parent().unwrap().to_path_buf();
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::write(&dir, "not a dir\n").unwrap();
        let log = Arc::new(Mutex::new(vec![]));
        let steps = real_steps(log.clone());
        assert_eq!(steps.run_story_checks(&feature_story(&root, "R1", "f", &[]), "run-r"), RunOutcome::Completed);
        let lines = log.lock().unwrap().clone();
        let warned: Vec<&String> = lines.iter().filter(|l| l.starts_with("run-r|log|⚠ could not save the story's baseline record")).collect();
        assert_eq!(warned.len(), 1, "{lines:?}");
    }

    /// Writes a minimal story file for `id` at `path` and points `story` at it.
    fn with_story_file(mut story: StoryLoop, path: &Path) -> StoryLoop {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, format!("---\nid: {}\ntitle: T\n---\nbody\n", story.id)).unwrap();
        story.file = path.to_string_lossy().to_string();
        story
    }

    #[test]
    fn a_prepare_failure_reaches_the_run_as_an_error_event() {
        let root = tmp_repo("preperr");
        let mut cfg = crate::config::ProjectConfig { name: "x".into(), ..Default::default() };
        cfg.checks.init = vec!["echo broken; exit 7".into()];
        crate::config::save(&root, &cfg).unwrap();
        let story = with_story_file(feature_story(&root, "S6", "", &[]), &root.join(".mezkaa").join("S6.md"));

        let log = Arc::new(Mutex::new(vec![]));
        let steps = real_steps(log.clone());
        let out = steps.edit_run(&story, "prompt".into(), &[]);
        assert!(
            matches!(&out, RunOutcome::Errored(e) if e.starts_with("init failed") && e.contains("exit 7")),
            "{out:?}"
        );
        let lines = log.lock().unwrap().clone();
        assert!(
            lines.iter().any(|l| l.contains("|error|init failed") && l.contains("broken")),
            "the failure text is on the run's error event: {lines:?}"
        );
        assert!(steps.registry.reserve(&story.file).is_ok(), "the run was released");
        assert!(!story_worktree(&root, "S6").exists());
    }

    #[test]
    fn multi_component_prepare_failure_removes_only_worktrees_this_call_created() {
        let proj = std::env::temp_dir().join(format!("mezkaa_orch_multi_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&proj);
        let (a, b) = (proj.join("a"), proj.join("b"));
        init_repo(&a);
        init_repo(&b);
        crate::config::save(&a, &crate::config::ProjectConfig { name: "a".into(), ..Default::default() }).unwrap();
        let mut cfg_b = crate::config::ProjectConfig { name: "b".into(), ..Default::default() };
        cfg_b.checks.init = vec!["exit 7".into()];
        crate::config::save(&b, &cfg_b).unwrap();
        let mut story = with_story_file(sl("M1", Phase::Ready, 0), &proj.join("M1.md"));
        story.components = vec![a.to_string_lossy().to_string(), b.to_string_lossy().to_string()];
        let wt_a = proj.join(".mezkaa").join("wt").join("story-M1").join("a");

        let log = Arc::new(Mutex::new(vec![]));
        let steps = real_steps(log.clone());
        // a's worktree is created by this call, so b's failure removes it again.
        let out = steps.edit_run(&story, "prompt".into(), &[]);
        assert!(matches!(&out, RunOutcome::Errored(e) if e.contains("could not prepare") && e.contains("init failed")), "{out:?}");
        assert!(crate::git::RealGit.branch_exists(&a, "agent/M1"), "a's worktree was created before b failed");
        assert!(!wt_a.exists(), "a worktree this call created is removed");
        assert!(log.lock().unwrap().iter().any(|l| l.contains("|error|could not prepare")));

        // a's worktree already exists (an earlier run's), so b's failure leaves it.
        prepare_story_worktree(&a, &wt_a, "agent/M1", "HEAD", &crate::config::Checks::default(), &[], &NO_CANCEL, "M1").unwrap();
        std::fs::write(wt_a.join("keep.txt"), "earlier run's work\n").unwrap();
        assert!(matches!(steps.edit_run(&story, "prompt".into(), &[]), RunOutcome::Errored(_)));
        assert!(wt_a.join("keep.txt").exists(), "a reused worktree survives a sibling's failure");
    }

    /// The UI settles a run's cell only on `done` or `error`, and reloads the
    /// Board on `status` (F1): a multi-component run ends the way
    /// `runtime::run_agent` ends a single-repo one, a `status` then the
    /// terminal event.
    #[test]
    fn a_multi_component_run_ends_with_status_then_done_or_error() {
        let done = multi_run_end("run-1", "S1", "claude", "agent/S1", "ready", Ok(3));
        let kinds: Vec<&str> = done.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(kinds, vec!["status", "done"]);
        // The story stays in_progress through review and fix (as edit_run_single
        // leaves it), so the status event keeps the card's phrase.
        assert_eq!(done[0].story_status.as_deref(), Some("in_progress"));
        assert_eq!(done[1].branch.as_deref(), Some("agent/S1"));
        assert_eq!(done[1].files_changed, Some(3));
        assert!(done.iter().all(|e| e.run_id == "run-1" && e.story_id == "S1" && e.engine == "claude"));

        let failed = multi_run_end("run-1", "S1", "claude", "agent/S1", "ready", Err("claude: crashed".into()));
        let kinds: Vec<&str> = failed.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(kinds, vec!["status", "error"]);
        assert_eq!(failed[0].story_status.as_deref(), Some("ready"), "the reverted status");
        assert_eq!(failed[1].error.as_deref(), Some("claude: crashed"));
        assert_eq!(failed[1].branch.as_deref(), Some("agent/S1"));
        assert_eq!(failed[1].files_changed, None);

        let bare = multi_run_end("run-1", "S1", "claude", "agent/S1", "ready", Err(String::new()));
        assert_eq!(bare[1].error, None);
    }

    #[test]
    fn a_failed_multi_component_run_emits_the_reverted_status_then_its_error() {
        let proj = std::env::temp_dir().join(format!("mezkaa_orch_multi_end_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&proj);
        let (a, b) = (proj.join("a"), proj.join("b"));
        for (d, n) in [(&a, "a"), (&b, "b")] {
            init_repo(d);
            crate::config::save(d, &crate::config::ProjectConfig { name: n.into(), ..Default::default() }).unwrap();
        }
        // No author engine: nothing can be started, so the run fails after prepare.
        let mut story = with_story_file(sl("ME1", Phase::Ready, 0), &proj.join("ME1.md"));
        story.components = vec![a.to_string_lossy().to_string(), b.to_string_lossy().to_string()];

        let events: Arc<Mutex<Vec<crate::runtime::AgentEvent>>> = Arc::new(Mutex::new(vec![]));
        let mut steps = real_steps(Arc::new(Mutex::new(vec![])));
        let cap = events.clone();
        // The story file's status when each `status` event goes out (the UI reloads the Board on it).
        let on_disk: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(vec![]));
        let (disk, file) = (on_disk.clone(), story.file.clone());
        steps.emit_agent = Arc::new(move |ev: crate::runtime::AgentEvent| {
            if ev.kind == "status" {
                disk.lock().unwrap().push(crate::stories::parse_story_file(Path::new(&file)).unwrap().frontmatter.status);
            }
            cap.lock().unwrap().push(ev);
        });
        assert!(matches!(steps.edit_run(&story, "prompt".into(), &[]), RunOutcome::Errored(_)));

        let evs = events.lock().unwrap().clone();
        let tail: Vec<&str> = evs.iter().rev().take(2).rev().map(|e| e.kind.as_str()).collect();
        assert_eq!(tail, vec!["status", "error"], "{:?}", evs.iter().map(|e| e.kind.clone()).collect::<Vec<_>>());
        let status = &evs[evs.len() - 2];
        assert_eq!(status.story_status.as_deref(), Some("ready"));
        assert_eq!(on_disk.lock().unwrap().last().cloned().flatten().as_deref(), Some("ready"), "reverted before the Board reloads");
        assert_eq!(story_status(&story).as_deref(), Some("ready"));
        assert_eq!(evs.last().unwrap().branch.as_deref(), Some("agent/ME1"));
        let _ = std::fs::remove_dir_all(&proj);
    }

    fn story_status(story: &StoryLoop) -> Option<String> {
        crate::stories::parse_story_file(Path::new(&story.file)).unwrap().frontmatter.status
    }

    #[test]
    fn finalize_merges_the_story_into_its_feature_and_marks_it_in_review() {
        let root = tmp_repo("finalize");
        let fwt = crate::features::feature_worktree(&root, "f");
        crate::git::ensure_feature_branch(&root, "feature/f", "HEAD", &fwt).unwrap();
        let wt = story_worktree(&root, "S7");
        crate::git::create_worktree_from(&root, &wt, "agent/S7", "feature/f").unwrap();
        std::fs::write(wt.join("s7.txt"), "story work\n").unwrap();
        crate::git::RealGit.commit_all(&wt, "S7").unwrap();
        let story = with_story_file(feature_story(&root, "S7", "f", &[]), &root.join(".mezkaa").join("S7.md"));

        real_steps(Arc::new(Mutex::new(vec![]))).finalize(&story, false).unwrap();
        assert!(fwt.join("s7.txt").exists(), "the story's work is on the feature branch");
        let subject = crate::git::run_git(&fwt, &["log".into(), "-1".into(), "--format=%s".into()]).unwrap();
        assert_eq!(subject, "merge S7: S7");
        assert_eq!(story_status(&story).as_deref(), Some("in_review"));
        assert!(!wt.exists(), "the story worktree is pruned once merged");
    }

    #[test]
    fn finalize_merges_nothing_when_any_component_conflicts() {
        let proj = std::env::temp_dir().join(format!("mezkaa_orch_finalize_multi_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&proj);
        let (a, b) = (proj.join("a"), proj.join("b"));
        let mut tips = vec![];
        for (repo, base) in [(&a, "a"), (&b, "b")] {
            init_repo(repo);
            let fwt = crate::features::feature_worktree(repo, "f");
            crate::git::ensure_feature_branch(repo, "feature/f", "HEAD", &fwt).unwrap();
            let wt = proj.join(".mezkaa").join("wt").join("story-M2").join(base);
            crate::git::create_worktree_from(repo, &wt, "agent/M2", "feature/f").unwrap();
            std::fs::write(wt.join("README.md"), "story says\n").unwrap();
            crate::git::RealGit.commit_all(&wt, "M2").unwrap();
            tips.push((fwt, wt));
        }
        // Another story already changed the same line on b's feature branch.
        std::fs::write(tips[1].0.join("README.md"), "earlier story says\n").unwrap();
        crate::git::RealGit.commit_all(&tips[1].0, "earlier").unwrap();
        let rev = |wt: &Path| crate::git::run_git(wt, &["rev-parse".into(), "HEAD".into()]).unwrap();
        let before: Vec<String> = tips.iter().map(|(fwt, _)| rev(fwt)).collect();
        let mut story = with_story_file(sl("M2", Phase::Ready, 0), &proj.join("M2.md"));
        story.components = vec![a.to_string_lossy().to_string(), b.to_string_lossy().to_string()];
        story.feature = "f".into();

        let e = real_steps(Arc::new(Mutex::new(vec![]))).finalize(&story, false).unwrap_err();
        assert_eq!(e, "merge conflict into feature/f in b: README.md");
        let after: Vec<String> = tips.iter().map(|(fwt, _)| rev(fwt)).collect();
        assert_eq!(after, before, "a's clean merge is not made either");
        assert_eq!(story_status(&story), None, "not marked in_review");
        assert!(tips.iter().all(|(_, wt)| wt.exists()), "story worktrees stay for inspection");
    }

    // ---- Part 1B Task 6: recovery for author and fix runs ----

    const NOW: u64 = 1_800_000_000;

    /// A `RunSteps` that hands out queued author/fix outcomes (then `Completed`),
    /// passes every review, and records each call as `"<step>:<story>:<engine>"`
    /// plus the continuation and fix issues each run was handed.
    struct ScriptedSteps {
        authors: Mutex<std::collections::VecDeque<RunOutcome>>,
        fixes: Mutex<std::collections::VecDeque<RunOutcome>>,
        /// Queued review results, then `Ok(Pass)`.
        reviews: Mutex<std::collections::VecDeque<Result<Verdict, WorkerOutcome>>>,
        /// Queued Judge results, then a completed `CannotDecide`.
        resolves: Mutex<std::collections::VecDeque<Result<crate::decision::JudgeDecision, WorkerOutcome>>>,
        calls: Mutex<Vec<String>>,
        continuations: Mutex<Vec<Option<String>>>,
        fix_issues_seen: Mutex<Vec<Vec<String>>>,
        recheck_ok: bool,
        /// When set, `recheck_engine` records whether this board's lock was free.
        board: Mutex<Option<Arc<Mutex<Vec<StoryLoop>>>>>,
        recheck_saw_free_lock: Mutex<Vec<bool>>,
        /// USD every author/fix/resolve run records (taken by `take_run_usd`).
        cost_per_run: f64,
        usd: Mutex<HashMap<String, f64>>,
        /// Each `record_scope` call, as `"<keep|remove>:<story>:<finding>:<why>"`.
        scopes: Mutex<Vec<String>>,
        /// When set, `log_decision` moves the story on (to `Ready`) on `board`,
        /// standing in for a Stop that lands while `reap` holds no lock.
        stop_on_log: bool,
        /// Queued consult answers, then an unusable one.
        consults: Mutex<std::collections::VecDeque<Result<Result<crate::intervention::Intervention, Vec<String>>, WorkerOutcome>>>,
        /// The blocker each consult run was asked about.
        blockers_seen: Mutex<Vec<crate::intervention::Blocker>>,
        /// Queued `finalize` errors, then `Ok`.
        finalize_errs: Mutex<std::collections::VecDeque<String>>,
        /// Each `log_decision` call, as `"<answer>|<flagged>"`.
        logged: Mutex<Vec<String>>,
        /// The basis of each `log_decision` call, as its tag.
        logged_basis: Mutex<Vec<&'static str>>,
        /// What `edit_reach` answers (`None`: the fake does not know it).
        reach: Option<EditReach>,
    }
    impl ScriptedSteps {
        fn note_cost(&self, story: &str) {
            *self.usd.lock().unwrap().entry(story.into()).or_insert(0.0) += self.cost_per_run;
        }
        fn new(authors: Vec<RunOutcome>, fixes: Vec<RunOutcome>) -> Self {
            ScriptedSteps {
                authors: Mutex::new(authors.into()),
                fixes: Mutex::new(fixes.into()),
                reviews: Mutex::new(Default::default()),
                resolves: Mutex::new(Default::default()),
                calls: Mutex::new(vec![]),
                continuations: Mutex::new(vec![]),
                fix_issues_seen: Mutex::new(vec![]),
                recheck_ok: false,
                board: Mutex::new(None),
                recheck_saw_free_lock: Mutex::new(vec![]),
                cost_per_run: 0.0,
                usd: Mutex::new(HashMap::new()),
                scopes: Mutex::new(vec![]),
                stop_on_log: false,
                consults: Mutex::new(Default::default()),
                blockers_seen: Mutex::new(vec![]),
                finalize_errs: Mutex::new(Default::default()),
                logged: Mutex::new(vec![]),
                logged_basis: Mutex::new(vec![]),
                reach: None,
            }
        }
        fn calls(&self) -> Vec<String> { self.calls.lock().unwrap().clone() }
    }
    impl RunSteps for ScriptedSteps {
        fn take_run_usd(&self, s: &StoryLoop) -> f64 {
            self.usd.lock().unwrap().remove(&s.id).unwrap_or(0.0)
        }
        fn author(&self, s: &StoryLoop) -> RunOutcome {
            self.note_cost(&s.id);
            self.calls.lock().unwrap().push(format!("author:{}:{}", s.id, s.author.clone().unwrap_or_default()));
            self.continuations.lock().unwrap().push(s.continuation.clone());
            self.authors.lock().unwrap().pop_front().unwrap_or(RunOutcome::Completed)
        }
        fn review(&self, s: &StoryLoop, r: &str) -> Result<Verdict, WorkerOutcome> {
            self.calls.lock().unwrap().push(format!("review:{}:{r}", s.id));
            self.reviews.lock().unwrap().pop_front().unwrap_or(Ok(Verdict::Pass))
        }
        fn fix(&self, s: &StoryLoop) -> RunOutcome {
            self.calls.lock().unwrap().push(format!("fix:{}:{}", s.id, s.author.clone().unwrap_or_default()));
            self.continuations.lock().unwrap().push(s.continuation.clone());
            let issues = match &s.phase {
                Phase::Reviewed(Verdict::Fail(v)) => v.clone(),
                _ => vec![],
            };
            self.fix_issues_seen.lock().unwrap().push(issues);
            self.fixes.lock().unwrap().pop_front().unwrap_or(RunOutcome::Completed)
        }
        fn qc(&self, _s: &StoryLoop) -> QcOutcome { QcOutcome::Pass }
        fn finalize(&self, s: &StoryLoop, _flagged: bool) -> Result<(), String> {
            self.calls.lock().unwrap().push(format!("final:{}", s.id));
            self.finalize_errs.lock().unwrap().pop_front().map_or(Ok(()), Err)
        }
        fn consult(
            &self,
            s: &StoryLoop,
            b: &crate::intervention::Blocker,
            engine: &str,
        ) -> Result<Result<crate::intervention::Intervention, Vec<String>>, WorkerOutcome> {
            self.note_cost(&s.id);
            self.calls.lock().unwrap().push(format!("consult:{}:{engine}", s.id));
            self.blockers_seen.lock().unwrap().push(b.clone());
            self.consults.lock().unwrap().pop_front().unwrap_or(Ok(Err(vec!["no scripted answer".into()])))
        }
        fn resolve(
            &self,
            s: &StoryLoop,
            _p: &crate::decision::PendingDecision,
            j: &str,
        ) -> Result<crate::decision::JudgeDecision, WorkerOutcome> {
            self.note_cost(&s.id);
            self.calls.lock().unwrap().push(format!("resolve:{}:{j}", s.id));
            self.resolves.lock().unwrap().pop_front().unwrap_or(Ok(crate::decision::JudgeDecision {
                answer: String::new(),
                basis: crate::decision::Basis::CannotDecide,
                rationale: String::new(),
                debate: vec![],
            }))
        }
        fn log_decision(&self, s: &StoryLoop, _q: &str, a: &str, b: &crate::decision::Basis, f: bool, _d: &[String]) {
            self.logged.lock().unwrap().push(format!("{a}|{f}"));
            self.logged_basis.lock().unwrap().push(basis_str(b));
            if self.stop_on_log {
                if let Some(b) = self.board.lock().unwrap().as_ref() {
                    if let Some(l) = find_mut(&mut b.lock().unwrap(), &s.id) {
                        l.phase = Phase::Ready;
                    }
                }
            }
        }
        fn record_scope(&self, s: &StoryLoop, finding: &str, why: &str, r: crate::scope::ScopeRuling) {
            let r = if r == crate::scope::ScopeRuling::Keep { "keep" } else { "remove" };
            self.scopes.lock().unwrap().push(format!("{r}:{}:{finding}:{why}", s.id));
        }
        fn recheck_engine(&self, engine: &str) -> bool {
            self.calls.lock().unwrap().push(format!("recheck:{engine}"));
            if let Some(b) = self.board.lock().unwrap().as_ref() {
                self.recheck_saw_free_lock.lock().unwrap().push(b.try_lock().is_ok());
            }
            self.recheck_ok
        }
        fn edit_reach(&self, _s: &StoryLoop) -> Option<EditReach> { self.reach.clone() }
    }

    /// One executor round at `caps.now`: a tick, then reap every run it started
    /// (another author-capable engine counts as available when `caps` lists it).
    fn round(
        board: &Arc<Mutex<Vec<StoryLoop>>>,
        engines: &[String],
        caps: &Caps,
        steps: &Arc<dyn RunSteps>,
        events: &mut Vec<JudgeEvent>,
    ) -> SessionMode {
        let (tx, rx) = std::sync::mpsc::channel::<Completion>();
        let mut inflight: HashMap<String, usize> = HashMap::new();
        let mut qc_inflight = 0usize;
        let mut emit = |e: JudgeEvent| events.push(e);
        let mode = tick(board, engines, caps, steps, &mut inflight, &mut qc_inflight, &tx, &mut emit, &|| false);
        let ka = KeepAlive::default();
        let view = view_of(engines, caps);
        while inflight.values().any(|&n| n > 0) || qc_inflight > 0 {
            let c = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("a started run completes");
            reap(board, c, &mut inflight, &mut qc_inflight, steps, &mut emit, &ka, caps.now, &view, caps);
        }
        mode
    }

    /// `caps(2, 3)` at `now` with only `available` usable. The Orchestrator is
    /// codex when it is available, else the session's only engine (as
    /// `engine_roles::resolve_with_notes` picks it on a session without codex); `Down` with none.
    fn caps_at(now: u64, available: &[&str]) -> Caps {
        let mut c = caps(2, 3);
        c.now = now;
        c.available = available.iter().map(|e| e.to_string()).collect();
        c.orchestrator = match available.iter().find(|e| **e == "codex").or(available.first()) {
            Some(e) => OrchestratorState::Up(e.to_string()),
            None => OrchestratorState::Down,
        };
        c
    }

    fn kinds(events: &[JudgeEvent]) -> Vec<String> { events.iter().map(|e| e.kind.clone()).collect() }

    /// The `EngineView` a fleet-less test session gives `reap`: the configured
    /// engines the caps list as available are usable; nothing has a wake time.
    fn view_of(engines: &[String], caps: &Caps) -> EngineView {
        EngineView {
            engines: engines.to_vec(),
            usable: engines.iter().filter(|e| caps.available.contains(e)).cloned().collect(),
            back_at: HashMap::new(),
        }
    }

    #[test]
    fn stalled_author_restarts_with_a_summary_then_completes() {
        let board = Arc::new(Mutex::new(vec![sl("A", Phase::Ready, 0)]));
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let mock = Arc::new(ScriptedSteps::new(
            vec![RunOutcome::Interrupted(WorkerOutcome::Stalled { silent_secs: 1500 })],
            vec![],
        ));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let c = caps_at(NOW, &["claude", "codex"]);
        let mut events = vec![];

        round(&board, &engines, &c, &steps, &mut events);
        {
            let b = board.lock().unwrap();
            assert!(
                matches!(&b[0].phase, Phase::Waiting { step: Step::Author, until, .. } if *until == NOW),
                "a stalled author waits to restart now: {:?}", b[0].phase
            );
            assert_eq!(b[0].retry.restarts, 1, "a restart is spent");
            assert_eq!(b[0].attempts.len(), 1, "{:?}", b[0].attempts);
            assert!(
                b[0].attempts[0].ends_with("author/claude: stalled (no output for 25 min) → restart 1"),
                "{:?}", b[0].attempts
            );
        }
        let k = kinds(&events);
        let (o, r) = (k.iter().position(|x| x == "outcome"), k.iter().position(|x| x == "recovery"));
        assert!(o.is_some() && r.is_some() && o < r, "outcome then recovery: {k:?}");

        round(&board, &engines, &c, &steps, &mut events);
        let b = board.lock().unwrap();
        assert_eq!(b[0].phase, Phase::Authored, "re-dispatched and authored");
        assert_eq!(b[0].retry, RetryState::default(), "a completed step resets retry");
        assert_eq!(b[0].continuation, None, "the restart note was consumed");
        let calls = mock.calls();
        assert_eq!(calls, vec!["author:A:claude", "author:A:claude"], "restarted on the same engine");
        let conts = mock.continuations.lock().unwrap().clone();
        assert_eq!(conts[0], None);
        assert!(conts[1].as_deref().is_some_and(|c| c.contains("Do not start over")), "{conts:?}");
    }

    #[test]
    fn rate_limited_story_waits_without_spending_a_restart() {
        let board = Arc::new(Mutex::new(vec![sl("A", Phase::Ready, 0)]));
        let engines = vec!["claude".to_string()];
        let mock = Arc::new(ScriptedSteps::new(
            vec![RunOutcome::Interrupted(WorkerOutcome::RateLimited { resets_at: Some(NOW + 600) })],
            vec![],
        ));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let mut events = vec![];

        round(&board, &engines, &caps_at(NOW, &["claude"]), &steps, &mut events);
        {
            let b = board.lock().unwrap();
            assert!(
                matches!(&b[0].phase, Phase::Waiting { step: Step::Author, until, .. } if *until == NOW + 660),
                "{:?}", b[0].phase
            );
            assert_eq!(b[0].retry.restarts, 0, "a wait spends no restart");
            assert_eq!(b[0].retry.switches, 0);
        }
        assert!(events.iter().any(|e| e.kind == "waiting"
            && e.reason.as_deref().is_some_and(|r| r.contains(&crate::outcome::local_hhmm(NOW + 660)))),
            "a waiting event names the wake time: {:?}", kinds(&events));

        let early = caps_at(NOW + 100, &["claude"]);
        let snapshot = board.lock().unwrap().clone();
        assert_eq!(plan(&snapshot, &engines, &early, &HashMap::new(), 0), vec![], "nothing to do yet, and no halt");
        round(&board, &engines, &early, &steps, &mut events);
        assert_eq!(mock.calls(), vec!["author:A:claude"], "no dispatch before the reset");

        round(&board, &engines, &caps_at(NOW + 700, &["claude"]), &steps, &mut events);
        assert_eq!(mock.calls(), vec!["author:A:claude", "author:A:claude"], "re-dispatched after the reset");
        assert_eq!(board.lock().unwrap()[0].phase, Phase::Authored);
    }

    #[test]
    fn rate_limited_with_a_second_engine_switches_immediately() {
        let board = Arc::new(Mutex::new(vec![sl("A", Phase::Ready, 0)]));
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let mock = Arc::new(ScriptedSteps::new(
            vec![RunOutcome::Interrupted(WorkerOutcome::RateLimited { resets_at: Some(NOW + 600) })],
            vec![],
        ));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let c = caps_at(NOW, &["claude", "codex"]);
        let mut events = vec![];

        round(&board, &engines, &c, &steps, &mut events);
        {
            let b = board.lock().unwrap();
            assert!(matches!(&b[0].phase, Phase::Waiting { until, .. } if *until == NOW), "{:?}", b[0].phase);
            assert_eq!(b[0].avoid_engine.as_deref(), Some("claude"));
            assert_eq!(b[0].retry, RetryState::default(), "a rate-limit switch is free");
        }
        round(&board, &engines, &c, &steps, &mut events);
        assert_eq!(mock.calls(), vec!["author:A:claude", "author:A:codex"], "the re-dispatch goes to the other engine");
        let b = board.lock().unwrap();
        assert_eq!(b[0].phase, Phase::Authored);
        assert_eq!(b[0].author.as_deref(), Some("codex"));
        assert_eq!(b[0].avoid_engine, None, "a completed step clears avoid_engine");
    }

    #[test]
    fn repeated_crashes_park_with_attempt_history() {
        let board = Arc::new(Mutex::new(vec![sl("A", Phase::Ready, 0)]));
        let engines = vec!["claude".to_string()];
        let crash = || RunOutcome::Interrupted(WorkerOutcome::Crashed { detail: "boom".into() });
        let mock = Arc::new(ScriptedSteps::new(vec![crash(), crash(), crash()], vec![]));
        let steps: Arc<dyn RunSteps> = mock.clone();
        // Spec §5.3: with the repair budget spent; with budget left, the stuck
        // worker goes to the Orchestrator (end of this test).
        let c = Caps { max_repairs: 0, ..caps_at(NOW, &["claude"]) };
        let mut events = vec![];
        for _ in 0..4 {
            round(&board, &engines, &c, &steps, &mut events);
        }
        assert_eq!(mock.calls().len(), 3, "two restarts, then no more runs: {:?}", mock.calls());
        let b = board.lock().unwrap();
        let Phase::Parked(reason) = &b[0].phase else { panic!("expected parked: {:?}", b[0].phase) };
        assert_eq!(b[0].attempts.len(), 3, "{:?}", b[0].attempts);
        assert!(b[0].attempts[0].ends_with("→ restart 1") && b[0].attempts[1].ends_with("→ restart 2"),
            "{:?}", b[0].attempts);
        assert!(b[0].attempts[2].ends_with("→ park"), "{:?}", b[0].attempts);
        for a in &b[0].attempts {
            assert!(reason.contains(a.as_str()), "park reason {reason:?} lists attempt {a:?}");
        }
        assert!(reason.starts_with("crashed: boom after 2 restarts"), "{reason}");
        drop(b);
        // With budget left, the third crash waits for the Orchestrator instead.
        let board = Arc::new(Mutex::new(vec![sl("A", Phase::Ready, 0)]));
        let steps: Arc<dyn RunSteps> = Arc::new(ScriptedSteps::new(vec![crash(), crash(), crash()], vec![]));
        for _ in 0..3 {
            round(&board, &engines, &caps_at(NOW, &["claude"]), &steps, &mut events);
        }
        let b = board.lock().unwrap();
        assert!(matches!(&b[0].phase, Phase::AwaitingOrchestrator(bl)
            if bl.kind == crate::intervention::BlockerKind::Stuck && bl.detail == "crashed: boom"), "{:?}", b[0].phase);
        assert!(b[0].attempts[2].ends_with("→ consult the Orchestrator"), "{:?}", b[0].attempts);
    }

    #[test]
    fn permission_denied_is_never_retried_and_parks_when_the_orchestrator_says_so() {
        let board = Arc::new(Mutex::new(vec![sl("A", Phase::Ready, 0)]));
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let mock = Arc::new(ScriptedSteps::new(
            vec![RunOutcome::Interrupted(WorkerOutcome::PermissionDenied { detail: "Bash".into() })],
            vec![],
        ));
        mock.consults.lock().unwrap().push_back(Ok(Ok(crate::intervention::Intervention::Park { why: "a real security prompt".into() })));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let c = caps_at(NOW, &["claude", "codex"]);
        let mut events = vec![];
        round(&board, &engines, &c, &steps, &mut events);
        round(&board, &engines, &c, &steps, &mut events);
        // Spec §5.2: the denial goes to the Orchestrator (never retried or switched); it parks it.
        assert_eq!(mock.calls(), vec!["author:A:claude", "consult:A:codex"], "never retried or switched");
        let b = board.lock().unwrap();
        assert!(matches!(&b[0].phase, Phase::Parked(r) if r.starts_with("permission denied: Bash. Why: a real security prompt. Attempts: ")),
            "{:?}", b[0].phase);
        assert_eq!(b[0].retry, RetryState::default());
        assert!(events.iter().any(|e| e.kind == "parked"));
        drop(b);
        // With a fix round behind it, the park reason says so.
        let board = Arc::new(Mutex::new(vec![sl("A", Phase::Ready, 0)]));
        let mock = Arc::new(ScriptedSteps::new(
            vec![RunOutcome::Interrupted(WorkerOutcome::PermissionDenied { detail: "Bash".into() })],
            vec![],
        ));
        mock.consults.lock().unwrap().push_back(Ok(Ok(crate::intervention::Intervention::Park { why: "a real security prompt".into() })));
        let steps: Arc<dyn RunSteps> = mock.clone();
        round(&board, &engines, &c, &steps, &mut events);
        board.lock().unwrap()[0].iter = 1;
        round(&board, &engines, &c, &steps, &mut events);
        let b = board.lock().unwrap();
        assert!(matches!(&b[0].phase, Phase::Parked(r) if r.contains(". Attempts: 1 fix round")), "{:?}", b[0].phase);
    }

    #[test]
    fn waiting_story_blocks_drained_halt() {
        let mut w = sl("A", Phase::Waiting { step: Step::Author, until: NOW + 600, reason: "rate-limited".into() }, 0);
        w.author = Some("claude".into());
        let done = sl("B", Phase::InReview, 1);
        let engines = vec!["claude".to_string()];
        let loops = vec![w, done];
        assert_eq!(plan(&loops, &engines, &caps_at(NOW, &["claude"]), &HashMap::new(), 0), vec![],
            "everything left is waiting: no actions and no halt");
        let board = Arc::new(Mutex::new(loops.clone()));
        let steps: Arc<dyn RunSteps> = Arc::new(ScriptedSteps::new(vec![], vec![]));
        let mut events = vec![];
        assert_eq!(round(&board, &engines, &caps_at(NOW, &["claude"]), &steps, &mut events), SessionMode::Running);
        assert!(!events.iter().any(|e| e.kind == "halt"), "{:?}", kinds(&events));
        // A waiting step whose engine is unavailable stays waiting, even once due.
        assert_eq!(plan(&loops, &engines, &caps_at(NOW + 600, &[]), &HashMap::new(), 0), vec![]);
        // Due, with its engine available: re-dispatched.
        assert_eq!(plan(&loops, &engines, &caps_at(NOW + 600, &["claude"]), &HashMap::new(), 0),
            vec![Action::Dispatch { story: "A".into(), author: "claude".into() }]);
    }

    #[test]
    fn cancelled_run_requeues() {
        let mut l = sl("A", Phase::Ready, 0);
        l.prior_status = "in_progress".into();
        let board = Arc::new(Mutex::new(vec![l]));
        let engines = vec!["claude".to_string()];
        let mock = Arc::new(ScriptedSteps::new(vec![RunOutcome::Interrupted(WorkerOutcome::Cancelled)], vec![]));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let mut events = vec![];
        round(&board, &engines, &caps_at(NOW, &["claude"]), &steps, &mut events);
        let b = board.lock().unwrap();
        assert_eq!(b[0].phase, Phase::Ready, "a cancel goes back to ready");
        assert_eq!(b[0].prior_status, "in_progress", "prior_status kept");
        assert_eq!(b[0].retry, RetryState::default(), "a cancel spends nothing");
    }

    #[test]
    fn a_cancelled_continuation_run_keeps_its_continuation_for_the_requeue() {
        // #21: a cancel requeues the story; the Judge's answer it was handed
        // must survive for the next dispatch instead of being dropped.
        let mut l = sl("A", Phase::Authoring, 0);
        l.author = Some("claude".into());
        l.continuation = Some("ANSWER: do A".into());
        let board = Arc::new(Mutex::new(vec![l]));
        let steps: Arc<dyn RunSteps> = Arc::new(ScriptedSteps::new(vec![], vec![]));
        let engines = vec!["claude".to_string()];
        let c = caps_at(NOW, &["claude"]);
        let mut inflight: HashMap<String, usize> = HashMap::from([("claude".to_string(), 1)]);
        let mut qc = 0usize;
        let mut events = vec![];
        let mut emit = |e: JudgeEvent| events.push(e);
        let comp = Completion::Author {
            story: "A".into(),
            engine: "claude".into(),
            outcome: RunOutcome::Interrupted(WorkerOutcome::Cancelled),
            stats: RunStats::default(),
            signals_rate_limit: None,
        };
        reap(&board, comp, &mut inflight, &mut qc, &steps, &mut emit, &KeepAlive::default(), NOW, &view_of(&engines, &c), &c);
        let b = board.lock().unwrap();
        assert_eq!(b[0].phase, Phase::Ready);
        assert_eq!(b[0].continuation.as_deref(), Some("ANSWER: do A"));
    }

    /// Reap one interrupted author/fix run of story "A" (which was handed
    /// `ANSWER: do A`) on a claude-only session; returns the settled board row.
    fn reap_interrupted_with_continuation(step: Step, o: WorkerOutcome, recheck_ok: bool) -> StoryLoop {
        let phase = if step == Step::Fix { Phase::Fixing } else { Phase::Authoring };
        let mut l = sl("A", phase, 0);
        l.author = Some("claude".into());
        l.continuation = Some("ANSWER: do A".into());
        let board = Arc::new(Mutex::new(vec![l]));
        let mut scripted = ScriptedSteps::new(vec![], vec![]);
        scripted.recheck_ok = recheck_ok;
        let steps: Arc<dyn RunSteps> = Arc::new(scripted);
        let engines = vec!["claude".to_string()];
        let c = caps_at(NOW, &["claude"]);
        let mut inflight: HashMap<String, usize> = HashMap::from([("claude".to_string(), 1)]);
        let mut qc = 0usize;
        let mut events = vec![];
        let mut emit = |e: JudgeEvent| events.push(e);
        let outcome = RunOutcome::Interrupted(o);
        let (story, engine, stats) = ("A".to_string(), "claude".to_string(), RunStats::default());
        let comp = match step {
            Step::Fix => Completion::Fix { story, engine, outcome, stats, signals_rate_limit: None },
            _ => Completion::Author { story, engine, outcome, stats, signals_rate_limit: None },
        };
        reap(&board, comp, &mut inflight, &mut qc, &steps, &mut emit, &KeepAlive::default(), NOW, &view_of(&engines, &c), &c);
        let row = board.lock().unwrap()[0].clone();
        row
    }

    #[test]
    fn a_rate_limit_wait_keeps_the_handed_continuation_and_adds_the_restart_note() {
        // C3: the answer a rate-limited author/fix run was handed survives the
        // wait, followed by the restart note (the run may have left work behind).
        let limited = WorkerOutcome::RateLimited { resets_at: Some(NOW + 600) };
        for step in [Step::Author, Step::Fix] {
            let l = reap_interrupted_with_continuation(step, limited.clone(), false);
            assert!(matches!(&l.phase, Phase::Waiting { step: s, until, .. } if *s == step && *until == NOW + 660), "{:?}", l.phase);
            let want = format!("ANSWER: do A\n\n{}", crate::keepalive::restart_note(&limited));
            assert_eq!(l.continuation.as_deref(), Some(want.as_str()), "{step:?}");
        }
    }

    #[test]
    fn a_passing_login_recheck_keeps_the_handed_continuation_and_adds_the_restart_note() {
        let auth = WorkerOutcome::AuthFailure { detail: "API error 401".into() };
        for step in [Step::Author, Step::Fix] {
            let l = reap_interrupted_with_continuation(step, auth.clone(), true);
            assert!(matches!(&l.phase, Phase::Waiting { step: s, until, .. } if *s == step && *until == NOW), "{:?}", l.phase);
            assert!(l.retry.login_rechecked);
            let want = format!("ANSWER: do A\n\n{}", crate::keepalive::restart_note(&auth));
            assert_eq!(l.continuation.as_deref(), Some(want.as_str()), "{step:?}");
        }
    }

    #[test]
    fn a_cancelled_review_leaves_the_developer_continuation_untouched() {
        // C3 / final re-review Minor 1: only an author/fix run hands its
        // consumed text back on a requeue; a cancelled review or Judge run
        // never clears the developer's continuation.
        let mut l = authored_by("A", "claude");
        l.phase = Phase::Reviewing;
        l.continuation = Some("ANSWER: do A".into());
        let board = Arc::new(Mutex::new(vec![l]));
        let steps: Arc<dyn RunSteps> = Arc::new(ScriptedSteps::new(vec![], vec![]));
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let c = caps_at(NOW, &["claude", "codex"]);
        let mut inflight: HashMap<String, usize> = HashMap::from([("codex".to_string(), 1)]);
        let mut qc = 0usize;
        let mut events = vec![];
        let mut emit = |e: JudgeEvent| events.push(e);
        let comp = Completion::Review {
            story: "A".into(),
            engine: "codex".into(),
            result: Err(WorkerOutcome::Cancelled),
            stats: RunStats::default(),
            signals_rate_limit: None,
        };
        reap(&board, comp, &mut inflight, &mut qc, &steps, &mut emit, &KeepAlive::default(), NOW, &view_of(&engines, &c), &c);
        let b = board.lock().unwrap();
        assert_eq!(b[0].phase, Phase::Ready, "a cancel requeues");
        assert_eq!(b[0].continuation.as_deref(), Some("ANSWER: do A"));
    }

    #[test]
    fn an_errored_run_parks_with_its_reason_and_keeps_the_worktree() {
        // I5: an infrastructure failure around a run parks (status needs_human,
        // a `parked` event and so the notification) instead of going silent.
        for (step, phase) in [(Step::Author, Phase::Authoring), (Step::Fix, Phase::Fixing)] {
            let dir = std::env::temp_dir().join(format!("mezkaa_i5_{}_{:?}", std::process::id(), step));
            let _ = std::fs::remove_dir_all(&dir);
            let mut l = with_story_file(sl("A", phase, 0), &dir.join("A.md"));
            l.author = Some("claude".into());
            let board = Arc::new(Mutex::new(vec![l.clone()]));
            let mock = Arc::new(ScriptedSteps::new(vec![], vec![]));
            let steps: Arc<dyn RunSteps> = mock.clone();
            let engines = vec!["claude".to_string()];
            let c = caps_at(NOW, &["claude"]);
            let mut inflight: HashMap<String, usize> = HashMap::from([("claude".to_string(), 1)]);
            let mut qc = 0usize;
            let mut events = vec![];
            let outcome = RunOutcome::Errored("could not create worktree: disk full".into());
            let comp = match step {
                Step::Fix => Completion::Fix { story: "A".into(), engine: "claude".into(), outcome, stats: RunStats::default(), signals_rate_limit: None },
                _ => Completion::Author { story: "A".into(), engine: "claude".into(), outcome, stats: RunStats::default(), signals_rate_limit: None },
            };
            {
                let mut emit = |e: JudgeEvent| events.push(e);
                reap(&board, comp, &mut inflight, &mut qc, &steps, &mut emit, &KeepAlive::default(), NOW, &view_of(&engines, &c), &c);
            }
            let b = board.lock().unwrap();
            assert!(
                matches!(&b[0].phase, Phase::Parked(r) if r.contains("could not create worktree: disk full")),
                "{step:?}: {:?}", b[0].phase
            );
            let parked = events.iter().find(|e| e.kind == "parked").expect("a parked event");
            assert!(parked.reason.as_deref().is_some_and(|r| r.contains("disk full")), "{:?}", parked.reason);
            assert_eq!(story_status(&l).as_deref(), Some("needs_human"), "{step:?}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn a_hard_stop_during_prepare_is_a_cancel_not_an_error() {
        // With I5 an Errored run parks; a run that failed only because the user
        // hard-stopped (init or checks killed) must requeue like a cancelled
        // engine run instead of parking as needs_human.
        let root = tmp_repo("hardstop");
        let mut cfg = crate::config::ProjectConfig { name: "x".into(), ..Default::default() };
        cfg.checks.init = vec!["sleep 30".into()];
        crate::config::save(&root, &cfg).unwrap();
        let story = with_story_file(feature_story(&root, "S9", "", &[]), &root.join(".mezkaa").join("S9.md"));
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        steps.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        let started = std::time::Instant::now();
        assert_eq!(steps.edit_run(&story, "prompt".into(), &[]), RunOutcome::Interrupted(WorkerOutcome::Cancelled));
        assert!(started.elapsed() < std::time::Duration::from_secs(20), "the init command was killed");
    }

    #[test]
    fn login_recheck_runs_without_the_board_lock_and_a_failed_login_parks() {
        let board = Arc::new(Mutex::new(vec![sl("A", Phase::Ready, 0)]));
        let engines = vec!["claude".to_string()];
        let mock = Arc::new(ScriptedSteps::new(
            vec![RunOutcome::Interrupted(WorkerOutcome::AuthFailure { detail: "API error 401".into() })],
            vec![],
        ));
        *mock.board.lock().unwrap() = Some(Arc::clone(&board));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let mut events = vec![];
        round(&board, &engines, &caps_at(NOW, &["claude"]), &steps, &mut events);
        assert_eq!(mock.calls(), vec!["author:A:claude", "recheck:claude"]);
        assert_eq!(*mock.recheck_saw_free_lock.lock().unwrap(), vec![true], "the probe ran with the board lock released");
        let b = board.lock().unwrap();
        assert!(matches!(&b[0].phase, Phase::Parked(r) if r.starts_with("claude login failed")), "{:?}", b[0].phase);
        assert_eq!(b[0].retry, RetryState::default(), "a recheck spends nothing");
    }

    #[test]
    fn a_passing_login_recheck_retries_the_step() {
        let board = Arc::new(Mutex::new(vec![sl("A", Phase::Ready, 0)]));
        let engines = vec!["claude".to_string()];
        let mut scripted = ScriptedSteps::new(
            vec![RunOutcome::Interrupted(WorkerOutcome::AuthFailure { detail: "API error 401".into() })],
            vec![],
        );
        scripted.recheck_ok = true;
        let mock = Arc::new(scripted);
        let steps: Arc<dyn RunSteps> = mock.clone();
        let c = caps_at(NOW, &["claude"]);
        let mut events = vec![];
        round(&board, &engines, &c, &steps, &mut events);
        assert!(matches!(&board.lock().unwrap()[0].phase, Phase::Waiting { step: Step::Author, until, .. } if *until == NOW));
        round(&board, &engines, &c, &steps, &mut events);
        assert_eq!(board.lock().unwrap()[0].phase, Phase::Authored);
        assert_eq!(mock.calls(), vec!["author:A:claude", "recheck:claude", "author:A:claude"]);
    }

    #[test]
    fn repeat_auth_failure_after_a_passing_recheck_parks_without_another_probe() {
        // I2: fail, recheck passes, retry, fail again as AuthFailure: the second
        // failure parks the story instead of looping through another free probe.
        let board = Arc::new(Mutex::new(vec![sl("A", Phase::Ready, 0)]));
        let engines = vec!["claude".to_string()];
        let auth = || RunOutcome::Interrupted(WorkerOutcome::AuthFailure { detail: "API error 403".into() });
        let mut scripted = ScriptedSteps::new(vec![auth(), auth()], vec![]);
        scripted.recheck_ok = true;
        let mock = Arc::new(scripted);
        let steps: Arc<dyn RunSteps> = mock.clone();
        let c = caps_at(NOW, &["claude"]);
        let mut events = vec![];
        round(&board, &engines, &c, &steps, &mut events);
        assert!(board.lock().unwrap()[0].retry.login_rechecked, "the passing probe is remembered for this step");
        round(&board, &engines, &c, &steps, &mut events);
        let b = board.lock().unwrap();
        assert!(
            matches!(&b[0].phase, Phase::Parked(r) if r.starts_with("auth failure persists although the login probe passes")),
            "{:?}", b[0].phase
        );
        assert_eq!(mock.calls(), vec!["author:A:claude", "recheck:claude", "author:A:claude"], "no second probe");
        assert!(kinds(&events).iter().any(|k| k == "parked"), "{:?}", kinds(&events));
    }

    #[test]
    fn a_completed_step_forgets_its_login_recheck() {
        // The flag is per step: a step that completes resets it with the rest
        // of the retry state.
        let board = Arc::new(Mutex::new(vec![sl("A", Phase::Ready, 0)]));
        let engines = vec!["claude".to_string()];
        let mut scripted = ScriptedSteps::new(
            vec![RunOutcome::Interrupted(WorkerOutcome::AuthFailure { detail: "401".into() })],
            vec![],
        );
        scripted.recheck_ok = true;
        let steps: Arc<dyn RunSteps> = Arc::new(scripted);
        let c = caps_at(NOW, &["claude"]);
        let mut events = vec![];
        round(&board, &engines, &c, &steps, &mut events);
        round(&board, &engines, &c, &steps, &mut events);
        let b = board.lock().unwrap();
        assert_eq!(b[0].phase, Phase::Authored);
        assert_eq!(b[0].retry, RetryState::default());
    }

    #[test]
    fn restarted_fix_keeps_its_iteration_and_issues() {
        let mut l = sl("A", Phase::Reviewed(Verdict::Fail(vec!["fix me".into()])), 0);
        l.author = Some("claude".into());
        let board = Arc::new(Mutex::new(vec![l]));
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let mock = Arc::new(ScriptedSteps::new(
            vec![],
            vec![RunOutcome::Interrupted(WorkerOutcome::Timeout)],
        ));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let c = caps_at(NOW, &["claude", "codex"]);
        let mut events = vec![];
        round(&board, &engines, &c, &steps, &mut events);
        {
            let b = board.lock().unwrap();
            assert!(matches!(&b[0].phase, Phase::Waiting { step: Step::Fix, .. }), "{:?}", b[0].phase);
            assert_eq!(b[0].iter, 1);
        }
        round(&board, &engines, &c, &steps, &mut events);
        let b = board.lock().unwrap();
        assert_eq!(b[0].phase, Phase::Authored, "the restarted fix completed");
        assert_eq!(b[0].iter, 1, "a restart is not another fix round");
        assert_eq!(mock.calls(), vec!["fix:A:claude", "fix:A:claude"]);
        assert_eq!(*mock.fix_issues_seen.lock().unwrap(), vec![vec!["fix me".to_string()]; 2],
            "the restarted fix sees the same issues");
        let conts = mock.continuations.lock().unwrap().clone();
        assert!(conts[1].as_deref().is_some_and(|c| c.contains("Do not start over")), "{conts:?}");
    }

    #[test]
    fn reap_drops_a_stale_interrupted_result_and_frees_the_slot() {
        let mut l = sl("A", Phase::Parked("forced".into()), 0);
        l.author = Some("claude".into());
        let board = Arc::new(Mutex::new(vec![l]));
        let steps: Arc<dyn RunSteps> = Arc::new(ScriptedSteps::new(vec![], vec![]));
        let mut inflight: HashMap<String, usize> = HashMap::from([("claude".to_string(), 1)]);
        let mut qc_inflight = 0usize;
        let mut events: Vec<JudgeEvent> = vec![];
        let mut emit = |e: JudgeEvent| events.push(e);
        reap(
            &board,
            Completion::Author {
                story: "A".into(),
                engine: "claude".into(),
                outcome: RunOutcome::Interrupted(WorkerOutcome::Crashed { detail: "x".into() }),
                stats: RunStats::default(),
                signals_rate_limit: None,
            },
            &mut inflight, &mut qc_inflight, &steps, &mut emit, &KeepAlive::default(), NOW, &EngineView::default(), &caps(2, 3),
        );
        let b = board.lock().unwrap();
        assert!(matches!(b[0].phase, Phase::Parked(_)), "{:?}", b[0].phase);
        assert!(b[0].attempts.is_empty() && b[0].retry == RetryState::default());
        assert_eq!(inflight.get("claude").copied(), Some(0));
        assert!(events.is_empty(), "a stale result emits nothing");
    }

    #[test]
    fn a_halting_session_does_not_wait_for_a_waiting_story() {
        let mut w = sl("A", Phase::Waiting { step: Step::Author, until: NOW + 600, reason: "r".into() }, 0);
        w.author = Some("claude".into());
        let mut c = caps_at(NOW + 600, &["claude"]);
        c.halting = true;
        assert_eq!(plan(&[w], &["claude".into()], &c, &HashMap::new(), 0),
            vec![Action::Halt { reason: HaltReason::Stopped }],
            "halting starts no restart, does not wait on it, and reports a user stop");
    }

    #[test]
    fn planner_picks_only_available_engines_and_skips_avoid_engine() {
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let ready = sl("A", Phase::Ready, 0);
        assert_eq!(plan(&[ready], &engines, &caps_at(NOW, &["codex"]), &HashMap::new(), 0),
            vec![Action::Dispatch { story: "A".into(), author: "codex".into() }]);
        let mut w = sl("B", Phase::Waiting { step: Step::Author, until: NOW, reason: "r".into() }, 0);
        w.author = Some("claude".into());
        w.avoid_engine = Some("claude".into());
        assert_eq!(plan(&[w.clone()], &engines, &caps_at(NOW, &["claude", "codex"]), &HashMap::new(), 0),
            vec![Action::Dispatch { story: "B".into(), author: "codex".into() }]);
        assert_eq!(plan(&[w], &engines, &caps_at(NOW, &["claude"]), &HashMap::new(), 0), vec![],
            "the only available engine is the one to avoid: keep waiting");
    }

    #[test]
    fn completed_run_warnings_name_hook_blocks_and_denials() {
        let mut s = crate::outcome::StreamSignals::default();
        assert!(completed_run_warnings(&s).is_empty());
        s.hook_blocks = vec!["PreToolUse:guard: no rm".into()];
        s.permission_denials = vec!["Bash".into(), "Bash".into(), "Write".into()];
        assert_eq!(completed_run_warnings(&s), vec![
            "warning: blocked by hook: PreToolUse:guard: no rm".to_string(),
            "warning: permission denied: Bash, Write".to_string(),
        ]);
        s.sandbox_blocks = vec!["open /x/go-build/a: operation not permitted (in: go build)".into()];
        let w = completed_run_warnings(&s);
        assert_eq!(w[2], "warning: a command hit the sandbox: open /x/go-build/a: operation not permitted (in: go build)");
        assert!(!w[2].contains("permission denied"));
    }

    #[test]
    fn judge_events_for_outcome_recovery_and_waiting() {
        let v = serde_json::to_value(JudgeEvent::outcome("A", "claude", Step::Fix, "timed out")).unwrap();
        assert_eq!(v, serde_json::json!({"kind": "outcome", "story": "A", "engine": "claude", "role": "fix", "reason": "timed out"}));
        let v = serde_json::to_value(JudgeEvent::recovery("A", "restart 1")).unwrap();
        assert_eq!(v, serde_json::json!({"kind": "recovery", "story": "A", "reason": "restart 1"}));
        let w = JudgeEvent::waiting("A", "rate-limited", NOW);
        assert_eq!(w.reason, Some(format!("rate-limited; waiting until {}", crate::outcome::local_hhmm(NOW))));
    }

    // ---- Part 1B Task 7: review and Judge recovery; the fleet drives dispatch ----

    fn rl_info(util: f64, resets_at: Option<u64>) -> RateLimitInfo {
        RateLimitInfo { status: "allowed".into(), resets_at, window: None, utilization: util, usage_resets_at: resets_at }
    }

    fn authored_by(id: &str, author: &str) -> StoryLoop {
        let mut l = sl(id, Phase::Authored, 0);
        l.author = Some(author.into());
        l
    }

    /// One executor round at `now` driven through a `SessionFleet`, as the
    /// lib.rs session loop does: announce resumes, fleet-filled caps, a tick,
    /// then reap every run it started with a fresh view and feed the reports.
    fn fleet_round(
        board: &Arc<Mutex<Vec<StoryLoop>>>,
        engines: &[String],
        now: u64,
        steps: &Arc<dyn RunSteps>,
        fleet: &mut SessionFleet,
        events: &mut Vec<JudgeEvent>,
    ) -> SessionMode {
        let ka = KeepAlive::default();
        let base = caps(2, 3);
        let mut emit = |e: JudgeEvent| events.push(e);
        fleet.announce_resumed(now, &mut emit);
        let c = fleet.caps(base.clone(), engines, now, &ka);
        let (tx, rx) = std::sync::mpsc::channel::<Completion>();
        let mut inflight: HashMap<String, usize> = HashMap::new();
        let mut qc_inflight = 0usize;
        let mode = tick(board, engines, &c, steps, &mut inflight, &mut qc_inflight, &tx, &mut emit, &|| false);
        while inflight.values().any(|&n| n > 0) || qc_inflight > 0 {
            let comp = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("a started run completes");
            let c = fleet.caps(base.clone(), engines, now, &ka);
            let view = fleet.view(engines, &c, now, &ka);
            for r in reap(board, comp, &mut inflight, &mut qc_inflight, steps, &mut emit, &ka, now, &view, &c) {
                fleet.feed(&r, now, &ka, &mut emit);
            }
        }
        mode
    }

    #[test]
    fn review_run_failure_is_not_a_fail_verdict() {
        let board = Arc::new(Mutex::new(vec![authored_by("A", "claude")]));
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let mock = Arc::new(ScriptedSteps::new(vec![], vec![]));
        mock.reviews.lock().unwrap().push_back(Err(WorkerOutcome::Crashed { detail: "boom".into() }));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let c = caps_at(NOW, &["claude", "codex"]);
        let mut events = vec![];

        round(&board, &engines, &c, &steps, &mut events);
        {
            let b = board.lock().unwrap();
            assert!(matches!(&b[0].phase, Phase::Waiting { step: Step::Review, until, .. } if *until == NOW),
                "a crashed review run waits to restart, it is not a verdict: {:?}", b[0].phase);
            assert_eq!(b[0].iter, 0, "no fix round is spent");
            assert_eq!(b[0].retry.restarts, 1);
            assert_eq!(b[0].continuation, None, "a review restart hands no note to the next fix run");
            assert!(b[0].attempts[0].ends_with("review/codex: crashed: boom → restart 1"), "{:?}", b[0].attempts);
        }
        assert!(!events.iter().any(|e| e.kind == "verdict"), "no verdict event: {:?}", kinds(&events));
        assert!(events.iter().any(|e| e.kind == "outcome" && e.role.as_deref() == Some("review")));

        round(&board, &engines, &c, &steps, &mut events);
        assert_eq!(board.lock().unwrap()[0].phase, Phase::Reviewed(Verdict::Pass));
        assert_eq!(board.lock().unwrap()[0].retry, RetryState::default(), "a completed review resets retry");
        round(&board, &engines, &c, &steps, &mut events);
        let b = board.lock().unwrap();
        assert_eq!(b[0].phase, Phase::InReview, "the story finalizes");
        assert_eq!(b[0].iter, 0);
        let calls = mock.calls();
        assert_eq!(calls, vec!["review:A:codex", "review:A:codex", "final:A"]);
        assert!(!calls.iter().any(|c| c.starts_with("fix:")), "no Fix is dispatched");
    }

    #[test]
    fn rate_limited_reviewer_switches_to_a_non_author_engine() {
        let board = Arc::new(Mutex::new(vec![authored_by("A", "claude")]));
        let engines = vec!["claude".to_string(), "codex".to_string(), "agy".to_string()];
        let mock = Arc::new(ScriptedSteps::new(vec![], vec![]));
        mock.reviews.lock().unwrap().push_back(Err(WorkerOutcome::RateLimited { resets_at: Some(NOW + 600) }));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let c = caps_at(NOW, &["claude", "codex", "agy"]);
        let mut events = vec![];
        round(&board, &engines, &c, &steps, &mut events);
        {
            let b = board.lock().unwrap();
            assert!(matches!(&b[0].phase, Phase::Waiting { step: Step::Review, until, .. } if *until == NOW), "{:?}", b[0].phase);
            assert_eq!(b[0].avoid_engine.as_deref(), Some("codex"));
            assert_eq!(b[0].retry, RetryState::default(), "a rate-limit switch is free");
        }
        round(&board, &engines, &c, &steps, &mut events);
        assert_eq!(mock.calls(), vec!["review:A:codex", "review:A:agy"],
            "the replacement reviewer is neither the author nor the limited engine");
        let b = board.lock().unwrap();
        assert_eq!(b[0].phase, Phase::Reviewed(Verdict::Pass));
        assert_eq!(b[0].iter, 0);
        assert_eq!(b[0].author.as_deref(), Some("claude"), "a review never changes the story's author");
        assert_eq!(b[0].avoid_engine, None, "a completed review clears avoid_engine");
    }

    #[test]
    fn single_engine_rate_limited_review_waits_then_self_reviews() {
        let board = Arc::new(Mutex::new(vec![authored_by("A", "claude")]));
        let engines = vec!["claude".to_string()];
        let mock = Arc::new(ScriptedSteps::new(vec![], vec![]));
        mock.reviews.lock().unwrap().push_back(Err(WorkerOutcome::RateLimited { resets_at: Some(NOW + 600) }));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let mut events = vec![];
        round(&board, &engines, &caps_at(NOW, &["claude"]), &steps, &mut events);
        assert!(matches!(&board.lock().unwrap()[0].phase,
            Phase::Waiting { step: Step::Review, until, .. } if *until == NOW + 660));
        round(&board, &engines, &caps_at(NOW + 100, &["claude"]), &steps, &mut events);
        assert_eq!(mock.calls(), vec!["review:A:claude"], "no review before the reset");
        round(&board, &engines, &caps_at(NOW + 700, &["claude"]), &steps, &mut events);
        assert_eq!(mock.calls(), vec!["review:A:claude", "review:A:claude"]);
        assert_eq!(board.lock().unwrap()[0].phase, Phase::Reviewed(Verdict::Pass));
        assert_eq!(board.lock().unwrap()[0].retry, RetryState::default());
    }

    #[test]
    fn planner_skips_unavailable_and_zero_cap_engines() {
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let ready = sl("A", Phase::Ready, 0);
        let mut c = caps_at(NOW, &["claude", "codex"]);
        c.engine_parallel.insert("claude".into(), 0);
        assert_eq!(plan(&[ready.clone()], &engines, &c, &HashMap::new(), 0),
            vec![Action::Dispatch { story: "A".into(), author: "codex".into() }], "a zero-cap engine is skipped");
        assert_eq!(plan(&[ready], &engines, &caps_at(NOW, &["codex"]), &HashMap::new(), 0),
            vec![Action::Dispatch { story: "A".into(), author: "codex".into() }], "an unavailable engine is skipped");
        // Review: the only non-author engines are at cap 0 or unavailable.
        let three = vec!["claude".to_string(), "codex".to_string(), "agy".to_string()];
        let authored = authored_by("B", "codex");
        let mut c = caps_at(NOW, &["claude", "codex"]);
        c.engine_parallel.insert("claude".into(), 0);
        assert_eq!(plan(&[authored.clone()], &three, &c, &HashMap::new(), 0), vec![],
            "no reviewer can run: no action, and no halt");
        let mut c = caps_at(NOW, &["claude", "codex", "agy"]);
        c.engine_parallel.insert("claude".into(), 0);
        assert_eq!(plan(&[authored], &three, &c, &HashMap::new(), 0),
            vec![Action::Review { story: "B".into(), reviewer: "agy".into() }]);
        // Judge: the Orchestrator (codex) at cap 0 takes no question.
        let mut asking = sl("Q", Phase::AwaitingDecision(pending_stub()), 0);
        asking.author = Some("claude".into());
        let mut c = caps_at(NOW, &["claude", "codex", "agy"]);
        c.engine_parallel.insert("codex".into(), 0);
        // Spec §7: only the Orchestrator judges, so the question waits (no halt) instead of going to agy.
        assert_eq!(plan(&[asking], &three, &c, &HashMap::new(), 0), vec![]);
    }

    #[test]
    fn ready_stories_with_all_engines_paused_do_not_drain() {
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let ready = vec![sl("A", Phase::Ready, 0)];
        assert_eq!(plan(&ready, &engines, &caps_at(NOW, &[]), &HashMap::new(), 0), vec![],
            "every engine paused: nothing to do, and no Drained halt");
        let mut zero = caps_at(NOW, &["claude", "codex"]);
        zero.engine_parallel.insert("claude".into(), 0);
        zero.engine_parallel.insert("codex".into(), 0);
        assert_eq!(plan(&ready, &engines, &zero, &HashMap::new(), 0), vec![], "every engine at cap 0");
        // The same holds for every step that needs an engine.
        let fixing = {
            let mut l = authored_by("F", "claude");
            l.phase = Phase::Reviewed(Verdict::Fail(vec!["x".into()]));
            l
        };
        assert_eq!(plan(&[fixing], &engines, &caps_at(NOW, &["codex"]), &HashMap::new(), 0), vec![],
            "a fix waits for its paused author engine");
        assert_eq!(plan(&[authored_by("R", "claude")], &engines, &caps_at(NOW, &["claude"]), &HashMap::new(), 0), vec![],
            "a review waits for its paused non-author engine");
        let mut due = sl("W", Phase::Waiting { step: Step::Author, until: NOW, reason: "r".into() }, 0);
        due.author = Some("claude".into());
        assert_eq!(plan(&[due], &engines, &caps_at(NOW, &[]), &HashMap::new(), 0), vec![]);
        // A halting session does not wait for engines either (Task 6 D4).
        let mut halting = caps_at(NOW, &[]);
        halting.halting = true;
        assert_eq!(plan(&ready, &engines, &halting, &HashMap::new(), 0),
            vec![Action::Halt { reason: HaltReason::Stopped }]);
        // Not engine health: no configured engine can author at all.
        let mut only_codex = caps_at(NOW, &["agy"]);
        only_codex.implementers = vec!["codex".into()];
        assert_eq!(plan(&ready, &["agy".to_string()], &only_codex, &HashMap::new(), 0),
            vec![Action::Halt { reason: HaltReason::Drained }]);
        // Not engine health: a dependency cycle can never run.
        let mut a = sl("A", Phase::Ready, 0);
        a.depends_on = vec!["B".into()];
        let mut b = sl("B", Phase::Ready, 1);
        b.depends_on = vec!["A".into()];
        assert_eq!(plan(&[a, b], &engines, &caps_at(NOW, &[]), &HashMap::new(), 0),
            vec![Action::Halt { reason: HaltReason::Drained }]);
    }

    #[test]
    fn a_due_waiting_story_moves_to_any_eligible_engine() {
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let waiting = |step: Step| {
            let mut l = sl("W", Phase::Waiting { step, until: NOW, reason: "r".into() }, 0);
            l.author = Some("claude".into());
            l
        };
        // Its own engine is paused: the step goes to another eligible engine.
        assert_eq!(plan(&[waiting(Step::Author)], &engines, &caps_at(NOW, &["codex"]), &HashMap::new(), 0),
            vec![Action::Dispatch { story: "W".into(), author: "codex".into() }]);
        assert_eq!(plan(&[waiting(Step::Fix)], &engines, &caps_at(NOW, &["codex"]), &HashMap::new(), 0),
            vec![Action::Fix { story: "W".into(), author: "codex".into() }]);
        // With its own engine usable it stays there.
        assert_eq!(plan(&[waiting(Step::Author)], &engines, &caps_at(NOW, &["claude", "codex"]), &HashMap::new(), 0),
            vec![Action::Dispatch { story: "W".into(), author: "claude".into() }]);
        // A review never goes to the author, nor to the engine it switched from.
        let three = vec!["claude".to_string(), "codex".to_string(), "agy".to_string()];
        let mut r = waiting(Step::Review);
        r.avoid_engine = Some("codex".into());
        assert_eq!(plan(&[r.clone()], &three, &caps_at(NOW, &["claude", "codex", "agy"]), &HashMap::new(), 0),
            vec![Action::Review { story: "W".into(), reviewer: "agy".into() }]);
        assert_eq!(plan(&[r], &three, &caps_at(NOW, &["claude", "codex"]), &HashMap::new(), 0), vec![],
            "no eligible reviewer is available: keep waiting");
        // A single engine reviews its own work.
        assert_eq!(plan(&[waiting(Step::Review)], &["claude".to_string()], &caps_at(NOW, &["claude"]), &HashMap::new(), 0),
            vec![Action::Review { story: "W".into(), reviewer: "claude".into() }]);
    }

    #[test]
    fn two_rate_limited_engines_wait_for_the_earliest_reset_instead_of_alternating() {
        let board = Arc::new(Mutex::new(vec![sl("A", Phase::Ready, 0)]));
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let mock = Arc::new(ScriptedSteps::new(
            vec![
                RunOutcome::Interrupted(WorkerOutcome::RateLimited { resets_at: Some(NOW + 600) }),
                RunOutcome::Interrupted(WorkerOutcome::RateLimited { resets_at: Some(NOW + 900) }),
            ],
            vec![],
        ));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let mut fleet = SessionFleet::default();
        let mut events = vec![];
        fleet_round(&board, &engines, NOW, &steps, &mut fleet, &mut events); // claude: limited, switch
        fleet_round(&board, &engines, NOW, &steps, &mut fleet, &mut events); // codex: limited too
        for t in [NOW + 1, NOW + 100, NOW + 659] {
            assert_eq!(fleet_round(&board, &engines, t, &steps, &mut fleet, &mut events), SessionMode::Running);
        }
        assert_eq!(mock.calls(), vec!["author:A:claude", "author:A:codex"], "no alternating dispatches");
        {
            let b = board.lock().unwrap();
            assert!(matches!(&b[0].phase, Phase::Waiting { step: Step::Author, until, .. } if *until == NOW + 660),
                "waits until the earliest reset (claude's), not codex's: {:?}", b[0].phase);
            assert_eq!(b[0].retry, RetryState::default(), "waits and limit switches are free");
        }
        assert_eq!(fleet.next_change(&engines, NOW + 100, &KeepAlive::default()), Some(NOW + 660));
        let ka = KeepAlive::default();
        let c = fleet.caps(caps(2, 3), &engines, NOW + 100, &ka);
        let snapshot = board.lock().unwrap().clone();
        assert_eq!(plan(&snapshot, &engines, &c, &HashMap::new(), 0), vec![], "idle, not drained");

        fleet_round(&board, &engines, NOW + 660, &steps, &mut fleet, &mut events);
        assert_eq!(mock.calls(), vec!["author:A:claude", "author:A:codex", "author:A:claude"]);
        assert_eq!(board.lock().unwrap()[0].phase, Phase::Authored);
        let fleet_events: Vec<(String, String)> = events
            .iter()
            .filter(|e| e.kind.starts_with("engine_"))
            .map(|e| (e.kind.clone(), e.engine.clone().unwrap_or_default()))
            .collect();
        assert_eq!(fleet_events, vec![
            ("engine_paused".to_string(), "claude".to_string()),
            ("engine_paused".to_string(), "codex".to_string()),
            ("engine_resumed".to_string(), "claude".to_string()),
        ], "each pause and resume is told once");
    }

    #[test]
    fn review_login_recheck_runs_without_the_board_lock_and_lifts_the_auth_pause() {
        let board = Arc::new(Mutex::new(vec![authored_by("A", "claude")]));
        let engines = vec!["claude".to_string()];
        let mut scripted = ScriptedSteps::new(vec![], vec![]);
        scripted.recheck_ok = true;
        scripted.reviews.lock().unwrap().push_back(Err(WorkerOutcome::AuthFailure { detail: "API error 401".into() }));
        let mock = Arc::new(scripted);
        *mock.board.lock().unwrap() = Some(Arc::clone(&board));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let mut fleet = SessionFleet::default();
        let mut events = vec![];
        fleet_round(&board, &engines, NOW, &steps, &mut fleet, &mut events);
        assert_eq!(*mock.recheck_saw_free_lock.lock().unwrap(), vec![true], "the probe ran with the board lock released");
        assert!(fleet.fleet.available("claude", NOW), "a passing probe lifts the auth pause");
        assert!(matches!(&board.lock().unwrap()[0].phase, Phase::Waiting { step: Step::Review, .. }));
        fleet_round(&board, &engines, NOW, &steps, &mut fleet, &mut events);
        assert_eq!(mock.calls(), vec!["review:A:claude", "recheck:claude", "review:A:claude"]);
        assert_eq!(board.lock().unwrap()[0].phase, Phase::Reviewed(Verdict::Pass));
        assert!(events.iter().any(|e| e.kind == "engine_paused"), "{:?}", kinds(&events));
        assert!(events.iter().any(|e| e.kind == "engine_resumed"), "{:?}", kinds(&events));
    }

    #[test]
    fn reap_reports_every_engine_run_in_order_even_stale_ones() {
        let board = Arc::new(Mutex::new(vec![
            sl("A", Phase::Authoring, 0),
            sl("B", Phase::Parked("forced".into()), 1),
            authored_by("C", "claude"),
            sl("D", Phase::Authoring, 3),
        ]));
        board.lock().unwrap()[2].phase = Phase::Reviewing;
        let mut scripted = ScriptedSteps::new(vec![], vec![]);
        scripted.recheck_ok = true;
        let steps: Arc<dyn RunSteps> = Arc::new(scripted);
        let mut inflight: HashMap<String, usize> = HashMap::new();
        let mut qc_inflight = 0usize;
        let mut emit = |_e: JudgeEvent| {};
        let ka = KeepAlive::default();
        let view = EngineView::default();
        let info = rl_info(0.5, Some(NOW + 100));
        let mut go = |comp| reap(&board, comp, &mut inflight, &mut qc_inflight, &steps, &mut emit, &ka, NOW, &view, &caps(2, 3));
        assert_eq!(
            go(Completion::Author { story: "A".into(), engine: "claude".into(), outcome: RunOutcome::Completed,
                stats: RunStats::default(), signals_rate_limit: Some(info.clone()) }),
            vec![EngineReport::Ran { engine: "claude".into(), outcome: Some(WorkerOutcome::Completed), rate_limit: Some(info) }],
            "a completed run still reports its rate-limit reading"
        );
        let crash = WorkerOutcome::Crashed { detail: "x".into() };
        assert_eq!(
            go(Completion::Author { story: "B".into(), engine: "codex".into(), outcome: RunOutcome::Interrupted(crash.clone()),
                stats: RunStats::default(), signals_rate_limit: None }),
            vec![EngineReport::Ran { engine: "codex".into(), outcome: Some(crash), rate_limit: None }],
            "a stale result is dropped from the board but still tells the fleet"
        );
        let auth = WorkerOutcome::AuthFailure { detail: "401".into() };
        assert_eq!(
            go(Completion::Review { story: "C".into(), engine: "claude".into(), result: Err(auth.clone()),
                stats: RunStats::default(), signals_rate_limit: None }),
            vec![
                EngineReport::Ran { engine: "claude".into(), outcome: Some(auth), rate_limit: None },
                EngineReport::LoginOk { engine: "claude".into() },
            ],
            "the run is reported before the login probe that followed it"
        );
        assert_eq!(
            go(Completion::Author { story: "D".into(), engine: "claude".into(), outcome: RunOutcome::Errored("no repo".into()),
                stats: RunStats::default(), signals_rate_limit: None }),
            vec![EngineReport::Ran { engine: "claude".into(), outcome: None, rate_limit: None }],
            "an infrastructure failure is not the engine's"
        );
    }

    #[test]
    fn session_fleet_paces_caps_and_tells_each_pause_and_resume_once() {
        let ka = KeepAlive::default();
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let mut f = SessionFleet::default();
        let mut events: Vec<JudgeEvent> = vec![];
        let mut emit = |e: JudgeEvent| events.push(e);
        // A fresh session's fleet allows every engine at its configured cap.
        let c = f.caps(caps(3, 3), &engines, NOW, &ka);
        assert_eq!((c.now, c.available.clone()), (NOW, engines.clone()));
        assert_eq!(c.engine_parallel.get("claude"), Some(&3));
        let limited = WorkerOutcome::RateLimited { resets_at: Some(NOW + 600) };
        let ran = |e: &str, o: WorkerOutcome, r: Option<RateLimitInfo>| EngineReport::Ran { engine: e.into(), outcome: Some(o), rate_limit: r };
        f.feed(&ran("claude", limited.clone(), None), NOW, &ka, &mut emit);
        f.feed(&ran("claude", limited, None), NOW + 1, &ka, &mut emit);
        // A completed run's reading paces codex to a stop until its reset.
        f.feed(&ran("codex", WorkerOutcome::Completed, Some(rl_info(0.97, Some(NOW + 300)))), NOW, &ka, &mut emit);
        let c = f.caps(caps(3, 3), &engines, NOW + 10, &ka);
        assert_eq!(c.available, vec!["codex".to_string()]);
        assert_eq!((c.engine_parallel.get("claude"), c.engine_parallel.get("codex")), (Some(&0), Some(&0)));
        let v = f.view(&engines, &c, NOW + 10, &ka);
        assert!(v.usable.is_empty(), "{v:?}");
        assert_eq!(v.back_at, HashMap::from([("claude".to_string(), NOW + 660), ("codex".to_string(), NOW + 300)]));
        assert_eq!(f.next_change(&engines, NOW + 10, &ka), Some(NOW + 300));
        f.announce_resumed(NOW + 100, &mut emit);
        f.announce_resumed(NOW + 660, &mut emit);
        f.announce_resumed(NOW + 700, &mut emit);
        // An auth pause has no end of its own: only a passing probe lifts it.
        f.feed(&ran("codex", WorkerOutcome::AuthFailure { detail: "x".into() }, None), NOW + 700, &ka, &mut emit);
        assert_eq!(f.next_change(&engines, NOW + 700, &ka), None);
        f.announce_resumed(NOW + 99_999, &mut emit);
        f.feed(&EngineReport::LoginOk { engine: "codex".into() }, NOW + 800, &ka, &mut emit);
        f.announce_resumed(NOW + 800, &mut emit);
        let told: Vec<(String, String)> =
            events.iter().map(|e| (e.kind.clone(), e.engine.clone().unwrap_or_default())).collect();
        assert_eq!(told, vec![
            ("engine_paused".to_string(), "claude".to_string()),
            ("engine_resumed".to_string(), "claude".to_string()),
            ("engine_paused".to_string(), "codex".to_string()),
            ("engine_resumed".to_string(), "codex".to_string()),
        ]);
        assert!(events[0].reason.as_deref().is_some_and(|r| r.starts_with("rate-limited until")), "{:?}", events[0]);
    }

    fn paced_events(events: &[JudgeEvent]) -> Vec<(String, String, Option<String>, Option<u64>)> {
        events
            .iter()
            .filter(|e| e.kind == "engine_paced")
            .map(|e| (e.engine.clone().unwrap(), e.verdict.clone().unwrap(), e.reason.clone(), e.until))
            .collect()
    }

    #[test]
    fn usage_view_reports_live_readings() {
        let ka = KeepAlive::default();
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let mut f = SessionFleet::default();
        let mut emit = |_: JudgeEvent| {};
        let ran = |e: &str, o: WorkerOutcome, r: Option<RateLimitInfo>| EngineReport::Ran { engine: e.into(), outcome: Some(o), rate_limit: r };
        f.feed(&ran("claude", WorkerOutcome::Completed, Some(rl_info(0.4, Some(NOW + 300)))), NOW, &ka, &mut emit);
        assert_eq!(
            f.usage_view(&engines, NOW, &ka),
            vec![EngineUsage { engine: "claude".into(), fraction: 0.4, until: NOW + 300, observed_at: NOW }]
        );
        assert!(f.usage_view(&engines, NOW + 301, &ka).is_empty());
    }

    #[test]
    fn a_pacing_stop_is_told_once_with_its_reset_and_again_when_it_ends() {
        let ka = KeepAlive::default();
        let engines = vec!["claude".to_string()];
        let configured = caps(3, 3);
        let mut f = SessionFleet::default();
        let events = std::cell::RefCell::new(Vec::<JudgeEvent>::new());
        let mut emit = |e: JudgeEvent| events.borrow_mut().push(e);
        let ran = |e: &str, o: WorkerOutcome, r: Option<RateLimitInfo>| EngineReport::Ran { engine: e.into(), outcome: Some(o), rate_limit: r };
        f.feed(&ran("claude", WorkerOutcome::Completed, Some(rl_info(0.99, Some(NOW + 600)))), NOW, &ka, &mut emit);
        f.announce_pacing(&engines, &configured, NOW, &ka, &mut emit);
        assert_eq!(paced_events(&events.borrow()), vec![("claude".to_string(), "stopped".to_string(), Some("99%".to_string()), Some(NOW + 600))]);
        f.announce_pacing(&engines, &configured, NOW + 5, &ka, &mut emit);
        assert_eq!(events.borrow().len(), 1, "told once");
        f.feed(&ran("claude", WorkerOutcome::Completed, Some(rl_info(1.0, Some(NOW + 900)))), NOW + 6, &ka, &mut emit);
        f.announce_pacing(&engines, &configured, NOW + 6, &ka, &mut emit);
        assert_eq!(events.borrow().len(), 1, "a new reading in the same state is not told again");
        assert_eq!(
            f.pacing_view(&engines, &configured, NOW + 6, &ka),
            vec![EnginePacing { engine: "claude".into(), state: "stopped".into(), percent: 100, until: NOW + 900 }]
        );
        f.announce_pacing(&engines, &configured, NOW + 900, &ka, &mut emit);
        assert_eq!(events.borrow().len(), 2);
        let events = events.borrow();
        let last = &events[1];
        assert_eq!((last.kind.as_str(), last.engine.as_deref(), last.verdict.as_deref()), ("engine_paced", Some("claude"), Some("normal")));
        assert_eq!((last.reason.clone(), last.until), (None, None));
        assert!(f.pacing_view(&engines, &configured, NOW + 900, &ka).is_empty());
    }

    #[test]
    fn a_slow_down_is_told_only_when_it_changes_the_engines_cap() {
        let ka = KeepAlive::default();
        let engines = vec!["codex".to_string()];
        let ran = |e: &str, o: WorkerOutcome, r: Option<RateLimitInfo>| EngineReport::Ran { engine: e.into(), outcome: Some(o), rate_limit: r };
        let events = std::cell::RefCell::new(Vec::<JudgeEvent>::new());
        let mut emit = |e: JudgeEvent| events.borrow_mut().push(e);
        let mut f = SessionFleet::default();
        f.feed(&ran("codex", WorkerOutcome::Completed, Some(rl_info(0.85, Some(NOW + 600)))), NOW, &ka, &mut emit);
        f.announce_pacing(&engines, &caps(1, 1), NOW, &ka, &mut emit);
        assert!(events.borrow().is_empty(), "a cap of 1 is already the slowed cap");
        assert!(f.pacing_view(&engines, &caps(1, 1), NOW, &ka).is_empty());

        let mut f = SessionFleet::default();
        f.feed(&ran("codex", WorkerOutcome::Completed, Some(rl_info(0.85, Some(NOW + 600)))), NOW, &ka, &mut emit);
        f.announce_pacing(&engines, &caps(2, 2), NOW, &ka, &mut emit);
        assert_eq!(paced_events(&events.borrow()), vec![("codex".to_string(), "slowed".to_string(), Some("85%".to_string()), Some(NOW + 600))]);
        assert_eq!(
            f.pacing_view(&engines, &caps(2, 2), NOW, &ka),
            vec![EnginePacing { engine: "codex".into(), state: "slowed".into(), percent: 85, until: NOW + 600 }]
        );
        f.feed(&ran("codex", WorkerOutcome::Completed, Some(rl_info(0.96, Some(NOW + 600)))), NOW + 1, &ka, &mut emit);
        f.announce_pacing(&engines, &caps(2, 2), NOW + 1, &ka, &mut emit);
        let p = paced_events(&events.borrow());
        assert_eq!(p.len(), 2);
        assert_eq!(p[1].1, "stopped");
    }

    #[test]
    fn a_breaker_pause_and_a_pacing_stop_are_told_independently() {
        let ka = KeepAlive::default();
        let engines = vec!["claude".to_string()];
        let configured = caps(3, 3);
        let mut f = SessionFleet::default();
        let events = std::cell::RefCell::new(Vec::<JudgeEvent>::new());
        let mut emit = |e: JudgeEvent| events.borrow_mut().push(e);
        let limited = WorkerOutcome::RateLimited { resets_at: Some(NOW + 600) };
        let report = EngineReport::Ran { engine: "claude".into(), outcome: Some(limited), rate_limit: Some(rl_info(0.99, Some(NOW + 300))) };
        f.feed(&report, NOW, &ka, &mut emit);
        f.announce_pacing(&engines, &configured, NOW, &ka, &mut emit);
        f.announce_pacing(&engines, &configured, NOW + 1, &ka, &mut emit);
        let kinds: Vec<String> = events.borrow().iter().map(|e| e.kind.clone()).collect();
        assert_eq!(kinds, vec!["engine_paused", "engine_paced"]);
        assert_eq!(events.borrow()[1].verdict.as_deref(), Some("stopped"));
    }

    #[test]
    fn engine_paced_serializes_without_empty_fields() {
        let v = serde_json::to_value(JudgeEvent::engine_paced("claude", "normal", None, None)).unwrap();
        assert!(v.get("until").is_none() && v.get("reason").is_none(), "{v}");
        let v = serde_json::to_value(JudgeEvent::engine_paced("claude", "stopped", Some(99), Some(5))).unwrap();
        assert_eq!(v, serde_json::json!({"kind": "engine_paced", "engine": "claude", "verdict": "stopped", "reason": "99%", "until": 5}));
    }

    #[test]
    fn a_settings_login_ok_reaches_the_session_fleet_through_the_queue() {
        // C2 (Ruling R28): the Settings check pushes ok engines; the session
        // loop drains them into its own fleet, then announces the resume.
        let ka = KeepAlive::default();
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let mut f = SessionFleet::default();
        let mut events: Vec<JudgeEvent> = vec![];
        let mut emit = |e: JudgeEvent| events.push(e);
        let auth = |e: &str| EngineReport::Ran {
            engine: e.into(),
            outcome: Some(WorkerOutcome::AuthFailure { detail: "x".into() }),
            rate_limit: None,
        };
        f.feed(&auth("claude"), NOW, &ka, &mut emit);
        f.feed(&auth("codex"), NOW, &ka, &mut emit);
        let queue = LoginOkQueue::default();
        // A Settings check (another thread) found only codex ok.
        let settings = queue.clone();
        std::thread::spawn(move || settings.push_ok(&["codex".to_string()])).join().unwrap();
        queue.drain_into(&mut f);
        f.announce_resumed(NOW + 1, &mut emit);
        let c = f.caps(caps(3, 3), &engines, NOW + 1, &ka);
        assert_eq!(c.available, vec!["codex".to_string()], "only the engine found ok resumes");
        assert!(!f.fleet.available("claude", NOW + 99_999), "an ok for another engine leaves claude paused");
        assert_eq!(events.last().map(|e| (e.kind.as_str(), e.engine.as_deref())), Some(("engine_resumed", Some("codex"))));
        // Drained once: the queue is empty, so a later pause is not lifted by an old ok.
        f.feed(&auth("codex"), NOW + 2, &ka, &mut |_| {});
        queue.drain_into(&mut f);
        assert!(!f.fleet.available("codex", NOW + 3));
        // Start clears whatever a Settings check queued while no session ran.
        queue.push_ok(&["claude".to_string()]);
        queue.clear();
        queue.drain_into(&mut f);
        assert!(!f.fleet.available("claude", NOW + 3));
    }

    #[test]
    fn an_issues_summary_is_the_first_lines_cut_and_capped() {
        let s = |v: &[&str]| issues_summary(&v.iter().map(|x| x.to_string()).collect::<Vec<_>>());
        assert_eq!(s(&[]), "");
        assert_eq!(s(&["check `x` failed (exit 1):\nline 2\nline 3"]), "check `x` failed (exit 1)", "a trailing colon is dropped");
        assert_eq!(s(&["a", "b"]), "a; b");
        assert_eq!(s(&["a", "b", "c", "d", "e"]), "a; b; c and 2 more");
        let leave = format!("{}t1, t2", crate::baseline::LEAVE_ALONE_PREFIX);
        assert_eq!(s(&["a", &leave]), "a");
        assert_eq!(s(&[&leave]), "");
        let long = "é".repeat(200);
        let cut = s(&[&long]);
        assert_eq!(cut.chars().count(), 161);
        assert!(cut.ends_with('…') && cut.starts_with("ééé"));
        assert_eq!(s(&[&"x".repeat(160)]), "x".repeat(160));
        assert_eq!(s(&["  \nsecond"]), "second", "a blank first line is skipped");
        assert_eq!(s(&["Missing guard. Why: it crashes on null. Attempts: none"]), "Missing guard. Why - it crashes on null. Attempts - none");
    }

    #[test]
    fn an_issues_summary_shortens_a_long_check_command() {
        let s = |v: &[&str]| issues_summary(&v.iter().map(|x| x.to_string()).collect::<Vec<_>>());
        let a70 = "a".repeat(70);
        assert_eq!(s(&[&format!("check `{a70}` failed: boom\ntail")]), format!("check `{}…` failed: boom", "a".repeat(60)));
        let a60 = "a".repeat(60);
        assert_eq!(s(&[&format!("check `{a60}` failed: boom")]), format!("check `{a60}` failed: boom"));
        assert_eq!(s(&["not a check `x` line"]), "not a check `x` line");
        let open = format!("check `{a70}");
        assert_eq!(s(&[&open]), open);
        let e70 = "é".repeat(70);
        assert_eq!(s(&[&format!("check `{e70}` failed")]), format!("check `{}…` failed", "é".repeat(60)));
    }

    #[test]
    fn a_checks_stuck_label_names_the_check_once() {
        let b = |d: &str| blocker(BlockerKind::ChecksStuck, Step::Review, d);
        assert_eq!(blocker_label(&b("check `x` failed:\ntail")), "checks still failing: check `x` failed");
        assert_eq!(blocker_label(&b("")), "checks still failing");
        let long = blocker_label(&b(&format!("check `{}` failed:\nt", "a".repeat(70))));
        assert_eq!(long, format!("checks still failing: check `{}…` failed", "a".repeat(60)));
    }

    #[test]
    fn tried_list_counts_fix_rounds_then_attempts() {
        let mut l = sl("A", Phase::Ready, 0);
        assert!(tried_list(&l).is_empty());
        l.iter = 1;
        assert_eq!(tried_list(&l), vec!["1 fix round".to_string()]);
        l.iter = 3;
        l.attempts = vec!["a1".into(), "a2".into()];
        assert_eq!(tried_list(&l), vec!["3 fix rounds".to_string(), "a1".into(), "a2".into()]);
    }

    #[test]
    fn the_check_events_say_which_check() {
        let failed = JudgeEvent::checks_failed("S", &["check `go test` has new failures: a::b\ntail".to_string()]);
        assert_eq!((failed.kind.as_str(), failed.verdict.as_deref(), failed.reason.as_deref()),
            ("checks", Some("fail"), Some("check `go test` has new failures: a::b")));
        assert_eq!(JudgeEvent::checks_failed("S", &[]).reason, None);
        let cmds = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let passed = JudgeEvent::checks_passed("S", &cmds(&["swift test", "bash x.sh"]));
        assert_eq!((passed.kind.as_str(), passed.story.as_deref(), passed.reason.as_deref()),
            ("checks_passed", Some("S"), Some("`swift test`, `bash x.sh`")));
        assert_eq!(JudgeEvent::checks_passed("S", &cmds(&["a", "b", "c", "d"])).reason.as_deref(), Some("`a`, `b`, `c` and 1 more"));
    }

    #[test]
    fn engine_paused_and_resumed_events_serialize() {
        let v = serde_json::to_value(JudgeEvent::engine_paused("claude", "3 failures in 10 min")).unwrap();
        assert_eq!(v, serde_json::json!({"kind": "engine_paused", "engine": "claude", "reason": "3 failures in 10 min"}));
        let v = serde_json::to_value(JudgeEvent::engine_resumed("claude")).unwrap();
        assert_eq!(v, serde_json::json!({"kind": "engine_resumed", "engine": "claude"}));
    }

    #[test]
    fn read_only_runs_use_the_review_stall_limit() {
        let ka = KeepAlive::default();
        let l = read_only_limits(&ka);
        assert_eq!(l.stall, Some(std::time::Duration::from_secs(u64::from(ka.stall_mins_review) * 60)));
        assert_eq!(l.timeout, std::time::Duration::from_secs(u64::from(ka.run_timeout_mins) * 60));
    }

    #[test]
    fn review_and_judge_runs_that_do_not_start_are_classified_failures() {
        let root = tmp_repo("revfail");
        let fwt = crate::features::feature_worktree(&root, "f");
        crate::git::ensure_feature_branch(&root, "feature/f", "HEAD", &fwt).unwrap();
        let wt = story_worktree(&root, "S8");
        crate::git::create_worktree_from(&root, &wt, "agent/S8", "feature/f").unwrap();
        std::fs::write(wt.join("a.txt"), "x\n").unwrap();
        crate::git::RealGit.commit_all(&wt, "S8").unwrap();
        let mut story = feature_story(&root, "S8", "f", &[]);
        let file = root.join("S8.md");
        std::fs::write(&file, "---\nid: S8\ntitle: T\n---\nbody\n").unwrap();
        story.file = file.to_string_lossy().to_string();
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        let crashed = WorkerOutcome::Crashed { detail: "did not start: unknown engine: no-such-engine".into() };
        assert_eq!(steps.review(&story, "no-such-engine"), Err(crashed.clone()), "never a FAIL verdict");
        assert_eq!(steps.resolve(&story, &pending_stub(), "no-such-engine"), Err(crashed),
            "a Judge run that did not start is recovered, never a CannotDecide");
        assert_eq!(steps.take_run_health(&story), RunHealth::default(), "no run, no reading");
    }

    // ---- Part 1C Task 6: planning at Start and re-planning ----

    #[test]
    fn plan_events_carry_the_summary_and_lines() {
        let e = JudgeEvent::plan(&["build S-1 first".into(), "order: S-1, S-2".into()]);
        assert_eq!(e.kind, "plan");
        assert_eq!(e.reason.as_deref(), Some("build S-1 first\norder: S-1, S-2"));
        let r = JudgeEvent::plan_rejected("order: S-9 is not a story on the board");
        assert_eq!(r.kind, "plan_rejected");
        assert_eq!(r.reason.as_deref(), Some("order: S-9 is not a story on the board"));
    }

    #[test]
    fn a_replan_completion_only_feeds_the_fleet() {
        let board = Arc::new(Mutex::new(vec![sl("A", Phase::Ready, 0)]));
        let before = format!("{:?}", board.lock().unwrap());
        let steps: Arc<dyn RunSteps> = Arc::new(ScriptedSteps::new(vec![], vec![]));
        let mut inflight: HashMap<String, usize> = HashMap::from([("claude".to_string(), 1)]);
        let mut qc = 0usize;
        let mut events = vec![];
        let mut emit = |e: JudgeEvent| events.push(e);
        let limited = WorkerOutcome::RateLimited { resets_at: Some(99) };
        for (result, outcome) in [
            (Err(limited.clone()), limited),
            (Ok("{}".to_string()), WorkerOutcome::Completed),
        ] {
            let comp = Completion::Replan { engine: "claude".into(), result };
            let reports = reap(&board, comp, &mut inflight, &mut qc, &steps, &mut emit, &KeepAlive::default(), 0, &EngineView::default(), &caps(2, 3));
            assert_eq!(reports, vec![EngineReport::Ran { engine: "claude".into(), outcome: Some(outcome), rate_limit: None }]);
        }
        assert_eq!(inflight.get("claude"), Some(&1), "a planning call holds no story slot");
        assert_eq!(format!("{:?}", board.lock().unwrap()), before, "reap leaves the plan to the session loop");
        assert!(events.is_empty());
    }

    #[test]
    fn an_orchestrator_call_that_does_not_start_is_a_crash_charged_to_no_story() {
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        let dir = std::env::temp_dir();
        let got = steps.orchestrator_call("no-such-engine", &dir.to_string_lossy(), "plan");
        assert_eq!(got, Err(WorkerOutcome::Crashed { detail: "did not start: unknown engine: no-such-engine".into() }));
        assert!(steps.run_usd.lock().unwrap().is_empty(), "no story is charged");
        assert!(steps.run_health.lock().unwrap().is_empty());
    }

    // ---- Task 6 fix round 1: planning calls die with a Stop or the session ----

    fn plan_calls(registry: &crate::runtime::RunRegistry, cancel: &Arc<std::sync::atomic::AtomicBool>) -> PlanCalls {
        PlanCalls::new(registry.clone_handle(), "orchestrator:test-session".into(), cancel.clone())
    }

    #[test]
    fn a_planning_call_never_starts_after_a_hard_stop_or_the_session_end() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let registry = crate::runtime::RunRegistry::new();
        let cancel = Arc::new(AtomicBool::new(false));
        cancel.store(true, Ordering::SeqCst);
        let calls = plan_calls(&registry, &cancel);
        assert_eq!(calls.run(|_| panic!("spawned after a hard Stop")), Err(WorkerOutcome::Cancelled));
        assert!(!registry.is_running("orchestrator:test-session"), "its slot is released");
        let calls = plan_calls(&registry, &Arc::new(AtomicBool::new(false)));
        calls.close();
        assert_eq!(calls.run(|_| panic!("spawned after the session ended")), Err(WorkerOutcome::Cancelled));
        // A call that did not start through the session handle is a crash, as before.
        let fresh = plan_calls(&registry, &Arc::new(AtomicBool::new(false)));
        let got = orchestrator_call_with("no-such-engine", ".", "plan", &KeepAlive::default(),
            &Arc::new(Mutex::new(crate::engine::RunUsage::default())), &[], &fresh);
        assert_eq!(got, Err(WorkerOutcome::Crashed { detail: "did not start: unknown engine: no-such-engine".into() }));
    }

    #[cfg(unix)]
    #[test]
    fn a_running_planning_call_dies_on_a_hard_stop_and_at_the_session_end() {
        use std::os::unix::process::CommandExt;
        use std::sync::atomic::{AtomicBool, Ordering};
        for killer in ["hard stop", "session end"] {
            let registry = crate::runtime::RunRegistry::new();
            let cancel = Arc::new(AtomicBool::new(false));
            let calls = plan_calls(&registry, &cancel);
            let runner = calls.clone();
            let started = std::time::Instant::now();
            let call = std::thread::spawn(move || {
                runner.run(|on_spawn| {
                    let child = std::process::Command::new("sh").args(["-c", "sleep 30"]).process_group(0).spawn().unwrap();
                    let kh: crate::engine::KillHandle = Arc::new(Mutex::new(Some(child)));
                    on_spawn(kh.clone());
                    loop {
                        if let Ok(mut g) = kh.lock() {
                            match g.as_mut() {
                                None => return "killed",
                                Some(c) => {
                                    if let Ok(Some(_)) = c.try_wait() {
                                        return "exited";
                                    }
                                }
                            }
                        }
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                })
            });
            while !registry.is_running("orchestrator:test-session") {
                assert!(started.elapsed().as_secs() < 5, "the call never registered");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
            match killer {
                // What `stop_orchestration` does on a hard Stop.
                "hard stop" => {
                    cancel.store(true, Ordering::SeqCst);
                    registry.cancel_all();
                }
                _ => calls.close(),
            }
            assert_eq!(call.join().unwrap(), Ok("killed"), "{killer}");
            assert!(started.elapsed().as_secs() < 10, "{killer}: the child died at once");
            assert!(!registry.is_running("orchestrator:test-session"), "{killer}: slot released");
        }
    }

    // ---- Task 7 amendment (Ruling R13): Judge runs recover like any worker run ----

    fn asking(id: &str, author: &str) -> StoryLoop {
        let mut l = sl(id, Phase::AwaitingDecision(pending_stub()), 0);
        l.author = Some(author.into());
        l
    }

    fn spec_derived() -> crate::decision::JudgeDecision {
        crate::decision::JudgeDecision {
            answer: "do A".into(),
            basis: crate::decision::Basis::SpecDerived,
            rationale: "the spec says A".into(),
            debate: vec![],
        }
    }

    #[test]
    fn rate_limited_judge_waits_instead_of_parking() {
        let board = Arc::new(Mutex::new(vec![asking("A", "claude")]));
        // One Judge-eligible engine: codex (claude is the author).
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let mock = Arc::new(ScriptedSteps::new(vec![], vec![]));
        mock.resolves.lock().unwrap().push_back(Err(WorkerOutcome::RateLimited { resets_at: Some(NOW + 600) }));
        mock.resolves.lock().unwrap().push_back(Ok(spec_derived()));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let c = |t: u64| caps_at(t, &["claude", "codex"]);
        let mut events = vec![];

        round(&board, &engines, &c(NOW), &steps, &mut events);
        {
            let b = board.lock().unwrap();
            assert!(matches!(&b[0].phase, Phase::Waiting { step: Step::Resolve, until, .. } if *until == NOW + 660),
                "a rate-limited Judge waits until reset + 60: {:?}", b[0].phase);
            assert_eq!(b[0].decisions, 0, "a failed Judge run decides nothing");
            assert_eq!(b[0].retry, RetryState::default(), "a wait is free");
            assert_eq!(b[0].judge_pending, Some(pending_stub()), "the question is kept for the restart");
            assert_eq!(b[0].continuation, None, "a Judge restart hands the developer no note");
        }
        assert!(!events.iter().any(|e| e.kind == "parked" || e.kind == "decision"), "{:?}", kinds(&events));
        assert!(events.iter().any(|e| e.kind == "outcome" && e.role.as_deref() == Some("resolve")));

        round(&board, &engines, &c(NOW + 100), &steps, &mut events);
        assert_eq!(mock.calls(), vec!["resolve:A:codex"], "no Judge run before the reset");

        round(&board, &engines, &c(NOW + 700), &steps, &mut events);
        // I6: the continuation runs on the next tick, on a worker thread.
        round(&board, &engines, &c(NOW + 700), &steps, &mut events);
        assert_eq!(mock.calls(), vec!["resolve:A:codex", "resolve:A:codex", "author:A:claude"],
            "the Judge re-runs, decides, and the developer continues");
        let b = board.lock().unwrap();
        assert_eq!(b[0].phase, Phase::Authored, "never parked: {:?}", b[0].phase);
        assert_eq!(b[0].decisions, 1);
        assert_eq!(b[0].judge_pending, None);
        assert!(!events.iter().any(|e| e.kind == "parked"), "{:?}", kinds(&events));
    }

    #[test]
    fn crashed_judge_restarts_on_the_orchestrator_and_never_switches() {
        let board = Arc::new(Mutex::new(vec![asking("A", "claude")]));
        let engines = vec!["claude".to_string(), "codex".to_string(), "agy".to_string()];
        let mock = Arc::new(ScriptedSteps::new(vec![], vec![]));
        for _ in 0..2 {
            mock.resolves.lock().unwrap().push_back(Err(WorkerOutcome::Crashed { detail: "boom".into() }));
        }
        mock.resolves.lock().unwrap().push_back(Ok(spec_derived()));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let c = caps_at(NOW, &["claude", "codex", "agy"]);
        let mut events = vec![];
        for _ in 0..2 {
            round(&board, &engines, &c, &steps, &mut events);
        }
        {
            let b = board.lock().unwrap();
            assert!(matches!(&b[0].phase, Phase::Waiting { step: Step::Resolve, .. }), "{:?}", b[0].phase);
            // Spec §7: only the Orchestrator judges, so a crashed Judge restarts on it and never switches.
            assert_eq!(b[0].avoid_engine, None);
            assert_eq!(b[0].retry, RetryState { restarts: 2, ..Default::default() }, "two restarts, no switch");
            assert!(b[0].attempts[1].ends_with("resolve/codex: crashed: boom → restart 2"), "{:?}", b[0].attempts);
        }
        round(&board, &engines, &c, &steps, &mut events);
        round(&board, &engines, &c, &steps, &mut events); // I6: the continuation's own tick
        // Spec §7: every Judge run is the Orchestrator's (codex), never agy.
        assert_eq!(mock.calls(), vec![
            "resolve:A:codex", "resolve:A:codex", "resolve:A:codex", "author:A:claude",
        ], "the Judge is the Orchestrator every time");
        let b = board.lock().unwrap();
        assert_eq!(b[0].phase, Phase::Authored);
        assert_eq!(b[0].decisions, 1);
        assert_eq!(b[0].retry, RetryState::default(), "a completed Judge run resets retry");
        assert_eq!(b[0].avoid_engine, None);
        let conts = mock.continuations.lock().unwrap().clone();
        assert!(conts[0].as_deref().is_some_and(|c| c.contains("do A") && !c.contains("Do not start over")),
            "the developer gets the Judge's answer, not a Judge restart note: {conts:?}");
        drop(b);
        // A third crash in a row parks: there is no other Judge to switch to.
        let board = Arc::new(Mutex::new(vec![asking("A", "claude")]));
        let mock = Arc::new(ScriptedSteps::new(vec![], vec![]));
        for _ in 0..3 {
            mock.resolves.lock().unwrap().push_back(Err(WorkerOutcome::Crashed { detail: "boom".into() }));
        }
        let steps: Arc<dyn RunSteps> = mock.clone();
        for _ in 0..3 {
            round(&board, &engines, &c, &steps, &mut events);
        }
        assert!(matches!(&board.lock().unwrap()[0].phase, Phase::Parked(r) if r.starts_with("crashed: boom after 2 restarts")),
            "{:?}", board.lock().unwrap()[0].phase);
    }

    #[test]
    fn completed_judge_that_cannot_decide_with_no_options_parks() {
        let board = Arc::new(Mutex::new(vec![asking("A", "claude")]));
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let mock = Arc::new(ScriptedSteps::new(vec![], vec![])); // default: a completed CannotDecide
        let steps: Arc<dyn RunSteps> = mock.clone();
        let mut events = vec![];
        round(&board, &engines, &caps_at(NOW, &["claude", "codex"]), &steps, &mut events);
        let b = board.lock().unwrap();
        assert!(matches!(&b[0].phase, Phase::Parked(r) if r == "no ruling: the question offered no options"), "{:?}", b[0].phase);
        assert_eq!(mock.calls(), vec!["resolve:A:codex"]);
    }

    #[test]
    fn a_due_waiting_judge_goes_to_the_orchestrator() {
        let engines = vec!["claude".to_string(), "codex".to_string(), "agy".to_string()];
        let mut w = sl("W", Phase::Waiting { step: Step::Resolve, until: NOW, reason: "r".into() }, 0);
        w.author = Some("claude".into());
        w.avoid_engine = Some("codex".into());
        w.judge_pending = Some(pending_stub());
        // Spec §7: a Judge restart goes to the Orchestrator (codex), whatever `avoid_engine` says.
        assert_eq!(plan(&[w.clone()], &engines, &caps_at(NOW, &["claude", "codex", "agy"]), &HashMap::new(), 0),
            vec![Action::Resolve { story: "W".into(), judge: "codex".into() }]);
        let later = Caps { orchestrator: OrchestratorState::BackAt(NOW + 600), ..caps_at(NOW, &["claude", "agy"]) };
        // Spec §7/§6: no other engine stands in; while the Orchestrator is back later it waits, no halt.
        assert_eq!(plan(&[w.clone()], &engines, &later, &HashMap::new(), 0), vec![],
            "the Orchestrator is back later: keep waiting, and no halt");
        let mut early = w;
        early.phase = Phase::Waiting { step: Step::Resolve, until: NOW + 60, reason: "r".into() };
        assert_eq!(plan(&[early], &engines, &caps_at(NOW, &["claude", "codex", "agy"]), &HashMap::new(), 0), vec![],
            "not due yet");
    }

    // ---- Part 1B Task 8: per-story guardrails ----

    fn story_caps(max_secs: u64) -> Caps {
        let mut c = caps_at(NOW, &["claude", "codex"]);
        c.story_max_secs = max_secs;
        c
    }

    #[test]
    fn story_over_its_time_budget_parks_and_others_continue() {
        let mut a = sl("A", Phase::Authored, 0);
        a.spent_secs = 7200;
        let b = sl("B", Phase::Ready, 1);
        let board = Arc::new(Mutex::new(vec![a, b]));
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let mock = Arc::new(ScriptedSteps::new(vec![], vec![]));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let mut events = vec![];
        round(&board, &engines, &story_caps(7200), &steps, &mut events);
        let g = board.lock().unwrap();
        assert_eq!(g[0].phase, Phase::Parked("story time limit (120 min) reached".into()));
        assert_eq!(g[1].phase, Phase::Authored, "B ran: {:?}", g[1].phase);
        assert_eq!(mock.calls(), vec!["author:B:claude"], "A started nothing");
    }

    #[test]
    fn run_time_and_cost_are_charged_to_the_story_on_reap() {
        let board = Arc::new(Mutex::new(vec![sl("A", Phase::Authoring, 0)]));
        let steps: Arc<dyn RunSteps> = Arc::new(ScriptedSteps::new(vec![], vec![]));
        let mut inflight = HashMap::new();
        let mut qc = 0usize;
        let mut emit = |_e: JudgeEvent| {};
        let engines = vec!["claude".to_string()];
        let view = view_of(&engines, &caps_at(NOW, &["claude"]));
        reap(&board, Completion::Author {
            story: "A".into(), engine: "claude".into(), outcome: RunOutcome::Completed,
            stats: RunStats { secs: 90, usd: 0.25 }, signals_rate_limit: None,
        }, &mut inflight, &mut qc, &steps, &mut emit, &KeepAlive::default(), NOW, &view, &caps_at(NOW, &["claude"]));
        let g = board.lock().unwrap();
        assert_eq!((g[0].spent_secs, g[0].spent_usd), (90, 0.25));
    }

    #[test]
    fn waiting_time_does_not_count_against_the_story() {
        let mut a = sl("A", Phase::Waiting { step: Step::Author, until: NOW + 100_000, reason: "rate limit".into() }, 0);
        a.spent_secs = 60;
        let caps = story_caps(7200);
        // Hours of waiting add nothing: only run time is charged.
        let actions = plan(&[a.clone()], &["claude".to_string()], &Caps { now: NOW + 50_000, ..caps.clone() }, &HashMap::new(), 0);
        assert!(!actions.iter().any(|x| matches!(x, Action::Park { .. })), "{actions:?}");
        a.spent_secs = 7200;
        let actions = plan(&[a], &["claude".to_string()], &caps, &HashMap::new(), 0);
        assert!(actions.iter().any(|x| matches!(x, Action::Park { story, .. } if story == "A")), "{actions:?}");
    }

    #[test]
    fn story_time_limit_zero_is_off_and_usd_never_parks() {
        let mut a = sl("A", Phase::Authored, 0);
        a.spent_usd = 1000.0;
        a.spent_secs = 999_999;
        // A zero time limit is off, and spend is never a limit.
        let acts = plan(&[a.clone()], &["claude".to_string(), "codex".to_string()], &story_caps(0), &HashMap::new(), 0);
        assert!(!acts.iter().any(|x| matches!(x, Action::Park { .. })), "{acts:?}");
        let acts = plan(&[a], &["claude".to_string(), "codex".to_string()], &story_caps(3_600_000), &HashMap::new(), 0);
        assert!(!acts.iter().any(|x| matches!(x, Action::Park { .. })), "{acts:?}");
    }

    #[test]
    fn unsettled_files_leave_out_settled_stories() {
        let mut a = sl("A", Phase::Authoring, 0);
        a.file = "/p/A.md".into();
        let mut b = sl("B", Phase::InReview, 0);
        b.file = "/p/B.md".into();
        let mut c = sl("C", Phase::Parked("x".into()), 0);
        c.file = "/p/C.md".into();
        let mut d = sl("D", Phase::Ready, 0);
        d.file = "/p/D.md".into();
        assert_eq!(unsettled_files(&[a, b, c, d]), vec!["/p/A.md", "/p/D.md"]);
    }

    #[test]
    fn in_flight_story_is_not_parked_by_a_limit() {
        let mut a = sl("A", Phase::Authoring, 0);
        a.spent_secs = 99_999;
        let acts = plan(&[a], &["claude".to_string()], &story_caps(60), &HashMap::new(), 0);
        assert!(!acts.iter().any(|x| matches!(x, Action::Park { .. })), "{acts:?}");
    }

    #[test]
    fn judge_run_cost_counts_toward_its_story_once() {
        let board = Arc::new(Mutex::new(vec![asking("A", "claude")]));
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let mut m = ScriptedSteps::new(vec![], vec![]);
        m.cost_per_run = 0.4;
        let mock = Arc::new(m);
        mock.resolves.lock().unwrap().push_back(Ok(spec_derived()));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let mut events = vec![];
        round(&board, &engines, &caps_at(NOW, &["claude", "codex"]), &steps, &mut events);
        round(&board, &engines, &caps_at(NOW, &["claude", "codex"]), &steps, &mut events); // I6: the continuation's own tick
        assert_eq!(mock.calls(), vec!["resolve:A:codex", "author:A:claude"]);
        let g = board.lock().unwrap();
        assert!((g[0].spent_usd - 0.8).abs() < 1e-9, "judge 0.4 + continuation 0.4, each once: {}", g[0].spent_usd);
        assert!(mock.usd.lock().unwrap().is_empty(), "nothing is left to leak into a later run");
    }

    #[test]
    fn panicked_run_does_not_leak_its_cost_into_the_next_run() {
        struct Panicky(ScriptedSteps);
        impl RunSteps for Panicky {
            fn take_run_usd(&self, s: &StoryLoop) -> f64 { self.0.take_run_usd(s) }
            fn author(&self, s: &StoryLoop) -> RunOutcome {
                self.0.note_cost(&s.id);
                panic!("boom");
            }
            fn review(&self, s: &StoryLoop, r: &str) -> Result<Verdict, WorkerOutcome> { self.0.review(s, r) }
            fn fix(&self, s: &StoryLoop) -> RunOutcome { self.0.fix(s) }
            fn qc(&self, s: &StoryLoop) -> QcOutcome { self.0.qc(s) }
            fn finalize(&self, s: &StoryLoop, f: bool) -> Result<(), String> { self.0.finalize(s, f) }
            fn resolve(&self, s: &StoryLoop, p: &crate::decision::PendingDecision, j: &str)
                -> Result<crate::decision::JudgeDecision, WorkerOutcome> { self.0.resolve(s, p, j) }
            fn log_decision(&self, s: &StoryLoop, q: &str, a: &str, b: &crate::decision::Basis, f: bool, d: &[String]) {
                self.0.log_decision(s, q, a, b, f, d)
            }
            fn consult(&self, s: &StoryLoop, b: &Blocker, e: &str) -> Result<Result<Intervention, Vec<String>>, WorkerOutcome> {
                self.0.consult(s, b, e)
            }
        }
        let mut inner = ScriptedSteps::new(vec![], vec![]);
        inner.cost_per_run = 0.5;
        let steps: Arc<dyn RunSteps> = Arc::new(Panicky(inner));
        let (tx, rx) = std::sync::mpsc::channel();
        spawn_author_run(&steps, &tx, sl("A", Phase::Authoring, 0), "claude".into());
        let Completion::Author { stats, .. } = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap() else { panic!() };
        assert!((stats.usd - 0.5).abs() < 1e-9, "the panicked run's cost is attributed to it: {stats:?}");
        assert_eq!(steps.take_run_usd(&sl("A", Phase::Ready, 0)), 0.0, "nothing left over");
    }

    // ---- Task 10: a machine that can't run checks holds only that component ----

    fn cant_run(component: &str) -> RunOutcome {
        RunOutcome::CantRun { component: component.into(), reason: format!("`go test` can't run on this machine: {component}") }
    }

    fn held(id: &str, component: &str) -> StoryLoop {
        let mut l = sl(id, Phase::MachineHeld { component: component.into(), reason: "no go".into() }, 0);
        l.components = vec![component.into()];
        l.author = Some("claude".into());
        l
    }

    fn in_component(mut l: StoryLoop, components: &[&str]) -> StoryLoop {
        l.components = components.iter().map(|c| c.to_string()).collect();
        l
    }

    /// Reap `comps` in order onto `board`; the events and engine reports.
    fn reap_all(board: &Arc<Mutex<Vec<StoryLoop>>>, comps: Vec<Completion>) -> (Vec<JudgeEvent>, Vec<EngineReport>) {
        let steps: Arc<dyn RunSteps> = Arc::new(ScriptedSteps::new(vec![], vec![]));
        let mut inflight: HashMap<String, usize> = HashMap::new();
        let mut qc_inflight = 0usize;
        let mut events = Vec::new();
        let mut reports = Vec::new();
        for c in comps {
            let mut emit = |e: JudgeEvent| events.push(e);
            reports.extend(reap(board, c, &mut inflight, &mut qc_inflight, &steps, &mut emit,
                &KeepAlive::default(), NOW, &EngineView::default(), &caps(2, 3)));
        }
        (events, reports)
    }

    fn fix_done(story: &str, outcome: RunOutcome) -> Completion {
        Completion::Fix { story: story.into(), engine: "claude".into(), outcome, stats: RunStats::default(), signals_rate_limit: None }
    }

    fn author_done(story: &str, outcome: RunOutcome) -> Completion {
        Completion::Author { story: story.into(), engine: "claude".into(), outcome, stats: RunStats::default(), signals_rate_limit: None }
    }

    #[test]
    fn cant_run_holds_the_story_without_spending_a_fix_round_or_retry() {
        let retry = RetryState { restarts: 1, switches: 1, login_rechecked: true, offline_waits: 0 };
        let mut f = sl("F", Phase::Fixing, 0);
        f.iter = 2;
        f.author = Some("claude".into());
        f.retry = retry.clone();
        f.avoid_engine = Some("codex".into());
        f.fix_issues = vec!["check `go test` failed".into()];
        let mut a = sl("A", Phase::Authoring, 1);
        a.author = Some("claude".into());
        a.retry = retry.clone();
        a.continuation = Some("the Judge's answer".into());
        let board = Arc::new(Mutex::new(vec![f, a]));

        let (_events, reports) = reap_all(&board, vec![fix_done("F", cant_run("cmp")), author_done("A", cant_run("cmp"))]);

        let b = board.lock().unwrap();
        let reason = "`go test` can't run on this machine: cmp".to_string();
        assert_eq!(b[0].phase, Phase::MachineHeld { component: "cmp".into(), reason: reason.clone() });
        assert_eq!(b[0].iter, 1, "the fix round is refunded");
        assert_eq!(b[0].retry, retry, "retry is untouched");
        assert_eq!(b[0].avoid_engine.as_deref(), Some("codex"), "avoid_engine is untouched");
        assert_eq!(b[0].fix_issues, vec!["check `go test` failed".to_string()], "the fix's issues are kept");
        assert_eq!(b[1].phase, Phase::MachineHeld { component: "cmp".into(), reason });
        assert_eq!(b[1].iter, 0, "an author step spent no round to refund");
        assert_eq!(b[1].retry, retry);
        assert_eq!(b[1].continuation.as_deref(), Some("the Judge's answer"), "what the run consumed is kept for the resume");
        // The engine is fine: the fleet sees a completed run, never a failure.
        assert_eq!(reports, vec![
            EngineReport::Ran { engine: "claude".into(), outcome: Some(WorkerOutcome::Completed), rate_limit: None },
            EngineReport::Ran { engine: "claude".into(), outcome: Some(WorkerOutcome::Completed), rate_limit: None },
        ]);
    }

    #[test]
    fn a_held_component_starts_no_author_or_fix_but_other_components_continue() {
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let mut c = caps(8, 3);
        c.now = NOW;
        c.available = engines.clone();
        let failed = |id: &str, comps: &[&str]| {
            let mut l = in_component(sl(id, Phase::Reviewed(Verdict::Fail(vec!["x".into()])), 0), comps);
            l.author = Some("claude".into());
            l
        };
        let waiting = |id: &str, step: Step| {
            let mut l = in_component(sl(id, Phase::Waiting { step, until: NOW, reason: "r".into() }, 0), &["cmp"]);
            l.author = Some("claude".into());
            l.judge_pending = Some(pending_stub());
            l
        };
        let mut authored = in_component(authored_by("REV", "claude"), &["cmp"]);
        authored.order = 9;
        let mut awaiting = in_component(sl("RES", Phase::AwaitingDecision(pending_stub()), 0), &["cmp"]);
        awaiting.author = Some("claude".into());
        let board = vec![
            held("H", "cmp"),
            in_component(sl("R_CMP", Phase::Ready, 1), &["cmp"]),
            in_component(sl("R_PATH", Phase::Ready, 2), &["/repos/cmp"]),
            in_component(sl("R_BOTH", Phase::Ready, 3), &["api", "cmp"]),
            failed("F_CMP", &["cmp"]),
            waiting("WA_CMP", Step::Author),
            waiting("WF_CMP", Step::Fix),
            // Steps that run no checks still go ahead for the held component.
            authored,
            awaiting,
            in_component(sl("FIN", Phase::Reviewed(Verdict::Pass), 0), &["cmp"]),
            waiting("WR_CMP", Step::Review),
            waiting("WJ_CMP", Step::Resolve),
            // Another component carries on.
            in_component(sl("R_API", Phase::Ready, 4), &["api"]),
            failed("F_API", &["api"]),
        ];
        let actions = plan(&board, &engines, &c, &HashMap::new(), 0);
        let mut started: Vec<&str> = actions.iter().filter_map(|a| match a {
            Action::Dispatch { story, .. } | Action::Fix { story, .. } => Some(story.as_str()),
            _ => None,
        }).collect();
        started.sort();
        assert_eq!(started, vec!["F_API", "R_API"], "only the free component starts authors or fixes: {actions:?}");
        let mut others: Vec<&str> = actions.iter().filter_map(|a| match a {
            Action::Review { story, .. } | Action::Resolve { story, .. } | Action::Finalize { story, .. } => Some(story.as_str()),
            _ => None,
        }).collect();
        others.sort();
        assert_eq!(others, vec!["FIN", "RES", "REV", "WJ_CMP", "WR_CMP"], "{actions:?}");
        assert!(!actions.iter().any(|a| matches!(a, Action::Park { .. } | Action::Halt { .. })), "{actions:?}");
    }

    #[test]
    fn held_stories_halt_machine_not_ready_not_drained() {
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let c = caps_at(NOW, &["claude", "codex"]);
        let not_ready = vec![Action::Halt { reason: HaltReason::MachineNotReady }];
        assert_eq!(plan(&[held("H", "cmp")], &engines, &c, &HashMap::new(), 0), not_ready);
        // A dependent stays blocked: neither dispatched nor parked.
        let mut dep = sl("D", Phase::Ready, 1);
        dep.depends_on = vec!["H".into()];
        dep.components = vec!["api".into()];
        assert_eq!(plan(&[held("H", "cmp"), dep], &engines, &c, &HashMap::new(), 0), not_ready);
        // A wait whose step would run checks in the held component keeps nothing alive.
        let mut w = sl("W", Phase::Waiting { step: Step::Fix, until: NOW + 600, reason: "r".into() }, 1);
        w.author = Some("claude".into());
        assert_eq!(plan(&[held("H", "cmp"), w], &engines, &c, &HashMap::new(), 0), not_ready);
        // A held story that reached its time limit is held, not parked.
        let mut over = held("H", "cmp");
        over.spent_secs = 7200;
        let mut limited = c.clone();
        limited.story_max_secs = 60;
        assert_eq!(plan(&[over], &engines, &limited, &HashMap::new(), 0), not_ready);
        // Other work still runs first; a user's stop and a plain drain keep their reasons.
        assert!(matches!(plan(&[held("H", "cmp"), in_component(sl("R", Phase::Ready, 1), &["api"])], &engines, &c, &HashMap::new(), 0)[..],
            [Action::Dispatch { .. }]));
        let mut halting = c.clone();
        halting.halting = true;
        assert_eq!(plan(&[held("H", "cmp")], &engines, &halting, &HashMap::new(), 0),
            vec![Action::Halt { reason: HaltReason::Stopped }]);
        assert_eq!(plan(&[sl("I", Phase::InReview, 0)], &engines, &c, &HashMap::new(), 0),
            vec![Action::Halt { reason: HaltReason::Drained }]);
        // The session ends with the halt reason the UI renders.
        let board = Arc::new(Mutex::new(vec![held("H", "cmp")]));
        let steps: Arc<dyn RunSteps> = Arc::new(ScriptedSteps::new(vec![], vec![]));
        let mut events = vec![];
        assert_eq!(round(&board, &engines, &c, &steps, &mut events), SessionMode::Stopped);
        let halt = events.iter().find(|e| e.kind == "halt").expect("a halt event");
        assert_eq!(halt.reason.as_deref(), Some("machine_not_ready"));
    }

    #[test]
    fn machine_paused_is_emitted_once_per_component() {
        let mut fixing = sl("B", Phase::Fixing, 1);
        fixing.iter = 1;
        fixing.author = Some("claude".into());
        let authoring = |id: &str, comp: &str| {
            let mut l = in_component(sl(id, Phase::Authoring, 0), &[comp]);
            l.author = Some("claude".into());
            l
        };
        let board = Arc::new(Mutex::new(vec![authoring("A", "cmp"), fixing, authoring("C", "api")]));
        let (events, _) = reap_all(&board, vec![
            author_done("A", cant_run("cmp")),
            fix_done("B", cant_run("cmp")),
            author_done("C", cant_run("api")),
        ]);
        let paused: Vec<serde_json::Value> = events.iter()
            .filter(|e| e.kind == "machine_paused")
            .map(|e| serde_json::to_value(e).unwrap())
            .collect();
        assert_eq!(paused, vec![
            serde_json::json!({"kind": "machine_paused", "component": "cmp", "reason": "`go test` can't run on this machine: cmp"}),
            serde_json::json!({"kind": "machine_paused", "component": "api", "reason": "`go test` can't run on this machine: api"}),
        ]);
        let b = board.lock().unwrap();
        assert!(b.iter().all(|l| matches!(l.phase, Phase::MachineHeld { .. })), "every one is held");
        assert_eq!(held_components(&b), HashSet::from(["cmp".to_string(), "api".to_string()]));
    }

    #[test]
    fn a_held_story_is_not_engine_health_blocked() {
        let engines = vec!["claude".to_string(), "codex".to_string()];
        // Every engine is paused: a story that could run would make the session idle.
        let down = caps_at(NOW, &[]);
        let ready_api = in_component(sl("R", Phase::Ready, 1), &["api"]);
        assert_eq!(plan(&[ready_api], &engines, &down, &HashMap::new(), 0), vec![], "control: idles for the engines");
        let ready_cmp = in_component(sl("R", Phase::Ready, 1), &["cmp"]);
        let mut fail_cmp = in_component(sl("F", Phase::Reviewed(Verdict::Fail(vec!["x".into()])), 2), &["cmp"]);
        fail_cmp.author = Some("claude".into());
        let board = vec![held("H", "cmp"), ready_cmp, fail_cmp];
        for l in &board {
            assert_eq!(step_engines(l, &board, &engines, &down), None, "{} needs no engine now", l.id);
        }
        assert!(!blocked_on_engine_health(&board, &engines, &down));
        assert_eq!(plan(&board, &engines, &down, &HashMap::new(), 0),
            vec![Action::Halt { reason: HaltReason::MachineNotReady }], "the machine, not the engines, holds it");
    }

    // ---- Task 10 fix round 1 ----

    #[test]
    fn component_key_is_the_folder_name_of_an_entry_or_root() {
        assert_eq!(component_key("cmp"), "cmp");
        assert_eq!(component_key("  /repos/cmp/ "), "cmp");
        assert_eq!(component_key("/repos/cmp"), "cmp");
        assert_eq!(component_key("cmp/"), "cmp");
    }

    #[test]
    fn a_hold_matches_a_component_spelled_as_a_path_or_a_folder() {
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let c = caps_at(NOW, &["claude", "codex"]);
        let starts = |board: &[StoryLoop]| plan(board, &engines, &c, &HashMap::new(), 0)
            .iter()
            .any(|a| matches!(a, Action::Dispatch { .. }));
        // Held as a root path; the story names the folder.
        assert!(!starts(&[held("H", "/repos/cmp/"), in_component(sl("R", Phase::Ready, 1), &["cmp"])]));
        // Held as a folder name; the story names the root path.
        assert!(!starts(&[held("H", "cmp"), in_component(sl("R", Phase::Ready, 1), &["/repos/cmp"])]));
        // Control: another folder is free.
        assert!(starts(&[held("H", "/repos/cmp"), in_component(sl("R", Phase::Ready, 1), &["/repos/api"])]));
    }

    #[test]
    fn machine_paused_dedupes_differing_spellings_of_one_component() {
        let authoring = |id: &str| {
            let mut l = sl(id, Phase::Authoring, 0);
            l.author = Some("claude".into());
            l
        };
        let board = Arc::new(Mutex::new(vec![authoring("A"), authoring("B")]));
        let (events, _) = reap_all(&board, vec![
            author_done("A", cant_run("/repos/cmp")),
            author_done("B", cant_run("cmp")),
        ]);
        assert_eq!(events.iter().filter(|e| e.kind == "machine_paused").count(), 1, "{:?}", kinds(&events));
        assert_eq!(held_components(&board.lock().unwrap()), HashSet::from(["cmp".to_string()]));
    }

    #[test]
    fn a_restarted_fix_that_cant_run_refunds_its_round_exactly_once() {
        // Round 1 is bumped when the fix is first dispatched; the restart from
        // `Waiting { Fix }` is the same round (no bump); the hold refunds it once.
        let mut f = in_component(sl("F", Phase::Reviewed(Verdict::Fail(vec!["x".into()])), 0), &["cmp"]);
        f.author = Some("claude".into());
        let board = Arc::new(Mutex::new(vec![f]));
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let steps: Arc<dyn RunSteps> = Arc::new(ScriptedSteps::new(vec![], vec![
            RunOutcome::Interrupted(WorkerOutcome::Stalled { silent_secs: 1500 }),
            cant_run("cmp"),
        ]));
        let c = caps_at(NOW, &["claude", "codex"]);
        let mut events = vec![];
        round(&board, &engines, &c, &steps, &mut events);
        {
            let b = board.lock().unwrap();
            assert!(matches!(b[0].phase, Phase::Waiting { step: Step::Fix, .. }), "{:?}", b[0].phase);
            assert_eq!(b[0].iter, 1, "the round was spent at dispatch");
        }
        round(&board, &engines, &c, &steps, &mut events);
        let b = board.lock().unwrap();
        assert!(matches!(b[0].phase, Phase::MachineHeld { .. }), "{:?}", b[0].phase);
        assert_eq!(b[0].iter, 0, "the one round it spent is refunded, no more");
        assert_eq!(b[0].fix_issues, vec!["x".to_string()]);
    }

    #[test]
    fn with_no_held_story_a_stuck_failed_story_drains() {
        // Holds are session-scoped to `MachineHeld` stories: a story in a
        // component that would be held, with no held story on the board, is
        // judged as ever.
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let c = caps_at(NOW, &["claude", "codex"]);
        let failed = |author: &str| {
            let mut l = in_component(sl("F", Phase::Reviewed(Verdict::Fail(vec!["x".into()])), 1), &["cmp"]);
            l.author = Some(author.into());
            l
        };
        // Its author engine is no longer configured: nothing can fix it.
        assert_eq!(plan(&[failed("gone")], &engines, &c, &HashMap::new(), 0),
            vec![Action::Halt { reason: HaltReason::Drained }]);
        assert_eq!(plan(&[failed("claude")], &engines, &c, &HashMap::new(), 0),
            vec![Action::Fix { story: "F".into(), author: "claude".into() }], "no hold, so it is fixed");
        assert_eq!(plan(&[held("H", "cmp"), failed("gone")], &engines, &c, &HashMap::new(), 0),
            vec![Action::Halt { reason: HaltReason::MachineNotReady }]);
    }

    // ---- Task 13 (F2): the author's SCOPE: justification and the Judge's keep/remove ----

    const SCOPE_ISSUE: &str = "[scope] edits cmd/prod-sql/build.go archive classifier";
    const SCOPE_WHY: &str = "the export reads v2 archives";
    /// `SCOPE_ISSUE` as the decision and the record carry it: the reviewer's
    /// words, untagged (Ruling R13a).
    const SCOPE_CORE: &str = "edits cmd/prod-sql/build.go archive classifier";

    fn justified_output() -> String {
        format!("Kept the classifier.\nSCOPE:\nfinding: {SCOPE_ISSUE}\nwhy: {SCOPE_WHY}\n")
    }

    fn scope_pending() -> crate::decision::PendingDecision {
        crate::scope::scope_decision(&crate::scope::ScopeJustification { finding: SCOPE_CORE.into(), why: SCOPE_WHY.into() })
    }

    fn no_record() -> crate::scope::ScopeRecord {
        panic!("the scope record must not be read here")
    }

    fn judged(answer: &str, basis: crate::decision::Basis) -> crate::decision::JudgeDecision {
        crate::decision::JudgeDecision { answer: answer.into(), basis, rationale: "r".into(), debate: vec![] }
    }

    /// A story awaiting the Judge's keep/remove on `SCOPE_ISSUE`, after fix round 1.
    fn awaiting_scope_ruling() -> StoryLoop {
        let mut l = sl("S", Phase::AwaitingDecision(scope_pending()), 0);
        l.author = Some("claude".into());
        l.iter = 1;
        l.retry = RetryState { restarts: 1, ..Default::default() };
        l
    }

    fn scope_events(events: &[JudgeEvent]) -> Vec<(Option<String>, Option<String>, Option<String>)> {
        events.iter().filter(|e| e.kind == "scope").map(|e| (e.story.clone(), e.verdict.clone(), e.reason.clone())).collect()
    }

    #[test]
    fn fix_prompt_adds_the_scope_note_and_contract() {
        let dir = std::env::temp_dir().join(format!("mezkaa_fixscope_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("s.md");
        std::fs::write(&f, "---\nid: S1\ntitle: T\n---\nbody").unwrap();
        let parsed = crate::stories::parse_story_file(&f).unwrap();
        let issues = vec![
            SCOPE_ISSUE.to_string(),
            "missing test for the export".to_string(),
            "[scope] rewrites prod config".to_string(),
            format!("{}old_a", crate::baseline::LEAVE_ALONE_PREFIX),
        ];
        let p = build_fix_prompt(&parsed, &issues, None);
        let note = crate::scope::SCOPE_FIX_NOTE;
        assert!(p.contains(&format!("- {SCOPE_ISSUE}\n  {note}")), "{p}");
        assert!(p.contains(&format!("- [scope] rewrites prod config\n  {note}")), "{p}");
        assert!(p.contains("- missing test for the export\n"), "{p}");
        assert_eq!(p.matches(note).count(), 2, "one note per scope issue");
        assert_eq!(p.matches(crate::scope::SCOPE_CONTRACT).count(), 1, "the contract once");
        assert!(p.contains("## Already failing before your change"), "the leave-alone section still works");
        assert!(p.find(crate::scope::SCOPE_CONTRACT) < p.find("NEEDS_DECISION:"));
        let plain = build_fix_prompt(&parsed, &["missing test for the export".to_string()], None);
        assert!(!plain.contains(note) && !plain.contains(crate::scope::SCOPE_CONTRACT), "no scope issue, no scope text");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_justified_scope_finding_goes_to_the_judge_as_a_keep_remove_decision() {
        let issues = vec![SCOPE_ISSUE.to_string(), "missing test".to_string()];
        let o = justified_outcome(RunOutcome::Completed, &justified_output(), &issues, crate::scope::ScopeRecord::default);
        assert_eq!(o, RunOutcome::Question(scope_pending()));
        let RunOutcome::Question(p) = &o else { unreachable!() };
        assert_eq!(p.options, vec![format!("A: keep — {SCOPE_WHY}"), "B: remove".to_string()]);
        assert_eq!(p.scope_finding.as_deref(), Some(SCOPE_CORE));
        // An author run is handed no scope issues: its output is never read for one.
        assert_eq!(justified_outcome(RunOutcome::Completed, &justified_output(), &[], no_record), RunOutcome::Completed);
        // No justification: the record is not read either.
        assert_eq!(justified_outcome(RunOutcome::Completed, "removed it", &issues, no_record), RunOutcome::Completed);

        // Through the existing decision path: AwaitingDecision, then a Judge
        // that is not the author.
        let mut f = sl("S", Phase::Fixing, 0);
        f.author = Some("claude".into());
        f.iter = 1;
        let board = Arc::new(Mutex::new(vec![f]));
        let (events, _) = reap_all(&board, vec![fix_done("S", o.clone())]);
        let b = board.lock().unwrap().clone();
        assert_eq!(b[0].phase, Phase::AwaitingDecision(scope_pending()));
        assert!(!events.iter().any(|e| e.kind == "parked"), "{:?}", kinds(&events));
        let acts = plan(&b, &["claude".into(), "codex".into()], &caps_at(NOW, &["claude", "codex"]), &HashMap::new(), 0);
        assert!(acts.contains(&Action::Resolve { story: "S".into(), judge: "codex".into() }), "{acts:?}");
    }

    #[test]
    fn judge_keep_records_it_and_returns_to_review() {
        let board = Arc::new(Mutex::new(vec![awaiting_scope_ruling()]));
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let mock = Arc::new(ScriptedSteps::new(vec![], vec![]));
        mock.resolves.lock().unwrap().push_back(Ok(judged(&format!("A: keep — {SCOPE_WHY}"), crate::decision::Basis::SpecDerived)));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let c = caps_at(NOW, &["claude", "codex"]);
        let mut events = vec![];

        round(&board, &engines, &c, &steps, &mut events);
        assert_eq!(*mock.scopes.lock().unwrap(), vec![format!("keep:S:{SCOPE_CORE}:{SCOPE_WHY}")]);
        {
            let b = board.lock().unwrap();
            assert_eq!(b[0].phase, Phase::Authored, "kept: back to review");
            assert_eq!(b[0].continuation, None, "a scope ruling hands the developer no continuation");
            assert_eq!(b[0].decisions, 1);
            assert_eq!(b[0].retry, RetryState::default());
            assert_eq!(b[0].judge_pending, None);
            assert_eq!(b[0].iter, 1, "no fix round spent");
        }
        assert_eq!(scope_events(&events), vec![(Some("S".into()), Some("keep".into()), Some(SCOPE_CORE.into()))]);

        round(&board, &engines, &c, &steps, &mut events);
        assert_eq!(mock.calls(), vec!["resolve:S:codex", "review:S:codex"], "re-reviewed; no author or fix run");
    }

    #[test]
    fn judge_remove_schedules_a_fix_that_must_remove() {
        let board = Arc::new(Mutex::new(vec![awaiting_scope_ruling()]));
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let mock = Arc::new(ScriptedSteps::new(vec![], vec![]));
        mock.resolves.lock().unwrap().push_back(Ok(judged("B: remove", crate::decision::Basis::SpecDerived)));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let c = caps_at(NOW, &["claude", "codex"]);
        let mut events = vec![];

        round(&board, &engines, &c, &steps, &mut events);
        assert_eq!(*mock.scopes.lock().unwrap(), vec![format!("remove:S:{SCOPE_CORE}:{SCOPE_WHY}")]);
        let must_remove = "[scope] edits cmd/prod-sql/build.go archive classifier — the Judge ruled: remove this change; do not justify it again".to_string();
        {
            let b = board.lock().unwrap();
            assert_eq!(b[0].phase, Phase::Reviewed(Verdict::Fail(vec![must_remove.clone()])));
            assert_eq!(b[0].continuation, None);
            assert_eq!(b[0].decisions, 1);
            assert_eq!(b[0].retry, RetryState::default());
            assert_eq!(b[0].judge_pending, None);
        }
        assert_eq!(scope_events(&events), vec![(Some("S".into()), Some("remove".into()), Some(SCOPE_CORE.into()))]);

        // A normal fix round, handed the must-remove issue.
        round(&board, &engines, &c, &steps, &mut events);
        assert_eq!(mock.calls(), vec!["resolve:S:codex", "fix:S:claude"]);
        assert_eq!(*mock.fix_issues_seen.lock().unwrap(), vec![vec![must_remove.clone()]]);
        assert_eq!(board.lock().unwrap()[0].iter, 2, "it spends a fix round");

        // Under the iteration cap like any fix round.
        let mut capped = awaiting_scope_ruling();
        capped.phase = Phase::Reviewed(Verdict::Fail(vec![must_remove]));
        capped.iter = 3;
        // Spec §5.3: with the repair budget spent (else the Orchestrator is consulted first), it parks.
        let spent = Caps { max_repairs: 0, ..caps_at(NOW, &["claude", "codex"]) };
        let acts = plan(&[capped], &engines, &spent, &HashMap::new(), 0);
        assert!(acts.iter().any(|a| matches!(a, Action::Park { reason, .. } if reason.contains("after 3 fix rounds"))), "{acts:?}");
    }

    #[test]
    fn a_second_justification_after_remove_parks() {
        let must_remove = format!("{SCOPE_ISSUE}{}", crate::scope::REMOVE_RULING);
        let rec = crate::scope::ScopeRecord { kept: vec![], removed: vec![SCOPE_CORE.into()] };
        let reason = format!("second SCOPE justification for a change the Judge ruled remove: {SCOPE_CORE}");
        // The author justifies the same change again, as the reviewer wrote it.
        let o = justified_outcome(RunOutcome::Completed, &justified_output(), &[must_remove.clone()], || rec.clone());
        assert_eq!(o, RunOutcome::Park(reason.clone()));
        // Or quoting the must-remove issue itself.
        let quoted = format!("SCOPE:\nfinding: {must_remove}\nwhy: still needed\n");
        assert!(matches!(justified_outcome(RunOutcome::Completed, &quoted, &[must_remove.clone()], || rec.clone()), RunOutcome::Park(_)));
        // A repeat parks even behind a justification that would route.
        let both = format!("SCOPE:\nfinding: [scope] rewrites prod config\nwhy: w\n\n{}", justified_output());
        let issues = vec!["[scope] rewrites prod config".to_string(), must_remove.clone()];
        assert_eq!(justified_outcome(RunOutcome::Completed, &both, &issues, || rec.clone()), RunOutcome::Park(reason.clone()));

        // `settle_edit_run` parks it: status, `parked` event, a completed engine run.
        let mut f = sl("S", Phase::Fixing, 0);
        f.author = Some("claude".into());
        f.iter = 2;
        let board = Arc::new(Mutex::new(vec![f]));
        let (events, reports) = reap_all(&board, vec![fix_done("S", o)]);
        assert_eq!(board.lock().unwrap()[0].phase, Phase::Parked(reason.clone()));
        assert!(events.iter().any(|e| e.kind == "parked" && e.reason.as_deref() == Some(reason.as_str())), "{:?}", kinds(&events));
        assert_eq!(reports, vec![EngineReport::Ran { engine: "claude".into(), outcome: Some(WorkerOutcome::Completed), rate_limit: None }]);
    }

    #[test]
    fn an_assumption_scope_decision_is_applied_not_parked() {
        let board = Arc::new(Mutex::new(vec![awaiting_scope_ruling()]));
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let mock = Arc::new(ScriptedSteps::new(vec![], vec![]));
        mock.resolves.lock().unwrap().push_back(Ok(judged("A: keep", crate::decision::Basis::Assumption)));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let mut events = vec![];

        round(&board, &engines, &caps_at(NOW, &["claude", "codex"]), &steps, &mut events);
        let b = board.lock().unwrap();
        assert_eq!(b[0].phase, Phase::Authored, "a fork always gets a ruling");
        assert_eq!(*mock.scopes.lock().unwrap(), vec![format!("keep:S:{SCOPE_CORE}:{SCOPE_WHY}")]);
    }

    #[test]
    fn checks_failing_take_precedence_over_a_justification() {
        let issues = vec![SCOPE_ISSUE.to_string()];
        let out = justified_output();
        for o in [
            RunOutcome::ChecksFailed(vec!["check `go test` failed".into()]),
            RunOutcome::CantRun { component: "cmp".into(), reason: "no go".into() },
            RunOutcome::Errored("commit failed".into()),
            RunOutcome::Interrupted(WorkerOutcome::Cancelled),
            RunOutcome::Question(pending_stub()),
        ] {
            assert_eq!(justified_outcome(o.clone(), &out, &issues, no_record), o, "only Completed checks read a justification");
        }
    }

    #[test]
    fn record_scope_saves_under_the_root_review_reads() {
        let root = std::env::temp_dir().join(format!("mezkaa_recscope_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let other = root.join("second");
        std::fs::create_dir_all(&other).unwrap();
        let mut story = sl("S/1", Phase::Resolving, 0);
        story.components = vec![root.to_string_lossy().to_string(), other.to_string_lossy().to_string()];
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        steps.record_scope(&story, SCOPE_ISSUE, SCOPE_WHY, crate::scope::ScopeRuling::Keep);
        steps.record_scope(&story, "[scope] rewrites prod config", "w", crate::scope::ScopeRuling::Remove);
        assert_eq!(crate::scope::load(&root, "S/1"), crate::scope::ScopeRecord {
            kept: vec![crate::scope::ScopeKept { finding: SCOPE_ISSUE.into(), justification: SCOPE_WHY.into() }],
            removed: vec!["[scope] rewrites prod config".into()],
        });
        assert_eq!(crate::scope::load(&other, "S/1"), crate::scope::ScopeRecord::default(), "only the first root");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn scope_ruling_event_carries_the_verdict_and_finding() {
        let e = JudgeEvent::scope_ruling("S", true, "f");
        assert_eq!((e.kind.as_str(), e.story.as_deref(), e.verdict.as_deref(), e.reason.as_deref()), ("scope", Some("S"), Some("keep"), Some("f")));
        assert_eq!(JudgeEvent::scope_ruling("S", false, "f").verdict.as_deref(), Some("remove"));
    }

    #[test]
    fn fix_prompt_gives_no_scope_note_to_a_change_the_judge_ruled_remove() {
        // Ruling R13b: an issue carrying the Judge's remove ruling is not open
        // to justification, so it gets neither the note nor (alone) the contract.
        let dir = std::env::temp_dir().join(format!("mezkaa_fixscope_rm_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("s.md");
        std::fs::write(&f, "---\nid: S1\ntitle: T\n---\nbody").unwrap();
        let parsed = crate::stories::parse_story_file(&f).unwrap();
        let must_remove = format!("{SCOPE_ISSUE}{}", crate::scope::REMOVE_RULING);
        let note = crate::scope::SCOPE_FIX_NOTE;
        let alone = build_fix_prompt(&parsed, &[must_remove.clone(), "missing test".to_string()], None);
        assert!(alone.contains(&format!("- {must_remove}\n")), "{alone}");
        assert!(!alone.contains(note), "{alone}");
        assert!(!alone.contains(crate::scope::SCOPE_CONTRACT), "nothing is open to justification: {alone}");
        let mixed = build_fix_prompt(&parsed, &[must_remove.clone(), "[scope] rewrites prod config".to_string()], None);
        assert_eq!(mixed.matches(note).count(), 1, "only the open scope issue: {mixed}");
        assert!(mixed.contains(&format!("- [scope] rewrites prod config\n  {note}")));
        assert!(!mixed.contains(&format!("{must_remove}\n  {note}")));
        assert_eq!(mixed.matches(crate::scope::SCOPE_CONTRACT).count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_kept_paraphrase_is_recorded_in_the_reviewers_words() {
        // Ruling R13a: the author paraphrases the reviewer's finding; the
        // Judge keeps it; the re-review restates the reviewer's issue nearly
        // verbatim, and the kept record drops it, so nothing parks.
        let paraphrase = "SCOPE:\nfinding: changes the build.go archive classifier for prod\nwhy: the export reads v2 archives\n";
        let o = justified_outcome(RunOutcome::Completed, paraphrase, &[SCOPE_ISSUE.to_string()], crate::scope::ScopeRecord::default);
        let RunOutcome::Question(p) = o else { panic!("routed to the Judge: {o:?}") };
        assert_eq!(p.scope_finding.as_deref(), Some(SCOPE_CORE), "the reviewer's issue, not the paraphrase");
        assert!(p.question.contains(SCOPE_CORE));

        let root = std::env::temp_dir().join(format!("mezkaa_keptwords_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut story = sl("S", Phase::Resolving, 0);
        story.components = vec![root.to_string_lossy().to_string()];
        real_steps(Arc::new(Mutex::new(vec![])))
            .record_scope(&story, p.scope_finding.as_deref().unwrap(), &p.context, crate::scope::ruling("A"));
        let kept = crate::scope::load(&root, "S").kept;
        assert_eq!(kept, vec![crate::scope::ScopeKept { finding: SCOPE_CORE.into(), justification: SCOPE_WHY.into() }]);

        let (v, _) = parse_review("VERDICT: FAIL\n- [blocking][scope] edits cmd/prod-sql/build.go archive classifier (still present)");
        let v = crate::scope::apply_kept(v, &kept);
        assert_eq!(v, Verdict::Pass, "the re-review's restatement is dropped");
        // The paraphrase alone would not have matched (why R13a records the issue).
        let paraphrased = [crate::scope::ScopeKept { finding: "changes the build.go archive classifier for prod".into(), justification: "w".into() }];
        let (v2, _) = parse_review("VERDICT: FAIL\n- [blocking][scope] edits cmd/prod-sql/build.go archive classifier (still present)");
        assert_ne!(crate::scope::apply_kept(v2, &paraphrased), Verdict::Pass);

        // No park: the re-reviewed story lands.
        let mut l = sl("S", Phase::Reviewed(v), 0);
        l.author = Some("claude".into());
        l.iter = 1;
        l.findings = vec![vec![SCOPE_ISSUE.to_string()]];
        let acts = plan(&[l], &["claude".into(), "codex".into()], &caps_at(NOW, &["claude", "codex"]), &HashMap::new(), 0);
        assert!(!acts.iter().any(|a| matches!(a, Action::Park { .. })), "{acts:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_undecided_scope_decision_removes() {
        // Ruling R13c: a Judge that cannot decide falls back to
        // the recommendation, which is remove.
        let p = scope_pending();
        let undecided = judged("", crate::decision::Basis::CannotDecide);
        assert_eq!(
            crate::decision::resolve_policy(&undecided, p.fallback_answer().as_deref(), true),
            crate::decision::DecisionAction::Proceed { answer: "B: remove".into(), flagged: true }
        );

        let board = Arc::new(Mutex::new(vec![awaiting_scope_ruling()]));
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let mock = Arc::new(ScriptedSteps::new(vec![], vec![]));
        mock.resolves.lock().unwrap().push_back(Ok(undecided));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let mut events = vec![];
        round(&board, &engines, &caps_at(NOW, &["claude", "codex"]), &steps, &mut events);
        assert_eq!(*mock.scopes.lock().unwrap(), vec![format!("remove:S:{SCOPE_CORE}:{SCOPE_WHY}")]);
        let must_remove = format!("{SCOPE_ISSUE}{}", crate::scope::REMOVE_RULING);
        assert_eq!(board.lock().unwrap()[0].phase, Phase::Reviewed(Verdict::Fail(vec![must_remove])));
        assert_eq!(scope_events(&events), vec![(Some("S".into()), Some("remove".into()), Some(SCOPE_CORE.into()))]);
    }

    #[test]
    fn a_scope_ruling_for_a_story_that_moved_on_records_nothing() {
        // Fix round 1: the guarded transition comes first; a story no longer
        // `Resolving` there (a Stop landed while the lock was released) gets
        // no record, so no stale `kept` entry can silence a later review.
        let mut l = awaiting_scope_ruling();
        l.phase = Phase::Resolving;
        let board = Arc::new(Mutex::new(vec![l]));
        let mut m = ScriptedSteps::new(vec![], vec![]);
        m.stop_on_log = true;
        *m.board.lock().unwrap() = Some(Arc::clone(&board));
        let mock = Arc::new(m);
        let steps: Arc<dyn RunSteps> = mock.clone();
        let comp = Completion::Resolve {
            story: "S".into(),
            engine: "codex".into(),
            result: ResolveResult {
                decision: Ok(judged("A", crate::decision::Basis::SpecDerived)),
                pending: scope_pending(),
            },
            stats: RunStats::default(),
            signals_rate_limit: None,
            side_reports: vec![],
        };
        let mut inflight: HashMap<String, usize> = HashMap::from([("codex".to_string(), 1)]);
        let mut qc = 0usize;
        let mut events = vec![];
        let mut emit = |e: JudgeEvent| events.push(e);
        reap(&board, comp, &mut inflight, &mut qc, &steps, &mut emit, &KeepAlive::default(), NOW, &EngineView::default(), &caps(2, 3));
        assert!(mock.scopes.lock().unwrap().is_empty(), "nothing recorded for a discarded decision");
        assert!(scope_events(&events).is_empty(), "{:?}", kinds(&events));
        let b = board.lock().unwrap();
        assert_eq!(b[0].phase, Phase::Ready, "the Stop's phase stands");
        assert_eq!(b[0].decisions, 0);
    }

    // ---- Part 1C Task 9: consult the Orchestrator before parking ----

    use crate::intervention::{Blocker, BlockerKind, Intervention};

    fn blocker(kind: BlockerKind, step: Step, detail: &str) -> Blocker {
        Blocker { signature: crate::intervention::signature(&kind, detail), kind, step, detail: detail.into(), completed: false }
    }

    /// Story `id` (authored by claude) whose consult run on the Orchestrator
    /// (codex) is in flight for `b`.
    fn consulting(id: &str, b: Blocker) -> StoryLoop {
        let mut l = sl(id, Phase::Consulting, 0);
        l.author = Some("claude".into());
        l.consult_pending = Some(b);
        l
    }

    fn consult_done(story: &str, result: Result<Result<Intervention, Vec<String>>, WorkerOutcome>) -> Completion {
        Completion::Consult { story: story.into(), engine: "codex".into(), result, stats: RunStats::default(), signals_rate_limit: None }
    }

    /// Reap one completion on a claude+codex session at `NOW` (both usable;
    /// codex is the Orchestrator).
    fn reap_one(board: &Arc<Mutex<Vec<StoryLoop>>>, comp: Completion, inflight: &mut HashMap<String, usize>) -> Vec<JudgeEvent> {
        let steps: Arc<dyn RunSteps> = Arc::new(ScriptedSteps::new(vec![], vec![]));
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let c = caps_at(NOW, &["claude", "codex"]);
        let mut qc = 0usize;
        let mut events = vec![];
        let mut emit = |e: JudgeEvent| events.push(e);
        reap(board, comp, inflight, &mut qc, &steps, &mut emit, &KeepAlive::default(), NOW, &view_of(&engines, &c), &c);
        events
    }

    fn duo() -> Vec<String> { vec!["claude".to_string(), "codex".to_string()] }

    #[test]
    fn permission_denial_is_consulted_not_parked() {
        let board = Arc::new(Mutex::new(vec![sl("A", Phase::Ready, 0)]));
        let denied = "Write: /Users/t/.konan/cache/x";
        let mock = Arc::new(ScriptedSteps::new(
            vec![RunOutcome::Interrupted(WorkerOutcome::PermissionDenied { detail: denied.into() })],
            vec![],
        ));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let c = caps_at(NOW, &["claude", "codex"]);
        let mut events = vec![];
        round(&board, &duo(), &c, &steps, &mut events);
        let want = blocker(BlockerKind::Permission, Step::Author, denied);
        {
            let b = board.lock().unwrap();
            assert_eq!(b[0].phase, Phase::AwaitingOrchestrator(want.clone()));
            assert!(b[0].attempts[0].ends_with(&format!("author/claude: permission denied: {denied} → consult the Orchestrator")),
                "{:?}", b[0].attempts);
        }
        assert!(!events.iter().any(|e| e.kind == "parked"), "{:?}", kinds(&events));
        let snapshot = board.lock().unwrap().clone();
        assert_eq!(plan(&snapshot, &duo(), &c, &HashMap::new(), 0),
            vec![Action::Consult { story: "A".into(), engine: "codex".into() }]);
        round(&board, &duo(), &c, &steps, &mut events);
        assert_eq!(mock.calls(), vec!["author:A:claude", "consult:A:codex"], "never retried before the Orchestrator answers");
        assert_eq!(mock.blockers_seen.lock().unwrap().clone(), vec![want]);
        assert!(events.iter().any(|e| e.kind == "consult" && e.engine.as_deref() == Some("codex")), "{:?}", kinds(&events));
    }

    #[test]
    fn grant_restarts_the_step_with_the_grant_kept() {
        let board = Arc::new(Mutex::new(vec![sl("A", Phase::Ready, 0)]));
        let denied = "sandbox blocked: write /Users/t/.konan/cache";
        let mock = Arc::new(ScriptedSteps::new(
            vec![RunOutcome::Interrupted(WorkerOutcome::PermissionDenied { detail: denied.into() })],
            vec![],
        ));
        let konan = std::path::PathBuf::from("/Users/t/.konan");
        let note = "Kotlin/Native keeps its toolchain in ~/.konan.";
        mock.consults.lock().unwrap().push_back(Ok(Ok(Intervention::Grant { paths: vec![konan.clone()], note: note.into() })));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let c = caps_at(NOW, &["claude", "codex"]);
        let mut events = vec![];
        round(&board, &duo(), &c, &steps, &mut events); // denied: waits for the Orchestrator
        round(&board, &duo(), &c, &steps, &mut events); // consulted: a grant
        {
            let b = board.lock().unwrap();
            assert!(matches!(&b[0].phase, Phase::Waiting { step: Step::Author, until, .. } if *until == NOW), "{:?}", b[0].phase);
            assert_eq!(b[0].grants, vec![konan.clone()]);
            assert_eq!(b[0].repairs, vec![crate::intervention::signature(&BlockerKind::Permission, denied)]);
            assert_eq!(b[0].consult_pending, None);
            let cont = b[0].continuation.clone().unwrap_or_default();
            assert!(cont.starts_with(note) && cont.contains("Do not start over"), "{cont}");
            assert!(b[0].attempts.last().unwrap().ends_with("orchestrator: granted write /Users/t/.konan → retry"), "{:?}", b[0].attempts);
        }
        round(&board, &duo(), &c, &steps, &mut events); // the author runs again
        assert_eq!(mock.calls(), vec!["author:A:claude", "consult:A:codex", "author:A:claude"]);
        let conts = mock.continuations.lock().unwrap().clone();
        assert!(conts[1].as_deref().is_some_and(|c| c.starts_with(note)), "{conts:?}");
        let b = board.lock().unwrap();
        assert_eq!(b[0].phase, Phase::Authored);
        assert_eq!(b[0].grants, vec![konan], "a grant lasts for the rest of the session");
        assert!(!events.iter().any(|e| e.kind == "parked"), "{:?}", kinds(&events));
    }

    #[test]
    fn repair_resumes_the_interrupted_step_with_the_instruction() {
        let mut l = sl("A", Phase::Reviewed(Verdict::Fail(vec!["the list does not scroll".into()])), 0);
        l.author = Some("claude".into());
        let board = Arc::new(Mutex::new(vec![l]));
        let hook = "PreToolUse:guard: rm -rf is not allowed";
        let mock = Arc::new(ScriptedSteps::new(
            vec![],
            vec![RunOutcome::Interrupted(WorkerOutcome::HookBlocked { detail: hook.into() })],
        ));
        let instruction = "Delete the build dir with git clean -fdX instead of rm -rf.";
        mock.consults.lock().unwrap().push_back(Ok(Ok(Intervention::Repair { instruction: instruction.into() })));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let c = caps_at(NOW, &["claude", "codex"]);
        let mut events = vec![];
        round(&board, &duo(), &c, &steps, &mut events); // the fix is blocked by the hook
        round(&board, &duo(), &c, &steps, &mut events); // consulted: a repair
        let b_want = blocker(BlockerKind::HookBlocked, Step::Fix, hook);
        let prompt = crate::intervention::repair_prompt(instruction, &b_want);
        {
            let b = board.lock().unwrap();
            assert!(matches!(&b[0].phase, Phase::Waiting { step: Step::Fix, until, .. } if *until == NOW), "{:?}", b[0].phase);
            assert_eq!(b[0].iter, 1, "the fix round its dispatch counted");
            assert_eq!(b[0].continuation.as_deref(), Some(prompt.as_str()));
            assert_eq!(b[0].repairs, vec![b_want.signature.clone()]);
            assert!(b[0].attempts.last().unwrap().ends_with(&format!("orchestrator: repair → {instruction}")), "{:?}", b[0].attempts);
        }
        round(&board, &duo(), &c, &steps, &mut events); // the fix resumes
        assert_eq!(mock.calls(), vec!["fix:A:claude", "consult:A:codex", "fix:A:claude"]);
        assert_eq!(mock.fix_issues_seen.lock().unwrap()[1], vec!["the list does not scroll".to_string()], "same issues");
        assert_eq!(mock.continuations.lock().unwrap()[1].as_deref(), Some(prompt.as_str()));
        let b = board.lock().unwrap();
        assert_eq!(b[0].iter, 1, "the resumed fix spends no round");
        assert_eq!(b[0].phase, Phase::Authored);
    }

    #[test]
    fn checks_stuck_at_fix_cap_gets_one_repair_fix_round_without_bumping_iter() {
        let issue = "check `cargo test` failed: 2 tests failed in parser";
        let mut l = sl("A", Phase::Reviewed(Verdict::Fail(vec![issue.into()])), 0);
        l.author = Some("claude".into());
        l.iter = 3; // == max_iterations
        let board = Arc::new(Mutex::new(vec![l]));
        let mock = Arc::new(ScriptedSteps::new(vec![], vec![]));
        let instruction = "The parser test fixtures still use the old token names; rename them to match the new lexer and rerun cargo test.";
        mock.consults.lock().unwrap().push_back(Ok(Ok(Intervention::Repair { instruction: instruction.into() })));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let c = caps_at(NOW, &["claude", "codex"]);
        let snapshot = board.lock().unwrap().clone();
        assert_eq!(plan(&snapshot, &duo(), &c, &HashMap::new(), 0),
            vec![Action::Consult { story: "A".into(), engine: "codex".into() }], "consulted, not parked");
        let mut events = vec![];
        round(&board, &duo(), &c, &steps, &mut events); // consulted: a repair
        let want = blocker(BlockerKind::ChecksStuck, Step::Fix, issue);
        assert_eq!(mock.blockers_seen.lock().unwrap().clone(), vec![want.clone()]);
        {
            let b = board.lock().unwrap();
            assert!(matches!(&b[0].phase, Phase::Waiting { step: Step::Fix, until, .. } if *until == NOW), "{:?}", b[0].phase);
            assert_eq!(b[0].iter, 3);
            assert_eq!(b[0].fix_issues, vec![issue.to_string()]);
            assert_eq!(b[0].repairs, vec![want.signature.clone()]);
            let first: String = instruction.replace(';', ",").chars().take(200).collect();
            assert!(b[0].attempts.last().unwrap().ends_with(&format!("orchestrator: repair → {first}")), "{:?}", b[0].attempts);
        }
        // The review after the repair round fails the same way: that error's
        // one round is spent, so the story parks as it did before 1C.
        mock.reviews.lock().unwrap().push_back(Ok(Verdict::Fail(vec![issue.into()])));
        round(&board, &duo(), &c, &steps, &mut events); // the repair fix round
        assert_eq!(board.lock().unwrap()[0].iter, 3, "the repair round bumps no iteration");
        assert_eq!(mock.fix_issues_seen.lock().unwrap()[0], vec![issue.to_string()]);
        assert_eq!(mock.continuations.lock().unwrap()[0], Some(crate::intervention::repair_prompt(instruction, &want)));
        round(&board, &duo(), &c, &steps, &mut events); // review: fails again
        let snapshot = board.lock().unwrap().clone();
        assert_eq!(plan(&snapshot, &duo(), &c, &HashMap::new(), 0),
            vec![Action::Park { story: "A".into(), reason: format!(
                "review/checks still failing after 3 fix rounds: {issue}. Attempts: 3 fix rounds; 10:00 orchestrator: repair → {}", instruction.replace(';', ",")), blocked: false }]);
        assert_eq!(mock.calls(), vec!["consult:A:codex", "fix:A:claude", "review:A:codex"]);
    }

    #[test]
    fn a_stuck_review_parks_with_what_fails_and_what_was_tried() {
        let failing = "check `cargo test` failed (exit 1):\n…output…".to_string();
        let leave = format!("{} the flaky suite", crate::baseline::LEAVE_ALONE_PREFIX);
        let park_of = |l: &StoryLoop, c: &Caps| -> String {
            let acts = plan(&[l.clone()], &duo(), c, &HashMap::new(), 0);
            assert_eq!(acts.len(), 1, "{acts:?}");
            match &acts[0] {
                Action::Park { reason, .. } => reason.clone(),
                other => panic!("not a park: {other:?}"),
            }
        };
        let mut c = caps_at(NOW, &["claude", "codex"]);
        c.max_iterations = 1;
        let mut l = sl("A", Phase::Reviewed(Verdict::Fail(vec![failing.clone(), leave.clone()])), 0);
        l.author = Some("claude".into());
        l.iter = 1;
        l.repairs = vec![checks_stuck(&l, &c).unwrap().0.signature];
        l.attempts = vec!["14:31 orchestrator: repair → Rename the fixtures".into()];
        let reason = park_of(&l, &c);
        assert_eq!(reason, "review/checks still failing after 1 fix round: check `cargo test` failed (exit 1). Attempts: 1 fix round; 14:31 orchestrator: repair → Rename the fixtures");
        assert_eq!(
            crate::timeline::split_attempts(&reason),
            (
                "review/checks still failing after 1 fix round: check `cargo test` failed (exit 1)".to_string(),
                "".to_string(),
                vec!["1 fix round".to_string(), "14:31 orchestrator: repair → Rename the fixtures".to_string()]
            )
        );

        // A finding's own ". Why: " cannot split the reason.
        let mut lw = l.clone();
        lw.phase = Phase::Reviewed(Verdict::Fail(vec!["Missing guard. Why: it crashes on null".into()]));
        lw.repairs = vec![checks_stuck(&lw, &c).unwrap().0.signature];
        let reason = park_of(&lw, &c);
        let (head, why, _) = crate::timeline::split_attempts(&reason);
        assert_eq!(head, "review/checks still failing after 1 fix round: Missing guard. Why - it crashes on null");
        assert_eq!(why, "");

        // Three rounds: plural.
        let mut c3 = c.clone();
        c3.max_iterations = 3;
        let mut l3 = l.clone();
        l3.iter = 3;
        let reason = park_of(&l3, &c3);
        assert!(reason.starts_with("review/checks still failing after 3 fix rounds: "), "{reason}");
        assert!(crate::timeline::split_attempts(&reason).2[0] == "3 fix rounds", "{reason}");

        // Only a leave-alone issue: no summary after the head.
        let mut lo = l.clone();
        lo.phase = Phase::Reviewed(Verdict::Fail(vec![leave]));
        lo.repairs = vec![checks_stuck(&lo, &c).unwrap().0.signature];
        let reason = park_of(&lo, &c);
        assert_eq!(crate::timeline::split_attempts(&reason).0, "review/checks still failing after 1 fix round");

        // A recurring finding, iter 1, no attempts.
        let issue = "Header title is not centered as in Figma";
        let mut r = sl("S", Phase::Reviewed(Verdict::Fail(vec![issue.into()])), 0);
        r.author = Some("claude".into());
        r.iter = 1;
        r.findings = vec![
            vec!["Header title should be centered per Figma".into()],
            vec![issue.into()],
        ];
        let spent = Caps { max_repairs: 0, ..caps_at(NOW, &["claude", "codex"]) };
        assert_eq!(park_of(&r, &spent), format!("recurring review finding: {issue}. Attempts: 1 fix round"));
    }

    #[test]
    fn unique_in_order_keeps_the_first_of_each() {
        let v = |xs: &[&str]| xs.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(unique_in_order(v(&["b", "a", "b", "c", "a"])), v(&["b", "a", "c"]));
        assert!(unique_in_order(Vec::<String>::new()).is_empty());
    }

    #[test]
    fn a_repair_line_keeps_two_hundred_characters_of_the_instruction() {
        let b = blocker(BlockerKind::ChecksStuck, Step::Fix, "x");
        for (len, ellipsis) in [(250usize, true), (200, false)] {
            let mut l = sl("A", Phase::Reviewed(Verdict::Fail(vec!["x".into()])), 0);
            let instruction = "x".repeat(len);
            apply_intervention(&mut l, &b, Intervention::Repair { instruction }, NOW, &mut |_| {});
            let want = format!("orchestrator: repair → {}{}", "x".repeat(200), if ellipsis { "…" } else { "" });
            assert!(l.attempts.last().unwrap().ends_with(&want), "{:?}", l.attempts);
            assert_eq!(l.attempts.last().unwrap().contains('…'), ellipsis, "{:?}", l.attempts);
        }
    }

    #[test]
    fn a_repair_line_is_one_line_without_semicolons_but_the_continuation_keeps_the_text() {
        let b = blocker(BlockerKind::ChecksStuck, Step::Fix, "x");
        let mut l = sl("A", Phase::Reviewed(Verdict::Fail(vec!["x".into()])), 0);
        let instruction = "Fix:\n1. Rename the fixtures; then rerun   swift test".to_string();
        apply_intervention(&mut l, &b, Intervention::Repair { instruction: instruction.clone() }, NOW, &mut |_| {});
        assert!(l.attempts.last().unwrap().ends_with("orchestrator: repair → Fix: 1. Rename the fixtures, then rerun swift test"), "{:?}", l.attempts);
        assert!(l.continuation.as_deref().unwrap().contains(&instruction), "{:?}", l.continuation);
    }

    #[test]
    fn merge_conflict_at_finalize_gets_a_repair_fix_round() {
        let mut l = sl("A", Phase::Reviewed(Verdict::Pass), 0);
        l.author = Some("claude".into());
        l.feature = "login".into();
        let board = Arc::new(Mutex::new(vec![l]));
        let err = "merge conflict into feature/login in cmp: a.kt";
        let mock = Arc::new(ScriptedSteps::new(vec![], vec![]));
        mock.finalize_errs.lock().unwrap().push_back(err.into());
        let instruction = "Keep both sides of a.kt: the new header and the old footer.";
        mock.consults.lock().unwrap().push_back(Ok(Ok(Intervention::Repair { instruction: instruction.into() })));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let mut c = caps_at(NOW, &["claude", "codex"]);
        c.qc_enabled = false;
        let mut events = vec![];
        round(&board, &duo(), &c, &steps, &mut events); // finalize: a conflict
        let want = blocker(BlockerKind::MergeConflict, Step::Fix, err);
        assert_eq!(board.lock().unwrap()[0].phase, Phase::AwaitingOrchestrator(want.clone()));
        assert!(!events.iter().any(|e| e.kind == "parked"), "{:?}", kinds(&events));
        round(&board, &duo(), &c, &steps, &mut events); // consulted: a repair
        {
            let b = board.lock().unwrap();
            assert!(matches!(&b[0].phase, Phase::Waiting { step: Step::Fix, until, .. } if *until == NOW), "{:?}", b[0].phase);
            assert_eq!(b[0].fix_issues, vec![err.to_string()]);
            assert_eq!(b[0].iter, 0);
            let cont = b[0].continuation.clone().unwrap_or_default();
            assert!(cont.starts_with(&crate::intervention::repair_prompt(instruction, &want)), "{cont}");
            // Workers can't write `.git`: Mezkaa merges, the worker resolves.
            assert!(cont.contains("Mezkaa has merged `feature/login` into this branch"), "{cont}");
            assert!(!cont.contains("commit the merge"), "{cont}");
            assert!(b[0].merge_feature, "the fix run starts with Mezkaa's merge");
        }
        round(&board, &duo(), &c, &steps, &mut events); // the repair fix round
        assert_eq!(mock.calls(), vec!["final:A", "consult:A:codex", "fix:A:claude"]);
        assert_eq!(mock.fix_issues_seen.lock().unwrap()[0], vec![err.to_string()]);
        let b = board.lock().unwrap();
        assert_eq!(b[0].iter, 0, "the repair round bumps no iteration");
        assert_eq!(b[0].phase, Phase::Authored);
        assert!(!b[0].merge_feature, "a completed fix run ends the merge repair");
    }

    #[test]
    fn repair_budget_is_per_error_with_a_story_ceiling() {
        let c = caps_at(NOW, &["claude", "codex"]);
        assert_eq!((c.repair_rounds, c.max_repairs), (1, 3), "the [orchestrator] defaults");
        let b = |d: &str| blocker(BlockerKind::Stuck, Step::Author, d);
        let mut l = sl("A", Phase::Ready, 0);
        assert!(may_consult(&l, &b("crashed: alpha broke"), &c));
        l.repairs.push(b("crashed: alpha broke").signature);
        assert!(!may_consult(&l, &b("crashed: alpha broke"), &c), "the same error twice: its one round is spent");
        assert!(may_consult(&l, &b("crashed: alpha broke"), &Caps { repair_rounds: 2, ..c.clone() }), "repair_rounds = 2");
        assert!(may_consult(&l, &b("crashed: beta broke"), &c), "a different error gets its own round");
        l.repairs.push(b("crashed: beta broke").signature);
        assert!(may_consult(&l, &b("crashed: gamma broke"), &c));
        l.repairs.push(b("crashed: gamma broke").signature);
        assert!(!may_consult(&l, &b("crashed: delta broke"), &c), "the fourth error hits the story ceiling");
        // Through reap: a denial whose round is spent parks as before.
        let denied = "Write: /opt/x";
        let mut a = sl("A", Phase::Authoring, 0);
        a.author = Some("claude".into());
        a.repairs.push(crate::intervention::signature(&BlockerKind::Permission, denied));
        let board = Arc::new(Mutex::new(vec![a]));
        let mut inflight = HashMap::from([("claude".to_string(), 1)]);
        let outcome = RunOutcome::Interrupted(WorkerOutcome::PermissionDenied { detail: denied.into() });
        let events = reap_one(&board, author_done("A", outcome), &mut inflight);
        let g = board.lock().unwrap();
        assert!(matches!(&g[0].phase, Phase::Parked(r) if r.starts_with("permission denied: Write: /opt/x")), "{:?}", g[0].phase);
        assert!(g[0].attempts[0].ends_with("→ park"), "{:?}", g[0].attempts);
        assert!(events.iter().any(|e| e.kind == "parked"));
    }

    #[test]
    fn invalid_answer_is_asked_once_more_then_parks_with_the_validation_errors() {
        let want = blocker(BlockerKind::Permission, Step::Author, "Write: ~/.ssh/config");
        let board = Arc::new(Mutex::new(vec![consulting("A", want.clone())]));
        let mut inflight = HashMap::from([("codex".to_string(), 1)]);
        let errs = vec!["`~/.ssh` is not grantable: secrets".to_string(), "every grant needs a `path`".to_string()];
        // Spec §4: the first invalid answer gets one retry, with the reasons.
        let events = reap_one(&board, consult_done("A", Ok(Err(errs.clone()))), &mut inflight);
        assert_eq!(inflight.get("codex"), Some(&0), "the Orchestrator's slot is released");
        {
            let b = board.lock().unwrap();
            assert!(matches!(&b[0].phase, Phase::Waiting { step: Step::Consult, until, .. } if *until == NOW), "{:?}", b[0].phase);
            let pending = b[0].consult_pending.clone().expect("the blocker is kept for the retry");
            assert_eq!((pending.kind, pending.step, pending.signature.clone()), (want.kind.clone(), want.step, want.signature.clone()));
            assert!(pending.detail.starts_with("Write: ~/.ssh/config"), "{}", pending.detail);
            assert!(pending.detail.contains("`~/.ssh` is not grantable: secrets; every grant needs a `path`"), "the Orchestrator sees why: {}", pending.detail);
            assert!(b[0].consult_retried);
            assert!(b[0].grants.is_empty() && b[0].repairs.is_empty() && b[0].continuation.is_none(), "nothing is applied partly");
            assert!(b[0].attempts.last().is_some_and(|a| a.contains("answer refused") && a.ends_with("→ ask again")), "{:?}", b[0].attempts);
        }
        assert!(!events.iter().any(|e| e.kind == "parked"), "{:?}", kinds(&events));
        let snapshot = board.lock().unwrap().clone();
        let c = caps_at(NOW, &["claude", "codex"]);
        assert_eq!(plan(&snapshot, &duo(), &c, &HashMap::new(), 0), vec![Action::Consult { story: "A".into(), engine: "codex".into() }]);
        // The second invalid answer parks, with its errors in the reason.
        board.lock().unwrap()[0].phase = Phase::Consulting;
        inflight.insert("codex".into(), 1);
        let events = reap_one(&board, consult_done("A", Ok(Err(errs))), &mut inflight);
        let b = board.lock().unwrap();
        assert!(matches!(&b[0].phase, Phase::Parked(r)
            if r.starts_with("the Orchestrator's answer was unusable: `~/.ssh` is not grantable: secrets; every grant needs a `path`")),
            "{:?}", b[0].phase);
        assert!(b[0].grants.is_empty() && b[0].repairs.is_empty() && b[0].continuation.is_none(), "nothing is applied partly");
        assert!(events.iter().any(|e| e.kind == "parked"));
        drop(b);
        // A story with a fix round behind it says so in the park reason.
        {
            let mut b = board.lock().unwrap();
            b[0].phase = Phase::Consulting;
            b[0].iter = 1;
        }
        inflight.insert("codex".into(), 1);
        let errs2 = vec!["`~/.ssh` is not grantable: secrets".to_string()];
        reap_one(&board, consult_done("A", Ok(Err(errs2))), &mut inflight);
        let b = board.lock().unwrap();
        assert!(matches!(&b[0].phase, Phase::Parked(r) if r.contains(". Attempts: 1 fix round")), "{:?}", b[0].phase);
    }

    #[test]
    fn a_valid_answer_after_a_retry_ends_the_retry_and_uses_the_blockers_own_detail() {
        let err = "merge conflict into feature/login in cmp: a.kt";
        let mut b = blocker(BlockerKind::MergeConflict, Step::Fix, err);
        b.detail = format!("{err}{REFUSED_ANSWER}a repair needs a non-empty `instruction`");
        let mut l = consulting("A", b);
        l.feature = "login".into();
        l.consult_retried = true;
        let board = Arc::new(Mutex::new(vec![l]));
        let mut inflight = HashMap::from([("codex".to_string(), 1)]);
        reap_one(&board, consult_done("A", Ok(Ok(Intervention::Repair { instruction: "keep both".into() }))), &mut inflight);
        let g = board.lock().unwrap();
        assert!(matches!(&g[0].phase, Phase::Waiting { step: Step::Fix, .. }), "{:?}", g[0].phase);
        assert!(!g[0].consult_retried, "the next blocker gets its own retry");
        assert_eq!(g[0].fix_issues, vec![err.to_string()], "the fix round sees the conflict, not the refusal");
    }

    #[test]
    fn consult_run_failure_is_recovered_not_parked() {
        let b = blocker(BlockerKind::Stuck, Step::Author, "crashed: boom");
        let board = Arc::new(Mutex::new(vec![consulting("A", b.clone())]));
        let mut inflight = HashMap::from([("codex".to_string(), 1)]);
        let events = reap_one(&board, consult_done("A", Err(WorkerOutcome::RateLimited { resets_at: Some(NOW + 600) })), &mut inflight);
        {
            let g = board.lock().unwrap();
            assert!(matches!(&g[0].phase, Phase::Waiting { step: Step::Consult, until, .. } if *until == NOW + 660), "{:?}", g[0].phase);
            assert_eq!(g[0].consult_pending, Some(b.clone()), "the blocker is kept for the restart");
            assert_eq!(g[0].retry, RetryState::default(), "a wait is free");
            assert_eq!(g[0].continuation, None, "a consult restart hands the developer no note");
            assert!(g[0].repairs.is_empty(), "a failed run spends no repair round");
        }
        assert!(events.iter().any(|e| e.kind == "outcome" && e.role.as_deref() == Some("consult")), "{:?}", kinds(&events));
        assert!(!events.iter().any(|e| e.kind == "parked"), "{:?}", kinds(&events));
        let snapshot = board.lock().unwrap().clone();
        assert_eq!(plan(&snapshot, &duo(), &caps_at(NOW + 700, &["claude", "codex"]), &HashMap::new(), 0),
            vec![Action::Consult { story: "A".into(), engine: "codex".into() }], "once due, consulted again");
        // A crash restarts on the Orchestrator itself: only it consults.
        board.lock().unwrap()[0].phase = Phase::Consulting;
        let mut inflight = HashMap::from([("codex".to_string(), 1)]);
        reap_one(&board, consult_done("A", Err(WorkerOutcome::Crashed { detail: "boom".into() })), &mut inflight);
        let g = board.lock().unwrap();
        assert!(matches!(&g[0].phase, Phase::Waiting { step: Step::Consult, until, .. } if *until == NOW), "{:?}", g[0].phase);
        assert_eq!(g[0].retry.restarts, 1);
        assert_eq!(g[0].avoid_engine, None, "never switched away from the Orchestrator");
    }

    fn offline() -> WorkerOutcome { WorkerOutcome::Offline { detail: "API unreachable after 10 retries".into() } }

    #[test]
    fn an_offline_author_waits_through_the_outage_and_never_parks() {
        let board = Arc::new(Mutex::new(vec![sl("A", Phase::Ready, 0)]));
        let engines = duo();
        let outage = || RunOutcome::Interrupted(offline());
        let mock = Arc::new(ScriptedSteps::new(vec![outage(), outage(), outage(), outage(), outage()], vec![]));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let mut events = vec![];
        let mut now = NOW;
        // 2, 5, 10, then the 15-minute cap: far past every restart and switch.
        for mins in [2u64, 5, 10, 15, 15] {
            round(&board, &engines, &caps_at(now, &["claude", "codex"]), &steps, &mut events);
            let b = board.lock().unwrap();
            assert!(matches!(&b[0].phase, Phase::Waiting { step: Step::Author, until, .. } if *until == now + mins * 60),
                "waits {mins} min: {:?}", b[0].phase);
            assert_eq!((b[0].retry.restarts, b[0].retry.switches), (0, 0), "an outage spends no restart");
            assert_eq!(b[0].avoid_engine, None, "network loss is machine-wide: no switch");
            assert!(b[0].attempts.last().is_some_and(|a| a.contains("offline: API unreachable after 10 retries → wait until")),
                "{:?}", b[0].attempts);
            now += mins * 60;
        }
        assert!(!events.iter().any(|e| e.kind == "parked"), "{:?}", kinds(&events));
        // The network is back: the step completes and its retry state resets.
        round(&board, &engines, &caps_at(now, &["claude", "codex"]), &steps, &mut events);
        let b = board.lock().unwrap();
        assert_eq!(b[0].phase, Phase::Authored);
        assert_eq!(b[0].retry, RetryState::default());
        assert_eq!(mock.calls().len(), 6);
    }

    #[test]
    fn an_offline_runs_time_is_not_charged_to_the_story_but_its_cost_is() {
        let stats = || RunStats { secs: 3600, usd: 0.5 };
        let mut c = caps_at(NOW, &["claude", "codex"]);
        c.story_max_secs = 1800;
        // One outage per kind of run: author, review, consult, Judge.
        let mut authoring = sl("A", Phase::Authoring, 0);
        authoring.author = Some("claude".into());
        let mut reviewing = sl("R", Phase::Reviewing, 1);
        reviewing.author = Some("claude".into());
        let consult = consulting("C", blocker(BlockerKind::Stuck, Step::Author, "crashed: boom"));
        let mut judge = asking("J", "claude");
        judge.order = 3;
        judge.phase = Phase::Resolving;
        let board = Arc::new(Mutex::new(vec![authoring, reviewing, consult, judge]));
        let mut inflight = HashMap::from([("claude".to_string(), 1), ("codex".to_string(), 3)]);
        for comp in [
            Completion::Author { story: "A".into(), engine: "claude".into(), outcome: RunOutcome::Interrupted(offline()), stats: stats(), signals_rate_limit: None },
            Completion::Review { story: "R".into(), engine: "codex".into(), result: Err(offline()), stats: stats(), signals_rate_limit: None },
            Completion::Consult { story: "C".into(), engine: "codex".into(), result: Err(offline()), stats: stats(), signals_rate_limit: None },
            Completion::Resolve {
                story: "J".into(), engine: "codex".into(),
                result: ResolveResult { decision: Err(offline()), pending: pending_stub() },
                stats: stats(), signals_rate_limit: None, side_reports: vec![],
            },
        ] {
            reap_one(&board, comp, &mut inflight);
        }
        let snapshot = board.lock().unwrap().clone();
        for l in &snapshot {
            assert_eq!((l.spent_secs, l.spent_usd), (0, 0.5), "{}: the outage's money counts, its time does not", l.id);
            assert!(matches!(l.phase, Phase::Waiting { .. }), "{}: {:?}", l.id, l.phase);
        }
        assert!(!plan(&snapshot, &duo(), &c, &HashMap::new(), 0).iter().any(|a| matches!(a, Action::Park { .. })),
            "the story time limit never parks a story for an outage");
        // Any other failed run's time still counts.
        let board = Arc::new(Mutex::new(vec![{
            let mut l = sl("A", Phase::Authoring, 0);
            l.author = Some("claude".into());
            l
        }]));
        let mut inflight = HashMap::from([("claude".to_string(), 1)]);
        let crash = RunOutcome::Interrupted(WorkerOutcome::Crashed { detail: "boom".into() });
        reap_one(&board, Completion::Author { story: "A".into(), engine: "claude".into(), outcome: crash, stats: stats(), signals_rate_limit: None }, &mut inflight);
        assert_eq!(board.lock().unwrap()[0].spent_secs, 3600);
    }

    #[test]
    fn a_consult_that_goes_offline_waits_instead_of_parking() {
        let b = blocker(BlockerKind::Stuck, Step::Author, "crashed: boom");
        let board = Arc::new(Mutex::new(vec![consulting("A", b.clone())]));
        // Three crashed consults park (`consult_run_failure_is_recovered_not_parked`);
        // any number of offline ones only wait.
        for (i, mins) in [2u64, 5, 10, 15].into_iter().enumerate() {
            board.lock().unwrap()[0].phase = Phase::Consulting;
            let mut inflight = HashMap::from([("codex".to_string(), 1)]);
            let events = reap_one(&board, consult_done("A", Err(offline())), &mut inflight);
            let g = board.lock().unwrap();
            assert!(matches!(&g[0].phase, Phase::Waiting { step: Step::Consult, until, .. } if *until == NOW + mins * 60),
                "consult {}: {:?}", i + 1, g[0].phase);
            assert_eq!(g[0].consult_pending, Some(b.clone()), "the blocker is kept");
            assert_eq!((g[0].retry.restarts, g[0].retry.offline_waits), (0, i as u32 + 1));
            assert!(g[0].repairs.is_empty(), "a failed run spends no repair round");
            assert!(!events.iter().any(|e| e.kind == "parked"), "{:?}", kinds(&events));
        }
        // The network is back and the Orchestrator answers: the resumed step
        // starts with a fresh offline count.
        board.lock().unwrap()[0].phase = Phase::Consulting;
        let mut inflight = HashMap::from([("codex".to_string(), 1)]);
        reap_one(&board, consult_done("A", Ok(Ok(Intervention::Repair { instruction: "retry it".into() }))), &mut inflight);
        {
            let g = board.lock().unwrap();
            assert!(matches!(&g[0].phase, Phase::Waiting { step: Step::Author, .. }), "{:?}", g[0].phase);
            assert_eq!(g[0].retry.offline_waits, 0);
        }
        // A Judge (or debate) run that goes offline waits the same way.
        let board = Arc::new(Mutex::new(vec![asking("Q", "claude")]));
        let mock = Arc::new(ScriptedSteps::new(vec![], vec![]));
        for _ in 0..4 {
            mock.resolves.lock().unwrap().push_back(Err(offline()));
        }
        let steps: Arc<dyn RunSteps> = mock.clone();
        let mut events = vec![];
        let mut now = NOW;
        for mins in [2u64, 5, 10, 15] {
            round(&board, &duo(), &caps_at(now, &["claude", "codex"]), &steps, &mut events);
            let g = board.lock().unwrap();
            assert!(matches!(&g[0].phase, Phase::Waiting { step: Step::Resolve, until, .. } if *until == now + mins * 60),
                "{:?}", g[0].phase);
            assert_eq!(g[0].retry.restarts, 0);
            now += mins * 60;
        }
        assert!(!events.iter().any(|e| e.kind == "parked"), "{:?}", kinds(&events));
    }

    #[test]
    fn blockers_wait_while_the_orchestrator_is_back_later_and_park_when_it_is_down() {
        let detail = "Write: /opt/x";
        let b = blocker(BlockerKind::Permission, Step::Author, detail);
        let mut stuck = sl("A", Phase::AwaitingOrchestrator(b.clone()), 0);
        stuck.author = Some("claude".into());
        let mut q = asking("Q", "claude");
        q.order = 1;
        let mut w = sl("W", Phase::Waiting { step: Step::Consult, until: NOW, reason: "r".into() }, 2);
        w.author = Some("claude".into());
        w.consult_pending = Some(blocker(BlockerKind::Stuck, Step::Author, "timed out"));
        let ready = sl("R", Phase::Ready, 3);
        let mut later = caps_at(NOW, &["claude", "codex"]);
        later.orchestrator = OrchestratorState::BackAt(NOW + 600);
        let blocked = vec![stuck, q, w];
        let mut all = blocked.clone();
        all.push(ready);
        assert_eq!(plan(&all, &duo(), &later, &HashMap::new(), 0),
            vec![Action::Dispatch { story: "R".into(), author: "claude".into() }],
            "the other stories run on; the blocked ones wait");
        assert_eq!(plan(&blocked, &duo(), &later, &HashMap::new(), 0), vec![], "waiting: no park and no halt");
        let down = Caps { orchestrator: OrchestratorState::Down, ..later };
        assert_eq!(plan(&blocked, &duo(), &down, &HashMap::new(), 0), vec![
            Action::Park { story: "A".into(), reason: format!("Orchestrator unavailable: {detail}"), blocked: false },
            Action::Park { story: "Q".into(), reason: "Orchestrator unavailable: q".into(), blocked: false },
            Action::Park { story: "W".into(), reason: "Orchestrator unavailable: timed out".into(), blocked: false },
        ]);
    }

    #[test]
    fn consult_returns_invalid_on_unparseable_answer() {
        let b = blocker(BlockerKind::Permission, Step::Author, "Write: /Users/t/.konan/x");
        let home = Path::new("/Users/t");
        let tmp = Path::new("/tmp");
        let bad = consult_from_text("I think you should grant it.", &b, home, tmp);
        assert!(matches!(&bad, Err(e) if !e.is_empty()), "{bad:?}");
        let ok = consult_from_text(
            "```json\n{\"action\":\"park\",\"why\":\"nothing else is feasible\"}\n```", &b, home, tmp);
        assert!(matches!(ok, Ok(Intervention::Park { .. })), "{ok:?}");
    }

    #[test]
    fn a_due_consult_without_a_blocker_parks_instead_of_looping() {
        let mut w = sl("W", Phase::Waiting { step: Step::Consult, until: NOW, reason: "r".into() }, 0);
        w.author = Some("claude".into());
        w.consult_pending = None;
        let board = Arc::new(Mutex::new(vec![w]));
        let steps: Arc<dyn RunSteps> = Arc::new(ScriptedSteps::new(vec![], vec![]));
        let mut events = vec![];
        round(&board, &duo(), &caps_at(NOW, &["claude", "codex"]), &steps, &mut events);
        let g = board.lock().unwrap();
        assert_eq!(g[0].phase, Phase::Parked("consulted the Orchestrator without a blocker".into()));
        assert!(events.iter().any(|e| e.kind == "parked"), "{:?}", kinds(&events));
    }

    #[test]
    fn a_down_park_without_detail_says_no_detail() {
        let mut w = sl("W", Phase::Waiting { step: Step::Consult, until: NOW, reason: "r".into() }, 0);
        w.author = Some("claude".into());
        let down = Caps { orchestrator: OrchestratorState::Down, ..caps_at(NOW, &["claude", "codex"]) };
        assert_eq!(plan(&[w], &duo(), &down, &HashMap::new(), 0),
            vec![Action::Park { story: "W".into(), reason: "Orchestrator unavailable: (no detail)".into(), blocked: false }]);
    }

    /// A story with a real file, for story-keyed run tests.
    fn story_with_file(id: &str) -> StoryLoop {
        let f = std::env::temp_dir().join(format!("mezkaa_sro_{id}_{}.md", std::process::id()));
        std::fs::write(&f, format!("---\nid: {id}\ntitle: T\n---\nbody\n")).unwrap();
        let mut l = sl(id, Phase::Consulting, 0);
        l.file = f.to_string_lossy().to_string();
        l
    }

    fn ok_run(output: &str) -> ObservedRun {
        (WorkerOutcome::Completed, crate::outcome::EngineRun {
            exit: crate::outcome::RunExit::Ok,
            output: output.into(),
            signals: Default::default(),
        })
    }

    #[test]
    fn story_keyed_consults_run_concurrently_beside_a_planning_call() {
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        let (a, b) = (story_with_file("CA"), story_with_file("CB"));
        // Three parties must be inside their runs at once: two consults and a plan call.
        let gate = std::sync::Barrier::new(3);
        let observe = |_: &str, _: &str, _: &mut dyn FnMut(crate::engine::KillHandle)| {
            gate.wait();
            Ok(ok_run("answer"))
        };
        std::thread::scope(|sc| {
            let h1 = sc.spawn(|| steps.story_read_only_run(&a, "codex", "/", "p", &observe));
            let h2 = sc.spawn(|| steps.story_read_only_run(&b, "codex", "/", "p", &observe));
            let plan = steps.plan_calls.run(|_| gate.wait()).map(|_| ());
            assert_eq!(plan, Ok(()), "a planning call beside consults is not refused");
            assert_eq!(h1.join().unwrap(), Ok("answer".to_string()));
            assert_eq!(h2.join().unwrap(), Ok("answer".to_string()));
        });
        // Slots are released: the same story can consult again.
        assert_eq!(steps.story_read_only_run(&a, "codex", "/", "p", &|_, _, _| Ok(ok_run("again"))), Ok("again".to_string()));
    }

    #[test]
    fn a_hard_stop_cancels_a_story_keyed_consult_before_it_starts() {
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        let a = story_with_file("CC");
        steps.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        let r = steps.story_read_only_run(&a, "codex", "/", "p", &|_, _, _| panic!("must not start"));
        assert_eq!(r, Err(WorkerOutcome::Cancelled));
    }

    #[test]
    fn a_consults_cost_and_rate_limit_reach_the_story() {
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        let a = story_with_file("CD");
        let rl = crate::outcome::RateLimitInfo {
            status: "allowed_warning".into(),
            resets_at: Some(NOW + 100),
            window: None,
            utilization: 0.5,
            usage_resets_at: None,
        };
        let mut run = ok_run("answer");
        run.1.signals.cost_usd = Some(0.42);
        run.1.signals.rate_limit = Some(rl.clone());
        let r = steps.story_read_only_run(&a, "claude", "/", "p", &|_, _, _| Ok(run.clone()));
        assert_eq!(r, Ok("answer".to_string()));
        assert_eq!(steps.take_run_usd(&a), 0.42);
        assert_eq!(steps.take_run_health(&a).rate_limit, Some(rl));
    }

    #[test]
    fn munazirs_run_health_goes_to_its_own_engine_never_the_judges() {
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        let a = story_with_file("MZ");
        let reading = |u: f64| crate::outcome::RateLimitInfo {
            status: "allowed_warning".into(),
            resets_at: Some(NOW + 100),
            window: None,
            utilization: u,
            usage_resets_at: None,
        };
        let mut judge = ok_run("draft");
        judge.1.signals.cost_usd = Some(0.25);
        judge.1.signals.rate_limit = Some(reading(0.2));
        let mut munazir = ok_run("critique");
        munazir.1.signals.cost_usd = Some(0.5);
        munazir.1.signals.rate_limit = Some(reading(0.97));
        // The Orchestrator drafts, then Munazir (codex, near its limit) runs last.
        steps.story_read_only_run(&a, "claude", "/", "p", &|_, _, _| Ok(judge.clone())).unwrap();
        steps.side_read_only_run(&a, "codex", "/", "p", &|_, _, _| Ok(munazir.clone())).unwrap();
        assert_eq!(steps.take_run_usd(&a), 0.75, "Munazir's cost still goes to the story");
        assert_eq!(steps.take_run_health(&a).rate_limit, Some(reading(0.2)), "the judge's own reading stands");
        assert_eq!(
            steps.take_side_reports(&a),
            vec![EngineReport::Ran { engine: "codex".into(), outcome: Some(WorkerOutcome::Completed), rate_limit: Some(reading(0.97)) }]
        );
        assert!(steps.take_side_reports(&a).is_empty(), "consumed");
        // A failed Munazir run is reported under its engine too.
        let crashed = (WorkerOutcome::Crashed { detail: "boom".into() }, ok_run("").1);
        assert!(steps.side_read_only_run(&a, "codex", "/", "p", &|_, _, _| Ok(crashed.clone())).is_err());
        assert!(matches!(&steps.take_side_reports(&a)[..], [EngineReport::Ran { engine, outcome: Some(WorkerOutcome::Crashed { .. }), .. }] if engine == "codex"));
        assert_eq!(steps.take_run_health(&a).rate_limit, None);
    }

    #[test]
    fn reap_reports_a_debates_side_runs_under_their_own_engine() {
        let mut l = sl("A", Phase::Resolving, 0);
        l.author = Some("claude".into());
        let board = Arc::new(Mutex::new(vec![l]));
        let steps: Arc<dyn RunSteps> = Arc::new(MockSteps::new());
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let c = caps_at(NOW, &["claude", "codex"]);
        let mut inflight: HashMap<String, usize> = HashMap::from([("claude".to_string(), 1)]);
        let side = EngineReport::Ran { engine: "codex".into(), outcome: Some(WorkerOutcome::Completed), rate_limit: None };
        let comp = Completion::Resolve {
            story: "A".into(),
            engine: "claude".into(),
            result: ResolveResult {
                decision: Ok(crate::decision::JudgeDecision {
                    answer: "do A".into(),
                    basis: crate::decision::Basis::SpecDerived,
                    rationale: "r".into(),
                    debate: vec![],
                }),
                pending: pending_stub(),
            },
            stats: RunStats::default(),
            signals_rate_limit: None,
            side_reports: vec![side.clone()],
        };
        let mut qc = 0usize;
        let reports = reap(&board, comp, &mut inflight, &mut qc, &steps, &mut |_| {}, &KeepAlive::default(), NOW, &view_of(&engines, &c), &c);
        assert_eq!(reports, vec![
            EngineReport::Ran { engine: "claude".into(), outcome: Some(WorkerOutcome::Completed), rate_limit: None },
            side,
        ]);
        assert_eq!(inflight.get("claude"), Some(&0));
        assert_eq!(inflight.get("codex"), None, "Munazir held no slot");
    }

    #[test]
    fn auth_failure_is_never_consulted() {
        let mut a = sl("A", Phase::Authoring, 0);
        a.author = Some("claude".into());
        a.retry.login_rechecked = true;
        let board = Arc::new(Mutex::new(vec![a]));
        let steps: Arc<dyn RunSteps> = Arc::new(ScriptedSteps::new(vec![], vec![]));
        let engines = vec!["claude".to_string()];
        let c = caps_at(NOW, &["claude"]);
        assert_eq!(c.orchestrator, OrchestratorState::Up("claude".into()), "the Orchestrator is up");
        let mut inflight = HashMap::from([("claude".to_string(), 1)]);
        let mut qc = 0usize;
        let mut events = vec![];
        let mut emit = |e: JudgeEvent| events.push(e);
        let outcome = RunOutcome::Interrupted(WorkerOutcome::AuthFailure { detail: "401".into() });
        reap(&board, author_done("A", outcome), &mut inflight, &mut qc, &steps, &mut emit, &KeepAlive::default(), NOW, &view_of(&engines, &c), &c);
        let g = board.lock().unwrap();
        assert!(matches!(&g[0].phase, Phase::Parked(r) if r.starts_with("auth failure persists although the login probe passes")),
            "a login is not project-fixable: {:?}", g[0].phase);
        assert_eq!(g[0].consult_pending, None);
    }

    #[test]
    fn decision_goes_to_the_orchestrator_even_when_it_is_the_author() {
        let mut c = caps_at(NOW, &["claude", "codex"]);
        c.orchestrator = OrchestratorState::Up("claude".into());
        assert_eq!(plan(&[asking("A", "claude")], &duo(), &c, &HashMap::new(), 0),
            vec![Action::Resolve { story: "A".into(), judge: "claude".into() }]);
        let mut w = sl("W", Phase::Waiting { step: Step::Resolve, until: NOW, reason: "r".into() }, 0);
        w.author = Some("claude".into());
        w.judge_pending = Some(pending_stub());
        assert_eq!(plan(&[w], &duo(), &c, &HashMap::new(), 0),
            vec![Action::Resolve { story: "W".into(), judge: "claude".into() }], "a Judge restart too");
        // The Orchestrator's slots are respected: both busy, the question waits.
        let busy = HashMap::from([("claude".to_string(), 2)]);
        let mut running = sl("B", Phase::Consulting, 1);
        running.consult_pending = Some(blocker(BlockerKind::Stuck, Step::Author, "timed out"));
        assert_eq!(plan(&[asking("A", "claude"), running], &duo(), &c, &busy, 0), vec![]);
    }

    #[test]
    fn a_stale_consult_result_is_dropped_and_frees_the_slot() {
        // A Stop requeued the story while its consult ran: the board wins.
        let mut l = sl("A", Phase::Ready, 0);
        l.consult_pending = Some(blocker(BlockerKind::Stuck, Step::Author, "timed out"));
        let board = Arc::new(Mutex::new(vec![l]));
        let mut inflight = HashMap::from([("codex".to_string(), 1)]);
        let events = reap_one(&board, consult_done("A", Ok(Ok(Intervention::Repair { instruction: "x".into() }))), &mut inflight);
        assert_eq!(inflight.get("codex"), Some(&0), "the slot is still released");
        let g = board.lock().unwrap();
        assert_eq!(g[0].phase, Phase::Ready);
        assert!(g[0].repairs.is_empty() && g[0].continuation.is_none() && g[0].attempts.is_empty());
        assert!(events.is_empty(), "{:?}", kinds(&events));
    }

    #[test]
    fn consult_state_is_session_memory() {
        // The budget, grants and a pending consult live on this session's board
        // only: waiting for the Orchestrator writes no status, so the next
        // session reads the story back as `in_progress` → Ready, budget fresh.
        let story = ParsedStory {
            frontmatter: crate::stories::Frontmatter {
                id: "S-1".into(), title: "T".into(), status: Some("in_progress".into()), ..Default::default()
            },
            body: String::new(), file: "S-1.md".into(), error: None,
        };
        let l = StoryLoop::from_parsed(&story, 0);
        assert_eq!(l.phase, Phase::Ready);
        assert!(l.repairs.is_empty() && l.grants.is_empty() && l.consult_pending.is_none());
        let b = blocker(BlockerKind::Stuck, Step::Author, "timed out");
        assert!(!is_in_flight(&Phase::AwaitingOrchestrator(b)), "waiting holds no slot");
        assert!(is_in_flight(&Phase::Consulting), "a consult run holds one");
        assert_eq!(step_name(Step::Consult), "consult");
    }

    #[test]
    fn with_why_goes_before_the_attempts_tail() {
        assert_eq!(with_why("permission denied: X", "outside the project"), "permission denied: X. Why: outside the project");
        assert_eq!(with_why("permission denied: X. Attempts: 14:02 a; 14:03 b", "no"),
            "permission denied: X. Why: no. Attempts: 14:02 a; 14:03 b");
    }

    #[test]
    fn with_why_and_with_attempts_leave_one_full_stop() {
        assert_eq!(with_why("checks still failing: x.", "The gate forbids it."), "checks still failing: x. Why: The gate forbids it");
        assert_eq!(with_why("permission denied: X. Attempts: 14:02 a", "no."), "permission denied: X. Why: no. Attempts: 14:02 a");
        assert_eq!(with_attempts("stuck. Why: no more.", &["1 fix round".into()]), "stuck. Why: no more. Attempts: 1 fix round");
        assert_eq!(with_attempts("cut short\u{2026}", &["1 fix round".into()]), "cut short\u{2026}. Attempts: 1 fix round");
        assert_eq!(with_attempts("kept.", &[]), "kept.");
    }

    #[test]
    fn a_reason_built_by_with_why_and_with_attempts_splits_back() {
        let tried = vec!["1 fix round".to_string(), "14:02 Judge: A → author runs again".to_string()];
        let r = with_why(&with_attempts("checks still failing: x.", &tried), "The gate forbids it.");
        assert_eq!(
            crate::timeline::split_attempts(&r),
            ("checks still failing: x".to_string(), "The gate forbids it".to_string(), tried)
        );
    }

    #[test]
    fn ruling_line_is_one_cut_defused_line() {
        assert_eq!(ruling_line("A: use decimal units"), "A: use decimal units");
        let long = "x".repeat(150);
        assert_eq!(ruling_line(&long), format!("{}\u{2026}", "x".repeat(100)));
        assert_eq!(
            ruling_line("keep it; drop the check. Why: x. Attempts: y\nsecond line"),
            "keep it, drop the check. Why - x. Attempts - y second line"
        );
    }

    #[test]
    fn a_ruling_shows_in_what_mezkaa_tried() {
        let hhmm = crate::outcome::local_hhmm(NOW);
        // Continuation branch.
        let mut l = sl("A", Phase::Resolving, 0);
        l.author = Some("claude".into());
        l.iter = 1;
        l.judge_pending = Some(pending_stub());
        let board = Arc::new(Mutex::new(vec![l]));
        let steps: Arc<dyn RunSteps> = Arc::new(MockSteps::new());
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let c = caps_at(NOW, &["claude", "codex"]);
        let mut inflight: HashMap<String, usize> = HashMap::from([("codex".to_string(), 1)]);
        let mut qc = 0usize;
        let comp = Completion::Resolve {
            story: "A".into(),
            engine: "codex".into(),
            result: ResolveResult {
                decision: Ok(judged("A: use decimal units", crate::decision::Basis::SpecDerived)),
                pending: pending_stub(),
            },
            stats: RunStats::default(),
            signals_rate_limit: None,
            side_reports: vec![],
        };
        let mut emit = |_e: JudgeEvent| {};
        reap(&board, comp, &mut inflight, &mut qc, &steps, &mut emit, &KeepAlive::default(), NOW, &view_of(&engines, &c), &c);
        let line = format!("{hhmm} Judge: A: use decimal units \u{2192} author runs again");
        let b = board.lock().unwrap();
        assert_eq!(b[0].attempts.last(), Some(&line));
        assert_eq!(tried_list(&b[0]), vec!["1 fix round".to_string(), line]);
    }

    #[test]
    fn a_blocked_ruling_parks_at_once_with_the_attempts() {
        let mut l = sl("A", Phase::Resolving, 0);
        l.author = Some("claude".into());
        l.iter = 1;
        l.judge_pending = Some(pending_stub());
        let board = Arc::new(Mutex::new(vec![l]));
        let mock = Arc::new(ScriptedSteps::new(vec![], vec![]));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let c = caps_at(NOW, &["claude", "codex"]);
        let mut inflight: HashMap<String, usize> = HashMap::from([("codex".to_string(), 1)]);
        let mut qc = 0usize;
        let comp = Completion::Resolve {
            story: "A".into(),
            engine: "codex".into(),
            result: ResolveResult {
                decision: Ok(judged("Remove the cap-probe check", crate::decision::Basis::Blocked)),
                pending: pending_stub(),
            },
            stats: RunStats::default(),
            signals_rate_limit: None,
            side_reports: vec![],
        };
        let mut events: Vec<JudgeEvent> = vec![];
        let mut emit = |e: JudgeEvent| events.push(e);
        reap(&board, comp, &mut inflight, &mut qc, &steps, &mut emit, &KeepAlive::default(), NOW, &view_of(&engines, &c), &c);
        let b = board.lock().unwrap();
        let Phase::Parked(reason) = &b[0].phase else { panic!("{:?}", b[0].phase) };
        assert!(reason.starts_with("needs the owner: Remove the cap-probe check"), "{reason}");
        assert!(reason.ends_with(". Attempts: 1 fix round"), "{reason}");
        assert_eq!(events.iter().filter(|e| e.kind == "parked").count(), 1);
        assert_eq!(b[0].continuation, None);
        assert!(mock.calls().is_empty(), "no author run: {:?}", mock.calls());
        assert_eq!(*mock.logged.lock().unwrap(), vec!["(parked \u{2014} needs the owner) Remove the cap-probe check|true".to_string()]);
    }

    /// Run one Blocked-basis Judge answer through `reap` on a story with one fix round; the park reason.
    fn park_reason_for_blocked_answer(answer: &str) -> String {
        let mut l = sl("A", Phase::Resolving, 0);
        l.author = Some("claude".into());
        l.iter = 1;
        l.judge_pending = Some(pending_stub());
        let board = Arc::new(Mutex::new(vec![l]));
        let mock = Arc::new(ScriptedSteps::new(vec![], vec![]));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let c = caps_at(NOW, &["claude", "codex"]);
        let mut inflight: HashMap<String, usize> = HashMap::from([("codex".to_string(), 1)]);
        let mut qc = 0usize;
        let comp = Completion::Resolve {
            story: "A".into(),
            engine: "codex".into(),
            result: ResolveResult {
                decision: Ok(judged(answer, crate::decision::Basis::Blocked)),
                pending: pending_stub(),
            },
            stats: RunStats::default(),
            signals_rate_limit: None,
            side_reports: vec![],
        };
        let mut events: Vec<JudgeEvent> = vec![];
        let mut emit = |e: JudgeEvent| events.push(e);
        reap(&board, comp, &mut inflight, &mut qc, &steps, &mut emit, &KeepAlive::default(), NOW, &view_of(&engines, &c), &c);
        let b = board.lock().unwrap();
        let Phase::Parked(reason) = &b[0].phase else { panic!("{:?}", b[0].phase) };
        assert_eq!(
            *mock.logged.lock().unwrap(),
            vec![format!("(parked \u{2014} needs the owner) {}|true", answer.trim())],
            "the decision log keeps the answer as given"
        );
        reason.clone()
    }

    #[test]
    fn a_blocked_answer_with_separators_does_not_break_the_park_reason() {
        let reason = park_reason_for_blocked_answer("Disable X. Attempts: raise the cap. Why: because");
        assert_eq!(
            crate::timeline::split_attempts(&reason),
            (
                "needs the owner: Disable X. Attempts - raise the cap. Why - because".to_string(),
                String::new(),
                vec!["1 fix round".to_string()]
            ),
            "{reason}"
        );
    }

    #[test]
    fn a_long_blocked_answer_is_cut_in_the_park_reason() {
        let reason = park_reason_for_blocked_answer(&"y".repeat(400));
        let (head, _, _) = crate::timeline::split_attempts(&reason);
        assert_eq!(head, format!("needs the owner: {}\u{2026}", "y".repeat(300)), "{reason}");
    }

    #[test]
    fn a_blocked_scope_decision_is_logged_as_cannot_decide() {
        // Spec: a scope decision's `blocked` ruling is treated as `CannotDecide`;
        // the log and the Timeline say so too.
        let board = Arc::new(Mutex::new(vec![awaiting_scope_ruling()]));
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let mock = Arc::new(ScriptedSteps::new(vec![], vec![]));
        mock.resolves.lock().unwrap().push_back(Ok(judged("x", crate::decision::Basis::Blocked)));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let mut events = vec![];
        round(&board, &engines, &caps_at(NOW, &["claude", "codex"]), &steps, &mut events);
        let must_remove = format!("{SCOPE_ISSUE}{}", crate::scope::REMOVE_RULING);
        assert_eq!(board.lock().unwrap()[0].phase, Phase::Reviewed(Verdict::Fail(vec![must_remove])));
        assert_eq!(*mock.logged_basis.lock().unwrap(), vec!["cannot-decide"]);
        let d: Vec<_> = events.iter().filter(|e| e.kind == "decision").collect();
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].verdict.as_deref(), Some("cannot-decide"));
        assert!(!events.iter().any(|e| e.kind == "parked"), "{:?}", kinds(&events));
    }

    #[test]
    fn a_parking_ruling_for_a_story_that_moved_on_leaves_it_alone() {
        let mut l = sl("A", Phase::Resolving, 0);
        l.author = Some("claude".into());
        l.iter = 1;
        l.judge_pending = Some(pending_stub());
        let board = Arc::new(Mutex::new(vec![l]));
        let mut m = ScriptedSteps::new(vec![], vec![]);
        m.stop_on_log = true;
        *m.board.lock().unwrap() = Some(Arc::clone(&board));
        let mock = Arc::new(m);
        let steps: Arc<dyn RunSteps> = mock.clone();
        let comp = Completion::Resolve {
            story: "A".into(),
            engine: "codex".into(),
            result: ResolveResult {
                decision: Ok(judged("Remove the cap-probe check", crate::decision::Basis::Blocked)),
                pending: pending_stub(),
            },
            stats: RunStats::default(),
            signals_rate_limit: None,
            side_reports: vec![],
        };
        let mut inflight: HashMap<String, usize> = HashMap::from([("codex".to_string(), 1)]);
        let mut qc = 0usize;
        let mut events = vec![];
        let mut emit = |e: JudgeEvent| events.push(e);
        reap(&board, comp, &mut inflight, &mut qc, &steps, &mut emit, &KeepAlive::default(), NOW, &EngineView::default(), &caps(2, 3));
        assert_eq!(board.lock().unwrap()[0].phase, Phase::Ready, "the Stop's phase stands");
        assert!(!events.iter().any(|e| e.kind == "parked"), "{:?}", kinds(&events));
    }

    #[test]
    fn a_ruling_for_a_story_that_moved_on_adds_no_attempt_line() {
        let mut l = sl("A", Phase::Resolving, 0);
        l.author = Some("claude".into());
        l.iter = 1;
        l.judge_pending = Some(pending_stub());
        let board = Arc::new(Mutex::new(vec![l]));
        let mut m = ScriptedSteps::new(vec![], vec![]);
        m.stop_on_log = true;
        *m.board.lock().unwrap() = Some(Arc::clone(&board));
        let mock = Arc::new(m);
        let steps: Arc<dyn RunSteps> = mock.clone();
        let comp = Completion::Resolve {
            story: "A".into(),
            engine: "codex".into(),
            result: ResolveResult {
                decision: Ok(judged("A: keep", crate::decision::Basis::SpecDerived)),
                pending: pending_stub(),
            },
            stats: RunStats::default(),
            signals_rate_limit: None,
            side_reports: vec![],
        };
        let mut inflight: HashMap<String, usize> = HashMap::from([("codex".to_string(), 1)]);
        let mut qc = 0usize;
        let mut events = vec![];
        let mut emit = |e: JudgeEvent| events.push(e);
        reap(&board, comp, &mut inflight, &mut qc, &steps, &mut emit, &KeepAlive::default(), NOW, &EngineView::default(), &caps(2, 3));
        let b = board.lock().unwrap();
        assert_eq!(b[0].phase, Phase::Ready, "the Stop's phase stands");
        assert!(b[0].attempts.is_empty(), "{:?}", b[0].attempts);
    }

    #[test]
    fn a_scope_ruling_shows_in_what_mezkaa_tried() {
        let hhmm = crate::outcome::local_hhmm(NOW);
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let c = caps_at(NOW, &["claude", "codex"]);
        for (answer, text) in [
            (format!("A: keep \u{2014} {SCOPE_WHY}"), "keep the out-of-scope change \u{2192} continue to review"),
            ("B: remove".to_string(), "remove the out-of-scope change \u{2192} fix round"),
        ] {
            let board = Arc::new(Mutex::new(vec![awaiting_scope_ruling()]));
            let mock = Arc::new(ScriptedSteps::new(vec![], vec![]));
            mock.resolves.lock().unwrap().push_back(Ok(judged(&answer, crate::decision::Basis::SpecDerived)));
            let steps: Arc<dyn RunSteps> = mock.clone();
            let mut events = vec![];
            round(&board, &engines, &c, &steps, &mut events);
            assert_eq!(board.lock().unwrap()[0].attempts, vec![format!("{hhmm} Judge: {text}")]);
        }
    }

    // ---- Task 18: engine roles ----------------------------------------------

    /// `caps_at` with the session's implementers and reviewers.
    fn caps_roles(now: u64, available: &[&str], implementers: &[&str], reviewers: &[&str]) -> Caps {
        let v = |xs: &[&str]| xs.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        Caps { implementers: v(implementers), reviewers: v(reviewers), ..caps_at(now, available) }
    }

    #[test]
    fn author_is_only_picked_from_implementers() {
        // codex is enabled and free; only claude implements, one story at a time.
        let mut c = Caps { max_parallel: 4, ..caps_roles(NOW, &["claude", "codex"], &["claude"], &[]) };
        c.engine_parallel.insert("claude".into(), 1);
        let mut b = sl("B", Phase::Ready, 1);
        b.assigned_author = Some("codex".into()); // the plan's pick, not an implementer
        let board = vec![sl("A", Phase::Ready, 0), b.clone()];
        assert_eq!(dispatches(&plan(&board, &duo(), &c, &HashMap::new(), 0)), vec![("A".to_string(), "claude".to_string())],
            "B waits for claude; codex never authors");
        assert_eq!(dispatches(&plan(&[b], &duo(), &c, &HashMap::new(), 0)), vec![("B".to_string(), "claude".to_string())]);
        // A due author restart whose engine was codex goes to claude.
        let mut w = sl("W", Phase::Waiting { step: Step::Author, until: NOW, reason: "r".into() }, 0);
        w.author = Some("codex".into());
        assert_eq!(dispatches(&plan(&[w], &duo(), &c, &HashMap::new(), 0)), vec![("W".to_string(), "claude".to_string())]);
        // A fix (or a repair's fix round) of a story codex authored runs on claude.
        let mut f = sl("F", Phase::Reviewed(Verdict::Fail(vec!["x".into()])), 0);
        f.author = Some("codex".into());
        assert_eq!(plan(&[f], &duo(), &c, &HashMap::new(), 0), vec![Action::Fix { story: "F".into(), author: "claude".into() }]);
        let mut r = sl("R", Phase::Waiting { step: Step::Fix, until: NOW, reason: "repair".into() }, 0);
        r.author = Some("codex".into());
        assert_eq!(plan(&[r], &duo(), &c, &HashMap::new(), 0), vec![Action::Fix { story: "R".into(), author: "claude".into() }]);
        // claude paused: nothing starts, and the session waits for it rather than drain.
        let paused = caps_roles(NOW, &["codex"], &["claude"], &[]);
        assert_eq!(plan(&[sl("A", Phase::Ready, 0)], &duo(), &paused, &HashMap::new(), 0), vec![]);
    }

    #[test]
    fn reviewer_is_only_picked_from_reviewers_and_differs_from_author() {
        let engines = engines3();
        let review = |l: StoryLoop, c: &Caps| plan(&[l], &engines, c, &HashMap::new(), 0);
        let rev = |story: &str, r: &str| vec![Action::Review { story: story.into(), reviewer: r.into() }];
        // agy is free, but only codex reviews.
        let c = caps_roles(NOW, &["claude", "codex", "agy"], &[], &["codex"]);
        assert_eq!(review(authored_by("A", "claude"), &c), rev("A", "codex"));
        // The plan's reviewer is honoured only when it is a reviewer.
        let mut l = authored_by("A", "claude");
        l.assigned_reviewer = Some("agy".into());
        assert_eq!(review(l, &c), rev("A", "codex"));
        let c2 = caps_roles(NOW, &["claude", "codex", "agy"], &[], &["codex", "agy"]);
        let mut l = authored_by("A", "claude");
        l.assigned_reviewer = Some("agy".into());
        assert_eq!(review(l, &c2), rev("A", "agy"));
        // A reviewer set holding the author: another reviewer still reviews.
        let c3 = caps_roles(NOW, &["claude", "codex", "agy"], &[], &["claude", "codex"]);
        assert_eq!(review(authored_by("A", "claude"), &c3), rev("A", "codex"));
        // Reviewers only the author's engine: it reviews itself (single-engine path).
        let c4 = caps_roles(NOW, &["claude", "codex", "agy"], &[], &["claude"]);
        assert_eq!(review(authored_by("A", "claude"), &c4), rev("A", "claude"));
        // A due review restart stays within the reviewers too.
        let mut w = authored_by("A", "claude");
        w.phase = Phase::Waiting { step: Step::Review, until: NOW, reason: "r".into() };
        assert_eq!(review(w, &c), rev("A", "codex"));
    }

    #[test]
    fn paused_reviewer_waits_instead_of_self_review() {
        let engines = duo();
        // codex, the only reviewer, is paused: no review dispatch, no claude
        // review, and no Halt (the session waits for codex).
        let c = caps_roles(NOW, &["claude"], &["claude"], &["codex"]);
        assert_eq!(plan(&[authored_by("A", "claude")], &engines, &c, &HashMap::new(), 0), vec![]);
        // codex busy (at its cap, reviewing B): the same.
        let mut busy = caps_roles(NOW, &["claude", "codex"], &["claude"], &["codex"]);
        busy.engine_parallel.insert("codex".into(), 1);
        let inflight = HashMap::from([("codex".to_string(), 1usize)]);
        let mut b = authored_by("B", "claude");
        b.phase = Phase::Reviewing;
        assert_eq!(plan(&[authored_by("A", "claude"), b], &engines, &busy, &inflight, 0), vec![]);
        // Driven through the executor: nothing runs until codex is back.
        let board = Arc::new(Mutex::new(vec![authored_by("A", "claude")]));
        let mock = Arc::new(ScriptedSteps::new(vec![], vec![]));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let mut events = vec![];
        assert_eq!(round(&board, &engines, &c, &steps, &mut events), SessionMode::Running);
        assert!(mock.calls().is_empty(), "{:?}", mock.calls());
        round(&board, &engines, &caps_roles(NOW, &["claude", "codex"], &["claude"], &["codex"]), &steps, &mut events);
        assert_eq!(mock.calls(), vec!["review:A:codex"]);
    }

    #[test]
    fn switch_engine_stays_within_implementers() {
        let engines = duo();
        let crash = || RunOutcome::Interrupted(WorkerOutcome::Crashed { detail: "boom".into() });
        let board = Arc::new(Mutex::new(vec![sl("A", Phase::Ready, 0)]));
        let mock = Arc::new(ScriptedSteps::new(vec![crash(), crash(), crash(), crash()], vec![]));
        let steps: Arc<dyn RunSteps> = mock.clone();
        // codex is free, but only claude implements: claude restarts, then the
        // story parks (no repair budget here); it never switches to codex.
        let c = Caps { max_repairs: 0, ..caps_roles(NOW, &["claude", "codex"], &["claude"], &["codex"]) };
        let mut events = vec![];
        for _ in 0..5 {
            round(&board, &engines, &c, &steps, &mut events);
        }
        assert_eq!(mock.calls(), vec!["author:A:claude", "author:A:claude", "author:A:claude"]);
        assert!(matches!(&board.lock().unwrap()[0].phase, Phase::Parked(_)), "{:?}", board.lock().unwrap()[0].phase);
        // A rate limit (a free switch with a second implementer) waits for claude's reset.
        let board = Arc::new(Mutex::new(vec![sl("B", Phase::Ready, 0)]));
        let mock = Arc::new(ScriptedSteps::new(
            vec![RunOutcome::Interrupted(WorkerOutcome::RateLimited { resets_at: Some(NOW + 600) })],
            vec![],
        ));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let c = caps_roles(NOW, &["claude", "codex"], &["claude"], &["codex"]);
        round(&board, &engines, &c, &steps, &mut events);
        {
            let b = board.lock().unwrap();
            assert!(matches!(&b[0].phase, Phase::Waiting { until, .. } if *until > NOW), "waits: {:?}", b[0].phase);
            assert_eq!(b[0].avoid_engine, None, "no switch away from the only implementer");
        }
        round(&board, &engines, &c, &steps, &mut events);
        assert_eq!(mock.calls(), vec!["author:B:claude"], "nothing on codex while claude is limited");
    }

    #[test]
    fn rate_limited_reviewer_switch_stays_within_reviewers() {
        // codex, the only reviewer, is rate-limited: the review waits for its
        // reset; agy (free) and claude (the author) never review.
        let engines = engines3();
        let board = Arc::new(Mutex::new(vec![authored_by("A", "claude")]));
        let mock = Arc::new(ScriptedSteps::new(vec![], vec![]));
        mock.reviews.lock().unwrap().push_back(Err(WorkerOutcome::RateLimited { resets_at: Some(NOW + 600) }));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let c = caps_roles(NOW, &["claude", "codex", "agy"], &["claude"], &["codex"]);
        let mut events = vec![];
        round(&board, &engines, &c, &steps, &mut events);
        assert!(matches!(&board.lock().unwrap()[0].phase, Phase::Waiting { step: Step::Review, until, .. } if *until > NOW));
        round(&board, &engines, &c, &steps, &mut events);
        assert_eq!(mock.calls(), vec!["review:A:codex"]);
        let later = caps_roles(NOW + 700, &["claude", "codex", "agy"], &["claude"], &["codex"]);
        round(&board, &engines, &later, &steps, &mut events);
        assert_eq!(mock.calls(), vec!["review:A:codex", "review:A:codex"]);
    }

    #[test]
    fn user_target_setup_end_to_end() {
        // Orchestrator codex, Munazir claude, implementers [claude], reviewers [codex].
        let global = crate::engine_roles::EngineRoles {
            orchestrator: "codex".into(),
            munazir: "claude".into(),
            mohawer: String::new(),
            bahes: String::new(),
            naqed: String::new(),
            implementers: vec!["claude".into()],
            reviewers: vec!["codex".into()],
        };
        let engines = duo();
        let roles = crate::engine_roles::resolve(&global, &Default::default(), &engines).unwrap();
        assert_eq!((roles.orchestrator.as_str(), roles.munazir.as_str()), ("codex", "claude"));
        // The session loop's caps: the role sets, and the Orchestrator's engine.
        let c = Caps {
            implementers: roles.implementers.clone(),
            reviewers: roles.reviewers.clone(),
            orchestrator: OrchestratorState::Up(roles.orchestrator.clone()),
            ..caps_at(NOW, &["claude", "codex"])
        };
        let board = Arc::new(Mutex::new(vec![sl("A", Phase::Ready, 0)]));
        let question = crate::decision::parse_needs_decision(
            "NEEDS_DECISION:\nquestion: which approach?\noptions:\n  - A: do A\n  - B: do B\nrecommendation: A\ncontext: c\n",
        ).unwrap();
        let mock = Arc::new(ScriptedSteps::new(vec![RunOutcome::Question(question), RunOutcome::Completed], vec![]));
        mock.resolves.lock().unwrap().push_back(Ok(crate::decision::JudgeDecision {
            answer: "do A".into(),
            basis: crate::decision::Basis::SpecDerived,
            rationale: "r".into(),
            debate: vec![],
        }));
        // The review fails twice on the same finding: the Orchestrator is
        // consulted, and its repair runs as a fix round on the implementer.
        let finding = "the list does not scroll";
        for _ in 0..2 {
            mock.reviews.lock().unwrap().push_back(Ok(Verdict::Fail(vec![finding.into()])));
        }
        mock.consults.lock().unwrap().push_back(Ok(Ok(Intervention::Repair { instruction: "make the list scroll".into() })));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let mut events = vec![];
        for _ in 0..12 {
            if round(&board, &engines, &c, &steps, &mut events) == SessionMode::Stopped {
                break;
            }
        }
        assert_eq!(board.lock().unwrap()[0].phase, Phase::InReview, "{:?}", mock.calls());
        assert_eq!(
            mock.calls(),
            vec![
                "author:A:claude", "resolve:A:codex", "author:A:claude", "review:A:codex", "fix:A:claude",
                "review:A:codex", "consult:A:codex", "fix:A:claude", "review:A:codex", "final:A",
            ]
        );
        // The debate's Munazir runs on `roles.munazir` (RealSteps::resolve).
        assert_eq!(roles.munazir, "claude");
    }

    // ---- Task 20: a completed run blocked on a grantable path asks for a grant ----

    fn home_dir() -> PathBuf { std::env::var("HOME").map(PathBuf::from).unwrap_or_default() }

    /// A sandbox-block line refusing `path`, as `StreamSignals::sandbox_blocks` stores it.
    fn refusal_line(path: &str) -> String {
        format!("mkdir {path}: operation not permitted (in: go test ./...)")
    }

    fn dogfood_dir() -> PathBuf { home_dir().join("Library/Caches/lumen-dogfood") }

    /// The `GrantableRefusal` an author/fix run that refused `dogfood_dir()` settles to.
    fn dogfood_refusal() -> RunOutcome {
        let path = dogfood_dir().join("x.json");
        RunOutcome::GrantableRefusal { blocks: vec![refusal_line(&path.to_string_lossy())], path }
    }

    fn dogfood_signature() -> String {
        let RunOutcome::GrantableRefusal { blocks, .. } = dogfood_refusal() else { unreachable!() };
        crate::intervention::signature(&BlockerKind::Permission, &refusal_detail(&blocks))
    }

    fn completed_blocker_of(step: Step) -> Blocker {
        let RunOutcome::GrantableRefusal { blocks, .. } = dogfood_refusal() else { unreachable!() };
        let mut b = blocker(BlockerKind::Permission, step, &refusal_detail(&blocks));
        b.completed = true;
        b
    }

    #[test]
    fn refusal_detail_matches_the_failed_path_format() {
        // Same detail as `classify` gives a failed run, so Task 19's signature applies.
        let blocks = vec![refusal_line("/Users/t/Library/Caches/a/x"), refusal_line("/Users/t/.konan/y")];
        let mut s = crate::outcome::StreamSignals::default();
        s.sandbox_blocks = blocks.clone();
        s.is_error = true;
        let failed = crate::outcome::classify("claude", &crate::outcome::RunExit::Ok, &s);
        assert_eq!(failed, WorkerOutcome::PermissionDenied { detail: refusal_detail(&blocks) });
    }

    #[test]
    fn completed_refusal_escalates_only_new_grantable_blocks() {
        let (h, t) = (PathBuf::from("/Users/t"), PathBuf::from("/var/folders/ab/T"));
        let writable = vec![h.join("CodeHub/p/.mezkaa/wt/story-S1"), t.clone()];
        let dog = refusal_line("/Users/t/Library/Caches/lumen-dogfood/x.json");
        let ssh = refusal_line("/Users/t/.ssh/config");
        let got = completed_refusal(&[], &[ssh.clone(), dog.clone()], &writable, &[], &h, &t);
        assert_eq!(got, Some(RunOutcome::GrantableRefusal {
            blocks: vec![dog.clone()],
            path: PathBuf::from("/Users/t/Library/Caches/lumen-dogfood/x.json"),
        }));
        assert_eq!(completed_refusal(&[], &[ssh], &writable, &[], &h, &t), None, "never grantable: a warning only");
        assert_eq!(completed_refusal(&[], &[], &writable, &[], &h, &t), None);
        let sig = crate::intervention::signature(&BlockerKind::Permission, &refusal_detail(&[dog.clone()]));
        assert_eq!(completed_refusal(&[sig], &[dog], &writable, &[], &h, &t), None, "this blocker had its round");
    }

    #[test]
    fn settle_observed_escalates_a_committed_run_with_a_grantable_refusal() {
        let wt = std::env::temp_dir().join(format!("mezkaa_t20_wt_{}", std::process::id()));
        let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(vec![]));
        let mut steps = real_steps(Arc::new(Mutex::new(vec![])));
        let ev = events.clone();
        steps.emit_judge = Arc::new(move |e: JudgeEvent| ev.lock().unwrap().push(e.reason.unwrap_or_default()));
        let path = dogfood_dir().join("x.json");
        let dog = refusal_line(&path.to_string_lossy());
        let ssh = refusal_line(&home_dir().join(".ssh/config").to_string_lossy());
        let observed = |blocks: Vec<String>, output: &str| {
            let mut signals = crate::outcome::StreamSignals::default();
            signals.sandbox_blocks = blocks;
            let run = crate::outcome::EngineRun { exit: crate::outcome::RunExit::Ok, output: output.into(), signals };
            Some((WorkerOutcome::Completed, run))
        };
        let story = sl("S1", Phase::Authoring, 0);
        let settle = |story: &StoryLoop, o, committed| steps.settle_observed(story, "claude", o, committed, &wt, &[]);

        assert_eq!(settle(&story, observed(vec![ssh.clone(), dog.clone()], "done"), true),
            RunOutcome::GrantableRefusal { blocks: vec![dog.clone()], path: path.clone() });
        assert_eq!(*events.lock().unwrap(), vec![format!("warning: a command hit the sandbox: {ssh}")],
            "only the refusal that can never be granted is a warning");
        events.lock().unwrap().clear();

        // Uncommitted work never escalates: it is an error, as before.
        assert!(matches!(settle(&story, observed(vec![dog.clone()], "done"), false), RunOutcome::Errored(_)));
        // A question is answered first; the block stays a warning.
        let q = "NEEDS_DECISION:\nquestion: x?\noptions:\n  - A: y\nrecommendation: A\ncontext: c\n";
        assert!(matches!(settle(&story, observed(vec![dog.clone()], q), true), RunOutcome::Question(_)));
        // Already granted to the story: the policy's write roots hold it.
        let mut granted = story.clone();
        granted.grants = vec![dogfood_dir()];
        assert_eq!(settle(&granted, observed(vec![dog.clone()], "done"), true), RunOutcome::Completed);
        // The re-run after a grant hits the same blocker: it goes ahead as completed.
        let mut again = story.clone();
        again.repairs = vec![dogfood_signature()];
        events.lock().unwrap().clear();
        assert_eq!(settle(&again, observed(vec![dog.clone()], "done"), true), RunOutcome::Completed);
        assert_eq!(*events.lock().unwrap(), vec![format!("warning: a command hit the sandbox: {dog}")]);
        // A refusal inside the run's own worktree or $TMPDIR is already writable.
        let inside = refusal_line(&wt.join("go.sum").to_string_lossy());
        assert_eq!(settle(&story, observed(vec![inside], "done"), true), RunOutcome::Completed);
    }

    #[test]
    fn with_refusal_keeps_the_checks_verdict_unless_they_passed() {
        let r = dogfood_refusal();
        assert_eq!(with_refusal(RunOutcome::Completed, Some(r.clone())), (r.clone(), None));
        let RunOutcome::GrantableRefusal { blocks, .. } = r.clone() else { unreachable!() };
        let warning = Some(format!("warning: a command hit the sandbox: {}", blocks[0]));
        let failed = RunOutcome::ChecksFailed(vec!["check `go test` failed".into()]);
        assert_eq!(with_refusal(failed.clone(), Some(r.clone())), (failed, warning.clone()));
        let cancelled = RunOutcome::Errored("checks were cancelled".into());
        assert_eq!(with_refusal(cancelled.clone(), Some(r.clone())), (cancelled, warning));
        assert_eq!(with_refusal(RunOutcome::Completed, None), (RunOutcome::Completed, None));
        // The fleet sees a completed run: the engine did its job.
        assert_eq!(edit_run_report("claude", &r, None),
            EngineReport::Ran { engine: "claude".into(), outcome: Some(WorkerOutcome::Completed), rate_limit: None });
    }

    #[test]
    fn completed_refusal_consults_then_a_grant_reruns_the_step() {
        let board = Arc::new(Mutex::new(vec![sl("A", Phase::Ready, 0)]));
        let mock = Arc::new(ScriptedSteps::new(vec![dogfood_refusal()], vec![]));
        mock.consults.lock().unwrap().push_back(Ok(Ok(Intervention::Grant { paths: vec![dogfood_dir()], note: String::new() })));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let c = caps_at(NOW, &["claude", "codex"]);
        let mut events = vec![];
        round(&board, &duo(), &c, &steps, &mut events); // completed, but refused: waits for the Orchestrator
        let path = dogfood_dir().join("x.json");
        {
            let b = board.lock().unwrap();
            assert_eq!(b[0].phase, Phase::AwaitingOrchestrator(completed_blocker_of(Step::Author)));
            let line = format!("run finished but a write to {} was refused; asking the Orchestrator for a grant", path.display());
            assert!(b[0].attempts[0].ends_with(&format!("author/claude: {line}")), "{:?}", b[0].attempts);
            assert!(events.iter().any(|e| e.kind == "recovery" && e.reason.as_deref() == Some(line.as_str())), "{:?}", kinds(&events));
        }
        round(&board, &duo(), &c, &steps, &mut events); // consulted: a grant
        {
            let b = board.lock().unwrap();
            assert!(matches!(&b[0].phase, Phase::Waiting { step: Step::Author, until, .. } if *until == NOW), "{:?}", b[0].phase);
            assert_eq!(b[0].grants, vec![dogfood_dir()]);
            assert_eq!(b[0].repairs, vec![dogfood_signature()]);
        }
        round(&board, &duo(), &c, &steps, &mut events); // the author runs again, with the grant
        assert_eq!(mock.calls(), vec!["author:A:claude", "consult:A:codex", "author:A:claude"]);
        assert!(mock.blockers_seen.lock().unwrap()[0].completed);
        let conts = mock.continuations.lock().unwrap().clone();
        assert_eq!(conts[0], None);
        let note = conts[1].clone().unwrap_or_default();
        assert!(note.contains("finished") && note.contains(&path.display().to_string()), "{note}");
        assert!(note.contains(&format!("{} is now writable", dogfood_dir().display())), "{note}");
        assert!(note.contains("already committed") && note.contains("re-run the verification"), "{note}");
        assert!(note.contains("Do not start over"), "{note}");
        assert_eq!(board.lock().unwrap()[0].phase, Phase::Authored);
        assert!(!events.iter().any(|e| e.kind == "parked"), "{:?}", kinds(&events));
    }

    #[test]
    fn a_fix_runs_refusal_reruns_the_fix_round_with_its_issues() {
        let mut l = sl("A", Phase::Reviewed(Verdict::Fail(vec!["the cache is not written".into()])), 0);
        l.author = Some("claude".into());
        let board = Arc::new(Mutex::new(vec![l]));
        let mock = Arc::new(ScriptedSteps::new(vec![], vec![dogfood_refusal()]));
        mock.consults.lock().unwrap().push_back(Ok(Ok(Intervention::Grant { paths: vec![dogfood_dir()], note: String::new() })));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let c = caps_at(NOW, &["claude", "codex"]);
        let mut events = vec![];
        round(&board, &duo(), &c, &steps, &mut events);
        assert_eq!(board.lock().unwrap()[0].phase, Phase::AwaitingOrchestrator(completed_blocker_of(Step::Fix)));
        round(&board, &duo(), &c, &steps, &mut events);
        round(&board, &duo(), &c, &steps, &mut events);
        assert_eq!(mock.calls(), vec!["fix:A:claude", "consult:A:codex", "fix:A:claude"]);
        let seen = mock.fix_issues_seen.lock().unwrap().clone();
        assert_eq!(seen[1], seen[0], "the re-run fixes the same issues");
        let b = board.lock().unwrap();
        assert_eq!(b[0].iter, 1, "a re-run is the same fix round");
        assert_eq!(b[0].phase, Phase::Authored);
    }

    /// The story `A` after a completed-run refusal was consulted and answered
    /// with `answer` (each answer in turn, one round each).
    fn consulted_completed(answers: Vec<Result<Result<Intervention, Vec<String>>, WorkerOutcome>>) -> (Arc<Mutex<Vec<StoryLoop>>>, Arc<ScriptedSteps>, Vec<JudgeEvent>) {
        let board = Arc::new(Mutex::new(vec![sl("A", Phase::Ready, 0)]));
        let mock = Arc::new(ScriptedSteps::new(vec![dogfood_refusal()], vec![]));
        let n = answers.len();
        mock.consults.lock().unwrap().extend(answers);
        let steps: Arc<dyn RunSteps> = mock.clone();
        let c = caps_at(NOW, &["claude", "codex"]);
        let mut events = vec![];
        for _ in 0..=n {
            round(&board, &duo(), &c, &steps, &mut events);
        }
        (board, mock, events)
    }

    /// A completed run's story went on to review (not parked), with the
    /// warning, its blocker's round spent.
    fn assert_went_to_review(board: &Arc<Mutex<Vec<StoryLoop>>>, events: &[JudgeEvent]) {
        let b = board.lock().unwrap();
        assert_eq!(b[0].phase, Phase::Authored, "{:?}", b[0].attempts);
        assert!(!events.iter().any(|e| e.kind == "parked"), "{:?}", kinds(events));
        assert_eq!(b[0].repairs, vec![dogfood_signature()], "no second consult for it");
        assert_eq!(b[0].consult_pending, None);
        assert!(b[0].attempts.last().unwrap().ends_with("→ continue to review (the run completed)"), "{:?}", b[0].attempts);
        let RunOutcome::GrantableRefusal { blocks, .. } = dogfood_refusal() else { unreachable!() };
        let warning = format!("warning: a command hit the sandbox: {}", blocks[0]);
        assert!(events.iter().any(|e| e.reason.as_deref() == Some(warning.as_str())), "{events:?}");
    }

    #[test]
    fn a_completed_runs_consult_that_parks_goes_to_review() {
        let (board, mock, events) = consulted_completed(vec![Ok(Ok(Intervention::Park { why: "needs a human".into() }))]);
        assert_went_to_review(&board, &events);
        assert_eq!(mock.calls(), vec!["author:A:claude", "consult:A:codex"]);
        // The next round reviews it.
        let steps: Arc<dyn RunSteps> = mock.clone();
        let mut events = vec![];
        round(&board, &duo(), &caps_at(NOW, &["claude", "codex"]), &steps, &mut events);
        assert_eq!(mock.calls().last().unwrap(), "review:A:codex");
    }

    #[test]
    fn a_completed_runs_consult_that_repairs_or_is_refused_goes_to_review() {
        let (board, _, events) = consulted_completed(vec![Ok(Ok(Intervention::Repair { instruction: "use a temp dir".into() }))]);
        assert_went_to_review(&board, &events);
        // Refused once (asked again, the existing retry), then refused again.
        let refused = || Ok(Err(vec!["`~/.ssh` is not grantable".to_string()]));
        let (board, mock, events) = consulted_completed(vec![refused(), refused()]);
        assert_went_to_review(&board, &events);
        assert_eq!(mock.calls(), vec!["author:A:claude", "consult:A:codex", "consult:A:codex"]);
    }

    #[test]
    fn a_completed_runs_failed_consult_goes_to_review_after_its_restarts() {
        let crash = || Err(WorkerOutcome::Crashed { detail: "boom".into() });
        let n = KeepAlive::default().max_restarts as usize + 1;
        let (board, mock, events) = consulted_completed((0..n).map(|_| crash()).collect());
        assert_went_to_review(&board, &events);
        assert_eq!(mock.calls().iter().filter(|c| c.starts_with("consult:")).count(), n, "the consult's restarts are spent as before");
    }

    #[test]
    fn a_rerun_that_hits_the_same_block_goes_to_review_without_a_second_consult() {
        let board = Arc::new(Mutex::new(vec![sl("A", Phase::Ready, 0)]));
        let mock = Arc::new(ScriptedSteps::new(vec![dogfood_refusal(), dogfood_refusal()], vec![]));
        mock.consults.lock().unwrap().push_back(Ok(Ok(Intervention::Grant { paths: vec![dogfood_dir()], note: String::new() })));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let c = caps_at(NOW, &["claude", "codex"]);
        let mut events = vec![];
        for _ in 0..4 {
            round(&board, &duo(), &c, &steps, &mut events);
        }
        assert_eq!(mock.calls(), vec!["author:A:claude", "consult:A:codex", "author:A:claude", "review:A:codex"]);
        assert!(!events.iter().any(|e| e.kind == "parked"), "{:?}", kinds(&events));
        let RunOutcome::GrantableRefusal { blocks, .. } = dogfood_refusal() else { unreachable!() };
        let warning = format!("warning: a command hit the sandbox: {}", blocks[0]);
        assert!(events.iter().any(|e| e.reason.as_deref() == Some(warning.as_str())), "{events:?}");
    }

    #[test]
    fn a_completed_refusal_with_no_repair_budget_goes_straight_to_review() {
        let mut l = sl("A", Phase::Ready, 0);
        l.repairs = vec!["a".into(), "b".into(), "c".into()]; // max_repairs = 3
        let board = Arc::new(Mutex::new(vec![l]));
        let mock = Arc::new(ScriptedSteps::new(vec![dogfood_refusal()], vec![]));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let mut events = vec![];
        round(&board, &duo(), &caps_at(NOW, &["claude", "codex"]), &steps, &mut events);
        assert_eq!(board.lock().unwrap()[0].phase, Phase::Authored);
        assert_eq!(mock.calls(), vec!["author:A:claude"]);
        assert!(!events.iter().any(|e| e.kind == "parked"));
    }

    #[test]
    fn a_completed_blocker_is_not_parked_when_the_orchestrator_is_down() {
        let mut l = sl("A", Phase::AwaitingOrchestrator(completed_blocker_of(Step::Author)), 0);
        l.author = Some("claude".into());
        let mut w = sl("B", Phase::Waiting { step: Step::Consult, until: NOW, reason: "r".into() }, 1);
        w.author = Some("claude".into());
        w.consult_pending = Some(completed_blocker_of(Step::Author));
        let mut plain = sl("C", Phase::AwaitingOrchestrator(blocker(BlockerKind::Stuck, Step::Author, "timed out")), 2);
        plain.author = Some("claude".into());
        let board = Arc::new(Mutex::new(vec![l, w, plain]));
        let mock = Arc::new(ScriptedSteps::new(vec![], vec![]));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let c = caps_at(NOW, &["claude"]);
        let mut c = c;
        c.orchestrator = OrchestratorState::Down;
        let mut events = vec![];
        round(&board, &["claude".to_string()], &c, &steps, &mut events);
        let b = board.lock().unwrap();
        assert_eq!(b[0].phase, Phase::Authored, "{:?}", b[0].attempts);
        assert_eq!(b[1].phase, Phase::Authored, "{:?}", b[1].attempts);
        assert!(matches!(b[2].phase, Phase::Parked(_)), "an interrupted run's blocker still parks");
        assert!(mock.calls().is_empty());
    }

    // ---- Task 20, fix round 1 ----

    /// A sandbox-block line refusing a file in the grantable cache dir `name`.
    fn refusal_in(name: &str) -> (String, PathBuf) {
        let path = home_dir().join("Library/Caches").join(name).join("x.json");
        (refusal_line(&path.to_string_lossy()), path)
    }

    #[test]
    fn a_grant_note_names_the_path_the_grant_covers_not_the_first_block() {
        // M4: two block lines, only the second is under the granted dir.
        let (first, first_path) = refusal_in("other-cache");
        let (second, second_path) = refusal_in("lumen-dogfood");
        let mut b = blocker(BlockerKind::Permission, Step::Author, &refusal_detail(&[first, second]));
        b.completed = true;
        let mut l = sl("A", Phase::AwaitingOrchestrator(b.clone()), 0);
        let grant = Intervention::Grant { paths: vec![dogfood_dir()], note: String::new() };
        apply_intervention(&mut l, &b, grant, NOW, &mut |_| {});
        let note = l.continuation.clone().unwrap_or_default();
        assert!(note.contains(&format!("write to {}.", second_path.display())), "{note}");
        assert!(!note.contains(&first_path.display().to_string()), "{note}");
    }

    #[test]
    fn refused_paths_survives_odd_input() {
        use crate::intervention::refused_paths;
        for odd in ["", "/", "//", " / ", "/:", "(/)", "'/'", "\"\"", ":::", " (in: ", "(in: /a/b)"] {
            let _ = refused_paths(odd);
        }
        assert!(refused_paths("").is_empty());
        assert!(refused_paths("/").is_empty());
        // Trailing punctuation is trimmed.
        assert_eq!(refused_paths("open /Users/t/.konan/x."), vec![PathBuf::from("/Users/t/.konan/x")]);
        assert_eq!(refused_paths("wrote (/Users/t/.konan/x), failed"), vec![PathBuf::from("/Users/t/.konan/x")]);
        assert_eq!(refused_paths("open /Users/t/.konan/x;"), vec![PathBuf::from("/Users/t/.konan/x")]);
        // Non-ASCII paths and non-ASCII text around them are read without a panic.
        assert_eq!(refused_paths("mkdir /Users/t/.café/ñandú/日本: operation not permitted"),
            vec![PathBuf::from("/Users/t/.café/ñandú/日本")]);
        assert_eq!(refused_paths("échec: « /Users/t/.konan/é » refusé"), vec![PathBuf::from("/Users/t/.konan/é")]);
        assert!(refused_paths("日本語 のみ").is_empty());
        let _ = refused_paths("/日");
        let _ = refused_paths("é/é/é");
    }

    #[test]
    fn a_refusal_under_a_root_deny_is_not_grantable() {
        // M7: `.work` is a grantable dot-dir under home, but the run's `.git`
        // there is denied, and a grant cannot lift a deny.
        let (h, t) = (PathBuf::from("/Users/t"), PathBuf::from("/var/folders/ab/T"));
        let writable = vec![t.clone()];
        let denied = vec![h.join(".work/proj/.git"), h.join(".work/proj/.mezkaa/wt/story-2")];
        let git = refusal_line("/Users/t/.work/proj/.git/config");
        let other_wt = refusal_line("/Users/t/.work/proj/.mezkaa/wt/story-2/go.sum");
        let cache = refusal_line("/Users/t/.work/cache/x");
        assert_eq!(completed_refusal(&[], &[git.clone(), other_wt.clone()], &writable, &denied, &h, &t), None);
        let got = completed_refusal(&[], &[git.clone(), cache.clone()], &writable, &denied, &h, &t);
        assert_eq!(got, Some(RunOutcome::GrantableRefusal { blocks: vec![cache], path: PathBuf::from("/Users/t/.work/cache/x") }));
        // Without the deny it would have been grantable.
        assert!(completed_refusal(&[], &[git], &writable, &[], &h, &t).is_some());
    }

    #[test]
    fn an_edit_run_reaches_an_mcp_server_only_for_a_design_story_and_only_a_design_one() {
        let base = std::env::temp_dir().join(format!("mezkaa_orch_mcp_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let plain = base.join("plain.md");
        std::fs::write(&plain, "---\nid: A\ntitle: T\n---\nb\n").unwrap();
        let design = base.join("design.md");
        std::fs::write(&design, "---\nid: B\ntitle: T\ndesign:\n  figma_file: https://figma.com/x\n---\nb\n").unwrap();
        let missing = base.join("none.md");
        let wt = base.join("wt");
        let links = base.join("links.md");
        std::fs::write(&links, "---\nid: C\ntitle: T\ndesign:\n  links:\n    - url: https://penpot.app/x\n---\nb\n").unwrap();
        let names = ["claude.ai Figma", "claude.ai Gmail", "penpot", "my-figma-clone"];
        let list = || Some(names.iter().map(|n| n.to_string()).collect::<Vec<_>>());
        let mut steps = real_steps(Arc::new(Mutex::new(vec![])));
        // The Start's snapshot of the user's ticks: `penpot` ticked, `my-figma-clone` unticked,
        // `claude.ai Figma` ticked by default.
        crate::design_servers::merge_listing(&mut steps.design_servers, "claude", &list().unwrap());
        crate::design_servers::set_tick(&mut steps.design_servers, "claude", "my-figma-clone", false);
        let denies = |s: &RealSteps, f: &Path| s.edit_policy(&f.to_string_lossy(), &wt, &[], &[]).mcp_denies;
        for servers in [None, list()] {
            steps.claude_mcp_servers = servers;
            assert_eq!(denies(&steps, &plain), vec!["mcp__*"]);
            assert_eq!(denies(&steps, &missing), vec!["mcp__*"], "an unreadable story has no design");
        }
        steps.claude_mcp_servers = list();
        for f in [&design, &links] {
            assert_eq!(denies(&steps, f), vec!["mcp__claude_ai_Gmail", "mcp__my-figma-clone"], "{}", f.display());
        }
        // The user's ticks decide, not the name: a Gmail tick opens it, a Figma untick closes it.
        crate::design_servers::set_tick(&mut steps.design_servers, "claude", "claude.ai Gmail", true);
        crate::design_servers::set_tick(&mut steps.design_servers, "claude", "claude.ai Figma", false);
        assert_eq!(denies(&steps, &links), vec!["mcp__claude_ai_Figma", "mcp__my-figma-clone"]);
        steps.claude_mcp_servers = None;
        assert_eq!(denies(&steps, &design), vec!["mcp__*"]);
        let _ = std::fs::remove_dir_all(&base);
    }

    fn agy_allow_of(steps: &RealSteps, file: &Path, wt: &Path) -> Option<Vec<String>> {
        steps.edit_policy(&file.to_string_lossy(), wt, &[], &[]).agy_mcp_allow
    }

    #[test]
    fn design_ticket_agy_worker_allows_only_ticked_servers() {
        let base = std::env::temp_dir().join(format!("mezkaa_orch_agy_mcp_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let design = base.join("design.md");
        std::fs::write(&design, "---\nid: B\ntitle: T\ndesign:\n  figma_file: https://figma.com/x\n---\nb\n").unwrap();
        let wt = base.join("wt");
        let mut steps = real_steps(Arc::new(Mutex::new(vec![])));
        let names: Vec<String> = ["figma", "github", "bad name", "penpot"].iter().map(|n| n.to_string()).collect();
        crate::design_servers::merge_listing(&mut steps.design_servers, "agy", &names);
        crate::design_servers::set_tick(&mut steps.design_servers, "agy", "bad name", true);
        crate::design_servers::set_tick(&mut steps.design_servers, "agy", "penpot", false);
        assert_eq!(agy_allow_of(&steps, &design, &wt), Some(vec!["figma".to_string()]));
        // Nothing ticked: the run reaches none (an empty list is deny-all in the settings).
        steps.design_servers.clear();
        assert_eq!(agy_allow_of(&steps, &design, &wt), Some(vec![]));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn non_design_agy_worker_denies_all_mcp() {
        let base = std::env::temp_dir().join(format!("mezkaa_orch_agy_none_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let plain = base.join("plain.md");
        std::fs::write(&plain, "---\nid: A\ntitle: T\n---\nb\n").unwrap();
        let mut steps = real_steps(Arc::new(Mutex::new(vec![])));
        crate::design_servers::merge_listing(&mut steps.design_servers, "agy", &["figma".to_string()]);
        assert_eq!(agy_allow_of(&steps, &plain, &base.join("wt")), None);
        assert_eq!(agy_allow_of(&steps, &base.join("none.md"), &base.join("wt")), None);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_edit_policy_lists_the_roots_denies_as_paths() {
        // M7 through the real policy: a root's `.mezkaa/config.toml` and `.git`.
        let root = std::env::temp_dir().join(format!("mezkaa_t20_deny_{}", std::process::id()));
        std::fs::create_dir_all(root.join(".mezkaa")).unwrap();
        std::fs::write(root.join(".mezkaa/config.toml"), "").unwrap();
        let wt = root.join(".mezkaa/wt/story-S1");
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        let policy = steps.edit_policy("", &wt, std::slice::from_ref(&root), &[]);
        let denied = policy.deny_paths();
        assert!(denied.contains(&root.join(".mezkaa/config.toml")), "{denied:?}");
        assert!(denied.contains(&root.join(".git")), "{denied:?}");
        assert!(!denied.iter().any(|d| wt.starts_with(d)), "never the worktree: {denied:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_story_limit_parks_a_completed_blocker_but_the_orchestrator_down_does_not() {
        // M2: the limit parks it (the work stays on the branch).
        let mut l = sl("A", Phase::AwaitingOrchestrator(completed_blocker_of(Step::Author)), 0);
        l.author = Some("claude".into());
        l.spent_secs = 7200;
        let board = Arc::new(Mutex::new(vec![l]));
        let mock = Arc::new(ScriptedSteps::new(vec![], vec![]));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let mut events = vec![];
        round(&board, &duo(), &story_caps(3600), &steps, &mut events);
        {
            let b = board.lock().unwrap();
            assert!(matches!(&b[0].phase, Phase::Parked(r) if r.contains("story time limit")), "{:?} {:?}", b[0].phase, b[0].attempts);
        }
        assert!(events.iter().any(|e| e.kind == "parked"), "{:?}", kinds(&events));
        assert!(mock.calls().is_empty());
    }

    #[test]
    fn a_chain_of_different_grantable_refusals_stops_consulting_at_max_repairs() {
        // M1a: each re-run hits a different grantable dir (a different
        // signature). Three consults (max_repairs), then the fourth refusal goes to review.
        let dirs = ["dog-a", "dog-b", "dog-c", "dog-d"];
        let refusals: Vec<RunOutcome> = dirs
            .iter()
            .map(|d| {
                let (line, path) = refusal_in(d);
                RunOutcome::GrantableRefusal { blocks: vec![line], path }
            })
            .collect();
        let board = Arc::new(Mutex::new(vec![sl("A", Phase::Ready, 0)]));
        let mock = Arc::new(ScriptedSteps::new(refusals, vec![]));
        for d in &dirs[..3] {
            let dir = home_dir().join("Library/Caches").join(d);
            mock.consults.lock().unwrap().push_back(Ok(Ok(Intervention::Grant { paths: vec![dir], note: String::new() })));
        }
        let steps: Arc<dyn RunSteps> = mock.clone();
        let c = caps_at(NOW, &["claude", "codex"]);
        let mut events = vec![];
        for _ in 0..8 {
            round(&board, &duo(), &c, &steps, &mut events);
        }
        assert_eq!(
            mock.calls(),
            vec![
                "author:A:claude", "consult:A:codex", "author:A:claude", "consult:A:codex",
                "author:A:claude", "consult:A:codex", "author:A:claude", "review:A:codex",
            ]
        );
        assert_eq!(board.lock().unwrap()[0].repairs.len(), 3);
        assert!(!events.iter().any(|e| e.kind == "parked"), "{:?}", kinds(&events));
    }

    #[test]
    fn settle_checked_wires_refusal_checks_and_warning() {
        // M1b: the seam of `edit_run` after the engine run (the real `edit_run`
        // needs a git repo and an engine): GrantableRefusal -> checks -> with_refusal.
        let r = dogfood_refusal();
        let RunOutcome::GrantableRefusal { blocks, .. } = r.clone() else { unreachable!() };
        let warning = format!("warning: a command hit the sandbox: {}", blocks[0]);
        let ran = std::cell::RefCell::new(Vec::<String>::new());
        let pass = |id: &str| { ran.borrow_mut().push(id.to_string()); RunOutcome::Completed };
        // Checks pass: the refusal stands, and the checks ran on the run id.
        assert_eq!(settle_checked(r.clone(), Some("run-1".into()), pass, |o| o), (r.clone(), None));
        assert_eq!(*ran.borrow(), vec!["run-1".to_string()]);
        // Checks fail: their verdict stands and the refusal is a warning.
        let failed = RunOutcome::ChecksFailed(vec!["check `go test` failed".into()]);
        let f = failed.clone();
        assert_eq!(settle_checked(r.clone(), Some("run-1".into()), move |_| f, |o| o), (failed, Some(warning.clone())));
        // No run id (nothing to check): the refusal stands.
        let never = |_: &str| -> RunOutcome { panic!("no checks without a run id") };
        assert_eq!(settle_checked(r.clone(), None, never, |o| o), (r.clone(), None));
        // A plain completed run is checked and carries no warning; a non-completed one is not checked.
        assert_eq!(settle_checked(RunOutcome::Completed, Some("r".into()), |_| RunOutcome::Completed, |o| o), (RunOutcome::Completed, None));
        let err = RunOutcome::Errored("x".into());
        assert_eq!(settle_checked(err.clone(), Some("r".into()), never, |o| o), (err, None));
        // The scope ruling sees the checked outcome, then the refusal decides.
        let to_err = |_: RunOutcome| RunOutcome::Errored("scope".into());
        assert_eq!(settle_checked(r, Some("r".into()), |_| RunOutcome::Completed, to_err),
            (RunOutcome::Errored("scope".into()), Some(warning)));
    }

    // ---- Part 2 piece 2, Task 2: what a park offers ----

    /// Where a test story's edit runs may write: home is `/Users/t`, the one
    /// write root is the story's worktree, and `denied` are the root denies.
    fn test_reach(denied: Vec<PathBuf>) -> EditReach {
        EditReach {
            writable: vec![PathBuf::from("/Users/t/.work/proj/.mezkaa/wt/story-A")],
            denied,
            home: PathBuf::from("/Users/t"),
            tmp: PathBuf::from("/var/folders/ab/T"),
        }
    }

    /// A `ScriptedSteps` that knows (or, with `None`, does not know) the reach.
    fn reach_steps(reach: Option<EditReach>) -> ScriptedSteps {
        let mut s = ScriptedSteps::new(vec![], vec![]);
        s.reach = reach;
        s
    }

    fn offer_of(l: &StoryLoop, on: ParkOn, engines: &[String], caps: &Caps, steps: &dyn RunSteps) -> crate::answers::Offer {
        park_offer(l, &[], on, &ParkCtx { engines, caps, steps })
    }

    /// The offer of `story`'s `parked` event (it must have one).
    fn parked_offer(events: &[JudgeEvent], story: &str) -> crate::answers::Offer {
        events
            .iter()
            .find(|e| e.kind == "parked" && e.story.as_deref() == Some(story))
            .and_then(|e| e.offer.clone())
            .unwrap_or_else(|| panic!("no parked event with an offer for {story}: {:?}", kinds(events)))
    }

    fn strings(v: &[&str]) -> Vec<String> { v.iter().map(|s| s.to_string()).collect() }

    #[test]
    fn a_blocked_ticket_names_the_root_not_the_nearest() {
        // C depends on B depends on A; A is parked. C comes first (order 0),
        // so it parks while B is still Ready; then B parks.
        let a = sl("A", Phase::Parked("run errored: x".into()), 2);
        let mut b = sl("B", Phase::Ready, 1);
        b.depends_on = strings(&["A"]);
        let mut c = sl("C", Phase::Ready, 0);
        c.depends_on = strings(&["B"]);
        let board = Arc::new(Mutex::new(vec![a, b, c]));
        let steps: Arc<dyn RunSteps> = Arc::new(ScriptedSteps::new(vec![], vec![]));
        let mut events = vec![];
        round(&board, &duo(), &caps_at(NOW, &["claude", "codex"]), &steps, &mut events);
        for id in ["B", "C"] {
            let o = parked_offer(&events, id);
            assert_eq!(o.waits_for, strings(&["A"]), "{id}");
            assert!(o.engines.is_empty() && o.allow_path.is_none(), "a ticket that waits is offered nothing: {id}: {o:?}");
        }
        // Once B is parked because of A, it hands on A, never itself.
        let loops = board.lock().unwrap().clone();
        assert!(matches!(loops[1].phase, Phase::Parked(_)), "{:?}", loops[1].phase);
        assert_eq!(waits_for(&loops[2], &loops), strings(&["A"]));
    }

    #[test]
    fn a_ticket_blocked_by_two_names_both() {
        // C waits for Z (errored) and A (parked), and again for A through M.
        let a = sl("A", Phase::Parked("x".into()), 1);
        let z = sl("Z", Phase::Errored, 2);
        let mut m = sl("M", Phase::Ready, 3);
        m.depends_on = strings(&["A"]);
        let mut c = sl("C", Phase::Ready, 0);
        c.depends_on = strings(&["Z", "M", "A"]);
        let board = Arc::new(Mutex::new(vec![a, z, m, c]));
        let steps: Arc<dyn RunSteps> = Arc::new(ScriptedSteps::new(vec![], vec![]));
        let mut events = vec![];
        round(&board, &duo(), &caps_at(NOW, &["claude", "codex"]), &steps, &mut events);
        assert_eq!(parked_offer(&events, "C").waits_for, strings(&["A", "Z"]), "sorted, no repeats");
        // A dependency cycle neither loops nor names the ticket itself.
        let mut x = sl("X", Phase::Ready, 0);
        x.depends_on = strings(&["Y", "A"]);
        let mut y = sl("Y", Phase::Ready, 1);
        y.depends_on = strings(&["X"]);
        let loops = vec![sl("A", Phase::Parked("x".into()), 2), x.clone(), y];
        assert_eq!(waits_for(&x, &loops), strings(&["A"]));
    }

    #[test]
    fn a_hook_refusal_offers_no_allowance() {
        let detail = refusal_detail(&[refusal_line("/Users/t/.konan/cache/x")]);
        let steps = reach_steps(Some(test_reach(vec![])));
        let (l, c) = (sl("A", Phase::Ready, 0), caps(2, 3));
        let allow = |on: ParkOn, s: &dyn RunSteps| offer_of(&l, on, &duo(), &c, s).allow_path;
        // The control: the same lines refused by the sandbox offer the path.
        let sandbox = blocker(BlockerKind::Permission, Step::Author, &detail);
        assert_eq!(allow(ParkOn::Blocker(&sandbox), &steps).as_deref(), Some("/Users/t/.konan/cache/x"));
        // A hook's block offers none, whatever its text says.
        let hook = blocker(BlockerKind::HookBlocked, Step::Author, &detail);
        assert_eq!(allow(ParkOn::Blocker(&hook), &steps), None);
        // Nor does a denied tool call (no sandbox block lines), or no blocker.
        let denial = blocker(BlockerKind::Permission, Step::Author, "Write: /Users/t/.konan/cache/x");
        assert_eq!(allow(ParkOn::Blocker(&denial), &steps), None);
        assert_eq!(allow(ParkOn::Other, &steps), None);
        // A run that cannot tell where its edit runs write offers none.
        assert_eq!(allow(ParkOn::Blocker(&sandbox), &reach_steps(None)), None);
    }

    #[test]
    fn a_grantable_write_refusal_offers_its_path() {
        let line = refusal_line("/Users/t/.konan/cache/x");
        let detail = refusal_detail(std::slice::from_ref(&line));
        // With no repair round to spend, the refusal parks the story at once.
        let mut mock = ScriptedSteps::new(
            vec![RunOutcome::Interrupted(WorkerOutcome::PermissionDenied { detail: detail.clone() })],
            vec![],
        );
        mock.reach = Some(test_reach(vec![]));
        let mock = Arc::new(mock);
        let steps: Arc<dyn RunSteps> = mock.clone();
        let mut c = caps_at(NOW, &["claude", "codex"]);
        c.repair_rounds = 0;
        let board = Arc::new(Mutex::new(vec![sl("A", Phase::Ready, 0)]));
        let mut events = vec![];
        round(&board, &duo(), &c, &steps, &mut events);
        assert!(matches!(board.lock().unwrap()[0].phase, Phase::Parked(_)), "{:?}", kinds(&events));
        assert_eq!(mock.calls(), vec!["author:A:claude"]);
        assert_eq!(
            parked_offer(&events, "A"),
            crate::answers::Offer { allow_path: Some("/Users/t/.konan/cache/x".into()), engines: strings(&["codex"]), waits_for: vec![] }
        );
        // The Orchestrator parks on the same refusal: the same path.
        let b = blocker(BlockerKind::Permission, Step::Author, &detail);
        let board = Arc::new(Mutex::new(vec![consulting("A", b)]));
        let steps: Arc<dyn RunSteps> = Arc::new(reach_steps(Some(test_reach(vec![]))));
        let c = caps_at(NOW, &["claude", "codex"]);
        let (mut inflight, mut qc, mut events) = (HashMap::from([("codex".to_string(), 1)]), 0usize, vec![]);
        let mut emit = |e: JudgeEvent| events.push(e);
        let park = consult_done("A", Ok(Ok(Intervention::Park { why: "the owner decides".into() })));
        reap(&board, park, &mut inflight, &mut qc, &steps, &mut emit, &KeepAlive::default(), NOW, &view_of(&duo(), &c), &c);
        assert_eq!(parked_offer(&events, "A").allow_path.as_deref(), Some("/Users/t/.konan/cache/x"));
    }

    #[test]
    fn a_refusal_of_a_denied_path_offers_none() {
        let git = blocker(BlockerKind::Permission, Step::Fix, &refusal_detail(&[refusal_line("/Users/t/.work/proj/.git/config")]));
        let (l, c) = (sl("A", Phase::Ready, 0), caps(2, 3));
        let denied = reach_steps(Some(test_reach(vec![PathBuf::from("/Users/t/.work/proj/.git")])));
        assert_eq!(offer_of(&l, ParkOn::Blocker(&git), &duo(), &c, &denied).allow_path, None);
        // Without the deny it would have been offered: the deny is what refuses it.
        let open = reach_steps(Some(test_reach(vec![])));
        assert_eq!(offer_of(&l, ParkOn::Blocker(&git), &duo(), &c, &open).allow_path.as_deref(), Some("/Users/t/.work/proj/.git/config"));
    }

    /// Spec §6.3: the one rule "Allow once" passes, at the park and again
    /// when the answer is given: the Orchestrator's grant check and the denies.
    #[test]
    fn allow_once_is_the_grant_check_and_the_denies() {
        let open = test_reach(vec![]);
        for ok in ["/Users/t/.konan/cache/x", "/Users/t/Library/Caches/x/y", "/var/folders/ab/T/x", "/Users/t/.cargo/registry/x"] {
            assert!(allow_once_ok(ok, &open), "{ok}");
        }
        for bad in ["/Users/t/.ssh/x", "/Users/t/Documents/x", "/Users/t/.cache/tool/bin/x", "/Users/t/.cargo/bin/x", "x/y", "/Users/t/.cache/../.ssh/x"] {
            assert!(!allow_once_ok(bad, &open), "{bad}");
        }
        let denied = test_reach(vec![PathBuf::from("/Users/t/.work/proj/.git")]);
        assert!(allow_once_ok("/Users/t/.work/proj/.git/config", &open));
        assert!(!allow_once_ok("/Users/t/.work/proj/.git/config", &denied));
        assert!(!allow_once_ok("/Users/t/.WORK/proj/.Git/config", &denied), "case-insensitive, like the deny");
        // A refused path that only an ancestor of passes the grant check is not offered:
        // the answer would refuse it (a `bin` folder under a dot-folder).
        let (l, c) = (sl("A", Phase::Ready, 0), caps(2, 3));
        let b = blocker(BlockerKind::Permission, Step::Author, &refusal_detail(&[refusal_line("/Users/t/.cache/tool/bin/x")]));
        assert_eq!(offer_of(&l, ParkOn::Blocker(&b), &duo(), &c, &reach_steps(Some(open))).allow_path, None);
    }

    #[test]
    fn a_refusal_not_read_whole_offers_none() {
        let (l, c) = (sl("A", Phase::Ready, 0), caps(2, 3));
        let steps = reach_steps(Some(test_reach(vec![])));
        let allow = |lines: &[String]| {
            let b = blocker(BlockerKind::Permission, Step::Author, &refusal_detail(lines));
            offer_of(&l, ParkOn::Blocker(&b), &duo(), &c, &steps).allow_path
        };
        // A path with a space in it is cut there by the reader: never offered.
        assert_eq!(allow(&[refusal_line("/Users/t/Library/Caches/My App/x")]), None);
        // A line the run cut at its length limit lost its end: never offered.
        let long = format!("zsh:1: operation not permitted: /Users/t/.konan/{}", "d".repeat(400));
        let cut: String = long.chars().take(300).collect();
        assert_eq!(allow(&[cut]), None);
        // A command holding "; " splits from its refusal when the lines are
        // joined: only the refusal's own path counts, never the command's.
        let split = "mkdir /x/y: operation not permitted (in: cd /tmp; touch /Users/t/.konan/z)".to_string();
        assert_eq!(allow(&[split]), None);
        // A whole line beside them still offers its path.
        assert_eq!(
            allow(&[refusal_line("/Users/t/Library/Caches/My App/x"), refusal_line("/Users/t/.gradle/x")]).as_deref(),
            Some("/Users/t/.gradle/x")
        );
    }

    #[test]
    fn a_park_for_the_orchestrator_down_offers_the_refused_path_and_a_limit_park_does_not() {
        let detail = refusal_detail(&[refusal_line("/Users/t/.konan/cache/x")]);
        let waiting = || {
            let mut l = sl("A", Phase::AwaitingOrchestrator(blocker(BlockerKind::Permission, Step::Author, &detail)), 0);
            l.author = Some("claude".into());
            l
        };
        let steps: Arc<dyn RunSteps> = Arc::new(reach_steps(Some(test_reach(vec![]))));
        // The Orchestrator is down: the park is on the blocker it would have been asked about.
        let mut down = caps_at(NOW, &["claude", "codex"]);
        down.orchestrator = OrchestratorState::Down;
        let board = Arc::new(Mutex::new(vec![waiting()]));
        let mut events = vec![];
        round(&board, &duo(), &down, &steps, &mut events);
        assert_eq!(parked_offer(&events, "A").allow_path.as_deref(), Some("/Users/t/.konan/cache/x"));
        // The story's time limit parks it: not on the blocker, so no allowance.
        let mut over = waiting();
        over.spent_secs = 7200;
        let board = Arc::new(Mutex::new(vec![over]));
        let mut events = vec![];
        round(&board, &duo(), &story_caps(3600), &steps, &mut events);
        let o = parked_offer(&events, "A");
        assert_eq!((o.allow_path, o.engines), (None, strings(&["codex"])));
    }

    #[test]
    fn engines_offered_leave_out_the_author() {
        let engines = strings(&["agy", "claude", "codex", "opencode", "cursor"]);
        let steps = reach_steps(None);
        let mut l = sl("A", Phase::Ready, 0);
        l.author = Some("claude".into());
        let c = caps(2, 3);
        assert_eq!(offer_of(&l, ParkOn::Other, &engines, &c, &steps).engines, strings(&["agy", "codex"]), "at most 2, in order");
        // No author yet: the run's implementers are left out instead.
        l.author = None;
        let mut c = caps(2, 3);
        c.implementers = strings(&["codex"]);
        assert_eq!(offer_of(&l, ParkOn::Other, &engines, &c, &steps).engines, strings(&["agy", "claude"]));
    }

    #[test]
    fn no_engine_is_offered_when_none_is_left_to_review() {
        let steps = reach_steps(None);
        let mut l = sl("A", Phase::Ready, 0);
        l.author = Some("codex".into()); // its writer is not signed in this run
        let c = caps(2, 3);
        assert!(offer_of(&l, ParkOn::Other, &strings(&["claude"]), &c, &steps).engines.is_empty());
        // One more signed-in engine to review, and each of the two may be offered.
        assert_eq!(offer_of(&l, ParkOn::Other, &strings(&["claude", "agy"]), &c, &steps).engines, strings(&["claude", "agy"]));
    }

    #[test]
    fn every_parked_event_carries_an_offer() {
        // A run error parks A; then B, which depends on A, parks waiting for it.
        let mut b = sl("B", Phase::Ready, 1);
        b.depends_on = strings(&["A"]);
        let board = Arc::new(Mutex::new(vec![sl("A", Phase::Ready, 0), b]));
        let steps: Arc<dyn RunSteps> = Arc::new(ScriptedSteps::new(vec![RunOutcome::Errored("boom".into())], vec![]));
        let c = caps_at(NOW, &["claude", "codex"]);
        let mut events = vec![];
        round(&board, &duo(), &c, &steps, &mut events);
        round(&board, &duo(), &c, &steps, &mut events);
        let parked: Vec<&JudgeEvent> = events.iter().filter(|e| e.kind == "parked").collect();
        assert_eq!(parked.len(), 2, "{:?}", kinds(&events));
        assert!(parked.iter().all(|e| e.offer.is_some()), "{parked:?}");
        assert_eq!(parked_offer(&events, "A"), crate::answers::Offer { allow_path: None, engines: strings(&["codex"]), waits_for: vec![] });
        assert_eq!(parked_offer(&events, "B").waits_for, strings(&["A"]));
        // The offer reaches the event's JSON; any other event carries none.
        let json = serde_json::to_value(parked[1]).unwrap();
        assert_eq!(json["offer"]["waits_for"][0], "A");
        assert!(serde_json::to_value(JudgeEvent::kind("dispatch")).unwrap().get("offer").is_none());
    }

    #[test]
    fn the_real_reach_is_the_edit_policys() {
        // One component: the edit runs write in the story's worktree, and the
        // root's `.git` is denied, as `edit_policy` builds it.
        let root = std::env::temp_dir().join(format!("mezkaa_reach_{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let steps = real_steps(Arc::new(Mutex::new(vec![])));
        let mut l = sl("S1", Phase::Ready, 0);
        l.components = vec![root.to_string_lossy().into_owned()];
        l.grants = vec![PathBuf::from("/Users/t/.konan")];
        let reach = steps.edit_reach(&l).expect("a story with a component has a reach");
        let wt = story_worktree(&root, "S1");
        assert!(reach.writable.contains(&wt), "{:?}", reach.writable);
        assert!(reach.writable.contains(&PathBuf::from("/Users/t/.konan")), "grants count: {:?}", reach.writable);
        assert!(reach.denied.contains(&root.join(".git")), "{:?}", reach.denied);
        assert_eq!(reach.tmp, std::env::temp_dir());
        // No component: no reach.
        l.components = vec![];
        assert!(steps.edit_reach(&l).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    // ---- Part 2 piece 2, Task 3: going back in ----

    use crate::answers::{Answer, Kind, Source, State as AnswerState};

    fn answer_for(story: &str, kind: Kind, note: Option<&str>, from: Source) -> Answer {
        let allow_path = (kind == Kind::Allow).then(|| "/p/x".to_string());
        Answer { story: story.into(), notice_id: "n1".into(), kind, note: note.map(String::from), allow_path, from, ts_ms: NOW * 1000, state: AnswerState::InForce, with: vec![] }
    }

    /// `apply_answer` on `loops`, with the events it emits.
    fn answered(loops: &mut [StoryLoop], a: &Answer) -> (WentBack, Vec<JudgeEvent>) {
        let mut events = vec![];
        let went = apply_answer(loops, a, &mut |e| events.push(e));
        (went, events)
    }

    /// A ticket parked after a long run: every field the answer resets is set.
    fn worn(id: &str) -> StoryLoop {
        let mut l = sl(id, Phase::Parked("3 fix rounds".into()), 0);
        l.iter = 3;
        l.decisions = 2;
        l.spent_secs = 900;
        l.spent_usd = 1.5;
        l.retry = RetryState { restarts: 2, switches: 1, login_rechecked: true, offline_waits: 1 };
        l.avoid_engine = Some("codex".into());
        l.repairs = vec!["sig".into()];
        l.findings = vec![vec!["f".into()]];
        l.fix_issues = vec!["i".into()];
        l.consult_pending = Some(blocker(BlockerKind::Permission, Step::Fix, "x"));
        l.consult_retried = true;
        l.judge_pending = Some(pending_stub());
        l.continuation = Some("go on".into());
        l.merge_feature = true;
        l.author = Some("claude".into());
        l.attempts = vec!["10:00 author/claude: crashed → restart 1".into()];
        l
    }

    fn park_ctx_parts() -> (Vec<String>, Caps, ScriptedSteps) {
        (duo(), caps_at(NOW, &["claude", "codex"]), ScriptedSteps::new(vec![], vec![]))
    }

    #[test]
    fn an_answered_ticket_starts_afresh_and_keeps_its_history() {
        let mut loops = vec![worn("A")];
        let (went, events) = answered(&mut loops, &answer_for("A", Kind::Retry, None, Source::App));
        assert_eq!(went, WentBack { back: strings(&["A"]), stayed: vec![] });
        let l = &loops[0];
        assert_eq!(l.phase, Phase::Ready);
        assert_eq!((l.iter, l.decisions, l.spent_secs), (0, 0, 0));
        assert_eq!(l.retry, RetryState::default());
        assert_eq!(l.avoid_engine, None);
        assert!(l.repairs.is_empty() && l.findings.is_empty() && l.fix_issues.is_empty());
        assert!(l.consult_pending.is_none() && l.judge_pending.is_none() && l.continuation.is_none());
        assert!(!l.consult_retried, "the consult's retry is part of the pending consult");
        assert!(!l.merge_feature, "the pending merge is dropped");
        assert_eq!(l.author.as_deref(), Some("claude"), "the author is kept");
        assert_eq!(l.spent_usd, 1.5, "money spent stays spent");
        assert_eq!(l.attempts.len(), 2, "{:?}", l.attempts);
        assert_eq!(l.attempts[0], "10:00 author/claude: crashed → restart 1");
        assert_eq!(l.attempts[1], format!("{} answered: Try again (from the app)", crate::outcome::local_hhmm(NOW)));
        assert_eq!((l.owner_note.clone(), l.swap_engine.clone(), l.answer_grant.clone()), (None, None, None));
        assert_eq!(kinds(&events), vec!["answered"]);
        assert_eq!(events[0].story.as_deref(), Some("A"));
        assert_eq!(events[0].reason.as_deref(), Some("Try again"));
        assert_eq!(events[0].answer, None);

        // A Start whose file was already set to `ready` builds a Ready loop: it is answered the same way.
        let mut start = worn("A");
        start.phase = Phase::Ready;
        let mut loops = vec![start];
        let (went, events) = answered(&mut loops, &answer_for("A", Kind::Retry, None, Source::Telegram));
        assert_eq!(went.back, strings(&["A"]));
        assert_eq!((loops[0].iter, loops[0].spent_secs, loops[0].merge_feature), (0, 0, false));
        assert!(loops[0].attempts[1].ends_with(" answered: Try again (from Telegram)"), "{:?}", loops[0].attempts);
        assert_eq!(kinds(&events), vec!["answered"]);
    }

    #[test]
    fn the_answer_sets_note_grant_and_engine() {
        // A note: set on the loop, its first 300 characters on the event.
        let mut loops = vec![worn("A")];
        let long = "n".repeat(400);
        let (_, events) = answered(&mut loops, &answer_for("A", Kind::Retry, Some(&long), Source::Telegram));
        assert_eq!(loops[0].owner_note.as_deref(), Some(long.as_str()));
        assert!(loops[0].attempts[1].ends_with(" answered: Try again with a note (from Telegram)"), "{:?}", loops[0].attempts);
        assert_eq!(events[0].reason.as_deref(), Some("Try again with a note"));
        assert_eq!(events[0].answer, Some(format!("{}…", "n".repeat(300))), "one line, 300 characters, … when cut");
        let mut lines = vec![worn("A")];
        let (_, events) = answered(&mut lines, &answer_for("A", Kind::Retry, Some("use\n  the v2\tapi"), Source::App));
        assert_eq!(events[0].answer.as_deref(), Some("use the v2 api"));
        assert_eq!(lines[0].owner_note.as_deref(), Some("use\n  the v2\tapi"), "the loop keeps the note whole");
        assert_eq!((loops[0].swap_engine.clone(), loops[0].answer_grant.clone()), (None, None));

        // Allow once: the path joins the grants once; the Orchestrator's grants stay.
        let mut l = worn("A");
        l.grants = vec![PathBuf::from("/orch/g")];
        let mut loops = vec![l];
        let (_, events) = answered(&mut loops, &answer_for("A", Kind::Allow, Some("ok"), Source::App));
        assert_eq!(loops[0].answer_grant, Some(PathBuf::from("/p/x")));
        assert_eq!(loops[0].grants, vec![PathBuf::from("/orch/g"), PathBuf::from("/p/x")]);
        assert_eq!(loops[0].owner_note.as_deref(), Some("ok"));
        assert_eq!(events[0].reason.as_deref(), Some("Allow once"));
        let mut l = worn("A");
        l.grants = vec![PathBuf::from("/p/x")];
        let mut loops = vec![l];
        answered(&mut loops, &answer_for("A", Kind::Allow, None, Source::App));
        assert_eq!(loops[0].grants, vec![PathBuf::from("/p/x")], "a path already granted is not pushed again");

        // Another engine.
        let mut loops = vec![worn("A")];
        let (_, events) = answered(&mut loops, &answer_for("A", Kind::Engine("codex".into()), None, Source::App));
        assert_eq!(loops[0].swap_engine.as_deref(), Some("codex"));
        assert_eq!((loops[0].owner_note.clone(), loops[0].answer_grant.clone()), (None, None));
        assert!(loops[0].attempts[1].ends_with(" answered: Use Codex instead (from the app)"), "{:?}", loops[0].attempts);
        assert_eq!(events[0].reason.as_deref(), Some("Use Codex instead"));
    }

    #[test]
    fn a_ticket_not_parked_is_left_alone() {
        let phases = vec![
            Phase::Authoring,
            Phase::Reviewing,
            Phase::Fixing,
            Phase::InReview,
            Phase::Errored,
            Phase::AwaitingOrchestrator(blocker(BlockerKind::Permission, Step::Author, "x")),
            Phase::Waiting { step: Step::Author, until: 0, reason: "r".into() },
        ];
        for p in phases {
            let mut l = worn("A");
            l.phase = p.clone();
            let mut loops = vec![l];
            let before = format!("{:?}", loops);
            let (went, events) = answered(&mut loops, &answer_for("A", Kind::Engine("codex".into()), Some("n"), Source::App));
            assert_eq!(went, WentBack::default(), "{p:?}");
            assert!(events.is_empty(), "{p:?}: {:?}", kinds(&events));
            assert_eq!(format!("{:?}", loops), before, "{p:?}: nothing changes");
        }
        // A ticket not on the board.
        let mut loops = vec![worn("A")];
        let before = format!("{:?}", loops);
        let (went, events) = answered(&mut loops, &answer_for("Z", Kind::Retry, None, Source::App));
        assert_eq!(went, WentBack::default());
        assert!(events.is_empty());
        assert_eq!(format!("{:?}", loops), before);
    }

    #[test]
    fn dependents_go_back_with_it() {
        // B waits on A; C waits on B (A at the root). Their parks are `blocked_by`'s.
        let a = worn("A");
        let mut b = worn("B");
        b.phase = Phase::Ready;
        b.depends_on = strings(&["A"]);
        let mut c = worn("C");
        c.phase = Phase::Ready;
        c.depends_on = strings(&["B"]);
        let mut loops = vec![a, b, c];
        let (engines, caps, steps) = park_ctx_parts();
        let run = ParkCtx { engines: &engines, caps: &caps, steps: &steps };
        let mut sink = vec![];
        park_story(&mut loops, "B", "blocked by A: x".into(), ParkOn::Blocked, &run, &mut |e| sink.push(e));
        park_story(&mut loops, "C", "blocked by B: blocked by A: x".into(), ParkOn::Blocked, &run, &mut |e| sink.push(e));
        assert_eq!(loops[1].waiting_on, strings(&["A"]), "the blocked park keeps its roots");
        assert_eq!(loops[2].waiting_on, strings(&["A"]));

        let (went, events) = answered(&mut loops, &answer_for("A", Kind::Retry, Some("note"), Source::App));
        assert_eq!(went, WentBack { back: strings(&["A", "B", "C"]), stayed: vec![] });
        for l in &loops {
            assert_eq!(l.phase, Phase::Ready, "{}", l.id);
            assert!(l.waiting_on.is_empty(), "{}: leaving Parked clears it", l.id);
            assert_eq!((l.iter, l.decisions, l.spent_secs, l.merge_feature), (0, 0, 0, false), "{}", l.id);
            assert!(l.continuation.is_none() && l.consult_pending.is_none(), "{}", l.id);
        }
        // The dependents go back with no answer of their own and no answered line.
        for l in &loops[1..] {
            assert_eq!((l.owner_note.clone(), l.swap_engine.clone(), l.answer_grant.clone()), (None, None, None), "{}", l.id);
            assert_eq!(l.attempts.len(), 1, "{}: {:?}", l.id, l.attempts);
        }
        assert_eq!(kinds(&events), vec!["answered", "unblocked", "unblocked"]);
        assert_eq!(events[1].story.as_deref(), Some("B"));
        assert_eq!(events[2].story.as_deref(), Some("C"));
    }

    #[test]
    fn a_dependent_with_another_parked_dependency_stays() {
        let a = worn("A");
        let x = sl("X", Phase::Parked("cap".into()), 1);
        // B needs A and X; C waits on B; D needs only A; E needs A and Y, a Ready ticket that needs X.
        let mut b = worn("B");
        b.depends_on = strings(&["A", "X"]);
        b.waiting_on = strings(&["A", "X"]);
        let mut c = worn("C");
        c.depends_on = strings(&["B"]);
        c.waiting_on = strings(&["A", "X"]);
        let mut d = worn("D");
        d.depends_on = strings(&["A"]);
        d.waiting_on = strings(&["A"]);
        let mut e = worn("E");
        e.depends_on = strings(&["A", "Y"]);
        e.waiting_on = strings(&["A", "X"]);
        let mut y = sl("Y", Phase::Ready, 2);
        y.depends_on = strings(&["X"]);
        // F needs A and an errored G.
        let mut f = worn("F");
        f.depends_on = strings(&["A", "G"]);
        f.waiting_on = strings(&["A", "G"]);
        let g = sl("G", Phase::Errored, 3);
        let mut loops = vec![a, x, b, c, d, e, y, f, g];
        let (went, events) = answered(&mut loops, &answer_for("A", Kind::Retry, None, Source::App));
        assert_eq!(went, WentBack { back: strings(&["A", "D"]), stayed: strings(&["B", "C", "E", "F"]) });
        for id in ["B", "C", "E", "F"] {
            let l = loops.iter().find(|l| l.id == id).unwrap();
            assert!(matches!(l.phase, Phase::Parked(_)), "{id}: {:?}", l.phase);
            assert_eq!(l.iter, 3, "{id}: a ticket that stays is not touched");
            assert!(!l.waiting_on.is_empty(), "{id}");
        }
        assert_eq!(kinds(&events), vec!["answered", "unblocked"]);
        assert_eq!(events[1].story.as_deref(), Some("D"));
    }

    #[test]
    fn a_ticket_parked_for_its_own_reason_is_not_a_dependent() {
        let a = worn("A");
        // B depends on A but parked on its own decision cap: no `waiting_on`.
        let mut b = worn("B");
        b.phase = Phase::Parked("decision cap reached".into());
        b.depends_on = strings(&["A"]);
        // C waits on B only through B's own park: B is not going back, so C is not a dependent of A.
        let mut c = worn("C");
        c.depends_on = strings(&["B"]);
        c.waiting_on = strings(&["B"]);
        let mut loops = vec![a, b, c];
        let (went, events) = answered(&mut loops, &answer_for("A", Kind::Retry, None, Source::App));
        assert_eq!(went, WentBack { back: strings(&["A"]), stayed: vec![] });
        assert_eq!(loops[1].phase, Phase::Parked("decision cap reached".into()));
        assert_eq!(loops[1].iter, 3);
        assert!(matches!(loops[2].phase, Phase::Parked(_)));
        assert_eq!(kinds(&events), vec!["answered"]);
    }

    #[test]
    fn parking_again_clears_the_answer_and_its_grant() {
        let mut loops = vec![worn("A")];
        answered(&mut loops, &answer_for("A", Kind::Allow, Some("n"), Source::App));
        loops[0].swap_engine = Some("codex".into());
        loops[0].grants.insert(0, PathBuf::from("/orch/g"));
        assert_eq!(loops[0].grants, vec![PathBuf::from("/orch/g"), PathBuf::from("/p/x")]);
        let (engines, caps, steps) = park_ctx_parts();
        let run = ParkCtx { engines: &engines, caps: &caps, steps: &steps };
        let mut events = vec![];
        park_story(&mut loops, "A", "stuck again".into(), ParkOn::Other, &run, &mut |e| events.push(e));
        let l = &loops[0];
        assert_eq!(l.phase, Phase::Parked("stuck again".into()));
        assert_eq!((l.owner_note.clone(), l.swap_engine.clone(), l.answer_grant.clone()), (None, None, None));
        assert_eq!(l.grants, vec![PathBuf::from("/orch/g")], "the Orchestrator's grant stays, the answer's goes");
        assert!(l.waiting_on.is_empty(), "a park for its own reason waits on nobody");
        let done: Vec<&JudgeEvent> = events.iter().filter(|e| e.kind == "answer_done").collect();
        assert_eq!(done.len(), 1, "{:?}", kinds(&events));
        assert_eq!(done[0].story.as_deref(), Some("A"));

        // A park with no answer in force says nothing of one.
        let mut loops = vec![sl("B", Phase::Ready, 0)];
        let mut events = vec![];
        park_story(&mut loops, "B", "x".into(), ParkOn::Other, &run, &mut |e| events.push(e));
        assert_eq!(kinds(&events), vec!["parked"]);
    }

    #[test]
    fn a_plain_try_again_ends_with_answer_done_too() {
        // B waits on A; a plain "Try again" to A (no note, no path, no engine).
        let a = worn("A");
        let mut b = worn("B");
        b.depends_on = strings(&["A"]);
        b.waiting_on = strings(&["A"]);
        let mut loops = vec![a, b];
        answered(&mut loops, &answer_for("A", Kind::Retry, None, Source::App));
        assert!(loops[0].answered, "an answer is in force on A");
        assert!(!loops[1].answered, "a dependent that went back carries no answer");
        // Parking again ends it, and says so once.
        let (engines, caps, steps) = park_ctx_parts();
        let run = ParkCtx { engines: &engines, caps: &caps, steps: &steps };
        let mut events = vec![];
        park_story(&mut loops, "A", "stuck again".into(), ParkOn::Other, &run, &mut |e| events.push(e));
        assert!(!loops[0].answered);
        let done: Vec<&JudgeEvent> = events.iter().filter(|e| e.kind == "answer_done").collect();
        assert_eq!(done.len(), 1, "{:?}", kinds(&events));
        assert_eq!(done[0].story.as_deref(), Some("A"));
        // The dependent, with no answer of its own, parks without one.
        let mut events = vec![];
        park_story(&mut loops, "B", "blocked by A: stuck again".into(), ParkOn::Blocked, &run, &mut |e| events.push(e));
        assert_eq!(kinds(&events), vec!["parked"]);

        // Reaching review ends it too.
        let mut l = sl("R", Phase::Reviewed(Verdict::Pass), 0);
        l.author = Some("claude".into());
        l.answered = true;
        let board = Arc::new(Mutex::new(vec![l]));
        let steps: Arc<dyn RunSteps> = Arc::new(ScriptedSteps::new(vec![], vec![]));
        let mut events = vec![];
        round(&board, &duo(), &caps_at(NOW, &["claude", "codex"]), &steps, &mut events);
        let b = board.lock().unwrap();
        assert_eq!(b[0].phase, Phase::InReview, "{:?}", kinds(&events));
        assert!(!b[0].answered);
        assert_eq!(kinds(&events).iter().filter(|k| *k == "answer_done").count(), 1, "{:?}", kinds(&events));
    }

    #[test]
    fn reaching_review_clears_the_answer() {
        let mut l = sl("A", Phase::Reviewed(Verdict::Pass), 0);
        l.author = Some("claude".into());
        l.owner_note = Some("n".into());
        l.swap_engine = Some("codex".into());
        l.answer_grant = Some(PathBuf::from("/p/x"));
        l.grants = vec![PathBuf::from("/orch/g"), PathBuf::from("/p/x")];
        let board = Arc::new(Mutex::new(vec![l]));
        let steps: Arc<dyn RunSteps> = Arc::new(ScriptedSteps::new(vec![], vec![]));
        let mut events = vec![];
        round(&board, &duo(), &caps_at(NOW, &["claude", "codex"]), &steps, &mut events);
        let b = board.lock().unwrap();
        assert_eq!(b[0].phase, Phase::InReview, "{:?}", kinds(&events));
        assert_eq!((b[0].owner_note.clone(), b[0].swap_engine.clone(), b[0].answer_grant.clone()), (None, None, None));
        assert_eq!(b[0].grants, vec![PathBuf::from("/orch/g")]);
        assert!(kinds(&events).contains(&"answer_done".to_string()), "{:?}", kinds(&events));
        assert!(kinds(&events).contains(&"finalize".to_string()), "{:?}", kinds(&events));
    }

    #[test]
    fn a_failed_finalize_keeps_the_answer_for_its_repair_round() {
        let mut l = sl("A", Phase::Reviewed(Verdict::Pass), 0);
        l.author = Some("claude".into());
        l.feature = "login".into();
        l.owner_note = Some("n".into());
        l.swap_engine = Some("codex".into());
        l.answer_grant = Some(PathBuf::from("/p/x"));
        l.grants = vec![PathBuf::from("/orch/g"), PathBuf::from("/p/x")];
        let board = Arc::new(Mutex::new(vec![l]));
        let mock = Arc::new(ScriptedSteps::new(vec![], vec![]));
        mock.finalize_errs.lock().unwrap().push_back("merge conflict into feature/login in cmp: a.kt".into());
        let steps: Arc<dyn RunSteps> = mock.clone();
        let mut c = caps_at(NOW, &["claude", "codex"]);
        c.qc_enabled = false;
        let mut events = vec![];
        round(&board, &duo(), &c, &steps, &mut events);
        let b = board.lock().unwrap();
        assert!(matches!(b[0].phase, Phase::AwaitingOrchestrator(_)), "{:?}", b[0].phase);
        assert_eq!(b[0].owner_note.as_deref(), Some("n"));
        assert_eq!(b[0].swap_engine.as_deref(), Some("codex"));
        assert_eq!(b[0].answer_grant, Some(PathBuf::from("/p/x")));
        assert_eq!(b[0].grants, vec![PathBuf::from("/orch/g"), PathBuf::from("/p/x")]);
        assert!(!kinds(&events).contains(&"answer_done".to_string()), "{:?}", kinds(&events));
    }

    #[test]
    fn an_allowance_the_orchestrator_already_gave_is_not_removed_with_the_answer() {
        let mut l = worn("A");
        l.grants = vec![PathBuf::from("/p/x")];
        let mut loops = vec![l];
        answered(&mut loops, &answer_for("A", Kind::Allow, None, Source::App));
        assert_eq!(loops[0].grants, vec![PathBuf::from("/p/x")]);
        assert_eq!(loops[0].answer_grant, None, "this answer added nothing to the grants");
        let (engines, caps, steps) = park_ctx_parts();
        let run = ParkCtx { engines: &engines, caps: &caps, steps: &steps };
        let mut events = vec![];
        park_story(&mut loops, "A", "again".into(), ParkOn::Other, &run, &mut |e| events.push(e));
        assert_eq!(loops[0].grants, vec![PathBuf::from("/p/x")], "the Orchestrator's grant stays");
    }

    #[test]
    fn a_ticket_that_went_back_reverts_to_ready_not_to_parked() {
        // Built at Start from `needs_human` files: a failed run writes
        // `prior_status` back, so it must say what the file now says.
        let mut a = worn("A");
        a.prior_status = "needs_human".into();
        let mut b = worn("B");
        b.prior_status = "needs_human".into();
        b.depends_on = strings(&["A"]);
        b.waiting_on = strings(&["A"]);
        let mut loops = vec![a, b];
        let (went, _) = answered(&mut loops, &answer_for("A", Kind::Retry, None, Source::App));
        assert_eq!(went.back, strings(&["A", "B"]));
        assert_eq!(loops[0].prior_status, "ready", "the answered ticket");
        assert_eq!(loops[1].prior_status, "ready", "a dependent that went back");
        // A dependent that stays keeps its own.
        let mut a = worn("A");
        a.prior_status = "needs_human".into();
        let x = sl("X", Phase::Parked("cap".into()), 1);
        let mut c = worn("C");
        c.prior_status = "needs_human".into();
        c.depends_on = strings(&["A", "X"]);
        c.waiting_on = strings(&["A", "X"]);
        let mut loops = vec![a, x, c];
        answered(&mut loops, &answer_for("A", Kind::Retry, None, Source::App));
        assert_eq!(loops[2].prior_status, "needs_human");
        // A Ready loop that only receives an answer keeps its prior status.
        let mut r = worn("R");
        r.phase = Phase::Ready;
        r.prior_status = "in_progress".into();
        let mut loops = vec![r];
        answered(&mut loops, &answer_for("R", Kind::Retry, None, Source::App));
        assert_eq!(loops[0].prior_status, "in_progress");
    }

    #[test]
    fn the_file_goes_back_to_ready() {
        let dir = std::env::temp_dir().join(format!("mezkaa_orch_answer_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let write = |name: &str, body: &str| {
            let f = dir.join(name);
            std::fs::write(&f, body).unwrap();
            let parsed = crate::stories::parse_story_file(&f).unwrap();
            (f, parsed)
        };
        let (fa, pa) = write("a.md", "---\nid: A\ntitle: T\nstatus: needs_human\nparked_reason: \"stuck\"\n---\nbody\n");
        let (fb, pb) = write("b.md", "---\nid: B\ntitle: T\nstatus: needs_human\nparked_reason: \"blocked by A: stuck\"\ndepends_on: [A]\n---\nbody\n");
        let mut b = StoryLoop::from_parsed(&pb, 1);
        b.waiting_on = strings(&["A"]);
        let mut loops = vec![StoryLoop::from_parsed(&pa, 0), b];
        assert!(matches!(loops[0].phase, Phase::Parked(_)) && loops[1].depends_on == strings(&["A"]));
        let (went, _) = answered(&mut loops, &answer_for("A", Kind::Retry, None, Source::App));
        assert_eq!(went.back, strings(&["A", "B"]));
        for f in [&fa, &fb] {
            let p = crate::stories::parse_story_file(f).unwrap();
            assert_eq!(p.frontmatter.status.as_deref(), Some("ready"), "{}", f.display());
            let text = std::fs::read_to_string(f).unwrap();
            assert!(!text.contains("parked_reason"), "{text}");
            assert!(text.ends_with("body\n"), "{text}");
        }
        // A Ready loop (a Start) is not written: its file keeps what it holds.
        let (fc, pc) = write("c.md", "---\nid: C\ntitle: T\nstatus: in_progress\n---\nbody\n");
        let mut loops = vec![StoryLoop::from_parsed(&pc, 0)];
        assert_eq!(loops[0].phase, Phase::Ready);
        let (went, _) = answered(&mut loops, &answer_for("C", Kind::Retry, None, Source::App));
        assert_eq!(went.back, strings(&["C"]));
        assert_eq!(crate::stories::parse_story_file(&fc).unwrap().frontmatter.status.as_deref(), Some("in_progress"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- Part 2 piece 2, Task 4: the one-ticket engine swap (spec §6.4) ----

    /// The user's setup: implementers [claude], reviewers [codex], the
    /// Orchestrator codex, both engines usable unless `available` says less.
    fn user_caps(available: &[&str]) -> Caps {
        caps_roles(NOW, available, &["claude"], &["codex"])
    }

    /// `l` with "Use codex instead" in force.
    fn swapped(mut l: StoryLoop) -> StoryLoop {
        l.swap_engine = Some("codex".into());
        l
    }

    #[test]
    fn a_swapped_ticket_is_written_by_its_engine_though_not_an_implementer() {
        let c = user_caps(&["claude", "codex"]);
        let a = swapped(sl("A", Phase::Ready, 0));
        assert_eq!(dispatches(&plan(&[a.clone()], &duo(), &c, &HashMap::new(), 0)), vec![("A".to_string(), "codex".to_string())]);
        // The plan's author (and an engine to avoid) does not move it.
        let mut p = a.clone();
        p.assigned_author = Some("claude".into());
        p.avoid_engine = Some("codex".into());
        assert_eq!(dispatches(&plan(&[p], &duo(), &c, &HashMap::new(), 0)), vec![("A".to_string(), "codex".to_string())]);
        // The health view names codex alone for it.
        assert_eq!(step_engines(&a, &[a.clone()], &duo(), &c), Some(strings(&["codex"])));
        // codex paused: nothing starts, claude does not stand in, and the run waits.
        assert_eq!(plan(&[a.clone()], &duo(), &user_caps(&["claude"]), &HashMap::new(), 0), vec![]);
        // codex busy: A waits, and an unswapped B behind it still goes to claude.
        let mut busy = user_caps(&["claude", "codex"]);
        busy.engine_parallel.insert("codex".into(), 1);
        let inflight = HashMap::from([("codex".to_string(), 1usize)]);
        let board = vec![a, sl("B", Phase::Ready, 1)];
        assert_eq!(dispatches(&plan(&board, &duo(), &busy, &inflight, 0)), vec![("B".to_string(), "claude".to_string())]);
    }

    #[test]
    fn its_fix_and_restart_stay_on_that_engine() {
        let c = user_caps(&["claude", "codex"]);
        let fix = |l: StoryLoop, c: &Caps| plan(&[l], &duo(), c, &HashMap::new(), 0);
        let fixed_by = |e: &str| vec![Action::Fix { story: "A".into(), author: e.into() }];
        // A failed review: codex fixes, though only claude implements.
        let mut f = swapped(sl("A", Phase::Reviewed(Verdict::Fail(vec!["x".into()])), 0));
        f.author = Some("codex".into());
        assert_eq!(fix(f.clone(), &c), fixed_by("codex"));
        assert_eq!(step_engines(&f, &[f.clone()], &duo(), &c), Some(strings(&["codex"])));
        assert_eq!(fix(f, &user_caps(&["claude"])), vec![], "codex paused: the fix waits");
        // A due fix restart, and a due author restart (also one whose last
        // author was claude, from before the answer).
        let mut w = swapped(sl("A", Phase::Waiting { step: Step::Fix, until: NOW, reason: "r".into() }, 0));
        w.author = Some("codex".into());
        assert_eq!(fix(w, &c), fixed_by("codex"));
        for last in ["codex", "claude"] {
            let mut w = swapped(sl("A", Phase::Waiting { step: Step::Author, until: NOW, reason: "r".into() }, 0));
            w.author = Some(last.into());
            assert_eq!(dispatches(&fix(w.clone(), &c)), vec![("A".to_string(), "codex".to_string())], "last author {last}");
            assert_eq!(step_engines(&w, &[w.clone()], &duo(), &c), Some(strings(&["codex"])));
            assert_eq!(fix(w, &user_caps(&["claude"])), vec![], "codex paused: the restart waits");
        }
    }

    #[test]
    fn its_review_goes_to_another_engine() {
        let c = user_caps(&["claude", "codex"]);
        let rev = |r: &str| vec![Action::Review { story: "A".into(), reviewer: r.into() }];
        let a = swapped(authored_by("A", "codex"));
        // claude reviews, though only codex is a reviewer.
        assert_eq!(plan(&[a.clone()], &duo(), &c, &HashMap::new(), 0), rev("claude"));
        assert_eq!(step_engines(&a, &[a.clone()], &duo(), &c), Some(strings(&["claude"])));
        // The plan's reviewer codex is not honoured for it.
        let mut p = a.clone();
        p.assigned_reviewer = Some("codex".into());
        assert_eq!(plan(&[p], &duo(), &c, &HashMap::new(), 0), rev("claude"));
        // A due review restart too.
        let mut w = a.clone();
        w.phase = Phase::Waiting { step: Step::Review, until: NOW, reason: "r".into() };
        assert_eq!(plan(&[w], &duo(), &c, &HashMap::new(), 0), rev("claude"));
        // One of the run's reviewers other than the writer is preferred.
        let c3 = caps_roles(NOW, &["claude", "codex", "agy"], &["claude"], &["codex", "agy"]);
        assert_eq!(plan(&[a.clone()], &engines3(), &c3, &HashMap::new(), 0), rev("agy"));
        // That reviewer paused: any other engine of the run.
        let c3p = caps_roles(NOW, &["claude", "codex"], &["claude"], &["codex", "agy"]);
        assert_eq!(plan(&[a], &engines3(), &c3p, &HashMap::new(), 0), rev("claude"));
    }

    #[test]
    fn its_review_waits_when_no_other_engine_is_usable() {
        let a = swapped(authored_by("A", "codex"));
        // Only codex usable: no review, not codex, and the run waits (no Halt).
        assert_eq!(plan(&[a.clone()], &duo(), &user_caps(&["codex"]), &HashMap::new(), 0), vec![]);
        // claude busy (at its cap, reviewing B): the same.
        let mut busy = user_caps(&["claude", "codex"]);
        busy.engine_parallel.insert("claude".into(), 1);
        let inflight = HashMap::from([("claude".to_string(), 1usize)]);
        let mut b = authored_by("B", "codex");
        b.phase = Phase::Reviewing;
        assert_eq!(plan(&[a.clone(), b], &duo(), &busy, &inflight, 0), vec![]);
        // A run with codex alone: no review, ever (codex never reviews it).
        let solo = vec!["codex".to_string()];
        let c = caps_roles(NOW, &["codex"], &[], &[]);
        assert_eq!(plan(&[a.clone()], &solo, &c, &HashMap::new(), 0), vec![Action::Halt { reason: HaltReason::Drained }]);
        // Driven through the executor: nothing runs until claude is back.
        let board = Arc::new(Mutex::new(vec![a]));
        let mock = Arc::new(ScriptedSteps::new(vec![], vec![]));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let mut events = vec![];
        assert_eq!(round(&board, &duo(), &user_caps(&["codex"]), &steps, &mut events), SessionMode::Running);
        assert!(mock.calls().is_empty(), "{:?}", mock.calls());
        round(&board, &duo(), &user_caps(&["claude", "codex"]), &steps, &mut events);
        assert_eq!(mock.calls(), vec!["review:A:claude"]);
    }

    #[test]
    fn a_replan_keeps_the_swap() {
        for at_start in [true, false] {
            let mut loops = vec![swapped(sl("A", Phase::Ready, 0))];
            let replan = run_plan_with(|p| {
                p.assign.insert("A".into(), crate::run_plan::Assignment { author: Some("claude".into()), subagent: None, reviewer: Some("codex".into()) });
            });
            apply_run_plan(&mut loops, &replan, at_start);
            assert_eq!(loops[0].swap_engine.as_deref(), Some("codex"), "at_start {at_start}");
            let c = user_caps(&["claude", "codex"]);
            assert_eq!(dispatches(&plan(&loops, &duo(), &c, &HashMap::new(), 0)), vec![("A".to_string(), "codex".to_string())]);
            loops[0].author = Some("codex".into());
            loops[0].phase = Phase::Authored;
            assert_eq!(plan(&loops, &duo(), &c, &HashMap::new(), 0), vec![Action::Review { story: "A".into(), reviewer: "claude".into() }]);
        }
    }

    #[test]
    fn a_recovery_switch_keeps_the_swap() {
        let hhmm = crate::outcome::local_hhmm(NOW);
        let engines = duo();
        let crash = || RunOutcome::Interrupted(WorkerOutcome::Crashed { detail: "boom".into() });
        // claude, an implementer, is free (a switch would be taken): codex
        // restarts twice, then the switch is a restart on codex, then it parks.
        let board = Arc::new(Mutex::new(vec![swapped(sl("A", Phase::Ready, 0))]));
        let mock = Arc::new(ScriptedSteps::new(vec![crash(), crash(), crash(), crash()], vec![]));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let c = Caps { max_repairs: 0, ..user_caps(&["claude", "codex"]) };
        let mut events = vec![];
        for _ in 0..3 {
            round(&board, &engines, &c, &steps, &mut events);
        }
        {
            let b = board.lock().unwrap();
            assert_eq!(b[0].avoid_engine, None, "never switched off codex");
            assert_eq!(b[0].attempts.last().map(String::as_str), Some(format!("{hhmm} author/codex: crashed: boom → restart on codex").as_str()));
            assert!(matches!(&b[0].phase, Phase::Waiting { step: Step::Author, .. }), "{:?}", b[0].phase);
        }
        for _ in 0..2 {
            round(&board, &engines, &c, &steps, &mut events);
        }
        assert_eq!(mock.calls(), vec!["author:A:codex"; 4]);
        assert!(matches!(&board.lock().unwrap()[0].phase, Phase::Parked(_)), "{:?}", board.lock().unwrap()[0].phase);
        // A rate limit on codex waits for its reset (no switch to claude, no
        // restart on codex before it).
        let board = Arc::new(Mutex::new(vec![swapped(sl("B", Phase::Ready, 0))]));
        let mock = Arc::new(ScriptedSteps::new(vec![RunOutcome::Interrupted(WorkerOutcome::RateLimited { resets_at: Some(NOW + 600) })], vec![]));
        let steps: Arc<dyn RunSteps> = mock.clone();
        let c = user_caps(&["claude", "codex"]);
        round(&board, &engines, &c, &steps, &mut events);
        {
            let b = board.lock().unwrap();
            assert!(matches!(&b[0].phase, Phase::Waiting { until, .. } if *until > NOW), "waits: {:?}", b[0].phase);
            assert_eq!(b[0].avoid_engine, None);
        }
        round(&board, &engines, &c, &steps, &mut events);
        assert_eq!(mock.calls(), vec!["author:B:codex"]);
        // Its review on claude, rate-limited: never codex. With a third
        // engine the review switches to it; with two it waits for claude.
        for (engines, c, calls) in [
            (engines3(), caps_roles(NOW, &["claude", "codex", "agy"], &["claude"], &["codex"]), vec!["review:R:claude", "review:R:agy"]),
            (duo(), user_caps(&["claude", "codex"]), vec!["review:R:claude"]),
        ] {
            let board = Arc::new(Mutex::new(vec![swapped(authored_by("R", "codex"))]));
            let mock = Arc::new(ScriptedSteps::new(vec![], vec![]));
            mock.reviews.lock().unwrap().push_back(Err(WorkerOutcome::RateLimited { resets_at: Some(NOW + 600) }));
            let steps: Arc<dyn RunSteps> = mock.clone();
            round(&board, &engines, &c, &steps, &mut events);
            round(&board, &engines, &c, &steps, &mut events);
            assert_eq!(mock.calls(), calls);
        }
    }

    #[test]
    fn a_ticket_without_a_swap_is_picked_as_before() {
        let c = user_caps(&["claude", "codex"]);
        let a = sl("A", Phase::Ready, 0);
        assert_eq!(dispatches(&plan(&[a.clone()], &duo(), &c, &HashMap::new(), 0)), vec![("A".to_string(), "claude".to_string())]);
        assert_eq!(step_engines(&a, &[a.clone()], &duo(), &c), Some(strings(&["claude"])));
        assert_eq!(plan(&[authored_by("A", "claude")], &duo(), &c, &HashMap::new(), 0),
            vec![Action::Review { story: "A".into(), reviewer: "codex".into() }]);
        let mut f = sl("A", Phase::Reviewed(Verdict::Fail(vec!["x".into()])), 0);
        f.author = Some("claude".into());
        assert_eq!(plan(&[f], &duo(), &c, &HashMap::new(), 0), vec![Action::Fix { story: "A".into(), author: "claude".into() }]);
        // A codex-authored ticket without a swap is fixed by an implementer,
        // and a lone reviewer still reviews its own engine's work.
        let mut g = sl("A", Phase::Reviewed(Verdict::Fail(vec!["x".into()])), 0);
        g.author = Some("codex".into());
        assert_eq!(plan(&[g], &duo(), &c, &HashMap::new(), 0), vec![Action::Fix { story: "A".into(), author: "claude".into() }]);
        assert_eq!(plan(&[authored_by("A", "codex")], &duo(), &c, &HashMap::new(), 0),
            vec![Action::Review { story: "A".into(), reviewer: "codex".into() }]);
    }
}
