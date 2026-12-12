//! Everything Mezkaa knows about the external CLIs it orchestrates: how to probe
//! for one, and how to install or upgrade it. One table drives both, so a tool can
//! never appear in the doctor without an install path (or an honest docs link).

use serde::Serialize;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// Ceiling on the login-shell `PATH` probe. Short: it runs before the doctor can
/// render, so a pathological rc file must degrade to the inherited `PATH` fast
/// rather than hang the screen.
const SHELL_PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// Bound for one `login_shell_run` (a tool lookup or `codex mcp list`).
const SHELL_RUN_TIMEOUT: Duration = Duration::from_secs(15);

/// One external tool: how to detect it, and how to get it.
///
/// Empty slices / empty strings mean "none" — it keeps the `const` table below
/// readable, which matters more here than the precision of `Option`.
pub struct ToolSpec {
    pub name: &'static str,
    pub command: &'static str,
    pub category: &'static str,
    pub version_args: &'static [&'static str],
    /// argv to install. Empty = no recipe (the row falls back to `docs_url`).
    pub install: &'static [&'static str],
    /// argv to upgrade. Empty = no recipe.
    pub upgrade: &'static [&'static str],
    pub docs_url: &'static str,
    /// A binary that must exist before the recipe can run (e.g. `brew`).
    pub requires: &'static str,
    /// Directories to search for this tool beyond the inherited `PATH`.
    pub extra_path: &'static [&'static str],
    /// Shown in the row when there is deliberately no button.
    pub note: &'static str,
}

/// Directories a GUI-launched app does not inherit but tools live in anyway.
/// See `CLAUDE.md`: a Tauri app started outside a terminal has a minimal `PATH`.
pub const COMMON_BIN_DIRS: &[&str] =
    &["/opt/homebrew/bin", "/usr/local/bin", "~/.cargo/bin", "~/.local/bin"];

const MAESTRO_DIRS: &[&str] = &["~/.maestro/bin", "/opt/homebrew/bin", "/usr/local/bin"];
const CARGO_DIRS: &[&str] = &["~/.cargo/bin", "/opt/homebrew/bin", "/usr/local/bin"];

/// The official Maestro installer. Idempotent, so upgrade re-runs it.
const MAESTRO_INSTALL: &[&str] = &["/bin/sh", "-c", "curl -Ls https://get.maestro.mobile.dev | bash"];
/// rustup's official bootstrap; `-y` because there is no TTY to answer prompts.
const RUSTUP_INSTALL: &[&str] = &[
    "/bin/sh",
    "-c",
    "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y",
];

pub const TOOLS: &[ToolSpec] = &[
    ToolSpec {
        name: "Git", command: "git", category: "required", version_args: &["--version"],
        install: &["brew", "install", "git"], upgrade: &["brew", "upgrade", "git"],
        docs_url: "https://git-scm.com/downloads", requires: "brew",
        extra_path: COMMON_BIN_DIRS, note: "",
    },
    ToolSpec {
        name: "Node.js", command: "node", category: "required", version_args: &["--version"],
        install: &["brew", "install", "node"], upgrade: &["brew", "upgrade", "node"],
        docs_url: "https://nodejs.org/en/download", requires: "brew",
        extra_path: COMMON_BIN_DIRS, note: "",
    },
    ToolSpec {
        name: "npm", command: "npm", category: "required", version_args: &["--version"],
        install: &[], upgrade: &[],
        docs_url: "https://nodejs.org/en/download", requires: "",
        extra_path: COMMON_BIN_DIRS, note: "ships with Node.js",
    },
    ToolSpec {
        name: "Rust (cargo)", command: "cargo", category: "required", version_args: &["--version"],
        install: RUSTUP_INSTALL, upgrade: &["rustup", "update"],
        docs_url: "https://rustup.rs", requires: "",
        extra_path: CARGO_DIRS, note: "",
    },
    ToolSpec {
        name: "Claude Code", command: "claude", category: "engine", version_args: &["--version"],
        install: &["npm", "i", "-g", "@anthropic-ai/claude-code"],
        upgrade: &["npm", "i", "-g", "@anthropic-ai/claude-code@latest"],
        docs_url: "https://docs.claude.com/en/docs/claude-code/overview", requires: "npm",
        extra_path: COMMON_BIN_DIRS, note: "",
    },
    ToolSpec {
        name: "Codex CLI", command: "codex", category: "engine", version_args: &["--version"],
        install: &["npm", "i", "-g", "@openai/codex"],
        upgrade: &["npm", "i", "-g", "@openai/codex@latest"],
        docs_url: "https://developers.openai.com/codex/cli", requires: "npm",
        extra_path: COMMON_BIN_DIRS, note: "",
    },
    ToolSpec {
        name: "Antigravity CLI", command: "agy", category: "engine", version_args: &["--version"],
        install: &[], upgrade: &[],
        docs_url: "https://antigravity.google", requires: "",
        extra_path: COMMON_BIN_DIRS, note: "",
    },
    ToolSpec {
        name: "Playwright", command: "playwright", category: "qc", version_args: &["--version"],
        install: &["npm", "i", "-g", "playwright"],
        upgrade: &["npm", "i", "-g", "playwright@latest"],
        docs_url: "https://playwright.dev/docs/intro", requires: "npm",
        extra_path: COMMON_BIN_DIRS, note: "",
    },
    ToolSpec {
        name: "Maestro", command: "maestro", category: "qc", version_args: &["--version"],
        install: MAESTRO_INSTALL, upgrade: MAESTRO_INSTALL,
        docs_url: "https://docs.maestro.dev/getting-started/installing-maestro", requires: "",
        extra_path: MAESTRO_DIRS, note: "",
    },
    ToolSpec {
        name: "Android adb", command: "adb", category: "platform", version_args: &["--version"],
        install: &[], upgrade: &[],
        docs_url: "https://developer.android.com/tools/releases/platform-tools", requires: "",
        extra_path: &["~/Library/Android/sdk/platform-tools", "/opt/homebrew/bin", "/usr/local/bin"],
        note: "part of the Android SDK",
    },
    ToolSpec {
        name: "Xcode tools", command: "xcrun", category: "platform", version_args: &["--version"],
        install: &[], upgrade: &[],
        docs_url: "https://developer.apple.com/xcode/", requires: "",
        extra_path: &["/usr/bin"], note: "part of Xcode",
    },
];

/// True when this platform has install recipes at all. Recipes are macOS-shaped
/// (brew, the maestro curl); shipping untested apt/winget variants would be worse
/// than an honest "not supported here".
pub fn platform_supported() -> bool {
    cfg!(target_os = "macos")
}

pub fn find_spec(command: &str) -> Option<&'static ToolSpec> {
    TOOLS.iter().find(|t| t.command == command)
}

/// `~` → `$HOME`. The table is `const`, so it cannot hold an expanded path.
pub fn expand_home(dir: &str) -> String {
    match dir.strip_prefix("~/") {
        Some(rest) => {
            let home = std::env::var("HOME").unwrap_or_default();
            format!("{home}/{rest}")
        }
        None => dir.to_string(),
    }
}

/// The user's real `PATH`, learned once from their login shell.
///
/// Two problems make a hardcoded directory list insufficient. A GUI-launched app
/// inherits a minimal `PATH` (see CLAUDE.md), and version managers — nvm, fnm,
/// volta, asdf — put the real toolchain in a version-stamped directory
/// (`~/.nvm/versions/node/v23.7.0/bin`) that no fixed list can predict. Asking
/// the login shell is the only way to see what the user's terminal sees.
///
/// `None` if the shell cannot be run or prints nothing usable; callers fall back
/// to the inherited `PATH`.
fn login_shell_path() -> Option<&'static str> {
    static CACHE: OnceLock<Option<String>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
            // `-i` because version managers initialise in `.zshrc`/`.bashrc`, which a
            // non-interactive login shell never reads. stdin is null and the wait is
            // bounded so an interactive rc file cannot block startup forever.
            let child = std::process::Command::new(&shell)
                .args(["-lic", "echo $PATH"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .ok();
            let mut child = child?;
            let deadline = Instant::now() + SHELL_PROBE_TIMEOUT;
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Err(_) => return None,
                    Ok(None) if Instant::now() > deadline => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return None;
                    }
                    Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                }
            }
            let out = child.wait_with_output().ok()?;
            parse_shell_path(&String::from_utf8_lossy(&out.stdout))
        })
        .as_deref()
}

/// `s` as one single-quoted shell word: a name from project config can never
/// inject shell syntax (`'` becomes `'\''`).
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Run `script` in the user's interactive login shell (the PATH their terminal
/// sees), returning whether it exited 0 and its stdout. `None` if the shell
/// cannot be run or outlives a bounded wait. `script` must already be safe
/// (quote any config-derived word with [`sh_quote`]).
pub fn login_shell_run(script: &str) -> Option<(bool, String)> {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
    let mut child = std::process::Command::new(&shell)
        .args(["-lic", script])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + SHELL_RUN_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Err(_) => return None,
            Ok(None) if Instant::now() > deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    let out = child.wait_with_output().ok()?;
    Some((out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned()))
}

/// A login shell may print a banner, so take the last line that actually looks
/// like a `PATH` rather than assuming the output is one clean line.
fn parse_shell_path(raw: &str) -> Option<String> {
    raw.lines()
        .map(str::trim)
        .filter(|l| l.starts_with('/') && l.contains('/'))
        .next_back()
        .map(str::to_string)
}

/// `PATH` to hand a child process, so tools that shell out (npm → node, maestro →
/// adb) resolve against the user's real toolchain rather than a GUI launch's
/// minimal inheritance.
pub fn child_path() -> String {
    match login_shell_path() {
        Some(p) => p.to_string(),
        None => std::env::var("PATH").unwrap_or_default(),
    }
}

/// The login shell's `PATH` first, then every inherited directory it lacks, in order.
/// With no login `PATH`, the inherited one as it is.
pub fn merged_path(login: Option<&str>, inherited: &str) -> String {
    let Some(login) = login else { return inherited.to_string() };
    let mut dirs: Vec<&str> = login.split(':').filter(|d| !d.is_empty()).collect();
    for d in inherited.split(':').filter(|d| !d.is_empty()) {
        if !dirs.contains(&d) {
            dirs.push(d);
        }
    }
    dirs.join(":")
}

/// Make Mezkaa's own `PATH` the user's login-shell `PATH` (plus what it inherited), so every
/// child started by name finds the user's tools. An app opened from Finder inherits only
/// `/usr/bin:/bin:/usr/sbin:/sbin`, where `claude` and `codex` are not, so a bare
/// `Command::new("claude")` (as `engine::available_engines` runs) failed in the installed app
/// though `tauri dev` found it. Called first in `run()`, before any thread starts.
pub fn adopt_login_path() {
    let inherited = std::env::var("PATH").unwrap_or_default();
    let merged = merged_path(login_shell_path(), &inherited);
    if !merged.is_empty() && merged != inherited {
        std::env::set_var("PATH", merged);
    }
}

/// The directories to search for a tool, in precedence order: what the user's
/// shell would run first, then tool-specific fallbacks, then whatever this
/// process inherited.
///
/// The shell's `PATH` leads deliberately. Searching our own list first once made
/// preflight report a stale `/usr/local/bin/node` v20 over the nvm v23 the user
/// actually runs — the doctor must agree with the terminal. `extra` still matters
/// for a tool just installed into a directory the user's profile has not picked
/// up yet (`~/.maestro/bin`), which is the case that made it necessary.
fn search_dirs(extra: &[&str]) -> Vec<String> {
    let shell = login_shell_path().unwrap_or_default();
    let inherited = std::env::var("PATH").unwrap_or_default();
    shell
        .split(':')
        .map(str::to_string)
        .chain(extra.iter().map(|d| expand_home(d)))
        .chain(inherited.split(':').map(str::to_string))
        .filter(|d| !d.is_empty())
        .collect()
}

/// Find an executable by name. We resolve to an absolute path ourselves rather
/// than relying on the child's `PATH` — that keeps lookup behavior explicit and
/// testable.
pub fn resolve_binary(name: &str, extra: &[&str]) -> Option<PathBuf> {
    if name.contains('/') {
        let p = PathBuf::from(name);
        return p.exists().then_some(p);
    }
    resolve_binary_in(&search_dirs(extra), name)
}

/// Absolute path for a tool the orchestrator is about to spawn, falling back to
/// the bare name so the caller's own "spawn failed" error still surfaces.
///
/// Without this the doctor and the orchestrator disagree: preflight would report
/// `maestro` as found (it searches the user's real `PATH`) while a QC run failed
/// with "spawn maestro: not found" (it did not).
pub fn resolve_tool_bin(name: &str) -> PathBuf {
    resolve_binary(name, COMMON_BIN_DIRS).unwrap_or_else(|| PathBuf::from(name))
}

/// The search itself, over an explicit directory list: first match wins.
pub fn resolve_binary_in(dirs: &[String], name: &str) -> Option<PathBuf> {
    dirs.iter()
        .map(|d| PathBuf::from(d).join(name))
        .find(|c| is_executable(c))
}

#[cfg(unix)]
fn is_executable(p: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(p: &std::path::Path) -> bool {
    p.is_file()
}

/// Probe one tool: run `<cmd> <version_args>` and keep the first line of output.
pub fn check_tool(spec: &ToolSpec) -> ToolStatus {
    let supported = platform_supported();
    let requires_missing = if !spec.requires.is_empty()
        && resolve_binary(spec.requires, COMMON_BIN_DIRS).is_none()
    {
        spec.requires.to_string()
    } else {
        String::new()
    };
    // `agy` runs as every plain `agy` command does: in Mezkaa's own empty folder, never the
    // temp tree, and with its self-update off (`engine::agy_plain_command`).
    let command = |bin: &std::path::Path| {
        if spec.command == "agy" {
            crate::engine::agy_plain_command(bin)
        } else {
            Ok(std::process::Command::new(bin))
        }
    };
    let (found, version) = match resolve_binary(spec.command, spec.extra_path) {
        Some(bin) => match command(&bin).and_then(|mut c| {
            c.args(spec.version_args).env("PATH", child_path()).output().map_err(|e| e.to_string())
        }) {
            Ok(out) if out.status.success() => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                let text = if stdout.trim().is_empty() {
                    String::from_utf8_lossy(&out.stderr).to_string()
                } else {
                    stdout.to_string()
                };
                (true, text.lines().next().unwrap_or("").trim().to_string())
            }
            _ => (false, String::new()),
        },
        None => (false, String::new()),
    };
    let show = |argv: &[&str]| -> String {
        if !supported || argv.is_empty() { String::new() } else { display_command(argv) }
    };
    ToolStatus {
        name: spec.name.into(),
        command: spec.command.into(),
        category: spec.category.into(),
        found,
        version,
        note: spec.note.into(),
        docs_url: spec.docs_url.into(),
        install_display: show(spec.install),
        upgrade_display: show(spec.upgrade),
        requires_missing,
        supported,
    }
}

/// The command as a human would type it. `sh -c "…"` shows the inner script,
/// because that string — not the `sh` wrapper — is what the user is consenting to.
pub fn display_command(argv: &[&str]) -> String {
    if argv.len() == 3 && (argv[0] == "/bin/sh" || argv[0] == "sh") && argv[1] == "-c" {
        return argv[2].to_string();
    }
    argv.join(" ")
}

pub fn probe_all() -> Vec<ToolStatus> {
    TOOLS.iter().map(check_tool).collect()
}

/// What the UI renders for one row.
#[derive(Clone, Serialize)]
pub struct ToolStatus {
    pub name: String,
    pub command: String,
    pub category: String,
    pub found: bool,
    pub version: String,
    pub note: String,
    pub docs_url: String,
    /// Verbatim command shown in the confirm sheet. Empty = no button.
    pub install_display: String,
    pub upgrade_display: String,
    /// The prerequisite binary that is missing, or empty when satisfied.
    pub requires_missing: String,
    /// False when this platform has no recipes at all.
    pub supported: bool,
}

use std::io::{BufRead, BufReader};
use std::sync::mpsc;

/// Ceiling for one install. Generous — a cold `brew install node` genuinely takes
/// minutes — but finite, so a stalled `curl` cannot wedge the row forever.
pub const INSTALL_TIMEOUT: Duration = Duration::from_secs(900);

/// Run a command, streaming stdout and stderr to `on_line` in arrival order.
///
/// Both pipes are drained by their own thread into one channel: an installer
/// interleaves progress across both, and a log that drops half of it is worse than
/// no log. Returns Err carrying the child's own diagnostic on non-zero exit.
pub fn run_streaming(
    argv: &[String],
    timeout: Duration,
    on_line: &mut dyn FnMut(&str),
) -> Result<(), String> {
    let bin = resolve_binary(&argv[0], COMMON_BIN_DIRS)
        .ok_or_else(|| format!("{} not found on PATH", argv[0]))?;

    let mut child = std::process::Command::new(&bin)
        .args(&argv[1..])
        // The installer shells out itself (`npm` runs `node`, the maestro script
        // runs `curl`); without the user's real PATH it would resolve those
        // against a GUI launch's minimal inheritance.
        .env("PATH", child_path())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn {}: {e}", argv[0]))?;

    let (tx, rx) = mpsc::channel::<(bool, String)>();
    let stdout = child.stdout.take().ok_or("no stdout pipe")?;
    let stderr = child.stderr.take().ok_or("no stderr pipe")?;
    for (is_err, pipe) in [(false, Box::new(stdout) as Box<dyn std::io::Read + Send>),
                           (true, Box::new(stderr) as Box<dyn std::io::Read + Send>)] {
        let tx = tx.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                if tx.send((is_err, line)).is_err() {
                    break;
                }
            }
        });
    }
    drop(tx);

    // Keep the tail of each pipe so a failure can name itself.
    let (mut out_tail, mut err_tail) = (Vec::new(), Vec::new());
    let deadline = Instant::now() + timeout;
    loop {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok((is_err, line)) => {
                on_line(&line);
                let tail = if is_err { &mut err_tail } else { &mut out_tail };
                tail.push(line);
                if tail.len() > 40 {
                    tail.remove(0);
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            // Reap it: `Child` has no reaping `Drop`, so a kill without a wait
            // leaves a zombie until the app exits. `wait` returns promptly here
            // because the child is already killed.
            let _ = child.wait();
            return Err(format!("{} timed out after {}s", argv[0], timeout.as_secs()));
        }
    }

    // The recv loop can exit via `Disconnected` before the child itself has exited
    // (its pipes closing is not proof of that) — poll `try_wait` against the same
    // deadline instead of an unguarded `wait`, so a child that closes its pipes but
    // lingers can't turn the promised timeout into an unbounded block.
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() > deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("{} timed out after {}s", argv[0], timeout.as_secs()));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(format!("wait {}: {e}", argv[0])),
        }
    };
    if status.success() {
        return Ok(());
    }
    match failure_line(&err_tail.join("\n"), &out_tail.join("\n")) {
        Some(line) => Err(line),
        None => Err(format!("{} exited with {status}", argv[0])),
    }
}

/// The most diagnostic line of a failed CLI's output: a line naming the failure if
/// there is one, else the last line it printed. Tools report *why* they failed in
/// their output — an exit status alone cannot be acted on.
pub fn failure_line(stderr: &str, stdout: &str) -> Option<String> {
    const MARKERS: [&str; 5] = ["error", "failed", "failure", "not found", "timeout"];
    for text in [stderr, stdout] {
        let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        if lines.is_empty() {
            continue;
        }
        let hit = lines.iter().find(|l| {
            let lower = l.to_lowercase();
            MARKERS.iter().any(|m| lower.contains(m))
        });
        return Some(hit.copied().unwrap_or_else(|| lines[lines.len() - 1]).to_string());
    }
    None
}

/// One line of install progress, or the terminal result. The `command` field lets
/// the UI route the line to the right row and ignore a run it has navigated past.
#[derive(Clone, Serialize)]
pub struct InstallEvent {
    pub command: String,
    /// `"line"` while streaming, then exactly one `"done"` or `"error"`.
    pub phase: String,
    pub line: String,
    /// The re-probed tool, carried on `"done"` so the row updates itself.
    pub tool: Option<ToolStatus>,
}

/// Resolve a tool identifier to the argv that installs or upgrades it, or an error
/// a user can act on. Pure — no spawning — so the whole decision table is testable.
pub fn plan_install_with(
    command: &str,
    upgrade: bool,
    have: &dyn Fn(&str) -> bool,
) -> Result<Vec<String>, String> {
    let spec = find_spec(command).ok_or_else(|| format!("unknown tool: {command}"))?;
    if !platform_supported() {
        return Err(format!("no install recipe for this platform — see {}", spec.docs_url));
    }
    let argv = if upgrade { spec.upgrade } else { spec.install };
    if argv.is_empty() {
        return Err(format!("{} has no install recipe — see {}", spec.name, spec.docs_url));
    }
    if !spec.requires.is_empty() && !have(spec.requires) {
        let where_to_get = if spec.requires == "brew" { "https://brew.sh" } else { spec.docs_url };
        return Err(format!(
            "{} is required to install {} — {}",
            spec.requires, spec.name, where_to_get
        ));
    }
    Ok(argv.iter().map(|s| s.to_string()).collect())
}

/// [`plan_install_with`] against the real filesystem.
pub fn plan_install(command: &str, upgrade: bool) -> Result<Vec<String>, String> {
    plan_install_with(command, upgrade, &|b| resolve_binary(b, COMMON_BIN_DIRS).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_has_no_duplicate_commands() {
        let mut seen = std::collections::HashSet::new();
        for t in TOOLS {
            assert!(seen.insert(t.command), "duplicate command in TOOLS: {}", t.command);
        }
    }

    /// A row must never be a dead end: it either installs, or it tells you where
    /// to go. `note` covers the deliberate third case (npm ships with Node).
    #[test]
    fn every_tool_offers_a_recipe_or_a_docs_url_or_a_note() {
        for t in TOOLS {
            let has_recipe = !t.install.is_empty();
            assert!(
                has_recipe || !t.docs_url.is_empty() || !t.note.is_empty(),
                "{} is a dead end: no recipe, no docs_url, no note",
                t.name
            );
        }
    }

    #[test]
    fn every_recipe_names_a_real_action() {
        for t in TOOLS {
            if !t.install.is_empty() {
                assert!(t.install.len() >= 2, "{}: install argv looks truncated", t.name);
            }
            if !t.upgrade.is_empty() {
                assert!(t.upgrade.len() >= 2, "{}: upgrade argv looks truncated", t.name);
            }
        }
    }

    #[test]
    fn tools_table_has_agy_not_gemini() {
        assert!(find_spec("gemini").is_none());
        let a = find_spec("agy").expect("agy must be in TOOLS");
        assert_eq!((a.name, a.command, a.category), ("Antigravity CLI", "agy", "engine"));
        assert_eq!(a.version_args, &["--version"]);
        assert!(a.install.is_empty() && a.upgrade.is_empty(), "no installer was verified");
        assert_eq!(a.docs_url, "https://antigravity.google");
    }

    #[test]
    fn maestro_is_in_the_table_with_a_recipe() {
        let m = find_spec("maestro").expect("maestro must be in TOOLS");
        assert!(!m.install.is_empty(), "maestro needs an install recipe");
        assert!(
            m.extra_path.iter().any(|d| d.contains(".maestro")),
            "maestro installs to ~/.maestro/bin — probing must look there"
        );
    }

    #[test]
    fn find_spec_rejects_an_unknown_command() {
        assert!(find_spec("definitely-not-a-tool").is_none());
    }

    #[test]
    fn expand_home_replaces_the_tilde() {
        let home = std::env::var("HOME").unwrap();
        assert_eq!(expand_home("~/.maestro/bin"), format!("{home}/.maestro/bin"));
        assert_eq!(expand_home("/opt/homebrew/bin"), "/opt/homebrew/bin");
    }

    /// Make `name` an executable stub in `dir` and return its path.
    fn stub(dir: &std::path::Path, name: &str) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let p = dir.join(name);
        std::fs::write(&p, "#!/bin/sh\necho stub\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        p
    }

    #[test]
    fn merged_path_puts_the_login_path_first_and_keeps_the_rest() {
        let finder = "/usr/bin:/bin:/usr/sbin:/sbin";
        assert_eq!(
            merged_path(Some("/Users/u/.local/bin:/opt/homebrew/bin:/usr/bin:/bin"), finder),
            "/Users/u/.local/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin"
        );
        // A terminal's extra entries (npm's node_modules/.bin) stay, after the login PATH.
        assert_eq!(merged_path(Some("/a:/b"), "/x/node_modules/.bin:/b::"), "/a:/b:/x/node_modules/.bin");
        assert_eq!(merged_path(None, finder), finder);
    }

    #[test]
    fn run_adopts_the_login_path_before_anything_else() {
        let lib = include_str!("lib.rs");
        let run = &lib[lib.find("pub fn run() {").unwrap()..];
        let adopt = run.find("tools::adopt_login_path();").expect("run() adopts the login PATH");
        assert!(adopt < run.find("tauri::generate_context!()").unwrap(), "first in run()");
        assert_eq!(lib.matches("tools::adopt_login_path();").count(), 1);
    }

    #[test]
    fn resolve_binary_in_takes_the_first_dir_that_has_it() {
        let root = std::env::temp_dir().join(format!("mezkaa_prec_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (first, second) = (root.join("first"), root.join("second"));
        let wanted = stub(&first, "sometool");
        stub(&second, "sometool");
        let dirs = vec![
            first.to_string_lossy().to_string(),
            second.to_string_lossy().to_string(),
        ];
        assert_eq!(resolve_binary_in(&dirs, "sometool"), Some(wanted));
        // Reversing precedence must pick the other copy — this is the ordering
        // that decides whether a stale binary can shadow the real toolchain.
        let reversed: Vec<String> = dirs.into_iter().rev().collect();
        assert_eq!(resolve_binary_in(&reversed, "sometool"), Some(second.join("sometool")));
        assert_eq!(resolve_binary_in(&reversed, "absent-tool"), None);
    }

    #[test]
    fn parse_shell_path_takes_the_last_path_looking_line() {
        // A login shell may greet you before answering.
        let noisy = "Welcome to your shell!\nsome banner\n/opt/homebrew/bin:/usr/bin:/bin\n";
        assert_eq!(parse_shell_path(noisy).unwrap(), "/opt/homebrew/bin:/usr/bin:/bin");
        assert_eq!(parse_shell_path("/usr/bin:/bin").unwrap(), "/usr/bin:/bin");
        assert!(parse_shell_path("").is_none());
        assert!(parse_shell_path("command not found\n").is_none(), "must reject non-PATH noise");
    }

    #[test]
    fn child_path_is_never_empty_on_a_normal_machine() {
        // Either the login shell answered or we fell back to the inherited PATH;
        // handing a child an empty PATH would break every tool that shells out.
        assert!(child_path().contains('/'), "got: {}", child_path());
    }

    #[test]
    fn resolve_binary_finds_an_executable_in_an_extra_dir() {
        let dir = std::env::temp_dir().join(format!("mezkaa_tools_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let stub = dir.join("faketool");
        std::fs::write(&stub, "#!/bin/sh\necho v1.2.3\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let dirs = [dir.to_string_lossy().to_string()];
        let refs: Vec<&str> = dirs.iter().map(|s| s.as_str()).collect();
        assert_eq!(resolve_binary("faketool", &refs), Some(stub));
        assert_eq!(resolve_binary("nope-not-here", &refs), None);
    }

    #[test]
    fn check_tool_reports_version_from_an_extra_dir() {
        let dir = std::env::temp_dir().join(format!("mezkaa_probe_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let stub = dir.join("faketool");
        std::fs::write(&stub, "#!/bin/sh\necho 'faketool 9.9.9'\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let leaked: &'static str = Box::leak(dir.to_string_lossy().to_string().into_boxed_str());
        let dirs: &'static [&'static str] = Box::leak(vec![leaked].into_boxed_slice());
        let spec = ToolSpec {
            name: "Fake",
            command: "faketool",
            category: "qc",
            version_args: &["--version"],
            install: &[],
            upgrade: &[],
            docs_url: "https://example.invalid",
            requires: "",
            extra_path: dirs,
            note: "",
        };
        let st = check_tool(&spec);
        assert!(st.found, "stub on extra_path must be found");
        assert_eq!(st.version, "faketool 9.9.9");
    }

    #[test]
    fn check_tool_reports_a_missing_tool_without_panicking() {
        let spec = ToolSpec {
            name: "Ghost",
            command: "mezkaa-ghost-binary",
            category: "qc",
            version_args: &["--version"],
            install: &[],
            upgrade: &[],
            docs_url: "https://example.invalid",
            requires: "",
            extra_path: &[],
            note: "",
        };
        let st = check_tool(&spec);
        assert!(!st.found);
        assert_eq!(st.version, "");
        assert_eq!(st.docs_url, "https://example.invalid");
    }

    #[test]
    fn probe_all_covers_the_whole_table() {
        assert_eq!(probe_all().len(), TOOLS.len());
    }

    use std::time::Duration;

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn run_streaming_captures_both_pipes_in_order() {
        let mut lines: Vec<String> = Vec::new();
        let r = run_streaming(
            &argv(&["/bin/sh", "-c", "echo one; echo two >&2; echo three"]),
            Duration::from_secs(10),
            &mut |l| lines.push(l.to_string()),
        );
        assert!(r.is_ok(), "expected success, got {r:?}");
        assert_eq!(lines.len(), 3, "all three lines must surface: {lines:?}");
        assert!(lines.contains(&"one".to_string()));
        assert!(lines.contains(&"two".to_string()), "stderr must stream too");
        assert!(lines.contains(&"three".to_string()));
    }

    #[test]
    fn run_streaming_maps_nonzero_exit_to_a_diagnostic_line() {
        let mut lines: Vec<String> = Vec::new();
        let e = run_streaming(
            &argv(&["/bin/sh", "-c", "echo 'Error: no such formula' >&2; exit 1"]),
            Duration::from_secs(10),
            &mut |l| lines.push(l.to_string()),
        )
        .unwrap_err();
        assert!(e.contains("no such formula"), "error must carry the tool's own words: {e}");
    }

    #[test]
    fn run_streaming_falls_back_when_the_child_says_nothing() {
        let e = run_streaming(&argv(&["/bin/sh", "-c", "exit 3"]), Duration::from_secs(10), &mut |_| {})
            .unwrap_err();
        assert!(e.contains("exit"), "a silent failure still needs a message: {e}");
    }

    #[test]
    fn run_streaming_kills_a_hung_child() {
        let e = run_streaming(
            &argv(&["/bin/sh", "-c", "sleep 30"]),
            Duration::from_millis(300),
            &mut |_| {},
        )
        .unwrap_err();
        assert!(e.to_lowercase().contains("timed out"), "got: {e}");
    }

    #[test]
    fn run_streaming_reports_a_missing_binary() {
        let e = run_streaming(&argv(&["mezkaa-no-such-binary"]), Duration::from_secs(5), &mut |_| {})
            .unwrap_err();
        assert!(e.contains("not found"), "got: {e}");
    }

    #[test]
    fn failure_line_prefers_the_diagnostic_over_the_banner() {
        let stdout = "Running on emulator-5554\n\nElement not found: Sign in\n";
        assert_eq!(failure_line("", stdout).unwrap(), "Element not found: Sign in");
    }

    #[test]
    fn failure_line_falls_back_to_last_line_and_reads_stderr_first() {
        assert_eq!(failure_line("boom\n", "ignored\n").unwrap(), "boom");
        assert_eq!(failure_line("", "step one\nstep two\n").unwrap(), "step two");
        assert!(failure_line("", "   \n\n").is_none());
    }

    #[test]
    fn plan_install_returns_the_recipe_argv() {
        let a = plan_install_with("maestro", false, &|_| true).unwrap();
        assert_eq!(a[0], "/bin/sh");
        assert!(a[2].contains("get.maestro.mobile.dev"), "got: {a:?}");
    }

    #[test]
    fn plan_install_picks_the_upgrade_argv() {
        let a = plan_install_with("claude", true, &|_| true).unwrap();
        assert!(a.last().unwrap().ends_with("@latest"), "got: {a:?}");
    }

    #[test]
    fn plan_install_rejects_an_unknown_tool() {
        let e = plan_install_with("rm-rf-slash", false, &|_| true).unwrap_err();
        assert!(e.contains("unknown tool"), "got: {e}");
    }

    #[test]
    fn plan_install_explains_a_tool_with_no_recipe() {
        let e = plan_install_with("adb", false, &|_| true).unwrap_err();
        assert!(e.contains("developer.android.com"), "must point at the docs: {e}");
    }

    #[test]
    fn plan_install_names_a_missing_prerequisite() {
        let e = plan_install_with("node", false, &|b| b != "brew").unwrap_err();
        assert!(e.contains("brew"), "got: {e}");
        assert!(e.contains("brew.sh"), "must tell the user where to get it: {e}");
    }

    #[test]
    fn install_event_serializes_the_shape_the_ui_expects() {
        let ev = InstallEvent {
            command: "maestro".into(),
            phase: "line".into(),
            line: "Downloading…".into(),
            tool: None,
        };
        let json = serde_json::to_string(&ev).unwrap();
        assert!(json.contains("\"command\":\"maestro\""), "got: {json}");
        assert!(json.contains("\"phase\":\"line\""), "got: {json}");
        assert!(json.contains("\"tool\":null"), "tool must be null off the done event: {json}");
    }
}
