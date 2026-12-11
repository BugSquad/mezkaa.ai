//! Mezkaa-run checks: a component's build/test commands, executed by Mezkaa
//! itself (never the agent) in the story worktree after the agent finishes, so
//! an agent can't declare a story "done" on its own word. Each command runs in a
//! login shell inside its own process group, with a wall-clock timeout and only
//! the last `TAIL_LINES` lines of merged stdout+stderr kept. Also copies the
//! git-ignored files a build needs (e.g. `local.properties`) into a fresh worktree.

#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Lines of merged output kept per command (what a failure issue quotes).
pub const TAIL_LINES: usize = 60;

/// After the shell exits, how long to wait for the output reader to hit EOF. A
/// background process that outlives the shell can hold the pipe open; we take the
/// tail collected so far rather than block on it.
const READER_GRACE: Duration = Duration::from_secs(2);

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct CheckResult {
    pub cmd: String,
    /// `None` when the process was killed by a signal or could not be spawned.
    pub exit_code: Option<i32>,
    pub ok: bool,
    pub timed_out: bool,
    /// Killed because the session was hard-stopped, not because it failed.
    pub cancelled: bool,
    pub tail: String,
    /// Lines passing `testids::is_signal_line`, in order, the first
    /// `MAX_SIGNAL_LINES` kept. What the test-identity parsers read.
    #[serde(skip)]
    pub signal_lines: Vec<String>,
}

/// A result that means "this machine can't run the checks", not a test failure.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct CantRun {
    pub why: String,
    pub hint: String,
}

pub const TIMEOUT_HINT: &str = "Raise `[checks] timeout_mins` in the component's settings if the suite is just slow, then press ▶";

/// Classify `r` as can't-run, or `None`. Timeouts and cancels are not
/// classified here; the callers decide. The Java/Gradle phrases count only
/// on a run that did not succeed.
pub fn cant_run(r: &CheckResult) -> Option<CantRun> {
    if r.timed_out || r.cancelled {
        return None;
    }
    let first = || r.tail.lines().next().unwrap_or("").to_string();
    if r.exit_code.is_none() {
        return Some(CantRun {
            why: first(),
            hint: "Check that your login shell starts cleanly, then press ▶".into(),
        });
    }
    if matches!(r.exit_code, Some(126) | Some(127)) {
        let last = r.tail.lines().last().unwrap_or("");
        return Some(CantRun {
            why: format!("command not found or not executable: {last}"),
            hint: "Install the missing tool or put it on the login shell PATH, then press ▶".into(),
        });
    }
    // The phrases below only mean "can't run" on a failed run; a passing run
    // may merely quote one (a test name, a log line).
    if r.ok {
        return None;
    }
    let find = |needles: &[&str]| {
        r.tail.lines().find(|l| needles.iter().any(|n| l.contains(n))).map(|l| l.trim().to_string())
    };
    if let Some(why) = find(&["JAVA_HOME is set to an invalid directory", "Unable to locate a Java Runtime", "No Java runtime present"]) {
        return Some(CantRun { why, hint: "Install a Java runtime or fix `JAVA_HOME`, then press ▶".into() });
    }
    if let Some(why) = find(&["Unable to start the daemon process", "Gradle could not start your build"]) {
        return Some(CantRun { why, hint: "Fix the Gradle/Java setup on this machine, then press ▶".into() });
    }
    None
}

/// The user's shell (`$SHELL`) if it's an executable file, else `/bin/zsh` if
/// present, else `/bin/sh`. Run as a login shell so PATH matches the user's
/// terminal (Homebrew, SDKMAN, nvm, …) even when Mezkaa is launched from Finder.
pub fn login_shell() -> String {
    if let Ok(s) = std::env::var("SHELL") {
        if is_executable(Path::new(&s)) {
            return s;
        }
    }
    if Path::new("/bin/zsh").exists() { "/bin/zsh".into() } else { "/bin/sh".into() }
}

fn is_executable(p: &Path) -> bool {
    let Ok(m) = std::fs::metadata(p) else { return false };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        m.is_file() && m.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        m.is_file()
    }
}

/// Shell lines that apply `env` (as built by `engine::worker_env`): `unset` for
/// each removed variable, `export` with a single-quoted value for each set one.
/// A login shell sources the user's profile after the process env is set, and a
/// profile may export `GH_TOKEN` or `SSH_AUTH_SOCK`; running this first in the
/// check script takes them away again. POSIX sh. It prints nothing and always
/// succeeds, so the check's own output and exit status are unchanged.
fn lockdown_preamble(env: &[(&str, Option<String>)]) -> String {
    env.iter()
        .map(|(k, v)| match v {
            Some(v) => format!("export {k}='{}'", v.replace('\'', r"'\''")),
            None => format!("unset {k}"),
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// Carries the check script from the login shell to `/bin/sh`.
const CHECK_SCRIPT_VAR: &str = "MEZKAA_CHECK_SCRIPT";

/// The login shell's whole job: hand over to `/bin/sh` once the profile has run.
/// Single-quoted, so the login shell never expands the script (tcsh rejects a
/// multi-line `"$VAR"`); `/bin/sh` expands and `eval`s it. `:?` makes a profile
/// that unsets or empties the variable fail the check rather than pass it
/// vacuously. Valid in sh, bash, zsh, fish and tcsh.
const CHECK_HANDOFF: &str = "exec /bin/sh -c 'eval \"${MEZKAA_CHECK_SCRIPT:?}\"'";

/// Run check command `cmd` in `cwd`. Check commands are POSIX sh: the login
/// shell (`login_shell()`, for the user's PATH and profile) runs, then `exec`s
/// `/bin/sh`, which runs the lockdown preamble and then `cmd`. `env` is added
/// to the process env, then the engine's `worker_env` (no Git or GitHub
/// credentials), which the preamble re-applies after the profile. Exit status
/// and output are `cmd`'s own. Never panics: a spawn failure, or a lockdown
/// that can't be applied, comes back as a failed result whose tail says why.
/// Setting `cancel` kills the process group like a timeout does, and the
/// result comes back `cancelled`.
pub fn run_command(
    cmd: &str,
    cwd: &Path,
    env: &[(String, String)],
    env_pass: &[String],
    timeout: Duration,
    cancel: &AtomicBool,
) -> CheckResult {
    run_command_in(&login_shell(), cmd, cwd, env, env_pass, timeout, cancel)
}

/// [`run_command`] with the login shell given, so tests can pick one.
fn run_command_in(
    shell: &str,
    cmd: &str,
    cwd: &Path,
    env: &[(String, String)],
    env_pass: &[String],
    timeout: Duration,
    cancel: &AtomicBool,
) -> CheckResult {
    let failed = |tail: String| CheckResult {
        cmd: cmd.to_string(),
        exit_code: None,
        ok: false,
        timed_out: false,
        cancelled: false,
        tail,
        signal_lines: Vec::new(),
    };
    // Computed once, for both the process env and the preamble.
    let lockdown = match crate::engine::empty_gh_dir() {
        Ok(dir) => crate::engine::worker_env(&dir),
        Err(e) => return failed(format!("refusing to run {cmd}: {e}")),
    };
    // One pipe for both stdout and stderr, so the tail interleaves them in the
    // order they were written (as a terminal would show them).
    let (reader, writer) = match std::io::pipe() {
        Ok(p) => p,
        Err(e) => return failed(format!("failed to create output pipe: {e}")),
    };
    let writer_err = match writer.try_clone() {
        Ok(w) => w,
        Err(e) => return failed(format!("failed to create output pipe: {e}")),
    };
    let mut command = Command::new(shell);
    // The minimal worker env first; `env` and the lockdown go on top of it.
    crate::engine::apply_base_env(&mut command, env_pass);
    command
        .arg("-lc")
        .arg(CHECK_HANDOFF)
        .current_dir(cwd)
        .envs(env.iter().map(|(k, v)| (k, v)))
        .env(CHECK_SCRIPT_VAR, format!("{}\n{cmd}", lockdown_preamble(&lockdown)))
        // Null stdin: a command that prompts gets EOF and fails instead of hanging.
        .stdin(Stdio::null())
        .stdout(writer)
        .stderr(writer_err);
    // Checks run build scripts the worker wrote, so they get the worker's
    // credential lockdown. Applied after `env` so nothing passed in undoes it;
    // the preamble re-applies it after the login profile has run.
    crate::engine::apply_env(&mut command, &lockdown);
    // Own process group (pgid == its pid), as engine.rs does, so a timeout can
    // SIGKILL the shell and everything it started — not just the shell.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let spawned = command.spawn();
    // The Command still holds our copies of the pipe's write end; drop them so the
    // reader sees EOF once the child side closes.
    drop(command);
    let mut child = match spawned {
        Ok(c) => c,
        Err(e) => return failed(format!("failed to run {cmd}: {e}")),
    };

    let tail: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
    let signal: Arc<Mutex<(Vec<String>, usize)>> = Arc::new(Mutex::new((Vec::new(), 0)));
    let reader_thread = {
        let tail = tail.clone();
        let signal = signal.clone();
        std::thread::spawn(move || {
            // Byte lines + lossy decode: invalid UTF-8 in build output must not stop
            // the drain (a full, unread pipe would stall the build until timeout).
            let mut r = BufReader::new(reader);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match r.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let line = String::from_utf8_lossy(&buf).trim_end_matches(['\n', '\r']).to_string();
                        if crate::testids::is_signal_line(&line) {
                            let mut sg = signal.lock().unwrap_or_else(|e| e.into_inner());
                            // Progress lines have their own budget, so they
                            // can't crowd out the failure lines.
                            let progress = crate::testids::is_progress_line(&line);
                            if sg.0.len() < crate::testids::MAX_SIGNAL_LINES
                                && (!progress || sg.1 < crate::testids::MAX_PROGRESS_LINES)
                            {
                                if progress {
                                    sg.1 += 1;
                                }
                                sg.0.push(line.clone());
                            }
                        }
                        let mut t = tail.lock().unwrap_or_else(|e| e.into_inner());
                        t.push_back(line);
                        if t.len() > TAIL_LINES {
                            t.pop_front();
                        }
                    }
                }
            }
        })
    };

    let start = Instant::now();
    let mut timed_out = false;
    let mut cancelled = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if cancel.load(Ordering::SeqCst) || start.elapsed() >= timeout => {
                if cancel.load(Ordering::SeqCst) {
                    cancelled = true;
                } else {
                    timed_out = true;
                }
                #[cfg(unix)]
                {
                    let pid = child.id() as libc::pid_t;
                    unsafe { libc::killpg(pid, libc::SIGKILL); }
                }
                // Reap the leader (and the fallback path on non-unix).
                let _ = child.kill();
                break child.wait().ok();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(_) => {
                let _ = child.kill();
                break child.wait().ok();
            }
        }
    };

    let grace = Instant::now();
    while !reader_thread.is_finished() && grace.elapsed() < READER_GRACE {
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut lines = std::mem::take(&mut *tail.lock().unwrap_or_else(|e| e.into_inner()));
    if timed_out {
        // CheckResult has no timeout field, so record the limit in the tail where
        // the failure issue will quote it.
        lines.push_back(format!("mezkaa: timed out after {}s; process group killed", timeout.as_secs()));
        if lines.len() > TAIL_LINES {
            lines.pop_front();
        }
    }
    if cancelled {
        lines.push_back("mezkaa: cancelled by Stop; process group killed".to_string());
        if lines.len() > TAIL_LINES {
            lines.pop_front();
        }
    }
    let signal_lines = std::mem::take(&mut signal.lock().unwrap_or_else(|e| e.into_inner()).0);
    let exit_code = status.and_then(|s| s.code());
    CheckResult {
        cmd: cmd.to_string(),
        exit_code,
        ok: exit_code == Some(0) && !timed_out && !cancelled,
        timed_out,
        cancelled,
        tail: Vec::from(lines).join("\n"),
        signal_lines,
    }
}

/// Run `cmds` in order, stopping after the first failure (a cancelled command
/// is one). Emits `$ <cmd>` before each and a `✓` / `✗ exit <n>` /
/// `✗ timed out` / `✗ cancelled` verdict after.
pub fn run_all(
    cmds: &[String],
    cwd: &Path,
    env: &[(String, String)],
    env_pass: &[String],
    timeout: Duration,
    cancel: &AtomicBool,
    on_line: &mut dyn FnMut(&str),
) -> Vec<CheckResult> {
    let mut results = Vec::new();
    for cmd in cmds {
        on_line(&format!("$ {cmd}"));
        let r = run_command(cmd, cwd, env, env_pass, timeout, cancel);
        on_line(&if r.ok {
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
        });
        let ok = r.ok;
        results.push(r);
        if !ok {
            break;
        }
    }
    results
}

/// Copy each `rels` entry (file or directory, recursively) from `root` into the
/// same relative path under `wt`, creating parents. Entries are already validated
/// as relative and `..`-free by config.rs; a symlink can still point elsewhere, so
/// every source must canonicalize to a path under `root`. Every copied path
/// must then be git-ignored in `wt`: anything else would be committed with the
/// story and pushed. If one isn't, the copies are removed again and it's an
/// `Err` (as is a `git check-ignore` that can't answer).
pub fn copy_into_worktree(root: &Path, wt: &Path, rels: &[String]) -> Result<(), String> {
    let root_canon = root
        .canonicalize()
        .map_err(|e| format!("checks.copy: cannot resolve {}: {e}", root.display()))?;
    for rel in rels {
        let src = root.join(rel);
        if !src.exists() {
            return Err(format!("checks.copy: {rel} not found in {}", root.display()));
        }
        copy_entry(&root_canon, &src, &wt.join(rel), rel)?;
    }
    let ignored = |rel: &String| {
        crate::git::run_git(wt, &["check-ignore".into(), "-q".into(), "--".into(), rel.clone()]).is_ok()
    };
    if let Some(rel) = rels.iter().find(|rel| !ignored(rel)) {
        for r in rels {
            let dst = wt.join(r);
            let _ = if dst.is_dir() { std::fs::remove_dir_all(&dst) } else { std::fs::remove_file(&dst) };
        }
        return Err(format!(
            "copy path {rel} is not git-ignored; it would be committed and pushed — add it to .gitignore"
        ));
    }
    Ok(())
}

fn copy_entry(root_canon: &Path, src: &Path, dst: &Path, rel: &str) -> Result<(), String> {
    let err = |e: std::io::Error| format!("checks.copy: {rel}: {e}");
    let canon = src.canonicalize().map_err(err)?;
    if !canon.starts_with(root_canon) {
        return Err(format!(
            "checks.copy: {rel} resolves outside the component ({})",
            src.display()
        ));
    }
    if canon.is_dir() {
        std::fs::create_dir_all(dst).map_err(err)?;
        for entry in std::fs::read_dir(src).map_err(err)? {
            let entry = entry.map_err(err)?;
            let child = entry.path();
            // A symlink back to this directory or an ancestor would recurse forever.
            if entry.file_type().map_err(err)?.is_symlink() {
                let target = child.canonicalize().map_err(err)?;
                if target.is_dir() && canon.starts_with(&target) {
                    return Err(format!("checks.copy: {rel}: symlink loop at {}", child.display()));
                }
            }
            copy_entry(root_canon, &child, &dst.join(entry.file_name()), rel)?;
        }
    } else {
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent).map_err(err)?;
        }
        std::fs::copy(&canon, dst).map_err(err)?;
    }
    Ok(())
}

/// Env every check command gets: where the real component lives (for files that
/// must not be copied) and the worktree it is running in.
pub fn check_env(root: &Path, wt: &Path) -> Vec<(String, String)> {
    vec![
        ("MEZKAA_COMPONENT_ROOT".into(), root.display().to_string()),
        ("MEZKAA_WORKTREE".into(), wt.display().to_string()),
    ]
}

/// One issue per failed result, quoting its output tail, for the agent's retry.
pub fn failure_issues(results: &[CheckResult]) -> Vec<String> {
    results
        .iter()
        .filter(|r| !r.ok)
        .map(|r| {
            let why = if r.cancelled {
                "cancelled".to_string()
            } else if r.timed_out {
                "timed out".to_string()
            } else {
                match r.exit_code {
                    Some(n) => format!("exit {n}"),
                    None => "no exit code".to_string(),
                }
            };
            format!("check `{}` failed ({why}):\n{}", r.cmd, r.tail)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    static NO_CANCEL: AtomicBool = AtomicBool::new(false);

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mezkaa_checks_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn run_all_reports_exit_codes_env_and_stops_at_first_failure() {
        let d = tmp("all");
        let env = check_env(Path::new("/root/x"), &d);
        let mut lines = vec![];
        let r = run_all(
            &["echo \"$MEZKAA_COMPONENT_ROOT\" > env.txt".into(), "exit 3".into(), "touch never.txt".into()],
            &d, &env, &[], Duration::from_secs(20), &NO_CANCEL, &mut |l| lines.push(l.to_string()));
        assert_eq!(r.len(), 2);
        assert!(r[0].ok && !r[1].ok);
        assert_eq!(r[1].exit_code, Some(3));
        assert_eq!(std::fs::read_to_string(d.join("env.txt")).unwrap().trim(), "/root/x");
        assert!(!d.join("never.txt").exists());
        assert!(failure_issues(&r)[0].contains("check `exit 3` failed (exit 3)"));
    }

    #[test]
    fn run_command_times_out_and_kills_the_group() {
        let d = tmp("timeout");
        let t0 = std::time::Instant::now();
        let r = run_command("(sleep 30; touch late.txt) & sleep 30", &d, &[], &[], Duration::from_secs(1), &NO_CANCEL);
        assert!(r.timed_out && !r.ok);
        assert!(t0.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(300));
        assert!(!d.join("late.txt").exists(), "background child must die with the group");
    }

    #[test]
    fn each_components_checks_see_only_their_own_pass_vars() {
        std::env::set_var("MEZKAA_T13_CHK_A", "a-val");
        std::env::set_var("MEZKAA_T13_CHK_B", "b-val");
        let d = tmp("pass");
        let probe = "echo ${MEZKAA_T13_CHK_A-unset}:${MEZKAA_T13_CHK_B-unset} > out.txt";
        let out = |pass: &[String]| {
            let r = run_command(probe, &d, &[], pass, Duration::from_secs(20), &NO_CANCEL);
            assert!(r.ok, "{}", r.tail);
            std::fs::read_to_string(d.join("out.txt")).unwrap().trim().to_string()
        };
        assert_eq!(out(&["MEZKAA_T13_CHK_A".to_string()]), "a-val:unset");
        assert_eq!(out(&["MEZKAA_T13_CHK_B".to_string()]), "unset:b-val");
        assert_eq!(out(&[]), "unset:unset");
    }

    #[test]
    fn a_hard_stop_cancels_the_running_check_kills_its_group_and_runs_no_more() {
        let d = tmp("cancel");
        // Warm the once-per-process login PATH probe so it is not timed as part of the check.
        let _ = crate::engine::login_path();
        let cancel = Arc::new(AtomicBool::new(false));
        let setter = {
            let cancel = cancel.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(500));
                cancel.store(true, Ordering::SeqCst);
            })
        };
        let t0 = Instant::now();
        let mut lines = vec![];
        let r = run_all(&["echo $$ > pgid.txt; sleep 30".into(), "touch never.txt".into()],
            &d, &[], &[], Duration::from_secs(60), &cancel, &mut |l| lines.push(l.to_string()));
        setter.join().unwrap();
        assert!(t0.elapsed() < Duration::from_secs(3), "returned in {:?}", t0.elapsed());
        assert_eq!(r.len(), 1, "run_all stops after a cancelled command");
        assert!(r[0].cancelled && !r[0].ok && !r[0].timed_out);
        assert!(failure_issues(&r)[0].starts_with("check `echo $$ > pgid.txt; sleep 30` failed (cancelled)"));
        assert_eq!(lines.last().map(String::as_str), Some("✗ cancelled"));
        assert!(!d.join("never.txt").exists());
        let pgid: libc::pid_t = std::fs::read_to_string(d.join("pgid.txt")).unwrap().trim().parse().unwrap();
        let alive = unsafe { libc::killpg(pgid, 0) } == 0;
        assert!(!alive, "the check's process group is gone");
    }

    /// Checks run worker-written build files, so they get the worker lockdown.
    /// The credentials go in through `env` (applied before the lockdown, like an
    /// inherited variable) rather than the process env, which parallel tests share.
    #[test]
    fn run_command_runs_checks_without_git_or_github_credentials() {
        let d = tmp("creds");
        for args in [vec!["init", "-q"], vec!["config", "credential.helper", "store"]] {
            assert!(Command::new("git").args(&args).current_dir(&d).status().unwrap().success());
        }
        let env: Vec<(String, String)> = [
            ("GH_TOKEN", "gh-secret"),
            ("SSH_AUTH_SOCK", "/tmp/agent.sock"),
            ("GIT_CONFIG_PARAMETERS", "'credential.helper'='osxkeychain'"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let r = run_command(
            // Quoted so `t=[...]` is never a glob.
            "echo \"t=[$GH_TOKEN] s=[$SSH_AUTH_SOCK] last=[$(git config --get-all credential.helper | tail -n 1)]\"",
            &d, &env, &[], Duration::from_secs(20), &NO_CANCEL);
        assert!(r.ok, "{}", r.tail);
        assert!(r.tail.contains("t=[] s=[] last=[]"), "{}", r.tail);
    }

    /// The preamble wins over anything set earlier in the same shell (what a login
    /// profile does), with no profile involved: plain `sh -c`.
    #[test]
    fn lockdown_preamble_overrides_values_exported_earlier_in_the_script() {
        let mut env = crate::engine::worker_env(Path::new("/tmp/it's empty"));
        env.push(("MEZKAA_QUOTED", Some("a'b \"$HOME\" `x` \\".into())));
        let script = format!(
            "export GH_TOKEN=x SSH_AUTH_SOCK=/tmp/s GH_CONFIG_DIR=/tmp/real-gh\n{}\n\
             echo \"t=[$GH_TOKEN] s=[$SSH_AUTH_SOCK]\"; echo \"gh=[$GH_CONFIG_DIR]\"; echo \"q=[$MEZKAA_QUOTED]\"; \
             echo \"ssh=[$GIT_SSH_COMMAND]\"",
            lockdown_preamble(&env)
        );
        let out = Command::new("/bin/sh").arg("-c").arg(script).output().unwrap();
        assert!(out.status.success());
        let out = String::from_utf8_lossy(&out.stdout);
        assert!(out.contains("t=[] s=[]"), "{out}");
        assert!(out.contains("gh=[/tmp/it's empty]"), "{out}");
        assert!(out.contains("q=[a'b \"$HOME\" `x` \\]"), "values are passed literally: {out}");
        assert!(out.contains("ssh=[ssh -F /dev/null -o BatchMode=yes"), "{out}");
    }

    #[test]
    fn run_command_output_and_exit_status_pass_through_the_preamble() {
        let d = tmp("passthru");
        // `/bin/sh` as the login shell, and the user's real one.
        for shell in ["/bin/sh".to_string(), login_shell()] {
            let cmd = "echo \"shell=$0\"; echo out; echo err 1>&2; exit 7";
            let r = run_command_in(&shell, cmd, &d, &[], &[], Duration::from_secs(20), &NO_CANCEL);
            assert_eq!(r.exit_code, Some(7), "{shell}: {}", r.tail);
            assert!(!r.ok && !r.timed_out);
            assert!(r.tail.ends_with("shell=/bin/sh\nout\nerr"), "{shell}: POSIX sh runs the check: {}", r.tail);
            assert_eq!(r.cmd, cmd, "the result names the user's command");
            assert!(run_command_in(&shell, "true", &d, &[], &[], Duration::from_secs(20), &NO_CANCEL).ok);
        }
    }

    /// Whatever `$SHELL` is, the handoff passes a multi-line script to `/bin/sh`
    /// untouched, with its output and exit status.
    #[test]
    fn check_handoff_works_from_each_installed_shell() {
        for shell in ["/bin/sh", "/bin/bash", "/bin/zsh", "/bin/tcsh"] {
            if !Path::new(shell).exists() {
                continue;
            }
            let out = Command::new(shell)
                .arg("-c")
                .arg(CHECK_HANDOFF)
                .env(CHECK_SCRIPT_VAR, "echo \"a [x] $0 'q'\"\necho b; exit 4")
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(4), "{shell}: {}", String::from_utf8_lossy(&out.stderr));
            assert_eq!(String::from_utf8_lossy(&out.stdout), "a [x] /bin/sh 'q'\nb\n", "{shell}");
        }
    }

    /// A login profile that exports credentials loses to the preamble. bash reads
    /// `$HOME/.bash_profile`, and `HOME` goes in through `env`, so this machine's
    /// own profile is never involved.
    #[test]
    fn run_command_takes_back_credentials_a_login_profile_exports() {
        if !Path::new("/bin/bash").exists() {
            return;
        }
        let home = tmp("bashhome");
        std::fs::write(
            home.join(".bash_profile"),
            "export GH_TOKEN=x SSH_AUTH_SOCK=/tmp/s MEZKAA_PROFILE_RAN=1\n",
        )
        .unwrap();
        let env = vec![
            ("HOME".to_string(), home.display().to_string()),
            ("ENV".to_string(), home.join(".bash_profile").display().to_string()),
        ];
        let r = run_command_in(
            "/bin/bash",
            "echo \"p=[$MEZKAA_PROFILE_RAN] t=[$GH_TOKEN] s=[$SSH_AUTH_SOCK]\"",
            &home, &env, &[], Duration::from_secs(20), &NO_CANCEL);
        assert!(r.ok, "{}", r.tail);
        assert!(r.tail.contains("p=[1] t=[] s=[]"), "the profile ran, its credentials did not survive: {}", r.tail);
    }

    /// A login profile that clobbers the script variable makes the check fail,
    /// never pass without running anything.
    #[test]
    fn a_profile_that_clobbers_the_check_script_fails_the_check() {
        if !Path::new("/bin/bash").exists() {
            return;
        }
        let home = tmp("clobber");
        for profile in ["unset MEZKAA_CHECK_SCRIPT\n", "export MEZKAA_CHECK_SCRIPT=\n"] {
            std::fs::write(home.join(".bash_profile"), profile).unwrap();
            let env = vec![("HOME".to_string(), home.display().to_string())];
            let r = run_command_in("/bin/bash", "true", &home, &env, &[], Duration::from_secs(20), &NO_CANCEL);
            assert!(!r.ok, "{profile:?}: {}", r.tail);
            assert!(r.tail.contains("MEZKAA_CHECK_SCRIPT"), "{profile:?}: {}", r.tail);
        }
    }

    #[test]
    fn run_command_keeps_a_bounded_tail() {
        let d = tmp("tail");
        let r = run_command("i=0; while [ $i -lt 100000 ]; do echo line$i; i=$((i+1)); done; exit 1", &d, &[], &[], Duration::from_secs(60), &NO_CANCEL);
        assert_eq!(r.tail.lines().count(), TAIL_LINES);
        assert!(r.tail.ends_with("line99999"));
    }

    fn run_sh(cmd: &str) -> CheckResult {
        let d = tmp("sig");
        run_command(cmd, &d, &[], &[], Duration::from_secs(60), &NO_CANCEL)
    }

    fn lines_of(text: &str) -> Vec<String> {
        text.lines().map(String::from).collect()
    }

    #[test]
    fn failing_test_names_survive_a_long_noisy_output() {
        let r = run_sh("printf -- '--- FAIL: TestEarly (0.00s)\\n'; i=0; while [ $i -lt 100000 ]; do echo noise$i; i=$((i+1)); done; printf 'FAIL\\tm/p\\t1.0s\\n'; exit 1");
        let run = crate::testids::parse_go(&r.signal_lines, None);
        assert!(run.failures.iter().any(|f| f.id == "m/p.TestEarly"), "{:?}", run.failures);
        assert_eq!(r.tail.lines().count(), TAIL_LINES);
    }

    #[test]
    fn signal_lines_are_capped_at_max_signal_lines() {
        let r = run_sh("i=0; while [ $i -lt 6000 ]; do echo \"--- FAIL: TestN$i (0.00s)\"; i=$((i+1)); done; exit 1");
        assert_eq!(r.signal_lines.len(), crate::testids::MAX_SIGNAL_LINES);
        assert!(r.signal_lines[0].contains("TestN0 "));
    }

    #[test]
    fn pass_noise_cannot_push_a_late_failure_out_of_the_signal_lines() {
        let r = run_sh("i=0; while [ $i -lt 6000 ]; do echo \"--- PASS: TestP$i (0.00s)\"; i=$((i+1)); done; echo '--- FAIL: TestLate (0.00s)'; printf 'FAIL\\tm/p\\t1.0s\\n'; exit 1");
        let run = crate::testids::parse_go(&r.signal_lines, None);
        assert!(run.failures.iter().any(|f| f.id == "m/p.TestLate"), "{:?}", run.failures);
        assert!(run.tests_ran);
        assert!(r.signal_lines.len() <= crate::testids::MAX_SIGNAL_LINES);
    }

    #[test]
    fn every_line_the_parsers_use_survives_the_filter() {
        use crate::testids::*;
        let texts = [
            include_str!("../tests/fixtures/checks/go_red_prod_sql.txt"),
            include_str!("../tests/fixtures/checks/go_red_all.txt"),
            include_str!("../tests/fixtures/checks/go_build_failed.txt"),
            include_str!("../tests/fixtures/checks/go_subtests.txt"),
            include_str!("../tests/fixtures/checks/cargo_failed.txt"),
            include_str!("../tests/fixtures/checks/gradle_test_failed.txt"),
            include_str!("../tests/fixtures/checks/gradle_compile_failed.txt"),
            include_str!("../tests/fixtures/checks/gradle_bad_java_home.txt"),
        ];
        for t in texts {
            let full = lines_of(t);
            let kept: Vec<String> = full.iter().filter(|l| is_signal_line(l)).cloned().collect();
            assert_eq!(parse_go(&full, None), parse_go(&kept, None));
            assert_eq!(parse_go(&full, Some("lumen-admin")), parse_go(&kept, Some("lumen-admin")));
            assert_eq!(parse_cargo(&full), parse_cargo(&kept));
            assert_eq!(parse_gradle_console(&full), parse_gradle_console(&kept));
        }
    }

    #[test]
    fn exit_127_is_cant_run_with_the_path_hint() {
        let r = run_sh("definitely-not-a-tool-xyz");
        assert_eq!(r.exit_code, Some(127));
        let c = cant_run(&r).expect("cant run");
        assert!(c.why.starts_with("command not found or not executable: "), "{}", c.why);
        assert_eq!(c.hint, "Install the missing tool or put it on the login shell PATH, then press ▶");
    }

    fn result(exit: Option<i32>, tail: &str) -> CheckResult {
        CheckResult {
            cmd: "x".into(),
            exit_code: exit,
            ok: exit == Some(0),
            timed_out: false,
            cancelled: false,
            tail: tail.into(),
            signal_lines: vec![],
        }
    }

    #[test]
    fn bad_java_home_fixture_is_cant_run_with_the_java_hint() {
        let text = include_str!("../tests/fixtures/checks/gradle_bad_java_home.txt");
        let c = cant_run(&result(Some(1), text)).expect("cant run");
        assert_eq!(c.why, "ERROR: JAVA_HOME is set to an invalid directory: /nonexistent");
        assert_eq!(c.hint, "Install a Java runtime or fix `JAVA_HOME`, then press ▶");
    }

    #[test]
    fn gradle_start_failure_and_spawn_failure_are_cant_run() {
        let g = cant_run(&result(Some(1), "a\n  Unable to start the daemon process.  \nb")).unwrap();
        assert_eq!(g.why, "Unable to start the daemon process.");
        assert_eq!(g.hint, "Fix the Gradle/Java setup on this machine, then press ▶");
        let s = cant_run(&result(None, "failed to run x: boom\nmore")).unwrap();
        assert_eq!(s.why, "failed to run x: boom");
        assert_eq!(s.hint, "Check that your login shell starts cleanly, then press ▶");
    }

    #[test]
    fn an_ordinary_test_failure_is_not_cant_run() {
        assert_eq!(cant_run(&result(Some(1), "--- FAIL: TestX (0.00s)\nFAIL")), None);
        assert_eq!(cant_run(&result(Some(0), "ok")), None);
    }

    #[test]
    fn a_passing_run_that_quotes_a_cant_run_phrase_is_not_cant_run() {
        // Minor #18: the phrases only mean "can't run" on a failed run.
        let java = include_str!("../tests/fixtures/checks/gradle_bad_java_home.txt");
        assert_eq!(cant_run(&result(Some(0), java)), None);
        assert_eq!(cant_run(&result(Some(0), "a\n  Unable to start the daemon process.  \nb")), None);
        assert_eq!(cant_run(&result(Some(0), "--- PASS: TestGradleCouldNotStart: Gradle could not start your build (0.00s)")), None);
    }

    #[test]
    fn a_timeout_is_not_classified_by_cant_run() {
        let mut r = result(None, "mezkaa: timed out after 1s; process group killed");
        r.timed_out = true;
        assert_eq!(cant_run(&r), None);
        let mut r = result(None, "mezkaa: cancelled by Stop; process group killed");
        r.cancelled = true;
        assert_eq!(cant_run(&r), None);
    }

    #[test]
    fn copy_into_worktree_copies_files_and_dirs_and_reports_missing() {
        let root = tmp("croot");
        let wt = tmp("cwt");
        assert!(Command::new("git").args(["init", "-q"]).current_dir(&wt).status().unwrap().success());
        std::fs::write(wt.join(".gitignore"), "local.properties\nconf/\n").unwrap();
        std::fs::write(root.join("local.properties"), "sdk.dir=/x\n").unwrap();
        std::fs::create_dir_all(root.join("conf/sub")).unwrap();
        std::fs::write(root.join("conf/sub/a.env"), "A=1\n").unwrap();
        copy_into_worktree(&root, &wt, &["local.properties".into(), "conf".into()]).unwrap();
        assert_eq!(std::fs::read_to_string(wt.join("local.properties")).unwrap(), "sdk.dir=/x\n");
        assert!(wt.join("conf/sub/a.env").exists());
        assert!(copy_into_worktree(&root, &wt, &["nope.txt".into()]).unwrap_err().contains("nope.txt"));
    }

    #[test]
    fn copy_into_worktree_refuses_a_path_that_is_not_git_ignored_and_removes_the_copies() {
        let root = tmp("ciroot");
        let wt = tmp("ciwt");
        assert!(Command::new("git").args(["init", "-q"]).current_dir(&wt).status().unwrap().success());
        std::fs::write(wt.join(".gitignore"), "local.properties\n").unwrap();
        std::fs::write(root.join("local.properties"), "sdk.dir=/x\n").unwrap();
        std::fs::create_dir_all(root.join("secrets")).unwrap();
        std::fs::write(root.join("secrets/key.json"), "{}\n").unwrap();
        let e = copy_into_worktree(&root, &wt, &["local.properties".into(), "secrets".into()]).unwrap_err();
        assert_eq!(e, "copy path secrets is not git-ignored; it would be committed and pushed — add it to .gitignore");
        assert!(!wt.join("secrets").exists() && !wt.join("local.properties").exists(), "copies removed");
        // Outside a repo `git check-ignore` can't answer: refused, not assumed ignored.
        let plain = tmp("ciplain");
        assert!(copy_into_worktree(&root, &plain, &["local.properties".into()]).is_err());
        assert!(!plain.join("local.properties").exists());
    }

    #[cfg(unix)]
    #[test]
    fn copy_into_worktree_rejects_symlinks_that_escape_the_component() {
        let root = tmp("sroot");
        let wt = tmp("swt");
        let outside = tmp("soutside");
        std::fs::write(outside.join("secret.txt"), "s3cret\n").unwrap();
        std::os::unix::fs::symlink(outside.join("secret.txt"), root.join("leak.txt")).unwrap();
        std::fs::create_dir_all(root.join("conf")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("conf/out")).unwrap();
        let e = copy_into_worktree(&root, &wt, &["leak.txt".into()]).unwrap_err();
        assert!(e.contains("leak.txt") && e.contains("outside"), "{e}");
        assert!(!wt.join("leak.txt").exists());
        let e = copy_into_worktree(&root, &wt, &["conf".into()]).unwrap_err();
        assert!(e.contains("outside"), "{e}");
        assert!(!wt.join("conf/out/secret.txt").exists());
    }
}
