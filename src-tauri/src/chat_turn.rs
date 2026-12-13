//! One chat turn with Mohawer, from the user's message to the stored reply,
//! and the work behind the chat commands (`lib.rs` keeps only the thin
//! `#[tauri::command]` wrappers).
//!
//! `send` / `retry` store the user's message and a `streaming` reply row and
//! claim the chat in [`ChatRuns`]; a thread then builds the prompt
//! (`chat_prompt`), runs one read-only engine run (`engine::run_chat_engine`),
//! forwards its status and text pieces (`chat_stream`) as [`CHAT_EVENT`]s,
//! and at the end stores the reply, carries out any ticket actions
//! (`chat_actions`, project chats only) and emits `Done` or `Error`.
//!
//! A turn can also start outside the app (`send_from` with
//! [`Origin::Outside`]): the UI hears `Started` with what `chat_send` returns,
//! the prompt holds the outside rules, its action blocks are refused in code
//! and never carried out, and its caller's [`EndHook`] is told the end once,
//! after the `Done` or `Error` event, on the turn's thread, with no lock held.
//! [`project_statuses`] gathers each project's status for a caller outside
//! the app.
//!
//! Boundaries: a chat turn is not a session. It never touches
//! `OrchestrationState.mode`, the strip or `RunRegistry`; it only reads the run
//! state (and merges a fresh usage reading). Lock order where two are taken:
//! `OrchState`, then `Db`; neither is held while the engine runs or while an
//! end hook runs, and `Db` only for the short store calls. An Undo takes
//! [`UNDO_LOCK`] before either. The one production `chat_actions::Deps` is
//! built here ([`with_deps`]).
//!
//! A turn ends one of three ways ([`Ended`]): on its own, by the user's Stop
//! (stored `stopped`), or by the app quitting (stored `failed` as interrupted,
//! with Retry, as `chat_store::fail_interrupted` would at the next launch).
//! Its end is reported from one of two places, `run_turn`'s last step or the
//! abnormal-end guard (`abort_turn`); either may have built the reply unstored
//! when its row was gone. The end hook's slot ([`EndOnce`]) is taken by the
//! first of them, so the hook hears exactly one end.
//!
//! Idea mode: `send_from` reads the three keywords (`idea::keyword`) after its
//! busy check and before it stores anything, for both origins. A refused or
//! answered keyword is stored with a note of Mezkaa's own (role
//! `chat_store::ROLE_NOTE`) as its reply and starts no turn; the note reaches
//! the UI as a `Done` event and an outside caller's end hook as the reply.
//! `$project-start` in a General chat starts the chat's idea session (only
//! when none is active) and a turn; `$project-end` in an active session goes
//! to [`idea_end_requested`]. A turn started in the app in a chat whose
//! session is active is an idea turn: its prompt carries the stops, its reply
//! is stored without its `mezkaa-idea` block, and a complete reply's block is
//! merged into the stored stops ([`IDEA_EVENT`] tells the UI). A turn from
//! outside the app never reads or changes the stops. A note is never history,
//! never Mohawer's reply and never retried. `$project-pause` in an active
//! session pauses it at once (stops kept, a held brief dropped) with a note;
//! while paused the chat answers as a normal chat, and what is said then is
//! marked (`Message::idea_off`) and left out of the brainstorm and of idea
//! turns' history ([`idea_history`]). `$project-start` on a paused session
//! resumes it (`chat_store::idea_resume`, never `idea_start`) with an idea
//! turn that welcomes the user back (`IdeaExtra::Resumed`).
//!
//! A web lookup (`web_lookup`, the `chat_web_lookup` command): the user's tap marks the
//! card used and claims a streaming row; its thread ([`look_up`]) runs one research run
//! (`crate::research_engine_run`, web only, in `<app data>/chat-web/`), then ends that row
//! as Mezkaa's note and hands the claim to a new row ([`ChatRuns::pass_on`], where a Stop or
//! a quit recorded first wins), in which a closed follow-up turn answers with the
//! `WEB QUESTION` and `WEB ANSWER` blocks and may not ask for another lookup.
//!
//! The writing run (spec §7.2): `$project-end` with every stop settled claims
//! a reply row as a turn does, so Stop, quit and Retry work on it as on a
//! turn. Its thread runs Mohawer's engine read-only in the empty folder on
//! the conversation (`idea_brief::conversation`, `chat_prompt::brief_prompt`),
//! once more when the answer cannot be read, and reads the `mezkaa-brief`
//! block. Gaps reopen their stops and the same claimed row goes on as an idea
//! turn that asks about them; a readable brief is held in the session and the
//! row ends as Mezkaa's note, and [`IDEA_EVENT`] carries the save card. A
//! held brief brings the card back on the next `$project-end` with no run
//! while nothing was said since; any new message drops it (`send_from`).

use crate::board::{self, State};
use crate::chat_actions::{self, Action, Deps};
use crate::chat_prompt::{self, RoadmapSection, ComponentInfo, IdeaExtra, IdeaPrompt, ProjectLine, ProjectState, ProjectStatus, Scope, StoryLine, Turn, MESSAGE_MAX};
use crate::chat_store::{self, ActionResult, Chat, ChatError, Message};
use crate::chat_stream::{Piece, Reader};
use crate::config::{self, BoardColumn};
use crate::db::{self, Db};
use crate::engine::{self, KillHandle};
use crate::idea::{self, Gate, IdeaMode, IdeaState, Keyword, SaveCardView};
use crate::idea_brief::{self, Brief, BriefRead};
use crate::orchestrator::EngineUsage;
use crate::roadmap_features::{self as rf, Column};
use crate::roadmap_store;
use crate::outcome::{self, RunExit, RunLimits, StreamSignals, WorkerOutcome};
use crate::stories::ParsedStory;
use crate::timeline::{self, TimelineEvent};
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tauri::{Emitter, Manager};

pub const CHAT_EVENT: &str = "chat-event";

/// What the UI hears about a turn while and after it runs.
#[derive(Serialize, Clone, Debug)]
#[serde(tag = "kind", rename_all = "snake_case")]
// `Started` is the large one; an event is built once and emitted, never stored.
#[allow(clippy::large_enum_variant)]
pub enum ChatEvent {
    /// A turn started outside the app, or a web lookup's follow-up: what `chat_send` would
    /// have returned, so the UI adds the chat and the two messages as for a send of its own
    /// (for a follow-up, `user` is the lookup's note and `reply` the new streaming row).
    Started { chat_id: i64, sent: ChatSent },
    Status { chat_id: i64, message_id: i64, text: String },
    Token { chat_id: i64, message_id: i64, text: String },
    Done { chat_id: i64, message: Message },
    Error { chat_id: i64, message: Message },
}

/// What `chat_send` and `chat_retry` return: the chat (its title may have
/// changed), the message being answered and the reply row now streaming.
#[derive(Serialize, Clone, Debug)]
pub struct ChatSent {
    pub chat: Chat,
    pub user: Message,
    pub reply: Message,
}

/// Emitted whenever a chat's stored idea session changes.
pub const IDEA_EVENT: &str = "idea-event";

/// What the UI hears about a chat's idea session.
#[derive(Serialize, Clone, Debug)]
pub struct IdeaEvent {
    pub chat_id: i64,
    /// In idea mode: the track shows. False when ended or paused.
    pub active: bool,
    /// Paused (spec §15.2): `$project-start` picks up where it stopped.
    pub paused: bool,
    pub state: IdeaState,
    /// The save card: only when a brief was just written or comes back on
    /// `$project-end`; none on every other change (the card stays as it is).
    pub card: Option<SaveCardView>,
    /// The project made from the chat, once saved (`idea_project`).
    pub created_group: Option<i64>,
    /// The UI test copy's folder for the save card ([`test_folder`]); `None`
    /// in a normal build, where the card opens the native picker.
    pub test_folder: Option<String>,
}

/// The event for a stored session.
pub(crate) fn idea_event(s: &chat_store::IdeaSession, test_folder: Option<String>) -> IdeaEvent {
    IdeaEvent { chat_id: s.chat_id, active: s.active(), paused: s.paused(), state: s.state.clone(), card: None, created_group: s.group_id, test_folder }
}

/// The event that shows a held brief's save card.
fn card_event(s: &chat_store::IdeaSession, card: SaveCardView, test_folder: Option<String>) -> IdeaEvent {
    IdeaEvent { card: Some(card), ..idea_event(s, test_folder) }
}

/// The save card's folder in the UI test copy (`uitest::idea_folder_shown`),
/// carried by every idea event; `None` in a normal build.
pub(crate) fn test_folder(app: &tauri::AppHandle) -> Option<String> {
    app.path().app_data_dir().ok().and_then(|d| crate::uitest::idea_folder_shown(&d))
}

/// The note the writing run's row ends as, and the reply to a `$project-end`
/// that brings the card back.
const BRIEF_WRITTEN: &str = "The brief is written.";
/// The writing run's status in its bubble.
const BRIEF_STATUS: &str = "Mohawer is writing the brief…";
/// Before the reason a brief could not be read, twice.
const BRIEF_UNREADABLE: &str = "Mohawer's brief could not be read: ";
/// The writing run's ceilings: a whole brief takes longer than a reply.
const BRIEF_LIMITS: RunLimits = RunLimits { timeout: Duration::from_secs(900), stall: Some(Duration::from_secs(180)) };

pub const BUSY: &str = "Mohawer is still answering in this chat.";
const EMPTY: &str = "Write a message first.";
const NOTHING_TO_RETRY: &str = "There is nothing to retry.";
const NOTHING_TO_UNDO: &str = "There is nothing to undo.";
const ABNORMAL_END: &str = "Mezkaa hit an error answering this.";
const ALL_CHAT_REFUSED: &str = "Tickets can be moved, created or edited only from a project's chat.";
const OUTSIDE_REFUSED: &str = "Tickets can be created, moved and edited from the app's chat.";

/// The whole turn's wall-clock ceiling and its silence ceiling.
const TURN_LIMITS: RunLimits = RunLimits { timeout: Duration::from_secs(600), stall: Some(Duration::from_secs(120)) };

/// A mutex's guard, a poisoned one included: a panic elsewhere must not stop a
/// turn from being stored or ended.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Unix seconds now.
pub fn now_secs() -> i64 {
    crate::orchestrator::unix_now() as i64
}

// ---- the turns in flight ----

struct TurnSlot {
    /// The reply row this turn fills.
    message_id: i64,
    kill: Option<KillHandle>,
    /// The user pressed Stop (or deleted the chat).
    stopped: bool,
    /// The app is quitting ([`ChatRuns::cancel_all`]).
    quitting: bool,
}

/// How a turn came to its end, as [`ChatRuns::end`] reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// On its own.
    Normal,
    /// The user's Stop; it wins over a later quit.
    Stopped,
    /// The app is quitting.
    Quit,
}

/// Told how a turn started outside the app ended: the reply as stored (or as
/// built when the row was gone) and how the turn came to its end.
pub type EndHook = Box<dyn FnOnce(&Message, Ended) + Send + 'static>;

/// Where a turn came from.
pub enum Origin {
    /// The app's own chat (`chat_send`, `chat_retry`).
    App,
    /// Outside the app: the reply is short plain text, no ticket action is
    /// carried out, the UI hears `Started`, and the hook hears the end.
    Outside(EndHook),
}

/// A turn's end hook, told at most once: the first end to come takes it.
/// Empty for a turn started in the app.
pub struct EndOnce(Mutex<Option<EndHook>>);

impl EndOnce {
    pub fn new(hook: Option<EndHook>) -> Self {
        EndOnce(Mutex::new(hook))
    }

    /// Tells the hook, when it is still here, with no lock held: the slot's
    /// own lock is released before the call. A panicking hook is caught, so
    /// it never unwinds the turn's thread into its abnormal-end guard.
    pub fn fire(&self, message: &Message, ended: Ended) {
        let hook = lock(&self.0).take();
        if let Some(h) = hook {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| h(message, ended)));
        }
    }
}

/// An end event's sink that emits it, then tells `end` (a `Done` or an
/// `Error` only) with its message and `ended`.
fn then_tell<'a>(emit: impl FnOnce(ChatEvent) + 'a, end: &'a EndOnce, ended: Ended) -> impl FnOnce(ChatEvent) + 'a {
    move |ev: ChatEvent| {
        let message = match &ev {
            ChatEvent::Done { message, .. } | ChatEvent::Error { message, .. } => Some(message.clone()),
            _ => None,
        };
        emit(ev);
        if let Some(m) = message {
            end.fire(&m, ended);
        }
    }
}

/// The chat turns in flight, at most one per chat. A turn is claimed with
/// `begin` and given up with `end`; `end`'s answer (stopped, quit, or on its
/// own) is the single decision point between a Stop or a quit and the turn's
/// own end: one before it wins, one after it finds no turn.
#[derive(Default)]
pub struct ChatRuns(Mutex<HashMap<i64, TurnSlot>>);

impl ChatRuns {
    /// The turns in flight, for the update gate (`activity_now` in `lib.rs`).
    pub fn count(&self) -> usize {
        lock(&self.0).len()
    }

    pub fn begin(&self, chat_id: i64, message_id: i64) -> Result<(), String> {
        let mut g = lock(&self.0);
        if g.contains_key(&chat_id) {
            return Err(BUSY.into());
        }
        g.insert(chat_id, TurnSlot { message_id, kill: None, stopped: false, quitting: false });
        Ok(())
    }

    /// Keeps the engine's kill handle; kills at once when the turn was already
    /// stopped or quit (or is gone). The kill runs outside this registry's lock.
    pub fn set_kill(&self, chat_id: i64, kill: KillHandle) {
        let kill_now = {
            let mut g = lock(&self.0);
            match g.get_mut(&chat_id) {
                Some(slot) if !slot.stopped && !slot.quitting => {
                    slot.kill = Some(kill.clone());
                    false
                }
                _ => true,
            }
        };
        if kill_now {
            engine::kill_run(&kill);
        }
    }

    /// Marks the turn stopped and kills its engine on a thread of its own
    /// (`engine::kill_runs_later`), so the user's Stop returns at once, whatever
    /// an `agy` engine's TERM grace takes; false when there is no turn.
    pub fn stop(&self, chat_id: i64) -> bool {
        let kill = {
            let mut g = lock(&self.0);
            let Some(slot) = g.get_mut(&chat_id) else { return false };
            slot.stopped = true;
            slot.kill.clone()
        };
        engine::kill_runs_later(kill.into_iter().collect());
        true
    }

    /// How the turn would end now, without ending it: its Stop or quit so far
    /// (`Normal` when there is neither, or no turn). The writing run decides
    /// between its runs with it and keeps its claim; only `end` decides.
    pub fn peek(&self, chat_id: i64) -> Ended {
        match lock(&self.0).get(&chat_id) {
            Some(s) if s.stopped => Ended::Stopped,
            Some(s) if s.quitting => Ended::Quit,
            _ => Ended::Normal,
        }
    }

    /// Removes the turn and says how it ended.
    pub fn end(&self, chat_id: i64) -> Ended {
        self.remove(chat_id, None)
    }

    /// Removes the turn when it is the one filling `message_id` (`None`: any).
    /// The abnormal-end guard uses the id, so it never ends a newer turn.
    fn remove(&self, chat_id: i64, message_id: Option<i64>) -> Ended {
        let mut g = lock(&self.0);
        let slot = match g.get(&chat_id) {
            Some(slot) if message_id.is_none_or(|m| m == slot.message_id) => g.remove(&chat_id),
            _ => None,
        };
        match slot {
            Some(s) if s.stopped => Ended::Stopped,
            Some(s) if s.quitting => Ended::Quit,
            _ => Ended::Normal,
        }
    }

    pub fn is_running(&self, chat_id: i64) -> bool {
        lock(&self.0).contains_key(&chat_id)
    }

    /// Hands the chat's claim from the web lookup's row `from` to its follow-up's row `to`,
    /// with no kill handle yet. The decision point between a Stop or a quit and the follow-up:
    /// one recorded before it wins, and the turn is removed (`Err` says how it ended). A claim
    /// on another row is left as it is (`Err(Normal)`).
    fn pass_on(&self, chat_id: i64, from: i64, to: i64) -> Result<(), Ended> {
        let mut g = lock(&self.0);
        let Some(slot) = g.get_mut(&chat_id).filter(|s| s.message_id == from) else { return Err(Ended::Normal) };
        if !slot.stopped && !slot.quitting {
            slot.message_id = to;
            slot.kill = None;
            return Ok(());
        }
        let stopped = slot.stopped;
        g.remove(&chat_id);
        Err(if stopped { Ended::Stopped } else { Ended::Quit })
    }

    /// Ends every turn because the app is quitting: marks each one quit (not
    /// stopped, so it is stored failed with Retry) and kills its engine, all at
    /// once (`engine::kill_runs`: an `agy` turn may take its TERM grace).
    pub fn cancel_all(&self) {
        let kills: Vec<KillHandle> = {
            let mut g = lock(&self.0);
            g.values_mut()
                .filter_map(|s| {
                    s.quitting = true;
                    s.kill.clone()
                })
                .collect()
        };
        engine::kill_runs(&kills);
    }
}

// ---- the pure parts ----

#[derive(Debug, PartialEq)]
pub enum Finish {
    Complete,
    Stopped,
    Failed(ChatError),
}

/// Shown when the chosen Mohawer engine cannot answer in Chat.
const NO_CHAT_ENGINE: &str = "Mohawer's engine cannot answer in Chat. Pick another engine for Mohawer in Settings → General → Engine roles.";

fn failed(kind: &str, message: String, resets_at: Option<u64>) -> Finish {
    Finish::Failed(ChatError { kind: kind.into(), message, resets_at })
}

/// What a turn's stream said about its end, from its `chat_stream::Reader`.
#[derive(Debug, Clone, Copy)]
pub struct Heard<'a> {
    /// The engine reported a successful end.
    pub ended_ok: bool,
    /// Claude said it is not signed in (`Reader::auth_failed`).
    pub auth_failed: bool,
    /// A failed result's text (`Reader::error_text`).
    pub error_text: Option<&'a str>,
}

fn not_signed_in() -> Finish {
    failed("not_signed_in", "Mohawer is not signed in. Open Settings → General → Engine sign-in.".into(), None)
}

/// How a turn ended, first match wins: the user's Stop, the app's quit, the
/// engine not installed, claude saying it is not signed in, then the run's
/// outcome. Complete only for `Completed` with a normal end (exit 0, spec
/// §8.2); only a complete turn carries out actions.
pub fn finish(heard: Heard, ended: Ended, installed: bool, outcome: &WorkerOutcome) -> Finish {
    match ended {
        Ended::Stopped => return Finish::Stopped,
        Ended::Quit => return Finish::Failed(chat_store::interrupted_error()),
        Ended::Normal => {}
    }
    if !installed {
        return failed(
            "not_installed",
            "Mohawer's engine is not installed. Pick another engine for Mohawer in Settings → General → Engine roles.".into(),
            None,
        );
    }
    // `classify` reads a signed-out claude as Offline; the stream says better.
    if heard.auth_failed {
        return not_signed_in();
    }
    match outcome {
        WorkerOutcome::RateLimited { resets_at } => {
            failed("usage_limit", "Mohawer has hit its usage limit.".into(), *resets_at)
        }
        WorkerOutcome::AuthFailure { .. } => not_signed_in(),
        WorkerOutcome::Timeout | WorkerOutcome::Stalled { .. } => {
            failed("timeout", "Mohawer did not answer in time.".into(), None)
        }
        WorkerOutcome::Offline { .. } => {
            failed("offline", "Mohawer could not be reached. Check the connection.".into(), None)
        }
        WorkerOutcome::Completed if heard.ended_ok => Finish::Complete,
        other => {
            let label = other.label();
            let message = match heard.error_text {
                Some(t) if !label.contains(t) => format!("Mohawer stopped before finishing: {label} ({t})"),
                _ => format!("Mohawer stopped before finishing: {label}"),
            };
            failed("engine", message, None)
        }
    }
}

/// How a turn ended whose engine run could not be made (`e`): a Stop or a
/// quit still decides it, as in [`finish`].
pub fn finish_unran(ended: Ended, e: &str) -> Finish {
    match ended {
        Ended::Stopped => Finish::Stopped,
        Ended::Quit => Finish::Failed(chat_store::interrupted_error()),
        Ended::Normal => failed("engine", e.to_string(), None),
    }
}

/// The conversation so far, from the messages before the turn being answered:
/// only `complete` and `stopped` ones; each ok action as its line, marked
/// ` (undone)` when undone. Mezkaa's notes and the user's keyword messages
/// (`idea::keyword`) are left out (spec §6.1); the turn being answered is not
/// part of it, so its own message reaches Mohawer as sent.
pub fn history(messages: &[Message]) -> Vec<Turn> {
    messages
        .iter()
        .filter(|m| m.role != chat_store::ROLE_NOTE)
        .filter(|m| !(m.role == "user" && idea::keyword(&m.text).is_some()))
        .filter(|m| m.state == "complete" || m.state == "stopped")
        .map(|m| Turn {
            at: m.created_at,
            from_user: m.role == "user",
            text: m.text.clone(),
            action_lines: m
                .actions
                .iter()
                .filter(|a| a.ok)
                .map(|a| match (a.undone, a.kind.as_str()) {
                    (true, "web_lookup") => format!("{} (looked up)", a.line),
                    (true, _) => format!("{} (undone)", a.line),
                    (false, _) => a.line.clone(),
                })
                .collect(),
        })
        .collect()
}

/// [`history`] for an idea turn: without what was said while idea mode was
/// paused (`Message::idea_off`, spec §15.2), which is ordinary chat.
pub fn idea_history(messages: &[Message]) -> Vec<Turn> {
    let kept: Vec<Message> = messages.iter().filter(|m| !m.idea_off).cloned().collect();
    history(&kept)
}

/// A usage reading from the run's rate-limit signal, read as
/// `keepalive::Fleet::observe_rate_limit` reads it: the utilization, until the
/// most-used window resets (else the top-level reset). `None` without a reset.
pub fn usage_from(engine: &str, signals: &StreamSignals, now: u64) -> Option<EngineUsage> {
    let info = signals.rate_limit.as_ref()?;
    let until = info.usage_resets_at.or(info.resets_at)?;
    Some(EngineUsage { engine: engine.to_string(), fraction: info.utilization, until, observed_at: now })
}

/// The message text as checked for a send: trimmed, not empty, at most
/// `MESSAGE_MAX` characters.
fn check_text(text: &str) -> Result<String, String> {
    let t = text.trim();
    if t.is_empty() {
        return Err(EMPTY.into());
    }
    let n = t.chars().count();
    if n > MESSAGE_MAX {
        return Err(format!("That message is too long ({n} of {MESSAGE_MAX} characters)."));
    }
    Ok(t.to_string())
}

/// The prompt's `RUN:` line for project `this`, from the run state's mode and
/// project and the project's stories in flight.
fn run_line(mode: &str, group_id: Option<i64>, this: i64, running_ids: &[String]) -> String {
    if mode == "stopped" {
        return "No run is active.".into();
    }
    if group_id != Some(this) {
        return "A run is active on another project.".into();
    }
    if running_ids.is_empty() {
        return "A run is active on this project: 0 running.".into();
    }
    format!("A run is active on this project: {} running ({}).", running_ids.len(), running_ids.join(", "))
}

/// The prompt's `LAST RUN ENDED:` line: the session's `session_end`, when it
/// has one, with its halt reason in words.
fn last_end_line(session_id: &str, events: &[TimelineEvent]) -> Option<String> {
    let reason = session_end_reason(events)?;
    let how = match reason {
        "drained" => "finished: nothing was left to run".to_string(),
        "stopped" => "stopped by the user".to_string(),
        "wall_clock" => "stopped: the time limit was reached".to_string(),
        "machine_not_ready" => "stopped: a component can't run its checks".to_string(),
        crate::incident::HALT_ENGINES_NEED_LOGIN => "stopped: the engines need a login".to_string(),
        "" => "ended".to_string(),
        other => format!("stopped: {other}"),
    };
    Some(format!("session {session_id} {how}"))
}

/// The session's last `session_end` halt reason (`""` when it has none);
/// `None` without a `session_end`.
fn session_end_reason(events: &[TimelineEvent]) -> Option<&str> {
    let end = events.iter().rev().find(|e| e.kind == "session_end")?;
    Some(end.detail.get("reason").and_then(|v| v.as_str()).unwrap_or(""))
}

/// The raw halt reason of the session's end (`"drained"`, `"stopped"`, …),
/// as `ProjectStatus.last_end` holds it; `None` without one.
fn last_end_reason(events: &[TimelineEvent]) -> Option<String> {
    session_end_reason(events).filter(|r| !r.is_empty()).map(str::to_string)
}

/// The newest session of the component at `first`: its id and its events.
fn newest_session(first: &str) -> Option<(String, Vec<TimelineEvent>)> {
    let root = Path::new(first);
    let id = timeline::sessions(root).into_iter().next()?;
    let events = timeline::read(root, &id);
    Some((id, events))
}

/// A component's folder name, or the path when it has none.
pub(crate) fn folder_name(path: &str) -> String {
    Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.to_string())
}

/// The column names a component shows: its board's, or the six state labels.
fn column_names(columns: &[BoardColumn]) -> Vec<String> {
    if columns.is_empty() {
        State::ALL.iter().map(|s| s.label().to_string()).collect()
    } else {
        columns.iter().map(|c| c.name.clone()).collect()
    }
}

/// One component's stories as prompt lines, each in the column `board::view`
/// places it in (by label).
fn story_lines(component: &str, columns: &[BoardColumn], stories: &[ParsedStory]) -> Vec<StoryLine> {
    let places: Vec<board::StoryPlace> = stories
        .iter()
        .map(|s| board::StoryPlace {
            file: s.file.clone(),
            status: s.frontmatter.status.clone(),
            column: s.frontmatter.column.clone(),
        })
        .collect();
    let view = board::view(columns, &places);
    stories
        .iter()
        .map(|s| {
            let key = view.placement.get(&s.file);
            let column = key
                .and_then(|k| view.columns.iter().find(|c| &c.key == k))
                .map(|c| c.label.clone())
                .unwrap_or_default();
            StoryLine {
                id: s.frontmatter.id.clone(),
                title: s.frontmatter.title.clone(),
                component: component.to_string(),
                column,
                // A parked story (no state) is neither done nor backlog.
                state: board::state_of_status(s.frontmatter.status.as_deref()).unwrap_or(State::Ready),
                parked: s.frontmatter.parked_reason.as_deref().map(str::trim).filter(|r| !r.is_empty()).map(str::to_string),
            }
        })
        .collect()
}

/// The All chat's line for one project.
fn project_line(name: &str, running: bool, needs_you: usize, stories: &[ParsedStory]) -> ProjectLine {
    let done = stories
        .iter()
        .filter(|s| board::state_of_status(s.frontmatter.status.as_deref()) == Some(State::Done))
        .count();
    ProjectLine { name: name.to_string(), running, needs_you, done, total: stories.len(), to_decide: 0 }
}

/// What an All chat does with a reply's action blocks: one refusal for all.
fn refuse_all(blocks: &[Result<Action, String>]) -> Vec<ActionResult> {
    if blocks.is_empty() {
        return Vec::new();
    }
    vec![ActionResult { kind: "refused".into(), ok: false, line: ALL_CHAT_REFUSED.into(), ..Default::default() }]
}

/// What a turn started outside the app does with its reply's action blocks,
/// whatever its chat: one refusal for all.
fn refuse_outside(blocks: &[Result<Action, String>]) -> Vec<ActionResult> {
    if blocks.is_empty() {
        return Vec::new();
    }
    vec![ActionResult { kind: "refused".into(), ok: false, line: OUTSIDE_REFUSED.into(), ..Default::default() }]
}

/// The action cards of a complete reply. Only a turn started in the app, in a
/// chat whose project exists (`project`: its component paths), carries the
/// blocks out (`run`); an outside turn never does.
fn reply_actions(
    outside: bool,
    project: Option<&[String]>,
    blocks: &[Result<Action, String>],
    run: impl FnOnce(&[String]) -> Vec<ActionResult>,
) -> Vec<ActionResult> {
    if outside {
        return refuse_outside(blocks);
    }
    match project {
        Some(paths) => run(paths),
        None => refuse_all(blocks),
    }
}

/// A reply message as it would be stored, for when the store fails (the chat
/// was deleted meanwhile), so the UI still hears how the turn ended.
fn unstored(chat_id: i64, message_id: i64, engine: &str, text: &str, state: &str, error: Option<ChatError>, actions: Vec<ActionResult>) -> Message {
    Message {
        id: message_id,
        chat_id,
        role: "mohawer".into(),
        text: text.into(),
        engine: engine.into(),
        state: state.into(),
        error,
        actions,
        created_at: now_secs(),
        idea_off: false,
    }
}

/// A turn whose thread ended without finishing (a panic, or the thread never
/// started): end it (only this turn: `message_id`), store it `failed` and emit
/// `Error`.
fn abort_turn(
    runs: &ChatRuns,
    chat_id: i64,
    message_id: i64,
    engine: &str,
    store: impl FnOnce(&ChatError) -> Result<Message, String>,
    emit: impl FnOnce(ChatEvent),
) {
    runs.remove(chat_id, Some(message_id));
    let err = ChatError { kind: "engine".into(), message: ABNORMAL_END.into(), resets_at: None };
    let message = store(&err).unwrap_or_else(|_| unstored(chat_id, message_id, engine, "", "failed", Some(err), Vec::new()));
    emit(ChatEvent::Error { chat_id, message });
}

// ---- idea mode, the pure parts ----

/// What a keyword message does.
#[derive(Debug, PartialEq)]
enum KeywordAction {
    /// Answered by this note of Mezkaa's own; no turn.
    Note(String),
    /// Start the chat's idea session, then an idea turn.
    StartIdea,
    /// `$project-start` on a paused session: resume it (the stops kept), then
    /// an idea turn that welcomes the user back.
    ResumeIdea,
    /// `$project-pause` in an active session: pause it, answered by a note.
    Pause,
    /// `$project-end` in an active session: [`idea_end_requested`].
    EndRequested,
}

/// A keyword's action: from outside the app every keyword is refused; a start
/// needs a General chat (`in_project`: the chat's project name) without an
/// active session, and resumes a paused one; a pause and an end need an
/// active one (a paused chat is not in idea mode).
fn keyword_action(origin_outside: bool, in_project: Option<&str>, mode: IdeaMode, kw: Keyword) -> KeywordAction {
    if origin_outside {
        return KeywordAction::Note(idea::IDEA_PHONE.into());
    }
    let active = mode == IdeaMode::Active;
    match kw {
        Keyword::Start => match in_project {
            Some(name) => KeywordAction::Note(idea::only_general(name)),
            None if active => KeywordAction::Note(idea::IDEA_ALREADY.into()),
            None if mode == IdeaMode::Paused => KeywordAction::ResumeIdea,
            None => KeywordAction::StartIdea,
        },
        Keyword::Pause if active => KeywordAction::Pause,
        Keyword::Pause => KeywordAction::Note(idea::IDEA_NOT_ON.into()),
        Keyword::End if active => KeywordAction::EndRequested,
        Keyword::End if mode == IdeaMode::Paused => KeywordAction::Note(idea::IDEA_END_PAUSED.into()),
        Keyword::End => KeywordAction::Note(idea::IDEA_NOT_STARTED.into()),
    }
}

/// An idea turn's reply: the text to store (without its `mezkaa-idea`
/// block) and the stops after its last valid block, merged into `state`
/// (`None`: no valid block, nothing changes).
fn idea_reply(shown: &str, state: &IdeaState) -> (String, Option<IdeaState>) {
    let next = idea::read_idea_block(shown).map(|b| idea::merge(state, &b));
    (idea::strip_idea_blocks(shown), next)
}

/// The idea part of a turn's prompt: only for a turn started in the app in a
/// chat whose session is active (`state`), with the turn's extra (`None`:
/// `IdeaExtra::None`).
fn idea_prompt<'a>(outside: bool, state: Option<&'a IdeaState>, extra: Option<&IdeaExtra>) -> Option<IdeaPrompt<'a>> {
    if outside {
        return None;
    }
    Some(IdeaPrompt { state: state?, extra: extra.cloned().unwrap_or(IdeaExtra::None) })
}

/// What a Retry runs.
#[derive(Debug, PartialEq)]
enum RetryAs {
    /// A turn as before.
    Plain,
    /// A turn with this idea extra.
    Idea(IdeaExtra),
    /// The writing run again.
    Brief,
}

/// A Retry's run: a failed reply to `$project-end` is asked again as the same
/// refusal, with the stops open now (`state`: the active session's); with
/// every stop settled it was the writing run (failed, stopped short by a
/// quit, or its gaps' turn failed after the stops reopened: then they are
/// open and it is the refusal), and it runs again. A failed welcome-back
/// reply (a `$project-start` stored while paused, `stored_paused`, in a
/// session active now) is the welcome back again.
fn retry_idea(text: &str, state: Option<&IdeaState>, stored_paused: bool) -> RetryAs {
    let Some(state) = state else { return RetryAs::Plain };
    match idea::keyword(text) {
        Some(Keyword::End) => {}
        Some(Keyword::Start) if stored_paused => return RetryAs::Idea(IdeaExtra::Resumed),
        _ => return RetryAs::Plain,
    }
    match idea::gate(state) {
        Gate::AskOpen(open) => RetryAs::Idea(IdeaExtra::EndRefused(open)),
        Gate::Write => RetryAs::Brief,
    }
}

/// How a writing run ends, decided on its read answer and on how the turn
/// ended (a Stop or a quit recorded first wins, as in [`finish`]).
#[derive(Debug, PartialEq)]
enum BriefEnd {
    /// Hold the brief; the row becomes the note.
    Hold(Brief),
    /// Reopen these stops; the row goes on as an idea turn.
    Gaps(Vec<(String, String)>),
    /// The row ends as a turn would: stopped or failed with Retry.
    Reply(Finish),
}

fn brief_end(read: Result<BriefRead, Finish>, ended: Ended) -> BriefEnd {
    match (ended, read) {
        (Ended::Normal, Ok(BriefRead::Ok(b))) => BriefEnd::Hold(b),
        (Ended::Normal, Ok(BriefRead::Gaps(g))) => BriefEnd::Gaps(g),
        (Ended::Normal, Err(f)) => BriefEnd::Reply(f),
        (other, _) => BriefEnd::Reply(finish_unran(other, "")),
    }
}

/// The writing run with its one retry: `run` runs the engine on a prompt and
/// says how the run ended and what it answered. A complete answer that cannot
/// be read is asked again once, with the retry line after `base`, unless the
/// turn was stopped or is quitting (`still_on` false); a second unreadable
/// answer fails with the reason. A run that did not complete is the answer.
fn write_with_retry(base: &str, mut run: impl FnMut(&str) -> (Finish, String), still_on: impl Fn() -> bool) -> Result<BriefRead, Finish> {
    let mut prompt = base.to_string();
    let mut tried = false;
    loop {
        match run(&prompt) {
            (Finish::Complete, answer) => match idea_brief::read_brief(&answer) {
                Ok(read) => return Ok(read),
                Err(e) if !tried && still_on() => {
                    tried = true;
                    prompt = format!("{base}\n\n{}", idea_brief::retry_line(&e));
                }
                Err(e) => return Err(failed("engine", format!("{BRIEF_UNREADABLE}{e}"), None)),
            },
            (other, _) => return Err(other),
        }
    }
}

/// A keyword answered by a note (`sent.reply`): an outside turn's `Started`,
/// then the note's `Done`, then the end hook hears the note as the reply
/// (`Ended::Normal`), once. No lock may be held.
fn announce_note(outside: bool, sent: &ChatSent, mut emit: impl FnMut(ChatEvent), end: &EndOnce) {
    if outside {
        emit(ChatEvent::Started { chat_id: sent.chat.id, sent: sent.clone() });
    }
    then_tell(&mut emit, end, Ended::Normal)(ChatEvent::Done { chat_id: sent.chat.id, message: sent.reply.clone() });
}

// ---- gathering the turn's inputs (reads the app) ----

/// A project's id and components, as the prompt and the actions need them.
struct ProjectInputs {
    group_id: i64,
    paths: Vec<String>,
}

/// Everything the engine run needs, gathered before it starts.
struct TurnInputs {
    scope: Scope,
    turns: Vec<Turn>,
    /// The component folders (none for an All chat or an idea chat).
    components: Vec<String>,
    /// The empty folder, the working folder of a Codex or `agy` turn with no component.
    empty: PathBuf,
    /// `Some` for a chat whose project exists: actions may run.
    project: Option<ProjectInputs>,
    /// The stops of the chat's idea session, when one is active.
    idea: Option<IdeaState>,
}

/// The chat's project, when it still exists: `(id, name, component paths)`.
fn chat_project(conn: &rusqlite::Connection, chat: &Chat) -> Option<(i64, String, Vec<String>)> {
    let gid = chat.group_id?;
    let g = db::get_group(conn, gid).ok()?;
    let paths = db::group_component_paths(conn, gid).unwrap_or_default();
    Some((gid, g.name, paths))
}

/// The Mohawer engine for a chat (project → global → claude), and the chat's project name for
/// the working line (none for an app-wide chat).
fn mohawer_for(app: &tauri::AppHandle, chat_id: i64) -> Result<(String, Option<String>), String> {
    let (global, first, name) = {
        let db = app.state::<Db>();
        let conn = lock(&db.0);
        let chat = chat_store::get_chat(&conn, chat_id)?;
        let global = crate::engine_roles::load(&conn)?;
        let first = chat_project(&conn, &chat).and_then(|(_, _, p)| p.into_iter().next());
        (global, first, busy_name(&chat))
    };
    let project = first.and_then(|p| config::load(Path::new(&p)).ok()).map(|c| c.orchestrator);
    Ok((crate::engine_roles::resolve_mohawer(&global, project.as_ref()), name))
}

/// A chat's project name for the working line: none for an app-wide chat or an empty name.
fn busy_name(chat: &Chat) -> Option<String> {
    chat.group_id?;
    Some(chat.group_name.clone()).filter(|n| !n.trim().is_empty())
}

fn board_columns(path: &str) -> Vec<BoardColumn> {
    config::load(Path::new(path)).ok().and_then(|c| c.board).map(|b| b.columns).unwrap_or_default()
}

fn component_stories(path: &str) -> Vec<ParsedStory> {
    crate::parse_component_stories(&[path.to_string()]).unwrap_or_default()
}

/// The run state as the prompt reads it: `(mode, group_id)`.
fn run_state(app: &tauri::AppHandle) -> (String, Option<i64>) {
    let st = app.state::<crate::OrchState>();
    let g = lock(&st.0);
    (g.mode.clone(), g.group_id)
}

/// The empty folder an All chat's engine runs in.
fn empty_cwd(app: &tauri::AppHandle) -> PathBuf {
    let dir = app
        .path()
        .app_data_dir()
        .map(|d| d.join("chat-empty"))
        .unwrap_or_else(|_| std::env::temp_dir().join("mezkaa-chat-empty"));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// True while the one-time move is marked in `dir` (a dangling mark counts, as in `resolve_store_dir`).
fn roadmap_moving(dir: &Path) -> bool {
    dir.join(roadmap_store::MOVING).symlink_metadata().is_ok()
}

/// What Mohawer is shown of the project's roadmap, read from the first component's folder.
/// It only reads: it never creates, moves or excludes anything (not even through `store_dir`).
fn roadmap_section(first: &Path) -> Option<RoadmapSection> {
    let dir = roadmap_store::project_dir(first);
    if roadmap_moving(&dir) {
        return Some(RoadmapSection::Unreadable("it is being moved into the project; restart Mezkaa".into()));
    }
    let loaded = (|| {
        let roadmap = roadmap_store::load_roadmap(&dir)?;
        let generation = roadmap_store::load_generation(&dir)?;
        let writing = roadmap_store::load_writing(&dir)?;
        Ok::<_, String>((roadmap, generation, writing))
    })();
    let (roadmap, generation, writing) = match loaded {
        Ok(t) => t,
        Err(e) => return Some(RoadmapSection::Unreadable(e)),
    };
    let job = chat_prompt::job_line(&generation, &writing);
    if roadmap == rf::Roadmap::default() && job.is_none() {
        return None;
    }
    Some(RoadmapSection::Shown {
        file: dir.join("roadmap.json").to_string_lossy().into_owned(),
        job,
        features: roadmap.features,
    })
}

/// How many roadmap features wait for the user's decision (0 when unreadable or none).
fn features_to_decide(first: &Path) -> usize {
    let dir = roadmap_store::project_dir(first);
    if roadmap_moving(&dir) {
        return 0;
    }
    match roadmap_store::load_roadmap(&dir) {
        Ok(r) => r.features.iter().filter(|f| rf::columns(f).contains(&Column::Proposed)).count(),
        Err(_) => 0,
    }
}

fn project_scope(app: &tauri::AppHandle, gid: i64, name: String, paths: &[String]) -> ProjectState {
    let (mode, run_group) = run_state(app);
    let reg = app.state::<crate::runtime::RunRegistry>();
    let mut components = Vec::new();
    let mut stories = Vec::new();
    let mut running_ids = Vec::new();
    for p in paths {
        let columns = board_columns(p);
        let parsed = component_stories(p);
        let cname = folder_name(p);
        running_ids.extend(parsed.iter().filter(|s| reg.is_running(&s.file)).map(|s| s.frontmatter.id.clone()));
        stories.extend(story_lines(&cname, &columns, &parsed));
        components.push(ComponentInfo { name: cname, path: p.clone(), columns: column_names(&columns) });
    }
    let needs_you = crate::needs_you_in(paths).unwrap_or_default().into_iter().map(|i| i.title).collect();
    let last_end = paths.first().and_then(|first| {
        let (id, events) = newest_session(first)?;
        last_end_line(&id, &events)
    });
    let mut saved = crate::pulls::load_saved(paths);
    saved.sort_by(|a, b| b.modified_ms.cmp(&a.modified_ms));
    let prs = saved
        .into_iter()
        .map(|s| crate::chat_prompt::PrLine {
            title: s.record.title,
            url: s.record.url,
            base: s.record.base,
            draft: s.record.incomplete,
        })
        .collect();
    ProjectState {
        name,
        components,
        stories,
        prs,
        run: run_line(&mode, run_group, gid, &running_ids),
        needs_you,
        last_end,
        roadmap: paths.first().and_then(|p| roadmap_section(Path::new(p))),
    }
}

fn all_scope(app: &tauri::AppHandle) -> Vec<ProjectLine> {
    let groups: Vec<(i64, String, Vec<String>)> = {
        let db = app.state::<Db>();
        let conn = lock(&db.0);
        db::list_groups(&conn)
            .unwrap_or_default()
            .into_iter()
            .map(|g| {
                let paths = db::group_component_paths(&conn, g.id).unwrap_or_default();
                (g.id, g.name, paths)
            })
            .collect()
    };
    let (mode, run_group) = run_state(app);
    groups
        .into_iter()
        .map(|(id, name, paths)| {
            let stories = crate::parse_component_stories(&paths).unwrap_or_default();
            let needs = crate::needs_you_in(&paths).map(|v| v.len()).unwrap_or(0);
            let running = mode != "stopped" && run_group == Some(id);
            let mut line = project_line(&name, running, needs, &stories);
            line.to_decide = paths.first().map(|p| features_to_decide(Path::new(p))).unwrap_or(0);
            line
        })
        .collect()
}

/// What [`statuses`] needs of one project, read from its files.
struct GroupFacts {
    id: i64,
    name: String,
    /// Every component's stories.
    stories: Vec<ParsedStory>,
    /// The titles of what needs the user.
    needs: Vec<String>,
    /// The first component's newest session's end reason.
    last_end: Option<String>,
}

/// One status per project, in `groups`' order. `run` is the run state's
/// `(mode, group, running, queued)`: they are the run's project's own, and
/// `"stopped"`, 0, 0 for every other project.
fn statuses(groups: &[GroupFacts], run: (&str, Option<i64>, usize, usize)) -> Vec<ProjectStatus> {
    let (mode, run_group, running, queued) = run;
    groups
        .iter()
        .map(|g| {
            let (mode, running, queued) = if run_group == Some(g.id) { (mode, running, queued) } else { ("stopped", 0, 0) };
            let counts = project_line(&g.name, false, 0, &g.stories);
            ProjectStatus {
                id: g.id,
                name: g.name.clone(),
                mode: mode.to_string(),
                running,
                queued,
                last_end: g.last_end.clone(),
                needs: g.needs.clone(),
                done: counts.done,
                total: counts.total,
            }
        })
        .collect()
}

/// Every project's status, in `db::list_groups` order. `OrchState` is read and
/// released before `Db` is taken; the files are read with neither held.
pub fn project_statuses(app: &tauri::AppHandle) -> Vec<ProjectStatus> {
    let run = {
        let st = app.state::<crate::OrchState>();
        let g = lock(&st.0);
        (g.mode.clone(), g.group_id, g.running, g.queued)
    };
    let groups: Vec<(i64, String, Vec<String>)> = {
        let db = app.state::<Db>();
        let conn = lock(&db.0);
        db::list_groups(&conn)
            .unwrap_or_default()
            .into_iter()
            .map(|g| {
                let paths = db::group_component_paths(&conn, g.id).unwrap_or_default();
                (g.id, g.name, paths)
            })
            .collect()
    };
    let facts: Vec<GroupFacts> = groups
        .into_iter()
        .map(|(id, name, paths)| GroupFacts {
            id,
            name,
            stories: crate::parse_component_stories(&paths).unwrap_or_default(),
            needs: crate::needs_you_in(&paths).unwrap_or_default().into_iter().map(|i| i.title).collect(),
            last_end: paths.first().and_then(|first| last_end_reason(&newest_session(first)?.1)),
        })
        .collect();
    statuses(&facts, (&run.0, run.1, run.2, run.3))
}

/// The folders a turn's shell may read: every component, the app data folder and, when it
/// is there, the Mezkaa source folder.
fn read_roots(components: &[String], app_data: &Path, source: Option<&Path>) -> Vec<String> {
    let mut r: Vec<String> = components.to_vec();
    r.push(app_data.to_string_lossy().into_owned());
    if let Some(s) = source {
        r.push(s.to_string_lossy().into_owned());
    }
    r
}

/// The parent of this crate's folder when it holds `src-tauri/Cargo.toml` (a build from source).
fn mezkaa_source_dir() -> Option<PathBuf> {
    let parent = Path::new(env!("CARGO_MANIFEST_DIR")).parent()?;
    parent.join("src-tauri").join("Cargo.toml").is_file().then(|| parent.to_path_buf())
}

/// Whether a conversational turn on `engine` gets a shell. A web lookup's follow-up
/// (`follow_up`) never: a web page can steer it, so it runs closed and asks no gate. Else
/// Claude and Codex always (their own box holds it); `agy` only when `agy_chat_gate` says its
/// chat gate passed for the installed binary (`agy_selftest::chat_shell_ok`), else its turn
/// runs the closed reader.
fn turn_has_shell(engine: &str, follow_up: bool, agy_chat_gate: impl FnOnce() -> bool) -> bool {
    !follow_up && (engine != "agy" || agy_chat_gate())
}

/// The paths a conversational turn is told about, and how far its shell reaches on `engine`:
/// agy's own box forbids reads under the home folder, so its shell reaches only the folder
/// it starts in; Claude (the read roots) and Codex (the whole disk) reach the rest; a turn
/// with no `shell` is told it has none.
fn chat_paths(engine: &str, components: &[String], app_data: &Path, source: Option<&Path>, shell: bool) -> chat_prompt::ChatPaths {
    let s = |p: &Path| p.to_string_lossy().into_owned();
    chat_prompt::ChatPaths {
        db: s(&app_data.join(db::DB_FILE)),
        app_data: s(app_data),
        components: components.to_vec(),
        source: source.map(s),
        reach: match (shell, engine) {
            (false, _) => chat_prompt::ShellReach::Closed,
            (true, "agy") => chat_prompt::ShellReach::ComponentOnly,
            (true, _) => chat_prompt::ShellReach::Full,
        },
    }
}

/// A turn's one write folder: in the temp tree (never under a read root, whose Edit deny
/// would win over the write allow), in a folder of the app's own identifier (`identifier`,
/// from `tauri.conf.json`), so the UI test copy (`….uitest`) and the app, which share the temp
/// tree and number their replies apart, never share a scratch folder. In the identifier,
/// anything but ASCII letters, digits, `.`, `-` and `_` becomes `_`.
fn scratch_dir(temp: &Path, identifier: &str, reply_id: i64) -> PathBuf {
    let id: String = identifier.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).collect();
    let id = if id.is_empty() { "app".to_string() } else { id };
    temp.join(format!("mezkaa-chat-scratch-{id}")).join(reply_id.to_string())
}

/// What an agy turn shows while its chat gate may run a test (up to the self-test's bound).
const AGY_GATE_STATUS: &str = "Checking Antigravity's shell…";

/// The status a turn shows before its shell is decided: [`AGY_GATE_STATUS`] for an `agy` turn
/// that is no follow-up and whose chat gate would run a test now (`would_test`, asked only
/// then: `agy_selftest::chat_test_pending`); else none.
fn gate_status(engine: &str, follow_up: bool, would_test: impl FnOnce() -> bool) -> Option<&'static str> {
    (engine == "agy" && !follow_up && would_test()).then_some(AGY_GATE_STATUS)
}

/// The scratch folder, made on creation and removed on drop, whatever way the turn ends.
struct ScratchGuard(PathBuf);

impl ScratchGuard {
    fn create(dir: PathBuf) -> std::io::Result<Self> {
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The turn's working folder: a Claude turn with a `shell` the scratch folder; any other
/// turn the first component, else the empty folder (a closed turn as it always ran).
fn turn_cwd(engine: &str, components: &[String], scratch: &Path, empty: &Path, shell: bool) -> PathBuf {
    if engine == "claude" && shell {
        return scratch.to_path_buf();
    }
    components.first().map(PathBuf::from).unwrap_or_else(|| empty.to_path_buf())
}

/// A closed turn's further components, each an `--add-dir` on Claude (it starts in the
/// first); a turn with a `shell` reaches its read roots instead, so none.
fn closed_add_dirs(components: &[String], shell: bool) -> Vec<String> {
    if shell {
        return Vec::new();
    }
    components.iter().skip(1).cloned().collect()
}

/// The turn's inputs. A turn from outside the app (`outside`) never reads the
/// stops (ledger m12).
fn gather(app: &tauri::AppHandle, chat_id: i64, user_id: i64, outside: bool) -> TurnInputs {
    let (earlier, project, idea) = {
        let db = app.state::<Db>();
        let conn = lock(&db.0);
        let earlier: Vec<Message> = chat_store::messages(&conn, chat_id)
            .unwrap_or_default()
            .into_iter()
            .filter(|m| m.id < user_id)
            .collect();
        let project = chat_store::get_chat(&conn, chat_id).ok().and_then(|c| chat_project(&conn, &c));
        let idea = if outside { None } else {
            chat_store::idea_get(&conn, chat_id).ok().flatten().filter(|s| s.active()).map(|s| s.state)
        };
        (earlier, project, idea)
    };
    let turns = if idea.is_some() { idea_history(&earlier) } else { history(&earlier) };
    match project {
        Some((gid, name, paths)) => {
            let scope = Scope::Project(project_scope(app, gid, name, &paths));
            TurnInputs { scope, turns, components: paths.clone(), empty: empty_cwd(app), project: Some(ProjectInputs { group_id: gid, paths }), idea }
        }
        None => TurnInputs {
            scope: Scope::All(all_scope(app)),
            turns,
            components: Vec::new(),
            empty: empty_cwd(app),
            project: None,
            idea,
        },
    }
}

// ---- the production Deps ----

/// The roadmap feature of the project whose first component is `first` that has this id
/// (case ignored), as stored. It only reads; none while the roadmap is being moved or
/// unreadable.
fn roadmap_feature_id(first: &Path, id: &str) -> Option<String> {
    let dir = roadmap_store::project_dir(first);
    if roadmap_moving(&dir) {
        return None;
    }
    let want = id.trim();
    let r = roadmap_store::load_roadmap(&dir).ok()?;
    r.features.into_iter().map(|f| f.id).find(|f| f.eq_ignore_ascii_case(want))
}

/// Runs `f` with the one production `chat_actions::Deps`: the Board's hand
/// move, the run-state lock plus the Board's move check around an Undo's
/// write, the project's id counter (`crate::reserve_id`) and its roadmap's
/// feature ids. `project` is the chat's project (id, component paths); an
/// Undo passes none, and creates and finds nothing. Call it holding no lock.
fn with_deps<R>(app: &tauri::AppHandle, project: Option<(i64, &[String])>, f: impl FnOnce(&Deps) -> R) -> R {
    let move_story = |file: &str, component: &str, target: board::MoveTarget| {
        crate::move_story_in(app, file, component, target)
    };
    let guarded = |file: &str, write: &mut dyn FnMut() -> Result<(), String>| -> Result<(), String> {
        let st = app.state::<crate::OrchState>();
        // Poison-tolerant: only `board::move_allowed` may refuse before the
        // write, since that refusal is the one that keeps an Undo.
        let g = lock(&st.0);
        let reg = app.state::<crate::runtime::RunRegistry>();
        let canonical = std::fs::canonicalize(file).map(|p| p.to_string_lossy().into_owned()).ok();
        let running = reg.is_running(file) || canonical.is_some_and(|c| reg.is_running(&c));
        board::move_allowed(&g.mode, g.mode == "preparing", running)?;
        let result = write();
        drop(g);
        result
    };
    let next_id = || -> Result<String, String> {
        let (group_id, _) = project.ok_or_else(|| "This chat has no project.".to_string())?;
        crate::reserve_id(app, group_id)
    };
    let feature_id = |id: &str| {
        let (_, paths) = project?;
        roadmap_feature_id(Path::new(paths.first()?), id)
    };
    let edit_story = |file: &str,
                      component: &str,
                      compute: &mut dyn FnMut(&str) -> Result<String, String>|
     -> Result<(String, String), crate::chat_actions::EditRefusal> {
        crate::edit_story_in(app, file, component, compute)
    };
    let deps = Deps {
        move_story: &move_story,
        guarded: &guarded,
        next_id: &next_id,
        feature_id: &feature_id,
        edit_story: &edit_story,
    };
    f(&deps)
}

/// A project's components as the actions read them, read now (after the
/// engine run), so a move or create sees the files as they are.
fn action_components(paths: &[String]) -> Vec<chat_actions::Component> {
    paths
        .iter()
        .map(|p| chat_actions::Component {
            name: folder_name(p),
            path: p.clone(),
            columns: board_columns(p),
            stories: component_stories(p),
        })
        .collect()
}

// ---- the turn ----

/// One turn to run: the chat, the message answered, the reply row, the engine.
struct TurnSpec {
    chat_id: i64,
    user_id: i64,
    reply_id: i64,
    engine: String,
    text: String,
    /// Started outside the app: the outside rules, no actions carried out.
    outside: bool,
    /// What an idea turn adds to its prompt (`None`: nothing more). Used only
    /// when the chat's session is active and the turn started in the app.
    idea: Option<IdeaExtra>,
    /// The writing run of the idea's brief ([`write_brief`]), not a reply.
    writes_brief: bool,
    /// A web lookup's follow-up: closed (no shell, no chat gate), and a lookup it asks for is
    /// refused. Its `text` carries the `WEB QUESTION` and `WEB ANSWER` blocks.
    follow_up: bool,
    /// A web lookup's question: the thread runs the lookup ([`look_up`]) in this row first.
    lookup: Option<String>,
    /// Told once at the turn's end, however it ends (empty for an app turn).
    end: Arc<EndOnce>,
}

fn emit(app: &tauri::AppHandle, ev: ChatEvent) {
    let _ = app.emit(CHAT_EVENT, ev);
}

fn emit_idea(app: &tauri::AppHandle, s: &chat_store::IdeaSession) {
    let _ = app.emit(IDEA_EVENT, idea_event(s, test_folder(app)));
}

/// An idea turn's complete reply (`shown`): its last valid block merged into
/// the stops as stored now, when the session is still active, and the UI
/// told after `Db` is released. Returns the text to store, without the block.
fn record_idea(app: &tauri::AppHandle, chat_id: i64, shown: &str) -> String {
    let (text, changed) = {
        let db = app.state::<Db>();
        let conn = lock(&db.0);
        match chat_store::idea_get(&conn, chat_id).ok().flatten().filter(|s| s.active()) {
            Some(mut s) => {
                let (text, next) = idea_reply(shown, &s.state);
                let changed = match next {
                    Some(next) if chat_store::idea_set_state(&conn, chat_id, &next).is_ok() => {
                        s.state = next;
                        Some(s)
                    }
                    _ => None,
                };
                (text, changed)
            }
            None => (idea::strip_idea_blocks(shown), None),
        }
    };
    if let Some(s) = changed {
        emit_idea(app, &s);
    }
    text
}

/// Stores the reply's end, or builds it unstored when the row is gone.
fn store(app: &tauri::AppHandle, t: &TurnSpec, text: &str, state: &str, error: Option<ChatError>, actions: Vec<ActionResult>) -> Message {
    let stored = {
        let db = app.state::<Db>();
        let conn = lock(&db.0);
        chat_store::finish_message(&conn, t.reply_id, text, state, error.as_ref(), &actions)
    };
    stored.unwrap_or_else(|_| unstored(t.chat_id, t.reply_id, &t.engine, text, state, error, actions))
}

/// Starts the turn's thread. However the thread ends without finishing (a
/// panic, or it never starts), its guard stores the reply `failed`, emits
/// `Error`, ends the turn and tells the end hook (`Ended::Normal`) when
/// `run_turn` has not told it already. The thread holds `busy_guard` (the
/// working line's entry) and drops it after the turn's own guard; the writing
/// run may swap it for its own line ([`write_brief`]).
fn start(app: &tauri::AppHandle, t: TurnSpec, busy_guard: crate::busy::BusyGuard) {
    let guard_app = app.clone();
    let (chat_id, reply_id, engine, end) = (t.chat_id, t.reply_id, t.engine.clone(), t.end.clone());
    let guard = crate::OnDrop(Some(move || {
        let runs = guard_app.state::<ChatRuns>();
        abort_turn(
            &runs,
            chat_id,
            reply_id,
            &engine,
            |err| {
                let db = guard_app.state::<Db>();
                let conn = lock(&db.0);
                chat_store::finish_message(&conn, reply_id, "", "failed", Some(err), &[])
            },
            then_tell(|ev| emit(&guard_app, ev), &end, Ended::Normal),
        );
    }));
    let app = app.clone();
    let spawned = std::thread::Builder::new().name(format!("chat-turn-{chat_id}")).spawn(move || {
        let mut busy = busy_guard;
        let guard = guard;
        match &t.lookup {
            // The lookup's thread hands its line to the follow-up's thread, if any.
            Some(question) => look_up(&app, &t, question, busy),
            None if t.writes_brief => write_brief(&app, &t, &mut busy),
            None => run_turn(&app, &t),
        }
        guard.disarm();
    });
    // On a spawn failure the closure, and with it the guard, is dropped here.
    drop(spawned);
}

/// A turn's status while the engine works.
const THINKING: &str = "Mohawer is thinking…";

fn run_turn(app: &tauri::AppHandle, t: &TurnSpec) {
    let runs = app.state::<ChatRuns>();
    emit(app, ChatEvent::Status { chat_id: t.chat_id, message_id: t.reply_id, text: THINKING.into() });

    let inputs = gather(app, t.chat_id, t.user_id, t.outside);
    let idea = idea_prompt(t.outside, inputs.idea.as_ref(), t.idea.as_ref());
    let app_data = app.path().app_data_dir().unwrap_or_else(|_| std::env::temp_dir());
    let source = mezkaa_source_dir();
    // On agy this may run its chat gate's test once for the binary (bounded, one at a time):
    // the turn says so first, and goes back to "thinking" after.
    let checking = gate_status(&t.engine, t.follow_up, crate::agy_selftest::chat_test_pending);
    if let Some(text) = checking {
        emit(app, ChatEvent::Status { chat_id: t.chat_id, message_id: t.reply_id, text: text.into() });
    }
    let shell = turn_has_shell(&t.engine, t.follow_up, crate::agy_selftest::chat_shell_ok);
    if checking.is_some() {
        emit(app, ChatEvent::Status { chat_id: t.chat_id, message_id: t.reply_id, text: THINKING.into() });
    }
    let paths = chat_paths(&t.engine, &inputs.components, &app_data, source.as_deref(), shell);
    let prompt = chat_prompt::compose_for(&inputs.scope, &inputs.turns, &t.text, now_secs(), t.outside, idea.as_ref(), Some(&paths));
    // The scratch folder exists before the argv and settings are built (so it canonicalizes)
    // and goes on every exit (the guard's drop).
    let scratch_at = scratch_dir(&std::env::temp_dir(), &app.config().identifier, t.reply_id);
    let scratch = ScratchGuard::create(scratch_at.clone());
    let scratch_path = scratch.as_ref().map(|g| g.path().to_path_buf()).unwrap_or(scratch_at);
    let cwd = turn_cwd(&t.engine, &inputs.components, &scratch_path, &inputs.empty, shell);
    let mut reader = Reader::new(&t.engine, &cwd);
    let ran: Result<(RunExit, StreamSignals), String> = scratch.as_ref().map_err(|e| format!("Mohawer could not make its scratch folder: {e}")).and_then(|_| {
        let roots = read_roots(&inputs.components, &app_data, source.as_deref());
        let reach = if shell { engine::ChatReach::Shell { roots, scratch: scratch_path.clone() } } else { engine::ChatReach::Closed };
        engine::chat_argv(&t.engine, &prompt, &closed_add_dirs(&inputs.components, shell), &reach).map_err(|_| NO_CHAT_ENGINE.to_string())
    }).and_then(|args| {
        // A Codex turn is guarded first: a failed gate starts nothing and says why.
        if t.engine == "codex" { engine::codex_guarded(engine::CodexGuard::ReadOnly, args, &cwd, &[]) } else { Ok(args) }
    }).map(|args| {
        // Must not panic: no unwraps, a failed emit is ignored.
        let mut on_raw = |raw: &str| {
            for piece in reader.line(raw) {
                let ev = match piece {
                    Piece::Status(text) => ChatEvent::Status { chat_id: t.chat_id, message_id: t.reply_id, text },
                    Piece::Token(text) => ChatEvent::Token { chat_id: t.chat_id, message_id: t.reply_id, text },
                    Piece::End { .. } => continue,
                };
                emit(app, ev);
            }
        };
        let mut on_spawn = |k: KillHandle| runs.set_kill(t.chat_id, k);
        engine::run_chat_engine(&t.engine, &args, &cwd, TURN_LIMITS, &mut on_raw, &mut on_spawn, &[])
    });

    // The decision point: a Stop or a quit recorded before this wins.
    let ended = runs.end(t.chat_id);
    let result = match &ran {
        Ok((exit, signals)) => {
            // A stopped or quit turn needs no install probe: `finish` rules on it first.
            let installed = ended != Ended::Normal || engine::available_engines().iter().any(|e| e == &t.engine);
            let heard = Heard { ended_ok: reader.ended_ok(), auth_failed: reader.auth_failed(), error_text: reader.error_text() };
            finish(heard, ended, installed, &outcome::classify(&t.engine, exit, signals))
        }
        Err(e) => finish_unran(ended, e),
    };

    if let Ok((_, signals)) = &ran {
        merge_usage(app, &t.engine, signals);
    }

    let parsed = chat_actions::parse_reply(reader.text());
    // An idea turn's reply is stored without its `mezkaa-idea` block; only a
    // complete one's block is read into the stops.
    let shown = match (&idea, &result) {
        (Some(_), Finish::Complete) => record_idea(app, t.chat_id, &parsed.shown),
        (Some(_), _) => idea::strip_idea_blocks(&parsed.shown),
        (None, _) => parsed.shown.clone(),
    };
    let ev = match result {
        Finish::Complete => {
            let project = inputs.project.as_ref().map(|p| p.paths.as_slice());
            let group_id = inputs.project.as_ref().map(|p| p.group_id);
            let actions = reply_actions(t.outside, project, &parsed.blocks, |paths| {
                let components = action_components(paths);
                let at = group_id.map(|g| (g, paths));
                with_deps(app, at, |deps| chat_actions::run_actions_with(&components, &parsed.blocks, deps, t.follow_up))
            });
            ChatEvent::Done { chat_id: t.chat_id, message: store(app, t, &shown, "complete", None, actions) }
        }
        Finish::Stopped => {
            ChatEvent::Done { chat_id: t.chat_id, message: store(app, t, &shown, "stopped", None, Vec::new()) }
        }
        Finish::Failed(e) => {
            ChatEvent::Error { chat_id: t.chat_id, message: store(app, t, &shown, "failed", Some(e), Vec::new()) }
        }
    };
    // The reply as stored, or as `unstored` built it when the row was gone.
    then_tell(|ev| emit(app, ev), &t.end, ended)(ev);
}

/// Merges a run's fresh usage reading into the run state (`OrchState` alone,
/// no other lock held).
fn merge_usage(app: &tauri::AppHandle, engine: &str, signals: &StreamSignals) {
    if let Some(u) = usage_from(engine, signals, crate::orchestrator::unix_now()) {
        let st = app.state::<crate::OrchState>();
        let mut g = lock(&st.0);
        crate::merge_usage(&mut g.usage, vec![u]);
    }
}

// ---- the writing run ----

/// The writing run's thread body. The working line says "Writing the idea
/// brief" while it writes; when its gaps go on as an idea turn in the same
/// claimed row, the line becomes the reply's. Each new entry is taken before
/// the old one is dropped (the assignment), and the thread holds the last.
fn write_brief(app: &tauri::AppHandle, t: &TurnSpec, busy: &mut crate::busy::BusyGuard) {
    *busy = crate::busy(app, crate::busy::BusyKind::IdeaBrief, None);
    let Some(gaps) = run_brief(app, t) else { return };
    let name = {
        let db = app.state::<Db>();
        let conn = lock(&db.0);
        chat_store::get_chat(&conn, t.chat_id).ok().and_then(|c| busy_name(&c))
    };
    *busy = crate::busy(app, crate::busy::BusyKind::Chat, name.as_deref());
    let turn = TurnSpec {
        chat_id: t.chat_id,
        user_id: t.user_id,
        reply_id: t.reply_id,
        engine: t.engine.clone(),
        text: t.text.clone(),
        outside: false,
        idea: Some(IdeaExtra::Gaps(gaps)),
        writes_brief: false,
        follow_up: false,
        lookup: None,
        end: t.end.clone(),
    };
    run_turn(app, &turn);
}

/// One writing run (with its retry) in the claimed row `t.reply_id`.
/// `Some(gaps)`: the stops were reopened and stored, the claim is kept, and
/// the caller goes on with the idea turn. `None`: the turn is ended here
/// (`runs.end`, the decision point) and its row stored: the note with the
/// brief held, or stopped, or failed with Retry.
fn run_brief(app: &tauri::AppHandle, t: &TurnSpec) -> Option<Vec<(String, String)>> {
    let runs = app.state::<ChatRuns>();
    emit(app, ChatEvent::Status { chat_id: t.chat_id, message_id: t.reply_id, text: BRIEF_STATUS.into() });
    let (earlier, state) = {
        let db = app.state::<Db>();
        let conn = lock(&db.0);
        let earlier: Vec<Message> =
            chat_store::messages(&conn, t.chat_id).unwrap_or_default().into_iter().filter(|m| m.id < t.user_id).collect();
        let state = chat_store::idea_get(&conn, t.chat_id).ok().flatten().filter(|s| s.active()).map(|s| s.state);
        (earlier, state)
    };
    let conversation = idea_brief::conversation(&earlier);
    let cwd = empty_cwd(app);
    let state = state.unwrap_or_default();
    let read = if idea_brief::too_long(&state, &conversation) {
        // Checked before the claim; again here for a Retry.
        Err(failed("too_long", idea_brief::BRIEF_TOO_LONG.into(), None))
    } else {
        let base = chat_prompt::brief_prompt(&state, &conversation);
        write_with_retry(&base, |prompt| brief_engine_run(app, t, prompt, &cwd, &runs), || runs.peek(t.chat_id) == Ended::Normal)
    };

    // Gaps with no Stop or quit so far: reopen them and keep the claim.
    let gaps = match (runs.peek(t.chat_id), read) {
        (Ended::Normal, Ok(BriefRead::Gaps(gaps))) => gaps,
        (_, read) => {
            end_brief(app, t, &runs, read);
            return None;
        }
    };
    let keys: Vec<String> = gaps.iter().map(|(k, _)| k.clone()).collect();
    let changed = {
        let db = app.state::<Db>();
        let conn = lock(&db.0);
        chat_store::idea_get(&conn, t.chat_id).ok().flatten().filter(|s| s.active()).and_then(|mut s| {
            s.state = idea::reopen(&s.state, &keys);
            chat_store::idea_set_state(&conn, t.chat_id, &s.state).ok().map(|()| s)
        })
    };
    if let Some(s) = changed {
        emit_idea(app, &s);
    }
    Some(gaps)
}

/// The writing run's end when it does not go on as an idea turn: the turn is
/// ended (the decision point), its row stored and told, and the card shown
/// for a held brief, after the row's event, with no lock held.
fn end_brief(app: &tauri::AppHandle, t: &TurnSpec, runs: &ChatRuns, read: Result<BriefRead, Finish>) {
    // The decision point: a Stop or a quit recorded before this wins.
    let ended = runs.end(t.chat_id);
    let (ev, card) = match brief_end(read, ended) {
        BriefEnd::Hold(brief) => {
            let held = {
                let db = app.state::<Db>();
                let conn = lock(&db.0);
                hold_brief(&conn, t, &brief)
            };
            match held {
                Ok((message, session)) => (ChatEvent::Done { chat_id: t.chat_id, message }, Some((session, idea_brief::card(&brief)))),
                Err(e) => {
                    let err = ChatError { kind: "engine".into(), message: e, resets_at: None };
                    (ChatEvent::Error { chat_id: t.chat_id, message: store(app, t, "", "failed", Some(err), Vec::new()) }, None)
                }
            }
        }
        BriefEnd::Reply(Finish::Stopped) => (ChatEvent::Done { chat_id: t.chat_id, message: store(app, t, "", "stopped", None, Vec::new()) }, None),
        BriefEnd::Reply(Finish::Failed(e)) => (ChatEvent::Error { chat_id: t.chat_id, message: store(app, t, "", "failed", Some(e), Vec::new()) }, None),
        // Neither comes here: a complete run is read into Hold or Gaps, and a
        // Stop or a quit is never undone, so gaps after `peek` said Normal
        // returned above. Stored as an abnormal end, with Retry.
        BriefEnd::Reply(Finish::Complete) | BriefEnd::Gaps(_) => {
            let err = ChatError { kind: "engine".into(), message: ABNORMAL_END.into(), resets_at: None };
            (ChatEvent::Error { chat_id: t.chat_id, message: store(app, t, "", "failed", Some(err), Vec::new()) }, None)
        }
    };
    then_tell(|ev| emit(app, ev), &t.end, ended)(ev);
    if let Some((session, card)) = card {
        let _ = app.emit(IDEA_EVENT, card_event(&session, card, test_folder(app)));
    }
}

/// Holds `brief` in the chat's active session for the `$project-end` row
/// `t.user_id`, then ends the reply row as the note; `Err` (nothing held)
/// when the session is gone or a store fails.
fn hold_brief(conn: &rusqlite::Connection, t: &TurnSpec, brief: &Brief) -> Result<(Message, chat_store::IdeaSession), String> {
    let session = chat_store::idea_get(conn, t.chat_id)?
        .filter(|s| s.active())
        .ok_or_else(|| idea::IDEA_NOT_STARTED.to_string())?;
    let raw = serde_json::to_value(brief).map_err(|e| e.to_string())?;
    chat_store::idea_hold_brief(conn, t.chat_id, &raw, t.user_id)?;
    match chat_store::note_in_place(conn, t.reply_id, BRIEF_WRITTEN) {
        Ok(m) => Ok((m, session)),
        Err(e) => {
            let _ = chat_store::idea_drop_brief(conn, t.chat_id);
            Err(e)
        }
    }
}

/// One engine run of the writing run: Mohawer's engine with the closed chat
/// argv and no added folder (Codex guarded read-only first; a failed gate
/// starts nothing and says why), in `cwd` (the empty folder), the kill handle
/// kept for Stop. No lock is held across it. Its text is not streamed into
/// the bubble (it is the block's JSON). Says how the run ended (`peek`: the
/// claim is kept) and the answer's text.
fn brief_engine_run(app: &tauri::AppHandle, t: &TurnSpec, prompt: &str, cwd: &Path, runs: &ChatRuns) -> (Finish, String) {
    let mut reader = Reader::new(&t.engine, cwd);
    let ran: Result<(RunExit, StreamSignals), String> = engine::chat_argv(&t.engine, prompt, &[], &engine::ChatReach::Closed).map_err(|_| NO_CHAT_ENGINE.to_string()).and_then(|args| {
        if t.engine == "codex" { engine::codex_guarded(engine::CodexGuard::ReadOnly, args, cwd, &[]) } else { Ok(args) }
    }).map(|args| {
        // Must not panic: no unwraps.
        let mut on_raw = |raw: &str| {
            let _ = reader.line(raw);
        };
        let mut on_spawn = |k: KillHandle| runs.set_kill(t.chat_id, k);
        engine::run_chat_engine(&t.engine, &args, cwd, BRIEF_LIMITS, &mut on_raw, &mut on_spawn, &[])
    });
    let ended = runs.peek(t.chat_id);
    let fin = match &ran {
        Ok((exit, signals)) => {
            merge_usage(app, &t.engine, signals);
            let installed = ended != Ended::Normal || engine::available_engines().iter().any(|e| e == &t.engine);
            let heard = Heard { ended_ok: reader.ended_ok(), auth_failed: reader.auth_failed(), error_text: reader.error_text() };
            finish(heard, ended, installed, &outcome::classify(&t.engine, exit, signals))
        }
        Err(e) => finish_unran(ended, e),
    };
    (fin, reader.text().to_string())
}

// ---- a web lookup ----

/// The lookup's status in its bubble.
const WEB_STATUS: &str = "Looking it up on the web…";
/// The research run's ceilings: searching and reading pages is slower than a reply.
const WEB_LIMITS: RunLimits = RunLimits { timeout: Duration::from_secs(600), stall: Some(Duration::from_secs(180)) };
const WEB_EMPTY: &str = "the web run gave no answer";
const WEB_STOPPED: &str = "stopped by you";
const WEB_QUIT: &str = "Mezkaa was closed before it finished";
const WEB_NOT_STORED: &str = "the follow-up reply could not be stored";
const WEB_NO_APP_DATA: &str = "Mezkaa's app data folder is unknown, so the web run has no empty folder to run in";
const NOT_A_LOOKUP: &str = "That card is not a web lookup.";
const LOOKED_UP_ALREADY: &str = "This was looked up already.";
const LOOKUP_REFUSED: &str = "That web lookup was refused.";

/// The question of a web lookup card that can still run: a `web_lookup` card, `ok` and not
/// used (`undone`), read back from its line (`chat_actions::LOOKUP_LINE`).
pub(crate) fn accept_lookup(card: &ActionResult) -> Result<String, String> {
    if card.kind != "web_lookup" {
        return Err(NOT_A_LOOKUP.into());
    }
    if !card.ok {
        return Err(LOOKUP_REFUSED.into());
    }
    if card.undone {
        return Err(LOOKED_UP_ALREADY.into());
    }
    card.line
        .strip_prefix(chat_actions::LOOKUP_LINE)
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(str::to_string)
        .ok_or_else(|| NOT_A_LOOKUP.to_string())
}

/// A tapped web lookup card: used, with the note `chat_store::LOOKED_UP`; it runs once.
fn mark_looked_up(card: &mut ActionResult) {
    card.undone = true;
    card.note = Some(chat_store::LOOKED_UP.into());
}

/// The note a lookup's row ends as when its answer goes on to the follow-up.
fn looked_up_note(question: &str) -> String {
    format!("Looked up on the web: {question}")
}

/// The note a lookup's row ends as when no follow-up starts.
fn failed_note(question: &str, why: &str) -> String {
    format!("{}\nThe lookup failed: {why}", looked_up_note(question))
}

/// The research run's answer, or why there is none, in words.
fn web_answer(engine: &str, run: &crate::outcome::EngineRun) -> Result<String, String> {
    if let WorkerOutcome::RateLimited { .. } = outcome::classify(engine, &run.exit, &run.signals) {
        return Err("Mohawer's engine has hit its usage limit".into());
    }
    match &run.exit {
        RunExit::Ok => Ok(run.output.clone()),
        RunExit::SpawnFailed(why) => Err(why.trim().to_string()),
        RunExit::TimedOut => Err(format!("it took longer than {} minutes", WEB_LIMITS.timeout.as_secs() / 60)),
        RunExit::Stalled { silent_secs } => Err(format!("it went silent for {} minutes", ((silent_secs + 30) / 60).max(1))),
        RunExit::Unreachable { .. } => Err("it could not reach its service".into()),
        RunExit::Cancelled => Err("it was stopped".into()),
        RunExit::Failed(t) => Err(t.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("it ended with an error").to_string()),
    }
}

/// How the lookup ends, decided on how the turn ended so far (a Stop or a quit recorded
/// first wins, as in [`finish`]) and on the run's answer: the trimmed answer for the
/// follow-up, or why there is none.
fn lookup_answer(ended: Ended, got: Result<String, String>) -> Result<String, String> {
    if ended != Ended::Normal {
        return Err(why_ended(ended).into());
    }
    let answer = got?.trim().to_string();
    if answer.is_empty() { Err(WEB_EMPTY.into()) } else { Ok(answer) }
}

/// Why a lookup that had its answer starts no follow-up: a Stop, a quit, or (`Normal`) a
/// store that failed at the hand-over.
fn why_ended(ended: Ended) -> &'static str {
    match ended {
        Ended::Stopped => WEB_STOPPED,
        Ended::Quit => WEB_QUIT,
        Ended::Normal => WEB_NOT_STORED,
    }
}

/// The research run's folder: `<app data>/chat-web/`, never a checkout.
fn web_dir(app_data: &Path) -> PathBuf {
    app_data.join("chat-web")
}

/// Makes `dir` when it is not there and empties what is in it. The folder itself stays, so
/// a lookup running in it from another chat keeps its folder (no research run writes).
/// A lookup in another chat may empty the folder at the same moment: an entry it removed
/// first is no failure. An entry that cannot be listed (gone) is skipped the same way.
fn empty_web_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    for entry in std::fs::read_dir(dir)? {
        let p = match entry {
            Ok(e) => e.path(),
            Err(e) => {
                gone_is_fine(Err(e))?;
                continue;
            }
        };
        match p.symlink_metadata() {
            Ok(m) if m.is_dir() => gone_is_fine(std::fs::remove_dir_all(&p))?,
            _ => gone_is_fine(std::fs::remove_file(&p))?,
        }
    }
    Ok(())
}

/// `r`, with "not found" (already removed) taken as done.
fn gone_is_fine(r: std::io::Result<()>) -> std::io::Result<()> {
    match r {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// The research run for `question` on Mohawer's engine (`t.engine`), through
/// `research_engine_run` (web only, refused first in the UI test copy, `research_argv`'s
/// refusal of any other engine in words), in [`web_dir`], with the kill handle kept for Stop.
/// No lock is held across it. Its answer, or why there is none.
fn web_run(app: &tauri::AppHandle, t: &TurnSpec, question: &str, runs: &ChatRuns) -> Result<String, String> {
    let base = app.path().app_data_dir().map_err(|_| WEB_NO_APP_DATA.to_string())?;
    let dir = web_dir(&base);
    empty_web_dir(&dir).map_err(|e| format!("its folder could not be made: {e}"))?;
    let prompt = chat_prompt::web_lookup_prompt(question, &t.engine);
    let mut on_line = |_: &str| {};
    let mut on_spawn = |k: KillHandle| runs.set_kill(t.chat_id, k);
    let run = crate::research_engine_run(&t.engine, &dir, &prompt, WEB_LIMITS, &mut on_line, &mut on_spawn);
    merge_usage(app, &t.engine, &run.signals);
    web_answer(&t.engine, &run)
}

/// The lookup's thread body, in the claimed row `t.reply_id`: the research run, then, with
/// an answer and no Stop or quit before the hand-over ([`ChatRuns::pass_on`], the decision
/// point), the row ends as the note "Looked up on the web: …", a new streaming row takes the
/// claim, the UI hears `Done` for the note and `Started` for the new row, and the follow-up
/// turn starts on a thread of its own: closed, `follow_up`, its message carrying the
/// `WEB QUESTION` and `WEB ANSWER` blocks. Otherwise the row ends as the note with the reason
/// and nothing starts. Lock order `Db`, then the chat runs' own; no lock is held across the
/// run or an emit. The working line says "Looking it up on the web" until the follow-up's
/// own line ("Mohawer is replying") is taken, before this one goes.
fn look_up(app: &tauri::AppHandle, t: &TurnSpec, question: &str, busy: crate::busy::BusyGuard) {
    let runs = app.state::<ChatRuns>();
    emit(app, ChatEvent::Status { chat_id: t.chat_id, message_id: t.reply_id, text: WEB_STATUS.into() });
    let got = web_run(app, t, question, &runs);
    let answer = match lookup_answer(runs.peek(t.chat_id), got) {
        Ok(a) => a,
        Err(why) => {
            let ended = runs.end(t.chat_id);
            return end_lookup(app, t, &failed_note(question, &why), ended);
        }
    };
    let name = {
        let db = app.state::<Db>();
        let conn = lock(&db.0);
        chat_store::get_chat(&conn, t.chat_id).ok().and_then(|c| busy_name(&c))
    };
    let reply_busy = crate::busy(app, crate::busy::BusyKind::Chat, name.as_deref());
    let handed = {
        let db = app.state::<Db>();
        let conn = lock(&db.0);
        hand_over(&conn, &runs, t, question)
    };
    let sent = match handed {
        Ok(sent) => sent,
        Err(ended) => return end_lookup(app, t, &failed_note(question, why_ended(ended)), ended),
    };
    emit(app, ChatEvent::Done { chat_id: t.chat_id, message: sent.user.clone() });
    emit(app, ChatEvent::Started { chat_id: t.chat_id, sent: sent.clone() });
    drop(busy);
    let follow = TurnSpec {
        chat_id: t.chat_id,
        user_id: sent.user.id,
        reply_id: sent.reply.id,
        engine: t.engine.clone(),
        text: chat_prompt::follow_up_message(question, &answer),
        outside: false,
        idea: None,
        writes_brief: false,
        follow_up: true,
        lookup: None,
        end: t.end.clone(),
    };
    start(app, follow, reply_busy);
}

/// Under `Db` (`conn`): a new streaming row for the follow-up takes the claim from the
/// lookup's row ([`ChatRuns::pass_on`]); the lookup's row then ends as the note. `Err`: a Stop
/// or a quit came first (or a store failed), the claim is gone and the new row deleted.
fn hand_over(conn: &rusqlite::Connection, runs: &ChatRuns, t: &TurnSpec, question: &str) -> Result<ChatSent, Ended> {
    let Ok(reply) = chat_store::add_message(conn, t.chat_id, "mohawer", "", &t.engine, "streaming", now_secs()) else {
        runs.end(t.chat_id);
        return Err(Ended::Normal);
    };
    if let Err(ended) = runs.pass_on(t.chat_id, t.reply_id, reply.id) {
        let _ = chat_store::delete_message(conn, reply.id);
        return Err(ended);
    }
    let noted = chat_store::note_in_place(conn, t.reply_id, &looked_up_note(question))
        .and_then(|note| chat_store::get_chat(conn, t.chat_id).map(|chat| ChatSent { chat, user: note, reply: reply.clone() }));
    noted.map_err(|_| {
        runs.end(t.chat_id);
        let _ = chat_store::delete_message(conn, reply.id);
        Ended::Normal
    })
}

/// A lookup that starts no follow-up: its row ends as Mezkaa's note `text` (or is built
/// unstored when the row is gone) and the UI hears `Done`. The turn is already ended.
fn end_lookup(app: &tauri::AppHandle, t: &TurnSpec, text: &str, ended: Ended) {
    let stored = {
        let db = app.state::<Db>();
        let conn = lock(&db.0);
        chat_store::note_in_place(&conn, t.reply_id, text)
    };
    let message = stored.unwrap_or_else(|_| Message {
        role: chat_store::ROLE_NOTE.into(),
        engine: String::new(),
        ..unstored(t.chat_id, t.reply_id, "", text, "complete", None, Vec::new())
    });
    then_tell(|ev| emit(app, ev), &t.end, ended)(ChatEvent::Done { chat_id: t.chat_id, message });
}

// ---- the commands' work ----

/// `chat_send`: stores the user's message and a streaming reply, claims the
/// chat, and starts the turn.
pub fn send(app: &tauri::AppHandle, chat_id: i64, text: &str) -> Result<ChatSent, String> {
    send_from(app, chat_id, text, Origin::App)
}

/// [`send`] for a turn from `origin`. For `Origin::Outside`, `Started` is
/// emitted once the two rows are stored and the chat is claimed, before the
/// turn's thread starts, and the hook is told the turn's end exactly once. A
/// refusal (`Err`: empty, too long, `BUSY`, …) starts no turn and drops the
/// hook untold.
///
/// A keyword (`idea::keyword`) is read here, after the busy check and before
/// anything is stored, whatever the origin ([`keyword_action`]). A note
/// answers it with no turn: the user's row and the note are stored, the note
/// is the returned reply, and an outside caller's hook hears it as the
/// reply. `$project-start` starts the idea session after the claim, then the
/// turn; `$project-end` in an active session stores the user's row and hands
/// over to [`idea_end_requested`].
pub fn send_from(app: &tauri::AppHandle, chat_id: i64, text: &str, origin: Origin) -> Result<ChatSent, String> {
    // While an update installs no turn starts, from the app or the phone (`update_gate`).
    crate::update_gate::refuse()?;
    let (outside, hook) = match origin {
        Origin::App => (false, None),
        Origin::Outside(h) => (true, Some(h)),
    };
    let text = check_text(text)?;
    let (engine, project) = mohawer_for(app, chat_id)?;
    let busy_guard = crate::busy(app, crate::busy::BusyKind::Chat, project.as_deref());
    let (then, dropped) = {
        let db = app.state::<Db>();
        let conn = lock(&db.0);
        let runs = app.state::<ChatRuns>();
        if runs.is_running(chat_id) {
            return Err(BUSY.into());
        }
        let action = match idea::keyword(&text) {
            Some(kw) => {
                let chat = chat_store::get_chat(&conn, chat_id)?;
                let mode = chat_store::idea_mode(&conn, chat_id)?;
                Some(keyword_action(outside, chat.group_id.map(|_| chat.group_name.as_str()), mode, kw))
            }
            None => None,
        };
        let now = now_secs();
        let user = chat_store::add_message(&conn, chat_id, "user", &text, "", "complete", now)?;
        let is_keyword = action.is_some();
        let then = match action {
            Some(KeywordAction::Note(line)) => SendThen::Note(note_reply(&conn, user, &line, now)?),
            Some(KeywordAction::EndRequested) => SendThen::End(user.id),
            Some(KeywordAction::StartIdea) => {
                let sent = claim_reply(&conn, &runs, user, &engine, now)?;
                // `keyword_action` starts only without an active session, so
                // this never resets one.
                match chat_store::idea_start(&conn, chat_id, now) {
                    Ok(session) => SendThen::Turn(sent, Some(session), None),
                    Err(e) => {
                        runs.end(chat_id);
                        let _ = chat_store::delete_message(&conn, sent.reply.id);
                        let _ = chat_store::delete_message(&conn, sent.user.id);
                        return Err(e);
                    }
                }
            }
            Some(KeywordAction::Pause) => {
                // Spec §15.2: at once, no gate; the stops stay, a held brief goes.
                if let Err(e) = chat_store::idea_pause(&conn, chat_id, now) {
                    let _ = chat_store::delete_message(&conn, user.id);
                    return Err(e);
                }
                // The pause is stored: a failed read only skips the UI's event.
                let session = chat_store::idea_get(&conn, chat_id).ok().flatten();
                let user_id = user.id;
                match note_reply(&conn, user, idea::IDEA_PAUSED, now) {
                    Ok(sent) => SendThen::Paused(sent, session),
                    Err(e) => {
                        // Undone as the other arms do: idea mode on again, no keyword row left.
                        let _ = chat_store::idea_resume(&conn, chat_id);
                        let _ = chat_store::delete_message(&conn, user_id);
                        return Err(e);
                    }
                }
            }
            Some(KeywordAction::ResumeIdea) => {
                // Resumed before the reply row is stored, so that row is not
                // marked as said while paused; `keyword_action` resumes only a
                // paused session, never `idea_start`'s fresh one.
                let session = match chat_store::idea_resume(&conn, chat_id) {
                    Ok(session) => session,
                    Err(e) => {
                        let _ = chat_store::delete_message(&conn, user.id);
                        return Err(e);
                    }
                };
                match claim_reply(&conn, &runs, user, &engine, now) {
                    Ok(sent) => SendThen::Turn(sent, Some(session), Some(IdeaExtra::Resumed)),
                    Err(e) => {
                        // Nothing was sent: the session stays paused as it was.
                        let _ = chat_store::idea_pause(&conn, chat_id, now);
                        return Err(e);
                    }
                }
            }
            None => SendThen::Turn(claim_reply(&conn, &runs, user, &engine, now)?, None, None),
        };
        // Spec §7.2: anything new said in an active session (from the phone
        // too) discards a held brief, once the send went through; a keyword,
        // the next `$project-end` above all, says nothing new.
        let dropped = if is_keyword {
            None
        } else {
            chat_store::idea_get(&conn, chat_id)
                .ok()
                .flatten()
                .filter(|s| s.active() && s.brief.is_some())
                .filter(|_| chat_store::idea_drop_brief(&conn, chat_id).is_ok())
        };
        (then, dropped)
    };
    // The UI's card, if open, has no brief behind it any more.
    if let Some(session) = dropped {
        emit_idea(app, &session);
    }
    match then {
        SendThen::Note(sent) => {
            announce_note(outside, &sent, |ev| emit(app, ev), &EndOnce::new(hook));
            Ok(sent)
        }
        SendThen::End(user_id) => {
            // `idea_end_requested` takes its own entry for what it starts.
            drop(busy_guard);
            idea_end_requested(app, chat_id, user_id)
        }
        SendThen::Paused(sent, session) => {
            // The note first, then the UI hides the track (the session is not active).
            announce_note(outside, &sent, |ev| emit(app, ev), &EndOnce::new(hook));
            if let Some(session) = session {
                emit_idea(app, &session);
            }
            Ok(sent)
        }
        SendThen::Turn(sent, started, idea) => {
            if let Some(session) = started {
                emit_idea(app, &session);
            }
            let end = Arc::new(EndOnce::new(hook));
            let spec = TurnSpec { chat_id, user_id: sent.user.id, reply_id: sent.reply.id, engine, text, outside, idea, writes_brief: false, follow_up: false, lookup: None, end };
            announce_then_start(outside, &sent, |ev| emit(app, ev), || start(app, spec, busy_guard));
            Ok(sent)
        }
    }
}

/// What a send does once its rows are stored (`Db` released).
enum SendThen {
    /// Answered by a note; no turn.
    Note(ChatSent),
    /// `$project-end` in an active session: the user's row.
    End(i64),
    /// `$project-pause` done: the note, and the paused session for the UI.
    Paused(ChatSent, Option<chat_store::IdeaSession>),
    /// A turn, claimed; with the idea session it started or resumed, if any,
    /// and the idea turn's extra.
    Turn(ChatSent, Option<chat_store::IdeaSession>, Option<IdeaExtra>),
}

/// The streaming reply to the stored `user` and the chat's claim. When the
/// claim is refused both rows are deleted, so a refused send stores nothing.
fn claim_reply(conn: &rusqlite::Connection, runs: &ChatRuns, user: Message, engine: &str, now: i64) -> Result<ChatSent, String> {
    let chat_id = user.chat_id;
    let reply = chat_store::add_message(conn, chat_id, "mohawer", "", engine, "streaming", now)?;
    let claimed = chat_store::get_chat(conn, chat_id).and_then(|chat| runs.begin(chat_id, reply.id).map(|()| chat));
    match claimed {
        Ok(chat) => Ok(ChatSent { chat, user, reply }),
        Err(e) => {
            let _ = chat_store::delete_message(conn, reply.id);
            let _ = chat_store::delete_message(conn, user.id);
            Err(e)
        }
    }
}

/// Mezkaa's note `line` as the reply to the stored `user`; the chat as it is
/// after the user's row (its title may have changed).
fn note_reply(conn: &rusqlite::Connection, user: Message, line: &str, now: i64) -> Result<ChatSent, String> {
    let reply = chat_store::add_note(conn, user.chat_id, line, now)?;
    let chat = chat_store::get_chat(conn, user.chat_id)?;
    Ok(ChatSent { chat, user, reply })
}

/// `$project-end` in a chat whose idea session is active, in the app; the
/// user's row `user_id` is stored ([`end_decision`] decides). A failure
/// before anything is claimed or answered deletes the user's row and returns
/// the error, as a refused claim does (ledger m14): no keyword row is left
/// unanswered.
pub fn idea_end_requested(app: &tauri::AppHandle, chat_id: i64, user_id: i64) -> Result<ChatSent, String> {
    let (engine, project) = match mohawer_for(app, chat_id) {
        Ok(found) => found,
        Err(e) => return Err(unsend(app, user_id, e)),
    };
    let busy_guard = crate::busy(app, crate::busy::BusyKind::Chat, project.as_deref());
    let (sent, then) = {
        let db = app.state::<Db>();
        let conn = lock(&db.0);
        let runs = app.state::<ChatRuns>();
        // `Db` was let go after the user's row was stored: a turn claimed
        // since refuses this send as a claim would, storing nothing.
        if runs.is_running(chat_id) {
            let _ = chat_store::delete_message(&conn, user_id);
            return Err(BUSY.into());
        }
        match end_decision(&conn, &runs, chat_id, user_id, &engine) {
            Ok(decided) => decided,
            Err(e) => {
                let _ = chat_store::delete_message(&conn, user_id);
                return Err(e);
            }
        }
    };
    let (open, writes_brief) = match then {
        EndThen::Note => {
            announce_note(false, &sent, |ev| emit(app, ev), &EndOnce::new(None));
            return Ok(sent);
        }
        EndThen::Card(session, card) => {
            announce_note(false, &sent, |ev| emit(app, ev), &EndOnce::new(None));
            let _ = app.emit(IDEA_EVENT, card_event(&session, card, test_folder(app)));
            return Ok(sent);
        }
        EndThen::Refuse(open) => (Some(open), false),
        EndThen::Write => (None, true),
    };
    let end = Arc::new(EndOnce::new(None));
    let (user_id, reply_id, text) = (sent.user.id, sent.reply.id, sent.user.text.clone());
    let idea = open.map(IdeaExtra::EndRefused);
    let spec = TurnSpec { chat_id, user_id, reply_id, engine, text, outside: false, idea, writes_brief, follow_up: false, lookup: None, end };
    start(app, spec, busy_guard);
    Ok(sent)
}

/// What a `$project-end` does, decided under `Db`.
enum EndThen {
    /// Answered by a note; nothing runs.
    Note,
    /// Answered by the note, and the held brief's card shown again.
    Card(chat_store::IdeaSession, SaveCardView),
    /// A stop is open: an idea turn names these, claimed.
    Refuse(Vec<&'static str>),
    /// The writing run, claimed.
    Write,
}

/// The end gate on the session as stored now (`conn` held): no active session
/// any more → `IDEA_NOT_STARTED` (ledger m11); a stop open → the refusal; a
/// held brief with nothing said since its `$project-end` → the card again
/// (the hold moves to this row, so a third `$project-end` finds it too); a
/// conversation over the cap (`idea_brief::too_long`) → `BRIEF_TOO_LONG`, before any run; else the
/// writing run. A stale held brief is dropped.
fn end_decision(conn: &rusqlite::Connection, runs: &ChatRuns, chat_id: i64, user_id: i64, engine: &str) -> Result<(ChatSent, EndThen), String> {
    let user = chat_store::get_message(conn, user_id)?;
    let now = now_secs();
    let Some(session) = chat_store::idea_get(conn, chat_id)?.filter(|s| s.active()) else {
        return Ok((note_reply(conn, user, idea::IDEA_NOT_STARTED, now)?, EndThen::Note));
    };
    if let Gate::AskOpen(open) = idea::gate(&session.state) {
        return Ok((claim_reply(conn, runs, user, engine, now)?, EndThen::Refuse(open)));
    }
    let msgs = chat_store::messages(conn, chat_id)?;
    if let Some(raw) = &session.brief {
        let last = idea_brief::last_user_before(&msgs, user_id);
        match idea_brief::held(raw) {
            Some(brief) if last.is_some_and(|l| idea_brief::card_again(session.brief_after, l)) => {
                chat_store::idea_hold_brief(conn, chat_id, raw, user_id)?;
                let card = idea_brief::card(&brief);
                return Ok((note_reply(conn, user, BRIEF_WRITTEN, now)?, EndThen::Card(session, card)));
            }
            _ => chat_store::idea_drop_brief(conn, chat_id)?,
        }
    }
    let earlier: Vec<Message> = msgs.into_iter().filter(|m| m.id < user_id).collect();
    if idea_brief::too_long(&session.state, &idea_brief::conversation(&earlier)) {
        return Ok((note_reply(conn, user, idea_brief::BRIEF_TOO_LONG, now)?, EndThen::Note));
    }
    Ok((claim_reply(conn, runs, user, engine, now)?, EndThen::Write))
}

/// Deletes the user's row `user_id` (taking `Db`) and hands back `e`.
fn unsend(app: &tauri::AppHandle, user_id: i64, e: String) -> String {
    let db = app.state::<Db>();
    let conn = lock(&db.0);
    let _ = chat_store::delete_message(&conn, user_id);
    e
}

/// A send's last step, with the rows stored and the chat claimed: an outside
/// turn's `Started` (an app turn has none), then the turn's thread.
fn announce_then_start(outside: bool, sent: &ChatSent, emit: impl FnOnce(ChatEvent), start: impl FnOnce()) {
    if outside {
        emit(ChatEvent::Started { chat_id: sent.chat.id, sent: sent.clone() });
    }
    start();
}

/// `chat_retry`: answers the last user message again, in place of Mohawer's
/// failed reply. A note is never Mohawer's reply, so a chat whose last row is
/// a note has nothing to retry. A failed reply to `$project-end` is retried as
/// the same refusal or as the writing run ([`retry_idea`]).
pub fn retry(app: &tauri::AppHandle, chat_id: i64) -> Result<ChatSent, String> {
    let (engine, project) = mohawer_for(app, chat_id)?;
    let busy_guard = crate::busy(app, crate::busy::BusyKind::Chat, project.as_deref());
    let (sent, idea) = {
        let db = app.state::<Db>();
        let conn = lock(&db.0);
        let runs = app.state::<ChatRuns>();
        // A running turn's reply is the last row and still `streaming`, so it
        // reads as nothing to retry.
        let msgs = chat_store::messages(&conn, chat_id)?;
        let (user, last) = match msgs.as_slice() {
            [.., user, last] if last.role == "mohawer" && last.state == "failed" && user.role == "user" => {
                (user.clone(), last.clone())
            }
            _ => return Err(NOTHING_TO_RETRY.into()),
        };
        let chat = chat_store::get_chat(&conn, chat_id)?;
        let session = chat_store::idea_get(&conn, chat_id)?.filter(|s| s.active());
        let idea = retry_idea(&user.text, session.as_ref().map(|s| &s.state), user.idea_off);
        chat_store::delete_message(&conn, last.id)?;
        let reply = chat_store::add_message(&conn, chat_id, "mohawer", "", &engine, "streaming", now_secs())?;
        if let Err(e) = runs.begin(chat_id, reply.id) {
            let _ = chat_store::delete_message(&conn, reply.id);
            return Err(e);
        }
        (ChatSent { chat, user, reply }, idea)
    };
    let text = sent.user.text.clone();
    let end = Arc::new(EndOnce::new(None));
    let extra = match &idea {
        RetryAs::Idea(extra) => Some(extra.clone()),
        RetryAs::Plain | RetryAs::Brief => None,
    };
    start(app, TurnSpec { chat_id, user_id: sent.user.id, reply_id: sent.reply.id, engine, text, outside: false, idea: extra, writes_brief: idea == RetryAs::Brief, follow_up: false, lookup: None, end }, busy_guard);
    Ok(sent)
}

/// `chat_web_lookup`: the user tapped "Look it up" on the web lookup card at `index` of
/// message `message_id`. Under `Db`: the chat must not be answering, the card must still
/// run ([`accept_lookup`]); it is marked used and stored first, then a streaming row claims
/// the chat. The lookup's thread ([`look_up`]) runs the research and the follow-up. Returns
/// the card's message as stored now (`user`) and the streaming row (`reply`). A refusal
/// changes nothing.
pub fn web_lookup(app: &tauri::AppHandle, message_id: i64, index: usize) -> Result<ChatSent, String> {
    let chat_id = {
        let db = app.state::<Db>();
        let conn = lock(&db.0);
        chat_store::get_message(&conn, message_id)?.chat_id
    };
    let (engine, project) = mohawer_for(app, chat_id)?;
    let busy_guard = crate::busy(app, crate::busy::BusyKind::WebLookup, project.as_deref());
    let (sent, question) = {
        let db = app.state::<Db>();
        let conn = lock(&db.0);
        let runs = app.state::<ChatRuns>();
        if runs.is_running(chat_id) {
            return Err(BUSY.into());
        }
        let msg = chat_store::get_message(&conn, message_id)?;
        let mut actions = msg.actions.clone();
        let question = accept_lookup(actions.get(index).ok_or_else(|| NOT_A_LOOKUP.to_string())?)?;
        mark_looked_up(&mut actions[index]);
        let user = chat_store::set_actions(&conn, message_id, &actions)?;
        let claimed = chat_store::add_message(&conn, chat_id, "mohawer", "", &engine, "streaming", now_secs()).and_then(|reply| {
            let chat = chat_store::get_chat(&conn, chat_id).and_then(|chat| runs.begin(chat_id, reply.id).map(|()| chat));
            match chat {
                Ok(chat) => Ok((chat, reply)),
                Err(e) => {
                    let _ = chat_store::delete_message(&conn, reply.id);
                    Err(e)
                }
            }
        });
        match claimed {
            Ok((chat, reply)) => (ChatSent { chat, user, reply }, question),
            Err(e) => {
                // Nothing runs: the card can be tapped again.
                let _ = chat_store::set_actions(&conn, message_id, &msg.actions);
                return Err(e);
            }
        }
    };
    let spec = TurnSpec {
        chat_id,
        user_id: message_id,
        reply_id: sent.reply.id,
        engine,
        text: question.clone(),
        outside: false,
        idea: None,
        writes_brief: false,
        follow_up: false,
        lookup: Some(question),
        end: Arc::new(EndOnce::new(None)),
    };
    start(app, spec, busy_guard);
    Ok(sent)
}

/// `chat_delete`: stops a running turn, then deletes the chat.
pub fn delete(app: &tauri::AppHandle, chat_id: i64) -> Result<(), String> {
    app.state::<ChatRuns>().stop(chat_id);
    let db = app.state::<Db>();
    let conn = lock(&db.0);
    chat_store::delete_chat(&conn, chat_id)
}

/// Serialises [`undo`]: held across its read, the undo and the write back,
/// so a second press (a double click) reads the first one's result. Taken
/// before `OrchState` and `Db`.
static UNDO_LOCK: Mutex<()> = Mutex::new(());

/// One Undo's effect on a message's actions: `run` undoes the action at
/// `index`. An action already undone, or whose Undo a final refusal already
/// cleared, is left as it is (`Ok(false)`: nothing to store). On success it is marked undone (an older refusal's note goes);
/// on a refusal the reason becomes its note, and its Undo is cleared unless
/// only the Board's move rules refused it.
fn apply_undo(
    actions: &mut [ActionResult],
    index: usize,
    run: impl FnOnce(&ActionResult) -> Result<(), chat_actions::UndoRefusal>,
) -> Result<bool, String> {
    let Some(action) = actions.get_mut(index) else { return Err(NOTHING_TO_UNDO.into()) };
    if action.undone || action.undo.is_none() {
        return Ok(false);
    }
    match run(action) {
        Ok(()) => {
            action.undone = true;
            action.note = None;
        }
        Err(refusal) => {
            action.note = Some(refusal.reason);
            if !refusal.keep_undo {
                action.undo = None;
            }
        }
    }
    Ok(true)
}

/// `chat_undo`: undoes the message's action at `index` (see [`apply_undo`]),
/// one Undo at a time. Stored unless the action was already undone or had no
/// Undo left, when the stored message is returned as it is.
pub fn undo(app: &tauri::AppHandle, message_id: i64, index: usize) -> Result<Message, String> {
    let _one_at_a_time = lock(&UNDO_LOCK);
    let msg = {
        let db = app.state::<Db>();
        let conn = lock(&db.0);
        chat_store::get_message(&conn, message_id)?
    };
    let mut actions = msg.actions.clone();
    // A pending key rename refuses first (project keys spec §4.4); the Undo stays for later.
    if let Some(action) = actions.get(index).filter(|a| !a.component_path.is_empty()) {
        crate::keys_pending_for(app, &action.component_path)?;
    }
    if !apply_undo(&mut actions, index, |action| with_deps(app, None, |deps| chat_actions::undo(action, deps)))? {
        return Ok(msg);
    }
    let db = app.state::<Db>();
    let conn = lock(&db.0);
    chat_store::set_actions(&conn, message_id, &actions)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// While an update installs no chat turn starts, from the app or the phone:
    /// `send_from` refuses before it reads the chat or stores anything (ruling
    /// R2: a source test, since no test closes the app's gate).
    #[test]
    fn send_from_refuses_while_updating() {
        let src = include_str!("chat_turn.rs").split("\nmod tests").next().unwrap();
        let f = &src[src.find("pub fn send_from(").expect("send_from")..];
        let f = &f[..f.find("\n}\n").unwrap()];
        let refuse = f.find("crate::update_gate::refuse()?;").expect("send_from asks the update gate");
        assert!(refuse < f.find("mohawer_for(").unwrap(), "the gate comes before mohawer_for");
        assert!(refuse < f.find("add_message(").unwrap(), "the gate comes before anything is stored");
    }

    fn rm_root(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("mezkaa_chat_turn_rm_{tag}_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn rm_feature(id: &str) -> rf::Feature {
        use crate::roadmap::{Level, Size};
        rf::Feature {
            id: id.into(),
            title: format!("Feature {id}"),
            kind: rf::Kind::Feature,
            what: "what".into(),
            why: "why".into(),
            evidence: vec![rf::Evidence::User],
            builds_on: vec![],
            priority: rf::Priority::Must,
            size: Size::M,
            impact: Level::High,
            horizon: rf::Horizon::Now,
            components: vec![],
            depends_on: vec![],
            related_tickets: vec![],
            decision: rf::Decision::Undecided,
            yours: vec![],
            by_user: false,
            fresh: false,
            objections: vec![],
            exists_warning: false,
            tickets: vec![],
            tickets_left_out: vec![],
            tickets_note: String::new(),
            tickets_failed: String::new(),
            tickets_unchallenged: false,
            placed: vec![],
        }
    }

    #[test]
    fn roadmap_section_reads_the_project_folder() {
        let root = rm_root("reads");
        let dir = roadmap_store::project_dir(&root);
        let r = rf::Roadmap { features: vec![rm_feature("f-1"), rm_feature("f-2")], ..Default::default() };
        roadmap_store::save_roadmap(&dir, &r).unwrap();
        match roadmap_section(&root) {
            Some(RoadmapSection::Shown { file, features, .. }) => {
                assert!(file.ends_with(".mezkaa/roadmap/roadmap.json"), "{file}");
                assert_eq!(features.len(), 2);
            }
            _ => panic!("expected Shown"),
        }
        assert_eq!(features_to_decide(&root), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn roadmap_section_none_without_files() {
        let root = rm_root("none");
        assert!(roadmap_section(&root).is_none());
        assert_eq!(features_to_decide(&root), 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn roadmap_section_unreadable_file() {
        let root = rm_root("bad");
        let dir = roadmap_store::project_dir(&root);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("roadmap.json"), "{ not json").unwrap();
        match roadmap_section(&root) {
            Some(RoadmapSection::Unreadable(e)) => assert!(e.contains("roadmap.json"), "{e}"),
            _ => panic!("expected Unreadable"),
        }
        assert_eq!(features_to_decide(&root), 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn roadmap_section_while_moving() {
        let root = rm_root("moving");
        let dir = roadmap_store::project_dir(&root);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(roadmap_store::MOVING), "").unwrap();
        match roadmap_section(&root) {
            Some(RoadmapSection::Unreadable(e)) => assert!(e.contains("being moved"), "{e}"),
            _ => panic!("expected Unreadable"),
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn roadmap_section_while_moving_with_readable_file() {
        let root = rm_root("movingfile");
        let dir = roadmap_store::project_dir(&root);
        let r = rf::Roadmap { features: vec![rm_feature("f-1")], ..Default::default() };
        roadmap_store::save_roadmap(&dir, &r).unwrap();
        std::fs::write(dir.join(roadmap_store::MOVING), "").unwrap();
        assert!(matches!(roadmap_section(&root), Some(RoadmapSection::Unreadable(_))));
        assert_eq!(features_to_decide(&root), 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn roadmap_section_writes_nothing() {
        let root = rm_root("writes");
        let _ = roadmap_section(&root);
        let _ = features_to_decide(&root);
        assert!(!root.join(".mezkaa").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_codex_turn_is_guarded_before_it_runs() {
        let src = include_str!("chat_turn.rs").split("\nmod tests").next().unwrap();
        let f = &src[src.find("fn run_turn(").unwrap()..];
        let f = &f[..f.find("\n}\n").unwrap()];
        let p = |w: &str| f.find(w).unwrap_or_else(|| panic!("{w} in {f}"));
        assert!(p("chat_argv(") < p("codex_guarded("));
        assert!(f.contains("CodexGuard::ReadOnly"));
        assert!(p("codex_guarded(") < p("run_chat_engine("));
    }

    #[test]
    fn read_roots_has_components_app_data_and_source() {
        let comps = vec!["/p/a".to_string(), "/p/b".to_string(), "/p/c".to_string()];
        let r = read_roots(&comps, Path::new("/data/app"), Some(Path::new("/src/mezkaa")));
        for c in &comps {
            assert!(r.contains(c), "{c} in {r:?}");
        }
        assert!(r.contains(&"/data/app".to_string()));
        assert!(r.contains(&"/src/mezkaa".to_string()));
    }

    #[test]
    fn chat_paths_name_the_db_and_the_reach_per_engine() {
        use chat_prompt::{ChatPaths, ShellReach};
        let comps = vec!["/p/a".to_string(), "/p/b".to_string()];
        let want = |reach| ChatPaths {
            db: format!("/data/app/{}", db::DB_FILE),
            app_data: "/data/app".into(),
            components: comps.clone(),
            source: Some("/src/mezkaa".into()),
            reach,
        };
        let got = |engine, shell| chat_paths(engine, &comps, Path::new("/data/app"), Some(Path::new("/src/mezkaa")), shell);
        assert_eq!(got("claude", true), want(ShellReach::Full));
        assert_eq!(got("codex", true), want(ShellReach::Full));
        assert_eq!(got("agy", true), want(ShellReach::ComponentOnly));
        // A turn with no shell (agy whose chat gate did not pass) is told so.
        assert_eq!(got("agy", false), want(ShellReach::Closed));
        assert_eq!(got("claude", false), want(ShellReach::Closed));
        assert_eq!(chat_paths("claude", &[], Path::new("/data/app"), None, true).source, None);
    }

    #[test]
    fn the_turn_gives_its_prompt_the_paths() {
        let f = fn_text("run_turn");
        let p = |w: &str| f.find(w).unwrap_or_else(|| panic!("{w} in {f}"));
        assert!(f.contains("chat_paths(&t.engine, &inputs.components, &app_data, source.as_deref(), shell)"), "{f}");
        assert!(p("chat_paths(") < p("compose_for("), "{f}");
        // The shell is decided once, before the paths and the reach that both follow it.
        assert!(f.contains("let shell = turn_has_shell(&t.engine, t.follow_up, crate::agy_selftest::chat_shell_ok);"), "{f}");
        assert!(p("let shell = ") < p("chat_paths("), "{f}");
        assert!(f.contains("Some(&paths)"), "{f}");
    }

    #[test]
    fn read_roots_skips_a_missing_source() {
        let r = read_roots(&["/p/a".to_string()], Path::new("/data/app"), None);
        assert_eq!(r, vec!["/p/a".to_string(), "/data/app".to_string()]);
    }

    #[test]
    fn turn_cwd_is_scratch_on_claude_and_the_component_elsewhere() {
        let comps = vec!["/p/a".to_string(), "/p/b".to_string()];
        let (scratch, empty) = (Path::new("/t/s/7"), Path::new("/d/empty"));
        assert_eq!(turn_cwd("claude", &comps, scratch, empty, true), PathBuf::from("/t/s/7"));
        assert_eq!(turn_cwd("codex", &comps, scratch, empty, true), PathBuf::from("/p/a"));
        assert_eq!(turn_cwd("agy", &comps, scratch, empty, true), PathBuf::from("/p/a"));
    }

    #[test]
    fn all_chat_turn_cwd_is_scratch_on_claude_and_empty_elsewhere() {
        let (scratch, empty) = (Path::new("/t/s/7"), Path::new("/d/empty"));
        assert_eq!(turn_cwd("claude", &[], scratch, empty, true), PathBuf::from("/t/s/7"));
        assert_eq!(turn_cwd("codex", &[], scratch, empty, true), PathBuf::from("/d/empty"));
        assert_eq!(turn_cwd("agy", &[], scratch, empty, true), PathBuf::from("/d/empty"));
    }

    #[test]
    fn gather_passes_no_env() {
        assert!(!fn_text("gather").contains("component_env_pass"));
        let r = fn_text("run_turn");
        assert!(!r.contains("env_pass"), "{r}");
    }

    #[test]
    fn scratch_dir_is_under_the_temp_folder_by_app_and_reply_id() {
        // The app and its UI test copy share the temp folder and number replies apart: the app
        // identifier keeps their scratch folders apart.
        assert_eq!(scratch_dir(Path::new("/t"), "com.bugsquad.mezkaa", 7), PathBuf::from("/t/mezkaa-chat-scratch-com.bugsquad.mezkaa/7"));
        assert_eq!(
            scratch_dir(Path::new("/t"), "com.bugsquad.mezkaa.uitest", 7),
            PathBuf::from("/t/mezkaa-chat-scratch-com.bugsquad.mezkaa.uitest/7")
        );
        assert_ne!(scratch_dir(Path::new("/t"), "com.bugsquad.mezkaa", 7), scratch_dir(Path::new("/t"), "com.bugsquad.mezkaa.uitest", 7));
        // An identifier never makes a path part of its own: anything but letters, digits, `.`,
        // `-` and `_` becomes `_`, and an empty one is named.
        assert_eq!(scratch_dir(Path::new("/t"), "../x/y", 1), PathBuf::from("/t/mezkaa-chat-scratch-.._x_y/1"));
        assert_eq!(scratch_dir(Path::new("/t"), "", 1), PathBuf::from("/t/mezkaa-chat-scratch-app/1"));
        assert!(fn_text("run_turn").contains("scratch_dir(&std::env::temp_dir(), &app.config().identifier, t.reply_id)"));
    }

    #[test]
    fn an_agy_turn_says_it_checks_the_shell_before_the_gate() {
        let asked = std::cell::Cell::new(0);
        let would = |answer: bool| {
            let asked = &asked;
            move || {
                asked.set(asked.get() + 1);
                answer
            }
        };
        assert_eq!(gate_status("agy", false, would(true)), Some("Checking Antigravity's shell…"));
        assert_eq!(gate_status("agy", false, would(false)), None);
        assert_eq!(asked.get(), 2);
        // No gate: Claude, Codex and a follow-up never ask.
        assert_eq!(gate_status("claude", false, would(true)), None);
        assert_eq!(gate_status("codex", false, would(true)), None);
        assert_eq!(gate_status("agy", true, would(true)), None);
        assert_eq!(asked.get(), 2);
        // The status goes out before the gate, and "thinking" again after it.
        let f = fn_text("run_turn");
        let p = |w: &str| f.find(w).unwrap_or_else(|| panic!("{w} in {f}"));
        assert!(f.contains("gate_status(&t.engine, t.follow_up, crate::agy_selftest::chat_test_pending)"), "{f}");
        assert!(p("gate_status(") < p("let shell = turn_has_shell("), "{f}");
        let after = &f[p("let shell = turn_has_shell(")..];
        assert!(after.find("THINKING").is_some_and(|i| i < after.find("chat_paths(").unwrap()), "{f}");
    }

    #[test]
    fn scratch_is_removed_after_the_turn() {
        let temp = std::env::temp_dir().join(format!("mezkaa-scratch-test-{}", std::process::id()));
        let dir = scratch_dir(&temp, "com.bugsquad.mezkaa", 9);
        {
            let g = ScratchGuard::create(dir.clone()).unwrap();
            assert!(dir.is_dir());
            std::fs::write(dir.join("x"), "y").unwrap();
            assert_eq!(g.path(), dir.as_path());
        }
        assert!(!dir.exists());
        let _ = std::fs::remove_dir_all(&temp);
    }

    #[test]
    fn only_agy_asks_the_chat_gate_for_its_shell() {
        let asked = std::cell::Cell::new(0);
        let gate = |answer: bool| {
            let asked = &asked;
            move || {
                asked.set(asked.get() + 1);
                answer
            }
        };
        assert!(turn_has_shell("claude", false, gate(false)));
        assert!(turn_has_shell("codex", false, gate(false)));
        assert_eq!(asked.get(), 0, "Claude and Codex have their box, no gate");
        assert!(turn_has_shell("agy", false, gate(true)));
        assert!(!turn_has_shell("agy", false, gate(false)));
        assert_eq!(asked.get(), 2);
    }

    #[test]
    fn the_turn_builds_shell_reach_and_the_gate_uses_the_run_cwd() {
        let f = fn_text("run_turn");
        assert!(f.contains("ChatReach::Shell"), "{f}");
        // No shell: the closed reach (on agy, the reader).
        assert!(f.contains("if shell { engine::ChatReach::Shell { roots, scratch: scratch_path.clone() } } else { engine::ChatReach::Closed }"), "{f}");
        assert!(f.contains("&cwd, &[]"), "{f}");
        assert!(f.contains("run_chat_engine(&t.engine, &args, &cwd"), "{f}");
    }

    /// The text of `fn <name>(` in this file's code, up to the end of its body.
    fn fn_text(name: &str) -> &'static str {
        let src = include_str!("chat_turn.rs").split("\nmod tests").next().unwrap();
        let f = &src[src.find(&format!("fn {name}(")).unwrap_or_else(|| panic!("fn {name}"))..];
        &f[..f.find("\n}\n").unwrap()]
    }

    /// Spec §4.2 (roadmap tails): a chat reply (an app turn, a phone turn, a Retry) takes its
    /// busy guard at the top of `send_from` and `retry`, named by the chat's project, and hands
    /// it to `start`, whose thread holds it until the turn has ended.
    #[test]
    fn busy_guard_taken_in_send_from_and_retry() {
        // `send_from` also lets go of it before `$project-end` hands over to
        // `idea_end_requested`, which takes its own for what it starts.
        for (name, rows, starts, uses) in [
            ("send_from", "let (then, dropped) = {", "|| start(app, spec, busy_guard)", 3),
            ("retry", "let (sent, idea) = {", "start(app, TurnSpec {", 2),
            ("idea_end_requested", "let (sent, then) = {", "start(app, spec, busy_guard);", 2),
        ] {
            let f = fn_text(name);
            let p = |w: &str| f.find(w).unwrap_or_else(|| panic!("{w} in {name}: {f}"));
            assert!(p("let (engine, project) = ") < p("let busy_guard = crate::busy(app, crate::busy::BusyKind::Chat, project.as_deref());"), "{name}");
            assert!(p("let busy_guard = ") < p(rows), "{name}: before the rows and the claim");
            assert!(p(rows) < p(starts), "{name}");
            assert_eq!(f.matches("busy_guard").count(), uses, "{name}: taken once, handed to start");
        }
        let f = fn_text("send_from");
        assert!(f.find("drop(busy_guard);").unwrap() < f.find("idea_end_requested(app, chat_id, user_id)").unwrap());
        assert!(fn_text("retry").contains("}, busy_guard);"));
        // The thread holds it, declared before the turn's own guard so it drops after it: the
        // reply's end is stored and told before the entry goes.
        let s = fn_text("start");
        let p = |w: &str| s.find(w).unwrap_or_else(|| panic!("{w} in {s}"));
        assert!(s.contains("busy_guard: crate::busy::BusyGuard"));
        assert!(p(".spawn(move || {") < p("let mut busy = busy_guard;"));
        assert!(p("let mut busy = busy_guard;") < p("let guard = guard;"));
    }

    /// The chat's project name for the line: none for an app-wide chat.
    #[test]
    fn a_chats_busy_name_is_its_project() {
        let chat = |group_id, group_name: &str| Chat { id: 1, group_id, group_name: group_name.into(), title: "t".into(), archived: false, created_at: 1, updated_at: 1 };
        assert_eq!(busy_name(&chat(Some(2), "Tidepool")).as_deref(), Some("Tidepool"));
        assert_eq!(busy_name(&chat(None, "")), None);
        assert_eq!(busy_name(&chat(Some(2), "")), None, "no name, no name part");
    }

    use crate::chat_store::Undo;
    use crate::outcome::RateLimitInfo;
    use crate::stories::Frontmatter;
    use rusqlite::Connection;
    use std::sync::Arc;

    // ---- ChatRuns ----

    #[test]
    fn begin_refuses_a_second_turn_on_the_same_chat() {
        let r = ChatRuns::default();
        r.begin(1, 10).unwrap();
        assert_eq!(r.begin(1, 11), Err("Mohawer is still answering in this chat.".to_string()));
        assert!(r.is_running(1));
    }

    #[test]
    fn begin_allows_another_chat() {
        let r = ChatRuns::default();
        r.begin(1, 10).unwrap();
        assert!(r.begin(2, 11).is_ok());
        assert!(r.is_running(1) && r.is_running(2));
    }

    #[test]
    fn end_reports_whether_it_was_stopped() {
        let r = ChatRuns::default();
        r.begin(1, 10).unwrap();
        assert_eq!(r.end(1), Ended::Normal);
        assert!(!r.is_running(1));
        r.begin(1, 11).unwrap();
        assert!(r.stop(1));
        assert_eq!(r.end(1), Ended::Stopped);
        assert!(!r.is_running(1));
    }

    #[test]
    fn stop_without_a_turn_is_false() {
        let r = ChatRuns::default();
        assert!(!r.stop(1));
        r.begin(1, 10).unwrap();
        r.end(1);
        // A Stop after the decision point finds no turn.
        assert!(!r.stop(1));
    }

    /// A long-running child in its own process group, as engine children are.
    fn sleeper() -> KillHandle {
        use std::os::unix::process::CommandExt;
        let child = std::process::Command::new("sleep").arg("30").process_group(0).spawn().unwrap();
        Arc::new(Mutex::new(Some(child)))
    }

    #[test]
    fn stop_kills_the_running_engine() {
        let r = ChatRuns::default();
        r.begin(1, 10).unwrap();
        let k = sleeper();
        r.set_kill(1, k.clone());
        assert!(k.lock().unwrap().is_some());
        assert!(r.stop(1));
        // The kill runs on a thread of its own (R16).
        let start = std::time::Instant::now();
        while k.lock().unwrap().is_some() {
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "the child was never killed");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// R16: the user's Stop returns at once, even for an `agy` turn that ignores the TERM; the
    /// turn still ends, after the grace.
    #[cfg(unix)]
    #[test]
    fn stop_returns_at_once_for_an_agy_turn_ignoring_term() {
        let r = ChatRuns::default();
        r.begin(1, 10).unwrap();
        let run = crate::engine::TermIgnoringAgy::start("94.83");
        r.set_kill(1, run.handle.clone());
        let start = std::time::Instant::now();
        assert!(r.stop(1));
        assert!(start.elapsed() < std::time::Duration::from_secs(1), "{:?}", start.elapsed());
        assert!(run.ended_within(crate::engine::AGY_TERM_GRACE + std::time::Duration::from_secs(3)));
    }

    #[test]
    fn set_kill_after_stop_kills_at_once() {
        let r = ChatRuns::default();
        r.begin(1, 10).unwrap();
        r.stop(1);
        let k = sleeper();
        r.set_kill(1, k.clone());
        assert!(k.lock().unwrap().is_none());
        assert_eq!(r.end(1), Ended::Stopped);
    }

    /// Quitting is not a user Stop: the turns it ends read as `Quit`.
    #[test]
    fn cancel_all_kills_every_turn_as_a_quit() {
        let r = ChatRuns::default();
        r.begin(1, 10).unwrap();
        r.begin(2, 20).unwrap();
        let k = sleeper();
        r.set_kill(1, k.clone());
        r.cancel_all();
        assert!(k.lock().unwrap().is_none());
        assert_eq!((r.end(1), r.end(2)), (Ended::Quit, Ended::Quit));
    }

    #[test]
    fn set_kill_after_cancel_all_kills_at_once() {
        let r = ChatRuns::default();
        r.begin(1, 10).unwrap();
        r.cancel_all();
        let k = sleeper();
        r.set_kill(1, k.clone());
        assert!(k.lock().unwrap().is_none());
        assert_eq!(r.end(1), Ended::Quit);
    }

    /// A Stop the user pressed before the app quit stays a Stop.
    #[test]
    fn a_stop_before_quitting_stays_a_stop() {
        let r = ChatRuns::default();
        r.begin(1, 10).unwrap();
        r.stop(1);
        r.cancel_all();
        assert_eq!(r.end(1), Ended::Stopped);
    }

    // ---- the abnormal-end guard ----

    fn mem() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        crate::db::migrate(&c).unwrap();
        c
    }

    #[test]
    fn guard_fails_the_turn_when_its_thread_panics() {
        let conn = Arc::new(Mutex::new(mem()));
        let (chat, reply) = {
            let c = conn.lock().unwrap();
            let chat = chat_store::create_chat(&c, None, 1).unwrap();
            let reply = chat_store::add_message(&c, chat.id, "mohawer", "", "claude", "streaming", 2).unwrap();
            (chat, reply)
        };
        let runs = Arc::new(ChatRuns::default());
        runs.begin(chat.id, reply.id).unwrap();
        let events: Arc<Mutex<Vec<ChatEvent>>> = Default::default();
        let (c2, r2, e2) = (conn.clone(), runs.clone(), events.clone());
        let joined = std::thread::spawn(move || {
            let _guard = crate::OnDrop(Some(move || {
                abort_turn(
                    &r2,
                    chat.id,
                    reply.id,
                    "claude",
                    |err| chat_store::finish_message(&lock(&c2), reply.id, "", "failed", Some(err), &[]),
                    |ev| lock(&e2).push(ev),
                );
            }));
            panic!("boom");
        })
        .join();
        assert!(joined.is_err());
        assert!(!runs.is_running(chat.id));
        let m = chat_store::get_message(&conn.lock().unwrap(), reply.id).unwrap();
        assert_eq!(m.state, "failed");
        let e = m.error.unwrap();
        assert_eq!((e.kind.as_str(), e.message.as_str()), ("engine", "Mezkaa hit an error answering this."));
        let ev = events.lock().unwrap();
        assert!(matches!(ev.as_slice(), [ChatEvent::Error { message, .. }] if message.id == reply.id && message.state == "failed"));
    }

    #[test]
    fn guard_never_ends_a_newer_turn() {
        let runs = ChatRuns::default();
        runs.begin(1, 10).unwrap();
        runs.end(1);
        runs.begin(1, 11).unwrap();
        let mut emitted = 0;
        abort_turn(&runs, 1, 10, "claude", |_| Err("gone".into()), |_| emitted += 1);
        assert!(runs.is_running(1), "turn 11 is not ended by turn 10's guard");
        assert_eq!(emitted, 1);
    }

    #[test]
    fn guard_emits_even_when_the_row_is_gone() {
        let runs = ChatRuns::default();
        runs.begin(1, 10).unwrap();
        let mut got = None;
        abort_turn(&runs, 1, 10, "codex", |_| Err("message 10 not found".into()), |ev| got = Some(ev));
        match got {
            Some(ChatEvent::Error { chat_id: 1, message }) => {
                assert_eq!((message.id, message.state.as_str(), message.engine.as_str()), (10, "failed", "codex"));
                assert_eq!(message.error.unwrap().kind, "engine");
            }
            other => panic!("{other:?}"),
        }
        assert!(!runs.is_running(1));
    }

    #[test]
    fn disarmed_guard_does_nothing() {
        let fired = std::cell::Cell::new(false);
        let g = crate::OnDrop(Some(|| fired.set(true)));
        g.disarm();
        assert!(!fired.get());
    }

    // ---- finish ----

    fn heard(ended_ok: bool) -> Heard<'static> {
        Heard { ended_ok, auth_failed: false, error_text: None }
    }

    fn by(stopped: bool) -> Ended {
        if stopped { Ended::Stopped } else { Ended::Normal }
    }

    fn fin(ended_ok: bool, stopped: bool, installed: bool, o: WorkerOutcome) -> Finish {
        finish(heard(ended_ok), by(stopped), installed, &o)
    }

    /// A signed-out claude's stream (measured: the `authentication_failed`
    /// assistant line, exit 1), which `classify` reads as Offline.
    fn signed_out() -> Heard<'static> {
        Heard { ended_ok: false, auth_failed: true, error_text: Some("Not logged in · Please run /login") }
    }

    const NOT_SIGNED_IN: &str = "Mohawer is not signed in. Open Settings → General → Engine sign-in.";

    fn err(kind: &str, message: &str, resets_at: Option<u64>) -> Finish {
        Finish::Failed(ChatError { kind: kind.into(), message: message.into(), resets_at })
    }

    #[test]
    fn finish_stopped_wins_over_everything() {
        assert_eq!(fin(false, true, false, WorkerOutcome::AuthFailure { detail: "x".into() }), Finish::Stopped);
        assert_eq!(fin(true, true, true, WorkerOutcome::Completed), Finish::Stopped);
        assert_eq!(fin(false, true, true, WorkerOutcome::Cancelled), Finish::Stopped);
    }

    #[test]
    fn finish_not_installed_comes_next() {
        assert_eq!(
            fin(true, false, false, WorkerOutcome::RateLimited { resets_at: Some(5) }),
            err(
                "not_installed",
                "Mohawer's engine is not installed. Pick another engine for Mohawer in Settings → General → Engine roles.",
                None
            )
        );
    }

    #[test]
    fn finish_usage_limit_carries_resets_at() {
        assert_eq!(
            finish(heard(false), Ended::Normal, true, &WorkerOutcome::RateLimited { resets_at: Some(1_800_000_000) }),
            err("usage_limit", "Mohawer has hit its usage limit.", Some(1_800_000_000))
        );
        assert_eq!(
            fin(true, false, true, WorkerOutcome::RateLimited { resets_at: None }),
            err("usage_limit", "Mohawer has hit its usage limit.", None)
        );
    }

    #[test]
    fn finish_auth_failure_is_not_signed_in() {
        assert_eq!(
            fin(true, false, true, WorkerOutcome::AuthFailure { detail: "401".into() }),
            err("not_signed_in", "Mohawer is not signed in. Open Settings → General → Engine sign-in.", None)
        );
    }

    #[test]
    fn finish_timeout_and_stall_are_timeout() {
        let want = err("timeout", "Mohawer did not answer in time.", None);
        assert_eq!(fin(false, false, true, WorkerOutcome::Timeout), want);
        assert_eq!(fin(false, false, true, WorkerOutcome::Stalled { silent_secs: 120 }), want);
    }

    #[test]
    fn finish_offline() {
        assert_eq!(
            fin(true, false, true, WorkerOutcome::Offline { detail: "dns".into() }),
            err("offline", "Mohawer could not be reached. Check the connection.", None)
        );
    }

    #[test]
    fn finish_completed_with_normal_end_is_complete() {
        assert_eq!(fin(true, false, true, WorkerOutcome::Completed), Finish::Complete);
    }

    /// `classify` gives PermissionDenied only for a non-zero exit, and
    /// complete means a normal end and exit 0 (spec §8.2): no actions run.
    #[test]
    fn finish_permission_denied_is_a_failure_even_with_a_normal_end() {
        let o = WorkerOutcome::PermissionDenied { detail: "Write".into() };
        let want = err("engine", &format!("Mohawer stopped before finishing: {}", o.label()), None);
        assert_eq!(fin(true, false, true, o.clone()), want);
        assert_eq!(fin(false, false, true, o), want);
    }

    #[test]
    fn finish_auth_flag_is_not_signed_in_whatever_classify_says() {
        let offline = WorkerOutcome::Offline { detail: "API unreachable".into() };
        assert_eq!(finish(signed_out(), Ended::Normal, true, &offline), err("not_signed_in", NOT_SIGNED_IN, None));
        assert_eq!(finish(signed_out(), Ended::Normal, true, &WorkerOutcome::Completed), err("not_signed_in", NOT_SIGNED_IN, None));
        // The same message as the AuthFailure arm.
        assert_eq!(
            fin(false, false, true, WorkerOutcome::AuthFailure { detail: "401".into() }),
            err("not_signed_in", NOT_SIGNED_IN, None)
        );
    }

    #[test]
    fn finish_stopped_and_not_installed_win_over_the_auth_flag() {
        let offline = WorkerOutcome::Offline { detail: "API unreachable".into() };
        assert_eq!(finish(signed_out(), Ended::Stopped, true, &offline), Finish::Stopped);
        assert!(matches!(
            finish(signed_out(), Ended::Normal, false, &offline),
            Finish::Failed(ChatError { ref kind, .. }) if kind == "not_installed"
        ));
    }

    /// A turn the app's quit ended is failed as interrupted (Retry offered),
    /// never `stopped`, and wins over what the killed run looked like.
    #[test]
    fn finish_a_quit_turn_is_interrupted() {
        let want = Finish::Failed(chat_store::interrupted_error());
        assert_eq!(finish(heard(false), Ended::Quit, true, &WorkerOutcome::Cancelled), want);
        assert_eq!(finish(heard(true), Ended::Quit, true, &WorkerOutcome::Completed), want);
        assert_eq!(finish(signed_out(), Ended::Quit, false, &WorkerOutcome::Cancelled), want);
        let ChatError { kind, message, .. } = chat_store::interrupted_error();
        assert_eq!((kind.as_str(), message.as_str()), ("interrupted", "Mezkaa was closed before the reply finished."));
    }

    #[test]
    fn finish_unran_follows_how_the_turn_ended() {
        assert_eq!(finish_unran(Ended::Stopped, "spawn failed"), Finish::Stopped);
        assert_eq!(finish_unran(Ended::Quit, "spawn failed"), Finish::Failed(chat_store::interrupted_error()));
        assert_eq!(finish_unran(Ended::Normal, "spawn failed"), err("engine", "spawn failed", None));
    }

    #[test]
    fn finish_failure_carries_the_failed_result_text() {
        let o = WorkerOutcome::Crashed { detail: "exit 1".into() };
        let h = Heard { ended_ok: false, auth_failed: false, error_text: Some("API Error: 529 Overloaded") };
        assert_eq!(
            finish(h, Ended::Normal, true, &o),
            err("engine", "Mohawer stopped before finishing: crashed: exit 1 (API Error: 529 Overloaded)", None)
        );
        // Text the label already holds is not repeated.
        let o = WorkerOutcome::Crashed { detail: "API Error: 529 Overloaded".into() };
        assert_eq!(
            finish(h, Ended::Normal, true, &o),
            err("engine", "Mohawer stopped before finishing: crashed: API Error: 529 Overloaded", None)
        );
    }

    #[test]
    fn finish_completed_without_a_normal_end_is_engine_failure() {
        assert_eq!(
            fin(false, false, true, WorkerOutcome::Completed),
            err("engine", "Mohawer stopped before finishing: completed", None)
        );
    }

    #[test]
    fn finish_other_outcomes_are_engine_failures() {
        let o = WorkerOutcome::Crashed { detail: "exit 1".into() };
        let label = o.label();
        assert_eq!(
            finish(heard(true), Ended::Normal, true, &o),
            err("engine", &format!("Mohawer stopped before finishing: {label}"), None)
        );
    }

    // ---- undo ----

    fn undoable() -> ActionResult {
        act(true, "Moved STORY-1 \"A\" to Done", false)
    }

    #[test]
    fn apply_undo_marks_undone_and_clears_an_old_note() {
        let mut a = vec![ActionResult { note: Some("A run is active.".into()), ..undoable() }];
        assert_eq!(apply_undo(&mut a, 0, |_| Ok(())), Ok(true));
        assert!(a[0].undone);
        assert_eq!(a[0].note, None);
    }

    /// A second Undo (a double click) finds the action undone and leaves it as
    /// it is: no refusal is written over the first one's success.
    #[test]
    fn apply_undo_leaves_an_undone_action_alone() {
        let done = ActionResult { undone: true, ..undoable() };
        let mut a = vec![done.clone()];
        let mut ran = false;
        assert_eq!(
            apply_undo(&mut a, 0, |_| {
                ran = true;
                Err(chat_actions::UndoRefusal { reason: "changed".into(), keep_undo: false })
            }),
            Ok(false)
        );
        assert!(!ran, "the undo is not attempted again");
        assert_eq!(a, vec![done]);
    }

    /// An action whose Undo a final refusal already cleared keeps its stored
    /// reason: a later press does not write "There is nothing to undo." over it.
    #[test]
    fn apply_undo_leaves_a_cleared_undo_alone() {
        let cleared = ActionResult { undo: None, note: Some("This story has changed since.".into()), ..undoable() };
        let mut a = vec![cleared.clone()];
        let mut ran = false;
        assert_eq!(
            apply_undo(&mut a, 0, |_| {
                ran = true;
                Err(chat_actions::UndoRefusal { reason: "There is nothing to undo.".into(), keep_undo: false })
            }),
            Ok(false)
        );
        assert!(!ran, "the undo is not attempted");
        assert_eq!(a, vec![cleared]);
    }

    #[test]
    fn apply_undo_guard_refusal_keeps_the_undo() {
        let mut a = vec![undoable()];
        let refusal = chat_actions::UndoRefusal { reason: "A run is active.".into(), keep_undo: true };
        assert_eq!(apply_undo(&mut a, 0, |_| Err(refusal)), Ok(true));
        assert_eq!(a[0].note.as_deref(), Some("A run is active."));
        assert!(a[0].undo.is_some() && !a[0].undone);
    }

    #[test]
    fn apply_undo_other_refusal_clears_the_undo() {
        let mut a = vec![undoable()];
        let refusal = chat_actions::UndoRefusal { reason: "This story has changed since.".into(), keep_undo: false };
        assert_eq!(apply_undo(&mut a, 0, |_| Err(refusal)), Ok(true));
        assert_eq!(a[0].note.as_deref(), Some("This story has changed since."));
        assert!(a[0].undo.is_none() && !a[0].undone);
    }

    #[test]
    fn apply_undo_out_of_range_is_nothing_to_undo() {
        let mut a = vec![undoable()];
        assert_eq!(apply_undo(&mut a, 3, |_| Ok(())), Err("There is nothing to undo.".to_string()));
    }

    // ---- history ----

    fn msg(id: i64, role: &str, text: &str, state: &str, actions: Vec<ActionResult>) -> Message {
        Message {
            id,
            chat_id: 1,
            role: role.into(),
            text: text.into(),
            engine: "claude".into(),
            state: state.into(),
            error: None,
            actions,
            created_at: id,
            idea_off: false,
        }
    }

    fn act(ok: bool, line: &str, undone: bool) -> ActionResult {
        ActionResult {
            kind: "move".into(),
            ok,
            line: line.into(),
            undo: ok.then(|| Undo::Move { before: "a".into(), after: "b".into() }),
            undone,
            ..Default::default()
        }
    }

    #[test]
    fn notes_are_not_history() {
        let ms = vec![
            msg(1, "user", "hi", "complete", vec![]),
            msg(2, "mezkaa", "A note", "complete", vec![]),
            msg(3, "mohawer", "hello", "complete", vec![]),
        ];
        let h = history(&ms);
        assert_eq!(h.len(), 2);
        assert!(h[0].from_user && !h[1].from_user);
    }

    /// Spec §6.1: the keyword messages are not sent to Mohawer as
    /// conversation; Mohawer's replies to them are, and so is a user's
    /// message that only mentions a keyword.
    #[test]
    fn keywords_are_not_history() {
        let ms = vec![
            msg(1, "user", "an app for my photos", "complete", vec![]),
            msg(2, "user", " $Project-Start ", "complete", vec![]),
            msg(3, "mohawer", "Who is it for?", "complete", vec![]),
            msg(4, "user", "$project-end", "complete", vec![]),
            msg(5, "mohawer", "Storage is still open.", "complete", vec![]),
            msg(6, "user", "should I type $project-end now?", "complete", vec![]),
        ];
        let got: Vec<(bool, String)> = history(&ms).into_iter().map(|t| (t.from_user, t.text)).collect();
        assert_eq!(
            got,
            vec![
                (true, "an app for my photos".to_string()),
                (false, "Who is it for?".to_string()),
                (false, "Storage is still open.".to_string()),
                (true, "should I type $project-end now?".to_string()),
            ]
        );
    }

    #[test]
    fn history_skips_failed_and_marks_undone() {
        let msgs = vec![
            msg(1, "user", "status?", "complete", vec![]),
            msg(2, "mohawer", "half", "failed", vec![]),
            msg(3, "user", "move it", "complete", vec![]),
            msg(
                4,
                "mohawer",
                "Asked Mezkaa to move it.",
                "complete",
                vec![act(true, "Moved STORY-1 \"A\" to Done", false), act(true, "Moved STORY-2 \"B\" to Ready", true), act(false, "Could not move STORY-3: x", false)],
            ),
            msg(5, "mohawer", "cut", "stopped", vec![]),
            msg(6, "mohawer", "", "streaming", vec![]),
        ];
        let h = history(&msgs);
        let got: Vec<(bool, &str, Vec<String>)> = h.iter().map(|t| (t.from_user, t.text.as_str(), t.action_lines.clone())).collect();
        assert_eq!(
            got,
            vec![
                (true, "status?", vec![]),
                (true, "move it", vec![]),
                (
                    false,
                    "Asked Mezkaa to move it.",
                    vec!["Moved STORY-1 \"A\" to Done".to_string(), "Moved STORY-2 \"B\" to Ready (undone)".to_string()]
                ),
                (false, "cut", vec![]),
            ]
        );
    }

    #[test]
    fn history_shows_each_turn_with_its_date() {
        let mut a = msg(1, "user", "status?", "complete", vec![]);
        a.created_at = 1_795_294_440;
        let mut b = msg(2, "mohawer", "All quiet.", "complete", vec![]);
        b.created_at = 1_795_294_500;
        let h = history(&[a, b]);
        assert_eq!(h.iter().map(|t| t.at).collect::<Vec<_>>(), vec![1_795_294_440, 1_795_294_500]);
        assert_eq!(
            crate::chat_prompt::render_history(&h, crate::chat_prompt::HISTORY_BUDGET),
            "[2026-11-21 20:54] USER: status?\n[2026-11-21 20:55] MOHAWER: All quiet."
        );
    }

    // ---- usage_from ----

    fn signals(rl: Option<RateLimitInfo>) -> StreamSignals {
        let mut s = StreamSignals::default();
        s.rate_limit = rl;
        s
    }

    #[test]
    fn usage_from_reads_the_rate_limit_signal() {
        let info = RateLimitInfo {
            status: "allowed_warning".into(),
            resets_at: Some(500),
            window: Some("seven_day".into()),
            utilization: 0.9,
            usage_resets_at: Some(900),
        };
        assert_eq!(
            usage_from("claude", &signals(Some(info.clone())), 100),
            Some(EngineUsage { engine: "claude".into(), fraction: 0.9, until: 900, observed_at: 100 })
        );
        let top_only = RateLimitInfo { usage_resets_at: None, ..info };
        assert_eq!(usage_from("claude", &signals(Some(top_only)), 100).map(|u| u.until), Some(500));
    }

    #[test]
    fn usage_from_none_without_a_reset_time() {
        let info = RateLimitInfo { status: "allowed".into(), resets_at: None, window: None, utilization: 0.3, usage_resets_at: None };
        assert_eq!(usage_from("claude", &signals(Some(info)), 100), None);
        assert_eq!(usage_from("claude", &signals(None), 100), None);
    }

    // ---- the other pure parts ----

    #[test]
    fn check_text_trims_and_bounds() {
        assert_eq!(check_text("  hi \n"), Ok("hi".to_string()));
        assert_eq!(check_text(" \n "), Err("Write a message first.".to_string()));
        assert!(check_text(&"x".repeat(16_000)).is_ok());
        assert_eq!(
            check_text(&"é".repeat(16_001)),
            Err("That message is too long (16001 of 16000 characters).".to_string())
        );
    }

    #[test]
    fn run_line_names_this_project_or_another() {
        assert_eq!(run_line("stopped", None, 3, &[]), "No run is active.");
        assert_eq!(run_line("running", Some(4), 3, &[]), "A run is active on another project.");
        assert_eq!(
            run_line("running", Some(3), 3, &["STORY-1".into(), "STORY-4".into()]),
            "A run is active on this project: 2 running (STORY-1, STORY-4)."
        );
        assert_eq!(run_line("preparing", Some(3), 3, &[]), "A run is active on this project: 0 running.");
    }

    fn ev(kind: &str, reason: &str) -> TimelineEvent {
        TimelineEvent { ts_ms: 1, kind: kind.into(), story: None, engine: None, detail: serde_json::json!({ "reason": reason }) }
    }

    #[test]
    fn last_end_reads_the_session_end() {
        assert_eq!(last_end_line("s1", &[ev("judge", "")]), None);
        assert_eq!(
            last_end_line("20261119-153000", &[ev("judge", ""), ev("session_end", "drained")]).as_deref(),
            Some("session 20261119-153000 finished: nothing was left to run")
        );
        assert_eq!(last_end_line("s", &[ev("session_end", "wall_clock")]).as_deref(), Some("session s stopped: the time limit was reached"));
    }

    fn story(file: &str, id: &str, status: Option<&str>, column: Option<&str>, parked: Option<&str>) -> ParsedStory {
        ParsedStory {
            frontmatter: Frontmatter {
                id: id.into(),
                title: format!("T {id}"),
                status: status.map(str::to_string),
                column: column.map(str::to_string),
                parked_reason: parked.map(str::to_string),
                ..Default::default()
            },
            body: String::new(),
            file: file.into(),
            error: None,
        }
    }

    #[test]
    fn story_lines_use_the_board_placement() {
        let cols = vec![
            BoardColumn { id: "l1".into(), name: "Ideas".into(), state: "backlog".into() },
            BoardColumn { id: "l2".into(), name: "Doing".into(), state: "in_progress".into() },
        ];
        let s = vec![
            story("/c/a.md", "STORY-1", Some("in_progress"), Some("l2"), None),
            story("/c/b.md", "STORY-2", Some("needs_human"), None, Some("  build fails  ")),
            story("/c/c.md", "STORY-3", Some("done"), None, None),
        ];
        let lines = story_lines("app", &cols, &s);
        let got: Vec<(&str, &str, State, Option<&str>)> =
            lines.iter().map(|l| (l.id.as_str(), l.column.as_str(), l.state, l.parked.as_deref())).collect();
        assert_eq!(
            got,
            vec![
                ("STORY-1", "Doing", State::InProgress, None),
                ("STORY-2", "Needs you", State::Ready, Some("build fails")),
                ("STORY-3", "Done", State::Done, None),
            ]
        );
        assert_eq!(column_names(&cols), vec!["Ideas".to_string(), "Doing".to_string()]);
        assert_eq!(column_names(&[]).len(), 6);
        assert_eq!(folder_name("/Users/x/tidepool"), "tidepool");
    }

    #[test]
    fn project_line_counts_done_of_all() {
        let s = vec![
            story("/a", "S-1", Some("done"), None, None),
            story("/b", "S-2", Some("merged"), None, None),
            story("/c", "S-3", Some("needs_human"), None, None),
        ];
        let l = project_line("Tidepool", true, 1, &s);
        assert_eq!((l.name.as_str(), l.running, l.needs_you, l.done, l.total), ("Tidepool", true, 1, 2, 3));
    }

    #[test]
    fn all_chat_refuses_any_block_once() {
        assert!(refuse_all(&[]).is_empty());
        let r = refuse_all(&[Err("x".into()), Err("y".into())]);
        assert_eq!(r.len(), 1);
        assert_eq!(
            (r[0].kind.as_str(), r[0].ok, r[0].line.as_str()),
            ("refused", false, "Tickets can be moved, created or edited only from a project's chat.")
        );
    }

    // ---- a turn started outside the app ----

    const OUTSIDE_LINE: &str = "Tickets can be created, moved and edited from the app's chat.";

    fn paths() -> Vec<String> {
        vec!["/p/app".to_string()]
    }

    #[test]
    fn an_outside_reply_with_action_blocks_is_refused_once() {
        let edit = Action::Edit {
            story: "TIDE-1".into(),
            title: Some("New".into()),
            sections: vec![crate::ticket_sections::SectionEdit { name: "Goal".into(), text: "x".into() }],
            component: None,
        };
        let blocks: Vec<Result<Action, String>> = vec![Err("x".into()), Err("y".into()), Ok(edit)];
        let p = paths();
        // Whatever its chat: a project chat's actions are not carried out either.
        for project in [Some(p.as_slice()), None] {
            let r = reply_actions(true, project, &blocks, |_| panic!("an outside turn never runs the actions"));
            assert_eq!(r.len(), 1);
            assert_eq!((r[0].kind.as_str(), r[0].ok, r[0].line.as_str()), ("refused", false, OUTSIDE_LINE));
        }
        assert_eq!(refuse_outside(&blocks), reply_actions(true, None, &blocks, |_| Vec::new()));
        // A turn started in the app is as before: a project chat runs them, an All chat refuses.
        let mut ran = false;
        reply_actions(false, Some(p.as_slice()), &blocks, |got| {
            assert_eq!(got, p.as_slice());
            ran = true;
            Vec::new()
        });
        assert!(ran);
        assert_eq!(reply_actions(false, None, &blocks, |_| panic!("no project")), refuse_all(&blocks));
    }

    #[test]
    fn an_outside_reply_with_no_action_block_gives_no_card() {
        let p = paths();
        assert!(reply_actions(true, Some(p.as_slice()), &[], |_| panic!("never run")).is_empty());
        assert!(refuse_outside(&[]).is_empty());
    }

    // ---- web lookups ----

    fn lookup_card(q: &str) -> ActionResult {
        ActionResult { kind: "web_lookup".into(), ok: true, line: format!("Look this up on the web: {q}"), ..Default::default() }
    }

    #[test]
    fn web_lookup_refused_outside_and_in_all_chat() {
        let blocks: Vec<Result<Action, String>> = vec![Ok(Action::WebLookup { question: "q".into() })];
        let p = paths();
        // From the phone, whatever the chat: one refusal, nothing run.
        for project in [Some(p.as_slice()), None] {
            let r = reply_actions(true, project, &blocks, |_| panic!("an outside turn never runs the actions"));
            assert_eq!((r.len(), r[0].kind.as_str(), r[0].ok, r[0].line.as_str()), (1, "refused", false, OUTSIDE_LINE));
        }
        // In the all-projects chat: one refusal.
        let r = reply_actions(false, None, &blocks, |_| panic!("no project"));
        assert_eq!(r, refuse_all(&blocks));
        assert_eq!((r.len(), r[0].kind.as_str(), r[0].ok), (1, "refused", false));
        // No card a lookup could be started from.
        assert!(r.iter().all(|a| accept_lookup(a).is_err()));
    }

    #[test]
    fn chat_web_lookup_refuses_a_used_card() {
        let fresh = lookup_card("Is SwiftData stable on macOS 15?");
        assert_eq!(accept_lookup(&fresh).as_deref(), Ok("Is SwiftData stable on macOS 15?"));
        let mut used = fresh.clone();
        mark_looked_up(&mut used);
        assert!(used.undone);
        assert_eq!(used.note.as_deref(), Some("Looked up"));
        assert_eq!(used.line, fresh.line, "the card keeps its question");
        assert!(accept_lookup(&used).is_err(), "a used card runs nothing");
        let refused = ActionResult { ok: false, ..fresh.clone() };
        assert!(accept_lookup(&refused).is_err());
        let other = ActionResult { kind: "move".into(), ..fresh.clone() };
        assert!(accept_lookup(&other).is_err());
        let second = ActionResult { kind: "refused".into(), ok: false, line: "One web lookup per reply.".into(), ..Default::default() };
        assert!(accept_lookup(&second).is_err());
        // A line that does not carry the question is no lookup.
        let odd = ActionResult { line: "something else".into(), ..fresh };
        assert!(accept_lookup(&odd).is_err());
    }

    #[test]
    fn a_follow_up_turn_has_no_shell_and_asks_no_gate() {
        let asked = std::cell::Cell::new(0);
        for engine in ["claude", "codex", "agy"] {
            assert!(!turn_has_shell(engine, true, || {
                asked.set(asked.get() + 1);
                true
            }));
        }
        assert_eq!(asked.get(), 0, "a follow-up never runs agy's chat gate");
        let f = fn_text("run_turn");
        assert!(f.contains("let shell = turn_has_shell(&t.engine, t.follow_up, crate::agy_selftest::chat_shell_ok);"), "{f}");
        assert!(f.contains("reply_actions(t.outside, project, &parsed.blocks"), "{f}");
        assert!(f.contains("chat_actions::run_actions_with(&components, &parsed.blocks, deps, t.follow_up)"), "{f}");
    }

    #[test]
    fn a_closed_turn_runs_in_the_component_with_the_others_added() {
        let comps = vec!["/p/a".to_string(), "/p/b".to_string()];
        let (scratch, empty) = (Path::new("/t/s/7"), Path::new("/d/empty"));
        // Closed (the follow-up, or agy without its gate): today's closed run, byte for byte.
        for engine in ["claude", "codex", "agy"] {
            assert_eq!(turn_cwd(engine, &comps, scratch, empty, false), PathBuf::from("/p/a"), "{engine}");
            assert_eq!(turn_cwd(engine, &[], scratch, empty, false), PathBuf::from("/d/empty"), "{engine}");
        }
        assert_eq!(closed_add_dirs(&comps, false), vec!["/p/b".to_string()]);
        assert!(closed_add_dirs(&comps, true).is_empty(), "a shell turn reaches its roots, not add_dirs");
        assert!(closed_add_dirs(&[], false).is_empty());
    }

    #[test]
    fn pass_on_hands_the_claim_to_the_follow_up_unless_stopped() {
        let runs = ChatRuns::default();
        runs.begin(1, 10).unwrap();
        assert_eq!(runs.pass_on(1, 10, 11), Ok(()));
        assert!(runs.is_running(1));
        // The lookup's abnormal-end guard (row 10) no longer ends the follow-up (row 11).
        assert_eq!(runs.remove(1, Some(10)), Ended::Normal);
        assert!(runs.is_running(1));
        assert_eq!(runs.end(1), Ended::Normal);
        // A Stop before the hand-over wins: no follow-up, and the turn is ended.
        runs.begin(2, 20).unwrap();
        assert!(runs.stop(2));
        assert_eq!(runs.pass_on(2, 20, 21), Err(Ended::Stopped));
        assert!(!runs.is_running(2));
        // So does a quit.
        runs.begin(3, 30).unwrap();
        runs.cancel_all();
        assert_eq!(runs.pass_on(3, 30, 31), Err(Ended::Quit));
        assert!(!runs.is_running(3));
        // Another turn's claim is never moved.
        runs.begin(4, 40).unwrap();
        assert_eq!(runs.pass_on(4, 99, 41), Err(Ended::Normal));
        assert!(runs.is_running(4));
    }

    #[test]
    fn a_lookups_end_is_decided_by_stop_first() {
        assert_eq!(lookup_answer(Ended::Normal, Ok("  Yes, since 14.  ".into())), Ok("Yes, since 14.".to_string()));
        assert_eq!(lookup_answer(Ended::Normal, Ok(" \n ".into())), Err(WEB_EMPTY.to_string()));
        assert_eq!(lookup_answer(Ended::Normal, Err("could not start".into())), Err("could not start".to_string()));
        assert_eq!(lookup_answer(Ended::Stopped, Ok("an answer".into())), Err(WEB_STOPPED.to_string()));
        assert_eq!(lookup_answer(Ended::Quit, Ok("an answer".into())), Err(WEB_QUIT.to_string()));
        assert_eq!(looked_up_note("q?"), "Looked up on the web: q?");
        assert_eq!(failed_note("q?", "it timed out"), "Looked up on the web: q?\nThe lookup failed: it timed out");
    }

    #[test]
    fn a_web_runs_answer_or_why_not() {
        use crate::outcome::{EngineRun, RunExit};
        let run = |exit: RunExit, output: &str| EngineRun { exit, output: output.into(), signals: StreamSignals::default() };
        assert_eq!(web_answer("claude", &run(RunExit::Ok, "Yes.")), Ok("Yes.".to_string()));
        // A refused engine says why, in its own words.
        let refused = web_answer("gemini", &run(RunExit::SpawnFailed("Rival research needs Claude, Codex or Antigravity as Bahes.".into()), ""));
        assert!(refused.unwrap_err().contains("needs Claude, Codex or Antigravity"));
        assert!(web_answer("claude", &run(RunExit::TimedOut, "")).is_err());
        assert!(web_answer("claude", &run(RunExit::Stalled { silent_secs: 200 }, "")).is_err());
        assert!(web_answer("claude", &run(RunExit::Cancelled, "")).is_err());
        assert_eq!(web_answer("claude", &run(RunExit::Failed("x\nboom\n".into()), "")), Err("boom".to_string()));
    }

    #[test]
    fn the_web_folder_is_an_emptied_folder_in_app_data() {
        assert_eq!(web_dir(Path::new("/data/app")), PathBuf::from("/data/app/chat-web"));
        let base = std::env::temp_dir().join(format!("mezkaa-chat-web-test-{}", std::process::id()));
        let dir = web_dir(&base);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("left.txt"), "x").unwrap();
        empty_web_dir(&dir).unwrap();
        assert!(dir.is_dir());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&base);
        // Made when it is not there.
        empty_web_dir(&dir).unwrap();
        assert!(dir.is_dir());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn emptying_the_web_folder_ignores_an_entry_already_gone() {
        // Two chats' lookups may empty the folder at once: an entry the other removed first is
        // no failure; any other error still is.
        use std::io::{Error, ErrorKind};
        assert!(gone_is_fine(Err(Error::from(ErrorKind::NotFound))).is_ok());
        assert!(gone_is_fine(Ok(())).is_ok());
        assert_eq!(gone_is_fine(Err(Error::from(ErrorKind::PermissionDenied))).unwrap_err().kind(), ErrorKind::PermissionDenied);
        let f = fn_text("empty_web_dir");
        assert_eq!(f.matches("gone_is_fine(").count(), 3, "{f}");
    }

    #[test]
    fn the_lookup_runs_only_through_the_research_run() {
        let f = fn_text("web_run");
        assert!(f.contains("crate::research_engine_run(&t.engine, &dir, &prompt, WEB_LIMITS, &mut on_line, &mut on_spawn)"), "{f}");
        assert!(f.contains("let dir = web_dir(&base);"), "{f}");
        for other in ["research_argv(", "chat_argv(", "run_chat_engine(", "components", "add_dir"] {
            assert!(!f.contains(other), "{other} in web_run: {f}");
        }
        let src = include_str!("chat_turn.rs").split("\nmod tests").next().unwrap();
        assert_eq!(src.matches("research_engine_run(").count(), 1, "one research run in chat_turn");
        // The follow-up is a closed, follow-up turn that asks for no lookup.
        let l = fn_text("look_up");
        assert!(l.contains("follow_up: true"), "{l}");
        assert!(l.contains("lookup: None"), "{l}");
        // The card is marked used under the db lock, before the claim and the run.
        let w = fn_text("web_lookup");
        let p = |s: &str| w.find(s).unwrap_or_else(|| panic!("{s} in {w}"));
        assert!(p("let conn = lock(&db.0);") < p("accept_lookup("));
        assert!(p("accept_lookup(") < p("mark_looked_up("));
        assert!(p("mark_looked_up(") < p("chat_store::set_actions("));
        assert!(p("chat_store::set_actions(") < p("runs.begin("));
        assert!(p("runs.begin(") < p("start(app,"));
    }

    #[test]
    fn history_shows_a_used_lookup_as_looked_up() {
        let mut card = lookup_card("q?");
        let msg = |actions: Vec<ActionResult>| Message {
            id: 1,
            chat_id: 1,
            role: "mohawer".into(),
            text: "I need the web.".into(),
            engine: "claude".into(),
            state: "complete".into(),
            error: None,
            actions,
            created_at: 1,
            idea_off: false,
        };
        assert_eq!(history(&[msg(vec![card.clone()])])[0].action_lines, vec!["Look this up on the web: q?".to_string()]);
        mark_looked_up(&mut card);
        assert_eq!(history(&[msg(vec![card])])[0].action_lines, vec!["Look this up on the web: q? (looked up)".to_string()]);
    }

    type HeardEnds = Arc<Mutex<Vec<(Message, Ended, usize)>>>;

    /// A hook that records each call, with how many events were emitted by then.
    fn recording(events: &Arc<Mutex<Vec<ChatEvent>>>) -> (EndOnce, HeardEnds) {
        let heard: HeardEnds = Default::default();
        let (h, e) = (heard.clone(), events.clone());
        let hook: EndHook = Box::new(move |m: &Message, ended| {
            let emitted = lock(&e).len();
            lock(&h).push((m.clone(), ended, emitted));
        });
        (EndOnce::new(Some(hook)), heard)
    }

    #[test]
    fn the_hook_hears_a_normal_end() {
        for (state, ended) in [("complete", Ended::Normal), ("stopped", Ended::Stopped)] {
            let events: Arc<Mutex<Vec<ChatEvent>>> = Default::default();
            let (end, heard) = recording(&events);
            let ev = ChatEvent::Done { chat_id: 1, message: msg(10, "mohawer", "hi", state, vec![]) };
            then_tell(|ev| lock(&events).push(ev), &end, ended)(ev);
            // A later end (a guard firing after) finds the hook spent.
            let late = ChatEvent::Error { chat_id: 1, message: msg(10, "mohawer", "", "failed", vec![]) };
            then_tell(|ev| lock(&events).push(ev), &end, Ended::Normal)(late);
            let h = lock(&heard);
            assert_eq!(h.len(), 1, "told once");
            let (m, e, emitted) = &h[0];
            assert_eq!((m.id, m.state.as_str(), *e), (10, state, ended));
            assert_eq!(*emitted, 1, "told after the Done event was emitted");
        }
    }

    #[test]
    fn the_hook_hears_an_aborted_turn() {
        let conn = mem();
        let chat = chat_store::create_chat(&conn, None, 1).unwrap();
        let reply = chat_store::add_message(&conn, chat.id, "mohawer", "", "claude", "streaming", 2).unwrap();
        let runs = ChatRuns::default();
        runs.begin(chat.id, reply.id).unwrap();
        let events: Arc<Mutex<Vec<ChatEvent>>> = Default::default();
        let (end, heard) = recording(&events);
        abort_turn(
            &runs,
            chat.id,
            reply.id,
            "claude",
            |err| chat_store::finish_message(&conn, reply.id, "", "failed", Some(err), &[]),
            then_tell(|ev| lock(&events).push(ev), &end, Ended::Normal),
        );
        let h = lock(&heard);
        assert_eq!(h.len(), 1);
        let (m, e, emitted) = &h[0];
        assert_eq!((m.id, m.state.as_str(), *e, *emitted), (reply.id, "failed", Ended::Normal, 1));
        assert_eq!(m.error.as_ref().unwrap().message, "Mezkaa hit an error answering this.");
        assert_eq!(chat_store::get_message(&conn, reply.id).unwrap().state, "failed", "the message as stored");
    }

    #[test]
    fn the_hook_hears_an_unstored_reply() {
        let runs = ChatRuns::default();
        runs.begin(1, 10).unwrap();
        let events: Arc<Mutex<Vec<ChatEvent>>> = Default::default();
        let (end, heard) = recording(&events);
        abort_turn(&runs, 1, 10, "codex", |_| Err("message 10 not found".into()), then_tell(|ev| lock(&events).push(ev), &end, Ended::Normal));
        let h = lock(&heard);
        assert_eq!(h.len(), 1);
        let (m, e, emitted) = &h[0];
        assert_eq!((m.id, m.state.as_str(), m.engine.as_str(), *e, *emitted), (10, "failed", "codex", Ended::Normal, 1));
        assert!(!runs.is_running(1));
    }

    #[test]
    fn a_panicking_hook_does_not_poison_the_turn() {
        let end = Arc::new(EndOnce::new(Some(Box::new(|_: &Message, _| panic!("the hook broke")))));
        let guard_fired = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (end2, fired2) = (end.clone(), guard_fired.clone());
        let joined = std::thread::spawn(move || {
            let guard = crate::OnDrop(Some(move || fired2.store(true, std::sync::atomic::Ordering::SeqCst)));
            let ev = ChatEvent::Done { chat_id: 1, message: msg(10, "mohawer", "hi", "complete", vec![]) };
            then_tell(|_| {}, &end2, Ended::Normal)(ev);
            guard.disarm();
        })
        .join();
        assert!(joined.is_ok(), "the turn's thread lives on");
        assert!(!guard_fired.load(std::sync::atomic::Ordering::SeqCst), "the abnormal-end guard did not fire");
        // The slot is spent and usable: a second end is a no-op and does not panic.
        assert!(lock(&end.0).is_none());
        let again = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| end.fire(&msg(10, "mohawer", "", "failed", vec![]), Ended::Normal)));
        assert!(again.is_ok());
    }

    /// The guard runs while the thread unwinds from a panic: a hook that
    /// panics there too is caught, so the process does not abort and the
    /// reply is still stored failed.
    #[test]
    fn a_panicking_hook_in_the_guard_is_caught_while_unwinding() {
        let runs = Arc::new(ChatRuns::default());
        runs.begin(1, 10).unwrap();
        let end = Arc::new(EndOnce::new(Some(Box::new(|_: &Message, _| panic!("the hook broke")))));
        let events: Arc<Mutex<Vec<ChatEvent>>> = Default::default();
        let (r2, end2, e2) = (runs.clone(), end.clone(), events.clone());
        let joined = std::thread::spawn(move || {
            let _guard = crate::OnDrop(Some(move || {
                abort_turn(&r2, 1, 10, "claude", |_| Err("gone".into()), then_tell(|ev| lock(&e2).push(ev), &end2, Ended::Normal));
            }));
            panic!("boom");
        })
        .join();
        assert!(joined.is_err(), "the turn's own panic");
        assert!(!runs.is_running(1));
        assert!(matches!(lock(&events).as_slice(), [ChatEvent::Error { message, .. }] if message.state == "failed"));
        assert!(lock(&end.0).is_none(), "the hook was taken and called");
    }

    fn a_sent() -> ChatSent {
        let chat = Chat { id: 4, group_id: Some(2), group_name: "Tidepool".into(), title: "Phone".into(), archived: false, created_at: 1, updated_at: 2 };
        ChatSent { chat, user: msg(10, "user", "status?", "complete", vec![]), reply: msg(11, "mohawer", "", "streaming", vec![]) }
    }

    #[test]
    fn started_comes_before_the_thread_and_only_for_an_outside_turn() {
        let sent = a_sent();
        let order: std::cell::RefCell<Vec<String>> = Default::default();
        let record = |ev: ChatEvent| match ev {
            ChatEvent::Started { chat_id, sent: got } => {
                assert_eq!((chat_id, got.chat.id, got.user.id, got.reply.id), (4, 4, 10, 11), "the same ChatSent as returned");
                order.borrow_mut().push("started".into());
            }
            other => panic!("{other:?}"),
        };
        announce_then_start(true, &sent, record, || order.borrow_mut().push("thread".into()));
        assert_eq!(*order.borrow(), vec!["started".to_string(), "thread".to_string()]);
        order.borrow_mut().clear();
        announce_then_start(false, &sent, |ev| panic!("an app turn emits no Started: {ev:?}"), || order.borrow_mut().push("thread".into()));
        assert_eq!(*order.borrow(), vec!["thread".to_string()]);
    }

    #[test]
    fn started_serializes_with_its_kind() {
        let v = serde_json::to_value(ChatEvent::Started { chat_id: 4, sent: a_sent() }).unwrap();
        assert_eq!(v["kind"], "started");
        assert_eq!(v["chat_id"], 4);
        assert_eq!(v["sent"]["chat"]["id"], 4);
        assert_eq!(v["sent"]["user"]["text"], "status?");
        assert_eq!(v["sent"]["reply"]["state"], "streaming");
    }

    #[test]
    fn busy_text_is_unchanged() {
        assert_eq!(BUSY, "Mohawer is still answering in this chat.");
    }

    #[test]
    fn the_last_end_reason_is_raw() {
        assert_eq!(last_end_reason(&[ev("judge", "")]), None);
        assert_eq!(last_end_reason(&[ev("session_end", "drained"), ev("judge", "")]), Some("drained".to_string()));
        assert_eq!(last_end_reason(&[ev("session_end", "stopped")]), Some("stopped".to_string()));
        assert_eq!(last_end_reason(&[ev("session_end", "wall_clock")]), Some("wall_clock".to_string()));
        // A session end without a reason says nothing about how it ended.
        assert_eq!(last_end_reason(&[ev("session_end", "")]), None);
    }

    // ---- idea mode ----

    use crate::idea::{IdeaMode, IdeaState, Keyword, StopState, IDEA_ALREADY, IDEA_END_PAUSED, IDEA_NOT_ON, IDEA_NOT_STARTED, IDEA_PAUSED, IDEA_PHONE};

    const MODES: [IdeaMode; 3] = [IdeaMode::Off, IdeaMode::Active, IdeaMode::Paused];

    #[test]
    fn phone_keywords_are_refused() {
        for kw in [Keyword::Start, Keyword::End] {
            for project in [None, Some("Tidepool")] {
                for mode in MODES {
                    assert_eq!(keyword_action(true, project, mode, kw), KeywordAction::Note(IDEA_PHONE.into()), "{kw:?} {project:?} {mode:?}");
                }
            }
        }
    }

    /// Spec §15.2: from the phone `$project-pause` is refused like the others.
    #[test]
    fn phone_pause_is_refused() {
        for project in [None, Some("Tidepool")] {
            for mode in MODES {
                assert_eq!(keyword_action(true, project, mode, Keyword::Pause), KeywordAction::Note(IDEA_PHONE.into()), "{project:?} {mode:?}");
            }
        }
    }

    /// Spec §15.2: only an active session pauses; anywhere else the pause is
    /// answered in words, with no turn.
    #[test]
    fn pause_outside_idea_mode_is_answered() {
        assert_eq!(keyword_action(false, None, IdeaMode::Active, Keyword::Pause), KeywordAction::Pause);
        for (project, mode) in [(None, IdeaMode::Off), (None, IdeaMode::Paused), (Some("Tidepool"), IdeaMode::Off)] {
            assert_eq!(keyword_action(false, project, mode, Keyword::Pause), KeywordAction::Note(IDEA_NOT_ON.into()), "{project:?} {mode:?}");
        }
    }

    /// Fix round: `$project-end` on a paused chat says how to go on, with its own note.
    #[test]
    fn end_on_a_paused_chat_says_to_resume_first() {
        assert_eq!(keyword_action(false, None, IdeaMode::Paused, Keyword::End), KeywordAction::Note(IDEA_END_PAUSED.into()));
        assert_eq!(IDEA_END_PAUSED, "Idea mode is paused. Type $project-start to pick up where you left off, then $project-end.");
        // Off stays the plain refusal.
        assert_eq!(keyword_action(false, None, IdeaMode::Off, Keyword::End), KeywordAction::Note(IDEA_NOT_STARTED.into()));
    }

    /// Spec §15.2: `$project-start` on a paused chat resumes, never starts over.
    #[test]
    fn start_on_a_paused_chat_resumes() {
        assert_eq!(keyword_action(false, None, IdeaMode::Paused, Keyword::Start), KeywordAction::ResumeIdea);
        assert_eq!(keyword_action(false, None, IdeaMode::Off, Keyword::Start), KeywordAction::StartIdea);
        let f = fn_text("send_from");
        let resume = &f[f.find("Some(KeywordAction::ResumeIdea) =>").expect("a resume arm")..];
        let resume = &resume[..resume.find("None => SendThen::Turn(").expect("arm ends")];
        assert!(resume.contains("chat_store::idea_resume(&conn, chat_id)"), "{resume}");
        assert!(!resume.contains("idea_start("), "a resume never starts the session over: {resume}");
        assert!(resume.contains("Some(IdeaExtra::Resumed)"), "{resume}");
        // Resumed before the reply row is stored, so the reply is not marked as said while paused.
        assert!(resume.find("idea_resume(").unwrap() < resume.find("claim_reply(").unwrap(), "{resume}");
    }

    /// The pause stores its note and tells the UI the session is no longer active.
    #[test]
    fn a_pause_stores_its_note_and_hides_the_track() {
        let f = fn_text("send_from");
        let pause = &f[f.find("Some(KeywordAction::Pause) =>").expect("a pause arm")..];
        let pause = &pause[..pause.find("Some(KeywordAction::ResumeIdea) =>").expect("arm ends")];
        assert!(pause.contains("chat_store::idea_pause(&conn, chat_id, now)"), "{pause}");
        assert!(pause.contains("idea::IDEA_PAUSED"), "{pause}");
        // Fix round: a failed note undoes the pause and the user's row, as the other arms do.
        assert!(pause.contains("chat_store::idea_resume(&conn, chat_id)"), "{pause}");
        assert!(pause.find("note_reply(").unwrap() < pause.find("idea_resume(").unwrap(), "{pause}");
        assert!(f.contains("SendThen::Paused(sent, session) =>"), "{f}");
    }

    #[test]
    fn start_in_project_chat_is_refused_with_its_name() {
        assert_eq!(
            keyword_action(false, Some("Tidepool"), IdeaMode::Off, Keyword::Start),
            KeywordAction::Note("Idea mode starts in a General chat. This chat belongs to Tidepool.".into())
        );
    }

    #[test]
    fn start_twice_is_answered() {
        assert_eq!(keyword_action(false, None, IdeaMode::Active, Keyword::Start), KeywordAction::Note(IDEA_ALREADY.into()));
    }

    #[test]
    fn end_before_start_is_answered() {
        assert_eq!(keyword_action(false, None, IdeaMode::Off, Keyword::End), KeywordAction::Note(IDEA_NOT_STARTED.into()));
        assert_eq!(keyword_action(false, Some("Tidepool"), IdeaMode::Off, Keyword::End), KeywordAction::Note(IDEA_NOT_STARTED.into()));
        assert_eq!(keyword_action(false, None, IdeaMode::Active, Keyword::End), KeywordAction::EndRequested);
    }

    #[test]
    fn start_in_general_starts() {
        assert_eq!(keyword_action(false, None, IdeaMode::Off, Keyword::Start), KeywordAction::StartIdea);
    }

    /// Spec §15.2: what is said while paused is ordinary chat: left out of the
    /// brainstorm (`idea_brief::conversation`, so the writing run and
    /// `brainstorm.md`) and out of an idea turn's history; a normal turn still
    /// sees it. The pause and resume keyword rows are never either.
    #[test]
    fn messages_while_paused_are_not_in_the_brainstorm() {
        let c = mem();
        let chat = chat_store::create_chat(&c, None, 1).unwrap();
        let add = |role: &str, text: &str, at: i64| chat_store::add_message(&c, chat.id, role, text, "claude", "complete", at).unwrap();
        add("user", "a disk inspector", 2);
        chat_store::idea_start(&c, chat.id, 3).unwrap();
        add("mohawer", "Who is it for?", 4);
        add("user", "$project-pause", 5);
        chat_store::idea_pause(&c, chat.id, 5).unwrap();
        chat_store::add_note(&c, chat.id, IDEA_PAUSED, 5).unwrap();
        add("user", "what is a good pizza place", 6);
        add("mohawer", "Try the corner one.", 7);
        add("user", " $Project-Start ", 8);
        chat_store::idea_resume(&c, chat.id).unwrap();
        add("mohawer", "Welcome back.", 9);
        let msgs = chat_store::messages(&c, chat.id).unwrap();
        let conv = crate::idea_brief::conversation(&msgs);
        assert!(conv.contains("a disk inspector") && conv.contains("Who is it for?") && conv.contains("Welcome back."), "{conv}");
        for gone in ["pizza", "corner", "$project", "$Project", "Idea mode paused"] {
            assert!(!conv.contains(gone), "{gone} in {conv}");
        }
        let texts = |h: Vec<Turn>| h.into_iter().map(|t| t.text).collect::<Vec<_>>();
        assert_eq!(texts(idea_history(&msgs)), vec!["a disk inspector", "Who is it for?", "Welcome back."]);
        assert_eq!(
            texts(history(&msgs)),
            vec!["a disk inspector", "Who is it for?", "what is a good pizza place", "Try the corner one.", "Welcome back."],
            "a normal turn may see them"
        );
        // `gather` picks the idea history for an idea turn.
        assert!(fn_text("gather").contains("if idea.is_some() { idea_history(&earlier) } else { history(&earlier) }"));
    }

    fn settled(keys: &[&str]) -> IdeaState {
        let mut s = IdeaState::default();
        for k in keys {
            s.stops.insert(k.to_string(), StopState::Settled);
        }
        s
    }

    #[test]
    fn idea_block_is_stripped_from_the_stored_reply() {
        let st = settled(&["problem"]);
        let shown = "Good, Swift it is.\n```mezkaa-idea\n{\"stops\":{\"stack\":\"settled\"},\"now\":\"storage\"}\n```";
        let (text, next) = idea_reply(shown, &st);
        assert_eq!(text, "Good, Swift it is.");
        let next = next.expect("a valid block changes the state");
        assert_eq!((next.get("problem"), next.get("stack")), (StopState::Settled, StopState::Settled), "unmentioned stops stay");
        assert_eq!(next.now.as_deref(), Some("storage"));
        // No block, or a garbled one: the text is kept (stripped) and the state is not touched.
        assert_eq!(idea_reply("Plain answer.", &st), ("Plain answer.".to_string(), None));
        assert_eq!(idea_reply("Hmm.\n```mezkaa-idea\n{not json\n```\n", &st), ("Hmm.".to_string(), None));
    }

    #[test]
    fn an_idea_prompt_is_only_for_an_app_turn_of_an_active_session() {
        let st = settled(&["problem"]);
        let refused = IdeaExtra::EndRefused(vec!["stack"]);
        // The phone gets the plain outside prompt, even in an idea chat.
        assert!(idea_prompt(true, Some(&st), None).is_none());
        assert!(idea_prompt(true, Some(&st), Some(&refused)).is_none());
        // No active session: no idea prompt.
        assert!(idea_prompt(false, None, None).is_none());
        assert!(idea_prompt(false, None, Some(&refused)).is_none());
        let p = idea_prompt(false, Some(&st), None).unwrap();
        assert_eq!((p.state, p.extra), (&st, IdeaExtra::None));
        let p = idea_prompt(false, Some(&st), Some(&refused)).unwrap();
        assert_eq!(p.extra, refused);
    }

    /// A failed reply to `$project-end` retried is the same refusal again,
    /// naming the stops still open; with every stop settled it is the writing
    /// run again; any other message retries as before.
    #[test]
    fn retrying_an_end_asks_about_the_open_stops_again() {
        let st = settled(&["problem"]);
        match retry_idea(" $Project-End ", Some(&st), false) {
            RetryAs::Idea(IdeaExtra::EndRefused(open)) => assert_eq!(open.len(), 10),
            other => panic!("{other:?}"),
        }
        assert_eq!(retry_idea("$project-end", None, false), RetryAs::Plain, "no session");
        assert_eq!(retry_idea("$project-start", Some(&st), false), RetryAs::Plain);
        assert_eq!(retry_idea("what about storage?", Some(&st), false), RetryAs::Plain);
    }

    /// Fix round: a failed welcome-back reply is retried as the welcome back.
    /// The resume's `$project-start` row was stored while paused (`idea_off`);
    /// a fresh start's was not, and retries as before.
    #[test]
    fn retrying_a_failed_welcome_back_resumes_again() {
        let st = settled(&["problem"]);
        assert_eq!(retry_idea(" $Project-Start ", Some(&st), true), RetryAs::Idea(IdeaExtra::Resumed));
        assert_eq!(retry_idea("$project-start", Some(&st), false), RetryAs::Plain, "a fresh start");
        assert_eq!(retry_idea("$project-start", None, true), RetryAs::Plain, "no active session");
        assert_eq!(retry_idea("hello", Some(&st), true), RetryAs::Plain, "a message said while paused");
        assert!(fn_text("retry").contains("retry_idea(&user.text, session.as_ref().map(|s| &s.state), user.idea_off)"));
    }

    /// A writing run that failed (or was cut off by a quit) is retried as the
    /// writing run, not as a turn that would show Mohawer a bare keyword.
    #[test]
    fn retrying_a_failed_writing_run_writes_again() {
        assert_eq!(retry_idea("$project-end", Some(&all_settled()), false), RetryAs::Brief);
        let r = fn_text("retry");
        assert!(r.contains("writes_brief: idea == RetryAs::Brief"), "{r}");
    }

    fn note(id: i64, text: &str) -> Message {
        msg(id, crate::chat_store::ROLE_NOTE, text, "complete", vec![])
    }

    /// A keyword answered by a note: the phone's UI hears `Started`, then the
    /// note's `Done`, then the hook hears the note as the reply, once.
    #[test]
    fn a_note_is_announced_then_the_hook_hears_it() {
        let mut sent = a_sent();
        sent.reply = note(11, IDEA_PHONE);
        let events: Arc<Mutex<Vec<ChatEvent>>> = Default::default();
        let (end, heard) = recording(&events);
        announce_note(true, &sent, |ev| lock(&events).push(ev), &end);
        {
            let ev = lock(&events);
            assert!(matches!(ev.as_slice(), [ChatEvent::Started { chat_id: 4, .. }, ChatEvent::Done { chat_id: 4, message }] if message.id == 11 && message.role == "mezkaa"));
        }
        let h = lock(&heard);
        assert_eq!(h.len(), 1);
        let (m, e, emitted) = &h[0];
        assert_eq!((m.text.as_str(), m.state.as_str(), *e, *emitted), (IDEA_PHONE, "complete", Ended::Normal, 2));
        drop(h);
        // An app note: no `Started`, only the note's `Done` (the send's buffer finishes it).
        let events: Arc<Mutex<Vec<ChatEvent>>> = Default::default();
        announce_note(false, &sent, |ev| lock(&events).push(ev), &EndOnce::new(None));
        assert!(matches!(lock(&events).as_slice(), [ChatEvent::Done { message, .. }] if message.id == 11));
    }

    #[test]
    fn the_idea_event_serializes_without_a_card() {
        let s = chat_store::IdeaSession {
            chat_id: 4,
            started_at: 1,
            ended_at: None,
            state: settled(&["problem"]),
            brief: None,
            brief_after: None,
            group_id: None,
            paused_at: None,
        };
        let v = serde_json::to_value(idea_event(&s, None)).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"chat_id": 4, "active": true, "paused": false, "state": {"stops": {"problem": "settled"}, "now": null}, "card": null, "created_group": null, "test_folder": null})
        );
        // The UI test copy's folder rides on every event, so the card never loses it.
        assert_eq!(idea_event(&s, Some("/t".into())).test_folder.as_deref(), Some("/t"));
        let ended = chat_store::IdeaSession { ended_at: Some(9), group_id: Some(7), ..s.clone() };
        let ev = idea_event(&ended, None);
        assert!(!ev.active);
        assert_eq!(ev.created_group, Some(7), "a saved chat names its project");
        // Spec §15.2: a paused session is not active, and the UI can tell a resume is possible.
        let paused = idea_event(&chat_store::IdeaSession { paused_at: Some(8), ..s.clone() }, None);
        assert!(!paused.active && paused.paused && paused.card.is_none());
        assert_eq!(IDEA_EVENT, "idea-event");
    }

    /// The keywords are read in `send_from` (one entry for both origins) after
    /// the busy check and before anything is stored; a note, an idea start and
    /// `$project-end` each take their own path.
    #[test]
    fn send_from_reads_the_keyword_before_storing() {
        let f = fn_text("send_from");
        let p = |w: &str| f.find(w).unwrap_or_else(|| panic!("{w} in {f}"));
        assert!(p("runs.is_running(chat_id)") < p("idea::keyword("));
        assert!(p("idea::keyword(") < p("add_message("));
        assert!(f.contains("KeywordAction::Note("));
        assert!(f.contains("KeywordAction::StartIdea"));
        assert!(f.contains("KeywordAction::EndRequested"));
        assert!(f.contains("idea_end_requested(app, chat_id, "));
        // A session is started only when none is active (`keyword_action` said so), after the claim.
        assert!(p("claim_reply(") < p("chat_store::idea_start("));
        // The reply's block is read only for an idea turn's complete reply, onto the stored state.
        let r = fn_text("run_turn");
        assert!(r.contains("idea_prompt(t.outside,"));
        assert!(r.contains("record_idea("));
        let rec = fn_text("record_idea");
        assert!(rec.contains("chat_store::idea_get(") && rec.contains("chat_store::idea_set_state("));
    }

    fn all_settled() -> IdeaState {
        settled(&crate::idea::STOPS.map(|(k, _)| k))
    }

    fn a_brief() -> crate::idea_brief::Brief {
        crate::idea_brief::Brief {
            name: "Tidepool".into(),
            pitch: "p".into(),
            stops: crate::idea::STOPS.iter().map(|(k, _)| (k.to_string(), "t".to_string())).collect(),
            calls: vec![],
            checks: vec!["swift build".into()],
            look_and_feel: String::new(),
            open_questions: vec![],
        }
    }

    // ---- the writing run ----

    /// `peek` reads a Stop or a quit so far without ending the turn, so the
    /// writing run can decide between its runs and keep its claim.
    #[test]
    fn peek_reports_a_stop_or_quit_without_ending() {
        let r = ChatRuns::default();
        assert_eq!(r.peek(1), Ended::Normal, "no turn");
        r.begin(1, 10).unwrap();
        assert_eq!(r.peek(1), Ended::Normal);
        r.stop(1);
        assert_eq!(r.peek(1), Ended::Stopped);
        assert!(r.is_running(1), "still claimed");
        r.cancel_all();
        assert_eq!(r.peek(1), Ended::Stopped, "the user's Stop wins over a later quit");
        assert_eq!(r.end(1), Ended::Stopped);
        r.begin(2, 20).unwrap();
        r.cancel_all();
        assert_eq!(r.peek(2), Ended::Quit);
    }

    /// Which exit wins: a Stop or a quit recorded before the decision point
    /// beats a readable brief, and nothing is held then.
    #[test]
    fn a_stop_or_quit_wins_over_the_brief() {
        let ok = || Ok(crate::idea_brief::BriefRead::Ok(a_brief()));
        assert_eq!(brief_end(ok(), Ended::Normal), BriefEnd::Hold(a_brief()));
        assert_eq!(brief_end(ok(), Ended::Stopped), BriefEnd::Reply(Finish::Stopped));
        assert_eq!(brief_end(ok(), Ended::Quit), BriefEnd::Reply(Finish::Failed(chat_store::interrupted_error())));
        let gaps = vec![("stack".to_string(), "Which?".to_string())];
        assert_eq!(brief_end(Ok(crate::idea_brief::BriefRead::Gaps(gaps.clone())), Ended::Normal), BriefEnd::Gaps(gaps.clone()));
        assert_eq!(brief_end(Ok(crate::idea_brief::BriefRead::Gaps(gaps)), Ended::Stopped), BriefEnd::Reply(Finish::Stopped));
        let f = failed("engine", "x".into(), None);
        assert_eq!(brief_end(Err(failed("engine", "x".into(), None)), Ended::Normal), BriefEnd::Reply(f));
        assert_eq!(brief_end(Err(failed("engine", "x".into(), None)), Ended::Stopped), BriefEnd::Reply(Finish::Stopped));
    }

    /// One retry when the answer cannot be read, with the retry line; none
    /// after a Stop or a quit, none for a run that did not complete.
    #[test]
    fn one_retry_when_the_brief_cannot_be_read() {
        let good = format!("```mezkaa-brief\n{}\n```", serde_json::to_string(&serde_json::json!({
            "name": "Tidepool", "pitch": "p", "stops": crate::idea::STOPS.iter().map(|(k, _)| (k.to_string(), "t")).collect::<std::collections::BTreeMap<_, _>>(),
            "checks": ["swift build"], "gaps": []
        })).unwrap());
        // Unreadable, then readable: two runs, the second prompt ends with the retry line.
        let prompts: std::cell::RefCell<Vec<String>> = Default::default();
        let answers = std::cell::RefCell::new(vec!["no block".to_string(), good.clone()]);
        let r = write_with_retry("BASE", |p| { prompts.borrow_mut().push(p.to_string()); (Finish::Complete, answers.borrow_mut().remove(0)) }, || true);
        assert!(matches!(r, Ok(crate::idea_brief::BriefRead::Ok(_))), "{r:?}");
        let p = prompts.borrow();
        assert_eq!(p[0], "BASE");
        assert_eq!(p[1], format!("BASE\n\n{}", crate::idea_brief::retry_line("the answer has no mezkaa-brief block")));
        drop(p);
        // Unreadable twice: two runs only, then a failure with Retry.
        let calls = std::cell::Cell::new(0);
        let r = write_with_retry("BASE", |_| { calls.set(calls.get() + 1); (Finish::Complete, "no block".into()) }, || true);
        assert_eq!(calls.get(), 2);
        match r {
            Err(Finish::Failed(e)) => assert_eq!(e.message, "Mohawer's brief could not be read: the answer has no mezkaa-brief block"),
            other => panic!("{other:?}"),
        }
        // Stopped meanwhile: no second run.
        let calls = std::cell::Cell::new(0);
        let r = write_with_retry("BASE", |_| { calls.set(calls.get() + 1); (Finish::Complete, "no block".into()) }, || false);
        assert_eq!(calls.get(), 1);
        assert!(matches!(r, Err(Finish::Failed(_))));
        // A run that did not complete is not retried here: its own end is the reply.
        let calls = std::cell::Cell::new(0);
        let r = write_with_retry("BASE", |_| { calls.set(calls.get() + 1); (Finish::Stopped, good.clone()) }, || true);
        assert_eq!((calls.get(), r), (1, Err(Finish::Stopped)));
    }

    /// The writing run is a read-only chat run: the closed chat argv with no
    /// added folder, Codex guarded read-only, in the empty folder.
    #[test]
    fn the_writing_run_is_read_only_in_an_empty_folder() {
        let f = fn_text("brief_engine_run");
        let p = |w: &str| f.find(w).unwrap_or_else(|| panic!("{w} in {f}"));
        assert!(f.contains("engine::chat_argv(&t.engine, prompt, &[], &engine::ChatReach::Closed)"), "the writing run keeps the closed set");
        assert!(p("chat_argv(") < p("codex_guarded(engine::CodexGuard::ReadOnly,"));
        assert!(p("codex_guarded(") < p("run_chat_engine("));
        assert!(!f.contains("state::<Db>"), "no store lock across the engine run");
        let r = fn_text("run_brief");
        assert!(r.contains("let cwd = empty_cwd(app);"));
        assert!(r.contains("chat_prompt::brief_prompt("));
        assert!(r.contains("idea_brief::too_long(&state, &conversation)"));
        // A gap keeps the claim for the idea turn; anything else ends it once, after the last run.
        assert!(!r.contains("runs.end("), "{r}");
        assert!(r.contains("(Ended::Normal, Ok(BriefRead::Gaps(gaps))) => gaps,"));
        let e = fn_text("end_brief");
        assert_eq!(e.matches("runs.end(").count(), 1, "{e}");
        assert!(e.find("runs.end(").unwrap() < e.find("brief_end(").unwrap());
    }

    /// The working line says "Writing the idea brief" while it writes, and
    /// "Mohawer is replying" for a gap's turn: each new entry is taken before
    /// the old one goes (assignment drops the old), held by the turn's thread.
    #[test]
    fn the_writing_run_has_its_own_working_line() {
        let w = fn_text("write_brief");
        let p = |x: &str| w.find(x).unwrap_or_else(|| panic!("{x} in {w}"));
        assert!(p("*busy = crate::busy(app, crate::busy::BusyKind::IdeaBrief, None);") < p("run_brief("));
        assert!(p("run_brief(") < p("*busy = crate::busy(app, crate::busy::BusyKind::Chat,"));
        assert!(p("*busy = crate::busy(app, crate::busy::BusyKind::Chat,") < p("run_turn("));
        assert!(w.contains("IdeaExtra::Gaps("));
        let s = fn_text("start");
        assert!(s.contains("None if t.writes_brief => write_brief(&app, &t, &mut busy),"), "{s}");
        assert!(s.contains("None => run_turn(&app, &t),"), "{s}");
        assert!(s.contains("Some(question) => look_up(&app, &t, question, busy),"), "{s}");
    }

    #[test]
    fn the_card_event_carries_the_save_card() {
        let s = chat_store::IdeaSession { chat_id: 4, started_at: 1, ended_at: None, state: all_settled(), brief: None, brief_after: Some(7), group_id: None, paused_at: None };
        let v = serde_json::to_value(card_event(&s, crate::idea_brief::card(&a_brief()), Some("/t".into()))).unwrap();
        assert_eq!(v["card"], serde_json::json!({"name": "Tidepool", "checks": ["swift build"]}));
        assert_eq!(v["test_folder"], "/t");
        assert_eq!(v["active"], true);
        assert_eq!(BRIEF_WRITTEN, "The brief is written.");
    }

    /// Ledger m11 and m14: the end re-reads the session under `Db` (gone →
    /// `IDEA_NOT_STARTED`), and any failure rolls the user's row back, as a
    /// refused claim does, so no keyword row is left unanswered.
    #[test]
    fn the_end_rechecks_the_session_and_rolls_back_on_failure() {
        let f = fn_text("idea_end_requested");
        assert!(f.contains("Err(e) => return Err(unsend(app, user_id, e)),"));
        assert!(f.contains("let _ = chat_store::delete_message(&conn, user_id);"));
        let d = fn_text("end_decision");
        let p = |x: &str| d.find(x).unwrap_or_else(|| panic!("{x} in {d}"));
        assert!(p(".filter(|s| s.active())") < p("idea::IDEA_NOT_STARTED"));
        assert!(p("idea::gate(") < p("idea_brief::card_again("));
        assert!(p("idea_brief::card_again(") < p("idea_brief::too_long("));
        assert!(p("BRIEF_TOO_LONG") < p("EndThen::Write"));
        assert!(d.contains("chat_store::idea_hold_brief(conn, chat_id, raw, user_id)"), "the card again moves the hold to this row");
    }

    /// Spec §7.2: any new message in an active session drops the held brief;
    /// a keyword (the next `$project-end` above all) does not.
    #[test]
    fn a_new_message_drops_the_held_brief() {
        let f = fn_text("send_from");
        let p = |w: &str| f.find(w).unwrap_or_else(|| panic!("{w} in {f}"));
        assert!(p("add_message(") < p("chat_store::idea_drop_brief("));
        assert!(f.contains("let dropped = if is_keyword {"));
        assert!(p("let is_keyword = action.is_some();") < p("chat_store::idea_drop_brief("));
    }

    /// Ledger m12: a phone turn never reads the stops.
    #[test]
    fn a_phone_turn_does_not_read_the_stops() {
        let g = fn_text("gather");
        assert!(g.contains("let idea = if outside { None } else {"), "{g}");
        assert!(fn_text("run_turn").contains("gather(app, t.chat_id, t.user_id, t.outside)"));
    }

    #[test]
    fn project_statuses_sets_the_run_on_one_project_only() {
        let groups = vec![
            GroupFacts {
                id: 1,
                name: "Tidepool".into(),
                stories: vec![story("/a", "S-1", Some("done"), None, None), story("/b", "S-2", Some("needs_human"), None, None)],
                needs: vec!["S-2 parked".into()],
                last_end: Some("drained".into()),
            },
            GroupFacts { id: 2, name: "Other".into(), stories: vec![story("/c", "S-3", Some("merged"), None, None)], needs: vec![], last_end: None },
        ];
        let want = |id: i64, name: &str, mode: &str, running: usize, queued: usize, last_end: Option<&str>, needs: &[&str], done: usize, total: usize| ProjectStatus {
            id,
            name: name.into(),
            mode: mode.into(),
            running,
            queued,
            last_end: last_end.map(str::to_string),
            needs: needs.iter().map(|n| n.to_string()).collect(),
            done,
            total,
        };
        assert_eq!(
            statuses(&groups, ("running", Some(2), 3, 4)),
            vec![
                want(1, "Tidepool", "stopped", 0, 0, Some("drained"), &["S-2 parked"], 1, 2),
                want(2, "Other", "running", 3, 4, None, &[], 1, 1),
            ]
        );
        assert_eq!(
            statuses(&groups, ("halting", Some(1), 1, 0)).iter().map(|s| (s.id, s.mode.as_str(), s.running, s.queued)).collect::<Vec<_>>(),
            vec![(1, "halting", 1, 0), (2, "stopped", 0, 0)]
        );
        let idle = statuses(&groups, ("stopped", None, 0, 0));
        assert!(idle.iter().all(|s| s.mode == "stopped" && s.running == 0 && s.queued == 0));
        assert!(statuses(&[], ("running", Some(1), 1, 1)).is_empty());
    }
}
