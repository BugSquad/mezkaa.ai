//! The baseline: which of a component's checks already fail on a commit,
//! before any story touches it. `compute` runs every `[checks] command` once
//! on the commit, in a detached temporary worktree
//! (`<root>/.mezkaa/wt/baseline-<sha12>`) that it always removes again, and
//! records each command's status and failure identities. Results are cached on
//! disk under `<root>/.mezkaa/baseline/` by (root, commit, commands), except a
//! result with a command that can't run on this machine, and shared within a
//! session by `SessionBaselines`.
//!
//! Never touches the board: callers run it on worker threads or before a
//! session starts, never under the board lock. Baseline worktrees are
//! detached and hold no work, so `sweep_stale` may force-remove leftovers; it
//! never touches any other worktree and never deletes a branch.

use crate::checks::{cant_run, CantRun, CheckResult, check_env, copy_into_worktree, failure_issues, run_all, run_command, TIMEOUT_HINT};
use crate::config::Checks;
use crate::testids::{parse_all, Failure, FailureKind, ParsedRun};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

/// Cache files of another version are ignored.
pub const BASELINE_FORMAT: u32 = 1;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CmdStatus {
    Passed,
    Failed,
    CantRun { why: String, hint: String },
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct CommandBaseline {
    pub cmd: String,
    pub status: CmdStatus,
    pub failures: Vec<Failure>,
    pub tests_ran: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Baseline {
    pub version: u32,
    pub root: String,
    pub commit: String,
    pub commands: Vec<String>,
    pub results: Vec<CommandBaseline>,
    /// The commit this one was derived from (`derive`), `None` when computed.
    pub derived_from: Option<String>,
}

impl Baseline {
    /// Every command's failures, in command order.
    pub fn failures(&self) -> Vec<&Failure> {
        self.results.iter().flat_map(|r| r.failures.iter()).collect()
    }

    /// The first command that can't run on this machine, as `(cmd, why, hint)`.
    pub fn cant_run(&self) -> Option<(&str, &str, &str)> {
        self.results.iter().find_map(|r| match &r.status {
            CmdStatus::CantRun { why, hint } => Some((r.cmd.as_str(), why.as_str(), hint.as_str())),
            _ => None,
        })
    }

    /// The base doesn't build at all: some `Build` failure, and no command
    /// shows that tests ran.
    pub fn unbuildable(&self) -> bool {
        let build = self.failures().iter().any(|f| f.kind == FailureKind::Build);
        build && !self.results.iter().any(|r| r.tests_ran)
    }

    fn key(&self) -> BaselineKey {
        BaselineKey { root: self.root.clone(), commit: self.commit.clone(), commands: self.commands.clone() }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BaselineKey {
    pub root: String,
    pub commit: String,
    pub commands: Vec<String>,
}

/// FNV-1a, 64 bit.
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// `<root>/.mezkaa/baseline/<commit>-<fnv1a64 of commands joined "\n", 16 hex>.json`.
/// A commit with characters other than ASCII alphanumerics has them replaced
/// by `_`, so the file always stays inside the cache dir.
pub fn cache_path(key: &BaselineKey) -> PathBuf {
    let commit: String = key.commit.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    let hash = fnv1a64(key.commands.join("\n").as_bytes());
    cache_dir(Path::new(&key.root)).join(format!("{commit}-{hash:016x}.json"))
}

fn cache_dir(root: &Path) -> PathBuf {
    root.join(".mezkaa").join("baseline")
}

/// The cached baseline for `key`, or `None`: no file, an unreadable one, another
/// `BASELINE_FORMAT`, one recording other commands (a hash collision) or
/// another commit, or one with a command that can't run on this machine. The
/// key holds nothing of the machine, so a can't-run result is never trusted
/// from disk (Ruling F2, spec §5.4): once the user fixes the machine, the next
/// Start re-checks. `get_or_compute` never writes one; this also covers caches
/// written before it stopped.
pub fn load_cached(key: &BaselineKey) -> Option<Baseline> {
    let text = std::fs::read_to_string(cache_path(key)).ok()?;
    let b: Baseline = serde_json::from_str(&text).ok()?;
    (b.version == BASELINE_FORMAT && b.commands == key.commands && b.commit == key.commit && b.cant_run().is_none())
        .then_some(b)
}

/// Write `b` to its cache file (atomically: a temp file renamed into place),
/// keeping `.mezkaa/baseline/` out of the user's commits.
pub fn store_cached(b: &Baseline) -> Result<(), String> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let root = Path::new(&b.root);
    let path = cache_path(&b.key());
    let err = |e: &dyn std::fmt::Display| format!("could not cache the baseline at {}: {e}", path.display());
    std::fs::create_dir_all(cache_dir(root)).map_err(|e| err(&e))?;
    crate::git::exclude_locally(root, ".mezkaa/baseline/");
    let json = serde_json::to_string_pretty(b).map_err(|e| err(&e))?;
    let tmp = path.with_extension(format!("json.tmp-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
    std::fs::write(&tmp, json).map_err(|e| err(&e))?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        err(&e)
    })
}

pub struct BaselineEnv<'a> {
    pub root: &'a Path,
    pub checks: &'a Checks,
    /// The component's own `[env] pass` (R19), passed in, never a global.
    pub env_pass: &'a [String],
    pub timeout: Duration,
    pub cancel: &'a AtomicBool,
}

/// The baseline worktrees a `compute` in this process is using. A sweep skips
/// them, and two computes for one path take turns. Its mutex is held only to
/// read or change the set, never across a git call or a check command.
fn live() -> &'static (Mutex<HashSet<PathBuf>>, Condvar) {
    static LIVE: OnceLock<(Mutex<HashSet<PathBuf>>, Condvar)> = OnceLock::new();
    LIVE.get_or_init(|| (Mutex::new(HashSet::new()), Condvar::new()))
}

/// `p` with its parent dir canonicalized, so paths git prints and paths we
/// build compare equal (macOS `/var` vs `/private/var`) even once `p` is gone.
fn norm(p: &Path) -> PathBuf {
    match (p.parent().and_then(|d| d.canonicalize().ok()), p.file_name()) {
        (Some(d), Some(n)) => d.join(n),
        _ => p.to_path_buf(),
    }
}

/// Exclusive use of one baseline worktree path within this process, released
/// on drop.
struct Claim(PathBuf);

impl Claim {
    /// Wait for `path` to be free and take it; `None` once `cancel` is set.
    fn acquire(path: &Path, cancel: &AtomicBool) -> Option<Claim> {
        let key = norm(path);
        let (set, cv) = live();
        let mut g = set.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if cancel.load(Ordering::SeqCst) {
                return None;
            }
            if g.insert(key.clone()) {
                return Some(Claim(key));
            }
            g = cv.wait_timeout(g, Duration::from_millis(100)).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// Take `path` only if it is free right now.
    fn try_acquire(path: &Path) -> Option<Claim> {
        let key = norm(path);
        let mut g = live().0.lock().unwrap_or_else(|e| e.into_inner());
        g.insert(key.clone()).then(|| Claim(key))
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let (set, cv) = live();
        set.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.0);
        cv.notify_all();
    }
}

/// Every worktree `git worktree list --porcelain` shows for `root`, as
/// `(path, detached)`.
fn worktrees(root: &Path) -> Vec<(PathBuf, bool)> {
    let args: Vec<String> = ["worktree", "list", "--porcelain", "-z"].iter().map(|s| s.to_string()).collect();
    let Ok(out) = crate::git::run_git(root, &args) else { return Vec::new() };
    let mut list = Vec::new();
    let mut cur: Option<(PathBuf, bool)> = None;
    for field in out.split('\0') {
        if let Some(p) = field.strip_prefix("worktree ") {
            list.extend(cur.take());
            cur = Some((PathBuf::from(p), false));
        } else if field == "detached" {
            if let Some(c) = cur.as_mut() {
                c.1 = true;
            }
        }
    }
    list.extend(cur);
    list
}

/// Force-remove a baseline worktree: `git worktree remove --force`, then its
/// dir, then `git worktree prune`. Best-effort.
fn remove_worktree(root: &Path, wt: &Path) {
    let _ = crate::git::run_git(root, &crate::git::worktree_remove_argv(&wt.to_string_lossy()));
    if wt.exists() {
        let _ = std::fs::remove_dir_all(wt);
    }
    let _ = crate::git::prune_worktrees(root);
}

/// Remove every `<root>/.mezkaa/wt/baseline-*` worktree that git lists as
/// `detached` and no running `compute` in this process owns. Nothing else:
/// story and feature worktrees, other detached worktrees and branches are
/// never touched (R17).
pub fn sweep_stale(root: &Path) {
    let wt_dir = norm(&root.join(".mezkaa").join("wt").join("x"));
    let Some(wt_dir) = wt_dir.parent().map(Path::to_path_buf) else { return };
    for (path, detached) in worktrees(root) {
        let p = norm(&path);
        let is_baseline = p.parent() == Some(wt_dir.as_path())
            && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("baseline-"));
        if !detached || !is_baseline {
            continue;
        }
        // Owned for the removal, so a compute can't start on it meanwhile.
        if let Some(_claim) = Claim::try_acquire(&p) {
            remove_worktree(root, &path);
        }
    }
}

/// Removes the baseline worktree on every exit from `compute` (`Err`,
/// cancel, panic).
struct WorktreeGuard<'a> {
    root: &'a Path,
    wt: PathBuf,
}

impl Drop for WorktreeGuard<'_> {
    fn drop(&mut self) {
        remove_worktree(self.root, &self.wt);
    }
}

/// The `Err` of a cancelled `compute`.
pub(crate) const CANCELLED: &str = "cancelled";

/// Run every `[checks] command` once on `commit` (a hex sha) in a detached
/// worktree at `<root>/.mezkaa/wt/baseline-<commit[..12]>`, after `copy` and
/// `init`, and record each command's result. The worktree is always removed.
/// A set `cancel` gives `Err("cancelled")`. Long-running; never call it
/// under the board lock.
pub fn compute(env: &BaselineEnv, commit: &str, on_line: &mut dyn FnMut(&str)) -> Result<Baseline, String> {
    if commit.is_empty() || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("not a commit sha: {commit:?}"));
    }
    if env.cancel.load(Ordering::SeqCst) {
        return Err(CANCELLED.into());
    }
    let root = env.root;
    sweep_stale(root);
    let wt_dir = root.join(".mezkaa").join("wt");
    std::fs::create_dir_all(&wt_dir).map_err(|e| format!("could not create {}: {e}", wt_dir.display()))?;
    // Keep baseline worktrees out of the user's own `git add -A`.
    crate::git::exclude_locally(root, ".mezkaa/wt/");
    let wt = wt_dir.join(format!("baseline-{}", &commit[..commit.len().min(12)]));
    // Declared before the guard so it is released after the worktree is gone.
    let Some(_claim) = Claim::acquire(&wt, env.cancel) else { return Err(CANCELLED.into()) };
    // We own this path now, so anything already there is a leftover. A
    // detached one (or a bare dir) holds no work; anything else is refused.
    if wt.exists() {
        match worktrees(root).into_iter().find(|(p, _)| norm(p) == norm(&wt)) {
            Some((_, false)) => {
                return Err(format!("{} is a worktree with a branch checked out; not removing it", wt.display()))
            }
            _ => remove_worktree(root, &wt),
        }
    }
    let _guard = WorktreeGuard { root, wt: wt.clone() };
    let add: Vec<String> = vec!["worktree".into(), "add".into(), "--detach".into(), wt.to_string_lossy().to_string(), commit.into()];
    crate::git::run_git(root, &add).map_err(|e| format!("could not create the base worktree: {e}"))?;

    let cenv = check_env(root, &wt);
    let checks = env.checks;
    copy_into_worktree(root, &wt, &checks.copy).map_err(|e| format!("could not prepare the base for checks: {e}"))?;
    let init = run_all(&checks.init, &wt, &cenv, env.env_pass, env.timeout, env.cancel, on_line);
    if env.cancel.load(Ordering::SeqCst) || init.iter().any(|r| r.cancelled) {
        return Err(CANCELLED.into());
    }
    let issues = failure_issues(&init);
    if !issues.is_empty() {
        return Err(format!("could not prepare the base for checks: {}", issues.join("\n")));
    }

    let mut results = Vec::new();
    for cmd in &checks.commands {
        if env.cancel.load(Ordering::SeqCst) {
            return Err(CANCELLED.into());
        }
        on_line(&format!("$ {cmd}"));
        let since = SystemTime::now();
        let r = run_command(cmd, &wt, &cenv, env.env_pass, env.timeout, env.cancel);
        if r.cancelled || env.cancel.load(Ordering::SeqCst) {
            return Err(CANCELLED.into());
        }
        let tail: Vec<String> = r.tail.lines().map(str::to_string).collect();
        let (status, failures, tests_ran) = if let Some(c) = cant_run(&r) {
            (CmdStatus::CantRun { why: c.why, hint: c.hint }, Vec::new(), false)
        } else if r.timed_out {
            let mins = env.timeout.as_secs().div_ceil(60);
            let why = format!("timed out after {mins} min on the base");
            (CmdStatus::CantRun { why, hint: TIMEOUT_HINT.into() }, Vec::new(), false)
        } else if r.ok {
            // No failures, but whether tests ran is evidence the base builds.
            let p = parse_all(cmd, &r.signal_lines, &tail, &wt, since, false);
            (CmdStatus::Passed, Vec::new(), p.tests_ran)
        } else {
            let p = parse_all(cmd, &r.signal_lines, &tail, &wt, since, true);
            (CmdStatus::Failed, p.failures, p.tests_ran)
        };
        on_line(&match &status {
            CmdStatus::Passed => "✓".to_string(),
            CmdStatus::Failed => format!("✗ {} failing on the base", failures.len()),
            CmdStatus::CantRun { why, .. } => format!("✗ can't run: {why}"),
        });
        results.push(CommandBaseline { cmd: cmd.clone(), status, failures, tests_ran });
    }
    Ok(Baseline {
        version: BASELINE_FORMAT,
        root: root.to_string_lossy().to_string(),
        commit: commit.to_string(),
        commands: checks.commands.clone(),
        results,
        derived_from: None,
    })
}

/// How one check command's result in a story compares to its baseline.
#[derive(Clone, Debug, PartialEq)]
pub enum CmdJudgement {
    /// The command passes; `fixed` are base failures that are gone.
    Clean { fixed: Vec<Failure> },
    /// Only failures the base already had.
    BaselineOnly { still: Vec<Failure>, fixed: Vec<Failure> },
    /// Failures the base did not have (or a timeout the base did not hit).
    New { new: Vec<Failure>, still: Vec<Failure>, known: Vec<Failure>, timed_out: bool },
    /// A package that was already broken on the base and the story touches.
    BrokenPackage { packages: Vec<String> },
    CantRun(CantRun),
}

impl CmdJudgement {
    pub fn passes(&self) -> bool {
        matches!(self, CmdJudgement::Clean { .. } | CmdJudgement::BaselineOnly { .. })
    }
}

/// The package or module a `Build` failure id names: `pkg (build)` gives
/// `pkg`; a Gradle `:mod:task (compile)` gives `mod` (nested modules as
/// `a/b`). Other ids give `None`.
pub fn package_of(build_id: &str) -> Option<String> {
    if let Some(p) = build_id.strip_suffix(" (build)") {
        return Some(p.to_string());
    }
    let path = build_id.strip_suffix(" (compile)")?.strip_prefix(':')?;
    let mut segs: Vec<&str> = path.split(':').collect();
    segs.pop()?;
    (!segs.is_empty()).then(|| segs.join("/"))
}

/// Whether some changed file lies in package `pkg`. A changed file's directory
/// `d` touches `pkg` when `pkg == d`, `pkg` ends with `/d`, `d` starts with
/// `pkg/` (a Gradle module path prefix), `pkg == "."` with `d == ""`, or (fail
/// closed) some path component of `d` equals `pkg` (`crates/foo/src` for `foo`).
/// Also fail closed: a changed `.rs` file, `Cargo.toml` or `Cargo.lock` touches
/// every package, because a Rust crate's name is not a directory and Rust
/// changes can't be verified while a crate doesn't build.
#[allow(dead_code)] // The public form; production calls `touches_with` (via `judge_command`).
pub fn touches(pkg: &str, changed: &[String]) -> bool {
    touches_with(pkg, changed, true)
}

fn touches_with(pkg: &str, changed: &[String], rust_touches_all: bool) -> bool {
    changed.iter().any(|f| {
        let d = f.rfind('/').map_or("", |i| &f[..i]);
        let name = f.rsplit('/').next().unwrap_or("");
        pkg == d
            || (!d.is_empty() && pkg.ends_with(&format!("/{d}")))
            || d.starts_with(&format!("{pkg}/"))
            || (pkg == "." && d.is_empty())
            || d.split('/').any(|c| c == pkg)
            || (rust_touches_all && (name.ends_with(".rs") || name == "Cargo.toml" || name == "Cargo.lock"))
    })
}

/// Judge one command's result in a story against its baseline. A failure is
/// known only when it `matches` a base failure by identity, never because the
/// command also failed on the base.
pub fn judge_command(base: &CommandBaseline, r: &CheckResult, run: &ParsedRun, changed: &[String]) -> CmdJudgement {
    if let Some(c) = cant_run(r) {
        return CmdJudgement::CantRun(c);
    }
    if r.timed_out {
        if let CmdStatus::CantRun { why, hint } = &base.status {
            if why.starts_with("timed out") {
                return CmdJudgement::CantRun(CantRun { why: why.clone(), hint: hint.clone() });
            }
        }
        return CmdJudgement::New { new: vec![], still: vec![], known: base.failures.clone(), timed_out: true };
    }
    if r.ok {
        return CmdJudgement::Clean { fixed: base.failures.clone() };
    }
    let (still, new): (Vec<Failure>, Vec<Failure>) =
        run.failures.iter().cloned().partition(|f| base.failures.iter().any(|b| f.matches(b)));
    let mut packages: Vec<String> = still
        .iter()
        .filter(|f| f.kind == FailureKind::Build)
        .filter_map(|f| package_of(&f.id).map(|p| (p, f.id.ends_with(" (compile)"))))
        .filter(|(p, gradle)| touches_with(p, changed, !gradle))
        .map(|(p, _)| p)
        .collect();
    packages.sort();
    packages.dedup();
    if !packages.is_empty() {
        return CmdJudgement::BrokenPackage { packages };
    }
    if !new.is_empty() {
        return CmdJudgement::New { new, still, known: base.failures.clone(), timed_out: false };
    }
    let fixed = minus(&base.failures, &still);
    CmdJudgement::BaselineOnly { still, fixed }
}

/// `a` without the members that match some member of `b`.
fn minus(a: &[Failure], b: &[Failure]) -> Vec<Failure> {
    a.iter().filter(|f| !b.iter().any(|g| f.matches(g))).cloned().collect()
}

/// Combine a run with its re-run. The second value lists the flaky failures:
/// new on the first run and not on the re-run.
///
/// Failures count as flaky only when the re-run passes the command (`Clean`
/// or `BaselineOnly`): then the re-run is the result and every first-run
/// failure is flaky. A re-run with new failures of its own fails the command
/// (Ruling F1): its `New` is the result, whatever it shares with the first
/// run (failures whose ids vary per run, or a story that fails tests
/// nondeterministically, never pass), and the first run's failures it lacks
/// are flaky.
///
/// A re-run that does not resolve the first run's failures never passes the
/// command (R7): if the re-run times out, the timeout is the result (a
/// story-only timeout is a story failure) and nothing is flaky; if the re-run
/// is a `New` with an empty `new` and no timeout, that is unresolved, not
/// proof of flakiness, so the first judgement stands.
pub fn combine_rerun(first: CmdJudgement, second: CmdJudgement) -> (CmdJudgement, Vec<Failure>) {
    // A timeout (or a New with nothing in it) is never re-judged into a pass.
    if matches!(&first, CmdJudgement::New { timed_out: true, .. })
        || matches!(&first, CmdJudgement::New { new, .. } if new.is_empty())
    {
        return (first, vec![]);
    }
    let CmdJudgement::New { new: a, still: first_still, known: first_known, .. } = first else { return (first, vec![]) };
    match second {
        s @ CmdJudgement::New { timed_out: true, .. } => (s, vec![]),
        CmdJudgement::New { new: b, .. } if b.is_empty() => (CmdJudgement::New { new: a, still: first_still, known: first_known, timed_out: false }, vec![]),
        CmdJudgement::New { new: b, still, known, .. } => {
            let flaky = minus(&a, &b);
            (CmdJudgement::New { new: b, still, known, timed_out: false }, flaky)
        }
        s @ (CmdJudgement::Clean { .. } | CmdJudgement::BaselineOnly { .. }) => (s, a),
        s @ (CmdJudgement::CantRun(_) | CmdJudgement::BrokenPackage { .. }) => (s, vec![]),
    }
}

/// One check command's result, how it compares to its baseline, and the
/// failures that vanished on the re-run.
#[derive(Clone, Debug)]
pub struct JudgedCheck {
    pub result: CheckResult,
    pub judgement: CmdJudgement,
    pub flaky: Vec<Failure>,
}

pub const LEAVE_ALONE_PREFIX: &str = "[leave-alone] ";

/// Fix-round feedback for a story: one issue per failing command (new
/// failures, a new timeout, or a package already broken on the base), then
/// one `LEAVE_ALONE_PREFIX` issue listing the failures the base already had.
/// `CantRun` and flaky failures produce nothing; the leave-alone issue only
/// follows at least one other issue.
pub fn story_check_issues(judged: &[(String, String, Vec<JudgedCheck>)]) -> Vec<String> {
    let mut issues = Vec::new();
    let mut leave: Vec<String> = Vec::new();
    let mut keep = |fs: &[Failure]| {
        for f in fs {
            if !leave.contains(&f.id) {
                leave.push(f.id.clone());
            }
        }
    };
    for (_component, base, checks) in judged {
        for jc in checks {
            let cmd = &jc.result.cmd;
            let tail = &jc.result.tail;
            match &jc.judgement {
                CmdJudgement::New { new, still, known, timed_out } => {
                    if *timed_out {
                        issues.push(format!("check `{cmd}` timed out (it did not on the base):\n{tail}"));
                    } else {
                        if !new.is_empty() && new.iter().all(|f| f.kind == FailureKind::Output) {
                            let line = new[0].detail.iter().map(|l| l.trim()).find(|l| !l.is_empty());
                            match line {
                                Some(line) => issues.push(format!("check `{cmd}` failed: {line}\n{tail}")),
                                None => issues.push(format!("check `{cmd}` failed\n{tail}")),
                            }
                        } else {
                            let ids = new.iter().map(|f| f.id.as_str()).collect::<Vec<_>>().join(", ");
                            issues.push(format!("check `{cmd}` has new failures: {ids}\n{tail}"));
                        }
                    }
                    keep(still);
                    keep(known);
                }
                CmdJudgement::BaselineOnly { still, .. } => keep(still),
                CmdJudgement::BrokenPackage { packages } => {
                    for pkg in packages {
                        issues.push(format!(
                            "{pkg}: this package didn't build on `{base}` either; your change can't be verified"
                        ));
                    }
                }
                CmdJudgement::Clean { .. } | CmdJudgement::CantRun(_) => {}
            }
        }
    }
    if !issues.is_empty() && !leave.is_empty() {
        issues.push(format!("{LEAVE_ALONE_PREFIX}{}", leave.join(", ")));
    }
    issues
}

fn verdict_line(r: &CheckResult) -> String {
    if r.ok {
        "✓".to_string()
    } else if r.cancelled {
        "✗ cancelled".to_string()
    } else if r.timed_out {
        "✗ timed out".to_string()
    } else {
        match r.exit_code {
            Some(n) => format!("✗ exit {n}"),
            None => "✗ no exit code".to_string(),
        }
    }
}

/// Run `cmds` in order, judging each with `judge` (given the command's index,
/// its result and its start time). Stops after a cancel or a judgement that
/// does not pass; goes on past `BaselineOnly`. A command with new failures
/// runs once more (the identical string) and the two runs are combined by
/// `combine_rerun`: it passes only when the re-run does, and first-run
/// failures the re-run lacks are reported as flaky. Unlike `checks::run_all`, which
/// `init` still uses.
pub fn run_all_judged(
    cmds: &[String],
    cwd: &Path,
    env: &[(String, String)],
    env_pass: &[String],
    timeout: Duration,
    cancel: &AtomicBool,
    on_line: &mut dyn FnMut(&str),
    judge: &mut dyn FnMut(usize, &CheckResult, SystemTime) -> CmdJudgement,
) -> Vec<JudgedCheck> {
    let mut out = Vec::new();
    for (i, cmd) in cmds.iter().enumerate() {
        on_line(&format!("$ {cmd}"));
        let since = SystemTime::now();
        let mut result = run_command(cmd, cwd, env, env_pass, timeout, cancel);
        on_line(&verdict_line(&result));
        let mut judgement = judge(i, &result, since);
        let mut flaky = Vec::new();
        let rerun = !result.cancelled
            && matches!(&judgement, CmdJudgement::New { new, timed_out: false, .. } if !new.is_empty());
        if rerun {
            on_line(&format!("↻ new failures in `{cmd}`; re-running it once to rule out a flaky test"));
            let since2 = SystemTime::now();
            let second = run_command(cmd, cwd, env, env_pass, timeout, cancel);
            on_line(&verdict_line(&second));
            let j2 = judge(i, &second, since2);
            let (j, f) = combine_rerun(judgement, j2);
            judgement = j;
            flaky = f;
            result = second;
        }
        if !flaky.is_empty() {
            let ids: Vec<&str> = flaky.iter().map(|f| f.id.as_str()).collect();
            on_line(&format!("~ flaky (passed on re-run): {}", ids.join(", ")));
        }
        let cancelled = result.cancelled;
        let passes = judgement.passes();
        if passes && matches!(judgement, CmdJudgement::BaselineOnly { .. }) {
            on_line("  only failures already on the base; continuing");
        }
        out.push(JudgedCheck { result, judgement, flaky });
        if cancelled || !passes {
            break;
        }
    }
    out
}

/// Baselines shared within one session, by key. Its own mutexes, never the
/// board lock. Lock order: `guards` (briefly, to find the key's guard), then
/// that key's guard (held across load/compute), then `map` (briefly). `map`
/// and `guards` are never held across a load or a compute.
#[derive(Default)]
pub struct SessionBaselines {
    map: Mutex<HashMap<BaselineKey, Arc<Baseline>>>,
    guards: Mutex<HashMap<BaselineKey, Arc<Mutex<()>>>>,
}

impl SessionBaselines {
    pub fn get(&self, key: &BaselineKey) -> Option<Arc<Baseline>> {
        self.map.lock().unwrap_or_else(|e| e.into_inner()).get(key).cloned()
    }

    /// Remember `b` under its own key, replacing any earlier one.
    pub fn insert(&self, b: Baseline) -> Arc<Baseline> {
        let key = b.key();
        self.put(key, b)
    }

    fn put(&self, key: BaselineKey, b: Baseline) -> Arc<Baseline> {
        let b = Arc::new(b);
        self.map.lock().unwrap_or_else(|e| e.into_inner()).insert(key, b.clone());
        b
    }

    /// The session's baseline for `key`; else the disk cache's; else
    /// `compute()`, stored on disk (best-effort) and in the session. Concurrent
    /// callers for one key compute once; the others wait and share it. An
    /// `Err` is returned, never remembered, so a later call tries again. A
    /// baseline with a command that can't run is kept in the session only,
    /// never on disk (Ruling F2): it ends the session (Start refuses, a story
    /// holds), and the next session's fresh `SessionBaselines` re-checks.
    pub fn get_or_compute(
        &self,
        key: &BaselineKey,
        compute: &dyn Fn() -> Result<Baseline, String>,
    ) -> Result<Arc<Baseline>, String> {
        if let Some(b) = self.get(key) {
            return Ok(b);
        }
        let guard = self
            .guards
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(key.clone())
            .or_default()
            .clone();
        let _held = guard.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(b) = self.get(key) {
            return Ok(b);
        }
        if let Some(b) = load_cached(key) {
            return Ok(self.put(key.clone(), b));
        }
        let b = compute()?;
        // A cache that can't be written costs a recompute next session, nothing more.
        if b.cant_run().is_none() {
            let _ = store_cached(&b);
        }
        Ok(self.put(key.clone(), b))
    }
}

/// What one story saw of its component's baseline, per component root: the
/// commit its branch was cut from (the baseline that judges it, spec §5.1),
/// and the ids of base failures its last check still saw, fixed, and saw
/// vanish on a re-run. Survives restarts on disk; travels with the merge
/// (`fixed` derives the feature tip's baseline) and into the PR.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct StoryBaselineRecord {
    pub start_commit: String,
    pub still_failing: Vec<String>,
    pub fixed: Vec<String>,
    pub flaky: Vec<String>,
}

/// `<root>/.mezkaa/baseline/stories/<story id>.json`, beside the baseline
/// cache (so git-excluded with it). The id is made file-safe the way branch
/// names are, so the file always stays inside that dir.
pub fn story_record_path(root: &Path, story_id: &str) -> PathBuf {
    cache_dir(root).join("stories").join(format!("{}.json", crate::runtime::sanitize_branch(story_id)))
}

/// `(∪still_failing − ∪fixed, ∪fixed)`, each sorted and deduplicated: a failure
/// a later story fixed is no longer failing.
pub fn base_health(records: &[StoryBaselineRecord]) -> (Vec<String>, Vec<String>) {
    let fixed: std::collections::BTreeSet<String> = records.iter().flat_map(|r| r.fixed.iter().cloned()).collect();
    let failing: std::collections::BTreeSet<String> =
        records.iter().flat_map(|r| r.still_failing.iter().cloned()).filter(|id| !fixed.contains(id)).collect();
    (failing.into_iter().collect(), fixed.into_iter().collect())
}

/// The story's record in `root`, or `None` when there is none (or it can't be read).
pub fn load_story_record(root: &Path, story_id: &str) -> Option<StoryBaselineRecord> {
    serde_json::from_str(&std::fs::read_to_string(story_record_path(root, story_id)).ok()?).ok()
}

/// Write the story's record (atomically, as `store_cached` does), keeping
/// `.mezkaa/baseline/` out of the user's commits.
pub fn save_story_record(root: &Path, story_id: &str, r: &StoryBaselineRecord) -> Result<(), String> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let path = story_record_path(root, story_id);
    let err = |e: &dyn std::fmt::Display| format!("could not save the story's baseline record at {}: {e}", path.display());
    std::fs::create_dir_all(cache_dir(root).join("stories")).map_err(|e| err(&e))?;
    crate::git::exclude_locally(root, ".mezkaa/baseline/");
    let json = serde_json::to_string_pretty(r).map_err(|e| err(&e))?;
    let tmp = path.with_extension(format!("json.tmp-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
    std::fs::write(&tmp, json).map_err(|e| err(&e))?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        err(&e)
    })
}

/// Record `commit` as the story's start commit, only when it has no record
/// yet, so a later feature move never shifts it (only a freshly cut branch
/// replaces it, in `prepare_story_worktree`). Best-effort.
pub fn record_start(root: &Path, story_id: &str, commit: &str) {
    if load_story_record(root, story_id).is_none() {
        let r = StoryBaselineRecord { start_commit: commit.to_string(), ..Default::default() };
        let _ = save_story_record(root, story_id, &r);
    }
}

/// The baseline of `tip`, a feature tip that `prev`'s commit moved to by
/// merging stories that fixed `fixed` (spec §5.1): `prev` without the
/// failures whose id is in `fixed`. A `Failed` command left with none is
/// `Passed`. Never used for a tip that moved any other way.
pub fn derive(prev: &Baseline, tip: &str, fixed: &[String]) -> Baseline {
    let mut b = prev.clone();
    b.commit = tip.to_string();
    b.derived_from = Some(prev.commit.clone());
    for r in &mut b.results {
        r.failures.retain(|f| !fixed.contains(&f.id));
        if r.status == CmdStatus::Failed && r.failures.is_empty() {
            r.status = CmdStatus::Passed;
        }
    }
    b
}

/// After a story merge moved `root`'s feature tip from `prev_tip` to
/// `new_tip`: when `prev_tip`'s baseline is known (this session, else the
/// disk cache), store `derive(.., new_tip, fixed)` in the session. Otherwise
/// do nothing, so a story starting from `new_tip` computes its baseline.
/// A derived baseline is never written to disk: the disk cache holds only
/// computed ones, so a later session baselines the tip afresh. Cheap: never
/// computes, never runs a command.
pub fn derive_after_merge(s: &SessionBaselines, root: &Path, prev_tip: &str, new_tip: &str, commands: &[String], fixed: &[String]) {
    let key = BaselineKey { root: root.to_string_lossy().to_string(), commit: prev_tip.to_string(), commands: commands.to_vec() };
    let Some(prev) = s.get(&key).or_else(|| load_cached(&key).map(Arc::new)) else { return };
    s.insert(derive(&prev, new_tip, fixed));
}

/// What a baseline refuses Start for, one line per issue (§5.4): a command
/// that can't run on this machine, and a base that doesn't build at all. A
/// red but runnable base is no issue; see `red_base_line`.
pub fn preflight_issues(component: &str, base: &str, b: &Baseline) -> Vec<String> {
    let mut issues = Vec::new();
    if let Some((cmd, why, hint)) = b.cant_run() {
        issues.push(format!("{component}: `{cmd}` can't run on this machine: {why}. {hint}").trim_end().to_string());
    }
    if b.unbuildable() {
        let builds: Vec<&Failure> = b.failures().into_iter().filter(|f| f.kind == FailureKind::Build).collect();
        let mut first: Vec<&str> = builds.iter().flat_map(|f| f.detail.iter().map(String::as_str)).take(3).collect();
        if first.is_empty() {
            // No compiler lines were captured: name what failed to build instead.
            first = builds.iter().map(|f| f.id.as_str()).take(3).collect();
        }
        issues.push(format!("{component}: `{base}` doesn't build: {}. Fix it, then press ▶", first.join("; ")));
    }
    issues
}

/// The pre-flight issue for a baseline `compute` that failed with `err`, or
/// `None` for a cancel (Start is then cancelled, not refused).
pub fn compute_error_issue(component: &str, err: &str) -> Option<String> {
    (err != CANCELLED).then(|| format!("{component}: {err}. Fix it, then press ▶"))
}

/// The run-log line telling the user `component`'s base already fails the
/// tests `ids` (§5.5), or `None` when it fails none.
pub fn red_base_line(component: &str, base: &str, ids: &[String]) -> Option<String> {
    if ids.is_empty() {
        return None;
    }
    let n = ids.len();
    let s = if n == 1 { "" } else { "s" };
    let more = if n > 5 { format!(" and {} more", n - 5) } else { String::new() };
    let shown = ids.iter().take(5).map(String::as_str).collect::<Vec<_>>().join(", ");
    Some(format!(
        "⚠ {component}: {base} already fails {n} test{s}: {shown}{more}. Stories run anyway; these failures are not counted against them."
    ))
}

/// One session's red-base reporting: each component root is logged once, and
/// the session sends one notification, however many roots are red. A new
/// session gets a new reporter, so a cached red base is reported again.
#[derive(Default)]
pub struct RedBaseReporter {
    reported: Mutex<HashSet<String>>,
    notified: AtomicBool,
}

impl RedBaseReporter {
    /// True the first time `root` is reported this session, false after.
    pub fn first_report(&self, root: &str) -> bool {
        self.reported.lock().unwrap_or_else(|e| e.into_inner()).insert(root.to_string())
    }

    /// True the first time it is asked this session, false after.
    pub fn take_notify(&self) -> bool {
        !self.notified.swap(true, Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checks::CheckResult;
    use crate::testids::{Failure, FailureKind};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[test]
    fn base_health_subtracts_failures_a_later_story_fixed() {
        let a = StoryBaselineRecord { still_failing: vec!["t::b".into(), "t::a".into()], ..Default::default() };
        let b = StoryBaselineRecord { still_failing: vec!["t::a".into()], fixed: vec!["t::b".into()], ..Default::default() };
        assert_eq!(base_health(&[a, b]), (vec!["t::a".to_string()], vec!["t::b".to_string()]));
        assert_eq!(base_health(&[]), (vec![], vec![]));
    }
    use std::sync::{Arc, Barrier};
    use std::time::{Duration, Instant};

    static NO_CANCEL: AtomicBool = AtomicBool::new(false);

    fn git(d: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git").args(args).current_dir(d).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// A git repo with one commit holding `files`; returns (root, commit sha).
    fn repo(tag: &str, files: &[(&str, &str)]) -> (PathBuf, String) {
        let d = std::env::temp_dir().join(format!("mezkaa_baseline_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        git(&d, &["init", "-q"]);
        git(&d, &["config", "user.email", "t@t.dev"]);
        git(&d, &["config", "user.name", "Test"]);
        std::fs::write(d.join("README.md"), "seed\n").unwrap();
        for (p, body) in files {
            std::fs::write(d.join(p), body).unwrap();
        }
        git(&d, &["add", "-A"]);
        git(&d, &["commit", "-q", "-m", "seed"]);
        let sha = git(&d, &["rev-parse", "HEAD"]);
        (d, sha)
    }

    fn checks(init: &[&str], commands: &[&str]) -> Checks {
        Checks {
            init: init.iter().map(|s| s.to_string()).collect(),
            commands: commands.iter().map(|s| s.to_string()).collect(),
            ..Checks::default()
        }
    }

    fn env<'a>(root: &'a Path, c: &'a Checks, timeout: Duration, cancel: &'a AtomicBool) -> BaselineEnv<'a> {
        BaselineEnv { root, checks: c, env_pass: &[], timeout, cancel }
    }

    /// Paths of every worktree git lists for `root`, as git prints them.
    fn listed(root: &Path) -> String {
        git(root, &["worktree", "list", "--porcelain"])
    }

    fn baseline_dirs(root: &Path) -> Vec<String> {
        std::fs::read_dir(root.join(".mezkaa").join("wt"))
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .map(|e| e.file_name().to_string_lossy().to_string())
                    .filter(|n| n.starts_with("baseline-"))
                    .collect()
            })
            .unwrap_or_default()
    }

    const GO_FAIL_OLD: &str = "printf -- '--- FAIL: TestOld (0.00s)\\nFAIL\\nFAIL\\tm/p\\t0.01s\\n'; exit 1";

    #[test]
    fn compute_runs_every_command_even_after_a_failure() {
        let (root, sha) = repo("every", &[]);
        let c = checks(&[], &[GO_FAIL_OLD, "echo hi"]);
        let b = compute(&env(&root, &c, Duration::from_secs(30), &NO_CANCEL), &sha, &mut |_| {}).unwrap();
        assert_eq!(b.version, BASELINE_FORMAT);
        assert_eq!(b.commit, sha);
        assert_eq!(b.commands, c.commands);
        assert_eq!(b.derived_from, None);
        assert_eq!(b.results.len(), 2);
        assert_eq!(b.results[0].cmd, GO_FAIL_OLD);
        assert_eq!(b.results[0].status, CmdStatus::Failed);
        assert_eq!(b.results[0].failures, vec![Failure::test("m/p.TestOld")]);
        assert!(b.results[0].tests_ran);
        assert_eq!(b.results[1].status, CmdStatus::Passed);
        assert!(b.results[1].failures.is_empty());
        assert_eq!(b.failures(), vec![&Failure::test("m/p.TestOld")]);
        assert!(b.cant_run().is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn compute_runs_copy_and_init_in_a_detached_worktree_and_removes_it() {
        let (root, sha) = repo("copyinit", &[(".gitignore", "local.properties\n")]);
        std::fs::write(root.join("local.properties"), "sdk.dir=/x\n").unwrap();
        let mut c = checks(&["touch ready"], &[
            "test -f ready",
            "test -f local.properties",
            // Detached: no branch is checked out in the baseline worktree.
            "test \"$(git rev-parse --abbrev-ref HEAD)\" = HEAD",
            "test \"$MEZKAA_COMPONENT_ROOT\" != \"$MEZKAA_WORKTREE\"",
        ]);
        c.copy = vec!["local.properties".into()];
        let branches_before = git(&root, &["branch", "--list"]);
        let mut lines = vec![];
        let b = compute(&env(&root, &c, Duration::from_secs(30), &NO_CANCEL), &sha, &mut |l| lines.push(l.to_string())).unwrap();
        for r in &b.results {
            assert_eq!(r.status, CmdStatus::Passed, "{}", r.cmd);
        }
        assert!(lines.iter().any(|l| l == "$ touch ready"), "{lines:?}");
        let wt = root.join(".mezkaa").join("wt").join(format!("baseline-{}", &sha[..12]));
        assert!(!wt.exists(), "the baseline worktree dir is removed");
        assert!(!listed(&root).contains("baseline-"), "no worktree entry is left");
        assert_eq!(git(&root, &["branch", "--list"]), branches_before, "no branch is created");
        assert_eq!(git(&root, &["status", "--porcelain"]), "", ".mezkaa/wt/ is git-excluded");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_failing_init_is_a_prepare_error_and_leaves_no_worktree() {
        let (root, sha) = repo("badinit", &[]);
        let c = checks(&["exit 4"], &["echo hi"]);
        let e = compute(&env(&root, &c, Duration::from_secs(30), &NO_CANCEL), &sha, &mut |_| {}).unwrap_err();
        assert!(e.starts_with("could not prepare the base for checks: "), "{e}");
        assert!(baseline_dirs(&root).is_empty());
        assert!(!listed(&root).contains("baseline-"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_command_that_cannot_start_is_cant_run() {
        let (root, sha) = repo("cantstart", &[]);
        let c = checks(&[], &["mezkaa-no-such-tool-xyz --version", "echo hi"]);
        let b = compute(&env(&root, &c, Duration::from_secs(30), &NO_CANCEL), &sha, &mut |_| {}).unwrap();
        match &b.results[0].status {
            CmdStatus::CantRun { why, hint } => {
                assert!(why.contains("command not found"), "{why}");
                assert!(hint.contains("PATH"), "{hint}");
            }
            s => panic!("expected CantRun, got {s:?}"),
        }
        assert!(b.results[0].failures.is_empty());
        assert_eq!(b.results[1].status, CmdStatus::Passed, "the next command still runs");
        let (cmd, why, _hint) = b.cant_run().unwrap();
        assert_eq!(cmd, "mezkaa-no-such-tool-xyz --version");
        assert!(why.contains("command not found"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_base_timeout_is_cant_run_with_the_timeout_hint() {
        let (root, sha) = repo("timeout", &[]);
        let c = checks(&[], &["sleep 30"]);
        let b = compute(&env(&root, &c, Duration::from_secs(1), &NO_CANCEL), &sha, &mut |_| {}).unwrap();
        match &b.results[0].status {
            CmdStatus::CantRun { why, hint } => {
                assert!(why.starts_with("timed out after ") && why.ends_with(" min on the base"), "{why}");
                assert_eq!(hint, TIMEOUT_HINT);
            }
            s => panic!("expected CantRun, got {s:?}"),
        }
        assert!(baseline_dirs(&root).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_cancelled_baseline_returns_cancelled_and_leaves_no_worktree() {
        let (root, sha) = repo("cancel", &[]);
        // Warm the once-per-process login PATH probe so it is not timed here.
        let _ = crate::engine::login_path();
        let c = checks(&[], &["sleep 30", "touch never"]);
        let cancel = Arc::new(AtomicBool::new(false));
        let setter = {
            let cancel = cancel.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(500));
                cancel.store(true, Ordering::SeqCst);
            })
        };
        let t0 = Instant::now();
        let r = compute(&env(&root, &c, Duration::from_secs(60), &cancel), &sha, &mut |_| {});
        setter.join().unwrap();
        assert_eq!(r, Err("cancelled".to_string()));
        assert!(t0.elapsed() < Duration::from_secs(3), "returned in {:?}", t0.elapsed());
        assert!(baseline_dirs(&root).is_empty(), "no baseline-* dir is left");
        assert!(!listed(&root).contains("baseline-"), "no worktree entry is left");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Same commit, other commands: one worktree path. Without the claim the
    /// second compute's sweep or `worktree add` would wreck the first's run.
    #[test]
    fn two_computes_of_one_commit_take_turns_on_its_worktree() {
        let (root, sha) = repo("turns", &[]);
        let handles: Vec<_> = ["sleep 1; test -f README.md", "test -f README.md; sleep 1"]
            .into_iter()
            .map(|cmd| {
                let (root, sha) = (root.clone(), sha.clone());
                std::thread::spawn(move || {
                    let c = checks(&[], &[cmd]);
                    compute(&env(&root, &c, Duration::from_secs(30), &NO_CANCEL), &sha, &mut |_| {})
                })
            })
            .collect();
        for h in handles {
            let b = h.join().unwrap().unwrap();
            assert_eq!(b.results[0].status, CmdStatus::Passed, "{:?}", b.results[0]);
        }
        assert!(baseline_dirs(&root).is_empty());
        assert!(!listed(&root).contains("baseline-"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_already_cancelled_baseline_creates_no_worktree() {
        let (root, sha) = repo("precancel", &[]);
        let c = checks(&[], &["echo hi"]);
        let cancel = AtomicBool::new(true);
        let r = compute(&env(&root, &c, Duration::from_secs(30), &cancel), &sha, &mut |_| {});
        assert_eq!(r, Err("cancelled".to_string()));
        assert!(baseline_dirs(&root).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn compute_refuses_a_commit_that_is_not_a_sha() {
        let (root, _sha) = repo("notsha", &[]);
        let c = checks(&[], &["echo hi"]);
        assert!(compute(&env(&root, &c, Duration::from_secs(30), &NO_CANCEL), "../x", &mut |_| {}).is_err());
        assert!(!root.join(".mezkaa").join("wt").join("x").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    fn sample(root: &Path, commit: &str, commands: &[&str]) -> Baseline {
        Baseline {
            version: BASELINE_FORMAT,
            root: root.to_string_lossy().to_string(),
            commit: commit.to_string(),
            commands: commands.iter().map(|s| s.to_string()).collect(),
            results: vec![CommandBaseline {
                cmd: commands[0].to_string(),
                status: CmdStatus::Failed,
                failures: vec![Failure::test("m/p.TestOld")],
                tests_ran: true,
            }],
            derived_from: None,
        }
    }

    fn key_of(b: &Baseline) -> BaselineKey {
        b.key()
    }

    #[test]
    fn cache_round_trips_and_misses_when_commands_or_commit_change() {
        let (root, sha) = repo("cache", &[]);
        let b = sample(&root, &sha, &["go test ./..."]);
        let key = key_of(&b);
        assert_eq!(load_cached(&key), None);
        store_cached(&b).unwrap();
        let p = cache_path(&key);
        assert_eq!(p.parent().unwrap(), root.join(".mezkaa").join("baseline"));
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        assert!(name.starts_with(&format!("{sha}-")) && name.ends_with(".json"), "{name}");
        assert_eq!(name.len(), sha.len() + 1 + 16 + 5, "16 hex digits of FNV-1a 64: {name}");
        assert_eq!(load_cached(&key), Some(b.clone()));
        let other_cmds = BaselineKey { commands: vec!["go vet ./...".into()], ..key.clone() };
        assert_ne!(cache_path(&other_cmds), p);
        assert_eq!(load_cached(&other_cmds), None);
        let other_commit = BaselineKey { commit: "0123456789abcdef0123456789abcdef01234567".into(), ..key.clone() };
        assert_eq!(load_cached(&other_commit), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn fnv1a_64_matches_the_reference_vectors() {
        assert_eq!(fnv1a64(b""), 0xcbf29ce484222325);
        assert_eq!(fnv1a64(b"a"), 0xaf63dc4c8601ec8c);
        assert_eq!(fnv1a64(b"foobar"), 0x85944171f73967e8);
    }

    #[test]
    fn cache_ignores_a_file_whose_commands_differ() {
        let (root, sha) = repo("collide", &[]);
        let key = BaselineKey { root: root.to_string_lossy().to_string(), commit: sha.clone(), commands: vec!["go test ./...".into()] };
        // A file at this key's path that records other commands (a hash collision).
        let colliding = sample(&root, &sha, &["something else"]);
        let p = cache_path(&key);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, serde_json::to_string(&colliding).unwrap()).unwrap();
        assert_eq!(load_cached(&key), None);
        // And one of another format version.
        let mut old = sample(&root, &sha, &["go test ./..."]);
        old.version = BASELINE_FORMAT + 1;
        std::fs::write(&p, serde_json::to_string(&old).unwrap()).unwrap();
        assert_eq!(load_cached(&key), None);
        // And a torn file.
        std::fs::write(&p, "{\"version\":1,").unwrap();
        assert_eq!(load_cached(&key), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn stale_baseline_worktree_is_swept_and_story_worktrees_are_untouched() {
        let (root, _sha) = repo("sweep", &[]);
        let wt = root.join(".mezkaa").join("wt");
        std::fs::create_dir_all(&wt).unwrap();
        let p = |n: &str| wt.join(n).to_string_lossy().to_string();
        git(&root, &["worktree", "add", "-q", "--detach", &p("baseline-x"), "HEAD"]);
        git(&root, &["worktree", "add", "-q", &p("story-S"), "-b", "agent/S"]);
        std::fs::write(wt.join("story-S").join("work.txt"), "uncommitted\n").unwrap();
        // Not baseline-* (detached), and baseline-* on a branch: both left alone.
        git(&root, &["worktree", "add", "-q", "--detach", &p("other"), "HEAD"]);
        git(&root, &["worktree", "add", "-q", &p("baseline-onbranch"), "-b", "keep/me"]);
        let branches_before = git(&root, &["branch", "--list"]);

        sweep_stale(&root);

        assert!(!wt.join("baseline-x").exists(), "the stale baseline dir is removed");
        let l = listed(&root);
        assert!(!l.contains("baseline-x"), "its worktree entry is gone: {l}");
        assert_eq!(std::fs::read_to_string(wt.join("story-S").join("work.txt")).unwrap(), "uncommitted\n");
        assert!(l.contains("story-S") && l.contains("refs/heads/agent/S"), "{l}");
        assert!(wt.join("other").exists() && l.contains("other"));
        assert!(wt.join("baseline-onbranch").exists() && l.contains("baseline-onbranch"));
        assert_eq!(git(&root, &["branch", "--list"]), branches_before, "no branch is deleted");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_sweep_spares_a_baseline_worktree_a_running_compute_owns() {
        let (root, _sha) = repo("sweeplive", &[]);
        let wt = root.join(".mezkaa").join("wt");
        std::fs::create_dir_all(&wt).unwrap();
        let live = wt.join("baseline-live");
        git(&root, &["worktree", "add", "-q", "--detach", &live.to_string_lossy(), "HEAD"]);
        let claim = Claim::acquire(&live, &NO_CANCEL).unwrap();
        sweep_stale(&root);
        assert!(live.exists() && listed(&root).contains("baseline-live"), "a live baseline worktree survives a sweep");
        drop(claim);
        sweep_stale(&root);
        assert!(!live.exists(), "once released it is stale and swept");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn unbuildable_needs_a_build_failure_and_no_test_evidence() {
        let build = Failure::build("m/p (build)", vec!["p.go:3:1: undefined: x".into()]);
        let mk = |results: Vec<CommandBaseline>| Baseline {
            version: BASELINE_FORMAT,
            root: "/r".into(),
            commit: "abc".into(),
            commands: results.iter().map(|r| r.cmd.clone()).collect(),
            results,
            derived_from: None,
        };
        let cb = |cmd: &str, status: CmdStatus, failures: Vec<Failure>, tests_ran: bool| CommandBaseline {
            cmd: cmd.into(),
            status,
            failures,
            tests_ran,
        };
        assert!(mk(vec![cb("go build ./...", CmdStatus::Failed, vec![build.clone()], false)]).unbuildable());
        assert!(!mk(vec![
            cb("go build ./...", CmdStatus::Failed, vec![build.clone()], false),
            cb("go test ./...", CmdStatus::Failed, vec![Failure::test("m/q.TestA")], true),
        ])
        .unbuildable(), "tests ran somewhere, so the base builds enough to test");
        assert!(!mk(vec![cb("go test ./...", CmdStatus::Failed, vec![Failure::test("m/q.TestA")], false)]).unbuildable());
        let out = Failure { id: "x (output)".into(), kind: FailureKind::Output, detail: vec![] };
        assert!(!mk(vec![cb("x", CmdStatus::Failed, vec![out], false)]).unbuildable());
        assert!(!mk(vec![]).unbuildable());
    }

    #[test]
    fn session_baselines_compute_once_per_key() {
        let (root, sha) = repo("session", &[]);
        let s = Arc::new(SessionBaselines::default());
        let calls = Arc::new(AtomicUsize::new(0));
        let key = BaselineKey { root: root.to_string_lossy().to_string(), commit: sha.clone(), commands: vec!["go test ./...".into()] };
        let barrier = Arc::new(Barrier::new(2));
        let handles: Vec<_> = (0..2)
            .map(|_| {
                let (s, calls, key, barrier, root, sha) = (s.clone(), calls.clone(), key.clone(), barrier.clone(), root.clone(), sha.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    s.get_or_compute(&key, &|| {
                        calls.fetch_add(1, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(300));
                        Ok(sample(&root, &sha, &["go test ./..."]))
                    })
                })
            })
            .collect();
        let got: Vec<_> = handles.into_iter().map(|h| h.join().unwrap().unwrap()).collect();
        assert_eq!(calls.load(Ordering::SeqCst), 1, "one compute for two concurrent callers");
        assert!(Arc::ptr_eq(&got[0], &got[1]));
        assert_eq!(s.get(&key).as_deref(), Some(&*got[0]));
        assert_eq!(load_cached(&key).as_ref(), Some(&*got[0]), "the computed baseline is stored on disk");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn session_baselines_read_the_disk_cache_before_computing_and_never_cache_an_error() {
        let (root, sha) = repo("sessiondisk", &[]);
        let b = sample(&root, &sha, &["go test ./..."]);
        let key = key_of(&b);
        let s = SessionBaselines::default();
        let calls = AtomicUsize::new(0);
        let failing = || {
            calls.fetch_add(1, Ordering::SeqCst);
            Err::<Baseline, String>("boom".into())
        };
        assert_eq!(s.get_or_compute(&key, &failing), Err("boom".into()));
        assert_eq!(s.get(&key), None, "an error is not remembered");
        store_cached(&b).unwrap();
        let got = s.get_or_compute(&key, &failing).unwrap();
        assert_eq!(*got, b);
        assert_eq!(calls.load(Ordering::SeqCst), 1, "the disk hit needs no compute");
        let other = BaselineKey { commit: "f".repeat(40), ..key.clone() };
        let inserted = s.insert(sample(&root, &"f".repeat(40), &["go test ./..."]));
        assert_eq!(s.get(&other).as_deref(), Some(&*inserted));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_cant_run_baseline_is_never_cached_on_disk() {
        // C2/F2: fixing the machine (JAVA_HOME, timeout_mins) must unblock the
        // next Start, whose fresh session re-checks instead of a stale CantRun.
        let (root, sha) = repo("cantruncache", &[]);
        let mut cr = sample(&root, &sha, &["./gradlew test"]);
        cr.results[0].status = CmdStatus::CantRun { why: "no Java runtime".into(), hint: "Install Java".into() };
        cr.results[0].failures.clear();
        let key = key_of(&cr);
        let calls = AtomicUsize::new(0);
        let compute = || {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(cr.clone())
        };
        let s = SessionBaselines::default();
        assert_eq!(*s.get_or_compute(&key, &compute).unwrap(), cr);
        assert!(!cache_path(&key).exists(), "a can't-run baseline is not written to disk");
        // The session keeps it (the hold ends the session anyway).
        let _ = s.get_or_compute(&key, &compute).unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // A cache written before this fix is not loaded: the next session computes.
        std::fs::create_dir_all(cache_path(&key).parent().unwrap()).unwrap();
        std::fs::write(cache_path(&key), serde_json::to_string(&cr).unwrap()).unwrap();
        assert_eq!(load_cached(&key), None);
        let next = SessionBaselines::default();
        let _ = next.get_or_compute(&key, &compute).unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2, "a stale can't-run cache is recomputed");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_baseline_cache_dir_is_git_excluded() {
        let (root, sha) = repo("excluded", &[]);
        store_cached(&sample(&root, &sha, &["go test ./..."])).unwrap();
        assert_eq!(git(&root, &["status", "--porcelain", "--untracked-files=all"]), "");
        let p = cache_path(&BaselineKey { root: root.to_string_lossy().to_string(), commit: sha, commands: vec!["go test ./...".into()] });
        let rel = p.strip_prefix(&root).unwrap().to_string_lossy().to_string();
        git(&root, &["check-ignore", "-q", "--", &rel]);
        let _ = std::fs::remove_dir_all(&root);
    }

    // ---- judge_command ----

    fn cb(status: CmdStatus, failures: Vec<Failure>) -> CommandBaseline {
        CommandBaseline { cmd: "go test ./...".into(), status, failures, tests_ran: true }
    }

    fn res(ok: bool, timed_out: bool) -> CheckResult {
        CheckResult {
            cmd: "go test ./...".into(),
            exit_code: Some(if ok { 0 } else { 1 }),
            ok,
            timed_out,
            cancelled: false,
            tail: String::new(),
            signal_lines: vec![],
        }
    }

    fn run(failures: Vec<Failure>) -> ParsedRun {
        ParsedRun { failures, tests_ran: true }
    }

    fn t(id: &str) -> Failure {
        Failure::test(id)
    }

    #[test]
    fn only_baseline_failures_pass_and_report_still_and_fixed() {
        let base = cb(CmdStatus::Failed, vec![t("m/p.TestA"), t("m/p.TestB")]);
        let j = judge_command(&base, &res(false, false), &run(vec![t("m/p.TestA")]), &[]);
        assert_eq!(j, CmdJudgement::BaselineOnly { still: vec![t("m/p.TestA")], fixed: vec![t("m/p.TestB")] });
        assert!(j.passes());
    }

    /// A project's setup ticket: the base had no code, so the command failed
    /// there with no identified failure; the story's run passes.
    #[test]
    fn setup_ticket_passes_when_base_had_no_code() {
        let base = cb(CmdStatus::Failed, vec![]);
        let j = judge_command(&base, &res(true, false), &run(vec![]), &["Package.swift".into()]);
        assert_eq!(j, CmdJudgement::Clean { fixed: vec![] });
        assert!(j.passes());
        // The base could not even start the command (exit 127): still a pass.
        let why = CmdStatus::CantRun { why: "command not found".into(), hint: "install it".into() };
        let j = judge_command(&cb(why, vec![]), &res(true, false), &run(vec![]), &["Package.swift".into()]);
        assert_eq!(j, CmdJudgement::Clean { fixed: vec![] });
        assert!(j.passes());
    }

    /// The same base, but the story's run still fails with the base's own
    /// unidentified output failure: baseline-only, so it passes.
    #[test]
    fn still_failing_on_empty_base_passes_as_baseline_only() {
        let out = Failure {
            id: "swift build (output)".into(),
            kind: FailureKind::Output,
            detail: vec!["error: Could not find Package.swift".into()],
        };
        let base = cb(CmdStatus::Failed, vec![out.clone()]);
        let j = judge_command(&base, &res(false, false), &run(vec![out.clone()]), &[]);
        assert_eq!(j, CmdJudgement::BaselineOnly { still: vec![out], fixed: vec![] });
        assert!(j.passes());
    }

    #[test]
    fn an_id_outside_the_baseline_is_new() {
        let base = cb(CmdStatus::Failed, vec![t("m/p.TestA")]);
        let j = judge_command(&base, &res(false, false), &run(vec![t("m/p.TestA"), t("m/p.TestNew")]), &[]);
        assert_eq!(
            j,
            CmdJudgement::New { new: vec![t("m/p.TestNew")], still: vec![t("m/p.TestA")], known: vec![t("m/p.TestA")], timed_out: false }
        );
        assert!(!j.passes());
        // The command failing on the base too is never enough.
        let j = judge_command(&cb(CmdStatus::Failed, vec![]), &res(false, false), &run(vec![t("m/p.TestNew")]), &[]);
        assert!(matches!(j, CmdJudgement::New { .. }));
    }

    #[test]
    fn a_build_id_matches_only_with_identical_lines() {
        let base = cb(CmdStatus::Failed, vec![Failure::build("m/p (build)", vec!["p.go:3:1: undefined: x".into()])]);
        let now = Failure::build("m/p (build)", vec!["p.go:9:1: undefined: y".into()]);
        let j = judge_command(&base, &res(false, false), &run(vec![now.clone()]), &[]);
        match j {
            CmdJudgement::New { new, still, .. } => {
                assert_eq!(new, vec![now]);
                assert!(still.is_empty());
            }
            j => panic!("expected New, got {j:?}"),
        }
    }

    #[test]
    fn a_fallback_failure_matches_only_identical_lines() {
        let out = |l: &str| Failure { id: "x (output)".into(), kind: FailureKind::Output, detail: vec![l.into()] };
        let base = cb(CmdStatus::Failed, vec![out("boom")]);
        let same = judge_command(&base, &res(false, false), &run(vec![out("boom")]), &[]);
        assert!(matches!(same, CmdJudgement::BaselineOnly { .. }));
        let other = judge_command(&base, &res(false, false), &run(vec![out("bang")]), &[]);
        assert!(matches!(other, CmdJudgement::New { .. }));
    }

    #[test]
    fn a_still_broken_package_the_story_touches_is_broken_package() {
        let b = Failure::build("cmd/prod-sql (build)", vec!["x.go:1:1: bad".into()]);
        let base = cb(CmdStatus::Failed, vec![b.clone()]);
        let j = judge_command(&base, &res(false, false), &run(vec![b]), &["cmd/prod-sql/main.go".into()]);
        assert_eq!(j, CmdJudgement::BrokenPackage { packages: vec!["cmd/prod-sql".into()] });
        assert!(!j.passes());
    }

    #[test]
    fn an_untouched_broken_package_is_baseline_only() {
        let b = Failure::build("cmd/prod-sql (build)", vec!["x.go:1:1: bad".into()]);
        let base = cb(CmdStatus::Failed, vec![b.clone()]);
        let j = judge_command(&base, &res(false, false), &run(vec![b.clone()]), &["internal/other/a.go".into()]);
        assert_eq!(j, CmdJudgement::BaselineOnly { still: vec![b], fixed: vec![] });
    }

    #[test]
    fn story_only_timeout_is_new_but_a_timeout_also_on_base_is_cant_run() {
        let base = cb(CmdStatus::Failed, vec![t("m/p.TestA")]);
        let j = judge_command(&base, &res(false, true), &run(vec![]), &[]);
        assert_eq!(j, CmdJudgement::New { new: vec![], still: vec![], known: vec![t("m/p.TestA")], timed_out: true });
        let hint = TIMEOUT_HINT.to_string();
        let tb = cb(CmdStatus::CantRun { why: "timed out after 1 min on the base".into(), hint: hint.clone() }, vec![]);
        let j = judge_command(&tb, &res(false, true), &run(vec![]), &[]);
        assert_eq!(j, CmdJudgement::CantRun(CantRun { why: "timed out after 1 min on the base".into(), hint }));
    }

    #[test]
    fn clean_run_reports_every_base_failure_fixed() {
        let base = cb(CmdStatus::Failed, vec![t("m/p.TestA")]);
        let j = judge_command(&base, &res(true, false), &run(vec![]), &[]);
        assert_eq!(j, CmdJudgement::Clean { fixed: vec![t("m/p.TestA")] });
        assert!(j.passes());
    }

    #[test]
    fn cant_run_comes_first() {
        let mut r = res(false, false);
        r.exit_code = Some(127);
        r.tail = "sh: nope: command not found".into();
        let j = judge_command(&cb(CmdStatus::Passed, vec![]), &r, &run(vec![]), &[]);
        assert!(matches!(j, CmdJudgement::CantRun(_)));
    }

    #[test]
    fn package_of_and_touches() {
        assert_eq!(package_of("cmd/prod-sql (build)"), Some("cmd/prod-sql".into()));
        assert_eq!(package_of(":composeApp:compileDebugKotlinAndroid (compile)"), Some("composeApp".into()));
        assert_eq!(package_of("x (output)"), None);
        assert_eq!(package_of("m/p (package)"), None);
        let c = |s: &str| vec![s.to_string()];
        assert!(touches("cmd/prod-sql", &c("cmd/prod-sql/main.go")));
        assert!(touches("m/cmd/prod-sql", &c("cmd/prod-sql/main.go")));
        assert!(touches("composeApp", &c("composeApp/src/main/A.kt")));
        assert!(!touches("composeApp", &c("other/A.kt")));
        assert!(touches(".", &c("main.go")));
        assert!(!touches(".", &c("sub/main.go")));
        assert!(!touches("cmd/prod", &c("cmd/prod-sql/main.go")));
    }

    #[test]
    fn combine_rerun_keeps_only_failures_new_on_both_runs() {
        let (x, y) = (t("m/p.X"), t("m/p.Y"));
        let new = |n: Vec<Failure>| CmdJudgement::New { new: n, still: vec![], known: vec![], timed_out: false };
        let (j, flaky) = combine_rerun(new(vec![x.clone(), y.clone()]), new(vec![y.clone()]));
        assert_eq!(j, new(vec![y]));
        assert_eq!(flaky, vec![x.clone()]);
        // Nothing in common (F1): the re-run's own new failures decide; the
        // first run's are flaky, but the command still fails.
        let known = vec![t("m/p.Old")];
        let first = new(vec![x.clone()]);
        let second = CmdJudgement::New { new: vec![t("m/p.Z")], still: vec![t("m/p.Old")], known: known.clone(), timed_out: false };
        let (j, flaky) = combine_rerun(first, second.clone());
        assert_eq!(j, second);
        assert_eq!(flaky, vec![x]);
    }

    #[test]
    fn combine_rerun_fails_a_command_new_on_both_runs_with_disjoint_failures() {
        // C1/F1: a varying fallback id (jest's "(5.123 s)", a port, a seed) or
        // a nondeterministic story failure differs on each run: never a pass.
        let out = |line: &str| Failure { id: "npm test (output)".into(), kind: FailureKind::Output, detail: vec![line.into()] };
        let (a, b) = (out("FAIL src/a.test.ts (5.123 s)"), out("FAIL src/a.test.ts (4.987 s)"));
        let first = CmdJudgement::New { new: vec![a.clone()], still: vec![], known: vec![], timed_out: false };
        let second = CmdJudgement::New { new: vec![b.clone()], still: vec![], known: vec![], timed_out: false };
        let (j, flaky) = combine_rerun(first, second);
        assert!(!j.passes(), "{j:?}");
        match j {
            CmdJudgement::New { new, timed_out: false, .. } => assert_eq!(new, vec![b]),
            j => panic!("expected the re-run's New, got {j:?}"),
        }
        assert_eq!(flaky, vec![a]);
        // A re-run that only grows keeps every failure it saw; nothing is flaky.
        let (x, y) = (t("m/p.X"), t("m/p.Y"));
        let new = |n: Vec<Failure>| CmdJudgement::New { new: n, still: vec![], known: vec![], timed_out: false };
        assert_eq!(combine_rerun(new(vec![x.clone()]), new(vec![x.clone(), y.clone()])), (new(vec![x, y]), vec![]));
    }

    #[test]
    fn combine_rerun_passes_when_the_rerun_is_clean() {
        let x = t("m/p.X");
        let first = CmdJudgement::New { new: vec![x.clone()], still: vec![], known: vec![], timed_out: false };
        let (j, flaky) = combine_rerun(first.clone(), CmdJudgement::Clean { fixed: vec![] });
        assert_eq!(j, CmdJudgement::Clean { fixed: vec![] });
        assert_eq!(flaky, vec![x]);
        let bp = CmdJudgement::BrokenPackage { packages: vec!["p".into()] };
        assert_eq!(combine_rerun(first, bp.clone()), (bp.clone(), vec![]));
        assert_eq!(combine_rerun(bp.clone(), CmdJudgement::Clean { fixed: vec![] }), (bp, vec![]));
    }

    #[test]
    fn combine_rerun_never_turns_a_timeout_into_a_pass() {
        let to = CmdJudgement::New { new: vec![], still: vec![], known: vec![t("m/p.Old")], timed_out: true };
        assert_eq!(combine_rerun(to.clone(), to.clone()), (to.clone(), vec![]));
        let z = CmdJudgement::New { new: vec![t("m/p.Z")], still: vec![], known: vec![], timed_out: false };
        assert_eq!(combine_rerun(to.clone(), z), (to, vec![]));
    }

    #[test]
    fn touches_a_broken_cargo_crate_from_any_rust_change() {
        assert!(touches("mezkaa-app", &["src-tauri/src/x.rs".to_string()]));
        assert!(touches("mezkaa-app", &["Cargo.lock".to_string()]));
        // A Gradle module is not touched by a .rs file.
        let b = Failure::build(":composeApp:compileKotlin (compile)", vec!["e".into()]);
        let base = cb(CmdStatus::Failed, vec![b.clone()]);
        let j = judge_command(&base, &res(false, false), &run(vec![b.clone()]), &["tools/x.rs".into()]);
        assert!(matches!(j, CmdJudgement::BaselineOnly { .. }), "{j:?}");
        let cargo = Failure::build("mezkaa-app (build)", vec!["e".into()]);
        let base = cb(CmdStatus::Failed, vec![cargo.clone()]);
        let j = judge_command(&base, &res(false, false), &run(vec![cargo]), &["src-tauri/src/x.rs".into()]);
        assert!(matches!(j, CmdJudgement::BrokenPackage { .. }), "{j:?}");
    }

    #[test]
    fn touches_by_path_component() {
        assert!(touches("foo", &["crates/foo/src/a.txt".to_string()]));
        assert!(!touches("foo", &["crates/foobar/src/a.txt".to_string()]));
        assert!(!touches("mezkaa-app", &["README.md".to_string(), "docs/a.md".to_string()]));
    }

    // ---- run_all_judged ----

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mezkaa_judged_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Runs `cmds` with a judge built from `parse_all` + `judge_command`
    /// against `base` (the same baseline for every command).
    fn judged(cmds: &[&str], dir: &Path, base: Vec<Failure>, timeout: Duration, cancel: &AtomicBool) -> (Vec<JudgedCheck>, Vec<String>) {
        let cmds: Vec<String> = cmds.iter().map(|s| s.to_string()).collect();
        let mut lines: Vec<String> = Vec::new();
        let out = {
            let mut judge = |i: usize, r: &CheckResult, since: SystemTime| {
                let tail: Vec<String> = r.tail.lines().map(|l| l.to_string()).collect();
                let run = parse_all(&cmds[i], &r.signal_lines, &tail, dir, since, !r.ok);
                let cb = CommandBaseline {
                    cmd: cmds[i].clone(),
                    status: if base.is_empty() { CmdStatus::Passed } else { CmdStatus::Failed },
                    failures: base.clone(),
                    tests_ran: true,
                };
                judge_command(&cb, r, &run, &[])
            };
            run_all_judged(&cmds, dir, &[], &[], timeout, cancel, &mut |l| lines.push(l.to_string()), &mut judge)
        };
        (out, lines)
    }

    const FAIL_F: &str = "printf -- '--- FAIL: TestF (0.00s)\\nFAIL\\nFAIL\\tm/p\\t0.01s\\n'; exit 1";

    #[test]
    fn run_all_judged_baseline_only_failure_does_not_stop_later_commands() {
        let d = tmpdir("baseonly");
        let (out, lines) = judged(&[FAIL_F, "touch second.txt"], &d, vec![Failure::test("m/p.TestF")], Duration::from_secs(30), &NO_CANCEL);
        assert_eq!(out.len(), 2);
        assert!(matches!(out[0].judgement, CmdJudgement::BaselineOnly { .. }));
        assert!(out[1].judgement.passes());
        assert!(d.join("second.txt").exists());
        assert!(lines.contains(&"  only failures already on the base; continuing".to_string()));
        assert!(lines.contains(&format!("$ {FAIL_F}")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn run_all_judged_new_failure_stops_the_run() {
        let d = tmpdir("newstops");
        let cmd = format!("echo x >> runs.txt; {FAIL_F}");
        let (out, _) = judged(&[&cmd, "touch second.txt"], &d, vec![], Duration::from_secs(30), &NO_CANCEL);
        assert_eq!(out.len(), 1);
        assert!(!out[0].judgement.passes());
        assert!(!d.join("second.txt").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn run_all_judged_a_flaky_failure_is_rerun_once_and_does_not_fail() {
        let d = tmpdir("flaky");
        let cmd = format!("if [ -f marker ]; then exit 0; fi; touch marker; {FAIL_F}");
        let (out, lines) = judged(&[&cmd, "touch second.txt"], &d, vec![], Duration::from_secs(30), &NO_CANCEL);
        assert_eq!(out.len(), 2);
        assert!(out[0].judgement.passes());
        assert_eq!(out[0].flaky, vec![Failure::test("m/p.TestF")]);
        assert!(out[0].result.ok, "result is the second run's");
        assert!(d.join("second.txt").exists());
        assert!(lines.contains(&format!("↻ new failures in `{cmd}`; re-running it once to rule out a flaky test")));
        assert!(lines.contains(&"~ flaky (passed on re-run): m/p.TestF".to_string()));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn run_all_judged_a_failure_new_on_both_runs_counts() {
        let d = tmpdir("both");
        let cmd = format!("echo x >> runs.txt; {FAIL_F}");
        let (out, _) = judged(&[&cmd], &d, vec![], Duration::from_secs(30), &NO_CANCEL);
        assert_eq!(out.len(), 1);
        match &out[0].judgement {
            CmdJudgement::New { new, .. } => assert_eq!(*new, vec![Failure::test("m/p.TestF")]),
            j => panic!("{j:?}"),
        }
        assert!(out[0].flaky.is_empty());
        assert_eq!(std::fs::read_to_string(d.join("runs.txt")).unwrap().lines().count(), 2);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn run_all_judged_timeouts_are_not_rerun() {
        let d = tmpdir("timeout");
        let (out, _) = judged(&["echo x >> runs.txt; sleep 30"], &d, vec![], Duration::from_millis(500), &NO_CANCEL);
        assert_eq!(out.len(), 1);
        assert!(matches!(out[0].judgement, CmdJudgement::New { timed_out: true, .. }));
        assert_eq!(std::fs::read_to_string(d.join("runs.txt")).unwrap().lines().count(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn run_all_judged_cancel_stops_without_a_rerun() {
        let d = tmpdir("cancel");
        let cancel = Arc::new(AtomicBool::new(false));
        let c2 = cancel.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1500));
            c2.store(true, Ordering::SeqCst);
        });
        let cmd = "echo x >> runs.txt; printf -- '--- FAIL: TestF (0.00s)\\nFAIL\\nFAIL\\tm/p\\t0.01s\\n'; sleep 30".to_string();
        let (out, _) = judged(&[&cmd, "touch second.txt"], &d, vec![], Duration::from_secs(60), &cancel);
        t.join().unwrap();
        assert_eq!(out.len(), 1);
        assert!(out[0].result.cancelled);
        assert!(!d.join("second.txt").exists());
        assert_eq!(std::fs::read_to_string(d.join("runs.txt")).unwrap().lines().count(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn run_all_judged_a_rerun_that_times_out_fails_the_command() {
        let d = tmpdir("rerunto");
        let cmd = format!("if [ -f marker ]; then sleep 30; exit 0; fi; touch marker; {FAIL_F}");
        let (out, _) = judged(&[&cmd, "touch second.txt"], &d, vec![], Duration::from_secs(1), &NO_CANCEL);
        assert_eq!(out.len(), 1);
        assert!(!out[0].judgement.passes(), "{:?}", out[0].judgement);
        assert!(matches!(out[0].judgement, CmdJudgement::New { timed_out: true, .. }));
        assert!(out[0].flaky.is_empty());
        assert!(!d.join("second.txt").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn combine_rerun_unresolved_empty_rerun_keeps_the_first_judgement() {
        let a = Failure::test("m/p.TestA");
        let first = CmdJudgement::New { new: vec![a], still: vec![], known: vec![], timed_out: false };
        let second = CmdJudgement::New { new: vec![], still: vec![], known: vec![], timed_out: false };
        assert_eq!(combine_rerun(first.clone(), second), (first, vec![]));
    }

    // ---- pre-flight messages and red-base reporting (Task 8) ----------

    fn base_of(results: Vec<CommandBaseline>) -> Baseline {
        Baseline {
            version: BASELINE_FORMAT,
            root: "/r".into(),
            commit: "abc".into(),
            commands: results.iter().map(|r| r.cmd.clone()).collect(),
            results,
            derived_from: None,
        }
    }

    #[test]
    fn red_base_line_matches_the_spec_text() {
        let one = vec!["cmd/prod-sql.TestSanitizeCanonicalArchivePreservesModeratorTrustTierSeed".to_string()];
        assert_eq!(
            red_base_line("lumen-admin-go", "main", &one).as_deref(),
            Some("⚠ lumen-admin-go: main already fails 1 test: cmd/prod-sql.TestSanitizeCanonicalArchivePreservesModeratorTrustTierSeed. Stories run anyway; these failures are not counted against them.")
        );
        let seven: Vec<String> = (1..=7).map(|i| format!("p.T{i}")).collect();
        assert_eq!(
            red_base_line("api", "main", &seven).as_deref(),
            Some("⚠ api: main already fails 7 tests: p.T1, p.T2, p.T3, p.T4, p.T5 and 2 more. Stories run anyway; these failures are not counted against them.")
        );
        let five: Vec<String> = (1..=5).map(|i| format!("p.T{i}")).collect();
        assert_eq!(
            red_base_line("api", "main", &five).as_deref(),
            Some("⚠ api: main already fails 5 tests: p.T1, p.T2, p.T3, p.T4, p.T5. Stories run anyway; these failures are not counted against them.")
        );
        assert_eq!(red_base_line("api", "main", &[]), None, "a green base says nothing");
    }

    #[test]
    fn preflight_issues_name_component_command_and_fix() {
        let b = base_of(vec![
            CommandBaseline { cmd: "go vet ./...".into(), status: CmdStatus::Passed, failures: vec![], tests_ran: false },
            CommandBaseline {
                cmd: "./gradlew test".into(),
                status: CmdStatus::CantRun { why: "no Java runtime".into(), hint: "Install Java 17 or fix `JAVA_HOME`, then press ▶".into() },
                failures: vec![],
                tests_ran: false,
            },
        ]);
        assert_eq!(
            preflight_issues("lumen-cmp", "main", &b),
            vec!["lumen-cmp: `./gradlew test` can't run on this machine: no Java runtime. Install Java 17 or fix `JAVA_HOME`, then press ▶".to_string()]
        );
        let red = base_of(vec![cb(CmdStatus::Failed, vec![t("m/p.TestOld")])]);
        assert!(preflight_issues("api", "main", &red).is_empty(), "a red but runnable base is no pre-flight issue");
        assert_eq!(compute_error_issue("api", "could not create the base worktree: boom").as_deref(),
            Some("api: could not create the base worktree: boom. Fix it, then press ▶"));
        assert_eq!(compute_error_issue("api", "cancelled"), None, "a cancel is not an issue");
    }

    #[test]
    fn an_unbuildable_base_refuses_with_doesnt_build() {
        let lines = |n: usize| (1..=n).map(|i| format!("p.go:{i}:1: undefined: x{i}")).collect::<Vec<_>>();
        let b = base_of(vec![CommandBaseline {
            cmd: "go test ./...".into(),
            status: CmdStatus::Failed,
            failures: vec![Failure::build("m/p (build)", lines(2)), Failure::build("m/q (build)", lines(4))],
            tests_ran: false,
        }]);
        assert!(b.unbuildable());
        assert_eq!(
            preflight_issues("lumen-admin-go", "main", &b),
            vec!["lumen-admin-go: `main` doesn't build: p.go:1:1: undefined: x1; p.go:2:1: undefined: x2; p.go:1:1: undefined: x1. Fix it, then press ▶".to_string()]
        );
    }

    #[test]
    fn red_base_reporter_reports_each_root_once_and_notifies_once() {
        let r = RedBaseReporter::default();
        assert!(r.first_report("/p/api"));
        assert!(!r.first_report("/p/api"), "once per root");
        assert!(r.first_report("/p/app"));
        assert!(r.take_notify());
        assert!(!r.take_notify(), "once per session");
    }

    fn jc(j: CmdJudgement, tail: &str) -> JudgedCheck {
        let mut result = res(false, false);
        result.tail = tail.to_string();
        JudgedCheck { result, judgement: j, flaky: vec![] }
    }

    #[test]
    fn new_failures_feedback_lists_only_new_ids() {
        let j = jc(
            CmdJudgement::New { new: vec![t("a::b"), t("c::d")], still: vec![t("old1")], known: vec![], timed_out: false },
            "tail text",
        );
        let issues = story_check_issues(&[("app".into(), "main".into(), vec![j])]);
        assert_eq!(issues[0], "check `go test ./...` has new failures: a::b, c::d\ntail text");
        assert!(!issues[0].contains("old1"));
        let to = jc(
            CmdJudgement::New { new: vec![], still: vec![], known: vec![], timed_out: true },
            "slow",
        );
        let issues = story_check_issues(&[("app".into(), "main".into(), vec![to])]);
        assert_eq!(issues[0], "check `go test ./...` timed out (it did not on the base):\nslow");
    }

    #[test]
    fn an_output_only_failure_shows_its_first_detail_line() {
        let out = |detail: Vec<&str>| Failure {
            id: "x (output)".into(),
            kind: FailureKind::Output,
            detail: detail.into_iter().map(String::from).collect(),
        };
        let run = |new: Vec<Failure>| {
            let j = jc(CmdJudgement::New { new, still: vec![], known: vec![], timed_out: false }, "t");
            story_check_issues(&[("app".into(), "main".into(), vec![j])])
        };
        assert_eq!(run(vec![out(vec!["", "cap-probe check: no CapProbe"])])[0],
            "check `go test ./...` failed: cap-probe check: no CapProbe\nt");
        assert_eq!(run(vec![out(vec![])])[0], "check `go test ./...` failed\nt");
        assert_eq!(run(vec![t("a::b"), out(vec!["zzz"])])[0], "check `go test ./...` has new failures: a::b, x (output)\nt");
    }

    #[test]
    fn known_failures_go_in_one_leave_alone_issue() {
        let a = jc(
            CmdJudgement::New { new: vec![t("n1")], still: vec![t("k1")], known: vec![t("k2")], timed_out: false },
            "",
        );
        let b = jc(CmdJudgement::BaselineOnly { still: vec![t("k1"), t("k3")], fixed: vec![] }, "");
        let issues = story_check_issues(&[("app".into(), "main".into(), vec![a, b])]);
        assert_eq!(issues.len(), 2);
        assert_eq!(issues[1], format!("{LEAVE_ALONE_PREFIX}k1, k2, k3"));
        let only = jc(CmdJudgement::BaselineOnly { still: vec![t("k1")], fixed: vec![] }, "");
        assert!(story_check_issues(&[("app".into(), "main".into(), vec![only])]).is_empty());
    }

    #[test]
    fn broken_package_issue_names_the_base() {
        let j = jc(CmdJudgement::BrokenPackage { packages: vec!["pkg/a".into(), "pkg/b".into()] }, "");
        let issues = story_check_issues(&[("app".into(), "main".into(), vec![j])]);
        assert_eq!(
            issues,
            vec![
                "pkg/a: this package didn't build on `main` either; your change can't be verified".to_string(),
                "pkg/b: this package didn't build on `main` either; your change can't be verified".to_string(),
            ]
        );
    }

    // ---- story records and the feature-tip baseline (Task 11) ----------

    #[test]
    fn derive_drops_only_the_fixed_failures() {
        let prev = Baseline {
            root: "/r".into(),
            commit: "a".repeat(40),
            ..base_of(vec![
                CommandBaseline { cmd: "go build ./...".into(), status: CmdStatus::Failed, failures: vec![t("m/p.TestA"), t("m/p.TestB")], tests_ran: true },
                CommandBaseline { cmd: "go test ./...".into(), status: CmdStatus::Failed, failures: vec![t("m/q.TestC")], tests_ran: true },
                CommandBaseline { cmd: "go vet ./...".into(), status: CmdStatus::Passed, failures: vec![], tests_ran: false },
            ])
        };
        let tip = "b".repeat(40);
        let d = derive(&prev, &tip, &["m/p.TestA".into(), "m/q.TestC".into(), "m/z.TestNotThere".into()]);
        assert_eq!(d.commit, tip);
        assert_eq!(d.derived_from, Some(prev.commit.clone()));
        assert_eq!((d.version, d.root.as_str(), &d.commands), (prev.version, "/r", &prev.commands));
        assert_eq!(d.results[0].status, CmdStatus::Failed, "a command with a failure left stays failed");
        assert_eq!(d.results[0].failures, vec![t("m/p.TestB")]);
        assert_eq!(d.results[1].status, CmdStatus::Passed, "a failed command left with none passes");
        assert!(d.results[1].failures.is_empty());
        assert_eq!(d.results[2], prev.results[2]);
        assert_eq!(derive(&prev, &tip, &[]).results, prev.results, "nothing fixed drops nothing");
    }

    #[test]
    fn derive_after_merge_needs_the_previous_tip_baseline() {
        let (root, sha) = repo("derivemerge", &[]);
        let cmds = vec!["go test ./...".to_string()];
        let (t1, t2) = ("1".repeat(40), "2".repeat(40));
        let key = |c: &str| BaselineKey { root: root.to_string_lossy().to_string(), commit: c.into(), commands: cmds.clone() };
        let s = SessionBaselines::default();
        // Unknown previous tip: nothing is stored, so the new tip is computed later.
        derive_after_merge(&s, &root, &sha, &t1, &cmds, &["m/p.TestOld".into()]);
        assert_eq!(s.get(&key(&t1)), None);
        assert_eq!(load_cached(&key(&t1)), None);
        // From the session.
        s.insert(sample(&root, &sha, &["go test ./..."]));
        derive_after_merge(&s, &root, &sha, &t1, &cmds, &["m/p.TestOld".into()]);
        let d = s.get(&key(&t1)).unwrap();
        assert_eq!(d.derived_from.as_deref(), Some(sha.as_str()));
        assert!(d.failures().is_empty());
        assert_eq!(load_cached(&key(&t1)), None, "a derived baseline never reaches the disk cache");
        // The previous tip's baseline from the disk cache (a later session).
        store_cached(&sample(&root, &t1, &["go test ./..."])).unwrap();
        let later = SessionBaselines::default();
        derive_after_merge(&later, &root, &t1, &t2, &cmds, &[]);
        assert_eq!(later.get(&key(&t2)).unwrap().derived_from.as_deref(), Some(t1.as_str()));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn story_records_round_trip_beside_the_cache_and_record_start_never_overwrites() {
        let (root, sha) = repo("storyrec", &[]);
        assert_eq!(story_record_path(&root, "S-1"), root.join(".mezkaa").join("baseline").join("stories").join("S-1.json"));
        assert!(story_record_path(&root, "../x/y").starts_with(root.join(".mezkaa").join("baseline").join("stories")),
            "an odd story id stays inside the records dir");
        assert_eq!(load_story_record(&root, "S-1"), None);
        record_start(&root, "S-1", &sha);
        assert_eq!(load_story_record(&root, "S-1"), Some(StoryBaselineRecord { start_commit: sha.clone(), ..Default::default() }));
        record_start(&root, "S-1", &"f".repeat(40));
        assert_eq!(load_story_record(&root, "S-1").unwrap().start_commit, sha, "an existing record keeps its start");
        let r = StoryBaselineRecord {
            start_commit: sha.clone(),
            still_failing: vec!["m/p.TestOld".into()],
            fixed: vec!["m/p.TestGone".into()],
            flaky: vec!["m/p.TestFlaky".into()],
        };
        save_story_record(&root, "S-1", &r).unwrap();
        assert_eq!(load_story_record(&root, "S-1"), Some(r.clone()));
        assert_eq!(git(&root, &["status", "--porcelain", "--untracked-files=all"]), "", "records are git-excluded");
        // A sweep of stale baseline worktrees never touches the records.
        let wt = root.join(".mezkaa").join("wt");
        std::fs::create_dir_all(&wt).unwrap();
        git(&root, &["worktree", "add", "-q", "--detach", &wt.join("baseline-old").to_string_lossy(), "HEAD"]);
        sweep_stale(&root);
        assert!(!wt.join("baseline-old").exists());
        assert_eq!(load_story_record(&root, "S-1"), Some(r));
        let _ = std::fs::remove_dir_all(&root);
    }
}
