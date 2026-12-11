//! Which MCP servers the user counts as design servers, per engine (design links spec §6.5).
//!
//! One app-wide JSON value in `mezkaa.db`'s `app_state` (`KEY`): per engine, every server name
//! a listing ever showed (`listed`), the names ticked as design servers and the names the user
//! unticked. Names only, never a folder or a project. The listings come from Settings' Refresh
//! (`design_servers_refresh` in `lib.rs`) and from every Start's sign-in probe (Claude's
//! `mcp_servers`); both only merge names in (`merge_listing`), so a user's tick survives a new
//! listing and a name no longer listed is kept. A failed listing stores its `error` and changes
//! no tick (`apply`). Everything here is pure but `load` and `save`, which read and write the one
//! value; the engine calls sit behind the `list` closure of `refresh_with`.

use crate::db;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The `app_state` key of the stored value.
pub const KEY: &str = "design_servers";

/// Design tools whose name in a server's name ticks it by default (case-insensitive substring).
pub const KNOWN: [&str; 6] = ["figma", "penpot", "zeplin", "sketch", "framer", "stitch"];

/// The engines whose MCP servers Mezkaa can list, in the order Settings shows them.
pub const ENGINES: [&str; 3] = ["claude", "codex", "agy"];

/// One engine's stored servers.
#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct EngineServers {
    /// Every name a listing showed, in first-seen order; a name no longer listed stays.
    pub listed: Vec<String>,
    /// The names counted as design servers.
    pub ticked: Vec<String>,
    /// The names the user unticked.
    pub unticked: Vec<String>,
    /// Why the last listing failed; `None` after a listing that worked.
    pub error: Option<String>,
    /// The names the last listing that worked showed: a name of `listed` not here is shown as
    /// "not listed now". (Not in the plan's struct: `listed` keeps every name ever seen, so it
    /// alone cannot tell; a value stored without it reads as empty.)
    pub now: Vec<String>,
}

/// Engine name → its servers.
pub type DesignServers = BTreeMap<String, EngineServers>;

/// What one engine's listing gave.
#[derive(Clone, Debug, PartialEq)]
pub enum Listed {
    /// The engine's CLI is not installed: nothing is stored for it.
    NotInstalled,
    /// The listing worked and showed these names.
    Names(Vec<String>),
    /// The listing failed, for this reason.
    Failed(String),
}

/// Whether `name` contains one of the `KNOWN` design tools (case-insensitive).
pub fn is_known(name: &str) -> bool {
    let lower = name.to_lowercase();
    KNOWN.iter().any(|k| lower.contains(k))
}

/// `names` merged into `engine`'s listing: each new name is added to `listed`, and a name in
/// neither `ticked` nor `unticked` gets its default (ticked when `is_known`). Names no longer
/// listed are kept; `now` becomes `names` and the engine's `error` is cleared (this listing worked).
pub fn merge_listing(s: &mut DesignServers, engine: &str, names: &[String]) {
    let e = s.entry(engine.to_string()).or_default();
    for n in names {
        if !e.listed.contains(n) {
            e.listed.push(n.clone());
        }
        if !e.ticked.contains(n) && !e.unticked.contains(n) && is_known(n) {
            e.ticked.push(n.clone());
        }
    }
    e.now = names.to_vec();
    e.error = None;
}

/// The user's tick: `name` moved to `ticked` (`on`) or to `unticked`.
pub fn set_tick(s: &mut DesignServers, engine: &str, name: &str, on: bool) {
    let e = s.entry(engine.to_string()).or_default();
    e.ticked.retain(|n| n != name);
    e.unticked.retain(|n| n != name);
    if on {
        e.ticked.push(name.to_string());
    } else {
        e.unticked.push(name.to_string());
    }
}

/// Whether `name` counts as a design server of `engine`: ticked, or in neither list and known.
pub fn is_design(s: &DesignServers, engine: &str, name: &str) -> bool {
    match s.get(engine) {
        Some(e) if e.ticked.iter().any(|n| n == name) => true,
        Some(e) if e.unticked.iter().any(|n| n == name) => false,
        _ => is_known(name),
    }
}

/// The names of `servers` that count as design servers of `engine` (`is_design`), in their order:
/// the `design` of a `sandbox::McpReach::DesignOnly`.
pub fn design_names(s: &DesignServers, engine: &str, servers: &[String]) -> Vec<String> {
    servers.iter().filter(|n| is_design(s, engine, n)).cloned().collect()
}

/// `Ok` when the user may tick `name` of `engine`: an engine Mezkaa lists and a name its
/// listing showed.
pub fn check_tick(s: &DesignServers, engine: &str, name: &str) -> Result<(), String> {
    if !ENGINES.contains(&engine) {
        return Err(format!("Mezkaa does not list the MCP servers of {engine}."));
    }
    if !s.get(engine).is_some_and(|e| e.listed.iter().any(|n| n == name)) {
        return Err(format!("{name} is not among {engine}'s listed MCP servers; press Refresh."));
    }
    Ok(())
}

/// One engine's listing applied: names merged, a failure stored as `error` with every tick
/// kept, an engine not installed left as it is.
pub fn apply(s: &mut DesignServers, engine: &str, listed: Listed) {
    match listed {
        Listed::NotInstalled => {}
        Listed::Names(names) => merge_listing(s, engine, &names),
        Listed::Failed(why) => s.entry(engine.to_string()).or_default().error = Some(why),
    }
}

/// Every engine of `ENGINES` listed: one not in `installed` is `NotInstalled` (and `list` is
/// not called for it), else `list(engine)`'s names or its failure.
pub fn refresh_with(installed: &[String], list: &dyn Fn(&str) -> Result<Vec<String>, String>) -> Vec<(String, Listed)> {
    ENGINES
        .iter()
        .map(|&e| {
            let listed = if !installed.iter().any(|i| i == e) {
                Listed::NotInstalled
            } else {
                match list(e) {
                    Ok(names) => Listed::Names(names),
                    Err(why) => Listed::Failed(why),
                }
            };
            (e.to_string(), listed)
        })
        .collect()
}

/// The names of Claude's sign-in probe: its `mcp_servers` names when the probe's `status` is
/// `ok`, else `Err` with its `detail`.
pub fn claude_names(status: &str, detail: &str, servers: &[(String, String)]) -> Result<Vec<String>, String> {
    if status != "ok" {
        let detail = detail.trim();
        return Err(if detail.is_empty() { format!("Claude's sign-in check ended as {status}.") } else { detail.to_string() });
    }
    let mut names: Vec<String> = Vec::new();
    for (n, _) in servers {
        if !names.contains(n) {
            names.push(n.clone());
        }
    }
    Ok(names)
}

/// The server names of `agy mcp list`: the first column of each row under its
/// `NAME TYPE STATUS COMMAND/URL` header; `No MCP servers configured.` is none. Output with no
/// header and no such line is not a listing (`Err`).
pub fn agy_names(list_out: &str) -> Result<Vec<String>, String> {
    let mut lines = list_out.lines().map(str::trim).filter(|l| !l.is_empty());
    let Some(first) = lines.next() else { return Err("Antigravity's MCP listing was empty.".into()) };
    if first.starts_with("No MCP servers") {
        return Ok(Vec::new());
    }
    if first.split_whitespace().next() != Some("NAME") {
        return Err("Antigravity's MCP listing did not read.".into());
    }
    let mut names: Vec<String> = Vec::new();
    for l in lines {
        if let Some(n) = l.split_whitespace().next() {
            if !names.iter().any(|x| x == n) {
                names.push(n.to_string());
            }
        }
    }
    Ok(names)
}

/// Whether Antigravity can name `server` in a permission rule (`[A-Za-z0-9_.-]+`, the check of
/// `sandbox::agy_worker_settings_json`).
pub fn agy_name_ok(server: &str) -> bool {
    !server.is_empty() && server.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// What a design ticket's `agy` worker may reach: the listed `agy` servers the user counts as
/// design servers whose name a rule can carry (`agy_mcp_allow`), and the lines to tell the user
/// (a server dropped for its name; no server usable at all).
pub fn agy_reach(s: &DesignServers) -> (Vec<String>, Vec<String>) {
    let listed = s.get("agy").map(|e| e.listed.clone()).unwrap_or_default();
    let mut allow = Vec::new();
    let mut notes = Vec::new();
    for n in design_names(s, "agy", &listed) {
        if agy_name_ok(&n) {
            allow.push(n);
        } else {
            notes.push(format!("{n} cannot be used with Antigravity (its name)"));
        }
    }
    if allow.is_empty() {
        notes.push("No design servers ticked for Antigravity; built from the links' text only. Open Settings → Design servers.".into());
    }
    (allow, notes)
}

/// The stored value; nothing stored, or a value that does not read, is empty.
pub fn load(conn: &Connection) -> DesignServers {
    db::get_app_state(conn, KEY)
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}

/// `s` stored as the one value.
pub fn save(conn: &Connection, s: &DesignServers) -> Result<(), String> {
    let json = serde_json::to_string(s).map_err(|e| e.to_string())?;
    db::set_app_state(conn, KEY, &json)
}

/// `names` of `engine` merged into the stored value and saved (a Start's listing). The stored value after.
pub fn merge_saved(conn: &Connection, engine: &str, names: &[String]) -> Result<DesignServers, String> {
    let mut s = load(conn);
    merge_listing(&mut s, engine, names);
    save(conn, &s)?;
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    fn conn() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        db::migrate(&c).unwrap();
        c
    }

    #[test]
    fn design_names_keeps_the_ticked_in_order() {
        let mut s = DesignServers::new();
        merge_listing(&mut s, "claude", &v(&["claude.ai Figma", "github", "penpot", "my-figma-clone"]));
        set_tick(&mut s, "claude", "my-figma-clone", false);
        set_tick(&mut s, "claude", "github", true);
        let all = v(&["my-figma-clone", "github", "claude.ai Figma", "penpot", "never-seen-sketch", "x"]);
        assert_eq!(design_names(&s, "claude", &all), v(&["github", "claude.ai Figma", "penpot", "never-seen-sketch"]));
        // Another engine's ticks count for nothing here: only the known names' default.
        assert_eq!(design_names(&s, "codex", &all), v(&["my-figma-clone", "claude.ai Figma", "penpot", "never-seen-sketch"]));
    }

    #[test]
    fn merge_ticks_known_names_by_default() {
        let mut s = DesignServers::new();
        merge_listing(&mut s, "claude", &v(&["claude.ai Figma", "penpot-mcp", "github"]));
        let c = &s["claude"];
        assert_eq!(c.listed, v(&["claude.ai Figma", "penpot-mcp", "github"]));
        assert!(c.ticked.contains(&"claude.ai Figma".to_string()));
        assert!(c.ticked.contains(&"penpot-mcp".to_string()));
        assert!(!c.ticked.contains(&"github".to_string()));
        assert!(is_design(&s, "claude", "claude.ai Figma"));
        assert!(is_design(&s, "claude", "penpot-mcp"));
        assert!(!is_design(&s, "claude", "github"));
    }

    #[test]
    fn merge_keeps_user_choice() {
        let mut s = DesignServers::new();
        merge_listing(&mut s, "claude", &v(&["claude.ai Figma", "github"]));
        set_tick(&mut s, "claude", "claude.ai Figma", false);
        set_tick(&mut s, "claude", "github", true);
        merge_listing(&mut s, "claude", &v(&["claude.ai Figma", "github"]));
        assert!(!is_design(&s, "claude", "claude.ai Figma"));
        assert!(is_design(&s, "claude", "github"));
        assert_eq!(s["claude"].unticked, v(&["claude.ai Figma"]));
        assert_eq!(s["claude"].ticked, v(&["github"]));
    }

    #[test]
    fn merge_keeps_unlisted_names() {
        let mut s = DesignServers::new();
        merge_listing(&mut s, "codex", &v(&["figma", "node_repl"]));
        merge_listing(&mut s, "codex", &v(&["node_repl", "zeplin"]));
        let c = &s["codex"];
        assert_eq!(c.listed, v(&["figma", "node_repl", "zeplin"]));
        assert_eq!(c.ticked, v(&["figma", "zeplin"]));
        assert_eq!(c.now, v(&["node_repl", "zeplin"]), "figma is not listed now");
    }

    #[test]
    fn is_design_defaults_without_a_listing() {
        let s = DesignServers::new();
        assert!(is_design(&s, "claude", "Figma"));
        assert!(is_design(&s, "codex", "my-STITCH-server"));
        assert!(!is_design(&s, "claude", "github"));
    }

    #[test]
    fn load_of_corrupt_value_is_empty() {
        let c = conn();
        assert!(load(&c).is_empty(), "nothing stored");
        db::set_app_state(&c, KEY, "{not json").unwrap();
        assert!(load(&c).is_empty());
        db::set_app_state(&c, KEY, "[1,2]").unwrap();
        assert!(load(&c).is_empty());
    }

    #[test]
    fn a_value_in_the_plans_shape_still_loads() {
        let c = conn();
        db::set_app_state(&c, KEY, r#"{"claude":{"listed":["Figma"],"ticked":["Figma"],"unticked":[],"error":null}}"#).unwrap();
        let s = load(&c);
        assert_eq!(s["claude"].ticked, v(&["Figma"]));
        assert!(s["claude"].now.is_empty());
    }

    #[test]
    fn save_then_load_round_trips() {
        let c = conn();
        let mut s = DesignServers::new();
        merge_listing(&mut s, "claude", &v(&["claude.ai Figma", "github"]));
        apply(&mut s, "codex", Listed::Failed("no answer".into()));
        save(&c, &s).unwrap();
        assert_eq!(load(&c), s);
    }

    #[test]
    fn set_tick_moves_between_lists() {
        let mut s = DesignServers::new();
        merge_listing(&mut s, "claude", &v(&["a", "b"]));
        set_tick(&mut s, "claude", "a", true);
        set_tick(&mut s, "claude", "a", true);
        assert_eq!(s["claude"].ticked, v(&["a"]), "ticked once");
        set_tick(&mut s, "claude", "a", false);
        assert!(s["claude"].ticked.is_empty());
        assert_eq!(s["claude"].unticked, v(&["a"]));
    }

    #[test]
    fn a_failed_listing_stores_its_error_and_keeps_ticks() {
        let mut s = DesignServers::new();
        merge_listing(&mut s, "claude", &v(&["claude.ai Figma", "github"]));
        set_tick(&mut s, "claude", "github", true);
        let before = s["claude"].clone();
        apply(&mut s, "claude", Listed::Failed("not signed in".into()));
        let after = &s["claude"];
        assert_eq!(after.error.as_deref(), Some("not signed in"));
        assert_eq!((&after.listed, &after.ticked, &after.unticked, &after.now), (&before.listed, &before.ticked, &before.unticked, &before.now));
        apply(&mut s, "claude", Listed::Names(v(&["github"])));
        assert_eq!(s["claude"].error, None, "a listing that worked clears the error");
        assert_eq!(s["claude"].ticked, before.ticked);
    }

    #[test]
    fn an_engine_not_installed_changes_nothing() {
        let mut s = DesignServers::new();
        apply(&mut s, "codex", Listed::NotInstalled);
        assert!(s.is_empty());
        merge_listing(&mut s, "codex", &v(&["figma"]));
        let before = s.clone();
        apply(&mut s, "codex", Listed::NotInstalled);
        assert_eq!(s, before);
    }

    #[test]
    fn refresh_lists_only_installed_engines() {
        let called = std::cell::RefCell::new(Vec::new());
        let list = |e: &str| {
            called.borrow_mut().push(e.to_string());
            if e == "claude" { Ok(v(&["claude.ai Figma"])) } else { Err("boom".into()) }
        };
        let got = refresh_with(&v(&["claude", "bard"]), &list);
        assert_eq!(*called.borrow(), v(&["claude"]), "codex is not installed: never listed");
        assert_eq!(
            got,
            vec![
                ("claude".to_string(), Listed::Names(v(&["claude.ai Figma"]))),
                ("codex".to_string(), Listed::NotInstalled),
                ("agy".to_string(), Listed::NotInstalled),
            ]
        );
        let got = refresh_with(&v(&["codex", "claude"]), &list);
        assert_eq!(got[1], ("codex".to_string(), Listed::Failed("boom".into())));
    }

    #[test]
    fn refresh_lists_agy() {
        let list = |e: &str| if e == "agy" { Ok(v(&["figma"])) } else { Err("no".into()) };
        let got = refresh_with(&v(&["agy"]), &list);
        assert_eq!(got[2], ("agy".to_string(), Listed::Names(v(&["figma"]))));
        assert!(check_tick(&DesignServers::new(), "agy", "figma").is_err(), "needs a listing first");
        let mut s = DesignServers::new();
        apply(&mut s, "agy", got[2].1.clone());
        assert!(is_design(&s, "agy", "figma"));
        assert_eq!(check_tick(&s, "agy", "figma"), Ok(()));
    }

    #[test]
    fn agy_mcp_list_names() {
        let out = "NAME   TYPE   STATUS   COMMAND/URL\nfigma  stdio  ready    npx figma-mcp\npenpot http   ready    https://x.test/mcp\n";
        assert_eq!(agy_names(out), Ok(v(&["figma", "penpot"])));
        assert!(agy_names("garbage").is_err());
        assert!(agy_names("").is_err());
    }

    #[test]
    fn agy_mcp_list_empty() {
        assert_eq!(agy_names("No MCP servers configured.\n"), Ok(vec![]));
    }

    #[test]
    fn agy_reach_keeps_only_ticked_names_a_rule_can_carry() {
        let mut s = DesignServers::new();
        assert_eq!(agy_reach(&s).0, Vec::<String>::new());
        assert!(agy_reach(&s).1[0].contains("No design servers ticked"));
        merge_listing(&mut s, "agy", &v(&["figma", "github", "my figma"]));
        set_tick(&mut s, "agy", "my figma", true);
        let (allow, notes) = agy_reach(&s);
        assert_eq!(allow, v(&["figma"]));
        assert_eq!(notes, v(&["my figma cannot be used with Antigravity (its name)"]));
    }

    #[test]
    fn claude_names_come_only_from_a_probe_that_worked() {
        let servers = vec![("claude.ai Figma".to_string(), "connected".to_string()), ("github".to_string(), "failed".to_string())];
        assert_eq!(claude_names("ok", "", &servers), Ok(v(&["claude.ai Figma", "github"])));
        assert_eq!(claude_names("auth", "Not logged in", &servers), Err("Not logged in".to_string()));
        assert!(claude_names("error", "", &[]).unwrap_err().contains("Claude"), "an empty detail still says why");
    }

    #[test]
    fn a_tick_needs_a_listed_name_of_a_listed_engine() {
        let mut s = DesignServers::new();
        merge_listing(&mut s, "claude", &v(&["github"]));
        assert!(check_tick(&s, "claude", "github").is_ok());
        assert!(check_tick(&s, "claude", "other").is_err());
        assert!(check_tick(&s, "bard", "github").is_err());
        assert!(check_tick(&s, "codex", "github").is_err());
    }

    #[test]
    fn merge_saved_merges_into_the_stored_value() {
        let c = conn();
        let mut s = DesignServers::new();
        merge_listing(&mut s, "claude", &v(&["claude.ai Figma"]));
        set_tick(&mut s, "claude", "claude.ai Figma", false);
        save(&c, &s).unwrap();
        let after = merge_saved(&c, "claude", &v(&["claude.ai Figma", "penpot"])).unwrap();
        assert_eq!(after, load(&c));
        assert_eq!(after["claude"].listed, v(&["claude.ai Figma", "penpot"]));
        assert!(!is_design(&after, "claude", "claude.ai Figma"), "the user's untick survives a Start");
        assert!(is_design(&after, "claude", "penpot"));
    }
}
