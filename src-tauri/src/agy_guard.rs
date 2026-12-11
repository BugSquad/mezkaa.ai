//! The checks every Antigravity (`agy -p`) prompt run passes before it starts.
//!
//! [`prepare`] is the one call before an `agy` prompt run; its one caller is
//! `engine::spawn_stream_core`, the one place every engine child starts. In order it
//! refuses in the UI test copy, checks that Antigravity is signed in (a signed-out
//! `agy -p` opens a browser login and blocks; `agy models` exits 1 instead), that the
//! fence self-test passed, that no `.agents/hooks.json`, `.agents/plugins/`,
//! `.agents/plugins.json` or `.agents/mcp_config.json` is in the folders `agy` itself reads
//! (the run folder and each parent up to the first `.git` directory), that no
//! project agent there takes the name of a Mezkaa agent (a project agent beats a global
//! one), and writes Mezkaa's agent files to `~/.gemini/config/agents/` and reads them
//! back. A reader run's prompt gains the list of files it may read (tracked and untracked
//! but not ignored, capped). Only a few plain `agy` commands skip the guard
//! ([`skips_guard`]); every other `agy` argv is treated as a prompt run. Every refusal
//! starts with `refusing to run agy: `. The facts behind each rule:
//! `.superpowers/sdd/2026-12-09-agy-engine/cli-facts-agy.md` ("Task 0 answers").
//!
//! Boundary: every file, process and clock access sits behind [`GuardFs`]
//! ([`RealGuardFs`] in production); the rules here are pure and tested on a fake.

use crate::engine::RunExit;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Disk, git and `agy` access of the guard.
pub trait GuardFs {
    /// Something (a file, folder or link) is at `p`.
    fn exists(&self, p: &Path) -> bool;
    /// `p` is a directory itself (a link to one is not).
    fn is_dir(&self, p: &Path) -> bool;
    fn read(&self, p: &Path) -> Option<String>;
    /// Write `text` to `p` whole or not at all (a temp file in the same folder, then `rename`).
    fn write_atomic(&self, p: &Path, text: &str) -> Result<(), String>;
    /// The files under `root` a reader may be shown, relative to it.
    fn list(&self, root: &Path) -> Result<Listing, String>;
    /// Every `*.md` file under `dir`, in subfolders too; none when `dir` is missing.
    fn agent_files_under(&self, dir: &Path) -> Result<Vec<PathBuf>, String>;
    /// The fence self-test passed for the installed version (`agy_selftest::fence_ok`).
    fn fence_ok(&self) -> Result<(), String>;
    /// Antigravity is signed in; never by an `agy -p` run.
    fn signed_in(&self) -> Result<(), String>;
    /// `p` as the run's process sees it (symlinks resolved); `p` itself when that fails.
    fn canonical(&self, p: &Path) -> PathBuf {
        p.to_path_buf()
    }
}

/// The most files a reader run's prompt lists.
pub const FILE_LIST_MAX: usize = 2000;

/// The most bytes of file names one listing keeps.
pub const LIST_BYTES_MAX: usize = 2 * 1024 * 1024;

/// One root's listing: the names kept, and how many more there were.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Listing {
    pub files: Vec<String>,
    pub more: usize,
}

/// Keeps `name` in `acc` while it holds fewer than `max_files` names and `name` fits in
/// `max_bytes` with the ones kept; once one is left out, every later one is only counted.
fn take_name(acc: &mut Listing, bytes: &mut usize, name: &str, max_files: usize, max_bytes: usize) {
    if acc.more == 0 && acc.files.len() < max_files && *bytes + name.len() <= max_bytes {
        *bytes += name.len();
        acc.files.push(name.to_string());
    } else {
        acc.more += 1;
    }
}

/// The `agy` commands Mezkaa runs that are not prompt runs, exactly: `--version`,
/// `models`, `mcp list` and `conversations clean --yes <one id>`. Every other `agy` argv
/// (any prompt form: `-p x`, `-p=x`, `-px`, `--print`, `--prompt`, a bare prompt) passes
/// [`prepare`] first: the guard is default-deny.
pub fn skips_guard(args: &[String]) -> bool {
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    match a.as_slice() {
        ["--version"] | ["models"] | ["mcp", "list"] => true,
        ["conversations", "clean", "--yes", id] => !id.is_empty() && !id.starts_with('-'),
        _ => false,
    }
}

/// The frontmatter's `name:` of an agent file, without quotes or a trailing comment,
/// lower-cased; `None` when there is no frontmatter or no `name` key in it.
fn frontmatter_name(text: &str) -> Option<String> {
    let text = text.trim_start_matches('\u{feff}');
    let mut lines = text.lines().skip_while(|l| l.trim().is_empty());
    if lines.next()?.trim() != "---" {
        return None;
    }
    let unquote = |v: &str| v.trim().trim_matches(|c| c == '"' || c == '\'').trim().to_string();
    for line in lines {
        let t = line.trim();
        if t == "---" || t == "..." {
            break;
        }
        let Some((key, value)) = t.split_once(':') else { continue };
        if unquote(key).eq_ignore_ascii_case("name") {
            let value = value.split(" #").next().unwrap_or("");
            return Some(unquote(value).to_lowercase());
        }
    }
    None
}

/// A path as `git ls-files` prints it, C-quoted (`"a\303\251.rs"`) or plain; `None` for a
/// name that is not UTF-8 or holds a line break, so no name adds a line to a prompt.
fn git_path(line: &str) -> Option<String> {
    let name = match line.strip_prefix('"').and_then(|l| l.strip_suffix('"')) {
        None => line.to_string(),
        Some(inner) => {
            let b = inner.as_bytes();
            let mut out: Vec<u8> = Vec::with_capacity(b.len());
            let mut i = 0;
            while i < b.len() {
                if b[i] != b'\\' || i + 1 == b.len() {
                    out.push(b[i]);
                    i += 1;
                    continue;
                }
                let c = b[i + 1];
                if (b'0'..=b'7').contains(&c) && i + 3 < b.len() && b[i + 2..i + 4].iter().all(|d| (b'0'..=b'7').contains(d)) {
                    out.push((c - b'0') * 64 + (b[i + 2] - b'0') * 8 + (b[i + 3] - b'0'));
                    i += 4;
                    continue;
                }
                out.push(match c {
                    b'a' => 7,
                    b'b' => 8,
                    b't' => b'\t',
                    b'n' => b'\n',
                    b'v' => 11,
                    b'f' => 12,
                    b'r' => b'\r',
                    other => other,
                });
                i += 2;
            }
            String::from_utf8(out).ok()?
        }
    };
    (!name.is_empty() && !name.contains(['\n', '\r'])).then_some(name)
}

/// How deep [`RealGuardFs::agent_files_under`] goes, and how many entries it looks at,
/// before it gives up (and the run is refused).
const AGENT_WALK_DEPTH: usize = 8;
const AGENT_WALK_MAX: usize = 10_000;

/// Every `*.md` under `dir` (links followed), into `out`; `Err` past the bounds or on a
/// folder that cannot be read.
fn walk_md(dir: &Path, depth: usize, out: &mut Vec<PathBuf>, seen: &mut usize) -> Result<(), String> {
    if depth > AGENT_WALK_DEPTH {
        return Err(format!("{} is nested too deep to check", dir.display()));
    }
    let entries = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for entry in entries {
        let path = entry.map_err(|e| format!("{}: {e}", dir.display()))?.path();
        *seen += 1;
        if *seen > AGENT_WALK_MAX {
            return Err("too many files to check".to_string());
        }
        if std::fs::metadata(&path).is_ok_and(|m| m.is_dir()) {
            walk_md(&path, depth + 1, out, seen)?;
        } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("md")) {
            out.push(path);
        }
    }
    Ok(())
}

/// How long a passed sign-in check counts.
pub const AGY_LOGIN_TTL: Duration = Duration::from_secs(60);

/// The bound on `agy models`.
const MODELS_TIMEOUT: Duration = Duration::from_secs(20);

/// The bound on `git ls-files`.
const LIST_TIMEOUT: Duration = Duration::from_secs(10);

const NOT_SIGNED_IN: &str = "refusing to run agy: Antigravity is not signed in. Sign in with `agy` in a terminal.";

const FILE_LIST_HEAD: &str = "Files you can read with read_file (absolute paths):";

/// The last passed sign-in check, one per machine (one login), so keyed by nothing.
static LOGIN: Mutex<LoginCache> = Mutex::new(LoginCache { passed_at: None });

/// Numbers each temp file of [`RealGuardFs::write_atomic`] within this process.
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// The real disk, `git` and `agy`.
pub struct RealGuardFs;

impl GuardFs for RealGuardFs {
    fn exists(&self, p: &Path) -> bool {
        p.symlink_metadata().is_ok()
    }
    fn is_dir(&self, p: &Path) -> bool {
        p.symlink_metadata().is_ok_and(|m| m.is_dir())
    }
    fn read(&self, p: &Path) -> Option<String> {
        std::fs::read_to_string(p).ok()
    }
    fn write_atomic(&self, p: &Path, text: &str) -> Result<(), String> {
        use std::io::Write;
        let dir = p.parent().ok_or_else(|| format!("{} has no folder", p.display()))?;
        let name = p.file_name().ok_or_else(|| format!("{} has no file name", p.display()))?;
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!("{}.tmp-{}-{n}", name.to_string_lossy(), std::process::id()));
        let written = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .and_then(|mut f| f.write_all(text.as_bytes()))
            .and_then(|()| std::fs::rename(&tmp, p));
        written.map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            e.to_string()
        })
    }
    fn list(&self, root: &Path) -> Result<Listing, String> {
        // Tracked files and untracked ones that are not ignored (so `.env` stays out). No
        // optional lock, no fsmonitor program and no untracked cache: the listing writes
        // nothing and runs nothing of the repository's; through the worker env, bounded,
        // read line by line and kept only up to the caps.
        let args: Vec<String> = [
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.untrackedCache=false",
            "-c",
            "core.quotePath=true",
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
        ]
        .iter()
        .map(|a| a.to_string())
        .collect();
        let (mut acc, mut bytes) = (Listing::default(), 0usize);
        let mut on_line = |l: &str| {
            if let Some(name) = git_path(l) {
                take_name(&mut acc, &mut bytes, &name, FILE_LIST_MAX, LIST_BYTES_MAX);
            }
        };
        let (exit, err) = crate::engine::run_short_lines("git", &args, root, LIST_TIMEOUT, &mut on_line);
        match exit {
            RunExit::Ok => Ok(acc),
            RunExit::TimedOut => Err(format!("git ls-files took longer than {} s", LIST_TIMEOUT.as_secs())),
            RunExit::SpawnFailed(m) => Err(m),
            other => Err(err.lines().find(|l| !l.trim().is_empty()).map(str::to_string).unwrap_or_else(|| format!("{other:?}"))),
        }
    }
    fn agent_files_under(&self, dir: &Path) -> Result<Vec<PathBuf>, String> {
        match std::fs::metadata(dir) {
            Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {
                return Ok(Vec::new())
            }
            Err(e) => return Err(e.to_string()),
            Ok(m) if !m.is_dir() => return Ok(Vec::new()),
            Ok(_) => {}
        }
        let (mut out, mut seen) = (Vec::new(), 0usize);
        walk_md(dir, 0, &mut out, &mut seen)?;
        Ok(out)
    }
    fn fence_ok(&self) -> Result<(), String> {
        // The self-test's own runs, on the thread running it: the one way past (they would
        // otherwise wait on the lock their own test holds).
        if crate::agy_selftest::in_self_test() {
            return Ok(());
        }
        crate::agy_selftest::fence_ok()
    }
    fn signed_in(&self) -> Result<(), String> {
        let lock = || LOGIN.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if lock().fresh(now) {
            return Ok(());
        }
        // No lock held across the child.
        let r = probe_models();
        if r.is_ok() {
            lock().passed(now);
        }
        r
    }
    fn canonical(&self, p: &Path) -> PathBuf {
        std::fs::canonicalize(p).unwrap_or_else(|_| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()))
    }
}

/// `agy models` (never `agy -p`: signed out, that opens a browser login and blocks), bounded,
/// through the run env lockdown, in `engine::agy_plain_dir`. `Ok` on exit 0 with at least one
/// model listed.
fn probe_models() -> Result<(), String> {
    let args = vec!["models".to_string()];
    let (exit, out, _) = crate::engine::run_short("agy", &args, &crate::engine::agy_plain_dir()?, MODELS_TIMEOUT, &[]);
    match exit {
        RunExit::Ok if models_listed(&out) => Ok(()),
        RunExit::SpawnFailed(m) if m.starts_with("refusing to run agy: ") => Err(m),
        RunExit::SpawnFailed(m) => Err(format!("refusing to run agy: {m}")),
        _ => Err(NOT_SIGNED_IN.to_string()),
    }
}

/// The model ids for `engine`: `agy models` for "agy" (bounded, through the run env lockdown,
/// in `engine::agy_plain_dir`), an empty list for any other engine. A failed listing is an
/// error in words; a listing with no model line is an empty list.
pub fn engine_models(engine: &str) -> Result<Vec<String>, String> {
    if engine != "agy" {
        return Ok(Vec::new());
    }
    let args = vec!["models".to_string()];
    let (exit, out, _) = crate::engine::run_short("agy", &args, &crate::engine::agy_plain_dir()?, MODELS_TIMEOUT, &[]);
    match exit {
        RunExit::Ok => Ok(model_ids(&out)),
        RunExit::SpawnFailed(m) if m.starts_with("refusing to run agy: ") => Err(m),
        _ => Err(NOT_SIGNED_IN.to_string()),
    }
}

/// When the last sign-in check passed.
#[derive(Default)]
pub struct LoginCache {
    passed_at: Option<Instant>,
}

impl LoginCache {
    /// A pass younger than [`AGY_LOGIN_TTL`] at `now`.
    fn fresh(&self, now: Instant) -> bool {
        self.passed_at.is_some_and(|t| now.saturating_duration_since(t) < AGY_LOGIN_TTL)
    }

    fn passed(&mut self, at: Instant) {
        self.passed_at = Some(at);
    }

    /// `Ok` without asking when a pass is younger than [`AGY_LOGIN_TTL`]; else `probe`'s
    /// answer, a pass remembered from `now`. A failure is never remembered.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn check(&mut self, now: Instant, probe: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
        if self.fresh(now) {
            return Ok(());
        }
        let r = probe();
        if r.is_ok() {
            self.passed(now);
        }
        r
    }
}

/// `agy models` listed at least one `<id>\t<label>` line.
fn models_listed(out: &str) -> bool {
    !model_ids(out).is_empty()
}

/// The ids of every `<id>\t<label>` line `agy models` printed, in order (the sign-in probe
/// and the fence self-test's model read them here too).
pub(crate) fn model_ids(out: &str) -> Vec<String> {
    out.lines()
        .filter_map(|l| l.split_once('\t'))
        .filter(|(id, label)| !id.trim().is_empty() && !label.trim().is_empty())
        .map(|(id, _)| id.trim().to_string())
        .collect()
}

/// The folders `agy` reads `.agents/` from for a run in `cwd`: `cwd` and each parent up to
/// and including the first that holds a `.git` directory (a worktree's `.git` file does not
/// stop the walk, so a worktree under `<root>/.mezkaa/wt/` reaches `<root>`). With no `.git`
/// directory above, `cwd` only.
pub fn hooks_walk(cwd: &Path, fs: &dyn GuardFs) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for dir in cwd.ancestors().filter(|d| !d.as_os_str().is_empty()) {
        out.push(dir.to_path_buf());
        if fs.is_dir(&dir.join(".git")) {
            return out;
        }
    }
    vec![cwd.to_path_buf()]
}

/// The start every refusal of the guard that names a project's file shares.
const PROJECT_FILE: &str = "refusing to run agy: this project's ";
/// How each refusal over a project's own file ends: what that file would do to the run.
const RUNS_COMMANDS: &str = " would run commands inside an Antigravity run";
const ADDS_PLUGINS: &str = " would add its plugins, with their own hooks and MCP servers, to an Antigravity run";
const STARTS_SERVERS: &str = " would start MCP servers inside an Antigravity run";
const TAKES_AGENT_PLACE: &str = " would take the place of a Mezkaa agent";

/// A refusal over something the project itself holds (its hooks, plugins or MCP config, or an
/// agent that would take a Mezkaa agent's place): the run parks like a hook block
/// (`outcome::classify`), since only the project's owner can change it.
pub fn is_project_block(why: &str) -> bool {
    let why = why.trim();
    why.starts_with(PROJECT_FILE) && [RUNS_COMMANDS, ADDS_PLUGINS, STARTS_SERVERS, TAKES_AGENT_PLACE].iter().any(|end| why.ends_with(end))
}

/// Refuses when a walked folder's `.agents/` holds what `agy` would load into the run from the
/// project: `hooks.json` (it would run its commands), a `plugins/` folder or `plugins.json` (a
/// plugin carries its own `hooks.json` and `mcp_config.json`) or `mcp_config.json` (a stdio
/// MCP server starts even when every call is denied). Anything at those names counts (a link to
/// a folder is followed by `agy`). Nearer folders first; in each, in that order.
pub fn hooks_gate(cwd: &Path, fs: &dyn GuardFs) -> Result<(), String> {
    for dir in hooks_walk(cwd, fs) {
        let agents = dir.join(".agents");
        for (name, end) in [
            ("hooks.json", RUNS_COMMANDS),
            ("plugins", ADDS_PLUGINS),
            ("plugins.json", ADDS_PLUGINS),
            ("mcp_config.json", STARTS_SERVERS),
        ] {
            let file = agents.join(name);
            if fs.exists(&file) {
                return Err(format!("{PROJECT_FILE}{}{end}", file.display()));
            }
        }
    }
    Ok(())
}

/// Refuses when a walked folder's `.agents/agents/` holds, in any subfolder, a `*.md` that
/// could win over a Mezkaa agent (a project agent beats a global one): one with a Mezkaa
/// file's name, or one whose frontmatter `name:` is a Mezkaa agent's (case ignored). A
/// folder that cannot be listed or a file that cannot be read there refuses too. Else
/// writes each Mezkaa agent file to `agents_dir` whole and reads it back, refusing on any
/// difference.
pub fn agent_files_ready(cwd: &Path, agents_dir: &Path, fs: &dyn GuardFs) -> Result<(), String> {
    use crate::sandbox::{AGY_CHAT, AGY_READER, AGY_WEB, AGY_WORKER};
    let files = crate::sandbox::agy_agent_files();
    let shadows = |theirs: &Path| format!("{PROJECT_FILE}{}{TAKES_AGENT_PLACE}", theirs.display());
    for dir in hooks_walk(cwd, fs) {
        let folder = dir.join(".agents").join("agents");
        let found = fs.agent_files_under(&folder).map_err(|e| {
            format!("refusing to run agy: this project's {} could not be checked: {e}", folder.display())
        })?;
        for theirs in found {
            let file = theirs.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
            if files.iter().any(|(ours, _)| *ours == file) {
                return Err(shadows(&theirs));
            }
            let Some(text) = fs.read(&theirs) else {
                return Err(format!(
                    "refusing to run agy: this project's {} could not be read to check it is not a Mezkaa agent",
                    theirs.display()
                ));
            };
            if frontmatter_name(&text).is_some_and(|n| [AGY_READER, AGY_WEB, AGY_WORKER, AGY_CHAT].contains(&n.as_str())) {
                return Err(shadows(&theirs));
            }
        }
    }
    for (name, text) in files {
        let ours = agents_dir.join(name);
        fs.write_atomic(&ours, text)
            .map_err(|e| format!("refusing to run agy: could not write {}: {e}", ours.display()))?;
        if fs.read(&ours).as_deref() != Some(*text) {
            return Err(format!("refusing to run agy: {} did not read back as Mezkaa wrote it", ours.display()));
        }
    }
    Ok(())
}

/// The list of files a reader run may read: [`FILE_LIST_HEAD`], then `<root>/<path>` per
/// tracked file, at most [`FILE_LIST_MAX`] with a closing `… <n> more not listed`; a root
/// that cannot be listed gets one line saying so.
pub fn file_list_block(roots: &[PathBuf], fs: &dyn GuardFs) -> String {
    let mut out = String::from(FILE_LIST_HEAD);
    let (mut shown, mut more) = (0usize, 0usize);
    for root in roots {
        let shown_root = root.display().to_string();
        let shown_root = shown_root.trim_end_matches('/');
        match fs.list(root) {
            Ok(listing) => {
                more += listing.more;
                for f in listing.files {
                    if shown < FILE_LIST_MAX {
                        out.push('\n');
                        out.push_str(&format!("{shown_root}/{f}"));
                        shown += 1;
                    } else {
                        more += 1;
                    }
                }
            }
            Err(e) => {
                let why: String = e.lines().next().unwrap_or("").trim().chars().take(200).collect();
                out.push_str(&format!("\n(the files under {} could not be listed: {why})", root.display()));
            }
        }
    }
    if more > 0 {
        out.push_str(&format!("\n… {more} more not listed"));
    }
    out
}

/// `$HOME/.gemini/config/agents/`, where `agy` finds its global agents.
pub fn agents_dir() -> PathBuf {
    crate::engine::agy_home().join(".gemini").join("config").join("agents")
}

/// The checks before an `agy` prompt run in `cwd`, in order: the UI test copy refuses,
/// [`GuardFs::signed_in`], [`GuardFs::fence_ok`], [`hooks_gate`], [`agent_files_ready`]. A
/// reader run (`--agent mezkaa-reader` or `--agent=mezkaa-reader`) gets [`file_list_block`] of `cwd` appended to its
/// prompt (the element after the last `-p`). The args to run with, or the refusal.
pub fn prepare(args: &[String], cwd: &Path, fs: &dyn GuardFs) -> Result<Vec<String>, String> {
    crate::uitest::refuse_run().map_err(|e| format!("refusing to run agy: {e}"))?;
    fs.signed_in()?;
    fs.fence_ok()?;
    let cwd = fs.canonical(cwd);
    hooks_gate(&cwd, fs)?;
    agent_files_ready(&cwd, &agents_dir(), fs)?;
    let mut out = args.to_vec();
    let reader = args.windows(2).any(|w| w[0] == "--agent" && w[1] == crate::sandbox::AGY_READER)
        || args.iter().any(|a| *a == format!("--agent={}", crate::sandbox::AGY_READER));
    // The prompt is last (R3); a prompt that reads `-p` is not mistaken for the flag.
    let prompt_at = args.len().checked_sub(1).and_then(|last| args[..last].iter().rposition(|a| a == "-p")).map(|i| i + 1);
    if let (true, Some(i)) = (reader, prompt_at) {
        out[i] = format!("{}\n\n{}", out[i], file_list_block(&[cwd], fs));
    }
    Ok(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};
    use std::sync::Mutex;

    /// A stand-in disk: dirs and files in memory, a log of every call.
    #[derive(Default)]
    pub(crate) struct FakeFs {
        pub dirs: HashSet<PathBuf>,
        pub files: Mutex<HashMap<PathBuf, String>>,
        /// `read` returns this instead of what was written.
        pub tamper: Option<String>,
        pub signed_out: bool,
        pub fence: Option<String>,
        pub lists: HashMap<PathBuf, Result<Vec<String>, String>>,
        /// Names a listing left out, per root.
        pub more: HashMap<PathBuf, usize>,
        /// `read` gives nothing for these.
        pub unreadable: HashSet<PathBuf>,
        /// `agent_files_under` fails.
        pub agents_unlistable: bool,
        pub calls: Mutex<Vec<String>>,
    }

    impl FakeFs {
        pub(crate) fn new() -> Self {
            Self::default()
        }
        fn log(&self, s: String) {
            self.calls.lock().unwrap().push(s);
        }
        fn dir(mut self, p: &str) -> Self {
            self.dirs.insert(PathBuf::from(p));
            self
        }
        fn file(self, p: &str) -> Self {
            self.file_text(p, "x")
        }
        fn file_text(self, p: &str, text: &str) -> Self {
            self.files.lock().unwrap().insert(PathBuf::from(p), text.into());
            self
        }
        pub(crate) fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl GuardFs for FakeFs {
        fn exists(&self, p: &Path) -> bool {
            self.log(format!("exists {}", p.display()));
            self.dirs.contains(p) || self.files.lock().unwrap().contains_key(p)
        }
        fn is_dir(&self, p: &Path) -> bool {
            self.log(format!("is_dir {}", p.display()));
            self.dirs.contains(p)
        }
        fn read(&self, p: &Path) -> Option<String> {
            self.log(format!("read {}", p.display()));
            if self.unreadable.contains(p) {
                return None;
            }
            if let Some(t) = &self.tamper {
                return Some(t.clone());
            }
            self.files.lock().unwrap().get(p).cloned()
        }
        fn write_atomic(&self, p: &Path, text: &str) -> Result<(), String> {
            self.log(format!("write {}", p.display()));
            self.files.lock().unwrap().insert(p.to_path_buf(), text.to_string());
            Ok(())
        }
        fn list(&self, root: &Path) -> Result<Listing, String> {
            self.log(format!("list {}", root.display()));
            let files = self.lists.get(root).cloned().unwrap_or_else(|| Ok(Vec::new()))?;
            Ok(Listing { files, more: self.more.get(root).copied().unwrap_or(0) })
        }
        fn agent_files_under(&self, dir: &Path) -> Result<Vec<PathBuf>, String> {
            self.log(format!("agents {}", dir.display()));
            if self.agents_unlistable {
                return Err("Permission denied".into());
            }
            let files = self.files.lock().unwrap();
            let mut out: Vec<PathBuf> = files
                .keys()
                .chain(self.unreadable.iter())
                .filter(|f| f.starts_with(dir))
                .filter(|f| f.extension().is_some_and(|e| e.eq_ignore_ascii_case("md")))
                .cloned()
                .collect();
            out.sort();
            out.dedup();
            Ok(out)
        }
        fn fence_ok(&self) -> Result<(), String> {
            self.log("fence_ok".into());
            match &self.fence {
                Some(e) => Err(e.clone()),
                None => Ok(()),
            }
        }
        fn signed_in(&self) -> Result<(), String> {
            self.log("signed_in".into());
            if self.signed_out {
                Err(NOT_SIGNED_IN_FOR_TESTS.into())
            } else {
                Ok(())
            }
        }
    }

    const NOT_SIGNED_IN_FOR_TESTS: &str =
        "refusing to run agy: Antigravity is not signed in. Sign in with `agy` in a terminal.";

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn reader_args(prompt: &str) -> Vec<String> {
        s(&["--output-format", "stream-json", "--agent", "mezkaa-reader", "--settings", "{}", "-p", prompt])
    }

    #[test]
    fn hooks_in_worktree_refuse() {
        let fs = FakeFs::new().dir("/r/.git").file("/r/.mezkaa/wt/x/.agents/hooks.json");
        let e = hooks_gate(Path::new("/r/.mezkaa/wt/x"), &fs).unwrap_err();
        assert_eq!(
            e,
            "refusing to run agy: this project's /r/.mezkaa/wt/x/.agents/hooks.json would run commands inside an Antigravity run"
        );
    }

    #[test]
    fn hooks_in_a_parent_below_git_refuse() {
        let fs = FakeFs::new().dir("/r/.git").file("/r/sub/.agents/hooks.json");
        let e = hooks_gate(Path::new("/r/sub/deep"), &fs).unwrap_err();
        assert!(e.contains("/r/sub/.agents/hooks.json"), "{e}");
        assert_eq!(hooks_walk(Path::new("/r/sub/deep"), &fs), vec![p("/r/sub/deep"), p("/r/sub"), p("/r")]);
    }

    #[test]
    fn hooks_above_the_repo_are_not_looked_at() {
        let fs = FakeFs::new().dir("/top/repo/.git").file("/top/.agents/hooks.json");
        assert_eq!(hooks_gate(Path::new("/top/repo/sub"), &fs), Ok(()));
        assert_eq!(hooks_walk(Path::new("/top/repo/sub"), &fs), vec![p("/top/repo/sub"), p("/top/repo")]);
    }

    #[test]
    fn hooks_in_the_main_checkout_of_a_worktree_refuse() {
        // The worktree's `.git` is a file; the main checkout's `.git` is a directory.
        let fs = FakeFs::new().file("/root/.mezkaa/wt/x/.git").dir("/root/.git").file("/root/.agents/hooks.json");
        let e = hooks_gate(Path::new("/root/.mezkaa/wt/x"), &fs).unwrap_err();
        assert_eq!(
            e,
            "refusing to run agy: this project's /root/.agents/hooks.json would run commands inside an Antigravity run"
        );
    }

    #[test]
    fn hooks_gate_refuses_workspace_plugins() {
        // A plugins folder in the main checkout of a worktree: its plugins carry their own
        // hooks.json and mcp_config.json (agy's docs).
        let fs = FakeFs::new().file("/r/.mezkaa/wt/x/.git").dir("/r/.git").dir("/r/.agents/plugins");
        let e = hooks_gate(Path::new("/r/.mezkaa/wt/x"), &fs).unwrap_err();
        assert_eq!(
            e,
            "refusing to run agy: this project's /r/.agents/plugins would add its plugins, with their own hooks and MCP servers, to an Antigravity run"
        );
        // `plugins.json` in a parent below the repository's top.
        let fs = FakeFs::new().dir("/r/.git").file("/r/sub/.agents/plugins.json");
        let e = hooks_gate(Path::new("/r/sub/deep"), &fs).unwrap_err();
        assert_eq!(
            e,
            "refusing to run agy: this project's /r/sub/.agents/plugins.json would add its plugins, with their own hooks and MCP servers, to an Antigravity run"
        );
        // Anything named `plugins` refuses (a link to a folder is followed by `agy`).
        let fs = FakeFs::new().dir("/r/.git").file("/r/.agents/plugins");
        assert!(hooks_gate(Path::new("/r"), &fs).unwrap_err().contains("/r/.agents/plugins "));
        // Above the repository: not looked at.
        let fs = FakeFs::new().dir("/top/repo/.git").dir("/top/.agents/plugins").file("/top/.agents/plugins.json");
        assert_eq!(hooks_gate(Path::new("/top/repo"), &fs), Ok(()));
        // The refusal parks the ticket like the hooks refusal.
        assert!(is_project_block(&e), "{e}");
    }

    #[test]
    fn hooks_gate_refuses_workspace_mcp_config() {
        let fs = FakeFs::new().file("/r/.mezkaa/wt/x/.git").dir("/r/.git").file("/r/.agents/mcp_config.json");
        let e = hooks_gate(Path::new("/r/.mezkaa/wt/x"), &fs).unwrap_err();
        assert_eq!(
            e,
            "refusing to run agy: this project's /r/.agents/mcp_config.json would start MCP servers inside an Antigravity run"
        );
        assert!(is_project_block(&e), "{e}");
        // In the run's own folder too, with no repository around it.
        let fs = FakeFs::new().file("/a/.agents/mcp_config.json");
        assert!(hooks_gate(Path::new("/a"), &fs).unwrap_err().contains("/a/.agents/mcp_config.json"));
        // The hooks file of the nearer folder is named first.
        let fs = FakeFs::new().dir("/r/.git").file("/r/.agents/mcp_config.json").file("/r/sub/.agents/hooks.json");
        assert!(hooks_gate(Path::new("/r/sub"), &fs).unwrap_err().contains("/r/sub/.agents/hooks.json"));
    }

    #[test]
    fn project_blocks_are_the_four_project_refusals() {
        for e in [
            "refusing to run agy: this project's /r/.agents/hooks.json would run commands inside an Antigravity run",
            "refusing to run agy: this project's /r/.agents/agents/x.md would take the place of a Mezkaa agent",
        ] {
            assert!(is_project_block(e), "{e}");
        }
        for e in [
            "refusing to run agy: Antigravity is not signed in. Sign in with `agy` in a terminal.",
            "refusing to run agy: this project's /r/.agents/agents could not be checked: Permission denied",
            "this project's /r/.agents/hooks.json would run commands inside an Antigravity run",
        ] {
            assert!(!is_project_block(e), "{e}");
        }
    }

    #[test]
    fn a_git_file_does_not_stop_the_walk() {
        let fs = FakeFs::new().file("/root/.mezkaa/wt/x/.git").dir("/root/.git");
        assert_eq!(
            hooks_walk(Path::new("/root/.mezkaa/wt/x"), &fs),
            vec![p("/root/.mezkaa/wt/x"), p("/root/.mezkaa/wt"), p("/root/.mezkaa"), p("/root")]
        );
    }

    #[test]
    fn no_git_checks_only_cwd() {
        let fs = FakeFs::new().file("/a/.agents/hooks.json");
        assert_eq!(hooks_walk(Path::new("/a/b/c"), &fs), vec![p("/a/b/c")]);
        assert_eq!(hooks_gate(Path::new("/a/b/c"), &fs), Ok(()));
        let here = FakeFs::new().file("/a/b/c/.agents/hooks.json");
        assert!(hooks_gate(Path::new("/a/b/c"), &here).is_err());
    }

    #[test]
    fn signed_out_refuses_before_anything_else() {
        let fs = FakeFs { signed_out: true, fence: Some("fence".into()), ..FakeFs::new() };
        let e = prepare(&reader_args("hi"), Path::new("/r"), &fs).unwrap_err();
        assert_eq!(e, "refusing to run agy: Antigravity is not signed in. Sign in with `agy` in a terminal.");
        assert_eq!(fs.calls(), vec!["signed_in".to_string()]);
    }

    #[test]
    fn fence_not_ok_refuses_first() {
        let msg = "refusing to run agy: Antigravity's safety check has not run yet";
        let fs = FakeFs { fence: Some(msg.into()), ..FakeFs::new() }.file("/r/.agents/hooks.json");
        assert_eq!(prepare(&reader_args("hi"), Path::new("/r"), &fs).unwrap_err(), msg);
        // No hooks looked at, no agent file written, no file listed.
        assert_eq!(fs.calls(), vec!["signed_in".to_string(), "fence_ok".to_string()]);
    }

    #[test]
    fn real_fence_is_not_ok_before_its_outcome_file_is_set() {
        assert_eq!(
            RealGuardFs.fence_ok().unwrap_err(),
            "refusing to run agy: Antigravity's safety check has not run yet"
        );
    }

    #[test]
    fn login_pass_is_cached_for_60s() {
        let mut cache = LoginCache::default();
        let t0 = std::time::Instant::now();
        let asked = std::cell::Cell::new(0);
        let pass = || {
            asked.set(asked.get() + 1);
            Ok(())
        };
        assert_eq!(cache.check(t0, pass), Ok(()));
        assert_eq!(cache.check(t0 + std::time::Duration::from_secs(59), pass), Ok(()));
        assert_eq!(asked.get(), 1, "a pass younger than 60 s is not asked again");
        assert_eq!(cache.check(t0 + AGY_LOGIN_TTL, pass), Ok(()));
        assert_eq!(asked.get(), 2, "a pass 60 s old is asked again");
        // A failure is never cached, and a failed probe after the pass expired refuses.
        let mut fresh = LoginCache::default();
        assert!(fresh.check(t0, || Err("no".into())).is_err());
        assert_eq!(fresh.check(t0, pass), Ok(()));
        assert_eq!(asked.get(), 3);
        assert!(fresh.check(t0 + AGY_LOGIN_TTL * 2, || Err("no".into())).is_err());
        assert_eq!(AGY_LOGIN_TTL, std::time::Duration::from_secs(60));
    }

    #[test]
    fn engine_models_lists_nothing_for_claude_and_codex() {
        assert_eq!(engine_models("claude"), Ok(Vec::new()));
        assert_eq!(engine_models("codex"), Ok(Vec::new()));
    }

    #[test]
    fn models_output_counts_only_id_tab_label_lines() {
        assert!(models_listed("gemini-4-hydrogen-low\tGemini 4 Hydrogen (Low)\n"));
        assert!(!models_listed(""));
        assert!(!models_listed("Fetching available models...\n"));
        assert!(!models_listed("\tlabel only\nid only\t\n"));
    }

    #[test]
    fn a_project_agent_named_like_ours_refuses() {
        let agents = p("/home/.gemini/config/agents");
        for name in ["mezkaa-reader.md", "mezkaa-web.md", "mezkaa-worker.md", "mezkaa-chat.md"] {
            let fs = FakeFs::new().dir("/r/.git").file(&format!("/r/.agents/agents/{name}"));
            let e = agent_files_ready(Path::new("/r/sub"), &agents, &fs).unwrap_err();
            assert!(e.starts_with("refusing to run agy: "), "{e}");
            assert!(e.contains(&format!("/r/.agents/agents/{name}")), "{e}");
            assert!(!fs.calls().iter().any(|c| c.starts_with("write")), "nothing written before the refusal");
        }
        // Another project agent is fine.
        let fs = FakeFs::new().dir("/r/.git").file("/r/.agents/agents/helper.md");
        assert_eq!(agent_files_ready(Path::new("/r"), &agents, &fs), Ok(()));
    }

    #[test]
    fn agent_files_are_written_to_the_agents_dir() {
        let agents = p("/home/.gemini/config/agents");
        let fs = FakeFs::new();
        assert_eq!(agent_files_ready(Path::new("/r"), &agents, &fs), Ok(()));
        let files = fs.files.lock().unwrap();
        for (name, text) in crate::sandbox::agy_agent_files() {
            assert_eq!(files.get(&agents.join(name)).map(String::as_str), Some(*text), "{name}");
        }
    }

    #[test]
    fn agent_files_ready_refuses_a_project_agent_named_mezkaa_chat() {
        let agents = p("/home/.gemini/config/agents");
        // By its file name, in any case and any subfolder.
        for file in ["/r/.agents/agents/mezkaa-chat.md", "/r/.agents/agents/team/Mezkaa-Chat.md"] {
            let fs = FakeFs::new().dir("/r/.git").file(file);
            let e = agent_files_ready(Path::new("/r/sub"), &agents, &fs).unwrap_err();
            assert!(e.starts_with("refusing to run agy: "), "{e}");
            assert!(e.contains(file), "{e}");
            assert!(is_project_block(&e), "parks as the project's own block: {e}");
            assert!(!fs.calls().iter().any(|c| c.starts_with("write")), "nothing written before the refusal");
        }
        // By its frontmatter `name:`.
        for name in ["mezkaa-chat", "Mezkaa-Chat", "\"mezkaa-chat\""] {
            let fs = FakeFs::new().dir("/r/.git").file_text("/r/.agents/agents/helper.md", &format!("---\nname: {name}\n---\nhi"));
            let e = agent_files_ready(Path::new("/r/sub"), &agents, &fs).unwrap_err();
            assert!(e.contains("/r/.agents/agents/helper.md"), "{name}: {e}");
            assert!(!fs.calls().iter().any(|c| c.starts_with("write")));
        }
        // Mezkaa writes its own chat agent and reads it back.
        let fs = FakeFs::new();
        assert_eq!(agent_files_ready(Path::new("/r"), &agents, &fs), Ok(()));
        let (_, chat) = crate::sandbox::agy_agent_files().iter().find(|(f, _)| *f == "mezkaa-chat.md").expect("the chat agent file");
        assert_eq!(fs.files.lock().unwrap().get(&agents.join("mezkaa-chat.md")).map(String::as_str), Some(*chat));
        assert!(fs.calls().iter().any(|c| c.starts_with("write") && c.contains("mezkaa-chat.md")), "{:?}", fs.calls());
    }

    #[test]
    fn agent_file_tampered_after_write_refuses() {
        let fs = FakeFs { tamper: Some("---\nname: mezkaa-reader\ntools: [run_command]\n---\n".into()), ..FakeFs::new() };
        let e = agent_files_ready(Path::new("/r"), Path::new("/home/.gemini/config/agents"), &fs).unwrap_err();
        assert!(e.starts_with("refusing to run agy: "), "{e}");
        assert!(e.contains("/home/.gemini/config/agents/mezkaa-reader.md"), "{e}");
    }

    #[test]
    fn concurrent_agent_file_writes_all_pass_read_back() {
        let base = std::env::temp_dir().join(format!("mezkaa-agy-guard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let cwd = base.join("project");
        std::fs::create_dir_all(&cwd).unwrap();
        // Not yet there: the guard creates it.
        let agents = base.join("home/.gemini/config/agents");
        let results: Vec<Result<(), String>> = std::thread::scope(|sc| {
            let hs: Vec<_> = (0..8).map(|_| sc.spawn(|| agent_files_ready(&cwd, &agents, &RealGuardFs))).collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert!(results.iter().all(|r| r.is_ok()), "{results:?}");
        let mut names: Vec<String> =
            std::fs::read_dir(&agents).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, vec!["mezkaa-chat.md", "mezkaa-reader.md", "mezkaa-web.md", "mezkaa-worker.md"], "no temp file left");
        for (name, text) in crate::sandbox::agy_agent_files() {
            assert_eq!(std::fs::read_to_string(agents.join(name)).unwrap(), *text);
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn reader_prompt_gets_the_file_list() {
        let mut fs = FakeFs::new();
        fs.lists.insert(p("/r"), Ok(s(&["a.rs", "src/b.rs"])));
        let got = prepare(&reader_args("Review this."), Path::new("/r"), &fs).unwrap();
        let mut want = reader_args("");
        *want.last_mut().unwrap() =
            "Review this.\n\nFiles you can read with read_file (absolute paths):\n/r/a.rs\n/r/src/b.rs".into();
        assert_eq!(got, want);
    }

    #[test]
    fn file_list_is_capped() {
        let mut fs = FakeFs::new();
        let many: Vec<String> = (0..FILE_LIST_MAX + 5).map(|i| format!("f{i}")).collect();
        fs.lists.insert(p("/r"), Ok(many));
        let block = file_list_block(&[p("/r")], &fs);
        let lines: Vec<&str> = block.lines().collect();
        assert_eq!(lines[0], "Files you can read with read_file (absolute paths):");
        assert_eq!(lines.len(), 1 + FILE_LIST_MAX + 1);
        assert_eq!(lines[FILE_LIST_MAX], format!("/r/f{}", FILE_LIST_MAX - 1));
        assert_eq!(*lines.last().unwrap(), "… 5 more not listed");
        assert_eq!(FILE_LIST_MAX, 2000);
    }

    #[test]
    fn a_root_that_cannot_be_listed_gets_one_line() {
        let mut fs = FakeFs::new();
        fs.lists.insert(p("/r"), Err("not a git repository".into()));
        fs.lists.insert(p("/s"), Ok(s(&["x"])));
        let block = file_list_block(&[p("/r"), p("/s")], &fs);
        assert_eq!(
            block,
            "Files you can read with read_file (absolute paths):\n(the files under /r could not be listed: not a git repository)\n/s/x"
        );
    }

    #[test]
    fn worker_prompt_is_unchanged() {
        let mut fs = FakeFs::new();
        fs.lists.insert(p("/r"), Ok(s(&["a.rs"])));
        let worker = s(&["--output-format", "stream-json", "--agent", "mezkaa-worker", "--settings", "{}", "-p", "do it"]);
        assert_eq!(prepare(&worker, Path::new("/r"), &fs).unwrap(), worker);
        let plain = s(&["--model", "m", "-p", "hi"]);
        assert_eq!(prepare(&plain, Path::new("/r"), &fs).unwrap(), plain);
        assert!(!fs.calls().iter().any(|c| c.starts_with("list")), "a worker's files are not listed");
    }

    #[test]
    fn prepare_runs_every_gate_in_order() {
        let fs = FakeFs::new().dir("/r/.git").file("/r/.agents/hooks.json");
        let e = prepare(&reader_args("hi"), Path::new("/r"), &fs).unwrap_err();
        assert!(e.contains("hooks.json"), "{e}");
        let calls = fs.calls();
        assert_eq!(&calls[..2], &["signed_in".to_string(), "fence_ok".to_string()]);
        assert!(!calls.iter().any(|c| c.starts_with("write")), "no agent file written past a hooks refusal");
    }

    #[test]
    fn skips_guard_only_for_the_four_commands() {
        for ok in [&["--version"][..], &["models"], &["mcp", "list"], &["conversations", "clean", "--yes", "abc-123"]] {
            assert!(skips_guard(&s(ok)), "{ok:?}");
        }
        for guarded in [
            &[][..],
            &["-p", "x"],
            &["-p=x"],
            &["--print", "x"],
            &["--prompt", "x"],
            &["-px"],
            &["say hello"],
            &["models", "-p", "x"],
            &["--version", "x"],
            &["mcp", "list", "--json"],
            &["mcp", "add", "x"],
            &["conversations", "clean", "--yes"],
            &["conversations", "clean", "--yes", "a", "b"],
            &["conversations", "clean", "--yes", "-p"],
            &["conversations", "clean", "a"],
            &["conversations", "list"],
        ] {
            assert!(!skips_guard(&s(guarded)), "{guarded:?}");
        }
    }

    #[test]
    fn frontmatter_name_reads_the_name_key() {
        assert_eq!(frontmatter_name("---\nname: mezkaa-reader\n---\nbody"), Some("mezkaa-reader".into()));
        assert_eq!(frontmatter_name("\u{feff}---\nmainAgent: true\nname: \"Mezkaa-Web\" # ours\n---\n"), Some("mezkaa-web".into()));
        assert_eq!(frontmatter_name("---\n  NAME :  'mezkaa-worker'  \n---\n"), Some("mezkaa-worker".into()));
        assert_eq!(frontmatter_name("---\ndescription: x\n---\nname: mezkaa-reader"), None, "the body is not frontmatter");
        assert_eq!(frontmatter_name("no frontmatter\nname: mezkaa-reader"), None);
    }

    #[test]
    fn a_project_agent_with_our_name_in_frontmatter_refuses() {
        let agents = p("/home/.gemini/config/agents");
        for name in ["mezkaa-reader", "Mezkaa-Web", "'mezkaa-worker'"] {
            let fs = FakeFs::new().dir("/r/.git").file_text("/r/.agents/agents/helper.md", &format!("---\nname: {name}\n---\nhi"));
            let e = agent_files_ready(Path::new("/r/sub"), &agents, &fs).unwrap_err();
            assert!(e.starts_with("refusing to run agy: "), "{e}");
            assert!(e.contains("/r/.agents/agents/helper.md"), "{e}");
            assert!(!fs.calls().iter().any(|c| c.starts_with("write")));
        }
        let fs = FakeFs::new().dir("/r/.git").file_text("/r/.agents/agents/helper.md", "---\nname: helper\n---\n");
        assert_eq!(agent_files_ready(Path::new("/r"), &agents, &fs), Ok(()));
    }

    #[test]
    fn a_project_agent_in_a_subfolder_refuses() {
        let agents = p("/home/.gemini/config/agents");
        let fs = FakeFs::new().dir("/r/.git").file("/r/.agents/agents/sub/deep/MEZKAA-WEB.md");
        let e = agent_files_ready(Path::new("/r"), &agents, &fs).unwrap_err();
        assert!(e.contains("/r/.agents/agents/sub/deep/MEZKAA-WEB.md"), "{e}");
        let fs = FakeFs::new().dir("/r/.git").file_text("/r/.agents/agents/sub/y.md", "---\nname: mezkaa-worker\n---\n");
        let e = agent_files_ready(Path::new("/r"), &agents, &fs).unwrap_err();
        assert!(e.contains("/r/.agents/agents/sub/y.md"), "{e}");
    }

    #[test]
    fn an_unreadable_project_agent_refuses() {
        let agents = p("/home/.gemini/config/agents");
        let mut fs = FakeFs::new().dir("/r/.git");
        fs.unreadable.insert(p("/r/.agents/agents/x.md"));
        let e = agent_files_ready(Path::new("/r"), &agents, &fs).unwrap_err();
        assert!(e.starts_with("refusing to run agy: ") && e.contains("/r/.agents/agents/x.md"), "{e}");
        let fs = FakeFs { agents_unlistable: true, ..FakeFs::new() };
        let e = agent_files_ready(Path::new("/r"), &agents, &fs).unwrap_err();
        assert!(e.starts_with("refusing to run agy: ") && e.contains("/r/.agents/agents"), "{e}");
        assert!(!fs.calls().iter().any(|c| c.starts_with("write")));
    }

    #[test]
    fn real_agent_listing_is_recursive_and_missing_is_empty() {
        let base = std::env::temp_dir().join(format!("mezkaa-agy-agents-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = base.join(".agents/agents");
        assert_eq!(RealGuardFs.agent_files_under(&dir), Ok(vec![]));
        std::fs::create_dir_all(dir.join("sub/deep")).unwrap();
        for f in ["a.md", "b.txt", "sub/deep/C.MD"] {
            std::fs::write(dir.join(f), "x").unwrap();
        }
        let mut got = RealGuardFs.agent_files_under(&dir).unwrap();
        got.sort();
        assert_eq!(got, vec![dir.join("a.md"), dir.join("sub/deep/C.MD")]);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn real_listing_holds_untracked_but_not_ignored_files() {
        let root = std::env::temp_dir().join(format!("mezkaa-agy-list-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        let git = |args: &[&str]| {
            let st = std::process::Command::new("git").args(args).current_dir(&root).output().unwrap();
            assert!(st.status.success(), "{}", String::from_utf8_lossy(&st.stderr));
        };
        git(&["init", "-q"]);
        std::fs::write(root.join(".gitignore"), "secret.env\n").unwrap();
        std::fs::write(root.join("secret.env"), "K=V").unwrap();
        std::fs::write(root.join("src/a.rs"), "").unwrap();
        std::fs::write(root.join("tracked.md"), "").unwrap();
        git(&["add", "tracked.md"]);
        let mut got = RealGuardFs.list(&root).unwrap();
        got.files.sort();
        assert_eq!(got, Listing { files: s(&[".gitignore", "src/a.rs", "tracked.md"]), more: 0 });
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn git_paths_are_unquoted_and_line_breaks_dropped() {
        assert_eq!(git_path("src/a.rs"), Some("src/a.rs".into()));
        assert_eq!(git_path("\"caf\\303\\251.md\""), Some("café.md".into()));
        assert_eq!(git_path("\"a\\\"b\\\\c\\td\""), Some("a\"b\\c\td".into()));
        assert_eq!(git_path("\"evil\\nline\""), None);
        assert_eq!(git_path("\"bad\\377\""), None, "not UTF-8");
        assert_eq!(git_path(""), None);
    }

    #[test]
    fn listing_keeps_at_most_the_caps_and_counts_the_rest() {
        let (mut acc, mut bytes) = (Listing::default(), 0usize);
        for f in ["a", "b", "c", "d"] {
            take_name(&mut acc, &mut bytes, f, 2, 100);
        }
        assert_eq!(acc, Listing { files: s(&["a", "b"]), more: 2 });
        let (mut acc, mut bytes) = (Listing::default(), 0usize);
        for f in ["aaaa", "bbbb", "c", "dddd"] {
            take_name(&mut acc, &mut bytes, f, 100, 9);
        }
        assert_eq!(acc, Listing { files: s(&["aaaa", "bbbb", "c"]), more: 1 }, "past the byte cap names are only counted");
        assert_eq!(LIST_BYTES_MAX, 2 * 1024 * 1024);
    }

    #[test]
    fn file_list_counts_what_the_listing_left_out() {
        let mut fs = FakeFs::new();
        fs.lists.insert(p("/r"), Ok(s(&["a"])));
        fs.more.insert(p("/r"), 7);
        assert_eq!(
            file_list_block(&[p("/r")], &fs),
            "Files you can read with read_file (absolute paths):\n/r/a\n… 7 more not listed"
        );
    }

    #[test]
    fn reader_in_equals_form_gets_the_file_list() {
        let mut fs = FakeFs::new();
        fs.lists.insert(p("/r"), Ok(s(&["a.rs"])));
        let args = s(&["--agent=mezkaa-reader", "-p", "Look."]);
        let got = prepare(&args, Path::new("/r"), &fs).unwrap();
        assert_eq!(got[2], "Look.\n\nFiles you can read with read_file (absolute paths):\n/r/a.rs");
    }
}
