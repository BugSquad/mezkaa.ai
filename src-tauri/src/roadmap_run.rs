//! Roadmap generation, the part that runs things, behind `RoadmapDeps`: the registry of the
//! app's one running roadmap job, a generation or a ticket writing (`roadmap_write.rs`) (its
//! claim with the job that holds it, its stop mark, its kill handles and its latest lines),
//! one read-only run and its block with its one retry (`run_block`), stage 1, the
//! study (`study`), with its pool of threads, and the rest of the pipeline (`pipeline`):
//! stage 2, the understanding and the first stop, the rival research when the generation was
//! started with it (`Pipe::research`), and the features (Bahes's draft,
//! Naqed's challenge, Bahes's ruling when one is needed, the checks of `roadmap_features`,
//! settling into the roadmap). A generation runs on Bahes and Naqed; ticket writing
//! (`roadmap_write.rs`) on the Orchestrator and Munazir (`RoadmapEngines`). "Generate"
//! (`start`), "Continue" (`resume`), Stop, "Start over" and the launch pass (`at_launch`) are
//! here too; the notices go out through `RoadmapDeps::tell`. Every read-only engine run goes through `RoadmapDeps::run`, the rival
//! research through `RoadmapDeps::research` alone (`run_block_via` with `Via::Research`), in the
//! project's empty `research` folder in the app's data folder (`roadmap_store::research_dir`); every answer is read by `roadmap.rs`'s,
//! `roadmap_features.rs`'s and `roadmap_research.rs`'s readers, its paths and links checked,
//! before anything is stored. No lock is held across a run, a save, a
//! notice or a report; the registry's is the only lock, and the pipeline never takes
//! `OrchState`.
//!
//! Who writes which file of the project's store (`roadmap_store`), and when:
//! - `start` and `resume`, on the caller's thread, read all three files first (one that does
//!   not read refuses and is left alone), then claim the registry and write `generation.json`
//!   once: a fresh generation, or its status set running.
//! - From then until it returns, the pipeline's own thread (`roadmap-<group id>`), which holds
//!   the claim, is the only writer of all three: during the study of `generation.json` and
//!   `studies.json` (the stage's own thread; its workers write nothing), during stages 2 and 3
//!   of `generation.json` and `roadmap.json`, and of the research folder (`research/`, emptied
//!   before each research run, which only reads the web). A finished run's result is stored
//!   before anything else (the understanding in `roadmap.json`, the research, the draft and the
//!   challenge in `generation.json`), so Continue never repeats a paid run, unless a part of the
//!   study ran again in that Continue (new findings and ids): then the stored draft and
//!   challenge are forgotten and stage 3 starts again; the research is kept, as it does not
//!   depend on the study. A pipeline that finds its generation not running
//!   (removed under it) runs nothing. Its drop guard lets the claim go on every way out, a
//!   panic included.
//! - While no generation of the project is claimed (at the first stop, after a stop, after
//!   the end) the commands of the Roadmap screen may write `roadmap.json` (the user's edits of
//!   the understanding, decisions on features); `start_over` removes `generation.json` and
//!   `studies.json` (the "Start over" command first sets aside a file that does not read,
//!   `roadmap_store::set_aside_unreadable`); `at_launch` turns a stored running generation
//!   into a stopped one.
//! - The generation never reads or writes `writing.json`; a ticket writing holds the same
//!   claim, so neither starts while the other runs, and "Start over" refuses while either of
//!   the project runs.

use crate::engine::KillHandle;
use crate::outcome::{classify, local_hhmm, EngineRun, RunExit, RunLimits, WorkerOutcome};
use crate::roadmap::{
    all_findings, assign_ids, clean, merge_understanding, read_block, read_findings, read_survey,
    read_understanding, ComponentStudy, Finding, IdeaDoc, Lens, LensResult, Survey,
};
use crate::roadmap_features::{
    check_draft, dropped, read_challenge, read_draft, read_ruling, settle, stays, take, Challenge, Comp,
    Draft, Evidence, Known, Note, Ticket,
};
use crate::roadmap_prompt::{retry_line, DraftIn, ResearchIn, ResearchShown, UnderstandingIn};
use crate::roadmap_research::{read_research, Research};
use crate::roadmap_store::{self as store, Generation, Row, RowState, Stage, Status};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

/// The time limit of a study run (a survey or a lens), in minutes.
pub const STUDY_RUN_MINS: u64 = 30;
/// The time limit of every other roadmap run, in minutes.
pub const OTHER_RUN_MINS: u64 = 20;

/// The most characters of an engine's words in a failure or a limit.
const WORDS_MAX: usize = 200;
/// The most characters of a running row's display line.
pub(crate) const LINE_MAX: usize = 200;
/// Lines are reported at most this often; a row's change of state always is.
pub(crate) const PROGRESS_EVERY_MS: u64 = 1000;
/// How often the stage looks whether a line waits to be reported.
pub(crate) const TICK: Duration = Duration::from_millis(250);
pub(crate) const BROKE: &str = "the run broke inside Mezkaa";
pub(crate) const NO_DATA_DIR: &str = "Mezkaa's data folder is not known.";
pub(crate) const NO_COMPONENT: &str = "This project has no component.";

/// What the user is told about a generation or a ticket writing (a notice).
#[derive(Clone, Debug, PartialEq)]
pub enum Told {
    Understanding,
    Ready { features: usize },
    Stopped { reason: String },
    /// A ticket writing finished; `features` got drafts.
    Tickets { features: usize },
}

/// Which roadmap job holds the registry's claim.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Job {
    Generation,
    Tickets,
}

/// The engines of a project's roadmap jobs (Bahes and Naqed spec §5.2-5.3): a generation's
/// study, understanding, draft, ruling and rival research run on `bahes`, its challenge on
/// `naqed`; ticket writing's draft and ruling on `orchestrator`, its challenge on `munazir`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RoadmapEngines {
    pub bahes: String,
    pub naqed: String,
    pub orchestrator: String,
    pub munazir: String,
}

pub trait RoadmapDeps: Send + Sync {
    /// `<app data dir>/roadmap`; empty when unknown. Holds the rival research run's folder
    /// (`roadmap_store::research_dir`), never the store's files.
    fn base_dir(&self) -> PathBuf;
    /// The project's store folder: its first component's `.mezkaa/roadmap/`
    /// (`roadmap_store::project_dir`), kept out of git locally; `Err` in words with no
    /// component, a missing first component folder, or an unfinished move into it. Takes no
    /// lock of the roadmap's.
    fn store_dir(&self, group_id: i64) -> Result<PathBuf, String>;
    fn project_name(&self, group_id: i64) -> String;
    fn components(&self, group_id: i64) -> Result<Vec<Comp>, String>;
    fn tickets(&self, group_id: i64) -> Result<Vec<Ticket>, String>;
    /// `<root>/.mezkaa/MEZKAA.md`.
    fn brief(&self, root: &Path) -> Option<String>;
    /// The checkout's HEAD commit.
    fn head(&self, root: &Path) -> Option<String>;
    fn exists(&self, p: &Path) -> bool;
    /// Whether the component's folder holds anything of the project's own (`roadmap::has_code`).
    fn has_code(&self, root: &Path) -> bool {
        crate::roadmap::has_code(root)
    }
    /// The component's idea files (`roadmap::idea_docs`).
    fn idea_docs(&self, component: &str, root: &Path) -> Vec<IdeaDoc> {
        crate::roadmap::idea_docs(component, root)
    }
    fn slug_taken(&self, root: &Path, slug: &str) -> bool;
    /// The four roadmap engines, as a run resolves them.
    fn engines(&self, group_id: i64) -> Result<RoadmapEngines, String>;
    fn at_once(&self) -> usize;
    /// The silence after which a run is killed as stalled: the one every worker run gets
    /// (`[keepalive] stall_mins_edit` of the component's config).
    fn stall(&self) -> Duration;
    #[allow(clippy::too_many_arguments)]
    fn run(
        &self,
        engine: &str,
        cwd: &Path,
        prompt: &str,
        limits: RunLimits,
        on_line: &mut dyn FnMut(&str),
        on_spawn: &mut dyn FnMut(KillHandle),
    ) -> EngineRun;
    /// One rival research run on `engine` (Bahes: Claude or Codex, the web and nothing else) in
    /// `cwd`, the project's emptied research folder in app data; the app's goes through `research_engine_run`
    /// alone. Any other engine does not start (`engine::research_argv`'s refusal).
    #[allow(clippy::too_many_arguments)]
    fn research(
        &self,
        engine: &str,
        cwd: &Path,
        prompt: &str,
        limits: RunLimits,
        on_line: &mut dyn FnMut(&str),
        on_spawn: &mut dyn FnMut(KillHandle),
    ) -> EngineRun;
    /// Whether this engine can make a roadmap run (`engine::roadmap_argv` is `Ok`).
    fn can_study(&self, engine: &str) -> Result<(), String>;
    fn tell(&self, group_id: i64, what: Told);
    /// The event `roadmap-changed`.
    fn changed(&self, group_id: i64);
    /// The event `roadmap-progress`.
    fn progress(&self, group_id: i64, rows: &[Row], lines: &[(usize, String)]);
    /// The full text (body) of a Board ticket of the project.
    fn ticket_body(&self, group_id: i64, id: &str) -> Option<String>;
    /// The event `roadmap-progress` with `"job": "tickets"`.
    fn writing_progress(&self, group_id: i64, rows: &[Row], lines: &[(usize, String)]);
    fn now_ms(&self) -> u64;
    /// The project's next `k` ids (`<KEY>-<n>`) from its one counter, shared with its tickets
    /// (`reserve_ids` in `lib.rs`): stored before they are returned, so two calls never hand out
    /// one number. Takes only the `Db` lock, briefly; a caller may hold the roadmap edit lock.
    fn reserve(&self, group_id: i64, k: u32) -> Result<Vec<String>, String>;
}

type Kill = Arc<dyn Fn(&KillHandle) + Send + Sync>;

struct Active {
    group_id: i64,
    project: String,
    job: Job,
    stopped: bool,
    /// Set with `stopped` by a quit (`stop_for_quit`): the pipeline stores "Mezkaa was
    /// closed", not the user's Stop, and tells nothing.
    closing: bool,
    /// Every run's handle since the claim. A finished run's handle is empty and its kill does
    /// nothing (`engine::kill_run`); the list is cleared by `release`.
    kills: Vec<KillHandle>,
    lines: Vec<(usize, String)>,
}

/// The one running roadmap job of the app (a generation or a ticket writing). Its lock is held
/// only to read or change the claim; a kill happens after it is let go, so `stop` never waits
/// on a run.
#[derive(Clone)]
pub struct Registry {
    inner: Arc<Mutex<Option<Active>>>,
    kill: Kill,
}

impl Default for Registry {
    fn default() -> Self {
        Registry {
            inner: Arc::default(),
            kill: Arc::new(|k: &KillHandle| {
                crate::engine::kill_run(k);
            }),
        }
    }
}

impl Registry {
    /// A registry whose kills go to `kill` instead of `engine::kill_run` (tests: no process).
    #[cfg(test)]
    pub(crate) fn with_kill(kill: impl Fn(&KillHandle) + Send + Sync + 'static) -> Registry {
        Registry { inner: Arc::default(), kill: Arc::new(kill) }
    }

    /// The lock, also after a thread panicked while holding it (nothing here leaves the
    /// state half-changed).
    fn lock(&self) -> MutexGuard<'_, Option<Active>> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A generation's claim.
    pub fn claim(&self, group_id: i64, project: &str) -> Result<(), String> {
        self.claim_job(group_id, project, Job::Generation)
    }

    /// `job`'s claim; refused with the running job's busy text while any job holds one.
    pub fn claim_job(&self, group_id: i64, project: &str, job: Job) -> Result<(), String> {
        let mut a = self.lock();
        if let Some(r) = a.as_ref() {
            return Err(busy_text(&r.project, r.job));
        }
        *a = Some(Active {
            group_id,
            project: project.to_string(),
            job,
            stopped: false,
            closing: false,
            kills: Vec::new(),
            lines: Vec::new(),
        });
        Ok(())
    }

    /// Frees the claim of `group_id` with its kill handles, its stop mark and its lines.
    pub fn release(&self, group_id: i64) {
        let mut a = self.lock();
        if a.as_ref().is_some_and(|r| r.group_id == group_id) {
            *a = None;
        }
    }

    /// The sentence `claim` would refuse with now, without claiming; `None` when nothing runs.
    pub fn refusal(&self) -> Option<String> {
        self.lock().as_ref().map(|r| busy_text(&r.project, r.job))
    }

    pub fn running(&self) -> Option<i64> {
        self.lock().as_ref().map(|r| r.group_id)
    }

    /// The claimed project and the job that holds it.
    pub fn job(&self) -> Option<(i64, Job)> {
        self.lock().as_ref().map(|r| (r.group_id, r.job))
    }

    /// Keeps `k` for a stop. When the generation is already stopped (the run was just
    /// spawning) or is not the running one, `k` is killed at once.
    pub fn add_kill(&self, group_id: i64, k: KillHandle) {
        let kill_now = {
            let mut a = self.lock();
            match a.as_mut() {
                Some(r) if r.group_id == group_id => {
                    r.kills.push(k.clone());
                    r.stopped
                }
                _ => true,
            }
        };
        if kill_now {
            (self.kill)(&k);
        }
    }

    /// Marks the generation stopped by the user and kills every process of it, on a thread of
    /// its own, so the user's Stop returns at once whatever an `agy` run's TERM grace takes.
    /// false when none runs.
    pub fn stop(&self, group_id: i64) -> bool {
        self.mark_and_kill(Some(group_id), false)
    }

    /// Quitting Mezkaa: everything `stop` does to the running generation, whichever it is,
    /// plus the closing mark, so its pipeline stores "Mezkaa was closed" and tells nothing.
    /// It returns once every process has ended (the quit waits, one TERM grace at most).
    /// false when none runs.
    pub fn stop_for_quit(&self) -> bool {
        self.mark_and_kill(None, true)
    }

    /// Marks the running generation (only when it is `group_id`'s, if given) stopped, and
    /// closing when `closing`, then kills every process of it after the lock is let go, all at
    /// once (`engine::kill_each`), so several `agy` runs wait out one TERM grace together: for
    /// a quit before it returns, for the user's Stop on a thread of its own.
    fn mark_and_kill(&self, group_id: Option<i64>, closing: bool) -> bool {
        let kills = {
            let mut a = self.lock();
            match a.as_mut() {
                Some(r) if group_id.is_none_or(|g| g == r.group_id) => {
                    r.stopped = true;
                    r.closing |= closing;
                    r.kills.clone()
                }
                _ => return false,
            }
        };
        if closing {
            crate::engine::kill_each(&kills, &*self.kill);
        } else if !kills.is_empty() {
            let kill = self.kill.clone();
            std::thread::spawn(move || crate::engine::kill_each(&kills, &*kill));
        }
        true
    }

    pub fn stopped(&self, group_id: i64) -> bool {
        self.lock().as_ref().is_some_and(|r| r.group_id == group_id && r.stopped)
    }

    /// Whether a quit stopped `group_id`'s generation (`stop_for_quit`).
    pub fn closing(&self, group_id: i64) -> bool {
        self.lock().as_ref().is_some_and(|r| r.group_id == group_id && r.closing)
    }

    /// The running rows' latest display lines (row index, line), for a screen that opens mid-run.
    pub fn set_lines(&self, group_id: i64, lines: Vec<(usize, String)>) {
        if let Some(r) = self.lock().as_mut().filter(|r| r.group_id == group_id) {
            r.lines = lines;
        }
    }

    pub fn lines(&self, group_id: i64) -> Vec<(usize, String)> {
        self.lock().as_ref().filter(|r| r.group_id == group_id).map(|r| r.lines.clone()).unwrap_or_default()
    }
}

/// Why no other roadmap job can start while `project`'s `job` runs.
fn busy_text(project: &str, job: Job) -> String {
    match job {
        Job::Generation => format!("A roadmap is being generated for {project}. Wait for it or stop it."),
        Job::Tickets => format!("Tickets are being written for {project}. Wait for them or stop them."),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum RunFail {
    Stopped,
    Limit { text: String },
    Failed(String),
}

/// Which of the deps' runs `run_block_via` makes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Via {
    /// `RoadmapDeps::run`: a read-only run of `engine` in a component's checkout.
    Read,
    /// `RoadmapDeps::research`: the rival research on `engine`, Bahes (its row's engine too).
    Research,
}

/// One read-only run and its block: `run_block_via` with `Via::Read`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_block<T>(
    d: &dyn RoadmapDeps,
    reg: &Registry,
    group_id: i64,
    what: &str,
    engine: &str,
    cwd: &Path,
    prompt: &str,
    mins: u64,
    on_line: &mut dyn FnMut(&str),
    read: &dyn Fn(&Value) -> Result<T, String>,
) -> Result<T, RunFail> {
    run_block_via(Via::Read, d, reg, group_id, what, engine, cwd, prompt, mins, on_line, read)
}

/// One run and its block: the run (`via` picks the deps' method), `read_block`, then `read` on
/// the block; once more with `retry_line` when the run or the block failed. A kill handle goes
/// to the registry. `what` names the run in a failure (`"tidepool, Survey"`); `engine` reads its
/// usage limit.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_block_via<T>(
    via: Via,
    d: &dyn RoadmapDeps,
    reg: &Registry,
    group_id: i64,
    what: &str,
    engine: &str,
    cwd: &Path,
    prompt: &str,
    mins: u64,
    on_line: &mut dyn FnMut(&str),
    read: &dyn Fn(&Value) -> Result<T, String>,
) -> Result<T, RunFail> {
    let limits = RunLimits { timeout: Duration::from_secs(mins * 60), stall: Some(d.stall()) };
    let mut failure: Option<String> = None;
    for _ in 0..2 {
        if reg.stopped(group_id) {
            return Err(RunFail::Stopped);
        }
        let asked = match &failure {
            None => prompt.to_string(),
            Some(f) => format!("{prompt}\n\n{}", retry_line(f)),
        };
        let mut on_spawn = |k: KillHandle| reg.add_kill(group_id, k);
        let run = match via {
            Via::Read => d.run(engine, cwd, &asked, limits, &mut *on_line, &mut on_spawn),
            Via::Research => d.research(engine, cwd, &asked, limits, &mut *on_line, &mut on_spawn),
        };
        if run.exit == RunExit::Cancelled {
            return Err(RunFail::Stopped);
        }
        // A run that completed with a block that reads is kept, even when the user stopped
        // while it ended; anything else once stopped is `Stopped` and is not retried.
        if reg.stopped(group_id) {
            return match &run.exit {
                RunExit::Ok => read_block(&run.output).and_then(|v| read(&v)).map_err(|_| RunFail::Stopped),
                _ => Err(RunFail::Stopped),
            };
        }
        if let WorkerOutcome::RateLimited { resets_at } = classify(engine, &run.exit, &run.signals) {
            return Err(RunFail::Limit { text: limit_text(engine, &run, resets_at) });
        }
        let got = match &run.exit {
            RunExit::Ok => read_block(&run.output).and_then(|v| read(&v)),
            exit => Err(failure_words(exit, mins)),
        };
        match got {
            Ok(t) => return Ok(t),
            Err(f) => failure = Some(f),
        }
    }
    Err(RunFail::Failed(format!("{what}: {}", failure.unwrap_or_default())))
}

/// The last non-empty line of `t`, cleaned and cut to `WORDS_MAX`.
fn last_line(t: &str) -> String {
    t.lines().rev().map(str::trim).find(|l| !l.is_empty()).map(|l| clean(l, WORDS_MAX)).unwrap_or_default()
}

/// Why a run that did not end well failed, in words.
fn failure_words(exit: &RunExit, mins: u64) -> String {
    match exit {
        RunExit::TimedOut => format!("took longer than {mins} minutes"),
        RunExit::Stalled { silent_secs } => format!("went silent for {} minutes", ((silent_secs + 30) / 60).max(1)),
        RunExit::Unreachable { .. } => "could not reach its service".into(),
        RunExit::SpawnFailed(e) => {
            format!("could not start: {}", clean(&e.split_whitespace().collect::<Vec<_>>().join(" "), WORDS_MAX))
        }
        RunExit::Failed(t) => match last_line(t) {
            l if l.is_empty() => "it ended with an error".into(),
            l => l,
        },
        RunExit::Cancelled => "it was stopped".into(),
        RunExit::Ok => "it ended".into(),
    }
}

/// A usage limit in the engine's own words, with its reset time when the stream gave one.
fn limit_text(engine: &str, run: &EngineRun, resets_at: Option<u64>) -> String {
    let s = &run.signals;
    let about_limit = |m: &&String| {
        let m = m.to_lowercase();
        m.contains("limit") || m.contains("429")
    };
    let words = s
        .turn_failed
        .iter()
        .chain(s.error_messages.iter().rev())
        .find(about_limit)
        .or(s.final_text.as_ref())
        .map(|w| last_line(w))
        .filter(|w| !w.is_empty())
        .or_else(|| match &run.exit {
            RunExit::Failed(t) => Some(last_line(t)).filter(|w| !w.is_empty()),
            _ => None,
        });
    let mut text = match words {
        Some(w) => format!("{engine}: {w}"),
        None => format!("{engine} reached its usage limit"),
    };
    if let Some(t) = resets_at {
        text.push_str(&format!(" (resets at {})", local_hhmm(t)));
    }
    text
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Part {
    Survey,
    Lens(Lens),
}

impl Part {
    fn label(self) -> &'static str {
        match self {
            Part::Survey => "Survey",
            Part::Lens(l) => l.label(),
        }
    }
}

struct StudyJob {
    row: usize,
    comp: usize,
    part: Part,
    prompt: String,
}

enum Got {
    Survey(Survey, u32),
    Lens(Vec<Finding>, u32),
}

/// What a worker tells the stage's thread. A worker's lines all come before its `Done`.
enum Msg {
    Line(usize, String),
    Done(usize, Result<Got, RunFail>),
}

/// The generation a stage works for.
#[derive(Clone, Copy)]
struct Cx<'a> {
    d: &'a dyn RoadmapDeps,
    reg: &'a Registry,
    group_id: i64,
}

/// The running rows' latest display lines and their throttle: lines are reported at most once
/// every `PROGRESS_EVERY_MS`; `report`, which a row's change of state calls, always reports.
/// Every stage reports through one of these, on its own thread.
#[derive(Default)]
struct Reporter {
    lines: BTreeMap<usize, String>,
    last_report: Option<u64>,
    lines_waiting: bool,
}

impl Reporter {
    fn report(&mut self, cx: Cx, rows: &[Row]) {
        let lines: Vec<(usize, String)> = self.lines.iter().map(|(r, l)| (*r, l.clone())).collect();
        cx.reg.set_lines(cx.group_id, lines.clone());
        cx.d.progress(cx.group_id, rows, &lines);
        self.last_report = Some(cx.d.now_ms());
        self.lines_waiting = false;
    }

    fn report_lines(&mut self, cx: Cx, rows: &[Row]) {
        let now = cx.d.now_ms();
        if self.lines_waiting && self.last_report.is_none_or(|t| now.saturating_sub(t) >= PROGRESS_EVERY_MS) {
            self.report(cx, rows);
        }
    }

    fn line(&mut self, cx: Cx, rows: &[Row], row: usize, line: &str) {
        let l = clean(&line.replace('\n', " "), LINE_MAX);
        if !l.is_empty() {
            self.lines.insert(row, l);
            self.lines_waiting = true;
            self.report_lines(cx, rows);
        }
    }
}

/// The study's state, owned by the stage's own thread: the only writer of `generation.json`
/// and `studies.json` during the stage and the only caller of `progress`.
struct Owner<'a> {
    d: &'a dyn RoadmapDeps,
    reg: &'a Registry,
    group_id: i64,
    dir: PathBuf,
    g: &'a mut Generation,
    comps: Vec<Comp>,
    studies: Vec<ComponentStudy>,
    /// Each study row's component and part, by row index.
    parts: Vec<(usize, Part)>,
    /// Each component's lens rows.
    lens_rows: Vec<Vec<(Lens, usize)>>,
    /// The running rows' latest lines and their throttle.
    rep: Reporter,
    started: HashMap<usize, u64>,
    /// Why the stage ends: the first of a failed survey, a limit, a stop or a save error;
    /// nothing new starts once it is set.
    ending: Option<RunFail>,
    /// The study rows that got their result in this stage: done, or a lens given up after
    /// two failures. A row set `Failed` by a usage limit or a failed survey is not here.
    answered: HashSet<usize>,
    /// The first save of the store that failed in this stage; it ends the stage in any case.
    save_error: Option<String>,
}

impl Owner<'_> {
    fn end(&mut self, why: RunFail) {
        if self.ending.is_none() {
            self.ending = Some(why);
        }
    }

    /// Whether every part has its result, judged from this stage's rows: each study row is
    /// `Reused` or got its result in this stage (`answered`). A stale `Failed` lens carried
    /// over from the store has a `Waiting` row and does not count. A `Failed` survey row is
    /// never complete, so a failed survey still ends the stage in error; a lens row `Failed`
    /// by a usage limit stored nothing and does not count either.
    fn complete(&self) -> bool {
        (0..self.parts.len()).all(|row| self.g.rows[row].state == RowState::Reused || self.answered.contains(&row))
    }

    fn save_failed(&mut self, e: String) {
        if self.save_error.is_none() {
            self.save_error = Some(e.clone());
        }
        self.end(RunFail::Failed(e));
    }

    fn what(&self, row: usize) -> String {
        let (comp, part) = self.parts[row];
        format!("{}, {}", self.comps[comp].name, part.label())
    }

    fn report(&mut self) {
        let cx = Cx { d: self.d, reg: self.reg, group_id: self.group_id };
        self.rep.report(cx, &self.g.rows);
    }

    fn report_lines(&mut self) {
        let cx = Cx { d: self.d, reg: self.reg, group_id: self.group_id };
        self.rep.report_lines(cx, &self.g.rows);
    }

    fn line(&mut self, row: usize, line: &str) {
        let cx = Cx { d: self.d, reg: self.reg, group_id: self.group_id };
        self.rep.line(cx, &self.g.rows, row, line);
    }

    /// A row's change of state: saved and reported.
    fn set_row(&mut self, row: usize, state: RowState) {
        self.g.rows[row].state = state;
        if let Err(e) = store::save_generation(&self.dir, self.g) {
            self.save_failed(e);
        }
        self.report();
    }

    fn save_studies(&mut self) {
        if let Err(e) = store::save_studies(&self.dir, &self.studies) {
            self.save_failed(e);
        }
    }

    /// The jobs of `comp`'s lenses that have no result, once its survey is there.
    fn lens_jobs(&self, comp: usize) -> Vec<StudyJob> {
        let Some(survey) = self.studies[comp].survey.as_ref() else { return Vec::new() };
        self.lens_rows[comp]
            .iter()
            .filter(|(_, row)| self.g.rows[*row].state == RowState::Waiting)
            .map(|&(l, row)| StudyJob {
                row,
                comp,
                part: Part::Lens(l),
                prompt: crate::roadmap_prompt::lens(l, &self.comps[comp].name, survey),
            })
            .collect()
    }

    /// A run that failed for good: a lens is stored as failed and the stage goes on; a survey
    /// ends the stage.
    fn failed(&mut self, row: usize, why: String) {
        let (comp, part) = self.parts[row];
        match part {
            Part::Lens(l) => {
                self.studies[comp].lenses.insert(l, LensResult::Failed { reason: why.clone() });
                self.answered.insert(row);
                self.save_studies();
                self.set_row(row, RowState::Failed { reason: why });
            }
            Part::Survey => {
                self.set_row(row, RowState::Failed { reason: why.clone() });
                self.end(RunFail::Failed(why));
            }
        }
    }

    fn done(&mut self, row: usize, got: Result<Got, RunFail>, queue: &mut VecDeque<StudyJob>) {
        let now = self.d.now_ms();
        let secs = self.started.remove(&row).map_or(0, |t| now.saturating_sub(t) / 1000);
        self.rep.lines.remove(&row);
        let (comp, part) = self.parts[row];
        match (part, got) {
            (Part::Survey, Ok(Got::Survey(s, dropped))) => {
                self.studies[comp].survey = Some(s);
                self.studies[comp].survey_dropped = dropped;
                self.answered.insert(row);
                self.save_studies();
                self.set_row(row, RowState::Done { secs });
                queue.extend(self.lens_jobs(comp));
            }
            (Part::Lens(l), Ok(Got::Lens(findings, dropped))) => {
                self.studies[comp].lenses.insert(l, LensResult::Done { findings, dropped });
                self.answered.insert(row);
                self.save_studies();
                self.set_row(row, RowState::Done { secs });
            }
            (_, Ok(_)) => {
                let why = format!("{}: {BROKE}", self.what(row));
                self.failed(row, why);
            }
            (_, Err(RunFail::Failed(why))) => self.failed(row, why),
            (_, Err(RunFail::Stopped)) => {
                self.set_row(row, RowState::Waiting);
                self.end(RunFail::Stopped);
            }
            (_, Err(RunFail::Limit { text })) => {
                self.set_row(row, RowState::Failed { reason: text.clone() });
                self.end(RunFail::Limit { text });
            }
        }
    }
}

/// One study run on a worker thread. A panic inside is caught here and becomes the run's
/// failure, so the stage always hears of every run it started.
#[allow(clippy::too_many_arguments)]
fn work(d: &dyn RoadmapDeps, reg: &Registry, group_id: i64, engine: &str, comp: &Comp, what: &str, job: StudyJob, tx: &Sender<Msg>) {
    let row = job.row;
    let got = catch_unwind(AssertUnwindSafe(|| {
        let mut on_line = |l: &str| {
            let _ = tx.send(Msg::Line(row, l.to_string()));
        };
        let exists = |p: &Path| d.exists(p);
        let root = comp.root.as_path();
        match job.part {
            Part::Survey => {
                let read = |v: &Value| read_survey(v, root, &exists);
                run_block(d, reg, group_id, what, engine, root, &job.prompt, STUDY_RUN_MINS, &mut on_line, &read)
                    .map(|(s, n)| Got::Survey(s, n))
            }
            Part::Lens(l) => {
                let read = |v: &Value| read_findings(v, l, &comp.name, root, &exists);
                run_block(d, reg, group_id, what, engine, root, &job.prompt, STUDY_RUN_MINS, &mut on_line, &read)
                    .map(|(f, n)| Got::Lens(f, n))
            }
        }
    }))
    .unwrap_or_else(|_| Err(RunFail::Failed(format!("{what}: {BROKE}"))));
    let _ = tx.send(Msg::Done(row, got));
}

/// Stage 1 for every component: reuses what the store has for the same commit, runs the rest
/// (the survey first, then the lenses, `at_once` runs at a time), saves each result as it
/// arrives. `Err` when a survey failed, the user stopped, or an engine reached its limit.
///
/// The calling thread owns the stage: it starts the workers, receives their lines and results
/// over a channel, stores each result and reports. A worker holds no lock while its run goes;
/// the stage returns only after every worker it started has ended. A save of the store that
/// failed ends the stage with its words, whatever else happened. Otherwise a study with every
/// part done (`Owner::complete`) is `Ok`, even when the user stopped in its last moment. With
/// parts missing, the user's Stop wins over any other ending; otherwise the first ending wins.
///
/// On `Err` the caller must treat `g` as spent: its rows may already have been replaced and
/// saved. Load the generation again from the store.
pub(crate) fn study(
    d: &dyn RoadmapDeps,
    reg: &Registry,
    group_id: i64,
    g: &mut Generation,
) -> Result<Vec<ComponentStudy>, RunFail> {
    let dir = d.store_dir(group_id).map_err(RunFail::Failed)?;
    let stored = store::load_studies(&dir).map_err(RunFail::Failed)?;
    let comps = d.components(group_id).map_err(RunFail::Failed)?;
    if comps.is_empty() {
        return Err(RunFail::Failed(NO_COMPONENT.into()));
    }
    let engine = d.engines(group_id).map_err(RunFail::Failed)?.bahes;
    let mut lenses: Vec<Lens> = Vec::new();
    for l in &g.lenses {
        if !lenses.contains(l) {
            lenses.push(*l);
        }
    }

    // The rows first: per component its survey, then its lenses; a part is reused when the
    // stored study is of the same commit and that part is done.
    let mut studies = Vec::new();
    let mut rows = Vec::new();
    let mut parts = Vec::new();
    let mut lens_rows = Vec::new();
    let mut survey_rows = Vec::new();
    for (i, c) in comps.iter().enumerate() {
        let root = c.root.to_string_lossy().into_owned();
        let head = d.head(&c.root);
        if !d.has_code(&c.root) {
            // No survey and no lens: its understanding comes from the idea brief.
            survey_rows.push(None);
            lens_rows.push(Vec::new());
            studies.push(ComponentStudy::no_code(&c.name, &root, head));
            continue;
        }
        let same = |s: &&ComponentStudy| {
            s.component == c.name && s.root == root && head.is_some() && s.commit == head && !s.is_no_code()
        };
        let mut s = match stored.iter().find(same) {
            Some(s) => s.clone(),
            None => ComponentStudy {
                component: c.name.clone(),
                root: root.clone(),
                commit: head.clone(),
                survey: None,
                survey_dropped: 0,
                lenses: BTreeMap::new(),
            },
        };
        if s.survey.is_none() {
            s.lenses.clear();
        }
        s.lenses.retain(|l, _| lenses.contains(l));
        let row = |label: &str, reused: bool| Row {
            stage: Stage::Study,
            component: c.name.clone(),
            label: label.to_string(),
            engine: engine.clone(),
            state: if reused { RowState::Reused } else { RowState::Waiting },
        };
        survey_rows.push(Some(rows.len()));
        parts.push((i, Part::Survey));
        rows.push(row(Part::Survey.label(), s.survey.is_some()));
        let mut mine = Vec::new();
        for &l in &lenses {
            mine.push((l, rows.len()));
            parts.push((i, Part::Lens(l)));
            rows.push(row(l.label(), matches!(s.lenses.get(&l), Some(LensResult::Done { .. }))));
        }
        lens_rows.push(mine);
        studies.push(s);
    }
    let later: Vec<Row> = g.rows.drain(..).filter(|r| r.stage != Stage::Study).collect();
    g.rows = rows;
    g.rows.extend(later);
    // What was dropped (lenses not chosen, components that left, a changed commit's results)
    // leaves the file now, before any run, so studies.json never shows what the rows do not.
    store::save_studies(&dir, &studies).map_err(RunFail::Failed)?;
    store::save_generation(&dir, g).map_err(RunFail::Failed)?;

    let mut o = Owner {
        d,
        reg,
        group_id,
        dir,
        g,
        comps,
        studies,
        parts,
        lens_rows,
        rep: Reporter::default(),
        started: HashMap::new(),
        ending: None,
        answered: HashSet::new(),
        save_error: None,
    };
    o.report();
    let mut queue: VecDeque<StudyJob> = VecDeque::new();
    for (i, row) in survey_rows.iter().enumerate() {
        let Some(row) = *row else { continue };
        if o.g.rows[row].state == RowState::Waiting {
            let c = &o.comps[i];
            let prompt = crate::roadmap_prompt::survey(&c.name, d.brief(&c.root).as_deref());
            queue.push_back(StudyJob { row, comp: i, part: Part::Survey, prompt });
        } else {
            queue.extend(o.lens_jobs(i));
        }
    }

    let at_once = d.at_once().max(1);
    let (tx, rx) = mpsc::channel::<Msg>();
    std::thread::scope(|sc| {
        let mut in_flight = 0usize;
        loop {
            while in_flight < at_once && o.ending.is_none() && !reg.stopped(group_id) {
                let Some(job) = queue.pop_front() else { break };
                o.started.insert(job.row, d.now_ms());
                o.set_row(job.row, RowState::Running);
                let (tx, engine) = (tx.clone(), engine.clone());
                let (comp, what) = (o.comps[job.comp].clone(), o.what(job.row));
                sc.spawn(move || work(d, reg, group_id, &engine, &comp, &what, job, &tx));
                in_flight += 1;
            }
            if in_flight == 0 {
                break;
            }
            match rx.recv_timeout(TICK) {
                Ok(Msg::Line(row, l)) => o.line(row, &l),
                Ok(Msg::Done(row, got)) => {
                    in_flight -= 1;
                    o.done(row, got, &mut queue);
                }
                Err(RecvTimeoutError::Timeout) => o.report_lines(),
                // Not while this thread holds `tx`; the scope still waits for every worker.
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    });

    // A store that could not be written ends the stage with its words, complete or not.
    if let Some(e) = o.save_error.take() {
        return Err(RunFail::Failed(e));
    }
    // Every part has a result: the study is finished, also when the user stopped in its last
    // moment (the next run refuses to start, so the stop is not lost).
    if o.complete() {
        assign_ids(&mut o.studies);
        store::save_studies(&o.dir, &o.studies).map_err(RunFail::Failed)?;
        return Ok(o.studies);
    }
    if reg.stopped(group_id) {
        return Err(RunFail::Stopped);
    }
    Err(o.ending.take().unwrap_or_else(|| RunFail::Failed("the study ended with parts missing".into())))
}

// ---- stages 2 and 3, Start, Continue, Stop, Start over, the launch pass ----

/// A generation's start refused because Bahes's engine cannot make a roadmap run (ticket
/// writing keeps `NO_ENGINE`).
pub const NO_BAHES: &str = "Bahes's engine cannot read a project.";
pub const NO_ENGINE: &str = "The Orchestrator's engine cannot study a project. Pick Claude or Codex for the Orchestrator in Settings → General → Engine roles.";
/// The longest direction, in characters.
pub const DIRECTION_MAX: usize = 2000;
const LONG_DIRECTION: &str = "Keep the direction under 2,000 characters.";
const NO_LENS: &str = "Tick at least one lens.";
/// A project with neither code nor an idea brief has nothing to build a roadmap from.
pub(crate) const NO_CODE_NO_IDEA: &str =
    "This project has no code and no idea brief yet. Brainstorm it in Chat: type $project-start, and finish with $project-end.";
pub(crate) const NOTHING_TO_CONTINUE: &str = "There is nothing to continue.";
pub(crate) const STOP_FIRST: &str = "Stop it first.";
pub(crate) const STOPPED_BY_YOU: &str = "Stopped by you";
pub(crate) const CLOSED: &str = "Mezkaa was closed";
/// The stop a panic on the pipeline's thread leaves.
const BROKE_GEN: &str = "Mezkaa hit an error of its own while generating. Continue runs what is missing.";
pub(crate) const CANNOT_CHALLENGE: &str = "Naqed's engine cannot read a project";
/// The reason an unused finding gets when the draft's prompt had no room for it.
const NOT_SHOWN: &str = "Not shown to the draft: the study found more than one run can read.";
const UNDERSTANDING: &str = "Understanding";
const DRAFT: &str = "Draft";
const CHALLENGE: &str = "Naqed's challenge";
/// The challenge row's label in a generation stored before Naqed; a Continue renames it.
const OLD_CHALLENGE: &str = "Munazir's challenge";
const RULING: &str = "Ruling";
/// The rival research's row.
pub const RESEARCH: &str = "Rival research";
/// The stop of a pipeline whose generation is not the running one it was started for.
const GENERATION_GONE: &str = "The generation was removed. Start again.";

/// What a job's thread holds until it ends, after its claim is let go: the caller's busy-line
/// guard. A refusal before the thread starts drops it at once.
pub type Keep = Box<dyn Send>;

/// `t` as a `Keep` that goes back through the returned end when it is dropped while that end
/// lives, and drops where it is once that end is gone. A command takes the edit lock in a block,
/// starts the job with the `Keep`, and drops the end after the block: a refused start's guard
/// then drops after the edit lock is let go (spec §4.1: the busy tracker adds no lock edge),
/// and an accepted job's thread drops it when the job ends.
pub fn hand_back<T: Send + 'static>(t: T) -> (Keep, mpsc::Receiver<T>) {
    let (tx, rx) = mpsc::channel();
    (Box::new(HandBack(Some(t), tx)), rx)
}

struct HandBack<T: Send>(Option<T>, Sender<T>);

impl<T: Send> Drop for HandBack<T> {
    fn drop(&mut self) {
        if let Some(t) = self.0.take() {
            // With the end gone, `send` gives `t` back in its error, which drops here.
            let _ = self.1.send(t);
        }
    }
}

/// Every component has no code and no idea file: nothing to read.
pub(crate) fn no_code_no_idea(d: &dyn RoadmapDeps, comps: &[Comp]) -> bool {
    comps.iter().all(|c| !d.has_code(&c.root) && d.idea_docs(&c.name, &c.root).is_empty())
}

/// The idea files of every component, in the components' order.
fn ideas_of(d: &dyn RoadmapDeps, comps: &[Comp]) -> Vec<IdeaDoc> {
    comps.iter().flat_map(|c| d.idea_docs(&c.name, &c.root)).collect()
}

/// "Generate roadmap" and "Generate again": validates, claims the registry, stores a fresh
/// generation (with the rival research when `research`) and starts the pipeline's thread, which
/// holds `keep`.
pub fn start(
    d: Arc<dyn RoadmapDeps>,
    reg: Registry,
    group_id: i64,
    direction: String,
    lenses: Vec<Lens>,
    research: bool,
    keep: Keep,
) -> Result<(), String> {
    start_kept(d, reg, group_id, direction, lenses, research, keep).map(drop)
}

/// `start`, with the pipeline's thread's handle (tests join it).
#[cfg_attr(not(test), allow(dead_code))] // the tests' and the live harness's entry
pub(crate) fn start_thread(
    d: Arc<dyn RoadmapDeps>,
    reg: Registry,
    group_id: i64,
    direction: String,
    lenses: Vec<Lens>,
    research: bool,
) -> Result<JoinHandle<()>, String> {
    start_kept(d, reg, group_id, direction, lenses, research, Box::new(()))
}

fn start_kept(
    d: Arc<dyn RoadmapDeps>,
    reg: Registry,
    group_id: i64,
    direction: String,
    lenses: Vec<Lens>,
    research: bool,
    keep: Keep,
) -> Result<JoinHandle<()>, String> {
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
    if no_code_no_idea(&*d, &comps) {
        return Err(NO_CODE_NO_IDEA.into());
    }
    if direction.chars().count() > DIRECTION_MAX {
        return Err(LONG_DIRECTION.into());
    }
    if lenses.is_empty() {
        return Err(NO_LENS.into());
    }
    let bahes = d.engines(group_id)?.bahes;
    if d.can_study(&bahes).is_err() {
        return Err(NO_BAHES.into());
    }
    // Every store file must read before anything overwrites one (a broken file stays until
    // "Start over").
    let dir = d.store_dir(group_id)?;
    load_all(&dir)?;
    reg.claim(group_id, &d.project_name(group_id))?;
    // Nothing of an older generation is kept but the studies (studies.json) and the roadmap;
    // the research runs again. Its row shows from the start; the other later rows come as
    // their stages begin (`Pipe::row` keeps the stages' order).
    let rows = if research {
        vec![Row {
            stage: Stage::Research,
            component: String::new(),
            label: RESEARCH.into(),
            engine: bahes,
            state: RowState::Waiting,
        }]
    } else {
        Vec::new()
    };
    let g = Generation {
        status: Status::Running,
        direction: clean(&direction, DIRECTION_MAX),
        lenses,
        rows,
        research,
        started_ms: d.now_ms(),
        ..Generation::default()
    };
    if let Err(e) = store::save_generation(&dir, &g) {
        reg.release(group_id);
        return Err(e);
    }
    d.changed(group_id);
    launch(d, reg, group_id, keep)
}

/// Why "Generate" refuses a component whose checkout is not there.
pub(crate) fn folder_gone(c: &Comp) -> String {
    format!("{}'s folder is gone: {}", c.name, c.root.display())
}

/// "Continue": after a stop (runs what has no stored result) and at the first stop (starts
/// stage 3). The pipeline's thread holds `keep`.
pub fn resume(d: Arc<dyn RoadmapDeps>, reg: Registry, group_id: i64, keep: Keep) -> Result<(), String> {
    resume_kept(d, reg, group_id, keep).map(drop)
}

/// `resume`, with the pipeline's thread's handle (tests join it).
#[cfg_attr(not(test), allow(dead_code))] // the tests' and the live harness's entry
pub(crate) fn resume_thread(d: Arc<dyn RoadmapDeps>, reg: Registry, group_id: i64) -> Result<JoinHandle<()>, String> {
    resume_kept(d, reg, group_id, Box::new(()))
}

/// The claim comes first and the state is read under it, so of two quick Continues one runs
/// and the other is refused.
fn resume_kept(d: Arc<dyn RoadmapDeps>, reg: Registry, group_id: i64, keep: Keep) -> Result<JoinHandle<()>, String> {
    // The data folder holds the rival research's folder, which a Continue may need.
    if d.base_dir().as_os_str().is_empty() {
        return Err(NO_DATA_DIR.into());
    }
    let dir = d.store_dir(group_id)?;
    reg.claim(group_id, &d.project_name(group_id))?;
    let claimed = || -> Result<(), String> {
        let mut g = load_all(&dir)?;
        if matches!(g.status, Status::None | Status::Done) {
            return Err(NOTHING_TO_CONTINUE.into());
        }
        if g.status == Status::WaitsUnderstanding {
            g.understood = true;
        }
        g.status = Status::Running;
        store::save_generation(&dir, &g)
    };
    if let Err(e) = claimed() {
        reg.release(group_id);
        return Err(e);
    }
    d.changed(group_id);
    launch(d, reg, group_id, keep)
}

/// The user's Stop: every process of the running generation ends; its thread stores the stop.
/// Nothing changes when nothing runs, the first stop included.
pub fn stop(_d: &dyn RoadmapDeps, reg: &Registry, group_id: i64) {
    reg.stop(group_id);
}

/// Why "Start over" refuses now: the project's generation runs (`STOP_FIRST`), or its ticket
/// writing does (the writing's busy text: the writing reads the studies).
pub fn start_over_refusal(reg: &Registry, group_id: i64) -> Option<String> {
    match reg.job() {
        Some((g, Job::Generation)) if g == group_id => Some(STOP_FIRST.into()),
        Some((g, Job::Tickets)) if g == group_id => reg.refusal().or_else(|| Some(STOP_FIRST.into())),
        _ => None,
    }
}

/// "Start over": forgets the generation and the studies, never the roadmap or the writing.
pub fn start_over(d: &dyn RoadmapDeps, reg: &Registry, group_id: i64) -> Result<(), String> {
    if let Some(why) = start_over_refusal(reg, group_id) {
        return Err(why);
    }
    store::forget_generation(&d.store_dir(group_id)?)
}

/// At launch: every generation the store shows as running becomes stopped. No notice. A
/// project whose store folder does not resolve (`RoadmapDeps::store_dir`) is skipped.
pub fn at_launch(d: &dyn RoadmapDeps, group_ids: &[i64]) {
    for &id in group_ids {
        let Ok(dir) = d.store_dir(id) else { continue };
        if let Ok(mut g) = store::load_generation(&dir) {
            if g.status == Status::Running {
                stopped_as(&mut g, CLOSED.into(), false);
                if let Err(e) = store::save_generation(&dir, &g) {
                    eprintln!("[mezkaa] roadmap: {e}");
                }
            }
        }
    }
}

/// The three store files, all read; the generation.
fn load_all(dir: &Path) -> Result<Generation, String> {
    let g = store::load_generation(dir)?;
    store::load_studies(dir)?;
    store::load_roadmap(dir)?;
    Ok(g)
}

/// `g` stopped with `reason`; a row left running shows as waiting.
fn stopped_as(g: &mut Generation, reason: String, by_user: bool) {
    g.status = Status::Stopped { reason, by_user };
    for r in &mut g.rows {
        if r.state == RowState::Running {
            r.state = RowState::Waiting;
        }
    }
}

/// Stores the stop in `generation.json`, read fresh: a stage that ended in error may have left
/// its own copy behind. A file that does not read is left as it is.
fn write_stop(cx: Cx, reason: &str, by_user: bool) {
    let saved = cx.d.store_dir(cx.group_id).and_then(|dir| {
        let mut g = store::load_generation(&dir)?;
        stopped_as(&mut g, reason.to_string(), by_user);
        store::save_generation(&dir, &g)
    });
    if let Err(e) = saved {
        eprintln!("[mezkaa] roadmap: the stop could not be stored: {e}");
    }
}

/// Starts the pipeline's thread, which owns the claim from here on and holds `keep` until it
/// ends, past the claim's release (a panic included). When no thread can be made, the stop is
/// stored and the claim let go.
fn launch(d: Arc<dyn RoadmapDeps>, reg: Registry, group_id: i64, keep: Keep) -> Result<JoinHandle<()>, String> {
    let (d2, reg2) = (d.clone(), reg.clone());
    std::thread::Builder::new()
        .name(format!("roadmap-{group_id}"))
        .spawn(move || {
            let _keep = keep;
            pipeline(&*d2, &reg2, group_id)
        })
        .map_err(|e| {
            let why = format!("Mezkaa could not start the generation: {e}");
            write_stop(Cx { d: &*d, reg: &reg, group_id }, &why, false);
            reg.release(group_id);
            d.changed(group_id);
            why
        })
}

/// Lets the claim go and says the generation changed, on every way out of the pipeline,
/// a panic included.
struct Release<'a>(Cx<'a>);

impl Drop for Release<'_> {
    fn drop(&mut self) {
        self.0.reg.release(self.0.group_id);
        self.0.d.changed(self.0.group_id);
    }
}

/// The pipeline's body, from the stored state to the next stop: the study, then the
/// understanding and the first stop, or (once the first stop is passed) the features. Each
/// part with a stored result is reused. Every ending is stored as the generation's status; a
/// stop that is not the user's is told. A quit (`Registry::stop_for_quit`) wins over every
/// ending but a finished one: it is stored as `at_launch` stores it, "Mezkaa was closed", not
/// the user's, and told to no one (spec §6.6). The claim is released on every way out.
pub(crate) fn pipeline(d: &dyn RoadmapDeps, reg: &Registry, group_id: i64) {
    let cx = Cx { d, reg, group_id };
    let _release = Release(cx);
    let end = catch_unwind(AssertUnwindSafe(|| stages(cx))).unwrap_or_else(|_| Err(RunFail::Failed(BROKE_GEN.into())));
    let (reason, by_user) = match end {
        Ok(()) => return,
        Err(_) if reg.closing(group_id) => {
            write_stop(cx, CLOSED, false);
            return;
        }
        Err(RunFail::Stopped) => (STOPPED_BY_YOU.to_string(), true),
        Err(RunFail::Limit { text }) => (text, false),
        Err(RunFail::Failed(why)) => (why, false),
    };
    write_stop(cx, &reason, by_user);
    if !by_user {
        d.tell(group_id, Told::Stopped { reason });
    }
}

fn stages(cx: Cx) -> Result<(), RunFail> {
    let d = cx.d;
    let dir = d.store_dir(cx.group_id).map_err(RunFail::Failed)?;
    let mut g = store::load_generation(&dir).map_err(RunFail::Failed)?;
    // `start` and `resume` stored it running; anything else ("Start over" removed it in
    // between) is not this pipeline's generation, and nothing runs for it.
    if g.status != Status::Running {
        return Err(RunFail::Failed(GENERATION_GONE.into()));
    }
    // On `Err` `g` is spent; `pipeline` stores the stop on the generation read fresh.
    let studies = study(d, cx.reg, cx.group_id, &mut g)?;
    // A part of the study that ran in this call (a new commit, a lens given up) gave new
    // findings and ids: a stored draft or challenge may name findings that are no longer the
    // same, so stage 3 starts again.
    let studied_again = g.rows.iter().any(|r| r.stage == Stage::Study && r.state != RowState::Reused);
    if studied_again && (g.draft.is_some() || g.challenge.is_some() || g.challenge_failed.is_some()) {
        g.draft = None;
        g.challenge = None;
        g.challenge_failed = None;
        for r in g.rows.iter_mut().filter(|r| r.stage == Stage::Features) {
            r.state = RowState::Waiting;
        }
        store::save_generation(&dir, &g).map_err(RunFail::Failed)?;
    }
    let comps = d.components(cx.group_id).map_err(RunFail::Failed)?;
    let Some(first) = comps.first() else { return Err(RunFail::Failed(NO_COMPONENT.into())) };
    let RoadmapEngines { bahes, naqed, .. } = d.engines(cx.group_id).map_err(RunFail::Failed)?;
    let mut p = Pipe { cx, dir, g, rep: Reporter::default() };
    if !p.g.understood {
        return p.understanding(&studies, &first.root, &bahes);
    }
    if p.g.research {
        p.research(&bahes)?;
    }
    p.features(&studies, &comps, &bahes, &naqed)
}

/// The notes a study leaves on the roadmap: a lens that did not finish, entries dropped.
fn study_notes(studies: &[ComponentStudy]) -> Vec<Note> {
    let mut notes = Vec::new();
    let mut dropped: u32 = 0;
    for s in studies {
        dropped = dropped.saturating_add(s.survey_dropped);
        for (lens, r) in &s.lenses {
            match r {
                LensResult::Failed { .. } => notes.push(Note::LensFailed { lens: *lens, component: s.component.clone() }),
                LensResult::Done { dropped: n, .. } => dropped = dropped.saturating_add(*n),
            }
        }
    }
    if dropped > 0 {
        notes.push(Note::FindingsLeftOut { count: dropped });
    }
    notes
}

/// The notes the rival research leaves on the roadmap: given up, no rival found, points
/// whose links did not check. None when it was not run.
fn research_notes(failed: Option<&str>, found: Option<&Research>) -> Vec<Note> {
    let mut notes = Vec::new();
    if let Some(why) = failed {
        notes.push(Note::ResearchFailed { reason: why.to_string() });
    }
    if let Some(r) = found {
        if r.rivals.is_empty() {
            notes.push(Note::NoRivals);
        }
        if r.dropped > 0 {
            notes.push(Note::PointsLeftOut { count: r.dropped });
        }
    }
    notes
}

/// `p` made an empty folder: whatever is there (a file, a folder, a link, which is removed and
/// never followed) goes first.
fn empty_folder(p: &Path) -> std::io::Result<()> {
    match p.symlink_metadata() {
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(p)?,
        Ok(_) => std::fs::remove_file(p)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    std::fs::create_dir_all(p)
}

/// `d` with every finding of `unshown` that it neither uses nor explains put in its `unused`
/// with `NOT_SHOWN`: the draft's prompt had no room for it, so it is no failure of the draft,
/// needs no ruling, and the user is told why it is unused.
fn explain_unshown(mut d: Draft, unshown: &[String]) -> Draft {
    for id in unshown {
        let used = d.features.iter().any(|f| f.evidence.iter().any(|e| matches!(e, Evidence::Finding { id: x, .. } if x == id)));
        if !used && !d.unused.iter().any(|(u, _)| u == id) {
            d.unused.push((id.clone(), NOT_SHOWN.to_string()));
        }
    }
    d
}

/// A stored result read back; `None` (run again) when there is none or it no longer reads.
fn stored_as<T: serde::de::DeserializeOwned>(v: &Option<Value>) -> Option<T> {
    v.clone().and_then(|v| serde_json::from_value(v).ok())
}

fn to_stored<T: serde::Serialize>(t: &T) -> Result<Value, RunFail> {
    serde_json::to_value(t).map_err(|e| RunFail::Failed(format!("generation.json could not be saved: {e}")))
}

/// Stages 2 and 3, on the pipeline's thread: the only writer of `generation.json` and
/// `roadmap.json` until it returns.
struct Pipe<'a> {
    cx: Cx<'a>,
    dir: PathBuf,
    g: Generation,
    rep: Reporter,
}

impl Pipe<'_> {
    fn save(&self) -> Result<(), RunFail> {
        store::save_generation(&self.dir, &self.g).map_err(RunFail::Failed)
    }

    fn report(&mut self) {
        self.rep.report(self.cx, &self.g.rows);
    }

    /// The row of `label`; when this generation has none yet, a new one after every row of its
    /// own or an earlier stage (before the research row `start` made, for the understanding).
    fn row(&mut self, stage: Stage, label: &str, engine: &str) -> usize {
        if let Some(i) = self.g.rows.iter().position(|r| r.stage == stage && r.label == label) {
            self.g.rows[i].engine = engine.to_string();
            return i;
        }
        let at = self.g.rows.iter().position(|r| r.stage > stage).unwrap_or(self.g.rows.len());
        self.g.rows.insert(
            at,
            Row { stage, component: String::new(), label: label.to_string(), engine: engine.to_string(), state: RowState::Waiting },
        );
        at
    }

    /// A row's change of state: saved and reported.
    fn set_row(&mut self, row: usize, state: RowState) -> Result<(), RunFail> {
        self.g.rows[row].state = state;
        let saved = self.save();
        self.report();
        saved
    }

    /// The row of a run that ended without a result, then that ending.
    fn ended(&mut self, row: usize, e: RunFail) -> RunFail {
        let state = match &e {
            RunFail::Stopped => RowState::Waiting,
            RunFail::Limit { text } => RowState::Failed { reason: text.clone() },
            RunFail::Failed(why) => RowState::Failed { reason: why.clone() },
        };
        let _ = self.set_row(row, state);
        e
    }

    /// One read-only run of `row`: `run_via` with `Via::Read`.
    fn run<T>(
        &mut self,
        row: usize,
        engine: &str,
        cwd: &Path,
        prompt: &str,
        read: &dyn Fn(&Value) -> Result<T, String>,
    ) -> Result<(T, u64), RunFail> {
        self.run_via(Via::Read, row, engine, cwd, prompt, read)
    }

    /// One run of `row` (its label names it in a failure), its lines reported as the study's
    /// are; the result and the seconds it took. The row is left `Running`: the caller stores
    /// the result and the row's end together, or calls `ended`.
    fn run_via<T>(
        &mut self,
        via: Via,
        row: usize,
        engine: &str,
        cwd: &Path,
        prompt: &str,
        read: &dyn Fn(&Value) -> Result<T, String>,
    ) -> Result<(T, u64), RunFail> {
        let cx = self.cx;
        let started = cx.d.now_ms();
        self.set_row(row, RowState::Running)?;
        let what = self.g.rows[row].label.clone();
        let got = {
            let (rows, rep) = (&self.g.rows, &mut self.rep);
            let mut on_line = |l: &str| rep.line(cx, rows, row, l);
            run_block_via(via, cx.d, cx.reg, cx.group_id, &what, engine, cwd, prompt, OTHER_RUN_MINS, &mut on_line, read)
        };
        self.rep.lines.remove(&row);
        match got {
            Ok(t) => Ok((t, cx.d.now_ms().saturating_sub(started) / 1000)),
            Err(e) => Err(self.ended(row, e)),
        }
    }

    /// Stage 2: one run, merged with the stored understanding (the user's lines and answers
    /// survive), saved into `roadmap.json`; then the first stop, told once.
    fn understanding(&mut self, studies: &[ComponentStudy], cwd: &Path, engine: &str) -> Result<(), RunFail> {
        let (d, gid) = (self.cx.d, self.cx.group_id);
        let row = self.row(Stage::Understanding, UNDERSTANDING, engine);
        let mut r = store::load_roadmap(&self.dir).map_err(RunFail::Failed)?;
        let tickets = d.tickets(gid).map_err(RunFail::Failed)?;
        let project = d.project_name(gid);
        let direction = self.g.direction.clone();
        let ideas = ideas_of(d, &d.components(gid).map_err(RunFail::Failed)?);
        let prompt = crate::roadmap_prompt::understanding(&UnderstandingIn {
            project: &project,
            studies,
            direction: &direction,
            tickets: &tickets,
            fixed: r.understanding.as_ref(),
            ideas: &ideas,
        });
        let (new, secs) = self.run(row, engine, cwd, &prompt, &read_understanding)?;
        r.understanding = Some(match &r.understanding {
            Some(old) => merge_understanding(old, new),
            None => new,
        });
        if let Err(e) = store::save_roadmap(&self.dir, &r) {
            return Err(self.ended(row, RunFail::Failed(e)));
        }
        self.g.status = Status::WaitsUnderstanding;
        self.set_row(row, RowState::Done { secs })?;
        d.tell(gid, Told::Understanding);
        Ok(())
    }

    /// The rival research (rival research spec §6), after the first stop: one run in the
    /// project's research folder in app data (`roadmap_store::research_dir`; its row names
    /// Bahes, `bahes`; `RoadmapDeps::research` makes it), emptied first, shown only the project's name, the
    /// understanding as the user left it and the direction. A stored result or failure is
    /// reused (a failure is not retried, as a failed challenge is not). Given up after its
    /// retry, it is stored as failed and the generation goes on (the lens rule); a usage limit,
    /// a stop or a store error ends the generation and stores nothing.
    fn research(&mut self, bahes: &str) -> Result<(), RunFail> {
        let (d, gid) = (self.cx.d, self.cx.group_id);
        let row = self.row(Stage::Research, RESEARCH, bahes);
        if stored_as::<Research>(&self.g.research_result).is_some() {
            return self.set_row(row, RowState::Reused);
        }
        if let Some(why) = self.g.research_failed.clone() {
            return self.set_row(row, RowState::Failed { reason: why });
        }
        // Read fresh: the user corrected the understanding at the first stop.
        let understanding = store::load_roadmap(&self.dir).map_err(RunFail::Failed)?.understanding.unwrap_or_default();
        let project = d.project_name(gid);
        let direction = self.g.direction.clone();
        let prompt = crate::roadmap_prompt::research(&ResearchIn { project: &project, understanding: &understanding, direction: &direction, engine: bahes });
        // In the app's data folder, never the store's (inside a checkout) and never a relative path.
        let base = d.base_dir();
        if base.as_os_str().is_empty() {
            return Err(self.ended(row, RunFail::Failed(format!("{RESEARCH}: {NO_DATA_DIR}"))));
        }
        let cwd = store::research_dir(&base, gid);
        if let Err(e) = empty_folder(&cwd) {
            return Err(self.ended(row, RunFail::Failed(format!("{RESEARCH}: its folder could not be emptied: {e}"))));
        }
        match self.run_via(Via::Research, row, bahes, &cwd, &prompt, &read_research) {
            Ok((found, secs)) => {
                self.g.research_result = Some(to_stored(&found)?);
                self.set_row(row, RowState::Done { secs })
            }
            // Given up: stored with the run's own words only, since the note and the prompt
            // line already say "Rival research did not finish"; the generation goes on.
            Err(RunFail::Failed(why)) => {
                let words = why.strip_prefix(&format!("{RESEARCH}: ")).unwrap_or(&why).to_string();
                self.g.research_failed = Some(words.clone());
                self.set_row(row, RowState::Failed { reason: words })
            }
            Err(e) => Err(e),
        }
    }

    /// Stage 3: Bahes's draft, Naqed's challenge, Bahes's ruling when one is needed, the
    /// checks, and the settled features into the roadmap. A finished run's result is stored
    /// before anything else, so Continue never runs it again.
    fn features(&mut self, studies: &[ComponentStudy], comps: &[Comp], bahes: &str, naqed: &str) -> Result<(), RunFail> {
        let (d, gid) = (self.cx.d, self.cx.group_id);
        let cwd = comps[0].root.clone();
        // A generation stored before Naqed keeps its rows; the one it continues is renamed,
        // not shown twice.
        if !self.g.rows.iter().any(|r| r.stage == Stage::Features && r.label == CHALLENGE) {
            if let Some(r) = self.g.rows.iter_mut().find(|r| r.stage == Stage::Features && r.label == OLD_CHALLENGE) {
                r.label = CHALLENGE.into();
            }
        }
        let urow = self.row(Stage::Understanding, UNDERSTANDING, bahes);
        // It ran in this generation before the first stop: its time stays on the row.
        if !matches!(self.g.rows[urow].state, RowState::Done { .. }) {
            self.g.rows[urow].state = RowState::Reused;
        }
        let drow = self.row(Stage::Features, DRAFT, bahes);
        let crow = self.row(Stage::Features, CHALLENGE, naqed);
        self.save()?;
        self.report();

        // Read fresh: the user corrected the understanding at the first stop.
        let mut r = store::load_roadmap(&self.dir).map_err(RunFail::Failed)?;
        let tickets = d.tickets(gid).map_err(RunFail::Failed)?;
        let project = d.project_name(gid);
        let direction = self.g.direction.clone();
        let understanding = r.understanding.clone().unwrap_or_default();
        let (on_roadmap, gone) = (stays(&r), dropped(&r));
        let findings = all_findings(studies);
        let shown = crate::roadmap_prompt::findings_shown(studies);
        let unshown: Vec<String> = findings.iter().filter(|f| !shown.contains(&f.id)).map(|f| f.id.clone()).collect();
        let exists = |p: &Path| d.exists(p);
        let slug_taken = |root: &Path, slug: &str| d.slug_taken(root, slug);
        // What the research left: its checked result, or why it was given up.
        let found: Option<Research> = stored_as(&self.g.research_result).filter(|_| self.g.research);
        let research_failed = self.g.research_failed.clone().filter(|_| self.g.research);
        let shown = match (&research_failed, &found) {
            (Some(why), _) => ResearchShown::Failed(why),
            (None, Some(r)) => ResearchShown::Found(r),
            (None, None) => ResearchShown::Off,
        };
        let (points, rivals) = found.as_ref().map_or((&[][..], &[][..]), |r| (&r.points[..], &r.rivals[..]));
        let points_shown: Vec<String> = match (&research_failed, &found) {
            (None, Some(r)) => crate::roadmap_prompt::points_shown(r),
            _ => Vec::new(),
        };
        let k = Known {
            components: comps,
            findings: &findings,
            tickets: &tickets,
            understanding: &understanding,
            has_direction: !direction.trim().is_empty(),
            points,
            rivals,
            points_shown: &points_shown,
            on_roadmap: &on_roadmap,
            dropped: &gone,
            exists: &exists,
            slug_taken: &slug_taken,
        };
        let ideas = ideas_of(d, comps);
        let input = DraftIn {
            project: &project,
            understanding: &understanding,
            direction: &direction,
            studies,
            tickets: &tickets,
            stays: &on_roadmap,
            dropped: &gone,
            research: shown,
            ideas: &ideas,
        };

        let draft: Draft = match stored_as(&self.g.draft) {
            Some(dr) => {
                self.set_row(drow, RowState::Reused)?;
                dr
            }
            None => {
                let prompt = crate::roadmap_prompt::draft(&input);
                let (dr, secs) = self.run(drow, bahes, &cwd, &prompt, &|v| read_draft(v, &k))?;
                self.g.draft = Some(to_stored(&dr)?);
                self.set_row(drow, RowState::Done { secs })?;
                dr
            }
        };

        let challenge: Option<Challenge> = match (stored_as(&self.g.challenge), self.g.challenge_failed.clone()) {
            (Some(c), _) => {
                self.set_row(crow, RowState::Reused)?;
                Some(c)
            }
            // A challenge that failed in this generation is not tried again.
            (None, Some(why)) => {
                self.set_row(crow, RowState::Failed { reason: why })?;
                None
            }
            (None, None) if d.can_study(naqed).is_err() => {
                self.g.challenge_failed = Some(CANNOT_CHALLENGE.into());
                self.set_row(crow, RowState::Failed { reason: CANNOT_CHALLENGE.into() })?;
                None
            }
            (None, None) => {
                let prompt = crate::roadmap_prompt::challenge(&input, &draft);
                match self.run(crow, naqed, &cwd, &prompt, &|v| read_challenge(v, &k)) {
                    Ok((c, secs)) => {
                        self.g.challenge = Some(to_stored(&c)?);
                        self.set_row(crow, RowState::Done { secs })?;
                        Some(c)
                    }
                    // `run` already showed the row failed; the stage goes on.
                    Err(RunFail::Failed(why)) => {
                        self.g.challenge_failed = Some(why);
                        self.save()?;
                        None
                    }
                    Err(e) => return Err(e),
                }
            }
        };

        let checked = explain_unshown(draft.clone(), &unshown);
        let failures = check_draft(&checked, &k);
        let (settling, answers) = if failures.is_empty() && challenge.is_none() {
            (checked, Vec::new())
        } else {
            let rrow = self.row(Stage::Features, RULING, bahes);
            let prompt = crate::roadmap_prompt::ruling(&input, &draft, &failures, challenge.as_ref());
            let ((ruled, answers), secs) = self.run(rrow, bahes, &cwd, &prompt, &|v| read_ruling(v, &k))?;
            self.set_row(rrow, RowState::Done { secs })?;
            (explain_unshown(ruled, &unshown), answers)
        };

        // `settle` checks once more and leaves out, with its check, what still fails; the kept
        // features' ids are reserved in one call, before anything is written.
        let settled = settle(settling, &answers, challenge.as_ref(), &k, &mut |n| d.reserve(gid, n))
            .map_err(RunFail::Failed)?;
        let fresh = settled.features.len();
        let mut notes = study_notes(studies);
        notes.extend(research_notes(research_failed.as_deref(), found.as_ref()));
        if let Some(why) = &self.g.challenge_failed {
            notes.push(Note::NotChallenged { reason: why.clone() });
        }
        take(&mut r, settled, notes, &direction, d.now_ms());
        store::save_roadmap(&self.dir, &r).map_err(RunFail::Failed)?;
        self.g.status = Status::Done;
        self.save()?;
        self.report();
        d.tell(gid, Told::Ready { features: fresh });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outcome::{local_hhmm, RateLimitInfo, RunExit, StreamSignals};
    use crate::roadmap_features::{Decision, Feature, LeftOut, Note, Roadmap};
    use crate::roadmap::{Capability, Finding, Lens, LensResult, Level, Size, Survey};
    use crate::roadmap_prompt::retry_line;
    use crate::roadmap_store::{self as store, RowState, Stage, Status};
    use serde_json::{json, Value};
    use std::collections::{BTreeMap, VecDeque};
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
    use std::sync::{Condvar, MutexGuard};
    use std::time::Instant;

    const SURVEY: &str = "the survey of one component";
    const LENS: &str = "through one lens";
    const SECURITY: &str = "# This run: the Security lens";
    const UNDERSTANDING_RUN: &str = "# This run: the understanding of the product";
    const DRAFT_RUN: &str = "# This run: the draft of features";
    const CHALLENGE_RUN: &str = "# This run: the challenge of a draft";
    const RULING_RUN: &str = "# This run: the ruling on your draft";
    const RESEARCH_RUN: &str = "# This run: the rivals of the product";
    /// The longest a fake run or a test waits for anything.
    const WAIT: Duration = Duration::from_secs(5);
    const RESETS: u64 = 1_792_691_400;

    static N: AtomicU32 = AtomicU32::new(0);

    #[derive(Clone)]
    enum Say {
        /// Exit 0 with this answer.
        Answer(String),
        Exit(RunExit),
        Run(EngineRun),
        /// Until its kill handle is used, then `Cancelled`.
        Block,
        Panic,
        /// The clock set, then the line, for each; then the usual answer.
        Lines(Vec<(u64, &'static str)>),
        /// Until two runs were in flight at once, then the usual answer.
        WaitPeak,
        /// Until the test opens the gate, then the usual answer.
        Gate,
        /// The generation is stopped inside the run, then exit 0 with this answer.
        StopThen(String),
        /// The generation is stopped before the run's kill handle reaches the registry;
        /// then, like `Block`, until that handle is used.
        LateSpawn,
        /// A folder put where the store's next save of this file writes its `.tmp`, so that
        /// save fails; then the usual answer.
        BreakSave(&'static str),
    }

    #[derive(Default)]
    struct St {
        runs: Vec<(String, PathBuf, String, RunLimits)>,
        in_flight: usize,
        peak: usize,
        killed: Vec<KillHandle>,
        cancelled: usize,
        reports: Vec<(u64, Vec<Row>, Vec<(usize, String)>)>,
        gate: bool,
        told: Vec<Told>,
        changed: usize,
        /// Each `research` call: its folder, its prompt and what that folder held as it started.
        research: Vec<(PathBuf, String, Vec<String>)>,
        /// Each `research` call's engine, in order.
        research_engines: Vec<String>,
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
        head: Mutex<Option<String>>,
        at_once: usize,
        clock: AtomicU64,
        script: Mutex<Vec<(Vec<String>, VecDeque<Say>)>>,
        sh: Arc<Shared>,
        /// The registry `registry()` made, for the runs that stop the generation.
        reg: Mutex<Option<Registry>>,
        engines: Result<RoadmapEngines, String>,
        /// The engines `can_study` refuses.
        cannot: Vec<&'static str>,
        no_base: bool,
        /// The projects whose store folder does not resolve.
        no_store: Vec<i64>,
        tickets: Vec<Ticket>,
        /// The project counter: the last number handed out and each `reserve` call's `k`.
        ids: Mutex<(u32, Vec<u32>)>,
        /// `reserve` refuses with this.
        refuse_ids: Option<String>,
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Fake {
        fn new(names: &[&str]) -> Fake {
            let dir = std::env::temp_dir().join(format!(
                "mezkaa-roadmap-run-test-{}-{}",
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
                head: Mutex::new(Some("abc".into())),
                at_once: 2,
                clock: AtomicU64::new(0),
                script: Mutex::new(Vec::new()),
                sh: Arc::new(Shared { st: Mutex::new(St::default()), cv: Condvar::new() }),
                reg: Mutex::new(None),
                engines: Ok(eng("claude", "codex", "claude", "codex")),
                cannot: Vec::new(),
                no_base: false,
                no_store: Vec::new(),
                tickets: Vec::new(),
                ids: Mutex::new((0, Vec::new())),
                refuse_ids: None,
            }
        }
        /// Each `reserve` call's `k`, in order.
        fn reserved(&self) -> Vec<u32> {
            self.ids.lock().unwrap().1.clone()
        }
        /// The fake shared with a pipeline's thread, and a registry with nothing claimed
        /// whose kills are recorded here.
        fn shared(self) -> (Arc<Fake>, Registry) {
            let reg = self.bare_registry();
            *self.reg.lock().unwrap() = Some(reg.clone());
            (Arc::new(self), reg)
        }
        fn told(&self) -> Vec<Told> {
            self.st().told.clone()
        }
        /// How many runs' prompts held `key`.
        fn count(&self, key: &str) -> usize {
            self.prompts().iter().filter(|p| p.contains(key)).count()
        }
        /// The last prompt that held `key`.
        fn prompt_of(&self, key: &str) -> String {
            self.prompts().into_iter().rev().find(|p| p.contains(key)).unwrap_or_else(|| panic!("no run of {key}"))
        }
        fn generation(&self) -> Generation {
            store::load_generation(&self.store()).unwrap()
        }
        fn roadmap(&self) -> Roadmap {
            store::load_roadmap(&self.store()).unwrap()
        }
        /// This project's store folder.
        fn store(&self) -> PathBuf {
            self.store_dir(1).unwrap()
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
        /// A registry whose kills are recorded here, with project 1 claimed.
        fn registry(&self) -> Registry {
            let reg = self.bare_registry();
            reg.claim(1, "Tidepool").unwrap();
            *self.reg.lock().unwrap() = Some(reg.clone());
            reg
        }
        /// The user's Stop, pressed from inside a run.
        fn stop_gen(&self) {
            let reg = self.reg.lock().unwrap().clone();
            assert!(reg.expect("registry() first").stop(1));
        }
        /// Until `h` was killed: `Cancelled`; or the run's own failure after `WAIT`.
        fn until_killed(&self, h: &KillHandle) -> EngineRun {
            if self.sh.wait(|st| st.killed.iter().any(|k| Arc::ptr_eq(k, h))) {
                self.st().cancelled += 1;
                EngineRun { exit: RunExit::Cancelled, output: String::new(), signals: StreamSignals::default() }
            } else {
                EngineRun {
                    exit: RunExit::Failed("the fake run was never killed".into()),
                    output: String::new(),
                    signals: StreamSignals::default(),
                }
            }
        }
        fn bare_registry(&self) -> Registry {
            let sh = self.sh.clone();
            Registry::with_kill(move |k| {
                sh.lock().killed.push(k.clone());
                sh.cv.notify_all();
            })
        }
        fn st(&self) -> MutexGuard<'_, St> {
            self.sh.lock()
        }
        fn wait_until(&self, what: &str, f: impl Fn(&St) -> bool) {
            assert!(self.sh.wait(f), "timed out waiting for {what}");
        }
        fn open_gate(&self) {
            self.st().gate = true;
            self.sh.cv.notify_all();
        }
        fn prompts(&self) -> Vec<String> {
            self.st().runs.iter().map(|r| r.2.clone()).collect()
        }
        fn killed(&self, h: &KillHandle) -> bool {
            self.st().killed.iter().any(|k| Arc::ptr_eq(k, h))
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
            if self.no_store.contains(&group_id) {
                return Err("The project's first component folder is missing: /gone".into());
            }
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
            None
        }
        fn head(&self, _: &Path) -> Option<String> {
            self.head.lock().unwrap().clone()
        }
        fn exists(&self, p: &Path) -> bool {
            p.exists()
        }
        fn slug_taken(&self, _: &Path, _: &str) -> bool {
            false
        }
        fn engines(&self, _: i64) -> Result<RoadmapEngines, String> {
            self.engines.clone()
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
            limits: RunLimits,
            on_line: &mut dyn FnMut(&str),
            on_spawn: &mut dyn FnMut(KillHandle),
        ) -> EngineRun {
            self.act(engine, cwd, prompt, limits, on_line, on_spawn)
        }
        /// Recorded in `research` and, as engine `research`, with every run; answered from the
        /// same script, keyed by the research prompt (`RESEARCH_RUN`).
        fn research(
            &self,
            engine: &str,
            cwd: &Path,
            prompt: &str,
            limits: RunLimits,
            on_line: &mut dyn FnMut(&str),
            on_spawn: &mut dyn FnMut(KillHandle),
        ) -> EngineRun {
            let held: Vec<String> = std::fs::read_dir(cwd)
                .map(|d| d.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect())
                .unwrap_or_else(|e| vec![format!("<not readable: {e}>")]);
            let mut st = self.st();
            st.research.push((cwd.to_path_buf(), prompt.to_string(), held));
            st.research_engines.push(engine.to_string());
            drop(st);
            self.act("research", cwd, prompt, limits, on_line, on_spawn)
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
        }
        fn progress(&self, _: i64, rows: &[Row], lines: &[(usize, String)]) {
            let now = self.now_ms();
            self.st().reports.push((now, rows.to_vec(), lines.to_vec()));
            self.sh.cv.notify_all();
        }
        fn ticket_body(&self, _: i64, _: &str) -> Option<String> {
            None
        }
        fn writing_progress(&self, _: i64, _: &[Row], _: &[(usize, String)]) {
            panic!("a generation reports as a generation");
        }
        fn now_ms(&self) -> u64 {
            self.clock.load(Ordering::SeqCst)
        }
        /// `TIDE-<n>` past the last number given, counting the calls.
        fn reserve(&self, _: i64, k: u32) -> Result<Vec<String>, String> {
            if let Some(why) = &self.refuse_ids {
                return Err(why.clone());
            }
            let mut ids = self.ids.lock().unwrap();
            ids.1.push(k);
            let first = ids.0 + 1;
            ids.0 += k;
            Ok((first..first + k).map(|n| format!("TIDE-{n}")).collect())
        }
    }

    impl Fake {
        /// One fake run, as the script says.
        fn act(
            &self,
            engine: &str,
            cwd: &Path,
            prompt: &str,
            limits: RunLimits,
            on_line: &mut dyn FnMut(&str),
            on_spawn: &mut dyn FnMut(KillHandle),
        ) -> EngineRun {
            let say = self.next(prompt);
            {
                let mut st = self.st();
                st.runs.push((engine.into(), cwd.to_path_buf(), prompt.into(), limits));
                st.in_flight += 1;
                st.peak = st.peak.max(st.in_flight);
            }
            self.sh.cv.notify_all();
            let h: KillHandle = Arc::new(Mutex::new(None));
            if !matches!(say, Some(Say::LateSpawn)) {
                on_spawn(h.clone());
            }
            let run = match say {
                None => usual(prompt),
                Some(Say::Answer(a)) => ok(&a),
                Some(Say::Exit(exit)) => EngineRun { exit, output: String::new(), signals: StreamSignals::default() },
                Some(Say::Run(r)) => r,
                Some(Say::Block) => self.until_killed(&h),
                Some(Say::StopThen(a)) => {
                    self.stop_gen();
                    ok(&a)
                }
                Some(Say::BreakSave(name)) => {
                    std::fs::create_dir_all(self.store().join(format!("{name}.tmp"))).unwrap();
                    usual(prompt)
                }
                Some(Say::LateSpawn) => {
                    self.stop_gen();
                    on_spawn(h.clone());
                    self.until_killed(&h)
                }
                Some(Say::Panic) => {
                    self.end_run();
                    panic!("a fake run broke");
                }
                Some(Say::Lines(lines)) => {
                    for (t, l) in lines {
                        self.clock.store(t, Ordering::SeqCst);
                        on_line(l);
                    }
                    usual(prompt)
                }
                Some(Say::WaitPeak) => {
                    self.sh.wait(|st| st.peak >= 2);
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
    }

    /// The four roadmap engines: Bahes, Naqed, the Orchestrator and Munazir.
    fn eng(bahes: &str, naqed: &str, orchestrator: &str, munazir: &str) -> RoadmapEngines {
        RoadmapEngines { bahes: bahes.into(), naqed: naqed.into(), orchestrator: orchestrator.into(), munazir: munazir.into() }
    }
    fn ok(output: &str) -> EngineRun {
        EngineRun { exit: RunExit::Ok, output: output.into(), signals: StreamSignals::default() }
    }
    fn block(json: &str) -> String {
        format!("Here it is.\n\n```mezkaa-roadmap\n{json}\n```\n")
    }
    fn survey_answer() -> String {
        block(
            r#"{"summary":"S-SUMMARY","stack":"Swift","capabilities":[{"name":"Scan","what":"Scans a disk.","paths":["Sources/A.swift"]}],"unfinished":[{"what":"Gone","paths":["../../etc/passwd"]}],"tests":"Some.","docs":"Little."}"#,
        )
    }
    fn lens_answer() -> String {
        block(
            r#"{"findings":[{"title":"T","what":"W","why":"Y","paths":["Sources/A.swift:12","/etc/passwd"],"effort":"S","weight":"high"}]}"#,
        )
    }
    /// The answer a run gives when nothing is scripted for it.
    fn usual(prompt: &str) -> EngineRun {
        ok(&if prompt.contains(UNDERSTANDING_RUN) {
            understanding_answer()
        } else if prompt.contains(RESEARCH_RUN) {
            research_answer()
        } else if prompt.contains(DRAFT_RUN) || prompt.contains(RULING_RUN) {
            draft_answer(&[alpha(), beta()], &[])
        } else if prompt.contains(CHALLENGE_RUN) {
            challenge_answer()
        } else if prompt.contains(SURVEY) {
            survey_answer()
        } else {
            lens_answer()
        })
    }
    fn understanding_answer() -> String {
        block(
            r#"{"product":"P-PRODUCT","users":"Mac users","today":[{"text":"Scans a disk"}],"missing":[{"text":"No duplicate finder","why":"w","basis":"b"}],"limits":[{"text":"macOS 14"}],"questions":[{"text":"App Store?","assumed":"no"}]}"#,
        )
    }
    /// A draft feature in `app` resting on `evidence`.
    fn feat(key: &str, title: &str, evidence: Value) -> Value {
        json!({
            "key": key, "title": title, "kind": "feature", "what": format!("What {title} is."),
            "why": "Users need it.", "evidence": [evidence], "priority": "should", "size": "M",
            "impact": "medium", "horizon": "now", "components": ["app"]
        })
    }
    /// Rests on the Documentation lens's finding.
    fn alpha() -> Value {
        feat("alpha", "Alpha feature", json!({"finding": "docs-1"}))
    }
    /// Rests on a file.
    fn beta() -> Value {
        feat("beta", "Beta feature", json!({"path": "Sources/A.swift", "component": "app"}))
    }
    /// A draft (or a ruling) answer.
    fn draft_answer(features: &[Value], unused: &[(&str, &str)]) -> String {
        let unused: Vec<Value> = unused.iter().map(|(f, r)| json!({"finding": f, "reason": r})).collect();
        block(&json!({"features": features, "unused": unused}).to_string())
    }
    fn challenge_answer() -> String {
        block(
            r#"{"features":[{"key":"alpha","verdict":"keep","reason":"M-FINE"},{"key":"beta","verdict":"keep","reason":"M-FINE"}],"left_out":[]}"#,
        )
    }
    /// One rival, DaisyDisk (R1), with one point, P1.
    fn research_answer() -> String {
        block(
            r#"{"rivals":[{"id":"R1","name":"DaisyDisk","url":"https://daisydiskapp.com","why":"A disk space analyzer for the Mac."}],"points":[{"id":"P1","rival":"R1","type":"complaint","text":"P1-TEXT a full rescan after every delete","source":"https://example.com/review"}]}"#,
        )
    }
    /// Rests on the research's point P1.
    fn gamma() -> Value {
        feat("gamma", "Gamma feature", json!({"point": "P1"}))
    }
    /// Runs a "Generate roadmap" with the Documentation lens and the rival research to the first stop.
    fn go_research(d: &Arc<Fake>, reg: &Registry) {
        start_thread(d.clone(), reg.clone(), 1, String::new(), vec![Lens::Docs], true).unwrap().join().unwrap();
    }
    /// How many research runs were made (`RoadmapDeps::research`).
    fn research_calls(d: &Fake) -> usize {
        d.st().research.len()
    }
    /// The roadmap's notes about the rival research.
    fn research_notes(r: &Roadmap) -> Vec<Note> {
        r.notes.iter().filter(|n| matches!(n, Note::ResearchFailed { .. } | Note::NoRivals | Note::PointsLeftOut { .. })).cloned().collect()
    }
    /// Runs a "Generate roadmap" with the Documentation lens to its end.
    fn go(d: &Arc<Fake>, reg: &Registry) {
        start_thread(d.clone(), reg.clone(), 1, String::new(), vec![Lens::Docs], false).unwrap().join().unwrap();
    }
    /// Runs a "Continue" to its end.
    fn cont(d: &Arc<Fake>, reg: &Registry) {
        resume_thread(d.clone(), reg.clone(), 1).unwrap().join().unwrap();
    }
    /// Waits until a run whose prompt holds `key` is in flight.
    fn wait_for_run(d: &Fake, key: &str) {
        d.wait_until(key, |st| st.in_flight == 1 && st.runs.last().is_some_and(|r| r.2.contains(key)));
    }
    fn labels(g: &Generation) -> Vec<String> {
        g.rows.iter().map(|r| r.label.clone()).collect()
    }
    fn row<'g>(g: &'g Generation, label: &str) -> &'g Row {
        g.rows.iter().find(|r| r.label == label).unwrap_or_else(|| panic!("no row {label}"))
    }
    fn by_you() -> Status {
        Status::Stopped { reason: "Stopped by you".into(), by_user: true }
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
    fn codex_limit() -> EngineRun {
        let mut s = StreamSignals::default();
        s.error_messages = vec![
            "Codex is ignoring 1 unrecognized configuration setting".into(),
            "You've hit your usage limit. Try again later.".into(),
        ];
        EngineRun { exit: RunExit::Failed(String::new()), output: String::new(), signals: s }
    }
    fn gen(lenses: &[Lens]) -> Generation {
        Generation { status: Status::Running, lenses: lenses.to_vec(), ..Generation::default() }
    }
    fn read_any(v: &Value) -> Result<Value, String> {
        Ok(v.clone())
    }
    /// `run_block` of a study run in the first component.
    fn rb(f: &Fake, reg: &Registry, engine: &str, prompt: &str) -> Result<Value, RunFail> {
        let cwd = f.comps[0].root.clone();
        run_block(f, reg, 1, "app, Survey", engine, &cwd, prompt, STUDY_RUN_MINS, &mut |_| {}, &read_any)
    }
    fn states(g: &Generation) -> Vec<RowState> {
        g.rows.iter().map(|r| r.state.clone()).collect()
    }
    fn finding(lens: Lens) -> Finding {
        Finding {
            id: String::new(),
            lens,
            component: "app".into(),
            title: "T".into(),
            what: "W".into(),
            why: "Y".into(),
            paths: vec!["Sources/A.swift".into()],
            effort: Size::S,
            weight: Level::High,
        }
    }
    /// A stored study of `app` on `commit` with every lens done.
    fn stored(f: &Fake, commit: Option<&str>) -> ComponentStudy {
        ComponentStudy {
            component: "app".into(),
            root: f.comps[0].root.to_string_lossy().into_owned(),
            commit: commit.map(str::to_string),
            survey: Some(Survey {
                summary: "OLD".into(),
                stack: "Swift".into(),
                capabilities: vec![Capability { name: "Scan".into(), what: "w".into(), paths: vec!["Sources/A.swift".into()] }],
                unfinished: Vec::new(),
                tests: "t".into(),
                docs: "d".into(),
            }),
            survey_dropped: 0,
            lenses: Lens::ALL
                .into_iter()
                .map(|l| (l, LensResult::Done { findings: vec![finding(l)], dropped: 0 }))
                .collect::<BTreeMap<_, _>>(),
        }
    }
    fn parts(s: &ComponentStudy) -> usize {
        usize::from(s.survey.is_some()) + s.lenses.len()
    }

    // The registry.

    #[test]
    fn a_second_claim_is_refused_with_the_projects_name() {
        let reg = Registry::default();
        assert_eq!(reg.refusal(), None);
        reg.claim(1, "Tidepool").unwrap();
        let want = "A roadmap is being generated for Tidepool. Wait for it or stop it.";
        // The screen's sentence, read without claiming: the same as the claim's.
        assert_eq!(reg.refusal().as_deref(), Some(want));
        assert_eq!(reg.running(), Some(1));
        assert_eq!(reg.claim(2, "Other").unwrap_err(), want);
        assert_eq!(reg.claim(1, "Tidepool").unwrap_err(), want);
        assert_eq!(reg.running(), Some(1));
        reg.release(2);
        assert_eq!(reg.running(), Some(1), "only the running project's release frees it");
        reg.release(1);
        assert_eq!(reg.running(), None);
        reg.claim(2, "Other").unwrap();
        assert_eq!(reg.running(), Some(2));
    }

    #[test]
    fn a_writings_claim_names_its_job_and_refuses_every_generation_entry() {
        let f = Fake::new(&["app"]);
        let (d, reg) = f.shared();
        store::save_generation(&d.store(), &Generation { status: by_you(), ..Generation::default() }).unwrap();
        let before = std::fs::read_to_string(d.store().join("generation.json")).unwrap();
        reg.claim_job(1, "Tidepool", Job::Tickets).unwrap();
        let want = "Tickets are being written for Tidepool. Wait for them or stop them.";
        assert_eq!(reg.job(), Some((1, Job::Tickets)));
        assert_eq!(reg.refusal().as_deref(), Some(want));
        assert_eq!(reg.claim(2, "Other").unwrap_err(), want);
        assert_eq!(reg.claim_job(2, "Other", Job::Tickets).unwrap_err(), want);
        assert_eq!(start_thread(d.clone(), reg.clone(), 1, String::new(), vec![Lens::Docs], false).unwrap_err(), want);
        assert_eq!(resume_thread(d.clone(), reg.clone(), 1).unwrap_err(), want);
        assert_eq!(start_over(&*d, &reg, 1).unwrap_err(), want);
        assert_eq!(start_over_refusal(&reg, 2), None, "another project's Start over is not held back");
        assert_eq!(std::fs::read_to_string(d.store().join("generation.json")).unwrap(), before, "nothing was written");
        assert!(d.prompts().is_empty());
        reg.release(1);
        assert_eq!(reg.job(), None);
        // A generation's claim keeps its own words, and Start over says "Stop it first.".
        reg.claim(1, "Tidepool").unwrap();
        assert_eq!(reg.job(), Some((1, Job::Generation)));
        assert_eq!(start_over(&*d, &reg, 1).unwrap_err(), STOP_FIRST);
        assert_eq!(
            reg.claim_job(1, "Tidepool", Job::Tickets).unwrap_err(),
            "A roadmap is being generated for Tidepool. Wait for it or stop it."
        );
    }

    #[test]
    fn a_kill_handle_added_after_a_stop_is_killed_at_once() {
        let f = Fake::new(&[]);
        let reg = f.registry();
        let before: KillHandle = Arc::new(Mutex::new(None));
        reg.add_kill(1, before.clone());
        assert!(!f.killed(&before), "nothing is killed before a stop");
        assert!(reg.stop(1));
        // The Stop's kills follow on a thread of their own (R16).
        f.wait_until("the stop's kill", |st| st.killed.iter().any(|k| Arc::ptr_eq(k, &before)));
        let late: KillHandle = Arc::new(Mutex::new(None));
        reg.add_kill(1, late.clone());
        assert!(f.killed(&late), "a run that was just spawning is killed at once");
        assert!(!reg.stop(2), "no generation of project 2 runs");
    }

    #[test]
    fn release_forgets_the_stop_and_the_lines() {
        let f = Fake::new(&[]);
        let reg = f.registry();
        let old: KillHandle = Arc::new(Mutex::new(None));
        reg.add_kill(1, old.clone());
        reg.set_lines(1, vec![(0, "reading".into())]);
        assert_eq!(reg.lines(1), vec![(0, "reading".to_string())]);
        assert!(reg.lines(2).is_empty());
        reg.stop(1);
        assert!(reg.stopped(1));
        reg.release(1);
        assert!(!reg.stopped(1));
        assert!(reg.lines(1).is_empty());
        f.st().killed.clear();
        reg.claim(1, "Tidepool").unwrap();
        assert!(!reg.stopped(1));
        assert!(reg.lines(1).is_empty());
        reg.stop(1);
        assert!(!f.killed(&old), "the kill handles went with the release");
    }

    // One run.

    #[test]
    fn run_block_retries_once_with_the_reason() {
        let f = Fake::new(&["app"]);
        let reg = f.registry();
        f.say(&["P1"], vec![Say::Answer("No block here.".into()), Say::Answer(block(r#"{"a":1}"#))]);
        assert_eq!(rb(&f, &reg, "claude", "P1").unwrap(), json!({"a": 1}));
        let p = f.prompts();
        assert_eq!(p.len(), 2);
        assert_eq!(p[0], "P1");
        assert!(p[1].starts_with("P1"));
        assert!(p[1].ends_with(&retry_line("the answer has no mezkaa-roadmap block")), "{}", p[1]);
        // A failed exit is retried too, with its words.
        f.say(&["P2"], vec![Say::Exit(RunExit::TimedOut), Say::Answer(block("{}"))]);
        assert_eq!(rb(&f, &reg, "claude", "P2").unwrap(), json!({}));
        assert!(f.prompts()[3].ends_with(&retry_line("took longer than 30 minutes")));
        let st = f.st();
        assert_eq!(st.runs[0].3.timeout, Duration::from_secs(30 * 60));
        assert_eq!(st.runs[0].3.stall, Some(Duration::from_secs(25 * 60)));
        assert_eq!(st.runs[0].1, f.comps[0].root);
    }

    #[test]
    fn run_block_gives_up_after_two_failures() {
        let f = Fake::new(&["app"]);
        let reg = f.registry();
        f.say(&["P1"], vec![Say::Answer("nope".into()), Say::Answer("still nope".into())]);
        assert_eq!(
            rb(&f, &reg, "claude", "P1"),
            Err(RunFail::Failed("app, Survey: the answer has no mezkaa-roadmap block".into()))
        );
        // A block that `read` refuses counts the same.
        f.say(&["P2"], vec![Say::Answer(block("{}")), Say::Answer(block("{}"))]);
        let cwd = f.comps[0].root.clone();
        let refuse = |_: &Value| Err::<(), String>("summary is missing".into());
        let r = run_block(&f, &reg, 1, "app, Survey", "claude", &cwd, "P2", STUDY_RUN_MINS, &mut |_| {}, &refuse);
        assert_eq!(r, Err(RunFail::Failed("app, Survey: summary is missing".into())));
        let p = f.prompts();
        assert_eq!(p.len(), 4);
        assert!(p[3].ends_with(&retry_line("summary is missing")));
    }

    #[test]
    fn run_block_does_not_retry_a_stop_or_a_limit() {
        let f = Fake::new(&["app"]);
        let reg = f.registry();
        f.say(&["P1"], vec![Say::Exit(RunExit::Cancelled)]);
        assert_eq!(rb(&f, &reg, "claude", "P1"), Err(RunFail::Stopped));
        f.say(&["P2"], vec![Say::Run(claude_limit())]);
        let text = format!("claude: You've hit your limit (resets at {})", local_hhmm(RESETS));
        assert_eq!(rb(&f, &reg, "claude", "P2"), Err(RunFail::Limit { text }));
        f.say(&["P3"], vec![Say::Run(codex_limit())]);
        let text = "codex: You've hit your usage limit. Try again later.".to_string();
        assert_eq!(rb(&f, &reg, "codex", "P3"), Err(RunFail::Limit { text }));
        assert_eq!(f.prompts().len(), 3, "none of them was retried");
    }

    #[test]
    fn a_codex_error_item_on_a_clean_run_is_not_a_failure() {
        let f = Fake::new(&["app"]);
        let reg = f.registry();
        let mut run = ok(&block(r#"{"a":2}"#));
        run.signals.error_messages = vec!["Codex is ignoring 1 unrecognized configuration setting".into()];
        f.say(&["P1"], vec![Say::Run(run)]);
        assert_eq!(rb(&f, &reg, "codex", "P1").unwrap(), json!({"a": 2}));
        assert_eq!(f.prompts().len(), 1);
    }

    #[test]
    fn run_block_after_a_stop_starts_nothing() {
        let f = Fake::new(&["app"]);
        let reg = f.registry();
        assert!(reg.stop(1));
        assert_eq!(rb(&f, &reg, "claude", "P1"), Err(RunFail::Stopped));
        assert!(f.prompts().is_empty());
    }

    #[test]
    fn stop_kills_what_runs() {
        let f = Fake::new(&["app"]);
        let reg = f.registry();
        f.say(&["P1"], vec![Say::Block]);
        std::thread::scope(|s| {
            let h = s.spawn(|| rb(&f, &reg, "claude", "P1"));
            f.wait_until("the run", |st| st.in_flight == 1);
            assert!(reg.stop(1));
            assert!(reg.stopped(1));
            assert_eq!(h.join().unwrap(), Err(RunFail::Stopped));
        });
        assert_eq!(f.st().cancelled, 1, "the run ended through its kill handle");
        assert_eq!(f.prompts().len(), 1, "a stopped run is not retried");
    }

    /// A ticket writing's workers are stopped together, so a quit waits out one `agy` TERM
    /// grace (`engine::AGY_TERM_GRACE`), not one per run, and returns once every kill is done;
    /// the user's Stop (a sync command) returns at once and the kills follow on their own
    /// thread (R16).
    #[test]
    fn stop_kills_every_process_at_once() {
        for quit in [false, true] {
            let done = Arc::new(AtomicU32::new(0));
            let d = done.clone();
            let reg = Registry::with_kill(move |_: &KillHandle| {
                std::thread::sleep(std::time::Duration::from_millis(300));
                d.fetch_add(1, Ordering::SeqCst);
            });
            reg.claim_job(1, "P", Job::Generation).unwrap();
            for _ in 0..3 {
                reg.add_kill(1, Arc::new(Mutex::new(None)));
            }
            let start = std::time::Instant::now();
            assert!(if quit { reg.stop_for_quit() } else { reg.stop(1) });
            let returned = start.elapsed();
            if quit {
                assert!(returned < std::time::Duration::from_millis(700), "quit: {returned:?}");
                assert_eq!(done.load(Ordering::SeqCst), 3, "a quit returns once every kill is done");
            } else {
                assert!(returned < std::time::Duration::from_millis(100), "stop: {returned:?}");
                while done.load(Ordering::SeqCst) < 3 {
                    assert!(start.elapsed() < std::time::Duration::from_millis(700), "stop: the kills were not at once");
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
        }
    }

    #[test]
    fn failure_words_name_the_exit() {
        assert_eq!(failure_words(&RunExit::TimedOut, 30), "took longer than 30 minutes");
        assert_eq!(failure_words(&RunExit::Stalled { silent_secs: 1500 }, 30), "went silent for 25 minutes");
        assert_eq!(failure_words(&RunExit::Unreachable { secs: 300 }, 30), "could not reach its service");
        assert_eq!(failure_words(&RunExit::SpawnFailed("no such file".into()), 30), "could not start: no such file");
        assert_eq!(failure_words(&RunExit::Failed("first\nOops: it broke\n  \n".into()), 30), "Oops: it broke");
        let long = "x".repeat(300);
        assert_eq!(failure_words(&RunExit::Failed(long), 30).chars().count(), 200);
    }

    // The study.

    #[test]
    fn the_study_runs_the_survey_before_the_lenses_and_two_at_once() {
        let f = Fake::new(&["app"]);
        let reg = f.registry();
        f.say(&[LENS], vec![Say::WaitPeak; 6]);
        let mut g = gen(&Lens::ALL);
        let studies = study(&f, &reg, 1, &mut g).unwrap();
        {
            let st = f.st();
            assert_eq!(st.peak, 2);
            assert_eq!(st.runs.len(), 7);
            assert!(st.runs[0].2.contains(SURVEY), "the survey runs first");
            assert!(st.runs[1..].iter().all(|r| r.2.contains(LENS) && r.2.contains("S-SUMMARY")), "a lens gets the survey");
            assert!(st.runs.iter().all(|r| r.0 == "claude"), "Bahes studies");
        }
        let labels: Vec<&str> = g.rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, ["Survey", "Code improvements", "UI/UX", "Documentation", "Security", "Performance", "Code quality"]);
        assert!(g.rows.iter().all(|r| r.stage == Stage::Study && r.component == "app" && r.engine == "claude"));
        assert!(g.rows.iter().all(|r| matches!(r.state, RowState::Done { .. })));
        let s = &studies[0];
        assert_eq!(s.commit.as_deref(), Some("abc"));
        assert_eq!(s.survey.as_ref().unwrap().summary, "S-SUMMARY");
        assert_eq!(s.survey_dropped, 1, "the entry whose only path leaves the root is dropped");
        match &s.lenses[&Lens::Code] {
            LensResult::Done { findings, .. } => {
                assert_eq!(findings[0].id, "code-1");
                assert_eq!(findings[0].paths, vec!["Sources/A.swift".to_string()]);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(store::load_studies(&f.store()).unwrap(), studies);
        assert_eq!(store::load_generation(&f.store()).unwrap().rows, g.rows);
        assert!(reg.lines(1).is_empty());
    }

    #[test]
    fn stop_during_the_study_ends_both_runs_and_starts_no_more() {
        let f = Fake::new(&["app"]);
        let reg = f.registry();
        f.say(&[LENS], vec![Say::Block; 6]);
        let mut g = gen(&Lens::ALL);
        let r = std::thread::scope(|s| {
            let h = s.spawn(|| study(&f, &reg, 1, &mut g));
            f.wait_until("two lens runs", |st| st.in_flight == 2 && st.runs.len() == 3);
            assert!(reg.stop(1));
            h.join().unwrap()
        });
        assert_eq!(r, Err(RunFail::Stopped));
        {
            let st = f.st();
            assert_eq!(st.runs.len(), 3, "the queued lenses never start");
            assert_eq!(st.cancelled, 2, "both runs ended through their kill handles");
        }
        assert!(matches!(g.rows[0].state, RowState::Done { .. }));
        assert!(g.rows[1..].iter().all(|r| r.state == RowState::Waiting));
        let saved = store::load_studies(&f.store()).unwrap();
        assert!(saved[0].survey.is_some() && saved[0].lenses.is_empty());
        assert_eq!(store::load_generation(&f.store()).unwrap().rows, g.rows);
    }

    #[test]
    fn a_failed_lens_does_not_stop_the_study() {
        let f = Fake::new(&["app"]);
        let reg = f.registry();
        f.say(&[SECURITY], vec![Say::Answer("garbage".into()), Say::Answer("more garbage".into())]);
        let mut g = gen(&Lens::ALL);
        let studies = study(&f, &reg, 1, &mut g).unwrap();
        let why = "app, Security: the answer has no mezkaa-roadmap block".to_string();
        assert_eq!(studies[0].lenses[&Lens::Security], LensResult::Failed { reason: why.clone() });
        for l in Lens::ALL.into_iter().filter(|l| *l != Lens::Security) {
            assert!(matches!(studies[0].lenses[&l], LensResult::Done { .. }), "{l:?}");
        }
        assert_eq!(g.rows[4].state, RowState::Failed { reason: why });
        assert_eq!(f.prompts().len(), 8, "the security lens was run twice");
        assert_eq!(store::load_studies(&f.store()).unwrap(), studies);
    }

    #[test]
    fn a_failed_survey_stops_the_study() {
        let f = Fake::new(&["Zalpha", "Zbeta"]);
        let reg = f.registry();
        f.say(&[SURVEY, "Zalpha"], vec![Say::Answer("garbage".into()), Say::Answer("garbage".into())]);
        f.say(&[SURVEY, "Zbeta"], vec![Say::Gate]);
        let mut g = gen(&[Lens::Docs]);
        let r = std::thread::scope(|s| {
            let h = s.spawn(|| study(&f, &reg, 1, &mut g));
            f.wait_until("the failed survey", |st| {
                st.reports.iter().any(|(_, rows, _)| matches!(rows[0].state, RowState::Failed { .. }))
            });
            f.open_gate();
            h.join().unwrap()
        });
        let why = "Zalpha, Survey: the answer has no mezkaa-roadmap block".to_string();
        assert_eq!(r, Err(RunFail::Failed(why.clone())));
        assert!(f.prompts().iter().all(|p| !p.contains(LENS)), "nothing new starts");
        let saved = store::load_studies(&f.store()).unwrap();
        let beta = saved.iter().find(|s| s.component == "Zbeta").unwrap();
        assert!(beta.survey.is_some(), "the run in flight finished and was stored");
        assert!(saved.iter().all(|s| s.component != "Zalpha" || s.survey.is_none()));
        assert_eq!(g.rows[0].state, RowState::Failed { reason: why });
        assert_eq!(g.rows[1].state, RowState::Waiting);
        assert!(matches!(g.rows[2].state, RowState::Done { .. }));
        assert_eq!(g.rows[3].state, RowState::Waiting);
    }

    #[test]
    fn a_stop_wins_over_a_failed_survey() {
        let f = Fake::new(&["Zalpha", "Zbeta"]);
        let reg = f.registry();
        f.say(&[SURVEY, "Zalpha"], vec![Say::Answer("garbage".into()), Say::Answer("garbage".into())]);
        f.say(&[SURVEY, "Zbeta"], vec![Say::Block]);
        let mut g = gen(&[Lens::Docs]);
        let r = std::thread::scope(|s| {
            let h = s.spawn(|| study(&f, &reg, 1, &mut g));
            f.wait_until("the failed survey", |st| {
                st.in_flight == 1 && st.reports.iter().any(|(_, rows, _)| matches!(rows[0].state, RowState::Failed { .. }))
            });
            assert!(reg.stop(1));
            h.join().unwrap()
        });
        assert_eq!(r, Err(RunFail::Stopped), "the user's Stop is what the generation shows");
        assert_eq!(f.st().cancelled, 1);
        assert_eq!(g.rows[2].state, RowState::Waiting);
    }

    #[test]
    fn a_run_that_finished_before_the_stop_keeps_its_result() {
        let f = Fake::new(&["app"]);
        let reg = f.registry();
        f.say(&["P1"], vec![Say::StopThen(block(r#"{"a":1}"#))]);
        assert_eq!(rb(&f, &reg, "claude", "P1").unwrap(), json!({"a": 1}));
        assert_eq!(f.prompts().len(), 1);

        let mut f = Fake::new(&["app"]);
        f.at_once = 1;
        let reg = f.registry();
        f.say(&["# This run: the Code improvements lens"], vec![Say::StopThen(lens_answer())]);
        let mut g = gen(&[Lens::Code, Lens::Docs]);
        assert_eq!(study(&f, &reg, 1, &mut g), Err(RunFail::Stopped), "a part is missing");
        assert_eq!(f.prompts().len(), 2, "nothing starts after the stop");
        let saved = store::load_studies(&f.store()).unwrap();
        assert!(matches!(saved[0].lenses.get(&Lens::Code), Some(LensResult::Done { .. })));
        assert!(matches!(g.rows[1].state, RowState::Done { .. }));
        assert_eq!(g.rows[2].state, RowState::Waiting);
    }

    #[test]
    fn a_stop_after_the_last_result_still_finishes_the_study() {
        let mut f = Fake::new(&["app"]);
        f.at_once = 1;
        let reg = f.registry();
        f.say(&["# This run: the Documentation lens"], vec![Say::StopThen(lens_answer())]);
        let studies = study(&f, &reg, 1, &mut gen(&[Lens::Code, Lens::Docs])).unwrap();
        assert!(reg.stopped(1), "the stop is kept: the next run refuses to start");
        assert_eq!(f.prompts().len(), 3);
        let saved = store::load_studies(&f.store()).unwrap();
        assert_eq!(saved, studies);
        for (lens, id) in [(Lens::Code, "code-1"), (Lens::Docs, "docs-1")] {
            match &saved[0].lenses[&lens] {
                LensResult::Done { findings, .. } => assert_eq!(findings[0].id, id),
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn a_new_study_drops_what_was_not_chosen() {
        let gone = |f: &Fake, commit: &str| ComponentStudy {
            component: "gone".into(),
            root: f.dir.join("gone").to_string_lossy().into_owned(),
            ..stored(f, Some(commit))
        };
        let f = Fake::new(&["app"]);
        let reg = f.registry();
        store::save_studies(&f.store(), &[stored(&f, Some("abc")), gone(&f, "abc")]).unwrap();
        let studies = study(&f, &reg, 1, &mut gen(&[Lens::Code, Lens::Docs])).unwrap();
        assert!(f.prompts().is_empty());
        let saved = store::load_studies(&f.store()).unwrap();
        assert_eq!(saved, studies);
        assert_eq!(saved.len(), 1, "the component that left is not kept");
        assert_eq!(saved[0].lenses.keys().copied().collect::<Vec<_>>(), [Lens::Code, Lens::Docs]);

        // A survey that fails at once: the file already shows only what the rows do.
        let f = Fake::new(&["app"]);
        let reg = f.registry();
        store::save_studies(&f.store(), &[stored(&f, Some("old")), gone(&f, "abc")]).unwrap();
        f.say(&[SURVEY], vec![Say::Answer("x".into()), Say::Answer("y".into())]);
        assert!(matches!(study(&f, &reg, 1, &mut gen(&Lens::ALL)), Err(RunFail::Failed(_))));
        let saved = store::load_studies(&f.store()).unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].component, "app");
        assert_eq!(saved[0].commit.as_deref(), Some("abc"));
        assert!(saved[0].survey.is_none() && saved[0].lenses.is_empty(), "the old commit's results are gone");
    }

    #[test]
    fn a_stop_during_a_first_attempt_whose_block_does_not_read_leaves_no_retry() {
        let f = Fake::new(&["app"]);
        let reg = f.registry();
        f.say(&["P1"], vec![Say::StopThen("No block here.".into())]);
        assert_eq!(rb(&f, &reg, "claude", "P1"), Err(RunFail::Stopped));
        assert_eq!(f.prompts().len(), 1);
    }

    #[test]
    fn a_kill_handle_from_a_run_after_the_stop_is_killed() {
        let f = Fake::new(&["app"]);
        let reg = f.registry();
        f.say(&["P1"], vec![Say::LateSpawn]);
        assert_eq!(rb(&f, &reg, "claude", "P1"), Err(RunFail::Stopped));
        let st = f.st();
        assert_eq!(st.cancelled, 1, "the handle that came after the stop was killed at once");
        assert_eq!(st.killed.len(), 1);
        assert_eq!(st.runs.len(), 1);
    }

    #[test]
    fn a_stale_failed_lens_does_not_make_the_study_complete() {
        // The store: the same commit, a survey, Docs done and Code failed in an earlier generation.
        let stale = |f: &Fake| {
            let mut s = stored(f, Some("abc"));
            s.lenses.insert(Lens::Code, LensResult::Failed { reason: "app, Code improvements: old".into() });
            store::save_studies(&f.store(), &[s]).unwrap();
        };
        let unnumbered = |f: &Fake| match &store::load_studies(&f.store()).unwrap()[0].lenses[&Lens::Docs] {
            LensResult::Done { findings, .. } => findings[0].id.is_empty(),
            other => panic!("{other:?}"),
        };

        // Stopped before any run.
        let f = Fake::new(&["app"]);
        let reg = f.registry();
        stale(&f);
        assert!(reg.stop(1));
        let mut g = gen(&[Lens::Code, Lens::Docs]);
        assert_eq!(study(&f, &reg, 1, &mut g), Err(RunFail::Stopped));
        assert!(f.prompts().is_empty());
        assert_eq!(g.rows[1].state, RowState::Waiting, "Code is to run again");
        assert!(unnumbered(&f), "no ids were assigned by this call");

        // A limit on the first run, Code's.
        let f = Fake::new(&["app"]);
        let reg = f.registry();
        stale(&f);
        f.say(&["# This run: the Code improvements lens"], vec![Say::Run(claude_limit())]);
        let mut g = gen(&[Lens::Code, Lens::Docs]);
        let text = format!("claude: You've hit your limit (resets at {})", local_hhmm(RESETS));
        assert_eq!(study(&f, &reg, 1, &mut g), Err(RunFail::Limit { text }));
        assert_eq!(f.prompts().len(), 1);
        assert!(unnumbered(&f));
    }

    #[test]
    fn a_save_error_ends_even_a_complete_study() {
        let mut f = Fake::new(&["app"]);
        f.at_once = 1;
        let reg = f.registry();
        f.say(&["# This run: the Documentation lens"], vec![Say::BreakSave("generation.json")]);
        match study(&f, &reg, 1, &mut gen(&[Lens::Docs])) {
            Err(RunFail::Failed(e)) => assert!(e.starts_with("generation.json could not be saved"), "{e}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_unchanged_commit_is_not_studied_again() {
        let f = Fake::new(&["app"]);
        let reg = f.registry();
        store::save_studies(&f.store(), &[stored(&f, Some("abc"))]).unwrap();
        let mut g = gen(&Lens::ALL);
        let studies = study(&f, &reg, 1, &mut g).unwrap();
        assert!(f.prompts().is_empty());
        assert!(g.rows.iter().all(|r| r.state == RowState::Reused));
        assert_eq!(g.rows.len(), 7);
        assert_eq!(studies[0].survey.as_ref().unwrap().summary, "OLD");
        match &studies[0].lenses[&Lens::Security] {
            LensResult::Done { findings, .. } => assert_eq!(findings[0].id, "sec-1"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_changed_commit_or_a_failed_lens_is_studied_again() {
        // A new commit: everything runs again.
        let f = Fake::new(&["app"]);
        *f.head.lock().unwrap() = Some("abd".into());
        let reg = f.registry();
        store::save_studies(&f.store(), &[stored(&f, Some("abc"))]).unwrap();
        let mut g = gen(&Lens::ALL);
        let studies = study(&f, &reg, 1, &mut g).unwrap();
        assert_eq!(f.prompts().len(), 7);
        assert_eq!(studies[0].commit.as_deref(), Some("abd"));
        assert_eq!(studies[0].survey.as_ref().unwrap().summary, "S-SUMMARY");
        assert!(g.rows.iter().all(|r| matches!(r.state, RowState::Done { .. })));

        // The same commit, a failed lens: only that lens runs.
        let f = Fake::new(&["app"]);
        let reg = f.registry();
        let mut old = stored(&f, Some("abc"));
        old.lenses.insert(Lens::Security, LensResult::Failed { reason: "x".into() });
        store::save_studies(&f.store(), &[old]).unwrap();
        let mut g = gen(&Lens::ALL);
        let studies = study(&f, &reg, 1, &mut g).unwrap();
        let p = f.prompts();
        assert_eq!(p.len(), 1);
        assert!(p[0].contains(SECURITY));
        assert!(p[0].contains("OLD"), "the lens gets the stored survey");
        assert!(matches!(studies[0].lenses[&Lens::Security], LensResult::Done { .. }));
        let st = states(&g);
        assert!(matches!(st[4], RowState::Done { .. }));
        assert!(st.iter().enumerate().all(|(i, s)| i == 4 || *s == RowState::Reused));

        // No commit could be read: nothing is reused.
        let f = Fake::new(&["app"]);
        *f.head.lock().unwrap() = None;
        let reg = f.registry();
        store::save_studies(&f.store(), &[stored(&f, None)]).unwrap();
        let mut g = gen(&Lens::ALL);
        study(&f, &reg, 1, &mut g).unwrap();
        assert_eq!(f.prompts().len(), 7);
    }

    #[test]
    fn every_result_is_stored_as_it_arrives() {
        let mut f = Fake::new(&["app"]);
        f.at_once = 1;
        let reg = f.registry();
        f.say(&["# This run: the Documentation lens"], vec![Say::Block]);
        let mut g = gen(&[Lens::Code, Lens::UiUx, Lens::Docs, Lens::Security]);
        let r = std::thread::scope(|s| {
            let h = s.spawn(|| study(&f, &reg, 1, &mut g));
            f.wait_until("the fourth run", |st| st.runs.len() == 4 && st.in_flight == 1);
            let saved = store::load_studies(&f.store()).unwrap();
            assert_eq!(parts(&saved[0]), 3, "three results are on disk while the fourth runs");
            assert!(reg.stop(1));
            h.join().unwrap()
        });
        assert_eq!(r, Err(RunFail::Stopped));
        let saved = store::load_studies(&f.store()).unwrap();
        assert_eq!(parts(&saved[0]), 3);
        assert!(saved[0].lenses.contains_key(&Lens::Code) && saved[0].lenses.contains_key(&Lens::UiUx));
        let st = states(&g);
        assert!(st[..3].iter().all(|s| matches!(s, RowState::Done { .. })));
        assert_eq!(st[3..], [RowState::Waiting, RowState::Waiting]);
    }

    #[test]
    fn a_run_never_gets_a_folder_outside_the_project() {
        let f = Fake::new(&["Zalpha", "Zbeta"]);
        let reg = f.registry();
        let mut g = gen(&[Lens::Docs, Lens::Security]);
        study(&f, &reg, 1, &mut g).unwrap();
        let st = f.st();
        assert_eq!(st.runs.len(), 6);
        for (_, cwd, prompt, _) in &st.runs {
            let c = f.comps.iter().find(|c| prompt.contains(&c.name)).unwrap();
            assert_eq!(cwd, &c.root, "a run starts in its own component's root");
        }
    }

    #[test]
    fn a_limit_ends_the_study_and_keeps_what_finished() {
        let mut f = Fake::new(&["app"]);
        f.at_once = 1;
        let reg = f.registry();
        f.say(&["# This run: the UI/UX lens"], vec![Say::Run(claude_limit())]);
        let mut g = gen(&[Lens::Code, Lens::UiUx, Lens::Docs]);
        let r = study(&f, &reg, 1, &mut g);
        let text = format!("claude: You've hit your limit (resets at {})", local_hhmm(RESETS));
        assert_eq!(r, Err(RunFail::Limit { text: text.clone() }));
        assert_eq!(f.prompts().len(), 3, "nothing new starts and the limit is not retried");
        let saved = store::load_studies(&f.store()).unwrap();
        assert!(saved[0].survey.is_some());
        assert_eq!(saved[0].lenses.keys().collect::<Vec<_>>(), [&Lens::Code], "a limit is no lens result");
        let st = states(&g);
        assert_eq!(st[2], RowState::Failed { reason: text });
        assert_eq!(st[3], RowState::Waiting);
    }

    #[test]
    fn a_run_that_fails_twice_names_the_run() {
        let f = Fake::new(&["app"]);
        let reg = f.registry();
        f.say(&[SURVEY], vec![Say::Answer("x".into()), Say::Exit(RunExit::Failed("one\n\nOops: it broke\n".into()))]);
        let r = study(&f, &reg, 1, &mut gen(&[Lens::Docs]));
        assert_eq!(r, Err(RunFail::Failed("app, Survey: Oops: it broke".into())));

        let f = Fake::new(&["app"]);
        let reg = f.registry();
        f.say(&[SECURITY], vec![Say::Exit(RunExit::TimedOut), Say::Exit(RunExit::Stalled { silent_secs: 1500 })]);
        let studies = study(&f, &reg, 1, &mut gen(&[Lens::Security])).unwrap();
        let reason = "app, Security: went silent for 25 minutes".to_string();
        assert_eq!(studies[0].lenses[&Lens::Security], LensResult::Failed { reason });
    }

    #[test]
    fn the_progress_is_reported_at_most_once_a_second() {
        let mut f = Fake::new(&["app"]);
        f.at_once = 1;
        let reg = f.registry();
        let lines = vec![(0, "a"), (0, "b"), (0, "c"), (1500, "d"), (1600, "e"), (2600, "f"), (2700, "g")];
        f.say(&[SURVEY], vec![Say::Lines(lines)]);
        let mut g = gen(&[Lens::Docs]);
        study(&f, &reg, 1, &mut g).unwrap();
        let st = f.st();
        let mut line_only = 0;
        for w in st.reports.windows(2) {
            if w[1].1 == w[0].1 {
                line_only += 1;
                assert!(w[1].0 - w[0].0 >= 1000, "two reports of lines {} ms apart", w[1].0 - w[0].0);
                assert!(!w[1].2.is_empty() && w[1].2.iter().all(|(row, _)| *row == 0));
            }
        }
        assert!(line_only >= 1, "the lines were reported");
        // Every change of a row's state was reported.
        let mut seen: Vec<Vec<RowState>> = Vec::new();
        for (_, rows, _) in &st.reports {
            let s: Vec<RowState> = rows.iter().map(|r| r.state.clone()).collect();
            if seen.last() != Some(&s) {
                seen.push(s);
            }
        }
        use RowState::*;
        assert_eq!(
            seen,
            vec![
                vec![Waiting, Waiting],
                vec![Running, Waiting],
                vec![Done { secs: 2 }, Waiting],
                vec![Done { secs: 2 }, Running],
                vec![Done { secs: 2 }, Done { secs: 0 }],
            ]
        );
        assert!(st.reports.last().unwrap().2.is_empty(), "no line is left once nothing runs");
    }

    #[test]
    fn a_panic_in_a_run_is_a_failed_row() {
        let f = Fake::new(&["app"]);
        let reg = f.registry();
        f.say(&[SECURITY], vec![Say::Panic]);
        let mut g = gen(&Lens::ALL);
        let studies = study(&f, &reg, 1, &mut g).unwrap();
        let reason = "app, Security: the run broke inside Mezkaa".to_string();
        assert_eq!(studies[0].lenses[&Lens::Security], LensResult::Failed { reason: reason.clone() });
        assert_eq!(g.rows[4].state, RowState::Failed { reason });
        assert_eq!(f.prompts().len(), 7);
        assert_eq!(reg.running(), Some(1), "the stage leaves the claim to its caller");
    }

    #[test]
    fn an_unreadable_studies_file_stops_the_study_and_is_left_alone() {
        let f = Fake::new(&["app"]);
        let reg = f.registry();
        std::fs::create_dir_all(f.store()).unwrap();
        std::fs::write(f.store().join("studies.json"), "nope").unwrap();
        let r = study(&f, &reg, 1, &mut gen(&Lens::ALL));
        match r {
            Err(RunFail::Failed(e)) => assert!(e.starts_with("studies.json could not be read"), "{e}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(std::fs::read_to_string(f.store().join("studies.json")).unwrap(), "nope");
        assert!(!f.store().join("generation.json").exists());
        assert!(f.prompts().is_empty());
    }

    #[test]
    fn no_component_is_said_in_words() {
        let f = Fake::new(&[]);
        let reg = f.registry();
        let r = study(&f, &reg, 1, &mut gen(&Lens::ALL));
        assert_eq!(r, Err(RunFail::Failed("This project has no component.".into())));
        assert!(!f.store().exists());
    }

    #[test]
    fn at_once_zero_still_runs_one_at_a_time() {
        let mut f = Fake::new(&["app"]);
        f.at_once = 0;
        let reg = f.registry();
        let studies = study(&f, &reg, 1, &mut gen(&[Lens::Docs, Lens::Security])).unwrap();
        assert_eq!(f.prompts().len(), 3);
        assert_eq!(f.st().peak, 1);
        assert_eq!(studies[0].lenses.len(), 2);
    }

    // Start, the stops, Continue (Task 8).

    /// What `start` says to `f`, with nothing written and nothing run.
    fn refused(f: Fake, reg: &Registry, direction: &str, lenses: &[Lens]) -> String {
        let (d, _) = f.shared();
        let e = start(d.clone(), reg.clone(), 1, direction.into(), lenses.to_vec(), false, Box::new(())).unwrap_err();
        assert!(!d.store().join("generation.json").exists(), "{e}: a generation was written");
        assert!(d.prompts().is_empty(), "{e}: something ran");
        e
    }

    fn empty_the_code_of(f: &Fake, name: &str) {
        let root = f.comps.iter().find(|c| c.name == name).unwrap().root.clone();
        std::fs::remove_dir_all(root.join("Sources")).unwrap();
    }

    #[test]
    fn start_refuses_with_no_code_and_no_idea() {
        let free = Registry::default();
        let f = Fake::new(&["app"]);
        empty_the_code_of(&f, "app");
        assert_eq!(
            refused(f, &free, "", &[Lens::Docs]),
            "This project has no code and no idea brief yet. Brainstorm it in Chat: type $project-start, and finish with $project-end."
        );
        assert!(free.running().is_none(), "no claim was taken");
        // An empty idea file is none; a written one lets it start.
        let f = Fake::new(&["app"]);
        empty_the_code_of(&f, "app");
        let dir = f.comps[0].root.join(".mezkaa/idea");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("idea.md"), "").unwrap();
        assert_eq!(refused(f, &free, "", &[Lens::Docs]), NO_CODE_NO_IDEA);
        let f = Fake::new(&["app", "web"]);
        empty_the_code_of(&f, "app");
        assert!(no_code_no_idea(&f, &f.comps[..1]));
        assert!(!no_code_no_idea(&f, &f.comps));
    }

    #[test]
    fn study_skips_a_component_with_no_code() {
        let f = Fake::new(&["app", "zzcomp"]);
        empty_the_code_of(&f, "zzcomp");
        let reg = f.registry();
        let mut g = gen(&[Lens::Docs]);
        let studies = study(&f, &reg, 1, &mut g).unwrap();
        assert_eq!(studies.len(), 2);
        assert!(!studies[0].is_no_code());
        assert!(studies[1].is_no_code());
        assert_eq!(studies[1].survey.as_ref().unwrap().summary, "No code yet: work from the idea brief.");
        assert!(studies[1].lenses.is_empty());
        assert!(g.rows.iter().all(|r| r.component != "zzcomp"), "no row for it: {:?}", g.rows);
        assert!(f.prompts().iter().all(|p| !p.contains("zzcomp")), "no run was made for it");
    }

    #[test]
    fn a_no_code_study_is_not_reused_once_code_arrives() {
        let f = Fake::new(&["app"]);
        let reg = f.registry();
        let root = f.comps[0].root.to_string_lossy().into_owned();
        let dir = f.store_dir(1).unwrap();
        store::save_studies(&dir, &[ComponentStudy::no_code("app", &root, Some("abc".into()))]).unwrap();
        // The fake's component has code and the same HEAD ("abc").
        let mut g = gen(&[Lens::Docs]);
        let studies = study(&f, &reg, 1, &mut g).unwrap();
        assert!(!studies[0].is_no_code());
        assert!(g.rows.iter().any(|r| r.component == "app" && r.label == Part::Survey.label() && r.state != RowState::Reused), "the survey runs");
        assert!(!f.prompts().is_empty());
    }

    #[test]
    fn start_refuses_with_words() {
        let free = Registry::default();
        let docs = [Lens::Docs];
        let mut f = Fake::new(&["app"]);
        f.no_base = true;
        assert_eq!(refused(f, &free, "", &docs), "Mezkaa's data folder is not known.");
        assert_eq!(refused(Fake::new(&[]), &free, "", &docs), "This project has no component.");
        let f = Fake::new(&["app", "web"]);
        let gone = f.comps[1].root.clone();
        std::fs::remove_dir_all(&gone).unwrap();
        assert_eq!(refused(f, &free, "", &docs), format!("web's folder is gone: {}", gone.display()));
        let long = "é".repeat(2001);
        assert_eq!(refused(Fake::new(&["app"]), &free, &long, &docs), "Keep the direction under 2,000 characters.");
        assert_eq!(refused(Fake::new(&["app"]), &free, "", &[]), "Tick at least one lens.");
        let mut f = Fake::new(&["app"]);
        f.engines = Err("No engine is enabled. Turn one on in Settings.".into());
        assert_eq!(refused(f, &free, "", &docs), "No engine is enabled. Turn one on in Settings.");
        let mut f = Fake::new(&["app"]);
        f.cannot = vec!["claude"];
        assert_eq!(refused(f, &free, "", &docs), NO_BAHES);
        let busy = Registry::default();
        busy.claim(2, "Other").unwrap();
        assert_eq!(refused(Fake::new(&["app"]), &busy, "", &docs), "A roadmap is being generated for Other. Wait for it or stop it.");
        assert_eq!(busy.running(), Some(2), "the other generation keeps its claim");
        assert_eq!(free.running(), None);
        // 2,000 characters is allowed.
        let (d, reg) = Fake::new(&["app"]).shared();
        start_thread(d.clone(), reg.clone(), 1, "é".repeat(2000), docs.to_vec(), false).unwrap().join().unwrap();
        assert_eq!(d.generation().direction.chars().count(), 2000);
    }

    #[test]
    fn a_broken_roadmap_file_refuses_a_start_and_is_left_alone() {
        let (d, reg) = Fake::new(&["app"]).shared();
        std::fs::create_dir_all(d.store()).unwrap();
        std::fs::write(d.store().join("roadmap.json"), "{\"features\": [").unwrap();
        let e = start(d.clone(), reg.clone(), 1, String::new(), vec![Lens::Docs], false, Box::new(())).unwrap_err();
        assert!(e.starts_with("roadmap.json could not be read"), "{e}");
        assert_eq!(std::fs::read(d.store().join("roadmap.json")).unwrap(), b"{\"features\": [");
        assert!(!d.store().join("generation.json").exists());
        assert_eq!(reg.running(), None);
        assert!(d.prompts().is_empty());
    }

    #[test]
    fn a_broken_generation_or_studies_file_refuses_a_start_and_is_left_alone() {
        for name in ["generation.json", "studies.json"] {
            let (d, reg) = Fake::new(&["app"]).shared();
            std::fs::create_dir_all(d.store()).unwrap();
            std::fs::write(d.store().join(name), "nope").unwrap();
            let e = start(d.clone(), reg.clone(), 1, String::new(), vec![Lens::Docs], false, Box::new(())).unwrap_err();
            assert!(e.starts_with(&format!("{name} could not be read")), "{e}");
            assert_eq!(std::fs::read_to_string(d.store().join(name)).unwrap(), "nope");
            assert_eq!(std::fs::read_dir(d.store()).unwrap().count(), 1, "nothing else was written");
            assert_eq!(reg.running(), None);
            let e = resume(d.clone(), reg.clone(), 1, Box::new(())).unwrap_err();
            assert!(e.starts_with(&format!("{name} could not be read")), "{e}");
            assert_eq!(std::fs::read_to_string(d.store().join(name)).unwrap(), "nope");
            assert_eq!(reg.running(), None);
            assert!(d.prompts().is_empty());
        }
    }

    #[test]
    fn a_generation_stops_at_the_understanding_and_tells_once() {
        let (d, reg) = Fake::new(&["app", "web"]).shared();
        go(&d, &reg);
        let g = d.generation();
        assert_eq!(g.status, Status::WaitsUnderstanding);
        assert!(!g.understood);
        assert_eq!(d.told(), vec![Told::Understanding]);
        assert_eq!(reg.running(), None, "the registry is free at the first stop");
        assert!(d.st().changed >= 1);
        let u = d.roadmap().understanding.expect("the understanding is stored");
        assert_eq!(u.product.text, "P-PRODUCT");
        assert_eq!(labels(&g), ["Survey", "Documentation", "Survey", "Documentation", "Understanding"]);
        let ur = row(&g, "Understanding");
        assert_eq!((ur.stage, ur.engine.as_str(), ur.component.as_str()), (Stage::Understanding, "claude", ""));
        assert!(matches!(ur.state, RowState::Done { .. }));
        let st = d.st();
        let run = st.runs.iter().find(|r| r.2.contains(UNDERSTANDING_RUN)).unwrap();
        assert_eq!((run.0.as_str(), &run.1), ("claude", &d.comps[0].root), "Bahes, in the first component");
        assert_eq!(run.3.timeout, Duration::from_secs(20 * 60));
        assert_eq!(st.runs.iter().filter(|r| r.2.contains(UNDERSTANDING_RUN)).count(), 1);
        assert!(st.runs.iter().all(|r| !r.2.contains(DRAFT_RUN)), "nothing of stage 3 runs");
    }

    #[test]
    fn continue_from_the_first_stop_ends_with_a_roadmap() {
        let (d, reg) = Fake::new(&["app"]).shared();
        go(&d, &reg);
        cont(&d, &reg);
        assert_eq!(d.told(), vec![Told::Understanding, Told::Ready { features: 2 }]);
        let g = d.generation();
        assert_eq!(g.status, Status::Done);
        assert!(g.understood);
        assert_eq!(reg.running(), None);
        let r = d.roadmap();
        let ids: Vec<&str> = r.features.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, ["TIDE-1", "TIDE-2"]);
        assert_eq!(d.reserved(), [2], "the settled features' ids are reserved in one call");
        assert!(r.features.iter().all(|f| f.fresh && f.decision == Decision::Undecided));
        assert_eq!(r.next_n, 0, "the old counter is not used");
        assert_eq!(r.understanding.as_ref().unwrap().product.text, "P-PRODUCT", "the understanding stays");
        assert!(r.notes.contains(&Note::FindingsLeftOut { count: 1 }), "{:?}", r.notes);
        assert_eq!(labels(&g), ["Survey", "Documentation", "Understanding", "Draft", "Naqed's challenge", "Ruling"]);
        assert!(g.rows[..2].iter().all(|r| r.state == RowState::Reused), "{:?}", g.rows);
        assert!(g.rows[2..].iter().all(|r| matches!(r.state, RowState::Done { .. })), "the understanding ran in this generation: {:?}", g.rows);
        assert_eq!((row(&g, "Draft").engine.as_str(), row(&g, "Naqed's challenge").engine.as_str()), ("claude", "codex"));
        assert_eq!(d.count(UNDERSTANDING_RUN), 1);
        assert_eq!(d.count(SURVEY), 1, "the study was not run again");
    }

    #[test]
    fn a_refused_reservation_stops_the_generation_and_writes_no_feature() {
        let mut f = Fake::new(&["app"]);
        f.refuse_ids = Some("database is locked".into());
        let (d, reg) = f.shared();
        go(&d, &reg);
        cont(&d, &reg);
        assert_eq!(d.generation().status, Status::Stopped { reason: "database is locked".into(), by_user: false });
        assert_eq!(d.told().last(), Some(&Told::Stopped { reason: "database is locked".into() }));
        assert!(d.roadmap().features.is_empty(), "no feature was written without its id");
        assert_eq!(reg.running(), None);
    }

    #[test]
    fn the_users_understanding_reaches_the_draft_prompt() {
        let (d, reg) = Fake::new(&["app"]).shared();
        go(&d, &reg);
        let mut r = d.roadmap();
        let u = r.understanding.as_mut().unwrap();
        let edit = crate::roadmap::UnderstandingEdit::AddLine {
            list: crate::roadmap::ListKind::Missing,
            text: "Nothing finds duplicate files".into(),
            why: String::new(),
        };
        crate::roadmap::apply_edit(u, edit).unwrap();
        store::save_roadmap(&d.store(), &r).unwrap();
        cont(&d, &reg);
        let p = d.prompt_of(DRAFT_RUN);
        assert!(p.contains("Nothing finds duplicate files (the user's, a fact)"), "{p}");
        assert!(d.roadmap().understanding.unwrap().missing.iter().any(|l| l.yours), "the user's line is kept");
    }

    #[test]
    fn naqed_runs_on_its_own_engine_with_the_draft() {
        let mut f = Fake::new(&["app"]);
        f.engines = Ok(eng("codex", "claude", "codex", "claude"));
        let (d, reg) = f.shared();
        go(&d, &reg);
        cont(&d, &reg);
        let st = d.st();
        let engine_of = |key: &str| st.runs.iter().find(|r| r.2.contains(key)).map(|r| r.0.clone()).unwrap();
        assert_eq!(engine_of(DRAFT_RUN), "codex");
        assert_eq!(engine_of(UNDERSTANDING_RUN), "codex");
        assert_eq!(engine_of(RULING_RUN), "codex");
        assert_eq!(engine_of(CHALLENGE_RUN), "claude");
        let c = &st.runs.iter().find(|r| r.2.contains(CHALLENGE_RUN)).unwrap().2;
        assert!(c.contains("Alpha feature") && c.contains("Beta feature"), "{c}");
    }

    #[test]
    fn the_same_engine_for_both_roles_still_challenges() {
        let mut f = Fake::new(&["app"]);
        f.engines = Ok(eng("claude", "claude", "claude", "claude"));
        let (d, reg) = f.shared();
        go(&d, &reg);
        cont(&d, &reg);
        assert_eq!(d.count(CHALLENGE_RUN), 1);
        let st = d.st();
        assert_eq!(st.runs.iter().find(|r| r.2.contains(CHALLENGE_RUN)).unwrap().0, "claude");
        drop(st);
        assert!(!d.roadmap().notes.iter().any(|n| matches!(n, Note::NotChallenged { .. })));
    }

    #[test]
    fn a_failed_challenge_does_not_stop_the_generation() {
        let (d, reg) = Fake::new(&["app"]).shared();
        d.say(&[CHALLENGE_RUN], vec![Say::Answer("garbage".into()), Say::Answer("garbage".into())]);
        go(&d, &reg);
        cont(&d, &reg);
        let g = d.generation();
        assert_eq!(g.status, Status::Done);
        let why = "Naqed's challenge: the answer has no mezkaa-roadmap block".to_string();
        assert_eq!(g.challenge_failed.as_deref(), Some(why.as_str()));
        assert_eq!(row(&g, "Naqed's challenge").state, RowState::Failed { reason: why.clone() });
        assert!(d.roadmap().notes.contains(&Note::NotChallenged { reason: why }));
        assert_eq!(d.told().last(), Some(&Told::Ready { features: 2 }));
    }

    #[test]
    fn with_no_failure_and_no_challenge_there_is_no_ruling_run() {
        // Naqed's engine cannot read a project (bard): no challenge run, no ruling.
        let mut f = Fake::new(&["app"]);
        f.engines = Ok(eng("claude", "bard", "claude", "bard"));
        f.cannot = vec!["bard"];
        let (d, reg) = f.shared();
        go(&d, &reg);
        cont(&d, &reg);
        assert_eq!(d.count(CHALLENGE_RUN), 0);
        assert_eq!(d.count(RULING_RUN), 0);
        let g = d.generation();
        assert_eq!(g.status, Status::Done);
        let why = "Naqed's engine cannot read a project".to_string();
        assert_eq!(row(&g, "Naqed's challenge").state, RowState::Failed { reason: why.clone() });
        assert!(g.rows.iter().all(|r| r.label != "Ruling"), "no ruling row");
        let r = d.roadmap();
        assert!(r.notes.contains(&Note::NotChallenged { reason: why }));
        assert_eq!(r.features.len(), 2);
        assert_eq!(d.told().last(), Some(&Told::Ready { features: 2 }));
    }

    #[test]
    fn a_challenge_is_always_answered_by_a_ruling() {
        let (d, reg) = Fake::new(&["app"]).shared();
        go(&d, &reg);
        cont(&d, &reg);
        assert_eq!(d.count(RULING_RUN), 1);
        let p = d.prompt_of(RULING_RUN);
        assert!(p.contains("M-FINE"), "the ruling is shown Naqed's answer");
        assert!(matches!(row(&d.generation(), "Ruling").state, RowState::Done { .. }));
    }

    #[test]
    fn stop_then_continue_runs_only_what_is_missing() {
        let (d, reg) = Fake::new(&["app"]).shared();
        go(&d, &reg);
        d.say(&[CHALLENGE_RUN], vec![Say::Block]);
        let changed = d.st().changed;
        let h = resume_thread(d.clone(), reg.clone(), 1).unwrap();
        wait_for_run(&d, CHALLENGE_RUN);
        assert_eq!(d.st().changed, changed + 1, "resume says the generation changed once it is stored");
        stop(&*d, &reg, 1);
        h.join().unwrap();
        let g = d.generation();
        assert_eq!(g.status, by_you());
        assert!(g.draft.is_some() && g.challenge.is_none());
        assert_eq!(row(&g, "Naqed's challenge").state, RowState::Waiting);
        assert_eq!(reg.running(), None);
        cont(&d, &reg);
        assert_eq!(d.count(DRAFT_RUN), 1, "the draft's prompt is not seen twice");
        assert_eq!(d.count(CHALLENGE_RUN), 2);
        assert_eq!(d.count(RULING_RUN), 1);
        let g = d.generation();
        assert_eq!(g.status, Status::Done);
        assert_eq!(row(&g, "Draft").state, RowState::Reused);
        assert_eq!(d.told(), vec![Told::Understanding, Told::Ready { features: 2 }]);
    }

    #[test]
    fn a_stop_during_the_draft_then_continue_runs_the_draft_once_more_and_not_the_study() {
        let (d, reg) = Fake::new(&["app"]).shared();
        go(&d, &reg);
        d.say(&[DRAFT_RUN], vec![Say::Block]);
        let h = resume_thread(d.clone(), reg.clone(), 1).unwrap();
        wait_for_run(&d, DRAFT_RUN);
        stop(&*d, &reg, 1);
        h.join().unwrap();
        assert_eq!(d.generation().status, by_you());
        assert!(d.generation().draft.is_none());
        cont(&d, &reg);
        assert_eq!(d.count(DRAFT_RUN), 2);
        assert_eq!(d.count(UNDERSTANDING_RUN), 1, "one understanding prompt in total");
        assert_eq!(d.count(SURVEY), 1);
        let g = d.generation();
        assert_eq!(g.status, Status::Done);
        assert!(g.rows[..2].iter().all(|r| r.state == RowState::Reused), "{:?}", g.rows);
        assert!(matches!(row(&g, "Understanding").state, RowState::Done { .. }), "{:?}", g.rows);
        assert_eq!(labels(&g), ["Survey", "Documentation", "Understanding", "Draft", "Naqed's challenge", "Ruling"]);
        assert_eq!(d.told(), vec![Told::Understanding, Told::Ready { features: 2 }], "the first stop is not told twice");
    }

    #[test]
    fn a_draft_that_finished_as_the_user_stopped_is_kept() {
        let (d, reg) = Fake::new(&["app"]).shared();
        go(&d, &reg);
        d.say(&[DRAFT_RUN], vec![Say::StopThen(draft_answer(&[alpha(), beta()], &[]))]);
        cont(&d, &reg);
        let g = d.generation();
        assert_eq!(g.status, by_you());
        assert!(g.draft.is_some(), "the finished run's result is stored");
        assert_eq!(d.count(CHALLENGE_RUN), 0, "nothing starts after the stop");
        assert_eq!(d.told(), vec![Told::Understanding]);
        cont(&d, &reg);
        assert_eq!(d.count(DRAFT_RUN), 1);
        assert_eq!(d.generation().status, Status::Done);
    }

    #[test]
    fn a_stop_as_the_understanding_ends_still_reaches_the_first_stop() {
        let (d, reg) = Fake::new(&["app"]).shared();
        d.say(&[UNDERSTANDING_RUN], vec![Say::StopThen(understanding_answer())]);
        go(&d, &reg);
        assert_eq!(d.generation().status, Status::WaitsUnderstanding);
        assert_eq!(d.told(), vec![Told::Understanding]);
        assert_eq!(reg.running(), None);
    }

    #[test]
    fn continue_pressed_twice_starts_one_pipeline() {
        let (d, reg) = Fake::new(&["app"]).shared();
        go(&d, &reg);
        d.say(&[DRAFT_RUN], vec![Say::Block]);
        let h = resume_thread(d.clone(), reg.clone(), 1).unwrap();
        wait_for_run(&d, DRAFT_RUN);
        let e = resume(d.clone(), reg.clone(), 1, Box::new(())).unwrap_err();
        assert_eq!(e, "A roadmap is being generated for Tidepool. Wait for it or stop it.");
        stop(&*d, &reg, 1);
        h.join().unwrap();
        assert_eq!(d.count(DRAFT_RUN), 1);
    }

    #[test]
    fn stop_at_the_first_stop_changes_nothing() {
        let (d, reg) = Fake::new(&["app"]).shared();
        go(&d, &reg);
        let before = std::fs::read(d.store().join("generation.json")).unwrap();
        stop(&*d, &reg, 1);
        assert_eq!(std::fs::read(d.store().join("generation.json")).unwrap(), before);
        assert_eq!(reg.running(), None);
        assert!(!reg.stopped(1));
        cont(&d, &reg);
        assert_eq!(d.generation().status, Status::Done, "Continue still works");
    }

    #[test]
    fn a_limit_stops_with_the_engines_words_and_tells() {
        let (d, reg) = Fake::new(&["app"]).shared();
        go(&d, &reg);
        d.say(&[DRAFT_RUN], vec![Say::Run(claude_limit())]);
        cont(&d, &reg);
        let text = format!("claude: You've hit your limit (resets at {})", local_hhmm(RESETS));
        let g = d.generation();
        assert_eq!(g.status, Status::Stopped { reason: text.clone(), by_user: false });
        assert_eq!(row(&g, "Draft").state, RowState::Failed { reason: text.clone() });
        assert_eq!(d.told(), vec![Told::Understanding, Told::Stopped { reason: text }]);
        assert_eq!(d.count(DRAFT_RUN), 1, "a limit is not retried");
        assert_eq!(reg.running(), None);
        // The next day: the draft runs.
        cont(&d, &reg);
        assert_eq!(d.generation().status, Status::Done);
    }

    #[test]
    fn a_limit_during_the_ruling_reuses_draft_and_challenge() {
        let (d, reg) = Fake::new(&["app"]).shared();
        go(&d, &reg);
        d.say(&[RULING_RUN], vec![Say::Run(claude_limit())]);
        cont(&d, &reg);
        let text = format!("claude: You've hit your limit (resets at {})", local_hhmm(RESETS));
        assert_eq!(d.generation().status, Status::Stopped { reason: text, by_user: false });
        cont(&d, &reg);
        assert_eq!((d.count(DRAFT_RUN), d.count(CHALLENGE_RUN), d.count(RULING_RUN)), (1, 1, 2));
        let g = d.generation();
        assert_eq!(g.status, Status::Done);
        assert_eq!((&row(&g, "Draft").state, &row(&g, "Naqed's challenge").state), (&RowState::Reused, &RowState::Reused));
    }

    #[test]
    fn the_user_stopping_tells_nothing() {
        let (d, reg) = Fake::new(&["app"]).shared();
        d.say(&[UNDERSTANDING_RUN], vec![Say::Block]);
        let h = start_thread(d.clone(), reg.clone(), 1, String::new(), vec![Lens::Docs], false).unwrap();
        wait_for_run(&d, UNDERSTANDING_RUN);
        stop(&*d, &reg, 1);
        h.join().unwrap();
        assert!(d.told().is_empty());
        let g = d.generation();
        assert_eq!(g.status, by_you());
        assert_eq!(row(&g, "Understanding").state, RowState::Waiting);
        assert_eq!(reg.running(), None);
        assert!(d.roadmap().understanding.is_none());
        // Continue: the study is reused, the understanding runs and the first stop is told once.
        cont(&d, &reg);
        assert_eq!(d.generation().status, Status::WaitsUnderstanding);
        assert_eq!(d.told(), vec![Told::Understanding]);
        assert_eq!((d.count(SURVEY), d.count(UNDERSTANDING_RUN)), (1, 2));
    }

    #[test]
    fn a_broken_roadmap_file_at_the_first_stop_refuses_continue() {
        let (d, reg) = Fake::new(&["app"]).shared();
        go(&d, &reg);
        let g = std::fs::read(d.store().join("generation.json")).unwrap();
        std::fs::write(d.store().join("roadmap.json"), "{\"understanding\": ").unwrap();
        let e = resume(d.clone(), reg.clone(), 1, Box::new(())).unwrap_err();
        assert!(e.starts_with("roadmap.json could not be read"), "{e}");
        assert_eq!(std::fs::read(d.store().join("generation.json")).unwrap(), g, "nothing was written");
        assert_eq!(std::fs::read_to_string(d.store().join("roadmap.json")).unwrap(), "{\"understanding\": ");
        assert_eq!(reg.running(), None);
        assert_eq!(d.count(DRAFT_RUN), 0);
    }

    #[test]
    fn a_running_rows_line_is_reported() {
        let (d, reg) = Fake::new(&["app"]).shared();
        d.say(&[UNDERSTANDING_RUN], vec![Say::Lines(vec![(5000, "reading Sources/A.swift")])]);
        go(&d, &reg);
        let st = d.st();
        let line = vec![(2, "reading Sources/A.swift".to_string())];
        assert!(st.reports.iter().any(|(_, rows, lines)| *lines == line && rows[2].state == RowState::Running), "{:?}", st.reports);
        assert!(st.reports.last().unwrap().2.is_empty(), "no line is left once nothing runs");
        drop(st);
        assert!(reg.lines(1).is_empty());
    }

    #[test]
    fn continue_after_the_understanding_run_failed_runs_it_again() {
        let (d, reg) = Fake::new(&["app"]).shared();
        d.say(&[UNDERSTANDING_RUN], vec![Say::Answer("garbage".into()), Say::Answer("garbage".into())]);
        go(&d, &reg);
        let why = "Understanding: the answer has no mezkaa-roadmap block".to_string();
        let g = d.generation();
        assert_eq!(g.status, Status::Stopped { reason: why.clone(), by_user: false });
        assert_eq!(row(&g, "Understanding").state, RowState::Failed { reason: why.clone() });
        assert_eq!(d.told(), vec![Told::Stopped { reason: why.clone() }]);
        cont(&d, &reg);
        assert_eq!(d.generation().status, Status::WaitsUnderstanding);
        assert_eq!(d.told(), vec![Told::Stopped { reason: why }, Told::Understanding]);
        assert_eq!(d.count(UNDERSTANDING_RUN), 3);
        assert_eq!(d.count(SURVEY), 1);
    }

    #[test]
    fn the_ruling_is_checked_and_what_still_fails_is_left_out_with_its_check() {
        let (d, reg) = Fake::new(&["app"]).shared();
        go(&d, &reg);
        let gamma = feat("gamma", "Gamma feature", json!({"path": "Nowhere.swift"}));
        d.say(&[RULING_RUN], vec![Say::Answer(draft_answer(&[alpha(), gamma], &[]))]);
        cont(&d, &reg);
        let r = d.roadmap();
        let titles: Vec<&str> = r.features.iter().map(|f| f.title.as_str()).collect();
        assert_eq!(titles, ["Alpha feature"]);
        assert_eq!(r.left_out, vec![LeftOut { title: "Gamma feature".into(), check: "no evidence that exists (Nowhere.swift)".into() }]);
        assert_eq!(d.told().last(), Some(&Told::Ready { features: 1 }));
    }

    #[test]
    fn a_second_generation_keeps_the_users_decisions() {
        let (d, reg) = Fake::new(&["app"]).shared();
        go(&d, &reg);
        cont(&d, &reg);
        let mut r = d.roadmap();
        crate::roadmap_features::decide(&mut r, "TIDE-1", Decision::Kept).unwrap();
        crate::roadmap_features::decide(&mut r, "TIDE-2", Decision::Dropped).unwrap();
        store::save_roadmap(&d.store(), &r).unwrap();
        let before: Vec<Feature> = r.features.iter().cloned().map(|mut f| {
            f.fresh = false;
            f
        }).collect();
        let again = feat("beta-again", "Beta feature", json!({"path": "Sources/A.swift"}));
        d.say(&[DRAFT_RUN], vec![Say::Answer(draft_answer(std::slice::from_ref(&again), &[]))]);
        d.say(&[RULING_RUN], vec![Say::Answer(draft_answer(&[again], &[]))]);
        start_thread(d.clone(), reg.clone(), 1, "focus on cleanup".into(), vec![Lens::Docs], false).unwrap().join().unwrap();
        assert_eq!(d.generation().status, Status::WaitsUnderstanding);
        cont(&d, &reg);
        let r = d.roadmap();
        assert_eq!(r.features, before, "the kept and the dropped feature are exactly as they were");
        assert_eq!(r.left_out, vec![LeftOut { title: "Beta feature".into(), check: "the user dropped \"Beta feature\"".into() }]);
        assert_eq!(r.direction, "focus on cleanup");
        assert_eq!(d.count(SURVEY), 1, "the study of the same commit is reused");
        assert_eq!(d.told().last(), Some(&Told::Ready { features: 0 }));
        let p = d.prompt_of(DRAFT_RUN);
        assert!(p.contains("- TIDE-1 Alpha feature"), "the kept feature is shown as staying");
        assert_eq!(d.reserved(), [2], "a generation that keeps nothing new takes no number");
    }

    #[test]
    fn a_second_generation_adds_new_features_beside_the_users() {
        let (d, reg) = Fake::new(&["app"]).shared();
        let gamma = feat("gamma", "Gamma feature", json!({"path": "Sources/A.swift", "component": "app"}));
        let three = draft_answer(&[alpha(), beta(), gamma], &[]);
        d.say(&[DRAFT_RUN], vec![Say::Answer(three.clone())]);
        d.say(&[RULING_RUN], vec![Say::Answer(three)]);
        go(&d, &reg);
        cont(&d, &reg);
        // The user: keeps TIDE-1, drops TIDE-2, edits the undecided TIDE-3, adds TIDE-4 by hand.
        let mut r = d.roadmap();
        assert_eq!(r.features.iter().map(|f| f.id.as_str()).collect::<Vec<_>>(), ["TIDE-1", "TIDE-2", "TIDE-3"]);
        crate::roadmap_features::decide(&mut r, "TIDE-1", Decision::Kept).unwrap();
        crate::roadmap_features::decide(&mut r, "TIDE-2", Decision::Dropped).unwrap();
        let retitle = crate::roadmap_features::FeatureEdit { title: Some("Gamma, edited".into()), ..Default::default() };
        crate::roadmap_features::edit(&mut r, "TIDE-3", retitle).unwrap();
        let mut by_hand = || -> Result<String, String> { Ok(d.reserve(1, 1)?.remove(0)) };
        assert_eq!(crate::roadmap_features::add_by_hand(&mut r, "Hand feature", "Mine.", &mut by_hand).unwrap(), "TIDE-4");
        store::save_roadmap(&d.store(), &r).unwrap();
        let before: Vec<Feature> = r
            .features
            .iter()
            .cloned()
            .map(|mut f| {
                f.fresh = false;
                f
            })
            .collect();
        // The new draft repeats the kept and the dropped title and proposes one new feature.
        let kept_again = feat("alpha-again", "Alpha feature", json!({"finding": "docs-1"}));
        let dropped_again = feat("beta-again", "Beta feature", json!({"path": "Sources/A.swift"}));
        let delta = feat("delta", "Delta feature", json!({"path": "Sources/A.swift"}));
        let second = draft_answer(&[kept_again, dropped_again, delta], &[]);
        d.say(&[DRAFT_RUN], vec![Say::Answer(second.clone())]);
        d.say(&[RULING_RUN], vec![Say::Answer(second)]);
        go(&d, &reg);
        cont(&d, &reg);
        let r = d.roadmap();
        assert_eq!(r.features[..4], before[..], "the kept, dropped, edited and hand-made features are as they were");
        assert_eq!(r.features.len(), 5);
        let new = &r.features[4];
        assert_eq!(new.title, "Delta feature");
        assert!(new.fresh && new.decision == Decision::Undecided);
        assert_eq!(new.id, "TIDE-5", "the project counter's next number");
        assert!(!before.iter().any(|f| f.id == new.id));
        assert_eq!(d.reserved(), [3, 1, 1]);
        assert_eq!(
            r.left_out,
            vec![
                LeftOut { title: "Alpha feature".into(), check: "repeats the feature \"Alpha feature\"".into() },
                LeftOut { title: "Beta feature".into(), check: "the user dropped \"Beta feature\"".into() },
            ]
        );
        assert_eq!(d.told().last(), Some(&Told::Ready { features: 1 }));
    }

    #[test]
    fn a_study_that_ran_again_forgets_the_stored_draft() {
        let (d, reg) = Fake::new(&["app"]).shared();
        go(&d, &reg);
        d.say(&[CHALLENGE_RUN], vec![Say::Block]);
        let h = resume_thread(d.clone(), reg.clone(), 1).unwrap();
        wait_for_run(&d, CHALLENGE_RUN);
        stop(&*d, &reg, 1);
        h.join().unwrap();
        assert!(d.generation().draft.is_some());
        // The user commits in the component; the Documentation lens now finds something else.
        *d.head.lock().unwrap() = Some("abd".into());
        let new = r#"{"findings":[{"title":"NEW-FINDING","what":"W","why":"Y","paths":["Sources/A.swift"],"effort":"S","weight":"high"}]}"#;
        d.say(&["# This run: the Documentation lens"], vec![Say::Answer(block(new))]);
        cont(&d, &reg);
        assert_eq!(d.count(SURVEY), 2, "the study ran again");
        assert_eq!(d.count(DRAFT_RUN), 2, "the stored draft is not reused");
        assert!(d.prompt_of(DRAFT_RUN).contains("NEW-FINDING"), "the draft is given the new study");
        assert_eq!(d.count(CHALLENGE_RUN), 2);
        let g = d.generation();
        assert_eq!(g.status, Status::Done);
        assert!(matches!(row(&g, "Draft").state, RowState::Done { .. }));
    }

    #[test]
    fn a_generation_removed_under_the_pipeline_runs_nothing() {
        let f = Fake::new(&["app"]);
        let reg = f.registry();
        pipeline(&f, &reg, 1);
        assert!(f.prompts().is_empty());
        let reason = "The generation was removed. Start again.".to_string();
        assert_eq!(f.generation().status, Status::Stopped { reason: reason.clone(), by_user: false });
        assert_eq!(reg.running(), None);
        assert_eq!(f.told(), vec![Told::Stopped { reason }]);
    }

    #[test]
    fn a_generation_that_proposes_nothing_ends_done_with_no_new_features() {
        let (d, reg) = Fake::new(&["app"]).shared();
        let empty = draft_answer(&[], &[("docs-1", "Covered already")]);
        d.say(&[DRAFT_RUN], vec![Say::Answer(empty.clone())]);
        d.say(&[CHALLENGE_RUN], vec![Say::Answer(block(r#"{"features":[],"left_out":[]}"#))]);
        d.say(&[RULING_RUN], vec![Say::Answer(empty)]);
        go(&d, &reg);
        cont(&d, &reg);
        assert_eq!(d.generation().status, Status::Done);
        assert_eq!(d.told(), vec![Told::Understanding, Told::Ready { features: 0 }]);
        let r = d.roadmap();
        assert!(r.features.is_empty());
        assert_eq!(r.unused.len(), 1);
        assert_eq!(r.unused[0].reason, "Covered already");
    }

    #[test]
    fn findings_that_were_not_shown_are_explained_to_the_user() {
        let (d, reg) = Fake::new(&["app"]).shared();
        let mut s = stored(&d, Some("abc"));
        let many: Vec<Finding> = (0..40)
            .map(|_| Finding { what: "x".repeat(1400), weight: Level::Medium, ..finding(Lens::Code) })
            .collect();
        s.lenses = BTreeMap::from([(Lens::Code, LensResult::Done { findings: many, dropped: 0 })]);
        store::save_studies(&d.store(), &[s]).unwrap();
        let one = feat("one", "One feature", json!({"finding": "code-1"}));
        d.say(&[DRAFT_RUN], vec![Say::Answer(draft_answer(std::slice::from_ref(&one), &[]))]);
        d.say(&[CHALLENGE_RUN], vec![Say::Answer("garbage".into()), Say::Answer("garbage".into())]);
        d.say(&[RULING_RUN], vec![Say::Answer(draft_answer(&[one], &[]))]);
        start_thread(d.clone(), reg.clone(), 1, String::new(), vec![Lens::Code], false).unwrap().join().unwrap();
        cont(&d, &reg);
        assert_eq!(d.generation().status, Status::Done);
        let shown = crate::roadmap_prompt::findings_shown(&store::load_studies(&d.store()).unwrap());
        let unshown: Vec<String> = (1..=40).map(|n| format!("code-{n}")).filter(|id| !shown.contains(id)).collect();
        assert!(!unshown.is_empty() && shown.len() > 1, "the study is larger than the budget");
        let p = d.prompt_of(RULING_RUN);
        for id in &unshown {
            assert!(!p.contains(&format!("the finding {id} is neither used nor explained")), "{id} reached the ruling");
        }
        assert!(p.contains("the finding code-2 is neither used nor explained"), "a shown finding's failure does");
        let r = d.roadmap();
        for id in &unshown {
            let u = r.unused.iter().find(|u| &u.finding.id == id).unwrap_or_else(|| panic!("{id} is not in unused"));
            assert_eq!(u.reason, "Not shown to the draft: the study found more than one run can read.");
        }
        assert_eq!(r.unused.iter().find(|u| u.finding.id == "code-2").unwrap().reason, "no reason given");
        assert_eq!(r.features.len(), 1);
    }

    #[test]
    fn a_panic_in_the_pipeline_releases_the_registry_and_stores_a_stop() {
        let (d, reg) = Fake::new(&["app"]).shared();
        d.say(&[UNDERSTANDING_RUN], vec![Say::Panic]);
        go(&d, &reg);
        assert_eq!(reg.running(), None);
        let g = d.generation();
        let words = "Mezkaa hit an error of its own while generating. Continue runs what is missing.".to_string();
        assert_eq!(g.status, Status::Stopped { reason: words.clone(), by_user: false });
        assert!(g.rows.iter().all(|r| r.state != RowState::Running), "{:?}", g.rows);
        assert!(d.st().changed >= 1);
        assert_eq!(d.told(), vec![Told::Stopped { reason: words }]);
        cont(&d, &reg);
        assert_eq!(d.generation().status, Status::WaitsUnderstanding);
    }

    #[test]
    fn resume_is_refused_with_words() {
        let (d, reg) = Fake::new(&["app"]).shared();
        assert_eq!(resume(d.clone(), reg.clone(), 1, Box::new(())).unwrap_err(), "There is nothing to continue.");
        assert!(!d.store().join("generation.json").exists());
        store::save_generation(&d.store(), &Generation { status: Status::Done, ..Generation::default() }).unwrap();
        assert_eq!(resume(d.clone(), reg.clone(), 1, Box::new(())).unwrap_err(), "There is nothing to continue.");
        assert_eq!(reg.running(), None);
        let stopped = Generation { status: by_you(), lenses: vec![Lens::Docs], ..Generation::default() };
        store::save_generation(&d.store(), &stopped).unwrap();
        let before = std::fs::read(d.store().join("generation.json")).unwrap();
        reg.claim(2, "Other").unwrap();
        assert_eq!(resume(d.clone(), reg.clone(), 1, Box::new(())).unwrap_err(), "A roadmap is being generated for Other. Wait for it or stop it.");
        assert_eq!(std::fs::read(d.store().join("generation.json")).unwrap(), before);
        assert_eq!(reg.running(), Some(2));
        assert!(d.prompts().is_empty());
        let mut f = Fake::new(&["app"]);
        f.no_base = true;
        let (d, reg) = f.shared();
        assert_eq!(resume(d, reg, 1, Box::new(())).unwrap_err(), "Mezkaa's data folder is not known.");
    }

    #[test]
    fn at_launch_skips_a_project_whose_store_does_not_resolve() {
        let f = Fake::new(&["app"]);
        let running = Generation { status: Status::Running, ..Generation::default() };
        for id in [1, 2] {
            store::save_generation(&f.store_dir(id).unwrap(), &running).unwrap();
        }
        let mut f = f;
        f.no_store = vec![1];
        at_launch(&f, &[1, 2]);
        f.no_store.clear();
        assert_eq!(store::load_generation(&f.store_dir(1).unwrap()).unwrap().status, Status::Running, "skipped, left as it is");
        assert!(matches!(store::load_generation(&f.store_dir(2).unwrap()).unwrap().status, Status::Stopped { .. }), "the next project is still stopped");
    }

    #[test]
    fn at_launch_after_move_stops_a_running_generation() {
        let f = Fake::new(&["app"]);
        let old = f.dir.join("old");
        let new = f.store_dir(5).unwrap();
        std::fs::create_dir_all(&old).unwrap();
        store::save_generation(&old, &Generation { status: Status::Running, ..Generation::default() }).unwrap();
        store::move_into_project(&old, &new).unwrap();
        at_launch(&f, &[5]);
        assert!(matches!(store::load_generation(&new).unwrap().status, Status::Stopped { .. }));
    }

    #[test]
    fn at_launch_a_running_generation_is_stopped() {
        let (d, reg) = Fake::new(&["app"]).shared();
        let running = Row {
            stage: Stage::Features,
            component: String::new(),
            label: "Draft".into(),
            engine: "claude".into(),
            state: RowState::Running,
        };
        let g = Generation { status: Status::Running, understood: true, rows: vec![running], ..Generation::default() };
        store::save_generation(&d.store(), &g).unwrap();
        let waits = d.store_dir(3).unwrap();
        store::save_generation(&waits, &Generation { status: Status::WaitsUnderstanding, ..Generation::default() }).unwrap();
        let before = std::fs::read(waits.join("generation.json")).unwrap();
        at_launch(&*d, &[1, 2, 3]);
        let g = d.generation();
        assert_eq!(g.status, Status::Stopped { reason: "Mezkaa was closed".into(), by_user: false });
        assert_eq!(g.rows[0].state, RowState::Waiting);
        assert!(g.understood);
        assert!(!d.store_dir(2).unwrap().exists(), "nothing is written for a project with no generation");
        assert_eq!(std::fs::read(waits.join("generation.json")).unwrap(), before, "the first stop is left as it is");
        assert!(d.told().is_empty());
        // Continue then runs what is missing: the draft.
        store::save_studies(&d.store(), &[stored(&d, Some("abc"))]).unwrap();
        let mut r = Roadmap::default();
        r.understanding = Some(crate::roadmap::read_understanding(&crate::roadmap::read_block(&understanding_answer()).unwrap()).unwrap());
        store::save_roadmap(&d.store(), &r).unwrap();
        let mut g = d.generation();
        g.lenses = vec![Lens::Docs];
        store::save_generation(&d.store(), &g).unwrap();
        d.say(&[DRAFT_RUN], vec![Say::Answer(draft_answer(&[], &[("docs-1", "r")]))]);
        d.say(&[RULING_RUN], vec![Say::Answer(draft_answer(&[], &[("docs-1", "r")]))]);
        cont(&d, &reg);
        assert_eq!(d.generation().status, Status::Done);
        assert_eq!((d.count(SURVEY), d.count(UNDERSTANDING_RUN), d.count(DRAFT_RUN)), (0, 0, 1));
    }

    // Quitting Mezkaa (spec §6.6, §14 check 13): "Mezkaa was closed", never "Stopped by you".

    fn closed() -> Status {
        Status::Stopped { reason: "Mezkaa was closed".into(), by_user: false }
    }

    #[test]
    fn a_quit_marks_closing_and_kills_while_a_users_stop_does_not_mark_closing() {
        let (d, reg) = Fake::new(&["app"]).shared();
        assert!(!reg.stop_for_quit(), "nothing runs: nothing to stop");
        reg.claim(1, "Tidepool").unwrap();
        let h: KillHandle = Arc::new(Mutex::new(None));
        reg.add_kill(1, h.clone());
        assert!(reg.stop(1));
        assert!(reg.stopped(1) && !reg.closing(1), "the user's Stop is no close");
        assert!(reg.stop_for_quit());
        assert!(reg.stopped(1) && reg.closing(1));
        assert!(d.killed(&h));
        reg.release(1);
        assert!(!reg.closing(1), "release forgets the mark");
        reg.claim(1, "Tidepool").unwrap();
        assert!(!reg.closing(1) && !reg.stopped(1), "a new claim starts unmarked");
    }

    #[test]
    fn a_quit_during_the_study_stores_mezkaa_was_closed_and_tells_nothing() {
        let (d, reg) = Fake::new(&["app"]).shared();
        d.say(&[SURVEY], vec![Say::Block]);
        let h = start_thread(d.clone(), reg.clone(), 1, String::new(), vec![Lens::Docs], false).unwrap();
        wait_for_run(&d, SURVEY);
        assert!(reg.stop_for_quit());
        h.join().unwrap();
        let g = d.generation();
        assert_eq!(g.status, closed());
        assert!(d.told().is_empty(), "a close sends no notice: {:?}", d.told());
        assert_eq!(reg.running(), None);
        // After the next launch, Continue works.
        cont(&d, &reg);
        assert_eq!(d.generation().status, Status::WaitsUnderstanding);
        assert_eq!(d.told(), vec![Told::Understanding]);
    }

    #[test]
    fn a_quit_during_a_later_stage_stores_mezkaa_was_closed_and_tells_nothing() {
        let (d, reg) = Fake::new(&["app"]).shared();
        go(&d, &reg);
        d.say(&[DRAFT_RUN], vec![Say::Block]);
        let h = resume_thread(d.clone(), reg.clone(), 1).unwrap();
        wait_for_run(&d, DRAFT_RUN);
        assert!(reg.stop_for_quit());
        h.join().unwrap();
        let g = d.generation();
        assert_eq!(g.status, closed());
        assert_eq!(row(&g, "Draft").state, RowState::Waiting);
        assert_eq!(d.told(), vec![Told::Understanding], "nothing more is told for the close");
        assert_eq!(reg.running(), None);
        cont(&d, &reg);
        assert_eq!(d.generation().status, Status::Done);
        assert_eq!(d.count(DRAFT_RUN), 2);
        assert_eq!(d.told(), vec![Told::Understanding, Told::Ready { features: 2 }]);
    }

    #[test]
    fn a_users_stop_still_stores_stopped_by_you_and_tells_nothing() {
        let (d, reg) = Fake::new(&["app"]).shared();
        go(&d, &reg);
        d.say(&[DRAFT_RUN], vec![Say::Block]);
        let h = resume_thread(d.clone(), reg.clone(), 1).unwrap();
        wait_for_run(&d, DRAFT_RUN);
        stop(&*d, &reg, 1);
        h.join().unwrap();
        assert_eq!(d.generation().status, by_you());
        assert_eq!(d.told(), vec![Told::Understanding]);
    }

    /// The Roadmap screen's "Generate again" on a stopped generation (final review I2): the
    /// start is accepted and the stored studies are reused.
    #[test]
    fn a_start_from_a_stopped_generation_is_accepted_and_keeps_the_studies() {
        let (d, reg) = Fake::new(&["app"]).shared();
        go(&d, &reg);
        d.say(&[DRAFT_RUN], vec![Say::Block]);
        let h = resume_thread(d.clone(), reg.clone(), 1).unwrap();
        wait_for_run(&d, DRAFT_RUN);
        stop(&*d, &reg, 1);
        h.join().unwrap();
        assert_eq!(d.generation().status, by_you());
        let studies = store::load_studies(&d.store()).unwrap();
        go(&d, &reg);
        let g = d.generation();
        assert_eq!(g.status, Status::WaitsUnderstanding);
        assert_eq!(store::load_studies(&d.store()).unwrap(), studies);
        assert_eq!(d.count(SURVEY), 1, "the study is not run again");
        assert!(g.rows.iter().filter(|r| r.stage == Stage::Study).all(|r| r.state == RowState::Reused));
    }

    #[test]
    fn the_understanding_row_keeps_its_time_on_the_continue_that_follows_the_first_stop() {
        let (d, reg) = Fake::new(&["app"]).shared();
        go(&d, &reg);
        let before = row(&d.generation(), "Understanding").state.clone();
        assert!(matches!(before, RowState::Done { .. }));
        cont(&d, &reg);
        assert_eq!(row(&d.generation(), "Understanding").state, before, "it ran in this generation");
    }

    #[test]
    fn start_over_keeps_the_roadmap_and_forgets_the_rest() {
        let (d, reg) = Fake::new(&["app"]).shared();
        go(&d, &reg);
        reg.claim(1, "Tidepool").unwrap();
        assert_eq!(start_over(&*d, &reg, 1).unwrap_err(), "Stop it first.");
        assert!(d.store().join("generation.json").exists());
        reg.release(1);
        reg.claim(2, "Other").unwrap();
        let r = std::fs::read(d.store().join("roadmap.json")).unwrap();
        start_over(&*d, &reg, 1).unwrap();
        assert_eq!(std::fs::read(d.store().join("roadmap.json")).unwrap(), r);
        assert!(!d.store().join("generation.json").exists());
        assert!(!d.store().join("studies.json").exists());
        assert_eq!(reg.running(), Some(2));
    }

    #[test]
    fn start_replaces_the_generation_and_keeps_the_studies_and_the_roadmap() {
        let (d, reg) = Fake::new(&["app"]).shared();
        go(&d, &reg);
        cont(&d, &reg);
        let studies = store::load_studies(&d.store()).unwrap();
        let r = d.roadmap();
        d.say(&[UNDERSTANDING_RUN], vec![Say::Block]);
        let changed = d.st().changed;
        let h = start_thread(d.clone(), reg.clone(), 1, "new".into(), vec![Lens::Docs], false).unwrap();
        wait_for_run(&d, UNDERSTANDING_RUN);
        assert_eq!(d.st().changed, changed + 1, "start says the generation changed once it is stored");
        let g = d.generation();
        assert_eq!((g.status.clone(), g.direction.as_str(), g.understood), (Status::Running, "new", false));
        assert!(g.draft.is_none() && g.challenge.is_none() && g.challenge_failed.is_none());
        assert_eq!(store::load_studies(&d.store()).unwrap(), studies);
        assert_eq!(d.roadmap(), r);
        stop(&*d, &reg, 1);
        h.join().unwrap();
    }

    /// Tells, when dropped, which job the registry held at that moment.
    struct KeptProbe(Registry, Sender<Option<(i64, Job)>>);
    impl Drop for KeptProbe {
        fn drop(&mut self) {
            let _ = self.1.send(self.0.job());
        }
    }
    fn kept_probe(reg: &Registry) -> (Keep, mpsc::Receiver<Option<(i64, Job)>>) {
        let (tx, rx) = mpsc::channel();
        (Box::new(KeptProbe(reg.clone(), tx)), rx)
    }

    /// Spec §4.2 (roadmap tails): what the command hands `start` and `resume` (the busy
    /// line's guard) lives on the pipeline's thread and goes only after the claim is let go;
    /// a refused start or Continue lets it go at once.
    #[test]
    fn the_kept_guard_outlives_the_claim_and_a_refusal_drops_it_at_once() {
        let (d, reg) = Fake::new(&["app"]).shared();
        d.say(&[UNDERSTANDING_RUN], vec![Say::Block]);
        let (keep, rx) = kept_probe(&reg);
        start(d.clone(), reg.clone(), 1, String::new(), vec![Lens::Docs], false, keep).unwrap();
        wait_for_run(&d, UNDERSTANDING_RUN);
        assert!(rx.try_recv().is_err(), "held while the pipeline runs");
        stop(&*d, &reg, 1);
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)).unwrap(), None, "dropped after the claim was let go");
        let (keep, rx) = kept_probe(&reg);
        resume(d.clone(), reg.clone(), 1, keep).unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)).unwrap(), None, "Continue's too");
        // Refused: another project holds the claim; the guard goes before the call returns.
        reg.claim(2, "Other").unwrap();
        let (keep, rx) = kept_probe(&reg);
        assert!(start(d.clone(), reg.clone(), 1, String::new(), vec![Lens::Docs], false, keep).is_err());
        assert_eq!(rx.try_recv().unwrap(), Some((2, Job::Generation)));
        let (keep, rx) = kept_probe(&reg);
        assert!(resume(d.clone(), reg.clone(), 1, keep).is_err());
        assert_eq!(rx.try_recv().unwrap(), Some((2, Job::Generation)));
        reg.release(2);
    }

    /// Tells, when dropped, whether `edits` was held at that moment.
    struct LockProbe(Arc<Mutex<()>>, Sender<bool>);
    impl Drop for LockProbe {
        fn drop(&mut self) {
            let _ = self.1.send(self.0.try_lock().is_err());
        }
    }

    /// Spec §4.1 (roadmap tails), final review M1: a start refused under the command's edit
    /// lock hands the busy guard back, so the command drops it after the lock (the tracker's
    /// lock and emit add no edge under the edit lock). With the command's end gone first, the
    /// guard drops where its `Keep` drops: on the job's thread, after the claim.
    #[test]
    fn a_refused_start_hands_its_guard_back_to_drop_after_the_edit_lock() {
        let (d, reg) = Fake::new(&["app"]).shared();
        let edits = Arc::new(Mutex::new(()));
        reg.claim(2, "Other").unwrap();
        for which in ["start", "resume"] {
            let (tx, rx) = mpsc::channel();
            let (keep, back) = hand_back(LockProbe(edits.clone(), tx));
            let refused = {
                let _edits = edits.lock().unwrap();
                match which {
                    "start" => start(d.clone(), reg.clone(), 1, String::new(), vec![Lens::Docs], false, keep),
                    _ => resume(d.clone(), reg.clone(), 1, keep),
                }
            };
            assert!(refused.is_err(), "{which}");
            assert!(rx.try_recv().is_err(), "{which}: not dropped under the edit lock");
            drop(back);
            assert!(!rx.try_recv().unwrap(), "{which}: dropped after the edit lock");
        }
        reg.release(2);
        // Accepted: the job's thread holds it; the command's end is gone when the job ends.
        d.say(&[UNDERSTANDING_RUN], vec![Say::Block]);
        let (tx, rx) = mpsc::channel();
        let (keep, back) = hand_back(LockProbe(edits.clone(), tx));
        start(d.clone(), reg.clone(), 1, String::new(), vec![Lens::Docs], false, keep).unwrap();
        drop(back);
        wait_for_run(&d, UNDERSTANDING_RUN);
        assert!(rx.try_recv().is_err(), "held while the pipeline runs");
        stop(&*d, &reg, 1);
        assert!(!rx.recv_timeout(Duration::from_secs(10)).unwrap(), "dropped on the job's thread");
        assert_eq!(reg.job(), None);
    }

    // The rival research (rival research spec §6, §7).

    #[test]
    fn research_runs_after_the_first_stop_and_feeds_the_draft() {
        let (d, reg) = Fake::new(&["app"]).shared();
        go_research(&d, &reg);
        let g = d.generation();
        assert_eq!(g.status, Status::WaitsUnderstanding);
        assert!(g.research);
        assert_eq!(research_calls(&d), 0, "nothing of the research before the first stop");
        assert_eq!(labels(&g), ["Survey", "Documentation", "Understanding", "Rival research"], "the row waits from the start, after the understanding");
        assert_eq!(row(&g, "Rival research").state, RowState::Waiting);
        // A stale file and folder from an earlier run: the run starts in an empty folder.
        let rdir = store::research_dir(&d.base_dir(), 1);
        assert!(!rdir.starts_with(d.store()) && !d.store().starts_with(&rdir), "the research folder is in app data, not the store's");
        std::fs::create_dir_all(rdir.join("old")).unwrap();
        std::fs::write(rdir.join("stale.txt"), "x").unwrap();
        let three = draft_answer(&[alpha(), beta(), gamma()], &[]);
        d.say(&[DRAFT_RUN], vec![Say::Answer(three.clone())]);
        d.say(&[RULING_RUN], vec![Say::Answer(three)]);
        cont(&d, &reg);
        let g = d.generation();
        assert_eq!(g.status, Status::Done);
        {
            let st = d.st();
            assert_eq!(st.research.len(), 1, "the research ran once");
            let (cwd, prompt, held) = &st.research[0];
            assert_eq!(cwd, &rdir);
            assert!(cwd.ends_with("1/research"), "{}", cwd.display());
            assert!(held.is_empty(), "the folder was emptied before the run: {held:?}");
            assert!(d.comps.iter().all(|c| !cwd.starts_with(&c.root) && !c.root.starts_with(cwd)), "never a checkout");
            assert!(prompt.contains(RESEARCH_RUN) && prompt.contains("P-PRODUCT"), "{prompt}");
            let run = st.runs.iter().find(|r| r.2.contains(RESEARCH_RUN)).unwrap();
            assert_eq!(run.3.timeout, Duration::from_secs(20 * 60));
            assert_eq!(run.3.stall, Some(Duration::from_secs(25 * 60)));
            // The runs went in order: the understanding, the research, the draft.
            let at = |key: &str| st.runs.iter().position(|r| r.2.contains(key)).unwrap();
            assert!(at(UNDERSTANDING_RUN) < at(RESEARCH_RUN) && at(RESEARCH_RUN) < at(DRAFT_RUN));
        }
        let rr = row(&g, "Rival research");
        assert_eq!((rr.stage, rr.engine.as_str(), rr.component.as_str()), (Stage::Research, "claude", ""));
        assert!(matches!(rr.state, RowState::Done { .. }), "{:?}", rr.state);
        assert!(g.research_result.is_some() && g.research_failed.is_none());
        let pos = |stage: Stage| g.rows.iter().position(|r| r.stage == stage).unwrap();
        assert!(pos(Stage::Understanding) < pos(Stage::Research) && pos(Stage::Research) < pos(Stage::Features), "{:?}", labels(&g));
        assert_eq!(labels(&g), ["Survey", "Documentation", "Understanding", "Rival research", "Draft", "Naqed's challenge", "Ruling"]);
        let p = d.prompt_of(DRAFT_RUN);
        assert!(p.contains("P1") && p.contains("P1-TEXT"), "{p}");
        let r = d.roadmap();
        let f = r.features.iter().find(|f| f.title == "Gamma feature").expect("the feature citing P1");
        assert!(
            f.evidence.iter().any(|e| matches!(e, Evidence::Rival { id, rival, .. } if id == "P1" && rival == "DaisyDisk")),
            "{:?}",
            f.evidence
        );
        assert!(research_notes(&r).is_empty(), "{:?}", r.notes);
    }

    #[test]
    fn research_off_skips_the_stage() {
        let (d, reg) = Fake::new(&["app"]).shared();
        go(&d, &reg);
        cont(&d, &reg);
        let g = d.generation();
        assert_eq!(g.status, Status::Done);
        assert!(!g.research);
        assert_eq!(research_calls(&d), 0);
        assert!(g.rows.iter().all(|r| r.stage != Stage::Research), "{:?}", labels(&g));
        assert!(!store::research_dir(&d.base_dir(), 1).exists(), "no research folder is made");
        assert!(!d.store().join("research").exists(), "nor in the store's folder");
        assert!(d.prompt_of(DRAFT_RUN).contains("Rival research was not run for this generation."));
        assert!(research_notes(&d.roadmap()).is_empty());
    }

    #[test]
    fn research_given_up_after_retry_goes_on_with_note() {
        let (d, reg) = Fake::new(&["app"]).shared();
        d.say(&[RESEARCH_RUN], vec![Say::Answer("no block".into()), Say::Answer("still no block".into())]);
        go_research(&d, &reg);
        cont(&d, &reg);
        assert_eq!(research_calls(&d), 2, "one retry");
        let second = d.st().research[1].1.clone();
        assert!(second.ends_with(&retry_line("the answer has no mezkaa-roadmap block")), "{second}");
        let g = d.generation();
        assert_eq!(g.status, Status::Done);
        // The run's own words, once: the note itself says "Rival research did not finish".
        let why = "the answer has no mezkaa-roadmap block".to_string();
        assert_eq!(g.research_failed.as_deref(), Some(why.as_str()));
        assert!(g.research_result.is_none());
        assert_eq!(row(&g, "Rival research").state, RowState::Failed { reason: why.clone() });
        let r = d.roadmap();
        assert_eq!(research_notes(&r), vec![Note::ResearchFailed { reason: why.clone() }]);
        let Note::ResearchFailed { reason } = &research_notes(&r)[0] else { unreachable!() };
        assert!(!reason.starts_with("Rival research") && reason.contains("no mezkaa-roadmap block"), "{reason}");
        let p = d.prompt_of(DRAFT_RUN);
        assert!(p.contains(&format!("Rival research did not finish: {why}")), "{p}");
        assert_eq!(p.matches("Rival research: ").count(), 0, "{p}");
        assert!(r.features.iter().all(|f| f.evidence.iter().all(|e| !matches!(e, Evidence::Rival { .. }))), "no card claims a rival");
        assert_eq!(d.told().last(), Some(&Told::Ready { features: 2 }));
    }

    #[test]
    fn research_limit_stops_the_generation() {
        let (d, reg) = Fake::new(&["app"]).shared();
        d.say(&[RESEARCH_RUN], vec![Say::Run(claude_limit())]);
        go_research(&d, &reg);
        cont(&d, &reg);
        let text = format!("claude: You've hit your limit (resets at {})", local_hhmm(RESETS));
        let g = d.generation();
        assert_eq!(g.status, Status::Stopped { reason: text.clone(), by_user: false });
        assert_eq!(row(&g, "Rival research").state, RowState::Failed { reason: text.clone() });
        assert!(g.research_failed.is_none() && g.research_result.is_none(), "a limit stores nothing");
        assert_eq!(research_calls(&d), 1, "a limit is not retried");
        assert_eq!(d.count(DRAFT_RUN), 0, "the draft did not run");
        assert_eq!(d.told(), vec![Told::Understanding, Told::Stopped { reason: text }]);
        // The next day: the research runs, then the features.
        cont(&d, &reg);
        assert_eq!(research_calls(&d), 2);
        assert_eq!(d.generation().status, Status::Done);
    }

    #[test]
    fn no_rivals_note() {
        let (d, reg) = Fake::new(&["app"]).shared();
        d.say(&[RESEARCH_RUN], vec![Say::Answer(block(r#"{"rivals":[],"points":[]}"#))]);
        go_research(&d, &reg);
        cont(&d, &reg);
        assert_eq!(d.generation().status, Status::Done);
        assert_eq!(research_notes(&d.roadmap()), vec![Note::NoRivals]);
        assert!(d.prompt_of(DRAFT_RUN).contains("Rival research found no rivals."));
    }

    #[test]
    fn left_out_points_note() {
        let (d, reg) = Fake::new(&["app"]).shared();
        let answer = r#"{"rivals":[{"id":"R1","name":"DaisyDisk","url":"https://daisydiskapp.com","why":"w"}],"points":[
            {"id":"P1","rival":"R1","type":"has","text":"Good","source":"https://example.com/a"},
            {"id":"P2","rival":"R1","type":"has","text":"Local","source":"file:///etc/passwd"},
            {"id":"P3","rival":"R1","type":"asked","text":"Userinfo","source":"https://u:p@example.com/b"}]}"#;
        d.say(&[RESEARCH_RUN], vec![Say::Answer(block(answer))]);
        go_research(&d, &reg);
        cont(&d, &reg);
        assert_eq!(d.generation().status, Status::Done);
        assert_eq!(research_notes(&d.roadmap()), vec![Note::PointsLeftOut { count: 2 }]);
        let p = d.prompt_of(DRAFT_RUN);
        assert!(p.contains("P1") && !p.contains("file:///etc/passwd") && !p.contains("u:p@"), "{p}");
    }

    #[test]
    fn continue_reuses_stored_research() {
        let (d, reg) = Fake::new(&["app"]).shared();
        go_research(&d, &reg);
        d.say(&[DRAFT_RUN], vec![Say::Block]);
        let h = resume_thread(d.clone(), reg.clone(), 1).unwrap();
        wait_for_run(&d, DRAFT_RUN);
        stop(&*d, &reg, 1);
        h.join().unwrap();
        let g = d.generation();
        assert_eq!(g.status, by_you());
        assert!(g.research_result.is_some(), "stored before the draft");
        cont(&d, &reg);
        assert_eq!(research_calls(&d), 1, "not run again");
        let g = d.generation();
        assert_eq!(g.status, Status::Done);
        assert_eq!(row(&g, "Rival research").state, RowState::Reused);
        assert!(d.prompt_of(DRAFT_RUN).contains("P1-TEXT"), "the stored research reaches the draft");

        // A stored failure is not tried again by Continue, and its note is kept.
        let (d, reg) = Fake::new(&["app"]).shared();
        d.say(&[RESEARCH_RUN], vec![Say::Answer("x".into()), Say::Answer("x".into())]);
        go_research(&d, &reg);
        d.say(&[DRAFT_RUN], vec![Say::Block]);
        let h = resume_thread(d.clone(), reg.clone(), 1).unwrap();
        wait_for_run(&d, DRAFT_RUN);
        stop(&*d, &reg, 1);
        h.join().unwrap();
        let why = "the answer has no mezkaa-roadmap block".to_string();
        assert_eq!(d.generation().research_failed.as_deref(), Some(why.as_str()));
        assert_eq!(research_calls(&d), 2);
        cont(&d, &reg);
        assert_eq!(research_calls(&d), 2, "a stored failure is not retried");
        let g = d.generation();
        assert_eq!(g.status, Status::Done);
        assert_eq!(row(&g, "Rival research").state, RowState::Failed { reason: why.clone() });
        assert_eq!(research_notes(&d.roadmap()), vec![Note::ResearchFailed { reason: why }]);
    }

    #[test]
    fn study_again_does_not_reset_research() {
        let (d, reg) = Fake::new(&["app"]).shared();
        go_research(&d, &reg);
        d.say(&[CHALLENGE_RUN], vec![Say::Block]);
        let h = resume_thread(d.clone(), reg.clone(), 1).unwrap();
        wait_for_run(&d, CHALLENGE_RUN);
        stop(&*d, &reg, 1);
        h.join().unwrap();
        let before = d.generation().research_result.clone();
        assert!(before.is_some());
        // The user commits in the component: the study runs again and the draft is forgotten.
        *d.head.lock().unwrap() = Some("abd".into());
        cont(&d, &reg);
        assert_eq!(d.count(SURVEY), 2, "the study ran again");
        assert_eq!(d.count(DRAFT_RUN), 2, "the draft ran again");
        assert_eq!(research_calls(&d), 1, "the research did not");
        let g = d.generation();
        assert_eq!(g.status, Status::Done);
        assert_eq!(g.research_result, before);
        assert_eq!(row(&g, "Rival research").state, RowState::Reused);
    }

    #[test]
    fn generate_again_runs_research_again() {
        let (d, reg) = Fake::new(&["app"]).shared();
        go_research(&d, &reg);
        cont(&d, &reg);
        assert_eq!(research_calls(&d), 1);
        go_research(&d, &reg);
        let g = d.generation();
        assert!(g.research && g.research_result.is_none() && g.research_failed.is_none(), "a fresh generation stores no research");
        cont(&d, &reg);
        assert_eq!(research_calls(&d), 2);
        assert_eq!(d.count(SURVEY), 1, "the study is reused");
        assert_eq!(d.generation().status, Status::Done);
        // "Generate again" with the switch off runs none.
        go(&d, &reg);
        cont(&d, &reg);
        assert_eq!(research_calls(&d), 2);
    }

    #[test]
    fn stop_during_research_kills_it() {
        let (d, reg) = Fake::new(&["app"]).shared();
        d.say(&[RESEARCH_RUN], vec![Say::Block]);
        go_research(&d, &reg);
        let h = resume_thread(d.clone(), reg.clone(), 1).unwrap();
        wait_for_run(&d, RESEARCH_RUN);
        stop(&*d, &reg, 1);
        h.join().unwrap();
        assert_eq!(d.st().cancelled, 1, "the run ended by its kill handle");
        let g = d.generation();
        assert_eq!(g.status, by_you());
        assert_eq!(row(&g, "Rival research").state, RowState::Waiting);
        assert!(g.research_result.is_none() && g.research_failed.is_none(), "nothing stored");
        assert_eq!(d.count(DRAFT_RUN), 0);
        assert_eq!(d.told(), vec![Told::Understanding]);
        assert_eq!(reg.running(), None);
        // Continue runs it again.
        cont(&d, &reg);
        assert_eq!(research_calls(&d), 2);
        assert_eq!(d.generation().status, Status::Done);
    }

    #[test]
    fn run_block_via_research_goes_to_research_with_its_retry() {
        let f = Fake::new(&["app"]);
        let reg = f.registry();
        let dir = f.dir.join("research");
        std::fs::create_dir_all(&dir).unwrap();
        f.say(&["R-P"], vec![Say::Answer("none".into()), Say::Answer(block(r#"{"a":3}"#))]);
        let got = run_block_via(Via::Research, &f, &reg, 1, "Rival research", "claude", &dir, "R-P", OTHER_RUN_MINS, &mut |_| {}, &read_any);
        assert_eq!(got.unwrap(), json!({"a": 3}));
        let st = f.st();
        assert_eq!(st.research.len(), 2);
        assert!(st.runs.iter().all(|r| r.0 == "research"), "no read-only run was made");
        assert!(st.research[1].1.ends_with(&retry_line("the answer has no mezkaa-roadmap block")));
        drop(st);
        // `run_block` is the read-only one.
        f.say(&["R-Q"], vec![Say::Answer(block("{}"))]);
        rb(&f, &reg, "claude", "R-Q").unwrap();
        assert_eq!(f.st().research.len(), 2);
        assert_eq!(f.st().runs.last().unwrap().0, "claude");
        assert_eq!(RESEARCH, "Rival research");
    }

    // Bahes and Naqed (Bahes and Naqed spec §5.3).

    #[test]
    fn generation_stages_run_on_bahes_and_naqed() {
        let mut f = Fake::new(&["app"]);
        f.engines = Ok(eng("codex", "claude", "claude", "codex"));
        let (d, reg) = f.shared();
        go_research(&d, &reg);
        cont(&d, &reg);
        let g = d.generation();
        assert_eq!(g.status, Status::Done);
        let st = d.st();
        let engines_of = |key: &str| st.runs.iter().filter(|r| r.2.contains(key)).map(|r| r.0.clone()).collect::<Vec<_>>();
        for key in [SURVEY, LENS, UNDERSTANDING_RUN, DRAFT_RUN, RULING_RUN] {
            let e = engines_of(key);
            assert!(!e.is_empty() && e.iter().all(|e| e == "codex"), "{key}: {e:?}");
        }
        assert_eq!(engines_of(CHALLENGE_RUN), ["claude"]);
        drop(st);
        assert_eq!(row(&g, "Rival research").engine, "codex", "the research row names Bahes");
        for label in ["Survey", "Documentation", "Understanding", "Draft", "Ruling"] {
            assert_eq!(row(&g, label).engine, "codex", "{label}");
        }
        assert_eq!(row(&g, "Naqed's challenge").engine, "claude");
    }

    #[test]
    fn research_stage_runs_on_bahes() {
        let mut f = Fake::new(&["app"]);
        f.engines = Ok(eng("codex", "claude", "claude", "claude"));
        let (d, reg) = f.shared();
        go_research(&d, &reg);
        cont(&d, &reg);
        assert_eq!(d.generation().status, Status::Done);
        assert_eq!(d.st().research_engines, ["codex"]);
        // The same minutes and silence as Claude's research.
        let st = d.st();
        let run = st.runs.iter().find(|r| r.2.contains(RESEARCH_RUN)).unwrap();
        assert_eq!(run.3.timeout, Duration::from_secs(20 * 60));
        assert_eq!(run.3.stall, Some(Duration::from_secs(25 * 60)));
        drop(st);
        // Bahes on Claude: the research runs on Claude.
        let (d, reg) = Fake::new(&["app"]).shared();
        go_research(&d, &reg);
        cont(&d, &reg);
        assert_eq!(d.st().research_engines, ["claude"]);
    }

    #[test]
    fn research_that_cannot_start_fails_the_row_and_goes_on() {
        let mut f = Fake::new(&["app"]);
        f.engines = Ok(eng("codex", "claude", "claude", "claude"));
        let (d, reg) = f.shared();
        let refused = || Say::Exit(RunExit::SpawnFailed("codex not signed in".into()));
        d.say(&[RESEARCH_RUN], vec![refused(), refused()]);
        go_research(&d, &reg);
        cont(&d, &reg);
        let g = d.generation();
        assert_eq!(g.status, Status::Done, "the generation goes on to the draft");
        let why = "could not start: codex not signed in".to_string();
        assert_eq!(row(&g, "Rival research").state, RowState::Failed { reason: why.clone() });
        assert_eq!(row(&g, "Rival research").engine, "codex");
        assert_eq!(g.research_failed.as_deref(), Some(why.as_str()));
        assert!(d.prompt_of(DRAFT_RUN).contains(&format!("Rival research did not finish: {why}")));
        // Research uses Bahes or nothing: no call on another engine, and no read-only run of the
        // research prompt.
        let st = d.st();
        assert!(!st.research_engines.is_empty() && st.research_engines.iter().all(|e| e == "codex"), "{:?}", st.research_engines);
        assert!(st.runs.iter().filter(|r| r.2.contains(RESEARCH_RUN)).all(|r| r.0 == "research"));
    }

    #[test]
    fn start_refuses_when_bahes_cannot_study() {
        let mut f = Fake::new(&["app"]);
        f.engines = Ok(eng("codex", "claude", "claude", "claude"));
        f.cannot = vec!["codex"];
        assert_eq!(refused(f, &Registry::default(), "", &[Lens::Docs]), NO_BAHES);
        assert_eq!(NO_BAHES, "Bahes's engine cannot read a project.");
        // The Orchestrator alone cannot study: a generation still starts on Bahes.
        let mut f = Fake::new(&["app"]);
        f.engines = Ok(eng("claude", "claude", "bard", "bard"));
        f.cannot = vec!["bard"];
        let (d, reg) = f.shared();
        go(&d, &reg);
        assert_eq!(d.generation().status, Status::WaitsUnderstanding);
    }

    #[test]
    fn an_old_generation_with_munazir_rows_loads_as_stored() {
        let f = Fake::new(&["app"]);
        let old = Row {
            stage: Stage::Features,
            component: String::new(),
            label: "Munazir's challenge".into(),
            engine: "claude".into(),
            state: RowState::Done { secs: 7 },
        };
        let g = Generation { status: Status::Done, rows: vec![old.clone()], ..Generation::default() };
        let dir = f.store();
        std::fs::create_dir_all(&dir).unwrap();
        store::save_generation(&dir, &g).unwrap();
        let text = std::fs::read_to_string(dir.join("generation.json")).unwrap();
        assert!(text.contains("Munazir's challenge") && text.contains("\"claude\""), "{text}");
        let back = store::load_generation(&dir).unwrap();
        assert_eq!(back, g, "loaded as stored, no migration");
        store::save_generation(&dir, &back).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("generation.json")).unwrap(), text, "round-trips unchanged");
    }

    #[test]
    fn a_continued_old_generation_renames_its_challenge_row() {
        let (d, reg) = Fake::new(&["app"]).shared();
        go(&d, &reg);
        d.say(&[RULING_RUN], vec![Say::Run(claude_limit())]);
        cont(&d, &reg);
        // As a generation stopped before Naqed stored it.
        let mut g = d.generation();
        g.rows.iter_mut().filter(|r| r.label == "Naqed's challenge").for_each(|r| r.label = "Munazir's challenge".into());
        store::save_generation(&d.store(), &g).unwrap();
        cont(&d, &reg);
        let g = d.generation();
        assert_eq!(g.status, Status::Done);
        assert_eq!(labels(&g), ["Survey", "Documentation", "Understanding", "Draft", "Naqed's challenge", "Ruling"]);
        assert_eq!(row(&g, "Naqed's challenge").state, RowState::Reused);
    }
}
