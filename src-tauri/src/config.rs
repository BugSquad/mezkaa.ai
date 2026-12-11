//! Project config: typed model of `<root>/.mezkaa/config.toml` plus load/save.
//! The TOML file is the source of truth for one project's configuration.
//!
//! Field order matters: scalars must precede tables/arrays-of-tables or
//! `toml::to_string_pretty` errors with "values must be emitted before tables".

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const SUPPORTED_SCHEMA_VERSION: u32 = 2;

const KNOWN_ENGINES: &[&str] = &["claude", "codex", "agy"];
// "mobile" covers every cross-platform mobile app (Flutter, React Native, …).
// "flutter" is its older spelling, still accepted so earlier configs load.
const KNOWN_PLATFORMS: &[&str] = &["android", "ios", "mobile", "flutter", "web", "desktop", "backend"];
const KNOWN_DELIVERY: &[&str] = &["per_story_pr", "auto_merge"];
const KNOWN_RUNNERS: &[&str] = &["android", "ios", "mobile", "flutter", "web", "desktop", "backend", "none"];
const KNOWN_UI_DRIVERS: &[&str] = &["maestro", "playwright", "none"];

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct ProjectConfig {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    #[serde(default)]
    pub story_source: StorySourceConfig,
    #[serde(default)]
    pub figma: FigmaConfig,
    #[serde(default)]
    pub engines: Engines,
    #[serde(default)]
    pub budgets: Budgets,
    #[serde(default)]
    pub delivery: Delivery,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<Runner>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_driver: Option<UiDriver>,
    #[serde(default)]
    pub orchestration: Orchestration,
    #[serde(default)]
    pub orchestrator: OrchestratorSettings,
    #[serde(default)]
    pub checks: Checks,
    #[serde(default)]
    pub git: GitSettings,
    #[serde(default)]
    pub keepalive: KeepAlive,
    #[serde(default)]
    pub env: EnvSettings,
    #[serde(default)]
    pub sandbox: SandboxSettings,
    /// `[board]`: the component's board, imported once from a tracker. Last,
    /// because it is a table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board: Option<BoardConfig>,
}

/// `[env]`: extra environment variable names a component's workers may inherit
/// from Mezkaa's own environment, on top of the built-in allowlist.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct EnvSettings {
    #[serde(default)]
    pub pass: Vec<String>,
}

/// `[sandbox]`: what a component's workers may touch beyond their worktree.
/// See `sandbox::WorkerPolicy`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct SandboxSettings {
    /// Extra writable paths, added to the built-in tool caches
    /// (`sandbox::DEFAULT_WRITABLE`). `~` and `$TMPDIR` are expanded.
    #[serde(default)]
    pub writable: Vec<String>,
    /// Hosts a claude worker's Bash may reach. EMPTY (the default) means the
    /// network is UNRESTRICTED: a tight allowlist would break Gradle, Go and
    /// npm dependency downloads on day one. Listing hosts restricts it.
    /// Residual risk: with the default, a hostile worker can exfiltrate data
    /// over the network. codex has no host allowlist; its workers keep network.
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
}

impl Default for ProjectConfig {
    fn default() -> Self {
        Self {
            schema_version: SUPPORTED_SCHEMA_VERSION,
            name: String::new(),
            platform: None,
            story_source: StorySourceConfig::default(),
            figma: FigmaConfig::default(),
            engines: Engines::default(),
            budgets: Budgets::default(),
            delivery: Delivery::default(),
            runner: None,
            ui_driver: None,
            orchestration: Orchestration::default(),
            orchestrator: OrchestratorSettings::default(),
            checks: Checks::default(),
            git: GitSettings::default(),
            keepalive: KeepAlive::default(),
            env: EnvSettings::default(),
            sandbox: SandboxSettings::default(),
            board: None,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct Runner {
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_cmd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct UiDriver {
    #[serde(rename = "type", default)]
    pub kind: String,
}

/// One column of a component's board, in board order.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BoardColumn {
    /// The tracker's list id; what a story's `column:` line names.
    pub id: String,
    #[serde(default)]
    pub name: String,
    /// One of the six `board::State` keys; `load` reads anything else as `backlog`.
    #[serde(default)]
    pub state: String,
}

/// `[board]`: where the board came from and its columns.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BoardConfig {
    /// "trello"
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub source_board_id: String,
    #[serde(default)]
    pub source_board: String,
    #[serde(default)]
    pub columns: Vec<BoardColumn>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct StorySourceConfig {
    #[serde(rename = "type", default = "default_story_source_kind")]
    pub kind: String,
    // An older file's `[[story_source.lists]]` is an unknown key: serde ignores it.
    /// Legacy single pair, read only, never written.
    #[serde(default, skip_serializing)]
    pub board_id: Option<String>,
    #[serde(default, skip_serializing)]
    pub list_id: Option<String>,
}

impl Default for StorySourceConfig {
    fn default() -> Self {
        Self { kind: default_story_source_kind(), board_id: None, list_id: None }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct FigmaConfig {
    #[serde(default)]
    pub file_key: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Engines {
    #[serde(default = "default_engines")]
    pub enabled: Vec<String>,
}

impl Default for Engines {
    fn default() -> Self {
        Self { enabled: default_engines() }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Budgets {
    #[serde(default = "default_max_usd")]
    pub max_usd: f64,
    #[serde(default = "default_max_iterations")]
    pub max_iterations: u32,
    #[serde(default = "default_max_wall_clock_mins")]
    pub max_wall_clock_mins: u32,
    /// Active engine minutes one story may use before it parks (0 = off).
    #[serde(default = "default_max_story_mins")]
    pub max_story_mins: u32,
    /// USD one story may spend before it parks (0 = off).
    #[serde(default)]
    pub max_story_usd: f64,
}

impl Default for Budgets {
    fn default() -> Self {
        Self {
            max_usd: default_max_usd(),
            max_iterations: default_max_iterations(),
            max_wall_clock_mins: default_max_wall_clock_mins(),
            max_story_mins: default_max_story_mins(),
            max_story_usd: 0.0,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Delivery {
    #[serde(default = "default_delivery_style")]
    pub style: String,
}

impl Default for Delivery {
    fn default() -> Self {
        Self { style: default_delivery_style() }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Orchestration {
    #[serde(default = "default_max_parallel")]
    pub max_parallel: u32,
    #[serde(default = "default_qc_parallel")]
    pub qc_parallel: u32,
    #[serde(default)]
    pub engine_parallel: HashMap<String, u32>,
}

impl Default for Orchestration {
    fn default() -> Self {
        Self {
            max_parallel: default_max_parallel(),
            qc_parallel: default_qc_parallel(),
            engine_parallel: HashMap::new(),
        }
    }
}

/// `[orchestrator]`: the AI Orchestrator, its Munazir, and the engines that
/// implement and review (engine names only; Mezkaa never picks a model). An
/// empty role inherits the global Engine roles, then the defaults.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct OrchestratorSettings {
    /// "" = the first authenticated engine in `[engines] enabled` order.
    #[serde(default)]
    pub engine: String,
    /// "" = the first authenticated engine other than the Orchestrator.
    #[serde(default)]
    pub munazir: String,
    /// The engine that answers in Chat. "" = the global Mohawer, then Claude.
    #[serde(default)]
    pub mohawer: String,
    /// The engine that researches the Roadmap. "" = the global Bahes, then the Orchestrator.
    #[serde(default)]
    pub bahes: String,
    /// The engine that challenges the Roadmap's draft. "" = the global Naqed, then the Munazir.
    #[serde(default)]
    pub naqed: String,
    /// Engines that may author, fix and repair this project's stories. Empty =
    /// the global Engine roles (`engine_roles::resolve_with_notes`).
    #[serde(default)]
    pub implementers: Vec<String>,
    /// Engines that may review this project's stories. Empty = the global
    /// Engine roles.
    #[serde(default)]
    pub reviewers: Vec<String>,
    #[serde(default = "default_one")]
    pub debate_rounds: u32,
    #[serde(default = "default_one")]
    pub repair_rounds: u32,
    #[serde(default = "default_max_repairs")]
    pub max_repairs: u32,
    #[serde(default = "default_true")]
    pub replan: bool,
}

fn default_one() -> u32 { 1 }
fn default_max_repairs() -> u32 { 3 }
fn default_true() -> bool { true }

impl Default for OrchestratorSettings {
    fn default() -> Self {
        Self {
            engine: String::new(),
            munazir: String::new(),
            mohawer: String::new(),
            bahes: String::new(),
            naqed: String::new(),
            implementers: Vec::new(),
            reviewers: Vec::new(),
            debate_rounds: 1,
            repair_rounds: 1,
            max_repairs: 3,
            replan: true,
        }
    }
}

/// Build/test checks Mezkaa runs itself in a story's worktree.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Checks {
    /// Untracked files copied from the component root into each worktree.
    #[serde(default)]
    pub copy: Vec<String>,
    /// Setup commands run once in a fresh worktree.
    #[serde(default)]
    pub init: Vec<String>,
    #[serde(default)]
    pub commands: Vec<String>,
    #[serde(default = "default_checks_timeout_mins")]
    pub timeout_mins: u32,
}

impl Default for Checks {
    fn default() -> Self {
        Self {
            copy: Vec::new(),
            init: Vec::new(),
            commands: Vec::new(),
            timeout_mins: default_checks_timeout_mins(),
        }
    }
}

/// Keep-alive: stall/timeout limits, restart budgets, per-engine circuit
/// breakers and rate-limit pacing (Part 1B).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct KeepAlive {
    /// Silence before an editing run is killed as stalled; must exceed `[checks] timeout_mins`.
    #[serde(default = "default_stall_mins_edit")]
    pub stall_mins_edit: u32,
    #[serde(default = "default_stall_mins_review")]
    pub stall_mins_review: u32,
    #[serde(default = "default_run_timeout_mins")]
    pub run_timeout_mins: u32,
    /// Restarts per story step after a stall, timeout, crash, context or turn limit.
    #[serde(default = "default_max_restarts")]
    pub max_restarts: u32,
    /// Engine switches per story step.
    #[serde(default = "default_max_engine_switches")]
    pub max_engine_switches: u32,
    #[serde(default = "default_breaker_failures")]
    pub breaker_failures: u32,
    #[serde(default = "default_breaker_window_mins")]
    pub breaker_window_mins: u32,
    #[serde(default = "default_breaker_pause_mins")]
    pub breaker_pause_mins: u32,
    /// Wait used when a rate limit gives no reset time.
    #[serde(default = "default_rate_limit_backoff_mins")]
    pub rate_limit_backoff_mins: u32,
    /// The longest wait between retries while the network or an engine's API
    /// is unreachable (the waits run 2, 5, 10, then 15 minutes).
    #[serde(default = "default_offline_backoff_max_mins")]
    pub offline_backoff_max_mins: u32,
    /// Window utilization at which an engine drops to one parallel run.
    #[serde(default = "default_pace_slow_at")]
    pub pace_slow_at: f64,
    /// Window utilization at which an engine starts nothing new until reset.
    #[serde(default = "default_pace_stop_at")]
    pub pace_stop_at: f64,
}

impl Default for KeepAlive {
    fn default() -> Self {
        Self {
            stall_mins_edit: default_stall_mins_edit(),
            stall_mins_review: default_stall_mins_review(),
            run_timeout_mins: default_run_timeout_mins(),
            max_restarts: default_max_restarts(),
            max_engine_switches: default_max_engine_switches(),
            breaker_failures: default_breaker_failures(),
            breaker_window_mins: default_breaker_window_mins(),
            breaker_pause_mins: default_breaker_pause_mins(),
            rate_limit_backoff_mins: default_rate_limit_backoff_mins(),
            offline_backoff_max_mins: default_offline_backoff_max_mins(),
            pace_slow_at: default_pace_slow_at(),
            pace_stop_at: default_pace_stop_at(),
        }
    }
}

fn default_stall_mins_edit() -> u32 { 25 }
fn default_stall_mins_review() -> u32 { 10 }
fn default_run_timeout_mins() -> u32 { 90 }
fn default_max_restarts() -> u32 { 2 }
fn default_max_engine_switches() -> u32 { 1 }
fn default_breaker_failures() -> u32 { 3 }
fn default_breaker_window_mins() -> u32 { 10 }
fn default_breaker_pause_mins() -> u32 { 15 }
fn default_rate_limit_backoff_mins() -> u32 { 15 }
fn default_offline_backoff_max_mins() -> u32 { 15 }
fn default_pace_slow_at() -> f64 { 0.80 }
fn default_pace_stop_at() -> f64 { 0.95 }

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct GitSettings {
    /// Branch feature branches start from; `None` means origin's default branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
}

fn default_schema_version() -> u32 { SUPPORTED_SCHEMA_VERSION }
fn default_story_source_kind() -> String { "markdown".to_string() }
fn default_engines() -> Vec<String> { vec!["claude".to_string(), "codex".to_string()] }
fn default_max_usd() -> f64 { 5.0 }
fn default_max_iterations() -> u32 { 6 }
fn default_max_wall_clock_mins() -> u32 { 120 }
fn default_max_story_mins() -> u32 { 120 }
fn default_delivery_style() -> String { "per_story_pr".to_string() }
pub(crate) fn default_max_parallel() -> u32 { 2 }
fn default_qc_parallel() -> u32 { 1 }
fn default_checks_timeout_mins() -> u32 { 20 }

/// Path to a project's config file: `<root>/.mezkaa/config.toml`.
pub fn config_path(root: &Path) -> PathBuf {
    root.join(".mezkaa").join("config.toml")
}

pub const STORIES_DIRNAME: &str = "stories";

/// Path to a component's stories folder: `<root>/.mezkaa/stories`.
pub fn stories_path(root: &Path) -> PathBuf {
    root.join(".mezkaa").join(STORIES_DIRNAME)
}

/// Read, parse, and validate a project's config.
pub fn load(root: &Path) -> Result<ProjectConfig, String> {
    let path = config_path(root);
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let mut cfg: ProjectConfig =
        toml::from_str(&text).map_err(|e| format!("invalid config.toml: {e}"))?;
    if let Some(board) = cfg.board.as_mut() {
        for c in &mut board.columns {
            c.state = crate::board::State::from_key(&c.state).key().to_string();
        }
    }
    // Gemini CLI is gone: a `gemini` the file still names reads as unset (the file keeps it
    // until the user edits and saves in Mezkaa).
    crate::engine_roles::drop_gemini_settings(&mut cfg.orchestrator);
    let had_gemini = cfg.engines.enabled.iter().any(|e| e == "gemini");
    cfg.engines.enabled.retain(|e| e != "gemini");
    if had_gemini && cfg.engines.enabled.is_empty() {
        cfg.engines.enabled = default_engines();
    }
    validate(&cfg).map_err(|issues| issues.join("; "))?;
    Ok(cfg)
}

/// Validate then write a project's config, creating `.mezkaa/` if needed.
pub fn save(root: &Path, cfg: &ProjectConfig) -> Result<(), String> {
    validate(cfg).map_err(|issues| issues.join("; "))?;
    let dir = root.join(".mezkaa");
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let text = toml::to_string_pretty(cfg).map_err(|e| format!("cannot serialize config: {e}"))?;
    std::fs::write(config_path(root), text).map_err(|e| format!("cannot write config: {e}"))?;
    Ok(())
}

/// The `[board]` the component's config file holds right now, read on its own so a
/// file that fails full validation still keeps its board. `None` when the file is
/// missing, unreadable or has no board.
pub fn board_on_disk(root: &Path) -> Option<BoardConfig> {
    #[derive(Deserialize)]
    struct OnlyBoard {
        board: Option<BoardConfig>,
    }
    let text = std::fs::read_to_string(config_path(root)).ok()?;
    let mut board = toml::from_str::<OnlyBoard>(&text).ok()?.board?;
    for c in &mut board.columns {
        c.state = crate::board::State::from_key(&c.state).key().to_string();
    }
    Some(board)
}

/// The board with its columns put in the order `ids` names. `ids` must name every column once and
/// nothing else; the rest of the board is kept as it is.
pub fn reorder_board_columns(board: &BoardConfig, ids: &[String]) -> Result<BoardConfig, String> {
    const CHANGED: &str = "The Board's columns changed since it was loaded. Refresh and try again.";
    if ids.len() != board.columns.len() {
        return Err(CHANGED.into());
    }
    let mut columns = Vec::with_capacity(ids.len());
    for id in ids {
        if columns.iter().any(|c: &BoardColumn| &c.id == id) {
            return Err(CHANGED.into());
        }
        match board.columns.iter().find(|c| &c.id == id) {
            Some(c) => columns.push(c.clone()),
            None => return Err(CHANGED.into()),
        }
    }
    Ok(BoardConfig { columns, ..board.clone() })
}

/// Create a default `.mezkaa/config.toml` (name = folder basename) plus an
/// empty `.mezkaa/stories/` dir, and return the config.
pub fn scaffold(root: &Path) -> Result<ProjectConfig, String> {
    let name = root
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "component".to_string());
    let cfg = ProjectConfig { name, ..Default::default() };
    save(root, &cfg)?;
    std::fs::create_dir_all(stories_path(root))
        .map_err(|e| format!("cannot create stories dir: {e}"))?;
    Ok(cfg)
}

/// Validate invariants. Returns every issue found, never panics.
pub fn validate(cfg: &ProjectConfig) -> Result<(), Vec<String>> {
    let mut issues = Vec::new();

    if cfg.schema_version > SUPPORTED_SCHEMA_VERSION {
        issues.push(format!(
            "schema_version {} is newer than supported ({})",
            cfg.schema_version, SUPPORTED_SCHEMA_VERSION
        ));
    }

    if cfg.name.trim().is_empty() {
        issues.push("name must not be empty".to_string());
    }

    if let Some(p) = &cfg.platform {
        if !p.trim().is_empty() && !KNOWN_PLATFORMS.contains(&p.as_str()) {
            issues.push(format!("unknown platform '{p}'"));
        }
    }
    if let Some(r) = &cfg.runner {
        if !r.kind.trim().is_empty() && !KNOWN_RUNNERS.contains(&r.kind.as_str()) {
            issues.push(format!("unknown runner type '{}'", r.kind));
        }
    }
    if let Some(d) = &cfg.ui_driver {
        if !d.kind.trim().is_empty() && !KNOWN_UI_DRIVERS.contains(&d.kind.as_str()) {
            issues.push(format!("unknown ui_driver type '{}'", d.kind));
        }
    }

    if cfg.engines.enabled.is_empty() {
        issues.push("engines.enabled must not be empty".to_string());
    }
    for e in &cfg.engines.enabled {
        if !KNOWN_ENGINES.contains(&e.as_str()) {
            issues.push(format!("unknown engine: {e}"));
        }
    }

    if !KNOWN_DELIVERY.contains(&cfg.delivery.style.as_str()) {
        issues.push(format!("unknown delivery.style: {}", cfg.delivery.style));
    }

    // Only plain relative parts naming something below the root: rejects absolute
    // paths, drive prefixes, `..`, and empty/`.` entries (which mean the whole root).
    for p in &cfg.checks.copy {
        use std::path::Component;
        let parts: Vec<Component> = Path::new(p).components().collect();
        let inside = parts.iter().all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
            && parts.iter().any(|c| matches!(c, Component::Normal(_)));
        if !inside {
            issues.push(format!("checks.copy entry '{p}' must be a non-empty relative path inside the component"));
        }
    }

    if issues.is_empty() { Ok(()) } else { Err(issues) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn three_column_board() -> BoardConfig {
        let col = |id: &str, name: &str, state: &str| BoardColumn { id: id.into(), name: name.into(), state: state.into() };
        BoardConfig {
            source: "trello".into(),
            source_board_id: "bid".into(),
            source_board: "Bn".into(),
            columns: vec![col("a", "A", "backlog"), col("b", "B", "ready"), col("c", "C", "done")],
        }
    }

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn reorder_board_columns_puts_columns_in_the_given_order() {
        let out = reorder_board_columns(&three_column_board(), &ids(&["c", "a", "b"])).unwrap();
        let got: Vec<_> = out.columns.iter().map(|c| (c.id.as_str(), c.name.as_str(), c.state.as_str())).collect();
        assert_eq!(got, vec![("c", "C", "done"), ("a", "A", "backlog"), ("b", "B", "ready")]);
    }

    #[test]
    fn reorder_board_columns_keeps_the_rest_of_the_board() {
        let b = three_column_board();
        let out = reorder_board_columns(&b, &ids(&["b", "c", "a"])).unwrap();
        assert_eq!(out.source, b.source);
        assert_eq!(out.source_board_id, b.source_board_id);
        assert_eq!(out.source_board, b.source_board);
    }

    #[test]
    fn reorder_board_columns_refuses_a_different_set() {
        let b = three_column_board();
        for bad in [&["a", "b"][..], &["a", "b", "c", "d"], &["a", "a", "b"], &["a", "b", "x"]] {
            assert_eq!(
                reorder_board_columns(&b, &ids(bad)),
                Err("The Board's columns changed since it was loaded. Refresh and try again.".to_string()),
                "{bad:?}"
            );
        }
    }

    fn sample() -> ProjectConfig {
        ProjectConfig {
            name: "Lumen API".into(),
            platform: Some("backend".into()),
            runner: Some(Runner {
                kind: "backend".into(),
                build_cmd: Some("go build ./...".into()),
                package: None,
                device: None,
            }),
            ui_driver: Some(UiDriver { kind: "none".into() }),
            ..Default::default()
        }
    }

    #[test]
    fn env_pass_defaults_empty_and_parses() {
        assert!(ProjectConfig::default().env.pass.is_empty());
        let mut cfg = ProjectConfig::default();
        cfg.env.pass = vec!["NPM_TOKEN".into()];
        let back: ProjectConfig = toml::from_str(&toml::to_string_pretty(&cfg).unwrap()).unwrap();
        assert_eq!(back.env.pass, vec!["NPM_TOKEN".to_string()]);
    }

    #[test]
    fn sandbox_defaults_empty_and_parses() {
        let d = ProjectConfig::default();
        assert!(d.sandbox.writable.is_empty() && d.sandbox.allowed_hosts.is_empty());
        let back: ProjectConfig = toml::from_str(
            "[sandbox]\nwritable = [\"~/.konan\"]\nallowed_hosts = [\"repo.maven.apache.org\"]\n",
        )
        .unwrap();
        assert_eq!(back.sandbox.writable, vec!["~/.konan".to_string()]);
        assert_eq!(back.sandbox.allowed_hosts, vec!["repo.maven.apache.org".to_string()]);
        let mut cfg = ProjectConfig::default();
        cfg.sandbox.writable = vec!["/opt/cache".into()];
        let rt: ProjectConfig = toml::from_str(&toml::to_string_pretty(&cfg).unwrap()).unwrap();
        assert_eq!(rt.sandbox, cfg.sandbox);
    }

    #[test]
    fn round_trips_through_toml() {
        let cfg = sample();
        let text = toml::to_string_pretty(&cfg).unwrap();
        let back: ProjectConfig = toml::from_str(&text).unwrap();
        assert_eq!(cfg, back);
    }

    #[test]
    fn default_has_no_components_field_and_v2() {
        let cfg = ProjectConfig::default();
        assert_eq!(cfg.schema_version, 2);
        assert!(cfg.platform.is_none());
        assert!(cfg.runner.is_none());
        assert!(cfg.ui_driver.is_none());
        let text = toml::to_string_pretty(&cfg).unwrap();
        assert!(!text.contains("[[components]]"), "components array must be gone");
    }

    #[test]
    fn partial_toml_fills_defaults() {
        let text = "name = \"Demo\"\n";
        let cfg: ProjectConfig = toml::from_str(text).unwrap();
        assert_eq!(cfg.name, "Demo");
        assert_eq!(cfg.story_source.kind, "markdown");
        assert_eq!(cfg.engines.enabled, vec!["claude", "codex"]);
        assert_eq!(cfg.delivery.style, "per_story_pr");
    }

    #[test]
    fn valid_named_config_passes() {
        let mut cfg = ProjectConfig::default();
        cfg.name = "Demo".into();
        assert!(validate(&cfg).is_ok());
        assert!(validate(&sample()).is_ok());
    }

    #[test]
    fn rejects_empty_name() {
        let cfg = ProjectConfig::default(); // name = ""
        assert!(validate(&cfg)
            .unwrap_err()
            .iter()
            .any(|i| i.contains("name must not be empty")));
    }

    #[test]
    fn rejects_unknown_platform_runner_ui_driver() {
        let mut cfg = ProjectConfig::default();
        cfg.platform = Some("nintendo".into());
        cfg.runner = Some(Runner { kind: "bogus".into(), build_cmd: None, package: None, device: None });
        cfg.ui_driver = Some(UiDriver { kind: "nope".into() });
        let issues = validate(&cfg).unwrap_err();
        assert!(issues.iter().any(|i| i.contains("unknown platform")));
        assert!(issues.iter().any(|i| i.contains("unknown runner type")));
        assert!(issues.iter().any(|i| i.contains("unknown ui_driver type")));
    }

    /// "mobile" is the name for every cross-platform mobile app (Flutter,
    /// React Native, …). "flutter" is its older spelling: configs written
    /// before the rename still load.
    #[test]
    fn mobile_is_a_platform_and_a_runner_and_flutter_still_loads() {
        for word in ["mobile", "flutter"] {
            let mut cfg = ProjectConfig::default();
            cfg.platform = Some(word.into());
            cfg.runner = Some(Runner { kind: word.into(), build_cmd: None, package: None, device: None });
            let issues = validate(&cfg).err().unwrap_or_default();
            assert!(!issues.iter().any(|i| i.contains("unknown platform")), "{word}: {issues:?}");
            assert!(!issues.iter().any(|i| i.contains("unknown runner type")), "{word}: {issues:?}");
        }
    }

    #[test]
    fn rejects_unknown_engine_and_empty_enabled() {
        let mut cfg = ProjectConfig::default();
        cfg.engines.enabled = vec![];
        assert!(validate(&cfg).unwrap_err().iter().any(|i| i.contains("engines.enabled")));
        cfg.engines.enabled = vec!["bogus".into()];
        assert!(validate(&cfg).unwrap_err().iter().any(|i| i.contains("unknown engine")));
    }

    #[test]
    fn rejects_unknown_delivery_and_future_schema() {
        let mut cfg = ProjectConfig::default();
        cfg.delivery.style = "ship_it".into();
        assert!(validate(&cfg).unwrap_err().iter().any(|i| i.contains("delivery.style")));
        let mut cfg2 = ProjectConfig::default();
        cfg2.schema_version = 999;
        assert!(validate(&cfg2).unwrap_err().iter().any(|i| i.contains("schema_version")));
    }

    #[test]
    fn runner_package_round_trips() {
        let mut cfg = ProjectConfig::default();
        cfg.runner = Some(Runner {
            kind: "android".into(),
            build_cmd: None,
            package: Some("com.example.app.debug".into()),
            device: None,
        });
        let toml_str = toml::to_string_pretty(&cfg).unwrap();
        let back: ProjectConfig = toml::from_str(&toml_str).unwrap();
        assert_eq!(
            back.runner.and_then(|r| r.package).as_deref(),
            Some("com.example.app.debug")
        );
    }

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mezkaa_cfg_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn legacy_root(tag: &str, source: &str) -> PathBuf {
        let root = tmp(tag);
        std::fs::create_dir_all(root.join(".mezkaa")).unwrap();
        let toml = format!("schema_version = 2\nname = \"c\"\n[story_source]\n{source}\n");
        std::fs::write(config_path(&root), toml).unwrap();
        root
    }

    fn bcol(id: &str, name: &str, state: &str) -> BoardColumn {
        BoardColumn { id: id.into(), name: name.into(), state: state.into() }
    }

    #[test]
    fn board_round_trips() {
        let mut cfg = sample();
        cfg.board = Some(BoardConfig {
            source: "trello".into(),
            source_board_id: "5f1a".into(),
            source_board: "Tidepool".into(),
            columns: vec![bcol("60c2", "Roadmap", "backlog"), bcol("60c3", "Ready for dev", "ready")],
        });
        let root = tmp("board_rt");
        save(&root, &cfg).unwrap();
        let text = std::fs::read_to_string(config_path(&root)).unwrap();
        assert!(text.contains("[board]") && text.contains("[[board.columns]]"), "{text}");
        assert_eq!(load(&root).unwrap(), cfg);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_board_state_outside_the_six_is_read_as_backlog() {
        let root = tmp("board_state");
        std::fs::create_dir_all(root.join(".mezkaa")).unwrap();
        std::fs::write(
            config_path(&root),
            "name = \"c\"\n[board]\nsource = \"trello\"\n\
             [[board.columns]]\nid = \"1\"\nstate = \"  READY \"\n\
             [[board.columns]]\nid = \"2\"\nstate = \"shipping\"\n\
             [[board.columns]]\nid = \"3\"\n",
        )
        .unwrap();
        let cols = load(&root).unwrap().board.unwrap().columns;
        let states: Vec<&str> = cols.iter().map(|c| c.state.as_str()).collect();
        assert_eq!(states, ["ready", "backlog", "backlog"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_config_without_a_board_saves_no_board_table() {
        let root = tmp("no_board");
        save(&root, &sample()).unwrap();
        let text = std::fs::read_to_string(config_path(&root)).unwrap();
        assert!(!text.contains("board"), "{text}");
        assert_eq!(load(&root).unwrap().board, None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn legacy_story_source_keys_load_and_are_not_written() {
        let root = legacy_root(
            "legacy_keys",
            "type = \"trello\"\nboard_id = \"b1\"\nlist_id = \"l1\"\n\
             [[story_source.lists]]\nboard_id = \"b9\"\nlist_id = \"l9\"",
        );
        let cfg = load(&root).unwrap();
        assert_eq!(cfg.story_source.kind, "trello");
        save(&root, &cfg).unwrap();
        let text = std::fs::read_to_string(config_path(&root)).unwrap();
        for key in ["board_id", "list_id", "lists"] {
            assert!(!text.contains(key), "{key} written: {text}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn scaffold_creates_config_and_stories_dir() {
        let root = tmp("scaffold");
        let made = scaffold(&root).unwrap();
        assert!(config_path(&root).exists());
        assert!(stories_path(&root).is_dir(), "stories dir must be created");
        assert_eq!(made.name, root.file_name().unwrap().to_string_lossy());
        assert_eq!(load(&root).unwrap(), made);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn save_then_load_preserves_edits() {
        let root = tmp("save");
        let cfg = sample();
        save(&root, &cfg).unwrap();
        assert_eq!(load(&root).unwrap(), cfg);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn load_missing_file_errors() {
        let root = tmp("missing");
        assert!(load(&root).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn known_engines_are_claude_codex_agy() {
        assert_eq!(KNOWN_ENGINES, &["claude", "codex", "agy"]);
    }

    #[test]
    fn load_reads_a_stored_gemini_as_unset_and_keeps_the_file() {
        let root = tmp("gemini_load");
        std::fs::create_dir_all(root.join(".mezkaa")).unwrap();
        let text = "name = \"c\"\n[engines]\nenabled = [\"gemini\"]\n[orchestrator]\nengine = \"gemini\"\nimplementers = [\"gemini\", \"codex\"]\n";
        std::fs::write(config_path(&root), text).unwrap();
        let cfg = load(&root).unwrap();
        assert_eq!(cfg.orchestrator.engine, "");
        assert_eq!(cfg.orchestrator.implementers, vec!["codex".to_string()]);
        assert_eq!(cfg.engines.enabled, vec!["claude".to_string(), "codex".to_string()]);
        assert_eq!(std::fs::read_to_string(config_path(&root)).unwrap(), text, "the file is not rewritten");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn load_malformed_toml_errors() {
        let root = tmp("malformed");
        std::fs::create_dir_all(root.join(".mezkaa")).unwrap();
        std::fs::write(config_path(&root), "name = \"unterminated").unwrap();
        assert!(load(&root).unwrap_err().contains("invalid config.toml"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn save_rejects_invalid_config() {
        let root = tmp("invalid_save");
        let mut cfg = ProjectConfig::default();
        cfg.delivery.style = "nope".into();
        assert!(save(&root, &cfg).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    const MIN_TOML: &str = "schema_version = 2\nname = \"c\"\n[story_source]\nkind = \"markdown\"\n\
         [figma]\nfile_key = \"\"\n[engines]\nenabled = []\n\
         [budgets]\nmax_usd = 0.0\nmax_iterations = 3\nmax_wall_clock_mins = 0\n\
         [delivery]\nstyle = \"pr\"\n";

    #[test]
    fn orchestrator_section_parses_with_defaults_and_overrides() {
        let none: ProjectConfig = toml::from_str(MIN_TOML).unwrap();
        assert_eq!(none.orchestrator, OrchestratorSettings::default());
        assert_eq!(none.orchestrator.debate_rounds, 1);
        assert_eq!(none.orchestrator.max_repairs, 3);
        assert!(none.orchestrator.replan);
        let cfg: ProjectConfig =
            toml::from_str(&format!("{MIN_TOML}[orchestrator]\ndebate_rounds = 2\n")).unwrap();
        assert_eq!(cfg.orchestrator.debate_rounds, 2);
        assert_eq!(cfg.orchestrator.engine, "");
        assert_eq!(cfg.orchestrator.munazir, "");
        assert_eq!(cfg.orchestrator.repair_rounds, 1);
        assert_eq!(cfg.orchestrator.max_repairs, 3);
        assert!(cfg.orchestrator.replan);
    }

    #[test]
    fn bahes_naqed_default_empty_and_round_trip() {
        let none: ProjectConfig = toml::from_str(MIN_TOML).unwrap();
        assert_eq!((none.orchestrator.bahes.as_str(), none.orchestrator.naqed.as_str()), ("", ""));
        let cfg: ProjectConfig =
            toml::from_str(&format!("{MIN_TOML}[orchestrator]\nbahes = \"codex\"\nnaqed = \"claude\"\n")).unwrap();
        let root = tmp("bahes_naqed");
        let mut saved = sample();
        saved.orchestrator.bahes = cfg.orchestrator.bahes.clone();
        saved.orchestrator.naqed = cfg.orchestrator.naqed.clone();
        save(&root, &saved).unwrap();
        let back = load(&root).unwrap();
        assert_eq!((back.orchestrator.bahes.as_str(), back.orchestrator.naqed.as_str()), ("codex", "claude"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mohawer_defaults_empty_and_round_trips() {
        let none: ProjectConfig = toml::from_str(MIN_TOML).unwrap();
        assert_eq!(none.orchestrator.mohawer, "");
        let cfg: ProjectConfig = toml::from_str(&format!("{MIN_TOML}[orchestrator]\nmohawer = \"codex\"\n")).unwrap();
        assert_eq!(cfg.orchestrator.mohawer, "codex");
        let root = tmp("mohawer");
        let mut saved = sample();
        saved.orchestrator.mohawer = cfg.orchestrator.mohawer.clone();
        save(&root, &saved).unwrap();
        assert_eq!(load(&root).unwrap().orchestrator.mohawer, "codex");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn old_config_without_role_lists_parses() {
        // A config.toml written before Task 18: `[orchestrator]` without the lists.
        let cfg: ProjectConfig = toml::from_str(&format!(
            "{MIN_TOML}[orchestrator]\nengine = \"codex\"\nmunazir = \"claude\"\ndebate_rounds = 1\n"
        ))
        .expect("an old [orchestrator] still loads");
        assert_eq!(cfg.orchestrator.engine, "codex");
        assert!(cfg.orchestrator.implementers.is_empty() && cfg.orchestrator.reviewers.is_empty(), "empty inherits");
        let cfg: ProjectConfig = toml::from_str(&format!(
            "{MIN_TOML}[orchestrator]\nimplementers = [\"claude\"]\nreviewers = [\"codex\"]\n"
        ))
        .unwrap();
        assert_eq!((cfg.orchestrator.implementers, cfg.orchestrator.reviewers), (vec!["claude".to_string()], vec!["codex".to_string()]));
    }

    #[test]
    fn saved_autopilot_mode_is_ignored_on_load() {
        let cfg: ProjectConfig = toml::from_str(&format!(
            "{MIN_TOML}[orchestration]\nmax_parallel = 2\nautopilot_mode = \"semi\"\n"
        ))
        .expect("loads with a stale autopilot_mode");
        let text = toml::to_string_pretty(&cfg).unwrap();
        assert!(!text.contains("autopilot_mode"), "dropped on save: {text}");
    }

    #[test]
    fn orchestration_defaults_to_two_and_round_trips() {
        let cfg = ProjectConfig::default();
        assert_eq!(cfg.orchestration.max_parallel, 2);
        // Partial TOML with no [orchestration] table still fills the default.
        let back: ProjectConfig = toml::from_str("name = \"Demo\"\n").unwrap();
        assert_eq!(back.orchestration.max_parallel, 2);
        // Explicit value round-trips.
        let mut c = ProjectConfig::default();
        c.name = "Demo".into();
        c.orchestration.max_parallel = 4;
        let text = toml::to_string_pretty(&c).unwrap();
        assert_eq!(toml::from_str::<ProjectConfig>(&text).unwrap().orchestration.max_parallel, 4);
    }

    #[test]
    fn runner_device_parses_and_defaults_none() {
        let with: Runner = toml::from_str("type=\"android\"\ndevice=\"Pixel_7_API_34\"").unwrap();
        assert_eq!(with.device.as_deref(), Some("Pixel_7_API_34"));
        let without: Runner = toml::from_str("type=\"android\"").unwrap();
        assert_eq!(without.device, None);
    }

    #[test]
    fn orchestration_parallel_fields_default_and_roundtrip() {
        // Defaults: qc_parallel = 1, engine_parallel empty.
        let d = Orchestration::default();
        assert_eq!(d.qc_parallel, 1);
        assert!(d.engine_parallel.is_empty());

        // Round-trips explicit values.
        let toml_src = "max_parallel = 3\nqc_parallel = 2\n\
                        [engine_parallel]\nclaude = 4\ncodex = 2\n";
        let o: Orchestration = toml::from_str(toml_src).unwrap();
        assert_eq!(o.max_parallel, 3);
        assert_eq!(o.qc_parallel, 2);
        assert_eq!(o.engine_parallel.get("claude"), Some(&4));
        assert_eq!(o.engine_parallel.get("codex"), Some(&2));

        // A config with neither field still parses (back-compat).
        let legacy: Orchestration = toml::from_str("max_parallel = 2\n").unwrap();
        assert_eq!(legacy.qc_parallel, 1);
        assert!(legacy.engine_parallel.is_empty());
    }

    #[test]
    fn checks_and_git_sections_default_and_round_trip() {
        let cfg: ProjectConfig = toml::from_str("name = \"x\"\n").unwrap();
        assert!(cfg.checks.copy.is_empty() && cfg.checks.init.is_empty() && cfg.checks.commands.is_empty());
        assert_eq!(cfg.checks.timeout_mins, 20);
        assert_eq!(cfg.git.base_branch, None);

        let text = "name = \"x\"\n[checks]\ncopy = [\"local.properties\"]\ninit = [\"npm ci\"]\n\
                    commands = [\"./gradlew build\"]\ntimeout_mins = 15\n[git]\nbase_branch = \"develop\"\n";
        let cfg: ProjectConfig = toml::from_str(text).unwrap();
        assert_eq!(cfg.checks.copy, vec!["local.properties"]);
        assert_eq!(cfg.checks.init, vec!["npm ci"]);
        assert_eq!(cfg.checks.commands, vec!["./gradlew build"]);
        assert_eq!(cfg.checks.timeout_mins, 15);
        assert_eq!(cfg.git.base_branch.as_deref(), Some("develop"));
        let back: ProjectConfig = toml::from_str(&toml::to_string_pretty(&cfg).unwrap()).unwrap();
        assert_eq!(back, cfg);
    }

    #[test]
    fn validate_rejects_copy_paths_that_escape_the_component() {
        let mut cfg = ProjectConfig { name: "x".into(), ..Default::default() };
        cfg.checks.copy = vec!["../secrets.env".into()];
        assert!(validate(&cfg).unwrap_err().iter().any(|i| i.contains("checks.copy")));
        cfg.checks.copy = vec!["/etc/hosts".into()];
        assert!(validate(&cfg).unwrap_err().iter().any(|i| i.contains("checks.copy")));
        for bad in ["", ".", "./", "a/../b"] {
            cfg.checks.copy = vec![bad.into()];
            assert!(
                validate(&cfg).unwrap_err().iter().any(|i| i.contains("checks.copy")),
                "{bad:?} should be rejected"
            );
        }
        cfg.checks.copy = vec!["config/local.properties".into()];
        assert!(validate(&cfg).is_ok());
    }

    #[test]
    fn save_project_config_preserves_hidden_fields() {
        // The Settings UI edits only name and the project's engine roles; an
        // old config's hidden keys must survive a load -> patch -> save.
        let d = std::env::temp_dir().join(format!("mezkaa_cfg_hidden_{}", std::process::id()));
        std::fs::create_dir_all(d.join(".mezkaa")).unwrap();
        std::fs::write(
            config_path(&d),
            "name = \"Old\"\n[engines]\nenabled = [\"claude\", \"codex\"]\n\
             [delivery]\nstyle = \"auto_merge\"\n\
             [budgets]\nmax_usd = 7.5\nmax_iterations = 4\nmax_wall_clock_mins = 90\nmax_story_mins = 33\nmax_story_usd = 2.0\n\
             [orchestrator]\ndebate_rounds = 3\nrepair_rounds = 2\nmax_repairs = 5\nreplan = false\n",
        )
        .unwrap();
        let mut cfg = load(&d).unwrap();
        cfg.name = "Renamed".into();
        cfg.orchestrator.engine = "codex".into();
        save(&d, &cfg).unwrap();
        let back = load(&d).unwrap();
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(back.name, "Renamed");
        assert_eq!(back.orchestrator.engine, "codex");
        assert_eq!(back.delivery.style, "auto_merge");
        assert_eq!(back.budgets.max_usd, 7.5);
        assert_eq!(back.budgets.max_story_mins, 33);
        assert_eq!(back.engines.enabled, vec!["claude".to_string(), "codex".to_string()]);
        assert_eq!(back.orchestrator.debate_rounds, 3);
        assert_eq!(back.orchestrator.repair_rounds, 2);
        assert_eq!(back.orchestrator.max_repairs, 5);
        assert!(!back.orchestrator.replan);
    }
}
