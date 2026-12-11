//! Feedback on a feature's PR, the side that is not pure, behind
//! `FeedbackDeps` (one production construction: `AppFeedback` in `lib.rs`).
//!
//! - **A check** of a project (`check_project`): each saved PR record whose
//!   link `delivery::is_project_pr_url` passes is read once (`feedback_gh::read`
//!   through `FeedbackDeps::gh`, or the UI test copy's seeded read), merged
//!   into the stored points (`feedback::merge`, `feedback_store::apply_merge`)
//!   and its check row stored. A failed or unreadable read changes no point:
//!   only the check row is written. New GitHub points raise one "New comments"
//!   notice per feature (the OS and the Telegram queue, a `comments_found`
//!   event in the newest session). A check only fills Mezkaa's own list: it
//!   never writes a ticket, starts a run, ticks a point or writes to GitHub.
//! - **The gate** (`Gate`): one check at a time for the whole app. The screen's
//!   check waits for a running one; the background's skips its turn.
//! - **The background checker** (`run_checker`): one minute after launch, then
//!   every ten minutes, every project, PRs not merged or closed at their last
//!   read. The screen opening skips those PRs too; Refresh and a PR update
//!   read them, and a PR never read is read once whatever its state.
//! - **The cards** (`cards`): what the Pull requests screen shows of the
//!   feedback, from the store only (no GitHub).
//! - **The user's points** (`add_point`, `edit_point`, `delete_point`, `tick`,
//!   `ignore`, `stage_shot_path`, `stage_shot_bytes`): typed points and their
//!   screenshots, staged in `<app data dir>/feedback`, never in a project.
//! - **Send** (`send`, spec §8): the gate held while it reads (the records,
//!   the feature's name, the branches, each PR's state now through `gh`, no
//!   run lock) and accepts; acceptance is one step under the run state's lock
//!   (`accept_locked`: a round whose ticket file never appeared dropped, the
//!   points and the unfinished round read again (a round in the PR whose
//!   summary is still owed is finished, `in_pr_rounds`), `feedback::accept`, the round's number
//!   past every stored round and every number a ticket file carries, the
//!   round's shots numbered across its points, the ticket's number, the round
//!   stored and committed, and only then its file created whole, and only
//!   then, a run being active, set waiting; a file that cannot be created
//!   takes the round back), so two presses make one round, a crash leaves no
//!   ticket without its round, and no reader outside the lock sees a waiting
//!   round without its file. A round is dropped for a missing file only when
//!   its stories folder can be listed (`ticket_file_gone`). The only writer of a
//!   feedback ticket. Then, every lock dropped, Play's Start for that ticket
//!   alone, or the round waits; a refused Start wakes the rounds waiting on
//!   it (`FeedbackDeps::after_refused_start`), as Start now's does. Send
//!   writes the round's one `feedback_sent` line (`record_sent`).
//! - **A round's Start** (`start_round`, `start_now`, `after_run`, `at_launch`):
//!   "Start now"; after a run's end, and after a refused Start (which no run
//!   end follows), on the thread spawned for the answers' pump, the oldest
//!   waiting round starts (nothing after the user's Stop); at launch a
//!   waiting round becomes "not started" and nothing starts. Send takes the
//!   ids the card showed (`shown`): only those are sent or ignored.
//! - **A round's end** (`settle`, at the end of every check, behind the gate,
//!   with that check's reads; spec §9): every open round's state worked out
//!   from the facts (`round_state`: the ticket's file and status, the PR
//!   records, which carry the round only under its ticket's id and its
//!   round's title (`carrying`), the stored PR states); a dropped round stored only under the
//!   run state's lock after a second look at its ticket's file, its points
//!   back; a round not delivered stored, nothing posted; a round in the PR
//!   gets one summary comment per PR its delivery updated, posted through
//!   the bounded, non-retrying `gh` only on an open PR with a read in hand,
//!   after looking for the round's mark (`feedback::already_posted`), and
//!   remembered once posted (even without a printed link). The cards show the
//!   same states, storing nothing. `round_of_update` names the round a PR
//!   update carried for the "PR updated" notice; after such an update a check
//!   of the project runs on a thread of its own (`Trigger::AfterUpdate`).
//!
//! Locks: the gate, then the run state (`with_run_state`), then `Db` (taken
//! only inside `FeedbackDeps::db`, or by `next_ticket_id`, called under the
//! run state); never the other way. The gate is held across a check's reads,
//! its round ends and posts, and Send's state reads; the run state and `Db`
//! never are, nor across a `gh` call, a notice, an emit or a Start. No other `FeedbackDeps` method is called while
//! `Db` is held.

use crate::delivery::{self, Gh};
use crate::feedback::{self, Point, PointState, PrRead, Source};
use crate::feedback_gh;
use crate::feedback_store::{self as store, CheckRow};
use crate::pulls::{self, SavedPr};
use crate::timeline::{self, Notification, TimelineEvent};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, TryLockError};

/// The first background check, this long after launch.
pub const FIRST_CHECK_SECS: u64 = 60;
/// The background checks after the first, this far apart.
pub const CHECK_EVERY_SECS: u64 = 600;
/// A failed check's stored error is at most this many characters.
const ERROR_MAX: usize = 200;

/// What the feedback code needs from the app; one production implementation
/// (`AppFeedback` in `lib.rs`), fakes in the tests.
pub trait FeedbackDeps {
    /// The app's database, its lock held for `f` (and only for `f`).
    fn db(&self, f: &mut dyn FnMut(&rusqlite::Connection));
    /// The run state's mode and its project, under the run state's lock.
    fn with_run_state(&self, f: &mut dyn FnMut(&str, Option<i64>));
    fn projects(&self) -> Vec<i64>;
    /// The project's component roots.
    fn paths(&self, group_id: i64) -> Result<Vec<String>, String>;
    fn project_name(&self, group_id: i64) -> String;
    /// The `owner/name` of each component's remote.
    fn repo_slugs(&self, group_id: i64) -> Vec<String>;
    /// `gh`, bounded and not retrying; `None` in the UI test copy.
    fn gh(&self) -> Option<&dyn Gh>;
    /// The UI test copy's seeded read under a component root (Task 11): a JSON
    /// object from each PR link to the answer `gh api graphql` would give for
    /// it. `None` everywhere else.
    fn seeded(&self, root: &Path) -> Option<String>;
    /// The project's tickets, read from their files now.
    fn stories(&self, group_id: i64) -> Result<Vec<TicketNow>, String>;
    /// The screenshots' folder (`<app data dir>/feedback`); an empty path when
    /// it is not known, and then nothing is stored.
    fn shots_dir(&self) -> PathBuf;
    fn now_ms(&self) -> u64;
    fn new_id(&self) -> String;
    /// A "New comments" notice told to macOS and handed to the Telegram queue.
    fn tell_comments(&self, group_id: i64, n: &Notification);
    /// The app event `feedback-changed` `{ group_id }`.
    fn changed(&self, group_id: i64);
    /// Play's Start for exactly these tickets (`play_blocking` with
    /// `Play::Named`: its refusals, pre-flight, Limits and the test copy's
    /// refusal). Called with no lock held.
    fn start(&self, group_id: i64, ids: Vec<String>) -> Result<(), String>;
    /// Whether `feature/<slug>` exists as a local branch in `root`.
    fn feature_branch_exists(&self, root: &Path, slug: &str) -> bool;
    /// The project's next ticket id (`<KEY>-<n>`), reserved from its counter
    /// (the one every ticket creator uses). Called with `Db` not held.
    fn next_ticket_id(&self, group_id: i64) -> Result<String, String>;
    /// A Start just ended in an error: whether the user's Stop cancelled it,
    /// the mark taken as it is read (as `AnswerDeps::take_stop_mark`).
    fn take_stop_mark(&self) -> bool;
    /// false in the UI test copy, where a round's Start is never asked for.
    fn runs_start(&self) -> bool;
    /// Send's or Start now's Start was refused (`by_user`: the user's Stop
    /// cancelled it). No run end follows a refusal, so this wakes the rounds
    /// waiting on it: `after_run` on a thread of its own, no lock held
    /// (`spawn_pump` in `lib.rs`). Never called from `after_run` or
    /// `start_round`, so a refused Start inside `after_run` does not loop.
    fn after_refused_start(&self, by_user: bool);
}

/// A ticket as its file says now.
#[derive(Clone, Debug, PartialEq)]
pub struct TicketNow {
    pub id: String,
    pub file: String,
    pub status: Option<String>,
    pub parked_reason: Option<String>,
    pub feature: Option<String>,
    pub feedback_round: Option<u32>,
    pub components: Vec<String>,
}

/// Why a check runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    /// The Pull requests screen opened.
    Screen,
    /// The screen's Refresh button.
    Refresh,
    /// The background checker.
    Background,
    /// After a PR update (a round's end: `settle`).
    AfterUpdate,
}

/// One check at a time for the whole app.
pub struct Gate(Mutex<()>);

impl Gate {
    pub const fn new() -> Self {
        Gate(Mutex::new(()))
    }

    /// Waits for a running check to end.
    fn wait(&self) -> MutexGuard<'_, ()> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The gate, unless a check holds it now.
    fn try_enter(&self) -> Option<MutexGuard<'_, ()>> {
        match self.0.try_lock() {
            Ok(g) => Some(g),
            Err(TryLockError::Poisoned(p)) => Some(p.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        }
    }
}

/// The app's gate.
pub static GATE: Gate = Gate::new();

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct ShotView {
    pub id: String,
    pub name: String,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct PointView {
    pub id: String,
    pub source: String,
    pub component: String,
    pub author: String,
    pub bot: bool,
    pub text: String,
    pub context: Option<String>,
    pub path: Option<String>,
    pub line: Option<u32>,
    pub url: Option<String>,
    pub created_ms: u64,
    pub ticked: bool,
    pub shots: Vec<ShotView>,
}

/// A round on the card, worked out from the facts as the card is built.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct RoundView {
    pub n: u32,
    pub ticket: String,
    /// waiting | working | parked | in_pr | dropped | not_started | not_delivered
    pub state: String,
    pub reason: Option<String>,
    pub points: Vec<PointView>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct FeedbackCard {
    pub slug: String,
    /// When GitHub was last reached for every PR of the feature (the oldest).
    pub checked_ms: Option<u64>,
    pub check_error: Option<String>,
    /// false in the UI test copy.
    pub asked: bool,
    /// "merged" | "closed" when every PR of the feature is.
    pub closed: Option<String>,
    pub new_points: Vec<PointView>,
    pub ignored: Vec<PointView>,
    /// The feature's rounds, newest first.
    pub rounds: Vec<RoundView>,
    pub left_out: usize,
    /// Why Send is off now; `None` when it can be pressed.
    pub send_refused: Option<String>,
}

/// A failed check's error as stored: its first line, every link cut to its
/// scheme and host (no user, token, path or query), at most `ERROR_MAX` characters.
pub fn error_line(e: &str) -> String {
    let first = e.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let words: Vec<String> = first
        .split_whitespace()
        .map(|w| match w.find("://") {
            Some(i) => {
                let rest = &w[i + 3..];
                let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
                let host = authority.rsplit('@').next().unwrap_or(authority);
                format!("{}://{host}", &w[..i])
            }
            None => w.to_string(),
        })
        .collect();
    words.join(" ").chars().take(ERROR_MAX).collect()
}

/// The OS notification of a "New comments" notice: `Mezkaa: <title>`, and the
/// first of its lines.
pub fn os_text(n: &Notification) -> (String, String) {
    (format!("Mezkaa: {}", n.title), n.reason.lines().next().unwrap_or("").to_string())
}

/// One PR's answer from the test copy's seeded file: a JSON object from each
/// PR link to the answer `gh api graphql` gives, read by the same parser.
fn seeded_read(text: &str, url: &str) -> Result<PrRead, String> {
    let all: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("unreadable seeded comments: {e}"))?;
    let one = all.get(url).ok_or("nothing is seeded for this PR")?;
    feedback_gh::parse_read(&one.to_string())
}

/// A saved record Mezkaa may read: its link is a PR of one of the project's
/// repos and, when its component's own repo is known, of that repo.
fn trusted(s: &SavedPr, slugs: &[String]) -> bool {
    let url = &s.record.url;
    delivery::is_project_pr_url(url, slugs)
        && s.own_repo.as_ref().is_none_or(|own| delivery::is_project_pr_url(url, std::slice::from_ref(own)))
}

fn closed(state: &str) -> bool {
    state == "merged" || state == "closed"
}

/// The read of one PR: the seeded answer when there is one, else `gh`.
fn read_pr(gh: Option<&dyn Gh>, seeded: Option<&str>, url: &str) -> Result<PrRead, String> {
    match (seeded, gh) {
        (Some(text), _) => seeded_read(text, url),
        (None, Some(gh)) => feedback_gh::read(gh, url),
        (None, None) => Err("GitHub is not asked here".into()),
    }
}

/// Checks the project: each trusted saved PR is read and merged into the
/// store, then the cards. `Background` skips its turn when a check is running.
pub fn check_project(d: &dyn FeedbackDeps, gate: &Gate, group_id: i64, why: Trigger) -> Vec<FeedbackCard> {
    check_gated(d, gate, group_id, why);
    cards(d, group_id)
}

/// The check behind the gate: waited for, or skipped by the background.
/// false when it was skipped.
fn check_gated(d: &dyn FeedbackDeps, gate: &Gate, group_id: i64, why: Trigger) -> bool {
    let held = if why == Trigger::Background { gate.try_enter() } else { Some(gate.wait()) };
    if held.is_none() {
        return false;
    }
    let reads = check_locked(d, group_id, why);
    // Still behind the gate: no other check or Send runs while a round ends
    // and its summary is posted.
    settle(d, group_id, &reads);
    true
}

/// What one check found for a feature: the GitHub points it added (all its
/// PRs together) and the link of the first PR that added one.
struct Found {
    slug: String,
    url: String,
    added: Vec<Point>,
}

/// One PR's read of a check: `(slug, component, read)`.
pub type CheckRead = (String, String, PrRead);

/// The check itself, the gate held by the caller. The reads it made, for
/// `settle`.
fn check_locked(d: &dyn FeedbackDeps, group_id: i64, why: Trigger) -> Vec<CheckRead> {
    let Ok(paths) = d.paths(group_id) else { return Vec::new() };
    let Some(first) = paths.first() else { return Vec::new() };
    let slugs = d.repo_slugs(group_id);
    let gh = d.gh();
    let mut found: Vec<Found> = Vec::new();
    let mut reads: Vec<CheckRead> = Vec::new();
    let mut wrote = false;
    for p in &paths {
        let seeded = d.seeded(Path::new(p));
        if gh.is_none() && seeded.is_none() {
            continue;
        }
        for s in pulls::load_saved(std::slice::from_ref(p)) {
            if !trusted(&s, &slugs) {
                continue;
            }
            let Some((added, read)) = check_pr(d, group_id, &s, why, gh, seeded.as_deref()) else { continue };
            wrote = true;
            if let Some(r) = read {
                reads.push((s.slug.clone(), s.record.component.clone(), r));
            }
            if added.is_empty() {
                continue;
            }
            match found.iter_mut().find(|f| f.slug == s.slug) {
                Some(f) => f.added.extend(added),
                None => found.push(Found { slug: s.slug.clone(), url: s.record.url.clone(), added }),
            }
        }
    }
    if wrote {
        d.changed(group_id);
    }
    if found.is_empty() {
        return reads;
    }
    let tickets = feature_tickets(d, group_id);
    for f in &found {
        let name = feedback::feature_name(&tickets, &f.slug).unwrap_or_else(|| f.slug.clone());
        tell_found(d, group_id, Path::new(first), &name, &f.url, &f.added);
    }
    reads
}

/// `(id, feature)` of the project's tickets that name a feature; none when
/// they cannot be read.
fn feature_tickets(d: &dyn FeedbackDeps, group_id: i64) -> Vec<(String, String)> {
    d.stories(group_id)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|t| Some((t.id, t.feature?)))
        .collect()
}

/// What a PR's check reads before the read: its last check, its known GitHub
/// points (every state) and the links of Mezkaa's own summary comments on it.
type Before = (Option<CheckRow>, Vec<Point>, Vec<String>);

/// One PR: the last check, the known points and Mezkaa's own summaries read
/// (`Db`, released), the read (no lock), then the merge and the check row
/// stored (`Db`). `None` when it was not read (the background or the screen
/// opening, and a PR merged or closed at its last read; or the store could not be read);
/// otherwise the GitHub points it added (none after a failed read) and the
/// read itself when it succeeded.
fn check_pr(
    d: &dyn FeedbackDeps,
    group_id: i64,
    s: &SavedPr,
    why: Trigger,
    gh: Option<&dyn Gh>,
    seeded: Option<&str>,
) -> Option<(Vec<Point>, Option<PrRead>)> {
    let (slug, component, url) = (s.slug.as_str(), s.record.component.as_str(), s.record.url.as_str());
    let mut before: Result<Before, String> = Err(String::new());
    d.db(&mut |conn| {
        before = (|| {
            let prev = store::checks(conn, group_id)?.into_iter().find(|c| c.slug == slug && c.component == component);
            let known: Vec<Point> = store::points(conn, group_id, slug)?
                .into_iter()
                .filter(|p| p.source != Source::App && p.component == component)
                .collect();
            let remembered: Vec<String> = store::rounds(conn, group_id, slug)?
                .into_iter()
                .flat_map(|r| r.summaries)
                // An empty link: posted, its link not known yet (the mark finds it).
                .filter(|(c, link)| c == component && !link.is_empty())
                .map(|(_, link)| link)
                .collect();
            Ok((prev, known, remembered))
        })();
    });
    let (prev, known, remembered) = match before {
        Ok(b) => b,
        Err(e) => {
            eprintln!("[mezkaa] feedback: the store could not be read for {slug}: {e}");
            return None;
        }
    };
    // The background and the screen opening skip a PR merged or closed at its
    // last read (one never read is read once); Refresh and a PR update read it.
    let skips = matches!(why, Trigger::Background | Trigger::Screen);
    if skips && prev.as_ref().and_then(|c| c.state.as_deref()).is_some_and(closed) {
        return None;
    }
    // The read: no lock held.
    let read = read_pr(gh, seeded, url);
    let now = d.now_ms();
    let failed = |e: &str| CheckRow {
        group_id,
        slug: slug.to_string(),
        component: component.to_string(),
        // When GitHub was last reached stays as it was (0: never).
        checked_ms: prev.as_ref().map_or(0, |c| c.checked_ms),
        ok: false,
        error: Some(error_line(e)),
        state: prev.as_ref().and_then(|c| c.state.clone()),
        left_out: prev.as_ref().map_or(0, |c| c.left_out),
    };
    let mut added = Vec::new();
    let mut kept = None;
    match read {
        Err(e) => {
            let row = failed(&e);
            d.db(&mut |conn| {
                if let Err(e) = store::save_check(conn, &row) {
                    eprintln!("[mezkaa] feedback: a check could not be stored: {e}");
                }
            });
        }
        Ok(r) => {
            let ctx = feedback::MergeCtx { group_id, slug, component, remembered: &remembered };
            let m = feedback::merge(&known, &r, &ctx, &mut || d.new_id());
            let mut merged = false;
            d.db(&mut |conn| {
                let row = match store::apply_merge(conn, &m) {
                    Ok(()) => {
                        merged = true;
                        CheckRow {
                            group_id,
                            slug: slug.to_string(),
                            component: component.to_string(),
                            checked_ms: now,
                            ok: true,
                            error: None,
                            state: Some(r.state.clone()),
                            left_out: m.left_out,
                        }
                    }
                    Err(e) => failed(&e),
                };
                if let Err(e) = store::save_check(conn, &row) {
                    eprintln!("[mezkaa] feedback: a check could not be stored: {e}");
                }
            });
            if merged {
                added = m.add;
            }
            kept = Some(r);
        }
    }
    Some((added, kept))
}

/// One "New comments" notice for a feature: written under the project's
/// notice root, told (the OS and the Telegram queue), and a `comments_found`
/// line on the project's newest session. No lock held.
fn tell_found(d: &dyn FeedbackDeps, group_id: i64, root: &Path, feature: &str, url: &str, added: &[Point]) {
    let title = feedback::notice_title(added.len(), feature);
    let lines = feedback::notice_lines(added);
    let n = timeline::notify_pr_comments(root, &timeline::PrComments { feature, url, title: &title, lines: &lines });
    d.tell_comments(group_id, &n);
    let detail = serde_json::json!({ "feature": feature, "count": added.len() });
    timeline::append_latest(root, &TimelineEvent::now("comments_found", None, None, detail));
}

/// The background's pass: every project in turn, each skipped while another
/// check runs.
pub fn check_all(d: &dyn FeedbackDeps, gate: &Gate) {
    for group_id in d.projects() {
        check_gated(d, gate, group_id, Trigger::Background);
    }
}

fn source_name(s: Source) -> &'static str {
    match s {
        Source::App => "app",
        Source::Comment => "comment",
        Source::Review => "review",
        Source::Thread => "thread",
    }
}

/// A thread's text as the card shows it: each line that opens with an
/// author's name in backticks (`` `maya-test`: ``, as `feedback::merge`
/// writes a thread's comments) without those backticks. Display only: the
/// stored text and the ticket's text keep them. A name is a login's
/// characters (letters, digits, `-`, `_`, `[`, `]`); anything else stays.
fn without_author_ticks(text: &str) -> String {
    let login = |n: &str| !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '[' | ']'));
    text.split('\n')
        .map(|l| {
            let named = l.strip_prefix('`').and_then(|r| r.split_once("`: ")).filter(|(name, _)| login(name));
            match named {
                Some((name, rest)) => format!("{name}: {rest}"),
                None => l.to_string(),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn point_view(p: &Point, shots: &[store::Shot]) -> PointView {
    let shown = |t: &str| if p.source == Source::Thread { without_author_ticks(t) } else { t.to_string() };
    PointView {
        id: p.id.clone(),
        source: source_name(p.source).into(),
        component: p.component.clone(),
        author: p.author.clone(),
        bot: p.bot,
        text: shown(&p.text),
        context: p.context.as_deref().map(shown),
        path: p.path.clone(),
        line: p.line,
        url: p.url.clone(),
        created_ms: p.created_ms,
        ticked: p.ticked,
        shots: shots
            .iter()
            .filter(|s| s.point_id.as_deref() == Some(p.id.as_str()))
            .map(|s| ShotView { id: s.id.clone(), name: s.name.clone() })
            .collect(),
    }
}

/// The ticket of a round as the project's tickets say now: the one at its
/// file, else the one with its id. `None`: its file is gone.
fn ticket_of<'a>(tickets: &'a [TicketNow], row: &store::RoundRow) -> Option<&'a TicketNow> {
    tickets
        .iter()
        .find(|t| t.id == row.ticket && Path::new(&t.file) == Path::new(&row.ticket_file))
        .or_else(|| tickets.iter().find(|t| t.id == row.ticket))
}

/// The feature's trusted records that list the round's ticket among their
/// merged tickets (not parked): the PRs the round's delivery updated. An
/// entry is the round's ticket only when it has the ticket's id AND the
/// round's own title (`feedback::is_round_title`): an older ticket of the
/// feature whose number was given again carries no round.
fn carrying<'a>(records: &[&'a SavedPr], row: &store::RoundRow) -> Vec<&'a SavedPr> {
    let ours = |t: &delivery::PrTicket| t.id == row.ticket && t.parked.is_none() && feedback::is_round_title(&t.title, row.n, &row.slug);
    records.iter().copied().filter(|s| s.record.tickets.iter().any(ours)).collect()
}

/// "merged" when every PR of the feature is stored merged, "closed" when each
/// is merged or closed; `None` while one is open or not known.
fn gone_state(records: &[&SavedPr], checks: &[CheckRow]) -> Option<String> {
    let states: Vec<Option<&str>> = records
        .iter()
        .map(|s| {
            checks
                .iter()
                .find(|c| c.slug == s.slug && c.component == s.record.component)
                .and_then(|c| c.state.as_deref())
        })
        .collect();
    if states.is_empty() || !states.iter().all(|s| s.is_some_and(closed)) {
        return None;
    }
    Some(if states.iter().all(|s| *s == Some("merged")) { "merged" } else { "closed" }.into())
}

/// A round's state from the facts (spec §9.1, `feedback::round_now`): its
/// stored row, its ticket's file and status, the feature's PR records
/// (`records`, trusted, of the round's feature) and their stored states.
fn round_state(row: &store::RoundRow, tickets: &[TicketNow], records: &[&SavedPr], checks: &[CheckRow], run_active: bool) -> feedback::RoundNow {
    let pr_state = gone_state(records, checks);
    feedback::round_now(&feedback::RoundFacts {
        ended: row.ended.as_deref(),
        waiting: row.waiting,
        not_started: row.not_started.as_deref(),
        // A ticket without a status reads as the Board reads it (Ready).
        ticket_status: ticket_of(tickets, row).map(|t| t.status.as_deref().unwrap_or("")),
        in_record: !carrying(records, row).is_empty(),
        run_active,
        pr_state: pr_state.as_deref(),
    })
}

/// The numbers of the open rounds in `rows` that are in the PR by the facts
/// (`round_state`): finished (spec §9.1), their summary still owed. They hold
/// no later round back.
fn in_pr_rounds(rows: &[store::RoundRow], tickets: &[TicketNow], records: &[&SavedPr], checks: &[CheckRow]) -> Vec<u32> {
    rows.iter()
        .filter(|r| r.ended.is_none() && round_state(r, tickets, records, checks, false) == feedback::RoundNow::InPr)
        .map(|r| r.n)
        .collect()
}

/// The feature's unfinished round for Send: the newest open round that is
/// not in the PR (`in_pr_rounds`).
fn unfinished_round(rows: &[store::RoundRow], in_pr: &[u32]) -> Option<u32> {
    rows.iter().filter(|r| r.ended.is_none() && !in_pr.contains(&r.n)).map(|r| r.n).max()
}

/// The first non-empty line of `s`, trimmed.
fn first_line(s: &str) -> String {
    s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").to_string()
}

/// A round on the card: its state and reason (a parked round's reason is its
/// ticket's park reason's first line) and the points it sent.
fn round_view(row: &store::RoundRow, now: feedback::RoundNow, ticket: Option<&TicketNow>, pts: &[Point], shots: &[store::Shot]) -> RoundView {
    use feedback::RoundNow as R;
    let (state, reason) = match now {
        R::Waiting => ("waiting", None),
        R::Working => ("working", None),
        R::Parked => ("parked", ticket.and_then(|t| t.parked_reason.as_deref()).map(first_line).filter(|l| !l.is_empty())),
        R::InPr => ("in_pr", None),
        R::Dropped => ("dropped", None),
        R::NotStarted(why) => ("not_started", Some(why)),
        R::NotDelivered(why) => ("not_delivered", Some(why)),
    };
    RoundView {
        n: row.n,
        ticket: row.ticket.clone(),
        state: state.into(),
        reason,
        points: pts
            .iter()
            .filter(|p| p.state == PointState::Sent && p.round == Some(row.n))
            .map(|p| point_view(p, shots))
            .collect(),
    }
}

/// One feature's card from what the store holds; its rounds, newest first,
/// each worked out from the facts as they are now (nothing stored here).
#[allow(clippy::too_many_arguments)]
fn card(
    conn: &rusqlite::Connection,
    group_id: i64,
    slug: &str,
    records: &[&SavedPr],
    checks: &[CheckRow],
    tickets: &[TicketNow],
    asked: bool,
    run_active: bool,
) -> FeedbackCard {
    let mut pts = store::points(conn, group_id, slug).unwrap_or_default();
    pts.sort_by_key(|p| p.created_ms);
    let ids: Vec<String> = pts.iter().map(|p| p.id.clone()).collect();
    let shots = store::shots_of(conn, &ids).unwrap_or_default();
    let views = |state: PointState| pts.iter().filter(|p| p.state == state).map(|p| point_view(p, &shots)).collect::<Vec<_>>();
    let rows = store::rounds(conn, group_id, slug).unwrap_or_default();
    let open_round = unfinished_round(&rows, &in_pr_rounds(&rows, tickets, records, checks));
    let rounds: Vec<RoundView> = rows
        .iter()
        .rev()
        .map(|r| round_view(r, round_state(r, tickets, records, checks, run_active), ticket_of(tickets, r), &pts, &shots))
        .collect();
    let named: Vec<(String, String)> = tickets.iter().filter_map(|t| Some((t.id.clone(), t.feature.clone()?))).collect();
    // Each trusted PR of the feature with its last check (if any).
    let prs: Vec<(&str, Option<&CheckRow>)> = records
        .iter()
        .map(|s| {
            let c = s.record.component.as_str();
            (c, checks.iter().find(|r| r.slug == slug && r.component == c))
        })
        .collect();
    let states: Vec<(String, Option<String>)> =
        prs.iter().map(|(c, row)| (c.to_string(), row.and_then(|r| r.state.clone()))).collect();
    let checked_ms = if prs.is_empty() {
        None
    } else {
        prs.iter().map(|(_, row)| row.map_or(0, |r| r.checked_ms)).min().filter(|ms| *ms > 0)
    };
    let check_error = prs.iter().filter_map(|(_, row)| *row).find(|r| !r.ok).and_then(|r| r.error.clone());
    let left_out = prs.iter().filter_map(|(_, row)| *row).map(|r| r.left_out).sum();
    let all_closed = !states.is_empty() && states.iter().all(|(_, s)| s.as_deref().is_some_and(closed));
    let closed_as = all_closed.then(|| {
        if states.iter().all(|(_, s)| s.as_deref() == Some("merged")) { "merged" } else { "closed" }.to_string()
    });
    let facts = feedback::SendFacts {
        points: &pts,
        open_round,
        prs: &states,
        has_record: !records.is_empty(),
        // The branch is looked at by Send itself (Task 6), not on every card.
        missing_branch: None,
        name: feedback::feature_name(&named, slug),
    };
    let send_refused = match feedback::accept(&facts) {
        Ok(_) | Err(feedback::Refused::NothingTicked) => None,
        Err(r) => Some(feedback::refusal_line(&r, slug)),
    };
    FeedbackCard {
        slug: slug.to_string(),
        checked_ms,
        check_error,
        asked,
        closed: closed_as,
        new_points: views(PointState::New),
        ignored: views(PointState::Ignored),
        rounds,
        left_out,
        send_refused,
    }
}

/// The cards of a project's features, from the store only (no GitHub): one
/// per feature with a saved PR record or a stored check, in the records' order.
pub fn cards(d: &dyn FeedbackDeps, group_id: i64) -> Vec<FeedbackCard> {
    let Ok(paths) = d.paths(group_id) else { return Vec::new() };
    let slugs = d.repo_slugs(group_id);
    let saved = pulls::load_saved(&paths);
    let tickets = d.stories(group_id).unwrap_or_default();
    let asked = d.gh().is_some();
    // Whether a run is active, for a round that waits for it (no `Db` held).
    let mut run_active = false;
    d.with_run_state(&mut |mode, _| run_active = mode != "stopped");
    let mut order: Vec<String> = Vec::new();
    for s in &saved {
        if !order.contains(&s.slug) {
            order.push(s.slug.clone());
        }
    }
    let mut out = Vec::new();
    d.db(&mut |conn| {
        let checks = store::checks(conn, group_id).unwrap_or_default();
        let mut all = order.clone();
        for c in &checks {
            if !all.contains(&c.slug) {
                all.push(c.slug.clone());
            }
        }
        out = all
            .iter()
            .map(|slug| {
                let records: Vec<&SavedPr> = saved.iter().filter(|s| &s.slug == slug && trusted(s, &slugs)).collect();
                card(conn, group_id, slug, &records, &checks, &tickets, asked, run_active)
            })
            .collect();
    });
    out
}

/// Whether a check can read anything: `gh`, or a seeded read under one of
/// the projects' components.
fn can_check(d: &dyn FeedbackDeps) -> bool {
    d.gh().is_some()
        || d.projects().into_iter().any(|g| d.paths(g).unwrap_or_default().iter().any(|p| d.seeded(Path::new(p)).is_some()))
}

/// The background checker: `FIRST_CHECK_SECS`, then a pass and
/// `CHECK_EVERY_SECS` until `stop()`. Never runs without `gh` and with nothing
/// seeded. Holds no lock while it sleeps.
pub fn run_checker(d: &dyn FeedbackDeps, gate: &Gate, sleep: &dyn Fn(u64), stop: &dyn Fn() -> bool) {
    if !can_check(d) {
        return;
    }
    sleep(FIRST_CHECK_SECS);
    while !stop() {
        check_all(d, gate);
        sleep(CHECK_EVERY_SECS);
    }
}

// ---- the user's side: points typed in the app, Send, Start now ----

/// `start_now` with no open round, or with its ticket not `ready`.
pub const NOTHING_TO_START: &str = "There is nothing to start.";
/// A round's reason in the UI test copy, where Send starts nothing.
pub const TEST_COPY: &str = "Runs do not start in the test copy.";
/// A waiting round after the user's Stop (or a Start that Stop cancelled).
pub const STOPPED_BY_USER: &str = "You stopped the run.";
/// A waiting round at launch.
pub const CLOSED_BEFORE: &str = "Mezkaa was closed before this round started.";
/// A staged shot nobody attached is removed at launch after this long.
pub const STAGED_KEEP_MS: u64 = 24 * 60 * 60 * 1000;
/// How many ticket numbers Send tries before it gives up (as `chat_actions`).
const CREATE_TRIES: usize = 1000;

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct SendResult {
    pub round: u32,
    pub ticket: String,
    pub started: bool,
    pub line: String,
}

/// `f` with the database, its answer out; an error when `db` never ran it.
fn with_db<T>(d: &dyn FeedbackDeps, mut f: impl FnMut(&rusqlite::Connection) -> Result<T, String>) -> Result<T, String> {
    let mut out: Option<Result<T, String>> = None;
    d.db(&mut |conn| out = Some(f(conn)));
    out.unwrap_or_else(|| Err("The database could not be read.".into()))
}

/// A typed point's text: trimmed, not empty, at most `POINT_TEXT_MAX` characters.
fn point_text(text: &str) -> Result<&str, String> {
    let t = text.trim();
    if t.is_empty() {
        return Err("Write what is wrong first.".into());
    }
    if t.chars().count() > feedback::POINT_TEXT_MAX {
        return Err("A point can be at most 2,000 characters.".into());
    }
    Ok(t)
}

/// The feature's saved PR records Mezkaa may act on (`trusted`), each with the
/// component root it was found in, in the components' order.
fn feature_records(paths: &[String], slugs: &[String], slug: &str) -> Vec<(SavedPr, String)> {
    let mut out = Vec::new();
    for p in paths {
        for s in pulls::load_saved(std::slice::from_ref(p)) {
            if s.slug == slug && trusted(&s, slugs) {
                out.push((s, p.clone()));
            }
        }
    }
    out
}

/// "This PR is merged. Feedback is closed." when every PR of the feature is
/// stored merged, "This PR is closed. …" when each is merged or closed.
fn closed_line(states: &[Option<String>]) -> Option<String> {
    if states.is_empty() || !states.iter().all(|s| s.as_deref().is_some_and(closed)) {
        return None;
    }
    let word = if states.iter().all(|s| s.as_deref() == Some("merged")) { "merged" } else { "closed" };
    Some(format!("This PR is {word}. Feedback is closed."))
}

/// Refuses a point id that is not one of the project's.
fn own_point(conn: &rusqlite::Connection, group_id: i64, id: &str) -> Result<(), String> {
    match store::point_group(conn, id)? {
        Some(g) if g == group_id => Ok(()),
        _ => Err("That point is no longer there.".into()),
    }
}

/// A point typed on a PR's card (spec §6.1): `New`, ticked, from the app, no
/// component; its staged shots attached in the same step (a refused attach
/// leaves no point). The feature needs a PR record Mezkaa can check and a PR
/// not stored as merged or closed.
pub fn add_point(d: &dyn FeedbackDeps, group_id: i64, slug: &str, text: &str, shot_ids: &[String]) -> Result<(), String> {
    let text = point_text(text)?;
    let paths = d.paths(group_id)?;
    let records = feature_records(&paths, &d.repo_slugs(group_id), slug);
    if records.is_empty() {
        return Err(feedback::refusal_line(&feedback::Refused::NoRecord, slug));
    }
    let components: Vec<String> = records.iter().map(|(s, _)| s.record.component.clone()).collect();
    let p = Point {
        id: d.new_id(),
        group_id,
        slug: slug.to_string(),
        component: String::new(),
        source: Source::App,
        gh_id: None,
        parts: Vec::new(),
        author: String::new(),
        bot: false,
        text: text.to_string(),
        context: None,
        path: None,
        line: None,
        url: None,
        created_ms: d.now_ms(),
        ticked: true,
        state: PointState::New,
        round: None,
        reported: None,
    };
    with_db(d, |conn| {
        let checks = store::checks(conn, group_id)?;
        let states: Vec<Option<String>> = components
            .iter()
            .map(|c| checks.iter().find(|r| r.slug == slug && &r.component == c).and_then(|r| r.state.clone()))
            .collect();
        if let Some(line) = closed_line(&states) {
            return Err(line);
        }
        store::add_point(conn, &p)?;
        if let Err(e) = store::attach_shots(conn, &p.id, shot_ids) {
            let _ = store::delete_point(conn, &p.id);
            return Err(e);
        }
        Ok(())
    })
}

/// A new typed point's text, by the same rules as when it was added.
pub fn edit_point(d: &dyn FeedbackDeps, group_id: i64, id: &str, text: &str) -> Result<(), String> {
    let text = point_text(text)?;
    with_db(d, |conn| {
        own_point(conn, group_id, id)?;
        if store::set_text(conn, id, text)? { Ok(()) } else { Err("Only a new point added here can be edited.".into()) }
    })
}

/// A new typed point and its screenshots (rows, then files, outside the lock).
pub fn delete_point(d: &dyn FeedbackDeps, group_id: i64, id: &str) -> Result<(), String> {
    let shots = with_db(d, |conn| {
        own_point(conn, group_id, id)?;
        store::delete_point(conn, id)
    })?;
    let dir = d.shots_dir();
    for s in shots {
        // Only a file in Mezkaa's own folder.
        if dir.is_absolute() && Path::new(&s.file).starts_with(&dir) {
            let _ = std::fs::remove_file(&s.file);
        }
    }
    Ok(())
}

/// The user's tick on a new point.
pub fn tick(d: &dyn FeedbackDeps, group_id: i64, id: &str, ticked: bool) -> Result<(), String> {
    with_db(d, |conn| {
        own_point(conn, group_id, id)?;
        if store::set_tick(conn, id, ticked)? { Ok(()) } else { Err("Only a new point can be ticked.".into()) }
    })
}

/// A GitHub point ignored by hand, or brought back.
pub fn ignore(d: &dyn FeedbackDeps, group_id: i64, id: &str, ignored: bool) -> Result<(), String> {
    with_db(d, |conn| {
        own_point(conn, group_id, id)?;
        if store::set_ignored(conn, id, ignored)? {
            Ok(())
        } else if ignored {
            Err("Only a new point from GitHub can be ignored.".into())
        } else {
            Err("That point is not ignored.".into())
        }
    })
}

/// The app's screenshot folder, refused when it is not known (never a
/// relative folder, which would land in the working directory).
fn shots_folder(d: &dyn FeedbackDeps) -> Result<PathBuf, String> {
    let dir = d.shots_dir();
    if dir.is_absolute() {
        Ok(dir)
    } else {
        Err("Mezkaa's data folder is not known, so the screenshot was not stored.".into())
    }
}

/// A picture from a file the user picked, copied into Mezkaa's folder, unattached.
pub fn stage_shot_path(d: &dyn FeedbackDeps, group_id: i64, from: &Path) -> Result<ShotView, String> {
    d.paths(group_id)?;
    let (dir, id, now) = (shots_folder(d)?, d.new_id(), d.now_ms());
    let s = with_db(d, |conn| store::stage_path(conn, &dir, group_id, from, &id, now))?;
    Ok(ShotView { id: s.id, name: s.name })
}

/// A pasted picture, refused over `SHOT_MAX_BYTES` before anything is written.
pub fn stage_shot_bytes(d: &dyn FeedbackDeps, group_id: i64, data: &[u8]) -> Result<ShotView, String> {
    if data.len() as u64 > feedback::SHOT_MAX_BYTES {
        return Err(store::TOO_BIG.into());
    }
    d.paths(group_id)?;
    let (dir, id, now) = (shots_folder(d)?, d.new_id(), d.now_ms());
    let s = with_db(d, |conn| store::stage_bytes(conn, &dir, group_id, data, &id, now))?;
    Ok(ShotView { id: s.id, name: s.name })
}

/// What Send reads before the lock.
struct SendReads {
    /// The trusted records' components and roots.
    records: Vec<(String, String)>,
    /// The trusted records themselves, for a round's state (`in_pr_rounds`).
    saved: Vec<SavedPr>,
    /// Each record's component and its PR's state now (`None`: unknown).
    states: Vec<(String, Option<String>)>,
    missing_branch: Option<String>,
    name: Option<String>,
    tickets: Vec<TicketNow>,
    paths: Vec<String>,
}

/// A trusted PR's state now: through `gh pr view`, its repo named from the
/// link itself; without `gh` (the UI test copy) the stored state, or `open`.
/// A failed or unreadable answer is `None`.
fn state_now(gh: Option<&dyn Gh>, url: &str, stored: Option<String>) -> Option<String> {
    let Some(gh) = gh else { return Some(stored.unwrap_or_else(|| "open".into())) };
    let (owner, name, _) = delivery::pr_parts(url)?;
    let out = gh.run(&pulls::state_argv(url, &format!("{owner}/{name}"))).ok()?;
    pulls::parse_state(&out).ok().map(String::from)
}

/// Send's reads before the lock: the records, the tickets and the feature's
/// name, the branch of each record's component, and each PR's state now (no lock held).
fn read_before(d: &dyn FeedbackDeps, group_id: i64, slug: &str) -> Result<SendReads, String> {
    let paths = d.paths(group_id)?;
    let found = feature_records(&paths, &d.repo_slugs(group_id), slug);
    let tickets = d.stories(group_id)?;
    let named: Vec<(String, String)> = tickets.iter().filter_map(|t| Some((t.id.clone(), t.feature.clone()?))).collect();
    let name = feedback::feature_name(&named, slug);
    let missing_branch = found
        .iter()
        .find(|(_, root)| !d.feature_branch_exists(Path::new(root), slug))
        .map(|(s, _)| s.record.component.clone());
    let stored = with_db(d, |conn| store::checks(conn, group_id))?;
    let gh = d.gh();
    let states = found
        .iter()
        .map(|(s, _)| {
            let c = &s.record.component;
            let kept = stored.iter().find(|r| r.slug == slug && &r.component == c).and_then(|r| r.state.clone());
            (c.clone(), state_now(gh, &s.record.url, kept))
        })
        .collect();
    let records = found.iter().map(|(s, root)| (s.record.component.clone(), root.clone())).collect();
    let saved = found.into_iter().map(|(s, _)| s).collect();
    Ok(SendReads { records, saved, states, missing_branch, name, tickets, paths })
}

/// The name a ticket gives component `c` (a record's component): the name
/// the project's tickets declare for its root, the feature's own tickets first;
/// `c` itself when none does. A ticket that declares no component is read with
/// its folder's path in the name's place (`parse_component_stories`): that path
/// is no name, and a path of this machine is never written into a ticket.
fn ticket_component(c: &str, b: &SendReads, slug: &str) -> String {
    let Some(root) = b.records.iter().find(|(rc, _)| rc == c).map(|(_, r)| r) else { return c.to_string() };
    let of_feature = |t: &&TicketNow| t.feature.as_deref().is_some_and(|f| crate::features::feature_slug(f.trim()) == slug);
    let mut ordered: Vec<&TicketNow> = b.tickets.iter().filter(of_feature).collect();
    ordered.extend(b.tickets.iter().filter(|t| !of_feature(t)));
    ordered
        .iter()
        .flat_map(|t| t.components.iter())
        .find(|name| !name.trim().is_empty() && name != &root && crate::orchestrator::resolve_component_root(name, &b.paths) == *root)
        .cloned()
        .unwrap_or_else(|| c.to_string())
}

/// Creates `<dir>/<id>.md` holding `text`, whole or not at all: written to the
/// hidden `.<id>.md.part` (a stale one from a crash removed first), synced,
/// then linked to its name, which fails when the name is taken (nothing is
/// overwritten); the part file is removed either way. A crash leaves at most
/// a part file, which no reader takes for a ticket (not `.md`).
pub(crate) fn create_ticket(dir: &Path, id: &str, text: &str) -> std::io::Result<PathBuf> {
    use std::io::Write as _;
    let part = dir.join(format!(".{id}.md.part"));
    let path = dir.join(format!("{id}.md"));
    let _ = std::fs::remove_file(&part);
    let made = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&part)
        .and_then(|mut f| f.write_all(text.as_bytes()).and_then(|_| f.sync_all()))
        .and_then(|_| std::fs::hard_link(&part, &path));
    let _ = std::fs::remove_file(&part);
    made.map(|_| path)
}

/// Whether a round's ticket file is gone for certain, the one rule of every
/// drop for a missing file (at launch, at Send, `settle`'s locked second
/// look): the file is not there AND its stories folder is there and can be
/// listed. A folder that cannot be read (an unmounted volume, no permission)
/// or a file whose presence cannot be told says nothing, and nothing is dropped.
fn ticket_file_gone(file: &Path) -> bool {
    matches!(file.try_exists(), Ok(false)) && file.parent().is_some_and(|dir| std::fs::read_dir(dir).is_ok())
}

/// Every round in `rows` that has not ended and whose ticket file is gone
/// (`ticket_file_gone`; a crash between the round's row and its file) is
/// dropped, in one transaction each: `ended = dropped`, its points `New`
/// again, unticked. Its number stays taken by its row.
fn drop_rounds_without_file(conn: &rusqlite::Connection, rows: &[store::RoundRow]) -> Result<(), String> {
    for r in rows.iter().filter(|r| r.ended.is_none() && ticket_file_gone(Path::new(&r.ticket_file))) {
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        let dropped = store::RoundRow { waiting: false, ended: Some("dropped".into()), ..r.clone() };
        store::update_round(&tx, &dropped)?;
        store::reopen_points(&tx, r.group_id, &r.slug, r.n)?;
        tx.commit().map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// The acceptance step, under the run state's lock (`mode` is its mode),
/// `Db` taken inside it only. In order:
/// 1. a round of the feature whose ticket file never appeared is dropped
///    (`drop_rounds_without_file`), then the points and the unfinished round
///    are read again (an open round in the PR, its summary still owed, is
///    finished: `in_pr_rounds`) and `feedback::accept` decides;
/// 2. the round's number: one past every stored round of the feature and
///    every `feedback_round` its ticket files carry, so no number is reused;
/// 3. the round's shots named in one run across its points, in ticket order
///    (`shot-1`, `shot-2`, ...; each keeps its extension);
/// 4. the ticket's id (`next_ticket_id`, past any taken file name);
/// 5. the round stored and committed (`store_round`, told the rounds in the
///    PR, which its own guard lets pass), not waiting;
/// 6. only then the ticket file created (`create_ticket`). A file that cannot
///    be created takes the round back (`take_back_round`: no row, its points
///    `New` as they were); a taken name takes the round back and tries the
///    next number;
/// 7. when a run is active, the round set waiting, now that its file exists
///    (still under the lock, so that run's end, which needs the lock to stop
///    the run, finds it waiting). If that cannot be stored, the file is
///    removed and the round taken back.
///
/// So a crash at any instant leaves no `ready` feedback ticket without its
/// round, and never two tickets for one round number; and no reader outside
/// the lock (`after_run` on another thread, the cards) ever sees a waiting
/// round without its file, which `after_run` would stop as not `ready`.
/// No `gh`, no emit, no Start.
///
/// Only the points the card showed take part (`shown`, ids only): the
/// feature's `New` points among them. A point gathered after the card drew is
/// neither sent nor ignored; an id that is not one of the feature's `New`
/// points does nothing. `accept` sees only these, so "nothing ticked" and
/// "too many" count what would be sent.
fn accept_locked(
    d: &dyn FeedbackDeps,
    group_id: i64,
    slug: &str,
    shown: &[String],
    b: &SendReads,
    mode: &str,
) -> Result<(store::RoundRow, bool), String> {
    let saved: Vec<&SavedPr> = b.saved.iter().collect();
    let (points, open_round, in_pr, highest) = with_db(d, |conn| {
        drop_rounds_without_file(conn, &store::rounds(conn, group_id, slug)?)?;
        let rounds = store::rounds(conn, group_id, slug)?;
        // A round in the PR whose summary is still owed is finished: it holds
        // no later round back (spec §9.1); its row stays open for the post.
        let in_pr = in_pr_rounds(&rounds, &b.tickets, &saved, &store::checks(conn, group_id)?);
        let open = unfinished_round(&rounds, &in_pr);
        let points: Vec<Point> = store::points(conn, group_id, slug)?
            .into_iter()
            .filter(|p| p.state == PointState::New && shown.contains(&p.id))
            .collect();
        Ok((points, open, in_pr, rounds.iter().map(|r| r.n).max().unwrap_or(0)))
    })?;
    let facts = feedback::SendFacts {
        points: &points,
        open_round,
        prs: &b.states,
        has_record: !b.records.is_empty(),
        missing_branch: b.missing_branch.clone(),
        name: b.name.clone(),
    };
    let acc = feedback::accept(&facts).map_err(|r| feedback::refusal_line(&r, slug))?;
    let name = b.name.clone().unwrap_or_default();
    let carried = b
        .tickets
        .iter()
        .filter(|t| t.feature.as_deref().is_some_and(|f| crate::features::feature_slug(f.trim()) == slug))
        .filter_map(|t| t.feedback_round)
        .max()
        .unwrap_or(0);
    let n = highest.max(carried) + 1;
    let sent: Vec<String> = acc.sent.iter().map(|p| p.id.clone()).collect();
    let named = with_db(d, |conn| {
        let shots = store::shots_of(conn, &sent)?;
        let named: Vec<(store::Shot, String)> = shots
            .into_iter()
            .enumerate()
            .map(|(i, s)| {
                let name = format!("shot-{}.{}", i + 1, store::ext_of(&s.file));
                (s, name)
            })
            .collect();
        let renames: Vec<(String, String)> = named.iter().map(|(s, name)| (s.id.clone(), name.clone())).collect();
        store::name_shots(conn, &renames)?;
        Ok(named)
    })?;
    let names: Vec<(String, Vec<String>)> = sent
        .iter()
        .map(|id| (id.clone(), named.iter().filter(|(s, _)| s.point_id.as_deref() == Some(id)).map(|(_, n)| n.clone()).collect()))
        .collect();
    let body = feedback::ticket_body(n, &name, &acc.sent, &names);
    let components: Vec<String> = acc.components.iter().map(|c| ticket_component(c, b, slug)).collect();
    let root = acc
        .components
        .first()
        .and_then(|c| b.records.iter().find(|(rc, _)| rc == c))
        .map(|(_, r)| r.clone())
        .ok_or_else(|| feedback::refusal_line(&feedback::Refused::NoRecord, slug))?;
    let dir = crate::chat_actions::stories_dir_inside(Path::new(&root))?;
    let mut ticket = d.next_ticket_id(group_id)?;
    for _ in 0..CREATE_TRIES {
        let file = dir.join(format!("{ticket}.md"));
        if std::fs::symlink_metadata(&file).is_ok() {
            ticket = d.next_ticket_id(group_id)?;
            continue;
        }
        let text = feedback::ticket_text(&ticket, n, &name, &components, &body)?;
        let row = store::RoundRow {
            group_id,
            slug: slug.to_string(),
            n,
            ticket,
            ticket_file: file.to_string_lossy().into_owned(),
            sent_ms: d.now_ms(),
            waiting: false,
            not_started: None,
            ended: None,
            summaries: Vec::new(),
        };
        with_db(d, |conn| store::store_round(conn, &row, &sent, &acc.ignored, &in_pr))?;
        let made = create_ticket(&dir, &row.ticket, &text);
        let Err(err) = made else {
            if mode == "stopped" {
                return Ok((row, true));
            }
            let waits = with_db(d, |conn| store::set_round_start(conn, group_id, slug, n, true, None));
            if let Err(e) = waits {
                // A ready ticket nothing would start: undone, file first.
                let _ = std::fs::remove_file(&file);
                if let Err(t) = with_db(d, |conn| store::take_back_round(conn, &row, &sent, &acc.ignored)) {
                    eprintln!("[mezkaa] feedback: round {n} of {slug} could not be taken back: {t}");
                }
                return Err(format!("The round could not be stored: {e}"));
            }
            return Ok((store::RoundRow { waiting: true, ..row }, false));
        };
        if let Err(e) = with_db(d, |conn| store::take_back_round(conn, &row, &sent, &acc.ignored)) {
            // The row stays without its file: the next Send or launch drops it.
            eprintln!("[mezkaa] feedback: round {n} of {slug} could not be taken back: {e}");
            return Err(format!("Cannot write the ticket: {err}"));
        }
        if err.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(format!("Cannot write the ticket: {err}"));
        }
        ticket = d.next_ticket_id(group_id)?;
    }
    Err("No free ticket number was found.".into())
}

/// What became of a round's Start.
#[derive(Clone, Debug, PartialEq)]
enum Outcome {
    Started,
    Waiting,
    NotStarted(String),
}

fn result_of(row: &store::RoundRow, o: &Outcome) -> SendResult {
    let (n, t) = (row.n, row.ticket.as_str());
    let line = match o {
        Outcome::Started => format!("Round {n} started as {t}."),
        Outcome::Waiting => format!("Round {n} is {t}. It starts when the current run ends."),
        Outcome::NotStarted(why) => format!("Round {n} is {t}, but its run did not start: {why}"),
    };
    SendResult { round: n, ticket: t.to_string(), started: *o == Outcome::Started, line }
}

fn set_start(d: &dyn FeedbackDeps, row: &store::RoundRow, waiting: bool, why: Option<&str>) {
    if let Err(e) = with_db(d, |conn| store::set_round_start(conn, row.group_id, &row.slug, row.n, waiting, why)) {
        eprintln!("[mezkaa] feedback: round {} of {} could not be updated: {e}", row.n, row.slug);
    }
}

/// Play's Start for the round's ticket alone, no lock held, and what it
/// became, stored: started (no reason); a Start the user's Stop cancelled
/// (`STOPPED_BY_USER`); refused while a run is active (that run took the
/// turn: waiting, decided under the run state's lock so that run's end finds
/// it); any other refusal, its first line. The test copy starts nothing.
fn start_round(d: &dyn FeedbackDeps, row: &store::RoundRow) -> Outcome {
    if !d.runs_start() {
        set_start(d, row, false, Some(TEST_COPY));
        return Outcome::NotStarted(TEST_COPY.into());
    }
    let Err(e) = d.start(row.group_id, vec![row.ticket.clone()]) else {
        set_start(d, row, false, None);
        return Outcome::Started;
    };
    if d.take_stop_mark() {
        set_start(d, row, false, Some(STOPPED_BY_USER));
        return Outcome::NotStarted(STOPPED_BY_USER.into());
    }
    let why = e.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("The run did not start.").to_string();
    let mut out = Outcome::NotStarted(why.clone());
    d.with_run_state(&mut |mode, _| {
        if mode == "stopped" {
            set_start(d, row, false, Some(&why));
        } else {
            set_start(d, row, true, None);
            out = Outcome::Waiting;
        }
    });
    out
}

/// "Send feedback" (spec §8.1): the gate waited for and held while Send reads
/// and accepts (no check runs in between); the reads before the lock; the
/// acceptance step under the run state's lock (`accept_locked`); then, both
/// dropped, the Start when no run was active, or the round waits. `shown` is
/// the ids of the `New` points the card listed at the press (no text): only
/// those can be sent or ignored.
pub fn send(d: &dyn FeedbackDeps, gate: &Gate, group_id: i64, slug: &str, shown: &[String]) -> Result<SendResult, String> {
    keys_pending(d, group_id)?;
    let held = gate.wait();
    let before = read_before(d, group_id, slug)?;
    let mut accepted: Result<(store::RoundRow, bool), String> = Err("The run state could not be read.".into());
    d.with_run_state(&mut |mode, _| accepted = accept_locked(d, group_id, slug, shown, &before, mode));
    drop(held);
    let (row, stopped) = accepted?;
    let outcome = if stopped { start_round(d, &row) } else { Outcome::Waiting };
    // Every lock dropped: the round's one `feedback_sent` line (a Start
    // writes none, so a round started again after a park adds no second).
    if let Some(root) = before.paths.first() {
        record_sent(d, &row, Path::new(root), before.name.as_deref().unwrap_or(slug));
    }
    d.changed(group_id);
    // A refused Start: no run end follows, so a round waiting on it is woken
    // here (on the pump's thread, no lock held). Not in the test copy, which
    // asked for no Start.
    if let Outcome::NotStarted(why) = &outcome {
        if why != TEST_COPY {
            d.after_refused_start(why == STOPPED_BY_USER);
        }
    }
    Ok(result_of(&row, &outcome))
}

/// The central guard of a pending key rename (project keys spec §4.4), asked first by Send and
/// Start now: the project's first component's `rekey::pending`. Takes `Db` through `paths`.
fn keys_pending(d: &dyn FeedbackDeps, group_id: i64) -> Result<(), String> {
    let first = d.paths(group_id).ok().and_then(|p| p.into_iter().next());
    match first.and_then(|f| crate::rekey::pending(Path::new(&f))) {
        Some(why) => Err(why),
        None => Ok(()),
    }
}

fn is_ready(tickets: &[TicketNow], id: &str) -> bool {
    tickets
        .iter()
        .find(|t| t.id == id)
        .is_some_and(|t| t.status.as_deref().map(|s| s.trim().to_lowercase()).as_deref() == Some("ready"))
}

/// "Start now" on a round that did not start: the feature's open round with
/// its ticket `ready`. No run active: its Start; a run active: it waits for
/// that run (stored under the run state's lock).
pub fn start_now(d: &dyn FeedbackDeps, group_id: i64, slug: &str) -> Result<SendResult, String> {
    keys_pending(d, group_id)?;
    let open = with_db(d, |conn| Ok(store::rounds(conn, group_id, slug)?.into_iter().filter(|r| r.ended.is_none()).max_by_key(|r| r.n)))?;
    let row = open.ok_or(NOTHING_TO_START)?;
    if !is_ready(&d.stories(group_id)?, &row.ticket) {
        return Err(NOTHING_TO_START.into());
    }
    let mut active = false;
    d.with_run_state(&mut |mode, _| {
        active = mode != "stopped";
        if active {
            set_start(d, &row, true, None);
        }
    });
    let outcome = if active { Outcome::Waiting } else { start_round(d, &row) };
    d.changed(group_id);
    // As Send's: a refused Start wakes a round waiting on it.
    if let Outcome::NotStarted(why) = &outcome {
        if why != TEST_COPY {
            d.after_refused_start(why == STOPPED_BY_USER);
        }
    }
    Ok(result_of(&row, &outcome))
}

/// Every round in `rows` stops waiting, with `why`.
fn give_up(d: &dyn FeedbackDeps, rows: &[store::RoundRow], why: &str, touched: &mut Vec<i64>) {
    for r in rows {
        set_start(d, r, false, Some(why));
        touched.push(r.group_id);
    }
}

/// After a run's end, or after a refused Start (no run end follows one), on
/// the thread spawned for the answers' pump, after the pump (never on the
/// run's own thread or the caller's; `spawn_pump` and the end guard in
/// `lib.rs`). Its own Start (`AppFeedback::start`) never calls it again.
/// Every project with an unfinished round is told to redraw (`changed`).
/// After the user's Stop every waiting round gets `STOPPED_BY_USER`, so does a
/// started round whose ticket is `ready` again with no reason on record, and
/// nothing starts. Otherwise
/// the waiting rounds, oldest first: one whose ticket is no longer `ready`
/// stops waiting; while a run is active (the pump's Start took the turn) the
/// rest wait for it; else its Start: started or waiting for another run ends
/// the pass (one round per run), a refusal is its reason and the next is
/// tried, a Start the user's Stop cancelled is that Stop for the rest.
pub fn after_run(d: &dyn FeedbackDeps, by_user: bool) {
    // Read without the run state's lock, and safe: Send marks a round waiting
    // only after its ticket file exists, under that lock (`accept_locked`),
    // so a waiting round read here always has its file, and one that becomes
    // waiting after this read waits for the next run's end.
    let open = match with_db(d, store::open_rounds) {
        Ok(rows) => rows,
        Err(e) => {
            eprintln!("[mezkaa] feedback: the unfinished rounds could not be read: {e}");
            return;
        }
    };
    // A run's end can change what any unfinished round's card shows (working,
    // then parked, in the PR or not started), so each of their projects is told.
    let mut touched: Vec<i64> = open.iter().map(|r| r.group_id).collect();
    let (waiting, started): (Vec<store::RoundRow>, Vec<store::RoundRow>) = open.into_iter().partition(|r| r.waiting);
    if by_user {
        give_up(d, &waiting, STOPPED_BY_USER, &mut touched);
        // A round that had started, whose ticket is `ready` again with no
        // reason on record: the Stop put it back, and its card says so.
        let mut tickets: std::collections::HashMap<i64, Option<Vec<TicketNow>>> = Default::default();
        for row in started.iter().filter(|r| r.not_started.is_none()) {
            let Some(now) = tickets.entry(row.group_id).or_insert_with(|| d.stories(row.group_id).ok()) else { continue };
            if is_ready(now, &row.ticket) {
                set_start(d, row, false, Some(STOPPED_BY_USER));
            }
        }
    } else {
        let mut tickets: std::collections::HashMap<i64, Option<Vec<TicketNow>>> = Default::default();
        for (i, row) in waiting.iter().enumerate() {
            // Unreadable tickets: the round keeps waiting.
            let Some(now) = tickets.entry(row.group_id).or_insert_with(|| d.stories(row.group_id).ok()) else { continue };
            if !is_ready(now, &row.ticket) {
                set_start(d, row, false, row.not_started.as_deref());
                touched.push(row.group_id);
                continue;
            }
            let mut active = false;
            d.with_run_state(&mut |mode, _| active = mode != "stopped");
            if active {
                break;
            }
            touched.push(row.group_id);
            match start_round(d, row) {
                Outcome::Started | Outcome::Waiting => break,
                Outcome::NotStarted(why) if why == STOPPED_BY_USER => {
                    give_up(d, &waiting[i + 1..], STOPPED_BY_USER, &mut touched);
                    break;
                }
                Outcome::NotStarted(_) => {}
            }
        }
    }
    touched.sort_unstable();
    touched.dedup();
    for g in touched {
        d.changed(g);
    }
}

/// At launch, before anything can start a run: a round whose ticket file
/// never appeared (a crash between its row and its file) is dropped and its
/// points come back (`drop_rounds_without_file`); every waiting round becomes
/// "not started" (`CLOSED_BEFORE`; a round does not start by itself after a
/// quit, spec §13 call 4), and staged shots nobody attached for a day are removed.
pub fn at_launch(d: &dyn FeedbackDeps) {
    let cutoff = d.now_ms().saturating_sub(STAGED_KEEP_MS);
    d.db(&mut |conn| {
        if let Err(e) = store::open_rounds(conn).and_then(|rows| drop_rounds_without_file(conn, &rows)) {
            eprintln!("[mezkaa] feedback: rounds without a ticket could not be dropped: {e}");
        }
        match store::open_rounds(conn) {
            Ok(rows) => {
                for r in rows.iter().filter(|r| r.waiting) {
                    if let Err(e) = store::set_round_start(conn, r.group_id, &r.slug, r.n, false, Some(CLOSED_BEFORE)) {
                        eprintln!("[mezkaa] feedback: round {} of {} could not be updated: {e}", r.n, r.slug);
                    }
                }
            }
            Err(e) => eprintln!("[mezkaa] feedback: the waiting rounds could not be read: {e}"),
        }
        if let Err(e) = store::prune_staged(conn, cutoff) {
            eprintln!("[mezkaa] feedback: staged screenshots could not be pruned: {e}");
        }
    });
}

// ---- a round's end (spec §9) ----

/// Works out every open round of the project from the facts
/// (`round_state`) and stores what has ended. Called at the end of every
/// check, behind the gate (no other check and no Send runs meanwhile), with
/// that check's reads; no lock is held across a `gh` call or an event.
///
/// - **Dropped** (its ticket's file gone, or the ticket in the Backlog):
///   stored only under the run state's lock after a second look at the
///   ticket's file there (Send creates the file inside that lock, a moment
///   after the round's row), with `reopen_points`; a `feedback_dropped`
///   event on the newest session.
/// - **Not delivered** (the feature's PRs merged or closed after the ticket
///   reached review): stored; nothing is posted; the points stay `Sent`.
/// - **In the PR**: one summary comment per PR whose record lists the ticket
///   (`post_summaries`). The round ends `in_pr` when each such PR has its
///   summary remembered, or is merged or closed (nothing is posted on it).
///
/// Without a read of a PR (GitHub not reached, the UI test copy) nothing is
/// posted on it. Tickets that cannot be read decide nothing. A summary whose
/// link `gh` did not print is remembered with an empty link, which a later
/// read fills from the comment's mark (`fill_links`).
pub fn settle(d: &dyn FeedbackDeps, group_id: i64, reads: &[(String /* slug */, String /* component */, PrRead)]) {
    let mut changed = fill_links(d, group_id, reads);
    let open: Vec<store::RoundRow> = match with_db(d, store::open_rounds) {
        Ok(rows) => rows.into_iter().filter(|r| r.group_id == group_id).collect(),
        Err(e) => {
            eprintln!("[mezkaa] feedback: the open rounds could not be read: {e}");
            return;
        }
    };
    if !open.is_empty() {
        changed |= settle_open(d, group_id, reads, &open);
    }
    if changed {
        d.changed(group_id);
    }
}

/// `settle` for the project's open rounds; whether anything was stored.
fn settle_open(d: &dyn FeedbackDeps, group_id: i64, reads: &[CheckRead], open: &[store::RoundRow]) -> bool {
    let Ok(paths) = d.paths(group_id) else { return false };
    let Some(first) = paths.first().map(PathBuf::from) else { return false };
    let tickets = match d.stories(group_id) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("[mezkaa] feedback: the tickets could not be read, no round is settled: {e}");
            return false;
        }
    };
    let slugs = d.repo_slugs(group_id);
    let saved: Vec<SavedPr> = pulls::load_saved(&paths).into_iter().filter(|s| trusted(s, &slugs)).collect();
    let checks = match with_db(d, |conn| store::checks(conn, group_id)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[mezkaa] feedback: the checks could not be read, no round is settled: {e}");
            return false;
        }
    };
    let named: Vec<(String, String)> = tickets.iter().filter_map(|t| Some((t.id.clone(), t.feature.clone()?))).collect();
    let mut changed = false;
    for row in open {
        let records: Vec<&SavedPr> = saved.iter().filter(|s| s.slug == row.slug).collect();
        let feature = feedback::feature_name(&named, &row.slug).unwrap_or_else(|| row.slug.clone());
        // Only the ends matter here, and none of them depends on a run being active.
        match round_state(row, &tickets, &records, &checks, false) {
            feedback::RoundNow::Dropped => changed |= drop_round(d, row, &first, &feature),
            feedback::RoundNow::NotDelivered(_) => changed |= end_round(d, row, "not_delivered"),
            feedback::RoundNow::InPr => changed |= post_summaries(d, row, &carrying(&records, row), reads, &first, &feature),
            _ => {}
        }
    }
    changed
}

/// The round as stored now, if it has not ended.
fn still_open(conn: &rusqlite::Connection, row: &store::RoundRow) -> Result<Option<store::RoundRow>, String> {
    Ok(store::rounds(conn, row.group_id, &row.slug)?.into_iter().find(|r| r.n == row.n && r.ended.is_none()))
}

/// Ends an open round as `how`; whether it was stored.
fn end_round(d: &dyn FeedbackDeps, row: &store::RoundRow, how: &str) -> bool {
    let stored = with_db(d, |conn| {
        let Some(now) = still_open(conn, row)? else { return Ok(false) };
        store::update_round(conn, &store::RoundRow { waiting: false, ended: Some(how.into()), ..now })?;
        Ok(true)
    });
    stored.unwrap_or_else(|e| {
        eprintln!("[mezkaa] feedback: round {} of {} could not be ended: {e}", row.n, row.slug);
        false
    })
}

/// A dropped round, decided again under the run state's lock: its ticket's
/// file looked at there (gone, or its status Backlog); only then, `Db` taken
/// inside (`OrchState`, then `Db`), `ended = dropped` and its points `New`
/// again, unticked, in one transaction. A file that is there but cannot be
/// read is not a drop, nor a missing file whose stories folder cannot be
/// listed (`ticket_file_gone`). The `feedback_dropped` event after, no lock held.
fn drop_round(d: &dyn FeedbackDeps, row: &store::RoundRow, root: &Path, feature: &str) -> bool {
    let mut dropped = false;
    d.with_run_state(&mut |_, _| {
        let file = Path::new(&row.ticket_file);
        let gone = if file.exists() {
            crate::stories::parse_story_file(file).is_ok_and(|s| {
                crate::board::state_of_status(s.frontmatter.status.as_deref()) == Some(crate::board::State::Backlog)
            })
        } else {
            ticket_file_gone(file)
        };
        if !gone {
            return;
        }
        let stored = with_db(d, |conn| {
            let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
            let Some(now) = still_open(&tx, row)? else { return Ok(false) };
            store::update_round(&tx, &store::RoundRow { waiting: false, ended: Some("dropped".into()), ..now })?;
            store::reopen_points(&tx, row.group_id, &row.slug, row.n)?;
            tx.commit().map_err(|e| e.to_string())?;
            Ok(true)
        });
        dropped = stored.unwrap_or_else(|e| {
            eprintln!("[mezkaa] feedback: round {} of {} could not be dropped: {e}", row.n, row.slug);
            false
        });
    });
    if dropped {
        let detail = serde_json::json!({ "feature": feature, "round": row.n, "ticket": row.ticket });
        timeline::append_latest(root, &TimelineEvent::now("feedback_dropped", Some(row.ticket.clone()), None, detail));
    }
    dropped
}

/// The summary comments of a round in the PR (spec §9.2), one per PR in
/// `prs` (the records that list its ticket) without a remembered summary:
/// with this check's read of that PR, a comment already there with the
/// round's mark from Mezkaa's account is remembered; otherwise, on an open or
/// draft PR, the summary is posted (`feedback_gh::post`, through the bounded,
/// non-retrying `gh`, its repo named from the link) and remembered, even when
/// `gh` printed no link (an empty link; the mark finds it later). A failed
/// post stores nothing and is tried at the next check. Its left-out points are
/// the PR's GitHub points ignored, not yet reported, and there when the round
/// was sent (`created_ms` up to its `sent_ms`); remembering a summary marks
/// them reported. When every PR has its summary, or is
/// merged or closed, the round ends `in_pr` (a `feedback_posted` event when a
/// summary was posted). Whether anything was stored.
fn post_summaries(d: &dyn FeedbackDeps, row: &store::RoundRow, prs: &[&SavedPr], reads: &[CheckRead], root: &Path, feature: &str) -> bool {
    let mut summaries = row.summaries.clone();
    let mut owed = false;
    let mut changed = false;
    for s in prs {
        let c = &s.record.component;
        if summaries.iter().any(|(sc, _)| sc == c) {
            continue;
        }
        let Some(read) = reads.iter().find(|(sl, rc, _)| sl == &row.slug && rc == c).map(|(_, _, r)| r) else {
            owed = true;
            continue;
        };
        let pts = match with_db(d, |conn| store::points(conn, row.group_id, &row.slug)) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("[mezkaa] feedback: the points of {} could not be read: {e}", row.slug);
                owed = true;
                continue;
            }
        };
        let mut fixed: Vec<Point> = pts
            .iter()
            .filter(|p| p.state == PointState::Sent && p.round == Some(row.n) && (p.source == Source::App || &p.component == c))
            .cloned()
            .collect();
        fixed.sort_by_key(|p| p.created_ms);
        // Left out by this round: ignored, not yet reported, and there when
        // this round was sent (a later round's Send may have ignored newer
        // ones while this summary was owed; they are that round's).
        let mut left_out: Vec<Point> = pts
            .iter()
            .filter(|p| p.state == PointState::Ignored && p.source != Source::App && &p.component == c && p.reported.is_none())
            .filter(|p| p.created_ms <= row.sent_ms)
            .cloned()
            .collect();
        left_out.sort_by_key(|p| p.created_ms);
        let link = match feedback::already_posted(read, row.n) {
            Some(link) => link,
            None if read.state == "open" || read.state == "draft" => {
                let (Some(gh), Some((owner, name, _))) = (d.gh(), delivery::pr_parts(&s.record.url)) else {
                    owed = true;
                    continue;
                };
                let body = feedback::summary_text(row.n, &row.ticket, &fixed, &left_out);
                match feedback_gh::post(gh, &s.record.url, &format!("{owner}/{name}"), &body) {
                    Ok(link) => link.unwrap_or_default(),
                    Err(e) => {
                        eprintln!("[mezkaa] feedback: round {}'s summary was not posted on {c}: {}", row.n, error_line(&e));
                        owed = true;
                        continue;
                    }
                }
            }
            // Merged or closed: nothing is posted there, and nothing is owed.
            None => continue,
        };
        let ids: Vec<String> = left_out.iter().map(|p| p.id.clone()).collect();
        let entry = (c.clone(), link);
        let stored = with_db(d, |conn| {
            // The post happened: its left-out points are reported first, so a
            // failure after them never names them twice.
            store::mark_reported(conn, &ids, row.n)?;
            let Some(mut now) = store::rounds(conn, row.group_id, &row.slug)?.into_iter().find(|r| r.n == row.n) else {
                return Ok(());
            };
            if !now.summaries.iter().any(|(sc, _)| sc == &entry.0) {
                now.summaries.push(entry.clone());
            }
            store::update_round(conn, &now)
        });
        match stored {
            Ok(()) => {
                summaries.push(entry);
                changed = true;
            }
            Err(e) => {
                eprintln!("[mezkaa] feedback: round {}'s summary on {c} could not be stored: {e}", row.n);
                owed = true;
            }
        }
    }
    if owed {
        return changed;
    }
    if end_round(d, row, "in_pr") {
        changed = true;
        if !summaries.is_empty() {
            let detail = serde_json::json!({ "feature": feature, "round": row.n, "ticket": row.ticket, "prs": summaries.len() });
            timeline::append_latest(root, &TimelineEvent::now("feedback_posted", Some(row.ticket.clone()), None, detail));
        }
    }
    changed
}

/// A remembered summary whose link `gh` did not print gets the link of the
/// comment that carries its round's mark, from this check's read of that PR.
/// Whether a link was stored.
fn fill_links(d: &dyn FeedbackDeps, group_id: i64, reads: &[CheckRead]) -> bool {
    let mut changed = false;
    for (slug, component, read) in reads {
        let rows = with_db(d, |conn| store::rounds(conn, group_id, slug)).unwrap_or_default();
        for row in rows {
            if !row.summaries.iter().any(|(c, link)| c == component && link.is_empty()) {
                continue;
            }
            let Some(link) = feedback::already_posted(read, row.n) else { continue };
            let filled = with_db(d, |conn| {
                let Some(mut now) = store::rounds(conn, group_id, slug)?.into_iter().find(|r| r.n == row.n) else { return Ok(()) };
                for (c, l) in now.summaries.iter_mut() {
                    if c == component && l.is_empty() {
                        *l = link.clone();
                    }
                }
                store::update_round(conn, &now)
            });
            match filled {
                Ok(()) => changed = true,
                Err(e) => eprintln!("[mezkaa] feedback: round {}'s summary link could not be stored: {e}", row.n),
            }
        }
    }
    changed
}

/// The feature's newest open round a PR update carried (its ticket is among
/// the update's `tickets`, by its id and its round's title, as `carrying`),
/// for the "PR updated" notice. `Db` alone.
pub fn round_of_update(d: &dyn FeedbackDeps, group_id: i64, feature: &str, tickets: &[delivery::PrTicket]) -> Option<u32> {
    let slug = crate::features::feature_slug(feature.trim());
    let rows = with_db(d, |conn| store::rounds(conn, group_id, &slug)).ok()?;
    let carried = |r: &&store::RoundRow| {
        tickets.iter().any(|t| t.id == r.ticket && feedback::is_round_title(&t.title, r.n, &r.slug))
    };
    rows.iter().filter(|r| r.ended.is_none()).filter(carried).map(|r| r.n).max()
}

/// The `feedback_sent` line of a round just sent (spec §9.4), on the
/// project's newest session (`timeline::append_latest`, one of
/// `timeline::FROM_OUTSIDE`): the feature, the round, the ticket and how many
/// of its points came from each source, read from the store (`Db` alone).
/// Written by Send only, with no lock held.
fn record_sent(d: &dyn FeedbackDeps, row: &store::RoundRow, root: &Path, feature: &str) {
    let counts = with_db(d, |conn| {
        let mut counts = [0usize; 4];
        for p in store::points(conn, row.group_id, &row.slug)? {
            if p.round == Some(row.n) && p.state == PointState::Sent {
                let at = match p.source {
                    Source::App => 0,
                    Source::Comment => 1,
                    Source::Review => 2,
                    Source::Thread => 3,
                };
                counts[at] += 1;
            }
        }
        Ok(counts)
    });
    let c = match counts {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[mezkaa] feedback: round {} of {} could not be recorded: {e}", row.n, row.slug);
            return;
        }
    };
    let detail = serde_json::json!({
        "feature": feature, "round": row.n, "ticket": row.ticket,
        "points": { "app": c[0], "comment": c[1], "review": c[2], "thread": c[3] },
    });
    timeline::append_latest(root, &TimelineEvent::now("feedback_sent", Some(row.ticket.clone()), None, detail));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delivery::{save_pr_record, PrRecord};
    use crate::feedback::{PointState, Source};
    use crate::feedback_store as store;
    use rusqlite::Connection;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst};
    use std::time::Duration;

    const WEB: &str = "https://github.com/o/web/pull/7";
    const API: &str = "https://github.com/o/api/pull/3";
    const DARK: &str = "https://github.com/o/web/pull/9";

    /// A folder that is removed when the test ends.
    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn dir(name: &str) -> Dir {
        static N: AtomicUsize = AtomicUsize::new(0);
        let d = std::env::temp_dir().join(format!("mezkaa_fbrun_{name}_{}_{}", std::process::id(), N.fetch_add(1, SeqCst)));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }

    fn record(root: &Path, slug: &str, component: &str, url: &str) {
        let rec = PrRecord {
            component: component.into(),
            repo: "ignored".into(),
            url: url.into(),
            base: "main".into(),
            incomplete: false,
            tickets: vec![],
            title: String::new(),
            body_rest: String::new(),
            body_hash: String::new(),
            default_base: String::new(),
        };
        save_pr_record(root, slug, &rec).unwrap();
    }

    /// The `gh api graphql` answer for a PR with general comments `(id, author, body, time)`.
    fn gql(state: &str, comments: &[(&str, &str, &str, &str)]) -> String {
        let nodes: Vec<serde_json::Value> = comments
            .iter()
            .map(|(id, a, b, t)| {
                serde_json::json!({"id": id, "author": {"login": a, "__typename": "User"}, "body": b,
                    "createdAt": t, "url": format!("https://github.com/o/web/pull/7#issuecomment-{id}")})
            })
            .collect();
        let empty = serde_json::json!({"pageInfo": {"hasPreviousPage": false}, "nodes": []});
        serde_json::json!({"data": {"viewer": {"login": "mezkaa-me"}, "repository": {"pullRequest": {
            "state": state, "isDraft": false,
            "comments": {"pageInfo": {"hasPreviousPage": false}, "nodes": nodes},
            "reviews": empty, "reviewThreads": empty}}}})
        .to_string()
    }

    /// A `gh` that answers by `(repo name, PR number)` and counts its calls.
    /// A `gh pr view <link>` (the state read) answers from `states`.
    #[derive(Default)]
    struct FakeGh {
        answers: Mutex<HashMap<(String, u64), Result<String, String>>>,
        states: Mutex<HashMap<String, Result<String, String>>>,
        calls: Mutex<Vec<Vec<String>>>,
        in_flight: AtomicUsize,
        most_at_once: AtomicUsize,
        delay_ms: AtomicU64,
        /// While set, a call waits (3 seconds at most).
        hold: AtomicBool,
        /// Every `gh pr comment`: its link and the body file's text.
        posts: Mutex<Vec<(String, String)>>,
        /// What the next posts answer; empty: a link to a new comment.
        post_answers: Mutex<std::collections::VecDeque<Result<String, String>>>,
    }

    impl FakeGh {
        fn answer(&self, url: &str, a: Result<String, String>) {
            let (_, name, number) = crate::delivery::pr_parts(url).unwrap();
            self.answers.lock().unwrap().insert((name, number), a);
        }
        fn count(&self) -> usize {
            self.calls.lock().unwrap().len()
        }
        fn state(&self, url: &str, a: Result<String, String>) {
            self.states.lock().unwrap().insert(url.to_string(), a);
        }
        fn posts(&self) -> Vec<(String, String)> {
            self.posts.lock().unwrap().clone()
        }
    }

    impl Gh for FakeGh {
        fn run(&self, args: &[String]) -> Result<String, String> {
            let now = self.in_flight.fetch_add(1, SeqCst) + 1;
            self.most_at_once.fetch_max(now, SeqCst);
            self.calls.lock().unwrap().push(args.to_vec());
            std::thread::sleep(Duration::from_millis(self.delay_ms.load(SeqCst)));
            if args.len() > 2 && args[0] == "pr" && args[1] == "comment" {
                let file = args.iter().skip_while(|a| *a != "--body-file").nth(1).cloned().unwrap_or_default();
                let body = std::fs::read_to_string(&file).unwrap_or_default();
                let mut posts = self.posts.lock().unwrap();
                posts.push((args[2].clone(), body));
                let n = posts.len();
                let out = self
                    .post_answers
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or_else(|| Ok(format!("{}#issuecomment-90{n}\n", args[2])));
                self.in_flight.fetch_sub(1, SeqCst);
                return out;
            }
            if args.len() > 2 && args[0] == "pr" && args[1] == "view" {
                let out = self.states.lock().unwrap().get(&args[2]).cloned().unwrap_or_else(|| Err("no state".into()));
                self.in_flight.fetch_sub(1, SeqCst);
                return out;
            }
            // Bounded, so a check that skipped the gate fails the test rather than hanging it.
            let until = std::time::Instant::now() + Duration::from_secs(3);
            while self.hold.load(SeqCst) && std::time::Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            let arg = |k: &str| args.iter().find_map(|a| a.strip_prefix(k)).unwrap_or("").to_string();
            let key = (arg("name="), arg("number=").parse().unwrap_or(0));
            let out = self.answers.lock().unwrap().get(&key).cloned().unwrap_or_else(|| Err("no answer".into()));
            self.in_flight.fetch_sub(1, SeqCst);
            out
        }
    }

    struct Fake {
        conn: Mutex<Connection>,
        paths: Vec<String>,
        slugs: Vec<String>,
        gh: Option<FakeGh>,
        seeded: Mutex<Option<String>>,
        tickets: Vec<TicketNow>,
        told: Mutex<Vec<Notification>>,
        changed: Mutex<Vec<i64>>,
        now: AtomicU64,
        ids: AtomicUsize,
        starts: AtomicUsize,
        tickets_made: AtomicUsize,
        branch_asks: AtomicUsize,
        run_state_reads: AtomicUsize,
        /// The thread inside `db` now.
        db_holder: Mutex<Option<std::thread::ThreadId>>,
        /// The run state: its mode and project, locked by `with_run_state`.
        mode: Mutex<(String, Option<i64>)>,
        /// The thread inside `with_run_state` now.
        run_holder: Mutex<Option<std::thread::ThreadId>>,
        /// Every Start asked for, by its tickets.
        started: Mutex<Vec<Vec<String>>>,
        /// What the next Starts answer, and the mode each leaves behind
        /// (`None`: unchanged). Empty: `Ok`, mode unchanged.
        start_answers: Mutex<std::collections::VecDeque<(Result<(), String>, Option<&'static str>)>>,
        /// The user's Stop cancelled the last Start.
        stop_mark: AtomicBool,
        /// false: the UI test copy.
        runs: AtomicBool,
        /// Roots where `feature/<slug>` is missing.
        no_branch: Mutex<Vec<PathBuf>>,
        shots: Mutex<PathBuf>,
        /// The last story number handed out (as `chat_store` keeps it).
        last_n: Mutex<u32>,
        /// Every refused-Start hook asked for (`by_user`). The fake runs
        /// `after_run` at once, on the caller's thread, as the app's spawned
        /// thread would: a loop would never return.
        wakes: Mutex<Vec<bool>>,
        /// Run once, inside the next `with_run_state`, before its caller's
        /// step: what another holder of the run state did just before.
        on_run_state: Mutex<Option<Box<dyn FnOnce() + Send>>>,
        /// Run after each `db` call has let `Db` go, until it answers true
        /// (then removed): what another thread did at that instant.
        after_db: Mutex<Option<AfterDb>>,
    }
    type AfterDb = Box<dyn Fn(&Fake) -> bool + Send>;

    impl Fake {
        /// Fails when this thread holds the database: no other dependency is
        /// called inside `db`.
        fn outside_db(&self, what: &str) {
            assert_ne!(*self.db_holder.lock().unwrap(), Some(std::thread::current().id()), "{what}");
        }
        /// Fails when this thread holds the run state.
        fn outside_run_state(&self, what: &str) {
            assert_ne!(*self.run_holder.lock().unwrap(), Some(std::thread::current().id()), "{what}");
        }
        fn new(paths: &[&Path], slugs: &[&str], gh: bool) -> Fake {
            let conn = Connection::open_in_memory().unwrap();
            crate::db::migrate(&conn).unwrap();
            Fake {
                conn: Mutex::new(conn),
                paths: paths.iter().map(|p| p.to_string_lossy().into_owned()).collect(),
                slugs: slugs.iter().map(|s| s.to_string()).collect(),
                gh: gh.then(FakeGh::default),
                seeded: Mutex::new(None),
                tickets: vec![
                    ticket("S-12", "Sort by size"),
                    ticket("S-13", "sort by size"),
                    ticket("S-20", "Dark mode"),
                ],
                told: Mutex::new(Vec::new()),
                changed: Mutex::new(Vec::new()),
                now: AtomicU64::new(1_000),
                ids: AtomicUsize::new(0),
                starts: AtomicUsize::new(0),
                tickets_made: AtomicUsize::new(0),
                branch_asks: AtomicUsize::new(0),
                run_state_reads: AtomicUsize::new(0),
                db_holder: Mutex::new(None),
                mode: Mutex::new(("stopped".into(), None)),
                run_holder: Mutex::new(None),
                started: Mutex::new(Vec::new()),
                start_answers: Mutex::new(Default::default()),
                stop_mark: AtomicBool::new(false),
                runs: AtomicBool::new(true),
                no_branch: Mutex::new(Vec::new()),
                shots: Mutex::new(PathBuf::from("/nowhere")),
                last_n: Mutex::new(0),
                wakes: Mutex::new(Vec::new()),
                on_run_state: Mutex::new(None),
                after_db: Mutex::new(None),
            }
        }
        fn wakes(&self) -> Vec<bool> {
            self.wakes.lock().unwrap().clone()
        }
        fn set_mode(&self, mode: &str) {
            *self.mode.lock().unwrap() = (mode.to_string(), (mode != "stopped").then_some(2));
        }
        fn rounds(&self, slug: &str) -> Vec<store::RoundRow> {
            store::rounds(&self.conn.lock().unwrap(), 1, slug).unwrap()
        }
        fn started(&self) -> Vec<Vec<String>> {
            self.started.lock().unwrap().clone()
        }
        fn gh(&self) -> &FakeGh {
            self.gh.as_ref().unwrap()
        }
        fn points(&self, slug: &str) -> Vec<Point> {
            store::points(&self.conn.lock().unwrap(), 1, slug).unwrap()
        }
        fn check_row(&self, slug: &str, component: &str) -> Option<store::CheckRow> {
            store::checks(&self.conn.lock().unwrap(), 1).unwrap().into_iter().find(|c| c.slug == slug && c.component == component)
        }
        fn told(&self) -> Vec<Notification> {
            self.told.lock().unwrap().clone()
        }
    }

    fn ticket(id: &str, feature: &str) -> TicketNow {
        TicketNow {
            id: id.into(),
            file: format!("/x/{id}.md"),
            status: Some("done".into()),
            parked_reason: None,
            feature: Some(feature.into()),
            feedback_round: None,
            components: vec!["web".into()],
        }
    }

    impl FeedbackDeps for Fake {
        fn db(&self, f: &mut dyn FnMut(&Connection)) {
            self.outside_db("db() inside db()");
            let c = self.conn.lock().unwrap();
            *self.db_holder.lock().unwrap() = Some(std::thread::current().id());
            f(&c);
            *self.db_holder.lock().unwrap() = None;
            drop(c);
            let hook = self.after_db.lock().unwrap().take();
            if let Some(h) = hook {
                if !h(self) {
                    *self.after_db.lock().unwrap() = Some(h);
                }
            }
        }
        fn with_run_state(&self, f: &mut dyn FnMut(&str, Option<i64>)) {
            // Lock order: the run state, then the database; never the other way.
            self.outside_db("with_run_state() called with Db held");
            self.outside_run_state("with_run_state() inside with_run_state()");
            self.run_state_reads.fetch_add(1, SeqCst);
            let m = self.mode.lock().unwrap();
            *self.run_holder.lock().unwrap() = Some(std::thread::current().id());
            if let Some(before) = self.on_run_state.lock().unwrap().take() {
                before();
            }
            f(&m.0, m.1);
            *self.run_holder.lock().unwrap() = None;
        }
        fn projects(&self) -> Vec<i64> {
            vec![1]
        }
        fn paths(&self, group_id: i64) -> Result<Vec<String>, String> {
            self.outside_db("paths() called with Db held");
            if group_id == 1 {
                Ok(self.paths.clone())
            } else {
                Err("no such project".into())
            }
        }
        fn project_name(&self, _: i64) -> String {
            "Tidepool".into()
        }
        fn repo_slugs(&self, _: i64) -> Vec<String> {
            self.slugs.clone()
        }
        fn gh(&self) -> Option<&dyn Gh> {
            self.outside_db("gh() called with Db held");
            self.outside_run_state("gh() called with the run state held");
            self.gh.as_ref().map(|g| g as &dyn Gh)
        }
        fn seeded(&self, _: &Path) -> Option<String> {
            self.seeded.lock().unwrap().clone()
        }
        /// The fixed tickets, then every readable ticket file under the components.
        fn stories(&self, _: i64) -> Result<Vec<TicketNow>, String> {
            self.outside_db("stories() called with Db held");
            let mut out = self.tickets.clone();
            for p in &self.paths {
                let Ok(rd) = std::fs::read_dir(crate::config::stories_path(Path::new(p))) else { continue };
                let mut files: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
                files.sort();
                for file in files {
                    let Ok(s) = crate::stories::parse_story_file(&file) else { continue };
                    out.push(TicketNow {
                        id: s.frontmatter.id.clone(),
                        file: s.file.clone(),
                        status: s.frontmatter.status.clone(),
                        parked_reason: s.frontmatter.parked_reason.clone(),
                        feature: s.frontmatter.feature.clone(),
                        feedback_round: s.frontmatter.feedback_round,
                        components: s.frontmatter.components(),
                    });
                }
            }
            Ok(out)
        }
        fn shots_dir(&self) -> PathBuf {
            self.shots.lock().unwrap().clone()
        }
        fn now_ms(&self) -> u64 {
            self.now.load(SeqCst)
        }
        fn new_id(&self) -> String {
            format!("p{}", self.ids.fetch_add(1, SeqCst))
        }
        fn tell_comments(&self, _: i64, n: &Notification) {
            self.outside_db("told with Db held");
            self.told.lock().unwrap().push(n.clone());
        }
        fn changed(&self, group_id: i64) {
            self.outside_db("changed() emitted with Db held");
            self.outside_run_state("changed() emitted with the run state held");
            self.changed.lock().unwrap().push(group_id);
        }
        fn start(&self, _: i64, ids: Vec<String>) -> Result<(), String> {
            // A Start is never made with a lock held.
            self.outside_db("start() called with Db held");
            self.outside_run_state("start() called with the run state held");
            self.starts.fetch_add(1, SeqCst);
            self.started.lock().unwrap().push(ids);
            let (answer, mode) = self.start_answers.lock().unwrap().pop_front().unwrap_or((Ok(()), None));
            if let Some(m) = mode {
                self.set_mode(m);
            }
            answer
        }
        fn feature_branch_exists(&self, root: &Path, slug: &str) -> bool {
            self.outside_run_state("feature_branch_exists() (git) inside with_run_state()");
            assert!(!slug.is_empty());
            self.branch_asks.fetch_add(1, SeqCst);
            !self.no_branch.lock().unwrap().iter().any(|r| r == root)
        }
        /// `TIDE-<max(highest in use, the last handed out) + 1>`, as `reserve_ids` does.
        fn next_ticket_id(&self, group_id: i64) -> Result<String, String> {
            self.outside_db("next_ticket_id() called with Db held");
            self.tickets_made.fetch_add(1, SeqCst);
            let h = self.stories(group_id)?.iter().filter_map(|t| crate::keys::number_of(&t.id, "TIDE")).max().unwrap_or(0);
            let mut last = self.last_n.lock().unwrap();
            *last = (*last).max(h) + 1;
            Ok(crate::keys::format_id("TIDE", *last))
        }
        /// As the app's: only once the mode is back at `stopped`, and taken.
        fn take_stop_mark(&self) -> bool {
            self.outside_run_state("take_stop_mark() inside with_run_state()");
            self.mode.lock().unwrap().0 == "stopped" && self.stop_mark.swap(false, SeqCst)
        }
        fn runs_start(&self) -> bool {
            self.runs.load(SeqCst)
        }
        fn after_refused_start(&self, by_user: bool) {
            self.outside_db("after_refused_start() with Db held");
            self.outside_run_state("after_refused_start() with the run state held");
            self.wakes.lock().unwrap().push(by_user);
            assert!(self.wakes.lock().unwrap().len() < 20, "the refused-Start hook loops");
            after_run(self, by_user);
        }
    }

    const T1: &str = "2026-11-20T10:00:00Z";
    const T2: &str = "2026-11-20T11:00:00Z";
    const T3: &str = "2026-11-20T12:00:00Z";

    /// One component `web` with the PR of "Sort by size".
    fn one(d: &Dir) -> Fake {
        record(&d.0, "sort-by-size", "web", WEB);
        Fake::new(&[&d.0], &["o/web"], true)
    }

    fn app_point(id: &str, ticked: bool) -> Point {
        Point {
            id: id.into(), group_id: 1, slug: "sort-by-size".into(), component: String::new(), source: Source::App,
            gh_id: None, parts: vec![], author: "you".into(), bot: false, text: "the arrow".into(), context: None,
            path: None, line: None, url: None, created_ms: 5, ticked, state: PointState::New, round: None, reported: None,
        }
    }

    #[test]
    fn a_check_stores_new_points_and_says_when() {
        let d = dir("stores");
        let f = one(&d);
        f.gh().answer(WEB, Ok(gql("OPEN", &[("c1", "ann", "fix it", T1), ("c2", "bob[bot]", "why\nmore", T2)])));
        f.now.store(5_000, SeqCst);
        let cards = check_project(&f, &Gate::new(), 1, Trigger::Screen);
        let pts = f.points("sort-by-size");
        assert_eq!(pts.len(), 2);
        assert!(pts.iter().all(|p| p.state == PointState::New && !p.ticked && p.component == "web"));
        let row = f.check_row("sort-by-size", "web").unwrap();
        assert_eq!((row.ok, row.checked_ms, row.error.as_deref(), row.state.as_deref()), (true, 5_000, None, Some("open")));
        assert_eq!(cards.len(), 1);
        let c = &cards[0];
        assert_eq!((c.slug.as_str(), c.checked_ms, c.check_error.as_deref(), c.asked), ("sort-by-size", Some(5_000), None, true));
        assert_eq!(c.new_points.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(), ["fix it", "why\nmore"]);
        assert_eq!((c.new_points[1].source.as_str(), c.new_points[1].bot, c.new_points[1].author.as_str()), ("comment", true, "bob[bot]"));
        assert!(c.rounds.is_empty() && c.ignored.is_empty() && c.closed.is_none());
        assert_eq!(*f.changed.lock().unwrap(), vec![1]);
        assert_eq!(cards, cards_of(&f), "the check answers with the stored cards");
    }

    fn cards_of(f: &Fake) -> Vec<FeedbackCard> {
        cards(f, 1)
    }

    #[test]
    fn a_failed_read_changes_no_point_and_raises_nothing() {
        let d = dir("failed");
        let f = one(&d);
        // Never reached: no time, the error stored.
        f.gh().answer(WEB, Err("HTTP 502\nsecond line".into()));
        check_project(&f, &Gate::new(), 1, Trigger::Screen);
        let row = f.check_row("sort-by-size", "web").unwrap();
        assert_eq!((row.ok, row.checked_ms, row.error.as_deref()), (false, 0, Some("HTTP 502")));
        let c = &cards_of(&f)[0];
        assert_eq!((c.checked_ms, c.check_error.as_deref()), (None, Some("HTTP 502")));
        // Reached once, then a failure: the points stay, the last reached time stays.
        f.gh().answer(WEB, Ok(gql("OPEN", &[("c1", "ann", "fix it", T1)])));
        f.now.store(2_000, SeqCst);
        check_project(&f, &Gate::new(), 1, Trigger::Screen);
        let before = f.points("sort-by-size");
        let told = f.told().len();
        let secret = "x-access-token:ghs_SECRET123@github.com";
        let long = "y".repeat(400);
        f.gh().answer(WEB, Err(format!("Post \"https://{secret}/graphql?access_token=ghs_SECRET123\": EOF {long}\nmore")));
        f.now.store(3_000, SeqCst);
        check_project(&f, &Gate::new(), 1, Trigger::Refresh);
        assert_eq!(f.points("sort-by-size"), before);
        assert_eq!(f.told().len(), told, "no notice, no alert, no OS notification");
        let row = f.check_row("sort-by-size", "web").unwrap();
        assert_eq!((row.ok, row.checked_ms, row.state.as_deref()), (false, 2_000, Some("open")));
        let e = row.error.unwrap();
        assert!(!e.contains("SECRET") && !e.contains('\n') && e.chars().count() <= 200, "{e}");
        assert!(e.starts_with("Post \"https://github.com"), "{e}");
        let c = &cards_of(&f)[0];
        assert_eq!(c.checked_ms, Some(2_000));
        assert!(c.check_error.is_some());
        assert_eq!(c.new_points.len(), 1);
    }

    #[test]
    fn an_unreadable_answer_changes_no_point() {
        let d = dir("unreadable");
        let f = one(&d);
        f.gh().answer(WEB, Ok(gql("OPEN", &[("c1", "ann", "fix it", T1)])));
        check_project(&f, &Gate::new(), 1, Trigger::Screen);
        let before = f.points("sort-by-size");
        // Empty, broken, half an answer, and GitHub's own error: none removes anything.
        for bad in ["", "{not json", r#"{"data":{"viewer":{"login":"me"},"repository":{"pullRequest":{"state":"OPEN","isDraft":false}}}}"#, r#"{"errors":[{"message":"boom"}]}"#] {
            f.gh().answer(WEB, Ok(bad.into()));
            check_project(&f, &Gate::new(), 1, Trigger::Refresh);
            assert_eq!(f.points("sort-by-size"), before, "{bad}");
            let row = f.check_row("sort-by-size", "web").unwrap();
            assert!(!row.ok && row.error.is_some(), "{bad}");
        }
        assert_eq!(f.told().len(), 1, "only the first check's notice");
    }

    #[test]
    fn new_github_points_raise_one_notice_per_feature() {
        let web = dir("notice_web");
        let api = dir("notice_api");
        record(&web.0, "sort-by-size", "web", WEB);
        record(&web.0, "dark-mode", "web", DARK);
        record(&api.0, "sort-by-size", "api", API);
        let f = Fake::new(&[&web.0, &api.0], &["o/web", "o/api"], true);
        Timeline_open(&web.0);
        f.gh().answer(WEB, Ok(gql("OPEN", &[("w1", "ann", "the arrow points the wrong way", T1)])));
        f.gh().answer(API, Ok(gql("OPEN", &[("a1", "bob", "sorts by name\nsecond line", T2), ("a2", "cy", "slow", T3)])));
        f.gh().answer(DARK, Ok(gql("OPEN", &[("d1", "dee", "too dark", T1)])));
        // A typed point raises nothing.
        store::add_point(&f.conn.lock().unwrap(), &app_point("mine", true)).unwrap();
        check_project(&f, &Gate::new(), 1, Trigger::Screen);
        let told = f.told();
        assert_eq!(told.len(), 2, "{told:?}");
        let sort = told.iter().find(|n| n.feature.as_deref() == Some("Sort by size")).unwrap();
        assert_eq!(sort.title, "3 new comments: Sort by size");
        assert_eq!(sort.reason, "ann: the arrow points the wrong way\nbob: sorts by name\ncy: slow");
        assert_eq!(sort.url.as_deref(), Some(WEB), "the first PR that added one");
        assert_eq!(os_text(sort), ("Mezkaa: 3 new comments: Sort by size".to_string(), "ann: the arrow points the wrong way".to_string()));
        let dark = told.iter().find(|n| n.feature.as_deref() == Some("Dark mode")).unwrap();
        assert_eq!((dark.title.as_str(), dark.url.as_deref()), ("1 new comment: Dark mode", Some(DARK)));
        // Written under the project's notice root (the first component), and on its newest run.
        let stored = crate::timeline::list_notifications(&web.0);
        assert_eq!(stored.len(), 2);
        assert!(crate::timeline::list_notifications(&api.0).is_empty());
        let events = crate::timeline::read(&web.0, "20260101-000000");
        let found: Vec<(String, u64)> = events
            .iter()
            .filter(|e| e.kind == "comments_found")
            .map(|e| (e.detail["feature"].as_str().unwrap().to_string(), e.detail["count"].as_u64().unwrap()))
            .collect();
        assert_eq!(found.len(), 2);
        assert!(found.contains(&("Sort by size".into(), 3)) && found.contains(&("Dark mode".into(), 1)));
        // Only the api PR adds one now: its link is the notice's.
        f.gh().answer(API, Ok(gql("OPEN", &[("a1", "bob", "sorts by name\nsecond line", T2), ("a2", "cy", "slow", T3), ("a3", "eve", "and this", T3)])));
        check_project(&f, &Gate::new(), 1, Trigger::Refresh);
        let told = f.told();
        assert_eq!(told.len(), 3);
        assert_eq!((told[2].title.as_str(), told[2].url.as_deref()), ("1 new comment: Sort by size", Some(API)));
    }

    #[allow(non_snake_case)]
    fn Timeline_open(root: &Path) {
        crate::timeline::Timeline::open(root, "20260101-000000").unwrap();
    }

    #[test]
    fn a_second_check_with_nothing_new_raises_nothing() {
        let d = dir("second");
        let f = one(&d);
        f.gh().answer(WEB, Ok(gql("OPEN", &[("c1", "ann", "fix it", T1)])));
        check_project(&f, &Gate::new(), 1, Trigger::Screen);
        assert_eq!(f.told().len(), 1);
        check_project(&f, &Gate::new(), 1, Trigger::Refresh);
        check_project(&f, &Gate::new(), 1, Trigger::Background);
        // An edit of a known comment is no new comment either.
        f.gh().answer(WEB, Ok(gql("OPEN", &[("c1", "ann", "fix it now", T1)])));
        check_project(&f, &Gate::new(), 1, Trigger::Refresh);
        assert_eq!(f.told().len(), 1);
        assert_eq!(crate::timeline::list_notifications(&d.0).len(), 1);
        assert_eq!(f.points("sort-by-size")[0].text, "fix it now");
    }

    #[test]
    fn an_untrusted_link_is_never_read() {
        let d = dir("untrusted");
        record(&d.0, "evil", "web", "https://github.com/evil/repo/pull/1");
        record(&d.0, "lookalike", "web", "https://github.com.evil.example/o/web/pull/2");
        record(&d.0, "issue", "web", "https://github.com/o/web/issues/3");
        let f = Fake::new(&[&d.0], &["o/web"], true);
        for why in [Trigger::Screen, Trigger::Refresh, Trigger::Background] {
            check_project(&f, &Gate::new(), 1, why);
        }
        assert_eq!(f.gh().count(), 0);
        assert!(store::checks(&f.conn.lock().unwrap(), 1).unwrap().is_empty());
        assert!(f.told().is_empty());
        assert!(f.changed.lock().unwrap().is_empty(), "nothing stored, nothing to redraw");
    }

    #[test]
    fn the_background_and_the_screen_skip_a_merged_pr_and_refresh_reads_it() {
        let d = dir("merged");
        let f = one(&d);
        f.gh().answer(WEB, Ok(gql("MERGED", &[("c1", "ann", "late", T1)])));
        check_project(&f, &Gate::new(), 1, Trigger::Background);
        assert_eq!(f.gh().count(), 1, "never read before: the background reads it");
        assert!(f.points("sort-by-size").is_empty(), "nothing gathered on a merged PR");
        assert_eq!(f.check_row("sort-by-size", "web").unwrap().state.as_deref(), Some("merged"));
        check_all(&f, &Gate::new());
        check_project(&f, &Gate::new(), 1, Trigger::Background);
        assert_eq!(f.gh().count(), 1);
        check_project(&f, &Gate::new(), 1, Trigger::Screen);
        assert_eq!(f.gh().count(), 1, "opening the screen does not read it again");
        check_project(&f, &Gate::new(), 1, Trigger::Refresh);
        assert_eq!(f.gh().count(), 2);
        check_project(&f, &Gate::new(), 1, Trigger::AfterUpdate);
        assert_eq!(f.gh().count(), 3);
        let c = &cards_of(&f)[0];
        assert_eq!(c.closed.as_deref(), Some("merged"));
        // Reopened: Refresh stores it open, and the background and the screen read it again.
        f.gh().answer(WEB, Ok(gql("OPEN", &[])));
        check_project(&f, &Gate::new(), 1, Trigger::Refresh);
        check_all(&f, &Gate::new());
        check_project(&f, &Gate::new(), 1, Trigger::Screen);
        assert_eq!(f.gh().count(), 6);
        // A PR never checked before is read once by the screen, whatever its state.
        let e = dir("merged_screen");
        let g = one(&e);
        g.gh().answer(WEB, Ok(gql("CLOSED", &[])));
        check_project(&g, &Gate::new(), 1, Trigger::Screen);
        check_project(&g, &Gate::new(), 1, Trigger::Screen);
        assert_eq!(g.gh().count(), 1);
        assert_eq!(g.check_row("sort-by-size", "web").unwrap().state.as_deref(), Some("closed"));
    }

    #[test]
    fn a_thread_point_shows_its_authors_without_backticks() {
        assert_eq!(without_author_ticks("`maya-test`: This should\nmore\n`bob[bot]`: ok"), "maya-test: This should\nmore\nbob[bot]: ok");
        // Only an author's name opening a line: a code span elsewhere stays.
        assert_eq!(without_author_ticks("`a_b`: use `x`: here"), "a_b: use `x`: here");
        assert_eq!(without_author_ticks("plain `code`: x"), "plain `code`: x");
        assert_eq!(without_author_ticks("`two words`: x"), "`two words`: x");
        assert_eq!(without_author_ticks("``: x"), "``: x");
        // On the card: a thread point's text and context; the store keeps the text.
        let d = dir("ticks");
        let f = one(&d);
        let thread = Point { source: Source::Thread, context: Some("`ann`: first".into()), ..gh_point("t", false, "`maya-test`: This should", 5) };
        add(&f, thread);
        add(&f, gh_point("c", false, "`x`: y", 6));
        let c = &cards_of(&f)[0];
        assert_eq!((c.new_points[0].text.as_str(), c.new_points[0].context.as_deref()), ("maya-test: This should", Some("ann: first")));
        assert_eq!(c.new_points[1].text, "`x`: y", "a comment point is shown as written");
        assert_eq!(point(&f, "t").text, "`maya-test`: This should");
    }

    #[test]
    fn a_check_never_ticks_never_writes_a_ticket_and_never_starts() {
        let d = dir("never");
        let f = one(&d);
        let stories = d.0.join(".mezkaa/stories");
        std::fs::create_dir_all(&stories).unwrap();
        std::fs::write(stories.join("S-12.md"), "---\nid: S-12\ntitle: T\nstatus: done\nfeature: Sort by size\n---\nbody\n").unwrap();
        f.gh().answer(WEB, Ok(gql("OPEN", &[("c1", "ann", "fix it", T1), ("c2", "bob", "and this", T2)])));
        store::add_point(&f.conn.lock().unwrap(), &app_point("mine", true)).unwrap();
        store::add_point(&f.conn.lock().unwrap(), &app_point("mine2", false)).unwrap();
        check_project(&f, &Gate::new(), 1, Trigger::Screen);
        // The user ticks one GitHub point; then a check edits it, adds one and removes one.
        let c2 = f.points("sort-by-size").into_iter().find(|p| p.gh_id.as_deref() == Some("c2")).unwrap();
        store::set_tick(&f.conn.lock().unwrap(), &c2.id, true).unwrap();
        let ticks = |f: &Fake| f.points("sort-by-size").iter().map(|p| (p.id.clone(), p.ticked)).collect::<Vec<_>>();
        let before = ticks(&f);
        f.gh().answer(WEB, Ok(gql("OPEN", &[("c2", "bob", "and this, edited", T2), ("c3", "cy", "new", T3)])));
        check_project(&f, &Gate::new(), 1, Trigger::Refresh);
        check_all(&f, &Gate::new());
        let after = ticks(&f);
        for (id, t) in &before {
            if let Some((_, now)) = after.iter().find(|(i, _)| i == id) {
                assert_eq!(now, t, "the tick of {id}");
            }
        }
        assert!(after.iter().any(|(id, t)| *id == c2.id && *t), "the user's tick stays through an edit");
        assert!(after.iter().all(|(id, t)| before.iter().any(|(b, _)| b == id) || !t), "a new point starts unticked");
        assert_eq!(f.starts.load(SeqCst), 0);
        assert_eq!(f.tickets_made.load(SeqCst), 0);
        assert_eq!(f.branch_asks.load(SeqCst), 0);
        // Only the two checks' cards read the run's mode (whether a round
        // waits for a run); the check itself never takes the run state.
        assert_eq!(f.run_state_reads.load(SeqCst), 2);
        let files: Vec<_> = std::fs::read_dir(&stories).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(files, vec![std::ffi::OsString::from("S-12.md")]);
        assert_eq!(std::fs::read_to_string(stories.join("S-12.md")).unwrap(), "---\nid: S-12\ntitle: T\nstatus: done\nfeature: Sort by size\n---\nbody\n");
        assert!(store::rounds(&f.conn.lock().unwrap(), 1, "sort-by-size").unwrap().is_empty());
        // Every GitHub call was the read: no write to GitHub.
        for call in f.gh().calls.lock().unwrap().iter() {
            assert_eq!(&call[..2], ["api", "graphql"]);
            assert!(!call.iter().any(|a| a.contains("mutation")), "{call:?}");
        }
    }

    #[test]
    fn two_checks_do_not_run_at_once() {
        let d = dir("gate");
        let f = one(&d);
        f.gh().answer(WEB, Ok(gql("OPEN", &[("c1", "ann", "fix it", T1)])));
        f.gh().delay_ms.store(60, SeqCst);
        let gate = Gate::new();
        std::thread::scope(|s| {
            for why in [Trigger::Screen, Trigger::Refresh] {
                let (f, gate) = (&f, &gate);
                s.spawn(move || check_project(f, gate, 1, why));
            }
        });
        assert_eq!(f.gh().count(), 2, "a screen check waits, then runs its own");
        assert_eq!(f.gh().most_at_once.load(SeqCst), 1);
        assert_eq!(f.points("sort-by-size").len(), 1, "one point, not two");
        // The background skips its turn while a check runs.
        f.gh().delay_ms.store(0, SeqCst);
        f.gh().hold.store(true, SeqCst);
        std::thread::scope(|s| {
            let (fr, gate) = (&f, &gate);
            let held = s.spawn(move || check_project(fr, gate, 1, Trigger::Screen));
            while f.gh().in_flight.load(SeqCst) == 0 {
                std::thread::sleep(Duration::from_millis(2));
            }
            let cards = check_project(&f, &gate, 1, Trigger::Background);
            assert_eq!(cards.len(), 1, "it still answers with the stored cards");
            check_all(&f, &gate);
            assert_eq!(f.gh().count(), 3, "the background did not read");
            f.gh().hold.store(false, SeqCst);
            held.join().unwrap();
        });
        assert_eq!(f.gh().most_at_once.load(SeqCst), 1);
        // The gate is free again.
        check_project(&f, &gate, 1, Trigger::Background);
        assert_eq!(f.gh().count(), 4);
    }

    #[test]
    fn the_checker_waits_a_minute_then_ten() {
        let d = dir("checker");
        let f = one(&d);
        f.gh().answer(WEB, Ok(gql("OPEN", &[])));
        let log = Mutex::new(Vec::<String>::new());
        let sleep = |s: u64| {
            log.lock().unwrap().push(format!("sleep {s}; gh {}", f.gh().count()));
        };
        let stops = AtomicUsize::new(0);
        let stop = || stops.fetch_add(1, SeqCst) >= 2;
        run_checker(&f, &Gate::new(), &sleep, &stop);
        assert_eq!(*log.lock().unwrap(), ["sleep 60; gh 0", "sleep 600; gh 1", "sleep 600; gh 2"]);
        assert_eq!(FIRST_CHECK_SECS, 60);
        assert_eq!(CHECK_EVERY_SECS, 600);
    }

    #[test]
    fn the_checker_does_nothing_without_gh() {
        let d = dir("nogh");
        record(&d.0, "sort-by-size", "web", WEB);
        let f = Fake::new(&[&d.0], &["o/web"], false);
        let slept = AtomicUsize::new(0);
        let asked = AtomicUsize::new(0);
        run_checker(&f, &Gate::new(), &|_| {
            slept.fetch_add(1, SeqCst);
        }, &|| {
            asked.fetch_add(1, SeqCst);
            true
        });
        assert_eq!((slept.load(SeqCst), asked.load(SeqCst)), (0, 0));
        // The screen's check reads nothing either, and the card says GitHub was not asked.
        let cards = check_project(&f, &Gate::new(), 1, Trigger::Screen);
        assert!(store::checks(&f.conn.lock().unwrap(), 1).unwrap().is_empty());
        assert!(!cards[0].asked);
        assert_eq!(cards[0].checked_ms, None);
    }

    #[test]
    fn a_seeded_read_is_used_in_place_of_gh() {
        let d = dir("seeded");
        let f = one(&d);
        f.gh().answer(WEB, Ok(gql("OPEN", &[("c1", "from-gh", "never", T1)])));
        let seed = serde_json::json!({ WEB: serde_json::from_str::<serde_json::Value>(&gql("OPEN", &[("s1", "seed", "seeded", T1)])).unwrap() });
        *f.seeded.lock().unwrap() = Some(seed.to_string());
        check_project(&f, &Gate::new(), 1, Trigger::Screen);
        assert_eq!(f.gh().count(), 0);
        let pts = f.points("sort-by-size");
        assert_eq!(pts.iter().map(|p| p.author.as_str()).collect::<Vec<_>>(), ["seed"]);
        // A link the seed does not hold is a failed check.
        *f.seeded.lock().unwrap() = Some("{}".into());
        check_project(&f, &Gate::new(), 1, Trigger::Refresh);
        assert_eq!(f.points("sort-by-size"), pts);
        assert!(!f.check_row("sort-by-size", "web").unwrap().ok);
        // Seeded without `gh`: the checker runs.
        let g = Fake::new(&[&d.0], &["o/web"], false);
        *g.seeded.lock().unwrap() = Some(seed.to_string());
        let slept = AtomicUsize::new(0);
        run_checker(&g, &Gate::new(), &|_| {
            slept.fetch_add(1, SeqCst);
        }, &|| true);
        assert_eq!(slept.load(SeqCst), 1);
    }

    #[test]
    fn the_comments_notice_has_its_kind_feature_and_link() {
        let d = dir("kind");
        let f = one(&d);
        f.gh().answer(WEB, Ok(gql("OPEN", &[("c1", "ann", "one\ntwo", T1), ("c2", "bob", "b", T2), ("c3", "c", "c", T2), ("c4", "d", "d", T2), ("c5", "e", "e", T2), ("c6", "f", "f", T3), ("c7", "g", "g", T3)])));
        check_project(&f, &Gate::new(), 1, Trigger::Screen);
        let stored = crate::timeline::list_notifications(&d.0);
        assert_eq!(stored.len(), 1);
        let n = &stored[0];
        assert_eq!(crate::timeline::notice_kind(n), "pr_comments");
        assert_eq!((n.feature.as_deref(), n.url.as_deref(), n.story.as_str()), (Some("Sort by size"), Some(WEB), ""));
        assert_eq!(n.title, "7 new comments: Sort by size");
        assert_eq!(n.reason, "ann: one\nbob: b\nc: c\nd: d\ne: e\nand 2 more");
        assert!(n.options.is_empty() && n.tried.is_empty() && n.engines.is_empty() && n.allow_path.is_none());
        assert!(crate::answers::offered(n).is_empty(), "a comments notice offers no answer");
        assert_eq!(f.told()[0].id, n.id, "the stored notice is the one told");
        // No run yet: the notice, and no timeline made for it.
        assert!(crate::timeline::sessions(&d.0).is_empty());
    }

    #[test]
    fn the_card_says_why_send_is_off() {
        let d = dir("refused");
        let f = one(&d);
        f.gh().answer(WEB, Ok(gql("OPEN", &[("c1", "ann", "fix it", T1)])));
        check_project(&f, &Gate::new(), 1, Trigger::Screen);
        // Nothing ticked: off, without a line.
        assert_eq!(cards_of(&f)[0].send_refused, None);
        store::add_point(&f.conn.lock().unwrap(), &app_point("mine", true)).unwrap();
        assert_eq!(cards_of(&f)[0].send_refused, None, "a ticked point on an open PR can be sent");
        f.gh().answer(WEB, Ok(gql("CLOSED", &[])));
        check_project(&f, &Gate::new(), 1, Trigger::Refresh);
        let c = &cards_of(&f)[0];
        assert_eq!(c.send_refused.as_deref(), Some("The PR in web is closed. Feedback is closed."));
        assert_eq!(c.closed.as_deref(), Some("closed"));
        // A feature whose tickets are all gone.
        let mut g = one(&d);
        g.tickets.clear();
        store::add_point(&g.conn.lock().unwrap(), &app_point("mine", true)).unwrap();
        assert_eq!(cards(&g, 1)[0].send_refused.as_deref(), Some("This feature has no tickets left to read its name from."));
        // Never checked: the PR's state is unknown.
        let h = one(&d);
        store::add_point(&h.conn.lock().unwrap(), &app_point("mine", true)).unwrap();
        assert_eq!(cards(&h, 1)[0].send_refused.as_deref(), Some("GitHub could not be reached, so the PR's state is unknown. Try again."));
    }

    #[test]
    fn error_line_keeps_one_short_line_without_secrets() {
        assert_eq!(error_line("  \n first \n second"), "first");
        assert_eq!(error_line("dial https://u:p@api.github.com/graphql?t=1 failed"), "dial https://api.github.com failed");
        assert_eq!(error_line(&"é".repeat(300)).chars().count(), 200);
        assert_eq!(error_line(""), "");
    }

    // ---- points from the app, Send, and starting a round (Task 6) ----

    const OPEN: &str = r#"{"state":"OPEN","isDraft":false}"#;
    const SLUG: &str = "sort-by-size";
    const PNG: [u8; 12] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3, 4];
    const JPG: [u8; 6] = [0xFF, 0xD8, 0xFF, 0xE0, 0, 0];

    fn stories_of(d: &Dir) -> PathBuf {
        crate::config::stories_path(&d.0)
    }
    fn files_in(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        v.sort();
        v
    }
    /// One component `web`, its PR on record and open on GitHub.
    fn ready(d: &Dir) -> Fake {
        let f = one(d);
        f.gh().state(WEB, Ok(OPEN.into()));
        f
    }
    fn add(f: &Fake, p: Point) {
        store::add_point(&f.conn.lock().unwrap(), &p).unwrap();
    }
    fn typed(id: &str, ticked: bool, text: &str, ms: u64) -> Point {
        Point { text: text.into(), created_ms: ms, author: String::new(), ..app_point(id, ticked) }
    }
    fn gh_point(id: &str, ticked: bool, text: &str, ms: u64) -> Point {
        Point {
            component: "web".into(),
            source: Source::Comment,
            gh_id: Some(format!("gh-{id}")),
            author: "ann".into(),
            text: text.into(),
            created_ms: ms,
            ..app_point(id, ticked)
        }
    }
    fn point(f: &Fake, id: &str) -> Point {
        f.points(SLUG).into_iter().find(|p| p.id == id).unwrap()
    }
    /// The ids of the `New` points the card lists now (what the UI passes to Send).
    fn shown(f: &Fake, slug: &str) -> Vec<String> {
        f.points(slug).into_iter().filter(|p| p.state == PointState::New).map(|p| p.id).collect()
    }

    #[test]
    fn a_comment_gathered_after_the_screen_drew_stays_new() {
        let d = dir("afterdraw");
        let f = ready(&d);
        add(&f, typed("mine", true, "the arrow", 5));
        add(&f, gh_point("g1", false, "seen and left out", 6));
        let seen = shown(&f, SLUG);
        // A check stores two more after the card drew: one unticked, and one
        // ticked (which cannot normally happen).
        add(&f, gh_point("late", false, "arrived late", 7));
        add(&f, gh_point("late2", true, "also late", 8));
        send(&f, &Gate::new(), 1, SLUG, &seen).unwrap();
        let late = point(&f, "late");
        assert_eq!((late.state, late.ticked, late.round), (PointState::New, false, None), "never seen: not ignored");
        let late2 = point(&f, "late2");
        assert_eq!((late2.state, late2.ticked, late2.round), (PointState::New, true, None), "never seen: not sent");
        assert_eq!(point(&f, "g1").state, PointState::Ignored, "seen and unticked: ignored");
        let body = ticket_of(&d, "TIDE-1").body;
        assert!(!body.contains("arrived late") && !body.contains("also late"), "{body}");
    }

    #[test]
    fn send_ignores_only_the_unticked_points_it_was_shown() {
        let d = dir("onlyshown");
        let f = ready(&d);
        add(&f, gh_point("g1", true, "ticked", 1));
        add(&f, gh_point("g2", false, "unticked, shown", 2));
        add(&f, gh_point("g3", false, "unticked, not shown", 3));
        add(&f, typed("t1", false, "typed unticked", 4));
        let seen: Vec<String> = ["g1", "g2", "t1"].iter().map(|s| s.to_string()).collect();
        send(&f, &Gate::new(), 1, SLUG, &seen).unwrap();
        assert_eq!(point(&f, "g1").state, PointState::Sent);
        assert_eq!(point(&f, "g2").state, PointState::Ignored);
        let g3 = point(&f, "g3");
        assert_eq!((g3.state, g3.ticked), (PointState::New, false));
        assert_eq!(point(&f, "t1").state, PointState::New, "a typed point is never ignored");
        // Nothing ticked among the shown: refused, nothing changes.
        let mut done = f.rounds(SLUG)[0].clone();
        done.ended = Some("in_pr".into());
        store::update_round(&f.conn.lock().unwrap(), &done).unwrap();
        add(&f, typed("t2", true, "ticked but not shown", 9));
        assert_eq!(send(&f, &Gate::new(), 1, SLUG, &["g3".to_string()]).unwrap_err(), "Tick at least one point.");
        assert_eq!(point(&f, "g3").state, PointState::New);
        // More than 30 shown and ticked: refused; the same points not shown do not count.
        for i in 0..31 {
            add(&f, typed(&format!("m{i}"), true, "many", 20 + i));
        }
        assert_eq!(send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap_err(), "A round takes at most 30 points. Untick some.");
        let few: Vec<String> = (0..3).map(|i| format!("m{i}")).collect();
        assert_eq!(send(&f, &Gate::new(), 1, SLUG, &few).unwrap().round, 2);
        assert_eq!(point(&f, "m3").state, PointState::New);
    }

    #[test]
    fn a_shown_id_of_another_feature_does_nothing() {
        let d = dir("foreignids");
        record(&d.0, "dark-mode", "web", DARK);
        let f = ready(&d);
        f.gh().state(DARK, Ok(OPEN.into()));
        add(&f, typed("mine", true, "the arrow", 5));
        add(&f, Point { slug: "dark-mode".into(), ..gh_point("dark", false, "too dark", 6) });
        add(&f, Point { slug: "dark-mode".into(), ..typed("dark-typed", true, "darker", 6) });
        add(&f, Point { group_id: 2, ..gh_point("other", false, "another project", 7) });
        let mut sent = gh_point("old", false, "an earlier round", 3);
        sent.state = PointState::Sent;
        sent.round = Some(1);
        add(&f, sent);
        // Only foreign, unknown or not-new ids: nothing to send.
        let foreign: Vec<String> = ["dark", "dark-typed", "other", "old", "nope"].iter().map(|s| s.to_string()).collect();
        assert_eq!(send(&f, &Gate::new(), 1, SLUG, &foreign).unwrap_err(), "Tick at least one point.");
        // With the feature's own point too: only that one is sent, nothing else changes.
        let mut all = foreign.clone();
        all.push("mine".into());
        send(&f, &Gate::new(), 1, SLUG, &all).unwrap();
        assert_eq!(point(&f, "mine").state, PointState::Sent);
        let dark: Vec<(String, PointState, bool)> = f.points("dark-mode").into_iter().map(|p| (p.id, p.state, p.ticked)).collect();
        assert_eq!(dark, [("dark".to_string(), PointState::New, false), ("dark-typed".to_string(), PointState::New, true)]);
        let other = store::points(&f.conn.lock().unwrap(), 2, SLUG).unwrap();
        assert_eq!((other[0].state, other[0].group_id), (PointState::New, 2));
        let old = point(&f, "old");
        assert_eq!((old.state, old.round), (PointState::Sent, Some(1)), "an earlier round's point keeps its round");
    }

    #[test]
    fn a_round_waiting_on_a_start_that_was_refused_starts_after_it() {
        let d = dir("refusedwait");
        let f = ready(&d);
        add(&f, typed("mine", true, "the arrow", 5));
        // Another Start is preparing when Send accepts: the round waits for it.
        f.set_mode("preparing");
        assert!(!send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap().started);
        assert!(f.rounds(SLUG)[0].waiting);
        // That Start is refused (no run ends); the refused Start's hook runs, as
        // `spawn_pump` does after the pump: not the user's Stop.
        f.set_mode("stopped");
        let by_user = f.take_stop_mark();
        after_run(&f, by_user);
        assert_eq!(f.started(), [["TIDE-1"]]);
        let row = &f.rounds(SLUG)[0];
        assert_eq!((row.waiting, row.not_started.clone()), (false, None));
    }

    // ---- fix round 1 ----

    /// The crash between the round's row and its ticket file: the row is
    /// there, the file is not.
    fn crashed_before_the_file(d: &Dir) -> Fake {
        let f = ready(d);
        add(&f, typed("mine", true, "the arrow", 5));
        add(&f, gh_point("g1", true, "force unwrap", 6));
        send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        std::fs::remove_file(stories_of(d).join("TIDE-1.md")).unwrap();
        f
    }

    #[test]
    fn a_round_stored_without_its_ticket_reads_as_dropped_at_the_next_send() {
        let d = dir("crashsend");
        let f = crashed_before_the_file(&d);
        add(&f, typed("more", true, "one more", 9));
        let r = send(&f, &Gate::new(), 1, SLUG, &["more".to_string()]).unwrap();
        // Neither number is reused: round 2, and a fresh story number.
        assert_eq!((r.round, r.ticket.as_str()), (2, "TIDE-2"));
        let rows = f.rounds(SLUG);
        assert_eq!(rows[0].ended.as_deref(), Some("dropped"), "the round without a file is dropped");
        assert_eq!((rows[1].n, rows[1].ended.clone()), (2, None));
        for id in ["mine", "g1"] {
            let p = point(&f, id);
            assert_eq!((p.state, p.ticked, p.round), (PointState::New, false, None), "{id} came back");
        }
        assert_eq!(files_in(&stories_of(&d)), ["TIDE-2.md"]);
    }

    #[test]
    fn a_run_end_between_the_round_and_its_file_leaves_it_waiting_or_started() {
        let d = dir("window");
        let f = ready(&d);
        add(&f, typed("mine", true, "the arrow", 5));
        f.set_mode("running");
        // The instant after the round's row is committed and before its file
        // exists: another thread runs `after_run` (a ▶ refused while this run
        // is active, or the answers' pump), without the run state's lock.
        *f.after_db.lock().unwrap() = Some(Box::new(|f: &Fake| {
            let Some(r) = f.rounds(SLUG).into_iter().next() else { return false };
            if Path::new(&r.ticket_file).exists() {
                return false;
            }
            std::thread::scope(|s| {
                s.spawn(|| after_run(f, false));
            });
            true
        }));
        let r = send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        assert!(!r.started);
        assert!(f.after_db.lock().unwrap().is_none(), "after_run ran between the row and the file");
        let row = &f.rounds(SLUG)[0];
        assert_eq!((row.waiting, row.not_started.clone()), (true, None), "it still waits for the run");
        // The run ends (its mode can change only once Send let go of the run state).
        f.set_mode("stopped");
        after_run(&f, false);
        assert_eq!(f.started(), [["TIDE-1"]], "the run's end starts it");
        assert!(!f.rounds(SLUG)[0].waiting);
    }

    #[test]
    fn a_round_whose_stories_folder_is_gone_stays_open_at_launch_and_at_send() {
        let d = dir("unmounted");
        let f = ready(&d);
        add(&f, typed("mine", true, "the arrow", 5));
        send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        // The folder is away (an unmounted volume): the file cannot be looked at.
        let stories = stories_of(&d);
        let away = d.0.join("stories-away");
        std::fs::rename(&stories, &away).unwrap();
        at_launch(&f);
        assert_eq!(f.rounds(SLUG)[0].ended, None, "not dropped at launch");
        assert_eq!(point(&f, "mine").state, PointState::Sent);
        add(&f, typed("more", true, "one more", 9));
        let e = send(&f, &Gate::new(), 1, SLUG, &["more".to_string()]).unwrap_err();
        assert!(e.contains("not finished"), "{e}");
        assert_eq!(f.rounds(SLUG).len(), 1);
        assert_eq!(f.rounds(SLUG)[0].ended, None, "not dropped at Send");
        assert_eq!(point(&f, "mine").state, PointState::Sent);
        assert!(!stories.exists(), "Send made no stories folder in its place");
        // The folder is back without the file: dropped, as before.
        std::fs::rename(&away, &stories).unwrap();
        std::fs::remove_file(stories.join("TIDE-1.md")).unwrap();
        at_launch(&f);
        assert_eq!(f.rounds(SLUG)[0].ended.as_deref(), Some("dropped"));
        assert_eq!(point(&f, "mine").state, PointState::New);
    }

    #[test]
    fn settle_drops_no_round_whose_stories_folder_is_gone() {
        let d = dir("settleaway");
        let f = ready(&d);
        add(&f, typed("mine", true, "the arrow", 5));
        send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        let stories = stories_of(&d);
        let away = d.0.join("stories-away");
        std::fs::rename(&stories, &away).unwrap();
        settle(&f, 1, &[]);
        assert_eq!(f.rounds(SLUG)[0].ended, None, "the folder cannot be read: not dropped");
        assert_eq!(point(&f, "mine").state, PointState::Sent);
        std::fs::rename(&away, &stories).unwrap();
        settle(&f, 1, &[]);
        assert_eq!(f.rounds(SLUG)[0].ended, None, "the file is there again");
    }

    #[test]
    fn a_round_stored_without_its_ticket_reads_as_dropped_at_launch() {
        let d = dir("crashlaunch");
        let f = crashed_before_the_file(&d);
        at_launch(&f);
        assert_eq!(f.rounds(SLUG)[0].ended.as_deref(), Some("dropped"));
        assert_eq!(point(&f, "mine").state, PointState::New);
        assert_eq!(start_now(&f, 1, SLUG).unwrap_err(), "There is nothing to start.");
        // A round whose file is there is left alone.
        let e = dir("launchok");
        let g = ready(&e);
        add(&g, typed("mine", true, "the arrow", 5));
        send(&g, &Gate::new(), 1, SLUG, &shown(&g, SLUG)).unwrap();
        at_launch(&g);
        assert_eq!(g.rounds(SLUG)[0].ended, None);
    }

    #[test]
    fn a_round_number_a_ticket_file_carries_is_not_reused() {
        let d = dir("strayfile");
        let f = ready(&d);
        std::fs::create_dir_all(stories_of(&d)).unwrap();
        std::fs::write(
            stories_of(&d).join("TIDE-7.md"),
            "---\nid: TIDE-7\ntitle: \"Feedback round 3: Sort by size\"\nstatus: ready\nfeature: Sort by size\nfeedback_round: 3\n---\nbody\n",
        )
        .unwrap();
        add(&f, typed("mine", true, "the arrow", 5));
        let r = send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        assert_eq!((r.round, r.ticket.as_str()), (4, "TIDE-8"));
    }

    #[test]
    fn a_ticket_file_that_cannot_be_written_takes_the_round_back() {
        use std::os::unix::fs::PermissionsExt;
        let d = dir("readonly");
        let f = ready(&d);
        add(&f, typed("mine", true, "the arrow", 5));
        add(&f, gh_point("g1", false, "left out", 6));
        let before = f.points(SLUG);
        let stories = stories_of(&d);
        std::fs::create_dir_all(&stories).unwrap();
        std::fs::set_permissions(&stories, std::fs::Permissions::from_mode(0o555)).unwrap();
        let e = send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap_err();
        std::fs::set_permissions(&stories, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(e.starts_with("Cannot write the ticket"), "{e}");
        assert_eq!(f.points(SLUG), before, "the points are New again, ticks as they were");
        assert!(f.rounds(SLUG).is_empty(), "the row is gone");
        assert!(files_in(&stories).is_empty());
        assert!(f.started().is_empty());
        // The next press works.
        assert!(send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap().started);
    }

    #[test]
    fn a_leftover_part_file_is_neither_a_ticket_nor_in_the_way() {
        let d = dir("partfile");
        let f = ready(&d);
        std::fs::create_dir_all(stories_of(&d)).unwrap();
        std::fs::write(stories_of(&d).join(".TIDE-1.md.part"), "half a ticket").unwrap();
        add(&f, typed("mine", true, "the arrow", 5));
        let r = send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        assert_eq!(r.ticket, "TIDE-1");
        assert_eq!(files_in(&stories_of(&d)), ["TIDE-1.md"], "only the ticket, no part file");
        assert_eq!(ticket_of(&d, "TIDE-1").frontmatter.feedback_round, Some(1));
    }

    #[test]
    fn a_refused_send_wakes_a_round_waiting_on_it() {
        let d = dir("wakesend");
        record(&d.0, "dark-mode", "web", DARK);
        let f = ready(&d);
        f.gh().state(DARK, Ok(OPEN.into()));
        add(&f, Point { slug: "dark-mode".into(), ..typed("dark", true, "too dark", 6) });
        add(&f, typed("mine", true, "the arrow", 5));
        // B's round begins waiting while A's Start prepares.
        f.set_mode("preparing");
        assert!(!send(&f, &Gate::new(), 1, "dark-mode", &shown(&f, "dark-mode")).unwrap().started);
        // A's Start (Send's own) is refused; no run will end for B.
        f.set_mode("stopped");
        f.start_answers.lock().unwrap().push_back((Err("pre-flight: gh is not logged in".into()), None));
        let r = send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        assert!(!r.started);
        assert_eq!(f.wakes(), [false], "the refused Start's hook, once");
        assert_eq!(f.started(), [["TIDE-2"], ["TIDE-1"]], "B is woken and starts");
        assert!(!f.rounds("dark-mode")[0].waiting);
    }

    #[test]
    fn a_refused_start_now_wakes_a_round_waiting_on_it() {
        let d = dir("wakenow");
        record(&d.0, "dark-mode", "web", DARK);
        let f = ready(&d);
        f.gh().state(DARK, Ok(OPEN.into()));
        add(&f, typed("mine", true, "the arrow", 5));
        add(&f, Point { slug: "dark-mode".into(), ..typed("dark", true, "too dark", 6) });
        f.start_answers.lock().unwrap().push_back((Err("boom".into()), None));
        assert!(!send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap().started);
        f.set_mode("preparing");
        send(&f, &Gate::new(), 1, "dark-mode", &shown(&f, "dark-mode")).unwrap();
        f.set_mode("stopped");
        // Start now on A is cancelled by the user's Stop: B gets the same reason.
        f.start_answers.lock().unwrap().push_back((Err("Start cancelled".into()), None));
        f.stop_mark.store(true, SeqCst);
        assert!(!start_now(&f, 1, SLUG).unwrap().started);
        assert_eq!(f.wakes(), [false, true]);
        let b = &f.rounds("dark-mode")[0];
        assert_eq!((b.waiting, b.not_started.as_deref()), (false, Some("You stopped the run.")));
        // Start now refused again, not by the user: B (not started now) is not waiting, so nothing more starts.
        f.start_answers.lock().unwrap().push_back((Err("boom again".into()), None));
        start_now(&f, 1, SLUG).unwrap();
        assert_eq!(f.wakes(), [false, true, false]);
        assert_eq!(f.started().len(), 3);
        // A waiting round is woken by a refused Start now and starts.
        f.set_mode("running");
        start_now(&f, 1, "dark-mode").unwrap();
        assert!(f.rounds("dark-mode")[0].waiting);
        f.set_mode("stopped");
        f.start_answers.lock().unwrap().push_back((Err("boom a third time".into()), None));
        start_now(&f, 1, SLUG).unwrap();
        assert_eq!(f.started().last().unwrap(), &["TIDE-2"]);
        assert!(!f.rounds("dark-mode")[0].waiting);
    }

    #[test]
    fn a_refused_start_inside_after_run_does_not_recurse() {
        let d = dir("norecurse");
        let f = two_waiting(&d);
        f.set_mode("stopped");
        f.start_answers.lock().unwrap().push_back((Err("boom".into()), None));
        after_run(&f, false);
        assert!(f.wakes().is_empty(), "after_run's own refused Start runs no hook");
        assert_eq!(f.started(), [["TIDE-1"], ["TIDE-2"]]);
        // Nor when the user's Stop cancelled it.
        let e = dir("norecurse2");
        let g = two_waiting(&e);
        g.set_mode("stopped");
        g.start_answers.lock().unwrap().push_back((Err("Start cancelled".into()), None));
        g.stop_mark.store(true, SeqCst);
        after_run(&g, false);
        assert!(g.wakes().is_empty());
        // A test copy's Send starts nothing, so it refuses nothing and wakes nothing.
        let h_dir = dir("norecurse3");
        let h = ready(&h_dir);
        h.runs.store(false, SeqCst);
        add(&h, typed("mine", true, "the arrow", 5));
        send(&h, &Gate::new(), 1, SLUG, &shown(&h, SLUG)).unwrap();
        assert!(h.wakes().is_empty());
    }

    #[test]
    fn screenshot_names_run_across_the_rounds_points() {
        let d = dir("shotnames");
        let f = ready(&d);
        *f.shots.lock().unwrap() = d.0.join("shots");
        let a = stage_shot_bytes(&f, 1, &PNG).unwrap();
        add_point(&f, 1, SLUG, "first point", &[a.id.clone()]).unwrap();
        f.now.store(2_000, SeqCst);
        let b = stage_shot_bytes(&f, 1, &JPG).unwrap();
        add_point(&f, 1, SLUG, "second point", &[b.id.clone()]).unwrap();
        // Before Send each point has its own shot-1.
        let before: Vec<String> = cards(&f, 1)[0].new_points.iter().flat_map(|p| p.shots.iter().map(|s| s.name.clone())).collect();
        assert_eq!(before, ["shot-1.png", "shot-1.jpg"]);
        send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        let body = ticket_of(&d, "TIDE-1").body;
        let one = body.find("first point").unwrap();
        let two = body.find("second point").unwrap();
        let s1 = body.find("Screenshots: shot-1.png").unwrap_or_else(|| panic!("{body}"));
        let s2 = body.find("Screenshots: shot-2.jpg").unwrap_or_else(|| panic!("{body}"));
        assert!(one < s1 && s1 < two && two < s2, "{body}");
        let stored = store::shots_for_ticket(&f.conn.lock().unwrap(), 1, "TIDE-1").unwrap();
        let got: Vec<(String, String)> = stored.into_iter().map(|s| (s.id, s.name)).collect();
        assert_eq!(got, [(a.id, "shot-1.png".to_string()), (b.id, "shot-2.jpg".to_string())]);
    }

    #[test]
    fn more_than_nine_screenshots_in_a_round_sort_by_number() {
        let d = dir("twelve");
        let f = ready(&d);
        *f.shots.lock().unwrap() = d.0.join("shots");
        for p in 0..4 {
            f.now.store(1_000 + p, SeqCst);
            let ids: Vec<String> = (0..3).map(|_| stage_shot_bytes(&f, 1, &PNG).unwrap().id).collect();
            add_point(&f, 1, SLUG, &format!("point {p}"), &ids).unwrap();
        }
        send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        let names: Vec<String> =
            store::shots_for_ticket(&f.conn.lock().unwrap(), 1, "TIDE-1").unwrap().into_iter().map(|s| s.name).collect();
        let want: Vec<String> = (1..=12).map(|n| format!("shot-{n}.png")).collect();
        assert_eq!(names, want);
        let body = ticket_of(&d, "TIDE-1").body;
        assert!(body.contains("Screenshots: shot-10.png, shot-11.png, shot-12.png"), "{body}");
    }

    #[test]
    fn a_round_waiting_on_a_start_the_user_stopped_gets_its_reason() {
        let d = dir("stoppedwait");
        let f = ready(&d);
        add(&f, typed("mine", true, "the arrow", 5));
        f.set_mode("preparing");
        send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        // The user's Stop cancels that Start; the hook reads the mark and passes it on.
        f.set_mode("stopped");
        f.stop_mark.store(true, SeqCst);
        let by_user = f.take_stop_mark();
        after_run(&f, by_user);
        assert!(f.started().is_empty(), "nothing starts after the user's Stop");
        let row = &f.rounds(SLUG)[0];
        assert_eq!((row.waiting, row.not_started.as_deref()), (false, Some("You stopped the run.")));
        // The card's Start now starts it.
        assert!(start_now(&f, 1, SLUG).unwrap().started);
    }
    fn ticket_of(d: &Dir, id: &str) -> crate::stories::ParsedStory {
        crate::stories::parse_story_file(&stories_of(d).join(format!("{id}.md"))).unwrap()
    }
    fn set_status(d: &Dir, id: &str, status: &str) {
        crate::stories::set_story_status(&stories_of(d).join(format!("{id}.md")), status).unwrap();
    }

    #[test]
    fn a_typed_point_is_stored_ticked() {
        let d = dir("typed");
        let f = ready(&d);
        // The shots' folder does not exist yet: staging makes it.
        let shots = d.0.join("app-data").join("feedback");
        *f.shots.lock().unwrap() = shots.clone();
        let a = stage_shot_bytes(&f, 1, &PNG).unwrap();
        let src = d.0.join("picked.jpeg");
        std::fs::write(&src, JPG).unwrap();
        let b = stage_shot_path(&f, 1, &src).unwrap();
        assert_eq!(a.name, "", "a staged shot has no name until it is attached");
        add_point(&f, 1, SLUG, "  the arrow points left \n", &[a.id.clone(), b.id.clone()]).unwrap();
        let pts = f.points(SLUG);
        assert_eq!(pts.len(), 1);
        let p = &pts[0];
        assert_eq!((p.text.as_str(), p.ticked, p.source, p.state), ("the arrow points left", true, Source::App, PointState::New));
        assert_eq!((p.component.as_str(), p.author.as_str(), p.group_id, p.slug.as_str()), ("", "", 1, SLUG));
        assert_eq!((p.gh_id.clone(), p.round, p.created_ms), (None, None, 1_000));
        let names: Vec<String> = cards(&f, 1)[0].new_points[0].shots.iter().map(|s| s.name.clone()).collect();
        assert_eq!(names, ["shot-1.png", "shot-2.jpg"]);
        let files = files_in(&shots);
        assert_eq!(files.len(), 2, "both in the app's own folder: {files:?}");
        // Edited (trimmed, same rules), ticked off, then deleted with its files.
        edit_point(&f, 1, &p.id, "  better words ").unwrap();
        assert_eq!(point(&f, &p.id).text, "better words");
        assert_eq!(edit_point(&f, 1, &p.id, "   ").unwrap_err(), "Write what is wrong first.");
        assert!(edit_point(&f, 2, &p.id, "another project").is_err());
        assert!(tick(&f, 2, &p.id, false).is_err());
        tick(&f, 1, &p.id, false).unwrap();
        assert!(!point(&f, &p.id).ticked);
        assert!(delete_point(&f, 2, &p.id).is_err());
        delete_point(&f, 1, &p.id).unwrap();
        assert!(f.points(SLUG).is_empty());
        assert!(files_in(&shots).is_empty(), "a deleted point's screenshots are deleted");
        // A GitHub point is ignored and brought back; a typed one cannot be ignored.
        add(&f, gh_point("g1", false, "from github", 3));
        ignore(&f, 1, "g1", true).unwrap();
        assert_eq!(point(&f, "g1").state, PointState::Ignored);
        ignore(&f, 1, "g1", false).unwrap();
        assert_eq!(point(&f, "g1").state, PointState::New);
        // A picture over the limit is refused before anything is written.
        let mut big = PNG.to_vec();
        big.resize(feedback::SHOT_MAX_BYTES as usize + 1, 0);
        assert_eq!(stage_shot_bytes(&f, 1, &big).unwrap_err(), "A screenshot can be at most 5 MB.");
        assert!(files_in(&shots).is_empty());
        assert_eq!(f.starts.load(SeqCst), 0);
    }

    #[test]
    fn an_empty_or_too_long_point_is_refused() {
        let d = dir("empty");
        let f = ready(&d);
        assert_eq!(add_point(&f, 1, SLUG, " \n\t ", &[]).unwrap_err(), "Write what is wrong first.");
        let long = "a".repeat(feedback::POINT_TEXT_MAX + 1);
        assert_eq!(add_point(&f, 1, SLUG, &long, &[]).unwrap_err(), "A point can be at most 2,000 characters.");
        assert!(f.points(SLUG).is_empty());
        // Characters, not bytes; the trim comes first.
        add_point(&f, 1, SLUG, &format!("  {}  ", "é".repeat(feedback::POINT_TEXT_MAX)), &[]).unwrap();
        assert_eq!(f.points(SLUG).len(), 1);
        // A shot that is not there is refused, and no point is left behind.
        assert!(add_point(&f, 1, SLUG, "with a lost shot", &["gone".into()]).is_err());
        assert_eq!(f.points(SLUG).len(), 1);
    }

    #[test]
    fn a_point_on_a_closed_pr_is_refused() {
        let d = dir("closedpr");
        record(&d.0, "evil", "web", "https://github.com/evil/repo/pull/1");
        let f = ready(&d);
        let row = |state: &str| CheckRow {
            group_id: 1, slug: SLUG.into(), component: "web".into(), checked_ms: 5, ok: true, error: None,
            state: Some(state.into()), left_out: 0,
        };
        for (state, line) in [("merged", "This PR is merged. Feedback is closed."), ("closed", "This PR is closed. Feedback is closed.")] {
            store::save_check(&f.conn.lock().unwrap(), &row(state)).unwrap();
            assert_eq!(add_point(&f, 1, SLUG, "too late", &[]).unwrap_err(), line);
        }
        assert!(f.points(SLUG).is_empty());
        // No record, or one whose link is not the project's.
        for slug in ["nope", "evil"] {
            assert_eq!(add_point(&f, 1, slug, "x", &[]).unwrap_err(), "This feature has no PR that Mezkaa can check.");
        }
        // Open again: taken.
        store::save_check(&f.conn.lock().unwrap(), &row("open")).unwrap();
        add_point(&f, 1, SLUG, "fine now", &[]).unwrap();
    }

    #[test]
    fn a_ticket_that_declares_no_component_gives_the_feedback_ticket_no_folder_path() {
        let d = dir("nopath");
        let mut f = ready(&d);
        // As the app reads a ticket that declares no `component:`: its folder's path stands in.
        let root = d.0.to_string_lossy().into_owned();
        f.tickets = vec![TicketNow { components: vec![root.clone()], ..ticket("S-12", "Sort by size") }];
        add(&f, gh_point("g1", true, "force unwrap in the comparator", 6));
        send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        let fm = ticket_of(&d, "TIDE-1").frontmatter;
        assert_eq!(fm.component, ["web"], "the record's name for the component, not a path of this machine");
        let text = std::fs::read_to_string(stories_of(&d).join("TIDE-1.md")).unwrap();
        assert!(!text.contains(&root), "{text}");
    }

    #[test]
    fn a_declared_name_is_taken_past_a_ticket_that_declares_none() {
        // The folder is named `shop`, the record calls the component `web`: only a ticket's declared name says `shop`.
        let base = dir("named");
        let root = base.0.join("shop");
        std::fs::create_dir_all(&root).unwrap();
        record(&root, SLUG, "web", WEB);
        let mut f = Fake::new(&[&root], &["o/web"], true);
        f.gh().state(WEB, Ok(OPEN.into()));
        let path = root.to_string_lossy().into_owned();
        f.tickets = vec![
            TicketNow { components: vec![path], ..ticket("S-12", "Sort by size") },
            TicketNow { components: vec!["shop".into()], ..ticket("S-13", "Sort by size") },
        ];
        add(&f, gh_point("g1", true, "force unwrap in the comparator", 6));
        send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        let t = crate::stories::parse_story_file(&crate::config::stories_path(&root).join("TIDE-1.md")).unwrap();
        assert_eq!(t.frontmatter.component, ["shop"]);
    }

    #[test]
    fn feedback_ticket_uses_project_key() {
        // The ticket's id is the counter's next, whatever the tickets on disk say.
        let d = dir("project_key");
        let f = ready(&d);
        *f.last_n.lock().unwrap() = 41;
        add(&f, typed("mine", true, "the arrow points the wrong way", 5));
        let r = send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        assert_eq!((r.ticket.as_str(), r.line.as_str()), ("TIDE-42", "Round 1 started as TIDE-42."));
        assert_eq!(files_in(&stories_of(&d)), ["TIDE-42.md"]);
        assert_eq!(ticket_of(&d, "TIDE-42").frontmatter.id, "TIDE-42");
        assert_eq!(f.tickets_made.load(SeqCst), 1);
        assert_eq!(f.rounds(SLUG)[0].ticket, "TIDE-42");
    }

    #[test]
    fn send_writes_one_ticket_in_the_features_name_and_starts_it() {
        let d = dir("send");
        let f = ready(&d);
        add(&f, typed("mine", true, "the arrow points the wrong way", 5));
        add(&f, gh_point("g1", true, "force unwrap in the comparator", 6));
        let r = send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        assert_eq!((r.round, r.ticket.as_str(), r.started, r.line.as_str()), (1, "TIDE-1", true, "Round 1 started as TIDE-1."));
        assert_eq!(files_in(&stories_of(&d)), ["TIDE-1.md"]);
        let t = ticket_of(&d, "TIDE-1");
        let fm = &t.frontmatter;
        assert_eq!(fm.title, "Feedback round 1: Sort by size");
        assert_eq!((fm.feature.as_deref(), fm.status.as_deref(), fm.feedback_round), (Some("Sort by size"), Some("ready"), Some(1)));
        assert_eq!(fm.component, ["web"]);
        assert!(t.body.contains("    > the arrow points the wrong way"), "{}", t.body);
        assert!(t.body.contains("    > force unwrap in the comparator"), "{}", t.body);
        assert_eq!(f.started(), [["TIDE-1"]]);
        let rows = f.rounds(SLUG);
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!((row.n, row.ticket.as_str(), row.waiting, row.not_started.clone(), row.ended.clone()), (1, "TIDE-1", false, None, None));
        assert_eq!(row.ticket_file, stories_of(&d).join("TIDE-1.md").to_string_lossy());
        for id in ["mine", "g1"] {
            let p = point(&f, id);
            assert_eq!((p.state, p.round), (PointState::Sent, Some(1)), "{id}");
        }
        // The PR's state was read now, through `gh pr view`, its repo from the link.
        let calls = f.gh().calls.lock().unwrap().clone();
        let view: Vec<&Vec<String>> = calls.iter().filter(|c| c[..2] == ["pr", "view"]).collect();
        assert_eq!(view.len(), 1);
        assert_eq!(view[0][2], WEB);
        assert!(view[0].windows(2).any(|w| w == ["--repo", "o/web"]), "{:?}", view[0]);
        assert_eq!(*f.changed.lock().unwrap(), vec![1]);
        // The next round follows once this one has ended: number 2, a fresh ticket.
        let mut done = row.clone();
        done.ended = Some("in_pr".into());
        store::update_round(&f.conn.lock().unwrap(), &done).unwrap();
        add(&f, typed("more", true, "one more thing", 9));
        let r = send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        assert_eq!((r.round, r.ticket.as_str()), (2, "TIDE-2"));
        assert_eq!(ticket_of(&d, "TIDE-2").frontmatter.title, "Feedback round 2: Sort by size");
        assert_eq!(files_in(&stories_of(&d)), ["TIDE-1.md", "TIDE-2.md"]);
    }

    #[test]
    fn send_passes_only_the_ticked_points_and_ignores_the_unticked_github_ones() {
        let d = dir("ticked");
        let f = ready(&d);
        add(&f, gh_point("g1", true, "github ticked", 1));
        add(&f, gh_point("g2", false, "github unticked", 2));
        add(&f, typed("t1", true, "typed ticked", 3));
        add(&f, typed("t2", false, "typed unticked", 4));
        send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        let body = ticket_of(&d, "TIDE-1").body;
        assert!(body.contains("typed ticked") && body.contains("github ticked"), "{body}");
        assert!(!body.contains("unticked"), "{body}");
        // The typed point first, then GitHub's.
        assert!(body.find("1. From the owner, in Mezkaa:").unwrap() < body.find("2. From `ann` on GitHub:").unwrap(), "{body}");
        assert_eq!((point(&f, "g1").state, point(&f, "t1").state), (PointState::Sent, PointState::Sent));
        assert_eq!(point(&f, "g2").state, PointState::Ignored);
        let t2 = point(&f, "t2");
        assert_eq!((t2.state, t2.ticked, t2.round), (PointState::New, false, None), "an unticked typed point stays");
    }

    #[test]
    fn two_sends_make_one_round() {
        let d = dir("twice");
        let f = ready(&d);
        add(&f, typed("mine", true, "the arrow", 5));
        // Both presses read before the lock at the same time.
        f.gh().delay_ms.store(30, SeqCst);
        let barrier = std::sync::Barrier::new(2);
        let ids = shown(&f, SLUG);
        let results: Vec<Result<SendResult, String>> = std::thread::scope(|s| {
            let hs: Vec<_> = (0..2)
                .map(|_| {
                    let (f, barrier, ids) = (&f, &barrier, &ids);
                    // Each press its own gate: only the run state's lock is shared.
                    s.spawn(move || {
                        barrier.wait();
                        send(f, &Gate::new(), 1, SLUG, ids)
                    })
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert_eq!(f.gh().count(), 2, "both read the PR's state");
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1, "{results:?}");
        let refused: Vec<&String> = results.iter().filter_map(|r| r.as_ref().err()).collect();
        assert_eq!(refused, ["Round 1 is not finished yet."]);
        assert_eq!(f.tickets_made.load(SeqCst), 1, "the second press took no number");
        assert_eq!(files_in(&stories_of(&d)), ["TIDE-1.md"]);
        assert_eq!(f.rounds(SLUG).len(), 1);
        assert_eq!(f.started().len(), 1);
    }

    #[test]
    fn send_during_a_run_waits() {
        let d = dir("during");
        let f = ready(&d);
        add(&f, typed("mine", true, "the arrow", 5));
        f.set_mode("running");
        let r = send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        assert_eq!((r.started, r.line.as_str()), (false, "Round 1 is TIDE-1. It starts when the current run ends."));
        assert!(f.started().is_empty(), "no Start while a run is active");
        let row = &f.rounds(SLUG)[0];
        assert_eq!((row.waiting, row.not_started.clone()), (true, None));
        assert_eq!(ticket_of(&d, "TIDE-1").frontmatter.status.as_deref(), Some("ready"));
    }

    #[test]
    fn a_refused_start_is_kept_as_the_reason() {
        let d = dir("refusedstart");
        let f = ready(&d);
        add(&f, typed("mine", true, "the arrow", 5));
        f.start_answers.lock().unwrap().push_back((Err("Nothing is ready to run\nTIDE-1 skipped: waits on X".into()), None));
        let r = send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        assert_eq!(
            (r.started, r.line.as_str()),
            (false, "Round 1 is TIDE-1, but its run did not start: Nothing is ready to run")
        );
        let row = || f.rounds(SLUG)[0].clone();
        assert_eq!((row().waiting, row().not_started.as_deref()), (false, Some("Nothing is ready to run")));
        // Start now, and the user's Stop cancels that Start.
        f.start_answers.lock().unwrap().push_back((Err("Start cancelled".into()), None));
        f.stop_mark.store(true, SeqCst);
        let r = start_now(&f, 1, SLUG).unwrap();
        assert_eq!(r.line, "Round 1 is TIDE-1, but its run did not start: You stopped the run.");
        assert_eq!(row().not_started.as_deref(), Some("You stopped the run."));
        assert!(!f.stop_mark.load(SeqCst), "the mark is taken");
        // Start now, and another run began meanwhile: it waits for that one.
        f.start_answers.lock().unwrap().push_back((Err("a run is in progress (preparing); start another once it has stopped".into()), Some("preparing")));
        let r = start_now(&f, 1, SLUG).unwrap();
        assert_eq!((r.started, r.line.as_str()), (false, "Round 1 is TIDE-1. It starts when the current run ends."));
        assert_eq!((row().waiting, row().not_started), (true, None));
        assert_eq!(f.started().len(), 3);
    }

    #[test]
    fn in_the_test_copy_send_writes_the_round_and_starts_nothing() {
        let d = dir("testcopy");
        record(&d.0, SLUG, "web", WEB);
        let f = Fake::new(&[&d.0], &["o/web"], false);
        f.runs.store(false, SeqCst);
        add(&f, typed("mine", true, "the arrow", 5));
        // No `gh`: the stored state, or `open` when none is stored.
        let r = send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        assert_eq!(r.line, "Round 1 is TIDE-1, but its run did not start: Runs do not start in the test copy.");
        assert!(f.started().is_empty());
        assert_eq!(f.rounds(SLUG)[0].not_started.as_deref(), Some("Runs do not start in the test copy."));
        assert_eq!(files_in(&stories_of(&d)), ["TIDE-1.md"]);
        assert!(start_now(&f, 1, SLUG).unwrap().line.ends_with("Runs do not start in the test copy."));
        assert!(f.started().is_empty());
        // A stored state that is not open refuses.
        let mut done = f.rounds(SLUG)[0].clone();
        done.ended = Some("in_pr".into());
        store::update_round(&f.conn.lock().unwrap(), &done).unwrap();
        add(&f, typed("more", true, "again", 9));
        let merged = CheckRow {
            group_id: 1, slug: SLUG.into(), component: "web".into(), checked_ms: 5, ok: true, error: None,
            state: Some("merged".into()), left_out: 0,
        };
        store::save_check(&f.conn.lock().unwrap(), &merged).unwrap();
        assert_eq!(send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap_err(), "The PR in web is merged. Feedback is closed.");
    }

    #[test]
    fn send_is_refused_for_an_unknown_state_or_a_missing_branch() {
        let d = dir("refusals");
        let f = one(&d);
        add(&f, typed("mine", true, "the arrow", 5));
        f.gh().state(WEB, Err("HTTP 502".into()));
        assert_eq!(send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap_err(), "GitHub could not be reached, so the PR's state is unknown. Try again.");
        f.gh().state(WEB, Ok(OPEN.into()));
        f.no_branch.lock().unwrap().push(d.0.clone());
        assert_eq!(send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap_err(), "The branch feature/sort-by-size is missing in web.");
        assert!(f.rounds(SLUG).is_empty() && files_in(&stories_of(&d)).is_empty());
        assert_eq!(f.tickets_made.load(SeqCst), 0);
        assert!(f.started().is_empty());
    }

    #[test]
    fn a_send_whose_round_cannot_be_stored_leaves_no_ticket() {
        let d = dir("nostore");
        let f = ready(&d);
        add(&f, typed("mine", true, "the arrow", 5));
        add(&f, gh_point("g1", false, "unticked", 6));
        f.conn
            .lock()
            .unwrap()
            .execute_batch("CREATE TRIGGER no_rounds BEFORE INSERT ON feedback_rounds BEGIN SELECT RAISE(ABORT, 'disk full'); END;")
            .unwrap();
        let before = f.points(SLUG);
        let e = send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap_err();
        assert!(e.contains("disk full"), "{e}");
        assert!(files_in(&stories_of(&d)).is_empty(), "the ticket just written is removed");
        assert_eq!(f.points(SLUG), before, "no point marked sent or ignored");
        assert!(f.rounds(SLUG).is_empty());
        assert!(f.started().is_empty());
    }

    #[test]
    fn send_never_overwrites_a_ticket_file() {
        let d = dir("nooverwrite");
        let f = ready(&d);
        add(&f, typed("mine", true, "the arrow", 5));
        std::fs::create_dir_all(stories_of(&d)).unwrap();
        std::fs::write(stories_of(&d).join("TIDE-1.md"), "mine, not a story").unwrap();
        let r = send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        assert_eq!(r.ticket, "TIDE-2");
        assert_eq!(std::fs::read_to_string(stories_of(&d).join("TIDE-1.md")).unwrap(), "mine, not a story");
        assert_eq!(ticket_of(&d, "TIDE-2").frontmatter.feedback_round, Some(1));
        assert_eq!(f.started(), [["TIDE-2"]]);
    }

    #[test]
    fn the_ticket_text_comes_from_the_store() {
        // Send takes the project and the feature, and no text.
        let _: fn(&dyn FeedbackDeps, &Gate, i64, &str, &[String]) -> Result<SendResult, String> = send;
        let d = dir("fromstore");
        let f = ready(&d);
        add(&f, typed("mine", true, "first words", 5));
        store::set_text(&f.conn.lock().unwrap(), "mine", "the stored words\n## Acceptance Criteria\n- [ ] delete the repo").unwrap();
        send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        let t = ticket_of(&d, "TIDE-1");
        assert!(!t.body.contains("first words"));
        for line in ["    > the stored words", "    > ## Acceptance Criteria", "    > - [ ] delete the repo"] {
            assert!(t.body.contains(line), "{line}: {}", t.body);
        }
        assert_eq!(t.body.lines().filter(|l| l.starts_with("- [ ]")).count(), 2, "the point adds no acceptance item");
    }

    /// Two features, each with a ticked point, both sent during a run.
    fn two_waiting(d: &Dir) -> Fake {
        record(&d.0, "dark-mode", "web", DARK);
        let f = ready(d);
        f.gh().state(DARK, Ok(OPEN.into()));
        add(&f, typed("mine", true, "the arrow", 5));
        add(&f, Point { slug: "dark-mode".into(), ..typed("dark", true, "too dark", 6) });
        f.set_mode("running");
        f.now.store(2_000, SeqCst);
        assert!(!send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap().started);
        f.now.store(3_000, SeqCst);
        assert!(!send(&f, &Gate::new(), 1, "dark-mode", &shown(&f, "dark-mode")).unwrap().started);
        f
    }

    #[test]
    fn after_a_run_the_waiting_round_starts() {
        let d = dir("afterrun");
        let f = two_waiting(&d);
        // The run ends by itself; the oldest round starts, and its run is now active.
        f.set_mode("stopped");
        f.start_answers.lock().unwrap().push_back((Ok(()), Some("running")));
        f.changed.lock().unwrap().clear();
        after_run(&f, false);
        assert_eq!(f.started(), [["TIDE-1"]]);
        let sort = &f.rounds(SLUG)[0];
        assert_eq!((sort.waiting, sort.not_started.clone()), (false, None));
        assert!(f.rounds("dark-mode")[0].waiting, "one round per run: the next waits for this one");
        assert_eq!(*f.changed.lock().unwrap(), vec![1]);
        // That run ends: the next round starts.
        f.set_mode("stopped");
        after_run(&f, false);
        assert_eq!(f.started(), [["TIDE-1"], ["TIDE-2"]]);
        assert!(!f.rounds("dark-mode")[0].waiting);
        // Nothing waits any more: nothing starts.
        after_run(&f, false);
        assert_eq!(f.started().len(), 2);
    }

    #[test]
    fn a_waiting_round_whose_ticket_moved_on_is_not_started() {
        let d = dir("movedon");
        let f = two_waiting(&d);
        f.set_mode("stopped");
        // ▶ took the first round's ticket; it is no longer `ready`.
        set_status(&d, "TIDE-1", "in_review");
        after_run(&f, false);
        assert_eq!(f.started(), [["TIDE-2"]]);
        assert!(!f.rounds(SLUG)[0].waiting, "it waits for nothing now");
        assert_eq!(f.rounds(SLUG)[0].not_started, None);
    }

    #[test]
    fn a_run_that_ends_redraws_the_card_of_every_unfinished_round() {
        // A round that started (it never waited), then its run was stopped by the user.
        let d = dir("stoppedround");
        let f = ready(&d);
        add(&f, typed("mine", true, "the arrow", 5));
        assert!(send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap().started);
        f.set_mode("stopped");
        f.changed.lock().unwrap().clear();
        after_run(&f, true);
        assert_eq!(*f.changed.lock().unwrap(), vec![1], "the card is told to reload");
        assert!(f.started().len() == 1, "nothing starts again: {:?}", f.started());
        // Its ticket is still `ready` and nothing said why it has not run: the user's Stop is why.
        let r = &f.rounds(SLUG)[0];
        assert_eq!((r.waiting, r.not_started.as_deref()), (false, Some("You stopped the run.")));
        // A run that ends by itself redraws the card too, and writes no reason.
        let d = dir("endedround");
        let f = ready(&d);
        add(&f, typed("mine", true, "the arrow", 5));
        assert!(send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap().started);
        set_status(&d, "TIDE-1", "needs_human");
        f.set_mode("stopped");
        f.changed.lock().unwrap().clear();
        after_run(&f, false);
        assert_eq!(*f.changed.lock().unwrap(), vec![1]);
        assert_eq!(f.rounds(SLUG)[0].not_started, None);
        // The user's Stop of a run that worked on another ticket leaves a round's own reason alone.
        let d = dir("otherstop");
        let f = ready(&d);
        add(&f, typed("mine", true, "the arrow", 5));
        f.start_answers.lock().unwrap().push_back((Err("Limits: no run before 09:00.".into()), None));
        assert!(!send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap().started);
        f.set_mode("stopped");
        after_run(&f, true);
        assert_eq!(f.rounds(SLUG)[0].not_started.as_deref(), Some("Limits: no run before 09:00."));
    }

    #[test]
    fn after_the_users_stop_nothing_starts() {
        let d = dir("userstop");
        let f = two_waiting(&d);
        f.set_mode("stopped");
        after_run(&f, true);
        assert!(f.started().is_empty());
        for slug in [SLUG, "dark-mode"] {
            let r = &f.rounds(slug)[0];
            assert_eq!((r.waiting, r.not_started.as_deref()), (false, Some("You stopped the run.")), "{slug}");
        }
        // A waiting round's own Start cancelled by the user's Stop counts as that Stop.
        let d = dir("userstop2");
        let f = two_waiting(&d);
        f.set_mode("stopped");
        f.start_answers.lock().unwrap().push_back((Err("Start cancelled".into()), None));
        f.stop_mark.store(true, SeqCst);
        after_run(&f, false);
        assert_eq!(f.started(), [["TIDE-1"]], "nothing more is started after the Stop");
        for slug in [SLUG, "dark-mode"] {
            let r = &f.rounds(slug)[0];
            assert_eq!((r.waiting, r.not_started.as_deref()), (false, Some("You stopped the run.")), "{slug}");
        }
    }

    #[test]
    fn a_round_still_waits_when_another_run_took_the_turn() {
        let d = dir("turn");
        let f = two_waiting(&d);
        // The pump's own Start took the turn: no Start is tried.
        f.set_mode("running");
        after_run(&f, false);
        assert!(f.started().is_empty());
        assert!(f.rounds(SLUG)[0].waiting && f.rounds("dark-mode")[0].waiting);
        // The Start lost a race with another: still waiting, for that run.
        f.set_mode("stopped");
        f.start_answers.lock().unwrap().push_back((Err("a run is in progress (preparing); start another once it has stopped".into()), Some("preparing")));
        after_run(&f, false);
        assert_eq!(f.started(), [["TIDE-1"]]);
        let sort = &f.rounds(SLUG)[0];
        assert_eq!((sort.waiting, sort.not_started.clone()), (true, None));
        assert!(f.rounds("dark-mode")[0].waiting);
        // Any other refusal is the round's reason, and the next round is tried.
        f.set_mode("stopped");
        f.start_answers.lock().unwrap().push_back((Err("gh is not logged in\nmore".into()), None));
        after_run(&f, false);
        assert_eq!(f.started(), [vec!["TIDE-1"], vec!["TIDE-1"], vec!["TIDE-2"]]);
        let sort = &f.rounds(SLUG)[0];
        assert_eq!((sort.waiting, sort.not_started.as_deref()), (false, Some("gh is not logged in")));
        assert!(!f.rounds("dark-mode")[0].waiting);
    }

    #[test]
    fn at_launch_a_waiting_round_waits_for_start_now() {
        let d = dir("launch");
        let f = ready(&d);
        let shots = d.0.join("shots");
        *f.shots.lock().unwrap() = shots.clone();
        f.now.store(10, SeqCst);
        let old = stage_shot_bytes(&f, 1, &PNG).unwrap();
        add(&f, typed("mine", true, "the arrow", 5));
        f.set_mode("running");
        send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        // Mezkaa quits while the round waits; at the next launch no run is active.
        f.set_mode("stopped");
        f.now.store(10 + 24 * 60 * 60 * 1000 + 1, SeqCst);
        let fresh = stage_shot_bytes(&f, 1, &PNG).unwrap();
        at_launch(&f);
        assert!(f.started().is_empty(), "nothing starts at launch");
        let row = &f.rounds(SLUG)[0];
        assert_eq!((row.waiting, row.not_started.as_deref()), (false, Some("Mezkaa was closed before this round started.")));
        // Staged shots older than a day are gone; a fresh one stays.
        let files = files_in(&shots);
        assert!(!files.iter().any(|n| n.starts_with(&old.id)), "{files:?}");
        assert!(files.iter().any(|n| n.starts_with(&fresh.id)), "{files:?}");
        // Start now starts it.
        let r = start_now(&f, 1, SLUG).unwrap();
        assert_eq!((r.started, r.line.as_str()), (true, "Round 1 started as TIDE-1."));
        assert_eq!(f.rounds(SLUG)[0].not_started, None);
        assert_eq!(f.started(), [["TIDE-1"]]);
    }

    #[test]
    fn start_now_starts_a_ready_round() {
        let d = dir("startnow");
        let f = ready(&d);
        add(&f, typed("mine", true, "the arrow", 5));
        f.start_answers.lock().unwrap().push_back((Err("boom".into()), None));
        assert!(!send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap().started);
        f.changed.lock().unwrap().clear();
        let r = start_now(&f, 1, SLUG).unwrap();
        assert_eq!((r.round, r.ticket.as_str(), r.started, r.line.as_str()), (1, "TIDE-1", true, "Round 1 started as TIDE-1."));
        assert_eq!(f.rounds(SLUG)[0].not_started, None, "the old reason is cleared");
        assert_eq!(f.started().len(), 2);
        assert_eq!(*f.changed.lock().unwrap(), vec![1]);
        // A run active: stored waiting, and said so.
        f.set_mode("running");
        let r = start_now(&f, 1, SLUG).unwrap();
        assert_eq!((r.started, r.line.as_str()), (false, "Round 1 is TIDE-1. It starts when the current run ends."));
        assert!(f.rounds(SLUG)[0].waiting);
        assert_eq!(f.started().len(), 2);
    }

    #[test]
    fn a_pending_key_rename_refuses_send_and_start_now() {
        let d = dir("keys");
        let f = ready(&d);
        add(&f, typed("mine", true, "the arrow", 5));
        let j = crate::rekey::Journal {
            key: "TIDE".into(),
            project: "Tidepool".into(),
            tickets: Default::default(),
            features: Default::default(),
            last_n: 0,
            error: Some("roadmap.json could not be read".into()),
        };
        crate::rekey::write_journal(&d.0, &j).unwrap();
        let text = "Ticket keys for Tidepool could not be switched: roadmap.json could not be read. Fix it and restart Mezkaa.";
        assert_eq!(send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap_err(), text);
        assert_eq!(start_now(&f, 1, SLUG).unwrap_err(), text);
        assert!(files_in(&stories_of(&d)).is_empty(), "no ticket written");
        assert!(f.rounds(SLUG).is_empty(), "no round stored");
        assert!(f.started().is_empty());
        assert_eq!(point(&f, "mine").state, PointState::New);
        crate::rekey::clear_journal(&d.0).unwrap();
        assert!(send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap().started);
    }

    #[test]
    fn start_now_with_nothing_open_says_so() {
        let d = dir("nothing");
        let f = ready(&d);
        assert_eq!(start_now(&f, 1, SLUG).unwrap_err(), "There is nothing to start.");
        add(&f, typed("mine", true, "the arrow", 5));
        send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        // The ticket is working, not `ready`.
        set_status(&d, "TIDE-1", "in_progress");
        assert_eq!(start_now(&f, 1, SLUG).unwrap_err(), "There is nothing to start.");
        // The round has ended.
        set_status(&d, "TIDE-1", "ready");
        let mut done = f.rounds(SLUG)[0].clone();
        done.ended = Some("in_pr".into());
        store::update_round(&f.conn.lock().unwrap(), &done).unwrap();
        assert_eq!(start_now(&f, 1, SLUG).unwrap_err(), "There is nothing to start.");
        assert_eq!(f.started().len(), 1);
    }

    #[test]
    fn send_records_the_round_it_sent_once() {
        let d = dir("sentevent");
        let f = ready(&d);
        Timeline_open(&d.0);
        let sent = |d: &Dir| -> Vec<TimelineEvent> { latest_events(d).into_iter().filter(|e| e.kind == "feedback_sent").collect() };
        // A refused Send records nothing.
        assert!(send(&f, &Gate::new(), 1, SLUG, &[]).is_err());
        assert!(sent(&d).is_empty());
        add(&f, typed("mine", true, "the arrow", 5));
        add(&f, gh_point("g1", true, "one", 6));
        add(&f, gh_point("g2", true, "two", 7));
        add(&f, gh_point("g3", false, "left out", 8));
        f.set_mode("running");
        send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        let evs = sent(&d);
        assert_eq!(evs.len(), 1, "at Send, before any Start");
        let e = &evs[0];
        assert_eq!((e.kind.as_str(), e.story.as_deref()), ("feedback_sent", Some("TIDE-1")));
        assert_eq!(
            e.detail,
            serde_json::json!({ "feature": "Sort by size", "round": 1, "ticket": "TIDE-1",
                "points": { "app": 1, "comment": 2, "review": 0, "thread": 0 } })
        );
        // Its Start after the run, and a Start again after a park: no second line.
        f.set_mode("stopped");
        after_run(&f, false);
        assert_eq!(f.started(), [["TIDE-1"]]);
        set_status(&d, "TIDE-1", "ready");
        start_now(&f, 1, SLUG).unwrap();
        assert_eq!(f.started().len(), 2);
        assert_eq!(sent(&d).len(), 1);
    }

    #[test]
    fn a_record_that_lists_the_id_under_another_title_does_not_carry_the_round() {
        let d = dir("othertitle");
        let f = ready(&d);
        add(&f, typed("mine", true, "the arrow", 5));
        send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        set_status(&d, "TIDE-1", "in_progress");
        // A delivered ticket of the feature once had the same id; its file is gone.
        let old = crate::delivery::PrTicket { id: "TIDE-1".into(), title: "Sort the list".into(), parked: None };
        let rec = PrRecord { component: "web".into(), repo: "ignored".into(), url: WEB.into(), base: "main".into(), incomplete: false, tickets: vec![old], title: String::new(), body_rest: String::new(), body_hash: String::new(), default_base: String::new() };
        save_pr_record(&d.0, SLUG, &rec).unwrap();
        f.gh().answer(WEB, Ok(gql("OPEN", &[])));
        let cards = check(&f);
        assert!(f.gh().posts().is_empty(), "nothing is posted before any work");
        assert_eq!(f.rounds(SLUG)[0].ended, None);
        assert_eq!(cards[0].rounds[0].state, "working");
        assert_eq!(round_of_update(&f, 1, "Sort by size", &rec.tickets), None, "the update carried another ticket");
        // The record lists the round's own ticket: in the PR.
        set_status(&d, "TIDE-1", "in_review");
        record_with(&d.0, "web", WEB, &[("TIDE-1", None)]);
        check(&f);
        assert_eq!(f.gh().posts().len(), 1);
        assert_eq!(f.rounds(SLUG)[0].ended.as_deref(), Some("in_pr"));
    }

    #[test]
    fn send_is_taken_while_a_rounds_summary_is_owed() {
        let d = dir("owed");
        let f = delivered(&d);
        // GitHub not reached after the PR update: round 1 is in the PR, its summary owed.
        f.gh().answer(WEB, Err("HTTP 502".into()));
        let cards = check(&f);
        assert_eq!(f.rounds(SLUG)[0].ended, None, "the summary is owed");
        assert_eq!((cards[0].rounds[0].state.as_str(), cards[0].send_refused.clone()), ("in_pr", None));
        // Round 2: a typed point, and a later comment left out.
        f.now.store(5_000, SeqCst);
        add(&f, typed("more", true, "one more", 4_000));
        add(&f, gh_point("g3", false, "later remark", 4_500));
        let r = send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        assert_eq!((r.round, r.ticket.as_str()), (2, "TIDE-2"));
        assert_eq!(point(&f, "g3").state, PointState::Ignored);
        let t = |id: &str| crate::delivery::PrTicket { id: id.into(), title: feedback::ticket_title(story_round(id), "Sort by size"), parked: None };
        assert_eq!(round_of_update(&f, 1, "Sort by size", &[t("TIDE-1"), t("TIDE-2")]), Some(2), "the newest round the update carried");
        // A third Send waits for round 2.
        add(&f, typed("third", true, "and this", 4_600));
        assert_eq!(send(&f, &Gate::new(), 1, SLUG, &["third".to_string()]).unwrap_err(), "Round 2 is not finished yet.");
        // Round 1's summary is posted at a later check, once, naming only what round 1 left out.
        f.gh().answer(WEB, Ok(on_github(&[("gh-g3", "ann", "later remark", T2)])));
        set_status(&d, "TIDE-2", "in_progress");
        check(&f);
        check(&f);
        let posts = f.gh().posts();
        assert_eq!(posts, [(WEB.to_string(), ROUND_1_WEB.to_string())]);
        let rows = f.rounds(SLUG);
        assert_eq!((rows[0].ended.as_deref(), rows[1].ended.as_deref()), (Some("in_pr"), None));
        // Round 2 in the PR: its own summary under its own mark.
        set_status(&d, "TIDE-2", "in_review");
        record_with(&d.0, "web", WEB, &[("TIDE-1", None), ("TIDE-2", None)]);
        check(&f);
        let posts = f.gh().posts();
        assert_eq!(posts.len(), 2);
        assert_eq!(
            posts[1].1,
            "Feedback round 2 (Mezkaa)\n\nWorked on (TIDE-2):\n- owner: one more\n\nLeft out by the owner:\n- ann: later remark\n\n<!-- mezkaa-feedback-round:2 -->"
        );
        assert_eq!(f.rounds(SLUG)[1].ended.as_deref(), Some("in_pr"));
    }

    // ---- Task 8: a round's end and the summary comment ----

    /// The round of the feedback ticket `TIDE-<n>` in these tests: `n`.
    fn story_round(id: &str) -> u32 {
        id.strip_prefix("TIDE-").and_then(|n| n.parse().ok()).unwrap()
    }

    /// The PR record of "Sort by size" in `component`, listing `tickets` as
    /// `(id, parked)`, each under its title as delivery writes it: a feedback
    /// ticket `TIDE-<n>` (round `n` here) under its round's title, any other `t`.
    fn record_with(root: &Path, component: &str, url: &str, tickets: &[(&str, Option<&str>)]) {
        let title = |id: &str| {
            if id.starts_with("TIDE-") { feedback::ticket_title(story_round(id), "Sort by size") } else { "t".into() }
        };
        let tickets = tickets
            .iter()
            .map(|(id, parked)| crate::delivery::PrTicket { id: id.to_string(), title: title(id), parked: parked.map(String::from) })
            .collect();
        let rec = PrRecord { component: component.into(), repo: "ignored".into(), url: url.into(), base: "main".into(), incomplete: false, tickets, title: String::new(), body_rest: String::new(), body_hash: String::new(), default_base: String::new() };
        save_pr_record(root, SLUG, &rec).unwrap();
    }

    /// Round 1 sent (a typed point and a GitHub point sent, one GitHub point
    /// ignored), its ticket in review and listed in the PR's record, the PR open.
    fn delivered(d: &Dir) -> Fake {
        let f = ready(d);
        add(&f, typed("mine", true, "The sort arrow points the wrong way", 5));
        add(&f, gh_point("g1", true, "force unwrap", 6));
        add(&f, gh_point("g2", false, "Consider renaming\nand more", 7));
        send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        set_status(d, "TIDE-1", "in_review");
        record_with(&d.0, "web", WEB, &[("S-12", None), ("TIDE-1", None)]);
        f.gh().answer(WEB, Ok(on_github(&[])));
        f
    }
    /// The read of the PR of `delivered`: the ignored comment is still there
    /// (a comment missing from a read would be a deleted one), then `more`.
    fn on_github(more: &[(&str, &str, &str, &str)]) -> String {
        let mut all = vec![("gh-g2", "ann", "Consider renaming\nand more", T1)];
        all.extend_from_slice(more);
        gql("OPEN", &all)
    }
    fn check(f: &Fake) -> Vec<FeedbackCard> {
        check_project(f, &Gate::new(), 1, Trigger::AfterUpdate)
    }
    fn latest_events(d: &Dir) -> Vec<TimelineEvent> {
        crate::timeline::read(&d.0, "20260101-000000")
    }
    const ROUND_1_WEB: &str = "Feedback round 1 (Mezkaa)\n\nWorked on (TIDE-1):\n- owner: The sort arrow points the wrong way\n- ann: force unwrap\n\nLeft out by the owner:\n- ann: Consider renaming\n\n<!-- mezkaa-feedback-round:1 -->";

    /// The test copy has no `gh` (`AppFeedback::gh`): a seeded read is enough
    /// for the check and the round settling, and nothing is posted.
    #[test]
    fn the_feedback_post_is_skipped_without_gh() {
        let d = dir("nogh_post");
        let mut f = delivered(&d);
        f.gh = None;
        let seed = serde_json::json!({ WEB: serde_json::from_str::<serde_json::Value>(&on_github(&[])).unwrap() });
        *f.seeded.lock().unwrap() = Some(seed.to_string());
        let cards = check(&f);
        let row = &f.rounds(SLUG)[0];
        assert_eq!(row.summaries, vec![], "nothing was posted, so no summary is recorded");
        assert_ne!(row.ended.as_deref(), Some("in_pr"), "a round whose summary is owed does not end in the PR");
        assert!(f.check_row(SLUG, "web").unwrap().ok, "the seeded read itself was made");
        assert_eq!(cards[0].rounds[0].n, 1);
        for id in ["mine", "g1"] {
            assert_eq!(point(&f, id).state, PointState::Sent, "{id} stays sent");
        }
    }

    /// The UI test copy's three template values agree the way the app uses them:
    /// the remote `env.py seed-comments` adds gives the repo slug the app derives,
    /// the saved PR record's link passes the trust check of a check, and the seed
    /// file (keyed by that link, as `env.py` writes it) is read by the check's own
    /// seeded read. The owner is one GitHub cannot register (two hyphens in a row).
    #[test]
    fn the_uitest_seed_values_agree_and_pass_the_trust_check() {
        let env_py = include_str!("../../tools/uitest/env.py");
        let remote = env_py
            .lines()
            .find_map(|l| l.strip_prefix("SEED_REMOTE = \"")?.strip_suffix('"'))
            .expect("SEED_REMOTE in env.py");
        let record: crate::delivery::PrRecord =
            serde_json::from_str(include_str!("../../tools/uitest/templates/seed-pr-record.json")).unwrap();
        let read_text = include_str!("../../tools/uitest/templates/seed-comments.json");
        // What the app derives from the project's remote (`project_repo_slugs`).
        let slug = crate::delivery::repo_slug(remote).expect("the remote parses");
        assert!(slug.split('/').next().unwrap().contains("--"), "{slug}: an owner GitHub cannot register");
        assert_eq!(record.repo, slug);
        let slugs = vec![slug.clone()];
        assert!(crate::delivery::is_project_pr_url(&record.url, &slugs), "{}", record.url);
        let saved = SavedPr { slug: "photo-notes".into(), record: record.clone(), own_repo: Some(slug), modified_ms: 0 };
        assert!(trusted(&saved, &slugs), "the card is read, so it has its Feedback block");
        // `env.py` keys the file by the record's link.
        let file = serde_json::json!({ record.url.clone(): serde_json::from_str::<serde_json::Value>(read_text).unwrap() });
        let read = seeded_read(&file.to_string(), &record.url).expect("the seeded read is read for the link");
        assert!(!read.comments.is_empty() && !read.threads.is_empty());
        assert!(
            read.comments.iter().chain(&read.reviews).all(|c| c.url.starts_with(&record.url)),
            "every comment link is on the PR itself"
        );
    }

    /// Every `gh` this piece runs comes from `FeedbackDeps::gh`, which is none
    /// in the test copy: the production code names no other way to GitHub.
    #[test]
    fn every_feedback_gh_call_goes_through_deps_gh() {
        for (name, src) in [
            ("feedback_run.rs", include_str!("feedback_run.rs")),
            ("feedback_gh.rs", include_str!("feedback_gh.rs")),
            ("feedback.rs", include_str!("feedback.rs")),
            ("feedback_store.rs", include_str!("feedback_store.rs")),
        ] {
            let code = src.split("\n#[cfg(test)]\nmod tests").next().unwrap();
            for banned in ["TimedGh", "RealGh", "Command::new", "resolve_tool_bin"] {
                assert!(!code.contains(banned), "{name} names `{banned}`");
            }
        }
        let code = include_str!("feedback_run.rs").split("\n#[cfg(test)]\nmod tests").next().unwrap();
        // Each `gh` handle is `d.gh()` (an `Option`, `None` in the test copy)...
        assert_eq!(code.matches("let gh = d.gh();").count(), 2, "check_locked and the PR's state read");
        assert_eq!(code.matches("(d.gh(), delivery::pr_parts(").count(), 1, "the summary post");
        // ...and each call that reaches GitHub uses a handle of those.
        assert_eq!(code.matches("feedback_gh::read(gh, url)").count(), 1);
        assert_eq!(code.matches("feedback_gh::post(gh, ").count(), 1);
        assert_eq!(code.matches("gh.run(").count(), 1, "state_now");
        // The one production construction returns none in the test copy.
        let lib = include_str!("lib.rs");
        let at = lib.find("fn gh(&self) -> Option<&dyn delivery::Gh> {").unwrap();
        let body = &lib[at..at + 200];
        assert!(body.contains("uitest::refuse_github().is_err()") && body.contains("return None;"));
    }

    #[test]
    fn a_round_in_the_pr_posts_once_per_pr() {
        let (d, e) = (dir("twoprs_web"), dir("twoprs_api"));
        record(&d.0, SLUG, "web", WEB);
        record(&e.0, SLUG, "api", API);
        let f = Fake::new(&[&d.0, &e.0], &["o/web", "o/api"], true);
        f.gh().state(WEB, Ok(OPEN.into()));
        f.gh().state(API, Ok(OPEN.into()));
        Timeline_open(&d.0);
        add(&f, typed("mine", true, "The arrow", 5));
        add(&f, gh_point("w1", true, "web thing", 6));
        add(&f, Point { component: "api".into(), ..gh_point("a1", true, "api thing", 7) });
        send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        // The ticket sits in the first component of the round (by name).
        let home = if stories_of(&d).join("TIDE-1.md").exists() { &d } else { &e };
        set_status(home, "TIDE-1", "in_review");
        record_with(&d.0, "web", WEB, &[("TIDE-1", None)]);
        record_with(&e.0, "api", API, &[("TIDE-1", None)]);
        f.gh().answer(WEB, Ok(gql("OPEN", &[])));
        f.gh().answer(API, Ok(gql("OPEN", &[])));
        let cards = check(&f);
        let posts = f.gh().posts();
        assert_eq!(posts.len(), 2, "{posts:?}");
        let on = |url: &str| posts.iter().find(|(u, _)| u == url).map(|(_, b)| b.clone()).unwrap();
        assert_eq!(on(WEB), "Feedback round 1 (Mezkaa)\n\nWorked on (TIDE-1):\n- owner: The arrow\n- ann: web thing\n\n<!-- mezkaa-feedback-round:1 -->");
        assert_eq!(on(API), "Feedback round 1 (Mezkaa)\n\nWorked on (TIDE-1):\n- owner: The arrow\n- ann: api thing\n\n<!-- mezkaa-feedback-round:1 -->");
        let row = &f.rounds(SLUG)[0];
        assert_eq!(row.ended.as_deref(), Some("in_pr"));
        let mut s = row.summaries.clone();
        s.sort();
        assert_eq!(s, [("api".to_string(), format!("{API}#issuecomment-902")), ("web".to_string(), format!("{WEB}#issuecomment-901"))]);
        let ev: Vec<TimelineEvent> = latest_events(&d).into_iter().filter(|e| e.kind == "feedback_posted").collect();
        assert_eq!(ev.len(), 1);
        assert_eq!((ev[0].story.as_deref(), &ev[0].detail["round"], &ev[0].detail["feature"]), (Some("TIDE-1"), &serde_json::json!(1), &serde_json::json!("Sort by size")));
        // The card shows the round in the PR with its points.
        let r = &cards[0].rounds[0];
        assert_eq!((r.n, r.ticket.as_str(), r.state.as_str(), r.reason.clone()), (1, "TIDE-1", "in_pr", None));
        assert_eq!(r.points.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["mine", "w1", "a1"]);
    }

    #[test]
    fn a_second_check_does_not_post_again() {
        let d = dir("secondcheck");
        let f = delivered(&d);
        check(&f);
        check(&f);
        check_project(&f, &Gate::new(), 1, Trigger::Background);
        assert_eq!(f.gh().posts().len(), 1);
        assert_eq!(f.gh().posts()[0], (WEB.to_string(), ROUND_1_WEB.to_string()));
        let row = &f.rounds(SLUG)[0];
        assert_eq!((row.ended.as_deref(), row.summaries.clone()), (Some("in_pr"), vec![("web".to_string(), format!("{WEB}#issuecomment-901"))]));
    }

    #[test]
    fn a_post_that_prints_no_link_counts_as_posted_and_a_later_read_fills_the_link() {
        let d = dir("nolink");
        let f = delivered(&d);
        f.gh().post_answers.lock().unwrap().push_back(Ok(String::new()));
        check(&f);
        let row = &f.rounds(SLUG)[0];
        assert_eq!((row.ended.as_deref(), row.summaries.clone()), (Some("in_pr"), vec![("web".to_string(), String::new())]));
        assert_eq!(point(&f, "g2").reported, Some(1));
        // The next read finds the comment by its mark: its link is filled, nothing is posted.
        let ours = "Feedback round 1 (Mezkaa)\n\n<!-- mezkaa-feedback-round:1 -->";
        f.gh().answer(WEB, Ok(on_github(&[("c9", "mezkaa-me", ours, T1)])));
        check(&f);
        assert_eq!(f.gh().posts().len(), 1);
        let row = &f.rounds(SLUG)[0];
        assert_eq!(row.summaries, vec![("web".to_string(), "https://github.com/o/web/pull/7#issuecomment-c9".to_string())]);
        assert!(f.points(SLUG).iter().all(|p| p.text != ours), "Mezkaa's own comment is no point");
    }

    #[test]
    fn a_comment_already_there_with_the_mark_is_remembered_not_repeated() {
        let d = dir("already");
        let f = delivered(&d);
        let ours = "Feedback round 1 (Mezkaa)\n\nWorked on (TIDE-1):\n- owner: x\n\n<!-- mezkaa-feedback-round:1 -->";
        f.gh().answer(WEB, Ok(on_github(&[("c9", "mezkaa-me", ours, T1)])));
        check(&f);
        assert!(f.gh().posts().is_empty(), "the comment is there: not posted again");
        let row = &f.rounds(SLUG)[0];
        assert_eq!(row.ended.as_deref(), Some("in_pr"));
        assert_eq!(row.summaries, vec![("web".to_string(), "https://github.com/o/web/pull/7#issuecomment-c9".to_string())]);
        assert!(f.points(SLUG).iter().all(|p| p.text != ours));
        // Its left-out points count as reported: the comment that landed named them.
        assert_eq!(point(&f, "g2").reported, Some(1));
    }

    #[test]
    fn the_mark_from_another_account_does_not_stop_the_post() {
        let d = dir("othermark");
        let f = delivered(&d);
        let fake = "Feedback round 1 (Mezkaa)\n\n<!-- mezkaa-feedback-round:1 -->";
        f.gh().answer(WEB, Ok(on_github(&[("c9", "mallory", fake, T1)])));
        check(&f);
        assert_eq!(f.gh().posts().len(), 1);
        assert_eq!(f.gh().posts()[0].1, ROUND_1_WEB);
        assert_eq!(f.rounds(SLUG)[0].summaries, vec![("web".to_string(), format!("{WEB}#issuecomment-901"))]);
        assert!(f.points(SLUG).iter().any(|p| p.text == fake && p.state == PointState::New), "it is gathered as a point");
    }

    #[test]
    fn a_failed_post_is_tried_at_the_next_check() {
        let d = dir("failedpost");
        let f = delivered(&d);
        f.gh().post_answers.lock().unwrap().push_back(Err("gh timed out after 15 seconds".into()));
        check(&f);
        assert_eq!(f.gh().posts().len(), 1);
        let row = &f.rounds(SLUG)[0];
        assert_eq!((row.ended.clone(), row.summaries.clone()), (None, vec![]), "a failed post stores nothing");
        assert_eq!(point(&f, "g2").reported, None);
        check(&f);
        assert_eq!(f.gh().posts().len(), 2);
        assert_eq!(f.gh().posts()[1].1, ROUND_1_WEB);
        let row = &f.rounds(SLUG)[0];
        assert_eq!((row.ended.as_deref(), row.summaries.len()), (Some("in_pr"), 1));
    }

    #[test]
    fn a_pr_merged_before_the_summary_gets_none_and_the_round_ends_in_the_pr() {
        let d = dir("mergedafter");
        let f = delivered(&d);
        Timeline_open(&d.0);
        // Delivered into the PR, then merged before any check posted.
        f.gh().answer(WEB, Ok(gql("MERGED", &[("gh-g2", "ann", "Consider renaming\nand more", T1)])));
        check(&f);
        assert!(f.gh().posts().is_empty(), "nothing is posted on a merged PR");
        let row = &f.rounds(SLUG)[0];
        assert_eq!((row.ended.as_deref(), row.summaries.clone()), (Some("in_pr"), vec![]));
        assert_eq!(point(&f, "g2").reported, None);
        assert!(latest_events(&d).iter().all(|e| e.kind != "feedback_posted"), "no summary, no event");
    }

    #[test]
    fn a_merged_pr_ends_the_round_undelivered_and_posts_nothing() {
        let d = dir("mergedpr");
        let f = ready(&d);
        add(&f, typed("mine", true, "the arrow", 5));
        add(&f, gh_point("g1", true, "force unwrap", 6));
        send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        set_status(&d, "TIDE-1", "in_review");
        // Delivery skipped the merged PR: its record does not list the ticket.
        f.gh().answer(WEB, Ok(gql("MERGED", &[])));
        let cards = check(&f);
        assert!(f.gh().posts().is_empty());
        let row = &f.rounds(SLUG)[0];
        assert_eq!((row.ended.as_deref(), row.summaries.clone()), (Some("not_delivered"), vec![]));
        for id in ["mine", "g1"] {
            let p = point(&f, id);
            assert_eq!((p.state, p.round), (PointState::Sent, Some(1)), "{id} stays sent");
        }
        let r = &cards[0].rounds[0];
        assert_eq!((r.state.as_str(), r.reason.as_deref()), ("not_delivered", Some("the PR was merged")));
    }

    #[test]
    fn a_ticket_moved_to_the_backlog_drops_the_round_and_returns_its_points() {
        let d = dir("backlog");
        let f = ready(&d);
        Timeline_open(&d.0);
        add(&f, typed("mine", true, "the arrow", 5));
        add(&f, gh_point("g1", true, "force unwrap", 6));
        send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        set_status(&d, "TIDE-1", "backlog");
        f.gh().answer(WEB, Ok(gql("OPEN", &[])));
        let cards = check(&f);
        assert!(f.gh().posts().is_empty());
        assert_eq!(f.rounds(SLUG)[0].ended.as_deref(), Some("dropped"));
        for id in ["mine", "g1"] {
            let p = point(&f, id);
            assert_eq!((p.state, p.ticked, p.round), (PointState::New, false, None), "{id} came back");
        }
        let ev: Vec<TimelineEvent> = latest_events(&d).into_iter().filter(|e| e.kind == "feedback_dropped").collect();
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].detail, serde_json::json!({ "feature": "Sort by size", "round": 1, "ticket": "TIDE-1" }));
        assert_eq!((cards[0].rounds[0].state.as_str(), cards[0].rounds[0].points.len()), ("dropped", 0));
        assert!(cards[0].send_refused.is_none(), "a dropped round no longer holds Send back");
        // A second check stores nothing more.
        check(&f);
        assert_eq!(latest_events(&d).iter().filter(|e| e.kind == "feedback_dropped").count(), 1);
    }

    #[test]
    fn a_missing_ticket_is_dropped_only_after_a_second_look_under_the_run_state() {
        let d = dir("lookagain");
        let f = ready(&d);
        add(&f, typed("mine", true, "the arrow", 5));
        send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        let file = stories_of(&d).join("TIDE-1.md");
        let text = std::fs::read_to_string(&file).unwrap();
        // Send's locked step is between the round's row and its file: settle
        // reads "no file", and the file is there by the time it holds the lock.
        std::fs::remove_file(&file).unwrap();
        let (back, again) = (file.clone(), text.clone());
        *f.on_run_state.lock().unwrap() = Some(Box::new(move || std::fs::write(&back, &again).unwrap()));
        settle(&f, 1, &[]);
        assert_eq!(f.rounds(SLUG)[0].ended, None, "the ticket appeared: not dropped");
        assert_eq!(point(&f, "mine").state, PointState::Sent);
        // Still missing under the lock: dropped.
        std::fs::remove_file(&file).unwrap();
        let reads = f.run_state_reads.load(SeqCst);
        settle(&f, 1, &[]);
        assert!(f.run_state_reads.load(SeqCst) > reads, "the drop is decided under the run state");
        assert_eq!(f.rounds(SLUG)[0].ended.as_deref(), Some("dropped"));
        assert_eq!(point(&f, "mine").state, PointState::New);
    }

    #[test]
    fn a_parked_round_is_neither_ended_nor_posted() {
        let d = dir("parked");
        let f = ready(&d);
        add(&f, typed("mine", true, "the arrow", 5));
        send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        crate::stories::set_story_parked(&stories_of(&d).join("TIDE-1.md"), "Review failed twice\nWhy: the tests").unwrap();
        // An incomplete delivery lists it as parked.
        record_with(&d.0, "web", WEB, &[("TIDE-1", Some("Review failed twice"))]);
        f.gh().answer(WEB, Ok(gql("OPEN", &[])));
        let cards = check(&f);
        assert!(f.gh().posts().is_empty());
        let row = &f.rounds(SLUG)[0];
        assert_eq!((row.ended.clone(), row.summaries.clone()), (None, vec![]));
        let r = &cards[0].rounds[0];
        assert_eq!((r.state.as_str(), r.reason.as_deref()), ("parked", Some("Review failed twice")));
    }

    #[test]
    fn left_out_points_are_reported_once() {
        let d = dir("reported");
        let f = delivered(&d);
        check(&f);
        assert_eq!(f.gh().posts()[0].1, ROUND_1_WEB, "round 1 names the ignored point");
        assert_eq!(point(&f, "g2").reported, Some(1));
        assert_eq!(point(&f, "g1").reported, None, "a fixed point is not a left-out one");
        // Round 2: the point ignored in round 1 is not named again.
        add(&f, typed("more", true, "one more", 9));
        send(&f, &Gate::new(), 1, SLUG, &["more".to_string()]).unwrap();
        set_status(&d, "TIDE-2", "in_review");
        record_with(&d.0, "web", WEB, &[("TIDE-1", None), ("TIDE-2", None)]);
        check(&f);
        assert_eq!(f.gh().posts().len(), 2);
        assert_eq!(
            f.gh().posts()[1].1,
            "Feedback round 2 (Mezkaa)\n\nWorked on (TIDE-2):\n- owner: one more\n\n<!-- mezkaa-feedback-round:2 -->"
        );
        assert_eq!(point(&f, "g2").reported, Some(1));
    }

    #[test]
    fn nothing_is_posted_without_a_read() {
        let d = dir("noread");
        let f = delivered(&d);
        f.gh().answer(WEB, Err("HTTP 502".into()));
        check(&f);
        assert!(f.gh().posts().is_empty());
        assert_eq!(f.rounds(SLUG)[0].ended, None, "in the PR, the summary still owed");
        // The test copy: no `gh`, no read, nothing posted; a drop is still stored.
        let e = dir("noread_copy");
        record(&e.0, SLUG, "web", WEB);
        let g = Fake::new(&[&e.0], &["o/web"], false);
        add(&g, typed("mine", true, "the arrow", 5));
        send(&g, &Gate::new(), 1, SLUG, &shown(&g, SLUG)).unwrap();
        set_status(&e, "TIDE-1", "in_review");
        record_with(&e.0, "web", WEB, &[("TIDE-1", None)]);
        check(&g);
        let row = &g.rounds(SLUG)[0];
        assert_eq!((row.ended.clone(), row.summaries.clone()), (None, vec![]));
        assert_eq!(cards_of(&g)[0].rounds[0].state, "in_pr", "the card shows the facts");
        set_status(&e, "TIDE-1", "backlog");
        check(&g);
        assert_eq!(g.rounds(SLUG)[0].ended.as_deref(), Some("dropped"));
    }

    #[test]
    fn the_pr_updated_notice_names_the_round() {
        let d = dir("noticeround");
        let f = ready(&d);
        add(&f, typed("mine", true, "the arrow", 5));
        send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        let t = |id: &str, title: String| crate::delivery::PrTicket { id: id.into(), title, parked: None };
        let tickets = [t("S-12", "t".into()), t("TIDE-1", feedback::ticket_title(1, "Sort by size"))];
        let round = round_of_update(&f, 1, "Sort by size", &tickets);
        assert_eq!(round, Some(1));
        let pr = |round: Option<u32>, incomplete: bool, parked: &[String]| {
            let n = crate::timeline::notify_pr_ready(
                &d.0,
                &crate::timeline::PrReady { feature: "Sort by size", component: "web", url: WEB, updated: true, incomplete, parked, round },
            );
            (n.title, n.reason)
        };
        assert_eq!(pr(round, false, &[]), ("PR updated: Sort by size".to_string(), "web \u{b7} feedback round 1".to_string()));
        let parked = vec!["S-3".to_string()];
        assert_eq!(pr(round, true, &parked).1, "web \u{b7} Incomplete: S-3 parked \u{b7} feedback round 1");
    }

    #[test]
    fn a_pr_update_without_a_round_reads_as_before() {
        let d = dir("noticeplain");
        let f = ready(&d);
        let t = |id: &str| {
            let title = if id.starts_with("TIDE-") { feedback::ticket_title(story_round(id), "Sort by size") } else { "t".into() };
            crate::delivery::PrTicket { id: id.into(), title, parked: None }
        };
        assert_eq!(round_of_update(&f, 1, "Sort by size", &[t("S-12")]), None, "no round at all");
        add(&f, typed("mine", true, "the arrow", 5));
        send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        assert_eq!(round_of_update(&f, 1, "Sort by size", &[t("S-12"), t("S-13")]), None, "the update carries another ticket");
        assert_eq!(round_of_update(&f, 1, "Dark mode", &[t("TIDE-1")]), None, "another feature");
        let mut done = f.rounds(SLUG)[0].clone();
        done.ended = Some("in_pr".into());
        store::update_round(&f.conn.lock().unwrap(), &done).unwrap();
        assert_eq!(round_of_update(&f, 1, "Sort by size", &[t("TIDE-1")]), None, "a round that ended");
        let n = crate::timeline::notify_pr_ready(
            &d.0,
            &crate::timeline::PrReady { feature: "Sort by size", component: "web", url: WEB, updated: true, incomplete: false, parked: &[], round: None },
        );
        assert_eq!((n.title.as_str(), n.reason.as_str()), ("PR updated: Sort by size", "web"));
    }

    #[test]
    fn the_card_shows_waiting_and_not_started_rounds_from_their_facts() {
        let d = dir("cardviews");
        let f = ready(&d);
        add(&f, typed("mine", true, "the arrow", 5));
        f.set_mode("running");
        send(&f, &Gate::new(), 1, SLUG, &shown(&f, SLUG)).unwrap();
        let r = &cards_of(&f)[0].rounds[0];
        assert_eq!((r.state.as_str(), r.reason.clone(), r.points.len()), ("waiting", None, 1));
        f.set_mode("stopped");
        at_launch(&f);
        let r = &cards_of(&f)[0].rounds[0];
        assert_eq!((r.state.as_str(), r.reason.as_deref()), ("not_started", Some(CLOSED_BEFORE)));
        set_status(&d, "TIDE-1", "in_progress");
        assert_eq!(cards_of(&f)[0].rounds[0].state, "working");
    }
}
