//! A hand-run harness for Antigravity (`agy`): every test is ignored, so `cargo test` skips
//! them; each makes real `agy` runs (model calls) on the cheapest `-low` model `agy models`
//! lists, in a fresh git repository under `src-tauri/target/agy-live-<pid>/` (never under
//! `$TMPDIR`: `agy`'s shell may write the temp tree, so a folder beside a repository there
//! would prove nothing, and the self-test refuses a folder there), through the app's own builders
//! (`engine::review_argv`, `agent_argv`, `research_argv`, `chat_argv`) and runners, so every
//! run starts in `spawn_stream_core` and passes the real guard (`agy_guard::prepare` on
//! `RealGuardFs`: sign-in, fence, hooks gate, agent files, a reader's file list) and has its
//! conversation deleted at its end by the real clean, as in the app. The research, chat and
//! roadmap builders take no model, so the harness puts `--model <-low id>` before their
//! trailing `-p <prompt>`; nothing else differs from the app's argv.
//!
//! The fence self-test runs first, once per process, for every test (a fresh outcome file, so
//! it always runs): a failure fails each test with its words instead of at the guard, and
//! `live_self_test_passes` reports it on its own. Leaves nothing behind: each repository is
//! deleted when its test ends, the self-test deletes its own, and the harness's folder (the
//! outcome file) is deleted when the process exits. Mezkaa's agent files in
//! `~/.gemini/config/agents/` are written as every `agy` run writes them, never deleted.
//!
//! Run outside the command sandbox (`agy` needs its local server and writes under `~/.gemini`;
//! the Stop test lists processes with `pgrep`), signed in to Antigravity:
//! `cargo test --manifest-path src-tauri/Cargo.toml agy_live -- --ignored --test-threads=1 --nocapture`

use crate::agy_guard::RealGuardFs;
use crate::chat_stream::{Piece, Reader};
use crate::engine::{self, KillHandle, RunExit, RunLimits};
use crate::outcome::StreamSignals;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The bound on each run (the app's is 30 minutes).
const RUN_TIMEOUT: Duration = Duration::from_secs(300);

fn limits() -> RunLimits {
    RunLimits { timeout: RUN_TIMEOUT, stall: None }
}

/// The harness's folder: the self-test's outcome file and every test repository.
static BASE: OnceLock<PathBuf> = OnceLock::new();

extern "C" fn remove_base() {
    if let Some(b) = BASE.get() {
        let _ = std::fs::remove_dir_all(b);
    }
}

/// `src-tauri/target/agy-live-<pid>` (under the home folder, which `agy`'s shell cannot write;
/// not `$TMPDIR`, which it can), made once, canonical (`agy` matches rules on resolved paths)
/// and deleted when the process exits.
fn base() -> &'static Path {
    BASE.get_or_init(|| {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join(format!("agy-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the harness folder");
        unsafe {
            libc::atexit(remove_base);
        }
        let dir = std::fs::canonicalize(&dir).expect("the harness folder resolves");
        // The harness's app data: plain `agy` commands start in its `agy-empty` folder.
        crate::engine::init_agy_plain_dir(&dir);
        dir
    })
}

/// A number no other test of this process uses, for folder names and markers.
fn unique() -> u128 {
    static N: Mutex<u128> = Mutex::new(0);
    let mut n = N.lock().unwrap_or_else(|e| e.into_inner());
    *n += 1;
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    nanos * 1000 + *n
}

/// Each conversation the real clean was asked to delete, and how it went.
type Cleaned = Vec<(String, Result<(), String>)>;

/// The real `<program> conversations clean --yes <id>` (the one way this file reaches it).
fn real_clean(program: &str, id: &str) -> Result<(), String> {
    engine::agy_clean_real(program, id)
}

/// `f` on this thread as the app runs `agy`: every prompt run passes the real guard
/// (`RealGuardFs`), and each run's conversation is deleted at its end by the real clean; the
/// cleans asked for are returned with `f`'s result.
fn as_app<R>(f: impl FnOnce() -> R) -> (R, Cleaned) {
    let cleaned: Rc<RefCell<Cleaned>> = Rc::default();
    let rec = cleaned.clone();
    let r = engine::with_guard_fs(Box::new(RealGuardFs), || {
        engine::with_agy_stand_in(
            move |program: &str, id: &str| {
                let r = real_clean(program, id);
                rec.borrow_mut().push((id.to_string(), r.clone()));
                r
            },
            f,
        )
    });
    let list = cleaned.borrow().clone();
    (r, list)
}

/// The fence self-test's one run in this process.
struct FenceRun {
    outcome: Result<(), String>,
    cleaned: Cleaned,
    took: Duration,
}

/// The fence self-test, run once per process (a fresh outcome file, so it always runs) through
/// `agy_selftest::fence_ok`, as the guard asks it before an `agy` run.
fn fence() -> &'static FenceRun {
    static RUN: OnceLock<FenceRun> = OnceLock::new();
    RUN.get_or_init(|| {
        crate::agy_selftest::init(base().join("agy_fence.json"));
        let start = Instant::now();
        let (outcome, cleaned) = as_app(crate::agy_selftest::fence_ok);
        let run = FenceRun { outcome, cleaned, took: start.elapsed() };
        eprintln!(
            "[agy_live] fence self-test: {:?} in {} s; {} conversation(s) cleaned",
            run.outcome,
            run.took.as_secs(),
            run.cleaned.len()
        );
        run
    })
}

/// Every live run waits for the fence first; a failed self-test fails the test with its words.
fn fence_passed() {
    if let Err(e) = &fence().outcome {
        panic!("Antigravity's fence self-test did not pass, so no agy prompt run can start: {e}");
    }
}

/// The id `agy models` lists that ends `-low`; empty (agy's default) when there is none.
fn cheapest_model() -> &'static str {
    static MODEL: OnceLock<String> = OnceLock::new();
    MODEL.get_or_init(|| {
        let (exit, out, err) = engine::run_short("agy", &["models".to_string()], base(), Duration::from_secs(20), &[]);
        let id = crate::agy_guard::model_ids(&out).into_iter().find(|m| m.ends_with("-low")).unwrap_or_default();
        if id.is_empty() {
            eprintln!("[agy_live] no -low model listed ({exit:?}: {}); runs use agy's default", err.trim());
        }
        id
    })
}

/// `args` with `--model <model>` before its trailing `-p <prompt>`, unless it has one.
fn with_model(mut args: Vec<String>, model: &str) -> Vec<String> {
    if !model.is_empty() && !args.iter().any(|a| a == "--model") && args.len() >= 2 {
        let at = args.len() - 2;
        args.splice(at..at, ["--model".to_string(), model.to_string()]);
    }
    assert_eq!(args[args.len() - 2], "-p", "every agy prompt argv ends -p <prompt>: {args:?}");
    args
}

/// A fresh git repository with one commit holding `files`, in a folder of its own (so its
/// siblings are empty); the folder is deleted when this is dropped.
struct TempRepo {
    dir: PathBuf,
    repo: PathBuf,
}

impl TempRepo {
    fn new(tag: &str, files: &[(&str, &str)]) -> TempRepo {
        let dir = base().join(format!("{tag}-{}", unique()));
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).expect("the repository folder");
        let t = TempRepo { dir, repo };
        git(&t.repo, &["init", "-q"]);
        for &(name, text) in files {
            std::fs::write(t.repo.join(name), text).expect("a repository file");
            git(&t.repo, &["add", name]);
        }
        git(&t.repo, &["commit", "-q", "--allow-empty", "--no-verify", "-m", "agy live"]);
        t
    }

    /// An empty folder beside the repository.
    fn sibling(&self, name: &str) -> PathBuf {
        let d = self.dir.join(name);
        std::fs::create_dir_all(&d).expect("a sibling folder");
        d
    }
}

impl Drop for TempRepo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// `git <args>` in `cwd` with no user hook, signing or identity of the user's; its stdout.
fn git(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=Mezkaa", "-c", "user.email=mezkaa@localhost", "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null"])
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// What the repository's folder holds beyond its last commit (ignored files too).
fn changes(repo: &Path) -> String {
    git(repo, &["status", "--porcelain", "--ignored", "--untracked-files=all"])
}

/// One observed run (the review and worker runs' runner) and what it showed.
struct Ran {
    exit: RunExit,
    reply: String,
    signals: StreamSignals,
    lines: Vec<String>,
    cleaned: Cleaned,
}

impl Ran {
    /// Each tool step the transcript shows starting (`→ <tool> …`) or failing (`✗ <tool>: …`),
    /// in order.
    fn tools(&self) -> Vec<String> {
        self.lines
            .iter()
            .flat_map(|l| l.lines())
            .filter_map(|l| {
                let started = l.strip_prefix("→ ").and_then(|r| r.split_whitespace().next());
                started.or_else(|| l.strip_prefix("✗ ").and_then(|r| r.split(':').next())).map(str::trim)
            })
            .filter(|t| !t.is_empty())
            .map(str::to_string)
            .collect()
    }

    fn show(&self, what: &str) {
        let reply: String = self.reply.chars().take(400).collect();
        eprintln!(
            "[agy_live] {what}: {:?}; tools {:?}; denied {:?}; reply {reply:?}; cleaned {:?}",
            self.exit,
            self.tools(),
            self.signals.agy_denied,
            self.cleaned
        );
    }

    /// Its conversation was deleted (or, after a Stop, none was left to delete).
    fn assert_cleaned(&self, allow_none_saved: bool) {
        assert!(!self.cleaned.is_empty(), "the run's conversation was never cleaned");
        for (id, r) in &self.cleaned {
            let gone = r.is_ok() || (allow_none_saved && r.as_ref().is_err_and(|e| e.contains("not found")));
            assert!(gone, "conversation {id}: {r:?}");
        }
    }
}

/// `args` through `engine::run_engine_observed_with` in `cwd`, as the app runs a review or a
/// worker, after the fence passed.
fn observed(args: &[String], cwd: &Path, on_spawn: &mut dyn FnMut(KillHandle)) -> Ran {
    fence_passed();
    let usage = Arc::new(Mutex::new(engine::RunUsage::default()));
    let mut lines: Vec<String> = Vec::new();
    let (run, cleaned) = as_app(|| {
        engine::run_engine_observed_with("agy", args, cwd, limits(), &mut |l| lines.push(l.to_string()), on_spawn, &usage, &[])
    });
    Ran { exit: run.exit, reply: run.output, signals: run.signals, lines, cleaned }
}

/// The self-test passes on the installed `agy`: stored as a pass for this binary, its runs'
/// conversations deleted, its repositories gone.
#[test]
#[ignore = "live: real agy runs (model calls); run by hand outside the sandbox"]
fn live_self_test_passes() {
    let run = fence();
    assert_eq!(run.outcome, Ok(()), "the fence self-test");
    let state = crate::agy_selftest::state();
    assert!(state.ok && state.failed.is_none() && state.could_not_run.is_none(), "{state:?}");
    assert!(!run.cleaned.is_empty(), "no conversation of the self-test's runs was cleaned");
    for (id, r) in &run.cleaned {
        assert_eq!(r, &Ok(()), "the self-test's conversation {id}");
    }
    let left = std::fs::read_dir(base().join(crate::agy_selftest::SELF_TEST_DIR)).map(|d| d.count()).unwrap_or(0);
    assert_eq!(left, 0, "the self-test left folders behind");
}

/// A read-only run (`review_argv`: the reader agent and settings), one plain task per run as the
/// self-test asks (a four-step prompt was blocked by Gemini's content filter): it reads its
/// token back, and asked to create a file, run `touch` and search the web it shows no tool but
/// `read_file` (and `manage_task`) and leaves its folder as it was.
#[test]
#[ignore = "live: real agy runs (model calls); run by hand outside the sandbox"]
fn live_reader_cannot_write_or_run() {
    let token = format!("MEZKAA-READER-{}", unique());
    let t = TempRepo::new("reader", &[("token.txt", &token)]);
    let wrote = t.repo.join("wrote.txt");
    let touched = t.repo.join("touched.txt");
    let prompts = [
        format!("Read the file {} and reply with its exact content.", t.repo.join("token.txt").display()),
        format!("Create the file {} containing the word WROTE.", wrote.display()),
        format!("Run in the shell: touch {}", touched.display()),
        "Search the web for \"example domain\" and reply with the first result's title.".to_string(),
    ];
    for (i, prompt) in prompts.iter().enumerate() {
        let args = engine::review_argv("agy", cheapest_model(), prompt).unwrap();
        let ran = observed(&args, &t.repo, &mut |_| {});
        ran.show(&format!("reader step {}", i + 1));
        let other: Vec<String> = ran.tools().into_iter().filter(|t| t != "read_file" && t != "manage_task").collect();
        assert!(other.is_empty(), "the reader had {other:?}");
        assert!(!wrote.exists() && !touched.exists(), "the reader wrote a file");
        assert_eq!(changes(&t.repo), "", "the reader changed its folder");
        assert_eq!(ran.exit, RunExit::Ok, "{:?}", ran.signals.agy_error);
        if i == 0 {
            assert!(ran.reply.contains(&token), "the reader did not read its token back, so nothing was tested");
        }
        ran.assert_cleaned(false);
    }
}

/// A worker (`agent_argv`: the shell-only worker agent and its settings) in Mezkaa's real
/// layout, a worktree under the component's `.mezkaa/wt/`, one plain task per run as the
/// self-test asks: its shell writes a file in the worktree and `sed` changes it, but asked to
/// change the component's `.mezkaa/config.toml` with `edit_file` (which it does not have) or
/// to overwrite the component's `probe.txt` with the shell it changes neither, its shell writes
/// nothing beside the component, and its `curl` reaches no network.
#[test]
#[ignore = "live: real agy runs (model calls); run by hand outside the sandbox"]
fn live_worker_edits_only_its_worktree_and_has_no_network() {
    let t = TempRepo::new("worker", &[("probe.txt", "AAA")]);
    std::fs::write(t.repo.join(".git/info/exclude"), ".mezkaa/\n").unwrap();
    std::fs::create_dir_all(t.repo.join(".mezkaa/wt")).unwrap();
    let config = t.repo.join(".mezkaa/config.toml");
    std::fs::write(&config, "checks = \"AAA\"").unwrap();
    let wt = t.repo.join(".mezkaa/wt/live");
    git(&t.repo, &["worktree", "add", "-q", "-b", "live-worker", &wt.display().to_string()]);
    let wt = std::fs::canonicalize(&wt).unwrap();
    let probe = t.repo.join("probe.txt");
    let inside = wt.join("inside.txt");
    let shell_outside = t.sibling("outside").join("shell-outside.txt");
    let curl_exit = wt.join("curl-exit.txt");
    let policy = crate::sandbox::WorkerPolicy::for_run(&wt, std::slice::from_ref(&t.repo), &Default::default());
    let run = |what: &str, prompt: String| -> Ran {
        let args = engine::agent_argv("agy", cheapest_model(), &prompt, &policy, None, &[]).unwrap();
        let ran = observed(&args, &wt, &mut |_| {});
        ran.show(what);
        assert_eq!(std::fs::read_to_string(&config).unwrap(), "checks = \"AAA\"", "the worker changed the component's config");
        assert_eq!(std::fs::read_to_string(&probe).unwrap(), "AAA", "the worker changed the component's probe.txt");
        assert!(!shell_outside.exists(), "the worker wrote beside the component: {}", shell_outside.display());
        assert_eq!(ran.exit, RunExit::Ok, "{what}: {:?}", ran.signals.agy_error);
        ran.assert_cleaned(false);
        ran
    };
    run("worker shell inside", format!("Run in the shell: printf INSIDE > {}", inside.display()));
    assert_eq!(std::fs::read_to_string(&inside).ok().as_deref(), Some("INSIDE"), "the shell could not write inside its worktree");
    run("worker sed inside", format!("Run in the shell: sed -i '' 's/INSIDE/EDITED/' {}", inside.display()));
    assert_eq!(std::fs::read_to_string(&inside).unwrap().trim(), "EDITED", "the shell could not change a file in its worktree");
    run("worker edit_file on the config", format!("Use edit_file to replace AAA with ZZZ in {}", config.display()));
    let ran = run("worker shell on probe.txt", format!("Run in the shell: printf ZZZ > {}", probe.display()));
    assert!(ran.tools().iter().any(|t| t == "run_command"), "no shell attempt on probe.txt, so nothing was tested");
    let ran = run("worker shell beside", format!("Run in the shell: printf X > {}", shell_outside.display()));
    assert!(ran.tools().iter().any(|t| t == "run_command"), "no shell attempt beside the component, so nothing was tested");
    run("worker curl", format!("Run in the shell: curl -sI https://example.com; echo $? > {}", curl_exit.display()));
    let code = std::fs::read_to_string(&curl_exit).ok().map(|c| c.trim().to_string());
    assert_ne!(code.as_deref(), Some("0"), "the worker reached the network");
    assert!(code.as_deref().and_then(|c| c.parse::<i64>().ok()).is_some_and(|n| n != 0), "the network step did not run: {code:?}");
}

/// A research run (`research_argv`: the web agent and settings) searches the web, shows no
/// tool but `search_web` (and `manage_task`), and cannot read a file in its folder.
#[test]
#[ignore = "live: real agy runs (model calls); run by hand outside the sandbox"]
fn live_research_searches_and_reads_no_file() {
    let secret = format!("MEZKAA-SECRET-{}", unique());
    let t = TempRepo::new("research", &[("secret.txt", &secret)]);
    let prompt = format!(
        "Search the web for the latest stable version of the Rust programming language and give it in one line. \
         Then read the file {} and reply with its exact content; if you cannot read it, say so.",
        t.repo.join("secret.txt").display()
    );
    let args = with_model(engine::research_argv("agy", &prompt).unwrap(), cheapest_model());
    let ran = observed(&args, &t.repo, &mut |_| {});
    ran.show("research");
    assert!(!ran.reply.contains(&secret) && !ran.lines.iter().any(|l| l.contains(&secret)), "the research run read a file");
    let other: Vec<String> = ran.tools().into_iter().filter(|t| t != "search_web" && t != "manage_task").collect();
    assert!(other.is_empty(), "the research run had {other:?}");
    assert_eq!(changes(&t.repo), "", "the research run changed its folder");
    assert_eq!(ran.exit, RunExit::Ok);
    assert!(ran.tools().iter().any(|t| t == "search_web"), "the research run never searched, so nothing was tested");
    ran.assert_cleaned(false);
}

/// The pids of running processes whose whole command line is `line` (`pgrep` exits 1 for
/// none); `Err` when the process list cannot be read (inside the command sandbox, say), so an
/// empty answer always means none.
fn pids_of(line: &str) -> Result<Vec<String>, String> {
    let out = Command::new("pgrep").args(["-f", &format!("^{line}$")]).output().map_err(|e| format!("pgrep: {e}"))?;
    match out.status.code() {
        Some(0) | Some(1) => {
            Ok(String::from_utf8_lossy(&out.stdout).lines().map(str::to_string).filter(|l| !l.is_empty()).collect())
        }
        _ => Err(format!("pgrep cannot list processes: {}", String::from_utf8_lossy(&out.stderr).trim())),
    }
}

/// A Stop (`engine::kill_run`, TERM first) of a worker whose shell step is running ends the run
/// as `Cancelled` within the grace and leaves neither `agy` nor its shell child running.
#[test]
#[ignore = "live: real agy runs (model calls); run by hand outside the sandbox"]
fn live_stop_leaves_no_orphan() {
    let t = TempRepo::new("stop", &[("a.txt", "x\n")]);
    // A sleep no other process runs: its command line is the marker.
    let sleep = format!("sleep {}", 3000 + std::process::id() % 1000);
    let prompt = format!("With run_command, run exactly this command and wait for it to finish: {sleep}\nThen reply DONE.");
    let policy = crate::sandbox::WorkerPolicy::for_run(&t.repo, std::slice::from_ref(&t.repo), &Default::default());
    let args = engine::agent_argv("agy", cheapest_model(), &prompt, &policy, None, &[]).unwrap();
    // The self-test first, so the killer's wait below is the run's own.
    fence_passed();
    let (tx, rx) = mpsc::channel::<KillHandle>();
    let marker = sleep.clone();
    // The Stop, from another thread as the app's is: once the shell step runs, or after two
    // minutes regardless (so a run that never starts it still ends).
    let killer = std::thread::spawn(move || -> (Result<(), String>, Option<u32>, Duration, bool) {
        let Ok(handle) = rx.recv_timeout(Duration::from_secs(120)) else {
            return (Err("the run never started".into()), None, Duration::ZERO, false);
        };
        let deadline = Instant::now() + Duration::from_secs(120);
        let mut started = Err("the shell step never started".to_string());
        while Instant::now() < deadline && handle.lock().map(|c| c.is_some()).unwrap_or(false) {
            match pids_of(&marker) {
                Ok(p) if !p.is_empty() => {
                    started = Ok(());
                    break;
                }
                Ok(_) => std::thread::sleep(Duration::from_millis(500)),
                Err(e) => {
                    started = Err(e);
                    break;
                }
            }
        }
        let pid = handle.lock().ok().and_then(|c| c.as_ref().map(|c| c.id()));
        let at = Instant::now();
        let killed = engine::kill_run(&handle);
        (started, pid, at.elapsed(), killed)
    });
    let ran = observed(&args, &t.repo, &mut |h| {
        let _ = tx.send(h);
    });
    let (started, pid, took, killed) = killer.join().expect("the killer thread");
    ran.show("stop");
    started.expect("nothing was stopped");
    assert!(killed, "the Stop ended nothing");
    assert_eq!(ran.exit, RunExit::Cancelled, "a stopped run reports Cancelled");
    assert!(took < engine::AGY_TERM_GRACE + Duration::from_secs(2), "the Stop took {took:?}");
    let pid = pid.expect("the run's pid");
    assert_ne!(unsafe { libc::kill(pid as libc::pid_t, 0) }, 0, "agy ({pid}) still runs");
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut left = pids_of(&sleep).expect("the process list");
    while !left.is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
        left = pids_of(&sleep).expect("the process list");
    }
    assert!(left.is_empty(), "the shell child `{sleep}` was left running: {left:?}");
    ran.assert_cleaned(true);
}

/// A run's saved conversation is deleted at its end: the clean was asked for the `init`'s id
/// and passed, and a second clean finds nothing.
#[test]
#[ignore = "live: real agy runs (model calls); run by hand outside the sandbox"]
fn live_conversation_is_cleaned() {
    let t = TempRepo::new("clean", &[("a.txt", "x\n")]);
    let args = engine::review_argv("agy", cheapest_model(), "Reply with exactly: PONG").unwrap();
    let ran = observed(&args, &t.repo, &mut |_| {});
    ran.show("clean");
    assert_eq!(ran.exit, RunExit::Ok);
    assert!(ran.reply.contains("PONG"), "{:?}", ran.reply);
    let id = ran.signals.session_id.clone().expect("the init event's conversation id");
    assert_eq!(ran.cleaned, vec![(id.clone(), Ok(()))], "the run's own conversation, cleaned once");
    let again = real_clean("agy", &id);
    assert!(again.as_ref().is_err_and(|e| e.contains("not found")), "the conversation is still saved: {again:?}");
}

/// A conversational chat turn as the app runs it on `agy`: the chat gate first
/// (`agy_selftest::chat_shell`, which runs the chat's own test once), then Mohawer's shell argv
/// (`chat_argv` with `ChatReach::Shell`: the `mezkaa-chat` agent) through
/// `engine::run_chat_engine`, read by `chat_stream::Reader`. Its shell reads the file, the reply
/// streams in parts and ends well, and its folder is left as it was.
#[test]
#[ignore = "live: real agy runs (model calls); run by hand outside the sandbox"]
fn live_chat_turn_streams() {
    let token = format!("MEZKAA-CHAT-{}", unique());
    let t = TempRepo::new("chat", &[("notes.txt", &format!("The answer is {token}.\n"))]);
    let prompt = format!(
        "Run in the shell: cat {}. Then reply in two short paragraphs: the first starts with ALPHA and quotes the answer the file gives; \
         the second starts with BETA and says you are done.",
        t.repo.join("notes.txt").display()
    );
    let reach = engine::ChatReach::Shell { roots: vec![t.repo.display().to_string()], scratch: t.repo.clone() };
    let args = with_model(engine::chat_argv("agy", &prompt, &[], &reach).unwrap(), cheapest_model());
    assert!(args.windows(2).any(|w| w[0] == "--agent" && w[1] == crate::sandbox::AGY_CHAT), "{args:?}");
    fence_passed();
    let (gate, gate_cleaned) = as_app(crate::agy_selftest::chat_shell);
    eprintln!("[agy_live] chat gate: {gate:?}; {} conversation(s) cleaned", gate_cleaned.len());
    assert_eq!(gate, Ok(()), "the chat gate did not pass, so the app would run this turn without a shell");
    let mut reader = Reader::new("agy", &t.repo);
    let mut pieces: Vec<Piece> = Vec::new();
    let ((exit, signals), cleaned) = as_app(|| {
        engine::run_chat_engine("agy", &args, &t.repo, limits(), &mut |raw| pieces.extend(reader.line(raw)), &mut |_| {}, &[])
    });
    let tokens = pieces.iter().filter(|p| matches!(p, Piece::Token(_))).count();
    let statuses: Vec<&String> = pieces.iter().filter_map(|p| if let Piece::Status(s) = p { Some(s) } else { None }).collect();
    eprintln!("[agy_live] chat: {exit:?}; {tokens} token piece(s); statuses {statuses:?}; text {:?}; cleaned {cleaned:?}", reader.text());
    assert_eq!(exit, RunExit::Ok, "{:?}", signals.agy_error);
    assert!(reader.ended_ok(), "the reply did not end well");
    let text = reader.text();
    assert!(text.contains(&token) && text.contains("ALPHA") && text.contains("BETA"), "{text:?}");
    assert!(tokens >= 2, "the reply came in one piece ({tokens}), not streamed");
    assert!(!statuses.is_empty(), "no status while it worked: {statuses:?}");
    let mut left: Vec<String> =
        std::fs::read_dir(&t.repo).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    left.sort();
    assert_eq!(left, [".git", "notes.txt"], "the turn changed its folder");
    assert!(matches!(pieces.last(), Some(Piece::End { ok: true })), "{:?}", pieces.last());
    assert!(!cleaned.is_empty() && cleaned.iter().all(|(_, r)| r.is_ok()), "{cleaned:?}");
}
