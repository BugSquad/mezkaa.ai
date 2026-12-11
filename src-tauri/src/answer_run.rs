//! Carrying out an answer to a parked ticket (spec §7): the desk, and the two
//! readers of an answer's record.
//!
//! - **The desk** (`Desk`, managed state) says which run could take an answer
//!   now: its project, its root and its `wake` flag. A run's thread opens it
//!   when its loop begins (`open_desk`); the guard clears it when the thread
//!   ends (a panic included), before the run's end guard does its work, so a
//!   run that is ending is already off the desk.
//! - **The two readers.** A Start applies the records of its board's tickets
//!   (`apply_at_start`: every `Waiting` one, taking it, and every `InForce`
//!   one again, a fresh board knowing nothing of it); the active run takes
//!   `Waiting` records itself between two of its steps (`take_waiting`).
//!   A record is taken (`answers::take`) under one process-wide lock (`TAKE`),
//!   so exactly one reader takes it. Nothing outside the run's thread changes
//!   its board. `TAKE` is a leaf: nothing else is locked while it is held,
//!   except the board's own lock inside `take_waiting` (`TAKE`, then the
//!   board); events go out after both are released. A new record is written
//!   only through `store_waiting`, under the same lock. A Start that is
//!   refused (before it enters `running`) puts the records it took back to
//!   `Waiting` (`StartTakes`).
//! - **An answer that cannot be carried out here** (a "Use … instead" for an
//!   engine the run does not have, a stored `gemini` swap included): the ticket goes back in and is
//!   parked again at once (`orchestrator::park_engine_unavailable`), so it
//!   gets a fresh notice; a record whose ticket moved on is removed.
//! - `record_event` is what the run's `record_judge` does with an answer's
//!   events: the timeline's `answered` line, and on `answer_done` the
//!   record's removal while in force (`end_in_force`, under `TAKE`, taken
//!   inside the board's lock on the run's thread, the one thread that locks
//!   its board).
//! - **Accepting and carrying out** (`answer`, behind `AnswerDeps`, whose one
//!   production construction is `AppAnswers` in `lib.rs`): acceptance is one
//!   step under the run state's lock (status, latest notice, `accept`, the
//!   engine against the project's roles, the notice marked answered, the
//!   record stored, in that order; "Allow once" is checked again with
//!   `orchestrator::allow_once_ok`, the rule the run's `allowance` offers by,
//!   on a reach read before the lock); then, with the lock dropped, the
//!   active run of the project is woken, or a run is started for the ticket
//!   through Play's Start, or the answer waits. Story files are set `ready`
//!   only under the run state's lock and only while no run is active
//!   (`set_ready`): a Start that began in between keeps them, and the answer
//!   waits for it. Every outcome is told once
//!   (`tell_result`: the app event `answer-result`, and the phone for an
//!   answer from Telegram) and worded by `line`. An answer told `Waits`
//!   (`WAITS_TOLD`, its own lock) is told once more when it is carried out:
//!   `GoingBack` by the reader that took it (`told_after_take`), or the
//!   pump's line, whichever claims it first.
//! - **The pump** (`pump`) carries out what still waits once no run is
//!   active: after a run's end (by the user's Stop: nothing is started, the
//!   tickets are set Ready), after a refused Start of ▶, of the crash resume,
//!   of an answer's own Start or of a "Start again" (`after_refused_start`;
//!   a Stop that cancelled it counts as the user's Stop), and at launch. One
//!   at a time (`PumpGate`), never on a run's thread, the Telegram poller's
//!   or the main thread. The pump's own Start never pumps: a refusal is
//!   told and the pass goes on to the next project, so a refused Start
//!   cannot loop. An answer whose own Start was refused is not carried out
//!   again by it (its ticket is `ready` and it was never told `Waits`): it
//!   rides along in the next Start, unless the phone taps "Try again".
//!   The tickets set Ready with an answer when it is first carried out are
//!   stored on its record (`Answer::with`, `note_with`); every later Start
//!   that carries it (the pump, "Try again", "Start again") takes those that
//!   can still run along (`rides_with`).
//!   A Start the user's Stop cancelled (`take_stop_mark`) is told
//!   `ReadyForNextStart`, never `NotStarted`, and ends the pump's pass.
//! - **"Try again"** (`retry_start`, the phone's button on a refused
//!   Start's line, `to_phone`): no new power, the Start of an answer
//!   already accepted is tried again. The tapped answer counts as not yet
//!   carried out (`note_waits`), then that project's part of a pump pass
//!   runs (`pump_project`) under the pump's gate, and is told as the pump
//!   tells it. A run active now: the answer waits for it. Nothing left (the
//!   record taken or gone, the ticket moved on, an unknown notice): one line
//!   for the tap (`Retry::Nothing`).
//!
//! - **Start again** (`start_again`, spec §9): the "Run stopped" notice's
//!   button. Under the run state's lock the notice is checked
//!   (`may_start_again`: its run is the project's latest, no run is active,
//!   not answered) and marked answered (the once-guard), and its list of the
//!   run's unfinished tickets read (`unfinished`, stored by the run's end);
//!   then, lock dropped, Play's Start with that list, plus the tickets that
//!   hold a `Waiting` answer and those stored to ride with it (`rides_with`),
//!   as its selection (`AnswerDeps::restart`, never
//!   ▶'s every ready ticket: a ticket waiting on one that cannot run is
//!   skipped as ▶ skips it, and an empty list starts nothing); a refused Start
//!   takes the mark off again (`timeline::clear_answered`) and pumps. Told
//!   once as `answer-result` (`ToldAgain`, `outcome` tagged as `Again`).
//!
//! Lock order: `OrchState`, then `TAKE` (the acceptance step stores the
//! record under both); `TAKE` is never held while `OrchState` is taken.
//! `set_ready` writes story files under `OrchState` alone. No lock is held
//! across a Start, a tell or `after_refused_start`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::SeqCst;
use std::sync::atomic::{AtomicBool, AtomicU8};
use std::sync::{Arc, Mutex};

use serde::Serialize;

use crate::answers::{self, Answer, Kind, Source, State};
use crate::orchestrator::{self, JudgeEvent, Phase, Roles, StoryLoop, WentBack};
use crate::timeline::{self, TimelineEvent};

/// What the app knows of the run that could take an answer. Managed state.
#[derive(Default)]
pub struct Desk(pub Mutex<Option<Live>>);

pub struct Live {
    pub group_id: i64,
    pub root: PathBuf,
    pub wake: Arc<AtomicBool>,
}

/// Called by a run's thread when its loop begins; the guard clears the desk when dropped (also on a panic).
pub fn open_desk(desk: &Desk, live: Live) -> impl Drop + '_ {
    let wake = live.wake.clone();
    *desk.0.lock().unwrap_or_else(|p| p.into_inner()) = Some(live);
    DeskGuard { desk, wake }
}

/// Clears the desk on drop, only while it still holds this run (its `wake`).
struct DeskGuard<'a> {
    desk: &'a Desk,
    wake: Arc<AtomicBool>,
}

impl Drop for DeskGuard<'_> {
    fn drop(&mut self) {
        let mut d = self.desk.0.lock().unwrap_or_else(|p| p.into_inner());
        if d.as_ref().is_some_and(|l| Arc::ptr_eq(&l.wake, &self.wake)) {
            *d = None;
        }
    }
}

/// What a Start's `apply_at_start` did: what each applied answer put back
/// (none for a ticket parked again for its engine), the stories whose
/// `Waiting` record it took, and those answers for `told_after_take`.
#[derive(Debug, Default, PartialEq)]
pub struct AtStart {
    pub went: Vec<WentBack>,
    pub taken: Vec<String>,
    pub took: Vec<Taken>,
}

/// An answer a reader took (a `Waiting` record it marked in force), for
/// `told_after_take`. `blocked`: the tickets that went back with it; `None`
/// when it was parked again at once for its engine.
#[derive(Clone, Debug, PartialEq)]
pub struct Taken {
    pub notice_id: String,
    pub story: String,
    pub from: Source,
    pub blocked: Option<usize>,
}

/// What the live run's `take_waiting` did: the feature slugs to deliver
/// again, and the answers it took.
#[derive(Debug, Default, PartialEq)]
pub struct Took {
    pub slugs: Vec<String>,
    pub answers: Vec<Taken>,
}

fn taken_of(a: &Answer, w: Option<&WentBack>) -> Taken {
    Taken {
        notice_id: a.notice_id.clone(),
        story: a.story.clone(),
        from: a.from,
        blocked: w.map(|w| w.back.len().saturating_sub(1)),
    }
}

/// The records a Start took, armed until the Start can no longer be refused
/// (it entered `running`, before its `answered` events go out): dropped
/// armed (an early return, a refusal, a panic), it puts them
/// back to `Waiting` (`answers::untake`, under `TAKE`), as spec §7.3 says,
/// so the pump can still carry them out. The story files stay as they are.
pub struct StartTakes {
    root: PathBuf,
    stories: Vec<String>,
    armed: bool,
}

impl StartTakes {
    pub fn new(root: &Path) -> Self {
        StartTakes { root: root.to_path_buf(), stories: Vec::new(), armed: true }
    }

    /// Adds the stories a (second) `apply_at_start` took.
    pub fn add(&mut self, taken: Vec<String>) {
        self.stories.extend(taken);
    }

    /// The Start can no longer be refused: its records stay in force.
    pub fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for StartTakes {
    fn drop(&mut self) {
        if !self.armed || self.stories.is_empty() {
            return;
        }
        let _take = TAKE.lock().unwrap_or_else(|p| p.into_inner());
        for story in &self.stories {
            answers::untake(&self.root, story);
        }
    }
}

/// Held while a reader reads and takes records (`answers::take`), so exactly one takes each.
static TAKE: Mutex<()> = Mutex::new(());

/// Writes `a`, a new `Waiting` record (an accepted answer), under `TAKE`.
/// This is the only way a new record is written outside tests; an existing
/// one is rewritten only under the same lock (`answers::take`,
/// `answers::untake`, and `note_with` storing the tickets that went back
/// with it), so a store can never race a take or a removal by the readers
/// here.
pub fn store_waiting(root: &Path, a: &Answer) -> Result<(), String> {
    let _take = TAKE.lock().unwrap_or_else(|p| p.into_inner());
    answers::store(root, a)
}

/// Whether an answer can put `l` back in: it is parked, or `Ready` (a Start
/// whose file was already set to `ready`). Any other phase moved on.
fn movable(l: &StoryLoop) -> bool {
    matches!(l.phase, Phase::Parked(_) | Phase::Ready)
}

/// The engine of a "Use … instead" answer this run cannot use: not among its
/// `engines` (a stored `gemini` swap never is).
fn engine_missing(a: &Answer, engines: &[String]) -> Option<String> {
    match &a.kind {
        Kind::Engine(e) if !engines.contains(e) => Some(e.clone()),
        _ => None,
    }
}

/// Removes the record `rec` read, unless it changed since (a new answer stored over it).
fn remove_if_same(root: &Path, rec: &Answer) {
    if answers::load(root, &rec.story).as_ref() == Some(rec) {
        answers::remove(root, &rec.story);
    }
}

/// Applies `a` to `loops` (`orchestrator::apply_answer`). With an engine the
/// run cannot use, the ticket alone goes back in (what it blocked stays
/// parked, waiting for it) and is parked again at once: its swap is never
/// left on a `Ready` loop, and the park's `answer_done` removes the record
/// (after the `answered` event has read it). `None` then.
fn apply(
    loops: &mut [StoryLoop],
    a: &Answer,
    engines: &[String],
    roles: &Roles,
    emit: &mut dyn FnMut(JudgeEvent),
) -> Option<WentBack> {
    match engine_missing(a, engines) {
        None => Some(orchestrator::apply_answer(loops, a, emit)),
        Some(e) => {
            if let Some(i) = loops.iter().position(|l| l.id == a.story) {
                orchestrator::apply_answer(std::slice::from_mut(&mut loops[i]), a, emit);
            }
            orchestrator::park_engine_unavailable(loops, &a.story, &e, engines, roles, emit);
            None
        }
    }
}

/// Start: apply every Waiting record of the board's tickets (taking each), and fill `waiting_on` of parked loops from their latest parked notice.
///
/// Also every `InForce` record of a board ticket, again and not taken (a
/// crash's auto-resume), unless the ticket has parked since: its latest
/// parked notice is another than the one answered, and the record is removed
/// (a park whose `answer_done` never reached `record_judge`: a crash between
/// the two, or a Start refused before its events went out). A record whose
/// ticket is on the board but neither parked nor `Ready` is removed and the
/// loop left alone; one whose ticket is not on the board is left as it is.
/// One answer per ticket. Returns what each applied answer put back (none for
/// a ticket parked again for its engine) and the stories whose record this
/// call took (for `StartTakes`). The events go out through `emit` once `TAKE`
/// is released.
pub fn apply_at_start(
    root: &Path,
    loops: &mut [StoryLoop],
    engines: &[String],
    roles: &Roles,
    emit: &mut dyn FnMut(JudgeEvent),
) -> AtStart {
    let mut events = Vec::new();
    let mut went = Vec::new();
    let mut taken: Vec<String> = Vec::new();
    let mut took: Vec<Taken> = Vec::new();
    {
        let _take = TAKE.lock().unwrap_or_else(|p| p.into_inner());
        // First, so an answer below finds the tickets parked only because of it.
        for l in loops.iter_mut().filter(|l| matches!(l.phase, Phase::Parked(_))) {
            if let Some(n) = timeline::latest_parked(root, &l.id) {
                l.waiting_on = n.waits_for;
            }
        }
        let mut answered: HashSet<String> = HashSet::new();
        for rec in answers::all(root) {
            let Some(l) = loops.iter().find(|l| l.id == rec.story) else { continue };
            if !movable(l) {
                remove_if_same(root, &rec);
                continue;
            }
            if answered.contains(&rec.story) {
                continue;
            }
            let fresh = rec.state == State::Waiting;
            let a = match rec.state {
                State::Waiting => match answers::take(root, &rec.story) {
                    Some(a) => {
                        taken.push(a.story.clone());
                        a
                    }
                    None => continue,
                },
                State::InForce => {
                    if timeline::latest_parked(root, &rec.story).is_some_and(|n| n.id != rec.notice_id) {
                        remove_if_same(root, &rec);
                        continue;
                    }
                    rec
                }
            };
            answered.insert(a.story.clone());
            let w = apply(loops, &a, engines, roles, &mut |e| events.push(e));
            if fresh {
                took.push(taken_of(&a, w.as_ref()));
            }
            if let Some(w) = w {
                went.push(w);
            }
        }
    }
    for e in events {
        emit(e);
    }
    AtStart { went, taken, took }
}

/// The run's thread, between two steps: take and apply every Waiting record of its tickets. Returns the feature slugs to deliver again and the answers taken.
///
/// Only `Waiting` records: one in force was applied to this board already.
/// A record whose ticket is not on the board is left waiting (the pump
/// carries it out after the run); one whose ticket moved on is removed. The
/// slugs are the features of the tickets that went back and are `Ready`, in
/// board order of the answers, once each. Locks `TAKE`, then the board; the
/// events go out through `emit` once both are released.
pub fn take_waiting(
    root: &Path,
    board: &Mutex<Vec<StoryLoop>>,
    engines: &[String],
    roles: &Roles,
    emit: &mut dyn FnMut(JudgeEvent),
) -> Took {
    let mut events = Vec::new();
    let mut slugs: Vec<String> = Vec::new();
    let mut took: Vec<Taken> = Vec::new();
    {
        let _take = TAKE.lock().unwrap_or_else(|p| p.into_inner());
        let waiting: Vec<Answer> = answers::all(root).into_iter().filter(|a| a.state == State::Waiting).collect();
        if waiting.is_empty() {
            return Took::default();
        }
        let mut b = board.lock().unwrap_or_else(|p| p.into_inner());
        let mut answered: HashSet<String> = HashSet::new();
        for rec in waiting {
            let Some(l) = b.iter().find(|l| l.id == rec.story) else { continue };
            if !movable(l) {
                remove_if_same(root, &rec);
                continue;
            }
            if !answered.insert(rec.story.clone()) {
                continue;
            }
            let Some(a) = answers::take(root, &rec.story) else { continue };
            let w = apply(&mut b, &a, engines, roles, &mut |e| events.push(e));
            took.push(taken_of(&a, w.as_ref()));
            let Some(w) = w else { continue };
            for id in &w.back {
                if let Some(l) = b.iter().find(|l| &l.id == id && l.phase == Phase::Ready) {
                    if !l.feature.is_empty() && !slugs.contains(&l.feature) {
                        slugs.push(l.feature.clone());
                    }
                }
            }
        }
    }
    for e in events {
        emit(e);
    }
    Took { slugs, answers: took }
}

/// What the run's `record_judge` does with an answer's events. `answered`:
/// the timeline line to write instead of the event itself, kind `answered`
/// with the story, the label, where the answer came from and its whole note
/// (read from the record, which is there until `answer_done`). `answer_done`:
/// the record is removed if it is in force (`end_in_force`; the event itself
/// is written as usual). `answer_done` is emitted under the board's lock, so
/// `end_in_force` takes `TAKE` inside the board's: only the run's thread
/// locks its board, and it is the thread whose `take_waiting` takes them the
/// other way round, so the two orders never meet.
pub fn record_event(root: &Path, ev: &JudgeEvent) -> Option<TimelineEvent> {
    let story = ev.story.as_deref()?;
    match ev.kind.as_str() {
        "answered" => {
            let rec = answers::load(root, story);
            let from = rec.as_ref().map(|r| r.from);
            let note = rec.and_then(|r| r.note).or_else(|| ev.answer.clone());
            Some(TimelineEvent::now(
                "answered",
                Some(story.to_string()),
                None,
                serde_json::json!({ "story": story, "label": ev.reason, "from": from, "note": note }),
            ))
        }
        "answer_done" => {
            end_in_force(root, story);
            None
        }
        _ => None,
    }
}

/// An answer in force ends (its ticket parked or reached review): the record
/// is removed under `TAKE`, only while in force. A `Waiting` one is an answer
/// to the ticket's next park, written in the same moment, and stays.
pub fn end_in_force(root: &Path, story: &str) {
    let _take = TAKE.lock().unwrap_or_else(|p| p.into_inner());
    if answers::load(root, story).is_some_and(|a| a.state == State::InForce) {
        answers::remove(root, story);
    }
}

/// Whether the live run takes now: `wake` is lowered whenever it is read
/// (swapped first), so a skipped take (stopping, past the time limit) leaves
/// no raised flag for the idle wait to spin on.
pub fn take_now(wake: &AtomicBool, can_take: bool) -> bool {
    wake.swap(false, SeqCst) && can_take
}

/// The notices whose answer was told `Waits` and not told since (spec §7.4:
/// "told again when it has been carried out"). Its own lock, never held
/// with another. In memory: lost at a restart, when the launch's pump tells
/// `Started`.
static WAITS_TOLD: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn note_waits(notice_id: &str) {
    let mut w = WAITS_TOLD.lock().unwrap_or_else(|p| p.into_inner());
    if !w.iter().any(|n| n == notice_id) {
        w.push(notice_id.to_string());
    }
}

fn waits_told(notice_id: &str) -> bool {
    WAITS_TOLD.lock().unwrap_or_else(|p| p.into_inner()).iter().any(|n| n == notice_id)
}

/// Removes the notice from `WAITS_TOLD`; true = this call did, and so tells it.
fn claim_waits(notice_id: &str) -> bool {
    let mut w = WAITS_TOLD.lock().unwrap_or_else(|p| p.into_inner());
    let before = w.len();
    w.retain(|n| n != notice_id);
    w.len() != before
}

/// After a take, with every lock released: the answers among `took` whose
/// user was told `Waits` get one more line, `GoingBack` with what went back
/// with them; each once (whoever claims it first: a take, or the pump). One
/// that was parked again for its engine is only forgotten (its new notice
/// says so). The caller hands each to `AnswerDeps::tell_result`. A Start
/// calls it only once it can no longer be refused.
pub fn told_after_take(group_id: i64, took: &[Taken]) -> Vec<Told> {
    took.iter()
        .filter(|t| claim_waits(&t.notice_id))
        .filter_map(|t| {
            let o = Outcome::GoingBack { blocked: t.blocked? };
            Some(Told::new(group_id, &t.notice_id, &t.story, t.from, o))
        })
        .collect()
}

// ---- accepting an answer and carrying it out --------------------------------

/// What became of an answer (spec §7.5); `line` words it.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    /// Handed to the active run; `blocked` tickets go back with it.
    GoingBack { blocked: usize },
    /// A run was started for it.
    Started,
    /// Carried out later (the pump).
    Waits { why: Wait },
    /// Ready, but the Start was refused.
    NotStarted { why: String },
    /// After the user's Stop: Ready for the next Start.
    ReadyForNextStart,
    MovedOn,
    /// Not offered, the note too long, or it waits for other tickets.
    Refused { why: String },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Wait {
    Starting,
    Ending,
    OtherProject(String),
}

/// The line the user is told for `o` about ticket `story` (spec §7.5).
pub fn line(story: &str, o: &Outcome) -> String {
    match o {
        Outcome::GoingBack { blocked: 0 } => format!("{story} is going back into the run."),
        Outcome::GoingBack { blocked: 1 } => {
            format!("{story} is going back into the run with 1 ticket it was blocking.")
        }
        Outcome::GoingBack { blocked } => {
            format!("{story} is going back into the run with {blocked} tickets it was blocking.")
        }
        Outcome::Started => format!("Started a run for {story}."),
        Outcome::Waits { why: Wait::Starting } => format!("{story} will go in when the run has finished starting."),
        Outcome::Waits { why: Wait::Ending } => format!("{story} will go in when the current run has ended."),
        Outcome::Waits { why: Wait::OtherProject(p) } => format!("{story} will go in when {p}'s run has ended."),
        Outcome::NotStarted { why } => {
            format!("{story} is Ready, but the run did not start: {}", with_end_mark(why))
        }
        Outcome::ReadyForNextStart => format!("{story} is Ready and will run at the next Start."),
        // An unknown notice (or a project that is gone) names no ticket.
        Outcome::MovedOn if story.is_empty() => "That notice has moved on. Nothing was done.".to_string(),
        Outcome::MovedOn => format!("{story} has moved on. Nothing was done."),
        Outcome::Refused { why } => why.clone(),
    }
}

/// `s` ending in exactly one mark: its own ('.', '!' or '?'), or a period.
/// Trailing whitespace goes first.
fn with_end_mark(s: &str) -> String {
    let s = s.trim();
    if s.ends_with(['.', '!', '?']) { s.to_string() } else { format!("{s}.") }
}

/// The outcome of what `answers::accept` refused.
fn refusal(story: &str, r: answers::Refused) -> Outcome {
    let why = match r {
        answers::Refused::MovedOn => return Outcome::MovedOn,
        answers::Refused::NotOffered => format!("That answer is not offered for {story}."),
        answers::Refused::NoteTooLong => "The note is too long (2,000 characters at most).".to_string(),
        answers::Refused::WaitsFor(ids) => format!("Answer {} first.", ids.join(", ")),
    };
    Outcome::Refused { why }
}

/// One result, as the app event `answer-result` carries it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Told {
    pub group_id: i64,
    pub notice_id: String,
    pub story: String,
    pub from: Source,
    pub outcome: Outcome,
    pub line: String,
    /// The phone's line offers "Try again" (`to_phone`): a refused Start's
    /// (`NotStarted`), unless it came after the user's Stop. Not in the event.
    #[serde(skip)]
    pub offers_retry: bool,
}

impl Told {
    /// `o` about `story`, worded by `line`; a `NotStarted` offers "Try again".
    pub fn new(group_id: i64, notice_id: &str, story: &str, from: Source, o: Outcome) -> Told {
        Told {
            group_id,
            notice_id: notice_id.to_string(),
            story: story.to_string(),
            from,
            line: line(story, &o),
            offers_retry: matches!(o, Outcome::NotStarted { .. }),
            outcome: o,
        }
    }
}

/// A story of a project as its file says now.
#[derive(Clone, Debug, PartialEq)]
pub struct StoryNow {
    pub id: String,
    pub status: Option<String>,
    pub file: PathBuf,
    /// The ids it depends on (`depends_on`).
    pub depends_on: Vec<String>,
}

/// Everything `answer` needs from the app, so the decisions are tested without one.
/// The one production construction is `AppAnswers` in `lib.rs`.
pub trait AnswerDeps {
    /// Runs `f` with the run state's (`OrchState`) lock held, given its mode and group.
    fn with_run_state(&self, f: &mut dyn FnMut(&str, Option<i64>));
    /// The project, the root and the `wake` flag of the run on the desk, if any.
    fn desk(&self) -> Option<(i64, PathBuf, Arc<AtomicBool>)>;
    /// The project's root (its first component path, where its notices and
    /// records live) and its name.
    fn project(&self, group_id: i64) -> Result<(PathBuf, String), String>;
    /// Every project, with its root.
    fn projects(&self) -> Vec<(i64, PathBuf)>;
    /// The project's stories, read from their files now.
    fn stories(&self, group_id: i64) -> Result<Vec<StoryNow>, String>;
    /// The engines the project's roles name, in any role (no sign-in check).
    fn role_engines(&self, group_id: i64) -> Vec<String>;
    /// Where the edit runs of ticket `story` would write and what they may
    /// not (`orchestrator::edit_reach_for`, as the run's `allowance` reads
    /// it), for checking an "Allow once" again; `None` when it cannot be told.
    fn allow_reach(&self, group_id: i64, story: &str) -> Option<orchestrator::EditReach>;
    /// Play's Start for the project with exactly these story ids (never ▶'s
    /// every ready ticket: an answer and the pump name their tickets). A
    /// named ticket whose dependency cannot run refuses the whole Start.
    fn start(&self, group_id: i64, ids: Vec<String>) -> Result<(), String>;
    /// "Start again"'s Start: Play's Start with these story ids, where a
    /// ticket whose dependency cannot run is skipped with ▶'s line and the
    /// rest start; nothing left is "Nothing is ready to run".
    fn restart(&self, group_id: i64, ids: Vec<String>) -> Result<(), String>;
    /// Tells the result of a "Start again": the app event `answer-result`.
    fn tell_again(&self, t: &ToldAgain);
    /// Tells a result: the app event, and for an answer from Telegram, the phone.
    fn tell_result(&self, t: &Told);
    fn now_ms(&self) -> u64;
    /// The gate that keeps the pump to one at a time.
    fn pump_gate(&self) -> &PumpGate;
    /// A Start just ended in an error: whether the user's Stop cancelled it,
    /// the mark taken (forgotten) as it is read. Such a Start is not offered
    /// again ("Try again"): the user's Stop is not undone.
    fn take_stop_mark(&self) -> bool;
    /// An answer's own Start or a "Start again" was refused (or cancelled):
    /// what waits for that Start is carried out, as after a refused ▶ (spec
    /// §7.4). The app spawns the pump on a thread of its own, as after the
    /// user's Stop when `after_user_stop` (that Stop cancelled the Start, as
    /// `take_stop_mark` read it). The pump's own Start never calls this.
    fn after_refused_start(&self, after_user_stop: bool);
}

fn norm(status: Option<&str>) -> String {
    status.unwrap_or_default().trim().to_lowercase()
}

fn status_of<'a>(stories: &'a [StoryNow], id: &str) -> Option<&'a StoryNow> {
    stories.iter().find(|s| s.id == id)
}

/// `story` and the tickets that go back with it, in that order: every parked
/// ticket whose latest parked notice waits only for tickets already in the
/// list (spec §6.1), transitively. One that still waits for another parked
/// ticket stays out.
fn going_back(root: &Path, story: &str, stories: &[StoryNow]) -> Vec<String> {
    let notices = timeline::list_notifications(root);
    let waits_for = |id: &str| -> Vec<String> {
        notices
            .iter()
            .rev()
            .find(|n| n.story == id && timeline::notice_kind(n) == "parked")
            .map(|n| n.waits_for.clone())
            .unwrap_or_default()
    };
    let mut set = vec![story.to_string()];
    loop {
        let more: Vec<String> = stories
            .iter()
            .filter(|s| !set.contains(&s.id) && norm(s.status.as_deref()) == "needs_human")
            .filter(|s| {
                let w = waits_for(&s.id);
                !w.is_empty() && w.iter().all(|x| set.contains(x))
            })
            .map(|s| s.id.clone())
            .collect();
        if more.is_empty() {
            return set;
        }
        set.extend(more);
    }
}

/// Stores on `story`'s record of `notice_id` the tickets set Ready with it
/// (`ids` but `story`), under `TAKE`, its state kept. Added to what is
/// stored, never fewer: a later carrying-out finds those already Ready and
/// `going_back` no longer names them.
fn note_with(root: &Path, story: &str, notice_id: &str, ids: &[String]) {
    let _take = TAKE.lock().unwrap_or_else(|p| p.into_inner());
    let Some(mut a) = answers::load(root, story) else { return };
    if a.notice_id != notice_id {
        return;
    }
    let before = a.with.len();
    for id in ids.iter().filter(|i| i.as_str() != story) {
        if !a.with.contains(id) {
            a.with.push(id.clone());
        }
    }
    if a.with.len() != before {
        if let Err(e) = answers::store(root, &a) {
            eprintln!("[mezkaa] answer: the tickets that went back with {story} could not be saved: {e}");
        }
    }
}

/// The stored tickets that went back with `rec` and can still run with it:
/// those whose story is `ready`, less any that depends (directly or through
/// another) on a stored one that is not, so a named Start is never refused
/// for them. A ticket that moved on is left out; the rest start.
fn rides_with(rec: &Answer, stories: &[StoryNow]) -> Vec<String> {
    let mut keep: Vec<&StoryNow> = rec
        .with
        .iter()
        .filter_map(|id| status_of(stories, id))
        .filter(|s| norm(s.status.as_deref()) == "ready")
        .collect();
    loop {
        let n = keep.len();
        let kept: Vec<String> = keep.iter().map(|s| s.id.clone()).collect();
        keep.retain(|s| s.depends_on.iter().all(|dep| !rec.with.contains(dep) || kept.contains(dep)));
        if keep.len() == n {
            return keep.into_iter().map(|s| s.id.clone()).collect();
        }
    }
}

/// What a Start carries for a waiting record: its ticket and what goes back
/// with it now (`going_back`), then the stored tickets that went back with it
/// before (`rides_with`), once each.
fn carried(root: &Path, rec: &Answer, stories: &[StoryNow]) -> Vec<String> {
    let mut ids = going_back(root, &rec.story, stories);
    for id in rides_with(rec, stories) {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

/// What `set_ready` found: the files were set, or a run is active (its mode
/// and group, as seen under the lock) and nothing was written.
#[derive(Debug, PartialEq)]
enum SetReady {
    Done,
    Active(String, Option<i64>),
}

/// Sets the files of `ids` to `ready` (ids without a file are skipped), under
/// the run state's lock and only while no run is active, as the Board's hand
/// move writes a status: a Start that began since the caller looked owns
/// these files now, so nothing is written and the caller reports the wait
/// that mode means (`while_active`); that run, or the pump after it, carries
/// the record out. `Err` = a write failed.
fn set_ready(d: &dyn AnswerDeps, stories: &[StoryNow], ids: &[String]) -> Result<SetReady, String> {
    let files: Vec<PathBuf> = ids.iter().filter_map(|id| status_of(stories, id)).map(|s| s.file.clone()).collect();
    let mut out: Result<SetReady, String> = Ok(SetReady::Done);
    d.with_run_state(&mut |mode, group| {
        out = if mode == "stopped" {
            files.iter().try_for_each(|f| crate::stories::set_story_status(f, "ready")).map(|_| SetReady::Done)
        } else {
            Ok(SetReady::Active(mode.to_string(), group))
        };
    });
    out
}

fn tell(d: &dyn AnswerDeps, group_id: i64, notice_id: &str, story: &str, from: Source, o: Outcome) -> Outcome {
    d.tell_result(&Told::new(group_id, notice_id, story, from, o.clone()));
    o
}

/// The acceptance step, under the run state's lock (spec §7.1): the story's
/// status and its latest parked notice, `answers::accept`, the engine against
/// the project's roles, the path of "Allow once" against the run's own rule
/// (`orchestrator::allow_once_ok` with `reach`, spec §6.3), then the notice
/// marked answered, then the record stored. Marked first: a store that fails
/// then leaves an answered notice and no record (nothing is carried out, and
/// told so), never a record a second answer to the same notice could also be
/// accepted beside.
#[allow(clippy::too_many_arguments)]
fn accept_step(
    d: &dyn AnswerDeps,
    root: &Path,
    group_id: i64,
    story: &str,
    notice_id: &str,
    kind: &Kind,
    note: Option<&str>,
    from: Source,
    roles: &[String],
    reach: Option<&orchestrator::EditReach>,
) -> Result<(Answer, Vec<StoryNow>), Outcome> {
    let stories = d.stories(group_id).map_err(|_| Outcome::MovedOn)?;
    let status = status_of(&stories, story).and_then(|s| s.status.clone());
    let latest = timeline::latest_parked(root, story);
    let a = answers::accept(status.as_deref(), latest.as_ref(), notice_id, kind.clone(), note, from, d.now_ms())
        .map_err(|r| refusal(story, r))?;
    if let Kind::Engine(e) = kind {
        if !roles.contains(e) {
            return Err(refusal(story, answers::Refused::NotOffered));
        }
    }
    if *kind == Kind::Allow {
        // The path is the notice's (`accept` took it from there), checked as the run checks it.
        let ok = a.allow_path.as_deref().zip(reach).is_some_and(|(p, r)| orchestrator::allow_once_ok(p, r));
        if !ok {
            return Err(refusal(story, answers::Refused::NotOffered));
        }
    }
    let answered = answers::Answered { kind: a.kind.clone(), note: a.note.clone(), from, ts_ms: a.ts_ms };
    if !timeline::mark_answered(root, notice_id, &answered) {
        return Err(Outcome::MovedOn);
    }
    store_waiting(root, &a).map_err(|why| Outcome::Refused { why: format!("The answer could not be saved: {why}") })?;
    Ok((a, stories))
}

/// Accept (one step under the run state's lock) and carry out. Never called on a run's thread or the poller's.
///
/// Carrying out, by the mode and group seen under the lock: this project's
/// run is running and on the desk → its `wake` is raised and the run takes
/// the record itself (`GoingBack`); no run → `start_for`; this project's
/// Start is preparing → `Waits(Starting)` (it, or its run's first pass,
/// takes the record); halting, or running with no desk (its thread is
/// ending) → `Waits(Ending)`; another project's run → `Waits(OtherProject)`.
/// A waiting record is carried out by `pump` after that run ends. Every
/// outcome is told (`tell_result`) and returned.
pub fn answer(
    d: &dyn AnswerDeps,
    group_id: i64,
    notice_id: &str,
    kind: Kind,
    note: Option<String>,
    from: Source,
) -> Outcome {
    let (root, _) = match d.project(group_id) {
        Ok(p) => p,
        Err(_) => return tell(d, group_id, notice_id, "", from, Outcome::MovedOn),
    };
    let story = timeline::list_notifications(&root)
        .into_iter()
        .find(|n| n.id == notice_id)
        .map(|n| n.story)
        .unwrap_or_default();
    // A pending key rename refuses first (project keys spec §4.4): no id is read or written.
    if let Some(why) = crate::rekey::pending(&root) {
        return tell(d, group_id, notice_id, &story, from, Outcome::Refused { why });
    }
    // Read before the lock: the roles and the ticket's reach come from the
    // database and the files (`Db` is taken after `OrchState` only), and
    // they do not depend on the run state.
    let roles = if matches!(kind, Kind::Engine(_)) { d.role_engines(group_id) } else { Vec::new() };
    let reach = if kind == Kind::Allow { d.allow_reach(group_id, &story) } else { None };
    let mut seen: (String, Option<i64>) = ("stopped".into(), None);
    let mut accepted: Result<(Answer, Vec<StoryNow>), Outcome> = Err(Outcome::MovedOn);
    d.with_run_state(&mut |mode, group| {
        seen = (mode.to_string(), group);
        accepted =
            accept_step(d, &root, group_id, &story, notice_id, &kind, note.as_deref(), from, &roles, reach.as_ref());
    });
    let o = match accepted {
        Err(o) => o,
        Ok((_, stories)) => carry_out(d, group_id, &root, &story, notice_id, &stories, &seen.0, seen.1),
    };
    if matches!(o, Outcome::Waits { .. }) {
        note_waits(notice_id);
    }
    tell(d, group_id, notice_id, &story, from, o)
}

/// `stories` are those the acceptance step read under the lock.
#[allow(clippy::too_many_arguments)]
fn carry_out(
    d: &dyn AnswerDeps,
    group_id: i64,
    root: &Path,
    story: &str,
    notice_id: &str,
    stories: &[StoryNow],
    mode: &str,
    group: Option<i64>,
) -> Outcome {
    if mode == "stopped" {
        return start_for(d, group_id, root, story, notice_id);
    }
    while_active(d, group_id, root, story, stories, mode, group)
}

/// What an accepted answer becomes while a run is active (`mode` and `group`
/// as seen under the lock): this project's run is running and on the desk →
/// its `wake` is raised (`GoingBack`); this project's Start is preparing →
/// `Waits(Starting)`; another project's run → `Waits(OtherProject)`;
/// otherwise `Waits(Ending)`. The record stays Waiting for that run or the
/// pump after it.
fn while_active(
    d: &dyn AnswerDeps,
    group_id: i64,
    root: &Path,
    story: &str,
    stories: &[StoryNow],
    mode: &str,
    group: Option<i64>,
) -> Outcome {
    if let Some(other) = group.filter(|g| *g != group_id) {
        let name = d.project(other).map(|(_, n)| n).unwrap_or_default();
        return Outcome::Waits { why: Wait::OtherProject(name) };
    }
    match mode {
        "preparing" => Outcome::Waits { why: Wait::Starting },
        "running" => match d.desk() {
            // The run takes the records of its own root only.
            Some((g, live_root, wake)) if g == group_id && live_root == root => {
                let blocked = going_back(root, story, stories).len().saturating_sub(1);
                wake.store(true, std::sync::atomic::Ordering::SeqCst);
                Outcome::GoingBack { blocked }
            }
            _ => Outcome::Waits { why: Wait::Ending },
        },
        _ => Outcome::Waits { why: Wait::Ending },
    }
}

/// No run: the ticket and the tickets that go back with it are set `ready`,
/// then Play's Start with exactly those ids (spec §7.3). The record stays
/// Waiting either way, until a Start takes it. A Start that began since the
/// acceptance step keeps the files as they are: the answer waits for it
/// (`while_active`). A refused (or cancelled) Start, or files that could not
/// be read or set, end with `after_refused_start`, so an answer told it
/// waits for this Start is carried out or told it did not start (spec §7.4).
/// The tickets set Ready with it are stored on its record (`note_with`), so
/// a later carrying-out starts them too.
fn start_for(d: &dyn AnswerDeps, group_id: i64, root: &Path, story: &str, notice_id: &str) -> Outcome {
    let started = d.stories(group_id).and_then(|stories| {
        let ids = going_back(root, story, &stories);
        match set_ready(d, &stories, &ids)? {
            SetReady::Done => {
                note_with(root, story, notice_id, &ids);
                d.start(group_id, ids).map(|_| Outcome::Started)
            }
            SetReady::Active(mode, group) => Ok(while_active(d, group_id, root, story, &stories, &mode, group)),
        }
    });
    started.unwrap_or_else(|why| {
        let by_user = d.take_stop_mark();
        d.after_refused_start(by_user);
        refused_start(why, by_user)
    })
}

/// What a refused Start is told: `NotStarted`, or, when the user's Stop
/// cancelled it, `ReadyForNextStart` (the tickets are Ready, the answer rides
/// the next Start), which offers no "Try again".
fn refused_start(why: String, by_user: bool) -> Outcome {
    if by_user { Outcome::ReadyForNextStart } else { Outcome::NotStarted { why } }
}

// ---- Start again (spec §9) ---------------------------------------------------

/// What became of a "Start again".
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Again {
    Started,
    NotStarted { why: String },
    /// Another run started since, the notice was answered, or it is not offered.
    RunSince,
}

/// The line the user is told for `a`.
pub fn again_line(a: &Again) -> String {
    match a {
        Again::Started => "Started the run.".to_string(),
        Again::NotStarted { why } => format!("The run did not start: {}", with_end_mark(why)),
        Again::RunSince => "A run has started since. Nothing was done.".to_string(),
    }
}

/// A "Start again" result, as the app event `answer-result` carries it: the
/// fields of `Told` (`story` is always empty), `outcome` tagged as `Again`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ToldAgain {
    pub group_id: i64,
    pub notice_id: String,
    pub story: String,
    pub from: Source,
    pub outcome: Again,
    pub line: String,
}

/// Whether a `run_stopped` notice may offer "Start again": its session is the
/// project's latest run and no run is active.
pub fn may_start_again(n: &timeline::Notification, latest_session: Option<&str>, mode: &str) -> bool {
    timeline::notice_kind(n) == "run_stopped"
        && n.answered.is_none()
        && n.session.is_some()
        && n.session.as_deref() == latest_session
        && mode == "stopped"
}

/// The tickets of a run's board whose work was not finished when it
/// stopped, in board order: every one that has not reached `InReview` (the
/// board's own "done", the phase `dep_satisfied` counts). Parked and errored
/// tickets are kept; a Start leaves out what is not playable.
pub fn unfinished(loops: &[StoryLoop]) -> Vec<String> {
    loops.iter().filter(|l| l.phase != Phase::InReview).map(|l| l.id.clone()).collect()
}

/// Start again: under the run state's lock the notice is checked
/// (`may_start_again`), its `unfinished` list read and the notice marked
/// answered (`Kind::Retry`); then, with the lock dropped, Play's Start with
/// that list as its selection, plus every ticket that holds a `Waiting`
/// answer (which that Start's `apply_at_start` then takes) and the tickets
/// stored to ride with it (`rides_with`), never with no
/// selection (`AnswerDeps::restart`: a ticket waiting on one that cannot run
/// is skipped, as ▶ skips it; an empty list is refused "Nothing is ready to
/// run"). A refused
/// Start is opened again and pumps (`after_refused_start`). Told once
/// (`tell_again`). Never called on a run's thread or the poller's.
pub fn start_again(d: &dyn AnswerDeps, group_id: i64, notice_id: &str, from: Source) -> Again {
    let a = start_again_inner(d, group_id, notice_id, from);
    d.tell_again(&ToldAgain {
        group_id,
        notice_id: notice_id.to_string(),
        story: String::new(),
        from,
        line: again_line(&a),
        outcome: a.clone(),
    });
    a
}

fn start_again_inner(d: &dyn AnswerDeps, group_id: i64, notice_id: &str, from: Source) -> Again {
    let Ok((root, _)) = d.project(group_id) else { return Again::RunSince };
    if let Some(why) = crate::rekey::pending(&root) {
        return Again::NotStarted { why };
    }
    let mut marked = false;
    let mut ids: Vec<String> = Vec::new();
    d.with_run_state(&mut |mode, _| {
        let Some(n) = timeline::list_notifications(&root).into_iter().find(|n| n.id == notice_id) else { return };
        let latest = timeline::sessions(&root).into_iter().next();
        if !may_start_again(&n, latest.as_deref(), mode) {
            return;
        }
        let answered = answers::Answered { kind: Kind::Retry, note: None, from, ts_ms: d.now_ms() };
        marked = timeline::mark_answered(&root, notice_id, &answered);
        ids = n.unfinished;
    });
    if !marked {
        return Again::RunSince;
    }
    // A ticket off that board can hold a `Waiting` answer (its own Start was
    // refused, so it is Ready): this Start takes it too, or nothing would
    // until a later ▶.
    // With the tickets that went back with it when it was first carried out.
    let stories = d.stories(group_id).unwrap_or_default();
    for a in answers::all(&root).into_iter().filter(|a| a.state == State::Waiting) {
        let mut theirs = vec![a.story.clone()];
        theirs.extend(rides_with(&a, &stories));
        for id in theirs {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    match d.restart(group_id, ids) {
        Ok(()) => Again::Started,
        Err(why) => {
            // Open again, so the button can be pressed once the cause is fixed.
            timeline::clear_answered(&root, notice_id);
            // An answer told it waits for this Start is carried out now.
            let by_user = d.take_stop_mark();
            d.after_refused_start(by_user);
            Again::NotStarted { why }
        }
    }
}

/// Keeps the pump to one at a time. A call while one runs leaves word
/// (`ask`) and returns; the running one looks again before it ends. A
/// pending call after the user's Stop wins over a pending plain one, so a
/// merged pass never starts a run the user's Stop should have kept from
/// starting.
pub struct PumpGate {
    running: AtomicBool,
    /// 0 nothing asked, 1 a pass, 2 a pass after the user's Stop.
    asked: AtomicU8,
}

impl PumpGate {
    pub const fn new() -> Self {
        PumpGate { running: AtomicBool::new(false), asked: AtomicU8::new(0) }
    }

    fn ask(&self, after_user_stop: bool) {
        self.asked.fetch_max(if after_user_stop { 2 } else { 1 }, SeqCst);
    }

    /// The next pass asked for, if any (true: after the user's Stop).
    fn next(&self) -> Option<bool> {
        match self.asked.swap(0, SeqCst) {
            0 => None,
            n => Some(n == 2),
        }
    }
}

impl Default for PumpGate {
    fn default() -> Self {
        Self::new()
    }
}

/// The app's one gate.
pub static PUMP: PumpGate = PumpGate::new();

/// Frees the gate when dropped (a panic too).
struct GateFree<'a>(&'a AtomicBool);

impl Drop for GateFree<'_> {
    fn drop(&mut self) {
        self.0.store(false, SeqCst);
    }
}

/// Carry out what is still Waiting for stopped projects: after a run's end, after a refused Start, and at launch.
///
/// One at a time (`PumpGate`). Nothing while a run is active (its end pumps
/// again); a Start that began after the pump looked keeps the files, and
/// what this pass would have carried out is told the wait that run means.
/// Projects in the order of their oldest waiting answer. A record
/// whose ticket is neither `needs_human` nor `ready`, or whose story file is
/// gone, is removed and told "moved on". A `needs_human` ticket's record has
/// not been carried out yet: after the user's Stop its files are set `ready`
/// and nothing starts (`ReadyForNextStart`); otherwise the first such
/// project gets one Start whose selection is every waiting ticket of it with
/// what goes back with each, so the rest ride that Start (`apply_at_start`
/// takes them). A refused Start is told and the next project is tried. A
/// `ready` ticket's record was carried out already (a refused Start, or after
/// a Stop): it waits for the next Start of any kind and only rides along.
/// Never called on a run's thread, the poller's or the main thread.
pub fn pump(d: &dyn AnswerDeps, after_user_stop: bool) {
    d.pump_gate().ask(after_user_stop);
    drain(d);
}

/// Runs the passes asked for, one pump at a time: returns at once when
/// another holds the gate (that one looks again before it ends).
fn drain(d: &dyn AnswerDeps) {
    let gate = d.pump_gate();
    loop {
        if gate.running.swap(true, SeqCst) {
            return;
        }
        {
            let _free = GateFree(&gate.running);
            while let Some(stop) = gate.next() {
                pump_once(d, stop);
            }
        }
        // A call that left word just before the gate was freed: look again.
        if gate.asked.load(SeqCst) == 0 {
            return;
        }
    }
}

/// Removes a Waiting record the pump read, under `TAKE`, unless it changed since.
fn drop_waiting(root: &Path, rec: &Answer) {
    let _take = TAKE.lock().unwrap_or_else(|p| p.into_inner());
    remove_if_same(root, rec);
}

/// The time of the oldest of `w` (not assumed sorted).
fn oldest_ts(w: &[Answer]) -> u64 {
    w.iter().map(|a| a.ts_ms).min().unwrap_or(0)
}

fn pump_once(d: &dyn AnswerDeps, after_user_stop: bool) {
    let mut active = true;
    d.with_run_state(&mut |mode, _| active = mode != "stopped");
    if active {
        return;
    }
    let mut work: Vec<(i64, PathBuf, Vec<Answer>)> = d
        .projects()
        .into_iter()
        .filter_map(|(g, root)| {
            // A project whose key rename is pending is left as it is (project keys spec §4.4).
            if crate::rekey::pending(&root).is_some() {
                return None;
            }
            let w = waiting(&root);
            (!w.is_empty()).then_some((g, root, w))
        })
        .collect();
    work.sort_by_key(|(_, _, w)| oldest_ts(w));
    for (group_id, root, recs) in work {
        if pump_project(d, group_id, &root, recs, after_user_stop) {
            return;
        }
    }
}

/// The `Waiting` records of a project.
fn waiting(root: &Path) -> Vec<Answer> {
    answers::all(root).into_iter().filter(|a| a.state == State::Waiting).collect()
}

/// One project's part of a pump pass, with its `Waiting` records `recs`.
/// True when the pass ends here: a Start was made, a run is active, or the
/// user's Stop cancelled this project's Start.
fn pump_project(d: &dyn AnswerDeps, group_id: i64, root: &Path, recs: Vec<Answer>, after_user_stop: bool) -> bool {
    let Ok(stories) = d.stories(group_id) else { return false };
    let mut live: Vec<(Answer, bool)> = Vec::new();
    for rec in recs {
        match status_of(&stories, &rec.story).map(|s| norm(s.status.as_deref())) {
            // Not carried out yet: still parked, or Ready because a Start
            // took it and was refused while its user was told it waits.
            Some(s) if s == "needs_human" || s == "ready" => {
                let fresh = s == "needs_human" || waits_told(&rec.notice_id);
                live.push((rec, fresh));
            }
            _ => {
                drop_waiting(root, &rec);
                claim_waits(&rec.notice_id);
                tell(d, group_id, &rec.notice_id, &rec.story, rec.from, Outcome::MovedOn);
            }
        }
    }
    let fresh: Vec<&Answer> = live.iter().filter(|(_, f)| *f).map(|(a, _)| a).collect();
    if fresh.is_empty() {
        return false;
    }
    // Claimed before the Start, whose take then tells nothing more.
    for rec in &fresh {
        claim_waits(&rec.notice_id);
    }
    // A Start that began since the look above owns the files: what it
    // means is told, and that run (or the pump after it) carries it out.
    let wait = |rec: &Answer, mode: &str, group: Option<i64>| {
        let o = while_active(d, group_id, root, &rec.story, &stories, mode, group);
        if matches!(o, Outcome::Waits { .. }) {
            note_waits(&rec.notice_id);
        }
        tell(d, group_id, &rec.notice_id, &rec.story, rec.from, o);
    };
    if after_user_stop {
        for rec in fresh {
            let back = going_back(root, &rec.story, &stories);
            match set_ready(d, &stories, &back) {
                Ok(SetReady::Done) => {
                    note_with(root, &rec.story, &rec.notice_id, &back);
                    tell(d, group_id, &rec.notice_id, &rec.story, rec.from, Outcome::ReadyForNextStart);
                }
                Ok(SetReady::Active(mode, group)) => wait(rec, &mode, group),
                Err(why) => {
                    // The same line, without "Try again": the user's Stop is not undone.
                    let t = Told::new(group_id, &rec.notice_id, &rec.story, rec.from, Outcome::NotStarted { why });
                    d.tell_result(&Told { offers_retry: false, ..t });
                }
            }
        }
        return false;
    }
    // Every live record's ticket, what goes back with it now, and what went
    // back with it when it was first carried out (`carried`). Only the first
    // two are set Ready: the stored riders are Ready already (`rides_with`
    // keeps only those), so their files are not written again and a hand
    // move made since stays.
    let mut back: Vec<String> = Vec::new();
    let mut ids: Vec<String> = Vec::new();
    for (rec, _) in &live {
        for id in going_back(root, &rec.story, &stories) {
            if !back.contains(&id) {
                back.push(id);
            }
        }
        for id in carried(root, rec, &stories) {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    // The pump's own Start: a refusal is told, and never pumps again.
    let started = set_ready(d, &stories, &back).and_then(|set| match set {
        SetReady::Done => {
            for (rec, _) in &live {
                note_with(root, &rec.story, &rec.notice_id, &going_back(root, &rec.story, &stories));
            }
            d.start(group_id, ids).map(|_| None)
        }
        SetReady::Active(mode, group) => Ok(Some((mode, group))),
    });
    match started {
        Ok(None) => {
            // Only what this pass carries out: a record riding along was told already.
            for rec in fresh {
                tell(d, group_id, &rec.notice_id, &rec.story, rec.from, Outcome::Started);
            }
            true
        }
        Ok(Some((mode, group))) => {
            for rec in fresh {
                wait(rec, &mode, group);
            }
            // A run is active: its end pumps again.
            true
        }
        Err(why) => {
            // Cancelled by the user's Stop: Ready for the next Start, and no
            // other project is started in this pass.
            let by_user = d.take_stop_mark();
            for rec in fresh {
                tell(d, group_id, &rec.notice_id, &rec.story, rec.from, refused_start(why.clone(), by_user));
            }
            by_user
        }
    }
}

// ---- "Try again" under a refused Start's line (the phone) --------------------

/// What the phone is told of `t`: nothing for an answer given in the app (it
/// is told there only); otherwise its line, and whether the line offers "Try
/// again" (`retry_start`). Only a refused Start's line does (`NotStarted`:
/// the answer was accepted and waits, and the phone has no ▶); one after the
/// user's Stop (`ReadyForNextStart`) does not, so the Stop is not undone.
pub fn to_phone(t: &Told) -> Option<(&str, bool)> {
    (t.from == Source::Telegram).then_some((t.line.as_str(), t.offers_retry))
}

/// What a "Try again" under a refused Start's line did.
#[derive(Clone, Debug, PartialEq)]
pub enum Retry {
    /// Carried out as the pump does: every line went out through `tell_result`.
    Told,
    /// Nothing was left to do: the one line for the tap, told to it alone.
    Nothing(String),
}

/// Whether the answer to `notice_id` (ticket `story`) is still accepted and
/// not carried out: its record is `Waiting` and answers that notice. A read
/// of the record only (the tap's button is kept or removed by it).
pub fn answer_waits(root: &Path, story: &str, notice_id: &str) -> bool {
    answers::load(root, story).is_some_and(|a| a.state == State::Waiting && a.notice_id == notice_id)
}

/// The wait a run active now means for an accepted answer whose ticket is
/// Ready and on no board of it (its Start was refused, so that run's Start
/// did not take it): another project's run, this project's Start preparing
/// (which may take it), or this project's run, whose end pumps.
fn wait_for_run(d: &dyn AnswerDeps, group_id: i64, mode: &str, group: Option<i64>) -> Outcome {
    if let Some(other) = group.filter(|g| *g != group_id) {
        let name = d.project(other).map(|(_, n)| n).unwrap_or_default();
        return Outcome::Waits { why: Wait::OtherProject(name) };
    }
    let why = if mode == "preparing" { Wait::Starting } else { Wait::Ending };
    Outcome::Waits { why }
}

/// "Try again" under a refused Start's line, from the phone (spec §7.4): no
/// new power, the Start of an answer already accepted is tried again. What
/// waits for that project is carried out exactly as the pump does
/// (`pump_project`, under the pump's gate), the tapped answer counted as not
/// yet carried out (`note_waits`), and told as the pump tells it.
///
/// Nothing is left to do (`Retry::Nothing`, its line for the tap alone) when
/// the notice or project is unknown, the ticket moved on (its status, or a
/// newer park; a record of a moved-on ticket is removed, as the pump does),
/// or the answer was carried out since (its record taken by a Start, or
/// gone). A run active now is not an error: the answer waits for it (told
/// `Waits`; that run's Start or the pump after its end carries it out).
/// Never on a run's thread or the poller's; no lock is held across a Start.
pub fn retry_start(d: &dyn AnswerDeps, group_id: i64, notice_id: &str) -> Retry {
    let gone = || Retry::Nothing(line("", &Outcome::MovedOn));
    let Ok((root, _)) = d.project(group_id) else { return gone() };
    if let Some(why) = crate::rekey::pending(&root) {
        return Retry::Nothing(why);
    }
    let Some(n) = timeline::list_notifications(&root).into_iter().find(|n| n.id == notice_id) else { return gone() };
    let story = n.story;
    let moved = || Retry::Nothing(line(&story, &Outcome::MovedOn));
    let Ok(stories) = d.stories(group_id) else { return moved() };
    let rec = answers::load(&root, &story).filter(|a| a.notice_id == notice_id && a.state == State::Waiting);
    let status = status_of(&stories, &story).map(|s| norm(s.status.as_deref()));
    if !matches!(status.as_deref(), Some("ready" | "needs_human")) {
        if let Some(rec) = &rec {
            drop_waiting(&root, rec);
            claim_waits(notice_id);
        }
        return moved();
    }
    if timeline::latest_parked(&root, &story).is_none_or(|l| l.id != notice_id) {
        return moved();
    }
    let Some(rec) = rec else {
        return Retry::Nothing(format!("A run for {story} has started since. Nothing was done."));
    };
    // From here the tapped answer counts as not carried out: this pass, the
    // pump running now, or the pump after an active run's end carries it out.
    note_waits(notice_id);
    let mut active: Option<(String, Option<i64>)> = None;
    d.with_run_state(&mut |mode, group| {
        if mode != "stopped" {
            active = Some((mode.to_string(), group));
        }
    });
    if let Some((mode, group)) = active {
        tell(d, group_id, notice_id, &story, rec.from, wait_for_run(d, group_id, &mode, group));
        return Retry::Told;
    }
    let gate = d.pump_gate();
    if gate.running.swap(true, SeqCst) {
        // The pump running now looks again and carries it out.
        gate.ask(false);
        return Retry::Told;
    }
    {
        let _free = GateFree(&gate.running);
        pump_project(d, group_id, &root, waiting(&root), false);
    }
    // Word left by a pump called meanwhile.
    if gate.asked.load(SeqCst) != 0 {
        drain(d);
    }
    Retry::Told
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::answers::{Kind, Offer, Source, State};
    use crate::orchestrator::Phase;
    use std::sync::atomic::Ordering;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mezkaa_answer_run_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("stories")).unwrap();
        d
    }

    /// A loop built from a story file in `root/stories`, as a Start builds it.
    fn story(root: &Path, id: &str, status: &str, feature: &str, deps: &[&str]) -> StoryLoop {
        let f = root.join("stories").join(format!("{id}.md"));
        let parked = if status == "needs_human" { "parked_reason: \"stuck\"\n" } else { "" };
        std::fs::write(
            &f,
            format!(
                "---\nid: {id}\ntitle: T {id}\nfeature: \"{feature}\"\nstatus: {status}\n{parked}depends_on: [{}]\n---\nbody\n",
                deps.join(", ")
            ),
        )
        .unwrap();
        StoryLoop::from_parsed(&crate::stories::parse_story_file(&f).unwrap(), 0)
    }

    fn file_status(l: &StoryLoop) -> Option<String> {
        crate::stories::parse_story_file(Path::new(&l.file)).unwrap().frontmatter.status
    }

    fn notice(root: &Path, id: &str, offer: Offer) -> String {
        crate::timeline::notify_parked(root, id, "t", "stuck", &[], None, &offer).id
    }

    fn record(root: &Path, story: &str, notice_id: &str, kind: Kind, note: Option<&str>, state: State) -> Answer {
        let a = Answer {
            story: story.into(),
            notice_id: notice_id.into(),
            kind,
            note: note.map(String::from),
            allow_path: None,
            from: Source::Telegram,
            ts_ms: 1_800_000_000_000,
            state,
            with: vec![],
        };
        answers::store(root, &a).unwrap();
        a
    }

    fn engines(e: &[&str]) -> Vec<String> {
        e.iter().map(|s| s.to_string()).collect()
    }

    /// A Judge event of `kind` for `story` (`JudgeEvent::kind` is private to the orchestrator).
    fn event(kind: &str, story: &str) -> JudgeEvent {
        let mut e = JudgeEvent::stopped();
        e.kind = kind.into();
        e.story = Some(story.into());
        e
    }

    fn kinds(events: &[JudgeEvent]) -> Vec<String> {
        events.iter().map(|e| e.kind.clone()).collect()
    }

    /// The user's roles: claude writes, codex reviews.
    fn roles() -> Roles {
        roles_of(&["claude"], &["codex"])
    }

    fn roles_of(implementers: &[&str], reviewers: &[&str]) -> Roles {
        Roles {
            orchestrator: "codex".into(),
            munazir: "codex".into(),
            implementers: engines(implementers),
            reviewers: engines(reviewers),
        }
    }

    fn start(root: &Path, loops: &mut [StoryLoop], eng: &[&str]) -> (Vec<WentBack>, Vec<JudgeEvent>) {
        let mut events = vec![];
        let at = apply_at_start(root, loops, &engines(eng), &roles(), &mut |e| events.push(e));
        (at.went, events)
    }

    fn take(root: &Path, board: &Mutex<Vec<StoryLoop>>, eng: &[&str]) -> (Vec<String>, Vec<JudgeEvent>) {
        let mut events = vec![];
        let slugs = take_waiting(root, board, &engines(eng), &roles(), &mut |e| events.push(e)).slugs;
        (slugs, events)
    }

    fn state_of(root: &Path, story: &str) -> Option<State> {
        answers::load(root, story).map(|a| a.state)
    }

    #[test]
    fn a_start_applies_a_waiting_record_and_marks_it_in_force() {
        let root = tmp("start_waiting");
        let n = notice(&root, "A", Offer::default());
        record(&root, "A", &n, Kind::Retry, Some("use the v2 api"), State::Waiting);
        let mut loops = vec![story(&root, "A", "needs_human", "Login", &[])];
        assert!(matches!(loops[0].phase, Phase::Parked(_)));
        let (went, events) = start(&root, &mut loops, &["claude", "codex"]);
        assert_eq!(went, vec![WentBack { back: vec!["A".into()], stayed: vec![] }]);
        assert_eq!(loops[0].phase, Phase::Ready);
        assert_eq!(loops[0].owner_note.as_deref(), Some("use the v2 api"));
        assert_eq!(file_status(&loops[0]).as_deref(), Some("ready"));
        assert_eq!(state_of(&root, "A"), Some(State::InForce), "taken");
        assert_eq!(kinds(&events), vec!["answered"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A Start's board: A with a Waiting record (this Start takes it), B with
    /// an InForce one (a crash's auto-resume: applied again, not taken).
    fn two_answers(root: &Path) -> (Vec<StoryLoop>, AtStart) {
        let na = notice(root, "A", Offer::default());
        let nb = notice(root, "B", Offer::default());
        record(root, "A", &na, Kind::Retry, Some("a"), State::Waiting);
        record(root, "B", &nb, Kind::Retry, Some("b"), State::InForce);
        let mut loops = vec![story(root, "A", "needs_human", "Login", &[]), story(root, "B", "in_progress", "Login", &[])];
        let at = apply_at_start(root, &mut loops, &engines(&["claude", "codex"]), &roles(), &mut |_| {});
        (loops, at)
    }

    #[test]
    fn a_refused_start_puts_its_records_back_to_waiting() {
        let root = tmp("refused_start");
        let (loops, at) = two_answers(&root);
        assert_eq!(at.taken, vec!["A".to_string()], "only what this Start took");
        let mut takes = StartTakes::new(&root);
        takes.add(at.taken);
        assert_eq!(state_of(&root, "A"), Some(State::InForce));
        drop(takes); // Start refused: an early return.
        assert_eq!(state_of(&root, "A"), Some(State::Waiting), "back to waiting, for the pump");
        assert_eq!(state_of(&root, "B"), Some(State::InForce), "a record it did not take stays as it was");
        assert_eq!(file_status(&loops[0]).as_deref(), Some("ready"), "the story file stays ready");
        // A panic on the way does the same.
        let (_, at) = two_answers(&root);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut takes = StartTakes::new(&root);
            takes.add(at.taken);
            panic!("Start panics");
        }));
        assert!(r.is_err());
        assert_eq!(state_of(&root, "A"), Some(State::Waiting));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_start_that_runs_keeps_them_in_force() {
        let root = tmp("start_runs");
        let (_, at) = two_answers(&root);
        let mut takes = StartTakes::new(&root);
        takes.add(at.taken);
        takes.disarm(); // The Start entered `running`.
        drop(takes);
        assert_eq!(state_of(&root, "A"), Some(State::InForce));
        assert_eq!(state_of(&root, "B"), Some(State::InForce));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_start_leaves_an_in_force_record_applied_too() {
        // A crash's auto-resume: the record was taken by the run that crashed.
        let root = tmp("start_in_force");
        let n = notice(&root, "A", Offer::default());
        record(&root, "A", &n, Kind::Retry, Some("note"), State::InForce);
        // The run that crashed had set the file to `ready`; it was mid-run.
        let mut loops = vec![story(&root, "A", "in_progress", "Login", &[])];
        let (went, events) = start(&root, &mut loops, &["claude", "codex"]);
        assert_eq!(went.len(), 1);
        assert_eq!(loops[0].phase, Phase::Ready);
        assert_eq!(loops[0].owner_note.as_deref(), Some("note"), "applied again");
        assert_eq!(state_of(&root, "A"), Some(State::InForce), "kept in force, not taken");
        assert_eq!(kinds(&events), vec!["answered"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_in_force_record_of_a_ticket_that_parked_again_is_dropped_at_start() {
        // A park whose `answer_done` never reached `record_judge` (a crash
        // between the two) leaves the record in force; the park's notice ends it.
        let root = tmp("start_stale");
        let old = notice(&root, "A", Offer::default());
        record(&root, "A", &old, Kind::Retry, None, State::InForce);
        notice(&root, "A", Offer::default());
        let mut loops = vec![story(&root, "A", "needs_human", "Login", &[])];
        let (went, events) = start(&root, &mut loops, &["claude", "codex"]);
        assert!(went.is_empty());
        assert!(events.is_empty(), "{:?}", kinds(&events));
        assert!(matches!(loops[0].phase, Phase::Parked(_)), "the new park stands");
        assert_eq!(answers::load(&root, "A"), None, "the stale record is removed");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn take_waiting_applies_once() {
        let root = tmp("take_once");
        let n = notice(&root, "A", Offer::default());
        record(&root, "A", &n, Kind::Retry, Some("n"), State::Waiting);
        let board = Mutex::new(vec![story(&root, "A", "needs_human", "Login", &[])]);
        let (_, events) = take(&root, &board, &["claude", "codex"]);
        assert_eq!(kinds(&events), vec!["answered"]);
        assert_eq!(board.lock().unwrap()[0].phase, Phase::Ready);
        assert_eq!(board.lock().unwrap()[0].attempts.len(), 1);
        assert_eq!(state_of(&root, "A"), Some(State::InForce));
        // The second call finds the record in force: the live run never applies it again.
        let (slugs, events) = take(&root, &board, &["claude", "codex"]);
        assert!(events.is_empty() && slugs.is_empty(), "{:?}", kinds(&events));
        assert_eq!(board.lock().unwrap()[0].attempts.len(), 1, "one answer, one line");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn take_waiting_never_applies_an_in_force_record() {
        let root = tmp("take_in_force");
        let n = notice(&root, "A", Offer::default());
        record(&root, "A", &n, Kind::Retry, Some("n"), State::InForce);
        let board = Mutex::new(vec![story(&root, "A", "needs_human", "Login", &[])]);
        let (slugs, events) = take(&root, &board, &["claude", "codex"]);
        assert!(events.is_empty() && slugs.is_empty());
        assert!(matches!(board.lock().unwrap()[0].phase, Phase::Parked(_)));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn take_waiting_returns_the_feature_of_the_ticket() {
        let root = tmp("take_feature");
        let n = notice(&root, "A", Offer::default());
        notice(&root, "B", Offer { waits_for: vec!["A".into()], ..Offer::default() });
        record(&root, "A", &n, Kind::Retry, None, State::Waiting);
        let a = story(&root, "A", "needs_human", "Login", &[]);
        let mut b = story(&root, "B", "needs_human", "Sign Up", &["A"]);
        // Parked by this run because of A (`blocked_by`).
        b.waiting_on = vec!["A".into()];
        let c = story(&root, "C", "needs_human", "Login", &[]);
        let board = Mutex::new(vec![a, b, c]);
        let (slugs, events) = take(&root, &board, &["claude", "codex"]);
        assert_eq!(slugs, vec!["login".to_string(), "sign-up".to_string()], "A's feature, then B's, once each");
        assert_eq!(kinds(&events), vec!["answered", "unblocked"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_record_of_a_ticket_not_on_the_board_is_left_waiting() {
        let root = tmp("not_on_board");
        let n = notice(&root, "Z", Offer::default());
        record(&root, "Z", &n, Kind::Retry, None, State::Waiting);
        let mut loops = vec![story(&root, "A", "ready", "Login", &[])];
        let (went, events) = start(&root, &mut loops, &["claude", "codex"]);
        assert!(went.is_empty() && events.is_empty());
        assert_eq!(state_of(&root, "Z"), Some(State::Waiting));
        let board = Mutex::new(loops);
        let (slugs, events) = take(&root, &board, &["claude", "codex"]);
        assert!(slugs.is_empty() && events.is_empty());
        assert_eq!(state_of(&root, "Z"), Some(State::Waiting));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_record_of_a_ticket_that_moved_on_is_removed_and_the_loop_left_alone() {
        let root = tmp("moved_on");
        for (i, phase) in [Phase::InReview, Phase::Authoring, Phase::Errored].into_iter().enumerate() {
            let n = notice(&root, "A", Offer::default());
            record(&root, "A", &n, Kind::Retry, Some("n"), State::Waiting);
            let mut l = story(&root, "A", "needs_human", "Login", &[]);
            l.phase = phase.clone();
            let before = format!("{l:?}");
            if i % 2 == 0 {
                let mut loops = vec![l];
                let (went, events) = start(&root, &mut loops, &["claude", "codex"]);
                assert!(went.is_empty() && events.is_empty(), "{phase:?}");
                assert_eq!(format!("{:?}", loops[0]), before, "{phase:?}");
            } else {
                let board = Mutex::new(vec![l]);
                let (slugs, events) = take(&root, &board, &["claude", "codex"]);
                assert!(slugs.is_empty() && events.is_empty(), "{phase:?}");
                assert_eq!(format!("{:?}", board.lock().unwrap()[0]), before, "{phase:?}");
            }
            assert_eq!(answers::load(&root, "A"), None, "{phase:?}: removed");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_engine_the_run_does_not_have_parks_the_ticket_again() {
        for (eng, swap) in [(&["claude"][..], "codex"), (&["claude", "agy"][..], "gemini")] {
            for live in [false, true] {
                let root = tmp(&format!("no_engine_{swap}_{live}"));
                let n = notice(&root, "A", Offer { engines: vec![swap.into()], ..Offer::default() });
                notice(&root, "B", Offer { waits_for: vec!["A".into()], ..Offer::default() });
                record(&root, "A", &n, Kind::Engine(swap.into()), Some("try it"), State::Waiting);
                let a = story(&root, "A", "needs_human", "Login", &[]);
                let b = story(&root, "B", "needs_human", "Login", &["A"]);
                let (loops, slugs, events) = if live {
                    let mut b = b;
                    b.waiting_on = vec!["A".into()];
                    let board = Mutex::new(vec![a, b]);
                    let (slugs, events) = take(&root, &board, eng);
                    (board.into_inner().unwrap(), slugs, events)
                } else {
                    let mut loops = vec![a, b];
                    let (went, events) = start(&root, &mut loops, eng);
                    assert!(went.is_empty(), "nothing went back");
                    (loops, vec![], events)
                };
                let why = format!("`{swap}` is not available in this run");
                assert_eq!(loops[0].phase, Phase::Parked(why.clone()), "{swap} live={live}");
                assert_eq!(loops[0].swap_engine, None, "never Ready with an engine the run lacks");
                assert_eq!(loops[0].owner_note, None);
                assert_eq!(file_status(&loops[0]).as_deref(), Some("needs_human"));
                assert!(loops[0].attempts.last().unwrap().contains("answered: Use"), "{:?}", loops[0].attempts);
                assert!(matches!(loops[1].phase, Phase::Parked(_)), "B still waits for A");
                assert_eq!(loops[1].waiting_on, vec!["A".to_string()]);
                assert!(slugs.is_empty(), "nothing to deliver again");
                // The answer is on record, its end removes the record (record_judge), then the fresh park.
                assert_eq!(kinds(&events), vec!["answered", "answer_done", "parked"], "{swap} live={live}");
                let parked = &events[2];
                assert_eq!(parked.reason.as_deref(), Some(why.as_str()));
                assert!(parked.offer.as_ref().is_some_and(|o| o.waits_for.is_empty() && !o.engines.contains(&swap.to_string())));
                let _ = std::fs::remove_dir_all(&root);
            }
        }
    }

    #[test]
    fn a_waiting_gemini_swap_is_refused_as_an_engine_the_run_does_not_have() {
        let root = tmp("gemini_swap");
        let n = notice(&root, "A", Offer { engines: vec!["codex".into()], ..Offer::default() });
        record(&root, "A", &n, Kind::Engine("gemini".into()), None, State::Waiting);
        let board = Mutex::new(vec![story(&root, "A", "needs_human", "Login", &[])]);
        let mut events = vec![];
        take_waiting(&root, &board, &engines(&["claude", "codex", "agy"]), &roles(), &mut |e| events.push(e));
        let loops = board.into_inner().unwrap();
        assert_eq!(loops[0].phase, Phase::Parked("`gemini` is not available in this run".into()));
        assert_eq!(loops[0].swap_engine, None);
        assert!(events.iter().any(|e| e.kind == "parked"), "a fresh park with fresh offers");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_fresh_park_offers_engines_by_the_runs_roles() {
        // A stored "Use Gemini instead" is refused: the run has no such engine.
        let all = engines(&["claude", "codex"]);
        let offer = |roles: &Roles, author: Option<&str>| {
            let root = tmp("fresh_offer");
            let n = notice(&root, "A", Offer { engines: vec!["gemini".into()], ..Offer::default() });
            record(&root, "A", &n, Kind::Engine("gemini".into()), None, State::Waiting);
            let mut a = story(&root, "A", "needs_human", "Login", &[]);
            a.author = author.map(String::from);
            let board = Mutex::new(vec![a]);
            let mut events = vec![];
            take_waiting(&root, &board, &all, roles, &mut |e| events.push(e));
            let _ = std::fs::remove_dir_all(&root);
            let parked = events.iter().find(|e| e.kind == "parked").expect("parked again");
            parked.offer.clone().unwrap().engines
        };
        // Never the engine that would write it anyway: claude, the implementer.
        assert_eq!(offer(&roles(), None), engines(&["codex"]));
        assert_eq!(offer(&roles_of(&["claude", "codex"], &["codex"]), None), Vec::<String>::new());
        // An engine that wrote it is not offered either.
        assert_eq!(offer(&roles_of(&["codex"], &["claude"]), Some("claude")), engines(&["codex"]));
        // No implementers known and no author: who would write it cannot be told, so none.
        assert_eq!(offer(&roles_of(&[], &[]), None), Vec::<String>::new());
    }

    #[test]
    fn a_parked_loop_learns_what_it_waits_for_from_its_notice() {
        let root = tmp("waits_for");
        notice(&root, "A", Offer::default());
        notice(&root, "B", Offer { waits_for: vec!["A".into()], ..Offer::default() });
        let mut loops = vec![
            story(&root, "A", "needs_human", "Login", &[]),
            story(&root, "B", "needs_human", "Login", &["A"]),
            story(&root, "C", "ready", "Login", &[]),
        ];
        assert!(loops.iter().all(|l| l.waiting_on.is_empty()), "a board built from files knows nothing of it");
        start(&root, &mut loops, &["claude", "codex"]);
        assert!(loops[0].waiting_on.is_empty(), "A parked for its own reason");
        assert_eq!(loops[1].waiting_on, vec!["A".to_string()]);
        assert!(loops[2].waiting_on.is_empty());
        // So the live run's answer to A brings B back with it.
        let n = crate::timeline::latest_parked(&root, "A").unwrap().id;
        record(&root, "A", &n, Kind::Retry, None, State::Waiting);
        let board = Mutex::new(loops);
        let (_, events) = take(&root, &board, &["claude", "codex"]);
        assert_eq!(kinds(&events), vec!["answered", "unblocked"]);
        assert_eq!(board.lock().unwrap()[1].phase, Phase::Ready);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn take_waiting_emits_with_the_board_unlocked() {
        let root = tmp("unlocked");
        let n = notice(&root, "A", Offer::default());
        record(&root, "A", &n, Kind::Retry, None, State::Waiting);
        let board = Mutex::new(vec![story(&root, "A", "needs_human", "Login", &[])]);
        let mut seen = vec![];
        // `TAKE` is process-wide and other tests take it too: free means another
        // thread gets it soon, which it never would while this thread held it.
        let take_free = || {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _g = TAKE.lock().unwrap_or_else(|p| p.into_inner());
                let _ = tx.send(());
            });
            rx.recv_timeout(std::time::Duration::from_secs(2)).is_ok()
        };
        take_waiting(&root, &board, &engines(&["claude"]), &roles(), &mut |e| {
            seen.push((e.kind.clone(), board.try_lock().is_ok(), take_free()));
        });
        assert_eq!(seen, vec![("answered".to_string(), true, true)]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_record_is_taken_by_exactly_one_reader() {
        // Four live readers (each its own board) race for one Waiting record.
        let root = tmp("one_reader");
        let n = notice(&root, "A", Offer::default());
        for round in 0..20 {
            record(&root, "A", &n, Kind::Retry, None, State::Waiting);
            let answered = std::sync::atomic::AtomicUsize::new(0);
            let boards: Vec<Mutex<Vec<StoryLoop>>> =
                (0..4).map(|_| Mutex::new(vec![story(&root, "A", "needs_human", "Login", &[])])).collect();
            std::thread::scope(|s| {
                for board in &boards {
                    let (root, answered) = (&root, &answered);
                    s.spawn(move || {
                        take_waiting(root, board, &engines(&["claude"]), &roles(), &mut |e| {
                            if e.kind == "answered" {
                                answered.fetch_add(1, Ordering::SeqCst);
                            }
                        });
                    });
                }
            });
            assert_eq!(answered.load(Ordering::SeqCst), 1, "round {round}");
            assert_eq!(state_of(&root, "A"), Some(State::InForce));
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_store_and_a_concurrent_take_never_lose_the_record() {
        let root = tmp("store_take");
        let n = notice(&root, "A", Offer::default());
        let fresh = Answer {
            story: "A".into(),
            notice_id: n.clone(),
            kind: Kind::Retry,
            note: None,
            allow_path: None,
            from: Source::App,
            ts_ms: 1,
            state: State::Waiting,
            with: vec![],
        };
        for round in 0..200 {
            // A record the readers can take, and a new answer stored over it.
            record(&root, "A", &n, Kind::Retry, None, State::Waiting);
            let board = Mutex::new(vec![story(&root, "A", "needs_human", "Login", &[])]);
            let stored = std::thread::scope(|s| {
                let w = s.spawn(|| store_waiting(&root, &fresh));
                take_waiting(&root, &board, &engines(&["claude"]), &roles(), &mut |_| {});
                w.join().unwrap()
            });
            assert_eq!(stored, Ok(()), "round {round}");
            let st = state_of(&root, "A");
            assert!(matches!(st, Some(State::Waiting) | Some(State::InForce)), "round {round}: {st:?}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_desk_is_cleared_when_its_guard_drops() {
        let desk = Desk::default();
        let wake = Arc::new(AtomicBool::new(true));
        {
            let _g = open_desk(&desk, Live { group_id: 7, root: PathBuf::from("/p"), wake: wake.clone() });
            let d = desk.0.lock().unwrap();
            let live = d.as_ref().expect("open while the run's loop runs");
            assert_eq!((live.group_id, live.root.clone()), (7, PathBuf::from("/p")));
            assert!(Arc::ptr_eq(&live.wake, &wake));
        }
        assert!(desk.0.lock().unwrap().is_none(), "cleared on drop");
        // Also on a panic of the run's thread.
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _g = open_desk(&desk, Live { group_id: 8, root: PathBuf::from("/p"), wake: Arc::new(AtomicBool::new(false)) });
            panic!("the run's thread panics");
        }));
        assert!(r.is_err());
        assert!(desk.0.lock().unwrap().is_none(), "cleared on unwind");
        // A guard clears only its own run: a later run's desk stays.
        let g = open_desk(&desk, Live { group_id: 1, root: PathBuf::from("/p"), wake: Arc::new(AtomicBool::new(false)) });
        *desk.0.lock().unwrap() = Some(Live { group_id: 2, root: PathBuf::from("/q"), wake: Arc::new(AtomicBool::new(false)) });
        drop(g);
        assert_eq!(desk.0.lock().unwrap().as_ref().map(|l| l.group_id), Some(2));
    }

    #[test]
    fn the_answered_line_carries_label_from_and_note_and_answer_done_removes_the_record() {
        let root = tmp("record_event");
        let n = notice(&root, "A", Offer::default());
        record(&root, "A", &n, Kind::Retry, Some("use\nthe v2 api"), State::InForce);
        let mut ev = event("answered", "A");
        ev.reason = Some("Try again with a note".into());
        ev.answer = Some("use the v2 api".into());
        let te = record_event(&root, &ev).expect("an answered line");
        assert_eq!(te.kind, "answered");
        assert_eq!(te.story.as_deref(), Some("A"));
        assert_eq!(te.detail["story"], "A");
        assert_eq!(te.detail["label"], "Try again with a note");
        assert_eq!(te.detail["from"], "telegram");
        assert_eq!(te.detail["note"], "use\nthe v2 api", "the whole note, from the record");
        assert_eq!(answers::load(&root, "A").map(|a| a.state), Some(State::InForce), "reading keeps it");
        let done = event("answer_done", "A");
        assert!(record_event(&root, &done).is_none(), "the generic line records it");
        assert_eq!(answers::load(&root, "A"), None);
        let other = event("parked", "A");
        assert!(record_event(&root, &other).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    // ---- accepting an answer and carrying it out (Task 7) ---------------

    /// The app, faked: the run state's mode and group behind a real lock,
    /// the desk, one project (and any others) whose stories are files under
    /// `<root>/stories`, the roles' engines, and what Start answers.
    struct Fake {
        root: PathBuf,
        group: i64,
        others: Vec<(i64, PathBuf, String)>,
        state: Mutex<(String, Option<i64>)>,
        /// The thread inside `with_run_state`, if any: "no lock across a
        /// Start" is about the caller's own thread, so a second thread's
        /// press racing the first does not count.
        locked: Mutex<Option<std::thread::ThreadId>>,
        desk: Mutex<Option<(i64, PathBuf, Arc<AtomicBool>)>>,
        roles: Vec<String>,
        start_result: Mutex<Result<(), String>>,
        starts: Mutex<Vec<(i64, Vec<String>)>>,
        /// "Start again"'s Starts (`restart`), by group, with their lists.
        restarts: Mutex<Vec<(i64, Vec<String>)>>,
        told: Mutex<Vec<Told>>,
        told_again: Mutex<Vec<ToldAgain>>,
        reads_unlocked: std::sync::atomic::AtomicUsize,
        now_unlocked: std::sync::atomic::AtomicUsize,
        gate: PumpGate,
        /// What `allow_reach` answers: home `<root>/home`, temp `<root>/tmpdir`, no deny.
        reach: Mutex<Option<orchestrator::EditReach>>,
        /// How often `after_refused_start` was called.
        refused_starts: std::sync::atomic::AtomicUsize,
        /// `after_refused_start` pumps (as the app's, on this thread), as
        /// after the user's Stop when told so; `stop_mark` is the user's
        /// Stop of a Start, taken by `take_stop_mark`.
        pump_on_refusal: AtomicBool,
        stop_mark: AtomicBool,
        /// A Start that begins in the gap: the next read of the stories with
        /// the run state unlocked sets this mode and group first.
        flip_on_read: Mutex<Option<(String, Option<i64>)>>,
    }

    impl Fake {
        fn new(root: &Path) -> Fake {
            Fake {
                reach: Mutex::new(Some(orchestrator::EditReach {
                    writable: vec![],
                    denied: vec![],
                    home: root.join("home"),
                    tmp: root.join("tmpdir"),
                })),
                refused_starts: Default::default(),
                pump_on_refusal: AtomicBool::new(false),
                stop_mark: AtomicBool::new(false),
                flip_on_read: Mutex::new(None),
                root: root.to_path_buf(),
                group: 1,
                others: vec![],
                state: Mutex::new(("stopped".into(), None)),
                locked: Mutex::new(None),
                desk: Mutex::new(None),
                roles: engines(&["claude", "codex"]),
                start_result: Mutex::new(Ok(())),
                starts: Mutex::new(vec![]),
                restarts: Mutex::new(vec![]),
                told: Mutex::new(vec![]),
                told_again: Mutex::new(vec![]),
                reads_unlocked: std::sync::atomic::AtomicUsize::new(0),
                now_unlocked: std::sync::atomic::AtomicUsize::new(0),
                gate: PumpGate::new(),
            }
        }
        fn mode(&self, mode: &str, group: Option<i64>) {
            *self.state.lock().unwrap() = (mode.into(), group);
        }
        fn open_desk(&self, group: i64) -> Arc<AtomicBool> {
            let wake = Arc::new(AtomicBool::new(false));
            let root = self.root_of(group).unwrap().to_path_buf();
            *self.desk.lock().unwrap() = Some((group, root, wake.clone()));
            wake
        }
        fn starts(&self) -> Vec<(i64, Vec<String>)> {
            self.starts.lock().unwrap().clone()
        }
        fn restarts(&self) -> Vec<(i64, Vec<String>)> {
            self.restarts.lock().unwrap().clone()
        }
        /// Whether this thread is inside `with_run_state`.
        fn held_here(&self) -> bool {
            *self.locked.lock().unwrap() == Some(std::thread::current().id())
        }
        fn lines(&self) -> Vec<String> {
            self.told.lock().unwrap().iter().map(|t| t.line.clone()).collect()
        }
        fn root_of(&self, group: i64) -> Option<&Path> {
            if group == self.group {
                return Some(&self.root);
            }
            self.others.iter().find(|(g, _, _)| *g == group).map(|(_, r, _)| r.as_path())
        }
    }

    impl AnswerDeps for Fake {
        fn with_run_state(&self, f: &mut dyn FnMut(&str, Option<i64>)) {
            let g = self.state.lock().unwrap();
            *self.locked.lock().unwrap() = Some(std::thread::current().id());
            f(&g.0, g.1);
            *self.locked.lock().unwrap() = None;
        }
        fn desk(&self) -> Option<(i64, PathBuf, Arc<AtomicBool>)> {
            self.desk.lock().unwrap().clone()
        }
        fn project(&self, group_id: i64) -> Result<(PathBuf, String), String> {
            if group_id == self.group {
                return Ok((self.root.clone(), "Tidepool".into()));
            }
            self.others
                .iter()
                .find(|(g, _, _)| *g == group_id)
                .map(|(_, r, n)| (r.clone(), n.clone()))
                .ok_or_else(|| "no such project".to_string())
        }
        fn projects(&self) -> Vec<(i64, PathBuf)> {
            let mut v = vec![(self.group, self.root.clone())];
            v.extend(self.others.iter().map(|(g, r, _)| (*g, r.clone())));
            v
        }
        fn stories(&self, group_id: i64) -> Result<Vec<StoryNow>, String> {
            if !self.held_here() {
                self.reads_unlocked.fetch_add(1, Ordering::SeqCst);
                if let Some(m) = self.flip_on_read.lock().unwrap().take() {
                    *self.state.lock().unwrap() = m;
                }
            }
            let root = self.root_of(group_id).ok_or("no such project")?;
            let mut v = vec![];
            for e in std::fs::read_dir(root.join("stories")).map_err(|e| e.to_string())?.flatten() {
                let s = crate::stories::parse_story_file(&e.path())?;
                v.push(StoryNow {
                    id: s.frontmatter.id,
                    status: s.frontmatter.status,
                    file: e.path(),
                    depends_on: s.frontmatter.depends_on,
                });
            }
            v.sort_by(|a, b| a.id.cmp(&b.id));
            Ok(v)
        }
        fn role_engines(&self, _group_id: i64) -> Vec<String> {
            self.roles.clone()
        }
        fn allow_reach(&self, _group_id: i64, _story: &str) -> Option<orchestrator::EditReach> {
            self.reach.lock().unwrap().clone()
        }
        fn start(&self, group_id: i64, ids: Vec<String>) -> Result<(), String> {
            assert!(!self.held_here(), "no lock across a Start");
            self.starts.lock().unwrap().push((group_id, ids));
            self.start_result.lock().unwrap().clone()
        }
        fn restart(&self, group_id: i64, ids: Vec<String>) -> Result<(), String> {
            assert!(!self.held_here(), "no lock across a Start");
            self.restarts.lock().unwrap().push((group_id, ids));
            self.start_result.lock().unwrap().clone()
        }
        fn tell_again(&self, t: &ToldAgain) {
            self.told_again.lock().unwrap().push(t.clone());
        }
        fn tell_result(&self, t: &Told) {
            self.told.lock().unwrap().push(t.clone());
        }
        fn now_ms(&self) -> u64 {
            if !self.held_here() {
                self.now_unlocked.fetch_add(1, Ordering::SeqCst);
            }
            1_900_000_000_000
        }
        fn pump_gate(&self) -> &PumpGate {
            &self.gate
        }
        fn take_stop_mark(&self) -> bool {
            self.stop_mark.swap(false, Ordering::SeqCst)
        }
        fn after_refused_start(&self, after_user_stop: bool) {
            self.refused_starts.fetch_add(1, Ordering::SeqCst);
            if self.pump_on_refusal.load(Ordering::SeqCst) {
                pump(self, after_user_stop);
            }
        }
    }

    fn status_now(root: &Path, id: &str) -> Option<String> {
        crate::stories::parse_story_file(&root.join("stories").join(format!("{id}.md"))).unwrap().frontmatter.status
    }

    fn give(d: &Fake, notice_id: &str, kind: Kind, note: Option<&str>) -> Outcome {
        answer(d, d.group, notice_id, kind, note.map(String::from), Source::App)
    }

    /// A parked ticket A with its notice, and the project's root.
    fn parked_a(name: &str) -> (PathBuf, String) {
        let root = tmp(name);
        story(&root, "A", "needs_human", "Login", &[]);
        let n = notice(&root, "A", Offer { engines: vec!["codex".into(), "agy".into()], ..Offer::default() });
        (root, n)
    }

    #[test]
    fn an_answer_for_a_live_run_wakes_it() {
        let (root, n) = parked_a("live_run");
        // B waits for A alone; C waits for A and X, which is parked for its own reason.
        story(&root, "B", "needs_human", "Login", &["A"]);
        notice(&root, "B", Offer { waits_for: vec!["A".into()], ..Offer::default() });
        story(&root, "C", "needs_human", "Login", &["A", "X"]);
        notice(&root, "C", Offer { waits_for: vec!["A".into(), "X".into()], ..Offer::default() });
        let d = Fake::new(&root);
        d.mode("running", Some(1));
        let wake = d.open_desk(1);
        let o = give(&d, &n, Kind::Retry, Some("use the v2 api"));
        assert_eq!(o, Outcome::GoingBack { blocked: 1 });
        assert!(wake.load(Ordering::SeqCst), "the run is woken");
        assert!(d.starts().is_empty(), "nothing else changes the run's board");
        let rec = answers::load(&root, "A").expect("the Waiting record");
        assert_eq!((rec.state, rec.note.as_deref(), rec.from), (State::Waiting, Some("use the v2 api"), Source::App));
        let marked = crate::timeline::latest_parked(&root, "A").unwrap().answered.expect("the notice is answered");
        assert_eq!((marked.kind, marked.from), (Kind::Retry, Source::App));
        assert_eq!(status_now(&root, "A").as_deref(), Some("needs_human"), "the run sets it Ready itself");
        let told = d.told.lock().unwrap().clone();
        assert_eq!(told.len(), 1);
        assert_eq!(
            (told[0].group_id, told[0].notice_id.as_str(), told[0].story.as_str(), told[0].from),
            (1, n.as_str(), "A", Source::App)
        );
        assert_eq!(told[0].line, "A is going back into the run with 1 ticket it was blocking.");
        assert_eq!(d.reads_unlocked.load(Ordering::SeqCst), 0, "the status is read under the run state's lock");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_answer_with_no_run_sets_files_ready_and_starts_exactly_those_tickets() {
        let (root, n) = parked_a("no_run");
        story(&root, "B", "needs_human", "Login", &["A"]);
        notice(&root, "B", Offer { waits_for: vec!["A".into()], ..Offer::default() });
        // D waits for B (a chain), so it goes back too.
        story(&root, "D", "needs_human", "Login", &["B"]);
        notice(&root, "D", Offer { waits_for: vec!["B".into()], ..Offer::default() });
        story(&root, "E", "ready", "Login", &[]);
        story(&root, "F", "needs_human", "Login", &[]);
        notice(&root, "F", Offer::default());
        let d = Fake::new(&root);
        let o = give(&d, &n, Kind::Engine("codex".into()), None);
        assert_eq!(o, Outcome::Started);
        assert_eq!(d.starts(), vec![(1, vec!["A".to_string(), "B".to_string(), "D".to_string()])]);
        for id in ["A", "B", "D"] {
            assert_eq!(status_now(&root, id).as_deref(), Some("ready"), "{id}");
        }
        assert_eq!(status_now(&root, "F").as_deref(), Some("needs_human"), "another parked ticket is left alone");
        assert_eq!(answers::load(&root, "A").map(|a| a.state), Some(State::Waiting), "the Start applies it");
        assert_eq!(d.lines(), vec!["Started a run for A.".to_string()]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_refused_start_leaves_the_ticket_ready_and_the_record_waiting() {
        let (root, n) = parked_a("refused");
        let d = Fake::new(&root);
        *d.start_result.lock().unwrap() = Err("none of the engines is signed in".into());
        let o = give(&d, &n, Kind::Retry, None);
        assert_eq!(o, Outcome::NotStarted { why: "none of the engines is signed in".into() });
        assert_eq!(status_now(&root, "A").as_deref(), Some("ready"));
        assert_eq!(answers::load(&root, "A").map(|a| a.state), Some(State::Waiting));
        assert_eq!(d.lines(), vec!["A is Ready, but the run did not start: none of the engines is signed in.".to_string()]);
        // It waits for the next Start of any kind: a later pump does not try again.
        pump(&d, false);
        assert_eq!(d.starts().len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_answer_while_preparing_waits() {
        let (root, n) = parked_a("preparing");
        let d = Fake::new(&root);
        d.mode("preparing", Some(1));
        assert_eq!(give(&d, &n, Kind::Retry, None), Outcome::Waits { why: Wait::Starting });
        assert!(d.starts().is_empty());
        assert_eq!(answers::load(&root, "A").map(|a| a.state), Some(State::Waiting));
        assert_eq!(d.lines(), vec!["A will go in when the run has finished starting.".to_string()]);
        // Halting, or running with no desk (its thread is ending): the current run's end.
        for (i, mode) in ["halting", "running"].into_iter().enumerate() {
            let root = tmp(&format!("ending_{i}"));
            story(&root, "A", "needs_human", "Login", &[]);
            let n = notice(&root, "A", Offer::default());
            let d = Fake::new(&root);
            d.mode(mode, Some(1));
            assert_eq!(give(&d, &n, Kind::Retry, None), Outcome::Waits { why: Wait::Ending }, "{mode}");
            assert_eq!(d.lines(), vec!["A will go in when the current run has ended.".to_string()]);
            let _ = std::fs::remove_dir_all(&root);
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_answer_while_another_project_runs_waits_and_names_it() {
        let other = tmp("other_project_2");
        for mode in ["preparing", "running", "halting"] {
            let (root, n) = parked_a(&format!("other_project_{mode}"));
            let mut d = Fake::new(&root);
            d.others = vec![(2, other.clone(), "Other app".into())];
            d.mode(mode, Some(2));
            let wake = d.open_desk(2);
            assert_eq!(give(&d, &n, Kind::Retry, None), Outcome::Waits { why: Wait::OtherProject("Other app".into()) }, "{mode}");
            assert!(!wake.load(Ordering::SeqCst), "another project's run is not woken");
            assert!(d.starts().is_empty());
            assert_eq!(d.lines(), vec!["A will go in when Other app's run has ended.".to_string()]);
            assert_eq!(answers::load(&root, "A").map(|a| a.state), Some(State::Waiting));
            let _ = std::fs::remove_dir_all(&root);
        }
        let _ = std::fs::remove_dir_all(&other);
    }

    #[test]
    fn a_second_answer_to_the_same_notice_moved_on() {
        let (root, n) = parked_a("second");
        let d = Fake::new(&root);
        assert_eq!(give(&d, &n, Kind::Retry, None), Outcome::Started);
        assert_eq!(give(&d, &n, Kind::Retry, None), Outcome::MovedOn);
        assert_eq!(d.starts().len(), 1, "nothing is started twice");
        assert_eq!(d.lines()[1], "A has moved on. Nothing was done.");
        // While the ticket is still parked (the answer waits), the answered notice refuses it.
        let (root2, n2) = parked_a("second_waits");
        let d2 = Fake::new(&root2);
        d2.mode("halting", Some(1));
        assert_eq!(give(&d2, &n2, Kind::Retry, None), Outcome::Waits { why: Wait::Ending });
        assert_eq!(give(&d2, &n2, Kind::Engine("codex".into()), Some("x")), Outcome::MovedOn);
        assert_eq!(answers::load(&root2, "A").map(|a| a.kind), Some(Kind::Retry), "the first answer stands");
        // Two at once (a double tap and the app's button): exactly one is accepted.
        let (root3, n3) = parked_a("second_race");
        let d3 = Fake::new(&root3);
        d3.mode("halting", Some(1));
        let outcomes: Vec<Outcome> = std::thread::scope(|s| {
            let hs: Vec<_> = (0..4).map(|_| s.spawn(|| give(&d3, &n3, Kind::Retry, None))).collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert_eq!(outcomes.iter().filter(|o| **o == Outcome::MovedOn).count(), 3, "{outcomes:?}");
        for r in [root, root2, root3] {
            let _ = std::fs::remove_dir_all(&r);
        }
    }

    #[test]
    fn an_answer_in_a_runs_last_moments_is_started_by_the_pump() {
        let (root, n) = parked_a("last_moments");
        let d = Fake::new(&root);
        d.mode("running", Some(1));
        let wake = d.open_desk(1);
        assert_eq!(give(&d, &n, Kind::Retry, None), Outcome::GoingBack { blocked: 0 });
        assert!(wake.load(Ordering::SeqCst));
        // The run ends without taking it: off the desk, then stopped.
        *d.desk.lock().unwrap() = None;
        d.mode("stopped", None);
        pump(&d, false);
        assert_eq!(d.starts(), vec![(1, vec!["A".to_string()])]);
        assert_eq!(
            d.lines(),
            vec!["A is going back into the run.".to_string(), "Started a run for A.".to_string()]
        );
        // Once: a second pump finds the ticket Ready, waiting for that Start.
        pump(&d, false);
        assert_eq!(d.starts().len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_pump_starts_nothing_while_a_run_is_active() {
        let (root, n) = parked_a("pump_active");
        let d = Fake::new(&root);
        d.mode("halting", Some(1));
        give(&d, &n, Kind::Retry, None);
        for mode in ["preparing", "running", "halting"] {
            d.mode(mode, Some(1));
            pump(&d, false);
        }
        assert!(d.starts().is_empty());
        assert_eq!(status_now(&root, "A").as_deref(), Some("needs_human"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn after_the_users_stop_the_pump_starts_nothing() {
        let (root, n) = parked_a("user_stop");
        story(&root, "B", "needs_human", "Login", &["A"]);
        notice(&root, "B", Offer { waits_for: vec!["A".into()], ..Offer::default() });
        let d = Fake::new(&root);
        d.mode("halting", Some(1));
        give(&d, &n, Kind::Retry, None);
        d.mode("stopped", None);
        pump(&d, true);
        assert!(d.starts().is_empty());
        assert_eq!(status_now(&root, "A").as_deref(), Some("ready"));
        assert_eq!(status_now(&root, "B").as_deref(), Some("ready"), "what goes back with it");
        assert_eq!(answers::load(&root, "A").map(|a| a.state), Some(State::Waiting), "the next Start applies it");
        assert_eq!(d.lines()[1], "A is Ready and will run at the next Start.");
        // A later pump (another run's end, a launch) starts nothing either.
        pump(&d, false);
        assert!(d.starts().is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_pump_drops_a_record_whose_ticket_is_gone() {
        let (root, n) = parked_a("gone");
        story(&root, "G", "needs_human", "Login", &[]);
        let ng = notice(&root, "G", Offer::default());
        let d = Fake::new(&root);
        d.mode("halting", Some(1));
        give(&d, &n, Kind::Retry, None);
        give(&d, &ng, Kind::Retry, None);
        // A's file is gone; G moved on by hand.
        std::fs::remove_file(root.join("stories").join("A.md")).unwrap();
        crate::stories::set_story_status(&root.join("stories").join("G.md"), "in_review").unwrap();
        d.mode("stopped", None);
        pump(&d, false);
        assert!(d.starts().is_empty());
        assert_eq!(answers::load(&root, "A"), None);
        assert_eq!(answers::load(&root, "G"), None);
        assert_eq!(&d.lines()[2..], &["A has moved on. Nothing was done.".to_string(), "G has moved on. Nothing was done.".to_string()]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_pump_starts_the_oldest_project_with_every_waiting_ticket_of_it() {
        let (root, n) = parked_a("pump_order");
        story(&root, "H", "needs_human", "Login", &[]);
        let nh = notice(&root, "H", Offer::default());
        let other = tmp("pump_order_2");
        story(&other, "Z", "needs_human", "Login", &[]);
        let nz = notice(&other, "Z", Offer::default());
        let mut d = Fake::new(&root);
        d.others = vec![(2, other.clone(), "Other".into())];
        d.mode("halting", Some(1));
        // Z (project 2) first, then A and H (project 1).
        answer(&d, 2, &nz, Kind::Retry, None, Source::Telegram);
        give(&d, &n, Kind::Retry, None);
        give(&d, &nh, Kind::Retry, None);
        // Given in the same millisecond by the fake clock: order them by hand.
        for (r, s, ts) in [(&other, "Z", 1), (&root, "A", 2), (&root, "H", 3)] {
            let mut a = answers::load(r, s).unwrap();
            a.ts_ms = ts;
            answers::store(r, &a).unwrap();
        }
        d.mode("stopped", None);
        pump(&d, false);
        assert_eq!(d.starts(), vec![(2, vec!["Z".to_string()])], "one run at a time: the oldest answer's project");
        let z = d.told.lock().unwrap().iter().find(|t| t.story == "Z" && t.outcome == Outcome::Started).cloned();
        assert_eq!(z.map(|t| (t.from, t.group_id)), Some((Source::Telegram, 2)));
        // That run ends: the pump starts project 1 with both of its tickets.
        pump(&d, false);
        assert_eq!(d.starts()[1], (1, vec!["A".to_string(), "H".to_string()]));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&other);
    }

    #[test]
    fn a_dependent_with_another_parked_dependency_is_not_in_the_selection() {
        let (root, n) = parked_a("other_dep");
        story(&root, "X", "needs_human", "Login", &[]);
        notice(&root, "X", Offer::default());
        story(&root, "C", "needs_human", "Login", &["A", "X"]);
        notice(&root, "C", Offer { waits_for: vec!["A".into(), "X".into()], ..Offer::default() });
        let d = Fake::new(&root);
        assert_eq!(give(&d, &n, Kind::Retry, None), Outcome::Started);
        assert_eq!(d.starts(), vec![(1, vec!["A".to_string()])]);
        assert_eq!(status_now(&root, "C").as_deref(), Some("needs_human"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_engine_answer_needs_the_projects_roles() {
        // The notice offers codex and agy; the roles name claude and agy.
        let (root, n) = parked_a("engine_roles");
        let mut d = Fake::new(&root);
        d.roles = engines(&["claude", "agy"]);
        let o = give(&d, &n, Kind::Engine("codex".into()), None);
        assert_eq!(o, Outcome::Refused { why: "That answer is not offered for A.".into() }, "codex is not in the roles");
        assert!(crate::timeline::latest_parked(&root, "A").unwrap().answered.is_none(), "nothing is marked");
        assert_eq!(answers::load(&root, "A"), None, "nothing is stored");
        assert!(d.starts().is_empty());
        assert_eq!(give(&d, &n, Kind::Engine("agy".into()), None), Outcome::Started, "agy may be swapped in like codex");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Spec §6.3: the stored path of "Allow once" is checked again when the
    /// answer is given (`orchestrator::allow_once_ok`, the run's own rule):
    /// one that no longer passes is refused, and nothing is marked or stored.
    #[test]
    fn allow_once_is_checked_again_when_it_is_given() {
        let root = tmp("allow_again");
        story(&root, "A", "needs_human", "Login", &[]);
        let home = root.join("home");
        let path = home.join(".work").join("p").join(".git").join("config");
        let n = notice(&root, "A", Offer { allow_path: Some(path.to_string_lossy().into_owned()), ..Offer::default() });
        let d = Fake::new(&root);
        let not_offered = Outcome::Refused { why: "That answer is not offered for A.".into() };
        let unchanged = |d: &Fake| {
            assert!(crate::timeline::latest_parked(&root, "A").unwrap().answered.is_none(), "nothing is marked");
            assert_eq!(answers::load(&root, "A"), None, "nothing is stored");
            assert!(d.starts().is_empty(), "nothing is started");
            assert_eq!(status_now(&root, "A").as_deref(), Some("needs_human"));
        };
        // A deny covers it now (a `.git` the run denies).
        d.reach.lock().unwrap().as_mut().unwrap().denied = vec![home.join(".work").join("p").join(".git")];
        assert_eq!(give(&d, &n, Kind::Allow, None), not_offered);
        unchanged(&d);
        // The ticket's edit runs cannot be told (no component): refused too.
        let kept = d.reach.lock().unwrap().take();
        assert_eq!(give(&d, &n, Kind::Allow, None), not_offered);
        unchanged(&d);
        // The grant check refuses it (another home: the path is outside it).
        let mut other = kept.clone().unwrap();
        other.denied.clear();
        other.home = root.join("elsewhere");
        *d.reach.lock().unwrap() = Some(other);
        assert_eq!(give(&d, &n, Kind::Allow, None), not_offered);
        unchanged(&d);
        // A good one is accepted, with the notice's path.
        let mut good = kept.unwrap();
        good.denied.clear();
        *d.reach.lock().unwrap() = Some(good);
        assert_eq!(give(&d, &n, Kind::Allow, None), Outcome::Started);
        let rec = answers::load(&root, "A").expect("the record");
        assert_eq!((rec.kind, rec.allow_path), (Kind::Allow, Some(path.to_string_lossy().into_owned())));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_retry_is_not_checked_against_the_path() {
        let root = tmp("allow_retry");
        story(&root, "A", "needs_human", "Login", &[]);
        let n = notice(&root, "A", Offer { allow_path: Some("/etc/x".into()), ..Offer::default() });
        let d = Fake::new(&root);
        *d.reach.lock().unwrap() = None;
        assert_eq!(give(&d, &n, Kind::Retry, None), Outcome::Started);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn what_accept_refuses_is_told_and_changes_nothing() {
        let (root, n) = parked_a("refusals");
        story(&root, "B", "needs_human", "Login", &["A"]);
        let nb = notice(&root, "B", Offer { waits_for: vec!["A".into(), "X".into()], ..Offer::default() });
        let d = Fake::new(&root);
        let long = "x".repeat(answers::NOTE_MAX + 1);
        assert_eq!(
            give(&d, &n, Kind::Retry, Some(&long)),
            Outcome::Refused { why: "The note is too long (2,000 characters at most).".into() }
        );
        assert_eq!(give(&d, &n, Kind::Allow, None), Outcome::Refused { why: "That answer is not offered for A.".into() });
        assert_eq!(give(&d, &nb, Kind::Retry, None), Outcome::Refused { why: "Answer A, X first.".into() });
        assert_eq!(give(&d, "no-such-notice", Kind::Retry, None), Outcome::MovedOn);
        assert!(d.starts().is_empty());
        assert!(answers::all(&root).is_empty());
        assert!(crate::timeline::latest_parked(&root, "A").unwrap().answered.is_none());
        assert_eq!(d.told.lock().unwrap().len(), 4, "every outcome is told");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_record_that_cannot_be_saved_is_told_after_the_notice_was_marked() {
        let (root, n) = parked_a("unsaved");
        // A file where the answers folder should be: the store fails.
        std::fs::write(root.join(".mezkaa").join("answers"), "not a folder").unwrap();
        let d = Fake::new(&root);
        let o = give(&d, &n, Kind::Retry, None);
        match &o {
            Outcome::Refused { why } => assert!(why.starts_with("The answer could not be saved: "), "{why}"),
            other => panic!("{other:?}"),
        }
        assert!(d.starts().is_empty(), "nothing is carried out");
        assert!(crate::timeline::latest_parked(&root, "A").unwrap().answered.is_some(), "marked first: never twice");
        assert_eq!(status_now(&root, "A").as_deref(), Some("needs_human"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn a_notice_that_cannot_be_marked_stores_no_record() {
        use std::os::unix::fs::PermissionsExt;
        let (root, n) = parked_a("unmarked");
        // The notices cannot be rewritten (`.mezkaa` is read-only); the answers folder could be.
        let state = root.join(".mezkaa");
        std::fs::create_dir_all(state.join("answers")).unwrap();
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o555)).unwrap();
        let d = Fake::new(&root);
        let o = give(&d, &n, Kind::Retry, None);
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(o, Outcome::MovedOn, "a mark that fails counts as moved on");
        assert_eq!(answers::load(&root, "A"), None, "the mark comes before the record");
        assert!(d.starts().is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn one_pump_at_a_time_and_a_call_meanwhile_is_not_missed() {
        // The pump holds the gate while it runs; a second call returns at
        // once and leaves word, and the running one looks again before it ends.
        struct Slow<'a> {
            fake: &'a Fake,
            entered: std::sync::mpsc::Sender<()>,
            go: Mutex<std::sync::mpsc::Receiver<()>>,
            passes: std::sync::atomic::AtomicUsize,
        }
        impl AnswerDeps for Slow<'_> {
            fn with_run_state(&self, f: &mut dyn FnMut(&str, Option<i64>)) {
                // The first look of every pass: count it, and hold the first.
                if self.passes.fetch_add(1, Ordering::SeqCst) == 0 {
                    let _ = self.entered.send(());
                    let _ = self.go.lock().unwrap().recv();
                }
                self.fake.with_run_state(f)
            }
            fn desk(&self) -> Option<(i64, PathBuf, Arc<AtomicBool>)> { self.fake.desk() }
            fn project(&self, g: i64) -> Result<(PathBuf, String), String> { self.fake.project(g) }
            fn projects(&self) -> Vec<(i64, PathBuf)> { self.fake.projects() }
            fn stories(&self, g: i64) -> Result<Vec<StoryNow>, String> { self.fake.stories(g) }
            fn role_engines(&self, g: i64) -> Vec<String> { self.fake.role_engines(g) }
            fn allow_reach(&self, g: i64, s: &str) -> Option<orchestrator::EditReach> { self.fake.allow_reach(g, s) }
            fn start(&self, g: i64, ids: Vec<String>) -> Result<(), String> { self.fake.start(g, ids) }
            fn restart(&self, g: i64, ids: Vec<String>) -> Result<(), String> { self.fake.restart(g, ids) }
            fn tell_again(&self, t: &ToldAgain) { self.fake.tell_again(t) }
            fn tell_result(&self, t: &Told) { self.fake.tell_result(t) }
            fn now_ms(&self) -> u64 { self.fake.now_ms() }
            fn pump_gate(&self) -> &PumpGate { self.fake.pump_gate() }
            fn take_stop_mark(&self) -> bool { self.fake.take_stop_mark() }
            fn after_refused_start(&self, u: bool) { self.fake.after_refused_start(u) }
        }
        let root = tmp("gate");
        let fake = Fake::new(&root);
        let (tx, entered) = std::sync::mpsc::channel();
        let (go_tx, go) = std::sync::mpsc::channel();
        let slow = Slow { fake: &fake, entered: tx, go: Mutex::new(go), passes: Default::default() };
        let (took, passes_meanwhile) = std::thread::scope(|s| {
            let first = s.spawn(|| pump(&slow, false));
            entered.recv().unwrap();
            let t = std::time::Instant::now();
            pump(&slow, false); // returns at once: one is running
            let seen = (t.elapsed(), slow.passes.load(Ordering::SeqCst));
            // Released before any assertion, so a failure never leaves it blocked.
            go_tx.send(()).unwrap();
            first.join().unwrap();
            seen
        });
        assert!(took < std::time::Duration::from_secs(1));
        assert_eq!(passes_meanwhile, 1, "the second call ran no pass of its own");
        assert_eq!(slow.passes.load(Ordering::SeqCst), 2, "the running pump looked again");
        // The gate is free again: a later call runs.
        pump(&slow, false);
        assert_eq!(slow.passes.load(Ordering::SeqCst), 3);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_pending_users_stop_wins_over_a_pending_pump() {
        let gate = PumpGate::new();
        gate.ask(false);
        gate.ask(true);
        gate.ask(false);
        assert_eq!(gate.next(), Some(true));
        assert_eq!(gate.next(), None);
    }

    #[test]
    fn the_result_goes_out_as_an_event_shape() {
        let t = Told {
            group_id: 3,
            notice_id: "n1".into(),
            story: "A".into(),
            from: Source::Telegram,
            outcome: Outcome::Waits { why: Wait::OtherProject("Tidepool".into()) },
            line: "x".into(),
            // Not part of the event: the UI's shape is unchanged.
            offers_retry: true,
        };
        assert_eq!(
            serde_json::to_value(&t).unwrap(),
            serde_json::json!({"group_id": 3, "notice_id": "n1", "story": "A", "from": "telegram",
                "outcome": {"outcome": "waits", "why": {"other_project": "Tidepool"}}, "line": "x"})
        );
        assert_eq!(serde_json::to_value(Outcome::GoingBack { blocked: 2 }).unwrap(), serde_json::json!({"outcome": "going_back", "blocked": 2}));
        assert_eq!(serde_json::to_value(Outcome::ReadyForNextStart).unwrap(), serde_json::json!({"outcome": "ready_for_next_start"}));
    }

    #[test]
    fn lines() {
        let l = |o: Outcome| line("913", &o);
        assert_eq!(l(Outcome::GoingBack { blocked: 0 }), "913 is going back into the run.");
        assert_eq!(l(Outcome::GoingBack { blocked: 1 }), "913 is going back into the run with 1 ticket it was blocking.");
        assert_eq!(l(Outcome::GoingBack { blocked: 2 }), "913 is going back into the run with 2 tickets it was blocking.");
        assert_eq!(l(Outcome::Started), "Started a run for 913.");
        assert_eq!(l(Outcome::Waits { why: Wait::Starting }), "913 will go in when the run has finished starting.");
        assert_eq!(l(Outcome::Waits { why: Wait::Ending }), "913 will go in when the current run has ended.");
        assert_eq!(
            l(Outcome::Waits { why: Wait::OtherProject("Tidepool".into()) }),
            "913 will go in when Tidepool's run has ended."
        );
        assert_eq!(
            l(Outcome::NotStarted { why: "Nothing is ready to run".into() }),
            "913 is Ready, but the run did not start: Nothing is ready to run."
        );
        assert_eq!(l(Outcome::ReadyForNextStart), "913 is Ready and will run at the next Start.");
        assert_eq!(l(Outcome::MovedOn), "913 has moved on. Nothing was done.");
        assert_eq!(l(Outcome::Refused { why: "That answer is not offered for 913.".into() }), "That answer is not offered for 913.");
        assert_eq!(refusal("913", answers::Refused::NotOffered), Outcome::Refused { why: "That answer is not offered for 913.".into() });
        assert_eq!(
            refusal("913", answers::Refused::NoteTooLong),
            Outcome::Refused { why: "The note is too long (2,000 characters at most).".into() }
        );
        assert_eq!(
            refusal("913", answers::Refused::WaitsFor(vec!["910".into(), "911".into()])),
            Outcome::Refused { why: "Answer 910, 911 first.".into() }
        );
        assert_eq!(refusal("913", answers::Refused::MovedOn), Outcome::MovedOn);
    }

    // ---- Task 7, follow-up 1 --------------------------------------------

    #[test]
    fn a_refused_starts_line_ends_with_one_mark() {
        let l = |why: &str| line("913", &Outcome::NotStarted { why: why.into() });
        assert_eq!(l("Nothing is ready to run"), "913 is Ready, but the run did not start: Nothing is ready to run.");
        assert_eq!(l("Start cancelled."), "913 is Ready, but the run did not start: Start cancelled.");
        assert_eq!(l("is it signed in?"), "913 is Ready, but the run did not start: is it signed in?");
        assert_eq!(l("no!"), "913 is Ready, but the run did not start: no!");
    }

    #[test]
    fn an_unknown_notice_has_moved_on_without_an_empty_id() {
        assert_eq!(line("", &Outcome::MovedOn), "That notice has moved on. Nothing was done.");
        let (root, _) = parked_a("unknown_notice");
        let d = Fake::new(&root);
        assert_eq!(give(&d, "no-such-notice", Kind::Retry, None), Outcome::MovedOn);
        assert_eq!(answer(&d, 99, "n", Kind::Retry, None, Source::App), Outcome::MovedOn, "a project that is gone");
        assert_eq!(d.lines(), vec!["That notice has moved on. Nothing was done.".to_string(); 2]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A Start's board after `answer` was told `Waits(Starting)`: the Start takes the record.
    fn start_takes_it(root: &Path) -> AtStart {
        let mut loops = vec![story(root, "A", "needs_human", "Login", &[])];
        if root.join("stories").join("B.md").exists() {
            let mut b = story(root, "B", "needs_human", "Login", &["A"]);
            b.waiting_on = vec!["A".into()];
            loops.push(b);
        }
        apply_at_start(root, &mut loops, &engines(&["claude", "codex"]), &roles(), &mut |_| {})
    }

    #[test]
    fn an_answer_told_it_waits_is_told_once_more_when_a_run_takes_it() {
        let (root, n) = parked_a("told_after_wait");
        story(&root, "B", "needs_human", "Login", &["A"]);
        notice(&root, "B", Offer { waits_for: vec!["A".into()], ..Offer::default() });
        let d = Fake::new(&root);
        d.mode("preparing", Some(1));
        assert_eq!(give(&d, &n, Kind::Retry, None), Outcome::Waits { why: Wait::Starting });
        let at = start_takes_it(&root);
        assert_eq!(at.took.len(), 1);
        let told = told_after_take(1, &at.took);
        assert_eq!(told.len(), 1);
        let t = &told[0];
        assert_eq!((t.group_id, t.notice_id.as_str(), t.story.as_str(), t.from), (1, n.as_str(), "A", Source::App));
        assert_eq!(t.outcome, Outcome::GoingBack { blocked: 1 });
        assert_eq!(t.line, "A is going back into the run with 1 ticket it was blocking.");
        assert!(told_after_take(1, &at.took).is_empty(), "once");
        // The live run's take: the same, through `take_waiting`.
        let (root2, n2) = parked_a("told_after_wait_live");
        let d2 = Fake::new(&root2);
        d2.mode("halting", Some(1));
        assert_eq!(give(&d2, &n2, Kind::Retry, None), Outcome::Waits { why: Wait::Ending });
        let board = Mutex::new(vec![story(&root2, "A", "needs_human", "Login", &[])]);
        let took = take_waiting(&root2, &board, &engines(&["claude"]), &roles(), &mut |_| {});
        let told = told_after_take(1, &took.answers);
        assert_eq!(told.iter().map(|t| t.line.clone()).collect::<Vec<_>>(), vec!["A is going back into the run.".to_string()]);
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&root2);
    }

    #[test]
    fn an_answer_given_to_a_live_run_is_not_told_twice() {
        let (root, n) = parked_a("not_twice");
        let d = Fake::new(&root);
        d.mode("running", Some(1));
        d.open_desk(1);
        assert_eq!(give(&d, &n, Kind::Retry, None), Outcome::GoingBack { blocked: 0 });
        let board = Mutex::new(vec![story(&root, "A", "needs_human", "Login", &[])]);
        let took = take_waiting(&root, &board, &engines(&["claude"]), &roles(), &mut |_| {});
        assert_eq!(took.answers.len(), 1, "it was taken");
        assert!(told_after_take(1, &took.answers).is_empty(), "told GoingBack already");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_answer_is_not_told_by_both_the_pump_and_a_take() {
        let (root, n) = parked_a("pump_or_take");
        let d = Fake::new(&root);
        d.mode("halting", Some(1));
        give(&d, &n, Kind::Retry, None);
        d.mode("stopped", None);
        pump(&d, false);
        assert_eq!(d.lines().last().map(String::as_str), Some("Started a run for A."));
        // The pump's Start takes it: nothing more is told.
        let at = start_takes_it(&root);
        assert_eq!(at.took.len(), 1);
        assert!(told_after_take(1, &at.took).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_waiting_answer_its_start_took_and_put_back_is_carried_out_by_the_pump() {
        // Told `Waits(Starting)`; that Start takes it (the file goes `ready`)
        // and is then refused or cancelled: the record is back to Waiting.
        for after_user_stop in [false, true] {
            let (root, n) = parked_a(&format!("put_back_{after_user_stop}"));
            let d = Fake::new(&root);
            d.mode("preparing", Some(1));
            give(&d, &n, Kind::Retry, None);
            let at = start_takes_it(&root);
            let mut takes = StartTakes::new(&root);
            takes.add(at.taken);
            drop(takes);
            assert_eq!(answers::load(&root, "A").map(|a| a.state), Some(State::Waiting));
            assert_eq!(status_now(&root, "A").as_deref(), Some("ready"));
            d.mode("stopped", None);
            pump(&d, after_user_stop);
            let want = if after_user_stop { "A is Ready and will run at the next Start." } else { "Started a run for A." };
            assert_eq!(d.lines().last().map(String::as_str), Some(want));
            assert_eq!(d.starts().len(), usize::from(!after_user_stop));
            // Told once: a later pump finds it carried out.
            let n_lines = d.lines().len();
            pump(&d, false);
            assert_eq!(d.lines().len(), n_lines);
            assert_eq!(d.starts().len(), usize::from(!after_user_stop));
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn a_wake_is_consumed_whenever_it_is_read() {
        let wake = AtomicBool::new(true);
        assert!(!take_now(&wake, false), "no take while stopping or past the limit");
        assert!(!wake.load(Ordering::SeqCst), "but the flag is lowered, so the idle wait does not spin");
        assert!(!take_now(&wake, true));
        wake.store(true, Ordering::SeqCst);
        assert!(take_now(&wake, true));
        assert!(!wake.load(Ordering::SeqCst));
    }

    #[test]
    fn answer_done_removes_only_an_in_force_record() {
        let root = tmp("done_in_force");
        let n = notice(&root, "A", Offer::default());
        record(&root, "A", &n, Kind::Retry, None, State::Waiting);
        assert!(record_event(&root, &event("answer_done", "A")).is_none());
        assert_eq!(state_of(&root, "A"), Some(State::Waiting), "an answer to the next park stays");
        record(&root, "A", &n, Kind::Retry, None, State::InForce);
        record_event(&root, &event("answer_done", "A"));
        assert_eq!(answers::load(&root, "A"), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    // ---- Task 8: Start again --------------------------------------------

    /// A `run_stopped` notice of session `session`; the timeline files of `sessions` exist.
    fn stopped(root: &Path, session: &str, sessions: &[&str]) -> String {
        stopped_with(root, session, sessions, &[])
    }

    /// As `stopped`, the run having left `unfinished` unfinished.
    fn stopped_with(root: &Path, session: &str, sessions: &[&str], unfinished: &[&str]) -> String {
        std::fs::create_dir_all(crate::timeline::timeline_dir(root)).unwrap();
        for s in sessions {
            std::fs::write(crate::timeline::timeline_dir(root).join(format!("{s}.jsonl")), "").unwrap();
        }
        let left = unfinished.iter().map(|s| s.to_string()).collect();
        crate::timeline::notify_run_stopped(root, "Mezkaa stopped: time limit reached", "r", vec![], None, session, left).id
    }

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn again(d: &Fake, id: &str) -> Again {
        start_again(d, d.group, id, Source::App)
    }

    /// A pending key rename's journal (with its error) in the project's first component; the guard's text.
    fn keys_pending(root: &Path) -> String {
        let j = crate::rekey::Journal {
            key: "TIDE".into(),
            project: "Tidepool".into(),
            tickets: Default::default(),
            features: Default::default(),
            last_n: 0,
            error: Some("roadmap.json could not be read".into()),
        };
        crate::rekey::write_journal(root, &j).unwrap();
        crate::rekey::pending(root).unwrap()
    }

    #[test]
    fn a_pending_key_rename_refuses_answers_start_again_retry_and_the_pump() {
        let (root, n) = parked_a("keys_pending");
        let d = Fake::new(&root);
        let text = keys_pending(&root);
        assert_eq!(text, "Ticket keys for Tidepool could not be switched: roadmap.json could not be read. Fix it and restart Mezkaa.");
        // An answer, from the app or a Telegram tap: refused with the text; nothing marked, stored or started.
        for from in [Source::App, Source::Telegram] {
            assert_eq!(answer(&d, 1, &n, Kind::Retry, None, from), Outcome::Refused { why: text.clone() });
        }
        assert_eq!(d.lines(), vec![text.clone(), text.clone()], "told, to the app and the phone");
        assert_eq!(answers::load(&root, "A"), None);
        assert_eq!(status_now(&root, "A").as_deref(), Some("needs_human"));
        // "Start again" (a tap or the app).
        let id = stopped_with(&root, "20260101-000000", &["20260101-000000"], &["A"]);
        assert_eq!(start_again(&d, 1, &id, Source::Telegram), Again::NotStarted { why: text.clone() });
        assert!(crate::timeline::list_notifications(&root).iter().all(|x| x.answered.is_none()), "nothing marked");
        // A waiting answer: the pump and the phone's "Try again" leave it.
        record(&root, "A", &n, Kind::Retry, None, State::Waiting);
        pump(&d, false);
        assert_eq!(retry_start(&d, 1, &n), Retry::Nothing(text.clone()));
        assert!(d.starts().is_empty() && d.restarts().is_empty());
        assert_eq!(state_of(&root, "A"), Some(State::Waiting));
        // The journal gone, the pump carries it out.
        crate::rekey::clear_journal(&root).unwrap();
        pump(&d, false);
        assert_eq!(d.starts(), vec![(1, vec!["A".to_string()])]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn start_again_is_offered_only_for_the_latest_run() {
        let root = tmp("again_offer");
        let id = stopped_with(&root, "20260101-000000", &["20260101-000000"], &["A", "B"]);
        let n = crate::timeline::list_notifications(&root).remove(0);
        assert!(may_start_again(&n, Some("20260101-000000"), "stopped"));
        assert!(!may_start_again(&n, Some("20260102-000000"), "stopped"), "a later run");
        assert!(!may_start_again(&n, None, "stopped"));
        for mode in ["preparing", "running", "halting"] {
            assert!(!may_start_again(&n, Some("20260101-000000"), mode), "{mode}");
        }
        let mut other = n.clone();
        other.kind = "pr_failed".into();
        assert!(!may_start_again(&other, Some("20260101-000000"), "stopped"));
        let mut done = n.clone();
        done.answered = Some(answers::Answered { kind: Kind::Retry, note: None, from: Source::App, ts_ms: 1 });
        assert!(!may_start_again(&done, Some("20260101-000000"), "stopped"));
        let mut no_session = n;
        no_session.session = None;
        assert!(!may_start_again(&no_session, None, "stopped"));
        let d = Fake::new(&root);
        assert_eq!(again(&d, &id), Again::Started);
        assert_eq!(d.now_unlocked.load(Ordering::SeqCst), 0, "the mark is made under the run state's lock");
        assert!(d.starts().is_empty(), "never a named selection's Start");
        assert_eq!(d.restarts(), vec![(1, ids(&["A", "B"]))], "a restart with the stopped run's unfinished tickets");
        let marked = crate::timeline::list_notifications(&root).remove(0).answered.expect("answered");
        assert_eq!((marked.kind, marked.from, marked.note), (Kind::Retry, Source::App, None));
        let t = d.told_again.lock().unwrap().clone();
        assert_eq!(t.len(), 1);
        assert_eq!((t[0].group_id, t[0].notice_id.as_str(), t[0].line.as_str()), (1, id.as_str(), "Started the run."));
        assert_eq!(
            serde_json::to_value(&t[0]).unwrap(),
            serde_json::json!({"group_id": 1, "notice_id": id, "story": "", "from": "app",
                "outcome": {"outcome": "started"}, "line": "Started the run."})
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_later_run_makes_it_run_since() {
        let root = tmp("again_later");
        let id = stopped(&root, "20260101-000000", &["20260101-000000", "20260102-000000"]);
        let d = Fake::new(&root);
        assert_eq!(again(&d, &id), Again::RunSince);
        assert!(d.starts().is_empty());
        assert!(d.restarts().is_empty());
        assert_eq!(crate::timeline::list_notifications(&root).remove(0).answered, None, "left as it was");
        // A run active now: the same.
        let id2 = stopped(&root, "20260102-000000", &[]);
        d.mode("running", Some(1));
        assert_eq!(again(&d, &id2), Again::RunSince);
        assert!(d.starts().is_empty());
        assert!(d.restarts().is_empty());
        // An unknown notice, and a project that is gone.
        d.mode("stopped", None);
        assert_eq!(again(&d, "nope"), Again::RunSince);
        assert_eq!(start_again(&d, 99, &id2, Source::App), Again::RunSince);
        assert_eq!(d.told_again.lock().unwrap().last().unwrap().line, "A run has started since. Nothing was done.");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_second_press_is_run_since() {
        let root = tmp("again_twice");
        let id = stopped(&root, "20260101-000000", &["20260101-000000"]);
        let d = Fake::new(&root);
        assert_eq!(again(&d, &id), Again::Started);
        assert_eq!(again(&d, &id), Again::RunSince);
        assert_eq!(d.restarts().len(), 1, "started once");
        // Two at once: exactly one.
        let root2 = tmp("again_race2");
        let id2 = stopped(&root2, "20260101-000000", &["20260101-000000"]);
        let d2 = Fake::new(&root2);
        let r: Vec<Again> = std::thread::scope(|s| {
            let hs: Vec<_> = (0..2).map(|_| s.spawn(|| again(&d2, &id2))).collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert_eq!(r.iter().filter(|a| **a == Again::Started).count(), 1);
        assert_eq!(d2.restarts().len(), 1);
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&root2);
    }

    #[test]
    fn a_refused_start_reports_why() {
        let root = tmp("again_refused");
        let id = stopped(&root, "20260101-000000", &["20260101-000000"]);
        let d = Fake::new(&root);
        *d.start_result.lock().unwrap() = Err("none of the engines is signed in".into());
        assert_eq!(again(&d, &id), Again::NotStarted { why: "none of the engines is signed in".into() });
        assert_eq!(d.told_again.lock().unwrap()[0].line, "The run did not start: none of the engines is signed in.");
        assert_eq!(crate::timeline::list_notifications(&root).remove(0).answered, None, "open again after a refusal");
        // Once the cause is fixed a further press starts.
        *d.start_result.lock().unwrap() = Ok(());
        assert_eq!(again(&d, &id), Again::Started);
        assert!(crate::timeline::list_notifications(&root).remove(0).answered.is_some(), "a Start that succeeded stays answered");
        assert_eq!(again(&d, &id), Again::RunSince);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn again_lines() {
        assert_eq!(again_line(&Again::Started), "Started the run.");
        let l = |w: &str| again_line(&Again::NotStarted { why: w.into() });
        assert_eq!(l("Nothing is ready to run"), "The run did not start: Nothing is ready to run.");
        assert_eq!(l("Start cancelled."), "The run did not start: Start cancelled.");
        assert_eq!(l("is it signed in?"), "The run did not start: is it signed in?");
        assert_eq!(l("no!"), "The run did not start: no!");
        assert_eq!(again_line(&Again::RunSince), "A run has started since. Nothing was done.");
        assert_eq!(serde_json::to_value(Again::NotStarted { why: "w".into() }).unwrap(), serde_json::json!({"outcome": "not_started", "why": "w"}));
        assert_eq!(serde_json::to_value(Again::RunSince).unwrap(), serde_json::json!({"outcome": "run_since"}));
    }

    // ---- fix round 2, A: Start again starts the stopped run's tickets ----

    #[test]
    fn start_again_with_an_empty_list_starts_with_an_empty_selection() {
        // A notice written before the list existed, or a run whose every ticket finished.
        let root = tmp("again_empty");
        let id = stopped(&root, "20260101-000000", &["20260101-000000"]);
        let d = Fake::new(&root);
        // What `play_core` answers an empty selection.
        *d.start_result.lock().unwrap() = Err("Nothing is ready to run".into());
        assert_eq!(again(&d, &id), Again::NotStarted { why: "Nothing is ready to run".into() });
        assert_eq!(d.restarts(), vec![(1, vec![])], "an empty list, never `None`");
        assert!(d.starts().is_empty());
        assert_eq!(d.told_again.lock().unwrap()[0].line, "The run did not start: Nothing is ready to run.");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn unfinished_is_every_ticket_but_those_that_reached_review() {
        let root = tmp("unfinished");
        let mut loops = vec![
            story(&root, "R", "ready", "F", &[]),
            story(&root, "AU", "ready", "F", &[]),
            story(&root, "IR", "in_review", "F", &[]),
            story(&root, "P", "needs_human", "F", &[]),
            story(&root, "E", "ready", "F", &[]),
            story(&root, "W", "ready", "F", &[]),
            story(&root, "M", "ready", "F", &[]),
            story(&root, "RV", "ready", "F", &[]),
        ];
        loops[1].phase = Phase::Authoring;
        loops[4].phase = Phase::Errored;
        loops[5].phase = Phase::Waiting { step: crate::keepalive::Step::Author, until: 0, reason: "offline".into() };
        loops[6].phase = Phase::MachineHeld { component: "app".into(), reason: "no xcode".into() };
        loops[7].phase = Phase::Reviewing;
        assert_eq!(unfinished(&loops), ids(&["R", "AU", "P", "E", "W", "M", "RV"]), "board order, parked included");
        assert!(unfinished(&[]).is_empty());
        let mut all_done = loops.clone();
        for l in &mut all_done {
            l.phase = Phase::InReview;
        }
        assert!(unfinished(&all_done).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn start_again_also_carries_out_a_waiting_answer_off_the_list() {
        let root = tmp("again_waiting");
        let id = stopped_with(&root, "20260101-000000", &["20260101-000000"], &["A", "P"]);
        // W: answered, its own Start refused, so Ready with a Waiting record,
        // and not on the stopped run's board (it was not selected).
        story(&root, "W", "ready", "F", &[]);
        let nw = notice(&root, "W", Offer::default());
        record(&root, "W", &nw, Kind::Retry, None, State::Waiting);
        // P is on the list already: named once.
        story(&root, "P", "needs_human", "F", &[]);
        let np = notice(&root, "P", Offer::default());
        record(&root, "P", &np, Kind::Retry, None, State::Waiting);
        // An answer in force is the board's business, not the selection's.
        story(&root, "I", "ready", "F", &[]);
        let ni = notice(&root, "I", Offer::default());
        record(&root, "I", &ni, Kind::Retry, None, State::InForce);
        let d = Fake::new(&root);
        assert_eq!(again(&d, &id), Again::Started);
        assert_eq!(d.restarts(), vec![(1, ids(&["A", "P", "W"]))]);
        assert_eq!(state_of(&root, "W"), Some(State::Waiting), "left for that Start's `apply_at_start` to take");
        let _ = std::fs::remove_dir_all(&root);
    }

    // ---- Task 8, follow-up 1 --------------------------------------------

    #[test]
    fn a_press_while_the_first_is_starting_is_run_since_and_a_refusal_reopens() {
        // The Start itself is where the second press arrives: still marked.
        struct Probe<'a>(&'a Fake, Mutex<Vec<Again>>);
        impl AnswerDeps for Probe<'_> {
            fn with_run_state(&self, f: &mut dyn FnMut(&str, Option<i64>)) { self.0.with_run_state(f) }
            fn desk(&self) -> Option<(i64, PathBuf, Arc<AtomicBool>)> { self.0.desk() }
            fn project(&self, g: i64) -> Result<(PathBuf, String), String> { self.0.project(g) }
            fn projects(&self) -> Vec<(i64, PathBuf)> { self.0.projects() }
            fn stories(&self, g: i64) -> Result<Vec<StoryNow>, String> { self.0.stories(g) }
            fn role_engines(&self, g: i64) -> Vec<String> { self.0.role_engines(g) }
            fn allow_reach(&self, g: i64, s: &str) -> Option<orchestrator::EditReach> { self.0.allow_reach(g, s) }
            fn start(&self, g: i64, ids: Vec<String>) -> Result<(), String> { self.0.start(g, ids) }
            fn restart(&self, g: i64, ids: Vec<String>) -> Result<(), String> {
                let id = crate::timeline::list_notifications(&self.0.root).remove(0).id;
                self.1.lock().unwrap().push(start_again(self.0, g, &id, Source::App));
                self.0.restart(g, ids)
            }
            fn tell_again(&self, t: &ToldAgain) { self.0.tell_again(t) }
            fn tell_result(&self, t: &Told) { self.0.tell_result(t) }
            fn now_ms(&self) -> u64 { self.0.now_ms() }
            fn pump_gate(&self) -> &PumpGate { self.0.pump_gate() }
            fn take_stop_mark(&self) -> bool { self.0.take_stop_mark() }
            fn after_refused_start(&self, u: bool) { self.0.after_refused_start(u) }
        }
        let root = tmp("again_starting");
        let id = stopped(&root, "20260101-000000", &["20260101-000000"]);
        let fake = Fake::new(&root);
        *fake.start_result.lock().unwrap() = Err("no engine".into());
        let p = Probe(&fake, Mutex::new(vec![]));
        assert_eq!(start_again(&p, 1, &id, Source::App), Again::NotStarted { why: "no engine".into() });
        assert_eq!(p.1.lock().unwrap().clone(), vec![Again::RunSince], "marked while the first Start runs");
        assert_eq!(crate::timeline::list_notifications(&root).remove(0).answered, None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn clear_answered_takes_the_mark_off_one_notice() {
        let root = tmp("clear_answered");
        let a = stopped(&root, "20260101-000000", &[]);
        let b = stopped(&root, "20260101-000000", &[]);
        let mark = answers::Answered { kind: Kind::Retry, note: None, from: Source::App, ts_ms: 1 };
        assert!(!crate::timeline::clear_answered(&root, &a), "nothing to clear");
        assert!(crate::timeline::mark_answered(&root, &a, &mark));
        assert!(crate::timeline::mark_answered(&root, &b, &mark));
        assert!(crate::timeline::clear_answered(&root, &a));
        let all = crate::timeline::list_notifications(&root);
        assert_eq!((all[0].answered.is_none(), all[1].answered.is_some()), (true, true));
        assert!(!crate::timeline::clear_answered(&root, "nope"));
        assert!(crate::timeline::mark_answered(&root, &a, &mark), "it can be marked again");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_end_mark_drops_trailing_whitespace_first() {
        for why in ["x.\n", "x. ", "x.", " x. \n"] {
            assert_eq!(again_line(&Again::NotStarted { why: why.into() }), "The run did not start: x.".replace("x.", &format!("{}.", why.trim().trim_end_matches('.'))), "{why:?}");
            assert_eq!(line("A", &Outcome::NotStarted { why: why.into() }), "A is Ready, but the run did not start: x.".replace("x.", &format!("{}.", why.trim().trim_end_matches('.'))), "{why:?}");
        }
        assert_eq!(again_line(&Again::NotStarted { why: "x!\n".into() }), "The run did not start: x!");
        assert_eq!(again_line(&Again::NotStarted { why: "x\n".into() }), "The run did not start: x.");
    }

    #[test]
    fn the_pump_orders_projects_by_the_minimum_time_whatever_the_order_given() {
        let rec = |ts: u64| Answer {
            story: "A".into(),
            notice_id: "n".into(),
            kind: Kind::Retry,
            note: None,
            allow_path: None,
            from: Source::App,
            ts_ms: ts,
            state: State::Waiting,
            with: vec![],
        };
        assert_eq!(oldest_ts(&[rec(30), rec(10), rec(20)]), 10);
        assert_eq!(oldest_ts(&[rec(5)]), 5);
    }

    #[test]
    fn the_pump_tells_started_only_for_the_answers_it_carries_out() {
        let (root, na) = parked_a("pump_ride_along");
        story(&root, "B", "needs_human", "Login", &[]);
        let nb = notice(&root, "B", Offer::default());
        let d = Fake::new(&root);
        // A: its own Start was refused earlier (told "did not start"), so it rides along.
        *d.start_result.lock().unwrap() = Err("no engine".into());
        give(&d, &na, Kind::Retry, None);
        // B: told it waits for the current run's end.
        d.mode("halting", Some(1));
        assert_eq!(give(&d, &nb, Kind::Retry, None), Outcome::Waits { why: Wait::Ending });
        d.mode("stopped", None);
        *d.start_result.lock().unwrap() = Ok(());
        let before = d.told.lock().unwrap().len();
        pump(&d, false);
        assert_eq!(d.starts().last(), Some(&(1, vec!["A".to_string(), "B".to_string()])));
        let told: Vec<(String, String)> =
            d.told.lock().unwrap()[before..].iter().map(|t| (t.story.clone(), t.line.clone())).collect();
        assert_eq!(told, vec![("B".to_string(), "Started a run for B.".to_string())]);
        let _ = std::fs::remove_dir_all(&root);
    }

    // ---- final fix wave: a refused own Start pumps (I4) ------------------

    /// `Fake`, whose first Start (an answer's own, or a "Start again") runs
    /// `during` first, as what happens while that Start prepares, and is then
    /// refused with `why`. Every later Start is the fake's own (the pump's).
    struct During<'a> {
        fake: &'a Fake,
        during: Mutex<Option<Box<dyn FnOnce(&Fake) + 'a>>>,
        why: String,
    }

    impl<'a> During<'a> {
        fn new(fake: &'a Fake, why: &str, during: impl FnOnce(&Fake) + 'a) -> Self {
            During { fake, during: Mutex::new(Some(Box::new(during))), why: why.into() }
        }
    }

    impl AnswerDeps for During<'_> {
        fn with_run_state(&self, f: &mut dyn FnMut(&str, Option<i64>)) { self.fake.with_run_state(f) }
        fn desk(&self) -> Option<(i64, PathBuf, Arc<AtomicBool>)> { self.fake.desk() }
        fn project(&self, g: i64) -> Result<(PathBuf, String), String> { self.fake.project(g) }
        fn projects(&self) -> Vec<(i64, PathBuf)> { self.fake.projects() }
        fn stories(&self, g: i64) -> Result<Vec<StoryNow>, String> { self.fake.stories(g) }
        fn role_engines(&self, g: i64) -> Vec<String> { self.fake.role_engines(g) }
        fn allow_reach(&self, g: i64, s: &str) -> Option<orchestrator::EditReach> { self.fake.allow_reach(g, s) }
        fn start(&self, g: i64, ids: Vec<String>) -> Result<(), String> {
            let first = self.during.lock().unwrap().take();
            let Some(f) = first else { return self.fake.start(g, ids) };
            f(self.fake);
            self.fake.starts.lock().unwrap().push((g, ids));
            Err(self.why.clone())
        }
        fn restart(&self, g: i64, ids: Vec<String>) -> Result<(), String> {
            let first = self.during.lock().unwrap().take();
            let Some(f) = first else { return self.fake.restart(g, ids) };
            f(self.fake);
            self.fake.restarts.lock().unwrap().push((g, ids));
            Err(self.why.clone())
        }
        fn tell_again(&self, t: &ToldAgain) { self.fake.tell_again(t) }
        fn tell_result(&self, t: &Told) { self.fake.tell_result(t) }
        fn now_ms(&self) -> u64 { self.fake.now_ms() }
        fn pump_gate(&self) -> &PumpGate { self.fake.pump_gate() }
        fn take_stop_mark(&self) -> bool { self.fake.take_stop_mark() }
        fn after_refused_start(&self, u: bool) { self.fake.after_refused_start(u) }
    }

    /// The lines told about `story`, in order.
    fn lines_of(d: &Fake, story: &str) -> Vec<String> {
        d.told.lock().unwrap().iter().filter(|t| t.story == story).map(|t| t.line.clone()).collect()
    }

    /// While A's own Start prepares, Y is answered and told it waits for
    /// that Start; the Start is refused. A parked Y, its notice, the fake
    /// (pumping on a refusal, as the app does), and `during` for that Start.
    fn y_waits_on_a_refused_start(name: &str) -> (PathBuf, String, Fake, String) {
        let (root, na) = parked_a(name);
        story(&root, "Y", "needs_human", "Login", &[]);
        let ny = notice(&root, "Y", Offer::default());
        let fake = Fake::new(&root);
        fake.pump_on_refusal.store(true, Ordering::SeqCst);
        (root, na, fake, ny)
    }

    fn answer_y_while_starting(f: &Fake, ny: &str) {
        f.mode("preparing", Some(1));
        assert_eq!(answer(f, 1, ny, Kind::Retry, None, Source::App), Outcome::Waits { why: Wait::Starting });
        f.mode("stopped", None);
    }

    #[test]
    fn an_answer_that_waited_on_a_refused_own_start_is_carried_out() {
        let (root, na, fake, ny) = y_waits_on_a_refused_start("i4_own");
        let d = During::new(&fake, "none of the engines is signed in", |f| answer_y_while_starting(f, &ny));
        let o = answer(&d, 1, &na, Kind::Retry, None, Source::App);
        assert_eq!(o, Outcome::NotStarted { why: "none of the engines is signed in".into() });
        assert_eq!(fake.refused_starts.load(Ordering::SeqCst), 1);
        // Y is told once more: the pump started it.
        assert_eq!(
            lines_of(&fake, "Y"),
            vec!["Y will go in when the run has finished starting.".to_string(), "Started a run for Y.".to_string()]
        );
        // A is told once, and not carried out again: it rides along in Y's Start.
        assert_eq!(lines_of(&fake, "A"), vec!["A is Ready, but the run did not start: none of the engines is signed in.".to_string()]);
        let starts = fake.starts();
        assert_eq!(starts.len(), 2, "A's own Start, then the pump's: {starts:?}");
        assert_eq!(starts[0], (1, vec!["A".to_string()]));
        let mut second = starts[1].1.clone();
        second.sort();
        assert_eq!(second, vec!["A".to_string(), "Y".to_string()]);
        // Nothing more later.
        let n = fake.told.lock().unwrap().len();
        pump(&fake, false);
        assert_eq!((fake.starts().len(), fake.told.lock().unwrap().len()), (2, n));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_pumps_own_refused_start_does_not_pump_again() {
        let (root, na, fake, ny) = y_waits_on_a_refused_start("i4_no_loop");
        *fake.start_result.lock().unwrap() = Err("no engine".into());
        let d = During::new(&fake, "none of the engines is signed in", |f| answer_y_while_starting(f, &ny));
        answer(&d, 1, &na, Kind::Retry, None, Source::App);
        assert_eq!(fake.refused_starts.load(Ordering::SeqCst), 1, "only A's own Start");
        assert_eq!(fake.starts().len(), 2, "A's own Start and one pump's");
        assert_eq!(
            lines_of(&fake, "Y"),
            vec!["Y will go in when the run has finished starting.".to_string(), "Y is Ready, but the run did not start: no engine.".to_string()]
        );
        assert_eq!(lines_of(&fake, "A").len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_own_start_cancelled_by_the_users_stop_pumps_as_after_a_stop() {
        let (root, na, fake, ny) = y_waits_on_a_refused_start("i4_stop");
        let d = During::new(&fake, "Start cancelled.", |f| {
            answer_y_while_starting(f, &ny);
            f.stop_mark.store(true, Ordering::SeqCst);
        });
        answer(&d, 1, &na, Kind::Retry, None, Source::App);
        assert_eq!(fake.starts().len(), 1, "nothing is started after the user's Stop");
        assert_eq!(status_now(&root, "Y").as_deref(), Some("ready"));
        assert_eq!(lines_of(&fake, "Y")[1], "Y is Ready and will run at the next Start.");
        assert!(!fake.stop_mark.load(Ordering::SeqCst), "the mark is taken");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_refused_start_again_pumps() {
        let root = tmp("i4_again");
        let id = stopped(&root, "20260101-000000", &["20260101-000000"]);
        story(&root, "Y", "needs_human", "Login", &[]);
        let ny = notice(&root, "Y", Offer::default());
        let fake = Fake::new(&root);
        fake.pump_on_refusal.store(true, Ordering::SeqCst);
        let d = During::new(&fake, "no engine", |f| answer_y_while_starting(f, &ny));
        assert_eq!(start_again(&d, 1, &id, Source::App), Again::NotStarted { why: "no engine".into() });
        assert_eq!(fake.refused_starts.load(Ordering::SeqCst), 1);
        assert_eq!(fake.restarts(), vec![(1, vec![])], "the refused Start again");
        assert_eq!(fake.starts(), vec![(1, vec!["Y".to_string()])], "then the pump started Y");
        assert_eq!(lines_of(&fake, "Y")[1], "Started a run for Y.");
        // A Start again that runs pumps nothing.
        let root2 = tmp("i4_again_ok");
        let id2 = stopped(&root2, "20260101-000000", &["20260101-000000"]);
        let fake2 = Fake::new(&root2);
        assert_eq!(start_again(&fake2, 1, &id2, Source::App), Again::Started);
        assert_eq!(fake2.refused_starts.load(Ordering::SeqCst), 0);
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&root2);
    }

    #[test]
    fn an_own_start_that_runs_pumps_nothing() {
        let (root, n) = parked_a("i4_runs");
        let d = Fake::new(&root);
        assert_eq!(give(&d, &n, Kind::Retry, None), Outcome::Started);
        assert_eq!(d.refused_starts.load(Ordering::SeqCst), 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    // ---- final fix wave: no story file changes under a Start (M6) ------

    #[test]
    fn a_start_that_began_before_the_files_are_set_keeps_them() {
        // The answer is accepted with no run; a Start begins before its files are set.
        let (root, n) = parked_a("m6_answer");
        let d = Fake::new(&root);
        *d.flip_on_read.lock().unwrap() = Some(("preparing".into(), Some(1)));
        assert_eq!(give(&d, &n, Kind::Retry, None), Outcome::Waits { why: Wait::Starting });
        assert_eq!(status_now(&root, "A").as_deref(), Some("needs_human"), "the file is left to that Start");
        assert!(d.starts().is_empty());
        assert_eq!(answers::load(&root, "A").map(|a| a.state), Some(State::Waiting));
        assert_eq!(d.refused_starts.load(Ordering::SeqCst), 0, "not a refusal");
        // Told again when that Start takes it.
        let at = start_takes_it(&root);
        assert_eq!(told_after_take(1, &at.took).len(), 1);
        // Another project's Start: its name.
        let other = tmp("m6_other");
        let (root2, n2) = parked_a("m6_answer_2");
        let mut d2 = Fake::new(&root2);
        d2.others = vec![(2, other.clone(), "Other".into())];
        *d2.flip_on_read.lock().unwrap() = Some(("running".into(), Some(2)));
        assert_eq!(give(&d2, &n2, Kind::Retry, None), Outcome::Waits { why: Wait::OtherProject("Other".into()) });
        assert_eq!(status_now(&root2, "A").as_deref(), Some("needs_human"));
        for r in [root, root2, other] {
            let _ = std::fs::remove_dir_all(&r);
        }
    }

    #[test]
    fn the_pump_changes_no_file_under_a_start_that_began_meanwhile() {
        for after_user_stop in [true, false] {
            let (root, n) = parked_a(&format!("m6_pump_{after_user_stop}"));
            let d = Fake::new(&root);
            d.mode("halting", Some(1));
            give(&d, &n, Kind::Retry, None);
            d.mode("stopped", None);
            *d.flip_on_read.lock().unwrap() = Some(("preparing".into(), Some(1)));
            pump(&d, after_user_stop);
            assert_eq!(status_now(&root, "A").as_deref(), Some("needs_human"), "{after_user_stop}");
            assert!(d.starts().is_empty(), "{after_user_stop}");
            assert_eq!(d.lines().last().map(String::as_str), Some("A will go in when the run has finished starting."));
            assert_eq!(answers::load(&root, "A").map(|a| a.state), Some(State::Waiting));
            // That Start takes it and the user hears so.
            let at = start_takes_it(&root);
            assert_eq!(told_after_take(1, &at.took).len(), 1, "{after_user_stop}");
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    // ---- fix round 2, task C: "Try again" under a refused Start's line ----

    /// A parked A answered from the phone whose own Start was refused: A is
    /// Ready and its record waits.
    fn refused_from_the_phone(name: &str) -> (PathBuf, String, Fake) {
        let (root, n) = parked_a(name);
        let d = Fake::new(&root);
        *d.start_result.lock().unwrap() = Err("GitHub is unreachable".into());
        let o = answer(&d, 1, &n, Kind::Retry, None, Source::Telegram);
        assert_eq!(o, Outcome::NotStarted { why: "GitHub is unreachable".into() });
        assert_eq!(status_now(&root, "A").as_deref(), Some("ready"));
        assert_eq!(answers::load(&root, "A").map(|a| a.state), Some(State::Waiting));
        (root, n, d)
    }

    fn told(d: &Fake) -> Vec<Told> {
        d.told.lock().unwrap().clone()
    }

    #[test]
    fn only_a_refused_starts_line_on_the_phone_offers_try_again() {
        let t = |from: Source, outcome: Outcome| Told::new(1, "n", "A", from, outcome);
        let refused = t(Source::Telegram, Outcome::NotStarted { why: "GitHub is unreachable".into() });
        assert_eq!(to_phone(&refused), Some(("A is Ready, but the run did not start: GitHub is unreachable.", true)));
        // An answer given in the app is told in the app only.
        assert_eq!(to_phone(&t(Source::App, Outcome::NotStarted { why: "x".into() })), None);
        assert_eq!(to_phone(&t(Source::App, Outcome::Started)), None);
        // After the user's Stop: no button, the Stop is not undone.
        assert_eq!(to_phone(&t(Source::Telegram, Outcome::ReadyForNextStart)), Some(("A is Ready and will run at the next Start.", false)));
        for o in [Outcome::Started, Outcome::MovedOn, Outcome::GoingBack { blocked: 0 }, Outcome::Waits { why: Wait::Ending }] {
            assert_eq!(to_phone(&t(Source::Telegram, o.clone())).map(|p| p.1), Some(false), "{o:?}");
        }
    }

    #[test]
    fn a_retry_carries_out_what_waits_for_that_project_and_tells_it() {
        let (root, n, mut d) = refused_from_the_phone("c1_retry");
        // Another project with a parked ticket whose answer waits: not this tap's.
        let (other, on) = parked_a("c1_retry_other");
        record(&other, "A", &on, Kind::Retry, None, State::Waiting);
        d.others = vec![(2, other.clone(), "Other".into())];
        *d.start_result.lock().unwrap() = Ok(());
        assert_eq!(retry_start(&d, 1, &n), Retry::Told);
        assert_eq!(d.starts(), vec![(1, vec!["A".to_string()]), (1, vec!["A".to_string()])], "this project only");
        let last = told(&d).pop().unwrap();
        assert_eq!((last.story.as_str(), last.line.as_str(), last.from), ("A", "Started a run for A.", Source::Telegram));
        assert_eq!(to_phone(&last).map(|p| p.1), Some(false));
        assert_eq!(answers::load(&other, "A").map(|a| a.state), Some(State::Waiting), "the other project's waits on");
        // Once: the Start applies the record, so a second tap finds it carried out.
        answers::take(&root, "A").unwrap();
        assert_eq!(retry_start(&d, 1, &n), Retry::Nothing("A run for A has started since. Nothing was done.".into()));
        assert_eq!(d.starts().len(), 2);
        for r in [root, other] {
            let _ = std::fs::remove_dir_all(&r);
        }
    }

    #[test]
    fn a_retry_refused_again_is_told_so_and_can_be_tapped_again() {
        let (root, n, d) = refused_from_the_phone("c1_again");
        assert_eq!(retry_start(&d, 1, &n), Retry::Told);
        let last = told(&d).pop().unwrap();
        assert_eq!(last.line, "A is Ready, but the run did not start: GitHub is unreachable.");
        assert_eq!(to_phone(&last).map(|p| p.1), Some(true), "the line carries the button again");
        assert_eq!(d.refused_starts.load(Ordering::SeqCst), 1, "the pump's own Start never pumps");
        assert_eq!(answers::load(&root, "A").map(|a| a.state), Some(State::Waiting));
        assert_eq!(retry_start(&d, 1, &n), Retry::Told);
        assert_eq!(d.starts().len(), 3);
        // A plain pump still leaves it to the next Start (only a tap retries it).
        pump(&d, false);
        assert_eq!(d.starts().len(), 3);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_retry_with_nothing_left_starts_nothing_and_says_why() {
        // The ticket moved on (moved by hand): the record goes too.
        let (root, n, d) = refused_from_the_phone("c1_moved");
        crate::stories::set_story_status(&root.join("stories").join("A.md"), "in_progress").unwrap();
        assert_eq!(retry_start(&d, 1, &n), Retry::Nothing("A has moved on. Nothing was done.".into()));
        assert!(answers::load(&root, "A").is_none(), "the record of a ticket that moved on is removed");
        assert_eq!(d.starts().len(), 1);
        // The ticket parked again since (a newer notice): moved on.
        let (root2, n2, d2) = refused_from_the_phone("c1_parked_again");
        notice(&root2, "A", Offer::default());
        assert_eq!(retry_start(&d2, 1, &n2), Retry::Nothing("A has moved on. Nothing was done.".into()));
        // An unknown notice or project.
        assert_eq!(retry_start(&d2, 1, "no-such-notice"), Retry::Nothing("That notice has moved on. Nothing was done.".into()));
        assert_eq!(retry_start(&d2, 9, &n2), Retry::Nothing("That notice has moved on. Nothing was done.".into()));
        assert_eq!(d2.starts().len(), 1);
        // Carried out since: a run started at the Mac took the record.
        let (root3, n3, d3) = refused_from_the_phone("c1_taken");
        answers::take(&root3, "A").unwrap();
        assert_eq!(retry_start(&d3, 1, &n3), Retry::Nothing("A run for A has started since. Nothing was done.".into()));
        answers::remove(&root3, "A");
        assert_eq!(retry_start(&d3, 1, &n3), Retry::Nothing("A run for A has started since. Nothing was done.".into()));
        assert_eq!(d3.starts().len(), 1);
        assert!(told(&d3).len() == 1, "nothing more is told: the tap's line says it");
        for r in [root, root2, root3] {
            let _ = std::fs::remove_dir_all(&r);
        }
    }

    #[test]
    fn a_retry_while_a_run_is_active_waits_for_it() {
        let (root, n, d) = refused_from_the_phone("c1_active");
        *d.start_result.lock().unwrap() = Ok(());
        // This project's run, started for other tickets: A is not on its board.
        d.mode("running", Some(1));
        let wake = d.open_desk(1);
        assert_eq!(retry_start(&d, 1, &n), Retry::Told);
        assert!(!wake.load(Ordering::SeqCst), "that run cannot take a ticket off its board");
        assert_eq!(told(&d).pop().unwrap().line, "A will go in when the current run has ended.");
        assert_eq!(d.starts().len(), 1);
        // The pump after that run carries it out.
        *d.desk.lock().unwrap() = None;
        d.mode("stopped", None);
        pump(&d, false);
        assert_eq!(d.starts().len(), 2);
        assert_eq!(told(&d).pop().unwrap().line, "Started a run for A.");
        // Another project's run, or a Start preparing.
        let other = tmp("c1_active_other");
        let (root2, n2, mut d2) = refused_from_the_phone("c1_active_2");
        d2.others = vec![(2, other.clone(), "Other".into())];
        d2.mode("running", Some(2));
        assert_eq!(retry_start(&d2, 1, &n2), Retry::Told);
        assert_eq!(told(&d2).pop().unwrap().line, "A will go in when Other's run has ended.");
        d2.mode("preparing", Some(1));
        assert_eq!(retry_start(&d2, 1, &n2), Retry::Told);
        assert_eq!(told(&d2).pop().unwrap().line, "A will go in when the run has finished starting.");
        assert_eq!(d2.starts().len(), 1);
        for r in [root, root2, other] {
            let _ = std::fs::remove_dir_all(&r);
        }
    }

    #[test]
    fn a_retry_while_the_pump_runs_is_carried_out_by_that_pump() {
        let (root, n, d) = refused_from_the_phone("c1_gate");
        *d.start_result.lock().unwrap() = Ok(());
        d.gate.running.store(true, SeqCst);
        assert_eq!(retry_start(&d, 1, &n), Retry::Told);
        assert_eq!(d.starts().len(), 1, "one pump at a time");
        // The running pump looks again: the tapped answer now counts as not carried out.
        d.gate.running.store(false, SeqCst);
        pump(&d, false);
        assert_eq!(d.starts(), vec![(1, vec!["A".to_string()]), (1, vec!["A".to_string()])]);
        assert_eq!(told(&d).pop().unwrap().line, "Started a run for A.");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_start_cancelled_by_the_users_stop_is_ready_for_the_next_start() {
        // The answer's own Start.
        let (root, n) = parked_a("c1_stop_own");
        let d = Fake::new(&root);
        *d.start_result.lock().unwrap() = Err("Start cancelled".into());
        d.stop_mark.store(true, SeqCst);
        let o = answer(&d, 1, &n, Kind::Retry, None, Source::Telegram);
        assert_eq!(o, Outcome::ReadyForNextStart);
        assert_eq!(to_phone(&told(&d)[0]).map(|p| p.1), Some(false), "no button: the Stop is not undone");
        assert!(!d.stop_mark.load(SeqCst), "the mark is taken");
        assert_eq!(answers::load(&root, "A").map(|a| a.state), Some(State::Waiting), "it rides the next Start");
        // The pump's own Start (here a tap's retry), cancelled by the Stop.
        let (root2, n2, d2) = refused_from_the_phone("c1_stop_pump");
        *d2.start_result.lock().unwrap() = Err("Start cancelled".into());
        d2.stop_mark.store(true, SeqCst);
        assert_eq!(retry_start(&d2, 1, &n2), Retry::Told);
        let last = told(&d2).pop().unwrap();
        assert_eq!(last.line, "A is Ready and will run at the next Start.");
        assert_eq!(to_phone(&last).map(|p| p.1), Some(false));
        assert!(!d2.stop_mark.load(SeqCst));
        for r in [root, root2] {
            let _ = std::fs::remove_dir_all(&r);
        }
    }

    // ---- fix round 2, final wave: W1 (what went back rides along), W6 ----

    /// A parked A that B and C wait for alone (C depends on `c_deps`),
    /// answered from the phone with no run; its Start is refused, so A, B
    /// and C are Ready and the record says B and C went back with A.
    fn a_blocks_b_and_c(name: &str, c_deps: &[&str]) -> (PathBuf, String, Fake) {
        let (root, na) = parked_a(name);
        story(&root, "B", "needs_human", "Login", &["A"]);
        notice(&root, "B", Offer { waits_for: vec!["A".into()], ..Offer::default() });
        story(&root, "C", "needs_human", "Login", c_deps);
        notice(&root, "C", Offer { waits_for: vec!["A".into()], ..Offer::default() });
        let d = Fake::new(&root);
        *d.start_result.lock().unwrap() = Err("GitHub is unreachable".into());
        let o = answer(&d, 1, &na, Kind::Retry, None, Source::Telegram);
        assert_eq!(o, Outcome::NotStarted { why: "GitHub is unreachable".into() });
        assert_eq!(d.starts(), vec![(1, ids(&["A", "B", "C"]))]);
        for id in ["A", "B", "C"] {
            assert_eq!(status_now(&root, id).as_deref(), Some("ready"), "{id}");
        }
        assert_eq!(answers::load(&root, "A").unwrap().with, ids(&["B", "C"]), "stored when first carried out");
        *d.start_result.lock().unwrap() = Ok(());
        (root, na, d)
    }

    fn last_start(d: &Fake) -> Vec<String> {
        d.starts().last().unwrap().1.clone()
    }

    #[test]
    fn try_again_starts_the_tickets_that_went_back_with_the_answer() {
        let (root, na, d) = a_blocks_b_and_c("w1_retry", &["A"]);
        assert_eq!(retry_start(&d, 1, &na), Retry::Told);
        assert_eq!(last_start(&d), ids(&["A", "B", "C"]));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_pump_after_a_run_starts_them_too() {
        let (root, na, mut d) = a_blocks_b_and_c("w1_pump", &["A"]);
        // "Try again" while another project's run is active: it waits for that run.
        let other = tmp("w1_pump_other");
        d.others = vec![(2, other.clone(), "Other".into())];
        d.mode("running", Some(2));
        assert_eq!(retry_start(&d, 1, &na), Retry::Told);
        d.mode("stopped", None);
        pump(&d, false);
        assert_eq!(d.starts().len(), 2);
        assert_eq!(last_start(&d), ids(&["A", "B", "C"]));
        for r in [root, other] {
            let _ = std::fs::remove_dir_all(&r);
        }
    }

    #[test]
    fn start_again_starts_them_too() {
        let (root, _na, d) = a_blocks_b_and_c("w1_again", &["A"]);
        let id = stopped(&root, "20260101-000000", &["20260101-000000"]);
        assert_eq!(start_again(&d, 1, &id, Source::Telegram), Again::Started);
        assert_eq!(d.restarts(), vec![(1, ids(&["A", "B", "C"]))]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_record_written_before_the_field_starts_its_ticket_alone_as_before() {
        let (root, na, d) = a_blocks_b_and_c("w1_old", &["A"]);
        let file = root.join(".mezkaa").join("answers").join("A.json");
        let mut v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        v.as_object_mut().unwrap().remove("with");
        std::fs::write(&file, v.to_string()).unwrap();
        assert!(answers::load(&root, "A").unwrap().with.is_empty(), "read as empty");
        assert_eq!(retry_start(&d, 1, &na), Retry::Told);
        assert_eq!(last_start(&d), ids(&["A"]));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_stored_ticket_that_moved_on_is_left_out_and_the_rest_start() {
        let (root, na, d) = a_blocks_b_and_c("w1_moved", &["A"]);
        crate::stories::set_story_status(&root.join("stories").join("B.md"), "backlog").unwrap();
        assert_eq!(retry_start(&d, 1, &na), Retry::Told);
        assert_eq!(last_start(&d), ids(&["A", "C"]));
        // A stored ticket that depends on one that moved on cannot run either:
        // it is left out too, so the named Start is not refused as a whole.
        let (root2, na2, d2) = a_blocks_b_and_c("w1_moved_dep", &["A", "B"]);
        crate::stories::set_story_status(&root2.join("stories").join("B.md"), "backlog").unwrap();
        assert_eq!(retry_start(&d2, 1, &na2), Retry::Told);
        assert_eq!(last_start(&d2), ids(&["A"]));
        for r in [root, root2] {
            let _ = std::fs::remove_dir_all(&r);
        }
    }

    /// The stored riders are Ready already: the pump starts them and does not
    /// write their files again (a hand move made meanwhile is not overwritten).
    #[cfg(unix)]
    #[test]
    fn the_pump_starts_the_riders_without_writing_them() {
        use std::os::unix::fs::PermissionsExt;
        let (root, na, d) = a_blocks_b_and_c("last_riders", &["A"]);
        let b = root.join("stories").join("B.md");
        std::fs::set_permissions(&b, std::fs::Permissions::from_mode(0o444)).unwrap();
        let r = retry_start(&d, 1, &na);
        std::fs::set_permissions(&b, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(r, Retry::Told);
        assert_eq!(told(&d).pop().unwrap().line, "Started a run for A.", "B's file was not written");
        assert_eq!(last_start(&d), ids(&["A", "B", "C"]));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_write_after_the_users_stop_offers_no_try_again() {
        use std::os::unix::fs::PermissionsExt;
        let (root, n) = parked_a("w6_stop");
        let d = Fake::new(&root);
        d.mode("halting", Some(1));
        assert_eq!(answer(&d, 1, &n, Kind::Retry, None, Source::Telegram), Outcome::Waits { why: Wait::Ending });
        d.mode("stopped", None);
        let file = root.join("stories").join("A.md");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o444)).unwrap();
        pump(&d, true);
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        let last = told(&d).pop().unwrap();
        assert!(last.line.starts_with("A is Ready, but the run did not start: "), "{}", last.line);
        assert_eq!(to_phone(&last), Some((last.line.as_str(), false)), "the user's Stop is not undone");
        assert!(d.starts().is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }
}
