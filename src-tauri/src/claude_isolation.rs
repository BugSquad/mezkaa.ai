//! Keeps the user's personal Claude setup out of every `claude` child Mezkaa starts.
//!
//! A Mezkaa-started Claude run keeps: its login, the component's own CLAUDE.md,
//! the user's agents and MCP servers (this holds for worker runs only; read-only runs reach no MCP server, a closed set, `engine::claude_closed_read_flags`).
//! No run loads the project's settings files: a worker passes `--setting-sources user`
//! (`engine::agent_argv`, I2) and a read-only run `--setting-sources ""`. It loses: the
//! user's global CLAUDE.md and rules, the root's personal CLAUDE.local.md,
//! instruction files in directories above the component root (and, for a
//! multi-repo run whose root is a workspace parent without `.mezkaa/config.toml`,
//! that parent's own CLAUDE.md files), hooks (`disableAllHooks`, project hooks included), the user's
//! enabled plugins, and skills and slash commands (spec section 3.2).
//! The flags and settings keys used here were seen to work on claude 2.1.328;
//! the evidence is `.superpowers/sdd/2026-11-19-dogfood-fixes-3/cli-facts-user-setup.md`.
//!
//! Boundary: `isolate_args` is pure; `load` reads the environment and disk.
//! The one call site is `engine::spawn_stream_core`. Nothing here spawns a process.

use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

/// What to switch off for one Claude run.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClaudeIsolation {
    /// Absolute paths of instruction files the run must not load.
    pub md_excludes: Vec<String>,
    /// Plugin ids the user's own settings enable.
    pub plugins_off: Vec<String>,
}

/// The component root a run in `cwd` belongs to.
pub fn component_root_of(cwd: &Path) -> Option<PathBuf> {
    for dir in cwd.ancestors() {
        if dir.file_name().is_some_and(|n| n == "wt") {
            if let Some(mezkaa) = dir.parent() {
                if mezkaa.file_name().is_some_and(|n| n == ".mezkaa") {
                    return mezkaa.parent().map(Path::to_path_buf);
                }
            }
        }
    }
    cwd.ancestors().find(|d| d.join(".mezkaa").join("config.toml").is_file()).map(Path::to_path_buf)
}

fn push_unique(out: &mut Vec<String>, p: PathBuf) {
    let s = p.to_string_lossy().into_owned();
    if !out.contains(&s) {
        out.push(s);
    }
}

/// Whether `root` is a component (holds `.mezkaa/config.toml`) rather than the
/// workspace parent a multi-repo run's `.mezkaa/wt/` sits under.
pub fn is_component(root: &Path) -> bool {
    root.join(".mezkaa").join("config.toml").is_file()
}

/// The instruction files to exclude for a component root: see `exclude_paths_for`.
#[cfg(test)]
pub fn exclude_paths(config_dir: Option<&Path>, component_root: Option<&Path>) -> Vec<String> {
    exclude_paths_for(config_dir, component_root, true)
}

/// The instruction files to exclude, in order: the global `CLAUDE.md` and rules
/// of `config_dir`; the root's personal `CLAUDE.local.md` (not in the repository);
/// when the root is a workspace parent (`root_is_component` false), its own
/// `CLAUDE.md` and `.claude/CLAUDE.md` too; then `CLAUDE.md`, `CLAUDE.local.md`
/// and `.claude/CLAUDE.md` of every directory above the root. A component's own
/// `CLAUDE.md` and `.claude/CLAUDE.md` stay loaded. Pure.
pub fn exclude_paths_for(
    config_dir: Option<&Path>,
    root: Option<&Path>,
    root_is_component: bool,
) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(c) = config_dir {
        push_unique(&mut out, c.join("CLAUDE.md"));
        push_unique(&mut out, c.join("rules").join("**"));
    }
    if let Some(root) = root {
        push_unique(&mut out, root.join("CLAUDE.local.md"));
        if !root_is_component {
            push_unique(&mut out, root.join("CLAUDE.md"));
            push_unique(&mut out, root.join(".claude").join("CLAUDE.md"));
        }
        for dir in root.ancestors().skip(1) {
            push_unique(&mut out, dir.join("CLAUDE.md"));
            push_unique(&mut out, dir.join("CLAUDE.local.md"));
            push_unique(&mut out, dir.join(".claude").join("CLAUDE.md"));
        }
    }
    out
}

/// The plugin ids a `settings.json` text enables, sorted.
pub fn enabled_plugins(settings_json: &str) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<Value>(settings_json) else { return Vec::new() };
    let Some(map) = v.get("enabledPlugins").and_then(Value::as_object) else { return Vec::new() };
    let mut ids: Vec<String> =
        map.iter().filter(|(_, on)| on.as_bool() == Some(true)).map(|(k, _)| k.clone()).collect();
    ids.sort();
    ids
}

/// The isolation for a run in `cwd`, read from the environment and the disk.
pub fn load(cwd: &Path) -> ClaudeIsolation {
    let config_dir: Option<PathBuf> = match std::env::var_os("CLAUDE_CONFIG_DIR") {
        Some(v) if !v.is_empty() => Some(PathBuf::from(v)),
        _ => std::env::var_os("HOME").filter(|h| !h.is_empty()).map(|h| PathBuf::from(h).join(".claude")),
    };
    let root = component_root_of(cwd);
    let plugins_off = config_dir
        .as_ref()
        .and_then(|c| std::fs::read_to_string(c.join("settings.json")).ok())
        .map(|t| enabled_plugins(&t))
        .unwrap_or_default();
    let is_comp = root.as_deref().is_some_and(is_component);
    let mut md_excludes = exclude_paths_for(config_dir.as_deref(), root.as_deref(), is_comp);
    let real_cfg = config_dir.as_ref().and_then(|c| std::fs::canonicalize(c).ok());
    let real_root = root.as_ref().and_then(|r| std::fs::canonicalize(r).ok());
    let differs = real_cfg != config_dir || real_root != root;
    if differs {
        let cfg = real_cfg.or(config_dir);
        let rt = real_root.or(root);
        for p in exclude_paths_for(cfg.as_deref(), rt.as_deref(), is_comp) {
            if !md_excludes.contains(&p) {
                md_excludes.push(p);
            }
        }
    }
    ClaudeIsolation { md_excludes, plugins_off }
}

fn apply_keys(obj: &mut Map<String, Value>, iso: &ClaudeIsolation) {
    obj.insert("disableAllHooks".into(), json!(true));
    if !iso.md_excludes.is_empty() {
        obj.insert("claudeMdExcludes".into(), json!(iso.md_excludes));
    }
    if !iso.plugins_off.is_empty() {
        let m: Map<String, Value> = iso.plugins_off.iter().map(|p| (p.clone(), json!(false))).collect();
        obj.insert("enabledPlugins".into(), Value::Object(m));
    }
}

/// `args` with the isolation applied. Pure.
pub fn isolate_args(args: &[String], iso: &ClaudeIsolation) -> Vec<String> {
    const SLASH: &str = "--disable-slash-commands";
    let mut out: Vec<String> = args.to_vec();
    if !out.iter().any(|a| a == SLASH) {
        out.insert(0, SLASH.into());
    }
    match out.iter().position(|a| a == "--settings") {
        Some(i) => {
            if let Some(Ok(Value::Object(mut obj))) = out.get(i + 1).map(|s| serde_json::from_str::<Value>(s)) {
                apply_keys(&mut obj, iso);
                out[i + 1] = Value::Object(obj).to_string();
            }
        }
        None => {
            let at = out.iter().position(|a| a == SLASH).map_or(0, |i| i + 1);
            let mut obj = Map::new();
            apply_keys(&mut obj, iso);
            out.insert(at, "--settings".into());
            out.insert(at + 1, Value::Object(obj).to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }
    fn iso() -> ClaudeIsolation {
        ClaudeIsolation { md_excludes: s(&["/h/.claude/CLAUDE.md"]), plugins_off: s(&["a@m"]) }
    }
    fn settings_of(a: &[String]) -> Value {
        let i = a.iter().position(|x| x == "--settings").unwrap();
        serde_json::from_str(&a[i + 1]).unwrap()
    }
    fn policy() -> crate::sandbox::WorkerPolicy {
        crate::sandbox::WorkerPolicy {
            worktree: PathBuf::from("/w/wt"),
            writable: vec![PathBuf::from("/h/.gradle")],
            allowed_hosts: Vec::new(),
            root_denies: Vec::new(),
            mcp_denies: Vec::new(),
            agy_mcp_allow: None,
        }
    }
    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mezkaa_iso_{}_{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn plain_argv_gets_flag_and_settings_in_front() {
        let a = isolate_args(&s(&["-p", "hi", "--model", "m"]), &iso());
        assert_eq!(a[0], "--disable-slash-commands");
        assert_eq!(a[1], "--settings");
        let v: Value = serde_json::from_str(&a[2]).unwrap();
        assert_eq!(
            v,
            json!({"disableAllHooks":true,"claudeMdExcludes":["/h/.claude/CLAUDE.md"],"enabledPlugins":{"a@m":false}})
        );
        assert_eq!(&a[3..], &s(&["-p", "hi", "--model", "m"])[..]);
    }

    #[test]
    fn agent_argv_keeps_its_settings_and_gains_three_keys() {
        let p = policy();
        let before = crate::engine::agent_argv("claude", "", "do it", &p, None, &[]).unwrap();
        let b = settings_of(&before);
        let a = isolate_args(&before, &iso());
        let v = settings_of(&a);
        assert_eq!(v["permissions"]["deny"], b["permissions"]["deny"]);
        assert_eq!(v["sandbox"], b["sandbox"]);
        assert_eq!(v["disableAllHooks"], json!(true));
        assert_eq!(v["claudeMdExcludes"], json!(["/h/.claude/CLAUDE.md"]));
        assert_eq!(v["enabledPlugins"], json!({"a@m":false}));
        assert_eq!(a.last().unwrap(), "do it");
        assert!(a.iter().any(|x| x == "--dangerously-skip-permissions"));
        assert_eq!(isolate_args(&a, &iso()), a);
    }

    #[test]
    fn review_argv_keeps_the_closed_set() {
        let before = crate::engine::review_argv("claude", "", "judge").unwrap();
        let a = isolate_args(&before, &iso());
        let v = settings_of(&a);
        for d in ["Edit", "Bash", "Write", "mcp__*"] {
            assert!(v["permissions"]["deny"].as_array().unwrap().iter().any(|x| x == d), "{d}");
        }
        for f in ["--tools=Read,Glob,Grep", "--strict-mcp-config"] {
            assert!(a.iter().any(|x| x == f), "{f}");
        }
        assert_eq!(a.last().unwrap(), "judge");
        assert_eq!(isolate_args(&a, &iso()), a);
    }

    #[test]
    fn default_isolation_only_turns_hooks_off() {
        let a = isolate_args(&s(&["-p", "hi"]), &ClaudeIsolation::default());
        assert_eq!(a[2], r#"{"disableAllHooks":true}"#);
        assert_eq!(isolate_args(&a, &ClaudeIsolation::default()), a);
    }

    #[test]
    fn flag_text_inside_a_prompt_is_not_a_flag() {
        let prompt = "say --settings and --disable-slash-commands";
        let a = isolate_args(&s(&["-p", prompt]), &iso());
        assert!(a.iter().any(|x| x == prompt));
        assert_eq!(a.iter().filter(|x| *x == "--settings").count(), 1);
        assert_eq!(a.iter().filter(|x| *x == "--disable-slash-commands").count(), 1);
        assert_eq!(isolate_args(&a, &iso()), a);
    }

    #[test]
    fn settings_file_path_is_left_alone() {
        let a = isolate_args(&s(&["--settings", "/path/to/file.json", "-p", "x"]), &iso());
        assert_eq!(a[0], "--disable-slash-commands");
        let i = a.iter().position(|x| x == "--settings").unwrap();
        assert_eq!(a[i + 1], "/path/to/file.json");
        assert_eq!(a.iter().filter(|x| *x == "--settings").count(), 1);
    }

    #[test]
    fn component_root_from_a_story_worktree() {
        let r = tmp("wt");
        let wt = r.join(".mezkaa/wt/story-1");
        std::fs::create_dir_all(wt.join("src")).unwrap();
        assert_eq!(component_root_of(&wt), Some(r.clone()));
        assert_eq!(component_root_of(&wt.join("src")), Some(r.clone()));
        std::fs::create_dir_all(wt.join(".mezkaa")).unwrap();
        std::fs::write(wt.join(".mezkaa/config.toml"), "").unwrap();
        assert_eq!(component_root_of(&wt), Some(r.clone()));
        let _ = std::fs::remove_dir_all(&r);
    }

    #[test]
    fn component_root_from_a_config_directory() {
        let r = tmp("cfg");
        std::fs::create_dir_all(r.join(".mezkaa")).unwrap();
        std::fs::write(r.join(".mezkaa/config.toml"), "").unwrap();
        std::fs::create_dir_all(r.join("qc")).unwrap();
        assert_eq!(component_root_of(&r), Some(r.clone()));
        assert_eq!(component_root_of(&r.join("qc")), Some(r.clone()));
        let _ = std::fs::remove_dir_all(&r);
    }

    #[test]
    fn component_root_none_without_mezkaa() {
        let r = tmp("none");
        assert_eq!(component_root_of(&r), None);
        let _ = std::fs::remove_dir_all(&r);
    }

    #[test]
    fn exclude_paths_walks_above_the_root() {
        let got = exclude_paths(Some(Path::new("/h/.claude")), Some(Path::new("/a/b/repo")));
        assert_eq!(
            got,
            s(&[
                "/h/.claude/CLAUDE.md",
                "/h/.claude/rules/**",
                "/a/b/repo/CLAUDE.local.md",
                "/a/b/CLAUDE.md",
                "/a/b/CLAUDE.local.md",
                "/a/b/.claude/CLAUDE.md",
                "/a/CLAUDE.md",
                "/a/CLAUDE.local.md",
                "/a/.claude/CLAUDE.md",
                "/CLAUDE.md",
                "/CLAUDE.local.md",
                "/.claude/CLAUDE.md",
            ])
        );
        let under: Vec<&String> = got.iter().filter(|p| p.starts_with("/a/b/repo")).collect();
        assert_eq!(under, vec!["/a/b/repo/CLAUDE.local.md"]);
    }

    fn excludes_for_layout(p: &Path) -> Vec<String> {
        let root = component_root_of(&p.join(".mezkaa/wt/story-x")).unwrap();
        assert_eq!(root, p);
        exclude_paths_for(None, Some(&root), is_component(&root))
    }

    #[test]
    fn multi_repo_workspace_parent_excludes_its_own_files() {
        let p = tmp("multi");
        std::fs::create_dir_all(p.join(".mezkaa/wt/story-x")).unwrap();
        let got = excludes_for_layout(&p);
        for f in ["CLAUDE.md", "CLAUDE.local.md", ".claude/CLAUDE.md"] {
            assert!(got.contains(&p.join(f).to_string_lossy().into_owned()), "{f}");
        }
        let _ = std::fs::remove_dir_all(&p);
    }

    #[test]
    fn component_root_keeps_its_own_claude_md_but_not_the_local_one() {
        let p = tmp("comp");
        std::fs::create_dir_all(p.join(".mezkaa/wt/story-x")).unwrap();
        std::fs::write(p.join(".mezkaa/config.toml"), "").unwrap();
        let got = excludes_for_layout(&p);
        for f in ["CLAUDE.md", ".claude/CLAUDE.md"] {
            assert!(!got.contains(&p.join(f).to_string_lossy().into_owned()), "{f}");
        }
        assert!(got.contains(&p.join("CLAUDE.local.md").to_string_lossy().into_owned()));
        let _ = std::fs::remove_dir_all(&p);
    }

    #[test]
    fn exclude_paths_lists_a_file_once() {
        let got = exclude_paths(Some(Path::new("/h/.claude")), Some(Path::new("/h/code/repo")));
        assert_eq!(got.iter().filter(|p| *p == "/h/.claude/CLAUDE.md").count(), 1);
    }

    #[test]
    fn exclude_paths_without_a_root() {
        assert_eq!(exclude_paths(Some(Path::new("/h/.claude")), None), s(&["/h/.claude/CLAUDE.md", "/h/.claude/rules/**"]));
        assert!(exclude_paths(None, None).is_empty());
    }

    #[test]
    fn exclude_paths_keep_odd_characters() {
        let got = exclude_paths(None, Some(Path::new("/x y/é/repo")));
        assert!(got.contains(&"/x y/é/CLAUDE.md".to_string()));
        assert!(got.contains(&"/x y/CLAUDE.local.md".to_string()));
    }

    #[test]
    fn enabled_plugins_lists_true_ones_sorted() {
        assert_eq!(enabled_plugins(r#"{"enabledPlugins":{"b@m":true,"a@m":true,"c@m":false}}"#), s(&["a@m", "b@m"]));
    }

    #[test]
    fn enabled_plugins_tolerates_bad_input() {
        for t in ["not json", "{}", r#"{"enabledPlugins":[]}"#, ""] {
            assert!(enabled_plugins(t).is_empty(), "{t}");
        }
    }
}
