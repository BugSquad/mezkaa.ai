//! Expanded pre-flight before every session: tools on the login-shell PATH,
//! a writable worktree directory, which engines can open the linked designs (a
//! server the user ticked as a design server, `design_servers`), and
//! which hooks and plugins every worker runs. Blocking findings join the
//! session's pre-flight issues; warnings and info become timeline lines. Side
//! effects (the login shell) sit behind [`LoginShell`] so the checks are
//! unit-tested against a fake.

use crate::design_servers::{is_design, DesignServers};
use crate::outcome::StreamSignals;
use serde::Serialize;
use std::collections::HashMap;
use std::path::Path;

#[derive(Default, Debug, Serialize)]
pub struct PreflightReport {
    /// Problems that stop the session from starting.
    pub blocking: Vec<String>,
    pub warnings: Vec<String>,
    pub info: Vec<String>,
    /// Engine → can it open the linked designs: one of its listed servers is a
    /// design server (`design_servers::is_design`) and (Claude) connected or pending.
    pub design_access: HashMap<String, bool>,
    /// Engine → the MCP server names the sign-in check listed, as printed, in
    /// order (claude only, and only when it was probed).
    pub mcp_servers: HashMap<String, Vec<String>>,
}

/// The user's login shell, as their terminal sees it.
pub trait LoginShell {
    /// Is `tool` a command on the login-shell PATH?
    fn which(&self, tool: &str) -> bool;
    /// Output of `codex mcp list --json` with apps and plugins off, as a Codex
    /// worker on a design ticket runs (empty when it cannot be run).
    fn codex_mcp_list(&self) -> String {
        String::new()
    }
}

/// `$SHELL -lic 'command -v <tool>'`, with `tool` single-quoted so a name from
/// project config can never inject shell syntax.
pub struct RealLoginShell;

fn which_script(tool: &str) -> String {
    format!("command -v {}", crate::tools::sh_quote(tool))
}

impl LoginShell for RealLoginShell {
    fn which(&self, tool: &str) -> bool {
        crate::tools::login_shell_run(&which_script(tool)).is_some_and(|(ok, _)| ok)
    }

    fn codex_mcp_list(&self) -> String {
        crate::tools::login_shell_run(CODEX_MCP_LIST).map(|(_, out)| out).unwrap_or_default()
    }
}

/// The fixed listing pre-flight runs: what a Codex worker can keep on (ruling R1, path A).
const CODEX_MCP_LIST: &str = "codex mcp list --json --disable apps --disable plugins";

/// The JSON array in the login shell's output of the Codex listing: an rc file's
/// banner may print before or after it, and may hold brackets itself. From the
/// first `[` whose slice to the last `]` reads as a JSON array; else from the
/// first `[` to the last `]`; the text as it is when there is no such pair (the
/// reader then refuses it, which counts as no listing).
fn listing_json(out: &str) -> &str {
    let Some(end) = out.rfind(']') else { return out };
    let starts = || out.char_indices().filter(|&(i, c)| c == '[' && i < end).map(|(i, _)| i);
    starts()
        .find(|&i| serde_json::from_str::<Vec<serde_json::Value>>(&out[i..=end]).is_ok())
        .or_else(|| starts().next())
        .map_or(out, |i| &out[i..=end])
}

/// The warning at Start when the board has a design ticket and no engine can open the designs.
pub const NO_DESIGN_ENGINE: &str =
    "No selected engine can open the linked designs; tickets with design links will be built from text only.";

/// Does `cmd` use shell syntax a whitespace split cannot read: quotes,
/// backticks, `$(`, parentheses, `&&`, `||`, `;`, a pipe, a redirect or a
/// backslash (Ruling R29)? (`(` covers `$(`, and `|` covers `||`.)
pub fn has_shell_syntax(cmd: &str) -> bool {
    cmd.contains(['\'', '"', '`', '(', ')', ';', '|', '<', '>', '\\']) || cmd.contains("&&")
}

/// The program word of a check command, skipping leading `KEY=VALUE`
/// assignments: `JAVA_HOME=/x ./gradlew test` gives `["./gradlew"]`. A command
/// with shell syntax gives none (Ruling R29): a whitespace split would read
/// `FOO='two words' npm test` as the tool `words'`, so it is left to the
/// check run, which shows any missing tool.
pub fn command_tools(cmd: &str) -> Vec<String> {
    if has_shell_syntax(cmd) {
        return Vec::new();
    }
    let is_assignment = |w: &str| {
        w.split_once('=').is_some_and(|(k, _)| {
            !k.is_empty()
                && !k.starts_with(|c: char| c.is_ascii_digit())
                && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
    };
    cmd.split_whitespace().find(|w| !is_assignment(w)).map(str::to_string).into_iter().collect()
}

/// Run every pre-flight check. `probes` are each engine's liveness probe
/// signals (claude's carry its MCP servers, hooks and plugins); `design` is the
/// stored design servers (the user's ticks).
pub fn run(
    roots: &[String],
    engines: &[String],
    probes: &[(String, StreamSignals)],
    board_has_design: bool,
    design: &DesignServers,
    shell: &dyn LoginShell,
) -> PreflightReport {
    let mut report = PreflightReport::default();
    let mut found: HashMap<String, bool> = HashMap::new();
    let mut on_path = |tool: &str| *found.entry(tool.to_string()).or_insert_with(|| shell.which(tool));

    for root in roots {
        let mut tools = vec!["git".to_string(), "gh".to_string()];
        if let Ok(cfg) = crate::config::load(Path::new(root)) {
            for cmd in cfg.checks.init.iter().chain(&cfg.checks.commands) {
                if has_shell_syntax(cmd) {
                    report.info.push(format!(
                        "{root}: tools in `{cmd}` are not pre-checked (shell syntax); the check run will show any missing tool"
                    ));
                    continue;
                }
                for t in command_tools(cmd) {
                    if !tools.contains(&t) {
                        tools.push(t);
                    }
                }
            }
        }
        for tool in tools {
            // Any program word with a `/` is a path, never a PATH lookup.
            let present = if tool.contains('/') {
                Path::new(root).join(&tool).exists()
            } else {
                on_path(&tool)
            };
            if !present {
                report.blocking.push(format!("{root}: {tool} not found on the login shell PATH"));
            }
        }
        if let Err(e) = check_worktree_writable(Path::new(root)) {
            report.blocking.push(format!("{root}: cannot write .mezkaa/wt ({e})"));
        }
    }

    let signals_of = |engine: &str| probes.iter().find(|(e, _)| e == engine).map(|(_, s)| s);
    let codex_list = if engines.iter().any(|e| e == "codex") { Some(shell.codex_mcp_list()) } else { None };
    for engine in engines {
        let has = match engine.as_str() {
            // `pending` counts: the init event is printed while MCP servers are still connecting.
            "claude" => signals_of("claude").is_some_and(|s| {
                s.mcp_servers.iter().any(|(name, status)| {
                    is_design(design, "claude", name) && (status == "connected" || status == "pending")
                })
            }),
            // A listing that does not read counts as none.
            "codex" => codex_list.as_deref().is_some_and(|l| {
                crate::engine::codex_mcp_enabled_names(listing_json(l)).is_ok_and(|on| on.iter().any(|n| is_design(design, "codex", n)))
            }),
            // A ticked, listed Antigravity server whose name a rule can carry (from Settings' listing).
            "agy" => !crate::design_servers::agy_reach(design).0.is_empty(),
            _ => false,
        };
        report.design_access.insert(engine.clone(), has);
    }
    if let Some(s) = signals_of("claude") {
        report.mcp_servers.insert("claude".into(), s.mcp_servers.iter().map(|(n, _)| n.clone()).collect());
    }
    if board_has_design && !report.design_access.values().any(|&h| h) {
        report.warnings.push(NO_DESIGN_ENGINE.into());
    }

    if let Some(s) = signals_of("claude") {
        if !s.hook_names.is_empty() {
            report.info.push(format!("claude runs these session-start hooks in every worker: {}", s.hook_names.join(", ")));
        }
        if !s.plugins.is_empty() {
            report.info.push(format!("plugins: {}", s.plugins.join(", ")));
        }
    }
    report
}

/// The one-line, non-blocking warning shown at Start when a single engine is
/// left (of the engines the roles name, after the login probes): its reviews are done
/// by the engine that wrote the code.
pub fn single_engine_info(engines: &[String]) -> Option<String> {
    match engines {
        [only] => Some(format!(
            "Only {only} is enabled: reviews are done by the same engine that wrote the code, which catches less. Enable a second engine in each component's settings for independent review."
        )),
        _ => None,
    }
}

/// One non-blocking line when the Orchestrator and the Munazir are the same
/// engine (so the debate partner is not independent).
pub fn same_engine_info(roles: &crate::orchestrator::Roles) -> Vec<String> {
    if roles.orchestrator == roles.munazir {
        vec![format!(
            "The Orchestrator and the Munazir are both {}: its plan is challenged by the same engine that wrote it, which catches less. Enable a second engine for an independent challenge.",
            roles.orchestrator
        )]
    } else {
        Vec::new()
    }
}

/// One non-blocking line when an implementer's stories can only be reviewed
/// by itself: the reviewers hold no engine but that implementer. With a single
/// engine, `single_engine_info` already says so.
pub fn self_review_info(roles: &crate::orchestrator::Roles, engines: &[String]) -> Vec<String> {
    if engines.len() < 2 {
        return Vec::new();
    }
    let alone: Vec<&str> = roles
        .implementers
        .iter()
        .filter(|i| roles.reviewers.iter().all(|r| r == *i))
        .map(String::as_str)
        .collect();
    if alone.is_empty() {
        return Vec::new();
    }
    vec![format!(
        "Reviewers = [{}]: {} reviews its own work, which catches less. Add another reviewer engine in Settings → Engine roles for independent review.",
        roles.reviewers.join(", "),
        alone.join(" and ")
    )]
}

/// The blocking line when Antigravity holds one of the run's `roles` and its fence self-test
/// has not passed (`fence`: `agy_selftest::fence_ok`'s answer). None otherwise.
pub fn agy_fence_lines(roles: &crate::orchestrator::Roles, fence: &Result<(), String>) -> Vec<String> {
    let Err(why) = fence else { return Vec::new() };
    let is = |e: &String| e == "agy";
    let held: Vec<&str> = [
        (roles.orchestrator == "agy", "the Orchestrator"),
        (roles.munazir == "agy", "the Munazir"),
        (roles.implementers.iter().any(is), "an Implementer"),
        (roles.reviewers.iter().any(is), "a Reviewer"),
    ]
    .iter()
    .filter(|(on, _)| *on)
    .map(|(_, name)| *name)
    .collect();
    let named = match held.as_slice() {
        [] => return Vec::new(),
        [one] => one.to_string(),
        [rest @ .., last] => format!("{} or {last}", rest.join(", ")),
    };
    let why = why.strip_prefix("refusing to run agy: ").unwrap_or(why).trim_end_matches('.');
    vec![format!(
        "Antigravity cannot be {named}: {why}. Check again under Settings → General → Antigravity, or give these roles another engine in Settings → Engine roles."
    )]
}

/// The warning when a failed fence left Antigravity out of a run's default pools (ruling
/// R28): `why` is the fence's refusal.
pub fn agy_left_out_line(why: &str) -> String {
    let why = why.strip_prefix("refusing to run agy: ").unwrap_or(why).trim_end_matches('.');
    format!("Antigravity was left out of this run: {why}. Check again under Settings → General → Antigravity to use it.")
}

/// The warning when the user's own global Antigravity hooks exist under `home` (a
/// `~/.gemini/config/hooks.json` or a non-empty `~/.gemini/hooks/`), naming each that does:
/// they run in every `agy` run and cannot be switched off for one (Task 0 §9.2).
pub fn agy_hooks_warning(home: &Path) -> Option<String> {
    let gemini = home.join(".gemini");
    let file = gemini.join("config").join("hooks.json").exists();
    let folder = std::fs::read_dir(gemini.join("hooks")).is_ok_and(|mut d| d.next().is_some());
    let named = match (file, folder) {
        (true, true) => "~/.gemini/config/hooks.json and ~/.gemini/hooks/",
        (true, false) => "~/.gemini/config/hooks.json",
        (false, true) => "~/.gemini/hooks/",
        (false, false) => return None,
    };
    Some(format!("Antigravity runs your own hooks in {named} on every run"))
}

/// Create and delete `<root>/.mezkaa/wt/.preflight-<pid>`.
fn check_worktree_writable(root: &Path) -> Result<(), String> {
    let dir = root.join(".mezkaa").join("wt");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let probe = dir.join(format!(".preflight-{}", std::process::id()));
    std::fs::write(&probe, b"").map_err(|e| e.to_string())?;
    std::fs::remove_file(&probe).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_engine_info_warns_once_when_roles_match() {
        use crate::orchestrator::Roles;
        let same = Roles { orchestrator: "claude".into(), munazir: "claude".into(), ..Default::default() };
        let lines = same_engine_info(&same);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("claude"));
        let diff = Roles { orchestrator: "claude".into(), munazir: "codex".into(), ..Default::default() };
        assert!(same_engine_info(&diff).is_empty());
    }

    #[test]
    fn self_review_info_warns_when_reviewers_are_only_the_author() {
        use crate::orchestrator::Roles;
        let v = |xs: &[&str]| xs.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let roles = |i: &[&str], r: &[&str]| Roles { implementers: v(i), reviewers: v(r), ..Default::default() };
        let duo = v(&["claude", "codex"]);
        let lines = self_review_info(&roles(&["claude"], &["claude"]), &duo);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("Reviewers = [claude]") && lines[0].contains("claude reviews its own work"), "{lines:?}");
        // codex reviews claude's work, and codex writes nothing: no warning.
        assert!(self_review_info(&roles(&["claude"], &["codex"]), &duo).is_empty());
        // The default sets (every engine reviews) warn of nothing.
        assert!(self_review_info(&roles(&["claude", "codex"], &["claude", "codex"]), &duo).is_empty());
        // codex's own stories have no other reviewer.
        let lines = self_review_info(&roles(&["claude", "codex"], &["codex"]), &duo);
        assert!(lines.len() == 1 && lines[0].contains("codex reviews its own work"), "{lines:?}");
        // A single engine is `single_engine_info`'s line, not repeated here.
        assert!(self_review_info(&roles(&["claude"], &["claude"]), &v(&["claude"])).is_empty());
    }

    #[test]
    fn single_engine_info_matches_the_spec_text() {
        assert_eq!(
            single_engine_info(&["claude".to_string()]).as_deref(),
            Some("Only claude is enabled: reviews are done by the same engine that wrote the code, which catches less. Enable a second engine in each component's settings for independent review.")
        );
    }

    #[test]
    fn no_single_engine_info_with_two_engines() {
        assert_eq!(single_engine_info(&["claude".to_string(), "codex".to_string()]), None);
        assert_eq!(single_engine_info(&[]), None);
    }

    struct FakeShell {
        missing: Vec<&'static str>,
        codex_list: &'static str,
    }

    impl LoginShell for FakeShell {
        fn which(&self, tool: &str) -> bool {
            !self.missing.contains(&tool)
        }
        fn codex_mcp_list(&self) -> String {
            self.codex_list.into()
        }
    }

    fn shell() -> FakeShell {
        FakeShell { missing: vec![], codex_list: "" }
    }

    fn temp_root(tag: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("mezkaa-preflight-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn root_with_commands(tag: &str, commands: &[&str]) -> String {
        let root = temp_root(tag);
        let mut cfg = crate::config::ProjectConfig::default();
        cfg.name = "t".into();
        cfg.checks.commands = commands.iter().map(|c| c.to_string()).collect();
        crate::config::save(&root, &cfg).unwrap();
        root.to_string_lossy().into_owned()
    }

    fn claude_signals(f: impl FnOnce(&mut StreamSignals)) -> Vec<(String, StreamSignals)> {
        let mut s = StreamSignals::default();
        f(&mut s);
        vec![("claude".to_string(), s)]
    }

    #[test]
    fn missing_check_tool_blocks_with_the_tool_named() {
        let root = root_with_commands("tool", &["go test ./..."]);
        let sh = FakeShell { missing: vec!["go"], codex_list: "" };
        let r = run(&[root.clone()], &[], &[], false, &DesignServers::new(), &sh);
        assert_eq!(r.blocking, vec![format!("{root}: go not found on the login shell PATH")]);
    }

    #[test]
    fn command_tools_skips_env_assignments() {
        assert_eq!(command_tools("JAVA_HOME=/opt/x ./gradlew :app:test"), vec!["./gradlew"]);
        assert_eq!(command_tools("go test ./..."), vec!["go"]);
        assert!(command_tools("  ").is_empty());
    }

    #[test]
    fn a_command_with_shell_syntax_is_not_pre_checked_and_never_blocks() {
        // C4 (Ruling R29): a quoted assignment or a subshell yields no tool
        // (not `words'` or `(cd`), and an info line says it was skipped.
        let cmds = ["FOO='two words' npm test", "(cd app && npm test)"];
        let root = root_with_commands("shellsyn", &cmds);
        let sh = FakeShell { missing: vec!["words'", "(cd", "npm", "FOO='two"], codex_list: "" };
        let r = run(&[root.clone()], &[], &[], false, &DesignServers::new(), &sh);
        assert!(r.blocking.is_empty(), "{:?}", r.blocking);
        let want: Vec<String> = cmds
            .iter()
            .map(|c| {
                format!("{root}: tools in `{c}` are not pre-checked (shell syntax); the check run will show any missing tool")
            })
            .collect();
        assert_eq!(r.info, want);
        for c in cmds {
            assert!(command_tools(c).is_empty(), "{c}");
        }
    }

    #[test]
    fn every_shell_syntax_marker_skips_the_pre_check() {
        for c in ["a 'b'", "a \"b\"", "a `b`", "a $(b)", "(a)", "a)", "a && b", "a || b", "a; b", "a | b", "a < b", "a > b", "a \\ b"] {
            assert!(command_tools(c).is_empty(), "{c}");
        }
        // Plain commands keep today's result.
        assert_eq!(command_tools("JAVA_HOME=/x ./gradlew test"), vec!["./gradlew"]);
        assert_eq!(command_tools("go test ./..."), vec!["go"]);
        let root = root_with_commands("plain", &["JAVA_HOME=/x ./gradlew test", "go test ./..."]);
        let sh = FakeShell { missing: vec!["go"], codex_list: "" };
        let r = run(&[root.clone()], &[], &[], false, &DesignServers::new(), &sh);
        assert_eq!(
            r.blocking,
            vec![
                format!("{root}: ./gradlew not found on the login shell PATH"),
                format!("{root}: go not found on the login shell PATH"),
            ]
        );
        assert!(r.info.is_empty(), "{:?}", r.info);
    }

    #[test]
    fn relative_program_is_checked_under_the_root_not_the_path() {
        let root = root_with_commands("rel", &["./gradlew test"]);
        let r = run(&[root.clone()], &[], &[], false, &DesignServers::new(), &shell());
        assert_eq!(r.blocking, vec![format!("{root}: ./gradlew not found on the login shell PATH")]);
        std::fs::write(Path::new(&root).join("gradlew"), "").unwrap();
        assert!(run(&[root], &[], &[], false, &DesignServers::new(), &shell()).blocking.is_empty());
    }

    #[test]
    fn any_slashed_program_is_a_root_relative_path() {
        let up = format!("../mezkaa-pf-up-{}", std::process::id());
        let root = root_with_commands("slash", &["scripts/ci.sh", &up]);
        let r = run(&[root.clone()], &[], &[], false, &DesignServers::new(), &shell());
        assert_eq!(
            r.blocking,
            vec![
                format!("{root}: scripts/ci.sh not found on the login shell PATH"),
                format!("{root}: {up} not found on the login shell PATH"),
            ]
        );
        std::fs::create_dir_all(Path::new(&root).join("scripts")).unwrap();
        std::fs::write(Path::new(&root).join("scripts/ci.sh"), "").unwrap();
        std::fs::write(Path::new(&root).join(&up), "").unwrap();
        // The fake shell would say "missing" for everything: it is never asked.
        let sh = FakeShell { missing: vec!["scripts/ci.sh"], codex_list: "" };
        assert!(run(&[root.clone()], &[], &[], false, &DesignServers::new(), &sh).blocking.is_empty());
        let _ = std::fs::remove_file(Path::new(&root).join(&up));
    }

    #[test]
    fn unwritable_worktree_dir_blocks() {
        let root = temp_root("wt");
        std::fs::create_dir_all(root.join(".mezkaa")).unwrap();
        std::fs::write(root.join(".mezkaa").join("wt"), "not a dir").unwrap();
        let r = root.to_string_lossy().into_owned();
        let rep = run(&[r.clone()], &[], &[], false, &DesignServers::new(), &shell());
        assert_eq!(rep.blocking.len(), 1, "{:?}", rep.blocking);
        assert!(rep.blocking[0].starts_with(&format!("{r}: cannot write .mezkaa/wt (")));
    }

    #[test]
    fn writable_worktree_dir_leaves_no_probe_file() {
        let root = temp_root("wtok");
        let r = root.to_string_lossy().into_owned();
        assert!(run(&[r], &[], &[], false, &DesignServers::new(), &shell()).blocking.is_empty());
        assert_eq!(std::fs::read_dir(root.join(".mezkaa").join("wt")).unwrap().count(), 0);
    }

    #[test]
    fn the_design_warning_is_the_fixed_copy() {
        assert_eq!(
            NO_DESIGN_ENGINE,
            "No selected engine can open the linked designs; tickets with design links will be built from text only."
        );
    }

    /// The stored design servers: `penpot` ticked by the user, `my-figma-clone` unticked, for
    /// both engines.
    fn ticks() -> DesignServers {
        let mut d = DesignServers::new();
        for e in ["claude", "codex"] {
            crate::design_servers::merge_listing(&mut d, e, &["penpot".into(), "my-figma-clone".into()]);
            crate::design_servers::set_tick(&mut d, e, "my-figma-clone", false);
        }
        d
    }

    #[test]
    fn design_access_for_agy_needs_a_ticked_usable_server() {
        let engines = vec!["agy".to_string()];
        let mut d = DesignServers::new();
        crate::design_servers::merge_listing(&mut d, "agy", &["penpot".into(), "bad name".into()]);
        assert_eq!(run(&[], &engines, &[], true, &d, &shell()).design_access.get("agy"), Some(&true));
        crate::design_servers::set_tick(&mut d, "agy", "penpot", false);
        crate::design_servers::set_tick(&mut d, "agy", "bad name", true);
        assert_eq!(run(&[], &engines, &[], true, &d, &shell()).design_access.get("agy"), Some(&false));
    }

    #[test]
    fn design_access_read_from_probe_mcp_servers() {
        let probes = claude_signals(|s| {
            s.mcp_servers = vec![("penpot".into(), "connected".into()), ("other".into(), "connected".into())]
        });
        let engines = vec!["claude".to_string(), "codex".to_string()];
        let r = run(&[], &engines, &probes, true, &ticks(), &shell());
        assert_eq!(r.design_access.get("claude"), Some(&true), "a ticked server counts, whatever its name");
        assert_eq!(r.design_access.get("codex"), Some(&false));
        assert!(r.warnings.is_empty());

        // A "figma" server the user unticked does not count; nothing stored keeps the default.
        let clone = claude_signals(|s| s.mcp_servers = vec![("my-figma-clone".into(), "connected".into())]);
        assert_eq!(run(&[], &engines, &clone, true, &ticks(), &shell()).design_access.get("claude"), Some(&false));
        assert_eq!(run(&[], &engines, &clone, true, &DesignServers::new(), &shell()).design_access.get("claude"), Some(&true));

        let failed = claude_signals(|s| s.mcp_servers = vec![("penpot".into(), "needs-auth".into())]);
        let r = run(&[], &engines, &failed, true, &ticks(), &shell());
        assert_eq!(r.design_access.get("claude"), Some(&false));
        assert_eq!(r.warnings, vec![NO_DESIGN_ENGINE]);
        assert!(run(&[], &engines, &failed, false, &ticks(), &shell()).warnings.is_empty());

        // Codex: its JSON listing (apps and plugins off), a ticked server that is on.
        let codex = FakeShell { missing: vec![], codex_list: r#"[{"name":"penpot","enabled":true},{"name":"graph","enabled":true}]"# };
        let r = run(&[], &engines, &failed, true, &ticks(), &codex);
        assert_eq!(r.design_access.get("codex"), Some(&true));
        assert!(r.warnings.is_empty());
        for list in [
            r#"[{"name":"my-figma-clone","enabled":true}]"#,
            r#"[{"name":"penpot","enabled":false}]"#,
            "figma  enabled",
        ] {
            let codex = FakeShell { missing: vec![], codex_list: list };
            let r = run(&[], &engines, &failed, true, &ticks(), &codex);
            assert_eq!(r.design_access.get("codex"), Some(&false), "{list}");
            assert_eq!(r.warnings, vec![NO_DESIGN_ENGINE], "{list}");
        }
    }

    /// Fix wave item 8 (m19): the listing goes through the login shell (`-lic`), so an rc file's
    /// banner may come before (or after) the JSON; the array is read from its first `[` to its
    /// last `]`, and a banner holding brackets does not break it.
    #[test]
    fn a_banner_around_the_codex_listing_is_ignored() {
        let engines = vec!["codex".to_string()];
        let json = r#"[{"name":"penpot","enabled":true}]"#;
        for out in [
            "Welcome back!\n[{\"name\":\"penpot\",\"enabled\":true}]\n",
            "[oh-my-zsh] Would you like to update? [Y/n]\n[\n  {\"name\": \"penpot\", \"enabled\": true}\n]\nbye\n",
            "motd line\r\n[{\"name\":\"penpot\",\"enabled\":true}]",
            json,
        ] {
            let codex = FakeShell { missing: vec![], codex_list: out };
            let r = run(&[], &engines, &[], true, &ticks(), &codex);
            assert_eq!(r.design_access.get("codex"), Some(&true), "{out}");
            assert!(r.warnings.is_empty(), "{out}");
        }
        assert_eq!(listing_json("banner only"), "banner only", "no array: left for the reader to refuse");
        assert_eq!(listing_json("hi\n[]\n"), "[]");
    }

    #[test]
    fn the_claude_server_names_are_kept_in_order_whatever_their_status() {
        let engines = vec!["claude".to_string()];
        let probes = claude_signals(|s| {
            s.mcp_servers = vec![
                ("claude.ai Figma".into(), "connected".into()),
                ("claude.ai Gmail".into(), "pending".into()),
                ("claude.ai Notion".into(), "needs-auth".into()),
            ]
        });
        let r = run(&[], &engines, &probes, false, &DesignServers::new(), &shell());
        assert_eq!(
            r.mcp_servers.get("claude"),
            Some(&vec!["claude.ai Figma".to_string(), "claude.ai Gmail".to_string(), "claude.ai Notion".to_string()])
        );
        let r = run(&[], &engines, &[], false, &DesignServers::new(), &shell());
        assert!(!r.mcp_servers.contains_key("claude"));
    }

    #[test]
    fn pending_ticked_server_counts_as_design_access() {
        let engines = vec!["claude".to_string()];
        let pending = claude_signals(|s| s.mcp_servers = vec![("penpot".into(), "pending".into())]);
        let r = run(&[], &engines, &pending, true, &ticks(), &shell());
        assert_eq!(r.design_access.get("claude"), Some(&true));
        assert!(!r.warnings.iter().any(|w| w == NO_DESIGN_ENGINE));

        let auth = claude_signals(|s| s.mcp_servers = vec![("penpot".into(), "needs-auth".into())]);
        let r = run(&[], &engines, &auth, true, &ticks(), &shell());
        assert_eq!(r.design_access.get("claude"), Some(&false));
        assert!(r.warnings.iter().any(|w| w == NO_DESIGN_ENGINE));

        let ok = claude_signals(|s| s.mcp_servers = vec![("penpot".into(), "connected".into())]);
        let r = run(&[], &engines, &ok, true, &ticks(), &shell());
        assert_eq!(r.design_access.get("claude"), Some(&true));

        let unticked = claude_signals(|s| s.mcp_servers = vec![("my-figma-clone".into(), "pending".into())]);
        let r = run(&[], &engines, &unticked, true, &ticks(), &shell());
        assert_eq!(r.design_access.get("claude"), Some(&false));
        assert_eq!(r.warnings, vec![NO_DESIGN_ENGINE]);
    }

    #[test]
    fn hooks_and_plugins_are_listed_as_info() {
        let probes = claude_signals(|s| {
            s.hook_names = vec!["SessionStart:startup".into(), "guard".into()];
            s.plugins = vec!["superpowers".into()];
        });
        let r = run(&[], &["claude".to_string()], &probes, false, &DesignServers::new(), &shell());
        assert_eq!(
            r.info,
            vec![
                "claude runs these session-start hooks in every worker: SessionStart:startup, guard",
                "plugins: superpowers"
            ]
        );
    }

    #[test]
    fn which_script_quotes_a_hostile_tool_name() {
        let s = which_script("x'; touch /tmp/pwn; '");
        assert_eq!(s, r#"command -v 'x'\''; touch /tmp/pwn; '\'''"#);
        // Run for real: the name is data, so the injected command never runs.
        let marker = std::env::temp_dir().join(format!("mezkaa-pwn-{}", std::process::id()));
        let hostile = format!("x'; touch {}; '", marker.display());
        assert!(!RealLoginShell.which(&hostile));
        assert!(!marker.exists());
    }

    #[test]
    fn preflight_blocks_agy_roles_on_failed_fence() {
        use crate::orchestrator::Roles;
        let v = |xs: &[&str]| xs.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let roles = Roles { orchestrator: "claude".into(), munazir: "agy".into(), implementers: v(&["agy", "codex"]), reviewers: v(&["claude"]) };
        let failed: Result<(), String> =
            Err("refusing to run agy: Antigravity 1.5.27 failed Mezkaa's safety check: worker run: it reached the network".into());
        let lines = agy_fence_lines(&roles, &failed);
        assert_eq!(
            lines,
            vec!["Antigravity cannot be the Munazir or an Implementer: Antigravity 1.5.27 failed Mezkaa's safety check: worker run: it reached the network. Check again under Settings → General → Antigravity, or give these roles another engine in Settings → Engine roles.".to_string()]
        );
        // Never passed (before the check could run) blocks the same way.
        let never: Result<(), String> = Err("refusing to run agy: Antigravity's safety check has not run yet".into());
        let lines = agy_fence_lines(&roles, &never);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("Antigravity's safety check has not run yet"), "{lines:?}");
        assert!(!lines[0].contains("refusing to run agy"), "{lines:?}");
        // A passed fence, or no role on Antigravity, blocks nothing.
        assert!(agy_fence_lines(&roles, &Ok(())).is_empty());
        let none = Roles { orchestrator: "claude".into(), munazir: "codex".into(), implementers: v(&["claude"]), reviewers: v(&["codex"]) };
        assert!(agy_fence_lines(&none, &failed).is_empty());
        // Every role is named once, in the Start's order.
        let all = Roles { orchestrator: "agy".into(), munazir: "agy".into(), implementers: v(&["agy"]), reviewers: v(&["agy"]) };
        assert!(agy_fence_lines(&all, &failed)[0]
            .starts_with("Antigravity cannot be the Orchestrator, the Munazir, an Implementer or a Reviewer: "));
    }

    #[test]
    fn preflight_warns_on_global_agy_hooks() {
        let folder = Some("Antigravity runs your own hooks in ~/.gemini/hooks/ on every run".to_string());
        let file = Some("Antigravity runs your own hooks in ~/.gemini/config/hooks.json on every run".to_string());
        let both =
            Some("Antigravity runs your own hooks in ~/.gemini/config/hooks.json and ~/.gemini/hooks/ on every run".to_string());
        let home = temp_root("agy-hooks");
        assert_eq!(agy_hooks_warning(&home), None, "no ~/.gemini at all");
        std::fs::create_dir_all(home.join(".gemini/hooks")).unwrap();
        assert_eq!(agy_hooks_warning(&home), None, "an empty hooks folder");
        std::fs::write(home.join(".gemini/hooks/pre.sh"), "echo hi").unwrap();
        assert_eq!(agy_hooks_warning(&home), folder, "the global hooks folder");
        std::fs::create_dir_all(home.join(".gemini/config")).unwrap();
        std::fs::write(home.join(".gemini/config/hooks.json"), "{}").unwrap();
        assert_eq!(agy_hooks_warning(&home), both, "both");
        std::fs::remove_file(home.join(".gemini/hooks/pre.sh")).unwrap();
        assert_eq!(agy_hooks_warning(&home), file, "the global hooks.json");
        let _ = std::fs::remove_dir_all(&home);
    }
}
