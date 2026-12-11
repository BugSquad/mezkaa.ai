//! Roadmap ticket writing, the part that runs things, behind `RoadmapDeps` (spec §8.1 to
//! §8.3): "Write tickets for N kept" and "Write again" (`write`), the job's own thread with a
//! pool of `at_once` workers that each take one feature at a time (its draft, Munazir's
//! challenge, the ruling when one is needed, then `roadmap_tickets`' checks and settling), Stop
//! and a quit through the registry, and the launch pass (`at_launch`). The notices go out
//! through `RoadmapDeps::tell`, the rows through `RoadmapDeps::writing_progress`.
//!
//! Who writes which file of the project's store (`roadmap_store`), and when:
//! - `write`, on the caller's thread, reads every store file first (one that does not read
//!   refuses and is left alone), claims the app's one roadmap registry for `Job::Tickets`
//!   (`roadmap_run::Registry`, so a generation and a writing refuse each other), reads them
//!   again under the claim, and saves a fresh running `writing.json` (the stored `partial`
//!   carried over).
//! - From then until it returns, the job's thread (`roadmap-tickets-<group id>`), which holds
//!   the claim, is the only writer of `writing.json` and `roadmap.json`. Its workers write
//!   nothing: each finished run's result comes to the thread over a channel, and a finished
//!   draft or challenge is stored in the writing's `partial` before anything else, so a later
//!   writing with the same draft prompt does not pay for it again. A settled feature's drafts
//!   go into `roadmap.json` (`roadmap_features::put_tickets`) and its `partial` leaves. Its drop
//!   guard lets the claim go on every way out, a panic included.
//! - `at_launch` turns a stored running writing into "Mezkaa was closed".
//!
//! `generation.json` is read once, by `write`'s check that no generation runs, and never
//! written here; the generation's code never reads or writes `writing.json`. Every engine run
//! goes through `roadmap_run::run_block`, so through `RoadmapDeps::run` and
//! `engine::roadmap_argv`; nothing here builds an argv, takes `OrchState` or starts a build
//! run. The registry's lock is the only lock, taken only inside its own calls; none is held
//! across a run, a save, a notice or a report.

use crate::roadmap::{all_findings, clean, Finding, Understanding};
use crate::roadmap_features::{
    on_board, put_tickets, writable, Comp, Decision, Evidence, Feature, LeftOut, Ticket, GONE_FEATURE, NOTE_MAX, ON_BOARD,
};
use crate::roadmap_prompt::{ticket_challenge, ticket_ruling, tickets, TicketsIn};
use crate::roadmap_run::{
    folder_gone, run_block, Job, Keep, Registry, RoadmapDeps, RoadmapEngines, RunFail, Told, BROKE, CLOSED,
    LINE_MAX, NO_COMPONENT, NO_DATA_DIR, NO_ENGINE, OTHER_RUN_MINS, PROGRESS_EVERY_MS, STOPPED_BY_YOU, TICK,
};
use crate::roadmap_store::{self as store, Partial, Row, RowState, Stage, Status, Writing};
use crate::roadmap_tickets::{check_tickets, needs_ruling, read_ticket_challenge, read_tickets, settle_tickets, TicketChallenge, TicketDraft, TicketKnown};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;

pub(crate) const WAIT_GENERATION: &str = "Wait for the generation, or stop it.";
pub(crate) const ALL_WRITTEN: &str = "Every kept feature has its tickets.";
pub(crate) const KEEP_FIRST: &str = "Keep the feature first.";
pub(crate) const LONG_NOTE: &str = "Keep the note under 500 characters.";
/// A feature whose settled drafts are all left out.
const ALL_FAILED: &str = "Every ticket failed the checks.";
/// The stop a panic on the job's thread leaves.
const BROKE_WRITING: &str = "Mezkaa hit an error of its own while writing tickets.";
/// The stop of a job whose writing is not the running one it was started for.
const WRITING_GONE: &str = "The ticket writing was removed. Write the tickets again.";
/// A feature that left the roadmap before its turn.
const FEATURE_LEFT: &str = "The feature is no longer on the roadmap.";
/// The prefix of a writing's stop in its notice.
const TOLD_PREFIX: &str = "Ticket writing: ";

/// What the user asked for.
#[derive(Clone, Debug, PartialEq)]
pub enum Ask {
    /// "Write tickets for N kept": every writable feature (`roadmap_features::writable`).
    Kept,
    /// "Write again" for one feature, with the user's note to the writer.
    Again { feature: String, note: String },
}

/// The three runs of a feature, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Step {
    Draft,
    Challenge,
    Ruling,
}

/// Why a feature's tickets were not challenged when Munazir's engine cannot make a roadmap run.
pub(crate) const CANNOT_CHALLENGE: &str = "Munazir's engine cannot read a project";

impl Step {
    fn label(self) -> &'static str {
        match self {
            Step::Draft => "Draft",
            Step::Challenge => "Munazir's challenge",
            Step::Ruling => "Ruling",
        }
    }
}

/// "Write tickets for N kept" and "Write again": checks, claims the registry, stores a fresh
/// writing and starts the job's thread, which holds `keep`.
pub fn write(d: Arc<dyn RoadmapDeps>, reg: Registry, group_id: i64, ask: Ask, keep: Keep, progress: Progress) -> Result<(), String> {
    write_kept(d, reg, group_id, ask, keep, progress).map(drop)
}

/// Told (done, total) features when the job starts and each time a feature's turn ends. The
/// app makes it from the busy guard's handle; it takes no lock of the job's.
pub type Progress = Arc<dyn Fn(u32, u32) + Send + Sync>;

/// `write`, with the job's thread's handle (tests join it).
#[cfg_attr(not(test), allow(dead_code))] // the tests' and the live harness's entry
pub(crate) fn write_thread(d: Arc<dyn RoadmapDeps>, reg: Registry, group_id: i64, ask: Ask) -> Result<JoinHandle<()>, String> {
    write_kept(d, reg, group_id, ask, Box::new(()), Arc::new(|_, _| {}))
}

fn write_kept(d: Arc<dyn RoadmapDeps>, reg: Registry, group_id: i64, ask: Ask, keep: Keep, progress: Progress) -> Result<JoinHandle<()>, String> {
    let base = d.base_dir();
    if base.as_os_str().is_empty() {
        return Err(NO_DATA_DIR.into());
    }
    let comps = d.components(group_id)?;
    if comps.is_empty() {
        return Err(NO_COMPONENT.into());
    }
    if let Some(c) = comps.iter().find(|c| !d.exists(&c.root)) {
        return Err(folder_gone(c));
    }
    let orchestrator = d.engines(group_id)?.orchestrator;
    if d.can_study(&orchestrator).is_err() {
        return Err(NO_ENGINE.into());
    }
    let dir = d.store_dir(group_id)?;
    plan(&dir, &ask)?;
    reg.claim_job(group_id, &d.project_name(group_id), Job::Tickets)?;
    // Read again under the claim: a writing that ended in between may have written these
    // features, and nothing else writes the store while the claim is held.
    let fresh = plan(&dir, &ask).and_then(|(features, notes, old)| {
        let w = Writing {
            status: Status::Running,
            features,
            notes,
            partial: old.partial,
            started_ms: d.now_ms(),
            ..Writing::default()
        };
        store::save_writing(&dir, &w)
    });
    if let Err(e) = fresh {
        reg.release(group_id);
        return Err(e);
    }
    d.changed(group_id);
    launch(d, reg, group_id, keep, progress)
}

/// The job's features in order, their notes to the writer, and the stored writing.
type Planned = (Vec<String>, BTreeMap<String, String>, Writing);

/// `write`'s checks of the store, in order: every file reads, no generation runs, then what
/// `ask` needs.
fn plan(dir: &Path, ask: &Ask) -> Result<Planned, String> {
    // The one read of generation.json in this module.
    let g = store::load_generation(dir)?;
    store::load_studies(dir)?;
    let r = store::load_roadmap(dir)?;
    let w = store::load_writing(dir)?;
    if g.status == Status::Running {
        return Err(WAIT_GENERATION.into());
    }
    let mut notes = BTreeMap::new();
    let features = match ask {
        Ask::Kept => {
            let ids = writable(&r);
            if ids.is_empty() {
                return Err(ALL_WRITTEN.into());
            }
            // A note the user gave an earlier "Write again" stays the writer's note.
            for f in r.features.iter().filter(|f| ids.contains(&f.id) && !f.tickets_note.is_empty()) {
                notes.insert(f.id.clone(), f.tickets_note.clone());
            }
            ids
        }
        Ask::Again { feature, note } => {
            let f = r.features.iter().find(|f| f.id == *feature).ok_or_else(|| GONE_FEATURE.to_string())?;
            if f.decision != Decision::Kept {
                return Err(KEEP_FIRST.into());
            }
            if on_board(f) {
                return Err(ON_BOARD.into());
            }
            if note.chars().count() > NOTE_MAX {
                return Err(LONG_NOTE.into());
            }
            notes.insert(feature.clone(), clean(note, NOTE_MAX));
            vec![feature.clone()]
        }
    };
    Ok((features, notes, w))
}

/// At launch: every writing the store shows as running becomes "Stopped: Mezkaa was closed".
/// No notice. A project whose store folder does not resolve (`RoadmapDeps::store_dir`) is
/// skipped.
pub fn at_launch(d: &dyn RoadmapDeps, group_ids: &[i64]) {
    for &id in group_ids {
        let Ok(dir) = d.store_dir(id) else { continue };
        if let Ok(mut w) = store::load_writing(&dir) {
            if w.status == Status::Running {
                stopped_as(&mut w, CLOSED.into(), false);
                if let Err(e) = store::save_writing(&dir, &w) {
                    eprintln!("[mezkaa] roadmap tickets: {e}");
                }
            }
        }
    }
}

/// `w` stopped with `reason`; a row left running shows as waiting.
fn stopped_as(w: &mut Writing, reason: String, by_user: bool) {
    w.status = Status::Stopped { reason, by_user };
    for r in &mut w.rows {
        if r.state == RowState::Running {
            r.state = RowState::Waiting;
        }
    }
}

/// Stores the stop in `writing.json`, read fresh. A file that does not read is left as it is.
fn write_stop(d: &dyn RoadmapDeps, group_id: i64, reason: &str, by_user: bool) {
    let saved = d.store_dir(group_id).and_then(|dir| {
        let mut w = store::load_writing(&dir)?;
        stopped_as(&mut w, reason.to_string(), by_user);
        store::save_writing(&dir, &w)
    });
    if let Err(e) = saved {
        eprintln!("[mezkaa] roadmap tickets: the stop could not be stored: {e}");
    }
}

/// Starts the job's thread, which owns the claim from here on and holds `keep` until it ends,
/// past the claim's release (a panic included). When no thread can be made, the stop is
/// stored and the claim let go.
fn launch(d: Arc<dyn RoadmapDeps>, reg: Registry, group_id: i64, keep: Keep, progress: Progress) -> Result<JoinHandle<()>, String> {
    let (d2, reg2) = (d.clone(), reg.clone());
    std::thread::Builder::new()
        .name(format!("roadmap-tickets-{group_id}"))
        .spawn(move || {
            let _keep = keep;
            job(&*d2, &reg2, group_id, &*progress)
        })
        .map_err(|e| {
            let why = format!("Mezkaa could not start the ticket writing: {e}");
            write_stop(&*d, group_id, &why, false);
            reg.release(group_id);
            d.changed(group_id);
            why
        })
}

/// Lets the claim go and says the roadmap changed, on every way out of the job, a panic
/// included.
struct Release<'a> {
    d: &'a dyn RoadmapDeps,
    reg: &'a Registry,
    group_id: i64,
}

impl Drop for Release<'_> {
    fn drop(&mut self) {
        self.reg.release(self.group_id);
        self.d.changed(self.group_id);
    }
}

/// The job's body. Every ending is stored as the writing's status: all features ended is
/// `Done`, told with the count of features that got drafts; the user's Stop is "Stopped by
/// you", told to no one; a usage limit or an error of Mezkaa's own is stored with its reason
/// and told as "Ticket writing: <reason>". A quit (`Registry::stop_for_quit`) wins over every
/// ending but `Done`: "Mezkaa was closed", told to no one. The claim is released on every way
/// out.
pub(crate) fn job(d: &dyn RoadmapDeps, reg: &Registry, group_id: i64, progress: &dyn Fn(u32, u32)) {
    let _release = Release { d, reg, group_id };
    let end = catch_unwind(AssertUnwindSafe(|| run_job(d, reg, group_id, progress)))
        .unwrap_or_else(|_| Err(RunFail::Failed(BROKE_WRITING.into())));
    let (reason, by_user) = match end {
        Ok(()) => return,
        Err(_) if reg.closing(group_id) => {
            write_stop(d, group_id, CLOSED, false);
            return;
        }
        Err(RunFail::Stopped) => (STOPPED_BY_YOU.to_string(), true),
        Err(RunFail::Limit { text }) => (text, false),
        Err(RunFail::Failed(why)) => (why, false),
    };
    write_stop(d, group_id, &reason, by_user);
    if !by_user {
        d.tell(group_id, Told::Stopped { reason: format!("{TOLD_PREFIX}{reason}") });
    }
}

/// What one feature's runs need, gathered on the job's thread when its turn comes.
struct Prep {
    index: usize,
    project: String,
    understanding: Understanding,
    feature: Feature,
    findings: Vec<Finding>,
    related: Vec<(Ticket, String)>,
    components: Vec<(Comp, bool)>,
    other_components: Vec<(Comp, bool)>,
    comps: Vec<Comp>,
    board: Vec<Ticket>,
    other_titles: Vec<String>,
    note: String,
    partial: Option<Partial>,
    orchestrator: String,
    munazir: String,
}

/// How a feature's runs ended.
enum Outcome {
    /// Settled: the drafts that passed and what the checks left out.
    Settled { drafts: Vec<TicketDraft>, left_out: Vec<LeftOut>, unchallenged: bool },
    /// The draft or the ruling failed twice (or broke): the feature gets this reason.
    Failed(String),
    /// The user's Stop or a usage limit: the job ends.
    Ended(RunFail),
    /// The job was ending: nothing more was started.
    Halted,
}

/// What a worker tells the job's thread; one worker's messages arrive in the order sent, its
/// `Done` last.
enum Msg {
    Line(usize, Step, String),
    Row(usize, Step, RowState),
    /// A finished draft run: its prompt and its drafts.
    Draft(usize, String, Value),
    /// A finished challenge (`Ok`), or why there is none.
    Challenge(usize, Result<Value, String>),
    Done(usize, Outcome),
}

/// The job's state, owned by its thread: the only writer of `writing.json` and `roadmap.json`
/// while it runs, and the only caller of `writing_progress`.
struct Owner<'a> {
    d: &'a dyn RoadmapDeps,
    reg: &'a Registry,
    group_id: i64,
    dir: PathBuf,
    w: Writing,
    /// Each feature's rows, by step.
    rows: HashMap<(usize, Step), usize>,
    /// The features whose turn ended (settled, failed, refused or gone).
    ended: Vec<bool>,
    /// Told (turns ended, features) when the count changes.
    progress: &'a dyn Fn(u32, u32),
    started: HashMap<usize, u64>,
    lines: BTreeMap<usize, String>,
    last_report: Option<u64>,
    lines_waiting: bool,
    /// Why the job ends early: the first of a limit, a stop or an error of Mezkaa's own.
    ending: Option<RunFail>,
    /// The first save of the store that failed; it ends the job in any case.
    save_error: Option<String>,
    /// Set with `ending`, and by a worker that met a usage limit: no worker starts a run.
    halt: &'a AtomicBool,
    orchestrator: String,
    munazir: String,
}

impl Owner<'_> {
    fn end(&mut self, why: RunFail) {
        if self.ending.is_none() {
            self.ending = Some(why);
        }
        self.halt.store(true, Ordering::SeqCst);
    }

    fn save_failed(&mut self, e: String) {
        if self.save_error.is_none() {
            self.save_error = Some(e.clone());
        }
        self.end(RunFail::Failed(e));
    }

    fn save(&mut self) {
        if let Err(e) = store::save_writing(&self.dir, &self.w) {
            self.save_failed(e);
        }
    }

    fn report(&mut self) {
        let done = self.ended.iter().filter(|e| **e).count();
        (self.progress)(done as u32, self.ended.len() as u32);
        let lines: Vec<(usize, String)> = self.lines.iter().map(|(r, l)| (*r, l.clone())).collect();
        self.reg.set_lines(self.group_id, lines.clone());
        self.d.writing_progress(self.group_id, &self.w.rows, &lines);
        self.last_report = Some(self.d.now_ms());
        self.lines_waiting = false;
    }

    /// Lines are reported at most once every `PROGRESS_EVERY_MS`; a row's change always is.
    fn report_lines(&mut self) {
        let now = self.d.now_ms();
        if self.lines_waiting && self.last_report.is_none_or(|t| now.saturating_sub(t) >= PROGRESS_EVERY_MS) {
            self.report();
        }
    }

    /// The row of `feature`'s `step`; a ruling's is added after every other row when it first runs.
    fn row(&mut self, feature: usize, step: Step) -> usize {
        if let Some(&r) = self.rows.get(&(feature, step)) {
            return r;
        }
        let engine = if step == Step::Challenge { self.munazir.clone() } else { self.orchestrator.clone() };
        self.add_row(feature, step, engine)
    }

    fn add_row(&mut self, feature: usize, step: Step, engine: String) -> usize {
        self.w.rows.push(Row {
            stage: Stage::Tickets,
            component: self.w.features[feature].clone(),
            label: step.label().to_string(),
            engine,
            state: RowState::Waiting,
        });
        let r = self.w.rows.len() - 1;
        self.rows.insert((feature, step), r);
        r
    }

    fn line(&mut self, feature: usize, step: Step, line: &str) {
        let row = self.row(feature, step);
        let l = clean(&line.replace('\n', " "), LINE_MAX);
        if !l.is_empty() {
            self.lines.insert(row, l);
            self.lines_waiting = true;
            self.report_lines();
        }
    }

    /// A row's change of state: saved and reported.
    fn set_row(&mut self, feature: usize, step: Step, state: RowState) {
        let row = self.row(feature, step);
        if state == RowState::Running {
            self.started.insert(row, self.d.now_ms());
        } else {
            self.lines.remove(&row);
        }
        let state = match state {
            RowState::Done { .. } => {
                let secs = self.started.remove(&row).map_or(0, |t| self.d.now_ms().saturating_sub(t) / 1000);
                RowState::Done { secs }
            }
            s => s,
        };
        self.w.rows[row].state = state;
        self.save();
        self.report();
    }

    /// Every row of `feature` still running becomes `state`.
    fn settle_rows(&mut self, feature: usize, state: &RowState) {
        let mine: Vec<usize> =
            self.rows.iter().filter(|((f, _), _)| *f == feature).map(|(_, r)| *r).filter(|r| self.w.rows[*r].state == RowState::Running).collect();
        for r in mine {
            self.lines.remove(&r);
            self.w.rows[r].state = state.clone();
        }
    }

    fn feature_id(&self, feature: usize) -> String {
        self.w.features[feature].clone()
    }

    fn store_draft(&mut self, feature: usize, prompt: String, drafts: Value) {
        let id = self.feature_id(feature);
        self.w.partial.insert(id, Partial { prompt, draft: Some(drafts), challenge: None, challenge_failed: None });
        self.save();
    }

    fn store_challenge(&mut self, feature: usize, got: Result<Value, String>) {
        let id = self.feature_id(feature);
        let p = self.w.partial.entry(id).or_default();
        match got {
            Ok(v) => p.challenge = Some(v),
            Err(why) => p.challenge_failed = Some(why),
        }
        self.save();
    }

    /// The feature's result into `roadmap.json`, read fresh. A refusal (the feature reached
    /// the Board, or is gone) ends that feature only; `true` when the drafts were stored.
    fn put(&mut self, feature: usize, drafts: Vec<TicketDraft>, left_out: Vec<LeftOut>, unchallenged: bool, failed: &str) -> bool {
        let id = self.feature_id(feature);
        let note = self.w.notes.get(&id).cloned().unwrap_or_default();
        let mut r = match store::load_roadmap(&self.dir) {
            Ok(r) => r,
            Err(e) => {
                self.save_failed(e);
                return false;
            }
        };
        if let Err(e) = put_tickets(&mut r, &id, drafts, left_out, unchallenged, &note, failed) {
            eprintln!("[mezkaa] roadmap tickets: {id}: {e}");
            return false;
        }
        if let Err(e) = store::save_roadmap(&self.dir, &r) {
            self.save_failed(e);
            return false;
        }
        // The feature's drafts (or its failure) show at once, not at the job's end. No lock is
        // held here.
        self.d.changed(self.group_id);
        true
    }

    fn done(&mut self, feature: usize, outcome: Outcome) {
        match outcome {
            Outcome::Settled { drafts, left_out, unchallenged } => {
                let failed = if drafts.is_empty() { ALL_FAILED } else { "" };
                let stored = self.put(feature, drafts, left_out, unchallenged, failed);
                if self.save_error.is_some() {
                    self.report();
                    return;
                }
                let id = self.feature_id(feature);
                if stored && failed.is_empty() && !self.w.written.contains(&id) {
                    self.w.written.push(id.clone());
                    // In the job's order, whichever worker finished first.
                    let order = self.w.features.clone();
                    self.w.written.sort_by_key(|x| order.iter().position(|f| f == x));
                }
                self.w.partial.remove(&id);
                self.ended[feature] = true;
            }
            Outcome::Failed(why) => {
                self.settle_rows(feature, &RowState::Failed { reason: why.clone() });
                self.put(feature, Vec::new(), Vec::new(), false, &why);
                if self.save_error.is_some() {
                    self.report();
                    return;
                }
                // The partial stays: a later writing with the same prompt reuses its runs.
                self.ended[feature] = true;
            }
            Outcome::Ended(e) => {
                self.settle_rows(feature, &RowState::Waiting);
                self.end(e);
            }
            Outcome::Halted => self.settle_rows(feature, &RowState::Waiting),
        }
        self.save();
        self.report();
    }

    /// What `feature`'s runs need, read fresh; `None` when the feature left the roadmap (its
    /// turn ends here). `Err` when the store or the Board cannot be read.
    fn prepare(&mut self, feature: usize, comps: &[Comp], orchestrator: &str, munazir: &str) -> Result<Option<Prep>, String> {
        let (d, gid) = (self.d, self.group_id);
        let id = self.feature_id(feature);
        let r = store::load_roadmap(&self.dir)?;
        let Some(f) = r.features.iter().find(|f| f.id == id).cloned() else {
            for step in [Step::Draft, Step::Challenge] {
                let row = self.row(feature, step);
                self.w.rows[row].state = RowState::Failed { reason: FEATURE_LEFT.into() };
            }
            self.ended[feature] = true;
            self.save();
            self.report();
            return Ok(None);
        };
        let studies = store::load_studies(&self.dir)?;
        let all = all_findings(&studies);
        let mut findings: Vec<Finding> = Vec::new();
        for e in &f.evidence {
            if let Evidence::Finding { id: fid, .. } = e {
                if let Some(x) = all.iter().find(|x| x.id == *fid) {
                    if !findings.iter().any(|y| y.id == x.id) {
                        findings.push(x.clone());
                    }
                }
            }
        }
        let board = d.tickets(gid)?;
        let related = f
            .related_tickets
            .iter()
            .filter_map(|t| board.iter().find(|b| b.id == *t))
            .map(|t| (t.clone(), d.ticket_body(gid, &t.id).unwrap_or_default()))
            .collect();
        // The feature's components in the feature's order (the run starts in the first), every
        // project component when it names none; the project's others are shown to the run too.
        let mut mine: Vec<Comp> = comps.iter().filter(|c| f.components.contains(&c.name)).cloned().collect();
        mine.sort_by_key(|c| f.components.iter().position(|n| *n == c.name));
        if mine.is_empty() {
            mine = comps.to_vec();
        }
        let with_brief = |c: &Comp| (c.clone(), d.brief(&c.root).is_some());
        let components = mine.iter().map(with_brief).collect();
        let other_components = comps.iter().filter(|c| !mine.contains(c)).map(with_brief).collect();
        let other_titles =
            r.features.iter().filter(|o| o.id != id).flat_map(|o| o.tickets.iter().map(|t| t.title.clone())).collect();
        Ok(Some(Prep {
            index: feature,
            project: d.project_name(gid),
            understanding: r.understanding.clone().unwrap_or_default(),
            feature: f,
            findings,
            related,
            components,
            other_components,
            comps: mine,
            board,
            other_titles,
            note: self.w.notes.get(&id).cloned().unwrap_or_default(),
            partial: self.w.partial.get(&id).cloned(),
            orchestrator: orchestrator.to_string(),
            munazir: munazir.to_string(),
        }))
    }
}

/// The job: the features in order on a pool of `at_once` workers, then the ending. The
/// thread owns the store; a worker holds no lock while its run goes, and the job returns only
/// after every worker it started has ended. A save that failed ends the job with its words;
/// otherwise every feature's turn ended is `Done`, even when the user stopped in its last
/// moment; with features left, the user's Stop wins over every other ending.
fn run_job(d: &dyn RoadmapDeps, reg: &Registry, group_id: i64, progress: &dyn Fn(u32, u32)) -> Result<(), RunFail> {
    let dir = d.store_dir(group_id).map_err(RunFail::Failed)?;
    let w = store::load_writing(&dir).map_err(RunFail::Failed)?;
    // `write` stored it running; anything else is not this job's writing.
    if w.status != Status::Running {
        return Err(RunFail::Failed(WRITING_GONE.into()));
    }
    let comps = d.components(group_id).map_err(RunFail::Failed)?;
    if comps.is_empty() {
        return Err(RunFail::Failed(NO_COMPONENT.into()));
    }
    let RoadmapEngines { orchestrator, munazir, .. } = d.engines(group_id).map_err(RunFail::Failed)?;
    let halt = AtomicBool::new(false);
    let n = w.features.len();
    let mut o = Owner {
        d,
        reg,
        group_id,
        dir,
        w,
        rows: HashMap::new(),
        ended: vec![false; n],
        progress,
        started: HashMap::new(),
        lines: BTreeMap::new(),
        last_report: None,
        lines_waiting: false,
        ending: None,
        save_error: None,
        halt: &halt,
        orchestrator: orchestrator.clone(),
        munazir: munazir.clone(),
    };
    o.w.rows.clear();
    o.w.written.clear();
    for i in 0..n {
        o.row(i, Step::Draft);
        o.row(i, Step::Challenge);
    }
    o.save();
    o.report();

    let at_once = d.at_once().max(1);
    let (tx, rx) = mpsc::channel::<Msg>();
    let mut next = 0usize;
    std::thread::scope(|sc| {
        let mut in_flight = 0usize;
        loop {
            while in_flight < at_once && next < n && o.ending.is_none() && !halt.load(Ordering::SeqCst) && !reg.stopped(group_id) {
                let i = next;
                next += 1;
                match o.prepare(i, &comps, &orchestrator, &munazir) {
                    Ok(Some(prep)) => {
                        let tx = tx.clone();
                        let halt = &halt;
                        sc.spawn(move || work(d, reg, group_id, halt, prep, &tx));
                        in_flight += 1;
                    }
                    Ok(None) => {}
                    Err(e) => o.end(RunFail::Failed(e)),
                }
            }
            if in_flight == 0 {
                break;
            }
            match rx.recv_timeout(TICK) {
                Ok(Msg::Line(f, step, l)) => o.line(f, step, &l),
                Ok(Msg::Row(f, step, state)) => o.set_row(f, step, state),
                Ok(Msg::Draft(f, prompt, v)) => o.store_draft(f, prompt, v),
                Ok(Msg::Challenge(f, got)) => o.store_challenge(f, got),
                Ok(Msg::Done(f, outcome)) => {
                    in_flight -= 1;
                    o.done(f, outcome);
                }
                Err(RecvTimeoutError::Timeout) => o.report_lines(),
                // Not while this thread holds `tx`; the scope still waits for every worker.
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    });

    if let Some(e) = o.save_error.take() {
        return Err(RunFail::Failed(e));
    }
    if o.ended.iter().all(|e| *e) {
        o.w.status = Status::Done;
        o.lines.clear();
        store::save_writing(&o.dir, &o.w).map_err(RunFail::Failed)?;
        o.report();
        d.tell(group_id, Told::Tickets { features: o.w.written.len() });
        return Ok(());
    }
    if reg.stopped(group_id) {
        return Err(RunFail::Stopped);
    }
    Err(o.ending.take().unwrap_or_else(|| RunFail::Failed("the writing ended with features missing".into())))
}

/// A stored result read back; `None` (run again) when there is none or it no longer reads.
fn stored_as<T: serde::de::DeserializeOwned>(v: &Option<Value>) -> Option<T> {
    v.clone().and_then(|v| serde_json::from_value(v).ok())
}

/// One feature's runs on a worker thread. A panic inside is caught here and becomes the
/// feature's failure, so the job always hears of every feature it started.
fn work(d: &dyn RoadmapDeps, reg: &Registry, group_id: i64, halt: &AtomicBool, prep: Prep, tx: &Sender<Msg>) {
    let i = prep.index;
    let current = std::cell::Cell::new(Step::Draft);
    let out = catch_unwind(AssertUnwindSafe(|| {
        let w = Worker { d, reg, group_id, halt, i, tx, current: &current };
        w.feature(&prep)
    }))
    .unwrap_or_else(|_| Outcome::Failed(format!("{}: {BROKE}", current.get().label())));
    let _ = tx.send(Msg::Done(i, out));
}

struct Worker<'a> {
    d: &'a dyn RoadmapDeps,
    reg: &'a Registry,
    group_id: i64,
    halt: &'a AtomicBool,
    i: usize,
    tx: &'a Sender<Msg>,
    /// The step running now, for the words of a panic.
    current: &'a std::cell::Cell<Step>,
}

impl Worker<'_> {
    fn row(&self, step: Step, state: RowState) {
        let _ = self.tx.send(Msg::Row(self.i, step, state));
    }

    /// One run of `step`; its row is set running, then done or what ended it. A failure is
    /// `Err(Outcome::Failed)`; a stop, a limit or a halt the outcome that ends the feature.
    fn run<T>(&self, step: Step, engine: &str, cwd: &Path, prompt: &str, read: &dyn Fn(&Value) -> Result<T, String>) -> Result<T, Outcome> {
        if self.halt.load(Ordering::SeqCst) {
            return Err(Outcome::Halted);
        }
        self.current.set(step);
        self.row(step, RowState::Running);
        let (tx, i) = (self.tx, self.i);
        let mut on_line = |l: &str| {
            let _ = tx.send(Msg::Line(i, step, l.to_string()));
        };
        match run_block(self.d, self.reg, self.group_id, step.label(), engine, cwd, prompt, OTHER_RUN_MINS, &mut on_line, read) {
            Ok(t) => Ok(t),
            Err(RunFail::Stopped) => {
                self.row(step, RowState::Waiting);
                Err(Outcome::Ended(RunFail::Stopped))
            }
            Err(RunFail::Limit { text }) => {
                // Before anything is sent: no other worker starts a run after this one.
                self.halt.store(true, Ordering::SeqCst);
                self.row(step, RowState::Failed { reason: text.clone() });
                Err(Outcome::Ended(RunFail::Limit { text }))
            }
            Err(RunFail::Failed(why)) => {
                self.row(step, RowState::Failed { reason: why.clone() });
                Err(Outcome::Failed(why))
            }
        }
    }

    fn feature(&self, p: &Prep) -> Outcome {
        let d = self.d;
        let exists = |x: &Path| d.exists(x);
        let k = TicketKnown { components: &p.comps, tickets: &p.board, other_titles: &p.other_titles, exists: &exists };
        let input = TicketsIn {
            project: &p.project,
            understanding: &p.understanding,
            feature: &p.feature,
            findings: &p.findings,
            related: &p.related,
            components: &p.components,
            other_components: &p.other_components,
            board: &p.board,
            other_titles: &p.other_titles,
            note: &p.note,
        };
        // The run starts in the feature's first component (`f.components[0]`); the others are
        // read by path.
        let cwd = p.comps[0].root.clone();
        let prompt = tickets(&input);
        let stored = p.partial.as_ref().filter(|s| s.prompt == prompt);
        let reused: Option<Vec<TicketDraft>> = stored.and_then(|s| stored_as(&s.draft));
        let (drafts, stored) = match reused {
            Some(t) => {
                self.row(Step::Draft, RowState::Reused);
                (t, stored)
            }
            None => match self.run(Step::Draft, &p.orchestrator, &cwd, &prompt, &|v| read_tickets(v, &k)) {
                Ok(t) => {
                    let _ = self.tx.send(Msg::Draft(self.i, prompt.clone(), serde_json::to_value(&t).unwrap_or(Value::Null)));
                    self.row(Step::Draft, RowState::Done { secs: 0 });
                    (t, None)
                }
                Err(o) => return o,
            },
        };

        let stored_challenge: Option<TicketChallenge> = stored.and_then(|s| stored_as(&s.challenge));
        let challenge = match (stored_challenge, stored.and_then(|s| s.challenge_failed.clone())) {
            (Some(c), _) => {
                self.row(Step::Challenge, RowState::Reused);
                Some(c)
            }
            // A challenge that failed for these drafts is not tried again.
            (None, Some(why)) => {
                self.row(Step::Challenge, RowState::Failed { reason: why });
                None
            }
            (None, None) if d.can_study(&p.munazir).is_err() => {
                let _ = self.tx.send(Msg::Challenge(self.i, Err(CANNOT_CHALLENGE.into())));
                self.row(Step::Challenge, RowState::Failed { reason: CANNOT_CHALLENGE.into() });
                None
            }
            (None, None) => {
                let cp = ticket_challenge(&input, &drafts);
                match self.run(Step::Challenge, &p.munazir, &cwd, &cp, &read_ticket_challenge) {
                    Ok(c) => {
                        let _ = self.tx.send(Msg::Challenge(self.i, Ok(serde_json::to_value(&c).unwrap_or(Value::Null))));
                        self.row(Step::Challenge, RowState::Done { secs: 0 });
                        Some(c)
                    }
                    // The row already shows the failure; the drafts stand, not challenged.
                    Err(Outcome::Failed(why)) => {
                        let _ = self.tx.send(Msg::Challenge(self.i, Err(why)));
                        None
                    }
                    Err(o) => return o,
                }
            }
        };

        let failures = check_tickets(&drafts, &k, true);
        let settling = if needs_ruling(&failures, challenge.as_ref()) {
            let rp = ticket_ruling(&input, &drafts, &failures, challenge.as_ref());
            match self.run(Step::Ruling, &p.orchestrator, &cwd, &rp, &|v| read_tickets(v, &k)) {
                Ok(t) => {
                    self.row(Step::Ruling, RowState::Done { secs: 0 });
                    t
                }
                Err(o) => return o,
            }
        } else {
            drafts
        };
        // `settle_tickets` checks once more and leaves out, with its check, what still fails.
        let (drafts, left_out) = settle_tickets(settling, &k);
        Outcome::Settled { drafts, left_out, unchallenged: challenge.is_none() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::KillHandle;
    use crate::outcome::{local_hhmm, EngineRun, RateLimitInfo, RunExit, RunLimits, StreamSignals};
    use crate::roadmap_run;
    use std::time::Duration;
    use crate::roadmap::{ComponentStudy, Finding, Lens, LensResult, Level, Size, Understanding};
    use crate::roadmap_features::{Decision, Evidence, Feature, Horizon, Kind, LeftOut, Placed, Priority, Roadmap};
    use crate::roadmap_run::STOP_FIRST;
    use crate::roadmap_store::{Generation, Row, RowState, Stage, Status};
    use crate::roadmap_tickets::TicketDraft;
    use serde_json::{json, Value};
    use std::collections::{BTreeMap, VecDeque};
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
    use std::sync::{Condvar, Mutex, MutexGuard};
    use std::time::Instant;

    const DRAFT_RUN: &str = "# This run: the tickets of one feature";
    const CHALLENGE_RUN: &str = "# This run: the challenge of a feature's tickets";
    const RULING_RUN: &str = "# This run: the ruling on your tickets";
    const BUSY: &str = "Tickets are being written for Tidepool. Wait for them or stop them.";
    /// The longest a fake run or a test waits for anything.
    const WAIT: Duration = Duration::from_secs(5);
    const RESETS: u64 = 1_792_691_400;

    static N: AtomicU32 = AtomicU32::new(0);

    #[derive(Clone)]
    enum Say {
        /// Exit 0 with this answer.
        Answer(String),
        Run(EngineRun),
        /// Until its kill handle is used, then `Cancelled`.
        Block,
        Panic,
        /// Until two runs were in flight at once, then the usual answer.
        WaitPeak,
        /// Until two runs were in flight at once, then this run.
        AfterPeak(EngineRun),
        /// The user's Stop pressed inside the run, then the usual answer.
        StopThen,
        /// Until the test opens the gate, then the usual answer.
        Gate,
    }

    #[derive(Default)]
    struct St {
        runs: Vec<(String, PathBuf, String)>,
        in_flight: usize,
        peak: usize,
        killed: Vec<KillHandle>,
        cancelled: usize,
        reports: Vec<Vec<Row>>,
        gate: bool,
        told: Vec<Told>,
        changed: usize,
    }

    struct Shared {
        st: Mutex<St>,
        cv: Condvar,
    }

    impl Shared {
        fn lock(&self) -> MutexGuard<'_, St> {
            self.st.lock().unwrap_or_else(|e| e.into_inner())
        }
        /// Waits until `f` holds or `WAIT` passed; whether it holds.
        fn wait(&self, f: impl Fn(&St) -> bool) -> bool {
            let end = Instant::now() + WAIT;
            let mut st = self.lock();
            while !f(&st) {
                let left = end.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return false;
                }
                st = self.cv.wait_timeout(st, left).unwrap_or_else(|e| e.into_inner()).0;
            }
            true
        }
    }

    struct Fake {
        dir: PathBuf,
        comps: Vec<Comp>,
        at_once: usize,
        clock: AtomicU64,
        script: Mutex<Vec<(Vec<String>, VecDeque<Say>)>>,
        sh: Arc<Shared>,
        /// The engines `can_study` refuses.
        cannot: Vec<&'static str>,
        no_base: bool,
        tickets: Vec<Ticket>,
        bodies: Vec<(String, String)>,
        /// The registry `shared()` made, for the runs that stop the job.
        reg: Mutex<Option<Registry>>,
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Fake {
        fn new(names: &[&str]) -> Fake {
            let dir = std::env::temp_dir().join(format!(
                "mezkaa-roadmap-write-test-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::SeqCst)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let comps = names
                .iter()
                .map(|n| {
                    let root = dir.join(n);
                    std::fs::create_dir_all(root.join("Sources")).unwrap();
                    std::fs::write(root.join("Sources/A.swift"), "let a = 1\n").unwrap();
                    Comp { name: n.to_string(), root }
                })
                .collect();
            Fake {
                dir,
                comps,
                at_once: 2,
                clock: AtomicU64::new(0),
                script: Mutex::new(Vec::new()),
                sh: Arc::new(Shared { st: Mutex::new(St::default()), cv: Condvar::new() }),
                cannot: Vec::new(),
                no_base: false,
                tickets: Vec::new(),
                bodies: Vec::new(),
                reg: Mutex::new(None),
            }
        }
        /// The fake shared with the job's thread, and a registry with nothing claimed whose
        /// kills are recorded here.
        fn shared(self) -> (Arc<Fake>, Registry) {
            let sh = self.sh.clone();
            let reg = Registry::with_kill(move |k| {
                sh.lock().killed.push(k.clone());
                sh.cv.notify_all();
            });
            *self.reg.lock().unwrap() = Some(reg.clone());
            (Arc::new(self), reg)
        }
        fn st(&self) -> MutexGuard<'_, St> {
            self.sh.lock()
        }
        fn told(&self) -> Vec<Told> {
            self.st().told.clone()
        }
        fn prompts(&self) -> Vec<String> {
            self.st().runs.iter().map(|r| r.2.clone()).collect()
        }
        /// How many runs' prompts held every one of `all_of`.
        fn count(&self, all_of: &[&str]) -> usize {
            self.prompts().iter().filter(|p| all_of.iter().all(|k| p.contains(k))).count()
        }
        /// The last prompt that held every one of `all_of`.
        fn prompt_of(&self, all_of: &[&str]) -> String {
            self.prompts()
                .into_iter()
                .rev()
                .find(|p| all_of.iter().all(|k| p.contains(k)))
                .unwrap_or_else(|| panic!("no run of {all_of:?}"))
        }
        fn store(&self) -> PathBuf {
            self.store_dir(1).unwrap()
        }
        fn roadmap(&self) -> Roadmap {
            store::load_roadmap(&self.store()).unwrap()
        }
        fn writing(&self) -> Writing {
            store::load_writing(&self.store()).unwrap()
        }
        fn feature(&self, id: &str) -> Feature {
            self.roadmap().features.into_iter().find(|f| f.id == id).unwrap_or_else(|| panic!("no feature {id}"))
        }
        /// The next runs whose prompt holds every one of `all_of` answer `answers`, in order.
        fn say(&self, all_of: &[&str], answers: Vec<Say>) {
            let keys = all_of.iter().map(|s| s.to_string()).collect();
            self.script.lock().unwrap().push((keys, answers.into()));
        }
        fn next(&self, prompt: &str) -> Option<Say> {
            let mut s = self.script.lock().unwrap();
            s.iter_mut()
                .find(|(keys, q)| !q.is_empty() && keys.iter().all(|k| prompt.contains(k.as_str())))
                .and_then(|(_, q)| q.pop_front())
        }
        fn until_killed(&self, h: &KillHandle) -> EngineRun {
            if self.sh.wait(|st| st.killed.iter().any(|k| Arc::ptr_eq(k, h))) {
                self.st().cancelled += 1;
                EngineRun { exit: RunExit::Cancelled, output: String::new(), signals: StreamSignals::default() }
            } else {
                EngineRun { exit: RunExit::Failed("the fake run was never killed".into()), output: String::new(), signals: StreamSignals::default() }
            }
        }
        fn wait_until(&self, what: &str, f: impl Fn(&St) -> bool) {
            assert!(self.sh.wait(f), "timed out waiting for {what}");
        }
        fn open_gate(&self) {
            self.st().gate = true;
            self.sh.cv.notify_all();
        }
        fn end_run(&self) {
            self.st().in_flight -= 1;
            self.sh.cv.notify_all();
        }
    }

    impl RoadmapDeps for Fake {
        fn base_dir(&self) -> PathBuf {
            if self.no_base {
                return PathBuf::new();
            }
            self.dir.join("store")
        }
        /// Apart from `base_dir`, as the app's project folder is apart from its data folder.
        fn store_dir(&self, group_id: i64) -> Result<PathBuf, String> {
            Ok(self.dir.join("project-store").join(group_id.to_string()))
        }
        fn project_name(&self, _: i64) -> String {
            "Tidepool".into()
        }
        fn components(&self, _: i64) -> Result<Vec<Comp>, String> {
            Ok(self.comps.clone())
        }
        fn tickets(&self, _: i64) -> Result<Vec<Ticket>, String> {
            Ok(self.tickets.clone())
        }
        fn brief(&self, _: &Path) -> Option<String> {
            Some("A brief.".into())
        }
        fn head(&self, _: &Path) -> Option<String> {
            Some("abc".into())
        }
        fn exists(&self, p: &Path) -> bool {
            p.exists()
        }
        fn slug_taken(&self, _: &Path, _: &str) -> bool {
            false
        }
        /// Bahes and Naqed the other way round from the Orchestrator and Munazir: ticket
        /// writing must not use them.
        fn engines(&self, _: i64) -> Result<RoadmapEngines, String> {
            Ok(RoadmapEngines { bahes: "codex".into(), naqed: "claude".into(), orchestrator: "claude".into(), munazir: "codex".into() })
        }
        fn at_once(&self) -> usize {
            self.at_once
        }
        fn stall(&self) -> Duration {
            Duration::from_secs(25 * 60)
        }
        fn run(
            &self,
            engine: &str,
            cwd: &Path,
            prompt: &str,
            _limits: RunLimits,
            _on_line: &mut dyn FnMut(&str),
            on_spawn: &mut dyn FnMut(KillHandle),
        ) -> EngineRun {
            let say = self.next(prompt);
            {
                let mut st = self.st();
                st.runs.push((engine.into(), cwd.to_path_buf(), prompt.into()));
                st.in_flight += 1;
                st.peak = st.peak.max(st.in_flight);
            }
            self.sh.cv.notify_all();
            let h: KillHandle = Arc::new(Mutex::new(None));
            on_spawn(h.clone());
            let run = match say {
                None => usual(prompt),
                Some(Say::Answer(a)) => ok(&a),
                Some(Say::Run(r)) => r,
                Some(Say::Block) => self.until_killed(&h),
                Some(Say::Panic) => {
                    self.end_run();
                    panic!("a fake run broke");
                }
                Some(Say::WaitPeak) => {
                    self.sh.wait(|st| st.peak >= 2);
                    usual(prompt)
                }
                Some(Say::AfterPeak(r)) => {
                    self.sh.wait(|st| st.peak >= 2);
                    r
                }
                Some(Say::StopThen) => {
                    let reg = self.reg.lock().unwrap().clone();
                    assert!(reg.expect("shared() first").stop(1));
                    usual(prompt)
                }
                Some(Say::Gate) => {
                    self.sh.wait(|st| st.gate);
                    usual(prompt)
                }
            };
            self.end_run();
            run
        }
        fn research(
            &self,
            _: &str,
            _: &Path,
            _: &str,
            _: RunLimits,
            _: &mut dyn FnMut(&str),
            _: &mut dyn FnMut(KillHandle),
        ) -> EngineRun {
            panic!("a ticket writing makes no research run");
        }
        fn can_study(&self, engine: &str) -> Result<(), String> {
            if self.cannot.contains(&engine) {
                return Err(format!("{engine} cannot make a roadmap run"));
            }
            Ok(())
        }
        fn tell(&self, _: i64, what: Told) {
            self.st().told.push(what);
        }
        fn changed(&self, _: i64) {
            self.st().changed += 1;
            self.sh.cv.notify_all();
        }
        fn progress(&self, _: i64, _: &[Row], _: &[(usize, String)]) {
            panic!("a writing reports through writing_progress");
        }
        fn ticket_body(&self, _: i64, id: &str) -> Option<String> {
            self.bodies.iter().find(|(i, _)| i == id).map(|(_, b)| b.clone())
        }
        fn writing_progress(&self, _: i64, rows: &[Row], _: &[(usize, String)]) {
            self.st().reports.push(rows.to_vec());
            self.sh.cv.notify_all();
        }
        fn now_ms(&self) -> u64 {
            self.clock.load(Ordering::SeqCst)
        }
        fn reserve(&self, _: i64, _: u32) -> Result<Vec<String>, String> {
            panic!("ticket writing takes no number: only approval and a generation do");
        }
    }

    fn ok(output: &str) -> EngineRun {
        EngineRun { exit: RunExit::Ok, output: output.into(), signals: StreamSignals::default() }
    }
    fn block(v: &Value) -> String {
        format!("Here it is.\n\n```mezkaa-roadmap\n{v}\n```\n")
    }
    /// A ticket of component `app`.
    fn ticket(key: &str, title: &str, estimate: &str, depends_on: &[&str]) -> Value {
        json!({
            "key": key, "title": title, "type": "feature", "component": "app", "estimate": estimate,
            "depends_on": depends_on, "user_story": "As a user I want it", "context": "The code has a place for it.",
            "requirements": ["Add it"], "acceptance": ["Given a disk, When it scans, Then it shows the list"],
            "references": ["Sources/A.swift", "../outside.txt"]
        })
    }
    fn tickets_answer(t: &[Value]) -> String {
        block(&json!({ "tickets": t }))
    }
    fn challenge_answer(opinions: &[(&str, &str)]) -> String {
        let o: Vec<Value> = opinions.iter().map(|(k, v)| json!({"key": k, "verdict": v, "reason": "r"})).collect();
        block(&json!({ "tickets": o, "missing": [] }))
    }
    /// The title of the feature a ticket prompt is about.
    fn feature_title(prompt: &str) -> String {
        let at = prompt.find("## The feature").expect("a ticket prompt");
        let line = prompt[at..].lines().find(|l| l.starts_with("Title: ")).expect("a title line");
        line.trim_start_matches("Title: ").to_string()
    }
    /// The answer a run gives when nothing is scripted for it: one good ticket, or no objection.
    fn usual(prompt: &str) -> EngineRun {
        ok(&if prompt.contains(CHALLENGE_RUN) {
            challenge_answer(&[("t1", "keep")])
        } else {
            tickets_answer(&[ticket("t1", &format!("{}: first step", feature_title(prompt)), "S", &[])])
        })
    }
    fn claude_limit() -> EngineRun {
        let mut s = StreamSignals::default();
        s.is_error = true;
        s.api_error_status = Some(429);
        s.final_text = Some("You've hit your limit".into());
        s.rate_limit = Some(RateLimitInfo {
            status: "rejected".into(),
            resets_at: Some(RESETS),
            window: None,
            utilization: 1.0,
            usage_resets_at: Some(RESETS),
        });
        EngineRun { exit: RunExit::Failed("API Error: 429 rate_limit_error".into()), output: String::new(), signals: s }
    }
    fn limit_text() -> String {
        format!("claude: You've hit your limit (resets at {})", local_hhmm(RESETS))
    }
    fn feature(id: &str, title: &str, decision: Decision) -> Feature {
        Feature {
            id: id.into(),
            title: title.into(),
            kind: Kind::Feature,
            what: format!("What {title} is."),
            why: "Users need it.".into(),
            evidence: vec![Evidence::Finding { id: "docs-1".into(), lens: Lens::Docs, title: "Docs are thin".into() }],
            builds_on: Vec::new(),
            priority: Priority::Should,
            size: Size::M,
            impact: Level::Medium,
            horizon: Horizon::Now,
            components: vec!["app".into()],
            depends_on: Vec::new(),
            related_tickets: Vec::new(),
            decision,
            yours: Vec::new(),
            by_user: false,
            fresh: false,
            objections: Vec::new(),
            exists_warning: false,
            tickets: Vec::new(),
            tickets_left_out: Vec::new(),
            tickets_note: String::new(),
            tickets_failed: String::new(),
            tickets_unchallenged: false,
            placed: Vec::new(),
        }
    }
    fn old_draft() -> TicketDraft {
        serde_json::from_value(json!({
            "key": "old", "title": "Old step", "type": "chore", "component": "app", "estimate": "S",
            "depends_on": [], "user_story": "s", "context": "c", "requirements": ["r"], "acceptance": ["a"],
            "references": []
        }))
        .unwrap()
    }
    /// The roadmap of project 1, with a study whose Documentation lens found `docs-1`.
    fn seed(f: &Fake, features: Vec<Feature>) {
        let r = Roadmap { understanding: Some(Understanding::default()), features, next_n: 9, ..Roadmap::default() };
        store::save_roadmap(&f.store(), &r).unwrap();
        let finding = Finding {
            id: "docs-1".into(),
            lens: Lens::Docs,
            component: "app".into(),
            title: "Docs are thin".into(),
            what: "FINDING-WHAT in full".into(),
            why: "FINDING-WHY".into(),
            paths: vec!["Sources/A.swift".into()],
            effort: Size::S,
            weight: Level::High,
        };
        let study = ComponentStudy {
            component: "app".into(),
            root: f.comps.first().map(|c| c.root.to_string_lossy().into_owned()).unwrap_or_default(),
            commit: Some("abc".into()),
            survey: None,
            survey_dropped: 0,
            lenses: [(Lens::Docs, LensResult::Done { findings: vec![finding], dropped: 0 })].into_iter().collect::<BTreeMap<_, _>>(),
        };
        store::save_studies(&f.store(), &[study]).unwrap();
    }
    fn write_thread_with(d: Arc<dyn RoadmapDeps>, reg: Registry, group_id: i64, ask: Ask, progress: Progress) -> Result<JoinHandle<()>, String> {
        write_kept(d, reg, group_id, ask, Box::new(()), progress)
    }
    /// Runs a writing to its end.
    fn go(d: &Arc<Fake>, reg: &Registry, ask: Ask) {
        write_thread(d.clone(), reg.clone(), 1, ask).unwrap().join().unwrap();
    }
    fn kept() -> Ask {
        Ask::Kept
    }
    fn rows_of<'w>(w: &'w Writing, feature: &str) -> Vec<&'w Row> {
        w.rows.iter().filter(|r| r.component == feature).collect()
    }
    fn row<'w>(w: &'w Writing, feature: &str, label: &str) -> &'w Row {
        w.rows.iter().find(|r| r.component == feature && r.label == label).unwrap_or_else(|| panic!("no row {feature} {label}"))
    }
    fn labels(w: &Writing, feature: &str) -> Vec<String> {
        rows_of(w, feature).iter().map(|r| r.label.clone()).collect()
    }
    fn titles(f: &Feature) -> Vec<String> {
        f.tickets.iter().map(|t| t.title.clone()).collect()
    }
    fn by_you() -> Status {
        Status::Stopped { reason: "Stopped by you".into(), by_user: true }
    }
    fn closed() -> Status {
        Status::Stopped { reason: "Mezkaa was closed".into(), by_user: false }
    }

    #[test]
    fn write_refuses_while_a_generation_runs_and_the_generation_refuses_while_writing() {
        let f = Fake::new(&["app"]);
        let (d, reg) = f.shared();
        seed(&d, vec![feature("f-1", "Alpha feature", Decision::Kept)]);
        // The project's own generation is stored running.
        store::save_generation(&d.store(), &Generation { status: Status::Running, ..Generation::default() }).unwrap();
        assert_eq!(write(d.clone(), reg.clone(), 1, kept(), Box::new(()), Arc::new(|_, _| {})).unwrap_err(), "Wait for the generation, or stop it.");
        let done = Generation { status: Status::Done, direction: "kept as it is".into(), ..Generation::default() };
        store::save_generation(&d.store(), &done).unwrap();
        // Another project's generation holds the one claim.
        reg.claim(2, "Other").unwrap();
        assert_eq!(write(d.clone(), reg.clone(), 1, kept(), Box::new(()), Arc::new(|_, _| {})).unwrap_err(), "A roadmap is being generated for Other. Wait for it or stop it.");
        reg.release(2);
        assert!(d.prompts().is_empty());
        assert!(!d.store().join("writing.json").exists(), "a refused write stores nothing");
        assert_eq!(reg.job(), None);

        // A writing holds the claim: every way into a generation is refused with its words.
        d.say(&[DRAFT_RUN], vec![Say::Block]);
        let h = write_thread(d.clone(), reg.clone(), 1, kept()).unwrap();
        d.wait_until("the draft run", |st| st.in_flight == 1);
        assert_eq!(reg.job(), Some((1, Job::Tickets)));
        assert_eq!(reg.refusal().as_deref(), Some(BUSY));
        assert_eq!(roadmap_run::start_thread(d.clone(), reg.clone(), 1, String::new(), vec![Lens::Docs], false).unwrap_err(), BUSY);
        assert_eq!(roadmap_run::start_thread(d.clone(), reg.clone(), 2, String::new(), vec![Lens::Docs], false).unwrap_err(), BUSY);
        assert_eq!(roadmap_run::resume_thread(d.clone(), reg.clone(), 1).unwrap_err(), BUSY);
        assert_eq!(roadmap_run::start_over(&*d, &reg, 1).unwrap_err(), BUSY);
        assert_eq!(write(d.clone(), reg.clone(), 1, kept(), Box::new(()), Arc::new(|_, _| {})).unwrap_err(), BUSY, "a second writing is refused too");
        assert!(reg.stop(1));
        h.join().unwrap();
        assert_eq!(store::load_generation(&d.store()).unwrap(), done, "the generation is as it was");
        assert_eq!(d.prompts().len(), 1);
        assert_eq!(reg.job(), None);
    }

    #[test]
    fn write_refuses_with_words() {
        let refused = |f: Fake, features: Vec<Feature>, ask: Ask| -> String {
            let (d, reg) = f.shared();
            if !d.no_base {
                seed(&d, features);
            }
            let e = write(d.clone(), reg.clone(), 1, ask, Box::new(()), Arc::new(|_, _| {})).unwrap_err();
            assert_eq!(reg.job(), None, "{e}: the claim is let go");
            assert!(d.prompts().is_empty(), "{e}");
            assert!(store::load_writing(&d.store()).map_or(true, |w| w.status != Status::Running), "{e}");
            e
        };
        let alpha = || vec![feature("f-1", "Alpha feature", Decision::Kept)];
        let mut f = Fake::new(&["app"]);
        f.no_base = true;
        assert_eq!(refused(f, alpha(), kept()), roadmap_run::NO_DATA_DIR);
        assert_eq!(refused(Fake::new(&[]), alpha(), kept()), roadmap_run::NO_COMPONENT);
        let f = Fake::new(&["app"]);
        let gone = f.comps[0].clone();
        std::fs::remove_dir_all(&gone.root).unwrap();
        assert_eq!(refused(f, alpha(), kept()), roadmap_run::folder_gone(&gone));
        let mut f = Fake::new(&["app"]);
        f.cannot = vec!["claude"];
        assert_eq!(refused(f, alpha(), kept()), roadmap_run::NO_ENGINE);
        // A store file that does not read refuses, writing.json included, and is left alone.
        let f = Fake::new(&["app"]);
        std::fs::create_dir_all(f.store()).unwrap();
        std::fs::write(f.store().join("writing.json"), "{\"rows\": [").unwrap();
        assert!(refused(f, alpha(), kept()).starts_with("writing.json could not be read"));
        let mut written = feature("f-1", "Alpha feature", Decision::Kept);
        written.tickets = vec![old_draft()];
        let undecided = feature("f-2", "Beta feature", Decision::Undecided);
        assert_eq!(refused(Fake::new(&["app"]), vec![written, undecided.clone()], kept()), "Every kept feature has its tickets.");
        let again = |id: &str, note: &str| Ask::Again { feature: id.into(), note: note.into() };
        assert_eq!(refused(Fake::new(&["app"]), alpha(), again("f-9", "")), "That feature is gone. Reload the roadmap.");
        assert_eq!(refused(Fake::new(&["app"]), vec![undecided], again("f-2", "")), "Keep the feature first.");
        let mut on_board = feature("f-1", "Alpha feature", Decision::Kept);
        on_board.placed = vec![Placed { key: "t1".into(), id: "STORY-3".into(), component: "app".into(), title: "T".into() }];
        assert_eq!(refused(Fake::new(&["app"]), vec![on_board], again("f-1", "")), crate::roadmap_features::ON_BOARD);
        assert_eq!(refused(Fake::new(&["app"]), alpha(), again("f-1", &"é".repeat(501))), "Keep the note under 500 characters.");
        // 500 characters are fine.
        let (d, reg) = Fake::new(&["app"]).shared();
        seed(&d, alpha());
        go(&d, &reg, again("f-1", &"é".repeat(500)));
        assert_eq!(d.feature("f-1").tickets_note, "é".repeat(500));
    }

    #[test]
    fn progress_starts_at_zero_and_counts_each_feature_that_ends() {
        let (d, reg) = Fake::new(&["app"]).shared();
        seed(&d, vec![feature("f-1", "Alpha feature", Decision::Kept), feature("f-2", "Beta feature", Decision::Kept), feature("f-3", "Gamma feature", Decision::Undecided)]);
        let seen: Arc<Mutex<Vec<(u32, u32)>>> = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        write_thread_with(d.clone(), reg.clone(), 1, kept(), Arc::new(move |a, b| s.lock().unwrap().push((a, b)))).unwrap().join().unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(seen.first(), Some(&(0, 2)), "the job's features are the total, from the start");
        assert_eq!(seen.last(), Some(&(2, 2)));
        assert!(seen.iter().all(|(a, b)| *b == 2 && a <= b));
        assert!(seen.windows(2).all(|w| w[0].0 <= w[1].0), "never goes back");
        assert!(seen.contains(&(1, 2)));
    }

    #[test]
    fn write_kept_writes_every_writable_feature_and_tells_once() {
        let mut f = Fake::new(&["app"]);
        f.tickets = vec![Ticket { id: "STORY-1".into(), title: "Weekly digest".into(), state: "ready".into(), feature: String::new(), component: "app".into() }];
        f.bodies = vec![("STORY-1".into(), "BODY-OF-STORY-1".into())];
        let (d, reg) = f.shared();
        let mut alpha = feature("f-1", "Alpha feature", Decision::Kept);
        alpha.related_tickets = vec!["STORY-1".into()];
        let mut delta = feature("f-4", "Delta feature", Decision::Kept);
        delta.tickets = vec![old_draft()];
        seed(
            &d,
            vec![alpha, feature("f-2", "Beta feature", Decision::Kept), feature("f-3", "Gamma feature", Decision::Undecided), delta],
        );
        go(&d, &reg, kept());
        assert_eq!(d.count(&[DRAFT_RUN]), 2);
        assert_eq!(d.count(&["Gamma feature"]) + d.count(&["Delta feature"]), 0, "only the writable features run");
        let p = d.prompt_of(&[DRAFT_RUN, "Alpha feature"]);
        assert!(p.contains("FINDING-WHAT in full"), "the feature's findings in full");
        assert!(p.contains("BODY-OF-STORY-1"), "its related tickets with their text");
        assert!(p.contains("has a brief in .mezkaa/MEZKAA.md"));
        let r = d.roadmap();
        assert_eq!(titles(&r.features[0]), ["Alpha feature: first step"]);
        assert_eq!(titles(&r.features[1]), ["Beta feature: first step"]);
        assert_eq!(r.features[0].tickets[0].references, vec!["Sources/A.swift".to_string()], "a path outside is dropped");
        assert!(r.features[2].tickets.is_empty());
        assert_eq!(r.features[3].tickets, vec![old_draft()], "a feature with drafts is left alone");
        assert!(r.features.iter().all(|f| f.tickets_failed.is_empty() && !f.tickets_unchallenged));
        assert_eq!(d.told(), vec![Told::Tickets { features: 2 }]);
        let w = d.writing();
        assert_eq!(w.status, Status::Done);
        assert_eq!(w.features, ["f-1", "f-2"]);
        assert_eq!(w.written, ["f-1", "f-2"]);
        assert!(w.partial.is_empty(), "a settled feature leaves no partial");
        for id in ["f-1", "f-2"] {
            assert_eq!(labels(&w, id), ["Draft", "Munazir's challenge"]);
            let rows = rows_of(&w, id);
            assert!(rows.iter().all(|r| r.stage == Stage::Tickets && matches!(r.state, RowState::Done { .. })), "{rows:?}");
            assert_eq!((rows[0].engine.as_str(), rows[1].engine.as_str()), ("claude", "codex"));
        }
        let st = d.st();
        assert!(st.runs.iter().all(|r| r.1 == d.comps[0].root), "every run starts in the feature's component");
        assert!(st.runs.iter().filter(|r| r.2.contains(CHALLENGE_RUN)).all(|r| r.0 == "codex"));
        assert!(st.runs.iter().filter(|r| r.2.contains(DRAFT_RUN)).all(|r| r.0 == "claude"));
        assert!(!st.reports.is_empty());
        assert!(st.changed >= 2, "the start and the end are both said");
        drop(st);
        assert_eq!(reg.job(), None);
        assert!(reg.lines(1).is_empty());
    }

    /// M8: the run starts in `f.components[0]`, not in the first project component it lists.
    #[test]
    fn the_draft_run_starts_in_the_features_first_component() {
        let (d, reg) = Fake::new(&["app", "api"]).shared();
        let mut f = feature("f-1", "Alpha feature", Decision::Kept);
        f.components = vec!["api".into(), "app".into()];
        seed(&d, vec![f]);
        go(&d, &reg, kept());
        let api = d.comps.iter().find(|c| c.name == "api").unwrap().root.clone();
        let st = d.st();
        let drafts: Vec<&PathBuf> = st.runs.iter().filter(|r| r.2.contains(DRAFT_RUN)).map(|r| &r.1).collect();
        assert_eq!(drafts, vec![&api]);
        assert!(st.runs.iter().all(|r| r.1 == api), "every run of the feature starts there");
        drop(st);
        assert_eq!(titles(&d.feature("f-1")), ["Alpha feature: first step"], "a ticket of another of its components passes");
        // The feature uses every project component: the tuned intro of "The project" is kept.
        let p = d.prompt_of(&[DRAFT_RUN]);
        assert!(p.contains("The project's name and the components a ticket may name, each with its folder. The run starts in the first component's folder; you may read the files of any component by absolute path under its folder. In your answer a path is relative to its own component's folder, and a ticket's `component` is one of these names."), "{p}");
        assert!(!p.contains("Other components of the project"));
    }

    /// M8: the run is shown every component of the project; a ticket still names only the
    /// feature's own.
    #[test]
    fn the_draft_run_is_given_every_project_component() {
        let (d, reg) = Fake::new(&["app", "api", "web"]).shared();
        seed(&d, vec![feature("f-1", "Alpha feature", Decision::Kept)]);
        let mut web = ticket("t2", "Alpha feature: web step", "S", &[]);
        web["component"] = json!("web");
        d.say(&[DRAFT_RUN], vec![Say::Answer(tickets_answer(&[ticket("t1", "Alpha feature: first step", "S", &[]), web]))]);
        d.say(&[RULING_RUN], vec![Say::Answer(tickets_answer(&[ticket("t1", "Alpha feature: first step", "S", &[])]))]);
        go(&d, &reg, kept());
        let p = d.prompt_of(&[DRAFT_RUN]);
        for c in &d.comps {
            assert!(p.contains(&format!("- {}: {}", c.name, c.root.display())), "{} missing in {p}", c.name);
        }
        let named = &p[p.find("Components the tickets may name").unwrap()..];
        let named = &named[..named.find("\nOther components").or_else(|| named.find("\n\n")).unwrap()];
        assert!(named.contains("- app: ") && !named.contains("- api: ") && !named.contains("- web: "), "{named}");
        let f = d.feature("f-1");
        assert_eq!(titles(&f), ["Alpha feature: first step"]);
    }

    #[test]
    fn a_feature_without_a_failure_or_objection_gets_no_ruling() {
        let (d, reg) = Fake::new(&["app"]).shared();
        seed(&d, vec![feature("f-1", "Alpha feature", Decision::Kept), feature("f-2", "Beta feature", Decision::Kept)]);
        // Beta's challenge objects: that one gets a ruling.
        d.say(&[CHALLENGE_RUN, "Beta feature"], vec![Say::Answer(challenge_answer(&[("t1", "change")]))]);
        go(&d, &reg, kept());
        assert_eq!(d.count(&[RULING_RUN, "Alpha feature"]), 0);
        assert_eq!(d.count(&[RULING_RUN, "Beta feature"]), 1);
        let w = d.writing();
        assert_eq!(labels(&w, "f-1"), ["Draft", "Munazir's challenge"]);
        assert_eq!(labels(&w, "f-2"), ["Draft", "Munazir's challenge", "Ruling"]);
        assert!(matches!(row(&w, "f-2", "Ruling").state, RowState::Done { .. }));
        assert_eq!(row(&w, "f-2", "Ruling").engine, "claude");
        let a = d.feature("f-1");
        assert!(!a.tickets_unchallenged && a.tickets_left_out.is_empty());
        assert_eq!(titles(&a), ["Alpha feature: first step"]);
    }

    #[test]
    fn a_check_failure_brings_a_ruling_and_a_still_failing_ticket_is_left_out() {
        let (d, reg) = Fake::new(&["app"]).shared();
        seed(&d, vec![feature("f-1", "Alpha feature", Decision::Kept)]);
        let mut empty_context = ticket("t2", "Alpha: second", "S", &[]);
        empty_context["context"] = json!("");
        d.say(&[DRAFT_RUN], vec![Say::Answer(tickets_answer(&[ticket("t1", "Alpha: good", "S", &[]), empty_context]))]);
        let dangling = ticket("t3", "Alpha: dangling", "S", &["STORY-9"]);
        d.say(&[RULING_RUN], vec![Say::Answer(tickets_answer(&[ticket("t1", "Alpha: good", "S", &[]), dangling]))]);
        go(&d, &reg, kept());
        assert!(d.prompt_of(&[RULING_RUN]).contains("- t2: context is empty"), "the ruling is told the failure");
        let a = d.feature("f-1");
        assert_eq!(titles(&a), ["Alpha: good"]);
        assert_eq!(
            a.tickets_left_out,
            vec![LeftOut {
                title: "Alpha: dangling".into(),
                check: "depends on \"STORY-9\", which is neither a ticket here nor on the Board".into()
            }]
        );
        assert_eq!(d.writing().written, ["f-1"]);
        assert_eq!(d.told(), vec![Told::Tickets { features: 1 }]);
    }

    #[test]
    fn an_l_is_sent_back_once_and_kept_large() {
        let (d, reg) = Fake::new(&["app"]).shared();
        seed(&d, vec![feature("f-1", "Alpha feature", Decision::Kept)]);
        let large = || Say::Answer(tickets_answer(&[ticket("t1", "Alpha: all of it", "L", &[])]));
        d.say(&[DRAFT_RUN], vec![large()]);
        d.say(&[RULING_RUN], vec![large(), large()]);
        go(&d, &reg, kept());
        assert_eq!(d.count(&[RULING_RUN]), 1, "one ruling, never a second");
        assert!(d.prompt_of(&[RULING_RUN]).contains("is L: split it into smaller tickets"));
        let a = d.feature("f-1");
        assert_eq!(titles(&a), ["Alpha: all of it"]);
        assert!(a.tickets[0].large, "an L the ruling kept is marked large");
        assert!(a.tickets_left_out.is_empty());
    }

    #[test]
    fn a_munazir_failure_leaves_the_drafts_unchallenged() {
        let (d, reg) = Fake::new(&["app"]).shared();
        seed(&d, vec![feature("f-1", "Alpha feature", Decision::Kept)]);
        d.say(&[CHALLENGE_RUN], vec![Say::Answer("no block".into()), Say::Answer("still none".into())]);
        go(&d, &reg, kept());
        assert_eq!(d.count(&[CHALLENGE_RUN]), 2);
        assert_eq!(d.count(&[RULING_RUN]), 0, "no failure, no objection");
        let a = d.feature("f-1");
        assert!(a.tickets_unchallenged);
        assert_eq!(titles(&a), ["Alpha feature: first step"]);
        let w = d.writing();
        assert_eq!(
            row(&w, "f-1", "Munazir's challenge").state,
            RowState::Failed { reason: "Munazir's challenge: the answer has no mezkaa-roadmap block".into() }
        );
        assert_eq!(w.status, Status::Done);

        // An engine that cannot make a roadmap run is not asked at all.
        let mut f = Fake::new(&["app"]);
        f.cannot = vec!["codex"];
        let (d, reg) = f.shared();
        seed(&d, vec![feature("f-1", "Alpha feature", Decision::Kept)]);
        go(&d, &reg, kept());
        assert_eq!(d.count(&[CHALLENGE_RUN]), 0);
        assert!(d.feature("f-1").tickets_unchallenged);
        assert_eq!(
            row(&d.writing(), "f-1", "Munazir's challenge").state,
            RowState::Failed { reason: CANNOT_CHALLENGE.into() }
        );
        assert_eq!(d.told(), vec![Told::Tickets { features: 1 }]);
    }

    #[test]
    fn one_features_failure_does_not_stop_the_others() {
        let mut f = Fake::new(&["app"]);
        f.at_once = 1;
        let (d, reg) = f.shared();
        seed(&d, vec![feature("f-1", "Alpha feature", Decision::Kept), feature("f-2", "Beta feature", Decision::Kept)]);
        d.say(&[DRAFT_RUN, "Alpha feature"], vec![Say::Answer("nope".into()), Say::Answer("still nope".into())]);
        go(&d, &reg, kept());
        let a = d.feature("f-1");
        assert!(a.tickets.is_empty());
        assert_eq!(a.tickets_failed, "Draft: the answer has no mezkaa-roadmap block");
        assert_eq!(titles(&d.feature("f-2")), ["Beta feature: first step"]);
        let w = d.writing();
        assert_eq!(w.status, Status::Done);
        assert_eq!(w.written, ["f-2"]);
        assert!(matches!(row(&w, "f-1", "Draft").state, RowState::Failed { .. }));
        assert_eq!(row(&w, "f-1", "Munazir's challenge").state, RowState::Waiting, "nothing ran after the failed draft");
        assert_eq!(d.told(), vec![Told::Tickets { features: 1 }]);
    }

    #[test]
    fn a_panic_in_a_run_fails_that_feature_only() {
        let mut f = Fake::new(&["app"]);
        f.at_once = 1;
        let (d, reg) = f.shared();
        seed(&d, vec![feature("f-1", "Alpha feature", Decision::Kept), feature("f-2", "Beta feature", Decision::Kept)]);
        d.say(&[DRAFT_RUN, "Alpha feature"], vec![Say::Panic]);
        go(&d, &reg, kept());
        assert_eq!(d.feature("f-1").tickets_failed, "Draft: the run broke inside Mezkaa");
        assert_eq!(titles(&d.feature("f-2")), ["Beta feature: first step"]);
        let w = d.writing();
        assert_eq!(w.status, Status::Done);
        assert!(w.rows.iter().all(|r| r.state != RowState::Running));
        assert_eq!(reg.job(), None);
    }

    #[test]
    fn a_usage_limit_stops_the_job_and_tells() {
        let mut f = Fake::new(&["app"]);
        f.at_once = 1;
        let (d, reg) = f.shared();
        seed(&d, vec![feature("f-1", "Alpha feature", Decision::Kept), feature("f-2", "Beta feature", Decision::Kept)]);
        d.say(&[DRAFT_RUN, "Alpha feature"], vec![Say::Run(claude_limit())]);
        go(&d, &reg, kept());
        assert_eq!(d.prompts().len(), 1, "no run starts after the limit, and the limit is not retried");
        let w = d.writing();
        assert_eq!(w.status, Status::Stopped { reason: limit_text(), by_user: false });
        assert_eq!(row(&w, "f-1", "Draft").state, RowState::Failed { reason: limit_text() });
        assert_eq!(d.told(), vec![Told::Stopped { reason: format!("Ticket writing: {}", limit_text()) }]);
        assert!(d.feature("f-1").tickets_failed.is_empty(), "a limit is not the feature's failure");
        assert!(d.feature("f-2").tickets.is_empty());
        assert_eq!(reg.job(), None);

        // Two at once: the other feature's run in flight ends and is kept, and nothing starts after it.
        let (d, reg) = Fake::new(&["app"]).shared();
        seed(&d, vec![feature("f-1", "Alpha feature", Decision::Kept), feature("f-2", "Beta feature", Decision::Kept)]);
        d.say(&[DRAFT_RUN, "Beta feature"], vec![Say::Gate]);
        d.say(&[DRAFT_RUN, "Alpha feature"], vec![Say::AfterPeak(claude_limit())]);
        let h = write_thread(d.clone(), reg.clone(), 1, kept()).unwrap();
        d.wait_until("the limit's row", |st| {
            st.reports.iter().any(|rows| rows.iter().any(|r| r.component == "f-1" && r.state == RowState::Failed { reason: limit_text() }))
        });
        d.open_gate();
        h.join().unwrap();
        assert_eq!(d.count(&[CHALLENGE_RUN]), 0, "no worker starts another run");
        let w = d.writing();
        assert_eq!(w.status, Status::Stopped { reason: limit_text(), by_user: false });
        assert!(w.partial.get("f-2").is_some_and(|p| p.draft.is_some()), "the draft that finished is kept");
        assert_eq!(d.told(), vec![Told::Stopped { reason: format!("Ticket writing: {}", limit_text()) }]);
    }

    #[test]
    fn stop_kills_and_stores_stopped_by_you_without_a_notice() {
        let (d, reg) = Fake::new(&["app"]).shared();
        seed(&d, vec![feature("f-1", "Alpha feature", Decision::Kept)]);
        d.say(&[DRAFT_RUN], vec![Say::Block]);
        let h = write_thread(d.clone(), reg.clone(), 1, kept()).unwrap();
        d.wait_until("the draft run", |st| st.in_flight == 1);
        assert!(reg.stop(1));
        h.join().unwrap();
        assert_eq!(d.st().cancelled, 1, "the run ended through its kill handle");
        assert_eq!(d.prompts().len(), 1, "a stopped run is not retried");
        let w = d.writing();
        assert_eq!(w.status, by_you());
        assert_eq!(row(&w, "f-1", "Draft").state, RowState::Waiting);
        assert!(d.told().is_empty());
        let a = d.feature("f-1");
        assert!(a.tickets.is_empty() && a.tickets_failed.is_empty());
        assert_eq!(reg.job(), None);
    }

    #[test]
    fn a_stop_as_the_last_run_ends_still_finishes_the_writing() {
        let (d, reg) = Fake::new(&["app"]).shared();
        seed(&d, vec![feature("f-1", "Alpha feature", Decision::Kept)]);
        // The challenge is the feature's last run; it finishes as the user stops.
        d.say(&[CHALLENGE_RUN], vec![Say::StopThen]);
        go(&d, &reg, kept());
        let w = d.writing();
        assert_eq!(w.status, Status::Done, "every feature ended: the writing is done, not stopped");
        assert_eq!(titles(&d.feature("f-1")), ["Alpha feature: first step"]);
        assert_eq!(d.told(), vec![Told::Tickets { features: 1 }]);
        // A stop inside the draft run keeps the draft and runs nothing after it.
        let (d, reg) = Fake::new(&["app"]).shared();
        seed(&d, vec![feature("f-1", "Alpha feature", Decision::Kept)]);
        d.say(&[DRAFT_RUN], vec![Say::StopThen]);
        go(&d, &reg, kept());
        assert_eq!(d.prompts().len(), 1);
        let w = d.writing();
        assert_eq!(w.status, by_you());
        assert!(w.partial["f-1"].draft.is_some(), "the finished draft is stored");
        assert_eq!(row(&w, "f-1", "Munazir's challenge").state, RowState::Waiting);
        assert!(d.told().is_empty());
    }

    /// The job's ownership rules, in its code: every run through `run_block`, no argv, no
    /// lock of its own, no build run.
    #[test]
    fn every_run_goes_through_run_block_and_no_lock_is_taken() {
        let code = include_str!("roadmap_write.rs").split("#[cfg(test)]").next().unwrap();
        // The code without its comments.
        let mine: String = code.lines().filter(|l| !l.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n");
        assert_eq!(mine.matches("run_block(").count(), 1, "one call, in Worker::run");
        for banned in ["d.run(", ".run(engine", "roadmap_argv", "Command::new", "OrchState", "Mutex", "RoadmapEdits", "Db", "orchestrator::", "runtime::"] {
            assert!(!mine.contains(banned), "{banned}");
        }
    }

    #[test]
    fn a_quit_stores_mezkaa_was_closed_and_tells_nothing() {
        let (d, reg) = Fake::new(&["app"]).shared();
        seed(&d, vec![feature("f-1", "Alpha feature", Decision::Kept)]);
        d.say(&[CHALLENGE_RUN], vec![Say::Block]);
        let h = write_thread(d.clone(), reg.clone(), 1, kept()).unwrap();
        d.wait_until("the challenge run", |st| st.in_flight == 1 && st.runs.len() == 2);
        assert!(reg.stop_for_quit());
        h.join().unwrap();
        let w = d.writing();
        assert_eq!(w.status, closed());
        assert!(w.partial.get("f-1").is_some_and(|p| p.draft.is_some()), "the draft is kept for the next writing");
        assert!(d.told().is_empty());
        assert_eq!(reg.job(), None);
    }

    #[test]
    fn a_second_write_reuses_a_stored_draft_with_the_same_prompt() {
        let (d, reg) = Fake::new(&["app"]).shared();
        seed(&d, vec![feature("f-1", "Alpha feature", Decision::Kept)]);
        d.say(&[CHALLENGE_RUN], vec![Say::Block]);
        let h = write_thread(d.clone(), reg.clone(), 1, kept()).unwrap();
        d.wait_until("the challenge run", |st| st.in_flight == 1 && st.runs.len() == 2);
        reg.stop(1);
        h.join().unwrap();
        let w = d.writing();
        let draft_prompt = d.prompt_of(&[DRAFT_RUN]);
        assert_eq!(w.partial["f-1"].prompt, draft_prompt);
        assert!(w.partial["f-1"].draft.is_some() && w.partial["f-1"].challenge.is_none());
        go(&d, &reg, kept());
        assert_eq!(d.count(&[DRAFT_RUN]), 1, "the stored draft is not paid for twice");
        assert_eq!(d.count(&[CHALLENGE_RUN]), 2);
        let w = d.writing();
        assert_eq!(row(&w, "f-1", "Draft").state, RowState::Reused);
        assert!(matches!(row(&w, "f-1", "Munazir's challenge").state, RowState::Done { .. }));
        assert!(w.partial.is_empty());
        assert_eq!(w.status, Status::Done);
        assert_eq!(titles(&d.feature("f-1")), ["Alpha feature: first step"]);
        assert_eq!(d.told(), vec![Told::Tickets { features: 1 }]);
    }

    #[test]
    fn a_changed_feature_is_drafted_again() {
        let (d, reg) = Fake::new(&["app"]).shared();
        seed(&d, vec![feature("f-1", "Alpha feature", Decision::Kept)]);
        d.say(&[CHALLENGE_RUN], vec![Say::Block]);
        let h = write_thread(d.clone(), reg.clone(), 1, kept()).unwrap();
        d.wait_until("the challenge run", |st| st.in_flight == 1 && st.runs.len() == 2);
        reg.stop(1);
        h.join().unwrap();
        let mut r = d.roadmap();
        r.features[0].what = "CHANGED-WHAT".into();
        store::save_roadmap(&d.store(), &r).unwrap();
        go(&d, &reg, kept());
        assert_eq!(d.count(&[DRAFT_RUN]), 2);
        assert!(d.prompt_of(&[DRAFT_RUN]).contains("CHANGED-WHAT"));
        let w = d.writing();
        assert!(matches!(row(&w, "f-1", "Draft").state, RowState::Done { .. }));
        assert!(w.partial.is_empty());
    }

    #[test]
    fn write_again_replaces_drafts_and_keeps_the_note() {
        let (d, reg) = Fake::new(&["app"]).shared();
        let mut a = feature("f-1", "Alpha feature", Decision::Kept);
        a.tickets = vec![old_draft()];
        seed(&d, vec![a, feature("f-2", "Beta feature", Decision::Kept)]);
        go(&d, &reg, Ask::Again { feature: "f-1".into(), note: "MAKE-THEM-SMALLER".into() });
        assert!(d.prompt_of(&[DRAFT_RUN]).contains("MAKE-THEM-SMALLER"));
        assert_eq!(d.count(&["Beta feature"]), 0, "Write again writes its one feature");
        let a = d.feature("f-1");
        assert_eq!(titles(&a), ["Alpha feature: first step"]);
        assert_eq!(a.tickets_note, "MAKE-THEM-SMALLER");
        let w = d.writing();
        assert_eq!(w.features, ["f-1"]);
        assert_eq!(w.notes.get("f-1").map(String::as_str), Some("MAKE-THEM-SMALLER"));
        assert_eq!(d.told(), vec![Told::Tickets { features: 1 }]);
    }

    #[test]
    fn a_failed_write_again_keeps_the_old_drafts() {
        let (d, reg) = Fake::new(&["app"]).shared();
        let mut a = feature("f-1", "Alpha feature", Decision::Kept);
        a.tickets = vec![old_draft()];
        seed(&d, vec![a]);
        d.say(&[DRAFT_RUN], vec![Say::Answer("nope".into()), Say::Answer("nope".into())]);
        go(&d, &reg, Ask::Again { feature: "f-1".into(), note: "n".into() });
        let a = d.feature("f-1");
        assert_eq!(a.tickets, vec![old_draft()]);
        assert_eq!(a.tickets_failed, "Draft: the answer has no mezkaa-roadmap block");
        let w = d.writing();
        assert_eq!(w.status, Status::Done);
        assert!(w.written.is_empty());
        assert_eq!(d.told(), vec![Told::Tickets { features: 0 }]);
    }

    #[test]
    fn every_ticket_failing_keeps_its_reasons() {
        let (d, reg) = Fake::new(&["app"]).shared();
        seed(&d, vec![feature("f-1", "Alpha feature", Decision::Kept)]);
        let mut empty_context = ticket("t1", "Alpha: only", "S", &[]);
        empty_context["context"] = json!("");
        let failing = || Say::Answer(tickets_answer(&[empty_context.clone()]));
        d.say(&[DRAFT_RUN], vec![failing()]);
        d.say(&[RULING_RUN], vec![failing()]);
        go(&d, &reg, kept());
        let a = d.feature("f-1");
        assert!(a.tickets.is_empty());
        assert_eq!(a.tickets_failed, ALL_FAILED);
        assert_eq!(a.tickets_left_out, vec![LeftOut { title: "Alpha: only".into(), check: "context is empty".into() }]);
        assert!(d.writing().written.is_empty());
    }

    #[test]
    fn a_write_again_whose_tickets_all_fail_keeps_the_old_drafts_and_their_left_outs() {
        let (d, reg) = Fake::new(&["app"]).shared();
        let mut a = feature("f-1", "Alpha feature", Decision::Kept);
        a.tickets = vec![old_draft()];
        let old_out = vec![LeftOut { title: "Old left out".into(), check: "old check".into() }];
        a.tickets_left_out = old_out.clone();
        seed(&d, vec![a]);
        let mut empty_context = ticket("t1", "Alpha: only", "S", &[]);
        empty_context["context"] = json!("");
        let failing = || Say::Answer(tickets_answer(&[empty_context.clone()]));
        d.say(&[DRAFT_RUN], vec![failing()]);
        d.say(&[RULING_RUN], vec![failing()]);
        go(&d, &reg, Ask::Again { feature: "f-1".into(), note: "n".into() });
        let a = d.feature("f-1");
        assert_eq!(a.tickets, vec![old_draft()]);
        assert_eq!(a.tickets_failed, ALL_FAILED);
        assert_eq!(a.tickets_left_out, old_out, "the old drafts' left-outs, not mixed with the new");
    }

    #[test]
    fn each_stored_feature_says_the_roadmap_changed() {
        let mut f = Fake::new(&["app"]);
        f.at_once = 1;
        let (d, reg) = f.shared();
        seed(&d, vec![feature("f-1", "Alpha feature", Decision::Kept), feature("f-2", "Beta feature", Decision::Kept)]);
        d.say(&[DRAFT_RUN, "Beta feature"], vec![Say::Gate]);
        let h = write_thread(d.clone(), reg.clone(), 1, kept()).unwrap();
        // The start, then Alpha's drafts while Beta's run still waits.
        d.wait_until("Alpha's drafts told", |st| st.changed >= 2);
        assert_eq!(titles(&d.feature("f-1")), ["Alpha feature: first step"]);
        assert_eq!(reg.job(), Some((1, Job::Tickets)), "told before the job ends");
        d.open_gate();
        h.join().unwrap();
        // The start, one per stored feature, the end.
        assert_eq!(d.st().changed, 4);
    }

    #[test]
    fn a_feature_on_the_board_by_then_ends_alone() {
        let mut f = Fake::new(&["app"]);
        f.at_once = 1;
        let (d, reg) = f.shared();
        seed(&d, vec![feature("f-1", "Alpha feature", Decision::Kept), feature("f-2", "Beta feature", Decision::Kept)]);
        d.say(&[DRAFT_RUN, "Alpha feature"], vec![Say::Gate]);
        let h = write_thread(d.clone(), reg.clone(), 1, kept()).unwrap();
        d.wait_until("Alpha's draft", |st| st.in_flight == 1);
        let mut r = d.roadmap();
        r.features[0].placed = vec![Placed { key: "x".into(), id: "STORY-7".into(), component: "app".into(), title: "X".into() }];
        store::save_roadmap(&d.store(), &r).unwrap();
        d.open_gate();
        h.join().unwrap();
        assert!(d.feature("f-1").tickets.is_empty(), "a feature on the Board gets no drafts");
        assert_eq!(titles(&d.feature("f-2")), ["Beta feature: first step"]);
        let w = d.writing();
        assert_eq!(w.status, Status::Done);
        assert_eq!(w.written, ["f-2"]);
        assert_eq!(d.told(), vec![Told::Tickets { features: 1 }]);
    }

    #[test]
    fn at_launch_stops_a_running_writing_as_closed() {
        let (d, _reg) = Fake::new(&["app"]).shared();
        let running = Writing {
            status: Status::Running,
            features: vec!["f-1".into()],
            rows: vec![
                Row { stage: Stage::Tickets, component: "f-1".into(), label: "Draft".into(), engine: "claude".into(), state: RowState::Running },
                Row { stage: Stage::Tickets, component: "f-1".into(), label: "Munazir's challenge".into(), engine: "codex".into(), state: RowState::Waiting },
            ],
            ..Writing::default()
        };
        store::save_writing(&d.store(), &running).unwrap();
        let other = d.store_dir(2).unwrap();
        let done = Writing { status: Status::Done, ..Writing::default() };
        store::save_writing(&other, &done).unwrap();
        at_launch(&*d, &[1, 2, 3]);
        let w = d.writing();
        assert_eq!(w.status, closed());
        assert_eq!(w.rows[0].state, RowState::Waiting);
        assert_eq!(w.features, running.features);
        assert_eq!(store::load_writing(&other).unwrap(), done);
        assert!(d.told().is_empty());
        assert!(!d.store().join("generation.json").exists());
        assert!(!d.store_dir(3).unwrap().exists(), "a project without a writing gets nothing");
    }

    #[test]
    fn at_most_at_once_features_run_together() {
        let (d, reg) = Fake::new(&["app"]).shared();
        seed(
            &d,
            vec![
                feature("f-1", "Alpha feature", Decision::Kept),
                feature("f-2", "Beta feature", Decision::Kept),
                feature("f-3", "Gamma feature", Decision::Kept),
            ],
        );
        d.say(&[DRAFT_RUN], vec![Say::WaitPeak, Say::WaitPeak, Say::WaitPeak]);
        go(&d, &reg, kept());
        assert_eq!(d.st().peak, 2);
        assert_eq!(d.count(&[DRAFT_RUN]), 3);
        assert_eq!(d.writing().written.len(), 3);
        // The features are taken in order.
        let firsts: Vec<String> = d.prompts().iter().filter(|p| p.contains(DRAFT_RUN)).map(|p| feature_title(p)).collect();
        assert_eq!(firsts[2], "Gamma feature");
        assert_eq!(d.told(), vec![Told::Tickets { features: 3 }]);
    }

    #[test]
    fn the_generation_file_is_never_written_by_a_writing() {
        let (d, reg) = Fake::new(&["app"]).shared();
        seed(&d, vec![feature("f-1", "Alpha feature", Decision::Kept)]);
        let g = Generation { status: Status::Done, direction: "D".into(), ..Generation::default() };
        store::save_generation(&d.store(), &g).unwrap();
        let path = d.store().join("generation.json");
        let (bytes, at) = (std::fs::read(&path).unwrap(), std::fs::metadata(&path).unwrap().modified().unwrap());
        go(&d, &reg, kept());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), at);
        // And the generation's own passes never touch writing.json.
        let wpath = d.store().join("writing.json");
        let wbytes = std::fs::read(&wpath).unwrap();
        roadmap_run::at_launch(&*d, &[1]);
        roadmap_run::start_over(&*d, &reg, 1).unwrap();
        assert_eq!(std::fs::read(&wpath).unwrap(), wbytes);
        // In the code: no generation write here, no writing file in the generation's code.
        let code = |text: &'static str| text.split("#[cfg(test)]").next().unwrap();
        let mine = code(include_str!("roadmap_write.rs"));
        assert!(!mine.contains("save_generation(") && !mine.contains("forget_generation("));
        assert_eq!(mine.matches("load_generation(").count(), 1, "one read: write's check that no generation runs");
        let gen = code(include_str!("roadmap_run.rs"));
        assert!(!gen.contains("load_writing(") && !gen.contains("save_writing(") && !gen.contains("roadmap_write::"));
        assert_eq!(STOP_FIRST, "Stop it first.");
    }

    /// Tells, when dropped, which job the registry held at that moment.
    struct KeptProbe(Registry, std::sync::mpsc::Sender<Option<(i64, Job)>>);
    impl Drop for KeptProbe {
        fn drop(&mut self) {
            let _ = self.1.send(self.0.job());
        }
    }
    fn kept_probe(reg: &Registry) -> (roadmap_run::Keep, std::sync::mpsc::Receiver<Option<(i64, Job)>>) {
        let (tx, rx) = std::sync::mpsc::channel();
        (Box::new(KeptProbe(reg.clone(), tx)), rx)
    }

    /// Spec §4.2 (roadmap tails): what the command hands `write` (the busy line's guard)
    /// lives on the job's thread and goes only after the claim is let go; a refused writing
    /// lets it go at once.
    #[test]
    fn the_kept_guard_outlives_the_claim_and_a_refusal_drops_it_at_once() {
        let f = Fake::new(&["app"]);
        let (d, reg) = f.shared();
        seed(&d, vec![feature("f-1", "Alpha feature", Decision::Kept)]);
        d.say(&[DRAFT_RUN], vec![Say::Block]);
        let (keep, rx) = kept_probe(&reg);
        write(d.clone(), reg.clone(), 1, kept(), keep, Arc::new(|_, _| {})).unwrap();
        d.wait_until("the draft run", |st| st.in_flight == 1);
        assert!(rx.try_recv().is_err(), "held while the writing runs");
        assert!(reg.stop(1));
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)).unwrap(), None, "dropped after the claim was let go");
        // Refused: another project holds the claim; the guard goes before the call returns.
        reg.claim(2, "Other").unwrap();
        let (keep, rx) = kept_probe(&reg);
        assert!(write(d.clone(), reg.clone(), 1, kept(), keep, Arc::new(|_, _| {})).is_err());
        assert_eq!(rx.try_recv().unwrap(), Some((2, Job::Generation)));
        reg.release(2);
    }

    /// Final review M1: a writing refused under the command's edit lock hands its guard back
    /// (`roadmap_run::hand_back`); it drops when the command drops the other end, after the lock.
    #[test]
    fn a_refused_writing_hands_its_guard_back() {
        let f = Fake::new(&["app"]);
        let (d, reg) = f.shared();
        seed(&d, vec![feature("f-1", "Alpha feature", Decision::Kept)]);
        reg.claim(2, "Other").unwrap();
        let (probe, rx) = kept_probe(&reg);
        let (keep, back) = roadmap_run::hand_back(probe);
        assert!(write(d.clone(), reg.clone(), 1, kept(), keep, Arc::new(|_, _| {})).is_err());
        assert!(rx.try_recv().is_err(), "not dropped inside the refused write");
        drop(back);
        assert_eq!(rx.try_recv().unwrap(), Some((2, Job::Generation)), "dropped with the command's end");
        reg.release(2);
    }

    #[test]
    fn ticket_writing_keeps_orchestrator_and_munazir() {
        let (d, reg) = Fake::new(&["app"]).shared();
        seed(&d, vec![feature("f-1", "Alpha feature", Decision::Kept)]);
        // An objection, so the ruling runs too.
        d.say(&[CHALLENGE_RUN], vec![Say::Answer(challenge_answer(&[("t1", "change")]))]);
        go(&d, &reg, kept());
        let st = d.st();
        let engines_of = |key: &str| st.runs.iter().filter(|r| r.2.contains(key)).map(|r| r.0.clone()).collect::<Vec<_>>();
        assert_eq!(engines_of(DRAFT_RUN), ["claude"], "the Orchestrator drafts");
        assert_eq!(engines_of(RULING_RUN), ["claude"], "the Orchestrator rules");
        assert_eq!(engines_of(CHALLENGE_RUN), ["codex"], "Munazir challenges");
        drop(st);
        let w = d.writing();
        assert_eq!(labels(&w, "f-1"), ["Draft", "Munazir's challenge", "Ruling"]);
        assert_eq!(row(&w, "f-1", "Munazir's challenge").engine, "codex");
        assert_eq!(CANNOT_CHALLENGE, "Munazir's engine cannot read a project");
    }
}
