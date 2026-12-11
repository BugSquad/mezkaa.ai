//! Git plumbing: pure argv builders (unit-tested) + a `run_git` executor behind
//! the `GitOps` trait, so runtime orchestration can be mocked. Worktree isolation
//! per agent run: `git worktree add <wt> -b agent/<story>` off HEAD.

#![allow(dead_code)]

use std::path::Path;
use std::process::Command;

pub fn worktree_add_argv(worktree: &str, branch: &str) -> Vec<String> {
    vec!["worktree".into(), "add".into(), worktree.into(), "-b".into(), branch.into()]
}

/// Attach an EXISTING branch to a fresh worktree at its current tip (no `-b`, no
/// new branch). Chains a follow-up run (e.g. a fix) onto a story's branch.
pub fn worktree_add_at_argv(worktree: &str, branch: &str) -> Vec<String> {
    vec!["worktree".into(), "add".into(), worktree.into(), branch.into()]
}

/// Lay out per-component worktrees for a multi-repo run under one shared run dir.
/// Returns `(component_root, worktree_path, branch)` per component, where `branch`
/// is the caller's stable `agent/<story>` branch — the SAME in every repo, so the
/// reviewer's union diff sees each repo's accumulated author+fix work.
pub fn run_dir_worktrees(
    project_root: &str,
    run_id: &str,
    branch: &str,
    components: &[String],
) -> Vec<(String, String, String)> {
    components
        .iter()
        .map(|c| {
            let root = format!("{project_root}/{c}");
            let worktree = format!("{project_root}/.mezkaa/wt/{run_id}/{c}");
            (root, worktree, branch.to_string())
        })
        .collect()
}

pub fn worktree_remove_argv(worktree: &str) -> Vec<String> {
    vec!["worktree".into(), "remove".into(), "--force".into(), worktree.into()]
}

pub fn worktree_prune_argv() -> Vec<String> {
    vec!["worktree".into(), "prune".into()]
}

/// Best-effort: drop git's admin metadata for worktrees whose dirs were deleted
/// (e.g. a crash/exit mid-run), so a later `worktree add` on the same branch does
/// not fail with "already checked out". No-op / Err if `root` isn't a git repo.
pub fn prune_worktrees(root: &Path) -> Result<(), String> {
    run_git(root, &worktree_prune_argv()).map(|_| ())
}

pub fn branch_exists_argv(branch: &str) -> Vec<String> {
    vec![
        "rev-parse".into(),
        "--verify".into(),
        "--quiet".into(),
        format!("refs/heads/{branch}"),
    ]
}

pub fn commit_argv(msg: &str) -> Vec<String> {
    vec!["commit".into(), "--no-verify".into(), "-m".into(), msg.into()]
}

pub fn status_porcelain_argv() -> Vec<String> {
    vec!["status".into(), "--porcelain".into()]
}

/// Prefixed to every git Mezkaa runs. Workers write the shared `.git` (hooks and
/// config), so no hook, fsmonitor or signing command may run under Mezkaa's git.
const SAFE_GIT_ARGS: [&str; 8] = [
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "commit.gpgsign=false",
    "-c",
    "tag.gpgsign=false",
];

/// A `git` command in `cwd` with `SAFE_GIT_ARGS` applied and the user's own
/// environment, credentials included. Only `run_git_credentialed` uses it.
/// PATH is the one Mezkaa gives every child (as `RealGh` does), so a credential
/// helper like `gh auth git-credential` resolves even when the app was
/// launched from Finder.
fn credentialed_git_command(cwd: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.args(SAFE_GIT_ARGS).current_dir(cwd).env("PATH", crate::tools::child_path());
    cmd
}

/// A local `git` command in `cwd`: `SAFE_GIT_ARGS` plus the worker env, so a
/// `gpg.program`, filter, `diff.external` or merge driver a worker writes into
/// the shared `.git/config` runs with no credentials. `Err` (git is not run)
/// when the lockdown can't be applied.
fn git_command(cwd: &Path) -> Result<Command, String> {
    let mut cmd = credentialed_git_command(cwd);
    crate::engine::apply_worker_env(&mut cmd, &[])?;
    Ok(cmd)
}

/// Run `git <args>` in `cwd`; trimmed stdout on success, trimmed stderr as Err.
/// For local commands only; anything that talks to a remote goes through
/// `run_git_credentialed`.
pub(crate) fn run_git(cwd: &Path, args: &[String]) -> Result<String, String> {
    output_of(git_command(cwd)?, args)
}

/// Run `cmd` with `args` appended, with `run_git`'s result shape.
fn output_of(mut cmd: Command, args: &[String]) -> Result<String, String> {
    let out = cmd
        .args(args)
        .output()
        .map_err(|e| format!("failed to run git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// A remote name git could never confuse with a URL or path. Defence in depth:
/// git looks a push/fetch target up as a configured remote name before using
/// it as a URL, and while current git skips `/`-containing names, a
/// `remote."<the trusted URL>".url` entry is refused rather than relied on.
fn is_plain_remote_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', ':', '\\'])
}

/// The repo-level (`local`/`worktree`) config keys a network git command may
/// run with: what a fresh clone writes, plus identity. Anything else could run
/// a command, change the transport or redirect credentials, and the keys that
/// do so (hooks, `credential.*`, `url.*`, most of `http.*`, `push.*`, includes,
/// submodules, ...) are too many to deny one by one. Matched case-insensitively.
fn is_allowed_config_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    let (section, rest) = k.split_once('.').unwrap_or((k.as_str(), ""));
    let (sub, var) = match rest.rsplit_once('.') {
        Some((s, v)) => (Some(s), v),
        None => (None, rest),
    };
    match (section, sub) {
        ("core", None) => matches!(
            var,
            "repositoryformatversion" | "filemode" | "bare" | "logallrefupdates" | "ignorecase"
                | "precomposeunicode" | "symlinks" | "autocrlf" | "eol"
        ),
        ("remote", Some(name)) => {
            is_plain_remote_name(name) && matches!(var, "url" | "fetch" | "pushurl")
        }
        // No branch.<name>.* key affects fetch, ls-remote or push to an
        // explicit URL with an explicit refspec (e.g. VS Code's
        // `vscode-merge-base`). Branch names may contain `/`.
        ("branch", Some(name)) => {
            !name.is_empty()
                && name != "."
                && name != ".."
                && !name.chars().any(|c| c == ':' || c == '\\' || c.is_whitespace() || c.is_control())
        }
        ("user", None) => matches!(var, "name" | "email"),
        ("extensions", None) => matches!(var, "worktreeconfig" | "objectformat" | "refstorage"),
        ("lfs", None) => var == "repositoryformatversion",
        ("http", None) => var == "postbuffer",
        _ => false,
    }
}

/// The keys outside the allowlist in a `git config --list --show-scope -z`
/// listing (NUL-separated scope / `key\nvalue` pairs) that come from `local` or
/// `worktree` scope: the config workers can write. Global, system and
/// command-line config are the user's own and never count.
fn disallowed_keys(listing: &str) -> Vec<String> {
    let parts: Vec<&str> = listing.split('\0').collect();
    let mut keys: Vec<String> = parts
        .chunks(2)
        .filter(|p| p.len() == 2 && matches!(p[0].trim(), "local" | "worktree"))
        .map(|p| p[1].split('\n').next().unwrap_or("").to_ascii_lowercase())
        .filter(|k| !is_allowed_config_key(k))
        .collect();
    keys.sort();
    keys.dedup();
    keys
}

/// Repo-level config keys outside the network-safe allowlist. Config git can't
/// read is reported too, so callers fail closed. Pre-flight lists these so the
/// user can remove them.
pub fn disallowed_config(cwd: &Path) -> Vec<String> {
    match run_git(cwd, &["config".into(), "--list".into(), "--show-scope".into(), "-z".into()]) {
        Ok(listing) => disallowed_keys(&listing),
        Err(e) => vec![format!("<unreadable config: {e}>")],
    }
}

/// The only way to run a git command that talks to a remote. Refuses when the
/// repo config holds any key outside the allowlist (see `disallowed_config`);
/// otherwise runs like `run_git`, with hooks, fsmonitor and signing off, but
/// with the user's credentials (no worker env) so it can reach the remote. The
/// check and the command are two steps, so a worker writing config in between
/// is a (narrow) race; callers pass explicit trusted URLs, so remote config
/// can't redirect the command anyway.
pub(crate) fn run_git_credentialed(cwd: &Path, args: &[String]) -> Result<String, String> {
    retry_network(|| {
        refuse_changed_config(cwd)?;
        output_of(credentialed_git_command(cwd), args)
    })
}

/// `run_git_credentialed` as one try bounded by `timeout`: no network retry,
/// so the whole call ends within one timeout (plus the reader grace). Past
/// `timeout` git and everything it started (its own process group) are
/// killed and reaped. The config check comes first, as in
/// `run_git_credentialed`.
pub(crate) fn run_git_credentialed_within(cwd: &Path, args: &[String], timeout: std::time::Duration) -> Result<String, String> {
    credentialed_once(cwd, || output_within(credentialed_git_command(cwd), args, timeout))
}

/// `step` once, after `refuse_changed_config` passed; its result as it is.
fn credentialed_once(cwd: &Path, step: impl FnOnce() -> Result<String, String>) -> Result<String, String> {
    refuse_changed_config(cwd)?;
    step()
}

/// `Err` naming the keys when the repo config holds any outside the allowlist.
fn refuse_changed_config(cwd: &Path) -> Result<(), String> {
    let disallowed = disallowed_config(cwd);
    if disallowed.is_empty() {
        Ok(())
    } else {
        Err(format!("refusing network git: repo config was changed ({})", disallowed.join(", ")))
    }
}

/// How long the reader threads may take to see EOF once git has exited or
/// been killed; a pipe held open by something outside the group is let go.
const BOUNDED_READER_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// Run `cmd` with `args` appended, as `output_of`, but for at most `timeout`.
/// The child gets a null stdin, no terminal prompt (`GIT_TERMINAL_PROMPT=0`)
/// and its own process group; this call owns it: on the deadline the whole
/// group is SIGKILLed and the leader reaped before returning. An exit seen
/// before the deadline wins, even one at the last poll.
fn output_within(mut cmd: Command, args: &[String], timeout: std::time::Duration) -> Result<String, String> {
    use std::io::Read;
    use std::process::Stdio;
    cmd.args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().map_err(|e| format!("failed to run git: {e}"))?;
    fn drain(pipe: Option<impl Read + Send + 'static>) -> std::sync::mpsc::Receiver<Vec<u8>> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut p) = pipe {
                let _ = p.read_to_end(&mut buf);
            }
            let _ = tx.send(buf);
        });
        rx
    }
    let (out_rx, err_rx) = (drain(child.stdout.take()), drain(child.stderr.take()));
    let start = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(std::time::Duration::from_millis(50)),
            Ok(None) | Err(_) => {
                #[cfg(unix)]
                unsafe {
                    libc::killpg(child.id() as libc::pid_t, libc::SIGKILL);
                }
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let text = |rx: std::sync::mpsc::Receiver<Vec<u8>>| {
        String::from_utf8_lossy(&rx.recv_timeout(BOUNDED_READER_GRACE).unwrap_or_default()).trim().to_string()
    };
    let (out, err) = (text(out_rx), text(err_rx));
    match status {
        Some(s) if s.success() => Ok(out),
        Some(_) => Err(err),
        None => Err(format!("git was stopped after {} s without finishing", timeout.as_secs())),
    }
}

// ---- Network retries -----------------------------------------------------

/// What git, curl, ssh and gh print when a connection to the remote was never
/// made, lowercased. Only these are retried: nothing reached the remote, so
/// even `gh pr create` (not idempotent) is safe to repeat.
const NEVER_CONNECTED: &[&str] = &[
    "failed to connect to",
    "could not resolve host",
    "couldn't connect to server",
    "connection timed out",
    "operation timed out",
    "connection refused",
    "network is unreachable",
    "error connecting to",
    "dial tcp",
    "no such host",
    "i/o timeout",
];

/// What gh prints when a timeout hit an open connection, after the request
/// may have gone out; such a step is never repeated.
const AFTER_CONNECTING: &[&str] = &["read tcp", "write tcp"];

/// How long to wait before the 2nd and the 3rd try.
const NETWORK_WAITS: [std::time::Duration; 2] =
    [std::time::Duration::from_secs(2), std::time::Duration::from_secs(5)];

/// Whether `err` says the connection to the remote was never made.
pub(crate) fn never_connected(err: &str) -> bool {
    let e = err.to_lowercase();
    NEVER_CONNECTED.iter().any(|p| e.contains(p)) && !AFTER_CONNECTING.iter().any(|p| e.contains(p))
}

/// The longest single sleep of a wait, so a give-up ends it within this long.
const NETWORK_WAIT_SLICE: std::time::Duration = std::time::Duration::from_millis(200);

/// Set by a hard Stop (`give_up_network_retries`), cleared when a Start
/// begins (`allow_network_retries`): while set, `retry_network` waits and
/// retries no more. Process-wide, since one run is active at a time.
static NETWORK_GIVE_UP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// End every network retry now and until `allow_network_retries`; a step's
/// first try still runs.
pub(crate) fn give_up_network_retries() {
    NETWORK_GIVE_UP.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Retries are on again (a Start begins).
pub(crate) fn allow_network_retries() {
    NETWORK_GIVE_UP.store(false, std::sync::atomic::Ordering::SeqCst);
}

/// Whether a hard Stop ended network retries.
fn network_retries_given_up() -> bool {
    NETWORK_GIVE_UP.load(std::sync::atomic::Ordering::SeqCst)
}

/// Run the network step `step` up to 3 times, waiting 2 s then 5 s, but only
/// while it fails with `never_connected` and no hard Stop gave up retries
/// (`give_up_network_retries`); any other error, and a success, is returned
/// at once. The last error is returned with " (after N tries)" when the step
/// was tried more than once.
pub(crate) fn retry_network<T>(step: impl FnMut() -> Result<T, String>) -> Result<T, String> {
    retry_network_with(&std::thread::sleep, &network_retries_given_up, step)
}

/// `retry_network` with the sleep and the give-up check injected. `give_up`
/// is read before each wait, between its slices, and before each further try.
fn retry_network_with<T>(
    sleep: &dyn Fn(std::time::Duration),
    give_up: &dyn Fn() -> bool,
    mut step: impl FnMut() -> Result<T, String>,
) -> Result<T, String> {
    let mut tries = 0;
    loop {
        tries += 1;
        let err = match step() {
            Ok(v) => return Ok(v),
            Err(e) => e,
        };
        let wait = NETWORK_WAITS.get(tries - 1).filter(|_| never_connected(&err));
        let waited = wait.is_some_and(|d| {
            eprintln!("[mezkaa] network step failed to connect (try {tries}), retrying: {}", err.lines().next().unwrap_or(""));
            wait_unless(sleep, give_up, *d)
        });
        if !waited {
            return Err(if tries > 1 { format!("{err} (after {tries} tries)") } else { err });
        }
    }
}

/// Sleep `total` in slices of at most `NETWORK_WAIT_SLICE`, checking
/// `give_up` before each slice and after the last: false as soon as it is set.
fn wait_unless(sleep: &dyn Fn(std::time::Duration), give_up: &dyn Fn() -> bool, total: std::time::Duration) -> bool {
    let mut left = total;
    while !left.is_zero() {
        if give_up() {
            return false;
        }
        let slice = left.min(NETWORK_WAIT_SLICE);
        sleep(slice);
        left -= slice;
    }
    !give_up()
}

/// A remote URL as a git argument: never empty and never read as an option.
fn url_arg(url: &str) -> Result<String, String> {
    if url.is_empty() || url.starts_with('-') {
        return Err("refusing network git: invalid remote URL".into());
    }
    Ok(url.to_string())
}

/// Git operations the runtime needs, behind a trait so orchestration is mockable.
pub trait GitOps: Send + Sync {
    fn is_git_repo(&self, root: &Path) -> bool;
    fn branch_exists(&self, root: &Path, branch: &str) -> bool;
    fn create_worktree(&self, root: &Path, worktree: &Path, branch: &str) -> Result<(), String>;
    /// Attach an existing `branch` to a fresh `worktree` at its current tip (no
    /// new branch) — for chaining a run onto a story's existing branch.
    fn create_worktree_at(&self, root: &Path, worktree: &Path, branch: &str) -> Result<(), String>;
    /// Stage everything and commit in `worktree`; returns the changed-file count.
    /// Returns `Ok(0)` (no commit) when there is nothing staged.
    fn commit_all(&self, worktree: &Path, msg: &str) -> Result<usize, String>;
    fn remove_worktree(&self, root: &Path, worktree: &Path) -> Result<(), String>;
    /// True when `worktree` holds staged, unstaged, or untracked changes — work
    /// that is NOT yet committed to the branch. A force-remove of a dirty
    /// worktree destroys that work irrecoverably, so callers that prune must
    /// consult this first. A path that does not exist reads as clean (nothing to
    /// lose); a path git cannot report on reads as dirty (preserve rather than
    /// risk a force-delete).
    fn has_uncommitted_changes(&self, worktree: &Path) -> bool;
    /// The commit `worktree` is at, or `None` when it can't be read.
    fn head_commit(&self, _worktree: &Path) -> Option<String> { None }
    /// How many files differ between commit `since` and `worktree`'s HEAD: every
    /// file a run changed, whether the engine committed it itself or Mezkaa did.
    fn files_changed_since(&self, _worktree: &Path, _since: &str) -> Option<usize> { None }
}

pub struct RealGit;

impl GitOps for RealGit {
    fn is_git_repo(&self, root: &Path) -> bool {
        run_git(root, &["rev-parse".into(), "--is-inside-work-tree".into()])
            .map(|s| s == "true")
            .unwrap_or(false)
    }

    fn branch_exists(&self, root: &Path, branch: &str) -> bool {
        run_git(root, &branch_exists_argv(branch)).is_ok()
    }

    fn create_worktree(&self, root: &Path, worktree: &Path, branch: &str) -> Result<(), String> {
        let wt = worktree.to_string_lossy().to_string();
        run_git(root, &worktree_add_argv(&wt, branch)).map(|_| ())
    }

    fn create_worktree_at(&self, root: &Path, worktree: &Path, branch: &str) -> Result<(), String> {
        let wt = worktree.to_string_lossy().to_string();
        run_git(root, &worktree_add_at_argv(&wt, branch)).map(|_| ())
    }

    fn commit_all(&self, worktree: &Path, msg: &str) -> Result<usize, String> {
        run_git(worktree, &["add".into(), "-A".into()])?;
        let staged = run_git(
            worktree,
            &["diff".into(), "--cached".into(), "--name-only".into()],
        )?;
        let n = staged.lines().filter(|l| !l.trim().is_empty()).count();
        // A merge in progress (a merge-conflict repair, `start_merge`) is
        // concluded even when its resolution matches HEAD.
        if n == 0 && !merge_in_progress(worktree) {
            return Ok(0);
        }
        run_git(worktree, &commit_argv(msg))?;
        Ok(n)
    }

    fn remove_worktree(&self, root: &Path, worktree: &Path) -> Result<(), String> {
        let wt = worktree.to_string_lossy().to_string();
        run_git(root, &worktree_remove_argv(&wt)).map(|_| ())
    }

    fn has_uncommitted_changes(&self, worktree: &Path) -> bool {
        if !worktree.exists() {
            return false;
        }
        match run_git(worktree, &status_porcelain_argv()) {
            Ok(s) => !s.trim().is_empty(),
            // Can't confirm it's clean (not a worktree, git error) — preserve
            // rather than force-delete work we failed to inspect.
            Err(_) => true,
        }
    }

    fn head_commit(&self, worktree: &Path) -> Option<String> {
        run_git(worktree, &["rev-parse".into(), "HEAD".into()]).ok()
    }

    fn files_changed_since(&self, worktree: &Path, since: &str) -> Option<usize> {
        run_git(worktree, &["diff".into(), "--name-only".into(), since.into(), "HEAD".into()])
            .ok()
            .map(|s| s.lines().filter(|l| !l.trim().is_empty()).count())
    }
}

// ---- Feature branches ----------------------------------------------------
// Everything below runs against a component root or a dedicated worktree and
// never checks out, resets or stages in the user's main checkout.

// Network commands take the component's trusted origin URL (captured by
// pre-flight before any worker runs), never the remote name `origin`, so
// `remote.origin.url`/`pushurl`/`fetch` config can't redirect them.

/// Fetch `url`'s branches into `refs/remotes/origin/*`. No prune (a refspec
/// in config could otherwise delete local refs), no submodules.
pub fn fetch_origin(root: &Path, url: &str) -> Result<(), String> {
    run_git_credentialed(
        root,
        &[
            "fetch".into(),
            "--no-recurse-submodules".into(),
            "--no-prune".into(),
            url_arg(url)?,
            "+refs/heads/*:refs/remotes/origin/*".into(),
        ],
    )
    .map(|_| ())
}

/// `remote.origin.url` as configured. Pre-flight reads it once, before any
/// worker can write config, to get the trusted URL; never re-read it later.
pub fn remote_url(root: &Path) -> Result<String, String> {
    run_git(root, &["remote".into(), "get-url".into(), "origin".into()])
}

/// The default branch of the repo at `url` (e.g. `main`), asked of the remote
/// with `ls-remote --symref <url> HEAD`.
pub fn origin_default_branch(root: &Path, url: &str) -> Result<String, String> {
    let out = run_git_credentialed(
        root,
        &["ls-remote".into(), "--symref".into(), url_arg(url)?, "HEAD".into()],
    )?;
    out.lines()
        .find_map(|l| l.strip_prefix("ref: refs/heads/")?.strip_suffix("\tHEAD"))
        .map(str::to_string)
        .ok_or_else(|| {
            "could not determine origin's default branch; set [git] base_branch for this component"
                .to_string()
        })
}

/// Whether the repo at `url` has exactly `refs/heads/<branch>`. ls-remote
/// tail-matches its pattern, so the output is filtered to that exact ref. A
/// refusal or network error is an `Err`, never a silent `false`.
pub fn remote_has_branch(root: &Path, url: &str, branch: &str) -> Result<bool, String> {
    let want = format!("refs/heads/{branch}");
    let out = run_git_credentialed(
        root,
        &["ls-remote".into(), "--heads".into(), url_arg(url)?, want.clone()],
    )?;
    Ok(out.lines().any(|l| l.split('\t').nth(1) == Some(want.as_str())))
}

/// New worktree at `wt` on a NEW `branch` cut from `start` (any rev, e.g. a
/// feature branch), unlike `GitOps::create_worktree` which always cuts from HEAD.
pub fn create_worktree_from(root: &Path, wt: &Path, branch: &str, start: &str) -> Result<(), String> {
    let mut argv = worktree_add_argv(&wt.to_string_lossy(), branch);
    argv.push(start.into());
    run_git(root, &argv).map(|_| ())
}

/// Idempotently ensure `branch` exists (cut from `base_ref` if missing) and is
/// checked out in its own worktree at `wt`. `git branch` only writes a ref, so
/// the main checkout's HEAD, index and dirty files are never touched. A `wt` dir
/// lost to a crash leaves stale worktree metadata; prune it before re-adding.
/// A `feature/*` branch this call creates gets its marker (see
/// `feature_marker_path`), written first so a crash can never leave an
/// unmarked branch of Mezkaa's; an existing `wt` must have `branch` checked
/// out. `.mezkaa/wt/` is kept out of the user's commits (`exclude_locally`).
pub fn ensure_feature_branch(root: &Path, branch: &str, base_ref: &str, wt: &Path) -> Result<(), String> {
    exclude_locally(root, ".mezkaa/wt/");
    if run_git(root, &branch_exists_argv(branch)).is_err() {
        let marker = feature_marker_path(root, branch);
        if let Some(m) = &marker {
            write_feature_marker(root, m, branch, base_ref)?;
        }
        if let Err(e) = run_git(root, &["branch".into(), branch.into(), base_ref.into()]) {
            if let Some(m) = &marker {
                let _ = std::fs::remove_file(m);
            }
            return Err(e);
        }
    }
    if wt.is_dir() {
        require_checked_out(wt, branch)?;
    } else {
        prune_worktrees(root)?;
        run_git(root, &worktree_add_at_argv(&wt.to_string_lossy(), branch))?;
    }
    Ok(())
}

/// Where Mezkaa records that it created `feature/<slug>` in `root`:
/// `<root>/.mezkaa/features/<slug>.branch`. `None` for any other branch.
/// Pre-flight refuses a feature branch that exists without one, so Mezkaa
/// never builds on (or pushes) a branch the user made.
pub fn feature_marker_path(root: &Path, branch: &str) -> Option<std::path::PathBuf> {
    let slug = branch.strip_prefix("feature/").filter(|s| !s.is_empty() && !s.contains('/'))?;
    Some(root.join(".mezkaa").join("features").join(format!("{slug}.branch")))
}

/// Write the marker (the branch and the ref it was cut from), and keep
/// `.mezkaa/features/` out of the user's commits via the repo-local
/// `info/exclude`, as `.mezkaa/wt/` is.
fn write_feature_marker(root: &Path, marker: &Path, branch: &str, base_ref: &str) -> Result<(), String> {
    let err = |e: std::io::Error| format!("could not mark {branch} as Mezkaa's: {e}");
    if let Some(dir) = marker.parent() {
        std::fs::create_dir_all(dir).map_err(err)?;
    }
    std::fs::write(marker, format!("{branch}\n{base_ref}\n")).map_err(err)?;
    exclude_locally(root, ".mezkaa/features/");
    Ok(())
}

/// Append `pattern` to the local exclude git reads for `root` unless a line
/// already holds it (`exclude_path`). Best-effort: a folder that is no
/// repository, or any failure, leaves everything as it is.
pub fn exclude_locally(root: &Path, pattern: &str) {
    let Some(p) = exclude_path(root) else { return };
    let cur = std::fs::read_to_string(&p).unwrap_or_default();
    if cur.lines().any(|l| l.trim() == pattern) {
        return;
    }
    let mut next = cur;
    if !next.is_empty() && !next.ends_with('\n') {
        next.push('\n');
    }
    next.push_str(pattern);
    next.push('\n');
    let _ = std::fs::write(&p, next);
}

/// Where git reads `root`'s local excludes. `.git` a folder: `<root>/.git/info/exclude`
/// (a missing `info/` is made). `.git` a file (a linked worktree or a
/// submodule): the path `git rev-parse --git-path info/exclude` names, joined to `root`
/// when relative, with its folder made. `None` with no `.git` or on any failure.
fn exclude_path(root: &Path) -> Option<std::path::PathBuf> {
    let dot_git = root.join(".git");
    let meta = std::fs::metadata(&dot_git).ok()?;
    if meta.is_dir() {
        let info = dot_git.join("info");
        std::fs::create_dir_all(&info).ok()?;
        return Some(info.join("exclude"));
    }
    if !meta.is_file() {
        return None;
    }
    let named = run_git(root, &["rev-parse".into(), "--git-path".into(), "info/exclude".into()]).ok()?;
    if named.is_empty() {
        return None;
    }
    let p = Path::new(&named);
    let p = if p.is_absolute() { p.to_path_buf() } else { root.join(p) };
    std::fs::create_dir_all(p.parent()?).ok()?;
    Some(p)
}

/// `Ok` only when the worktree at `wt` has `branch` checked out, so nothing
/// is ever built on or merged into whatever else a stale worktree holds.
pub fn require_checked_out(wt: &Path, branch: &str) -> Result<(), String> {
    let head = run_git(wt, &["symbolic-ref".into(), "--short".into(), "HEAD".into()])
        .unwrap_or_else(|_| "no branch".into());
    if head == branch {
        Ok(())
    } else {
        Err(format!("feature worktree {} is on {head}, not {branch}", wt.display()))
    }
}

pub fn is_ancestor(root: &Path, a: &str, b: &str) -> bool {
    run_git(root, &["merge-base".into(), "--is-ancestor".into(), a.into(), b.into()]).is_ok()
}

/// Paths that would conflict merging `from` into `into`, computed in-memory by
/// `git merge-tree` (git >= 2.38) without touching any worktree or index.
/// Empty means the merge is clean.
pub fn merge_conflicts(root: &Path, into: &str, from: &str) -> Result<Vec<String>, String> {
    let out = git_command(root)?
        .args(["merge-tree", "--write-tree", "--name-only", "--no-messages", into, from])
        .output()
        .map_err(|e| format!("failed to run git: {e}"))?;
    match out.status.code() {
        Some(0) => Ok(vec![]),
        // Exit 1 = conflicts: first line is the tree OID, then one path per line.
        Some(1) => Ok(String::from_utf8_lossy(&out.stdout)
            .lines()
            .skip(1)
            .take_while(|l| !l.is_empty())
            .map(str::to_string)
            .collect()),
        _ => Err(String::from_utf8_lossy(&out.stderr).trim().to_string()),
    }
}

/// The tree of merging commits `a` and `b` (`git merge-tree --write-tree`,
/// git >= 2.38), written to the object store only: no ref, index or worktree
/// is touched. A conflicted merge (exit 1) still yields its tree, whose
/// conflicted files hold the conflict markers. Same lockdown as `run_git`.
pub fn merge_tree(root: &Path, a: &str, b: &str) -> Result<String, String> {
    let out = git_command(root)?
        .args(["merge-tree", "--write-tree", "--no-messages", a, b])
        .output()
        .map_err(|e| format!("failed to run git: {e}"))?;
    let tree = String::from_utf8_lossy(&out.stdout).lines().next().unwrap_or("").trim().to_string();
    let is_oid = matches!(tree.len(), 40 | 64) && tree.chars().all(|c| c.is_ascii_hexdigit());
    match out.status.code() {
        Some(0 | 1) if is_oid => Ok(tree),
        _ => Err(String::from_utf8_lossy(&out.stderr).trim().to_string()),
    }
}

/// A commit object of `tree` with `parents`, on no ref (`git commit-tree`),
/// so a merge result can be merged again by [`merge_tree`]. The identity is
/// Mezkaa's own, given on the command line: the commit is never a branch's
/// and is left for git's garbage collection.
pub fn commit_tree(root: &Path, tree: &str, parents: &[&str]) -> Result<String, String> {
    let mut argv: Vec<String> = ["-c", "user.name=Mezkaa", "-c", "user.email=mezkaa@localhost", "commit-tree", tree]
        .iter()
        .map(|a| a.to_string())
        .collect();
    for p in parents {
        argv.push("-p".into());
        argv.push(p.to_string());
    }
    argv.push("-m".into());
    argv.push("mezkaa: diff base".into());
    run_git(root, &argv)
}

#[derive(Debug, PartialEq)]
pub enum MergeOutcome {
    Merged,
    UpToDate,
    Conflict(Vec<String>),
}

/// Merge `from` into `branch`, checked out at `wt` (a feature worktree), with a
/// merge commit; `Err` without merging when `wt` is on any other branch. On
/// conflict the merge is aborted, leaving `wt` exactly as it was, and the
/// conflicted paths are returned. Like `commit_argv`, it skips the user's git
/// hooks, which could otherwise fail or hang a Mezkaa merge.
pub fn merge_into(wt: &Path, branch: &str, from: &str, msg: &str) -> Result<MergeOutcome, String> {
    require_checked_out(wt, branch)?;
    if is_ancestor(wt, from, "HEAD") {
        return Ok(MergeOutcome::UpToDate);
    }
    let merge = run_git(
        wt,
        &[
            "merge".into(),
            "--no-ff".into(),
            "--no-edit".into(),
            "--no-verify".into(),
            "-m".into(),
            msg.into(),
            from.into(),
        ],
    );
    let err = match merge {
        Ok(_) => return Ok(MergeOutcome::Merged),
        Err(e) => e,
    };
    let files: Vec<String> = run_git(
        wt,
        &["diff".into(), "--name-only".into(), "--diff-filter=U".into()],
    )
    .unwrap_or_default()
    .lines()
    .filter(|l| !l.trim().is_empty())
    .map(str::to_string)
    .collect();
    // Best-effort: a merge that refused to start (e.g. would overwrite local
    // changes) leaves nothing to abort.
    let _ = run_git(wt, &["merge".into(), "--abort".into()]);
    if files.is_empty() {
        // Failed for a reason other than conflicts — surface git's error.
        return Err(err);
    }
    Ok(MergeOutcome::Conflict(files))
}

/// Whether `wt` is in the middle of a merge (`MERGE_HEAD` exists).
pub fn merge_in_progress(wt: &Path) -> bool {
    run_git(wt, &["rev-parse".into(), "-q".into(), "--verify".into(), "MERGE_HEAD".into()]).is_ok()
}

/// The paths git reports as unmerged in `wt`.
fn unmerged_paths(wt: &Path) -> Vec<String> {
    run_git(wt, &["diff".into(), "--name-only".into(), "--diff-filter=U".into()])
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_string)
        .collect()
}

/// Merge `from` into the branch checked out at `wt` (a story worktree, for a
/// merge-conflict repair, spec §5.3), without aborting on a conflict:
/// - `from` already in HEAD: `UpToDate`;
/// - a clean merge: committed (skipping the user's hooks), `Merged`;
/// - a conflict: left in progress with its markers in the files, for the
///   repair worker to resolve; `commit_all` then concludes the merge.
///   `Conflict` carries the unmerged paths;
/// - a merge already in progress (a restarted run): left as it is, reported
///   like a conflict.
///
/// Workers never write `.git`, so Mezkaa runs this; callers hold `git_lock`.
pub fn start_merge(wt: &Path, from: &str, msg: &str) -> Result<MergeOutcome, String> {
    if merge_in_progress(wt) {
        return Ok(MergeOutcome::Conflict(unmerged_paths(wt)));
    }
    if is_ancestor(wt, from, "HEAD") {
        return Ok(MergeOutcome::UpToDate);
    }
    let merge = run_git(wt, &["merge".into(), "--no-commit".into(), "--no-ff".into(), from.into()]);
    if merge.is_ok() {
        run_git(wt, &commit_argv(msg))?;
        return Ok(MergeOutcome::Merged);
    }
    let files = unmerged_paths(wt);
    if files.is_empty() {
        // Failed for a reason other than conflicts (e.g. it would overwrite
        // local changes): leave nothing half-merged and surface git's error.
        let err = merge.unwrap_err();
        let _ = run_git(wt, &["merge".into(), "--abort".into()]);
        return Err(err);
    }
    Ok(MergeOutcome::Conflict(files))
}

/// The files whose lines added since the merge base of `base` and HEAD
/// (the working tree included, so uncommitted work counts too) carry an
/// unresolved merge conflict marker ([`marker_files`]). A read-only diff run
/// through [`run_git`]: no hook, textconv or external diff can fire.
pub fn conflict_marker_files(wt: &Path, base: &str) -> Result<Vec<String>, String> {
    let argv = [
        "-c", "core.quotePath=false", "diff", "-U0", "--no-color", "--no-ext-diff", "--no-textconv", "--no-renames",
        "--merge-base", base,
    ];
    let diff = run_git(wt, &argv.iter().map(|a| a.to_string()).collect::<Vec<_>>())?;
    Ok(marker_files(&diff))
}

/// The files of a `git diff -U0` whose added lines carry a conflict marker:
/// a line starting with exactly `<<<<<<< ` or `>>>>>>> `, or a line that is
/// exactly `=======` after an opening marker and before its closing one (a
/// lone `=======`, e.g. a Markdown heading underline, is not one). Removed
/// lines never count; in diff order, each file once.
fn marker_files(diff: &str) -> Vec<String> {
    let mut files: Vec<String> = Vec::new();
    let mut file: Option<String> = None;
    let mut in_hunk = false;
    let mut open = false;
    for raw in diff.lines() {
        if raw.starts_with("diff --git ") {
            (file, in_hunk, open) = (None, false, false);
            continue;
        }
        if !in_hunk {
            if let Some(path) = raw.strip_prefix("+++ ") {
                let path = path.trim_matches('"');
                file = path.strip_prefix("b/").map(str::to_string);
            }
            in_hunk = raw.starts_with("@@");
            continue;
        }
        if raw.starts_with("@@") {
            continue;
        }
        let Some(line) = raw.strip_prefix('+') else { continue };
        let line = line.strip_suffix('\r').unwrap_or(line);
        let marker = if line.starts_with("<<<<<<< ") {
            open = true;
            true
        } else if line.starts_with(">>>>>>> ") {
            open = false;
            true
        } else {
            line == "=======" && open
        };
        if let Some(f) = file.as_ref().filter(|f| marker && !files.contains(f)) {
            files.push(f.clone());
        }
    }
    files
}

/// Push argv for `branch` to the same-named branch at `url`. An explicit
/// `src:dst` refspec without a leading `+` and no `--force*` flag, so a
/// non-fast-forward push is always rejected by git rather than overwriting.
/// `--no-verify` skips pre-push hooks, and `--no-recurse-submodules` and
/// `--no-follow-tags` keep the push to this one branch of this one repo.
pub fn push_argv(url: &str, branch: &str) -> Vec<String> {
    vec![
        "push".into(),
        "--no-verify".into(),
        "--no-recurse-submodules".into(),
        "--no-follow-tags".into(),
        url.into(),
        format!("refs/heads/{branch}:refs/heads/{branch}"),
    ]
}

/// The only branches Mezkaa may push: `feature/<rest>` with a non-empty `rest`
/// that can't be read as anything but one plain branch name in a refspec (no
/// `:`, whitespace or control characters, `..`, `@{`, `*`, or a leading `-`/`+`).
/// Shared by `delivery::check_push` and `push_branch`.
pub fn is_feature_branch(branch: &str) -> bool {
    let Some(rest) = branch.strip_prefix("feature/") else {
        return false;
    };
    !rest.is_empty()
        && !rest.starts_with(['-', '+'])
        && !rest.contains("..")
        && !rest.contains("@{")
        && !rest.chars().any(|c| c == ':' || c == '*' || c.is_whitespace() || c.is_control())
}

/// Callers must go through `delivery::push_feature`, never this directly: it
/// is what checks `url` against the project's remotes. This still refuses a
/// non-feature branch itself, so no caller can skip that rule (a new
/// project's first commit goes through [`push_first_branch`] instead).
pub(crate) fn push_branch(root: &Path, url: &str, branch: &str) -> Result<(), String> {
    if !is_feature_branch(branch) {
        return Err(format!("refusing to push `{branch}`: Mezkaa only pushes feature/* branches"));
    }
    run_git_credentialed(root, &push_argv(&url_arg(url)?, branch)).map(|_| ())
}

/// How long the first-commit push (one try) may run before git is stopped.
pub(crate) const FIRST_PUSH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// A branch name that can only be read as one plain branch in a refspec: not
/// empty, not `HEAD` or `@`, no leading `-`, `+`, `/` or `refs/`, no trailing
/// `/`, `.` or `.lock`, and no `..`, `//`, `@{`, `:`, `*`, `?`, `[`, `\`,
/// `^`, `~`, whitespace or control character.
pub fn is_plain_branch(branch: &str) -> bool {
    !branch.is_empty()
        && branch != "HEAD"
        && branch != "@"
        && !branch.starts_with(['-', '+', '/'])
        && !branch.starts_with("refs/")
        && !branch.ends_with(['/', '.'])
        && !branch.ends_with(".lock")
        && !branch.contains("..")
        && !branch.contains("//")
        && !branch.contains("@{")
        && !branch
            .chars()
            .any(|c| matches!(c, ':' | '*' | '?' | '[' | '\\' | '^' | '~') || c.is_whitespace() || c.is_control())
}

/// Callers must go through `delivery::push_first_commit`, never this
/// directly: it is what checks `url` is github.com and the branch holds only
/// a new project's first commit. Pushes `branch` to `url` as `push_branch`
/// does (no force, no hooks, the config allowlist), as one try bounded by
/// [`FIRST_PUSH_TIMEOUT`] (never retried). Refuses a branch that is not plain itself.
pub(crate) fn push_first_branch(root: &Path, url: &str, branch: &str) -> Result<(), String> {
    if !is_plain_branch(branch) {
        return Err(format!("refusing to push {branch:?}: not a plain branch name"));
    }
    run_git_credentialed_within(root, &push_argv(&url_arg(url)?, branch), FIRST_PUSH_TIMEOUT).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::time::Duration;

    /// Run `retry_network_with` over `results` (one per try), recording the waits asked for.
    fn retried(results: &[Result<&str, &str>]) -> (Result<String, String>, usize, Vec<Duration>) {
        let waits = RefCell::new(Vec::new());
        let tries = RefCell::new(0usize);
        let out = retry_network_with(&|d| waits.borrow_mut().push(d), &|| false, || {
            let i = *tries.borrow();
            *tries.borrow_mut() += 1;
            results[i].map(str::to_string).map_err(str::to_string)
        });
        // The waits as asked for, whatever the slices.
        let (mut whole, mut sum) = (Vec::new(), Duration::ZERO);
        for d in waits.into_inner() {
            assert!(d <= NETWORK_WAIT_SLICE, "slept {d:?} at once");
            sum += d;
            if NETWORK_WAITS.contains(&sum) && !whole.contains(&sum) {
                whole.push(sum);
                sum = Duration::ZERO;
            }
        }
        assert_eq!(sum, Duration::ZERO, "a wait was cut short");
        (out, tries.into_inner(), whole)
    }

    const DOWN: &str = "fatal: unable to access 'https://github.com/o/r/': Couldn't connect to server";

    #[test]
    fn a_given_up_flag_set_from_the_start_allows_one_try_and_no_wait() {
        let (tries, slept) = (RefCell::new(0), RefCell::new(Duration::ZERO));
        let out: Result<(), String> = retry_network_with(&|d| *slept.borrow_mut() += d, &|| true, || {
            *tries.borrow_mut() += 1;
            Err(DOWN.to_string())
        });
        assert_eq!(out, Err(DOWN.to_string()), "the last error, no count after one try");
        assert_eq!((*tries.borrow(), *slept.borrow()), (1, Duration::ZERO));
    }

    #[test]
    fn a_give_up_after_the_first_failure_ends_the_retries_without_the_wait() {
        let (tries, slept, stop) = (RefCell::new(0), RefCell::new(Duration::ZERO), RefCell::new(false));
        let out: Result<(), String> = retry_network_with(&|d| *slept.borrow_mut() += d, &|| *stop.borrow(), || {
            *tries.borrow_mut() += 1;
            *stop.borrow_mut() = true;
            Err(DOWN.to_string())
        });
        assert_eq!(out, Err(DOWN.to_string()));
        assert_eq!((*tries.borrow(), *slept.borrow()), (1, Duration::ZERO));
    }

    #[test]
    fn a_give_up_during_a_wait_ends_it_within_one_slice_and_tries_no_more() {
        let (tries, slept, stop) = (RefCell::new(0), RefCell::new(Duration::ZERO), RefCell::new(false));
        let sleep = |d: Duration| {
            *slept.borrow_mut() += d;
            // The Stop comes while the 2nd wait (5 s) is under way.
            if *tries.borrow() == 2 {
                *stop.borrow_mut() = true;
            }
        };
        let out: Result<(), String> = retry_network_with(&sleep, &|| *stop.borrow(), || {
            *tries.borrow_mut() += 1;
            Err(DOWN.to_string())
        });
        assert_eq!(out, Err(format!("{DOWN} (after 2 tries)")));
        assert_eq!(*tries.borrow(), 2);
        assert_eq!(*slept.borrow(), Duration::from_secs(2) + NETWORK_WAIT_SLICE, "the 5 s wait ends after one slice");
    }

    #[test]
    fn the_give_up_switches_flip_what_retry_network_reads() {
        // Restored at the end. The retry tests inject their own predicate; the
        // git tests that reach `retry_network` never fail with a connect error,
        // so the flag cannot change their outcome while it is set here.
        let before = network_retries_given_up();
        give_up_network_retries();
        assert!(network_retries_given_up());
        allow_network_retries();
        assert!(!network_retries_given_up());
        if before {
            give_up_network_retries();
        }
    }

    #[test]
    fn every_never_connected_phrase_is_retried_and_matched_case_insensitively() {
        // One real-looking line per phrase in `NEVER_CONNECTED`, each in another case.
        let samples = [
            "fatal: unable to access 'https://github.com/o/r/': FAILED TO CONNECT TO github.com port 443 after 75003 ms: x",
            "fatal: unable to access 'https://github.com/o/r/': could not resolve host: github.com",
            "fatal: unable to access 'https://github.com/o/r/': Failed to connect to github.com port 443: couldn't connect to server",
            "ssh: connect to host github.com port 22: CONNECTION TIMED OUT",
            "fatal: unable to access 'https://github.com/o/r/': operation timed out after 300000 milliseconds",
            "ssh: connect to host github.com port 22: Connection Refused",
            "ssh: connect to host github.com port 22: network is unreachable",
            "error connecting to api.github.com",
            "Post \"https://api.github.com/graphql\": DIAL TCP 140.82.112.6:443: connect: x",
            "Post \"https://api.github.com/graphql\": lookup api.github.com: No Such Host",
            "Get \"https://api.github.com/\": proxyconnect: I/O TIMEOUT",
        ];
        assert_eq!(samples.len(), NEVER_CONNECTED.len(), "one sample per phrase");
        for (phrase, sample) in NEVER_CONNECTED.iter().zip(samples) {
            assert!(sample.to_lowercase().contains(phrase), "{phrase}: {sample}");
            assert!(never_connected(sample), "{sample}");
            let (out, tries, waits) = retried(&[Err(sample), Ok("done")]);
            assert_eq!((out, tries), (Ok("done".to_string()), 2), "{phrase}: succeeds on the 2nd try");
            assert_eq!(waits, vec![Duration::from_secs(2)]);
        }
    }

    #[test]
    fn a_timeout_after_the_request_went_out_is_not_retried() {
        for e in ["Post \"https://api.github.com/graphql\": read tcp 10.0.0.2:5000->140.82.112.6:443: i/o timeout",
                  "Post \"https://api.github.com/graphql\": write tcp 10.0.0.2:5000->140.82.112.6:443: i/o timeout"] {
            assert!(!never_connected(e), "{e}");
            assert_eq!(retried(&[Err(e), Ok("no")]), (Err(e.to_string()), 1, vec![]));
        }
    }

    #[test]
    fn network_retry_succeeds_on_the_third_try_after_waiting_2_then_5_seconds() {
        let down = "fatal: unable to access 'https://github.com/o/r/': Couldn't connect to server";
        let (out, tries, waits) = retried(&[Err(down), Err(down), Ok("ok")]);
        assert_eq!((out, tries), (Ok("ok".to_string()), 3));
        assert_eq!(waits, vec![Duration::from_secs(2), Duration::from_secs(5)]);
    }

    #[test]
    fn network_retry_gives_up_after_3_tries_with_the_last_error_and_the_count() {
        let first = "fatal: unable to access 'https://github.com/o/r/': Failed to connect to github.com port 443 after 75003 ms";
        let last = "fatal: unable to access 'https://github.com/o/r/': Could not resolve host: github.com";
        let (out, tries, waits) = retried(&[Err(first), Err(first), Err(last), Ok("never")]);
        assert_eq!(out, Err(format!("{last} (after 3 tries)")));
        assert_eq!(tries, 3);
        assert_eq!(waits, vec![Duration::from_secs(2), Duration::from_secs(5)]);
        // A retried step that then fails for another reason says how many tries it took.
        let (out, tries, _) = retried(&[Err(first), Err("HTTP 502: Bad Gateway"), Ok("never")]);
        assert_eq!((out, tries), (Err("HTTP 502: Bad Gateway (after 2 tries)".to_string()), 2));
    }

    #[test]
    fn network_retry_returns_auth_rejection_and_http_errors_at_once_unchanged() {
        for e in [
            "remote: Invalid username or password.\nfatal: Authentication failed for 'https://github.com/o/r/'",
            "fatal: could not read Username for 'https://github.com': Device not configured",
            "HTTP 401: Bad credentials (https://api.github.com/graphql)",
            "! [rejected]        feature/x -> feature/x (non-fast-forward)\nerror: failed to push some refs",
            "! [remote rejected] feature/x -> feature/x (pre-receive hook declined)",
            "HTTP 422: Validation Failed",
            "HTTP 503: Service Unavailable",
            "refusing network git: repo config was changed (core.hookspath)",
        ] {
            assert!(!never_connected(e), "{e}");
            assert_eq!(retried(&[Err(e), Ok("no")]), (Err(e.to_string()), 1, vec![]), "{e}");
        }
        assert_eq!(retried(&[Ok("first")]), (Ok("first".to_string()), 1, vec![]), "a success is not repeated");
    }

    #[test]
    fn marker_files_reads_only_added_marker_lines() {
        let diff = "diff --git a/a.txt b/a.txt\nindex 1..2 100644\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1,5 @@\n-base\n+<<<<<<< HEAD\n+story\n+=======\n+feature\n+>>>>>>> feature/f\n\
diff --git a/README.md b/README.md\nnew file mode 100644\n--- /dev/null\n+++ b/README.md\n@@ -0,0 +1,3 @@\n+Title\n+=======\n+text\n\
diff --git a/fixed.txt b/fixed.txt\n--- a/fixed.txt\n+++ b/fixed.txt\n@@ -1,3 +1 @@\n-<<<<<<< HEAD\n-x\n->>>>>>> other\n+x\n\
diff --git a/near.txt b/near.txt\n--- a/near.txt\n+++ b/near.txt\n@@ -0,0 +1,3 @@\n+<<<<<<<< eight\n+<<<<<<<nospace\n+ >>>>>>> indented\n\
diff --git a/crlf.txt b/crlf.txt\n--- a/crlf.txt\n+++ b/crlf.txt\n@@ -0,0 +1 @@\n+>>>>>>> theirs\r\n\
diff --git a/gone.txt b/gone.txt\ndeleted file mode 100644\n--- a/gone.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-<<<<<<< HEAD\n";
        // A lone `=======` (a Markdown underline), removed markers, near
        // misses and a deleted file are not markers; a CRLF marker is.
        assert_eq!(marker_files(diff), vec!["a.txt".to_string(), "crlf.txt".to_string()]);
        // A separator only counts between an opening and a closing marker.
        let sep = "diff --git a/b.md b/b.md\n--- a/b.md\n+++ b/b.md\n@@ -0,0 +1,2 @@\n+=======\n+>>>>>>> x\n";
        assert_eq!(marker_files(sep), vec!["b.md".to_string()], "the closing marker alone counts");
        assert!(marker_files("").is_empty());
    }

    #[test]
    fn run_dir_worktrees_lays_out_one_subdir_per_component_on_the_story_branch() {
        let out = run_dir_worktrees("/proj", "run-3", "agent/S", &["go".into(), "cmp".into()]);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], ("/proj/go".to_string(), "/proj/.mezkaa/wt/run-3/go".to_string(), "agent/S".to_string()));
        assert_eq!(out[1].1, "/proj/.mezkaa/wt/run-3/cmp");
        assert_eq!(out[1].2, "agent/S"); // stable story branch in EVERY repo, never agent/<run_id>
    }

    #[test]
    fn worktree_add_uses_branch_flag() {
        assert_eq!(
            worktree_add_argv("/tmp/wt/run-1", "agent/S1"),
            vec!["worktree", "add", "/tmp/wt/run-1", "-b", "agent/S1"]
        );
    }

    #[test]
    fn worktree_add_at_omits_branch_flag() {
        assert_eq!(
            worktree_add_at_argv("/tmp/wt/run-2", "agent/S1"),
            vec!["worktree", "add", "/tmp/wt/run-2", "agent/S1"]
        );
    }

    #[test]
    fn worktree_prune_argv_is_worktree_prune() {
        assert_eq!(worktree_prune_argv(), vec!["worktree", "prune"]);
    }

    #[test]
    fn worktree_remove_forces() {
        assert_eq!(
            worktree_remove_argv("/tmp/wt/run-1"),
            vec!["worktree", "remove", "--force", "/tmp/wt/run-1"]
        );
    }

    #[test]
    fn branch_exists_targets_heads_ref() {
        assert_eq!(
            branch_exists_argv("agent/S1"),
            vec!["rev-parse", "--verify", "--quiet", "refs/heads/agent/S1"]
        );
    }

    #[test]
    fn commit_argv_skips_hooks() {
        assert_eq!(commit_argv("WIP"), vec!["commit", "--no-verify", "-m", "WIP"]);
    }

    #[test]
    fn status_porcelain_argv_is_status_porcelain() {
        assert_eq!(status_porcelain_argv(), vec!["status", "--porcelain"]);
    }

    fn tmp_repo(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("mezkaa_git_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        for a in [
            vec!["init".to_string(), "-q".to_string()],
            vec!["config".into(), "user.email".into(), "t@t.dev".into()],
            vec!["config".into(), "user.name".into(), "Test".into()],
        ] {
            run_git(&d, &a).unwrap();
        }
        std::fs::write(d.join("README.md"), "seed\n").unwrap();
        run_git(&d, &["add".into(), "-A".into()]).unwrap();
        run_git(&d, &["commit".into(), "-q".into(), "-m".into(), "seed".into()]).unwrap();
        d
    }

    #[test]
    fn files_changed_since_counts_the_engines_own_commits() {
        let d = tmp_repo("changed_since");
        let start = RealGit.head_commit(&d).unwrap();
        // The engine commits two files itself; Mezkaa's commit_all then finds nothing.
        std::fs::write(d.join("a.kt"), "a\n").unwrap();
        std::fs::write(d.join("b.kt"), "b\n").unwrap();
        RealGit.commit_all(&d, "engine's own commit").unwrap();
        assert_eq!(RealGit.commit_all(&d, "mezkaa").unwrap(), 0);
        assert_eq!(RealGit.files_changed_since(&d, &start), Some(2));
        assert_eq!(RealGit.files_changed_since(&d, "no-such-commit"), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    fn bare_remote(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("mezkaa_git_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        run_git(&d, &["init".into(), "--bare".into(), "-q".into()]).unwrap();
        d
    }

    fn cloned(remote: &Path, tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("mezkaa_git_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        run_git(
            &std::env::temp_dir(),
            &["clone".into(), "-q".into(), remote.to_string_lossy().into(), d.to_string_lossy().into()],
        )
        .unwrap();
        run_git(&d, &["config".into(), "user.email".into(), "t@t.dev".into()]).unwrap();
        run_git(&d, &["config".into(), "user.name".into(), "Test".into()]).unwrap();
        d
    }

    #[test]
    fn origin_default_branch_and_fetch_work_against_a_local_remote() {
        let seed = tmp_repo("seed");
        let remote = bare_remote("remote");
        run_git(&seed, &["remote".into(), "add".into(), "origin".into(), remote.to_string_lossy().into()]).unwrap();
        run_git(&seed, &["push".into(), "-q".into(), "origin".into(), "HEAD:refs/heads/main".into()]).unwrap();
        run_git(&remote, &["symbolic-ref".into(), "HEAD".into(), "refs/heads/main".into()]).unwrap();
        let work = cloned(&remote, "work");
        let url = remote.to_string_lossy().to_string();
        // A stale tracking ref, and an origin URL pointing nowhere: fetch uses
        // the explicit URL and never prunes.
        run_git(&work, &["update-ref".into(), "refs/remotes/origin/gone".into(), "HEAD".into()]).unwrap();
        run_git(&work, &["config".into(), "remote.origin.url".into(), "/nonexistent/elsewhere".into()]).unwrap();
        run_git(&seed, &["push".into(), "-q".into(), "origin".into(), "HEAD:refs/heads/fresh".into()]).unwrap();
        fetch_origin(&work, &url).unwrap();
        assert!(run_git(&work, &["rev-parse".into(), "--verify".into(), "refs/remotes/origin/fresh".into()]).is_ok());
        assert!(run_git(&work, &["rev-parse".into(), "--verify".into(), "refs/remotes/origin/gone".into()]).is_ok());
        assert_eq!(origin_default_branch(&work, &url).unwrap(), "main");
        assert_eq!(remote_has_branch(&work, &url, "main"), Ok(true));
        assert_eq!(remote_has_branch(&work, &url, "feature/nope"), Ok(false));
        // Exact match only: `x/feature/a` on origin is not `feature/a`.
        run_git(&seed, &["push".into(), "-q".into(), "origin".into(), "HEAD:refs/heads/x/feature/a".into()]).unwrap();
        assert_eq!(remote_has_branch(&work, &url, "x/feature/a"), Ok(true));
        assert_eq!(remote_has_branch(&work, &url, "feature/a"), Ok(false));
        // An unreachable remote is an error, not "no such branch".
        assert!(remote_has_branch(&work, "/nonexistent/elsewhere", "main").is_err());
        assert!(remote_has_branch(&work, "--upload-pack=evil", "main").is_err());
    }

    #[test]
    fn config_allowlist_counts_only_local_or_worktree_keys_outside_it() {
        let listing = [
            "global", "url.https://github.com/.insteadof\ngit://github.com/",
            "system", "credential.helper\nosxkeychain",
            "unknown", "credential.helper\nosxkeychain",
            "command", "core.hookspath\n/dev/null",
            "local", "core.repositoryformatversion\n0",
            "local", "core.filemode\ntrue",
            "local", "core.bare\nfalse",
            "local", "core.logallrefupdates\ntrue",
            "local", "core.ignorecase\ntrue",
            "local", "core.precomposeunicode\ntrue",
            "local", "remote.origin.url\nhttps://github.com/o/r",
            "local", "remote.origin.pushurl\nhttps://github.com/o/r",
            "local", "remote.origin.fetch\n+refs/heads/*:refs/remotes/origin/*",
            "local", "branch.feature/x.remote\norigin",
            "local", "branch.main.merge\nrefs/heads/main",
            "local", "user.name\nT",
            "local", "extensions.worktreeConfig\ntrue",
            "local", "lfs.repositoryformatversion\n0",
            "local", "http.postBuffer\n524288000",
            "local", "core.hooksPath\n/tmp/evil",
            "local", "http.curloptresolve\ngithub.com:443:6.6.6.6",
            "local", "http.sslVerify\nfalse",
            "local", "push.followTags\ntrue",
            "local", "made.up\nx",
            "local", "remote.https://github.com/o/r.git.url\n/evil",
            "worktree", "credential.https://github.com.helper\n!evil",
        ]
        .join("\0");
        assert_eq!(
            disallowed_keys(&listing),
            vec![
                "core.hookspath",
                "credential.https://github.com.helper",
                "http.curloptresolve",
                "http.sslverify",
                "made.up",
                "push.followtags",
                "remote.https://github.com/o/r.git.url",
            ]
        );
        for k in ["core.sshCommand", "core.fsmonitor", "url.x.pushInsteadOf", "protocol.allow", "http.proxy",
                  "http.https://a.example/.extraHeader", "http.sslCAInfo", "http.cookieFile", "ssh.variant",
                  "push.pushOption", "remote.origin.pushoption", "remote.origin.receivepack", "submodule.s.url",
                  "include.path", "includeIf.gitdir:/x.path", "fetch.prune", "remote.a:b.url", "remote...url"] {
            assert!(!is_allowed_config_key(k), "{k}");
        }
    }

    /// The exact local key set of the dogfood repo `lumen-admin-go`.
    #[test]
    fn the_lumen_admin_go_config_passes_the_allowlist() {
        let root = tmp_repo("lumengo");
        for (k, v) in [
            ("core.repositoryformatversion", "0"), ("core.filemode", "true"), ("core.bare", "false"),
            ("core.logallrefupdates", "true"), ("core.ignorecase", "true"), ("core.precomposeunicode", "true"),
            ("remote.origin.url", "https://github.com/o/lumen-admin-go.git"),
            ("remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*"),
            ("branch.main.remote", "origin"), ("branch.main.merge", "refs/heads/main"),
            ("branch.main.vscode-merge-base", "origin/main"),
            ("branch.rest_apis_archived.vscode-merge-base", "origin/main"),
        ] {
            run_git(&root, &["config".into(), k.into(), v.into()]).unwrap();
        }
        // tmp_repo also sets user.name/email, which are allowed.
        assert_eq!(disallowed_config(&root), Vec::<String>::new());
        for k in ["branch.feature/x.vscode-merge-base", "branch.main.pushremote"] {
            assert!(is_allowed_config_key(k), "{k}");
        }
        for k in ["branch.a:b.merge", "branch...merge", "branch.merge"] {
            assert!(!is_allowed_config_key(k), "{k}");
        }
    }

    #[test]
    fn a_typical_fresh_clone_config_passes_the_allowlist() {
        let seed = tmp_repo("freshseed");
        let remote = bare_remote("freshremote");
        run_git(&seed, &["remote".into(), "add".into(), "origin".into(), remote.to_string_lossy().into()]).unwrap();
        run_git(&seed, &["push".into(), "-q".into(), "origin".into(), "HEAD:refs/heads/main".into()]).unwrap();
        run_git(&remote, &["symbolic-ref".into(), "HEAD".into(), "refs/heads/main".into()]).unwrap();
        let work = cloned(&remote, "freshwork");
        assert_eq!(disallowed_config(&work), Vec::<String>::new());
        assert_eq!(disallowed_config(&seed), Vec::<String>::new());
    }

    /// Local git runs without credentials, so a helper a worker writes into the
    /// shared `.git/config` is reset; network git keeps the user's own env.
    #[test]
    fn local_git_runs_without_credentials_but_network_git_keeps_them() {
        let root = tmp_repo("lockdown");
        run_git(&root, &["config".into(), "credential.helper".into(), "store".into()]).unwrap();
        // `--get` answers with the last value: the env entry's empty reset.
        assert_eq!(run_git(&root, &["config".into(), "--get".into(), "credential.helper".into()]), Ok(String::new()));
        run_git(&root, &["config".into(), "core.askPass".into(), "/evil/askpass".into()]).unwrap();
        assert_eq!(run_git(&root, &["config".into(), "--get".into(), "core.askPass".into()]), Ok(String::new()));
        let local: Vec<_> = git_command(&root).unwrap().get_envs().map(|(k, v)| (k.to_owned(), v.map(|v| v.to_owned()))).collect();
        assert!(local.contains(&("GIT_CONFIG_VALUE_0".into(), Some("".into()))), "{local:?}");
        // The env is cleared first, so a credential is simply absent (never `Some`).
        assert!(!local.iter().any(|(k, v)| (k == "SSH_AUTH_SOCK" || k == "GH_TOKEN") && v.is_some()), "{local:?}");
        // `run_git_credentialed`'s command changes no env but PATH (so a
        // `gh auth git-credential` helper resolves from a Finder launch).
        let envs: Vec<_> = credentialed_git_command(&root).get_envs().map(|(k, v)| (k.to_owned(), v.map(|v| v.to_owned()))).collect();
        assert_eq!(envs, vec![("PATH".into(), Some(crate::tools::child_path().into()))]);
        let out = credentialed_git_command(&root)
            .args(["config", "--get", "credential.helper"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "store");
    }

    #[test]
    fn local_git_gets_no_pass_vars() {
        std::env::set_var("MEZKAA_T13_GIT_PASS", "v");
        let root = tmp_repo("nopass");
        let envs: Vec<_> = git_command(&root).unwrap().get_envs().map(|(k, _)| k.to_string_lossy().into_owned()).collect();
        assert!(!envs.iter().any(|k| k == "MEZKAA_T13_GIT_PASS"), "{envs:?}");
    }

    /// The real `git config --list --show-scope -z` format, with the global
    /// config pointed at a temp file so the machine's own `~/.gitconfig` (with
    /// its `insteadOf` rule) neither helps nor hurts.
    #[test]
    fn global_config_never_counts_as_tampering_but_local_does() {
        let root = tmp_repo("scopes");
        let global = root.with_extension("gitconfig");
        std::fs::write(&global, "[url \"https://github.com/\"]\n\tinsteadOf = git://github.com/\n[credential]\n\thelper = osxkeychain\n").unwrap();
        let listing = || {
            let out = git_command(&root)
                .unwrap()
                .args(["config", "--list", "--show-scope", "-z"])
                .env("GIT_CONFIG_GLOBAL", &global)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            String::from_utf8(out.stdout).unwrap()
        };
        assert!(listing().contains("url.https://github.com/.insteadof"), "global entry is listed");
        assert!(disallowed_keys(&listing()).is_empty());
        run_git(&root, &["config".into(), "credential.helper".into(), "!evil".into()]).unwrap();
        assert_eq!(disallowed_keys(&listing()), vec!["credential.helper"]);
    }

    #[test]
    fn network_git_refuses_on_disallowed_repo_config_naming_the_key() {
        let seed = tmp_repo("tamperseed");
        let remote = bare_remote("tamperremote");
        let url = remote.to_string_lossy().to_string();
        run_git(&seed, &["remote".into(), "add".into(), "origin".into(), url.clone()]).unwrap();
        run_git(&seed, &["push".into(), "-q".into(), "origin".into(), "HEAD:refs/heads/main".into()]).unwrap();
        run_git(&remote, &["symbolic-ref".into(), "HEAD".into(), "refs/heads/main".into()]).unwrap();
        let work = cloned(&remote, "tamperwork");
        fetch_origin(&work, &url).unwrap();
        assert_eq!(remote_has_branch(&work, &url, "main"), Ok(true), "a clean clone is allowed");
        for (key, value) in [("core.hooksPath", "/tmp/evil-hooks"), ("credential.helper", "!evil"),
                             ("http.curloptResolve", "github.com:443:6.6.6.6")] {
            run_git(&work, &["config".into(), key.into(), value.into()]).unwrap();
            let lower = key.to_ascii_lowercase();
            let err = fetch_origin(&work, &url).unwrap_err();
            assert!(err.contains("refusing network git") && err.contains(&lower), "{err}");
            assert!(remote_has_branch(&work, &url, "main").unwrap_err().contains(&lower));
            assert!(origin_default_branch(&work, &url).unwrap_err().contains(&lower));
            assert!(push_branch(&work, &url, "feature/x").unwrap_err().contains(&lower));
            run_git(&work, &["config".into(), "--unset".into(), key.into()]).unwrap();
        }
    }

    /// `(work, a, b)`: a committed repo with branch `feature/x`, and two empty
    /// bare repos. `origin` is `a`.
    fn push_fixture(tag: &str) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
        let work = tmp_repo(&format!("{tag}work"));
        let (a, b) = (bare_remote(&format!("{tag}a")), bare_remote(&format!("{tag}b")));
        run_git(&work, &["remote".into(), "add".into(), "origin".into(), a.to_string_lossy().into()]).unwrap();
        run_git(&work, &["branch".into(), "feature/x".into()]).unwrap();
        (work, a, b)
    }

    fn bare_has(bare: &Path, branch: &str) -> bool {
        run_git(bare, &branch_exists_argv(branch)).is_ok()
    }

    #[test]
    fn push_goes_to_the_given_url_whatever_pushurl_says_and_refuses_push_rewrites() {
        let (work, a, b) = push_fixture("pushurl");
        let (a_url, b_url) = (a.to_string_lossy().to_string(), b.to_string_lossy().to_string());
        // pushurl is an allowed key, but irrelevant: the push names its URL.
        run_git(&work, &["config".into(), "remote.origin.pushurl".into(), b_url.clone()]).unwrap();
        push_branch(&work, &a_url, "feature/x").unwrap();
        assert!(bare_has(&a, "feature/x") && !bare_has(&b, "feature/x"));
        // A pushInsteadOf rewrite applies even to explicit URLs, so it is refused.
        run_git(&work, &["branch".into(), "feature/y".into()]).unwrap();
        run_git(&work, &["config".into(), format!("url.{b_url}.pushInsteadOf"), a_url.clone()]).unwrap();
        assert!(push_branch(&work, &a_url, "feature/y").unwrap_err().contains("pushinsteadof"));
        assert!(!bare_has(&a, "feature/y") && !bare_has(&b, "feature/y"));
    }

    #[test]
    fn a_remote_named_like_the_trusted_url_is_refused() {
        let (work, a, b) = push_fixture("nick");
        let (a_url, b_url) = (a.to_string_lossy().to_string(), b.to_string_lossy().to_string());
        // git (2.54) does not resolve a `/`-containing name from config, so a
        // plain `git push <a>` still reaches a. Mezkaa refuses such a remote
        // anyway, in case another git version does.
        run_git(&work, &["config".into(), format!("remote.{a_url}.url"), b_url.clone()]).unwrap();
        run_git(&work, &["push".into(), "-q".into(), a_url.clone(), "refs/heads/feature/x:refs/heads/feature/x".into()]).unwrap();
        assert!(bare_has(&a, "feature/x") && !bare_has(&b, "feature/x"));
        run_git(&work, &["branch".into(), "feature/z".into()]).unwrap();
        let err = push_branch(&work, &a_url, "feature/z").unwrap_err();
        assert!(err.contains(&format!("remote.{}.url", a_url.to_ascii_lowercase())), "{err}");
        assert!(!bare_has(&a, "feature/z") && !bare_has(&b, "feature/z"));
    }

    #[cfg(unix)]
    #[test]
    fn planted_push_and_ref_hooks_do_not_run_during_a_push() {
        use std::os::unix::fs::PermissionsExt;
        let (work, a, _) = push_fixture("hooks");
        let marker = work.with_extension("hook-ran");
        let _ = std::fs::remove_file(&marker);
        for hook in ["pre-push", "reference-transaction"] {
            let path = work.join(".git/hooks").join(hook);
            std::fs::write(&path, format!("#!/bin/sh\necho {hook} >> '{}'\n", marker.display())).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        push_branch(&work, &a.to_string_lossy(), "feature/x").unwrap();
        assert!(bare_has(&a, "feature/x"));
        assert!(!marker.exists(), "hook ran: {:?}", std::fs::read_to_string(&marker));
    }

    #[cfg(unix)]
    #[test]
    fn a_planted_post_merge_hook_does_not_run_during_merge_into() {
        let root = tmp_repo("postmerge");
        let fwt = root.join(".mezkaa/wt/feature-p");
        ensure_feature_branch(&root, "feature/p", "HEAD", &fwt).unwrap();
        let s = root.join(".mezkaa/wt/story-p");
        create_worktree_from(&root, &s, "agent/p", "feature/p").unwrap();
        std::fs::write(s.join("p.txt"), "p\n").unwrap();
        RealGit.commit_all(&s, "p").unwrap();
        let marker = root.with_extension("post-merge-ran");
        let _ = std::fs::remove_file(&marker);
        let hook = root.join(".git/hooks/post-merge");
        std::fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(merge_into(&fwt, "feature/p", "agent/p", "merge p").unwrap(), MergeOutcome::Merged);
        assert!(!marker.exists(), "post-merge hook ran");
    }

    #[test]
    fn commits_never_sign_even_when_repo_config_asks() {
        let root = tmp_repo("gpg");
        // A signing program that fails would fail the commit if it ran.
        for (k, v) in [("commit.gpgsign", "true"), ("gpg.program", "false")] {
            run_git(&root, &["config".into(), k.into(), v.into()]).unwrap();
        }
        std::fs::write(root.join("s.txt"), "s\n").unwrap();
        assert_eq!(RealGit.commit_all(&root, "unsigned").unwrap(), 1);
    }

    #[test]
    fn push_branch_refuses_anything_but_a_well_formed_feature_branch() {
        for b in ["main", "feature", "feature/", "feature/a:main", "feature/a b", "feature/x/../main",
                  "feature/-f", "feature/+x", "feature/a@{1}", "refs/heads/feature/x", "x/feature/a"] {
            assert!(!is_feature_branch(b), "{b:?}");
            // Refused before git runs, so no repo is needed.
            assert!(push_branch(Path::new("/nonexistent"), "/x", b).unwrap_err().contains("refusing"), "{b:?}");
        }
        for b in ["feature/x", "feature/trips-2", "feature/label-green", "feature/a/b"] {
            assert!(is_feature_branch(b), "{b}");
        }
    }

    #[test]
    fn ensure_feature_branch_leaves_main_checkout_untouched() {
        let root = tmp_repo("featmain");
        run_git(&root, &["checkout".into(), "-q".into(), "-b".into(), "feat/other".into()]).unwrap();
        std::fs::write(root.join("dirty.txt"), "wip\n").unwrap();
        std::fs::write(root.join("README.md"), "changed\n").unwrap();
        let wt = root.join(".mezkaa/wt/feature-trips");
        ensure_feature_branch(&root, "feature/trips", "HEAD", &wt).unwrap();
        assert_eq!(run_git(&root, &["rev-parse".into(), "--abbrev-ref".into(), "HEAD".into()]).unwrap(), "feat/other");
        assert_eq!(std::fs::read_to_string(root.join("README.md")).unwrap(), "changed\n");
        assert!(root.join("dirty.txt").exists());
        assert!(wt.join("README.md").exists());
    }

    /// A linked worktree's `.git` is a file: the exclude goes where git reads it
    /// (`rev-parse --git-path info/exclude`), and git then ignores the pattern there.
    #[test]
    fn exclude_follows_a_git_file() {
        let root = tmp_repo("exclgitfile");
        let wt = std::env::temp_dir().join(format!("mezkaa_git_exclgitfile_wt_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&wt);
        let _ = std::fs::remove_dir_all(root.join(".git/info"));
        run_git(&root, &["worktree".into(), "add".into(), "-q".into(), "-b".into(), "wt-x".into(), wt.to_string_lossy().into_owned()]).unwrap();
        assert!(wt.join(".git").is_file());
        std::fs::create_dir_all(wt.join("x")).unwrap();
        std::fs::write(wt.join("x/f"), "f\n").unwrap();
        let ignored = || run_git(&wt, &["check-ignore".into(), "-q".into(), "x/f".into()]).is_ok();
        assert!(!ignored(), "not ignored before");
        exclude_locally(&wt, "x/");
        assert!(ignored(), "git ignores the pattern in the linked worktree");
        exclude_locally(&wt, "x/");
        let at = run_git(&wt, &["rev-parse".into(), "--git-path".into(), "info/exclude".into()]).unwrap();
        let at = if Path::new(&at).is_absolute() { std::path::PathBuf::from(at) } else { wt.join(at) };
        let text = std::fs::read_to_string(at).unwrap();
        assert_eq!(text.lines().filter(|l| *l == "x/").count(), 1, "written once: {text}");
        // A plain folder (no `.git` at all) is left alone.
        let plain = std::env::temp_dir().join(format!("mezkaa_git_exclplain_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&plain);
        std::fs::create_dir_all(&plain).unwrap();
        exclude_locally(&plain, "x/");
        assert_eq!(std::fs::read_dir(&plain).unwrap().count(), 0, "nothing is written in a folder that is no repository");
        let _ = std::fs::remove_dir_all(&wt);
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&plain);
    }

    #[test]
    fn exclude_creates_missing_info_folder() {
        let root = tmp_repo("exclnoinfo");
        let _ = std::fs::remove_dir_all(root.join(".git/info"));
        std::fs::create_dir_all(root.join("x")).unwrap();
        std::fs::write(root.join("x/f"), "f\n").unwrap();
        exclude_locally(&root, "x/");
        assert!(run_git(&root, &["check-ignore".into(), "-q".into(), "x/f".into()]).is_ok());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ensure_feature_branch_is_idempotent() {
        let root = tmp_repo("featidem");
        let wt = root.join(".mezkaa/wt/feature-x");
        ensure_feature_branch(&root, "feature/x", "HEAD", &wt).unwrap();
        ensure_feature_branch(&root, "feature/x", "HEAD", &wt).unwrap();
        std::fs::remove_dir_all(&wt).unwrap(); // crash left git metadata, dir gone
        ensure_feature_branch(&root, "feature/x", "HEAD", &wt).unwrap();
        assert!(wt.is_dir());
    }

    #[test]
    fn ensure_feature_branch_marks_branches_it_creates_and_refuses_a_worktree_on_another_branch() {
        let root = tmp_repo("featmark");
        let wt = root.join(".mezkaa/wt/feature-m");
        ensure_feature_branch(&root, "feature/m", "HEAD", &wt).unwrap();
        let marker = feature_marker_path(&root, "feature/m").unwrap();
        assert_eq!(marker, root.join(".mezkaa/features/m.branch"));
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "feature/m\nHEAD\n");
        ensure_feature_branch(&root, "feature/m", "HEAD", &wt).unwrap();
        ensure_feature_branch(&root, "feature/m2", "HEAD", &root.join(".mezkaa/wt/feature-m2")).unwrap();
        let exclude = std::fs::read_to_string(root.join(".git/info/exclude")).unwrap();
        for line in [".mezkaa/features/", ".mezkaa/wt/"] {
            assert_eq!(exclude.lines().filter(|l| *l == line).count(), 1, "{line}: {exclude}");
        }
        assert!(run_git(&root, &["check-ignore".into(), "-q".into(), ".mezkaa/wt/feature-m".into()]).is_ok(),
            "worktrees are never staged by the user's `git add -A`");

        // A branch git refuses to create leaves no marker behind.
        let e = ensure_feature_branch(&root, "feature/nobase", "refs/heads/no-such-base", &root.join(".mezkaa/wt/feature-nobase"));
        assert!(e.is_err());
        assert!(!feature_marker_path(&root, "feature/nobase").unwrap().exists(), "marker removed again");
        assert!(run_git(&root, &branch_exists_argv("feature/nobase")).is_err());
        assert!(run_git(&root, &["check-ignore".into(), "-q".into(), ".mezkaa/features/m.branch".into()]).is_ok(),
            "the marker is not something the user could commit");
        // An existing branch is never marked (it may be the user's own).
        run_git(&root, &["branch".into(), "feature/theirs".into()]).unwrap();
        ensure_feature_branch(&root, "feature/theirs", "HEAD", &root.join(".mezkaa/wt/feature-theirs")).unwrap();
        assert!(!feature_marker_path(&root, "feature/theirs").unwrap().exists());
        assert_eq!(feature_marker_path(&root, "mainline"), None);

        // A stale worktree dir now on another branch is refused, not built on.
        run_git(&wt, &["checkout".into(), "-q".into(), "-b".into(), "elsewhere".into()]).unwrap();
        let e = ensure_feature_branch(&root, "feature/m", "HEAD", &wt).unwrap_err();
        assert_eq!(e, format!("feature worktree {} is on elsewhere, not feature/m", wt.display()));
    }

    #[test]
    fn merge_into_refuses_a_worktree_on_another_branch() {
        let root = tmp_repo("mergewrong");
        let fwt = root.join(".mezkaa/wt/feature-w");
        ensure_feature_branch(&root, "feature/w", "HEAD", &fwt).unwrap();
        let s = root.join(".mezkaa/wt/story-w");
        create_worktree_from(&root, &s, "agent/w", "feature/w").unwrap();
        std::fs::write(s.join("w.txt"), "w\n").unwrap();
        RealGit.commit_all(&s, "w").unwrap();
        run_git(&fwt, &["checkout".into(), "-q".into(), "-b".into(), "other".into()]).unwrap();
        let before = run_git(&fwt, &["rev-parse".into(), "HEAD".into()]).unwrap();
        let e = merge_into(&fwt, "feature/w", "agent/w", "merge w").unwrap_err();
        assert_eq!(e, format!("feature worktree {} is on other, not feature/w", fwt.display()));
        assert_eq!(run_git(&fwt, &["rev-parse".into(), "HEAD".into()]).unwrap(), before, "nothing merged");
        run_git(&fwt, &["checkout".into(), "-q".into(), "--detach".into()]).unwrap();
        assert!(merge_into(&fwt, "feature/w", "agent/w", "merge w").unwrap_err().contains("is on no branch"));
    }

    #[test]
    fn story_branch_merges_into_feature_and_conflicts_are_reported_without_touching_the_feature() {
        let root = tmp_repo("featmerge");
        let fwt = root.join(".mezkaa/wt/feature-f");
        ensure_feature_branch(&root, "feature/f", "HEAD", &fwt).unwrap();
        let s1 = root.join(".mezkaa/wt/story-1");
        create_worktree_from(&root, &s1, "agent/1", "feature/f").unwrap();
        std::fs::write(s1.join("a.txt"), "one\n").unwrap();
        RealGit.commit_all(&s1, "s1").unwrap();
        assert!(merge_conflicts(&root, "feature/f", "agent/1").unwrap().is_empty());
        assert_eq!(merge_into(&fwt, "feature/f", "agent/1", "merge 1").unwrap(), MergeOutcome::Merged);
        assert_eq!(merge_into(&fwt, "feature/f", "agent/1", "merge 1").unwrap(), MergeOutcome::UpToDate);
        // Two stories editing the same line → conflict reported, feature unchanged.
        let s2 = root.join(".mezkaa/wt/story-2");
        create_worktree_from(&root, &s2, "agent/2", "feature/f~1").unwrap();
        std::fs::write(s2.join("a.txt"), "two\n").unwrap();
        RealGit.commit_all(&s2, "s2").unwrap();
        assert_eq!(merge_conflicts(&root, "feature/f", "agent/2").unwrap(), vec!["a.txt".to_string()]);
        let before = run_git(&fwt, &["rev-parse".into(), "HEAD".into()]).unwrap();
        assert_eq!(merge_into(&fwt, "feature/f", "agent/2", "merge 2").unwrap(), MergeOutcome::Conflict(vec!["a.txt".into()]));
        assert_eq!(run_git(&fwt, &["rev-parse".into(), "HEAD".into()]).unwrap(), before);
        assert!(!RealGit.has_uncommitted_changes(&fwt));
    }

    #[cfg(unix)]
    #[test]
    fn merge_into_skips_the_users_git_hooks() {
        let root = tmp_repo("mergehooks");
        let fwt = root.join(".mezkaa/wt/feature-h");
        ensure_feature_branch(&root, "feature/h", "HEAD", &fwt).unwrap();
        let s = root.join(".mezkaa/wt/story-h");
        create_worktree_from(&root, &s, "agent/h", "feature/h").unwrap();
        std::fs::write(s.join("h.txt"), "h\n").unwrap();
        RealGit.commit_all(&s, "h").unwrap();
        for hook in ["pre-merge-commit", "commit-msg"] {
            let path = root.join(".git/hooks").join(hook);
            std::fs::write(&path, "#!/bin/sh\nexit 1\n").unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(merge_into(&fwt, "feature/h", "agent/h", "merge h").unwrap(), MergeOutcome::Merged);
        assert!(fwt.join("h.txt").exists());
    }

    /// A feature worktree and a story worktree whose branches both changed
    /// `a.txt` since the story was cut: merging the feature in conflicts.
    fn conflicting_story(tag: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let root = tmp_repo(tag);
        let fwt = root.join(".mezkaa/wt/feature-f");
        ensure_feature_branch(&root, "feature/f", "HEAD", &fwt).unwrap();
        std::fs::write(fwt.join("a.txt"), "base\n").unwrap();
        RealGit.commit_all(&fwt, "base").unwrap();
        let s = root.join(".mezkaa/wt/story-s");
        create_worktree_from(&root, &s, "agent/s", "feature/f").unwrap();
        std::fs::write(s.join("a.txt"), "story\n").unwrap();
        RealGit.commit_all(&s, "story").unwrap();
        std::fs::write(fwt.join("a.txt"), "feature\n").unwrap();
        std::fs::write(fwt.join("b.txt"), "other\n").unwrap();
        RealGit.commit_all(&fwt, "another story landed").unwrap();
        (root, s)
    }

    #[test]
    fn start_merge_leaves_a_conflict_for_the_worker_and_commit_all_concludes_it() {
        let (root, s) = conflicting_story("startmerge");
        assert_eq!(merge_conflicts(&root, "feature/f", "agent/s").unwrap(), vec!["a.txt".to_string()]);
        let out = start_merge(&s, "feature/f", "merge feature/f").unwrap();
        assert_eq!(out, MergeOutcome::Conflict(vec!["a.txt".into()]));
        assert!(std::fs::read_to_string(s.join("a.txt")).unwrap().contains("<<<<<<<"), "markers left to resolve");
        assert!(merge_in_progress(&s));
        // A restarted fix run finds the merge still in progress: left as it is.
        assert_eq!(start_merge(&s, "feature/f", "merge feature/f").unwrap(), MergeOutcome::Conflict(vec!["a.txt".into()]));
        // The worker resolves the markers; Mezkaa's commit completes the merge.
        std::fs::write(s.join("a.txt"), "story and feature\n").unwrap();
        assert!(RealGit.commit_all(&s, "WIP(run-2): s").unwrap() > 0);
        assert!(!merge_in_progress(&s));
        assert!(run_git(&s, &["rev-parse".into(), "--verify".into(), "HEAD^2".into()]).is_ok(), "a merge commit");
        assert!(is_ancestor(&root, "feature/f", "agent/s"));
        assert!(merge_conflicts(&root, "feature/f", "agent/s").unwrap().is_empty(), "the story now lands cleanly");
        assert_eq!(start_merge(&s, "feature/f", "merge feature/f").unwrap(), MergeOutcome::UpToDate);
    }

    #[test]
    fn merge_tree_yields_a_tree_even_on_conflict_and_commit_tree_chains_it() {
        let (root, _s) = conflicting_story("mergetree");
        let conflicted = merge_tree(&root, "feature/f", "agent/s").unwrap();
        let a = run_git(&root, &["show".into(), format!("{conflicted}:a.txt")]).unwrap();
        assert!(a.contains("<<<<<<<") && a.contains(">>>>>>>"), "the tree keeps the markers: {a}");
        assert!(run_git(&root, &["cat-file".into(), "-t".into(), conflicted.clone()]).unwrap() == "tree");
        let c = commit_tree(&root, &conflicted, &["feature/f", "agent/s"]).unwrap();
        assert_eq!(run_git(&root, &["rev-parse".into(), format!("{c}^{{tree}}")]).unwrap(), conflicted);
        assert_eq!(run_git(&root, &["rev-parse".into(), format!("{c}^2")]).unwrap(), run_git(&root, &["rev-parse".into(), "agent/s".into()]).unwrap());
        // A clean merge (a branch with itself) is its own tree.
        let own = merge_tree(&root, "agent/s", "agent/s").unwrap();
        assert_eq!(own, run_git(&root, &["rev-parse".into(), "agent/s^{tree}".into()]).unwrap());
        assert!(merge_tree(&root, "feature/f", "no-such-branch").is_err());
    }

    #[test]
    fn start_merge_commits_a_clean_merge() {
        let root = tmp_repo("startclean");
        let fwt = root.join(".mezkaa/wt/feature-c");
        ensure_feature_branch(&root, "feature/c", "HEAD", &fwt).unwrap();
        let s = root.join(".mezkaa/wt/story-c");
        create_worktree_from(&root, &s, "agent/c", "feature/c").unwrap();
        std::fs::write(s.join("mine.txt"), "mine\n").unwrap();
        RealGit.commit_all(&s, "story").unwrap();
        std::fs::write(fwt.join("theirs.txt"), "theirs\n").unwrap();
        RealGit.commit_all(&fwt, "feature moved").unwrap();
        assert_eq!(start_merge(&s, "feature/c", "merge feature/c").unwrap(), MergeOutcome::Merged);
        assert!(!merge_in_progress(&s) && !RealGit.has_uncommitted_changes(&s));
        assert!(s.join("theirs.txt").exists());
        assert!(run_git(&s, &["rev-parse".into(), "--verify".into(), "HEAD^2".into()]).is_ok(), "a merge commit");
        assert_eq!(start_merge(&s, "feature/c", "merge feature/c").unwrap(), MergeOutcome::UpToDate);
    }

    #[test]
    fn commit_all_concludes_a_merge_even_when_the_resolution_stages_nothing() {
        let root = tmp_repo("mergeours");
        let fwt = root.join(".mezkaa/wt/feature-o");
        ensure_feature_branch(&root, "feature/o", "HEAD", &fwt).unwrap();
        std::fs::write(fwt.join("a.txt"), "base\n").unwrap();
        RealGit.commit_all(&fwt, "base").unwrap();
        let s = root.join(".mezkaa/wt/story-o");
        create_worktree_from(&root, &s, "agent/o", "feature/o").unwrap();
        std::fs::write(s.join("a.txt"), "story\n").unwrap();
        RealGit.commit_all(&s, "story").unwrap();
        std::fs::write(fwt.join("a.txt"), "feature\n").unwrap();
        RealGit.commit_all(&fwt, "feature").unwrap();
        assert!(matches!(start_merge(&s, "feature/o", "m").unwrap(), MergeOutcome::Conflict(_)));
        // Resolved as the story's side: nothing differs from HEAD.
        std::fs::write(s.join("a.txt"), "story\n").unwrap();
        RealGit.commit_all(&s, "WIP").unwrap();
        assert!(!merge_in_progress(&s), "the merge is concluded, not left half-done");
        assert!(is_ancestor(&root, "feature/o", "agent/o"));
        let _ = root;
    }

    #[test]
    fn push_argv_never_forces() {
        let a = push_argv("https://github.com/o/r.git", "feature/x");
        assert_eq!(
            a,
            vec![
                "push",
                "--no-verify",
                "--no-recurse-submodules",
                "--no-follow-tags",
                "https://github.com/o/r.git",
                "refs/heads/feature/x:refs/heads/feature/x"
            ]
        );
        assert!(a.iter().all(|s| !s.starts_with('+') && !s.contains("force")));
    }

    #[test]
    fn plain_branch_names_are_told_from_odd_ones() {
        for b in ["main", "master", "trunk", "dev/1", "feature/x", "release-1.2", "منارة"] {
            assert!(is_plain_branch(b), "{b}");
        }
        for b in ["", "HEAD", "@", "-f", "--force", "+main", "/main", "refs/heads/main", "main/", "main.", "a.lock",
                  "a..b", "a//b", "a@{1}", "a:b", "a*", "a?", "a[1]", "a\\b", "a^", "a~1", "a b", "a\nb", "a\tb"] {
            assert!(!is_plain_branch(b), "{b:?}");
            // Refused before git runs, so no repo is needed.
            assert!(push_first_branch(Path::new("/nonexistent"), "/x", b).unwrap_err().contains("not a plain branch name"), "{b:?}");
        }
    }

    /// The bounded run owns its child: past the deadline the whole process
    /// group (a grandchild too) is killed and the call returns, with words a
    /// retry never matches, so a push that may have gone out is not repeated.
    #[cfg(unix)]
    #[test]
    fn a_bounded_git_is_killed_with_its_group_at_the_deadline() {
        let d = tmp_repo("bounded");
        let pidfile = d.join("grandchild.pid");
        let mut cmd = Command::new("sh");
        cmd.current_dir(&d);
        let script = format!("sleep 30 & echo $! > '{}'; wait", pidfile.display());
        let t0 = std::time::Instant::now();
        let err = output_within(cmd, &["-c".into(), script], std::time::Duration::from_secs(1)).unwrap_err();
        assert!(t0.elapsed() < std::time::Duration::from_secs(5), "returned in {:?}", t0.elapsed());
        assert_eq!(err, "git was stopped after 1 s without finishing");
        assert!(!never_connected(&err), "a stopped push is never retried");
        let pid: libc::pid_t = std::fs::read_to_string(&pidfile).unwrap().trim().parse().unwrap();
        let gone = (0..40).any(|_| {
            let dead = unsafe { libc::kill(pid, 0) } != 0;
            if !dead {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            dead
        });
        assert!(gone, "the grandchild {pid} outlived the deadline");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The first push is one try: a failure that never connected is returned
    /// as it is, not retried (so the push is bounded by one timeout), and the
    /// config check still comes first.
    #[test]
    fn the_bounded_network_git_is_tried_once() {
        let d = tmp_repo("once");
        let tries = std::cell::Cell::new(0);
        let unreachable = "fatal: unable to access 'https://github.com/o/r/': Could not resolve host: github.com";
        assert!(never_connected(unreachable));
        let r = credentialed_once(&d, || {
            tries.set(tries.get() + 1);
            Err(unreachable.to_string())
        });
        assert_eq!((r, tries.get()), (Err(unreachable.to_string()), 1), "tried once, error unchanged");
        run_git(&d, &["config".into(), "core.hooksPath".into(), "/x".into()]).unwrap();
        let r = credentialed_once(&d, || {
            tries.set(tries.get() + 1);
            Ok(String::new())
        });
        assert!(r.unwrap_err().contains("core.hookspath"));
        assert_eq!(tries.get(), 1, "a changed config runs nothing");
        let src = include_str!("git.rs");
        let at = src.find("pub(crate) fn run_git_credentialed_within(").unwrap();
        let body = &src[at..at + src[at..].find("\n}\n").unwrap()];
        assert!(body.contains("credentialed_once(") && !body.contains("retry_network"), "{body}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_bounded_git_that_finishes_in_time_gives_its_output() {
        let d = tmp_repo("boundedok");
        let run = |script: &str| {
            let mut cmd = Command::new("sh");
            cmd.current_dir(&d);
            output_within(cmd, &["-c".into(), script.into()], std::time::Duration::from_secs(20))
        };
        assert_eq!(run("echo out; echo noise >&2"), Ok("out".to_string()));
        assert_eq!(run("echo out; echo why >&2; exit 1"), Err("why".to_string()));
        assert_eq!(run("echo \"$GIT_TERMINAL_PROMPT\""), Ok("0".to_string()), "git never prompts");
        assert_eq!(run("read x; echo \"[$x]\""), Ok("[]".to_string()), "stdin is null");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn real_git_worktree_commit_roundtrip() {
        let root = tmp_repo("rt");
        let git = RealGit;
        assert!(git.is_git_repo(&root));
        let wt = root.join(".mezkaa").join("wt").join("run-1");
        git.create_worktree(&root, &wt, "agent/S1").unwrap();
        assert!(git.branch_exists(&root, "agent/S1"));
        std::fs::write(wt.join("new.txt"), "hi\n").unwrap();
        let n = git.commit_all(&wt, "WIP(run-1): S1").unwrap();
        assert_eq!(n, 1);
        // second commit with no changes → 0, no error
        assert_eq!(git.commit_all(&wt, "noop").unwrap(), 0);
        git.remove_worktree(&root, &wt).unwrap();
        assert!(!wt.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn has_uncommitted_changes_tracks_dirty_clean_and_committed() {
        let root = tmp_repo("dirty");
        let git = RealGit;
        assert!(!git.has_uncommitted_changes(&root), "a freshly-committed repo is clean");

        std::fs::write(root.join("scratch.txt"), "x\n").unwrap();
        assert!(
            git.has_uncommitted_changes(&root),
            "an untracked file is uncommitted work"
        );

        run_git(&root, &["add".into(), "-A".into()]).unwrap();
        run_git(&root, &["commit".into(), "-q".into(), "-m".into(), "add".into()]).unwrap();
        assert!(!git.has_uncommitted_changes(&root), "once committed the repo is clean again");

        std::fs::write(root.join("scratch.txt"), "y\n").unwrap();
        assert!(
            git.has_uncommitted_changes(&root),
            "a modified tracked file is uncommitted work"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn has_uncommitted_changes_is_false_for_a_missing_path() {
        let gone = std::env::temp_dir().join(format!("mezkaa_git_gone_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&gone);
        assert!(
            !RealGit.has_uncommitted_changes(&gone),
            "a path that isn't there has no work to preserve"
        );
    }
}
