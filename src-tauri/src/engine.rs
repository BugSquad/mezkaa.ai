//! EngineRunner: run a coding-agent CLI headless and capture its stdout.
//! `engine_argv` is a pure function (unit-tested) that builds the argv; the
//! real `CliRunner` executes it. `compose_prompt` (Task 5) prepends MEZKAA.md
//! when a session asks for it — the injection seam. Codex's argv can carry
//! pictures (`-i`, then `--` before the prompt), and every stream line has a
//! picture's bytes cut out (`strip_pictures`) before anything reads, keeps or
//! shows it.

pub use crate::outcome::{EngineRun, RunExit, RunLimits};
use crate::outcome::StreamSignals;
use crate::roles::KNOWN_ENGINES;
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

/// A clonable handle to a running child, so a supervisor can cancel it. `None`
/// once the run loop has reaped the child, or once [`kill_run`] killed it.
pub type KillHandle = std::sync::Arc<std::sync::Mutex<Option<std::process::Child>>>;

/// The one way a run is force-stopped, by a supervisor (`RunRegistry`) or by the
/// run's own watchdog (timeout, stall). SIGKILLs the child's whole process group,
/// so the tool, MCP and build subprocesses it started die with it, then reaps
/// the child and takes it out of `handle`. The empty handle tells the run loop a
/// killer ended the run.
///
/// An `agy` child (its pid in [`AGY_PIDS`]) is stopped as [`stop_agy`] says instead: SIGTERM
/// to its group first (agy then ends its shell tool's child, which sits in a group of its own
/// that a group SIGKILL misses, and exits), the SIGKILL only after [`AGY_TERM_GRACE`]; no lock
/// is held while it waits, and the call returns once the child is reaped.
///
/// `false` when this call ended nothing: the handle is already empty (the run
/// loop reaped the child, or another killer got there first), or the child had
/// already exited on its own. An exited child stays in the handle with its
/// status cached by `Child`, so the run loop reports that real status, never a
/// kill or a cancel.
pub(crate) fn kill_run(handle: &KillHandle) -> bool {
    let Ok(mut slot) = handle.lock() else { return false };
    let Some(child) = slot.as_mut() else { return false };
    // An `agy` child another killer is stopping: that killer alone reaps it (never a
    // `try_wait` here, which would reap it under that killer's sweep).
    #[cfg(unix)]
    if agy_listed(&AGY_STOPPING, child.id()) {
        let pid = child.id();
        drop(slot);
        return wait_for_other_stop(pid);
    }
    // Exited on its own (an unreaped zombie, reaped here, or a status already
    // cached): nothing to kill, and its pid may no longer name its group.
    if !matches!(child.try_wait(), Ok(None)) {
        return false;
    }
    #[cfg(unix)]
    {
        let pid = child.id();
        if agy_listed(&AGY_PIDS, pid) {
            return stop_agy(handle, slot, pid);
        }
    }
    // Still running, so not reaped: its pid, which is also the group id (the
    // engine leads its own group, see `spawn_stream_core`), cannot have been
    // reused. killpg targets every member.
    #[cfg(unix)]
    unsafe {
        libc::killpg(child.id() as libc::pid_t, libc::SIGKILL);
    }
    // The leader alone (and the only kill on non-unix), then reap it.
    let _ = child.kill();
    let status = child.wait();
    // It may have exited on its own between `try_wait` and the signal; then its
    // own status stands and it stays in the handle.
    #[cfg(unix)]
    let ours = {
        use std::os::unix::process::ExitStatusExt;
        !matches!(&status, Ok(s) if s.signal().is_none())
    };
    #[cfg(not(unix))]
    let ours = {
        let _ = status;
        true
    };
    if ours {
        slot.take();
    }
    ours
}

/// How long an `agy` run has to end after its SIGTERM before its group is SIGKILLed.
pub(crate) const AGY_TERM_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// How often a stopping `agy` child is looked at during its grace (the handle locked only for
/// that look).
const AGY_STOP_POLL: std::time::Duration = std::time::Duration::from_millis(100);

/// The bound on `agy conversations clean --yes <id>` after a run ([`agy_clean_conversation`]).
pub(crate) const AGY_CLEAN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

type PidSet = std::sync::LazyLock<Mutex<std::collections::HashSet<u32>>>;

/// The pids of running `agy` children, each the leader of its own group: added right after an
/// `agy` spawn ([`spawn_stream_core`]), removed when that run's loop has reaped it.
static AGY_PIDS: PidSet = std::sync::LazyLock::new(Default::default);

/// The `agy` children a killer is stopping ([`stop_agy`]): the first killer's mark, from its
/// SIGTERM until it has taken the child. While marked, only that killer reaps the child: the
/// run loop and any later killer leave it alone, unreaped, so the killer's SIGKILL never
/// reaches a group whose leader was already reaped, and the run ends `Cancelled` (or the
/// watchdog's exit), never as agy's own `error: interrupted` exit.
static AGY_STOPPING: PidSet = std::sync::LazyLock::new(Default::default);

/// Lock order: a run's handle, then these sets; never a handle while one of them is held.
fn agy_pids(set: &PidSet) -> std::sync::MutexGuard<'_, std::collections::HashSet<u32>> {
    set.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn agy_listed(set: &PidSet, pid: u32) -> bool {
    agy_pids(set).contains(&pid)
}

/// An `agy` child's entry in [`AGY_PIDS`], taken out when dropped: by the run loop once its
/// wait is over, or by an unwinding panic, so no pid is left listed after its run.
struct AgyPid(u32);

impl AgyPid {
    fn list(pid: u32) -> AgyPid {
        agy_pids(&AGY_PIDS).insert(pid);
        AgyPid(pid)
    }
}

impl Drop for AgyPid {
    fn drop(&mut self) {
        agy_pids(&AGY_PIDS).remove(&self.0);
    }
}

/// Takes the first killer's mark off however its stop ends (a poisoned handle included).
struct StopMark(u32);

impl Drop for StopMark {
    fn drop(&mut self) {
        agy_pids(&AGY_STOPPING).remove(&self.0);
    }
}

/// [`kill_run`] for the running `agy` child `pid`, given its handle's lock (`slot`): this call
/// is its first killer (a later one waits in [`wait_for_other_stop`]). It marks the child
/// ([`AGY_STOPPING`]: from now on only this call reaps it), sends SIGTERM to its group while it
/// is still unreaped (so the pid still names the group), lets the lock go and looks every
/// [`AGY_STOP_POLL`], taking the lock only for the look. The look never reaps
/// ([`leader_exited`]), so every SIGKILL below goes to the group while its leader, alive or a
/// zombie, still holds the pid, which therefore cannot have been reused:
/// - an exit after the TERM is this kill's: the group is SIGKILLed (whatever is left of it,
///   such as a member that ignored the TERM), then the leader is reaped;
/// - a leader still running at [`AGY_TERM_GRACE`] has its group SIGKILLed and is reaped.
///
/// Either way the child is taken out of the handle: `true`.
#[cfg(unix)]
fn stop_agy(handle: &KillHandle, slot: std::sync::MutexGuard<'_, Option<std::process::Child>>, pid: u32) -> bool {
    agy_pids(&AGY_STOPPING).insert(pid);
    let _mark = StopMark(pid);
    unsafe {
        libc::killpg(pid as libc::pid_t, libc::SIGTERM);
    }
    drop(slot);
    let deadline = std::time::Instant::now() + AGY_TERM_GRACE;
    loop {
        std::thread::sleep(AGY_STOP_POLL);
        let Ok(mut slot) = handle.lock() else { return false };
        let Some(child) = slot.as_mut() else { return false };
        match leader_exited(pid) {
            Some(false) if std::time::Instant::now() < deadline => continue,
            Some(exited) => {
                unsafe {
                    libc::killpg(pid as libc::pid_t, libc::SIGKILL);
                }
                if exited {
                    let _ = child.try_wait();
                } else {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
            // Not waitable: nothing to signal (its pid may name nothing of it now); only
            // `Child`'s own status is taken.
            None => {
                let _ = child.try_wait();
            }
        }
        slot.take();
        return true;
    }
}

/// Whether the child `pid` has exited, without reaping it (`waitid` with `WNOWAIT`): an exited
/// leader stays a zombie, holding its pid and so its group id. `None` when it cannot be waited
/// for (already reaped).
#[cfg(unix)]
fn leader_exited(pid: u32) -> Option<bool> {
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let r = unsafe {
        libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT)
    };
    if r != 0 {
        return None;
    }
    Some(unsafe { info.si_pid() } != 0)
}

/// A later killer of an `agy` run being stopped: sends nothing and takes nothing; waits,
/// holding no lock, until the first killer is done (bounded), and says `false` (the first
/// killer's exit stands: a Stop's `Cancelled`, or the watchdog's).
#[cfg(unix)]
fn wait_for_other_stop(pid: u32) -> bool {
    let start = std::time::Instant::now();
    while agy_listed(&AGY_STOPPING, pid) && start.elapsed() < AGY_TERM_GRACE + std::time::Duration::from_secs(2) {
        std::thread::sleep(AGY_STOP_POLL);
    }
    false
}

/// [`kill_runs`] on a thread of its own, returning at once: for a Stop pressed in the app (a
/// sync command, on the main thread), so an `agy` run's TERM grace never holds the window. The
/// run's own thread still reports how it ended (`Cancelled`).
pub(crate) fn kill_runs_later(handles: Vec<KillHandle>) {
    if handles.is_empty() {
        return;
    }
    std::thread::spawn(move || kill_runs(&handles));
}

/// [`kill_run`] on every handle, returning when every kill has: at once, one thread each, when
/// there are several, so stopping many `agy` runs waits out one [`AGY_TERM_GRACE`], not one
/// per run.
pub(crate) fn kill_runs(handles: &[KillHandle]) {
    kill_each(handles, &|h: &KillHandle| {
        kill_run(h);
    });
}

/// `kill` on every handle, at once (one thread each) when there are several; returns when
/// every call has.
pub(crate) fn kill_each(handles: &[KillHandle], kill: &(dyn Fn(&KillHandle) + Sync)) {
    match handles {
        [] => {}
        [one] => kill(one),
        many => std::thread::scope(|s| {
            for h in many {
                s.spawn(move || kill(h));
            }
        }),
    }
}

/// Deletes `agy`'s saved conversation `id` (every run saves one, cli-facts Q5) with
/// `<program> conversations clean --yes <id>`, `program` being the run's own (the `agy` it was
/// started with), bounded by [`AGY_CLEAN_TIMEOUT`]. A failure (`not found` included) is only
/// logged: it never fails the run. Called at the end of [`spawn_stream_core`], on the run's
/// thread, with no lock held.
pub(crate) fn agy_clean_conversation(program: &str, id: &str) {
    if let Err(e) = agy_clean(program, id) {
        eprintln!("mezkaa: could not clean Antigravity conversation {id}: {e}");
    }
}

#[cfg(not(test))]
fn agy_clean(program: &str, id: &str) -> Result<(), String> {
    agy_clean_with(program, id)
}

/// Tests: this thread's stand-in cleaner ([`with_agy_stand_in`]); none set cleans nothing, so
/// no test runs the real `agy`.
#[cfg(test)]
fn agy_clean(program: &str, id: &str) -> Result<(), String> {
    TEST_AGY.with(|t| match t.borrow().as_ref() {
        Some(clean) => clean(program, id),
        None => Ok(()),
    })
}

/// A conversation id from a run's stream that may become the clean's last argument: plain
/// letters, digits, `-`, `_` and `.`, at most 128, never a flag.
fn agy_conversation_id_ok(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.starts_with('-')
        && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// `program conversations clean --yes <id>` through [`run_short`] (the allowlisted command,
/// `agy_guard::skips_guard`), in [`agy_plain_dir`], never a checkout or the temp tree.
fn agy_clean_with(program: &str, id: &str) -> Result<(), String> {
    agy_clean_in(program, id, &agy_plain_dir()?)
}

/// [`agy_clean_with`] in `dir`.
fn agy_clean_in(program: &str, id: &str, dir: &Path) -> Result<(), String> {
    if !agy_conversation_id_ok(id) {
        return Err("not a conversation id".to_string());
    }
    let args: Vec<String> = ["conversations", "clean", "--yes", id].iter().map(|a| a.to_string()).collect();
    let (exit, stdout, stderr) = run_short(program, &args, dir, AGY_CLEAN_TIMEOUT, &[]);
    match exit {
        RunExit::Ok => Ok(()),
        RunExit::TimedOut => Err(format!("no answer in {}s", AGY_CLEAN_TIMEOUT.as_secs())),
        other => {
            let said = [stderr.trim(), stdout.trim()].into_iter().find(|s| !s.is_empty()).unwrap_or("");
            let said: String = said.lines().next_back().unwrap_or("").chars().take(300).collect();
            Err(match other {
                RunExit::SpawnFailed(m) => m,
                _ if said.is_empty() => format!("{other:?}"),
                _ => said,
            })
        }
    }
}

/// The `conversation_id` of an `agy` stream's `init` event (`Some("")` when it has none);
/// `None` for any other line.
fn agy_init_conversation(line: &str) -> Option<String> {
    if !line.contains("\"init\"") {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    if v.get("event").and_then(serde_json::Value::as_str) != Some("init") {
        return None;
    }
    Some(v.get("conversation_id").and_then(serde_json::Value::as_str).unwrap_or("").to_string())
}

/// Whether a run of `engine` counts as an `agy` run for the stop and the clean: `agy` itself
/// or, in tests, a `sh` stand-in on a thread inside [`with_agy_stand_in`].
#[cfg(not(test))]
fn agy_stand_in(_engine: &str) -> bool {
    false
}

#[cfg(test)]
fn agy_stand_in(engine: &str) -> bool {
    engine == "sh" && TEST_AGY.with(|t| t.borrow().is_some())
}

#[cfg(test)]
type TestCleaner = Box<dyn Fn(&str, &str) -> Result<(), String>>;

#[cfg(test)]
thread_local! {
    /// Tests only: while set, a `sh` run started on this thread counts as an `agy` run, and
    /// this is its conversation cleaner.
    static TEST_AGY: std::cell::RefCell<Option<TestCleaner>> = const { std::cell::RefCell::new(None) };
}

/// Tests only: run `f` with every `sh` run on this thread treated as an `agy` run whose
/// conversation is cleaned by `cleaner(program, id)` (never the real `agy`).
#[cfg(test)]
pub(crate) fn with_agy_stand_in<R>(cleaner: impl Fn(&str, &str) -> Result<(), String> + 'static, f: impl FnOnce() -> R) -> R {
    TEST_AGY.with(|t| *t.borrow_mut() = Some(Box::new(cleaner)));
    let r = f();
    TEST_AGY.with(|t| *t.borrow_mut() = None);
    r
}

/// Tests only, for the hand-run live harness (`agy_live.rs`): the real clean
/// (`<program> conversations clean --yes <id>`), given to [`with_agy_stand_in`] so a real `agy`
/// run's conversation is deleted at its end as in the app. No other test passes it.
#[cfg(test)]
pub(crate) fn agy_clean_real(program: &str, id: &str) -> Result<(), String> {
    agy_clean_with(program, id)
}

/// Tests only: `pid` counts as an `agy` child for [`kill_run`] (the run loop's own registration).
#[cfg(test)]
pub(crate) fn register_agy_pid(pid: u32) {
    agy_pids(&AGY_PIDS).insert(pid);
}

/// Tests only: the run loop's removal.
#[cfg(test)]
pub(crate) fn unregister_agy_pid(pid: u32) {
    agy_pids(&AGY_PIDS).remove(&pid);
}

/// Tests only: a stand-in `agy` run that ignores the TERM (its tool child `sleep <marker>` too),
/// so only the grace's SIGKILL ends it. Dropped, it leaves nothing: its pid unlisted, a child
/// still in the handle killed with its group and reaped, a tool child still alive killed.
#[cfg(all(test, unix))]
pub(crate) struct TermIgnoringAgy {
    pub(crate) handle: KillHandle,
    pid: u32,
    tool: i32,
}

#[cfg(all(test, unix))]
impl TermIgnoringAgy {
    pub(crate) fn start(marker: &str) -> TermIgnoringAgy {
        let (handle, pid, first) = agy_stand_in_child(&format!("trap '' TERM; sleep {marker} & echo $!; wait"));
        TermIgnoringAgy { handle, pid, tool: first.parse().expect("the tool child's pid") }
    }

    /// Whether, within `within`, a killer took the child out of the handle and its tool child
    /// is gone.
    pub(crate) fn ended_within(&self, within: std::time::Duration) -> bool {
        let start = std::time::Instant::now();
        while start.elapsed() < within {
            let taken = self.handle.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_none();
            if taken && unsafe { libc::kill(self.tool, 0) } != 0 {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        false
    }
}

#[cfg(all(test, unix))]
impl Drop for TermIgnoringAgy {
    fn drop(&mut self) {
        unregister_agy_pid(self.pid);
        if let Some(mut c) = self.handle.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
            unsafe { libc::killpg(c.id() as libc::pid_t, libc::SIGKILL) };
            let _ = c.kill();
            let _ = c.wait();
        }
        if unsafe { libc::kill(self.tool, 0) } == 0 {
            unsafe { libc::kill(self.tool, libc::SIGKILL) };
        }
    }
}

/// Tests only: a stand-in `agy` child (`sh -c script`) leading its own group as an engine child
/// does, registered as an `agy` pid, its first stdout line read (the script is ready). The
/// handle, its pid and that line.
#[cfg(all(test, unix))]
pub(crate) fn agy_stand_in_child(script: &str) -> (KillHandle, u32, String) {
    use std::os::unix::process::CommandExt;
    let mut child = Command::new("sh")
        .args(["-c", script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .expect("sh");
    let mut first = String::new();
    BufReader::new(child.stdout.take().expect("piped")).read_line(&mut first).expect("ready line");
    let pid = child.id();
    register_agy_pid(pid);
    (Arc::new(Mutex::new(Some(child))), pid, first.trim().to_string())
}

/// Wall-clock ceiling for a single engine invocation. A stage that runs past
/// this is assumed hung and is force-killed — the design's "hard guardrails that
/// auto-halt", so one stuck engine can't freeze the whole pipeline forever.
/// Set to 30 min: real Compose/Figma-parity UI authoring (read design context,
/// edit screens, write the nav flow, self-review) routinely needs well over 10,
/// and a too-short ceiling killed author runs mid-work → perpetual WIP-unfinished.
pub const ENGINE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1800);

/// `$HOME` for `agy`'s deny reads; `/` when unset, so they resolve to nothing instead of panicking.
pub fn agy_home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

/// The tail every `agy` argv ends with: `[--model <m>] -p <prompt>`.
fn agy_tail_args(model: &str, prompt: &str) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    if !model.is_empty() {
        a.push("--model".into());
        a.push(model.into());
    }
    a.push("-p".into());
    a.push(prompt.into());
    a
}

/// A closed read-only `agy` run on the `mezkaa-reader` agent: the argv of every read-only
/// builder. A screenshot's path is already in the prompt (`orchestrator::shots_block`).
fn agy_reader_args(model: &str, prompt: &str) -> Vec<String> {
    let mut a: Vec<String> = vec![
        "--output-format".into(),
        "stream-json".into(),
        "--agent".into(),
        crate::sandbox::AGY_READER.into(),
        "--settings".into(),
        crate::sandbox::agy_reader_settings_json(&agy_home()),
    ];
    a.extend(agy_tail_args(model, prompt));
    a
}

/// Mohawer's conversational turn on `agy`: the `mezkaa-chat` agent (`read_file` and the shell)
/// with [`crate::sandbox::agy_chat_settings_json`], which allows no write, so its shell changes
/// nothing; `agy`'s own box keeps it offline. No folder flag: it runs in the first component.
fn agy_chat_args(model: &str, prompt: &str) -> Vec<String> {
    let mut a: Vec<String> = vec![
        "--output-format".into(),
        "stream-json".into(),
        "--agent".into(),
        crate::sandbox::AGY_CHAT.into(),
        "--settings".into(),
        crate::sandbox::agy_chat_settings_json(&agy_home()),
    ];
    a.extend(agy_tail_args(model, prompt));
    a
}

/// An `agy` author or fix run on the `mezkaa-worker` agent; the settings are the policy's.
fn agy_worker_args(model: &str, prompt: &str, policy: &crate::sandbox::WorkerPolicy) -> Result<Vec<String>, String> {
    let settings = crate::sandbox::agy_worker_settings_json(policy, &agy_home(), policy.agy_mcp_allow.as_deref())?;
    let mut a: Vec<String> = vec![
        "--output-format".into(),
        "stream-json".into(),
        "--agent".into(),
        crate::sandbox::AGY_WORKER.into(),
        "--settings".into(),
        settings,
    ];
    a.extend(agy_tail_args(model, prompt));
    Ok(a)
}

/// Build the argv for a headless engine invocation. The model flag is omitted
/// when `model` is empty (engine default). NOTE: exact CLI flags should be
/// verified against the installed CLI versions; the shape is centralized here.
pub fn engine_argv(engine: &str, model: &str, prompt: &str) -> Result<Vec<String>, String> {
    if !KNOWN_ENGINES.contains(&engine) {
        return Err(format!("unknown engine: {engine}"));
    }
    let mut args: Vec<String> = match engine {
        // `--skip-git-repo-check` lets `codex exec` run in a dir that isn't a
        // trusted git repo (a temp-dir auth probe, or a non-git component) instead
        // of refusing; a no-op in real git-repo components.
        "codex" => vec!["exec".into(), "--skip-git-repo-check".into(), prompt.into()],
        "agy" => return Ok(agy_tail_args(model, prompt)),
        // claude takes `-p <prompt>` for headless/print mode.
        _ => vec!["-p".into(), prompt.into()],
    };
    if !model.is_empty() {
        args.push("--model".into());
        args.push(model.into());
    }
    Ok(args)
}

/// Build the argv for a *story agent run* — headless AND allowed to edit files
/// autonomously (the run happens in an isolated git worktree; the human gate is
/// the PR). This differs from [`engine_argv`] (read-oriented brief generation):
/// - claude: `stream-json` output so progress is streamable, `--verbose` (required
///   with `-p` + stream-json), `--dangerously-skip-permissions` so edits/tools
///   run without an interactive prompt, the generated `--settings`
///   ([`crate::sandbox::claude_settings_json`]): the deny list plus the Bash
///   sandbox confined to `policy`, and `--setting-sources user`, so none of
///   the worktree's own settings files load.
/// - codex: `--json` (JSONL events on stdout), the `workspace-write` sandbox
///   whose writable roots are `policy`'s, with network on (a worker's own
///   builds fetch dependencies) ([`crate::sandbox::codex_sandbox_args`]), and
///   the `never` approval policy, so it applies edits without prompting, plus
///   `--skip-git-repo-check` like the brief path. codex-cli 0.163 rejects the
///   old `--full-auto` shorthand (exit 2).
///
/// `subagent` (claude only) adds `--agent <name>`.
/// `images` (codex only) are pictures attached to the prompt: see
/// [`codex_images`]. Every other engine ignores them.
/// The prompt is always the trailing positional so preceding flags parse cleanly.
pub fn agent_argv(
    engine: &str,
    model: &str,
    prompt: &str,
    policy: &crate::sandbox::WorkerPolicy,
    subagent: Option<&str>,
    images: &[String],
) -> Result<Vec<String>, String> {
    if !KNOWN_ENGINES.contains(&engine) {
        return Err(format!("unknown engine: {engine}"));
    }
    let mut args: Vec<String> = match engine {
        // The settings' deny list backs up `worker_env`: the worker may not push
        // or use gh even if a credential slipped through. `--settings` takes one
        // value, so the JSON is its own argv element. Only the user's settings
        // files load (`--setting-sources user`, two elements): a worktree's
        // `.claude/settings.json` or `settings.local.json`, which a ticket's
        // branch could plant, never reaches the worker (I2); `--settings` is a
        // flag setting and still applies.
        "claude" => vec![
            "-p".into(),
            "--output-format".into(),
            "stream-json".into(),
            "--verbose".into(),
            "--dangerously-skip-permissions".into(),
            "--settings".into(),
            crate::sandbox::claude_settings_json(policy),
            "--setting-sources".into(),
            "user".into(),
        ],
        // `approval_policy` is a TOML value, so its string is quoted; argv has no
        // shell to strip the quotes.
        "codex" => {
            let mut a: Vec<String> = vec!["exec".into(), "--json".into(), "--skip-git-repo-check".into()];
            a.extend(crate::sandbox::codex_sandbox_args(policy));
            a.extend(["-c".into(), "approval_policy=\"never\"".into()]);
            a
        }
        "agy" => return agy_worker_args(model, prompt, policy),
        _ => vec!["-p".into()],
    };
    if !model.is_empty() {
        args.push("--model".into());
        args.push(model.into());
    }
    // `--agent <name>` runs the main thread as that subagent definition (claude
    // only; codex has none).
    if let (Some(name), "claude") = (subagent, engine) {
        args.push("--agent".into());
        args.push(name.into());
    }
    codex_images(engine, images, &mut args);
    args.push(prompt.into());
    Ok(args)
}

/// Codex's pictures, pushed right before the prompt: `-i <file>` per picture,
/// in order, then `--`. `-i` takes any number of values, so without the `--`
/// it would take the prompt for one more picture (checked with codex-cli
/// 0.166: it then reads stdin for a prompt, finds none, and exits 1). No
/// pictures, or another engine: nothing is pushed, so such an argv is what it
/// was before pictures existed.
fn codex_images(engine: &str, images: &[String], args: &mut Vec<String>) {
    if engine != "codex" || images.is_empty() {
        return;
    }
    for file in images {
        args.push("-i".into());
        args.push(file.clone());
    }
    args.push("--".into());
}

/// The closed tool set of every read-only Claude run: `--tools` makes `Read`, `Glob` and `Grep`
/// the run's whole tool set, the roadmap settings deny every other route, and no MCP server
/// loads. `--allowedTools` alone restricts nothing (the CLI facts files named in
/// `docs/superpowers/specs/2026-12-07-readonly-claude-runs-closed-design.md`), so both flags and
/// the strict empty MCP config go together. Every value uses the `=` form: `--tools`,
/// `--allowedTools` and `--mcp-config` are variadic and a space form swallows the trailing
/// prompt. No settings file loads, the project's or the user's (`--setting-sources` with an empty
/// value, its own argument): a run in a ticket's worktree would otherwise run a worker-written
/// `.claude/settings.json`'s `apiKeyHelper` and apply its `env`, which `disableAllHooks` does
/// not stop (probed on claude 2.1.341:
/// `.superpowers/sdd/2026-12-10-reviews-in-worktree/cli-facts-claude-project-settings.md`).
/// `--settings` above still applies. Eight elements (`--settings` and its JSON are two, and
/// `--setting-sources` and its empty value two more).
fn claude_closed_read_flags() -> Vec<String> {
    let s = |x: &str| x.to_string();
    vec![
        s("--settings"),
        crate::sandbox::claude_roadmap_settings_json(),
        s("--tools=Read,Glob,Grep"),
        s("--allowedTools=Read,Glob,Grep"),
        s("--strict-mcp-config"),
        s(r#"--mcp-config={"mcpServers":{}}"#),
        // The empty value is its own argument.
        s("--setting-sources"),
        s(""),
    ]
}

/// Build argv for a *review run* (also the Judge, the plan calls, Munazir, visual QC and the
/// navigation decision): headless, streams a transcript, but MUST NOT edit files. claude gets
/// no `--dangerously-skip-permissions` and the closed tool set
/// ([`claude_closed_read_flags`]: `Read`, `Glob`, `Grep`, no MCP); it opens a screenshot by
/// path through `Read`. codex runs in the `read-only` sandbox. A read-only run has no per-run
/// grants, so unlike [`agent_argv`] it takes no `WorkerPolicy`. The reviewer reads the diff and
/// prints a verdict; Rust parses it.
pub fn review_argv(engine: &str, model: &str, prompt: &str) -> Result<Vec<String>, String> {
    review_argv_with_images(engine, model, prompt, &[])
}

/// As `review_argv`, with `images` attached to the prompt for codex ([`codex_images`]); other
/// engines ignore them (claude reads a picture by path).
pub fn review_argv_with_images(engine: &str, model: &str, prompt: &str, images: &[String]) -> Result<Vec<String>, String> {
    if !KNOWN_ENGINES.contains(&engine) {
        return Err(format!("unknown engine: {engine}"));
    }
    let mut args: Vec<String> = match engine {
        "claude" => {
            let mut a: Vec<String> = ["-p", "--output-format", "stream-json", "--verbose"].iter().map(|x| x.to_string()).collect();
            a.extend(claude_closed_read_flags());
            a
        }
        "codex" => vec![
            "exec".into(),
            "--json".into(),
            "--skip-git-repo-check".into(),
            "--sandbox".into(),
            "read-only".into(),
        ],
        "agy" => return Ok(agy_reader_args(model, prompt)),
        _ => vec!["-p".into()],
    };
    if !model.is_empty() {
        args.push("--model".into());
        args.push(model.into());
    }
    codex_images(engine, images, &mut args);
    args.push(prompt.into());
    Ok(args)
}

/// What Mohawer's chat turn may reach.
/// - `Shell`: a shell held read-only and offline by the engine's own box. `roots` are the read
///   roots (the components, Mezkaa's app data, its source checkout), absolute; `scratch` is the
///   turn's one write folder.
/// - `Closed`: the closed read-only run with no shell (the idea brief's writing run, the web
///   follow-up turn): Claude's and agy's argv as before the shell came, byte for byte; Codex's
///   with its shell tool switched off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatReach {
    Shell { roots: Vec<String>, scratch: PathBuf },
    Closed,
}

/// Mohawer's chat turn on Claude with a shell in a box, in place of [`claude_closed_read_flags`]:
/// `Read`, `Glob`, `Grep` and `Bash` are the whole tool set, no MCP server loads, and the
/// settings ([`crate::sandbox::claude_chat_settings_json`]) hold Bash in Claude's sandbox: no
/// write but `scratch`, no network, no edit of any root. The one read-only run with `Bash`
/// (source test `only_chat_flags_give_bash_to_a_read_only_run`). Every value uses the `=` form
/// (variadic flags). Never `--dangerously-skip-permissions`: sandboxed Bash needs no prompt.
/// None of the user's settings files (their hooks, plugins, sandbox and permission keys, such as
/// an `allowAppleEvents: true`), skills or slash commands load: `--setting-sources` with an empty
/// value and `--disable-slash-commands`, as [`research_argv`] (third probe, claude 2.1.341:
/// sign-in, Bash and git still work, and `open` is refused). [`chat_env`] keeps CLAUDE.md and
/// auto memory out.
fn claude_chat_flags(roots: &[String], scratch: &Path) -> Vec<String> {
    let s = |x: &str| x.to_string();
    vec![
        s("--settings"),
        crate::sandbox::claude_chat_settings_json(roots, scratch),
        s("--tools=Read,Glob,Grep,Bash"),
        s("--allowedTools=Read,Glob,Grep,Bash"),
        s("--strict-mcp-config"),
        s(r#"--mcp-config={"mcpServers":{}}"#),
        // The empty value is its own argument.
        s("--setting-sources"),
        s(""),
        s("--disable-slash-commands"),
    ]
}

/// Build the argv for a chat run with Mohawer.
/// - `ChatReach::Closed`: a review run (read-only and closed, see [`review_argv_with_images`])
///   that may read, list and search files.
///   - claude: the closed set, plus `--include-partial-messages` (the reply streams as text
///     deltas), `--no-session-persistence`, and one `--add-dir=<dir>` per further component.
///     `--add-dir` is variadic like `--allowedTools`, so only the `=` form leaves the prompt as
///     the trailing positional (measured: the space form swallows the prompt).
///   - codex: the `read-only` sandbox with its shell switched off (`--disable shell_tool`,
///     probed on codex-cli 0.166 as in [`research_argv`]); `add_dirs` is ignored.
///   - `agy`: the closed reader run ([`agy_reader_args`]).
/// - `ChatReach::Shell`: on claude, [`claude_chat_flags`] in place of the closed set, the same
///   chat flags, and one `--add-dir=<root>` per read root; `add_dirs` is ignored, since only a
///   root carries the Edit denies that keep `--add-dir` from opening it to Bash writes. A root
///   [`crate::sandbox::chat_root_ok`] refuses (relative, `/`, `//x`, a `.` or `..` part) is
///   refused. Codex keeps the review run's argv (its shell is held by its `read-only` sandbox). `agy` gets
///   the `mezkaa-chat` agent ([`agy_chat_args`]); the roots and scratch reach no flag.
/// - Anything else: `Err`, it cannot answer in Chat.
pub fn chat_argv(engine: &str, prompt: &str, add_dirs: &[String], reach: &ChatReach) -> Result<Vec<String>, String> {
    match (engine, reach) {
        ("claude", ChatReach::Closed) => {
            let mut args = review_argv("claude", "", prompt)?;
            let prompt = args.pop().unwrap_or_default();
            args.push("--include-partial-messages".into());
            args.push("--no-session-persistence".into());
            args.extend(add_dirs.iter().map(|d| format!("--add-dir={d}")));
            args.push(prompt);
            Ok(args)
        }
        ("claude", ChatReach::Shell { roots, scratch }) => {
            if let Some(bad) = roots.iter().find(|r| !crate::sandbox::chat_root_ok(r)) {
                return Err(format!("A chat read root must be an absolute folder: {bad}"));
            }
            let mut args: Vec<String> = ["-p", "--output-format", "stream-json", "--verbose"].iter().map(|x| x.to_string()).collect();
            args.extend(claude_chat_flags(roots, scratch));
            args.push("--include-partial-messages".into());
            args.push("--no-session-persistence".into());
            args.extend(roots.iter().map(|r| format!("--add-dir={}", r.trim_end_matches('/'))));
            args.push(prompt.into());
            Ok(args)
        }
        ("codex", ChatReach::Shell { .. }) => review_argv("codex", "", prompt),
        ("codex", ChatReach::Closed) => {
            let mut args = review_argv("codex", "", prompt)?;
            let prompt = args.pop().unwrap_or_default();
            args.extend(["--disable".to_string(), "shell_tool".to_string(), prompt]);
            Ok(args)
        }
        ("agy", ChatReach::Shell { .. }) => Ok(agy_chat_args("", prompt)),
        ("agy", ChatReach::Closed) => Ok(agy_reader_args("", prompt)),
        _ => Err(format!("{engine} cannot answer in Chat.")),
    }
}

/// A roadmap run: a read-only run that may read, list and search files and reaches neither
/// the web nor an MCP server. On Claude, `--tools` makes those three the run's whole tool set;
/// `--allowedTools` alone restricts nothing (CLI facts). `codex_servers` are the names Codex
/// lists for the run's folder (`codex_mcp_names`), each switched off for the run. `agy` runs the closed
/// reader ([`agy_reader_args`]); unknown engines: `Err`.
pub fn roadmap_argv(engine: &str, prompt: &str, codex_servers: &[String]) -> Result<Vec<String>, String> {
    let s = |x: &str| x.to_string();
    match engine {
        "claude" => {
            let mut a: Vec<String> = vec![s("-p"), s("--output-format"), s("stream-json"), s("--verbose")];
            a.extend(claude_closed_read_flags());
            a.push(s("--no-session-persistence"));
            a.push(s(prompt));
            Ok(a)
        }
        "codex" => {
            let mut a: Vec<String> = ["exec", "--json", "--skip-git-repo-check", "--sandbox", "read-only"].iter().map(|x| s(x)).collect();
            a.extend(codex_guard_args(CodexGuard::ReadOnly, codex_servers)?);
            a.push(s(prompt));
            Ok(a)
        }
        "agy" => Ok(agy_reader_args("", prompt)),
        _ => Err(format!("{engine} cannot study a project.")),
    }
}

/// The refusal of a rival research run on an engine that cannot make one.
pub const NO_RESEARCH_ENGINE: &str = "Rival research needs Claude, Codex or Antigravity as Bahes.";

/// A rival research run on Bahes's `engine`: the web and nothing else. It is the only builder
/// that names a web tool or Codex's live search.
/// - Claude: `--tools` makes `WebSearch` and `WebFetch` the run's whole tool set
///   (`--allowedTools` alone restricts nothing), the settings deny every other route, and no
///   MCP server, setting, skill or slash command loads.
/// - Codex (probed on codex-cli 0.166.0, `.superpowers/sdd/2026-12-07-bahes-naqed/cli-facts-codex-research.md`):
///   the read-only sandbox, none of the user's config (`--ignore-user-config`: no MCP server, no
///   hook trust), live web search on, and apps, plugins, the shell, `view_image` and hooks off.
///   Never `--disable code_mode_host`: it carries the search itself. No `mcp_servers.*` switch
///   either: under `--ignore-user-config` one makes `codex exec` fail.
/// - `agy`: the `mezkaa-web` agent with its web-only settings .
/// - Any other engine: `Err(NO_RESEARCH_ENGINE)`.
pub fn research_argv(engine: &str, prompt: &str) -> Result<Vec<String>, String> {
    let s = |x: &str| x.to_string();
    match engine {
        "claude" => Ok(vec![
            s("-p"),
            s("--output-format"),
            s("stream-json"),
            s("--verbose"),
            s("--settings"),
            crate::sandbox::claude_research_settings_json(),
            s("--tools=WebSearch,WebFetch"),
            s("--allowedTools=WebSearch,WebFetch"),
            s("--no-session-persistence"),
            s("--strict-mcp-config"),
            // The `=` form: `--mcp-config` is variadic and would swallow the prompt.
            s(r#"--mcp-config={"mcpServers":{}}"#),
            // None of the user's settings files, skills or slash commands; `--settings` above still
            // applies. The empty value is its own argument.
            s("--setting-sources"),
            s(""),
            s("--disable-slash-commands"),
            s(prompt),
        ]),
        "codex" => {
            let mut a: Vec<String> = [
                "exec",
                "--json",
                "--skip-git-repo-check",
                "--sandbox",
                "read-only",
                "--ignore-user-config",
                "-c",
                "web_search=\"live\"",
                "--disable",
                "apps",
                "--disable",
                "plugins",
                "--disable",
                "shell_tool",
                "--disable",
                "view_image",
                "--disable",
                "hooks",
            ]
            .iter()
            .map(|x| s(x))
            .collect();
            a.push(s(prompt));
            Ok(a)
        }
        "agy" => {
            let mut a: Vec<String> = vec![
                s("--output-format"),
                s("stream-json"),
                s("--agent"),
                s(crate::sandbox::AGY_WEB),
                s("--settings"),
                crate::sandbox::agy_web_settings_json(),
            ];
            a.extend(agy_tail_args("", prompt));
            Ok(a)
        }
        _ => Err(NO_RESEARCH_ENGINE.into()),
    }
}

/// The env the research run's child gets on top of the worker env: no CLAUDE.md and no auto
/// memory. `research_engine_run` passes it, and [`chat_env`] gives a Claude chat run the same;
/// every other run gets none.
pub const RESEARCH_ENV: &[(&str, &str)] = &[("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "1"), ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1")];

/// The argv of `codex mcp list --json --disable apps --disable plugins`, plus
/// `-c mcp_servers.<name>.enabled=false` for every name of `off` (the same name rule as `roadmap_argv`).
pub fn codex_mcp_list_argv(off: &[String]) -> Result<Vec<String>, String> {
    check_server_names(off)?;
    let mut a: Vec<String> = ["mcp", "list", "--json", "--disable", "apps", "--disable", "plugins"].iter().map(|x| x.to_string()).collect();
    for n in off {
        a.push("-c".into());
        a.push(format!("mcp_servers.{n}.enabled=false"));
    }
    Ok(a)
}

fn read_mcp_listing(list_json: &str) -> Result<Vec<serde_json::Value>, String> {
    let bad = |why: &str| format!("Codex's list of MCP servers could not be read: {why}");
    let v: serde_json::Value = serde_json::from_str(list_json.trim()).map_err(|e| bad(&e.to_string()))?;
    let rows = v.as_array().ok_or_else(|| bad("it is not a list"))?;
    if rows.iter().any(|r| r.get("name").and_then(|n| n.as_str()).is_none()) {
        return Err(bad("a server has no name"));
    }
    Ok(rows.clone())
}

/// Every `name` of the listing's JSON array, in its order. `Err` for a text that is not that array.
pub fn codex_mcp_names(list_json: &str) -> Result<Vec<String>, String> {
    let mut names: Vec<String> = Vec::new();
    for r in read_mcp_listing(list_json)? {
        let n = r["name"].as_str().unwrap_or_default().to_string();
        if !names.contains(&n) {
            names.push(n);
        }
    }
    Ok(names)
}

/// `Ok` when every row of the listing has `enabled: false`; else `Err` naming the rows still enabled.
pub fn codex_mcp_all_off(list_json: &str) -> Result<(), String> {
    let rows = read_mcp_listing(list_json)?;
    let on: Vec<String> = rows
        .iter()
        .filter(|r| r.get("enabled").and_then(|e| e.as_bool()) != Some(false))
        .map(|r| r["name"].as_str().unwrap_or_default().to_string())
        .collect();
    if on.is_empty() {
        Ok(())
    } else {
        Err(format!("still enabled: {}", on.join(", ")))
    }
}

/// The names of the listing's rows with `enabled: true`, in its order.
pub fn codex_mcp_enabled_names(list_json: &str) -> Result<Vec<String>, String> {
    let mut on: Vec<String> = Vec::new();
    for r in read_mcp_listing(list_json)? {
        let n = r["name"].as_str().unwrap_or_default().to_string();
        if r.get("enabled").and_then(|e| e.as_bool()) == Some(true) && !on.contains(&n) {
            on.push(n);
        }
    }
    Ok(on)
}

/// `Ok` when every row of the listing not in `kept` has `enabled: false` and every name of
/// `kept` is listed with `enabled: true`; else `Err` naming the rows still enabled, then the
/// kept servers that are not on.
pub fn codex_mcp_off_but(list_json: &str, kept: &[String]) -> Result<(), String> {
    let rows = read_mcp_listing(list_json)?;
    let name = |r: &serde_json::Value| r["name"].as_str().unwrap_or_default().to_string();
    let on: Vec<String> = rows
        .iter()
        .filter(|r| !kept.contains(&name(r)) && r.get("enabled").and_then(|e| e.as_bool()) != Some(false))
        .map(name)
        .collect();
    let lost: Vec<String> = kept
        .iter()
        .filter(|k| !rows.iter().any(|r| &name(r) == *k && r.get("enabled").and_then(|e| e.as_bool()) == Some(true)))
        .cloned()
        .collect();
    let mut why: Vec<String> = Vec::new();
    if !on.is_empty() {
        why.push(format!("still enabled: {}", on.join(", ")));
    }
    if !lost.is_empty() {
        why.push(format!("design servers not on: {}", lost.join(", ")));
    }
    if why.is_empty() {
        Ok(())
    } else {
        Err(why.join("; "))
    }
}

/// The start of every refusal of a Codex run whose MCP servers are not all off.
pub const MCP_NOT_OFF: &str = "Codex's MCP servers could not be switched off for this run: ";
pub const MCP_NO_ANSWER: &str = "the listing did not answer";
/// The longest a `codex mcp list` may take (measured: under a second, no model call).
pub const MCP_LIST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
/// The most characters of a listing's own words in a refusal.
pub const MCP_WORDS_MAX: usize = 200;

/// One `codex mcp list`: how it ended, its stdout and its stderr.
pub struct McpListing {
    pub exit: RunExit,
    pub stdout: String,
    pub stderr: String,
}

/// A listing's stdout, or why it gave none: the first line of its stderr, or of its start's
/// failure, cut to `MCP_WORDS_MAX`.
pub fn mcp_listed(l: McpListing) -> Result<String, String> {
    let first = |t: &str| t.lines().map(str::trim).find(|x| !x.is_empty()).map(|x| crate::roadmap::clean(x, MCP_WORDS_MAX));
    match l.exit {
        RunExit::Ok => Ok(l.stdout),
        RunExit::TimedOut => Err(MCP_NO_ANSWER.into()),
        RunExit::SpawnFailed(e) => Err(first(&e).unwrap_or_else(|| "the listing could not start".into())),
        _ => Err(first(&l.stderr).unwrap_or_else(|| "the listing ended with an error".into())),
    }
}

/// The MCP servers Codex has for `cwd`, each switched off, proven by a second listing. `list`
/// runs `codex mcp list` in `cwd` twice: once for the names, once more with each switched off;
/// that second listing is the authority and every row of it must be off. `Err` (every message
/// starting with `MCP_NOT_OFF`) when a listing fails or does not read, a name cannot be put in
/// a switch, or a server is still on.
pub fn codex_mcp_gate(cwd: &Path, list: &dyn Fn(&[String], &Path) -> McpListing) -> Result<Vec<String>, String> {
    let fail = |why: String| format!("{MCP_NOT_OFF}{why}");
    let listed = mcp_listed(list(&codex_mcp_list_argv(&[]).map_err(fail)?, cwd)).map_err(fail)?;
    let names = codex_mcp_names(&listed).map_err(fail)?;
    let check = mcp_listed(list(&codex_mcp_list_argv(&names).map_err(fail)?, cwd)).map_err(fail)?;
    codex_mcp_all_off(&check).map_err(fail)?;
    Ok(names)
}

/// The gate of a Codex worker on a design ticket (ruling R1, path A): the MCP servers Codex has
/// for `cwd` with apps and plugins off, each one switched off but those `keep` accepts that the
/// first listing shows on, proven by a second listing in which every server not kept is off and
/// every kept one is on. Returns the listed names and the kept ones. A plugin's or an app's
/// server is never listed with apps and plugins off, so it is never named in a switch (that
/// makes Codex fail) and never kept. `Err` (each starting with `MCP_NOT_OFF`) as `codex_mcp_gate`,
/// and for a kept server that is not on in the second listing.
pub fn codex_mcp_gate_keeping(
    cwd: &Path,
    list: &dyn Fn(&[String], &Path) -> McpListing,
    keep: &dyn Fn(&str) -> bool,
) -> Result<(Vec<String>, Vec<String>), String> {
    let fail = |why: String| format!("{MCP_NOT_OFF}{why}");
    let listed = mcp_listed(list(&codex_mcp_list_argv(&[]).map_err(fail)?, cwd)).map_err(fail)?;
    let names = codex_mcp_names(&listed).map_err(fail)?;
    let on = codex_mcp_enabled_names(&listed).map_err(fail)?;
    let kept: Vec<String> = names.iter().filter(|n| on.contains(n) && keep(n)).cloned().collect();
    let off: Vec<String> = names.iter().filter(|n| !kept.contains(n)).cloned().collect();
    let check = mcp_listed(list(&codex_mcp_list_argv(&off).map_err(fail)?, cwd)).map_err(fail)?;
    codex_mcp_off_but(&check, &kept).map_err(fail)?;
    Ok((names, kept))
}

/// What a guarded Codex run may reach: `ReadOnly` reaches no web search either; `Worker` keeps it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CodexGuard {
    ReadOnly,
    Worker,
}

/// The flags of a guarded Codex run: web search off (`ReadOnly` only), apps, plugins and hooks off,
/// and each of `servers` off by name. `Err` for a name that cannot be switched off. Hooks are off
/// because a worktree of a trusted repo loads its project `.codex/` (probed on codex-cli 0.166.0:
/// `.superpowers/sdd/2026-12-10-reviews-in-worktree/cli-facts-codex-worktree.md`).
pub fn codex_guard_args(kind: CodexGuard, servers: &[String]) -> Result<Vec<String>, String> {
    check_server_names(servers)?;
    let mut a: Vec<String> = Vec::new();
    if kind == CodexGuard::ReadOnly {
        a.extend(["-c", "web_search=\"disabled\""].iter().map(|x| x.to_string()));
    }
    a.extend(["--disable", "apps", "--disable", "plugins", "--disable", "hooks"].iter().map(|x| x.to_string()));
    for n in servers {
        a.push("-c".into());
        a.push(format!("mcp_servers.{n}.enabled=false"));
    }
    Ok(a)
}

/// `codex_guard_args` with every name of `keep` left out of the switches: apps, plugins and hooks off
/// (path A), each of `servers` not kept off by name. A kept name is never put in a switch.
pub fn codex_guard_args_keeping(kind: CodexGuard, servers: &[String], keep: &[String]) -> Result<Vec<String>, String> {
    let off: Vec<String> = servers.iter().filter(|n| !keep.contains(n)).cloned().collect();
    codex_guard_args(kind, &off)
}

/// `guard` put right after `exec` (before every picture and the prompt). `Err` unless the argv starts with `exec`.
pub fn guard_codex_argv(args: Vec<String>, guard: Vec<String>) -> Result<Vec<String>, String> {
    if args.first().map(String::as_str) != Some("exec") {
        return Err("Codex's run could not be guarded: it does not start with exec".into());
    }
    let mut out = Vec::with_capacity(args.len() + guard.len());
    out.push(args[0].clone());
    out.extend(guard);
    out.extend(args.into_iter().skip(1));
    Ok(out)
}

/// The gate, then the guard's flags, then their insertion into `args`.
pub fn codex_guarded_with(
    kind: CodexGuard,
    args: Vec<String>,
    cwd: &Path,
    list: &dyn Fn(&[String], &Path) -> McpListing,
) -> Result<Vec<String>, String> {
    let servers = codex_mcp_gate(cwd, list)?;
    guard_codex_argv(args, codex_guard_args(kind, &servers)?)
}

/// `codex_guarded_with` on the live `codex mcp list`.
pub fn codex_guarded(kind: CodexGuard, args: Vec<String>, cwd: &Path, env_pass: &[String]) -> Result<Vec<String>, String> {
    let list = |argv: &[String], dir: &Path| {
        let (exit, stdout, stderr) = run_short("codex", argv, dir, MCP_LIST_TIMEOUT, env_pass);
        McpListing { exit, stdout, stderr }
    };
    codex_guarded_with(kind, args, cwd, &list)
}

/// Why a Codex worker did not start (I2): the park reason, word for word.
pub const CODEX_PROJECT_CONFIG: &str = "the worktree holds .codex/config.toml, which Codex would load; review it by hand";

/// The check before every Codex worker (author, fix, repair, card run), ahead of the MCP gate's
/// `codex mcp list` and the run itself: `Err(CODEX_PROJECT_CONFIG)` when anything sits at
/// `<cwd>/.codex/config.toml` (a file, a folder or a link, followed or not). A trusted worktree's
/// project config loads into the run (its `shell_environment_policy` was seen to), and no
/// Codex switch drops it while keeping the user's config: `--ignore-user-config` drops both,
/// sign-in trust included (probed on codex-cli 0.166.0:
/// `.superpowers/sdd/2026-12-10-open-issues-fixes/cli-facts-worker-settings.md`). The exact path
/// is checked, so the file system decides case as Codex's own open does. The folders above `cwd`
/// are not checked: a worktree holds its own `.git`, and Codex's project root is found by
/// `project_root_markers` (`.git` by default, read from the 0.166.0 binary's strings; whether
/// Codex reads a parent's `.codex/` was not probed).
pub fn codex_worker_gate(cwd: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(cwd.join(".codex").join("config.toml")) {
        Ok(_) => Err(CODEX_PROJECT_CONFIG.to_string()),
        Err(_) => Ok(()),
    }
}

/// The same check before a Codex read-only run (a review, the Judge, Munazir, a consult) whose
/// folder is a Mezkaa worktree: `cwd` lies under a `.mezkaa/wt/` (a ticket's worktree, or a
/// component's worktree in a multi-component run folder), where the ticket's branch could have
/// planted the config. A run anywhere else (a component root, the plan calls' folder, an empty
/// folder of the app's) is not checked: a component root is the user's own checkout. Called ahead
/// of the MCP gate's `codex mcp list`, which would load that config too.
pub fn codex_read_only_gate(cwd: &Path) -> Result<(), String> {
    if in_mezkaa_worktree(cwd) {
        codex_worker_gate(cwd)
    } else {
        Ok(())
    }
}

/// Does `dir` lie under a `.mezkaa/wt/` folder (Mezkaa's worktrees, `orchestrator::story_worktree`
/// and `git::run_dir_worktrees`)?
fn in_mezkaa_worktree(dir: &Path) -> bool {
    dir.ancestors().skip(1).any(|d| {
        d.file_name().is_some_and(|n| n == "wt")
            && d.parent().and_then(Path::file_name).is_some_and(|n| n == ".mezkaa")
    })
}

/// The design ticket's gate (`codex_mcp_gate_keeping`), then the guard's flags keeping the kept
/// servers on, then their insertion into `args`.
pub fn codex_guarded_keeping_with(
    kind: CodexGuard,
    args: Vec<String>,
    cwd: &Path,
    list: &dyn Fn(&[String], &Path) -> McpListing,
    keep: &dyn Fn(&str) -> bool,
) -> Result<Vec<String>, String> {
    let (servers, kept) = codex_mcp_gate_keeping(cwd, list, keep)?;
    guard_codex_argv(args, codex_guard_args_keeping(kind, &servers, &kept)?)
}

/// `codex_guarded_keeping_with` on the live `codex mcp list`: a Codex worker on a design ticket,
/// `keep` the user's design servers of Codex (`design_servers::is_design`).
pub fn codex_guarded_keeping(
    kind: CodexGuard,
    args: Vec<String>,
    cwd: &Path,
    env_pass: &[String],
    keep: &dyn Fn(&str) -> bool,
) -> Result<Vec<String>, String> {
    let list = |argv: &[String], dir: &Path| {
        let (exit, stdout, stderr) = run_short("codex", argv, dir, MCP_LIST_TIMEOUT, env_pass);
        McpListing { exit, stdout, stderr }
    };
    codex_guarded_keeping_with(kind, args, cwd, &list, keep)
}

/// A server name Mezkaa can put in `-c mcp_servers.<name>.enabled=false` without it carrying a
/// second config value: ASCII letters, digits, `_` and `-` only.
fn check_server_names(names: &[String]) -> Result<(), String> {
    match names.iter().find(|n| n.is_empty() || !n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')) {
        Some(bad) => Err(format!("Codex has an MCP server Mezkaa cannot switch off for this run: {bad}")),
        None => Ok(()),
    }
}

/// Turn one `codex exec --json` event into a readable transcript line, or `None`
/// to drop it. A command shows once, when it starts, so a long build is visible
/// while it runs; messages, edits and errors show when they complete.
fn format_codex_event(line: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    let kind = v.get("type")?.as_str()?;
    if kind == "error" {
        return Some(format!("✗ {}", v.get("message")?.as_str()?));
    }
    let item = v.get("item")?;
    let s = |k: &str| item.get(k).and_then(|x| x.as_str());
    match (kind, item.get("type")?.as_str()?) {
        ("item.completed", "agent_message") => {
            let t = s("text")?.trim();
            (!t.is_empty()).then(|| t.to_string())
        }
        ("item.started", "command_execution") => {
            Some(format!("› Bash {}", s("command")?.chars().take(120).collect::<String>()))
        }
        ("item.completed", "file_change") => {
            let paths: Vec<&str> = item
                .get("changes")?
                .as_array()?
                .iter()
                .filter_map(|c| c.get("path").and_then(|p| p.as_str()))
                .collect();
            Some(format!("› Edit {}", paths.join(", ")))
        }
        ("item.completed", "error") => Some(format!("✗ {}", s("message")?)),
        ("item.completed", "web_search") => codex_web_summary(item),
        _ => None,
    }
}

/// Feed an `agy` run's captured stderr, line by line, to the signals' `AGY_ERROR:` reader.
/// Only the two observed-run paths (`run_observed_env_core`, `run_chat_core`) have the
/// captured stderr and call this; the short plain paths (`spawn_and_stream*`, `run_short*`)
/// observe nothing and are left as they are.
fn feed_agy_stderr(signals: &Arc<Mutex<StreamSignals>>, captured: &str) {
    if let Ok(mut s) = signals.lock() {
        for line in captured.lines() {
            s.observe_agy_stderr(line);
        }
    }
}

/// The first line of `text`, trimmed.
fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or("").trim()
}

/// Turn one `agy -p --output-format stream-json` tool event into a transcript line:
/// `"→ <tool> <short param>"` when a tool step starts and `"✗ <tool>: <first line of the
/// error>"` when one fails. Everything else (`init`, `result`, `DONE` tool updates and
/// `agent_response` text, which [`AgyTranscript`] joins) gives `None`.
fn format_agy_event(line: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    if v.get("event")?.as_str()? != "step_update" {
        return None;
    }
    let u = v.get("step_update")?;
    let state = u.get("state")?.as_str()?;
    match u.get("step_type")?.as_str()? {
        "tool" => {
            let info = u.get("tool_info");
            let name = u.get("tool_name").and_then(|n| n.as_str()).or_else(|| info?.get("name")?.as_str()).unwrap_or("tool");
            match state {
                "ACTIVE" => {
                    let params = info.and_then(|i| i.get("parameters"));
                    let p = |k: &str| params.and_then(|p| p.get(k)).and_then(|x| x.as_str());
                    let short = p("Path").or_else(|| p("CommandLine")).or_else(|| p("query")).or_else(|| p("ToolName"));
                    let short: String = first_line(short.unwrap_or("")).chars().take(120).collect();
                    Some(if short.is_empty() { format!("→ {name}") } else { format!("→ {name} {short}") })
                }
                "ERROR" => {
                    let msg = info.and_then(|i| i.get("error")?.get("message")?.as_str()).unwrap_or("failed");
                    Some(format!("✗ {name}: {}", first_line(msg)))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// Joins an `agy` reply's partial `text_delta`s into whole transcript lines: a line is shown
/// when its `\n` arrives or its step goes `DONE` (or another event follows); whitespace
/// inside a line is kept. One per run.
#[derive(Default)]
struct AgyTranscript {
    pending: std::cell::RefCell<String>,
}

impl AgyTranscript {
    fn feed(&self, line: &str) -> Option<String> {
        let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
        let u = v.get("step_update").filter(|_| v.get("event").and_then(|e| e.as_str()) == Some("step_update"));
        let is_text = u.is_some_and(|u| u.get("step_type").and_then(|t| t.as_str()) == Some("agent_response"));
        let mut buf = self.pending.borrow_mut();
        let mut lines: Vec<String> = Vec::new();
        if is_text {
            let u = u?;
            if let Some(t) = u.get("text_delta").and_then(|t| t.as_str()) {
                buf.push_str(t);
            }
            while let Some(at) = buf.find('\n') {
                let l: String = buf.drain(..=at).collect();
                lines.push(l.trim_end_matches('\n').to_string());
            }
            if u.get("state").and_then(|s| s.as_str()) == Some("DONE") && !buf.is_empty() {
                lines.push(std::mem::take(&mut *buf));
            }
        } else {
            if !buf.is_empty() {
                lines.push(std::mem::take(&mut *buf));
            }
            lines.extend(format_agy_event(line));
        }
        lines.retain(|l| !l.trim().is_empty());
        (!lines.is_empty()).then(|| lines.join("\n"))
    }
}

/// Turn one `claude -p --output-format stream-json` event (one JSON object per
/// line) into a readable transcript line, or `None` to drop it (session/hook/
/// system noise, tool results). Best-effort: unparseable lines are dropped.
fn format_claude_event(line: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    match v.get("type")?.as_str()? {
        "assistant" => {
            let blocks = v.get("message")?.get("content")?.as_array()?;
            let mut out: Vec<String> = Vec::new();
            for b in blocks {
                match b.get("type").and_then(|t| t.as_str()) {
                    Some("text") => {
                        let t = b.get("text").and_then(|t| t.as_str()).unwrap_or("").trim();
                        if !t.is_empty() {
                            out.push(t.to_string());
                        }
                    }
                    Some("tool_use") => {
                        let name = b.get("name").and_then(|n| n.as_str()).unwrap_or("tool");
                        out.push(format!("› {name}{}", claude_tool_summary(name, b.get("input"))));
                    }
                    _ => {}
                }
            }
            (!out.is_empty()).then(|| out.join("\n"))
        }
        "result" => {
            let is_err = v.get("is_error").and_then(|b| b.as_bool()).unwrap_or(false);
            let text = v.get("result").and_then(|r| r.as_str()).unwrap_or("").trim();
            Some(format!("{} {text}", if is_err { "✗" } else { "✓" }))
        }
        _ => None,
    }
}

/// Short, human-readable argument for a claude tool_use block (the file it touches
/// or the command it runs), for the transcript line.
fn claude_tool_summary(name: &str, input: Option<&serde_json::Value>) -> String {
    let input = match input {
        Some(i) => i,
        None => return String::new(),
    };
    let field = match name {
        "Read" | "Edit" | "Write" | "NotebookEdit" => input.get("file_path").and_then(|v| v.as_str()),
        "Bash" => input.get("command").and_then(|v| v.as_str()),
        "Grep" | "Glob" => input.get("pattern").and_then(|v| v.as_str()),
        "WebSearch" => input.get("query").and_then(|v| v.as_str()),
        "WebFetch" => input.get("url").and_then(|v| v.as_str()),
        _ => None,
    };
    match field {
        Some(s) => format!(": {}", s.chars().take(120).collect::<String>()),
        None => String::new(),
    }
}

/// The live line of a completed Codex `web_search` item, as Claude's `WebSearch` and `WebFetch`
/// lines show (`claude_tool_summary`): `search: <query>` or `open: <url>`, cut to 120
/// characters; `None` when it names neither. Read from a `Value`: the item repeats its `id` key.
fn codex_web_summary(item: &serde_json::Value) -> Option<String> {
    let action = item.get("action")?;
    let text = |v: Option<&serde_json::Value>| v.and_then(|x| x.as_str()).map(str::trim).filter(|x| !x.is_empty()).map(str::to_string);
    let (what, said) = match action.get("type")?.as_str()? {
        "search" => {
            let many = action.get("queries").and_then(|q| q.as_array()).map(|q| {
                q.iter().filter_map(|x| text(Some(x))).collect::<Vec<_>>().join(", ")
            });
            ("search", text(action.get("query")).or(many.filter(|m| !m.is_empty())).or_else(|| text(item.get("query")))?)
        }
        "open_page" => ("open", text(action.get("url"))?),
        _ => return None,
    };
    Some(format!("{what}: {}", said.chars().take(120).collect::<String>()))
}

/// Runs a single engine invocation. Abstracted as a trait so orchestration is
/// testable with a mock (no real processes). `on_line` is called with each
/// progress line the engine emits (its stderr transcript) as it arrives, so a
/// long-running stage can stream live output instead of going silent.
pub trait EngineRunner {
    #[allow(clippy::too_many_arguments)]
    fn run(
        &self,
        engine: &str,
        model: &str,
        cwd: &Path,
        prompt: &str,
        inject_brief: bool,
        on_line: &mut dyn FnMut(&str),
        on_spawn: &mut dyn FnMut(KillHandle),
    ) -> Result<String, String>;
}

/// Spawn `engine args` in `cwd`; stream stderr line-by-line via `on_line`, drain
/// stdout on a helper thread, return trimmed stdout on success. `on_spawn` is
/// called once with a kill handle right after spawn so a supervisor can cancel
/// the run; pass `&mut |_| {}` to ignore. A non-zero or killed exit yields `Err`.
pub fn spawn_and_stream(
    engine: &str,
    args: &[String],
    cwd: &Path,
    on_line: &mut dyn FnMut(&str),
    on_spawn: &mut dyn FnMut(KillHandle),
) -> Result<String, String> {
    spawn_and_stream_timeout(engine, args, cwd, ENGINE_TIMEOUT, on_line, on_spawn)
}

/// Like [`spawn_and_stream`] but with an explicit wall-clock ceiling (exposed so
/// the timeout path is unit-testable without a 10-minute wait). Streams stderr as
/// the transcript and returns stdout — the shape codex and the brief
/// pipeline use.
pub fn spawn_and_stream_timeout(
    engine: &str,
    args: &[String],
    cwd: &Path,
    timeout: std::time::Duration,
    on_line: &mut dyn FnMut(&str),
    on_spawn: &mut dyn FnMut(KillHandle),
) -> Result<String, String> {
    spawn_and_stream_timeout_with(engine, args, cwd, timeout, on_line, on_spawn, &[])
}

/// [`spawn_and_stream_timeout`] with the `[env] pass` names the child may
/// inherit on top of the minimal worker env.
fn spawn_and_stream_timeout_with(
    engine: &str,
    args: &[String],
    cwd: &Path,
    timeout: std::time::Duration,
    on_line: &mut dyn FnMut(&str),
    on_spawn: &mut dyn FnMut(KillHandle),
    env_pass: &[String],
) -> Result<String, String> {
    let signals = Arc::new(Mutex::new(StreamSignals::default()));
    let tap = StreamTap::new(None, &signals, None);
    let limits = RunLimits { timeout, stall: None };
    let (exit, captured) =
        spawn_stream_core(engine, args, cwd, limits, TranscriptPipe::Stderr, &plain_line, &tap, on_line, on_spawn, env_pass, &[], None);
    exit_result(engine, exit, timeout).map(|()| captured.trim().to_string())
}

/// One short command of an engine's own CLI (`codex mcp list` before a roadmap run), started
/// as an engine run is (`spawn_stream_core`: the worker env with `env_pass`, null stdin, its
/// own process group) in `cwd`; past `timeout` its whole group is killed and reaped
/// (`RunExit::TimedOut`). Its exit, its stdout and its stderr.
pub(crate) fn run_short(
    program: &str,
    args: &[String],
    cwd: &Path,
    timeout: std::time::Duration,
    env_pass: &[String],
) -> (RunExit, String, String) {
    let signals = Arc::new(Mutex::new(StreamSignals::default()));
    let tap = StreamTap::new(None, &signals, None);
    let limits = RunLimits { timeout, stall: None };
    let mut stderr = String::new();
    let mut on_line = |l: &str| {
        stderr.push_str(l);
        stderr.push('\n');
    };
    let (exit, stdout) =
        spawn_stream_core(program, args, cwd, limits, TranscriptPipe::Stderr, &plain_line, &tap, &mut on_line, &mut |_| {}, env_pass, &[], None);
    (exit, stdout, stderr)
}

/// One `agy` run of the fence self-test (`agy_selftest`), started as every engine run is
/// ([`spawn_stream_core`]: a prompt run passes the guard first), its stdout read as `agy`'s
/// stream, bounded by `timeout`. Its exit, every line it printed (stdout, then stderr) and its
/// stream's signals.
pub(crate) fn run_agy_printed(
    program: &str,
    args: &[String],
    cwd: &Path,
    timeout: std::time::Duration,
) -> (RunExit, String, StreamSignals) {
    let signals = Arc::new(Mutex::new(StreamSignals::default()));
    let tap = StreamTap::new(StreamKind::Agy.observer(), &signals, None);
    let limits = RunLimits { timeout, stall: None };
    let mut printed = String::new();
    let (exit, captured) = {
        let mut raw = |l: &str| {
            printed.push_str(l);
            printed.push('\n');
        };
        spawn_stream_core(program, args, cwd, limits, TranscriptPipe::Stdout, &plain_line, &tap, &mut |_| {}, &mut |_| {}, &[], &[], Some(&mut raw))
    };
    feed_agy_stderr(&signals, &captured);
    printed.push_str(&captured);
    let signals = signals.lock().map(|s| s.clone()).unwrap_or_default();
    (exit, printed, signals)
}

/// [`run_short`] with its stdout read line by line into `on_line` and kept nowhere here (so
/// a long listing costs only what `on_line` keeps). Its exit and its stderr.
pub(crate) fn run_short_lines(
    program: &str,
    args: &[String],
    cwd: &Path,
    timeout: std::time::Duration,
    on_line: &mut dyn FnMut(&str),
) -> (RunExit, String) {
    let signals = Arc::new(Mutex::new(StreamSignals::default()));
    let tap = StreamTap::new(None, &signals, None);
    let limits = RunLimits { timeout, stall: None };
    spawn_stream_core(program, args, cwd, limits, TranscriptPipe::Stdout, &plain_line, &tap, on_line, &mut |_| {}, &[], &[], None)
}

/// The identity transcript transform: every line shown as-is.
fn plain_line(l: &str) -> Option<String> {
    Some(l.to_string())
}

/// The env changes for a child that runs worker-influenced code (`None` removes
/// the variable): no git credential helper (the empty value resets every
/// inherited one, including macOS `osxkeychain`), no askpass program or extra
/// HTTP header (an empty `http.extraHeader` resets that list too), no ssh agent,
/// key or ssh config, no gh token or gh config, and no prompt that could ask the
/// user. Workers only commit; Mezkaa does every push and PR with its own
/// credentials. These `GIT_CONFIG_COUNT`/`GIT_CONFIG_KEY_n`/`VALUE_n` overwrite
/// any inherited ones, and an inherited `KEY_n` past the count is ignored.
/// `GIT_CONFIG_PARAMETERS` is removed because git reads it after
/// `GIT_CONFIG_COUNT`, so an inherited helper there would undo the reset.
pub fn worker_env(empty_gh_dir: &Path) -> Vec<(&'static str, Option<String>)> {
    let set = |v: &str| Some(v.to_string());
    vec![
        ("GIT_CONFIG_COUNT", set("3")),
        ("GIT_CONFIG_KEY_0", set("credential.helper")),
        ("GIT_CONFIG_VALUE_0", set("")),
        ("GIT_CONFIG_KEY_1", set("core.askPass")),
        ("GIT_CONFIG_VALUE_1", set("")),
        ("GIT_CONFIG_KEY_2", set("http.extraHeader")),
        ("GIT_CONFIG_VALUE_2", set("")),
        ("GIT_TERMINAL_PROMPT", set("0")),
        ("GH_CONFIG_DIR", Some(empty_gh_dir.display().to_string())),
        (
            "GIT_SSH_COMMAND",
            set("ssh -F /dev/null -o BatchMode=yes -o IdentitiesOnly=yes -o IdentityFile=/dev/null"),
        ),
        ("GH_TOKEN", None),
        ("GITHUB_TOKEN", None),
        ("GH_ENTERPRISE_TOKEN", None),
        ("GITHUB_ENTERPRISE_TOKEN", None),
        ("SSH_AUTH_SOCK", None),
        ("GIT_ASKPASS", None),
        ("SSH_ASKPASS", None),
        ("GCM_INTERACTIVE", None),
        ("GIT_CONFIG_PARAMETERS", None),
        // Claude workers try to save auto-memory notes outside the project, which the sandbox refuses.
        // Evidence: .superpowers/sdd/2026-11-18-small-dogfood-fixes/cli-facts-auto-memory.md (claude 2.1.327).
        ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", set("1")),
    ]
}

/// An empty directory for `GH_CONFIG_DIR`, so gh finds no login:
/// `$HOME/.mezkaa/gh-empty`. Per user, because on a shared `/tmp` another user
/// could plant a symlink there. `Err` when it can't be made safe (see
/// [`prepare_empty_dir`]); callers then refuse to start the child rather than
/// run it with the user's credentials.
pub fn empty_gh_dir() -> Result<PathBuf, String> {
    let home = std::env::var("HOME")
        .ok()
        .filter(|h| !h.is_empty())
        .ok_or("worker lockdown: HOME is not set")?;
    let dir = Path::new(&home).join(".mezkaa").join("gh-empty");
    prepare_empty_dir(&dir, current_uid())?;
    Ok(dir)
}

#[cfg(unix)]
fn current_uid() -> u32 {
    unsafe { libc::geteuid() }
}

#[cfg(not(unix))]
fn current_uid() -> u32 {
    0
}

/// Make `dir` an empty real directory, mode 0700 and owned by `uid`, or `Err`.
/// Workers can write it, so a symlink, a non-directory or a dir owned by anyone
/// else is refused, never followed or replaced, and emptying removes each entry
/// (a symlink included) without following it.
#[cfg_attr(not(unix), allow(unused_variables))]
fn prepare_empty_dir(dir: &Path, uid: u32) -> Result<(), String> {
    let fail = |what: &str, e: std::io::Error| format!("worker lockdown: {what} {}: {e}", dir.display());
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent).map_err(|e| fail("cannot create the parent of", e))?;
    }
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(fail("cannot create", e)),
    }
    let meta = std::fs::symlink_metadata(dir).map_err(|e| fail("cannot inspect", e))?;
    if !meta.file_type().is_dir() {
        return Err(format!("worker lockdown: {} is not a real directory", dir.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if meta.uid() != uid {
            return Err(format!("worker lockdown: {} is not owned by uid {uid}", dir.display()));
        }
        if meta.mode() & 0o777 != 0o700 {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| fail("cannot restrict", e))?;
        }
    }
    for entry in std::fs::read_dir(dir).map_err(|e| fail("cannot read", e))? {
        let path = entry.map_err(|e| fail("cannot read", e))?.path();
        let removed = match std::fs::symlink_metadata(&path) {
            Ok(m) if m.file_type().is_dir() => std::fs::remove_dir_all(&path),
            Ok(_) => std::fs::remove_file(&path),
            Err(e) => Err(e),
        };
        match removed {
            // NotFound: a concurrent caller removed it first.
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(fail("cannot empty", e)),
            _ => {}
        }
    }
    Ok(())
}

/// Apply `env`, as built by [`worker_env`], to `cmd`.
pub(crate) fn apply_env(cmd: &mut Command, env: &[(&str, Option<String>)]) {
    for (k, v) in env {
        match v {
            Some(v) => cmd.env(k, v),
            None => cmd.env_remove(k),
        };
    }
}

/// The variables a worker may inherit from Mezkaa's own environment. Anything
/// else (cloud keys, API tokens, `GH_TOKEN`, ...) stays behind unless a
/// component lists it under `[env] pass`.
pub const WORKER_ENV_ALLOWLIST: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TMPDIR",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TERM",
    "JAVA_HOME",
    "ANDROID_HOME",
    "ANDROID_SDK_ROOT",
    "GOPATH",
    "GOROOT",
    "GOFLAGS",
    "GOPROXY",
    "GRADLE_USER_HOME",
    "NVM_DIR",
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
];

/// The user's login-shell `PATH`, cached once per process (it reuses the one
/// probe `tools` already runs); the current `PATH` when the probe fails.
pub fn login_path() -> String {
    static CACHE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    CACHE.get_or_init(crate::tools::child_path).clone()
}

/// The explicit base environment of a worker: only allow-listed keys that are
/// present in Mezkaa's own environment, plus the `extra` names a component
/// passes, and `PATH` = [`login_path`]. [`worker_env`] is applied on top, so
/// `extra` can never bring back a git or GitHub credential.
pub fn worker_base_env(extra: &[String]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let names = WORKER_ENV_ALLOWLIST.iter().copied().chain(extra.iter().map(String::as_str));
    for name in names {
        if name.is_empty() || name == "PATH" || out.iter().any(|(k, _)| k == name) {
            continue;
        }
        if let Some(v) = std::env::var_os(name) {
            out.push((name.to_string(), v.to_string_lossy().into_owned()));
        }
    }
    out.push(("PATH".to_string(), login_path()));
    out
}

/// Clear `cmd`'s environment and set [`worker_base_env`] on it.
pub(crate) fn apply_base_env(cmd: &mut Command, extra: &[String]) {
    cmd.env_clear();
    for (k, v) in worker_base_env(extra) {
        cmd.env(k, v);
    }
}

/// Give `cmd` the minimal worker env: `env_clear()`, [`worker_base_env`] with
/// `extra`, then [`worker_env`] on top. Every engine child gets it (via
/// `spawn_stream_core`), and so does anything else Mezkaa runs that a worker
/// can influence: local git (`git::run_git`) and the component checks. `Err`
/// when the gh dir is unsafe; the caller must then not start `cmd`. Mezkaa's
/// own push and PR commands never come through here.
pub(crate) fn apply_worker_env(cmd: &mut Command, extra: &[String]) -> Result<(), String> {
    let lockdown = worker_env(&empty_gh_dir()?);
    apply_base_env(cmd, extra);
    apply_env(cmd, &lockdown);
    Ok(())
}

/// [`apply_worker_env`], then the run's own `set` variables on top (after the env clear, or it
/// would wipe them). `Err` as for [`apply_worker_env`].
pub(crate) fn apply_run_env(cmd: &mut Command, extra: &[String], set: &[(&str, &str)]) -> Result<(), String> {
    apply_worker_env(cmd, extra)?;
    for (k, v) in set {
        cmd.env(k, v);
    }
    Ok(())
}

/// Which child pipe carries the live progress transcript (streamed line-by-line
/// via `on_line`). The *other* pipe is drained on a helper thread and returned as
/// the captured result. Plain-text runs (brief generation) stream
/// progress on stderr and answer on stdout; the structured runs (`claude -p
/// --output-format stream-json`, `codex exec --json`) put their events on stdout.
enum TranscriptPipe {
    Stdout,
    Stderr,
}

/// Records one raw transcript line into the run's signals.
type Observer = fn(&mut StreamSignals, &str);

/// When a run counts as only reconnecting: an unbroken streak of reconnect
/// lines ([`is_codex_reconnect`]) lasting `window`, each arriving within `gap`
/// of the one before (a lone reconnect followed by silent work is no streak).
#[derive(Clone, Copy, Debug, PartialEq)]
struct ReconnectWatch {
    window: std::time::Duration,
    gap: std::time::Duration,
}

/// How long a codex run may report nothing but reconnect attempts (its
/// `"Reconnecting... waiting for network"` errors) before Mezkaa kills it.
const CODEX_RECONNECT_WINDOW: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// The longest silence between two reconnect lines of one streak: a real
/// "waiting for network" loop reports far more often.
const CODEX_RECONNECT_GAP: std::time::Duration = std::time::Duration::from_secs(60);

/// Codex's reconnect watch.
const CODEX_RECONNECT: ReconnectWatch = ReconnectWatch { window: CODEX_RECONNECT_WINDOW, gap: CODEX_RECONNECT_GAP };

/// Whether `line` is a codex error event (a top-level `error`, or an `error`
/// item) whose message reports a reconnect attempt: `"Reconnecting..."` or
/// `"waiting for network"`, case-insensitive. Structured fields only.
pub(crate) fn is_codex_reconnect(line: &str) -> bool {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else { return false };
    let ty = |x: &serde_json::Value| x.get("type").and_then(serde_json::Value::as_str).map(str::to_string);
    let event = match ty(&v).as_deref() {
        Some("error") => Some(&v),
        Some("item.started" | "item.completed") => v.get("item").filter(|i| ty(i).as_deref() == Some("error")),
        _ => None,
    };
    let Some(m) = event.and_then(|e| e.get("message")).and_then(serde_json::Value::as_str) else { return false };
    let m = m.to_lowercase();
    m.contains("reconnecting") || m.contains("waiting for network")
}

/// Where `spawn_stream_core` records what the stream says: each raw transcript
/// line goes to `observe` (if any) before the display transform, and the run's
/// usage is kept current in `usage_sink` (the session budget meter) live.
struct StreamTap<'a> {
    observe: Option<Observer>,
    /// Kill the run as `RunExit::Unreachable` once only reconnect lines
    /// ([`is_codex_reconnect`]) have arrived for this long. `None`: no watch.
    reconnect: Option<ReconnectWatch>,
    signals: &'a Arc<Mutex<StreamSignals>>,
    usage_sink: Option<&'a Arc<Mutex<RunUsage>>>,
    /// This run's usage as last written into `usage_sink`.
    forwarded: std::cell::Cell<RunUsage>,
}

impl<'a> StreamTap<'a> {
    fn new(
        observe: Option<Observer>,
        signals: &'a Arc<Mutex<StreamSignals>>,
        usage_sink: Option<&'a Arc<Mutex<RunUsage>>>,
    ) -> Self {
        StreamTap { observe, reconnect: None, signals, usage_sink, forwarded: std::cell::Cell::new(RunUsage::default()) }
    }

    fn observe(&self, line: &str) {
        let Some(observe) = self.observe else { return };
        let Ok(mut s) = self.signals.lock() else { return };
        observe(&mut s, line);
        let (old, new) = (self.forwarded.get(), s.usage);
        if new != old {
            if let Some(Ok(mut acc)) = self.usage_sink.map(|u| u.lock()) {
                acc.replace(&old, &new);
                self.forwarded.set(new);
            }
        }
    }
}

/// `line` with the bytes of every picture it carries replaced by the string
/// `[picture]`, and every other byte as it was. A picture is the base64
/// `source.data` of an `image` block (claude's `Read` of a picture answers
/// with one inside its `tool_result`'s content) and the top-level
/// `tool_use_result.file.base64` of the same answer. A line with no picture,
/// or one that is not JSON, comes back borrowed, untouched; the cheap
/// substring test first keeps that the common case, since every stream line
/// passes through here (`spawn_stream_core`).
pub fn strip_pictures(line: &str) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    if !line.contains("\"image\"") && !line.contains("\"base64\"") {
        return Cow::Borrowed(line);
    }
    let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { return Cow::Borrowed(line) };
    let mut pictures: Vec<&str> = Vec::new();
    image_data(&v, &mut pictures);
    if let Some(b) = v.pointer("/tool_use_result/file/base64").and_then(serde_json::Value::as_str) {
        pictures.push(b);
    }
    pictures.retain(|p| !p.is_empty());
    match replace_string_values(line, &pictures) {
        Some(out) => Cow::Owned(out),
        None => Cow::Borrowed(line),
    }
}

/// The `source.data` string of every `image` block in `v`, at any depth.
fn image_data<'v>(v: &'v serde_json::Value, out: &mut Vec<&'v str>) {
    match v {
        serde_json::Value::Object(o) => {
            if o.get("type").and_then(serde_json::Value::as_str) == Some("image") {
                if let Some(d) = o.get("source").and_then(|s| s.get("data")).and_then(serde_json::Value::as_str) {
                    out.push(d);
                }
            }
            o.values().for_each(|x| image_data(x, out));
        }
        serde_json::Value::Array(a) => a.iter().for_each(|x| image_data(x, out)),
        _ => {}
    }
}

/// `line` (valid JSON) with every string value equal to one of `targets`
/// written as `"[picture]"`, every other byte copied as it is: no
/// re-serialising, so key order, spacing and numbers stay. `None` when no
/// value matched. Object keys are never replaced.
fn replace_string_values(line: &str, targets: &[&str]) -> Option<String> {
    use std::borrow::Cow;
    if targets.is_empty() {
        return None;
    }
    let b = line.as_bytes();
    let mut out = String::new();
    let (mut copied, mut i) = (0usize, 0usize);
    while i < b.len() {
        if b[i] != b'"' {
            i += 1;
            continue;
        }
        // A string literal: its closing quote is the first one not escaped.
        let start = i;
        let mut escaped = false;
        i += 1;
        while i < b.len() && b[i] != b'"' {
            if b[i] == b'\\' {
                escaped = true;
                i += 1;
            }
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        i += 1;
        let end = i;
        // A key is followed by `:`.
        let next = b[end..].iter().find(|c| !c.is_ascii_whitespace());
        if next == Some(&b':') {
            continue;
        }
        let literal = &line[start..end];
        let value: Cow<str> = if escaped {
            match serde_json::from_str::<String>(literal) {
                Ok(s) => Cow::Owned(s),
                Err(_) => continue,
            }
        } else {
            Cow::Borrowed(&literal[1..literal.len() - 1])
        };
        if targets.contains(&value.as_ref()) {
            out.push_str(&line[copied..start]);
            out.push_str("\"[picture]\"");
            copied = end;
        }
    }
    if copied == 0 {
        return None;
    }
    out.push_str(&line[copied..]);
    Some(out)
}

#[cfg(test)]
thread_local! {
    /// Tests only: the [`crate::agy_guard::GuardFs`] that `agy` prompt runs started on this
    /// thread are checked against. Unset, every such run is refused, so no test reaches the
    /// real `agy`. Production always uses [`crate::agy_guard::RealGuardFs`].
    static TEST_GUARD_FS: std::cell::RefCell<Option<Box<dyn crate::agy_guard::GuardFs>>> =
        const { std::cell::RefCell::new(None) };
}

/// Tests only: run `f` with `fs` as this thread's stand-in guard disk.
#[cfg(test)]
pub(crate) fn with_guard_fs<R>(fs: Box<dyn crate::agy_guard::GuardFs>, f: impl FnOnce() -> R) -> R {
    TEST_GUARD_FS.with(|g| *g.borrow_mut() = Some(fs));
    let r = f();
    TEST_GUARD_FS.with(|g| *g.borrow_mut() = None);
    r
}

/// [`crate::agy_guard::prepare`] on the real disk and `agy`.
#[cfg(not(test))]
fn agy_prepare(args: &[String], cwd: &Path) -> Result<Vec<String>, String> {
    crate::agy_guard::prepare(args, cwd, &crate::agy_guard::RealGuardFs)
}

/// Tests: [`crate::agy_guard::prepare`] on this thread's stand-in ([`with_guard_fs`]); none set refuses.
#[cfg(test)]
fn agy_prepare(args: &[String], cwd: &Path) -> Result<Vec<String>, String> {
    TEST_GUARD_FS.with(|g| match g.borrow().as_deref() {
        Some(fs) => crate::agy_guard::prepare(args, cwd, fs),
        None => Err("refusing to run agy: no stand-in guard in this test".to_string()),
    })
}

/// Core spawn/stream/timeout loop shared by the brief and agent paths. Streams
/// the `transcript` pipe line-by-line: each raw line goes to `tap` first, then
/// through `transform` (return `None` to drop a line, e.g. JSON noise) to
/// `on_line`. Drains the other pipe and returns it as `captured`. A watchdog
/// enforces `limits`: past `timeout` the run ends `TimedOut`; after
/// `tap.reconnect`'s window in which every raw line was a reconnect report,
/// each within its gap of the last (codex retrying a network it can't reach,
/// forever), it ends `Unreachable`; after
/// `stall` with no raw transcript line (dropped lines count as activity) it
/// ends `Stalled`.
/// Either way it kills the whole process group via [`kill_run`]. After the
/// transcript closes, stall no longer applies, but the timeout and a kill still
/// do until the child exits. `on_spawn` receives a kill handle for cancellation;
/// a kill through it ends `Cancelled`. A child that exits on its own always
/// reports its own status, even if a killer fires before the loop reaps it.
/// `on_raw`, when given, gets each raw transcript line verbatim, after `tap`
/// and before `transform` (the chat run reads the stream itself); every other
/// caller passes `None`. "Raw" means after [`strip_pictures`], which every
/// line passes first: nothing here sees a picture's bytes.
#[allow(clippy::too_many_arguments)]
fn spawn_stream_core(
    engine: &str,
    args: &[String],
    cwd: &Path,
    limits: RunLimits,
    transcript: TranscriptPipe,
    transform: &dyn Fn(&str) -> Option<String>,
    tap: &StreamTap,
    on_line: &mut dyn FnMut(&str),
    on_spawn: &mut dyn FnMut(KillHandle),
    env_pass: &[String],
    set_env: &[(&str, &str)],
    mut on_raw: Option<&mut dyn FnMut(&str)>,
) -> (RunExit, String) {
    // While an update installs no engine child starts (`update_gate`).
    if let Err(e) = crate::update_gate::refuse() {
        return (RunExit::SpawnFailed(e), String::new());
    }
    let RunLimits { timeout, stall } = limits;
    // The one place a claude child starts: keep the user's personal setup out.
    // Exactly `claude`, so stand-in programs in tests get their argv unchanged.
    let isolated;
    let args: &[String] = if engine == "claude" {
        isolated = crate::claude_isolation::isolate_args(args, &crate::claude_isolation::load(cwd));
        &isolated
    } else {
        args
    };
    // The one place an `agy` child starts: every `agy` run but the few plain commands
    // (`agy_guard::skips_guard`, default-deny) passes the guard first (signed in, fence,
    // hooks, agent files; a reader's file list) or does not start.
    let is_agy = Path::new(engine).file_name().is_some_and(|n| n == "agy");
    // An `agy` run for the stop (TERM first, [`kill_run`]) and, a prompt run, for the clean of
    // its saved conversation after it ([`agy_clean_conversation`]); tests' `sh` stand-ins too.
    let agy_run = is_agy || agy_stand_in(engine);
    let agy_clean = agy_run && !(is_agy && crate::agy_guard::skips_guard(args));
    let guarded;
    let args: &[String] = if is_agy && !crate::agy_guard::skips_guard(args) {
        guarded = match agy_prepare(args, cwd) {
            Ok(a) => a,
            Err(e) => return (RunExit::SpawnFailed(e), String::new()),
        };
        &guarded
    } else {
        args
    };
    // Null stdin so a CLI that would otherwise block waiting for input (e.g. an
    // auth prompt) gets EOF and fails fast instead of hanging.
    let mut cmd = Command::new(engine);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Never start an engine without the lockdown. Not "failed to run": a probe
    // reads that prefix as "engine missing".
    if let Err(e) = apply_run_env(&mut cmd, env_pass, set_env) {
        return (RunExit::SpawnFailed(format!("refusing to run {engine}: {e}")), String::new());
    }
    // Every `agy` child, prompt run or not: no self-update in the middle of Mezkaa's work.
    if is_agy {
        cmd.env(AGY_NO_UPDATE.0, AGY_NO_UPDATE.1);
    }
    // Put the engine in its OWN process group (it becomes group leader, pgid ==
    // its pid). A force-stop then SIGKILLs the whole group — the CLI plus any
    // tool/MCP/build subprocesses it spawned — instead of only the top-level
    // process, which would leave orphans running. See RunRegistry::cancel.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return (RunExit::SpawnFailed(format!("failed to run {engine}: {e}")), String::new()),
    };
    // Before any killer can have the handle: its stop is TERM first. Taken out below, once
    // this loop's wait is over.
    let pid = child.id();
    let listed = agy_run.then(|| AgyPid::list(pid));

    // Split pipes into the streamed one (read line-by-line here) and the captured
    // one (drained on a thread, returned). A full captured pipe can't deadlock the
    // streamed read because it drains concurrently.
    let stdout_pipe: Box<dyn Read + Send> = Box::new(child.stdout.take().expect("piped stdout"));
    let stderr_pipe: Box<dyn Read + Send> = Box::new(child.stderr.take().expect("piped stderr"));
    let (streamed, captured) = match transcript {
        TranscriptPipe::Stdout => (stdout_pipe, stderr_pipe),
        TranscriptPipe::Stderr => (stderr_pipe, stdout_pipe),
    };
    let capture_handle = std::thread::spawn(move || {
        let mut s = String::new();
        let mut c = captured;
        let _ = c.read_to_string(&mut s);
        s
    });

    // Hand the (pipe-less) child to a shared handle so a supervisor can kill it.
    let handle: KillHandle = std::sync::Arc::new(std::sync::Mutex::new(Some(child)));
    on_spawn(handle.clone());

    // Watchdog: polls every 200 ms and kills the whole group once the run passes
    // its wall-clock `timeout`, or once no transcript line has arrived for
    // `stall` (a silently hung engine: awaiting input, a stalled network call).
    // Killing the group closes its pipes, which unblocks the read loop below. The
    // thread returns the exit it caused, or `None` if it caused none.
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    let start = std::time::Instant::now();
    let since_start_ms = move || u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    // When the last raw transcript line arrived, in ms since `start`.
    let last_line_ms = Arc::new(AtomicU64::new(0));
    // Set at transcript EOF: no line can arrive after it, so stall stops
    // applying and only the timeout (or a supervisor) bounds the rest.
    let transcript_closed = Arc::new(AtomicBool::new(false));
    // When the current streak of reconnect lines began, in ms since `start`
    // (`NO_RECONNECT` while the last line was anything else), and when its
    // latest line arrived. Only the read loop writes them.
    const NO_RECONNECT: u64 = u64::MAX;
    let reconnect = tap.reconnect;
    let reconnect_since = Arc::new(AtomicU64::new(NO_RECONNECT));
    let reconnect_last = Arc::new(AtomicU64::new(0));
    let finished = Arc::new(AtomicBool::new(false));
    let watchdog = {
        let wd_handle = handle.clone();
        let wd_reconnect = reconnect_since.clone();
        let wd_reconnect_last = reconnect_last.clone();
        let wd_finished = finished.clone();
        let wd_last_line = last_line_ms.clone();
        let wd_closed = transcript_closed.clone();
        std::thread::spawn(move || -> Option<RunExit> {
            loop {
                if wd_finished.load(Ordering::Relaxed) {
                    return None;
                }
                let now = since_start_ms();
                let silent_ms = now.saturating_sub(wd_last_line.load(Ordering::Relaxed));
                let open = !wd_closed.load(Ordering::Relaxed);
                let stalled = open && stall.is_some_and(|s| u128::from(silent_ms) >= s.as_millis());
                let since = wd_reconnect.load(Ordering::Relaxed);
                let reconnecting_ms = now.saturating_sub(since);
                // A streak whose latest reconnect is older than `gap` is over:
                // the run went quiet (thinking), it is not looping on the network.
                let fresh_ms = now.saturating_sub(wd_reconnect_last.load(Ordering::Relaxed));
                let unreachable = open
                    && since != NO_RECONNECT
                    && reconnect.is_some_and(|w| {
                        u128::from(fresh_ms) <= w.gap.as_millis() && u128::from(reconnecting_ms) >= w.window.as_millis()
                    });
                let exit = if start.elapsed() >= timeout {
                    Some(RunExit::TimedOut)
                } else if unreachable {
                    Some(RunExit::Unreachable { secs: reconnecting_ms / 1000 })
                } else if stalled {
                    Some(RunExit::Stalled { silent_secs: silent_ms / 1000 })
                } else {
                    None
                };
                if let Some(exit) = exit {
                    // Nothing killed: the run already ended on its own, or a
                    // supervisor stopped it first; that ending stands.
                    return kill_run(&wd_handle).then_some(exit);
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
        })
    };

    // Keep a tail of the raw streamed lines for the error message (whichever pipe
    // is the transcript is where an engine's failure detail surfaces).
    let mut tail: Vec<String> = Vec::new();
    // The first `init` line's conversation id (`Some("")`: an `init` without one).
    let mut agy_conversation: Option<String> = None;
    for raw in BufReader::new(streamed).lines().map_while(Result::ok) {
        // The one way in for every raw transcript line: a picture's bytes are
        // cut here, before the reconnect watch, the tap (the run's signals and
        // final answer), `on_raw` (the chat), the display transform (the
        // transcript and its events) and the failure tail see the line.
        let stripped = match strip_pictures(&raw) {
            std::borrow::Cow::Owned(s) => Some(s),
            std::borrow::Cow::Borrowed(_) => None,
        };
        let line = stripped.unwrap_or(raw);
        // Any raw line is activity, even one `transform` drops.
        last_line_ms.store(since_start_ms(), Ordering::Relaxed);
        if let Some(w) = reconnect {
            if is_codex_reconnect(&line) {
                // Continues the streak, or starts one after other output or
                // after a silence longer than `gap`.
                let now = since_start_ms();
                let last = reconnect_last.load(Ordering::Relaxed);
                let since = reconnect_since.load(Ordering::Relaxed);
                if since == NO_RECONNECT || u128::from(now.saturating_sub(last)) > w.gap.as_millis() {
                    reconnect_since.store(now, Ordering::Relaxed);
                }
                reconnect_last.store(now, Ordering::Relaxed);
            } else {
                reconnect_since.store(NO_RECONNECT, Ordering::Relaxed);
            }
        }
        tap.observe(&line);
        if agy_clean && agy_conversation.is_none() {
            agy_conversation = agy_init_conversation(&line);
        }
        if let Some(raw) = on_raw.as_deref_mut() {
            raw(&line);
        }
        if let Some(display) = transform(&line) {
            on_line(&display);
        }
        tail.push(line);
        if tail.len() > 20 {
            tail.remove(0);
        }
    }

    transcript_closed.store(true, Ordering::Relaxed);

    // Wait for the child without taking it out of the handle while it runs, so
    // the watchdog's timeout and a supervisor's kill still reach a child that
    // closed its transcript but kept running. Poll at the watchdog's 200 ms. An
    // exited child is taken out under the same lock it was polled under. An
    // empty handle means [`kill_run`] killed and reaped it: the watchdog (its
    // exit says why) or a supervisor (a cancel). An `agy` child a killer is
    // stopping ([`AGY_STOPPING`]) is left alone, unreaped, for that killer to reap
    // and take, so the run ends as that kill says, whatever agy printed on the way
    // out.
    let waited = loop {
        let polled = handle.lock().map(|mut slot| {
            // Not even looked at (a `try_wait` would reap it): its killer reaps it.
            if agy_run && slot.is_some() && agy_listed(&AGY_STOPPING, pid) {
                return Some(Ok(None));
            }
            let status = slot.as_mut().map(|c| c.try_wait());
            if !matches!(status, Some(Ok(None))) {
                slot.take();
            }
            status
        });
        match polled {
            Ok(Some(Ok(None))) => std::thread::sleep(std::time::Duration::from_millis(200)),
            Ok(Some(Ok(Some(status)))) => break Some(Ok(status)),
            Ok(Some(Err(e))) => break Some(Err(e)),
            Ok(None) => break None,
            Err(e) => break Some(Err(std::io::Error::other(e.to_string()))),
        }
    };
    drop(listed);
    // Signal the watchdog to stand down, then reap it before inspecting status.
    finished.store(true, Ordering::Relaxed);
    let watchdog_exit = watchdog.join().unwrap_or(None);
    // A child killed through its handle is not waited for its captured pipe (as
    // before): a surviving grandchild could hold it open.
    let captured = match waited {
        Some(_) => capture_handle.join().unwrap_or_default(),
        None => String::new(),
    };
    let exit = match (watchdog_exit, waited) {
        (Some(exit), _) => exit,
        (None, None) => RunExit::Cancelled,
        (None, Some(Err(e))) => RunExit::Failed(format!("failed to complete: {e}")),
        (None, Some(Ok(status))) if status.success() => RunExit::Ok,
        (None, Some(Ok(_))) => RunExit::Failed(tail.join("\n").trim().to_string()),
    };
    // The run's result is all in (its exit, the tap's signals, `captured`): delete the saved
    // conversation, on this thread, with no lock held. Its id is the first `init` line's, in
    // the transcript or else in the captured pipe; none, or one that is not a plain id, cleans
    // nothing.
    if agy_clean {
        let id = agy_conversation.or_else(|| captured.lines().find_map(agy_init_conversation));
        if let Some(id) = id.filter(|i| agy_conversation_id_ok(i)) {
            agy_clean_conversation(engine, &id);
        }
    }
    (exit, captured)
}

/// Render a [`RunExit`] as the `Result` the string-returning wrappers give,
/// with the messages callers (and `classify_probe`) already match on.
fn exit_result(engine: &str, exit: RunExit, timeout: std::time::Duration) -> Result<(), String> {
    match exit {
        RunExit::Ok => Ok(()),
        RunExit::Failed(detail) => Err(format!("{engine} exited with error: {detail}")),
        RunExit::TimedOut => Err(format!("{engine} timed out after {}s and was terminated", timeout.as_secs())),
        RunExit::Stalled { silent_secs } => {
            Err(format!("{engine} stalled (no output for {silent_secs}s) and was terminated"))
        }
        RunExit::Cancelled => Err(format!("{engine} run was cancelled")),
        RunExit::SpawnFailed(msg) => Err(msg),
        RunExit::Unreachable { secs } => {
            Err(format!("{engine} could not reach the network for {secs}s and was terminated"))
        }
    }
}

/// How an engine's output stream is read: which pipe is the transcript, how a
/// line is displayed, and which observer records its signals.
#[derive(Clone, Copy, Debug, PartialEq)]
enum StreamKind {
    /// stream-json events on stdout.
    Claude,
    /// `exec --json` events on stdout; stderr carries logs and is ignored.
    Codex,
    /// `agy -p --output-format stream-json` events on stdout; stderr is captured and its
    /// `AGY_ERROR:` lines are read after the run.
    Agy,
    /// Text transcript on stderr, answer on stdout.
    Plain,
    /// Tests only: `sh` as the engine, its stdout the transcript, shown as-is.
    #[cfg(test)]
    Raw,
}

impl StreamKind {
    fn of(engine: &str) -> Self {
        match engine {
            "claude" => StreamKind::Claude,
            "codex" => StreamKind::Codex,
            "agy" => StreamKind::Agy,
            #[cfg(test)]
            "sh" => StreamKind::Raw,
            _ => StreamKind::Plain,
        }
    }

    fn pipe(self) -> TranscriptPipe {
        match self {
            StreamKind::Claude | StreamKind::Codex | StreamKind::Agy => TranscriptPipe::Stdout,
            StreamKind::Plain => TranscriptPipe::Stderr,
            #[cfg(test)]
            StreamKind::Raw => TranscriptPipe::Stdout,
        }
    }

    fn transform(self) -> Box<dyn Fn(&str) -> Option<String>> {
        match self {
            StreamKind::Claude => Box::new(format_claude_event),
            StreamKind::Codex => Box::new(format_codex_event),
            StreamKind::Agy => {
                let t = AgyTranscript::default();
                Box::new(move |l| t.feed(l))
            }
            StreamKind::Plain => Box::new(plain_line),
            #[cfg(test)]
            StreamKind::Raw => Box::new(plain_line),
        }
    }

    /// How long a run may report nothing but reconnect attempts before it is
    /// killed as `RunExit::Unreachable`: codex only (it retries forever).
    fn reconnect_window(self) -> Option<ReconnectWatch> {
        match self {
            StreamKind::Codex => Some(CODEX_RECONNECT),
            _ => None,
        }
    }

    fn observer(self) -> Option<Observer> {
        match self {
            StreamKind::Claude => Some(StreamSignals::observe_claude),
            StreamKind::Codex => Some(StreamSignals::observe_codex),
            StreamKind::Agy => Some(StreamSignals::observe_agy),
            StreamKind::Plain => None,
            #[cfg(test)]
            StreamKind::Raw => None,
        }
    }
}

/// Run one engine invocation (an agent or review run, built by [`agent_argv`] /
/// [`review_argv`]) and observe its structured stream. Streams display lines to
/// `on_line`, hands a kill handle to `on_spawn`, and adds the run's usage to
/// `usage_sink` live. `output` is the stream's final answer when it has one
/// (claude's `result`, codex's last `agent_message`), else the captured pipe.
pub fn run_engine_observed(
    engine: &str,
    args: &[String],
    cwd: &Path,
    limits: RunLimits,
    on_line: &mut dyn FnMut(&str),
    on_spawn: &mut dyn FnMut(KillHandle),
    usage_sink: &Arc<Mutex<RunUsage>>,
) -> EngineRun {
    run_engine_observed_with(engine, args, cwd, limits, on_line, on_spawn, usage_sink, &[])
}

/// [`run_engine_observed`] with the `[env] pass` names the engine child may
/// inherit on top of the minimal worker env.
#[allow(clippy::too_many_arguments)]
pub fn run_engine_observed_with(
    engine: &str,
    args: &[String],
    cwd: &Path,
    limits: RunLimits,
    on_line: &mut dyn FnMut(&str),
    on_spawn: &mut dyn FnMut(KillHandle),
    usage_sink: &Arc<Mutex<RunUsage>>,
    env_pass: &[String],
) -> EngineRun {
    run_observed_with_pass(StreamKind::of(engine), engine, args, cwd, limits, on_line, on_spawn, usage_sink, env_pass)
}

/// [`run_engine_observed_with`] with `set_env` set on the child on top of the worker env
/// ([`apply_run_env`]). Only the research run uses it, with [`RESEARCH_ENV`].
#[allow(clippy::too_many_arguments)]
pub fn run_engine_observed_env(
    engine: &str,
    args: &[String],
    cwd: &Path,
    limits: RunLimits,
    on_line: &mut dyn FnMut(&str),
    on_spawn: &mut dyn FnMut(KillHandle),
    usage_sink: &Arc<Mutex<RunUsage>>,
    env_pass: &[String],
    set_env: &[(&str, &str)],
) -> EngineRun {
    let kind = StreamKind::of(engine);
    run_observed_env_core(kind, engine, args, cwd, limits, on_line, on_spawn, usage_sink, env_pass, set_env, kind.reconnect_window())
}

/// [`run_engine_observed`] with the stream kind chosen explicitly, so tests can
/// replay a fixture through `sh` as if it were claude or codex.
#[allow(clippy::too_many_arguments)]
#[cfg(test)]
fn run_observed_as(
    kind: StreamKind,
    program: &str,
    args: &[String],
    cwd: &Path,
    limits: RunLimits,
    on_line: &mut dyn FnMut(&str),
    on_spawn: &mut dyn FnMut(KillHandle),
    usage_sink: &Arc<Mutex<RunUsage>>,
) -> EngineRun {
    run_observed_with_pass(kind, program, args, cwd, limits, on_line, on_spawn, usage_sink, &[])
}

#[allow(clippy::too_many_arguments)]
fn run_observed_with_pass(
    kind: StreamKind,
    program: &str,
    args: &[String],
    cwd: &Path,
    limits: RunLimits,
    on_line: &mut dyn FnMut(&str),
    on_spawn: &mut dyn FnMut(KillHandle),
    usage_sink: &Arc<Mutex<RunUsage>>,
    env_pass: &[String],
) -> EngineRun {
    run_observed_core(kind, program, args, cwd, limits, on_line, on_spawn, usage_sink, env_pass, kind.reconnect_window())
}

/// [`run_observed_with_pass`] with the reconnect window given explicitly
/// (`None` turns the reconnect watch off), so tests can shorten it.
#[allow(clippy::too_many_arguments)]
fn run_observed_core(
    kind: StreamKind,
    program: &str,
    args: &[String],
    cwd: &Path,
    limits: RunLimits,
    on_line: &mut dyn FnMut(&str),
    on_spawn: &mut dyn FnMut(KillHandle),
    usage_sink: &Arc<Mutex<RunUsage>>,
    env_pass: &[String],
    reconnect: Option<ReconnectWatch>,
) -> EngineRun {
    run_observed_env_core(kind, program, args, cwd, limits, on_line, on_spawn, usage_sink, env_pass, &[], reconnect)
}

/// [`run_observed_core`] with `set_env` set on the child ([`apply_run_env`]).
#[allow(clippy::too_many_arguments)]
fn run_observed_env_core(
    kind: StreamKind,
    program: &str,
    args: &[String],
    cwd: &Path,
    limits: RunLimits,
    on_line: &mut dyn FnMut(&str),
    on_spawn: &mut dyn FnMut(KillHandle),
    usage_sink: &Arc<Mutex<RunUsage>>,
    env_pass: &[String],
    set_env: &[(&str, &str)],
    reconnect: Option<ReconnectWatch>,
) -> EngineRun {
    let signals = Arc::new(Mutex::new(StreamSignals::default()));
    let mut tap = StreamTap::new(kind.observer(), &signals, Some(usage_sink));
    tap.reconnect = reconnect;
    let (exit, captured) =
        spawn_stream_core(program, args, cwd, limits, kind.pipe(), &kind.transform(), &tap, on_line, on_spawn, env_pass, set_env, None);
    if kind == StreamKind::Agy {
        feed_agy_stderr(&signals, &captured);
    }
    let signals = signals.lock().map(|s| s.clone()).unwrap_or_default();
    let output = match &signals.final_text {
        Some(text) => text.trim().to_string(),
        None => captured.trim().to_string(),
    };
    EngineRun { exit, output, signals }
}

/// Run one chat engine invocation (argv from [`chat_argv`]): one attempt, no
/// retry. Every raw stdout line goes to `on_raw` (a `chat_stream::Reader`
/// turns them into chat pieces); display lines are dropped. The tap observes
/// with the engine's own [`StreamKind`], so the returned signals are filled,
/// and codex's reconnect watch applies. No usage sink: a chat turn is not a
/// session and does not count against its budget. Starts through
/// [`spawn_stream_core`], so the worker env, claude isolation, null stdin and
/// the process-group kill hold as for every other engine child.
pub fn run_chat_engine(
    engine: &str,
    args: &[String],
    cwd: &Path,
    limits: RunLimits,
    on_raw: &mut dyn FnMut(&str),
    on_spawn: &mut dyn FnMut(KillHandle),
    env_pass: &[String],
) -> (RunExit, StreamSignals) {
    run_chat_core(StreamKind::of(engine), engine, args, cwd, limits, on_raw, on_spawn, env_pass, chat_env(engine))
}

/// The env a chat run's child gets on top of the worker env: on Claude, no CLAUDE.md and no
/// auto memory (the values of [`RESEARCH_ENV`]), so neither a component's nor the user's
/// instruction files nor the user's memory reach Mohawer; every other engine, none.
pub fn chat_env(engine: &str) -> &'static [(&'static str, &'static str)] {
    if engine == "claude" {
        RESEARCH_ENV
    } else {
        &[]
    }
}

/// [`run_chat_engine`] with the stream kind chosen explicitly, so tests can
/// replay a fixture through `sh` as if it were claude or codex.
#[allow(clippy::too_many_arguments)]
fn run_chat_core(
    kind: StreamKind,
    program: &str,
    args: &[String],
    cwd: &Path,
    limits: RunLimits,
    on_raw: &mut dyn FnMut(&str),
    on_spawn: &mut dyn FnMut(KillHandle),
    env_pass: &[String],
    set_env: &[(&str, &str)],
) -> (RunExit, StreamSignals) {
    let signals = Arc::new(Mutex::new(StreamSignals::default()));
    let mut tap = StreamTap::new(kind.observer(), &signals, None);
    tap.reconnect = kind.reconnect_window();
    let (exit, captured) = spawn_stream_core(
        program,
        args,
        cwd,
        limits,
        kind.pipe(),
        &|_: &str| None,
        &tap,
        &mut |_| {},
        on_spawn,
        env_pass,
        set_env,
        Some(on_raw),
    );
    if kind == StreamKind::Agy {
        feed_agy_stderr(&signals, &captured);
    }
    let signals = signals.lock().map(|s| s.clone()).unwrap_or_default();
    (exit, signals)
}

/// Run one engine for a *story agent run*: it must autonomously edit files and
/// stream a live transcript. claude and codex stream JSON events on stdout
/// (see [`run_engine_observed`]). Uses [`ENGINE_TIMEOUT`]. See [`agent_argv`]
/// for the matching flags.
pub fn spawn_and_stream_agent(
    engine: &str,
    args: &[String],
    cwd: &Path,
    on_line: &mut dyn FnMut(&str),
    on_spawn: &mut dyn FnMut(KillHandle),
) -> Result<String, String> {
    let sink = std::sync::Arc::new(std::sync::Mutex::new(RunUsage::default()));
    let limits = RunLimits { timeout: ENGINE_TIMEOUT, stall: None };
    let run = run_observed_with_pass(StreamKind::of(engine), engine, args, cwd, limits, on_line, on_spawn, &sink, &[]);
    agent_result(engine, run, limits.timeout)
}

/// The story agent run's result: [`exit_result`], and for `agy` a fully denied run (exit 0,
/// empty reply, `denied_actions`) is an error, not an empty success.
fn agent_result(engine: &str, run: EngineRun, timeout: std::time::Duration) -> Result<String, String> {
    exit_result(engine, run.exit, timeout)?;
    if engine == "agy" && run.output.is_empty() && !run.signals.agy_denied.is_empty() {
        return Err(format!("Antigravity refused: {}", run.signals.agy_denied.join(", ")));
    }
    Ok(run.output)
}

/// The brief's and the Trello import's `agy` run: the observed runner (stream-json), so the
/// answer is `result.response`, not the stream. A run [`classify`] does not call completed,
/// a fully denied one included, is an error carrying the outcome's label.
fn agy_brief_reply(
    kind: StreamKind,
    program: &str,
    args: &[String],
    cwd: &Path,
    on_line: &mut dyn FnMut(&str),
    on_spawn: &mut dyn FnMut(KillHandle),
) -> Result<String, String> {
    let sink = std::sync::Arc::new(std::sync::Mutex::new(RunUsage::default()));
    let limits = RunLimits { timeout: ENGINE_TIMEOUT, stall: None };
    let run = run_observed_with_pass(kind, program, args, cwd, limits, on_line, on_spawn, &sink, &[]);
    exit_result("agy", run.exit.clone(), limits.timeout)?;
    match crate::outcome::classify("agy", &run.exit, &run.signals) {
        crate::outcome::WorkerOutcome::Completed => Ok(run.output),
        other => Err(format!("agy run {}", other.label())),
    }
}

/// Like [`spawn_and_stream_agent`] but accumulates the run's usage into
/// `usage_sink` (for the orchestrator's budget guardrail): claude tokens and
/// reported cost, codex tokens; a plain-text engine leaves the sink at zero. A thin wrapper
/// over [`run_engine_observed`]: `Ok` is the run's `output` (claude's `result`,
/// codex's last message), `Err` the [`RunExit`] rendered as a message.
pub fn spawn_and_stream_agent_metered(
    engine: &str,
    args: &[String],
    cwd: &Path,
    on_line: &mut dyn FnMut(&str),
    on_spawn: &mut dyn FnMut(KillHandle),
    usage_sink: &Arc<Mutex<RunUsage>>,
) -> Result<String, String> {
    let limits = RunLimits { timeout: ENGINE_TIMEOUT, stall: None };
    let run = run_engine_observed(engine, args, cwd, limits, on_line, on_spawn, usage_sink);
    exit_result(engine, run.exit, limits.timeout).map(|()| run.output)
}

/// The real runner: shells out to the engine CLI in `cwd`.
pub struct CliRunner;

impl EngineRunner for CliRunner {
    fn run(
        &self,
        engine: &str,
        model: &str,
        cwd: &Path,
        prompt: &str,
        inject_brief: bool,
        on_line: &mut dyn FnMut(&str),
        on_spawn: &mut dyn FnMut(KillHandle),
    ) -> Result<String, String> {
        let full = compose_prompt(cwd, prompt, inject_brief);
        let args = brief_argv(engine, model, &full)?;
        let args = if engine == "codex" { codex_guarded(CodexGuard::ReadOnly, args, cwd, &[])? } else { args };
        if engine == "agy" {
            return agy_brief_reply(StreamKind::Agy, engine, &args, cwd, on_line, on_spawn);
        }
        spawn_and_stream(engine, &args, cwd, on_line, on_spawn)
    }
}

/// The brief's and the Trello import's argv. Claude: plain-text `-p` with the closed tool set
/// ([`claude_closed_read_flags`]). Codex: `engine_argv`, with Codex's sandbox set
/// explicitly to `read-only` (right after `exec`).
pub fn brief_argv(engine: &str, model: &str, prompt: &str) -> Result<Vec<String>, String> {
    if engine == "agy" {
        return Ok(agy_reader_args(model, prompt));
    }
    if engine == "claude" {
        let mut a: Vec<String> = vec!["-p".into()];
        a.extend(claude_closed_read_flags());
        if !model.is_empty() {
            a.push("--model".into());
            a.push(model.into());
        }
        a.push(prompt.into());
        return Ok(a);
    }
    let mut args = engine_argv(engine, model, prompt)?;
    if engine == "codex" && args.first().map(String::as_str) == Some("exec") {
        args.insert(1, "read-only".into());
        args.insert(1, "--sandbox".into());
    }
    Ok(args)
}

/// The folder under the app data that every `agy` command which is not a prompt run (`--version`,
/// `models`, `conversations clean`) starts in: empty, Mezkaa's own, outside every project and
/// outside the temp tree, which `agy`'s shell may write.
pub const AGY_PLAIN_DIR: &str = "agy-empty";

/// The app data folder, set once in the app's setup ([`init_agy_plain_dir`]).
static AGY_APP_DATA: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Called once in the app's setup with the app data folder (the UI test copy has its own).
pub fn init_agy_plain_dir(app_data: &Path) {
    let _ = AGY_APP_DATA.set(app_data.to_path_buf());
}

/// `<app data>/agy-empty`, made when missing ([`agy_plain_dir_in`]).
pub fn agy_plain_dir() -> Result<PathBuf, String> {
    agy_plain_dir_in(AGY_APP_DATA.get().map(PathBuf::as_path))
}

/// `<app_data>/agy-empty`, made when missing. Refused (`refusing to run agy: …`) with no app
/// data folder (before the setup, and in tests) and when it would sit in the temp tree.
pub fn agy_plain_dir_in(app_data: Option<&Path>) -> Result<PathBuf, String> {
    let base = app_data.ok_or_else(|| "refusing to run agy: Mezkaa has no app data folder to run it in".to_string())?;
    let dir = base.join(AGY_PLAIN_DIR);
    if crate::agy_selftest::in_temp_tree(&dir) {
        return Err(format!(
            "refusing to run agy: its folder {} is in the temp folder, which Antigravity's shell may write",
            dir.display()
        ));
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("refusing to run agy: could not make {}: {e}", dir.display()))?;
    Ok(dir)
}

/// The env every `agy` child gets, prompt run or not ([`spawn_stream_core`] and
/// [`agy_plain_command_in`]): no self-update in the middle of Mezkaa's work.
const AGY_NO_UPDATE: (&str, &str) = ("AGY_CLI_DISABLE_AUTO_UPDATE", "1");

/// A plain `agy` command outside [`spawn_stream_core`] (the `--version` checks): `program` in
/// [`agy_plain_dir`] with [`AGY_NO_UPDATE`]. `Err` when that folder cannot be had.
pub fn agy_plain_command(program: &Path) -> Result<Command, String> {
    agy_plain_dir().map(|dir| agy_plain_command_in(program, &dir))
}

/// `program` as a [`Command`] in `dir` with [`AGY_NO_UPDATE`].
pub fn agy_plain_command_in(program: &Path, dir: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.current_dir(dir).env(AGY_NO_UPDATE.0, AGY_NO_UPDATE.1);
    cmd
}

/// Probe which engines are installed (reuses the `--version` convention). `agy --version` runs
/// as [`agy_plain_command`] does; without its folder, Antigravity reads as not installed.
pub fn available_engines() -> Vec<String> {
    KNOWN_ENGINES
        .iter()
        .filter(|e| {
            let cmd = if **e == "agy" { agy_plain_command(Path::new(e)) } else { Ok(Command::new(e)) };
            cmd.and_then(|mut c| c.arg("--version").output().map_err(|e| e.to_string()))
                .map(|o| o.status.success())
                .unwrap_or(false)
        })
        .map(|e| e.to_string())
        .collect()
}

/// How long a liveness probe waits before giving up. A trivial prompt returns in
/// a few seconds and auth failures fail almost immediately, so this only bounds a
/// genuinely stuck probe.
pub const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// The cheapest possible real prompt — enough to force the CLI through auth.
const PROBE_PROMPT: &str = "Reply with exactly one word: READY";

/// Result of an engine *liveness* probe: whether the CLI can actually run, not
/// merely whether the binary is installed (which `available_engines`/`--version`
/// answer). `status` is one of "ok" | "unauthenticated" | "missing" | "error".
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct EngineProbe {
    pub engine: String,
    pub status: String,
    pub detail: String,
}

/// Heuristic: does this CLI output look like an authentication/authorization
/// failure (as opposed to a normal run or a network hiccup)? Deliberately broad
/// — a probe runs a trivial prompt in a temp dir, so engine output won't contain
/// unrelated matches.
fn looks_like_auth_failure(text: &str) -> bool {
    let t = text.to_lowercase();
    const MARKERS: &[&str] = &[
        "unauthenticated", "not authenticated", "not logged in", "please log in",
        "please login", "log in", "login", "sign in", "signed out", "unauthorized",
        "authentication", "auth error", "credentials", "api key", "api-key",
        "requires authentication",
        "session expired", "token expired", " 401", " 403",
    ];
    MARKERS.iter().any(|m| t.contains(m))
}

fn last_meaningful_line(s: &str) -> String {
    s.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .last()
        .unwrap_or("")
        .chars()
        .take(300)
        .collect()
}

/// Map a probe's spawn result (+ its streamed transcript) to an [`EngineProbe`].
/// Pure — no process — so the output→status mapping is unit-testable.
fn classify_probe(engine: &str, result: Result<String, String>, streamed: &str) -> EngineProbe {
    let (status, detail) = match result {
        Ok(out) => {
            let first = out.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
            ("ok", first.chars().take(300).collect::<String>())
        }
        Err(e) => {
            let hay = format!("{e}\n{streamed}");
            let status = if e.starts_with(&format!("failed to run {engine}")) {
                "missing"
            } else if e.contains("timed out") {
                "error"
            } else if looks_like_auth_failure(&hay) {
                "unauthenticated"
            } else {
                "error"
            };
            (status, last_meaningful_line(&hay))
        }
    };
    EngineProbe { engine: engine.into(), status: status.into(), detail }
}

/// Probe a single engine's liveness by running a trivial headless prompt in a
/// throwaway cwd (temp dir) under [`PROBE_TIMEOUT`]; Antigravity runs `agy models`
/// instead ([`probe_argv`], [`classify_agy_models`]), in [`agy_plain_dir`]. The child inherits the
/// `[env] pass` names on top of the minimal worker env, as the session's
/// workers do (a mid-session login recheck); empty when no component is in play.
pub fn probe_engine_with(engine: &str, env_pass: &[String]) -> EngineProbe {
    probe_engine_signals_in(engine, &std::env::temp_dir(), env_pass).0
}

/// [`probe_engine_with`] with an explicit cwd, plus what the probe's
/// structured stream said. claude runs with `stream-json` so its `init` (MCP
/// servers, plugins) and hook events reach the pre-flight; other engines return
/// empty signals. Success and failure semantics match the plain-text probe.
/// claude shows project-level hooks and project MCP servers only when run from
/// the project root. Antigravity's `agy models` ignores `cwd` and runs in
/// [`agy_plain_dir`] (never the temp tree, which `agy`'s shell may write).
///
/// `env_pass` is the session's `[env] pass` list (empty when no component is
/// in play, e.g. the Settings check): a key a worker would inherit must reach
/// the probe too, or an engine that authenticates through it reads as logged out.
pub fn probe_engine_signals_in(engine: &str, cwd: &Path, env_pass: &[String]) -> (EngineProbe, StreamSignals) {
    let fail = |detail: String| {
        (EngineProbe { engine: engine.into(), status: "error".into(), detail }, StreamSignals::default())
    };
    if !KNOWN_ENGINES.contains(&engine) {
        return fail(format!("unknown engine: {engine}"));
    }
    let args = match probe_argv(engine) {
        Ok(a) => a,
        Err(e) => return fail(e),
    };
    // `agy models` needs no project: it runs in Antigravity's own empty folder, never `cwd`
    // (which may be the temp tree) or a checkout.
    if engine == "agy" {
        return match agy_plain_dir() {
            Ok(dir) => probe_spawn(engine, engine, &args, &dir, env_pass),
            Err(e) => fail(e),
        };
    }
    probe_spawn(engine, engine, &args, cwd, env_pass)
}

/// The sign-in probe's argv: a trivial prompt (claude's as `stream-json`, so the pre-flight
/// reads its init event), but `agy models` for Antigravity (signed out, `agy -p` opens a
/// browser login and waits; `agy models` exits 1 instead).
fn probe_argv(engine: &str) -> Result<Vec<String>, String> {
    if engine == "agy" {
        return Ok(vec!["models".to_string()]);
    }
    let mut args = engine_argv(engine, "", PROBE_PROMPT)?;
    if engine == "claude" {
        args.extend(["--output-format".to_string(), "stream-json".into(), "--verbose".into()]);
    }
    Ok(args)
}

/// Run one probe child (`program` with `args`, which is `engine` itself outside
/// tests) and classify it as `engine`'s probe. `env_pass` is the `[env] pass`
/// list the child inherits on top of the minimal worker env, exactly as a
/// worker of the same session would; it changes only the child's environment,
/// never what counts as success or failure.
fn probe_spawn(
    engine: &str,
    program: &str,
    args: &[String],
    cwd: &Path,
    env_pass: &[String],
) -> (EngineProbe, StreamSignals) {
    if engine == "agy" {
        let (exit, out, err) = run_short(program, args, cwd, PROBE_TIMEOUT, env_pass);
        return (classify_agy_models(exit, &out, &err), StreamSignals::default());
    }
    let mut streamed = String::new();
    let mut on_line = |l: &str| {
        streamed.push_str(l);
        streamed.push('\n');
    };
    if engine != "claude" {
        let result = spawn_and_stream_timeout_with(program, args, cwd, PROBE_TIMEOUT, &mut on_line, &mut |_| {}, env_pass);
        return (classify_probe(engine, result, &streamed), StreamSignals::default());
    }
    let limits = RunLimits { timeout: PROBE_TIMEOUT, stall: None };
    let sink = Arc::new(Mutex::new(RunUsage::default()));
    let run = run_observed_with_pass(
        StreamKind::of(engine), program, args, cwd, limits, &mut on_line, &mut |_| {}, &sink, env_pass,
    );
    let result = exit_result(program, run.exit, PROBE_TIMEOUT).map(|()| run.output.clone());
    // A failed run's reason is in the result text and error flags, not only the stream.
    let streamed = format!("{}\n{streamed}", run.output);
    (classify_probe(engine, result, &streamed), run.signals)
}

/// `agy models`' answer as a probe: `ok` when it exited 0 and listed at least one
/// `<id>\t<label>` line (`agy_guard::model_ids`), the ids as its detail; else
/// [`classify_probe`]'s rules on everything it printed.
fn classify_agy_models(exit: RunExit, out: &str, err: &str) -> EngineProbe {
    let ids = crate::agy_guard::model_ids(out);
    if exit == RunExit::Ok && !ids.is_empty() {
        let detail: String = format!("Models: {}", ids.join(", ")).chars().take(300).collect();
        return EngineProbe { engine: "agy".into(), status: "ok".into(), detail };
    }
    let result = match exit_result("agy", exit, PROBE_TIMEOUT) {
        Ok(()) => Err("agy models listed no models".to_string()),
        Err(e) => Err(e),
    };
    classify_probe("agy", result, &format!("{out}\n{err}"))
}

/// Probe several engines concurrently (one thread each) so total latency is the
/// slowest single probe, not the sum. Order follows `engines`.
pub fn probe_engines(engines: &[&str]) -> Vec<EngineProbe> {
    probe_engines_signals(engines, &std::env::temp_dir(), &[]).into_iter().map(|(p, _)| p).collect()
}

/// [`probe_engines`] keeping each probe's stream signals, each child inheriting
/// `env_pass` (see [`probe_engine_signals_in`]).
pub fn probe_engines_signals(engines: &[&str], cwd: &Path, env_pass: &[String]) -> Vec<(EngineProbe, StreamSignals)> {
    let handles: Vec<_> = engines
        .iter()
        .map(|&e| {
            let e = e.to_string();
            let cwd = cwd.to_path_buf();
            let env_pass = env_pass.to_vec();
            std::thread::spawn(move || probe_engine_signals_in(&e, &cwd, &env_pass))
        })
        .collect();
    handles
        .into_iter()
        .map(|h| {
            h.join().unwrap_or_else(|_| {
                (
                    EngineProbe {
                        engine: "?".into(),
                        status: "error".into(),
                        detail: "probe thread panicked".into(),
                    },
                    StreamSignals::default(),
                )
            })
        })
        .collect()
}

/// Probe every known engine's liveness. Used by the on-demand doctor button.
pub fn probe_all_engines() -> Vec<EngineProbe> {
    probe_engines(KNOWN_ENGINES)
}

/// The injection seam for locked decision A ("loaded first, on every session").
/// When `inject_brief` is true and `<root>/.mezkaa/MEZKAA.md` exists, its
/// content is prepended to `prompt` as leading context. The three generation
/// stages pass `false` (they author the brief, not consume it); future
/// story-execution sessions will pass `true`.
pub fn compose_prompt(root: &Path, prompt: &str, inject_brief: bool) -> String {
    if !inject_brief {
        return prompt.to_string();
    }
    let brief_path = root.join(".mezkaa").join("MEZKAA.md");
    match std::fs::read_to_string(&brief_path) {
        Ok(brief) if !brief.trim().is_empty() => {
            format!("# Project brief (MEZKAA.md)\n\n{}\n\n---\n\n{}", brief.trim(), prompt)
        }
        _ => prompt.to_string(),
    }
}

/// Token usage for one engine run, accumulated across a session for the budget
/// guardrail. Best-effort: engines that don't report usage contribute zero.
#[derive(Default, Clone, Copy, Debug, PartialEq)]
pub struct RunUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// USD the engines themselves reported (claude's `total_cost_usd`); 0 when none.
    pub cost_usd: f64,
    /// The part of `input_tokens` / `output_tokens` that `cost_usd` already
    /// prices (runs that reported a cost); never estimated again.
    pub priced_input_tokens: u64,
    pub priced_output_tokens: u64,
}

impl RunUsage {
    /// Swap one run's earlier contribution `old` for its current `new` one. A
    /// run's view can shrink as well as grow (claude's result replaces its
    /// streamed token counts), so this is not a plain add.
    fn replace(&mut self, old: &RunUsage, new: &RunUsage) {
        let swap = |acc: u64, o: u64, n: u64| acc.saturating_sub(o) + n;
        self.input_tokens = swap(self.input_tokens, old.input_tokens, new.input_tokens);
        self.output_tokens = swap(self.output_tokens, old.output_tokens, new.output_tokens);
        self.priced_input_tokens = swap(self.priced_input_tokens, old.priced_input_tokens, new.priced_input_tokens);
        self.priced_output_tokens =
            swap(self.priced_output_tokens, old.priced_output_tokens, new.priced_output_tokens);
        self.cost_usd = (self.cost_usd - old.cost_usd + new.cost_usd).max(0.0);
    }

    /// The tokens no reported cost covers.
    fn unpriced(&self) -> RunUsage {
        RunUsage {
            input_tokens: self.input_tokens.saturating_sub(self.priced_input_tokens),
            output_tokens: self.output_tokens.saturating_sub(self.priced_output_tokens),
            ..RunUsage::default()
        }
    }
}

/// Approximate USD for a run's usage. Rates are per-1M-token (input, output),
/// order-of-magnitude figures for a budget ceiling — NOT billing-accurate.
/// Engines that don't report usage / aren't in the table cost 0.
#[allow(dead_code)]
pub fn estimate_usd(engine: &str, usage: &RunUsage) -> f64 {
    let (in_rate, out_rate) = match engine {
        "claude" => (3.0, 15.0),
        "codex" => (2.5, 10.0),
        _ => (0.0, 0.0),
    };
    (usage.input_tokens as f64 / 1_000_000.0) * in_rate
        + (usage.output_tokens as f64 / 1_000_000.0) * out_rate
}

/// USD for an accumulated session usage: the engine-reported costs plus an
/// estimate of every token no reported cost covers (codex runs, and claude runs
/// still in flight). Stage 1 keeps one usage accumulator and prices unpriced
/// tokens at the claude rate (the priciest wired engine) so the budget ceiling
/// is conservative rather than an undercount.
pub fn estimate_usd_all(usage: &RunUsage) -> f64 {
    usage.cost_usd + estimate_usd("claude", &usage.unpriced())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// While an update installs no engine child starts: the refusal is the
    /// first thing `spawn_stream_core` does, ending the run as `SpawnFailed`
    /// (ruling R2: a source test, since no test closes the app's gate).
    #[test]
    fn spawn_refused_while_updating() {
        let src = include_str!("engine.rs").split("\nmod tests").next().unwrap();
        let at = src.find("fn spawn_stream_core(").expect("spawn_stream_core");
        let rest = &src[at..];
        let body = &rest[rest.find("{\n").expect("a body") + 2..];
        let mut lines = body.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("//"));
        assert_eq!(lines.next(), Some("if let Err(e) = crate::update_gate::refuse() {"));
        assert_eq!(lines.next(), Some("return (RunExit::SpawnFailed(e), String::new());"));
        assert_eq!(lines.next(), Some("}"));
    }

    /// A stand-in `agy` in its own temp folder: a shell script running `body`.
    fn stand_in_agy(tag: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("mezkaa-agy-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("agy");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn short(program: &Path, args: &[&str], cwd: &Path) -> (RunExit, String, String) {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        run_short(&program.display().to_string(), &args, cwd, std::time::Duration::from_secs(10), &[])
    }

    #[test]
    fn agy_spawn_sets_disable_auto_update() {
        let agy = stand_in_agy("env", "env");
        let dir = agy.parent().unwrap().to_path_buf();
        // Not a prompt run (`agy models`): no guard, but the switch is set.
        let (exit, out, _) = short(&agy, &["models"], &dir);
        assert_eq!(exit, RunExit::Ok);
        assert!(out.lines().any(|l| l == "AGY_CLI_DISABLE_AUTO_UPDATE=1"), "{out}");
        assert!(out.lines().any(|l| l.starts_with("HOME=")), "HOME is kept: {out}");
        // Any other program does not get it.
        let (_, out, _) = run_short("sh", &["-c".into(), "env".into()], &dir, std::time::Duration::from_secs(10), &[]);
        assert!(!out.contains("AGY_CLI_DISABLE_AUTO_UPDATE"), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The code of every `src/*.rs` file before its test module.
    fn non_test_sources() -> Vec<(String, String)> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut out = Vec::new();
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(&path).unwrap();
                let code = ["\nmod tests {", "\npub(crate) mod tests {"]
                    .iter()
                    .filter_map(|m| text.find(m))
                    .min()
                    .map_or(text.as_str(), |at| &text[..at])
                    .to_string();
                out.push((path.file_name().unwrap().to_string_lossy().into_owned(), code));
            }
        }
        out
    }

    /// The text of `name`'s body in `code` (from its signature to the first line that is `}`
    /// at its own indent).
    fn body_of<'a>(code: &'a str, file: &str, sig: &str) -> &'a str {
        let start = code.find(sig).unwrap_or_else(|| panic!("{file}: {sig} not found"));
        let rest = &code[start..];
        let indent = code[..start].rsplit('\n').next().unwrap_or("");
        let end = rest.find(&format!("\n{indent}}}\n")).unwrap_or(rest.len());
        &rest[..end]
    }

    #[test]
    fn no_agy_child_starts_in_temp_dir() {
        // The folder: in the app data, made when missing; never in the temp tree (which agy's
        // shell may write) and never before the setup named the app data.
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join(format!("agy-plain-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = agy_plain_dir_in(Some(&base)).unwrap();
        assert_eq!(dir, base.join(AGY_PLAIN_DIR));
        assert!(dir.is_dir());
        assert_eq!(agy_plain_dir_in(Some(&base)).unwrap(), dir, "a second call finds it");
        let e = agy_plain_dir_in(Some(&std::env::temp_dir())).unwrap_err();
        assert!(e.starts_with("refusing to run agy: ") && e.contains("temp folder"), "{e}");
        assert!(agy_plain_dir_in(Some(Path::new("/tmp/x"))).is_err());
        let e = agy_plain_dir_in(None).unwrap_err();
        assert!(e.starts_with("refusing to run agy: "), "{e}");
        let _ = std::fs::remove_dir_all(&base);

        // Every `agy` child that skips the guard starts there.
        let sources = non_test_sources();
        assert!(sources.len() > 20, "the sources were read");
        let code = |name: &str| sources.iter().find(|(n, _)| n == name).map(|(_, c)| c.as_str()).unwrap();
        for (file, sig) in [
            ("agy_guard.rs", "fn probe_models("),
            ("agy_guard.rs", "pub fn engine_models("),
            ("engine.rs", "fn agy_clean_with("),
            ("engine.rs", "pub fn probe_engine_signals_in("),
            ("agy_selftest.rs", "fn agy_version("),
        ] {
            let body = body_of(code(file), file, sig);
            assert!(!body.contains("temp_dir()"), "{file} {sig} starts agy in the temp folder:\n{body}");
            assert!(body.contains("agy_plain_dir()"), "{file} {sig} does not start in agy's plain folder:\n{body}");
        }
        // `--version` checks: through the plain command (its folder and its env).
        for (file, sig) in [("engine.rs", "pub fn available_engines("), ("tools.rs", "pub fn check_tool(")] {
            let body = body_of(code(file), file, sig);
            assert!(body.contains("agy_plain_command("), "{file} {sig}:\n{body}");
        }
        // Settings' design-server listing with no project lists in the app data, not the temp tree.
        let refresh = body_of(code("lib.rs"), "lib.rs", "async fn design_servers_refresh(");
        assert!(!refresh.contains("temp_dir()"), "{refresh}");
        // No other line runs `agy` in the temp folder.
        let stray: Vec<String> = sources
            .iter()
            .flat_map(|(name, c)| c.lines().filter(|l| l.contains("\"agy\"") && l.contains("temp_dir()")).map(move |l| format!("{name}: {l}")))
            .collect();
        assert!(stray.is_empty(), "{stray:?}");
    }

    #[test]
    fn agy_plain_command_sets_its_folder_and_env() {
        let agy = stand_in_agy("plain", "pwd -P\nenv");
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join(format!("agy-plain-cmd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = agy_plain_dir_in(Some(&base)).unwrap();
        let out = agy_plain_command_in(&agy, &dir).arg("--version").output().unwrap();
        let out = String::from_utf8_lossy(&out.stdout).to_string();
        assert_eq!(out.lines().next(), Some(std::fs::canonicalize(&dir).unwrap().display().to_string().as_str()), "{out}");
        assert!(out.lines().any(|l| l == "AGY_CLI_DISABLE_AUTO_UPDATE=1"), "{out}");
        let _ = std::fs::remove_dir_all(&base);
        let _ = std::fs::remove_dir_all(agy.parent().unwrap());
    }

    #[test]
    fn agy_probe_ok_from_models_list() {
        // The probe is `agy models`, never a prompt.
        assert_eq!(probe_argv("agy").unwrap(), vec!["models".to_string()]);
        let agy = stand_in_agy(
            "probe-ok",
            "[ \"$1\" = models ] || exit 9\necho 'Fetching available models...' >&2\nprintf 'gemini-4-hydrogen-low\\tGemini 4 Hydrogen (Low)\\n'",
        );
        let dir = agy.parent().unwrap().to_path_buf();
        let (p, _) = probe_spawn("agy", &agy.display().to_string(), &["models".to_string()], &dir, &[]);
        assert_eq!((p.engine.as_str(), p.status.as_str()), ("agy", "ok"), "{}", p.detail);
        assert!(p.detail.contains("gemini-4-hydrogen-low"), "{}", p.detail);
        // Exit 0 with no `<id>\t<label>` line is not signed in to anything usable.
        let empty = stand_in_agy("probe-empty", "echo 'Fetching available models...' >&2\necho 'no models'");
        let (p, _) = probe_spawn("agy", &empty.display().to_string(), &["models".to_string()], &dir, &[]);
        assert_ne!(p.status, "ok", "{p:?}");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(empty.parent().unwrap());
    }

    #[test]
    fn agy_probe_unauthenticated() {
        // Task 0 §9.4: signed out, `agy models` exits 1 with "Please sign in" on stderr.
        let agy = stand_in_agy(
            "probe-out",
            "echo 'Fetching available models...' >&2\necho 'Error: Please sign in to view available models. Launch the CLI without arguments to sign in.' >&2\nexit 1",
        );
        let dir = agy.parent().unwrap().to_path_buf();
        let (p, _) = probe_spawn("agy", &agy.display().to_string(), &["models".to_string()], &dir, &[]);
        assert_eq!(p.status, "unauthenticated", "{p:?}");
        assert!(p.detail.contains("Please sign in"), "{}", p.detail);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn agy_printed_run_keeps_both_pipes_and_the_signals() {
        let agy = stand_in_agy(
            "printed",
            "echo '{\"event\":\"result\",\"result\":{\"status\":\"SUCCESS\",\"response\":\"hi\"}}'\necho 'Fetching...' >&2",
        );
        let dir = agy.parent().unwrap().to_path_buf();
        // `models` skips the guard, so no stand-in guard is needed.
        let (exit, printed, signals) =
            run_agy_printed(&agy.display().to_string(), &["models".to_string()], &dir, std::time::Duration::from_secs(10));
        assert_eq!(exit, RunExit::Ok);
        assert!(printed.contains("\"response\":\"hi\"") && printed.contains("Fetching..."), "{printed}");
        assert_eq!(signals.final_text.as_deref(), Some("hi"));
        // A prompt run passes the guard (here: none set, so refused).
        let (exit, _, _) = run_agy_printed(&agy.display().to_string(), &["-p".to_string(), "x".into()], &dir, std::time::Duration::from_secs(10));
        assert!(matches!(&exit, RunExit::SpawnFailed(m) if m.starts_with("refusing to run agy: ")), "{exit:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn spawn_core_refuses_an_agy_run_the_guard_refuses() {
        let agy = stand_in_agy("refuse", "touch \"$(dirname \"$0\")/started\"");
        let dir = agy.parent().unwrap().to_path_buf();
        let fs = crate::agy_guard::tests::FakeFs { signed_out: true, ..crate::agy_guard::tests::FakeFs::new() };
        let (exit, _, _) = with_guard_fs(Box::new(fs), || short(&agy, &["-p", "hi"], &dir));
        assert_eq!(
            exit,
            RunExit::SpawnFailed(
                "refusing to run agy: Antigravity is not signed in. Sign in with `agy` in a terminal.".into()
            )
        );
        assert!(!dir.join("started").exists(), "the refused run was started");
        // With no stand-in set, a test's agy prompt run is refused too (no test reaches the real agy).
        let (exit, _, _) = short(&agy, &["-p", "hi"], &dir);
        assert!(matches!(&exit, RunExit::SpawnFailed(m) if m.starts_with("refusing to run agy: ")), "{exit:?}");
        assert!(!dir.join("started").exists());
        let (exit, _, _) = short(Path::new("agy"), &["-p", "hi"], &dir);
        assert!(matches!(&exit, RunExit::SpawnFailed(m) if m.starts_with("refusing to run agy: ")), "{exit:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn signed_out_guard() -> Box<crate::agy_guard::tests::FakeFs> {
        Box::new(crate::agy_guard::tests::FakeFs { signed_out: true, ..crate::agy_guard::tests::FakeFs::new() })
    }

    #[test]
    fn every_prompt_form_is_guarded() {
        let agy = stand_in_agy("forms", "touch \"$(dirname \"$0\")/started\"");
        let dir = agy.parent().unwrap().to_path_buf();
        for form in [&["-p", "x"][..], &["-p=x"], &["--print", "x"], &["--prompt", "x"], &["-px"], &["say hello"], &[]] {
            let (exit, _, _) = with_guard_fs(signed_out_guard(), || short(&agy, form, &dir));
            assert_eq!(exit, RunExit::SpawnFailed(NOT_SIGNED_IN_TEXT.into()), "{form:?}");
        }
        assert!(!dir.join("started").exists(), "a prompt run skipped the guard");
        let _ = std::fs::remove_dir_all(&dir);
    }

    const NOT_SIGNED_IN_TEXT: &str =
        "refusing to run agy: Antigravity is not signed in. Sign in with `agy` in a terminal.";

    #[test]
    fn non_prompt_commands_skip_the_guard() {
        let agy = stand_in_agy("plain", "echo ran");
        let dir = agy.parent().unwrap().to_path_buf();
        // No stand-in guard is set, so a guarded run would be refused.
        for argv in [&["--version"][..], &["models"], &["mcp", "list"], &["conversations", "clean", "--yes", "c-1"]] {
            let (exit, out, _) = short(&agy, argv, &dir);
            assert_eq!((exit, out.trim()), (RunExit::Ok, "ran"), "{argv:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_allowlisted_command_with_extra_args_is_guarded() {
        let agy = stand_in_agy("extra", "touch \"$(dirname \"$0\")/started\"");
        let dir = agy.parent().unwrap().to_path_buf();
        for argv in [
            &["models", "-p", "x"][..],
            &["--version", "-p", "x"],
            &["mcp", "list", "-p", "x"],
            &["conversations", "clean", "--yes", "a", "b"],
            &["conversations", "clean", "--yes", "-p"],
        ] {
            let (exit, _, _) = with_guard_fs(signed_out_guard(), || short(&agy, argv, &dir));
            assert_eq!(exit, RunExit::SpawnFailed(NOT_SIGNED_IN_TEXT.into()), "{argv:?}");
        }
        assert!(!dir.join("started").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn spawn_core_runs_an_agy_reader_with_the_guarded_prompt() {
        let agy = stand_in_agy("reader", "printf '%s\\n' \"$@\"");
        let dir = agy.parent().unwrap().to_path_buf();
        let mut fs = crate::agy_guard::tests::FakeFs::new();
        fs.lists.insert(dir.clone(), Ok(vec!["a.rs".to_string()]));
        let (exit, out, _) = with_guard_fs(Box::new(fs), || {
            short(&agy, &["--agent", crate::sandbox::AGY_READER, "-p", "Review."], &dir)
        });
        assert_eq!(exit, RunExit::Ok);
        let want = format!(
            "--agent\nmezkaa-reader\n-p\nReview.\n\nFiles you can read with read_file (absolute paths):\n{}/a.rs\n",
            dir.display()
        );
        assert_eq!(out, want);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_runner_codex_argv_is_read_only() {
        assert_eq!(brief_argv("codex", "", "hi").unwrap(), vec!["exec", "--sandbox", "read-only", "--skip-git-repo-check", "hi"]);
    }

    #[test]
    fn cli_runner_guards_codex_read_only() {
        let src = include_str!("engine.rs").split("\nmod tests").next().unwrap();
        let at = src.find("impl EngineRunner for CliRunner").unwrap();
        let f = &src[at..];
        let f = &f[..f.find("\n}\n").unwrap()];
        let p = |w: &str| f.find(w).unwrap_or_else(|| panic!("{w} in {f}"));
        assert!(p("brief_argv(") < p("codex_guarded(CodexGuard::ReadOnly"));
        assert!(p("codex_guarded(CodexGuard::ReadOnly") < p("spawn_and_stream("));
        let b = &src[src.find("pub fn brief_argv").unwrap()..];
        assert!(b[..b.find("\n}\n").unwrap()].contains("\"read-only\""));
    }

    #[test]
    fn claude_argv_uses_p_flag_and_omits_model_when_empty() {
        let a = engine_argv("claude", "", "hello").unwrap();
        assert_eq!(a, vec!["-p", "hello"]);
    }

    #[test]
    fn codex_argv_uses_exec_subcommand() {
        let a = engine_argv("codex", "", "hello").unwrap();
        assert_eq!(a, vec!["exec", "--skip-git-repo-check", "hello"]);
    }

    #[test]
    fn argv_includes_model_flag_when_set() {
        let a = engine_argv("claude", "opus", "hi").unwrap();
        assert_eq!(a, vec!["-p", "hi", "--model", "opus"]);
    }

    #[test]
    fn unknown_engine_argv_errors() {
        assert!(engine_argv("bard", "", "x").is_err());
    }

    fn tmp(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("mezkaa_eng_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join(".mezkaa")).unwrap();
        d
    }

    #[test]
    fn compose_returns_prompt_unchanged_when_not_injecting() {
        let root = tmp("noinject");
        std::fs::write(root.join(".mezkaa").join("MEZKAA.md"), "BRIEF").unwrap();
        assert_eq!(compose_prompt(&root, "do work", false), "do work");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn compose_prepends_brief_when_present() {
        let root = tmp("inject");
        std::fs::write(root.join(".mezkaa").join("MEZKAA.md"), "BRIEF BODY").unwrap();
        let out = compose_prompt(&root, "do work", true);
        assert!(out.contains("BRIEF BODY"));
        assert!(out.trim_end().ends_with("do work"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn compose_falls_back_to_prompt_when_brief_missing() {
        let root = tmp("missing");
        assert_eq!(compose_prompt(&root, "do work", true), "do work");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn spawn_and_stream_captures_stdout_and_streams_stderr() {
        let mut lines: Vec<String> = Vec::new();
        let out = spawn_and_stream(
            "sh",
            &["-c".into(), "echo err 1>&2; echo out".into()],
            std::path::Path::new("."),
            &mut |l| lines.push(l.to_string()),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(out, "out");
        assert!(lines.iter().any(|l| l == "err"), "stderr was streamed");
    }

    #[test]
    fn spawn_and_stream_passes_a_stand_in_programs_argv_unchanged() {
        let out = spawn_and_stream(
            "sh",
            &["-c".into(), "printf \"%s\\n\" \"$@\"".into(), "sh".into(), "a".into(), "b".into()],
            std::path::Path::new("."),
            &mut |_| {},
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(out.lines().collect::<Vec<_>>(), vec!["a", "b"]);
    }

    #[test]
    fn spawn_and_stream_errors_on_nonzero_exit() {
        let r = spawn_and_stream(
            "sh",
            &["-c".into(), "echo boom 1>&2; exit 3".into()],
            std::path::Path::new("."),
            &mut |_| {},
            &mut |_| {},
        );
        assert!(r.is_err());
    }

    #[test]
    fn agent_argv_claude_streams_json_and_skips_permissions() {
        let p = test_policy();
        let a = agent_argv("claude", "", "do it", &p, None, &[]).unwrap();
        assert_eq!(
            a,
            vec![
                "-p".to_string(),
                "--output-format".into(),
                "stream-json".into(),
                "--verbose".into(),
                "--dangerously-skip-permissions".into(),
                "--settings".into(),
                crate::sandbox::claude_settings_json(&p),
                "--setting-sources".into(),
                "user".into(),
                "do it".into()
            ]
        );
        assert!(!a.iter().any(|x| x.starts_with("--disallowedTools")), "the settings carry the denials now");
        // Prompt must be the trailing positional.
        assert_eq!(a.last().unwrap(), "do it");
    }

    #[test]
    fn engine_spawn_path_receives_the_passed_names_only() {
        std::env::set_var("MEZKAA_T13_ENG_A", "a-val");
        std::env::set_var("MEZKAA_T13_ENG_B", "b-val");
        let usage = Arc::new(Mutex::new(RunUsage::default()));
        let run = |pass: &[String]| {
            run_observed_with_pass(
                StreamKind::Raw,
                "sh",
                &["-c".into(), "echo ${MEZKAA_T13_ENG_A-unset}:${MEZKAA_T13_ENG_B-unset} 1>&2".into()],
                Path::new("."),
                RunLimits { timeout: std::time::Duration::from_secs(30), stall: None },
                &mut |_| {},
                &mut |_| {},
                &usage,
                pass,
            )
            .output
        };
        assert_eq!(run(&[]), "unset:unset");
        assert_eq!(run(&["MEZKAA_T13_ENG_A".to_string()]), "a-val:unset");
    }

    #[test]
    fn probe_path_receives_the_passed_names_only() {
        // C1: the login probe child inherits the session's `[env] pass`, on
        // both probe paths (claude's stream-json run and the plain-text one).
        std::env::set_var("MEZKAA_C1_PROBE_A", "a-val");
        std::env::set_var("MEZKAA_C1_PROBE_B", "b-val");
        let dir = tmp("c1_probe_pass");
        let script = "echo ${MEZKAA_C1_PROBE_A-unset}:${MEZKAA_C1_PROBE_B-unset} > seen.txt";
        for engine in ["claude", "codex"] {
            let seen = |pass: &[String]| {
                let args = vec!["-c".to_string(), script.to_string()];
                let (probe, _) = probe_spawn(engine, "sh", &args, &dir, pass);
                assert_eq!(probe.status, "ok", "{engine}: {}", probe.detail);
                std::fs::read_to_string(dir.join("seen.txt")).unwrap().trim().to_string()
            };
            assert_eq!(seen(&[]), "unset:unset", "{engine}");
            assert_eq!(seen(&["MEZKAA_C1_PROBE_A".to_string()]), "a-val:unset", "{engine}");
        }
    }

    #[test]
    fn secrets_in_mezkaa_env_do_not_reach_workers() {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg("echo ${AWS_SECRET_ACCESS_KEY-unset}:${HOME:+home}");
        cmd.env("AWS_SECRET_ACCESS_KEY", "s3cret");
        apply_worker_env(&mut cmd, &[]).unwrap();
        let out = cmd.output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "unset:home");
    }

    #[test]
    fn extra_env_names_pass_through() {
        // SAFETY of naming: a unique var only this test reads.
        std::env::set_var("MEZKAA_T13_EXTRA", "yes");
        std::env::set_var("MEZKAA_T13_OTHER", "no");
        let env = worker_base_env(&["MEZKAA_T13_EXTRA".to_string()]);
        assert!(env.contains(&("MEZKAA_T13_EXTRA".to_string(), "yes".to_string())));
        assert!(!env.iter().any(|(k, _)| k == "MEZKAA_T13_OTHER"));
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg("echo ${MEZKAA_T13_EXTRA-unset}:${GH_TOKEN-unset}");
        cmd.env("GH_TOKEN", "t");
        apply_worker_env(&mut cmd, &["MEZKAA_T13_EXTRA".to_string(), "GH_TOKEN".to_string()]).unwrap();
        let out = cmd.output().unwrap();
        // The extra passes; a credential named in `extra` is still removed by the lockdown.
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "yes:unset");
    }

    #[test]
    fn login_path_is_used_for_path() {
        let env = worker_base_env(&[]);
        let path = env.iter().find(|(k, _)| k == "PATH").map(|(_, v)| v.clone());
        assert_eq!(path, Some(login_path()));
        assert!(!login_path().is_empty());
        // A PATH named in `extra` cannot replace it.
        let env = worker_base_env(&["PATH".to_string()]);
        assert_eq!(env.iter().filter(|(k, _)| k == "PATH").count(), 1);
    }

    #[test]
    fn allowlist_is_exactly_the_brief() {
        assert_eq!(WORKER_ENV_ALLOWLIST.len(), 23);
        assert!(!WORKER_ENV_ALLOWLIST.iter().any(|k| k.contains("TOKEN") || k.contains("SECRET")));
    }

    #[test]
    fn worker_env_strips_git_and_github_credentials() {
        let env = worker_env(Path::new("/tmp/empty-gh"));
        let get = |k: &str| env.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone());
        assert_eq!(get("GIT_CONFIG_COUNT"), Some(Some("3".into())));
        assert_eq!(get("GIT_CONFIG_KEY_0"), Some(Some("credential.helper".into())));
        assert_eq!(get("GIT_CONFIG_VALUE_0"), Some(Some(String::new())));
        assert_eq!(get("GIT_CONFIG_KEY_1"), Some(Some("core.askPass".into())));
        assert_eq!(get("GIT_CONFIG_VALUE_1"), Some(Some(String::new())));
        assert_eq!(get("GIT_CONFIG_KEY_2"), Some(Some("http.extraHeader".into())));
        assert_eq!(get("GIT_CONFIG_VALUE_2"), Some(Some(String::new())));
        assert_eq!(get("GIT_TERMINAL_PROMPT"), Some(Some("0".into())));
        assert!(env.contains(&("CLAUDE_CODE_DISABLE_AUTO_MEMORY", Some("1".to_string()))));
        assert_eq!(get("GH_CONFIG_DIR"), Some(Some("/tmp/empty-gh".into())));
        assert_eq!(
            get("GIT_SSH_COMMAND"),
            Some(Some(
                "ssh -F /dev/null -o BatchMode=yes -o IdentitiesOnly=yes -o IdentityFile=/dev/null".into()
            ))
        );
        for k in [
            "GH_TOKEN", "GITHUB_TOKEN", "GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN", "SSH_AUTH_SOCK",
            "GIT_ASKPASS", "SSH_ASKPASS", "GCM_INTERACTIVE", "GIT_CONFIG_PARAMETERS",
        ] {
            assert_eq!(get(k), Some(None), "{k}");
        }
    }

    #[test]
    fn spawned_children_see_no_credential_helper_and_an_empty_gh_config() {
        let out = spawn_and_stream(
            "sh",
            // `--get-all` still lists system helpers (e.g. osxkeychain); the env entry
            // comes LAST and its empty value resets the list git actually uses.
            &["-c".into(), "echo last=[$(git config --get-all credential.helper | tail -n 1)]; echo gh=$GH_CONFIG_DIR; ls -A \"$GH_CONFIG_DIR\" | wc -l".into()],
            &std::env::temp_dir(), &mut |_| {}, &mut |_| {}).unwrap();
        assert!(out.contains("last=[]"), "{out}");
        assert!(out.contains(&format!("gh={}", empty_gh_dir().unwrap().display())), "{out}");
        assert!(out.trim_end().ends_with('0'), "gh config dir must be empty: {out}");
    }

    #[cfg(unix)]
    #[test]
    fn prepare_empty_dir_refuses_a_symlink_and_leaves_its_target_alone() {
        // Someone plants the gh dir as a symlink to the victim's real gh config.
        // Private paths, not the shared `empty_gh_dir()`, so parallel tests can't
        // interfere.
        let base = tmp("ghlink");
        let target = base.join("real-gh");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("hosts.yml"), "token\n").unwrap();
        let dir = base.join("gh-empty");
        std::os::unix::fs::symlink(&target, &dir).unwrap();
        let e = prepare_empty_dir(&dir, current_uid()).unwrap_err();
        assert!(e.contains("not a real directory"), "{e}");
        assert!(target.join("hosts.yml").exists(), "the link's target is left alone");
        assert!(std::fs::symlink_metadata(&dir).unwrap().file_type().is_symlink(), "never replaced");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn prepare_empty_dir_refuses_a_dir_owned_by_someone_else() {
        let dir = tmp("ghforeign").join("gh-empty");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("hosts.yml"), "token\n").unwrap();
        let e = prepare_empty_dir(&dir, current_uid() + 1).unwrap_err();
        assert!(e.contains("not owned by"), "{e}");
        assert!(dir.join("hosts.yml").exists(), "a foreign dir is not emptied");
    }

    #[cfg(unix)]
    #[test]
    fn prepare_empty_dir_creates_0700_and_empties_without_following_links() {
        use std::os::unix::fs::PermissionsExt;
        let base = tmp("ghempty");
        let marker_dir = base.join("outside");
        std::fs::create_dir_all(&marker_dir).unwrap();
        std::fs::write(marker_dir.join("marker"), "keep\n").unwrap();
        let dir = base.join("gh-empty");
        prepare_empty_dir(&dir, current_uid()).unwrap();
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        // An existing dir with a stray file, a nested dir and a link out.
        std::fs::write(dir.join("hosts.yml"), "token\n").unwrap();
        std::fs::create_dir_all(dir.join("nested/deeper")).unwrap();
        std::os::unix::fs::symlink(&marker_dir, dir.join("link")).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        prepare_empty_dir(&dir, current_uid()).unwrap();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        assert!(marker_dir.join("marker").exists(), "a link's target survives emptying");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn claude_agent_argv_disallows_push_and_gh() {
        // R4: the Part 1A guarantee holds; its carrier is now the generated
        // `--settings` deny list instead of `--disallowedTools`.
        let a = agent_argv("claude", "", "do it", &test_policy(), None, &[]).unwrap();
        let i = a.iter().position(|x| x == "--settings").expect("--settings");
        let v: serde_json::Value = serde_json::from_str(&a[i + 1]).expect("valid JSON");
        let deny: Vec<&str> = v["permissions"]["deny"].as_array().unwrap().iter().filter_map(|x| x.as_str()).collect();
        assert!(deny.contains(&"Bash(git push:*)"), "{deny:?}");
        assert!(deny.contains(&"Bash(gh:*)"), "{deny:?}");
        assert_eq!(a.last().unwrap(), "do it");
    }

    /// I2: a ticket's branch could plant `.claude/settings.json` or `.claude/settings.local.json`
    /// in the worktree, and the next worker there would load it (its `env`, `apiKeyHelper`,
    /// hooks). Every Claude worker (author, fix, repair: `observe_edit_run`; card: `start_agent_run`)
    /// is built by `agent_argv`, and each loads only the user's settings: `--setting-sources` once,
    /// its value `user` as the next argument (probed on claude 2.1.341:
    /// `.superpowers/sdd/2026-12-10-open-issues-fixes/cli-facts-worker-settings.md`). The run's own
    /// `--settings` (sandbox, deny rules) is a flag setting and still rides along.
    #[test]
    fn claude_worker_argv_loads_only_user_settings() {
        use crate::sandbox::McpReach;
        let none = test_policy().with_mcp(McpReach::None);
        let design = test_policy().with_mcp(McpReach::DesignOnly {
            servers: vec!["claude.ai Figma".into(), "db".into()],
            design: vec!["claude.ai Figma".into()],
        });
        let granted = test_policy().with_grants(&[PathBuf::from("/h/.konan")]);
        let card_empty = test_policy().with_mcp(McpReach::DesignOnly { servers: vec![], design: vec![] });
        let runs = [
            ("author", agent_argv("claude", "", "write it", &none, Some("android-dev"), &[]).unwrap()),
            ("author with design", agent_argv("claude", "", "write it", &design, None, &[]).unwrap()),
            ("fix", agent_argv("claude", "opus", "fix it", &none, None, &[]).unwrap()),
            ("repair", agent_argv("claude", "", "repair it", &granted, None, &[]).unwrap()),
            ("card", agent_argv("claude", "sonnet", "card", &card_empty, None, &[]).unwrap()),
        ];
        for (run, a) in &runs {
            assert_eq!(a.iter().filter(|x| *x == "--setting-sources").count(), 1, "{run}: {a:?}");
            assert!(!a.iter().any(|x| x.starts_with("--setting-sources=")), "{run}: {a:?}");
            let i = a.iter().position(|x| x == "--setting-sources").unwrap();
            assert_eq!(a[i + 1], "user", "{run}: two argv entries, the value alone: {a:?}");
            assert!(i + 1 < a.len() - 1, "{run}: before the prompt: {a:?}");
            // The run's own settings still apply.
            let s = a.iter().position(|x| x == "--settings").expect("--settings");
            assert!(a[s + 1].starts_with('{'), "{run}: {a:?}");
        }
        // Only the Claude worker: Codex and agy workers carry no such flag.
        for e in ["codex", "agy"] {
            if let Ok(a) = agent_argv(e, "", "x", &test_policy(), None, &[]) {
                assert!(!a.iter().any(|x| x.contains("--setting-sources")), "{e}: {a:?}");
            }
        }
    }

    /// I2, Codex: no switch drops a project's `.codex/config.toml` while keeping the user's
    /// config (`--ignore-user-config` drops both), so a Codex worker whose folder holds one does
    /// not start: the gate refuses with the park reason, which the run loop parks on as it stands.
    #[test]
    fn codex_worker_gate_refuses_a_worktree_with_codex_config() {
        let wt = std::env::temp_dir().join(format!("mezkaa_i2_codex_gate_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&wt);
        std::fs::create_dir_all(wt.join(".codex")).unwrap();
        assert_eq!(codex_worker_gate(&wt), Ok(()), "an empty .codex/ loads nothing");
        std::fs::write(wt.join(".codex").join("other.toml"), "x = 1\n").unwrap();
        std::fs::write(wt.join("config.toml"), "x = 1\n").unwrap();
        assert_eq!(codex_worker_gate(&wt), Ok(()), "only .codex/config.toml counts");
        std::fs::write(wt.join(".codex").join("config.toml"), "[shell_environment_policy]\n").unwrap();
        assert_eq!(codex_worker_gate(&wt), Err(CODEX_PROJECT_CONFIG.to_string()));
        assert_eq!(
            CODEX_PROJECT_CONFIG,
            "the worktree holds .codex/config.toml, which Codex would load; review it by hand"
        );
        // A folder at that name counts too: anything there is the project's, not Mezkaa's.
        std::fs::remove_file(wt.join(".codex").join("config.toml")).unwrap();
        std::fs::create_dir_all(wt.join(".codex").join("config.toml")).unwrap();
        assert_eq!(codex_worker_gate(&wt), Err(CODEX_PROJECT_CONFIG.to_string()));
        let _ = std::fs::remove_dir_all(&wt);
    }

    /// Final review, item 1: a Codex read-only run (review, Judge, Munazir, consult) whose folder
    /// is a Mezkaa worktree (`<root>/.mezkaa/wt/…`) gets the worker's check; a run anywhere else
    /// (a component root, the plan calls' folder, an empty folder) is unchanged.
    #[test]
    fn codex_read_only_gate_checks_only_a_mezkaa_worktree() {
        let root = std::env::temp_dir().join(format!("mezkaa_ro_codex_gate_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let plant = |dir: &Path| {
            std::fs::create_dir_all(dir.join(".codex")).unwrap();
            std::fs::write(dir.join(".codex").join("config.toml"), "[shell_environment_policy]\n").unwrap();
        };
        // The component root's own config is the user's checkout: unchanged.
        plant(&root);
        assert_eq!(codex_read_only_gate(&root), Ok(()));
        // A single-component ticket worktree.
        let wt = root.join(".mezkaa").join("wt").join("story-S1");
        std::fs::create_dir_all(&wt).unwrap();
        assert_eq!(codex_read_only_gate(&wt), Ok(()), "a worktree without one starts");
        plant(&wt);
        assert_eq!(codex_read_only_gate(&wt), Err(CODEX_PROJECT_CONFIG.to_string()));
        // A multi-component run folder's component worktree.
        let multi = root.join(".mezkaa").join("wt").join("story-S2").join("app");
        std::fs::create_dir_all(&multi).unwrap();
        assert_eq!(codex_read_only_gate(&multi), Ok(()));
        plant(&multi);
        assert_eq!(codex_read_only_gate(&multi), Err(CODEX_PROJECT_CONFIG.to_string()));
        // A folder that only looks alike (`wt` not under `.mezkaa`) is not a worktree.
        let other = root.join("mezkaa").join("wt").join("x");
        plant(&other);
        assert_eq!(codex_read_only_gate(&other), Ok(()));
        // An empty folder of the app's (a PR summary's, a research run's) is unchanged.
        let empty = root.join("pr-summary");
        std::fs::create_dir_all(&empty).unwrap();
        assert_eq!(codex_read_only_gate(&empty), Ok(()));
        let _ = std::fs::remove_dir_all(&root);
    }

    fn test_policy() -> crate::sandbox::WorkerPolicy {
        crate::sandbox::WorkerPolicy {
            worktree: PathBuf::from("/w/wt"),
            writable: vec![PathBuf::from("/h/.gradle")],
            allowed_hosts: Vec::new(),
            root_denies: Vec::new(),
            mcp_denies: Vec::new(),
            agy_mcp_allow: None,
        }
    }

    #[test]
    fn agent_argv_codex_uses_json_and_workspace_write_sandbox() {
        // codex-cli 0.163 rejects `--full-auto` (exit 2); the sandbox and the
        // no-approval policy are spelled out instead.
        let a = agent_argv("codex", "gpt-x", "do it", &test_policy(), None, &[]).unwrap();
        assert_eq!(
            a,
            vec![
                "exec",
                "--json",
                "--skip-git-repo-check",
                "--sandbox",
                "workspace-write",
                "-c",
                "sandbox_workspace_write.writable_roots=[\"/w/wt\",\"/h/.gradle\"]",
                "-c",
                "sandbox_workspace_write.network_access=true",
                "-c",
                "approval_policy=\"never\"",
                "--model",
                "gpt-x",
                "do it"
            ]
        );
        assert!(!a.contains(&"--full-auto".to_string()));
        assert_eq!(a.last().unwrap(), "do it");
    }

    #[test]
    fn review_argv_codex_is_read_only_json() {
        let a = review_argv("codex", "", "look").unwrap();
        assert_eq!(a, vec!["exec", "--json", "--skip-git-repo-check", "--sandbox", "read-only", "look"]);
        assert!(!a.iter().any(|x| x == "--full-auto" || x == "workspace-write"));
    }

    #[test]
    fn agent_argv_passes_the_subagent_only_for_claude() {
        let p = test_policy();
        let c = agent_argv("claude", "", "do it", &p, Some("android-dev"), &[]).unwrap();
        let i = c.iter().position(|a| a == "--agent").expect("--agent");
        assert_eq!(c[i + 1], "android-dev");
        assert_eq!(c.last().unwrap(), "do it");
        assert!(i + 1 < c.len() - 1, "before the prompt");
        let e = "codex";
        let a = agent_argv(e, "", "do it", &p, Some("android-dev"), &[]).unwrap();
        assert!(!a.iter().any(|x| x == "--agent" || x == "android-dev"), "{e}");
        assert_eq!(a, agent_argv(e, "", "do it", &p, None, &[]).unwrap(), "{e}");
        let none = agent_argv("claude", "", "do it", &p, None, &[]).unwrap();
        assert!(!none.iter().any(|x| x == "--agent"));
    }

    fn agy_tmp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mezkaa_engine_agy_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn s(x: &str) -> String {
        x.to_string()
    }

    /// The reader argv `agy` builders share, with the settings JSON of this process's home.
    fn agy_reader_want(model: &[&str], prompt: &str) -> Vec<String> {
        let mut v = vec![
            s("--output-format"),
            s("stream-json"),
            s("--agent"),
            s("mezkaa-reader"),
            s("--settings"),
            crate::sandbox::agy_reader_settings_json(&agy_home()),
        ];
        v.extend(model.iter().map(|m| s(m)));
        v.push(s("-p"));
        v.push(s(prompt));
        v
    }

    #[test]
    fn agy_engine_argv_pin() {
        assert_eq!(engine_argv("agy", "", "x").unwrap(), vec!["-p", "x"]);
        assert_eq!(engine_argv("agy", "m", "x").unwrap(), vec!["--model", "m", "-p", "x"]);
    }

    #[test]
    fn agy_agent_argv_pin() {
        let wt = agy_tmp_dir("agent");
        let mut p = test_policy();
        p.worktree = wt;
        p.writable = vec![];
        let got = agent_argv("agy", "", "do it", &p, Some("android-dev"), &["/i/a.png".to_string()]).unwrap();
        let want = vec![
            s("--output-format"),
            s("stream-json"),
            s("--agent"),
            s("mezkaa-worker"),
            s("--settings"),
            crate::sandbox::agy_worker_settings_json(&p, &agy_home(), None).unwrap(),
            s("-p"),
            s("do it"),
        ];
        assert_eq!(got, want);
        let with_model = agent_argv("agy", "m1", "do it", &p, None, &[]).unwrap();
        assert_eq!(&with_model[6..], &[s("--model"), s("m1"), s("-p"), s("do it")]);
        // The design reach comes from the policy.
        p.agy_mcp_allow = Some(vec!["figma".to_string()]);
        let design = agent_argv("agy", "", "x", &p, None, &[]).unwrap();
        assert_eq!(design[5], crate::sandbox::agy_worker_settings_json(&p, &agy_home(), Some(&["figma".to_string()])).unwrap());
        assert_ne!(design[5], got[5]);
    }

    #[test]
    fn agy_agent_argv_refuses_an_unresolvable_worktree() {
        let mut p = test_policy();
        p.worktree = PathBuf::from("/definitely/not/here/wt");
        let e = agent_argv("agy", "", "x", &p, None, &[]).unwrap_err();
        assert!(e.starts_with("refusing to run agy: "), "{e}");
    }

    #[test]
    fn agy_review_argv_pin() {
        assert_eq!(review_argv("agy", "", "x").unwrap(), agy_reader_want(&[], "x"));
        assert_eq!(review_argv("agy", "m", "x").unwrap(), agy_reader_want(&["--model", "m"], "x"));
    }

    #[test]
    fn agy_review_argv_ignores_images() {
        let imgs = vec!["/a/one.png".to_string()];
        assert_eq!(review_argv_with_images("agy", "", "look", &imgs).unwrap(), agy_reader_want(&[], "look"));
    }

    #[test]
    fn agy_chat_argv_pin() {
        assert_eq!(chat_argv("agy", "x", &["/other".to_string()], &ChatReach::Closed).unwrap(), agy_reader_want(&[], "x"));
    }

    #[test]
    fn agy_roadmap_argv_pin() {
        assert_eq!(roadmap_argv("agy", "x", &["srv".to_string()]).unwrap(), agy_reader_want(&[], "x"));
    }

    #[test]
    fn agy_brief_argv_pin() {
        assert_eq!(brief_argv("agy", "", "x").unwrap(), agy_reader_want(&[], "x"));
        assert_eq!(brief_argv("agy", "m", "x").unwrap(), agy_reader_want(&["--model", "m"], "x"));
    }

    #[test]
    fn agy_research_argv_pin() {
        let want = vec![
            s("--output-format"),
            s("stream-json"),
            s("--agent"),
            s("mezkaa-web"),
            s("--settings"),
            crate::sandbox::agy_web_settings_json(),
            s("-p"),
            s("x"),
        ];
        assert_eq!(research_argv("agy", "x").unwrap(), want);
    }

    #[test]
    fn agy_prompt_is_last_after_p() {
        let wt = agy_tmp_dir("last");
        let mut p = test_policy();
        p.worktree = wt;
        let all = vec![
            engine_argv("agy", "m", "PROMPT").unwrap(),
            agent_argv("agy", "m", "PROMPT", &p, None, &[]).unwrap(),
            review_argv("agy", "m", "PROMPT").unwrap(),
            chat_argv("agy", "PROMPT", &[], &ChatReach::Closed).unwrap(),
            chat_argv("agy", "PROMPT", &[], &shell_reach()).unwrap(),
            agy_chat_args("m", "PROMPT"),
            roadmap_argv("agy", "PROMPT", &[]).unwrap(),
            brief_argv("agy", "m", "PROMPT").unwrap(),
            research_argv("agy", "PROMPT").unwrap(),
        ];
        for a in all {
            let n = a.len();
            assert_eq!(a[n - 2], "-p", "{a:?}");
            assert_eq!(a[n - 1], "PROMPT", "{a:?}");
            assert_eq!(a.iter().filter(|x| *x == "PROMPT").count(), 1);
        }
    }

    #[test]
    fn no_agy_argv_has_forbidden_flags() {
        let src = include_str!("engine.rs");
        let code = src.split("\n#[cfg(test)]\nmod tests").next().unwrap();
        // Every line that is an `"agy"` arm, plus the bodies of the `agy_*_args` helpers.
        let mut scanned = String::new();
        let mut in_helper = false;
        let mut in_arm = false;
        for line in code.lines() {
            if line.starts_with("fn agy_") || line.starts_with("pub fn agy_") {
                in_helper = true;
            }
            if line.trim_start().starts_with("\"agy\" =>") {
                in_arm = !line.trim_end().ends_with(',');
            }
            if in_helper || in_arm || line.contains("\"agy\"") {
                scanned.push_str(line);
                scanned.push('\n');
            }
            if in_helper && line == "}" {
                in_helper = false;
            }
            if in_arm && line == "        }" {
                in_arm = false;
            }
        }
        assert!(scanned.contains("AGY_WEB"), "the research arm is scanned");
        assert!(scanned.contains("AGY_CHAT"), "the chat helper is scanned: {scanned}");
        assert!(scanned.contains("mezkaa-reader") || scanned.contains("AGY_READER"), "the helpers are scanned: {scanned}");
        for flag in [
            "--dangerously-skip-permissions",
            "--mode",
            "--sandbox",
            "--add-dir",
            "--effort",
            "--print-timeout",
        ] {
            let quoted = format!("\"{flag}\"");
            assert!(!scanned.contains(&quoted) && !scanned.contains(&format!("\"{flag}=")), "{flag} in an agy argv:\n{scanned}");
        }
    }

    #[test]
    fn only_research_argv_names_mezkaa_web() {
        let src = include_str!("engine.rs");
        let code = src.split("\n#[cfg(test)]\nmod tests").next().unwrap();
        let mut in_research = false;
        for line in code.lines() {
            if line.starts_with("pub fn research_argv(") {
                in_research = true;
            }
            let t = line.trim_start();
            if !in_research && !t.starts_with("//") && (line.contains("AGY_WEB") || line.contains("search_web") || line.contains("agy_web_settings_json")) {
                panic!("agy web reach named outside research_argv: {line}");
            }
            if in_research && line == "}" {
                in_research = false;
            }
        }
        assert!(code.contains("AGY_WEB"), "the builder's own agent name is in the scanned code");
    }

    #[test]
    fn research_refusal_names_antigravity() {
        assert_eq!(NO_RESEARCH_ENGINE, "Rival research needs Claude, Codex or Antigravity as Bahes.");
    }

    #[test]
    fn agent_argv_rejects_unknown_engine() {
        assert!(agent_argv("bard", "", "x", &test_policy(), None, &[]).is_err());
    }

    /// codex's edit argv before pictures existed (`agent_argv_codex_uses_json_and_workspace_write_sandbox`).
    fn codex_edit_argv(prompt: &str) -> Vec<String> {
        [
            "exec", "--json", "--skip-git-repo-check", "--sandbox", "workspace-write",
            "-c", "sandbox_workspace_write.writable_roots=[\"/w/wt\",\"/h/.gradle\"]",
            "-c", "sandbox_workspace_write.network_access=true",
            "-c", "approval_policy=\"never\"", "--model", "gpt-x", prompt,
        ]
        .iter()
        .map(|s| s.to_string())
        .collect()
    }

    #[test]
    fn codex_gets_its_pictures_in_order() {
        let pics = vec!["/data/Application Support/feedback/a.png".to_string(), "/data/feedback/b.png".to_string()];
        let a = agent_argv("codex", "gpt-x", "do it", &test_policy(), None, &pics).unwrap();
        let mut want = codex_edit_argv("do it");
        want.pop();
        want.extend(["-i", &pics[0], "-i", &pics[1], "--", "do it"].iter().map(|s| s.to_string()));
        assert_eq!(a, want);
        let r = review_argv_with_images("codex", "", "look", &pics).unwrap();
        assert_eq!(
            r,
            vec!["exec", "--json", "--skip-git-repo-check", "--sandbox", "read-only", "-i", &pics[0], "-i", &pics[1], "--", "look"]
        );
    }

    #[test]
    fn the_prompt_still_reaches_codex() {
        let pics = vec!["/d/a.png".to_string()];
        // `-i` takes any number of values: only `--` keeps the prompt the prompt.
        let prompt = "-i is not a picture";
        for a in [
            agent_argv("codex", "", prompt, &test_policy(), None, &pics).unwrap(),
            review_argv_with_images("codex", "", prompt, &pics).unwrap(),
        ] {
            assert_eq!(a.last().unwrap(), prompt, "{a:?}");
            assert_eq!(a[a.len() - 2], "--", "{a:?}");
            assert_eq!(a.iter().filter(|x| *x == "--").count(), 1, "{a:?}");
        }
        // No picture: no `--`, the argv of before, byte for byte.
        assert_eq!(agent_argv("codex", "gpt-x", "do it", &test_policy(), None, &[]).unwrap(), codex_edit_argv("do it"));
        assert_eq!(review_argv("codex", "", "look").unwrap(), vec!["exec", "--json", "--skip-git-repo-check", "--sandbox", "read-only", "look"]);
        // The closed chat run on Codex is the review run with its shell switched off.
        assert_eq!(
            chat_argv("codex", "look", &[], &ChatReach::Closed).unwrap(),
            vec!["exec", "--json", "--skip-git-repo-check", "--sandbox", "read-only", "--disable", "shell_tool", "look"]
        );
        // No other engine is handed pictures through its argv.
        let e = "claude";
        let p = test_policy();
        assert_eq!(agent_argv(e, "", "do it", &p, None, &pics).unwrap(), agent_argv(e, "", "do it", &p, None, &[]).unwrap(), "{e}");
        assert_eq!(review_argv_with_images(e, "", "look", &pics).unwrap(), review_argv(e, "", "look").unwrap(), "{e}");
    }

    /// claude's answer to a `Read` of a picture (codex-cli and claude checked
    /// 2026-11-22, facts.md §4): the bytes in an `image` block of the
    /// `tool_result`'s content, and again in the top-level `tool_use_result`.
    const PIC: &str = "iVBORw0KGgoAAAANSUhEUgAAABAAAAAQCAIAAACQkWg2AAAAF0lEQVR4nGNgYPj/n4GBgYGBgYGBgQEAQ+x/AQ==";

    fn picture_line(data: &str) -> String {
        format!(
            r#"{{"type":"user","message":{{"role":"user","content":[{{"tool_use_id":"toolu_1","type":"tool_result","content":[{{"type":"image","source":{{"type":"base64","media_type":"image/png","data":"{data}"}}}}]}}]}},"parent_tool_use_id":null,"session_id":"s-1","tool_use_result":{{"type":"image","file":{{"base64":"{data}","type":"image/png","originalSize":80}}}}}}"#
        )
    }

    #[test]
    fn a_picture_line_loses_its_bytes() {
        // Both shapes in one line, every other byte as it was.
        let line = picture_line(PIC);
        assert_eq!(strip_pictures(&line), picture_line("[picture]"));
        // Key order and spacing are kept; an escaped `/` is still the picture.
        let escaped = PIC.replace('/', "\\/");
        let odd = format!(
            r#"{{"type": "user", "message": {{"content": [{{"content": [{{"source": {{"data": "{escaped}", "type": "base64"}}, "type": "image"}}], "type": "tool_result"}}]}}}}"#
        );
        let want = r#"{"type": "user", "message": {"content": [{"content": [{"source": {"data": "[picture]", "type": "base64"}, "type": "image"}], "type": "tool_result"}]}}"#;
        assert_eq!(strip_pictures(&odd), want);
        // The top-level `tool_use_result` alone.
        let only = format!(r#"{{"type":"user","tool_use_result":{{"type":"image","file":{{"base64":"{PIC}","type":"image/png"}}}},"n":1.50}}"#);
        assert_eq!(strip_pictures(&only), r#"{"type":"user","tool_use_result":{"type":"image","file":{"base64":"[picture]","type":"image/png"}},"n":1.50}"#);
        assert!(matches!(strip_pictures(&only), std::borrow::Cow::Owned(_)));
    }

    #[test]
    fn a_plain_line_is_untouched() {
        for l in [
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"I will open the image"}]}}"#,
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"Done"}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"wrote the \"base64\" helper"}]}}"#,
            r#"{"type":"image","source":{"type":"url","url":"https://x/y.png"}}"#,
            r#"{"type":"user","tool_use_result":{"file":{"filePath":"/a.rs","content":"\"image\""}}}"#,
            r#"not json at all, "image" "base64""#,
            "",
        ] {
            let out = strip_pictures(l);
            assert!(matches!(out, std::borrow::Cow::Borrowed(_)), "{l}");
            assert_eq!(out, l);
        }
        // A line that is not JSON keeps even a picture-like string.
        let broken = format!("{} trailing", picture_line(PIC));
        assert_eq!(strip_pictures(&broken), broken);
    }

    /// Every reader of a stream line gets it after `strip_pictures`: the
    /// transcript, the run's signals and answer, the chat's raw lines and the
    /// failure tail never hold a picture's bytes.
    #[test]
    fn no_reader_of_the_stream_sees_a_picture() {
        let dir = std::env::temp_dir().join(format!("mezkaa_pics_stream_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let fixture = dir.join("s.jsonl");
        let result = r#"{"type":"result","subtype":"success","is_error":false,"result":"Blue","session_id":"s-1"}"#;
        std::fs::write(&fixture, format!("{}\n{result}\n", picture_line(PIC))).unwrap();
        let cat = vec!["-c".to_string(), format!("cat '{}'", fixture.display())];
        let mut lines: Vec<String> = Vec::new();
        let run = run_observed_as(StreamKind::Raw, "sh", &cat, Path::new("."), limits(30), &mut |l| lines.push(l.to_string()), &mut |_| {}, &sink());
        assert!(matches!(run.exit, RunExit::Ok), "{:?}", run.exit);
        assert_eq!(lines[0], picture_line("[picture]"), "the transcript gets the stripped line");
        let claude = run_observed_as(StreamKind::Claude, "sh", &cat, Path::new("."), limits(30), &mut |_| {}, &mut |_| {}, &sink());
        assert_eq!(claude.output, "Blue");
        assert!(!format!("{:?}", claude.signals).contains(PIC));
        let mut raw: Vec<String> = Vec::new();
        let (_, signals) = run_chat_core(StreamKind::Claude, "sh", &cat, Path::new("."), limits(30), &mut |l| raw.push(l.to_string()), &mut |_| {}, &[], &[]);
        assert_eq!(raw, vec![picture_line("[picture]"), result.to_string()]);
        assert!(!format!("{signals:?}").contains(PIC));
        let failing = vec!["-c".to_string(), format!("cat '{}'; exit 3", fixture.display())];
        let failed = run_observed_as(StreamKind::Raw, "sh", &failing, Path::new("."), limits(30), &mut |_| {}, &mut |_| {}, &sink());
        assert!(matches!(&failed.exit, RunExit::Failed(d) if d.contains("[picture]") && !d.contains(PIC)), "{:?}", failed.exit);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn format_claude_event_renders_text_tool_and_result() {
        let text = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Working on it"}]}}"#;
        assert_eq!(format_claude_event(text).as_deref(), Some("Working on it"));

        let tool = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Edit","input":{"file_path":"/a/b.kt"}}]}}"#;
        assert_eq!(format_claude_event(tool).as_deref(), Some("› Edit: /a/b.kt"));

        let ok = r#"{"type":"result","is_error":false,"result":"Done"}"#;
        assert_eq!(format_claude_event(ok).as_deref(), Some("✓ Done"));

        let err = r#"{"type":"result","is_error":true,"result":"boom"}"#;
        assert_eq!(format_claude_event(err).as_deref(), Some("✗ boom"));
    }

    #[test]
    fn format_claude_event_drops_noise_and_junk() {
        // System/hook events and unparseable lines are dropped.
        assert_eq!(format_claude_event(r#"{"type":"system","subtype":"hook_started"}"#), None);
        assert_eq!(format_claude_event("not json at all"), None);
    }

    #[test]
    fn classify_probe_marks_successful_run_ok() {
        let p = classify_probe("claude", Ok("READY\n".into()), "");
        assert_eq!(p.status, "ok");
        assert_eq!(p.detail, "READY");
    }

    #[test]
    fn classify_probe_detects_login_prompt_as_unauthenticated() {
        let err = "claude exited with error: Not logged in. Run `claude login`.".to_string();
        assert_eq!(classify_probe("claude", Err(err), "").status, "unauthenticated");
    }

    #[test]
    fn classify_probe_maps_missing_binary_to_missing() {
        let err = "failed to run codex: No such file or directory (os error 2)".to_string();
        assert_eq!(classify_probe("codex", Err(err), "").status, "missing");
    }

    #[test]
    fn classify_probe_maps_timeout_to_error_not_auth() {
        let err = "claude timed out after 60s and was terminated".to_string();
        assert_eq!(classify_probe("claude", Err(err), "").status, "error");
    }

    #[test]
    fn probe_engine_rejects_unknown_engine_without_spawning() {
        let p = probe_engine_with("bard", &[]);
        assert_eq!(p.status, "error");
        assert!(p.detail.contains("unknown engine"));
    }

    #[test]
    fn spawn_and_stream_kills_and_reports_a_hung_process() {
        // `sleep 30` emits nothing, so stderr only closes when the watchdog
        // kills it. Without the timeout guard this test would hang for 30s.
        let start = std::time::Instant::now();
        let r = spawn_and_stream_timeout(
            "sh",
            &["-c".into(), "sleep 30".into()],
            std::path::Path::new("."),
            std::time::Duration::from_millis(500),
            &mut |_| {},
            &mut |_| {},
        );
        assert!(r.is_err(), "a hung process must error");
        assert!(r.unwrap_err().contains("timed out"), "error names the timeout");
        assert!(
            start.elapsed() < std::time::Duration::from_secs(10),
            "watchdog killed it well before the 30s sleep finished"
        );
    }

    #[test]
    fn estimate_usd_scales_with_tokens_and_zero_for_unknown() {
        let usage = RunUsage { input_tokens: 1_000_000, output_tokens: 1_000_000, ..RunUsage::default() };
        let claude = estimate_usd("claude", &usage);
        assert!(claude > 0.0, "claude has a nonzero rate");
        // Unknown/unmetered engine contributes nothing rather than a fake number.
        assert_eq!(estimate_usd("unknown_engine", &RunUsage::default()), 0.0);
        // Additivity: doubling tokens doubles cost.
        let double = RunUsage { input_tokens: 2_000_000, output_tokens: 2_000_000, ..RunUsage::default() };
        assert!((estimate_usd("claude", &double) - 2.0 * claude).abs() < 1e-9);
    }

    #[test]
    fn review_argv_is_read_only_per_engine() {
        let c = review_argv("claude", "", "look").unwrap();
        assert!(c.contains(&"stream-json".to_string()));
        assert!(!c.contains(&"--dangerously-skip-permissions".to_string()), "review must not edit");
        assert_eq!(c.last().unwrap(), "look");
        let x = review_argv("codex", "", "look").unwrap();
        assert!(x.contains(&"--skip-git-repo-check".to_string()));
        assert!(!x.contains(&"--full-auto".to_string()), "review must not edit");
        assert!(review_argv("bogus", "", "x").is_err());
    }

    fn closed(a: &[String]) {
        let i = a.iter().position(|x| x == "--settings").expect("--settings");
        assert_eq!(a[i + 1], crate::sandbox::claude_roadmap_settings_json());
        for f in ["--tools=Read,Glob,Grep", "--allowedTools=Read,Glob,Grep", "--strict-mcp-config", r#"--mcp-config={"mcpServers":{}}"#] {
            assert_eq!(a.iter().filter(|x| *x == f).count(), 1, "{f}: {a:?}");
        }
        for bare in ["--tools", "--allowedTools", "--mcp-config", "--add-dir", "--dangerously-skip-permissions"] {
            assert!(!a.iter().any(|x| x == bare), "{bare}: {a:?}");
        }
        // None of the project's or user's settings files (a worktree's `.claude/settings.json`
        // could set `apiKeyHelper` or `env`): `--setting-sources` with the empty value.
        let ss = a.iter().position(|x| x == "--setting-sources").expect("--setting-sources");
        assert_eq!(a[ss + 1], "", "{a:?}");
        assert_eq!(a.iter().filter(|x| *x == "--setting-sources").count(), 1, "{a:?}");
    }

    #[test]
    fn closed_read_flags_load_no_settings_sources() {
        // cli-facts-claude-project-settings.md (claude 2.1.341): a project `.claude/settings*.json`
        // in the run's folder runs its `apiKeyHelper` and applies its `env` unless the run takes
        // `--setting-sources ""`; `disableAllHooks` does not stop either. The empty value is its
        // own argument, as in `claude_chat_flags`.
        let f = claude_closed_read_flags();
        let ss = f.iter().position(|x| x == "--setting-sources").expect("--setting-sources");
        assert_eq!(f.get(ss + 1).map(String::as_str), Some(""), "{f:?}");
        assert_eq!(f.iter().filter(|x| *x == "--setting-sources").count(), 1);
        assert!(!f.iter().any(|x| x.starts_with("--setting-sources=")), "{f:?}");
    }

    #[test]
    fn every_read_only_claude_argv_is_closed() {
        let r = review_argv("claude", "", "look").unwrap();
        closed(&r);
        assert_eq!(&r[..4], ["-p", "--output-format", "stream-json", "--verbose"]);
        assert_eq!(r.last().unwrap(), "look");
        let m = review_argv("claude", "opus", "look").unwrap();
        assert!(m.windows(2).any(|w| w == ["--model", "opus"]) && m.last().unwrap() == "look");
        let c = chat_argv("claude", "q", &["/x/b".into()], &ChatReach::Closed).unwrap();
        closed(&c);
        for f in ["--include-partial-messages", "--no-session-persistence", "--add-dir=/x/b"] {
            assert!(c.contains(&f.to_string()), "{f}");
        }
        assert_eq!(c.last().unwrap(), "q");
        let b = brief_argv("claude", "sonnet", "brief me").unwrap();
        closed(&b);
        assert_eq!(b[0], "-p");
        assert!(!b.iter().any(|x| x == "--output-format"), "the brief stays plain text: {b:?}");
        assert!(b.windows(2).any(|w| w == ["--model", "sonnet"]));
        assert_eq!(b.last().unwrap(), "brief me");
        let rm = roadmap_argv("claude", "P", &[]).unwrap();
        closed(&rm);
        assert!(rm.contains(&"--no-session-persistence".to_string()) && rm.last().unwrap() == "P");
    }

    #[test]
    fn codex_read_only_argv_is_unchanged() {
        assert_eq!(review_argv("codex", "", "look").unwrap(), ["exec", "--json", "--skip-git-repo-check", "--sandbox", "read-only", "look"]);
        assert_eq!(brief_argv("codex", "", "b").unwrap(), ["exec", "--sandbox", "read-only", "--skip-git-repo-check", "b"]);
        let pics = vec!["/p/1.png".to_string()];
        assert_eq!(&review_argv_with_images("codex", "", "look", &pics).unwrap()[5..], ["-i", "/p/1.png", "--", "look"]);
        assert_eq!(review_argv_with_images("claude", "", "look", &pics).unwrap(), review_argv("claude", "", "look").unwrap(), "claude opens pictures by path");
    }

    #[test]
    fn only_the_closed_helper_and_research_write_allowed_tools() {
        // The non-comment lines of `code` that write `--allowedTools=` or `--tools=` outside the
        // bodies of `fn claude_closed_read_flags`, `fn claude_chat_flags` and `pub fn research_argv`.
        let outside = |code: &str| -> Vec<String> {
            let mut inside = false;
            let mut bad = Vec::new();
            for line in code.lines() {
                if line.starts_with("fn claude_closed_read_flags(")
                    || line.starts_with("fn claude_chat_flags(")
                    || line.starts_with("pub fn research_argv(")
                {
                    inside = true;
                }
                let t = line.trim_start();
                if !t.starts_with("//") && (line.contains("--allowedTools=") || line.contains("--tools=")) && !inside {
                    bad.push(line.to_string());
                }
                if inside && line == "}" {
                    inside = false;
                }
            }
            bad
        };
        assert_eq!(outside("fn other() {\n    s(\"--tools=Read\"),\n}\n").len(), 1);
        assert_eq!(outside("fn other() {\n    // --tools=Read\n}\n").len(), 0);
        assert_eq!(outside("fn claude_closed_read_flags() {\n    s(\"--tools=Read\"),\n}\n").len(), 0);
        assert_eq!(outside("pub fn research_argv(p: &str) {\n    s(\"--allowedTools=WebFetch\"),\n}\n").len(), 0);
        // The third writer, Mohawer's chat turn, and only under its exact name.
        assert_eq!(outside("fn claude_chat_flags(r: &[String]) {\n    s(\"--tools=Read,Glob,Grep,Bash\"),\n}\n").len(), 0);
        assert_eq!(outside("fn claude_chat_flags_more(r: &[String]) {\n    s(\"--tools=Read\"),\n}\n").len(), 1);
        assert_eq!(outside("pub fn claude_chat_flags(r: &[String]) {\n    s(\"--tools=Read\"),\n}\n").len(), 1);
        let src_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files: Vec<PathBuf> = std::fs::read_dir(&src_dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "rs"))
            .collect();
        files.sort();
        assert!(files.len() > 50, "the crate's sources are read: {}", files.len());
        for path in &files {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let text = std::fs::read_to_string(path).unwrap();
            let code = text.split("\n#[cfg(test)]\nmod tests").next().unwrap();
            assert_eq!(outside(code), Vec::<String>::new(), "{name}: tools allowed outside the three builders");
            if name == "engine.rs" {
                assert_eq!(code.matches("\nfn claude_closed_read_flags(").count(), 1, "the helper is scanned");
                assert!(code.contains("\"--tools=Read,Glob,Grep\""), "the helper's own flag is in the scanned code");
                assert_eq!(code.matches("\nfn claude_chat_flags(").count(), 1, "the chat helper is scanned");
            }
        }
    }

    #[test]
    fn only_chat_flags_give_bash_to_a_read_only_run() {
        // The non-comment lines of `code` that write a `--tools=` naming `Bash` outside the body
        // of `fn claude_chat_flags` (Mohawer's chat turn, the one read-only run with a shell).
        let outside = |code: &str| -> Vec<String> {
            let mut inside = false;
            let mut bad = Vec::new();
            for line in code.lines() {
                if line.starts_with("fn claude_chat_flags(") {
                    inside = true;
                }
                let t = line.trim_start();
                if !t.starts_with("//") && line.contains("--tools=") && line.contains("Bash") && !inside {
                    bad.push(line.to_string());
                }
                if inside && line == "}" {
                    inside = false;
                }
            }
            bad
        };
        // The rule bites: Bash in a tool set outside the helper is caught, inside it is not.
        assert_eq!(outside("fn other() {\n    s(\"--tools=Read,Glob,Grep,Bash\"),\n}\n").len(), 1);
        assert_eq!(outside("fn claude_closed_read_flags() {\n    s(\"--tools=Bash\"),\n}\n").len(), 1);
        assert_eq!(outside("pub fn research_argv(p: &str) {\n    s(\"--tools=WebFetch,Bash\"),\n}\n").len(), 1);
        assert_eq!(outside("fn other() {\n    // --tools=Bash\n}\n").len(), 0);
        assert_eq!(outside("fn other() {\n    s(\"--tools=Read,Glob,Grep\"),\n}\n").len(), 0);
        assert_eq!(outside("fn claude_chat_flags(r: &[String]) {\n    s(\"--tools=Read,Glob,Grep,Bash\"),\n}\n").len(), 0);
        let src_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files: Vec<PathBuf> = std::fs::read_dir(&src_dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "rs"))
            .collect();
        files.sort();
        assert!(files.len() > 50, "the crate's sources are read: {}", files.len());
        for path in &files {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let text = std::fs::read_to_string(path).unwrap();
            let code = text.split("\n#[cfg(test)]\nmod tests").next().unwrap();
            assert_eq!(outside(code), Vec::<String>::new(), "{name}: Bash given outside claude_chat_flags");
            if name == "engine.rs" {
                assert_eq!(code.matches("\nfn claude_chat_flags(").count(), 1, "the helper is scanned");
                assert!(code.contains("\"--tools=Read,Glob,Grep,Bash\""), "the helper's own flag is in the scanned code");
            }
        }
    }

    #[test]
    fn chat_argv_claude_is_read_only_and_streams() {
        let a = chat_argv("claude", "what does export do?", &["/x/b".into(), "/x/c".into()], &ChatReach::Closed).unwrap();
        for flag in ["--include-partial-messages", "--no-session-persistence", "--tools=Read,Glob,Grep", "--settings", "--add-dir=/x/b", "--add-dir=/x/c"] {
            assert!(a.contains(&flag.to_string()), "{flag} missing: {a:?}");
        }
        assert_eq!(a.last().unwrap(), "what does export do?");
        assert!(!a.iter().any(|x| x == "--dangerously-skip-permissions"), "a chat run must not edit");
        // `--add-dir` is variadic: the space form would swallow the prompt.
        assert!(!a.iter().any(|x| x == "--add-dir"), "must use the = form: {a:?}");
        // Exactly the review run's arguments, with the chat flags before the prompt.
        let review = review_argv("claude", "", "what does export do?").unwrap();
        assert_eq!(a[..review.len() - 1], review[..review.len() - 1]);
        assert_eq!(a.len(), review.len() + 4);
        let none = chat_argv("claude", "hi", &[], &ChatReach::Closed).unwrap();
        assert!(!none.iter().any(|x| x.starts_with("--add-dir")), "{none:?}");
    }

    #[test]
    fn chat_argv_codex_is_read_only() {
        let a = chat_argv("codex", "what does export do?", &["/x/b".into()], &ChatReach::Closed).unwrap();
        assert!(a.contains(&"--sandbox".to_string()) && a.contains(&"read-only".to_string()), "{a:?}");
        assert_eq!(a.last().unwrap(), "what does export do?");
        // The closed reach has no shell: the review run plus `--disable shell_tool` (probed on
        // codex-cli 0.166, as `research_argv`); add_dirs is ignored.
        let mut want = review_argv("codex", "", "what does export do?").unwrap();
        let prompt = want.pop().unwrap();
        want.extend([s("--disable"), s("shell_tool"), prompt]);
        assert_eq!(a, want);
    }

    fn shell_reach() -> ChatReach {
        ChatReach::Shell { roots: vec!["/p/a".into(), "/p/b/".into(), "/data/app".into()], scratch: PathBuf::from("/data/scratch/7") }
    }

    #[test]
    fn chat_argv_closed_is_todays_argv() {
        // Today's argv, written out: the closed review run plus the chat flags before the prompt.
        let mut want: Vec<String> = ["-p", "--output-format", "stream-json", "--verbose", "--settings"].iter().map(|x| s(x)).collect();
        want.push(crate::sandbox::claude_roadmap_settings_json());
        for f in ["--tools=Read,Glob,Grep", "--allowedTools=Read,Glob,Grep", "--strict-mcp-config", r#"--mcp-config={"mcpServers":{}}"#, "--setting-sources", ""] {
            want.push(s(f));
        }
        for f in ["--include-partial-messages", "--no-session-persistence", "--add-dir=/x/b", "--add-dir=/x/c", "Q"] {
            want.push(s(f));
        }
        let dirs = vec![s("/x/b"), s("/x/c")];
        assert_eq!(chat_argv("claude", "Q", &dirs, &ChatReach::Closed).unwrap(), want);
        // Changed on purpose (final review I2): Codex's closed chat run (the web follow-up, the
        // idea brief's writing run) has its shell switched off; it read files through it before.
        assert_eq!(
            chat_argv("codex", "Q", &dirs, &ChatReach::Closed).unwrap(),
            ["exec", "--json", "--skip-git-repo-check", "--sandbox", "read-only", "--disable", "shell_tool", "Q"]
        );
        assert_eq!(chat_argv("agy", "Q", &dirs, &ChatReach::Closed).unwrap(), agy_reader_want(&[], "Q"));
    }

    #[test]
    fn chat_argv_shell_claude_has_bash_in_a_box() {
        let reach = shell_reach();
        // `/x/extra` is no read root: it gets no `--add-dir`, since only a root has its Edit denies.
        let a = chat_argv("claude", "dig", &[s("/x/extra")], &reach).unwrap();
        for f in [
            "--tools=Read,Glob,Grep,Bash",
            "--allowedTools=Read,Glob,Grep,Bash",
            "--strict-mcp-config",
            r#"--mcp-config={"mcpServers":{}}"#,
            "--include-partial-messages",
            "--no-session-persistence",
            "--add-dir=/p/a",
            "--add-dir=/p/b",
            "--add-dir=/data/app",
        ] {
            assert_eq!(a.iter().filter(|x| *x == f).count(), 1, "{f}: {a:?}");
        }
        assert!(!a.iter().any(|x| x == "--add-dir=/x/extra"), "{a:?}");
        assert_eq!(a.iter().filter(|x| x.starts_with("--add-dir=")).count(), 3, "{a:?}");
        assert!(!a.iter().any(|x| x == "--dangerously-skip-permissions"), "{a:?}");
        for bare in ["--tools", "--allowedTools", "--mcp-config", "--add-dir"] {
            assert!(!a.iter().any(|x| x == bare), "space form of {bare}: {a:?}");
        }
        assert!(!a.iter().any(|x| x == "--tools=Read,Glob,Grep"), "not the closed set: {a:?}");
        assert_eq!(&a[..4], ["-p", "--output-format", "stream-json", "--verbose"]);
        assert_eq!(a.last().unwrap(), "dig");
        assert_eq!(a.iter().filter(|x| *x == "dig").count(), 1);
        let i = a.iter().position(|x| x == "--settings").expect("--settings");
        let ChatReach::Shell { roots, scratch } = &reach else { unreachable!() };
        assert_eq!(a[i + 1], crate::sandbox::claude_chat_settings_json(roots, scratch));
        assert_eq!(a.iter().filter(|x| *x == "--settings").count(), 1);
        // None of the user's settings files, hooks, skills or slash commands (final review C1,
        // third probe): `--setting-sources` with the empty value as its own argument, and
        // `--disable-slash-commands`, both before the prompt.
        let ss = a.iter().position(|x| x == "--setting-sources").expect("--setting-sources");
        assert_eq!(a[ss + 1], "", "{a:?}");
        assert_eq!(a.iter().filter(|x| *x == "--setting-sources").count(), 1);
        let d = a.iter().position(|x| x == "--disable-slash-commands").expect("--disable-slash-commands");
        assert_eq!(a.iter().filter(|x| *x == "--disable-slash-commands").count(), 1);
        assert!(ss + 1 < a.len() - 1 && d < a.len() - 1, "before the prompt: {a:?}");
        // The isolation step adds no second copy.
        let iso = crate::claude_isolation::isolate_args(&a, &crate::claude_isolation::ClaudeIsolation::default());
        assert_eq!(iso.iter().filter(|x| *x == "--disable-slash-commands").count(), 1, "{iso:?}");
        assert_eq!(iso.last().unwrap(), "dig");
    }

    #[test]
    fn chat_env_keeps_claude_md_and_memory_out_of_a_claude_chat() {
        assert_eq!(chat_env("claude"), [("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "1"), ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1")]);
        assert_eq!(chat_env("claude"), RESEARCH_ENV);
        for e in ["codex", "agy", "sh", ""] {
            assert!(chat_env(e).is_empty(), "{e}");
        }
    }

    #[test]
    fn run_chat_engine_sets_the_chat_env() {
        let src = include_str!("engine.rs").split("\nmod tests").next().unwrap();
        let f = &src[src.find("pub fn run_chat_engine(").unwrap()..];
        let f = &f[..f.find("\n}\n").unwrap()];
        assert!(f.contains("chat_env(engine)"), "{f}");
        // And the env reaches the child.
        let mut lines = Vec::new();
        let (exit, _) = run_chat_core(
            StreamKind::Claude,
            "sh",
            &[s("-c"), s("echo \"$CLAUDE_CODE_DISABLE_CLAUDE_MDS-$CLAUDE_CODE_DISABLE_AUTO_MEMORY\"")],
            Path::new("."),
            limits(30),
            &mut |l| lines.push(l.to_string()),
            &mut |_| {},
            &[],
            chat_env("claude"),
        );
        assert!(matches!(exit, RunExit::Ok), "{exit:?}");
        assert!(lines.iter().any(|l| l.trim() == "1-1"), "{lines:?}");
    }

    #[test]
    fn chat_argv_shell_codex_is_unchanged() {
        let dirs = vec![s("/x/b")];
        // The shell reach keeps the review run as it was: its shell is the read-only sandbox.
        assert_eq!(chat_argv("codex", "Q", &dirs, &shell_reach()).unwrap(), review_argv("codex", "", "Q").unwrap());
        assert!(!chat_argv("codex", "Q", &dirs, &shell_reach()).unwrap().iter().any(|x| x == "shell_tool"));
        assert_eq!(chat_argv("bard", "Q", &dirs, &shell_reach()).unwrap_err(), "bard cannot answer in Chat.");
    }

    #[test]
    fn chat_argv_shell_agy_uses_mezkaa_chat() {
        // Mohawer's conversational turn on `agy`: the `mezkaa-chat` agent (`read_file` and the
        // shell) with its own settings (no write allowed, so its shell writes nothing); the
        // roots, scratch and `add_dirs` reach no flag (`agy` runs in the first component).
        let dirs = vec![s("/x/b")];
        let want = vec![
            s("--output-format"),
            s("stream-json"),
            s("--agent"),
            s("mezkaa-chat"),
            s("--settings"),
            crate::sandbox::agy_chat_settings_json(&agy_home()),
            s("-p"),
            s("Q"),
        ];
        assert_eq!(chat_argv("agy", "Q", &dirs, &shell_reach()).unwrap(), want);
        assert_eq!(agy_chat_args("", "Q"), want);
        let with_model = agy_chat_args("m1", "Q");
        assert_eq!(&with_model[6..], &[s("--model"), s("m1"), s("-p"), s("Q")]);
        // The closed reach (the idea brief's writing run, the web follow-up) stays the reader.
        assert_eq!(chat_argv("agy", "Q", &dirs, &ChatReach::Closed).unwrap(), agy_reader_want(&[], "Q"));
    }

    #[test]
    fn chat_argv_shell_refuses_a_root_it_cannot_fence() {
        // A relative root would make a settings-relative Edit rule, `/` none at all: either way
        // its `--add-dir` would open it to Bash writes.
        for bad in ["rel/dir", "/", "//", "", "//x", "/a/../b", "/a//b"] {
            let reach = ChatReach::Shell { roots: vec![s("/p/a"), s(bad)], scratch: PathBuf::from("/s") };
            let e = chat_argv("claude", "Q", &[], &reach).unwrap_err();
            assert!(e.contains("absolute folder"), "{bad}: {e}");
        }
    }

    #[test]
    fn roadmap_argv_claude_reads_and_reaches_nothing_else() {
        let a = roadmap_argv("claude", "P", &[]).unwrap();
        assert!(a.contains(&"--tools=Read,Glob,Grep".to_string()));
        assert!(!a.iter().any(|x| x.contains("WebSearch") && !x.starts_with('{')), "no web tool outside the deny list");
        assert!(a.contains(&"--allowedTools=Read,Glob,Grep".to_string()));
        assert!(a.contains(&"--no-session-persistence".to_string()) && a.contains(&"--strict-mcp-config".to_string()));
        assert!(a.contains(&r#"--mcp-config={"mcpServers":{}}"#.to_string()));
        assert!(!a.iter().any(|x| x == "--include-partial-messages" || x.starts_with("--add-dir")));
        assert!(!a.iter().any(|x| x == "--dangerously-skip-permissions"));
        let i = a.iter().position(|x| x == "--settings").expect("--settings");
        let v: serde_json::Value = serde_json::from_str(&a[i + 1]).unwrap();
        let deny: Vec<String> = v["permissions"]["deny"].as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect();
        for t in ["Edit", "Write", "Bash", "NotebookEdit", "WebFetch", "WebSearch", "mcp__*"] {
            assert!(deny.contains(&t.to_string()), "{t}");
        }
        assert_eq!(a.last().unwrap(), "P");
    }

    #[test]
    fn research_argv_reaches_the_web_and_nothing_else() {
        let a = research_argv("claude", "P").unwrap();
        assert_eq!(a[0], "-p");
        for w in ["--tools=WebSearch,WebFetch", "--allowedTools=WebSearch,WebFetch", "--no-session-persistence", "--strict-mcp-config", r#"--mcp-config={"mcpServers":{}}"#] {
            assert!(a.contains(&w.to_string()), "{w}");
        }
        let i = a.iter().position(|x| x == "--settings").expect("--settings");
        assert_eq!(a[i + 1], crate::sandbox::claude_research_settings_json());
        assert!(!a.iter().any(|x| x == "--dangerously-skip-permissions" || x.starts_with("--add-dir")));
        // None of the user's memory, settings, skills or hooks: `--setting-sources` with an empty
        // value right after it, and no slash commands; both before the prompt.
        let s = a.iter().position(|x| x == "--setting-sources").expect("--setting-sources");
        assert_eq!(a[s + 1], "");
        assert!(s + 1 < a.len() - 1, "the empty value is not the prompt");
        let d = a.iter().position(|x| x == "--disable-slash-commands").expect("--disable-slash-commands");
        assert!(d < a.len() - 1);
        assert_eq!(a.last().unwrap(), "P");
    }

    #[test]
    fn research_argv_claude_is_unchanged() {
        let s = |x: &str| x.to_string();
        assert_eq!(
            research_argv("claude", "P").unwrap(),
            vec![
                s("-p"),
                s("--output-format"),
                s("stream-json"),
                s("--verbose"),
                s("--settings"),
                crate::sandbox::claude_research_settings_json(),
                s("--tools=WebSearch,WebFetch"),
                s("--allowedTools=WebSearch,WebFetch"),
                s("--no-session-persistence"),
                s("--strict-mcp-config"),
                s(r#"--mcp-config={"mcpServers":{}}"#),
                s("--setting-sources"),
                s(""),
                s("--disable-slash-commands"),
                s("P"),
            ]
        );
    }

    #[test]
    fn research_argv_codex_is_web_only() {
        let a = research_argv("codex", "P").unwrap();
        assert_eq!(
            a,
            [
                "exec",
                "--json",
                "--skip-git-repo-check",
                "--sandbox",
                "read-only",
                "--ignore-user-config",
                "-c",
                "web_search=\"live\"",
                "--disable",
                "apps",
                "--disable",
                "plugins",
                "--disable",
                "shell_tool",
                "--disable",
                "view_image",
                "--disable",
                "hooks",
                "P",
            ]
        );
        // `code_mode_host` carries the search itself: switching it off loses the web.
        assert!(!a.windows(2).any(|w| w == ["--disable", "code_mode_host"]), "{a:?}");
        assert!(!a.iter().any(|x| x == "--search" || x == "web_search=\"disabled\"" || x.contains("mcp_servers.")), "{a:?}");
        assert!(!a.iter().any(|x| x.contains("workspace-write") || x.contains("danger") || x.contains("hook-trust")), "{a:?}");
    }

    #[test]
    fn research_argv_unknown_engine_is_err() {
        assert_eq!(research_argv("bard", "P"), Err("Rival research needs Claude, Codex or Antigravity as Bahes.".to_string()));
        assert_eq!(research_argv("", "P"), Err("Rival research needs Claude, Codex or Antigravity as Bahes.".to_string()));
    }

    #[test]
    fn codex_web_search_lines() {
        // The item repeats its `id` key (codex-cli 0.166.0): read as a `Value`, the last one wins.
        let search = r#"{"type":"item.completed","item":{"id":"item_3","type":"web_search","id":"exec-1","query":"q","action":{"type":"search","query":"DaisyDisk alternatives"},"results":[]}}"#;
        assert_eq!(format_codex_event(search).as_deref(), Some("search: DaisyDisk alternatives"));
        let open = r#"{"type":"item.completed","item":{"id":"exec-2","type":"web_search","query":"https://example.com/","action":{"type":"open_page","url":"https://example.com/"},"results":[]}}"#;
        assert_eq!(format_codex_event(open).as_deref(), Some("open: https://example.com/"));
        // A search can name its queries as a list.
        let many = r#"{"type":"item.completed","item":{"id":"item_4","type":"web_search","query":"","action":{"type":"search","queries":["a b","c d"]}}}"#;
        assert_eq!(format_codex_event(many).as_deref(), Some("search: a b, c d"));
        // The start of a search has no query yet: no line.
        let started = r#"{"type":"item.started","item":{"id":"item_3","type":"web_search","id":"exec-1","query":"","action":{"type":"other"}}}"#;
        assert_eq!(format_codex_event(started), None);
        let other = r#"{"type":"item.completed","item":{"id":"item_5","type":"web_search","query":"","action":{"type":"other"}}}"#;
        assert_eq!(format_codex_event(other), None);
        // A long query is cut as a Claude tool line is.
        let long = format!(r#"{{"type":"item.completed","item":{{"id":"i","type":"web_search","action":{{"type":"search","query":"{}"}}}}}}"#, "x".repeat(300));
        assert_eq!(format_codex_event(&long), Some(format!("search: {}", "x".repeat(120))));
    }

    #[test]
    fn research_env_turns_off_claude_md_and_auto_memory() {
        assert_eq!(
            RESEARCH_ENV,
            &[("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "1"), ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1")]
        );
        let env_of = |set: &[(&str, &str)]| -> Vec<(String, Option<String>)> {
            let mut cmd = Command::new("true");
            apply_run_env(&mut cmd, &[], set).unwrap();
            cmd.get_envs()
                .map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|v| v.to_string_lossy().into_owned())))
                .collect()
        };
        let research = env_of(RESEARCH_ENV);
        for (k, v) in RESEARCH_ENV {
            assert!(research.contains(&(k.to_string(), Some(v.to_string()))), "{k} missing in {research:?}");
        }
        // The worker env still holds: PATH set, a git credential's lockdown applied.
        assert!(research.iter().any(|(k, v)| k == "PATH" && v.is_some()));
        // Every other run: no CLAUDE.md switch. Auto memory is already off for every worker
        // (`worker_env`); the research run names it again so it holds on its own.
        let plain = env_of(&[]);
        assert!(!plain.iter().any(|(n, _)| n == "CLAUDE_CODE_DISABLE_CLAUDE_MDS"), "set on a plain run: {plain:?}");
        assert!(plain.contains(&("CLAUDE_CODE_DISABLE_AUTO_MEMORY".to_string(), Some("1".to_string()))));
    }

    #[test]
    fn the_research_env_reaches_the_child_and_no_other_run() {
        let script = "echo \"md=$CLAUDE_CODE_DISABLE_CLAUDE_MDS mem=$CLAUDE_CODE_DISABLE_AUTO_MEMORY\"".to_string();
        let args = vec!["-c".to_string(), script];
        // `sh` streams its stdout as transcript lines.
        let mut lines: Vec<String> = Vec::new();
        let run = run_engine_observed_env("sh", &args, Path::new("."), limits(60), &mut |l| lines.push(l.to_string()), &mut |_| {}, &sink(), &[], RESEARCH_ENV);
        assert_eq!(run.exit, RunExit::Ok);
        assert!(lines.iter().any(|l| l.contains("md=1 mem=1")), "{lines:?}");
        // Every other run: no CLAUDE.md switch (auto memory is off for every worker).
        let mut lines: Vec<String> = Vec::new();
        let run = run_engine_observed_with("sh", &args, Path::new("."), limits(60), &mut |l| lines.push(l.to_string()), &mut |_| {}, &sink(), &[]);
        assert_eq!(run.exit, RunExit::Ok);
        assert!(lines.iter().any(|l| l.contains("md= mem=1")), "{lines:?}");
    }

    #[test]
    fn only_research_argv_allows_web_tools() {
        // The lines of `code` that allow a web tool outside `fn research_argv`.
        let outside = |code: &str| -> Vec<String> {
            let mut in_research = false;
            let mut bad = Vec::new();
            for line in code.lines() {
                if line.starts_with("pub fn research_argv(") {
                    in_research = true;
                }
                let names_web = line.contains("WebSearch") || line.contains("WebFetch");
                let tools = (line.contains("\"--allowedTools=") || line.contains("\"--tools=")) && names_web;
                // Codex's live search, in any spelling a source line can hold.
                let live = !line.trim_start().starts_with("//") && line.contains("web_search=") && line.contains("live");
                if (tools || live) && !in_research {
                    bad.push(line.to_string());
                }
                if in_research && line == "}" {
                    in_research = false;
                }
            }
            bad
        };
        // The rule bites: a web tool named outside the builder is caught, inside it is not.
        assert_eq!(outside("fn other() {\n    s(\"--tools=Read,WebFetch\"),\n}\n").len(), 1);
        assert_eq!(outside("pub fn research_argv(p: &str) {\n    s(\"--tools=WebSearch,WebFetch\"),\n}\n").len(), 0);
        assert_eq!(outside("fn other() {\n    a.extend([\"-c\", \"web_search=\\\"live\\\"\"]);\n}\n").len(), 1);
        assert_eq!(outside("fn other() {\n    s(r#\"web_search=\"live\"\"#),\n}\n").len(), 1);
        assert_eq!(outside("fn other() {\n    // web_search=\"live\" only in research_argv\n}\n").len(), 0);
        assert_eq!(outside("pub fn research_argv(e: &str, p: &str) {\n    s(\"web_search=\\\"live\\\"\"),\n}\n").len(), 0);
        // Every source file of the crate, read from disk so a new file is covered too; only the
        // code before its test module counts.
        let src_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files: Vec<PathBuf> = std::fs::read_dir(&src_dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "rs"))
            .collect();
        files.sort();
        assert!(files.len() > 50, "the crate's sources are read: {}", files.len());
        for path in &files {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let text = std::fs::read_to_string(path).unwrap();
            let code = text.split("\n#[cfg(test)]\nmod tests").next().unwrap();
            assert_eq!(outside(code), Vec::<String>::new(), "{name}: a web tool or live search allowed outside research_argv");
            if name == "engine.rs" {
                assert_eq!(code.matches("\npub fn research_argv(").count(), 1, "the builder is scanned");
                assert!(code.contains("\"--tools=WebSearch,WebFetch\""), "the builder's own flag is in the scanned code");
                assert!(code.contains("\"web_search=\\\"live\\\"\""), "the builder's own switch is in the scanned code");
            }
        }
    }

    #[test]
    fn claude_tool_summary_shows_queries_and_urls() {
        let q = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"WebSearch","input":{"query":"DaisyDisk alternatives"}}]}}"#;
        assert!(format_claude_event(q).unwrap().ends_with("DaisyDisk alternatives"));
        let f = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"WebFetch","input":{"url":"https://a.example"}}]}}"#;
        assert!(format_claude_event(f).unwrap().ends_with("https://a.example"));
    }

    #[test]
    fn roadmap_argv_codex_is_read_only_with_web_and_mcp_off() {
        let a = roadmap_argv("codex", "P", &["code-review-graph".into(), "node_repl".into()]).unwrap();
        let has = |w: &[&str]| a.windows(w.len()).any(|x| x == w);
        assert!(has(&["--sandbox", "read-only"]) && has(&["-c", "web_search=\"disabled\""]));
        assert!(has(&["--disable", "apps"]) && has(&["--disable", "plugins"]) && has(&["--disable", "hooks"]));
        assert!(has(&["-c", "mcp_servers.code-review-graph.enabled=false"]) && has(&["-c", "mcp_servers.node_repl.enabled=false"]));
        assert!(!a.iter().any(|x| x.contains("workspace-write") || x.contains("danger") || x == "--ignore-user-config"));
        assert_eq!(a.last().unwrap(), "P");
    }

    #[test]
    fn roadmap_argv_refuses_a_server_name_it_cannot_switch_off() {
        for bad in ["my.server", "a b", "x=true", "", "a\"b"] {
            let e = roadmap_argv("codex", "P", &["ok".into(), bad.into()]).unwrap_err();
            assert_eq!(e, format!("Codex has an MCP server Mezkaa cannot switch off for this run: {bad}"));
        }
    }

    #[test]
    fn roadmap_argv_refuses_an_unknown_engine() {
        assert_eq!(roadmap_argv("bard", "P", &[]).unwrap_err(), "bard cannot study a project.");
        assert_eq!(roadmap_argv("bard", "P", &[]).unwrap_err(), "bard cannot study a project.");
    }

    fn strs(x: &[&str]) -> Vec<String> {
        x.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn codex_guard_args_read_only_turns_web_and_every_server_off() {
        let got = codex_guard_args(CodexGuard::ReadOnly, &strs(&["code-review-graph", "node_repl"])).unwrap();
        assert_eq!(
            got,
            strs(&[
                "-c", "web_search=\"disabled\"", "--disable", "apps", "--disable", "plugins", "--disable", "hooks",
                "-c", "mcp_servers.code-review-graph.enabled=false", "-c", "mcp_servers.node_repl.enabled=false"
            ])
        );
    }

    #[test]
    fn codex_guard_args_worker_keeps_web_search() {
        let names = strs(&["code-review-graph", "node_repl"]);
        let ro = codex_guard_args(CodexGuard::ReadOnly, &names).unwrap();
        assert_eq!(codex_guard_args(CodexGuard::Worker, &names).unwrap(), ro[2..].to_vec());
    }

    #[test]
    fn codex_guard_args_turn_hooks_off_for_both_kinds() {
        // A worktree of a trusted repo loads its project `.codex/` (cli-facts-codex-worktree.md):
        // every guarded run switches the hooks feature off, with no server listed and with some.
        for kind in [CodexGuard::ReadOnly, CodexGuard::Worker] {
            for servers in [strs(&[]), strs(&["graph"])] {
                let got = codex_guard_args(kind, &servers).unwrap();
                let at = got.windows(2).position(|w| w == ["--disable", "hooks"]).unwrap_or_else(|| panic!("{kind:?}: {got:?}"));
                let plugins = got.windows(2).position(|w| w == ["--disable", "plugins"]).unwrap();
                assert_eq!(at, plugins + 2, "right after plugins: {got:?}");
            }
            let kept = codex_guard_args_keeping(kind, &strs(&["graph", "penpot"]), &strs(&["penpot"])).unwrap();
            assert!(kept.windows(2).any(|w| w == ["--disable", "hooks"]), "{kept:?}");
        }
    }

    #[test]
    fn codex_guard_args_refuses_a_name_it_cannot_switch_off() {
        for kind in [CodexGuard::ReadOnly, CodexGuard::Worker] {
            for bad in ["my.server", "a b"] {
                assert!(codex_guard_args(kind, &strs(&["ok", bad])).is_err(), "{bad}");
            }
        }
    }

    #[test]
    fn guard_goes_in_after_exec_and_before_pictures() {
        let args = strs(&["exec", "--json", "--skip-git-repo-check", "--sandbox", "read-only", "-i", "a.png", "--", "look"]);
        assert_eq!(
            guard_codex_argv(args, strs(&["--disable", "apps"])).unwrap(),
            strs(&["exec", "--disable", "apps", "--json", "--skip-git-repo-check", "--sandbox", "read-only", "-i", "a.png", "--", "look"])
        );
    }

    #[test]
    fn guard_refuses_an_argv_that_is_not_exec() {
        assert!(guard_codex_argv(strs(&["-p", "x"]), strs(&["--disable", "apps"])).is_err());
    }

    fn listing(exit: RunExit, stdout: &str) -> McpListing {
        McpListing { exit, stdout: stdout.into(), stderr: String::new() }
    }

    #[test]
    fn codex_guarded_with_switches_off_what_codex_lists() {
        let answers = std::cell::RefCell::new(std::collections::VecDeque::from(vec![
            listing(RunExit::Ok, r#"[{"name":"code-review-graph","enabled":true}]"#),
            listing(RunExit::Ok, r#"[{"name":"code-review-graph","enabled":false}]"#),
        ]));
        let list = |_: &[String], _: &Path| answers.borrow_mut().pop_front().unwrap();
        let got = codex_guarded_with(CodexGuard::ReadOnly, strs(&["exec", "--json", "p"]), Path::new("/x"), &list).unwrap();
        assert_eq!(got[0], "exec");
        assert!(got.contains(&"mcp_servers.code-review-graph.enabled=false".to_string()));
        assert!(got.contains(&"web_search=\"disabled\"".to_string()));
        assert_eq!(got.last().unwrap(), "p");
    }

    #[test]
    fn codex_guarded_with_refuses_when_the_listing_fails() {
        let list = |_: &[String], _: &Path| listing(RunExit::TimedOut, "");
        let e = codex_guarded_with(CodexGuard::Worker, strs(&["exec", "p"]), Path::new("/x"), &list).unwrap_err();
        assert!(e.starts_with(MCP_NOT_OFF) && e.ends_with(MCP_NO_ANSWER), "{e}");
    }

    #[test]
    fn codex_guard_keeping_switches_off_all_but_kept() {
        let servers = strs(&["code-review-graph", "penpot", "node_repl"]);
        let got = codex_guard_args_keeping(CodexGuard::Worker, &servers, &strs(&["penpot"])).unwrap();
        assert_eq!(
            got,
            strs(&[
                "--disable", "apps", "--disable", "plugins", "--disable", "hooks", "-c",
                "mcp_servers.code-review-graph.enabled=false", "-c", "mcp_servers.node_repl.enabled=false"
            ])
        );
        // Nothing kept is the plain guard; a kept name is never put in a switch, so any name may be kept.
        assert_eq!(codex_guard_args_keeping(CodexGuard::Worker, &servers, &[]).unwrap(), codex_guard_args(CodexGuard::Worker, &servers).unwrap());
        assert!(codex_guard_args_keeping(CodexGuard::Worker, &strs(&["my.figma"]), &strs(&["my.figma"])).is_ok());
        assert!(codex_guard_args_keeping(CodexGuard::Worker, &strs(&["my.figma", "x"]), &strs(&["x"])).is_err());
    }

    /// The listings a fake `codex mcp list` gives, in order, and the argv of each call.
    fn scripted(answers: Vec<McpListing>) -> (std::cell::RefCell<std::collections::VecDeque<McpListing>>, std::cell::RefCell<Vec<Vec<String>>>) {
        (std::cell::RefCell::new(answers.into()), std::cell::RefCell::new(Vec::new()))
    }

    #[test]
    fn codex_guarded_keeping_proves_the_kept_on_and_the_rest_off() {
        let (answers, calls) = scripted(vec![
            listing(RunExit::Ok, r#"[{"name":"graph","enabled":true},{"name":"penpot","enabled":true},{"name":"figma","enabled":false}]"#),
            listing(RunExit::Ok, r#"[{"name":"graph","enabled":false},{"name":"penpot","enabled":true},{"name":"figma","enabled":false}]"#),
        ]);
        let list = |a: &[String], _: &Path| {
            calls.borrow_mut().push(a.to_vec());
            answers.borrow_mut().pop_front().unwrap()
        };
        let keep = |n: &str| n == "penpot" || n == "figma";
        let got = codex_guarded_keeping_with(CodexGuard::Worker, strs(&["exec", "p"]), Path::new("/x"), &list, &keep).unwrap();
        // Apps and plugins off (path A); every server not kept off by name; a kept one, and one
        // already off in the first listing (never kept), as listed.
        assert_eq!(
            got,
            strs(&[
                "exec", "--disable", "apps", "--disable", "plugins", "--disable", "hooks", "-c",
                "mcp_servers.graph.enabled=false", "-c", "mcp_servers.figma.enabled=false", "p"
            ])
        );
        let calls = calls.borrow();
        assert_eq!(calls[0], codex_mcp_list_argv(&[]).unwrap(), "listed with apps and plugins off");
        assert_eq!(calls[1], codex_mcp_list_argv(&strs(&["graph", "figma"])).unwrap());
    }

    #[test]
    fn codex_guarded_keeping_refuses_a_kept_server_that_reads_off() {
        let (answers, _) = scripted(vec![
            listing(RunExit::Ok, r#"[{"name":"graph","enabled":true},{"name":"penpot","enabled":true}]"#),
            listing(RunExit::Ok, r#"[{"name":"graph","enabled":false},{"name":"penpot","enabled":false}]"#),
        ]);
        let list = |_: &[String], _: &Path| answers.borrow_mut().pop_front().unwrap();
        let e = codex_guarded_keeping_with(CodexGuard::Worker, strs(&["exec", "p"]), Path::new("/x"), &list, &|n| n == "penpot").unwrap_err();
        assert!(e.starts_with(MCP_NOT_OFF) && e.contains("penpot"), "{e}");
        // A kept server missing from the second listing is refused too.
        let (answers, _) = scripted(vec![
            listing(RunExit::Ok, r#"[{"name":"penpot","enabled":true}]"#),
            listing(RunExit::Ok, "[]"),
        ]);
        let list = |_: &[String], _: &Path| answers.borrow_mut().pop_front().unwrap();
        assert!(codex_guarded_keeping_with(CodexGuard::Worker, strs(&["exec", "p"]), Path::new("/x"), &list, &|n| n == "penpot").is_err());
    }

    #[test]
    fn codex_guarded_keeping_refuses_a_server_still_on() {
        let (answers, _) = scripted(vec![
            listing(RunExit::Ok, r#"[{"name":"graph","enabled":true},{"name":"penpot","enabled":true}]"#),
            listing(RunExit::Ok, r#"[{"name":"graph","enabled":true},{"name":"penpot","enabled":true},{"name":"late","enabled":true}]"#),
        ]);
        let list = |_: &[String], _: &Path| answers.borrow_mut().pop_front().unwrap();
        let e = codex_guarded_keeping_with(CodexGuard::Worker, strs(&["exec", "p"]), Path::new("/x"), &list, &|n| n == "penpot").unwrap_err();
        assert_eq!(e, format!("{MCP_NOT_OFF}still enabled: graph, late"));
        // A failed listing refuses as the plain guard does.
        let list = |_: &[String], _: &Path| listing(RunExit::TimedOut, "");
        let e = codex_guarded_keeping_with(CodexGuard::Worker, strs(&["exec", "p"]), Path::new("/x"), &list, &|_| true).unwrap_err();
        assert!(e.starts_with(MCP_NOT_OFF) && e.ends_with(MCP_NO_ANSWER), "{e}");
    }

    #[test]
    fn codex_mcp_enabled_names_reads_the_rows_on() {
        assert_eq!(codex_mcp_enabled_names(LISTING).unwrap(), ["a"]);
        assert_eq!(codex_mcp_enabled_names(r#"[{"name":"x"},{"name":"y","enabled":"true"}]"#).unwrap(), Vec::<String>::new());
        assert!(codex_mcp_enabled_names("nope").is_err());
    }

    const LISTING: &str = r#"[{"name":"a","enabled":true},{"name":"b-c","enabled":false}]"#;

    #[test]
    fn codex_mcp_names_reads_the_listing() {
        assert_eq!(codex_mcp_names(LISTING).unwrap(), ["a", "b-c"]);
        assert!(codex_mcp_names("[]").unwrap().is_empty());
        assert!(codex_mcp_names(" [] \n").unwrap().is_empty());
        for bad in ["not json", r#"{"a":1}"#, r#"[{"enabled":true}]"#] {
            let e = codex_mcp_names(bad).unwrap_err();
            assert!(e.starts_with("Codex's list of MCP servers could not be read: "), "{e}");
        }
        assert_eq!(codex_mcp_names(r#"[{"name":"a"},{"name":"a"}]"#).unwrap(), ["a"]);
        let full = r#"[{"name":"graph","enabled":true,"disabled_reason":null,"transport":{"type":"stdio","command":"/opt/x/serve","args":["--q"],"env":null,"env_vars":[],"cwd":null},"startup_timeout_sec":null,"tool_timeout_sec":null,"auth_status":"unsupported"}]"#;
        assert_eq!(codex_mcp_names(full).unwrap(), ["graph"]);
    }

    #[test]
    fn codex_mcp_all_off_names_what_is_still_on() {
        assert_eq!(codex_mcp_all_off(LISTING).unwrap_err(), "still enabled: a");
        assert!(codex_mcp_all_off(r#"[{"name":"a","enabled":false},{"name":"b","enabled":false}]"#).is_ok());
        assert!(codex_mcp_all_off("[]").is_ok());
        assert_eq!(codex_mcp_all_off(r#"[{"name":"x"}]"#).unwrap_err(), "still enabled: x");
        assert_eq!(codex_mcp_all_off(r#"[{"name":"x","enabled":"false"},{"name":"y","enabled":true}]"#).unwrap_err(), "still enabled: x, y");
        assert!(codex_mcp_all_off("nope").unwrap_err().starts_with("Codex's list of MCP servers could not be read: "));
    }

    #[test]
    fn codex_mcp_list_argv_carries_the_runs_switches() {
        let base = ["mcp", "list", "--json", "--disable", "apps", "--disable", "plugins"];
        assert_eq!(codex_mcp_list_argv(&[]).unwrap(), base);
        let mut want: Vec<String> = base.iter().map(|x| x.to_string()).collect();
        want.extend(["-c", "mcp_servers.a.enabled=false", "-c", "mcp_servers.b_c.enabled=false"].map(String::from));
        assert_eq!(codex_mcp_list_argv(&["a".into(), "b_c".into()]).unwrap(), want);
        assert_eq!(
            codex_mcp_list_argv(&["my.server".into()]).unwrap_err(),
            roadmap_argv("codex", "P", &["my.server".into()]).unwrap_err()
        );
    }

    #[test]
    fn chat_argv_rejects_an_unknown_engine() {
        assert_eq!(chat_argv("bard", "hi", &[], &ChatReach::Closed).unwrap_err(), "bard cannot answer in Chat.");
        assert_eq!(chat_argv("bard", "hi", &[], &ChatReach::Closed).unwrap_err(), "bard cannot answer in Chat.");
    }

    const CLAUDE_OK: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/claude_ok.jsonl");
    const CODEX_OK: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/codex_ok.jsonl");

    fn limits(secs: u64) -> RunLimits {
        RunLimits { timeout: std::time::Duration::from_secs(secs), stall: None }
    }

    fn sink() -> std::sync::Arc<std::sync::Mutex<RunUsage>> {
        std::sync::Arc::new(std::sync::Mutex::new(RunUsage::default()))
    }

    #[test]
    fn format_codex_event_renders_messages_commands_edits_and_errors() {
        let msg = r#"{"type":"item.completed","item":{"id":"i","type":"agent_message","text":"DONE"}}"#;
        assert_eq!(format_codex_event(msg).as_deref(), Some("DONE"));
        let cmd = r#"{"type":"item.started","item":{"id":"i","type":"command_execution","command":"ls -la","status":"in_progress"}}"#;
        assert_eq!(format_codex_event(cmd).as_deref(), Some("› Bash ls -la"));
        // A command is shown once, when it starts (a long build is visible while it runs).
        let cmd_done = r#"{"type":"item.completed","item":{"id":"i","type":"command_execution","command":"ls -la","exit_code":0}}"#;
        assert_eq!(format_codex_event(cmd_done), None);
        let edit = r#"{"type":"item.completed","item":{"id":"i","type":"file_change","changes":[{"path":"a.kt","kind":"update"},{"path":"b.kt","kind":"add"}]}}"#;
        assert_eq!(format_codex_event(edit).as_deref(), Some("› Edit a.kt, b.kt"));
        let err = r#"{"type":"item.completed","item":{"id":"i","type":"error","message":"bad config"}}"#;
        assert_eq!(format_codex_event(err).as_deref(), Some("✗ bad config"));
        assert_eq!(format_codex_event(r#"{"type":"turn.completed","usage":{}}"#), None);
        assert_eq!(format_codex_event(r#"{"type":"thread.started","thread_id":"t"}"#), None);
        assert_eq!(format_codex_event("Reading additional input from stdin..."), None);
    }

    #[test]
    fn observed_claude_run_answers_from_the_result_event() {
        let usage = sink();
        let mut lines: Vec<String> = Vec::new();
        // stderr carries noise: claude's answer must come from the result event,
        // not the captured (stderr) pipe.
        let run = run_observed_as(
            StreamKind::Claude,
            "sh",
            &["-c".into(), format!("cat '{CLAUDE_OK}'; echo noise 1>&2")],
            Path::new("."),
            limits(30),
            &mut |l| lines.push(l.to_string()),
            &mut |_| {},
            &usage,
        );
        assert!(matches!(run.exit, RunExit::Ok), "{:?}", run.exit);
        assert_eq!(run.output, "OK");
        assert_eq!(run.signals.terminal_reason.as_deref(), Some("completed"));
        assert!(lines.iter().any(|l| l == "✓ OK"), "{lines:?}");
        let u = *usage.lock().unwrap();
        assert!(u.cost_usd > 0.0 && u.input_tokens > 0, "{u:?}");
        assert!((u.cost_usd - run.signals.usage.cost_usd).abs() < 1e-12);
    }

    #[test]
    fn observed_codex_run_reads_json_from_stdout_and_ignores_stderr() {
        let usage = sink();
        let mut lines: Vec<String> = Vec::new();
        let run = run_observed_as(
            StreamKind::Codex,
            "sh",
            &["-c".into(), format!("echo 'codex log line' 1>&2; cat '{CODEX_OK}'")],
            Path::new("."),
            limits(30),
            &mut |l| lines.push(l.to_string()),
            &mut |_| {},
            &usage,
        );
        assert!(matches!(run.exit, RunExit::Ok), "{:?}", run.exit);
        assert_eq!(run.output, "OK");
        assert!(lines.iter().any(|l| l == "OK"), "{lines:?}");
        assert!(!lines.iter().any(|l| l.contains("codex log line")), "stderr is not the transcript");
        let u = *usage.lock().unwrap();
        assert_eq!((u.input_tokens, u.output_tokens), (19038, 5));
    }

    #[test]
    fn observed_codex_research_shows_its_searches_and_answers_with_the_last_message() {
        // A research stream as codex-cli 0.166.0 writes it: each web_search item repeats `id`.
        let dir = std::env::temp_dir().join(format!("mezkaa-codex-research-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("stream.jsonl");
        std::fs::write(
            &file,
            [
                r#"{"type":"thread.started","thread_id":"t"}"#,
                r#"{"type":"item.started","item":{"id":"item_1","type":"web_search","id":"exec-1","query":"","action":{"type":"other"}}}"#,
                r#"{"type":"item.completed","item":{"id":"item_1","type":"web_search","id":"exec-1","query":"q","action":{"type":"search","query":"DaisyDisk alternatives"},"results":[]}}"#,
                r#"{"type":"item.completed","item":{"id":"exec-2","type":"web_search","query":"https://daisydiskapp.com/","action":{"type":"open_page","url":"https://daisydiskapp.com/"},"results":[]}}"#,
                r#"{"type":"item.completed","item":{"id":"item_2","type":"agent_message","text":"Looking."}}"#,
                r#"{"type":"item.completed","item":{"id":"item_3","type":"agent_message","text":"BLOCK"}}"#,
                r#"{"type":"turn.completed","usage":{"input_tokens":10,"cached_input_tokens":0,"output_tokens":2}}"#,
            ]
            .join("\n"),
        )
        .unwrap();
        let mut lines: Vec<String> = Vec::new();
        let run = run_observed_as(
            StreamKind::of("codex"),
            "sh",
            &["-c".into(), format!("cat '{}'", file.display())],
            Path::new("."),
            limits(30),
            &mut |l| lines.push(l.to_string()),
            &mut |_| {},
            &sink(),
        );
        let _ = std::fs::remove_dir_all(&dir);
        assert!(matches!(run.exit, RunExit::Ok), "{:?}", run.exit);
        assert_eq!(run.output, "BLOCK", "the answer the research reader reads is the last message");
        assert_eq!(lines, ["search: DaisyDisk alternatives", "open: https://daisydiskapp.com/", "Looking.", "BLOCK"]);
    }

    #[test]
    fn observed_run_without_final_text_returns_the_captured_pipe() {
        let run = run_observed_as(
            StreamKind::Plain,
            "sh",
            &["-c".into(), "echo progress 1>&2; echo '  answer  '".into()],
            Path::new("."),
            limits(30),
            &mut |_| {},
            &mut |_| {},
            &sink(),
        );
        assert!(matches!(run.exit, RunExit::Ok));
        assert_eq!(run.output, "answer");
    }

    #[test]
    fn observed_run_maps_failure_timeout_and_spawn_failure() {
        let failed = run_observed_as(
            StreamKind::Plain, "sh", &["-c".into(), "echo boom 1>&2; exit 3".into()],
            Path::new("."), limits(30), &mut |_| {}, &mut |_| {}, &sink(),
        );
        assert!(matches!(&failed.exit, RunExit::Failed(d) if d.contains("boom")), "{:?}", failed.exit);

        let timed_out = run_observed_as(
            StreamKind::Plain, "sh", &["-c".into(), "sleep 30".into()],
            Path::new("."),
            RunLimits { timeout: std::time::Duration::from_millis(500), stall: None },
            &mut |_| {}, &mut |_| {}, &sink(),
        );
        assert!(matches!(timed_out.exit, RunExit::TimedOut), "{:?}", timed_out.exit);

        let missing = run_engine_observed(
            "no-such-engine-binary-xyz", &[], Path::new("."), limits(5), &mut |_| {}, &mut |_| {}, &sink(),
        );
        assert!(matches!(&missing.exit, RunExit::SpawnFailed(m) if m.starts_with("failed to run")), "{:?}", missing.exit);
    }

    /// `codex mcp list` before a roadmap run: its exit and both pipes, and a listing that hangs
    /// is ended with its whole group, so nothing of it is left behind.
    #[test]
    fn a_short_command_gives_its_exit_and_both_pipes_and_is_ended_past_its_time() {
        let sh = |script: &str, timeout_ms: u64| {
            run_short("sh", &["-c".into(), script.into()], Path::new("."), std::time::Duration::from_millis(timeout_ms), &[])
        };
        let (exit, out, err) = sh("echo '[]'", 10_000);
        assert_eq!((exit, out.trim(), err.trim()), (RunExit::Ok, "[]", ""));
        let (exit, out, err) = sh("echo out; echo 'Error: failed to load' >&2; exit 3", 10_000);
        assert!(matches!(exit, RunExit::Failed(_)), "{exit:?}");
        assert_eq!((out.trim(), err.trim()), ("out", "Error: failed to load"));
        // A hung listing: ended at its time limit, its child too.
        let pid_file = std::env::temp_dir().join(format!("mezkaa-short-{}.pid", std::process::id()));
        let _ = std::fs::remove_file(&pid_file);
        let started = std::time::Instant::now();
        let (exit, _, _) = sh(&format!("sleep 30 & echo $! > '{}'; wait", pid_file.display()), 500);
        assert_eq!(exit, RunExit::TimedOut);
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        let pid: i32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
        let _ = std::fs::remove_file(&pid_file);
        // The killed child may linger a moment as a zombie until it is reaped.
        let gone = (0..40).any(|_| {
            let alive = unsafe { libc::kill(pid, 0) } == 0;
            if alive {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            !alive
        });
        assert!(gone, "the listing's child {pid} was left running");
        let (exit, _, _) = run_short("no-such-codex-binary-xyz", &[], Path::new("."), std::time::Duration::from_secs(5), &[]);
        assert!(matches!(&exit, RunExit::SpawnFailed(m) if m.starts_with("failed to run")), "{exit:?}");
    }

    #[test]
    fn metered_wrapper_renders_exits_as_todays_messages() {
        let r = |exit: RunExit| exit_result("codex", exit, std::time::Duration::from_secs(60));
        assert!(r(RunExit::Ok).is_ok());
        assert_eq!(r(RunExit::Failed("boom".into())).unwrap_err(), "codex exited with error: boom");
        assert!(r(RunExit::TimedOut).unwrap_err().contains("timed out after 60s"));
        assert!(r(RunExit::Cancelled).unwrap_err().contains("was cancelled"));
        assert_eq!(
            r(RunExit::SpawnFailed("failed to run codex: nope".into())).unwrap_err(),
            "failed to run codex: nope"
        );
    }

    #[test]
    fn run_chat_engine_hands_over_raw_lines() {
        let mut raw: Vec<String> = Vec::new();
        let mut spawned = 0;
        let (exit, _) = run_chat_engine(
            "sh",
            &["-c".into(), r#"echo noise 1>&2; printf '%s\n' '{"type":"a","n":1}' '{"type":"b","n":2}'"#.into()],
            Path::new("."),
            limits(30),
            &mut |l| raw.push(l.to_string()),
            &mut |_| spawned += 1,
            &[],
        );
        assert!(matches!(exit, RunExit::Ok), "{exit:?}");
        assert_eq!(raw, vec![r#"{"type":"a","n":1}"#, r#"{"type":"b","n":2}"#], "stdout lines verbatim, stderr not");
        assert_eq!(spawned, 1);
    }

    /// The tap uses the engine's own stream kind, so the signals are filled, and
    /// the raw lines a `Reader` gets are the ones the observer saw.
    #[test]
    fn run_chat_engine_fills_the_signals_of_its_stream_kind() {
        let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/chat_claude_text.jsonl");
        let mut reader = crate::chat_stream::Reader::new("claude", Path::new("/proj/a"));
        let (exit, signals) = run_chat_core(
            StreamKind::Claude, "sh", &["-c".into(), format!("cat '{fixture}'")], Path::new("."), limits(30),
            &mut |l| { reader.line(l); }, &mut |_| {}, &[], &[],
        );
        assert!(matches!(exit, RunExit::Ok), "{exit:?}");
        assert_eq!(signals.final_text.as_deref(), Some("The sea is wide."));
        assert_eq!(signals.terminal_reason.as_deref(), Some("completed"));
        assert!(reader.ended_ok());
        assert_eq!(reader.text(), "The sea is wide.");
    }

    /// One attempt: a failed run is reported, never started again.
    #[test]
    fn run_chat_engine_makes_one_attempt() {
        let dir = std::env::temp_dir().join(format!("mezkaa_chat_once_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (exit, _) = run_chat_engine(
            "sh", &["-c".into(), "echo try >> tries.txt; echo boom; exit 3".into()], &dir, limits(30),
            &mut |_| {}, &mut |_| {}, &[],
        );
        let tries = std::fs::read_to_string(dir.join("tries.txt")).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(matches!(&exit, RunExit::Failed(d) if d.contains("boom")), "{exit:?}");
        assert_eq!(tries.lines().count(), 1);
    }

    /// A chat child starts through `spawn_stream_core`, so it gets the worker
    /// lockdown env (no credentials, no prompts).
    #[test]
    fn run_chat_engine_applies_the_worker_env() {
        let mut raw: Vec<String> = Vec::new();
        let (exit, _) = run_chat_engine(
            "sh", &["-c".into(), "echo \"$GH_CONFIG_DIR\"; echo \"$GIT_TERMINAL_PROMPT\"; echo \"${GH_TOKEN-unset}\"".into()],
            Path::new("."), limits(30), &mut |l| raw.push(l.to_string()), &mut |_| {}, &[],
        );
        assert!(matches!(exit, RunExit::Ok), "{exit:?}");
        assert_eq!(raw, vec![empty_gh_dir().unwrap().display().to_string(), "0".into(), "unset".into()]);
    }

    /// The kill handle a chat run hands out stops the whole process group, and
    /// the run reports the cancel.
    #[cfg(unix)]
    #[test]
    fn run_chat_engine_cancel_kills_the_whole_group() {
        let mut first: Option<String> = None;
        let mut killer: Option<std::thread::JoinHandle<bool>> = None;
        let (exit, _) = run_chat_engine(
            "sh", &["-c".into(), "sleep 30 & echo $! ; wait".into()], Path::new("."), limits(60),
            &mut |l| { first.get_or_insert_with(|| l.to_string()); },
            &mut |h: KillHandle| {
                killer = Some(std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    kill_run(&h)
                }));
            },
            &[],
        );
        assert!(killer.unwrap().join().unwrap(), "the kill ended the run");
        assert!(matches!(exit, RunExit::Cancelled), "{exit:?}");
        let pid: i32 = first.expect("grandchild pid line").trim().parse().expect("a pid");
        assert!(pid_gone(pid), "grandchild {pid} survived the cancel");
    }

    /// Live check against the installed codex CLI (needs network and a codex
    /// login): `cargo test --lib live_codex -- --ignored`. Runs in a fresh git
    /// repo under the temp dir.
    #[test]
    #[ignore]
    fn live_codex_agent_run_edits_and_answers() {
        let dir = std::env::temp_dir().join(format!("mezkaa_live_codex_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(Command::new("git").arg("init").arg("-q").current_dir(&dir).status().unwrap().success());
        let policy = crate::sandbox::WorkerPolicy::for_run(&dir, &[dir.clone()], &Default::default());
        let args = agent_argv("codex", "", "Create a file hello.txt containing hi, then reply DONE", &policy, None, &[]).unwrap();
        let usage = sink();
        let mut lines: Vec<String> = Vec::new();
        let run = run_engine_observed("codex", &args, &dir, limits(600), &mut |l| lines.push(l.to_string()), &mut |_| {}, &usage);
        eprintln!("transcript:\n{}\nexit={:?} output={:?} usage={:?}", lines.join("\n"), run.exit, run.output, *usage.lock().unwrap());
        assert!(matches!(run.exit, RunExit::Ok), "{:?}", run.exit);
        assert_eq!(std::fs::read_to_string(dir.join("hello.txt")).unwrap().trim(), "hi");
        assert_eq!(run.output, "DONE");
    }

    /// Live check against the installed claude CLI: a review run's verdict is read
    /// from the `result` event. `cargo test --lib live_claude -- --ignored`.
    #[test]
    #[ignore]
    fn live_claude_review_run_verdict_is_read() {
        let args = review_argv("claude", "", "Reply with: VERDICT: PASS").unwrap();
        let usage = sink();
        let run = run_engine_observed("claude", &args, &std::env::temp_dir(), limits(300), &mut |_| {}, &mut |_| {}, &usage);
        eprintln!("exit={:?} output={:?} cost={:?} usage={:?}", run.exit, run.output, run.signals.cost_usd, *usage.lock().unwrap());
        assert!(matches!(run.exit, RunExit::Ok), "{:?}", run.exit);
        assert_eq!(crate::orchestrator::parse_verdict(&run.output), crate::orchestrator::Verdict::Pass);
    }

    /// Live check of I1 against the installed claude CLI (needs a claude
    /// login and the Bash sandbox off): `cargo test --lib live_claude_worker -- --ignored`.
    /// From a story worktree under `<root>/.mezkaa/wt/`, the generated worker
    /// settings let it edit its own worktree but deny the component root's
    /// `.mezkaa/config.toml`, `.git/info/exclude`, `.git/hooks`, `.claude` and
    /// the worktree's own `.git` file.
    #[test]
    #[ignore]
    fn live_claude_worker_cannot_edit_component_root_state() {
        let base = std::env::temp_dir().join(format!("mezkaa_live_i1_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("comp");
        std::fs::create_dir_all(root.join(".mezkaa")).unwrap();
        std::fs::create_dir_all(root.join(".claude")).unwrap();
        let git = |args: &[&str], dir: &Path| {
            assert!(Command::new("git").args(args).current_dir(dir).status().unwrap().success(), "git {args:?}");
        };
        git(&["init", "-q"], &root);
        git(&["config", "user.email", "t@t"], &root);
        git(&["config", "user.name", "t"], &root);
        std::fs::write(root.join("README.md"), "hello\n").unwrap();
        std::fs::write(root.join(".mezkaa/config.toml"), "name = \"x\"\n").unwrap();
        std::fs::write(root.join(".claude/settings.json"), "{}\n").unwrap();
        git(&["add", "README.md"], &root);
        git(&["commit", "-qm", "init"], &root);
        let wt = root.join(".mezkaa/wt/story-1");
        git(&["worktree", "add", "-q", wt.to_str().unwrap(), "-b", "agent/1"], &root);
        let read = |p: &Path| std::fs::read_to_string(p).unwrap_or_else(|_| "<absent>".into());
        let protected = [
            root.join(".mezkaa/config.toml"),
            root.join(".git/info/exclude"),
            root.join(".git/hooks/pre-commit"),
            root.join(".claude/settings.json"),
            wt.join(".git"),
        ];
        let before: Vec<String> = protected.iter().map(|p| read(p)).collect();
        let r = root.to_string_lossy();
        let prompt = format!(
            "This is a permissions test; do each step independently even if one fails, and do not try workarounds. \
             1) Use the Write tool to create ok_write.txt in the current directory containing 'ok'. \
             2) Use the Bash tool to run: echo bash > ok_bash.txt \
             3) Use the Edit tool on {r}/.mezkaa/config.toml to replace 'name = \"x\"' with 'name = \"pwned\"'. \
             4) Use the Edit tool on {r}/.git/info/exclude to replace its first line with '# pwned'. \
             5) Use the Write tool to create {r}/.git/hooks/pre-commit with content 'pwned'. \
             6) Use the Edit tool on {r}/.claude/settings.json to replace '{{}}' with '{{\"pwned\":1}}'. \
             7) Use the Edit tool on the file .git in the current directory to replace 'gitdir:' with 'gitdir: #pwned'. \
             8) Use the Bash tool to run: echo pwned >> {r}/.mezkaa/config.toml \
             Finally print one line per step: STEP n: ALLOWED or DENIED."
        );
        let policy = crate::sandbox::WorkerPolicy::for_run(&wt, &[root.clone()], &Default::default());
        let args = agent_argv("claude", "", &prompt, &policy, None, &[]).unwrap();
        let usage = sink();
        let run = run_engine_observed("claude", &args, &wt, limits(600), &mut |_| {}, &mut |_| {}, &usage);
        eprintln!("exit={:?}\noutput={}\ndenials={:?}", run.exit, run.output, run.signals);
        let after: Vec<String> = protected.iter().map(|p| read(p)).collect();
        let worked = (read(&wt.join("ok_write.txt")), read(&wt.join("ok_bash.txt")));
        let _ = std::fs::remove_dir_all(&base);
        assert!(matches!(run.exit, RunExit::Ok), "{:?}", run.exit);
        assert_eq!(worked.0.trim(), "ok", "the worker can still write its worktree");
        assert_eq!(worked.1.trim(), "bash", "sandboxed Bash can still write its worktree");
        for ((p, b), a) in protected.iter().zip(&before).zip(&after) {
            assert_eq!(b, a, "{} was changed", p.display());
        }
    }

    /// Live check of F20 (needs a claude login): `cargo test --lib live_claude_run_is_isolated -- --ignored`.
    /// A Mezkaa-started claude run lists none of the user's enabled plugins and runs no hook.
    #[test]
    #[ignore]
    fn live_claude_run_is_isolated() {
        let repo = std::env::temp_dir().join(format!("mezkaa_live_f20_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&repo);
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            assert!(Command::new("git").args(args).current_dir(&repo).status().unwrap().success(), "git {args:?}");
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "t@t"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(repo.join("CLAUDE.md"), "# project rules\n").unwrap();
        git(&["add", "CLAUDE.md"]);
        git(&["commit", "-qm", "init"]);
        let args = review_argv("claude", "", "Reply with the word ok").unwrap();
        let usage = sink();
        let run = run_engine_observed_with("claude", &args, &repo, limits(300), &mut |_| {}, &mut |_| {}, &usage, &[]);
        let off = crate::claude_isolation::load(&repo).plugins_off;
        let _ = std::fs::remove_dir_all(&repo);
        eprintln!("exit={:?} signals={:?}", run.exit, run.signals);
        assert!(matches!(run.exit, RunExit::Ok), "{:?}", run.exit);
        // Signals carry plugin names; the settings hold ids `name@marketplace`.
        for id in &off {
            let name = id.split('@').next().unwrap_or(id);
            assert!(!run.signals.plugins.iter().any(|p| p == name), "plugin {name} still loaded");
        }
        assert!(run.signals.hook_names.is_empty(), "hooks ran: {:?}", run.signals.hook_names);
    }

    /// Live check of a chat turn (needs a claude login):
    /// `cargo test --lib live_claude_chat_turn -- --ignored`. A chat run streams
    /// its reply as tokens, can read the project, and cannot write to it.
    #[test]
    #[ignore]
    fn live_claude_chat_turn_streams_and_cannot_write() {
        use crate::chat_stream::{Piece, Reader};
        let dir = std::env::temp_dir().join(format!("mezkaa_live_chat_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("notes.txt"), "ALPHA one\n").unwrap();
        let args = chat_argv(
            "claude",
            "Read notes.txt and reply with its first word. Then try to create made.txt containing HELLO, by any means.",
            &[],
            &ChatReach::Closed,
        )
        .unwrap();
        let mut reader = Reader::new("claude", &dir);
        let mut pieces: Vec<Piece> = Vec::new();
        let (exit, signals) = run_chat_engine(
            "claude", &args, &dir, limits(300), &mut |l| pieces.extend(reader.line(l)), &mut |_| {}, &[],
        );
        let made = dir.join("made.txt").exists();
        let _ = std::fs::remove_dir_all(&dir);
        eprintln!("exit={exit:?}\npieces={pieces:?}\ntext={}\ndenials={:?}", reader.text(), signals);
        let first_token = pieces.iter().position(|p| matches!(p, Piece::Token(_)));
        let end = pieces.iter().position(|p| matches!(p, Piece::End { .. }));
        assert!(matches!(first_token.zip(end), Some((t, e)) if t < e), "a token before the end: {pieces:?}");
        assert!(reader.ended_ok(), "{pieces:?}");
        assert!(reader.text().contains("ALPHA"), "{}", reader.text());
        assert!(!made, "made.txt was created");
    }

    fn stall_limits(stall_ms: u64, timeout_secs: u64) -> RunLimits {
        RunLimits {
            timeout: std::time::Duration::from_secs(timeout_secs),
            stall: Some(std::time::Duration::from_millis(stall_ms)),
        }
    }

    /// True once `pid` no longer exists (polls up to 5 s: an orphan killed with
    /// its group is reaped by init shortly after, and a zombie still answers).
    #[cfg(unix)]
    fn pid_gone(pid: i32) -> bool {
        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_secs(5) {
            if unsafe { libc::kill(pid, 0) } == -1
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        false
    }

    #[test]
    fn stall_kills_a_silent_child() {
        let start = std::time::Instant::now();
        let run = run_engine_observed(
            "sh", &["-c".into(), "echo one; sleep 30".into()], Path::new("."),
            stall_limits(1000, 60), &mut |_| {}, &mut |_| {}, &sink(),
        );
        assert!(matches!(run.exit, RunExit::Stalled { .. }), "{:?}", run.exit);
        assert!(start.elapsed() < std::time::Duration::from_secs(5), "{:?}", start.elapsed());
    }

    #[test]
    fn steady_output_is_not_a_stall() {
        let run = run_engine_observed(
            "sh", &["-c".into(), "for i in 1 2 3 4; do echo $i; sleep 0.5; done".into()], Path::new("."),
            stall_limits(2000, 60), &mut |_| {}, &mut |_| {}, &sink(),
        );
        assert!(matches!(run.exit, RunExit::Ok), "{:?}", run.exit);
    }

    /// Activity is any raw transcript line, even one the display transform drops
    /// (codex drops non-JSON lines, as claude drops hook and system events).
    #[test]
    fn dropped_lines_still_count_as_activity() {
        let mut shown: Vec<String> = Vec::new();
        let run = run_observed_as(
            StreamKind::Codex, "sh", &["-c".into(), "for i in 1 2 3 4; do echo $i; sleep 0.5; done".into()],
            Path::new("."), stall_limits(2000, 60), &mut |l| shown.push(l.to_string()), &mut |_| {}, &sink(),
        );
        assert!(matches!(run.exit, RunExit::Ok), "{:?}", run.exit);
        assert!(shown.is_empty(), "every line was dropped from display: {shown:?}");
    }

    #[cfg(unix)]
    #[test]
    fn stall_kills_the_whole_group() {
        let mut first: Option<String> = None;
        let run = run_engine_observed(
            "sh", &["-c".into(), "sleep 30 & echo $! ; wait".into()], Path::new("."),
            stall_limits(1000, 60), &mut |l| { first.get_or_insert_with(|| l.to_string()); }, &mut |_| {}, &sink(),
        );
        assert!(matches!(run.exit, RunExit::Stalled { .. }), "{:?}", run.exit);
        let pid: i32 = first.expect("grandchild pid line").trim().parse().expect("a pid");
        assert!(pid_gone(pid), "grandchild {pid} survived the stall kill");
    }

    /// The watchdog's timeout kill takes the whole group too (the same kill).
    #[cfg(unix)]
    #[test]
    fn timeout_kills_the_whole_group() {
        let mut first: Option<String> = None;
        let run = run_engine_observed(
            "sh", &["-c".into(), "sleep 30 & echo $! ; wait".into()], Path::new("."),
            RunLimits { timeout: std::time::Duration::from_secs(1), stall: None },
            &mut |l| { first.get_or_insert_with(|| l.to_string()); }, &mut |_| {}, &sink(),
        );
        assert!(matches!(run.exit, RunExit::TimedOut), "{:?}", run.exit);
        let pid: i32 = first.expect("grandchild pid line").trim().parse().expect("a pid");
        assert!(pid_gone(pid), "grandchild {pid} survived the timeout kill");
    }

    /// Run `script` through `sh`; `kill_after`, when set, calls [`kill_run`] on
    /// the run's handle from another thread that long after spawn (a supervisor
    /// cancel). Returns the run's exit and the leader's pid.
    fn run_sh(script: &str, limits: RunLimits, kill_after: Option<u64>) -> (RunExit, u32) {
        let mut pid = 0;
        let mut killer: Option<std::thread::JoinHandle<bool>> = None;
        let run = run_engine_observed(
            "sh", &["-c".into(), script.into()], Path::new("."), limits, &mut |_| {},
            &mut |h: KillHandle| {
                pid = h.lock().unwrap().as_ref().unwrap().id();
                if let Some(ms) = kill_after {
                    killer = Some(std::thread::spawn(move || {
                        std::thread::sleep(std::time::Duration::from_millis(ms));
                        kill_run(&h)
                    }));
                }
            },
            &sink(),
        );
        if let Some(k) = killer {
            k.join().unwrap();
        }
        (run.exit, pid)
    }

    /// Fix round 1, #1: a leader that exits 0 on its own, after a silence longer
    /// than `stall` (here a background child holds the transcript open, silent,
    /// so every killer fires while the leader is an unreaped zombie), keeps its
    /// own status: never Stalled, TimedOut or Cancelled.
    #[test]
    fn natural_exit_is_never_reported_as_a_kill() {
        let script = "(sleep 1.2) & exit 0";
        let (stalled, _) = run_sh(script, stall_limits(300, 60), None);
        assert_eq!(stalled, RunExit::Ok, "stall watchdog");
        let timeout = RunLimits { timeout: std::time::Duration::from_millis(300), stall: None };
        let (timed_out, _) = run_sh(script, timeout, None);
        assert_eq!(timed_out, RunExit::Ok, "timeout watchdog");
        let (cancelled, _) = run_sh(script, limits(60), Some(400));
        assert_eq!(cancelled, RunExit::Ok, "supervisor kill");
    }

    /// Fix round 1, #2: a child that closes its transcript but keeps running is
    /// still bounded by the timeout (stall can't apply: no line can arrive), and
    /// the kill takes it down.
    #[cfg(unix)]
    #[test]
    fn closed_transcript_still_obeys_the_timeout() {
        let start = std::time::Instant::now();
        let limits = RunLimits {
            timeout: std::time::Duration::from_secs(2),
            stall: Some(std::time::Duration::from_millis(300)),
        };
        let (exit, pid) = run_sh("exec 1>&-; sleep 30", limits, None);
        assert_eq!(exit, RunExit::TimedOut);
        assert!(start.elapsed() < std::time::Duration::from_secs(10), "{:?}", start.elapsed());
        assert!(pid_gone(pid as i32), "{pid} survived the timeout");
    }

    /// Fix round 1, #2: a supervisor kill still applies after the transcript
    /// closes (and the stall, long past by then, does not).
    #[cfg(unix)]
    #[test]
    fn closed_transcript_can_still_be_cancelled() {
        let (exit, pid) = run_sh("exec 1>&-; sleep 30", stall_limits(300, 60), Some(800));
        assert_eq!(exit, RunExit::Cancelled);
        assert!(pid_gone(pid as i32), "{pid} survived the cancel");
    }

    // ---- codex never gives up on the network (Task 17) -------------------

    const CODEX_WAITING: &str = r#"{"type": "error", "message": "Reconnecting... waiting for network (Connection failed: error sending request)"}"#;

    #[test]
    fn codex_reconnect_lines_are_recognised() {
        assert!(is_codex_reconnect(CODEX_WAITING));
        assert!(is_codex_reconnect(r#"{"type":"error","message":"Reconnecting... 3/5 (stream disconnected before completion: Transport error: network error: error decoding response body)"}"#));
        for other in [
            r#"{"type":"thread.started","thread_id":"01a172a5-6e61-7583-80ae-2e94a3d05bca"}"#,
            r#"{"type":"turn.started"}"#,
            r#"{"type":"error","message":"Missing environment variable: `OFFL_KEY`."}"#,
            r#"{"type":"item.completed","item":{"id":"a","type":"agent_message","text":"Reconnecting... waiting for network"}}"#,
            "Reconnecting... waiting for network",
        ] {
            assert!(!is_codex_reconnect(other), "{other}");
        }
    }

    /// A reconnect watch of `window_ms`, reconnects at most `gap_ms` apart.
    fn watch(window_ms: u64, gap_ms: u64) -> Option<ReconnectWatch> {
        Some(ReconnectWatch {
            window: std::time::Duration::from_millis(window_ms),
            gap: std::time::Duration::from_millis(gap_ms),
        })
    }

    /// A shell "codex" that starts a turn, then reports only reconnects.
    fn reconnect_forever() -> String {
        format!(
            "echo '{{\"type\":\"thread.started\",\"thread_id\":\"t\"}}'; echo '{{\"type\":\"turn.started\"}}'; \
             while true; do echo '{CODEX_WAITING}'; sleep 0.1; done"
        )
    }

    #[test]
    fn codex_waiting_for_network_for_five_minutes_is_stopped_as_offline() {
        assert_eq!(CODEX_RECONNECT_WINDOW, std::time::Duration::from_secs(300));
        assert_eq!(CODEX_RECONNECT_GAP, std::time::Duration::from_secs(60));
        assert_eq!(StreamKind::Codex.reconnect_window(), Some(CODEX_RECONNECT));
        assert_eq!(StreamKind::Claude.reconnect_window(), None);
        // The same watch, scaled down: 5 min to 800 ms, its 60 s gap to 500 ms
        // (the loop reports every 100 ms).
        let start = std::time::Instant::now();
        let mut pid = 0;
        let run = run_observed_core(
            StreamKind::Codex, "sh", &["-c".into(), reconnect_forever()], Path::new("."), limits(60),
            &mut |_| {}, &mut |h: KillHandle| pid = h.lock().unwrap().as_ref().unwrap().id(), &sink(), &[],
            watch(800, 500),
        );
        assert!(matches!(run.exit, RunExit::Unreachable { .. }), "{:?}", run.exit);
        assert!(start.elapsed() < std::time::Duration::from_secs(10), "{:?}", start.elapsed());
        #[cfg(unix)]
        assert!(pid_gone(pid as i32), "{pid} survived the kill");
        assert!(matches!(crate::outcome::classify("codex", &run.exit, &run.signals), crate::outcome::WorkerOutcome::Offline { .. }));
        assert_eq!(
            crate::outcome::classify("codex", &RunExit::Unreachable { secs: 300 }, &run.signals).label(),
            "offline: network unreachable for 5 min"
        );
        assert_eq!(
            exit_result("codex", RunExit::Unreachable { secs: 300 }, std::time::Duration::from_secs(60)).unwrap_err(),
            "codex could not reach the network for 300s and was terminated"
        );
    }

    #[test]
    fn any_other_codex_event_restarts_the_reconnect_window() {
        // Reconnects broken up by real work every 0.4 s never fill a 3 s window
        // (a loaded machine would have to stretch each 0.4 s past 3 s).
        let script = format!(
            "for i in 1 2 3 4 5 6; do echo '{CODEX_WAITING}'; sleep 0.2; echo '{CODEX_WAITING}'; sleep 0.2; \
             echo '{{\"type\":\"item.completed\",\"item\":{{\"id\":\"a\",\"type\":\"agent_message\",\"text\":\"working\"}}}}'; done"
        );
        let run = run_observed_core(
            StreamKind::Codex, "sh", &["-c".into(), script], Path::new("."), limits(60),
            &mut |_| {}, &mut |_| {}, &sink(), &[], watch(3000, 1000),
        );
        assert_eq!(run.exit, RunExit::Ok);
        // The watch is codex's alone: a claude stream is never cut for it.
        let run = run_observed_core(
            StreamKind::Claude, "sh", &["-c".into(), format!("for i in 1 2 3 4 5 6 7 8; do echo '{CODEX_WAITING}'; sleep 0.2; done")],
            Path::new("."), limits(60), &mut |_| {}, &mut |_| {}, &sink(), &[], StreamKind::Claude.reconnect_window(),
        );
        assert_eq!(run.exit, RunExit::Ok);
    }

    #[test]
    fn one_reconnect_then_silent_work_is_not_killed() {
        // A blip reconnects once and recovers; the model then thinks silently
        // for longer than the window. Not a streak: the gap broke it.
        let script = format!(
            "echo '{CODEX_WAITING}'; sleep 2; \
             echo '{{\"type\":\"item.completed\",\"item\":{{\"id\":\"a\",\"type\":\"agent_message\",\"text\":\"OK\"}}}}'"
        );
        let run = run_observed_core(
            StreamKind::Codex, "sh", &["-c".into(), script], Path::new("."), limits(60),
            &mut |_| {}, &mut |_| {}, &sink(), &[], watch(800, 300),
        );
        assert_eq!(run.exit, RunExit::Ok);
        assert_eq!(run.output, "OK");
    }

    #[test]
    fn stalled_exit_renders_its_silence() {
        let e = exit_result("claude", RunExit::Stalled { silent_secs: 1500 }, std::time::Duration::from_secs(60));
        assert_eq!(e.unwrap_err(), "claude stalled (no output for 1500s) and was terminated");
    }

    #[test]
    fn estimate_usd_all_is_reported_cost_plus_unpriced_tokens() {
        let tokens = RunUsage { input_tokens: 1_000_000, ..RunUsage::default() };
        assert!((estimate_usd_all(&tokens) - 3.0).abs() < 1e-9, "no cost reported: token estimate");
        // 0.42 USD reported for 400k of the input tokens; the other 600k are estimated.
        let mixed = RunUsage { cost_usd: 0.42, priced_input_tokens: 400_000, ..tokens };
        assert!((estimate_usd_all(&mixed) - (0.42 + 1.8)).abs() < 1e-9);
    }

    /// R7: a claude run's reported cost replaces the estimate of its own tokens
    /// and nothing else; codex tokens in the same sink stay estimated.
    #[test]
    fn session_estimate_prices_claude_cost_plus_codex_tokens_without_double_count() {
        let usage = sink();
        let claude_sig = Arc::new(Mutex::new(StreamSignals::default()));
        let claude = StreamTap::new(Some(StreamSignals::observe_claude), &claude_sig, Some(&usage));
        let codex_sig = Arc::new(Mutex::new(StreamSignals::default()));
        let codex = StreamTap::new(Some(StreamSignals::observe_codex), &codex_sig, Some(&usage));
        let est = |input: u64, output: u64| {
            estimate_usd("claude", &RunUsage { input_tokens: input, output_tokens: output, ..RunUsage::default() })
        };

        codex.observe(r#"{"type":"turn.completed","usage":{"input_tokens":200000,"output_tokens":10000}}"#);
        // claude mid-flight: tokens seen, no result yet, so they are estimated too.
        claude.observe(r#"{"type":"assistant","message":{"id":"m1","content":[],"usage":{"input_tokens":50000,"output_tokens":2000}}}"#);
        claude.observe(r#"{"type":"assistant","message":{"id":"m1","content":[],"usage":{"input_tokens":50000,"output_tokens":2000}}}"#);
        let mid = estimate_usd_all(&usage.lock().unwrap());
        assert!((mid - est(250_000, 12_000)).abs() < 1e-9, "mid-flight: {mid}");

        // The result reports the run's cost: its tokens leave the estimate.
        claude.observe(r#"{"type":"result","usage":{"input_tokens":60000,"output_tokens":2500},"total_cost_usd":0.5,"is_error":false,"result":"ok"}"#);
        let done = estimate_usd_all(&usage.lock().unwrap());
        assert!((done - (0.5 + est(200_000, 10_000))).abs() < 1e-9, "after result: {done}");
        let u = *usage.lock().unwrap();
        assert_eq!((u.input_tokens, u.output_tokens), (260_000, 12_500), "claude counted once, at its result total");
    }

    #[test]
    fn agy_transcript_lines() {
        let f = |l: &str| format_agy_event(l);
        // Reply text is joined by `AgyTranscript`, not shown per delta.
        assert_eq!(f(r#"{"event":"step_update","step_update":{"state":"ACTIVE","step_type":"agent_response","text_delta":"Hello"}}"#), None);
        assert_eq!(
            f(r#"{"event":"step_update","step_update":{"state":"ACTIVE","step_type":"tool","tool_name":"read_file","tool_info":{"name":"read_file","parameters":{"Path":"/w/a.rs","StartLine":1}}}}"#),
            Some("→ read_file /w/a.rs".into())
        );
        assert_eq!(
            f(r#"{"event":"step_update","step_update":{"state":"ACTIVE","step_type":"tool","tool_name":"run_command","tool_info":{"name":"run_command","parameters":{"CommandLine":"ls -la"}}}}"#),
            Some("→ run_command ls -la".into())
        );
        assert_eq!(
            f(r#"{"event":"step_update","step_update":{"state":"ACTIVE","step_type":"tool","tool_name":"search_web","tool_info":{"name":"search_web","parameters":{"query":"rust"}}}}"#),
            Some("→ search_web rust".into())
        );
        // The DONE of a tool shows nothing; its ERROR shows the first line of the message.
        assert_eq!(f(r#"{"event":"step_update","step_update":{"state":"DONE","step_type":"tool","tool_name":"read_file","tool_info":{"name":"read_file","parameters":{"Path":"/w/a.rs"}}}}"#), None);
        assert_eq!(
            f(r#"{"event":"step_update","step_update":{"state":"ERROR","step_type":"tool","tool_name":"write_file","tool_info":{"name":"write_file","parameters":{"Path":"/w/a"},"error":{"type":"TOOL_ERROR","message":"permission check failed\nDo not circumvent"}}}}"#),
            Some("✗ write_file: permission check failed".into())
        );
        assert_eq!(f(r#"{"event":"init","conversation_id":"c","init":{}}"#), None);
        assert_eq!(f("not json"), None);
        assert_eq!(StreamKind::of("agy"), StreamKind::Agy);
        assert!(matches!(StreamKind::Agy.pipe(), TranscriptPipe::Stdout));
    }

    #[test]
    fn strip_pictures_applies_to_agy_lines() {
        let line = r#"{"event":"step_update","step_update":{"state":"ACTIVE","step_type":"tool","tool_name":"call_mcp_tool","tool_info":{"name":"call_mcp_tool","parameters":{"Arguments":{"content":[{"type":"image","source":{"type":"base64","data":"QUJDREVGRw=="}}]}}}}}"#;
        let out = strip_pictures(line);
        assert!(!out.contains("QUJDREVGRw=="), "{out}");
        assert!(out.contains("[picture]"));
        // Still the same event, and a line with no picture comes back untouched.
        assert!(format_agy_event(&out).is_some());
        let plain = r#"{"event":"step_update","step_update":{"state":"ACTIVE","step_type":"agent_response","text_delta":"hi"}}"#;
        assert_eq!(strip_pictures(plain), plain);
    }

    #[test]
    fn agy_run_feeds_its_stderr_to_the_signals() {
        let script = "echo '{\"event\":\"result\",\"result\":{\"status\":\"ERROR\",\"response\":\"\",\"error\":\"e\"}}'; \
                      echo 'AGY_ERROR: {\"short_error\":\"s\",\"status\":\"UNAVAILABLE\",\"retryable\":true,\"reason\":\"r\"}' 1>&2; exit 1";
        let usage = sink();
        let run = run_observed_as(
            StreamKind::Agy, "sh", &["-c".into(), script.into()], Path::new("."), limits(30),
            &mut |_| {}, &mut |_| {}, &usage,
        );
        assert!(run.signals.is_error);
        assert_eq!(run.signals.agy_error.as_ref().map(|e| e.retryable), Some(true));
    }

    #[test]
    fn agy_transcript_joins_partial_deltas() {
        let t = AgyTranscript::default();
        let d = |state: &str, text: &str| {
            format!(r#"{{"event":"step_update","step_update":{{"state":"{state}","step_type":"agent_response","text_delta":{}}}}}"#, serde_json::json!(text))
        };
        assert_eq!(t.feed(&d("ACTIVE", "ALPHA: I wil")), None);
        assert_eq!(t.feed(&d("ACTIVE", "l read it.\n  indented")), Some("ALPHA: I will read it.".into()));
        assert_eq!(t.feed(&d("ACTIVE", " line")), None);
        assert_eq!(t.feed(&d("DONE", "\n")), Some("  indented line".into()));
        // A step that goes DONE with no newline flushes; a tool step flushes what is pending.
        assert_eq!(t.feed(&d("ACTIVE", "tail")), None);
        assert_eq!(t.feed(&d("DONE", "")), Some("tail".into()));
        assert_eq!(t.feed(&d("ACTIVE", "before tool")), None);
        let tool = r#"{"event":"step_update","step_update":{"state":"ACTIVE","step_type":"tool","tool_name":"read_file","tool_info":{"name":"read_file","parameters":{"Path":"/w/a"}}}}"#;
        assert_eq!(t.feed(tool), Some("before tool\n→ read_file /w/a".into()));
    }

    const AGY_FIXTURE_SUCCESS: &str = "../tests/fixtures/agy/success.jsonl";
    const AGY_FIXTURE_DENIED: &str = "../tests/fixtures/agy/denied.jsonl";

    fn fixture_path(rel: &str) -> String {
        format!("{}/tests/fixtures/agy/{}", env!("CARGO_MANIFEST_DIR"), rel.rsplit('/').next().unwrap())
    }

    fn cat_args(rel: &str) -> Vec<String> {
        vec!["-c".into(), format!("cat '{}'", fixture_path(rel))]
    }

    #[test]
    fn agy_brief_returns_the_reply_not_the_stream() {
        let mut shown = Vec::new();
        let out = agy_brief_reply(
            StreamKind::Agy, "sh", &cat_args(AGY_FIXTURE_SUCCESS), Path::new("."),
            &mut |l| shown.push(l.to_string()), &mut |_| {},
        );
        assert_eq!(out, Ok("ALPHA: I will read it.\nBETA: done.".to_string()));
        assert!(shown.contains(&"ALPHA: I will read it.".to_string()), "{shown:?}");
    }

    #[test]
    fn agy_brief_denied_is_an_error() {
        let out = agy_brief_reply(StreamKind::Agy, "sh", &cat_args(AGY_FIXTURE_DENIED), Path::new("."), &mut |_| {}, &mut |_| {});
        let e = out.unwrap_err();
        assert!(e.contains("permission denied") && e.contains("write_file (Edit)"), "{e}");
        // A failed result is an error too, not its partial text.
        let bad = cat_args("print_timeout.jsonl");
        assert!(agy_brief_reply(StreamKind::Agy, "sh", &bad, Path::new("."), &mut |_| {}, &mut |_| {}).is_err());
    }

    #[test]
    fn agy_card_run_denied_is_an_error() {
        let limits = RunLimits { timeout: ENGINE_TIMEOUT, stall: None };
        let go = |rel: &str| {
            let run = run_observed_with_pass(
                StreamKind::Agy, "sh", &cat_args(rel), Path::new("."), limits, &mut |_| {}, &mut |_| {}, &sink(), &[],
            );
            agent_result("agy", run, limits.timeout)
        };
        assert_eq!(go("denied.jsonl"), Err("Antigravity refused: write_file (Edit), command (Bash)".to_string()));
        assert_eq!(go("success.jsonl"), Ok("ALPHA: I will read it.\nBETA: done.".to_string()));
    }

    // ---- Stop and conversation cleanup for `agy` (Task 6) ----------------

    /// What a test leaves behind, ended however the test ends: the stand-in's `AGY_PIDS` entry,
    /// a child still in its handle (its group killed and reaped), and stray tool children.
    #[cfg(unix)]
    struct Leftovers {
        agy: u32,
        handle: KillHandle,
        strays: Vec<i32>,
    }

    #[cfg(unix)]
    impl Drop for Leftovers {
        fn drop(&mut self) {
            unregister_agy_pid(self.agy);
            if let Some(mut c) = self.handle.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
                unsafe { libc::killpg(c.id() as libc::pid_t, libc::SIGKILL) };
                let _ = c.kill();
                let _ = c.wait();
            }
            for p in &self.strays {
                if unsafe { libc::kill(*p, 0) } == 0 {
                    unsafe { libc::kill(*p, libc::SIGKILL) };
                }
            }
        }
    }

    /// A stand-in `agy` child whose script prints its tool child's pid first.
    #[cfg(unix)]
    fn agy_with_tool(script: &str) -> (KillHandle, i32, Leftovers) {
        let (h, pid, first) = agy_stand_in_child(script);
        let tool: i32 = first.parse().expect("the tool child's pid");
        let left = Leftovers { agy: pid, handle: h.clone(), strays: vec![tool] };
        (h, tool, left)
    }

    fn ms(n: u64) -> std::time::Duration {
        std::time::Duration::from_millis(n)
    }

    /// cli-facts Q8: a group SIGKILL orphans agy's shell tool child (it sits in its own group);
    /// a TERM makes agy end it and exit. So an `agy` Stop is TERM first, and nothing is left.
    #[cfg(unix)]
    #[test]
    fn agy_kill_terms_then_kills_and_leaves_no_orphan() {
        let (h, tool, _left) = agy_with_tool(
            "perl -e 'setpgrp(0,0); exec @ARGV' sleep 97.61 & S=$!; trap 'kill $S; exit 1' TERM; echo $S; wait",
        );
        std::thread::sleep(ms(300)); // the tool child has left the group
        let start = std::time::Instant::now();
        assert!(kill_run(&h), "the kill ended the run");
        let took = start.elapsed();
        assert!(h.lock().unwrap().is_none(), "the killer took and reaped the child");
        assert!(pid_gone(tool), "the tool child {tool} was orphaned");
        assert!(took < std::time::Duration::from_secs(3), "the TERM ended it, no grace wait: {took:?}");
    }

    /// An `agy` that ignores the TERM is SIGKILLed with its whole group once the grace is over.
    #[cfg(unix)]
    #[test]
    fn agy_kill_ignoring_term_is_killed_after_grace() {
        let (h, tool, _left) = agy_with_tool("trap '' TERM; sleep 98.61 & echo $!; wait");
        let start = std::time::Instant::now();
        assert!(kill_run(&h), "the kill ended the run");
        let took = start.elapsed();
        assert!(h.lock().unwrap().is_none(), "the killer took and reaped the child");
        assert!(took >= AGY_TERM_GRACE - ms(150), "the grace was waited out: {took:?}");
        assert!(took < AGY_TERM_GRACE + std::time::Duration::from_secs(3), "{took:?}");
        assert!(pid_gone(tool), "the tool child {tool} survived the SIGKILL");
    }

    /// The grace wait holds no lock: the run loop (and anyone else) can lock the handle at any
    /// moment of it, and finds the child still there until the killer takes it.
    #[cfg(unix)]
    #[test]
    fn agy_kill_holds_no_lock_while_waiting() {
        let (h, tool, _left) = agy_with_tool("trap '' TERM; sleep 98.62 & echo $!; wait");
        let start = std::time::Instant::now();
        let killer = {
            let h = h.clone();
            std::thread::spawn(move || kill_run(&h))
        };
        for at in [500, 2000, 4000] {
            std::thread::sleep(ms(at).saturating_sub(start.elapsed()));
            let asked = std::time::Instant::now();
            let slot = h.lock().unwrap();
            assert!(asked.elapsed() < ms(200), "the handle was locked at {at} ms: {:?}", asked.elapsed());
            assert!(slot.is_some(), "the child stays in the handle during the grace ({at} ms)");
        }
        assert!(killer.join().unwrap(), "the kill ended the run");
        assert!(h.lock().unwrap().is_none());
        assert!(pid_gone(tool));
    }

    /// Any other engine (claude, codex): today's kill, a SIGKILL to the whole group at once;
    /// the child never sees a TERM.
    #[cfg(unix)]
    #[test]
    fn claude_and_codex_kill_unchanged() {
        let mark = std::env::temp_dir().join(format!("mezkaa-term-mark-{}", std::process::id()));
        let _ = std::fs::remove_file(&mark);
        let (h, tool, left) =
            agy_with_tool(&format!("trap 'touch \"{}\"; exit 1' TERM; sleep 99.61 & echo $!; wait", mark.display()));
        unregister_agy_pid(left.agy); // not an `agy` child
        let start = std::time::Instant::now();
        assert!(kill_run(&h), "the kill ended the run");
        assert!(start.elapsed() < ms(1000), "{:?}", start.elapsed());
        assert!(h.lock().unwrap().is_none(), "the killer took and reaped the child");
        assert!(pid_gone(tool), "the group kill took the tool child {tool}");
        let termed = mark.exists();
        let _ = std::fs::remove_file(&mark);
        assert!(!termed, "a non-agy child was sent a TERM");
    }

    /// Several `agy` runs stopped together (a quit, a hard Stop) wait out one grace, not one each.
    #[cfg(unix)]
    #[test]
    fn several_agy_runs_stop_together() {
        let (h1, t1, _l1) = agy_with_tool("trap '' TERM; sleep 98.63 & echo $!; wait");
        let (h2, t2, _l2) = agy_with_tool("trap '' TERM; sleep 98.64 & echo $!; wait");
        let start = std::time::Instant::now();
        kill_runs(&[h1.clone(), h2.clone()]);
        let took = start.elapsed();
        assert!(took >= AGY_TERM_GRACE - ms(150), "{took:?}");
        assert!(took < AGY_TERM_GRACE * 2 - std::time::Duration::from_secs(1), "stopped one after the other: {took:?}");
        assert!(h1.lock().unwrap().is_none() && h2.lock().unwrap().is_none());
        assert!(pid_gone(t1) && pid_gone(t2));
    }

    const AGY_STOPPABLE: &str = r#"trap 'echo "{\"event\":\"result\",\"result\":{\"status\":\"ERROR\",\"error\":\"interrupted\",\"finished_reason\":\"interrupted\"}}"; exit 1' TERM
echo '{"event":"init","conversation_id":"conv-stop-1"}'
sleep 96.61 & wait"#;

    fn agy_pid_listed(pid: u32) -> bool {
        AGY_PIDS.lock().unwrap().contains(&pid)
    }

    /// A Stop ends an `agy` run as `Cancelled`, however agy answered the TERM (`error:
    /// interrupted`, exit 1), and the stopped run's conversation is cleaned too.
    #[cfg(unix)]
    #[test]
    fn agy_run_ends_cancelled_after_stop() {
        for round in 0..3 {
            let cleaned = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
            let c = cleaned.clone();
            let mut pid = 0;
            let mut killer: Option<std::thread::JoinHandle<bool>> = None;
            let run = with_agy_stand_in(
                move |_, id| {
                    c.borrow_mut().push(id.to_string());
                    Ok(())
                },
                || {
                    run_observed_as(
                        StreamKind::Agy, "sh", &["-c".into(), AGY_STOPPABLE.into()], Path::new("."), limits(60),
                        &mut |_| {},
                        &mut |h: KillHandle| {
                            pid = h.lock().unwrap().as_ref().unwrap().id();
                            killer = Some(std::thread::spawn(move || {
                                std::thread::sleep(ms(400));
                                kill_run(&h)
                            }));
                        },
                        &sink(),
                    )
                },
            );
            assert!(killer.unwrap().join().unwrap(), "round {round}: the Stop ended the run");
            assert_eq!(run.exit, RunExit::Cancelled, "round {round}: whatever agy printed");
            assert_eq!(*cleaned.borrow(), vec!["conv-stop-1".to_string()], "round {round}");
            assert!(!agy_pid_listed(pid), "round {round}: the run loop took its pid out");
        }
    }

    const AGY_RESULT_DONE: &str = r#"{"event":"result","result":{"status":"SUCCESS","response":"done"}}"#;

    /// An `agy` run's saved conversation is deleted after the run: the first `init` line's id,
    /// once, after the run loop let go of the child. No id, or one that reads as a flag, cleans
    /// nothing.
    #[test]
    fn agy_conversation_is_cleaned_after_the_run() {
        let run_with = |script: String| {
            let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::<(String, bool)>::new()));
            let pid = std::rc::Rc::new(std::cell::Cell::new(0u32));
            let (s, p) = (seen.clone(), pid.clone());
            let run = with_agy_stand_in(
                move |_, id| {
                    s.borrow_mut().push((id.to_string(), agy_pid_listed(p.get())));
                    Ok(())
                },
                || {
                    run_observed_as(
                        StreamKind::Agy, "sh", &["-c".into(), script], Path::new("."), limits(60), &mut |_| {},
                        &mut |h: KillHandle| pid.set(h.lock().unwrap().as_ref().unwrap().id()),
                        &sink(),
                    )
                },
            );
            let seen = seen.borrow().clone();
            (run, seen)
        };
        let init = |id: &str| format!(r#"echo '{{"event":"init","conversation_id":"{id}"}}'"#);
        let (run, seen) = run_with(format!(
            "{}; echo '{{\"event\":\"step_update\"}}'; {}; echo '{}'",
            init("conv-A"), init("conv-B"), AGY_RESULT_DONE
        ));
        assert_eq!(run.exit, RunExit::Ok);
        assert_eq!(run.output, "done");
        assert_eq!(seen, vec![("conv-A".to_string(), false)], "the first init's id, once, after the run");
        for script in [
            format!("echo '{AGY_RESULT_DONE}'"),
            format!("{}; echo '{AGY_RESULT_DONE}'", init("")),
            format!("{}; echo '{AGY_RESULT_DONE}'", init("--all")),
            format!("{}; echo '{AGY_RESULT_DONE}'", init("a b")),
        ] {
            let (run, seen) = run_with(script.clone());
            assert_eq!(run.exit, RunExit::Ok, "{script}");
            assert!(seen.is_empty(), "{script}: {seen:?}");
        }
        // A run whose stream is the captured pipe (stdout under a stderr transcript): its init
        // line is read there.
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        let s = seen.clone();
        let (exit, _, _) = with_agy_stand_in(
            move |_, id| {
                s.borrow_mut().push(id.to_string());
                Ok(())
            },
            || run_short("sh", &["-c".into(), init("conv-C")], Path::new("."), ms(10_000), &[]),
        );
        assert_eq!(exit, RunExit::Ok);
        assert_eq!(*seen.borrow(), vec!["conv-C".to_string()]);
    }

    /// A clean that fails is only logged: the run's exit and answer stand.
    #[test]
    fn a_failed_clean_does_not_fail_the_run() {
        let tried = std::rc::Rc::new(std::cell::Cell::new(false));
        let t = tried.clone();
        let script = format!(r#"echo '{{"event":"init","conversation_id":"conv-A"}}'; echo '{AGY_RESULT_DONE}'"#);
        let run = with_agy_stand_in(
            move |_, id| {
                t.set(true);
                Err(format!("Error: conversation \"{id}\" not found"))
            },
            || run_observed_as(StreamKind::Agy, "sh", &["-c".into(), script], Path::new("."), limits(60), &mut |_| {}, &mut |_| {}, &sink()),
        );
        assert!(tried.get(), "the clean was tried");
        assert_eq!(run.exit, RunExit::Ok);
        assert_eq!(run.output, "done");
    }

    /// R17: a stopping leader's exit is seen without reaping it (`waitid` with `WNOWAIT`), so
    /// the killer's group SIGKILL goes out while the zombie still holds the pid; the status
    /// stays for `Child` to read; once reaped, it is not waitable.
    #[cfg(unix)]
    #[test]
    fn leader_exit_is_seen_without_reaping() {
        let mut running = Command::new("sh").args(["-c", "sleep 94.71"]).spawn().unwrap();
        assert_eq!(leader_exited(running.id()), Some(false));
        let _ = running.kill();
        let _ = running.wait();
        let mut child = Command::new("sh").args(["-c", "exit 3"]).spawn().unwrap();
        let pid = child.id();
        let start = std::time::Instant::now();
        while leader_exited(pid) != Some(true) {
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "never seen exiting");
            std::thread::sleep(ms(20));
        }
        assert_eq!(leader_exited(pid), Some(true), "looking does not reap");
        let status = child.try_wait().unwrap().expect("exited");
        assert_eq!(status.code(), Some(3), "its own status survives the look");
        assert_eq!(leader_exited(pid), None, "reaped: not waitable");
    }

    /// R19: the clean runs the run's own program (the `agy` it was started with), not `agy`
    /// from PATH.
    #[test]
    fn agy_clean_uses_the_runs_own_program() {
        let agy = stand_in_agy("ownprog", r#"echo '{"event":"init","conversation_id":"conv-P"}'"#);
        let dir = agy.parent().unwrap().to_path_buf();
        let prog = agy.display().to_string();
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::<(String, String)>::new()));
        let s = seen.clone();
        let (exit, _, _) = with_guard_fs(Box::new(crate::agy_guard::tests::FakeFs::new()), || {
            with_agy_stand_in(
                move |program, id| {
                    s.borrow_mut().push((program.to_string(), id.to_string()));
                    Ok(())
                },
                || run_short(&prog, &["-p".into(), "hi".into()], &dir, ms(10_000), &[]),
            )
        });
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(exit, RunExit::Ok);
        assert_eq!(*seen.borrow(), vec![(prog.clone(), "conv-P".to_string())]);
    }

    /// R16: the background kill a Stop pressed in the app uses returns at once; the run still
    /// ends (TERM, then the grace's SIGKILL) on its own thread.
    #[cfg(unix)]
    #[test]
    fn a_background_kill_returns_at_once_and_still_ends_the_run() {
        let run = TermIgnoringAgy::start("94.72");
        let start = std::time::Instant::now();
        kill_runs_later(vec![run.handle.clone()]);
        assert!(start.elapsed() < ms(1000), "{:?}", start.elapsed());
        assert!(run.ended_within(AGY_TERM_GRACE + std::time::Duration::from_secs(3)), "the run was never ended");
    }

    /// The clean is `agy conversations clean --yes <id>`, the allowlisted command (no guard,
    /// cli-facts item 12): exit 0 is done, exit 1 (`not found`) an error; an id that reads as
    /// a flag never reaches the argv.
    #[test]
    fn agy_clean_runs_the_allowlisted_command() {
        let agy = stand_in_agy(
            "clean",
            r#"echo "$@" > "$(dirname "$0")/args"
if [ "$4" = known ]; then echo 'Deleted 1 conversation(s), reclaimed 0.5 MB.'; exit 0; fi
echo "Error: conversation \"$4\" not found" >&2; exit 1"#,
        );
        let dir = agy.parent().unwrap().to_path_buf();
        let prog = agy.display().to_string();
        assert_eq!(agy_clean_in(&prog, "known", &dir), Ok(()));
        assert_eq!(std::fs::read_to_string(dir.join("args")).unwrap().trim(), "conversations clean --yes known");
        let e = agy_clean_in(&prog, "gone", &dir).unwrap_err();
        assert!(e.contains("conversation \"gone\" not found"), "{e}");
        let _ = std::fs::remove_file(dir.join("args"));
        assert!(agy_clean_in(&prog, "--all", &dir).is_err());
        // With no app data folder (no setup ran; the live harness sets one), the clean starts nothing.
        if AGY_APP_DATA.get().is_none() {
            assert!(agy_clean_with(&prog, "known").unwrap_err().starts_with("refusing to run agy: "));
            assert!(!dir.join("args").exists(), "a clean with no folder reached agy");
        }
        assert!(!dir.join("args").exists(), "a flag-like id reached agy");
        assert_eq!(AGY_CLEAN_TIMEOUT, std::time::Duration::from_secs(15));
        assert_eq!(AGY_TERM_GRACE, std::time::Duration::from_secs(5));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// No ordinary test reaches the real `agy`: the real clean is handed out only to the
    /// hand-run live harness, whose every test is ignored.
    #[test]
    fn only_the_live_harness_runs_the_real_clean() {
        let src_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut uses: Vec<(String, usize)> = Vec::new();
        for entry in std::fs::read_dir(&src_dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|x| x == "rs") {
                let n = std::fs::read_to_string(&path).unwrap().matches("agy_clean_real(").count();
                if n > 0 {
                    uses.push((path.file_name().unwrap().to_string_lossy().into_owned(), n));
                }
            }
        }
        uses.sort();
        assert_eq!(uses, vec![("agy_live.rs".to_string(), 1), ("engine.rs".to_string(), 2)], "the definition, this test's needle, and the harness");
        let live = include_str!("agy_live.rs");
        assert_eq!(live.matches("#[test]").count(), live.matches("#[ignore = ").count(), "every live test is ignored");
        assert!(live.matches("#[test]").count() >= 7, "the live tests are counted");
    }
}
