#[allow(dead_code)]
mod android;
mod agy_guard;
#[cfg(test)]
mod agy_live;
mod agy_selftest;
mod answer_run;
mod answers;
mod attention;
mod awake;
mod baseline;
mod board;
mod brief;
mod busy;
mod chat_actions;
mod ticket_sections;
mod chat_prompt;
mod chat_store;
mod chat_stream;
mod chat_turn;
mod check_suggest;
mod checks;
mod claude_isolation;
#[allow(dead_code)]
mod config;
mod decision;
mod design_servers;
mod engine_roles;
#[allow(dead_code)]
mod delivery;
mod feedback;
mod feedback_gh;
mod feedback_run;
mod feedback_store;
mod device;
mod db;
mod engine;
#[allow(dead_code)]
mod features;
#[allow(dead_code)]
mod figma;
mod git;
mod import_registry;
mod incident;
mod idea;
mod idea_brief;
mod idea_project;
mod intake;
mod keepalive;
mod keys;
mod rekey;
mod limits;
mod intervention;
mod maestro;
#[allow(dead_code)]
mod nav_graph;
#[allow(dead_code)]
mod nav_explore;
#[allow(dead_code)]
mod nav_build;
mod notices;
#[allow(dead_code)]
mod orchestrator;
mod plan_reuse;
mod preflight;
mod pr_order;
mod pr_summary;
mod pr_summary_run;
mod pulls;
mod outcome;
#[allow(dead_code)]
mod qc;
mod qc_run;
mod roadmap;
mod roadmap_approve;
mod roadmap_features;
#[cfg(test)]
mod roadmap_live;
mod roadmap_prompt;
mod roadmap_research;
mod roadmap_run;
mod roadmap_store;
mod roadmap_tickets;
mod roadmap_write;
mod roles;
mod run_plan;
#[allow(dead_code)]
mod runtime;
mod scope;
mod sandbox;
#[allow(dead_code)]
mod secrets;
mod stories;
mod split;
mod start_steps;
mod subagents;
mod telegram;
mod telegram_api;
mod telegram_run;
mod timeline;
mod toolchain;
#[allow(dead_code)]
mod testids;
mod tools;
#[allow(dead_code)]
mod trello;
#[allow(dead_code)]
mod ui_driver;
mod uitest;
mod update_gate;
mod updater;

use config::ProjectConfig;
use db::Db;
use git::GitOps;
use roadmap_run::RoadmapDeps;
use rusqlite::Connection;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use tauri::Emitter;
use tauri::Manager;

/// Guards against a second install running concurrently with the first: two
/// `brew` invocations contend for the same lock, and navigating away from
/// Settings unmounts the row's own state while the background thread keeps
/// running, so a stale UI is not proof the previous install has finished.
static INSTALL_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

/// Visual QC is shelved for Part 1: no run is asked for a nav flow, and author
/// and fix prompts say QC evidence is out of scope (`runtime::QC_OFF_NOTE`).
const QC_ENABLED: bool = false;

/// The running short jobs (with their sequence number), asked by the UI when it mounts.
#[tauri::command]
fn busy_list(busy: tauri::State<'_, std::sync::Arc<busy::Busy>>) -> busy::BusySnapshot {
    busy.snapshot()
}

/// Registers a short job on the global line; the guard removes it on drop. The caller builds
/// `name` first (any database read is done and its lock let go before this call).
fn busy(app: &tauri::AppHandle, kind: busy::BusyKind, name: Option<&str>) -> busy::BusyGuard {
    let tracker = app.state::<std::sync::Arc<busy::Busy>>();
    tracker.start(kind, busy::text(kind, name))
}

/// A project's name for the line, or none when it has none (the text then has no name part).
fn busy_name(name: &str) -> Option<&str> {
    Some(name).filter(|n| !n.trim().is_empty())
}

/// Preflight "doctor": verify the external tools Mezkaa orchestrates are installed.
/// The tool list, its categories, and its install recipes all live in `tools::TOOLS`
/// so probing and installing can never disagree about what exists.
#[tauri::command]
fn preflight(db: tauri::State<Db>) -> Vec<tools::ToolStatus> {
    with_device_row(tools::probe_all(), QC_ENABLED, || device_row(&db))
}

/// `rows` plus the "Device (live)" row, which exists only for the shelved
/// visual QC: with `qc_enabled` false, `device_row` is never called.
fn with_device_row(
    mut rows: Vec<tools::ToolStatus>,
    qc_enabled: bool,
    device_row: impl FnOnce() -> Option<tools::ToolStatus>,
) -> Vec<tools::ToolStatus> {
    if qc_enabled {
        rows.extend(device_row());
    }
    rows
}

/// Component-aware live-device row: reflects whether a booted device exists for
/// the active component's platform, not just whether adb/xcrun are installed.
/// Reads the old `active_component_path` key, which only the shelved QC flow
/// relies on.
fn device_row(db: &Db) -> Option<tools::ToolStatus> {
    let root = db
        .0
        .lock()
        .ok()
        .and_then(|conn| db::get_app_state(&conn, "active_component_path").ok().flatten())?;
    let cfg = config::load(std::path::Path::new(&root)).ok()?;
    let rt = cfg.runner.as_ref().map(|r| r.kind.clone()).unwrap_or_default();
    let req = device::required_device(&rt);
    if req == device::DeviceReq::None {
        return None;
    }
    let dev = device::RealDevice::default();
    let live = device::live_device(req, &dev);
    Some(tools::ToolStatus {
        name: "Device (live)".into(),
        command: "device-live".into(),
        category: "platform".into(),
        found: live,
        version: if live { "booted".into() } else { String::new() },
        note: if live {
            String::new()
        } else {
            "no booted emulator/simulator for this component — launch one, then re-run".into()
        },
        docs_url: String::new(),
        install_display: String::new(),
        upgrade_display: String::new(),
        requires_missing: String::new(),
        supported: true,
    })
}

/// Install or upgrade one preflight tool, streaming its output to the UI.
///
/// Takes a tool *identifier*, never a command: the argv comes from `tools::TOOLS`,
/// so the IPC boundary cannot be used to run arbitrary shell. Validation is
/// synchronous (the UI shows a bad request immediately); the run itself is on a
/// background thread and reports over `tool-install-progress`.
#[tauri::command]
fn install_tool(command: String, upgrade: bool, app: tauri::AppHandle) -> Result<(), String> {
    crate::uitest::refuse_install()?;
    let tool = tools::find_spec(&command).map_or(command.as_str(), |t| t.name);
    let busy_guard = busy(&app, busy::BusyKind::Install, Some(tool));
    if INSTALL_IN_PROGRESS.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
        return Err("an install is already running".into());
    }
    let argv = match tools::plan_install(&command, upgrade) {
        Ok(argv) => argv,
        Err(e) => {
            INSTALL_IN_PROGRESS.store(false, Ordering::SeqCst);
            return Err(e);
        }
    };
    std::thread::spawn(move || {
        let _busy = busy_guard;
        let emit = |phase: &str, line: String, tool: Option<tools::ToolStatus>| {
            let _ = app.emit(
                "tool-install-progress",
                tools::InstallEvent { command: command.clone(), phase: phase.into(), line, tool },
            );
        };
        // A panic in here would otherwise emit no terminal event, wedging the row
        // on "Installing…" forever — catch it and report it like any other failure.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            tools::run_streaming(&argv, tools::INSTALL_TIMEOUT, &mut |l: &str| {
                emit("line", l.to_string(), None)
            })
        }));
        match outcome {
            Ok(Ok(())) => {
                // Re-probe so the row reflects reality rather than our optimism.
                let status = tools::find_spec(&command).map(tools::check_tool);
                emit("done", String::new(), status);
            }
            Ok(Err(e)) => emit("error", e, None),
            Err(_) => emit("error", format!("install of {command} crashed unexpectedly"), None),
        }
        INSTALL_IN_PROGRESS.store(false, Ordering::SeqCst);
    });
    Ok(())
}

/// Probe a folder for an existing component config.
#[derive(Serialize)]
struct ComponentProbe {
    has_config: bool,
    label: Option<String>,
}

#[tauri::command]
fn inspect_component_folder(path: String) -> ComponentProbe {
    let root = Path::new(&path);
    let has_config = config::config_path(root).exists();
    let label = if has_config { config::load(root).ok().map(|c| c.name) } else { None };
    ComponentProbe { has_config, label }
}

/// One component the wizard wants to add. `adopt` folders are left untouched;
/// new folders carry a `config` to scaffold.
#[derive(serde::Deserialize)]
struct DraftComponent {
    path: String,
    adopt: bool,
    #[serde(default)]
    config: Option<ProjectConfig>,
}

const KNOWN_PROJECT_TYPES: &[&str] = &["coding", "content creating"];

/// Validate a project-group type against the known set.
fn validate_project_type(project_type: &str) -> Result<(), String> {
    if KNOWN_PROJECT_TYPES.contains(&project_type) {
        Ok(())
    } else {
        Err(format!("unknown project type: {project_type}"))
    }
}

/// Create a project group. Validates everything before writing anything:
/// non-empty name, >=1 component, no duplicate paths, each new component's
/// config valid. Then scaffolds new components and inserts the registry rows.
#[tauri::command]
fn create_project_group(
    name: String,
    project_type: String,
    components: Vec<DraftComponent>,
    db: tauri::State<Db>,
) -> Result<db::ProjectGroupSummary, String> {
    if name.trim().is_empty() {
        return Err("project name must not be empty".into());
    }
    let name = name.trim();
    validate_project_type(&project_type)?;
    if components.is_empty() {
        return Err("add at least one component".into());
    }
    let mut seen = HashSet::new();
    for c in &components {
        if !seen.insert(c.path.clone()) {
            return Err(format!("duplicate component path: {}", c.path));
        }
    }
    // Validate new components' configs before any disk write.
    for c in &components {
        if !c.adopt {
            let cfg = c
                .config
                .as_ref()
                .ok_or_else(|| format!("missing config for new component: {}", c.path))?;
            config::validate(cfg).map_err(|issues| issues.join("; "))?;
        }
    }
    // Scaffold new components (config::save re-validates + writes .mezkaa/config.toml).
    for c in &components {
        if !c.adopt {
            let root = Path::new(&c.path);
            config::save(root, c.config.as_ref().unwrap())?;
            std::fs::create_dir_all(config::stories_path(root))
                .map_err(|e| format!("cannot create stories dir: {e}"))?;
        }
    }
    let paths: Vec<String> = components.iter().map(|c| c.path.clone()).collect();
    let conn = db.0.lock().map_err(|e| e.to_string())?;
    db::insert_group(&conn, name, &project_type, &paths)
}

#[tauri::command]
fn list_project_groups(db: tauri::State<Db>) -> Result<Vec<db::ProjectGroupSummary>, String> {
    let conn = db.0.lock().map_err(|e| e.to_string())?;
    db::list_groups(&conn)
}

#[derive(Serialize)]
struct GroupComponentView {
    path: String,
    label: Option<String>,
    has_config: bool,
    has_brief: bool,
    brief_generated_at: Option<String>,
}

#[derive(Serialize)]
struct ProjectGroupDetail {
    summary: db::ProjectGroupSummary,
    components: Vec<GroupComponentView>,
}

#[tauri::command]
fn get_project_group(id: i64, db: tauri::State<Db>) -> Result<ProjectGroupDetail, String> {
    let conn = db.0.lock().map_err(|e| e.to_string())?;
    let summary = db::get_group(&conn, id)?;
    db::mark_group_opened(&conn, id)?;
    let paths = db::group_component_paths(&conn, id)?;
    let mut components = Vec::with_capacity(paths.len());
    for p in paths {
        let root = Path::new(&p);
        let has_config = config::config_path(root).exists();
        let label = if has_config { config::load(root).ok().map(|c| c.name) } else { None };
        let has_brief = brief::brief_path(root).exists();
        let brief_generated_at = db::get_app_state(&conn, &format!("brief_generated_at:{p}"))?;
        components.push(GroupComponentView { path: p, label, has_config, has_brief, brief_generated_at });
    }
    Ok(ProjectGroupDetail { summary, components })
}

/// Forgets the project only; no project file is touched. Refused while a
/// session or any agent run is live. The session lock is held across the check
/// and the delete so a Start cannot begin between them. Refused while a
/// session is running or halting, an agent run is live, a project brief (Init)
/// is being generated, or a Trello import is in progress. Lock order is
/// `OrchState` then `Db`.
#[tauri::command]
fn remove_project_group(id: i64, app: tauri::AppHandle) -> Result<(), String> {
    let st = app.state::<OrchState>();
    let g = st.0.lock().map_err(|e| e.to_string())?;
    ensure_removable(
        &g.mode,
        app.state::<runtime::RunRegistry>().live_count(),
        app.state::<BriefRuns>().count(),
        app.state::<import_registry::ImportRegistry>().snapshot().is_some(),
    )?;
    let db = app.state::<Db>();
    let conn = db.0.lock().map_err(|e| e.to_string())?;
    db::remove_group(&conn, id)
}

#[tauri::command]
fn suggest_checks(root_path: String) -> Vec<check_suggest::Suggestion> {
    check_suggest::suggest(Path::new(root_path.trim()))
}

#[tauri::command]
fn read_project_config(root_path: String) -> Result<ProjectConfig, String> {
    config::load(Path::new(&root_path))
}

/// The Board's columns and where each story sits, for one component (its own
/// columns) or several (the six states).
#[tauri::command]
fn board_view(paths: Vec<String>) -> Result<board::BoardView, String> {
    let columns = match paths.as_slice() {
        [one] => config::load(Path::new(one.trim()))
            .ok()
            .and_then(|c| c.board)
            .map(|b| b.columns)
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    let mut places = Vec::new();
    for p in &paths {
        let dir = config::stories_path(Path::new(p.trim()));
        let Ok(parsed) = stories::parse_stories(dir.display().to_string()) else { continue };
        for s in parsed {
            places.push(board::StoryPlace {
                file: s.file,
                status: s.frontmatter.status,
                column: s.frontmatter.column,
            });
        }
    }
    Ok(board::view(&columns, &places))
}

/// A component's board, `None` when it has none or its config cannot be read.
#[tauri::command]
fn component_board(component_path: String) -> Result<Option<config::BoardConfig>, String> {
    Ok(config::load(Path::new(component_path.trim())).ok().and_then(|c| c.board))
}

/// Saves a new order of the component's imported board columns. Only the order changes: no run lock, no ticket.
#[tauri::command]
fn board_reorder_columns(component_path: String, ids: Vec<String>) -> Result<(), String> {
    let root = Path::new(component_path.trim());
    let mut cfg = config::load(root)?;
    let board = cfg.board.take().ok_or_else(|| "This component has no imported board.".to_string())?;
    cfg.board = Some(config::reorder_board_columns(&board, &ids)?);
    config::save(root, &cfg)
}

#[tauri::command]
fn save_project_config(root_path: String, config: ProjectConfig, app: tauri::AppHandle) -> Result<(), String> {
    write_project_config(root_path, config)?;
    // The project's `[orchestrator]` may name other roadmap engines now.
    forget_roadmap_engines_after_save(&app);
    Ok(())
}

/// `save_project_config`'s write: the config as given, but the board as on disk.
fn write_project_config(root_path: String, mut config: ProjectConfig) -> Result<(), String> {
    let root = Path::new(&root_path);
    // The board is changed only by an import: a draft loaded before one must not write an older board back.
    if let Some(on_disk) = config::board_on_disk(root) {
        config.board = Some(on_disk);
    }
    config::save(root, &config)
}

#[tauri::command]
fn get_app_state(key: String, db: tauri::State<Db>) -> Result<Option<String>, String> {
    let conn = db.0.lock().map_err(|e| e.to_string())?;
    db::get_app_state(&conn, &key)
}

#[tauri::command]
fn set_app_state(key: String, value: String, db: tauri::State<Db>) -> Result<(), String> {
    let conn = db.0.lock().map_err(|e| e.to_string())?;
    db::set_app_state(&conn, &key, &value)
}

/// Save one platform's credential fields to the keychain. An empty value clears
/// that field rather than writing an empty secret.
#[tauri::command]
fn save_integration_credentials(platform: String, fields: HashMap<String, String>) -> Result<(), String> {
    for (field, value) in fields {
        if value.trim().is_empty() {
            secrets::clear_platform(&platform, &[field.as_str()])?;
        } else {
            secrets::set_secret(&platform, &field, value.trim())?;
        }
    }
    Ok(())
}

/// Report, per field, whether a secret is set — never returns secret values.
#[tauri::command]
fn integration_status(platform: String, fields: Vec<String>) -> Result<HashMap<String, bool>, String> {
    let mut out = HashMap::new();
    for field in fields {
        let set = secrets::has_secret(&platform, &field)?;
        out.insert(field, set);
    }
    Ok(out)
}

/// Clear the given credential fields for a platform.
#[tauri::command]
fn clear_integration_credentials(platform: String, fields: Vec<String>) -> Result<(), String> {
    let refs: Vec<&str> = fields.iter().map(String::as_str).collect();
    secrets::clear_platform(&platform, &refs)
}

/// Save a component's test-account credentials to the keychain (scoped per
/// component). An empty value clears that field. Never writes to config.toml.
#[tauri::command]
fn save_test_account(component_path: String, fields: HashMap<String, String>) -> Result<(), String> {
    let platform = secrets::test_account_platform(&component_path);
    for (field, value) in fields {
        if value.trim().is_empty() {
            secrets::clear_platform(&platform, &[field.as_str()])?;
        } else {
            secrets::set_secret(&platform, &field, value.trim())?;
        }
    }
    Ok(())
}

/// Report, per field, whether a component's test-account secret is set — never
/// returns secret values.
#[tauri::command]
fn test_account_status(component_path: String, fields: Vec<String>) -> Result<HashMap<String, bool>, String> {
    let platform = secrets::test_account_platform(&component_path);
    let mut out = HashMap::new();
    for field in fields {
        let set = secrets::has_secret(&platform, &field)?;
        out.insert(field, set);
    }
    Ok(out)
}

#[tauri::command]
fn get_role_pipeline(db: tauri::State<Db>) -> Result<roles::RolePipeline, String> {
    let conn = db.0.lock().map_err(|e| e.to_string())?;
    roles::load_pipeline(&conn)
}

#[tauri::command]
fn set_role_pipeline(pipeline: roles::RolePipeline, db: tauri::State<Db>) -> Result<(), String> {
    let conn = db.0.lock().map_err(|e| e.to_string())?;
    roles::save_pipeline(&conn, &pipeline)
}

/// The global Engine roles, and whether a stored `gemini` was dropped on the way
/// (Settings then shows `engine_roles::GEMINI_GONE`).
#[derive(serde::Serialize, Debug, PartialEq)]
struct EngineRolesView {
    #[serde(flatten)]
    roles: engine_roles::EngineRoles,
    gemini_dropped: bool,
    /// `engine_roles::GEMINI_GONE` when `gemini_dropped`: the one text Settings shows.
    gemini_note: Option<String>,
}

impl EngineRolesView {
    fn new(roles: engine_roles::EngineRoles, gemini_dropped: bool) -> Self {
        let gemini_note = gemini_dropped.then(|| engine_roles::GEMINI_GONE.to_string());
        EngineRolesView { roles, gemini_dropped, gemini_note }
    }
}

#[tauri::command]
fn get_engine_roles(db: tauri::State<Db>) -> Result<EngineRolesView, String> {
    let conn = db.0.lock().map_err(|e| e.to_string())?;
    let (roles, gemini_dropped) = engine_roles::load_noted(&conn)?;
    Ok(EngineRolesView::new(roles, gemini_dropped))
}

/// Validate then save the global Engine roles (`engine_roles::validate`).
#[tauri::command]
fn set_engine_roles(roles: engine_roles::EngineRoles, db: tauri::State<Db>, app: tauri::AppHandle) -> Result<(), String> {
    {
        let conn = db.0.lock().map_err(|e| e.to_string())?;
        engine_roles::save(&conn, &roles)?;
    }
    // The Db lock is let go first: the forget lists the projects through it.
    forget_roadmap_engines_after_save(&app);
    Ok(())
}

/// The global Limits (`limits::load`): the defaults until first saved, or
/// when the store can't be read (so Settings still shows them and can save).
#[tauri::command]
fn get_limits(db: tauri::State<Db>) -> Result<limits::Limits, String> {
    let conn = db.0.lock().map_err(|e| e.to_string())?;
    Ok(limits::load(&conn).0)
}

/// Validate then save the global Limits (`limits::validate`). A run reads
/// them once at Start, so a change applies from the next ▶.
#[tauri::command]
fn set_limits(limits: limits::Limits, db: tauri::State<Db>) -> Result<(), String> {
    let conn = db.0.lock().map_err(|e| e.to_string())?;
    limits::save(&conn, &limits)
}

#[tauri::command]
fn read_component_brief(root_path: String) -> Result<String, String> {
    let path = brief::brief_path(Path::new(&root_path));
    std::fs::read_to_string(&path).map_err(|e| format!("no MEZKAA.md yet: {e}"))
}

/// Read a story's per-story decision log (the audit trail the Judge loop writes).
/// Read-only; returns the log lines, or an empty vec when none exist.
#[tauri::command]
fn read_story_decisions(component_path: String, story_id: String) -> Result<Vec<String>, String> {
    Ok(orchestrator::read_decisions_for(&component_path, &story_id))
}

const ENGINE_HEALTH_KEY: &str = "engine_health";

/// Cached result of the last engine-liveness probe: when it ran and the per-
/// engine verdicts. Persisted in app_state so the doctor can show last-known
/// badges without re-probing (which costs a real API call per engine).
#[derive(Serialize, serde::Deserialize, Clone)]
struct EngineHealthCache {
    checked_at: String,
    probes: Vec<engine::EngineProbe>,
}

/// On-demand liveness probe (doctor button): actually run each engine's CLI so
/// installed-but-unauthenticated engines are distinguished from working ones.
/// Real API calls → runs off the main thread; caches the result in app_state.
#[tauri::command]
async fn probe_engine_auth(app: tauri::AppHandle) -> Result<EngineHealthCache, String> {
    crate::update_gate::refuse()?;
    let busy_guard = busy(&app, busy::BusyKind::SignIn, None);
    tauri::async_runtime::spawn_blocking(move || {
        let _busy = busy_guard;
        let probes = engine::probe_all_engines();
        // A running session lifts its auth pause for each engine found ok
        // (Ruling R28): its loop drains this queue into its own fleet.
        let ok: Vec<String> = probes.iter().filter(|p| p.status == "ok").map(|p| p.engine.clone()).collect();
        app.state::<orchestrator::LoginOkQueue>().push_ok(&ok);
        let db = app.state::<Db>();
        let conn = db.0.lock().map_err(|e| e.to_string())?;
        let checked_at = db::current_timestamp(&conn)?;
        let cache = EngineHealthCache { checked_at, probes };
        let json = serde_json::to_string(&cache).map_err(|e| e.to_string())?;
        db::set_app_state(&conn, ENGINE_HEALTH_KEY, &json)?;
        Ok(cache)
    })
    .await
    .map_err(|e| format!("engine probe task failed: {e}"))?
}

/// Settings: Antigravity's safety check for the installed version (spec §6.3 item 6), and
/// whether a check is running. Reads `agy --version` only when the binary changed; off the
/// main thread.
#[tauri::command]
async fn agy_fence_state() -> Result<agy_selftest::FenceState, String> {
    tauri::async_runtime::spawn_blocking(agy_selftest::state)
        .await
        .map_err(|e| format!("Antigravity's safety check state failed: {e}"))
}

/// The model ids Settings lists for an engine: `agy models` for Antigravity (bounded, an
/// allowlisted non-prompt command, off the main thread); Mezkaa never picks a Claude or Codex
/// model, so those have no list (empty).
#[tauri::command]
async fn engine_models(engine: String) -> Result<Vec<String>, String> {
    if cfg!(feature = "uitest") {
        return Ok(Vec::new()); // the UI test copy spawns no `agy`, not even `agy models`
    }
    tauri::async_runtime::spawn_blocking(move || agy_guard::engine_models(&engine))
        .await
        .map_err(|e| format!("engine models failed: {e}"))?
}

/// Settings' "Check again": clears the stored outcome and runs the safety check on a thread of
/// its own; returns at once (`agy_fence_state` reads `checking` meanwhile). The UI test copy
/// refuses: it runs no self-test.
#[tauri::command]
fn agy_fence_check() -> Result<(), String> {
    crate::uitest::refuse_run()?;
    agy_selftest::check_again_in_background()
}

/// Return the last cached engine-health probe (if any) without re-probing.
#[tauri::command]
fn get_engine_health(db: tauri::State<Db>) -> Result<Option<EngineHealthCache>, String> {
    let conn = db.0.lock().map_err(|e| e.to_string())?;
    match db::get_app_state(&conn, ENGINE_HEALTH_KEY)? {
        Some(json) => Ok(Some(serde_json::from_str(&json).map_err(|e| e.to_string())?)),
        None => Ok(None),
    }
}

/// The UI test copy's seeded design servers (`uitest::seeded_design_servers`) written into its
/// own `mezkaa.db` when nothing is stored (`uitest::apply_design_servers_seed`); its Refresh is
/// refused, so Settings has names to tick. Called first by the box's reads; a normal build has no body.
#[cfg(feature = "uitest")]
fn design_servers_seed(conn: &Connection) {
    if let Err(e) = uitest::apply_design_servers_seed(uitest::seeded_design_servers().as_ref(), conn) {
        eprintln!("[mezkaa] design servers seed: {e}");
    }
}
#[cfg(not(feature = "uitest"))]
fn design_servers_seed(_conn: &Connection) {}

/// Settings → Design servers: the stored listing as it is (spec §6.5). Lists nothing.
#[tauri::command]
fn design_servers_get(db: tauri::State<Db>) -> Result<design_servers::DesignServers, String> {
    let conn = db.0.lock().map_err(|e| e.to_string())?;
    design_servers_seed(&conn);
    Ok(design_servers::load(&conn))
}

/// The user's tick on one listed server of `engine`; the stored value after.
#[tauri::command]
fn design_servers_set_tick(
    engine: String,
    name: String,
    on: bool,
    db: tauri::State<Db>,
) -> Result<design_servers::DesignServers, String> {
    let conn = db.0.lock().map_err(|e| e.to_string())?;
    design_servers_seed(&conn);
    let mut s = design_servers::load(&conn);
    design_servers::check_tick(&s, &engine, &name)?;
    design_servers::set_tick(&mut s, &engine, &name, on);
    design_servers::save(&conn, &s)?;
    Ok(s)
}

/// Whether `path` is a component path of a project registered in Mezkaa.
fn registered_component(conn: &Connection, path: &str) -> Result<bool, String> {
    for g in db::list_groups(conn)? {
        if db::group_component_paths(conn, g.id)?.iter().any(|p| p == path) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// One engine's MCP server names, listed in `dir`: Claude's from its sign-in probe's init
/// event (a real model call), Codex's from `codex mcp list` with apps and plugins off (only
/// `[mcp_servers]` entries, ruling R1), Antigravity's from `agy mcp list`.
fn design_listing(engine: &str, dir: &Path, env_pass: &[String]) -> Result<Vec<String>, String> {
    match engine {
        "claude" => {
            let (probe, signals) = engine::probe_engine_signals_in("claude", dir, env_pass);
            design_servers::claude_names(&probe.status, &probe.detail, &signals.mcp_servers)
        }
        "codex" => {
            let argv = engine::codex_mcp_list_argv(&[])?;
            let (exit, stdout, stderr) = engine::run_short("codex", &argv, dir, engine::MCP_LIST_TIMEOUT, env_pass);
            let listed = engine::mcp_listed(engine::McpListing { exit, stdout, stderr })?;
            engine::codex_mcp_names(&listed)
        }
        "agy" => {
            let argv = vec!["mcp".to_string(), "list".to_string()];
            let (exit, stdout, stderr) = engine::run_short("agy", &argv, dir, engine::MCP_LIST_TIMEOUT, env_pass);
            let listed = engine::mcp_listed(engine::McpListing { exit, stdout, stderr })?;
            design_servers::agy_names(&listed)
        }
        other => Err(format!("Mezkaa does not list the MCP servers of {other}.")),
    }
}

/// Settings → Design servers → Refresh: every installed engine Mezkaa can list (Claude, Codex)
/// listed in `project_path` (a registered component's folder, so its own servers show) or in a
/// fresh empty folder in the app data, merged into the stored value and saved. An engine not installed is
/// skipped; a failed listing stores its error and keeps the ticks. Off the main thread, under
/// the sign-in line; the `Db` lock is taken only to check the folder and to store.
#[tauri::command]
async fn design_servers_refresh(
    project_path: Option<String>,
    app: tauri::AppHandle,
) -> Result<design_servers::DesignServers, String> {
    crate::uitest::refuse_run()?;
    if let Some(p) = &project_path {
        let db = app.state::<Db>();
        let conn = db.0.lock().map_err(|e| e.to_string())?;
        if !registered_component(&conn, p)? {
            return Err(format!("{p} is not a component of a project in Mezkaa."));
        }
    }
    let busy_guard = busy(&app, busy::BusyKind::SignIn, None);
    tauri::async_runtime::spawn_blocking(move || {
        let _busy = busy_guard;
        let (dir, env_pass) = match &project_path {
            Some(p) => (PathBuf::from(p), orchestrator::component_env_pass(Path::new(p))),
            None => {
                // In the app data, never the temp tree, which `agy`'s shell may write.
                let base = app.path().app_data_dir().map_err(|e| format!("cannot find Mezkaa's app data folder to list in: {e}"))?;
                let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
                let d = base.join(format!("design-servers-{}-{stamp}", std::process::id()));
                std::fs::create_dir_all(&base)
                    .and_then(|()| std::fs::create_dir(&d))
                    .map_err(|e| format!("cannot create an empty folder to list in: {e}"))?;
                (d, Vec::new())
            }
        };
        let fresh = project_path.is_none().then(|| dir.clone());
        let _cleanup = OnDrop(Some(move || {
            if let Some(d) = fresh {
                let _ = std::fs::remove_dir_all(d);
            }
        }));
        let installed = engine::available_engines();
        let list = |e: &str| design_listing(e, &dir, &env_pass);
        let listings = design_servers::refresh_with(&installed, &list);
        let db = app.state::<Db>();
        let conn = db.0.lock().map_err(|e| e.to_string())?;
        let mut s = design_servers::load(&conn);
        for (e, l) in listings {
            design_servers::apply(&mut s, &e, l);
        }
        design_servers::save(&conn, &s)?;
        Ok(s)
    })
    .await
    .map_err(|e| format!("design servers listing failed: {e}"))?
}

/// A Start's sign-in probe merged into the stored design servers: Claude's listed names only
/// (ruling R4; Codex's are listed by Settings). Nothing is written without a Claude probe.
fn start_design_merge(conn: &Connection, probes: &[(String, outcome::StreamSignals)]) -> Result<(), String> {
    let Some((_, sig)) = probes.iter().find(|(e, _)| e == "claude") else { return Ok(()) };
    let names: Vec<String> = sig.mcp_servers.iter().map(|(n, _)| n.clone()).collect();
    design_servers::merge_saved(conn, "claude", &names).map(|_| ())
}

/// Run the Primary/Secondary/Judge pipeline for one component and write
/// `.mezkaa/MEZKAA.md`. Streams `brief-progress` events. The DB lock is held
/// only to read config / write the timestamp — never across engine calls.
#[tauri::command]
async fn init_component_brief(
    root_path: String,
    app: tauri::AppHandle,
) -> Result<String, String> {
    crate::uitest::refuse_run()?;
    // The pipeline shells out to engine CLIs (potentially minutes each). A
    // synchronous Tauri command runs on the main thread and would freeze the
    // webview, so run the whole blocking pipeline on a blocking worker and
    // reach managed state via the (Send) AppHandle rather than a State param.
    // The guard is owned by the closure, so it is released when the pipeline
    // ends (success, any early return, a panic), not when this future drops.
    let brief_guard = app.state::<BriefRuns>().begin();
    let busy_guard = busy(&app, busy::BusyKind::Brief, Some(&chat_turn::folder_name(&root_path)));
    tauri::async_runtime::spawn_blocking(move || {
        let _brief_guard = brief_guard;
        let _busy = busy_guard;
        let root = Path::new(&root_path);
        let db = app.state::<Db>();
        let (global, generated_at) = {
            let conn = db.0.lock().map_err(|e| e.to_string())?;
            // Local time: it is printed in the brief's footer for a person to read.
            (engine_roles::load(&conn)?, db::current_local_timestamp(&conn)?)
        };
        let project = config::load(root).map(|c| c.orchestrator).unwrap_or_default();
        let log = |message: String| {
            let _ = app.emit(
                "brief-progress",
                brief::BriefEvent {
                    path: root_path.clone(),
                    stage: "preflight".into(),
                    status: "log".into(),
                    engine: String::new(),
                    model: String::new(),
                    message,
                },
            );
        };
        // The same rule as a run: the installed engines the roles name, live-
        // probed before the multi-minute pipeline (an installed engine can be
        // logged out), then the roles resolved over the signed-in ones, each
        // falling back project → global → default as a run's do.
        let candidates = installed_role_engines(&global, &project, &engine::available_engines());
        if candidates.is_empty() {
            return Err("no engine available for the brief: none of the engines Settings → Engine roles names is installed".to_string());
        }
        log(format!("checking engine auth: {}…", candidates.join(", ")));
        let probed: Vec<&str> = candidates.iter().map(String::as_str).collect();
        let (ok, dead): (Vec<engine::EngineProbe>, Vec<engine::EngineProbe>) =
            engine::probe_engines(&probed).into_iter().partition(|p| p.status == "ok");
        let dead: Vec<String> = dead.iter().map(|p| format!("{} [{}] {}", p.engine, p.status, p.detail)).collect();
        let signed_in: Vec<String> = ok.into_iter().map(|p| p.engine).collect();
        if signed_in.is_empty() {
            return Err(format!(
                "cannot start brief — no engine the Engine roles name is signed in: {}. Sign in under Settings → General → Engine sign-in (or change Engine roles), then retry.",
                dead.join("; ")
            ));
        }
        if !dead.is_empty() {
            log(format!("not signed in, so not used: {}", dead.join("; ")));
        }
        let engine_roles = engine_roles::resolve_orchestrator_munazir(&global, &project, &signed_in);
        let resolved = roles::pipeline_from_roles(&engine_roles);
        for line in preflight::same_engine_info(&engine_roles) {
            log(line);
        }

        let footer = brief::managed_footer(&resolved, &generated_at);
        let runner = engine::CliRunner;
        let final_doc = brief::generate_brief(&runner, &resolved, root, &footer, |ev| {
            let _ = app.emit("brief-progress", ev);
        })?;
        {
            let conn = db.0.lock().map_err(|e| e.to_string())?;
            db::set_app_state(&conn, &format!("brief_generated_at:{root_path}"), &generated_at)?;
        }
        Ok(final_doc)
    })
    .await
    .map_err(|e| format!("brief generation task failed: {e}"))?
}

/// The engines the brief and Trello intake may use: those the roles name
/// (`engine_roles::role_engines`, over the global roles and the component's
/// `[orchestrator]`) that are `installed`, in `installed`'s order.
fn installed_role_engines(
    global: &engine_roles::EngineRoles,
    project: &config::OrchestratorSettings,
    installed: &[String],
) -> Vec<String> {
    let named = engine_roles::role_engines(global, std::slice::from_ref(project));
    installed.iter().filter(|e| named.contains(&e.as_str())).cloned().collect()
}

/// List AI engine CLIs detected on PATH (`claude` / `codex` / `agy`).
#[tauri::command]
fn available_engines() -> Vec<String> {
    engine::available_engines()
}

/// Ensure `.mezkaa/wt/` is ignored in the component repo so live worktrees never
/// show up as untracked changes in the user's main working tree. Best-effort.
fn ensure_wt_excluded(root: &Path) {
    git::exclude_locally(root, ".mezkaa/wt/");
}

/// A card's own run is allowed only for a story in Ready or In progress
/// (`board::state_of_status`). A red-flagged (`status: blocked`) story is
/// refused with its blocking reasons so the UI can show why, and a `split`
/// parent (shown in Ready) is refused: its phases run instead. A feedback
/// ticket (`feedback_round`) is refused: run alone it would skip its round
/// (the feature's branch, its screenshots, the review, the delivery and the
/// summary), so it runs from its PR card (Send, Start now) or with Play.
fn ensure_runnable(story: &stories::ParsedStory) -> Result<(), String> {
    if story.frontmatter.feedback_round.is_some() {
        return Err("A feedback round runs from its PR card (Start now).".into());
    }
    let status = story.frontmatter.status.as_deref().unwrap_or_default().trim().to_lowercase();
    if status == "blocked" {
        let reasons = story.frontmatter.blocked_reasons.join(", ");
        let detail = if reasons.is_empty() { "needs input".into() } else { reasons };
        return Err(format!("Story is blocked ({detail}); resolve it and set status: ready before running."));
    }
    if status == "split" {
        return Err("A split story cannot be run; run its parts instead.".into());
    }
    match board::state_of_status(Some(&status)) {
        Some(board::State::Ready | board::State::InProgress) => Ok(()),
        Some(state) => Err(format!("Story is in {}; move it to Ready or In progress before running.", state.label())),
        None => Err("Story needs you; move it to Ready or In progress before running.".into()),
    }
}

/// Start a headless agent run for one story: create a worktree + `agent/<story>`
/// branch, stream the engine transcript over `agent-progress`, auto-commit on
/// finish, and move the story's status. Returns the run id immediately; the run
/// executes on a background thread.
#[tauri::command]
fn start_agent_run(
    component_path: String,
    story_path: String,
    engine: String,
    model: Option<String>,
    app: tauri::AppHandle,
    registry: tauri::State<runtime::RunRegistry>,
) -> Result<String, String> {
    crate::uitest::refuse_run()?;
    keys_pending_for(&app, &component_path)?;
    let root = PathBuf::from(&component_path);
    let git = git::RealGit;
    if !git.is_git_repo(&root) {
        return Err(format!("Run needs a git repo; {} isn't one.", root.display()));
    }
    let story = stories::parse_story_file(Path::new(&story_path))?;
    ensure_runnable(&story)?;
    // Fail fast (QC on only): a story that declares qc.nav_flow needs a configured
    // package, or its deliverable could never be validated. Refuse before spawning.
    let cfg = config::load(&root).ok();
    let package = cfg.as_ref().and_then(|c| c.runner.as_ref().and_then(|r| r.package.clone()));
    // What this run's worker may write and reach (its worktree + `[sandbox]`).
    let sandbox_cfg = cfg.map(|c| c.sandbox).unwrap_or_default();
    let flow = if QC_ENABLED { runtime::flow_deliverable(&story, package.as_deref())? } else { None };
    let available = engine::available_engines();
    if !available.contains(&engine) {
        return Err(format!("engine not installed: {engine}"));
    }

    // The user's design servers, read once for this run with only the Db's lock held: a design
    // ticket's worker keeps only the ticked ones (spec §6.6).
    let design_store = {
        let db = app.state::<Db>();
        let conn = db.0.lock().map_err(|e| e.to_string())?;
        design_servers::load(&conn)
    };

    // Reserve the run (rejects a second run for the same story).
    let run_id = registry.reserve(&story_path)?;

    // Resolve a free branch name.
    let base = format!("agent/{}", runtime::sanitize_branch(&story.frontmatter.id));
    // Find a free branch name (branches are durable but run_id resets each launch,
    // so a fixed suffix can collide across sessions).
    let mut branch = base.clone();
    let mut suffix = 1;
    while git.branch_exists(&root, &branch) {
        branch = format!("{base}-{suffix}");
        suffix += 1;
    }
    let worktree = root.join(".mezkaa").join("wt").join(&run_id);
    ensure_wt_excluded(&root);
    // Clear any leftover dir from a prior crashed run reusing this id.
    let _ = git.remove_worktree(&root, &worktree);
    let _ = std::fs::remove_dir_all(&worktree);
    registry.set_paths(&run_id, &component_path, &worktree.to_string_lossy());

    let model = model.unwrap_or_default();
    let reg = registry.clone_handle();
    let run_id_thread = run_id.clone();
    std::thread::spawn(move || {
        let git = git::RealGit;
        let mut emit = |ev: runtime::AgentEvent| {
            let _ = app.emit("agent-progress", ev);
        };
        let rid = run_id_thread.clone();
        let reg2 = reg.clone_handle();
        let eng = engine.clone();
        let root2 = root.clone();
        let wt = worktree.clone();
        // Build the engine prompt once from the shared helper; move the owned String
        // into run_engine so `story` itself stays available for run_agent below.
        // The story's rulings from earlier sessions sit between the story and the run notes, as in `RealSteps::edit_prompt`.
        let story_prompt = runtime::build_story_prompt(&story, flow.as_ref());
        let story_prompt = format!(
            "{story_prompt}{}",
            decision::rulings_section(
                &orchestrator::read_decisions_for(&root.to_string_lossy(), &story.frontmatter.id),
                decision::RulingsFor::Worker,
            )
        );
        let story_prompt = runtime::with_run_notes(story_prompt, QC_ENABLED, &[root.as_path()], &engine);
        let design_story = stories::has_design(&story.frontmatter);
        let mut run_engine = move |on_line: &mut dyn FnMut(&str)| -> Result<String, String> {
            let full = engine::compose_prompt(&root2, &story_prompt, true);
            // Agent runs must autonomously edit files and stream a live transcript,
            // so they use the agent-specific argv + streaming (not the read-oriented
            // brief `engine_argv`/`spawn_and_stream`).
            let policy = sandbox::WorkerPolicy::for_run(&wt, std::slice::from_ref(&root2), &sandbox_cfg);
            // A design story run alone from its card reaches only Claude's ticked design
            // servers of the stored listing, or none when nothing is listed (sandbox.rs, R25(a)).
            let (reach, note) = card_mcp_reach(design_story, &design_store);
            if let (Some(note), "claude") = (note, eng.as_str()) {
                on_line(note);
            }
            let mut policy = policy.with_mcp(reach);
            // The same rule for Antigravity: no design, no server; a design story only the ticked ones.
            if eng == "agy" && design_story {
                let (allow, notes) = design_servers::agy_reach(&design_store);
                notes.iter().for_each(|n| on_line(n));
                policy.agy_mcp_allow = Some(allow);
            }
            let args = engine::agent_argv(&eng, &model, &full, &policy, None, &[])?;
            // Every Codex card run is guarded, a design story's keeping the user's design
            // servers of Codex on; a failed gate starts nothing. First, a worktree holding its
            // own `.codex/config.toml` starts nothing at all (I2): the run ends with that reason.
            let args = if eng == "codex" {
                engine::codex_worker_gate(&wt)?;
                if design_story {
                    let keep = |n: &str| design_servers::is_design(&design_store, "codex", n);
                    engine::codex_guarded_keeping(engine::CodexGuard::Worker, args, &wt, &[], &keep)?
                } else {
                    engine::codex_guarded(engine::CodexGuard::Worker, args, &wt, &[])?
                }
            } else {
                args
            };
            engine::spawn_and_stream_agent(&eng, &args, &wt, on_line, &mut |kill| {
                reg2.set_kill(&rid, kill);
            })
        };
        runtime::run_agent(
            &git,
            &root,
            &story,
            &run_id_thread,
            &engine,
            &worktree,
            &branch,
            &mut emit,
            &mut run_engine,
            flow.as_ref(),
            runtime::WorktreePolicy::OwnedByRun,
        );
        reg.remove(&run_id_thread);
    });

    Ok(run_id)
}

/// Kill a running agent's process. The run thread then takes the failure path
/// (WIP-commit + status revert + worktree prune) and removes itself.
#[tauri::command]
fn cancel_agent_run(run_id: String, registry: tauri::State<runtime::RunRegistry>) {
    // Returns at once: an `agy` run's TERM grace is waited out on a thread of its own.
    registry.cancel_in_background(&run_id);
}

/// Move a story's card by hand (board spec 5.5): `column` is a board column's
/// id, `state` a state key; exactly one. The `OrchState` lock is held from the
/// check to the end of the write, so a Start cannot begin in between.
#[tauri::command]
fn move_story(
    story_file: String,
    component_path: String,
    column: Option<String>,
    state: Option<String>,
    app: tauri::AppHandle,
) -> Result<(), String> {
    const PICK: &str = "Pick a column.";
    let target = match (column, state) {
        (Some(id), None) => board::MoveTarget::Column(id),
        (None, Some(key)) => {
            let key = key.trim().to_lowercase();
            let s = board::State::ALL.into_iter().find(|s| s.key() == key).ok_or(PICK)?;
            board::MoveTarget::State(s)
        }
        _ => return Err(PICK.into()),
    };
    move_story_in(&app, &story_file, &component_path, target).map(|_| ())
}

/// The Board's hand move from the path checks on, shared by the `move_story`
/// command and the chat's move action (`chat_actions`): the story must lie in
/// the component's `.mezkaa/stories`; then, with the `OrchState` lock held from
/// the check to the end of the write, `board::move_allowed` and
/// `board::apply_move`. Returns the file's text read just before and just after
/// `apply_move`, both under the lock, which is what a chat Undo restores.
pub(crate) fn move_story_in(
    app: &tauri::AppHandle,
    story_file: &str,
    component_path: &str,
    target: board::MoveTarget,
) -> Result<(String, String), String> {
    keys_pending_for(app, component_path)?;
    const FOREIGN: &str = "That story does not belong to this component.";
    let stories_dir = Path::new(component_path).join(".mezkaa").join("stories");
    let stories_dir = std::fs::canonicalize(stories_dir).map_err(|_| FOREIGN)?;
    let file = std::fs::canonicalize(story_file).map_err(|_| FOREIGN)?;
    if !file.starts_with(&stories_dir) {
        return Err(FOREIGN.into());
    }
    let columns = config::load(Path::new(component_path))
        .ok()
        .and_then(|c| c.board)
        .map(|b| b.columns)
        .unwrap_or_default();

    let st = app.state::<OrchState>();
    let g = st.0.lock().map_err(|e| e.to_string())?;
    let running = app.state::<runtime::RunRegistry>().is_running(story_file)
        || app.state::<runtime::RunRegistry>().is_running(&file.to_string_lossy());
    board::move_allowed(&g.mode, g.mode == "preparing", running)?;
    // Read before the write, but let `apply_move` report a file it cannot use
    // first, so the Board's refusal messages stay what they were.
    let before = std::fs::read_to_string(&file);
    board::apply_move(&file, &columns, &target)?;
    let before = before.map_err(|e| format!("cannot read story: {e}"))?;
    let after = std::fs::read_to_string(&file).map_err(|e| format!("cannot read story: {e}"))?;
    drop(g);
    Ok((before, after))
}

/// The fixed refusal when a ticket's design links may not change now.
const LINKS_LOCKED: &str = "Links can't change while this ticket is running.";

/// The design links' lock rule, for a story as the caller named it and as
/// canonicalised: the Board's files as listed and canonical, so the pure rule
/// compares strings only, and whether the card is running. Shared by the
/// design links and a chat edit, so the two cannot drift. Call it holding the
/// run state's lock (`g`).
fn links_locked(app: &tauri::AppHandle, g: &OrchestrationState, story_file: &str, file_str: &str) -> bool {
    let reg = app.state::<runtime::RunRegistry>();
    let card_running = reg.is_running(story_file) || reg.is_running(file_str);
    let board_files: Vec<String> = g
        .board_files
        .iter()
        .flat_map(|f| {
            let canon = std::fs::canonicalize(f).ok().map(|c| c.to_string_lossy().into_owned());
            std::iter::once(f.clone()).chain(canon)
        })
        .collect();
    board::links_locked_for(&g.mode, &board_files, story_file, Some(file_str), card_running)
}

/// A chat edit of one ticket (`chat_actions::Deps::edit_story`): the path
/// check and the lock rule of the design links, under the run state's lock
/// from the check to the end of the write. `compute` gets the current text and
/// returns the new one; the file is written only when it changed. A refusal by
/// the lock rule, before `compute` ran, is `locked`.
pub(crate) fn edit_story_in(
    app: &tauri::AppHandle,
    story_file: &str,
    component_path: &str,
    compute: &mut dyn FnMut(&str) -> Result<String, String>,
) -> Result<(String, String), chat_actions::EditRefusal> {
    let plain = |reason: String| chat_actions::EditRefusal { reason, locked: false };
    keys_pending_for(app, component_path).map_err(plain)?;
    const FOREIGN: &str = "That story does not belong to this component.";
    let stories_dir = Path::new(component_path).join(".mezkaa").join("stories");
    let stories_dir = std::fs::canonicalize(stories_dir).map_err(|_| plain(FOREIGN.into()))?;
    let file = std::fs::canonicalize(story_file).map_err(|_| plain(FOREIGN.into()))?;
    if !file.starts_with(&stories_dir) {
        return Err(plain(FOREIGN.into()));
    }
    let file_str = file.to_string_lossy().into_owned();
    let st = app.state::<OrchState>();
    let g = st.0.lock().unwrap_or_else(|e| e.into_inner());
    if links_locked(app, &g, story_file, &file_str) {
        return Err(chat_actions::EditRefusal { reason: LINKS_LOCKED_EDIT.into(), locked: true });
    }
    let before = std::fs::read_to_string(&file).map_err(|e| plain(format!("cannot read story: {e}")))?;
    let new = compute(&before).map_err(plain)?;
    if new != before {
        std::fs::write(&file, &new).map_err(|e| plain(format!("cannot write story: {e}")))?;
    }
    let after = std::fs::read_to_string(&file).map_err(|e| plain(format!("cannot read story: {e}")))?;
    drop(g);
    Ok((before, after))
}

/// The fixed refusal when a ticket may not be edited from the chat now.
const LINKS_LOCKED_EDIT: &str = "This ticket can't change while it is running.";

/// Replace a ticket's design links (the Board panel). The story must lie in the
/// component's `.mezkaa/stories`; then, with the `OrchState` lock held from the
/// check to the end of the write, the lock rule (`board::links_locked_for`), the
/// links' check, the write and, for a non-empty list, the unblock of Trello's
/// "no Figma" block. A ticket on the active run's board that is not settled
/// counts as running, and so does a `preparing` Start.
#[tauri::command]
fn story_set_design_links(
    story_file: String,
    component_path: String,
    links: Vec<stories::DesignLink>,
    app: tauri::AppHandle,
) -> Result<(), String> {
    keys_pending_for(&app, &component_path)?;
    const FOREIGN: &str = "That story does not belong to this component.";
    let stories_dir = Path::new(&component_path).join(".mezkaa").join("stories");
    let stories_dir = std::fs::canonicalize(stories_dir).map_err(|_| FOREIGN)?;
    let file = std::fs::canonicalize(&story_file).map_err(|_| FOREIGN)?;
    if !file.starts_with(&stories_dir) {
        return Err(FOREIGN.into());
    }
    let file_str = file.to_string_lossy().into_owned();
    let st = app.state::<OrchState>();
    let g = st.0.lock().map_err(|e| e.to_string())?;
    if links_locked(&app, &g, &story_file, &file_str) {
        return Err(LINKS_LOCKED.into());
    }
    let clean = stories::check_design_links(&links)?;
    stories::set_design_links(&file, &clean)?;
    if !clean.is_empty() {
        board::unblock_for_design(&file)?;
    }
    drop(g);
    Ok(())
}

/// Cancel the in-flight Trello import (force-kills any in-flight engine child).
#[tauri::command]
fn cancel_trello_import(import_id: String, registry: tauri::State<import_registry::ImportRegistry>) {
    // Returns at once: an `agy` import's TERM grace is waited out on a thread of its own.
    registry.cancel_in_background(&import_id);
}

/// Latest snapshot of the in-flight Trello import, if any.
#[tauri::command]
fn get_import_status(
    registry: tauri::State<import_registry::ImportRegistry>,
) -> Option<import_registry::TrelloImportEvent> {
    registry.snapshot()
}

/// Parse and union every component's stories dir, skipping a component that
/// has none. A story without a `component:` falls back to its owning component
/// path.
fn parse_component_stories(component_paths: &[String]) -> Result<Vec<stories::ParsedStory>, String> {
    let mut parsed_all = Vec::new();
    for p in component_paths {
        let dir = config::stories_path(Path::new(p));
        if !dir.exists() {
            continue;
        }
        let mut stories = stories::parse_stories(dir.to_string_lossy().to_string())?;
        for s in stories.iter_mut() {
            if s.frontmatter.component.is_empty() {
                s.frontmatter.component = vec![p.clone()];
            }
        }
        parsed_all.extend(stories);
    }
    Ok(parsed_all)
}

/// Whether `ids` selects `s`: by its own id, or for a split phase by its
/// `split_from` parent's id.
fn in_selection(s: &stories::ParsedStory, ids: &[String]) -> bool {
    let parent = s.frontmatter.split_from.as_deref().map(str::trim).filter(|p| !p.is_empty());
    ids.iter().any(|id| *id == s.frontmatter.id || Some(id.as_str()) == parent)
}

/// Build the merged project board from every component's stories (see
/// `parse_component_stories`): reject duplicate ids, and turn each approved
/// story into a `StoryLoop` stacked on the features it depends on. With a
/// `selection` (Play's story ids), a `Ready` loop stays only when its id, or
/// for a split phase its `split_from` parent's id, is selected; loops in any
/// other phase (in review, done, parked) stay as dependency context.
fn build_group_board(
    parsed_all: &[stories::ParsedStory],
    selection: Option<&[String]>,
) -> Result<Vec<orchestrator::StoryLoop>, String> {
    stories::validate_unique_ids(parsed_all)?;
    let selected = |s: &stories::ParsedStory| selection.is_none_or(|ids| in_selection(s, ids));
    // Only approved stories become loops: real (not error cards), assigned a
    // feature, and not in Backlog (`excluded` or `backlog`).
    let mut loops: Vec<orchestrator::StoryLoop> = parsed_all
        .iter()
        .filter(|s| s.error.is_none())
        .filter(|s| s.frontmatter.feature.as_deref().is_some_and(|f| !f.trim().is_empty()))
        .filter(|s| board::state_of_status(s.frontmatter.status.as_deref()) != Some(board::State::Backlog))
        // A split parent is replaced by its phases.
        .filter(|s| s.frontmatter.status.as_deref().map(|t| t.trim().to_lowercase()).as_deref() != Some("split"))
        .enumerate()
        .map(|(i, s)| (s, orchestrator::StoryLoop::from_parsed(s, i)))
        .filter(|(s, l)| l.phase != orchestrator::Phase::Ready || selected(s))
        .map(|(_, l)| l)
        .collect();
    let mut split_parents: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    for s in parsed_all.iter().filter(|s| s.error.is_none()) {
        if let Some(parent) = s.frontmatter.split_from.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
            split_parents.entry(parent.to_string()).or_default().push(s.frontmatter.id.clone());
        }
    }
    for phases in split_parents.values_mut() {
        phases.sort();
    }
    split::expand_split_dependencies(&mut loops, &split_parents);
    restack(&mut loops);
    Ok(loops)
}

/// Set every loop's `stacked_on` from the board's features as they are now.
fn restack(loops: &mut [orchestrator::StoryLoop]) {
    let stacks: Vec<Vec<String>> = loops.iter().map(|l| features::stacked_on(&l.feature, loops)).collect();
    for (l, s) in loops.iter_mut().zip(stacks) {
        l.stacked_on = s;
    }
}

/// The board stories whose current feature is delivered (`features::is_delivered`)
/// in any of their component roots, resolved as `feature_roots` resolves them.
fn locked_stories(board: &[orchestrator::StoryLoop], component_paths: &[String]) -> HashSet<String> {
    board
        .iter()
        .filter(|l| !l.feature.is_empty())
        .filter(|l| {
            l.components.iter().filter(|c| !c.trim().is_empty()).any(|c| {
                features::is_delivered(Path::new(&orchestrator::resolve_component_root(c, component_paths)), &l.feature)
            })
        })
        .map(|l| l.id.clone())
        .collect()
}

/// The board's `Ready` stories that have a story branch (`agent/<sanitized
/// id>`, as the session names it) in any of their component roots, resolved
/// as `locked_stories` resolves them. Such a story that is not `ready` by
/// status, or that an answer put back, is already started
/// (`run_plan::PlanContext::started`); one without
/// a branch (an imported or hand-moved `in_progress` card) is planned as fresh.
fn started_stories(board: &[orchestrator::StoryLoop], component_paths: &[String]) -> HashSet<String> {
    board
        .iter()
        .filter(|l| l.phase == orchestrator::Phase::Ready)
        .filter(|l| {
            let branch = format!("agent/{}", runtime::sanitize_branch(&l.id));
            l.components.iter().filter(|c| !c.trim().is_empty()).any(|c| {
                git::RealGit.branch_exists(Path::new(&orchestrator::resolve_component_root(c, component_paths)), &branch)
            })
        })
        .map(|l| l.id.clone())
        .collect()
}

/// What a card run of a design ticket says when Claude has no stored listing (spec §6.6).
const CARD_NO_DESIGN_SERVERS: &str =
    "No design servers listed yet; built from the links' text only. Open Settings → Design servers.";

/// The MCP reach of a card run (sandbox.rs, R25(a) closed) and the note for its transcript: a
/// design story denies every server of Claude's stored listing (every name ever listed) that
/// the user did not tick; with nothing listed it reaches none and says so. Any other story
/// reaches none.
fn card_mcp_reach(has_design: bool, store: &design_servers::DesignServers) -> (sandbox::McpReach, Option<&'static str>) {
    if !has_design {
        return (sandbox::McpReach::None, None);
    }
    let listed = store.get("claude").map(|e| e.listed.clone()).unwrap_or_default();
    if listed.is_empty() {
        return (sandbox::McpReach::None, Some(CARD_NO_DESIGN_SERVERS));
    }
    let design = design_servers::design_names(store, "claude", &listed);
    (sandbox::McpReach::DesignOnly { servers: listed, design }, None)
}

/// Does any story on the board carry a Figma design (a file or frames)?
fn board_has_design(board: &[orchestrator::StoryLoop], parsed: &[stories::ParsedStory]) -> bool {
    parsed
        .iter()
        .filter(|s| s.error.is_none() && board.iter().any(|b| b.id == s.frontmatter.id))
        .any(|s| stories::has_design(&s.frontmatter))
}

/// Story statuses that count as finished for a dependency left out of a run:
/// merged only. A feature can't stack on an off-board story's branch, so an
/// unmerged one (even `in_review` or `approved`) would be built without its work.
pub(crate) const FINISHED_STATUSES: &[&str] = &["done", "merged"];

/// One issue per approved story that `depends_on` a story neither in this run
/// nor merged (see `FINISHED_STATUSES`); an unknown id counts as unfinished.
fn unfinished_dependencies(board: &[orchestrator::StoryLoop], parsed: &[stories::ParsedStory]) -> Vec<String> {
    let mut issues = Vec::new();
    for l in board {
        for dep in &l.depends_on {
            if board.iter().any(|b| &b.id == dep) {
                continue;
            }
            let finished = parsed
                .iter()
                .filter(|s| s.error.is_none() && &s.frontmatter.id == dep)
                .filter_map(|s| s.frontmatter.status.as_deref())
                .any(|st| FINISHED_STATUSES.contains(&st.trim().to_lowercase().as_str()));
            if !finished {
                issues.push(format!(
                    "{} depends on {dep}, which is not finished and not in this run; merge its PR first",
                    l.id
                ));
            }
        }
    }
    issues
}

/// The engines a run may use, in `KNOWN_ENGINES` order: those the effective
/// roles name (`engine_roles::role_engines`) over the global roles and the
/// `[orchestrator]` of every root in `roots` (`cfg` loads one; a root whose
/// config can't be read overrides nothing). `[engines] enabled` is parsed for
/// old configs but never consulted.
fn run_engines(
    global: &engine_roles::EngineRoles,
    roots: &[String],
    cfg: &dyn Fn(&Path) -> Option<config::ProjectConfig>,
) -> Vec<&'static str> {
    let overrides: Vec<config::OrchestratorSettings> =
        roots.iter().map(|r| cfg(Path::new(r)).map(|c| c.orchestrator).unwrap_or_default()).collect();
    engine_roles::role_engines(global, &overrides)
}

/// Every component root the board's stories touch, once each, in board order,
/// resolved exactly as `RealSteps` and `delivery_plan` resolve them, so the
/// pre-flight context they look roots up in is keyed alike. Deliberately every
/// story, not just dispatchable ones: stories already `InReview` still deliver.
fn board_roots(board: &[orchestrator::StoryLoop], component_paths: &[String]) -> Vec<String> {
    let mut roots: Vec<String> = Vec::new();
    for c in board.iter().flat_map(|l| &l.components).filter(|c| !c.trim().is_empty()) {
        let root = orchestrator::resolve_component_root(c, component_paths);
        if !roots.contains(&root) {
            roots.push(root);
        }
    }
    roots
}

/// The roots whose `[checks]` this run will use: those of stories that can
/// still run (`Ready`). Stories already in review or terminal run no checks,
/// though delivery still needs their roots (see `board_roots`).
fn check_roots(board: &[orchestrator::StoryLoop], component_paths: &[String]) -> HashSet<String> {
    let runnable: Vec<orchestrator::StoryLoop> =
        board.iter().filter(|l| l.phase == orchestrator::Phase::Ready).cloned().collect();
    board_roots(&runnable, component_paths).into_iter().collect()
}

/// Every `(component root, feature slug)` the board builds on, once each, in
/// board order, with roots resolved as `board_roots` resolves them.
fn feature_roots(board: &[orchestrator::StoryLoop], component_paths: &[String]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for l in board.iter().filter(|l| !l.feature.is_empty()) {
        for c in l.components.iter().filter(|c| !c.trim().is_empty()) {
            let pair = (orchestrator::resolve_component_root(c, component_paths), l.feature.clone());
            if !out.contains(&pair) {
                out.push(pair);
            }
        }
    }
    out
}

/// The commit each story's checks start from, per component root whose
/// `[checks]` this run uses (`check_roots`), as `(root, commit sha)`, in board
/// order, once each. A `Ready` story's start ref is the first that exists of
/// `feature/<slug>`, its first stacked dependency's branch, then
/// `base_refs[root]`; a story without a feature starts from `HEAD`. A story
/// none of whose refs resolve gives no start point.
fn baseline_start_points(
    board: &[orchestrator::StoryLoop],
    paths: &[String],
    base_refs: &HashMap<String, String>,
) -> Vec<(String, String)> {
    let resolve = |root: &str, r: &str| {
        let argv = ["rev-parse".to_string(), "--verify".into(), "--quiet".into(), format!("{r}^{{commit}}")];
        crate::git::run_git(Path::new(root), &argv).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    };
    let roots = check_roots(board, paths);
    let mut out: Vec<(String, String)> = Vec::new();
    for l in board.iter().filter(|l| l.phase == orchestrator::Phase::Ready) {
        for c in l.components.iter().filter(|c| !c.trim().is_empty()) {
            let root = orchestrator::resolve_component_root(c, paths);
            if !roots.contains(&root) {
                continue;
            }
            let candidates: Vec<String> = if l.feature.is_empty() {
                vec!["HEAD".into()]
            } else {
                std::iter::once(features::feature_branch(&l.feature))
                    .chain(l.stacked_on.first().map(|d| features::feature_branch(d)))
                    .chain(base_refs.get(&root).cloned())
                    .collect()
            };
            let Some(sha) = candidates.iter().find_map(|r| resolve(&root, r)) else { continue };
            let point = (root, sha);
            if !out.contains(&point) {
                out.push(point);
            }
        }
    }
    out
}

/// One component's baseline from Start's pre-flight.
struct StartBaseline {
    root: String,
    /// The component's display name.
    component: String,
    /// Its base branch name (e.g. `main`).
    base: String,
    baseline: std::sync::Arc<baseline::Baseline>,
}

/// Baseline every start point (through the session's `baselines`, so a
/// cached one is reused), collecting every pre-flight issue at once (§5.4).
/// `compute(root, commit, checks)` runs one baseline. A cancelled compute
/// gives `Err("Start cancelled")`.
fn preflight_baselines(
    points: &[(String, String)],
    base_names: &HashMap<String, String>,
    baselines: &baseline::SessionBaselines,
    compute: &dyn Fn(&str, &str, &config::Checks) -> Result<baseline::Baseline, String>,
) -> Result<(Vec<StartBaseline>, Vec<String>), String> {
    let mut started = Vec::new();
    let mut issues: Vec<String> = Vec::new();
    for (root, sha) in points {
        let cfg = config::load(Path::new(root)).unwrap_or_default();
        // Delivery pre-flight already refuses a check root without commands.
        if cfg.checks.commands.is_empty() {
            continue;
        }
        let component = delivery::component_name(root, &cfg);
        let base = base_names.get(root).cloned().unwrap_or_else(|| sha[..sha.len().min(12)].to_string());
        let key = baseline::BaselineKey { root: root.clone(), commit: sha.clone(), commands: cfg.checks.commands.clone() };
        match baselines.get_or_compute(&key, &|| compute(root, sha, &cfg.checks)) {
            Ok(b) => {
                for i in baseline::preflight_issues(&component, &base, &b) {
                    if !issues.contains(&i) {
                        issues.push(i);
                    }
                }
                started.push(StartBaseline { root: root.clone(), component, base, baseline: b });
            }
            Err(e) => match baseline::compute_error_issue(&component, &e) {
                Some(i) if !issues.contains(&i) => issues.push(i),
                Some(_) => {}
                None => return Err("Start cancelled".into()),
            },
        }
    }
    Ok((started, issues))
}

/// The red-base lines to log at Start, as `(component, line)`: one per red
/// component root not yet reported this session (`reporter`). A green start
/// point never uses up its root's report.
fn red_base_lines(started: &[StartBaseline], reporter: &baseline::RedBaseReporter) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for s in started {
        let mut ids: Vec<String> = Vec::new();
        for f in s.baseline.failures() {
            if !ids.contains(&f.id) {
                ids.push(f.id.clone());
            }
        }
        if let Some(line) = baseline::red_base_line(&s.component, &s.base, &ids) {
            if reporter.first_report(&s.root) {
                out.push((s.component.clone(), line));
            }
        }
    }
    out
}

/// Start's refusal when the board has no story to run.
const NO_READY_STORIES: &str = "no ready stories — set the ticket to Ready, then press ▶";

/// `Ok` only when no orchestration session is running or still halting;
/// otherwise says the user can `action` once it has stopped.
fn ensure_stopped(mode: &str, action: &str) -> Result<(), String> {
    if mode == "stopped" {
        Ok(())
    } else {
        Err(format!("a run is in progress ({mode}); {action} once it has stopped"))
    }
}

/// `Ok` only when no session is running or halting, no agent run is live, no
/// project brief is being generated and no Trello import is in progress. The
/// first failing check wins, in that order.
fn ensure_removable(mode: &str, live_runs: usize, briefs: usize, importing: bool) -> Result<(), String> {
    ensure_stopped(mode, "remove a project")?;
    if live_runs > 0 {
        return Err("an agent run is in progress; remove a project once it has finished".to_string());
    }
    if briefs > 0 {
        return Err("a project brief is being generated; remove a project once it has finished".to_string());
    }
    if importing {
        return Err("a Trello import is in progress; remove a project once it has finished".to_string());
    }
    Ok(())
}

/// A project group's component paths, from the registry.
fn group_paths(app: &tauri::AppHandle, group_id: i64) -> Result<Vec<String>, String> {
    let db = app.state::<Db>();
    let conn = db.0.lock().map_err(|e| e.to_string())?;
    db::group_component_paths(&conn, group_id)
}

/// The central guard while a project's key rename is pending (project keys spec §4.4): `Err`
/// with `rekey::pending`'s text for the project's first component `first`.
fn keys_pending_at(first: Option<&str>) -> Result<(), String> {
    match first.and_then(|f| rekey::pending(Path::new(f))) {
        Some(why) => Err(why),
        None => Ok(()),
    }
}

/// `keys_pending_at` for project `group_id`. Takes `Db` briefly: call it holding no `Db` lock.
fn keys_pending(app: &tauri::AppHandle, group_id: i64) -> Result<(), String> {
    keys_pending_at(group_paths(app, group_id)?.first().map(String::as_str))
}

/// `keys_pending_at` for the project holding component `path` (the oldest one, as
/// `db::group_of_component`), or `path` itself when no project holds it. Takes `Db` briefly.
pub(crate) fn keys_pending_for(app: &tauri::AppHandle, path: &str) -> Result<(), String> {
    let first = {
        let db = app.state::<Db>();
        let conn = db.0.lock().map_err(|e| e.to_string())?;
        match db::group_of_component(&conn, path.trim())? {
            Some(g) => db::group_component_paths(&conn, g)?.into_iter().next(),
            None => None,
        }
    };
    keys_pending_at(Some(first.as_deref().unwrap_or(path.trim())))
}

/// Every ticket and roadmap id of a project: each component's tickets (as their files
/// read now) and the roadmap's features and placed tickets (`roadmap.json` in the first
/// component's `.mezkaa/roadmap/`). Reads files only; takes no lock.
fn ids_in_use(paths: &[String]) -> Result<Vec<String>, String> {
    let mut ids: Vec<String> = parse_component_stories(paths)?.into_iter().map(|s| s.frontmatter.id).collect();
    if let Some(first) = paths.first() {
        let dir = roadmap_store::project_dir(Path::new(first));
        let r = roadmap_store::load_roadmap(&dir).map_err(|e| {
            let file = dir.join("roadmap.json");
            format!("{e}. Ticket numbers are read from {}: fix it or remove it.", file.display())
        })?;
        for f in r.features {
            ids.extend(f.placed.into_iter().map(|p| p.id));
            ids.push(f.id);
        }
    }
    Ok(ids)
}

/// The project's key, its component paths and the highest number the retired chat counter
/// handed out for them (`db::retired_chat_number`), `Db` held only for these reads.
fn key_and_paths(db: &Db, group_id: i64) -> Result<(String, Vec<String>, u32), String> {
    let conn = db.0.lock().map_err(|e| e.to_string())?;
    let paths = db::group_component_paths(&conn, group_id)?;
    let retired = db::retired_chat_number(&conn, &paths)?;
    Ok((db::project_key(&conn, group_id)?, paths, retired))
}

/// `reserve_ids` on a given `Db`. `Db` is taken twice, briefly: for the key and paths, then
/// for the counter's transaction; never while the files are read.
fn reserve_ids_in(db: &Db, group_id: i64, k: u32) -> Result<Vec<String>, String> {
    let (key, paths, retired) = key_and_paths(db, group_id)?;
    let on_disk = ids_in_use(&paths)?.iter().filter_map(|id| keys::number_of(id, &key)).max().unwrap_or(0);
    let highest = on_disk.max(retired);
    let first = {
        let conn = db.0.lock().map_err(|e| e.to_string())?;
        db::reserve_numbers(&conn, group_id, highest, k)?
    };
    Ok((0..k).map(|i| keys::format_id(&key, first + i)).collect())
}

/// Tests' `Db`: a migrated in-memory database holding one project `name` with `paths`.
#[cfg(test)]
fn test_db_with_project(name: &str, paths: &[String]) -> (Db, i64) {
    let conn = Connection::open_in_memory().unwrap();
    db::migrate(&conn).unwrap();
    let id = db::insert_group(&conn, name, "coding", paths).unwrap().id;
    (Db(Mutex::new(conn)), id)
}

/// The project's next `k` ids (`<KEY>-<n>`) from its counter: past the highest number in use
/// by any component's tickets (key or `STORY-`) and the roadmap's features and placed
/// tickets, past the retired chat counter's numbers, and past every number reserved before. Every ticket creator takes its id here.
/// Call it holding no `Db` lock (the run state or the roadmap edit lock may be held).
fn reserve_ids(app: &tauri::AppHandle, group_id: i64, k: u32) -> Result<Vec<String>, String> {
    reserve_ids_in(&app.state::<Db>(), group_id, k)
}

/// One id from `reserve_ids`.
fn reserve_id(app: &tauri::AppHandle, group_id: i64) -> Result<String, String> {
    reserve_ids(app, group_id, 1)?.pop().ok_or_else(|| "No ticket number was reserved.".to_string())
}

/// The New ticket form's first key: one id reserved from the project's counter.
#[tauri::command]
fn next_ticket_id(group_id: i64, app: tauri::AppHandle) -> Result<String, String> {
    keys_pending(&app, group_id)?;
    reserve_id(&app, group_id)
}

/// The New ticket form's Create: the id must be of the project's form and not used by any
/// ticket or roadmap feature of the project (`stories::scaffold_story`).
#[tauri::command]
fn scaffold_story(group_id: i64, dir: String, id: String, app: tauri::AppHandle) -> Result<String, String> {
    keys_pending(&app, group_id)?;
    let (key, paths, retired) = key_and_paths(&app.state::<Db>(), group_id)?;
    stories::scaffold_story(&dir, &id, &key, &ids_in_use(&paths)?, retired)
}

/// Propose how a project group's stories cluster into features, for the user
/// to review before a run.
#[tauri::command]
fn propose_feature_groups(group_id: i64, app: tauri::AppHandle) -> Result<features::GroupingProposal, String> {
    let parsed = parse_component_stories(&group_paths(&app, group_id)?)?;
    Ok(features::propose(&parsed))
}

/// Write the user's confirmed feature assignments into the group's stories, so
/// the next board loads only the approved ones. Returns the number included.
/// Refused while a session is running or halting.
#[tauri::command]
fn approve_run(group_id: i64, assignments: Vec<features::Assignment>, app: tauri::AppHandle) -> Result<usize, String> {
    keys_pending(&app, group_id)?;
    {
        let st = app.state::<OrchState>();
        let g = st.0.lock().map_err(|e| e.to_string())?;
        ensure_stopped(&g.mode, "change which stories are approved")?;
    }
    let parsed = parse_component_stories(&group_paths(&app, group_id)?)?;
    stories::validate_unique_ids(&parsed)?;
    features::apply_assignments(&parsed, &assignments)
}

/// What `play_run` started: how many stories run, dependencies included, and
/// the ids it pulled in as dependencies of the selection (`play_closure`).
#[derive(Serialize, Debug, PartialEq)]
struct PlayStarted {
    stories: usize,
    added: Vec<String>,
    /// One line per ready story left out, also sent to the Log: for ▶ because
    /// a story it waits on can't run (`play_closure`); for ▶ and a selection
    /// because it has a run of its own (`RunningOnItsOwn`).
    skipped: Vec<String>,
}

/// Whether ▶ may start a story: it parsed, and its trimmed, lower-cased status
/// is `ready`, empty or `in_progress` (an imported or hand-moved card, or one a
/// crash left, is picked up and finished). Anything else (backlog, blocked,
/// excluded, parked, split, in review, testing, done) is not.
fn is_playable(s: &stories::ParsedStory) -> bool {
    s.error.is_none()
        && matches!(
            s.frontmatter.status.as_deref().unwrap_or_default().trim().to_lowercase().as_str(),
            "ready" | "" | "in_progress"
        )
}

/// Statuses of a dependency Play leaves alone besides `FINISHED_STATUSES`,
/// but only when the dependency has a non-blank `feature:` line: work that is
/// done and waits on the user, on the run's board, which counts it as
/// satisfied (`StoryLoop::from_parsed` maps them to `InReview`). Without a
/// `feature:` line (an imported or hand-moved card, outside every run) only
/// `FINISHED_STATUSES` count, as in Start's `unfinished_dependencies`.
const SATISFIED_STATUSES: &[&str] = &["in_review", "ready_for_test", "approved"];

/// A dependency Play can't run: `needs` (a story in `root`'s closure) waits on
/// `dep`, which is `why` (as the refusal says it) or `short` (as a skip line
/// says it).
struct ClosureIssue {
    root: String,
    needs: String,
    dep: String,
    why: String,
    short: String,
}

/// The transitive `depends_on` closure of Play's `selected` stories: the
/// playable dependencies to add, in the order they are reached, and one issue
/// per dependency that can't run. A dependency on a split parent means its
/// phases. A finished one (`FINISHED_STATUSES`; `SATISFIED_STATUSES` with a
/// `feature:` line) is left alone. One in `SATISFIED_STATUSES` without a
/// `feature:` line was not built by Mezkaa and is an issue until it is Done.
/// Any other that is not playable (backlog, blocked, parked, excluded) is an
/// issue naming it and the selected story that needs it. So is one with a run
/// of its own (`running`), whatever its status: it is `running on its own`.
fn closure_walk<'a>(
    parsed: &'a [stories::ParsedStory],
    selected: &[&'a stories::ParsedStory],
    running: &RunningOnItsOwn<'_>,
) -> (Vec<&'a stories::ParsedStory>, Vec<ClosureIssue>) {
    let status = |s: &stories::ParsedStory| s.frontmatter.status.as_deref().unwrap_or_default().trim().to_lowercase();
    let mut chosen: HashSet<&str> = selected.iter().map(|s| s.frontmatter.id.as_str()).collect();
    let mut added: Vec<&stories::ParsedStory> = Vec::new();
    let mut issues: Vec<ClosureIssue> = Vec::new();
    // One selected story at a time, so its issues come together.
    for sel in selected {
        let root = sel.frontmatter.id.as_str();
        let mut queue = std::collections::VecDeque::from([*sel]);
        while let Some(needer) = queue.pop_front() {
            let needs = needer.frontmatter.id.as_str();
            let mut refuse = |dep: &str, why: &str, short: &str| {
                if !issues.iter().any(|i| i.root == root && i.needs == needs && i.dep == dep) {
                    issues.push(ClosureIssue {
                        root: root.into(),
                        needs: needs.into(),
                        dep: dep.into(),
                        why: why.into(),
                        short: short.into(),
                    });
                }
            };
            for dep in needer.frontmatter.depends_on.iter().map(|d| d.trim()).filter(|d| !d.is_empty()) {
                let Some(story) = parsed.iter().find(|s| s.error.is_none() && s.frontmatter.id == dep) else {
                    refuse(dep, "not a story in this project", "not a story in this project");
                    continue;
                };
                let targets: Vec<&stories::ParsedStory> = if status(story) == "split" {
                    let phase_of = |s: &&stories::ParsedStory| s.frontmatter.split_from.as_deref().map(str::trim) == Some(dep);
                    parsed.iter().filter(|s| s.error.is_none()).filter(phase_of).collect()
                } else {
                    vec![story]
                };
                if targets.is_empty() {
                    refuse(dep, "split into no phases", "split into no phases");
                }
                for t in targets {
                    let (id, st) = (t.frontmatter.id.as_str(), status(t));
                    let fm = &t.frontmatter;
                    let on_board = fm.feature.as_deref().is_some_and(|f| !f.trim().is_empty());
                    let satisfied = SATISFIED_STATUSES.contains(&st.as_str());
                    let finished = FINISHED_STATUSES.contains(&st.as_str()) || (satisfied && on_board);
                    if chosen.contains(id) {
                        continue;
                    }
                    // Checked before `finished`: a card run moves its story's
                    // status, so it is not settled until that run ends.
                    if running(t) {
                        refuse(id, "running on its own", "running on its own");
                        continue;
                    }
                    if finished {
                        continue;
                    }
                    if is_playable(t) {
                        chosen.insert(id);
                        added.push(t);
                        queue.push_back(t);
                        continue;
                    }
                    if satisfied {
                        // Outside every run: Start counts it only once it is Done.
                        let label = board::state_of_status(Some(&st)).map(board::State::label).unwrap_or_default();
                        let why = format!("in {label} and was not built by Mezkaa; it counts once it is Done");
                        let short = format!("{}, not built by Mezkaa", label.to_lowercase());
                        refuse(id, &why, &short);
                        continue;
                    }
                    let why = match st.as_str() {
                        "blocked" if fm.blocked_reasons.is_empty() => "blocked (no reason recorded)".to_string(),
                        "blocked" => format!("blocked ({})", fm.blocked_reasons.join(", ")),
                        "needs_human" => match fm.parked_reason.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
                            Some(r) => format!("needs_human ({})", timeline::park_head(r)),
                            None => st.clone(),
                        },
                        _ => st.clone(),
                    };
                    let short = if st == "needs_human" { "needs you".to_string() } else { st.replace('_', " ") };
                    refuse(id, &why, &short);
                }
            }
        }
    }
    (added, issues)
}

/// `closure_walk` for an explicit selection: the playable dependencies to
/// add, or every issue at once, one per line.
fn play_closure<'a>(
    parsed: &'a [stories::ParsedStory],
    selected: &[&'a stories::ParsedStory],
    running: &RunningOnItsOwn<'_>,
) -> Result<Vec<&'a stories::ParsedStory>, String> {
    let (added, issues) = closure_walk(parsed, selected, running);
    if issues.is_empty() {
        return Ok(added);
    }
    let lines: Vec<String> = issues
        .iter()
        .map(|i| format!("{} needs {}, which is {}; fix it or leave {} out", i.needs, i.dep, i.why, i.root))
        .collect();
    Err(lines.join("\n"))
}

/// The provisional feature names for Play's stories, by id, one name per
/// feature branch (the first story's). A `feature:` already in a story's file
/// is kept. A name taken from a label or the id whose slug is already used in
/// one of the story's roots (`taken`: delivered, or its branch exists) is not
/// reused: the story gets a fresh name of its own, its id, or its id with a
/// short `-N` suffix when that is taken too, so a new story never lands in a
/// delivered or existing feature (nor is locked to it).
fn provisional_names(all: &[&stories::ParsedStory], taken: &FeatureTaken<'_>) -> Vec<(String, String)> {
    // Labels that differ only in case or punctuation share a branch; give them
    // one name so `apply_assignments` does not refuse the pair.
    let mut names: HashMap<String, String> = HashMap::new();
    let mut out = Vec::new();
    for s in all {
        let raw = features::provisional_feature(s);
        let slug = features::feature_slug(&raw);
        let in_file = s.frontmatter.feature.as_deref().is_some_and(|f| !f.trim().is_empty());
        let name = if in_file || !taken(s, &slug) {
            names.entry(slug).or_insert(raw).clone()
        } else {
            let id = s.frontmatter.id.clone();
            let fresh = std::iter::once(id.clone())
                .chain((2..1000).map(|n| format!("{id}-{n}")))
                .find(|n| {
                    let slug = features::feature_slug(n);
                    !names.contains_key(&slug) && !taken(s, &slug)
                })
                .unwrap_or(id);
            names.insert(features::feature_slug(&fresh), fresh.clone());
            fresh
        };
        out.push((s.frontmatter.id.clone(), name));
    }
    out
}

/// What Play's Start was asked to run.
#[derive(Clone, Debug, PartialEq)]
enum Play {
    /// ▶: every ready story.
    All,
    /// Guided Play, an answer's own Start, the pump: exactly these.
    Named(Vec<String>),
    /// "Start again": these, the stopped run's unfinished tickets (and any
    /// holding a waiting answer, with those stored to ride with it); a dependent of one that can't run is
    /// skipped, as ▶ skips it, rather than refusing the Start.
    Restart(Vec<String>),
}

impl Play {
    /// The story ids asked for; `None` for ▶.
    fn ids(&self) -> Option<&[String]> {
        match self {
            Play::All => None,
            Play::Named(ids) | Play::Restart(ids) => Some(ids),
        }
    }
}

/// Play's logic, given the session `mode` and the group's parsed stories:
/// refuse unless stopped; select the playable stories (all of them, or those
/// whose id, or split parent's id, is in `play`'s ids) and the playable
/// dependencies they need (`play_closure`). With a named selection a
/// dependency that can't run refuses before any write; for ▶ (`Play::All`)
/// and "Start again" (`Play::Restart`) each story whose closure holds one is
/// skipped instead, with one line each (`PlayStarted::skipped`, also handed
/// to `start` for the Log), and the rest run. A story with a run of its own
/// (`running`) is never selected, for ▶ or a selection: it gets a skip line,
/// and its file is not written. Each story gets its provisional feature
/// (`provisional_names`, `taken` naming the slugs already used); then `start`
/// runs with all their ids. Other stories are never written, and nothing starts when nothing is
/// left (`Nothing is ready to run`, then any skip lines). `start`'s error
/// comes back unchanged.
fn play_core(
    mode: &str,
    parsed: &[stories::ParsedStory],
    play: &Play,
    taken: &FeatureTaken<'_>,
    running: &RunningOnItsOwn<'_>,
    start: &dyn Fn(Vec<String>, Vec<String>) -> Result<(), String>,
) -> Result<PlayStarted, String> {
    ensure_stopped(mode, "start another")?;
    stories::validate_unique_ids(parsed)?;
    let story_ids = play.ids();
    let mut selected: Vec<&stories::ParsedStory> = parsed
        .iter()
        .filter(|s| is_playable(s) && story_ids.is_none_or(|ids| in_selection(s, ids)))
        .collect();
    let mut skipped: Vec<String> = Vec::new();
    selected.retain(|s| {
        // A story a card run is working on is never taken, for ▶ or a
        // selection: its file is that run's.
        if running(s) {
            skipped.push(format!("{} skipped: it is running on its own; wait for that run to end", s.frontmatter.id));
            return false;
        }
        if matches!(play, Play::Named(_)) {
            return true;
        }
        // ▶ and "Start again": each story's own closure, so a dependent of a
        // skipped story is skipped too (its walk reaches the same blocker).
        match closure_walk(parsed, &[*s], running).1.first() {
            Some(i) => {
                skipped.push(format!("{} skipped: waits on {} ({})", s.frontmatter.id, i.dep, i.short));
                false
            }
            None => true,
        }
    });
    if selected.is_empty() {
        let mut lines = vec!["Nothing is ready to run".to_string()];
        lines.extend(skipped);
        return Err(lines.join("\n"));
    }
    let added = play_closure(parsed, &selected, running)?;
    let all: Vec<&stories::ParsedStory> = selected.iter().chain(added.iter()).copied().collect();
    let assignments: Vec<features::Assignment> = provisional_names(&all, taken)
        .into_iter()
        .map(|(story_id, name)| features::Assignment { story_id, feature: Some(name), included: true })
        .collect();
    features::apply_assignments(parsed, &assignments)?;
    let ids: Vec<String> = all.iter().map(|s| s.frontmatter.id.clone()).collect();
    let stories = ids.len();
    start(ids, skipped.clone())?;
    Ok(PlayStarted { stories, added: added.iter().map(|s| s.frontmatter.id.clone()).collect(), skipped })
}

/// Whether feature slug `.1` is already used in one of story `.0`'s component
/// roots (`features::slug_taken`): delivered, or its branch exists.
type FeatureTaken<'a> = dyn Fn(&stories::ParsedStory, &str) -> bool + 'a;

/// Whether a story has a live run of its own (a card's "▶ Run", in the
/// `RunRegistry`): Play neither selects, writes nor dispatches it, and a story
/// that depends on it waits.
type RunningOnItsOwn<'a> = dyn Fn(&stories::ParsedStory) -> bool + 'a;

/// ▶ and Guided Play: start every ready story (`story_ids` `None`) or only the
/// given ones, with no review screen, plus the ready stories they depend on
/// (`PlayStarted::added`). Each gets a provisional feature first (the
/// Orchestrator may regroup them). Refused while a session runs or halts;
/// `Err("Nothing is ready to run")` when the selection is empty; for ▶ a story
/// waiting on one that can't run is skipped (`PlayStarted::skipped`, and a Log
/// line); for a selection that dependency, and Start's pre-flight issues, come
/// back one per line.
#[tauri::command]
async fn play_run(group_id: i64, story_ids: Option<Vec<String>>, app: tauri::AppHandle) -> Result<PlayStarted, String> {
    crate::uitest::refuse_run()?;
    tauri::async_runtime::spawn_blocking(move || {
        let r = play_blocking(group_id, story_ids.map_or(Play::All, Play::Named), app.clone());
        if r.is_err() {
            pump_after_refused_start(&app);
        }
        r
    })
    .await
    .map_err(|e| format!("Start failed: {e}"))?
}

/// Play's Start (`play_run`'s body), on the caller's blocking thread: the
/// same refusals, pre-flight, Limits and keep-awake for ▶, Guided Play and an
/// answer's Start (`AppAnswers::start`, with the answered tickets as
/// `Play::Named`), and "Start again" (`AppAnswers::restart`, `Play::Restart`).
fn play_blocking(group_id: i64, play: Play, app: tauri::AppHandle) -> Result<PlayStarted, String> {
    crate::uitest::refuse_run()?;
    keys_pending(&app, group_id)?;
    let mode = {
        let st = app.state::<OrchState>();
        let g = st.0.lock().map_err(|e| e.to_string())?;
        g.mode.clone()
    };
    let paths = group_paths(&app, group_id)?;
    let parsed = parse_component_stories(&paths)?;
    let taken = |s: &stories::ParsedStory, slug: &str| {
        s.frontmatter.components().iter().filter(|c| !c.trim().is_empty()).any(|c| {
            features::slug_taken(Path::new(&orchestrator::resolve_component_root(c, &paths)), slug)
        })
    };
    // A story a card's own "▶ Run" is working on (`start_agent_run`
    // reserves it by its file); the registry may hold the raw or the
    // canonical path, as in `move_story`.
    let registry = app.state::<runtime::RunRegistry>();
    let running = |s: &stories::ParsedStory| {
        registry.is_running(&s.file)
            || std::fs::canonicalize(&s.file).is_ok_and(|f| registry.is_running(&f.to_string_lossy()))
    };
    play_core(&mode, &parsed, &play, &taken, &running, &|sel, notes| {
        start_orchestration_blocking(group_id, false, Some(sel), notes, app.clone())
    })
}

/// What `deliver_feature` gets for feature `slug`: `(root, default_base,
/// trusted_url)` for each component a merged story touched, once each, in
/// board order. Refuses unless pre-flight recorded a base and a trusted origin
/// for every one of them, so nothing is pushed to a URL read after workers ran.
fn delivery_plan(
    slug: &str,
    loops: &[orchestrator::StoryLoop],
    component_paths: &[String],
    ctx: &delivery::DeliveryContext,
) -> Result<Vec<(String, String, String)>, String> {
    let mut roots: Vec<String> = Vec::new();
    let merged = loops.iter().filter(|l| l.feature == slug && l.phase == orchestrator::Phase::InReview);
    for c in merged.flat_map(|l| &l.components).filter(|c| !c.trim().is_empty()) {
        let root = orchestrator::resolve_component_root(c, component_paths);
        if !roots.contains(&root) {
            roots.push(root);
        }
    }
    if roots.is_empty() {
        return Err("no merged story names a component".into());
    }
    roots
        .into_iter()
        .map(|root| match (ctx.base_names.get(&root), ctx.urls.get(&root)) {
            (Some(base), Some(url)) => Ok((root.clone(), base.clone(), url.clone())),
            _ => Err(format!("no trusted origin for {root}; run pre-flight")),
        })
        .collect()
}

/// Fill the report's base-health and kept-scope sections from the merged
/// stories' on-disk records. Base health is keyed by the component's folder
/// name (what `deliver_feature` passes to `pr_body`); kept scope changes are
/// read from the story's first component root, where they were saved.
/// Two roots with the same folder name collide on the key (as in `component_of`).
fn fill_report_extras(
    report: &mut delivery::FeatureReport,
    loops: &[orchestrator::StoryLoop],
    component_paths: &[String],
    ctx: &delivery::DeliveryContext,
) {
    let mut per_root: Vec<(String, Vec<baseline::StoryBaselineRecord>)> = Vec::new();
    let merged = loops.iter().filter(|l| l.feature == report.slug && l.phase == orchestrator::Phase::InReview);
    for l in merged {
        let mut roots: Vec<String> = Vec::new();
        for c in l.components.iter().filter(|c| !c.trim().is_empty()) {
            let root = orchestrator::resolve_component_root(c, component_paths);
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
        if let Some(first) = roots.first() {
            for k in scope::load(Path::new(first), &l.id).kept {
                report.scope_kept.push((l.id.clone(), k));
            }
        }
        for root in roots {
            let Some(rec) = baseline::load_story_record(Path::new(&root), &l.id) else { continue };
            match per_root.iter_mut().find(|(r, _)| *r == root) {
                Some((_, v)) => v.push(rec),
                None => per_root.push((root, vec![rec])),
            }
        }
    }
    // Second pass: the rulings the owner has to confirm, for every story the
    // report lists (finished, parked or errored), read from its first root.
    let listed = loops.iter().filter(|l| {
        l.feature == report.slug
            && matches!(l.phase, orchestrator::Phase::InReview | orchestrator::Phase::Parked(_) | orchestrator::Phase::Errored)
    });
    for l in listed {
        let first = l
            .components
            .iter()
            .filter(|c| !c.trim().is_empty())
            .map(|c| orchestrator::resolve_component_root(c, component_paths))
            .next();
        let Some(first) = first else { continue };
        let log = orchestrator::read_decision_entries(&orchestrator::decisions_path(Path::new(&first), &l.id));
        for (q, a) in decision::rulings_to_confirm(&log) {
            report.to_confirm.push((l.id.clone(), q, a));
        }
    }
    for (root, recs) in per_root {
        let (still_failing, fixed) = baseline::base_health(&recs);
        let name = Path::new(&root)
            .file_name()
            .map_or_else(|| root.clone(), |n| n.to_string_lossy().to_string());
        let base = ctx.base_names.get(&root).cloned().unwrap_or_default();
        report.base_health.insert(name, delivery::BaseHealth { base, still_failing, fixed });
    }
}

/// A feature's display name: the trimmed `feature:` of its first merged story
/// (or of its first story, when none merged), or the slug when that story
/// can't be read.
fn feature_name(slug: &str, loops: &[orchestrator::StoryLoop]) -> String {
    let mine = || loops.iter().filter(|l| l.feature == slug);
    mine()
        .find(|l| l.phase == orchestrator::Phase::InReview)
        .or_else(|| mine().next())
        .and_then(|l| stories::parse_story_file(Path::new(&l.file)).ok())
        .and_then(|s| s.frontmatter.feature)
        .map(|f| f.trim().to_string())
        .filter(|f| !f.is_empty())
        .unwrap_or_else(|| slug.to_string())
}

/// Push and open (or update) the linked PRs of every feature that is ready
/// (see `features::ready_for_delivery`), emitting `pr_opened` per PR (marked
/// `unchanged` when delivery changed nothing, see `raises_pr_notice`) or one
/// `pr_failed`. A completed feature that can never be delivered (see
/// `features::undeliverable`) gets its `pr_failed` too, or a quiet `pr_skipped`
/// when it had nothing to deliver; either way it counts as failed, so nothing
/// stacked on it waits forever. Each feature is tried once per session: it is marked
/// `delivered` whether or not delivery succeeded, and also `failed` if it did
/// not. A feature stacked on a `failed` one is held back (and itself counts as
/// failed) rather than delivered against the default branch: with a
/// `pr_failed` naming a dependency whose delivery really failed, or a quiet
/// `pr_skipped` when every failed feature it waits for failed only because it
/// had nothing to deliver (`quiet`, kept for the session beside `delivered`
/// and `failed`: those, and what was held back quietly on them). Repeats until
/// nothing more is ready, so a feature stacked on one delivered here goes out
/// in the same call. Works on a snapshot of the board, since `gh` and the push
/// talk to the network.
fn deliver_ready(
    board: &std::sync::Arc<Mutex<Vec<orchestrator::StoryLoop>>>,
    delivered: &mut HashSet<String>,
    failed: &mut HashSet<String>,
    quiet: &mut HashSet<String>,
    ctx: &delivery::DeliveryContext,
    component_paths: &[String],
    emit: &mut dyn FnMut(orchestrator::JudgeEvent),
) {
    let loops = {
        let Ok(b) = board.lock() else { return };
        if features::ready_for_delivery(&b, delivered).is_empty() && features::undeliverable(&b, delivered).is_empty() {
            return;
        }
        b.clone()
    };
    loop {
        let stuck = features::undeliverable(&loops, delivered);
        let ready = features::ready_for_delivery(&loops, delivered);
        if stuck.is_empty() && ready.is_empty() {
            return;
        }
        for (slug, reason) in stuck {
            delivered.insert(slug.clone());
            let name = feature_name(&slug, &loops);
            // Nothing finished, so nothing failed: a quiet skip. It still
            // counts as failed here, so what is stacked on it is held back.
            emit(if reason == features::NOTHING_TO_DELIVER {
                quiet.insert(slug.clone());
                orchestrator::JudgeEvent::nothing_to_deliver(&name, &reason)
            } else {
                orchestrator::JudgeEvent::pr_failed(&name, &reason)
            });
            failed.insert(slug);
        }
        for slug in ready {
            delivered.insert(slug.clone());
            let name = feature_name(&slug, &loops);
            // A dependency whose delivery really failed first (the reason
            // names it); then one that only had nothing to deliver, which
            // holds this one back quietly.
            let loud: HashSet<String> = failed.difference(quiet).cloned().collect();
            if let (None, Some(dep)) =
                (features::failed_dependency(&slug, &loops, &loud), features::failed_dependency(&slug, &loops, failed))
            {
                let why = format!("waits for {}, which has nothing to deliver yet", features::feature_branch(&dep));
                emit(orchestrator::JudgeEvent::nothing_to_deliver(&name, &why));
                quiet.insert(slug.clone());
                failed.insert(slug);
                continue;
            }
            let plan = match features::failed_dependency(&slug, &loops, &loud) {
                Some(dep) => Err(format!("waits for {}, whose delivery failed", features::feature_branch(&dep))),
                None => delivery_plan(&slug, &loops, component_paths, ctx),
            };
            let comps = match plan {
                Ok(c) => c,
                Err(e) => {
                    failed.insert(slug);
                    emit(orchestrator::JudgeEvent::pr_failed(&name, &e));
                    continue;
                }
            };
            let mut report = features::feature_report(&slug, &loops, &name);
            fill_report_extras(&mut report, &loops, component_paths, ctx);
            let push = |p: &Path, url: &str, b: &str, base_ref: &str| {
                delivery::push_feature(p, b, url, &ctx.allowed, base_ref)
            };
            match delivery::deliver_feature(&report, &comps, &ctx.allowed, &delivery::RealGh, &delivery::refuse_auto_run_changes, &push) {
                Ok(done) => {
                    let opened: Vec<String> = done.records.iter().map(|r| r.component.clone()).collect();
                    for r in done.records {
                        let ev = orchestrator::JudgeEvent::pr_opened(&name, &r.component, &r.url, done.updated.contains(&r.component))
                            .with_pr_detail(&r.tickets, r.incomplete);
                        emit(if done.unchanged.contains(&r.component) { ev.unchanged() } else { ev });
                    }
                    for id in orchestrator::ready_for_test_stories(&slug, &loops, &opened) {
                        if let Some(l) = loops.iter().find(|l| l.id == id) {
                            if !needs_ready_mark(Path::new(&l.file)) {
                                continue;
                            }
                            // A failed write leaves the story in_review: no event.
                            if stories::set_story_status(Path::new(&l.file), "ready_for_test").is_ok() {
                                emit(orchestrator::JudgeEvent::ready_for_test(&id));
                            }
                        }
                    }
                    for (component, why) in done.skipped {
                        emit(orchestrator::JudgeEvent::pr_skipped(&name, &component, &why));
                    }
                }
                Err(e) => {
                    failed.insert(slug);
                    emit(orchestrator::JudgeEvent::pr_failed(&name, &e));
                }
            }
        }
    }
}

/// After a PR update: the project's feedback is checked on a thread of its
/// own (never the run's), which settles its rounds and posts a round's
/// summary (`feedback_run::settle`). It waits for the check gate, never for
/// the run, and holds no lock of the run.
fn check_after_update(app: &tauri::AppHandle, group_id: i64) {
    let app = app.clone();
    std::thread::spawn(move || {
        feedback_run::check_project(&AppFeedback(app), &feedback_run::GATE, group_id, feedback_run::Trigger::AfterUpdate);
    });
}

/// Whether `ev` raises a "PR ready"/"PR updated" notice and alert: a
/// `pr_opened` whose PR the delivery opened or changed, not one marked
/// `unchanged` (a re-delivery that moved nothing).
fn raises_pr_notice(ev: &orchestrator::JudgeEvent) -> bool {
    ev.kind == "pr_opened" && ev.unchanged != Some(true)
}

/// Whether delivery should mark the story at `file` ready for test: false when its status is already
/// `ready_for_test` or past it (`approved`, `done`, `merged`), so an approved story is not set back.
fn needs_ready_mark(file: &Path) -> bool {
    match stories::parse_story_file(file) {
        Ok(s) => !matches!(s.frontmatter.status.as_deref(), Some("ready_for_test" | "approved" | "done" | "merged")),
        Err(_) => true,
    }
}

/// Live snapshot of an orchestration session, polled by the UI.
#[derive(Serialize, Clone)]
struct OrchestrationState {
    mode: String, // "preparing" | "running" | "halting" | "stopped"
    usd_spent: f64,
    running: usize,
    queued: usize,
    /// Engines usage pacing is holding back or slowing; empty when none.
    pacing: Vec<orchestrator::EnginePacing>,
    /// The step Start is on while `preparing`; `None` otherwise.
    step: Option<start_steps::StartStep>,
    /// What the run is doing (`orchestrator::activity`): `planning`,
    /// `coding`, `reviewing` or `working`; `None` once stopped. Set with
    /// `step` while preparing and with `running` by the run loop.
    activity: Option<String>,
    /// The project (group) the session belongs to; `None` when stopped.
    group_id: Option<i64>,
    /// Latest live usage reading per engine; kept across sessions.
    usage: Vec<orchestrator::EngineUsage>,
    /// The user pressed Stop during this session (`request_stop`): its end
    /// starts no run for a waiting answer (`answer_run::pump`). Not shown.
    #[serde(skip)]
    stopped_by_user: bool,
    /// The story files on the session's board that are not settled (not
    /// `InReview`, `Errored` or `Parked`), refreshed every tick. Read by the
    /// design links' lock (`story_set_design_links`). Not shown.
    #[serde(skip)]
    board_files: Vec<String>,
}

/// No session has run yet: `stopped`.
impl Default for OrchestrationState {
    fn default() -> Self {
        OrchestrationState {
            mode: "stopped".into(),
            usd_spent: 0.0,
            running: 0,
            queued: 0,
            pacing: vec![],
            step: None,
            activity: None,
            group_id: None,
            usage: vec![],
            stopped_by_user: false,
            board_files: vec![],
        }
    }
}

/// Managed state holding the current session's snapshot. A session thread
/// updates it each tick; commands read/write it under the lock.
#[derive(Default)]
struct OrchState(Mutex<OrchestrationState>);

/// The halt label the end guard reports. Engines needing a login override any
/// stop except a deliberate one (`stopped`).
fn end_halt(reason: &str, auth_down: bool) -> String {
    if auth_down && reason != "stopped" && !incident::is_real_stop(reason) {
        incident::HALT_ENGINES_NEED_LOGIN.to_string()
    } else {
        reason.to_string()
    }
}

/// Runs its closure when dropped: on every way out of a scope, a panic's
/// unwinding included.
struct OnDrop<F: FnOnce()>(Option<F>);

impl<F: FnOnce()> Drop for OnDrop<F> {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f();
        }
    }
}

impl<F: FnOnce()> OnDrop<F> {
    /// Drop without running the closure.
    fn disarm(mut self) {
        self.0 = None;
    }
}

/// Claim Start: refused unless the session is stopped, else `preparing`.
/// Called under the `OrchState` lock, so two Starts can never both prepare.
fn begin_preparing(g: &mut OrchestrationState, group_id: i64) -> Result<(), String> {
    ensure_stopped(&g.mode, "start another")?;
    g.mode = "preparing".into();
    g.group_id = Some(group_id);
    g.stopped_by_user = false;
    Ok(())
}

/// Resets a `preparing` session to `stopped` when dropped, so every early
/// return from Start (a panic included) frees Start again. Disarmed once the
/// session is running. Leaves any other mode alone.
/// When it did the reset it also releases the awake child, after the lock is
/// dropped.
fn preparing_guard<'a>(state: &'a OrchState, awake: &'a awake::Awake) -> OnDrop<impl FnOnce() + 'a> {
    OnDrop(Some(move || {
        let reset = {
            let mut g = state.0.lock().unwrap_or_else(|p| p.into_inner());
            let reset = g.mode == "preparing";
            if reset {
                g.mode = "stopped".into();
                g.step = None;
                g.activity = None;
                g.group_id = None;
            }
            reset
        };
        if reset {
            // Not a blind kill: a Start that began since the reset keeps it.
            awake.release_unless(|| mode_is_active(state));
        }
    }))
}

/// Whether a run's mode is anything but `stopped` right now: one short peek
/// under the `OrchState` lock.
fn mode_is_active(state: &OrchState) -> bool {
    state.0.lock().unwrap_or_else(|p| p.into_inner()).mode != "stopped"
}

/// What runs now, for the update gate (`update_gate::Gate::close`).
fn activity_now(app: &tauri::AppHandle) -> update_gate::Activity {
    activity_of(
        &app.state::<std::sync::Arc<busy::Busy>>(),
        &app.state::<OrchState>(),
        &app.state::<runtime::RunRegistry>(),
        &app.state::<roadmap_run::Registry>(),
        &app.state::<chat_turn::ChatRuns>(),
    )
}

/// [`activity_now`] on the given state. It takes no lock itself: each read
/// takes its own lock and lets it go before the next, so no two are ever held
/// at once and no lock order is involved.
fn activity_of(
    busy: &busy::Busy,
    orch: &OrchState,
    runs: &runtime::RunRegistry,
    roadmap: &roadmap_run::Registry,
    chats: &chat_turn::ChatRuns,
) -> update_gate::Activity {
    let busy_jobs = busy.snapshot().jobs.len();
    let session_active = mode_is_active(orch);
    let build_runs = runs.count();
    let roadmap_job = roadmap.running().is_some();
    let chat_turns = chats.count();
    update_gate::Activity { busy_jobs, session_active, build_runs, roadmap_job, chat_turns }
}

/// Whether the `keep_awake` setting is on: only a stored `"0"` is off.
fn keep_awake_on(value: Option<&str>) -> bool {
    value != Some("0")
}

#[tauri::command]
fn get_keep_awake(db: tauri::State<Db>) -> Result<bool, String> {
    let conn = db.0.lock().map_err(|e| e.to_string())?;
    Ok(keep_awake_on(db::get_app_state(&conn, "keep_awake")?.as_deref()))
}

#[tauri::command]
fn set_keep_awake(on: bool, db: tauri::State<Db>) -> Result<(), String> {
    let conn = db.0.lock().map_err(|e| e.to_string())?;
    db::set_app_state(&conn, "keep_awake", if on { "1" } else { "0" })
}

/// The session's end in the snapshot: stopped, no pacing, no start step.
/// `usd_spent`, `running` and `queued` stay as they were. Returns whether the
/// user's Stop ended it (and forgets that).
fn end_session(g: &mut OrchestrationState) -> bool {
    g.mode = "stopped".into();
    g.pacing.clear();
    g.step = None;
    g.activity = None;
    g.group_id = None;
    g.board_files.clear();
    std::mem::take(&mut g.stopped_by_user)
}

/// Folds `fresh` readings into `kept`: an engine's reading is replaced when the
/// fresh one is not older (`observed_at`), so a session's fleet does not undo
/// a newer reading a chat turn stored; the others stay.
fn merge_usage(kept: &mut Vec<orchestrator::EngineUsage>, fresh: Vec<orchestrator::EngineUsage>) {
    for f in fresh {
        match kept.iter_mut().find(|k| k.engine == f.engine) {
            Some(k) if f.observed_at >= k.observed_at => *k = f,
            Some(_) => {}
            None => kept.push(f),
        }
    }
}

/// The snapshot the UI reads: the stored one without readings whose reset has
/// passed at `now`.
fn snapshot_view(g: &OrchestrationState, now: u64) -> OrchestrationState {
    let mut v = g.clone();
    v.usage.retain(|u| u.until > now);
    if v.mode == "stopped" {
        v.activity = None;
    }
    v
}

/// Shows `step` in the snapshot, with the activity it means, only while
/// Start is `preparing`. Returns whether it was stored.
fn set_start_step(state: &OrchState, step: start_steps::StartStep) -> bool {
    let mut g = state.0.lock().unwrap_or_else(|p| p.into_inner());
    if g.mode == "preparing" {
        g.activity = orchestrator::activity(&g.mode, Some(&step.label), false, &[], false).map(str::to_string);
        g.step = Some(step);
        true
    } else {
        false
    }
}

/// `preparing` → `running`, under the `OrchState` lock, unless a Stop pressed
/// while preparing set `cancel`: that Stop wins and Start is cancelled.
fn enter_running(g: &mut OrchestrationState, cancel: &AtomicBool, queued: usize) -> Result<(), String> {
    if cancel.load(Ordering::SeqCst) {
        return Err("Start cancelled".into());
    }
    *g = OrchestrationState {
        mode: "running".into(),
        queued,
        group_id: g.group_id,
        usage: std::mem::take(&mut g.usage),
        board_files: std::mem::take(&mut g.board_files),
        ..OrchestrationState::default()
    };
    Ok(())
}

/// A Stop press, under the `OrchState` lock: `running` becomes `halting`
/// (soft; returns false). Any other mode (`halting`, `preparing`) is a hard
/// cancel: `cancel` is set and true returned, so the caller kills in-flight
/// runs too. Either way the session is marked as stopped by the user.
fn request_stop(g: &mut OrchestrationState, cancel: &AtomicBool) -> bool {
    if g.mode != "stopped" {
        g.stopped_by_user = true;
    }
    if g.mode == "running" {
        g.mode = "halting".into();
        false
    } else {
        cancel.store(true, Ordering::SeqCst);
        true
    }
}

/// What every planning call of a session is built from and validated
/// against: the parsed stories (titles, priorities), each story's acceptance
/// criteria, the authenticated engines, the session's implementers and
/// reviewers (`with_roles`; empty = the rules' defaults), the discovered
/// subagents, the global stories-at-once `max_parallel` (the plan's ceiling),
/// Play's `selection` (`with_selection`; `None` = every ready story), which
/// a board rebuilt after a split keeps to, each story's current feature name,
/// the locked stories (`locked_stories`) and the stories with a story branch
/// (`started_stories`), both filled in by `start_plan`.
struct PlanInputs {
    parsed: Vec<stories::ParsedStory>,
    criteria: HashMap<String, Vec<String>>,
    feature_names: HashMap<String, String>,
    locked: HashSet<String>,
    started: HashSet<String>,
    engines: Vec<String>,
    implementers: Vec<String>,
    reviewers: Vec<String>,
    subagents: Vec<subagents::Subagent>,
    max_parallel: usize,
    selection: Option<Vec<String>>,
}

impl PlanInputs {
    fn new(
        parsed: Vec<stories::ParsedStory>,
        engines: Vec<String>,
        subagents: Vec<subagents::Subagent>,
        max_parallel: usize,
    ) -> Self {
        let criteria = parsed
            .iter()
            .filter(|s| s.error.is_none())
            .map(|s| (s.frontmatter.id.clone(), stories::acceptance_criteria(&s.body)))
            .collect();
        let feature_names = parsed
            .iter()
            .filter(|s| s.error.is_none())
            .filter_map(|s| {
                let name = s.frontmatter.feature.as_deref().map(str::trim).filter(|f| !f.is_empty())?;
                Some((s.frontmatter.id.clone(), name.to_string()))
            })
            .collect();
        PlanInputs {
            parsed,
            criteria,
            feature_names,
            locked: HashSet::new(),
            started: HashSet::new(),
            engines,
            implementers: Vec::new(),
            reviewers: Vec::new(),
            subagents,
            max_parallel,
            selection: None,
        }
    }

    /// These inputs limited to Play's selection (see `build_group_board`).
    fn with_selection(self, selection: Option<Vec<String>>) -> Self {
        PlanInputs { selection, ..self }
    }

    /// These inputs with the session's role sets: a plan may assign only an
    /// implementer as author and only a reviewer as reviewer.
    fn with_roles(self, roles: &orchestrator::Roles) -> Self {
        PlanInputs { implementers: roles.implementers.clone(), reviewers: roles.reviewers.clone(), ..self }
    }

    fn ctx<'a>(&'a self, loops: &'a [orchestrator::StoryLoop], at_start: bool) -> run_plan::PlanContext<'a> {
        run_plan::PlanContext {
            loops,
            criteria: &self.criteria,
            engines: &self.engines,
            implementers: &self.implementers,
            reviewers: &self.reviewers,
            subagents: &self.subagents,
            feature_names: &self.feature_names,
            locked: &self.locked,
            started: &self.started,
            at_start,
        }
    }

    fn prompt(&self, loops: &[orchestrator::StoryLoop], at_start: bool) -> String {
        run_plan::build_plan_prompt(&self.ctx(loops, at_start), &self.parsed, self.max_parallel)
    }
}

/// What Start's planning step leaves for the session: the board to run (rebuilt
/// from the files when a story was split), the inputs re-plans use, the
/// timeline events to emit, the plan's `max_parallel`, and how the planning
/// call ended (fed to the fleet like any run).
struct StartPlan {
    inputs: PlanInputs,
    loops: Vec<orchestrator::StoryLoop>,
    events: Vec<orchestrator::JudgeEvent>,
    max_parallel: Option<usize>,
    call_outcome: outcome::WorkerOutcome,
    /// The plan's splits rebuilt the board from the files (`loops` is not the
    /// board `start_plan` was given): what was set on the given loops only in
    /// memory (an answer's note, allowance, engine) is not on these.
    rebuilt: bool,
    /// The plan as applied (split ids mapped, its dropped entries out), as
    /// JSON: `Some` only when a valid plan was applied, for the kept plan
    /// (`keep_start_plan`).
    answer: Option<String>,
}

/// The pre-flight's feature-branch check over `(component root, feature slug)`
/// pairs: one issue per branch Mezkaa must not build on
/// (`delivery::foreign_feature_branches`).
type BranchCheck<'a> = dyn Fn(&[(String, String)]) -> Vec<String> + 'a;

/// Start's planning step (spec §5.1): one planning call (`call` gets the
/// prompt) with `at_start`, validated whole. A valid plan's splits are written
/// (`split::write_phases`; a failed one leaves its parent whole and the rest of
/// the plan still applies), the board is re-read from the files, the plan's ids
/// on a split parent are mapped to its phases, the plan's features are settled
/// (`regroup_features`), and the plan is laid over the board, which is then
/// restacked. An invalid answer or a call that did not complete is
/// `plan_rejected` with the board and every file untouched: `RulePlanner` runs
/// alone and the provisional features stand. Never refuses Start. `foreign`
/// is the pre-flight's feature-branch check (`delivery::foreign_feature_branches`).
fn start_plan(
    inputs: PlanInputs,
    loops: Vec<orchestrator::StoryLoop>,
    paths: &[String],
    call: &dyn Fn(&str) -> Result<String, outcome::WorkerOutcome>,
    foreign: &BranchCheck<'_>,
) -> StartPlan {
    let inputs = PlanInputs { locked: locked_stories(&loops, paths), started: started_stories(&loops, paths), ..inputs };
    // No plan applies: the provisional features stand, and are recorded.
    let rejected = |inputs: PlanInputs, loops: Vec<orchestrator::StoryLoop>, why: &str, call_outcome| {
        let mut events = vec![orchestrator::JudgeEvent::plan_rejected(why)];
        let grouping = grouping_lines(&loops, &run_plan::current_feature_names(&loops, &inputs.feature_names));
        if !grouping.is_empty() {
            events.push(orchestrator::JudgeEvent::plan(&grouping));
        }
        StartPlan { inputs, loops, events, max_parallel: None, call_outcome, rebuilt: false, answer: None }
    };
    let text = match call(&inputs.prompt(&loops, true)) {
        Ok(t) => t,
        Err(o) => {
            let why = format!("the planning call did not complete: {}", o.label());
            return rejected(inputs, loops, &why, o);
        }
    };
    let completed = || outcome::WorkerOutcome::Completed;
    let plan = match run_plan::parse_and_validate(&text, &inputs.ctx(&loops, true)) {
        Ok(p) => p,
        Err(errs) => return rejected(inputs, loops, &errs.join("; "), completed()),
    };
    let mut lines: Vec<String> = Vec::new();
    if !plan.summary.trim().is_empty() {
        lines.push(plan.summary.trim().to_string());
    }
    let mut phases_of: HashMap<String, Vec<String>> = HashMap::new();
    // Each written split: its parent's file and bytes before, and its phase
    // files, so a board that can't be rebuilt rolls them back.
    let mut written: Vec<(PathBuf, Vec<u8>, Vec<PathBuf>)> = Vec::new();
    for sp in &plan.splits {
        // Validated: a fresh ready story on the board, so it parsed.
        let Some(parent) = inputs.parsed.iter().find(|s| s.error.is_none() && s.frontmatter.id == sp.story) else {
            continue;
        };
        let ids: Vec<String> = (1..=sp.phases.len()).map(|k| format!("{}-P{k}", sp.story)).collect();
        // A phase id another story already has (in any component) would make
        // the rebuilt board refuse the duplicate.
        let taken = ids.iter().find(|id| inputs.parsed.iter().any(|s| &s.frontmatter.id == *id));
        let parent_file = PathBuf::from(&parent.file);
        let res = match (taken, std::fs::read(&parent_file)) {
            (Some(id), _) => Err(format!("story id {id} is already taken")),
            (None, Err(e)) => Err(format!("cannot read {}: {e}", parent_file.display())),
            (None, Ok(before)) => split::write_phases(parent, sp).map(|phases| (before, phases)),
        };
        match res {
            Ok((before, phases)) => {
                lines.push(format!("{} split into {}", sp.story, ids.join(", ")));
                phases_of.insert(sp.story.clone(), ids);
                written.push((parent_file, before, phases));
            }
            Err(e) => lines.push(format!("{} not split: {e}", sp.story)),
        }
    }
    let (inputs, mut loops) = if phases_of.is_empty() {
        (inputs, loops)
    } else {
        match parse_component_stories(paths).and_then(|p| build_group_board(&p, inputs.selection.as_deref()).map(|b| (p, b))) {
            Ok((parsed, board)) => {
                let rebuilt = PlanInputs::new(parsed, inputs.engines, inputs.subagents, inputs.max_parallel);
                let rebuilt = PlanInputs {
                    implementers: inputs.implementers,
                    reviewers: inputs.reviewers,
                    locked: inputs.locked,
                    started: inputs.started,
                    ..rebuilt
                };
                (rebuilt.with_selection(inputs.selection), board)
            }
            Err(e) => {
                // Nothing applied partly: undo the splits so the files match
                // the unsplit board the session runs.
                let mut why = format!("the stories could not be re-read after splitting, so the splits were undone: {e}");
                for (parent_file, before, phases) in &written {
                    for p in phases {
                        let _ = std::fs::remove_file(p);
                    }
                    if let Err(w) = std::fs::write(parent_file, before) {
                        why.push_str(&format!("; could not restore {}: {w}", parent_file.display()));
                    }
                }
                return rejected(inputs, loops, &why, completed());
            }
        }
    };
    lines.extend(plan.feature_notes.iter().cloned());
    let rebuilt = !phases_of.is_empty();
    let mut mapped = map_split_ids(&plan, &phases_of);
    lines.extend(drop_cycle_deps(&mut mapped, &loops));
    lines.extend(regroup_features(&mut mapped, &loops, &inputs, paths, foreign));
    let applied = orchestrator::apply_run_plan(&mut loops, &mapped, true);
    restack(&mut loops);
    // The plan's own `features:` lines name only what it moved; the final
    // grouping, below, names every feature.
    let (moved, other): (Vec<String>, Vec<String>) = applied.lines.into_iter().partition(|l| l.starts_with("features: "));
    lines.extend(other);
    if lines.is_empty() && moved.is_empty() {
        lines.push("the plan changes nothing".into());
    }
    let mut names = run_plan::current_feature_names(&loops, &inputs.feature_names);
    for (id, name) in &mapped.features {
        names.insert(id.clone(), name.trim().to_string());
    }
    lines.extend(grouping_lines(&loops, &names));
    StartPlan {
        inputs,
        loops,
        events: vec![orchestrator::JudgeEvent::plan(&lines)],
        max_parallel: applied.max_parallel,
        call_outcome: completed(),
        rebuilt,
        answer: serde_json::to_string(&mapped).ok(),
    }
}

/// Where the kept plan lives and how its use shows (I4, `plan_reuse`).
struct KeepPlan<'a> {
    /// The first component: the kept plan and the timelines.
    root: &'a Path,
    /// `plan_reuse::roles_text` of the session's roles and engines.
    roles_text: &'a str,
    now_ms: u64,
    /// Sets the planning step's detail.
    detail: &'a dyn Fn(&str),
    /// The detail while the model plans: the Orchestrator's engine.
    engine: &'a str,
}

/// The fingerprint of the board a plan is made for (`plan_reuse::fingerprint`),
/// read from the story files as `build_group_board` reads them, the same way
/// after a plan is applied and before the next Start plans: the board's
/// `Ready` tickets with their file texts, every board ticket's feature slug,
/// `selection` and `roles_text`. `None` when the stories or a file can't be read.
fn start_fingerprint(paths: &[String], selection: Option<&[String]>, roles_text: &str) -> Option<String> {
    let parsed = parse_component_stories(paths).ok()?;
    let board = build_group_board(&parsed, selection).ok()?;
    let mut ready = Vec::new();
    for l in board.iter().filter(|l| l.phase == orchestrator::Phase::Ready) {
        ready.push((l.id.clone(), std::fs::read_to_string(&l.file).ok()?));
    }
    let features: Vec<(String, String)> = board.iter().map(|l| (l.id.clone(), l.feature.clone())).collect();
    Some(plan_reuse::fingerprint(&ready, roles_text, selection, &features))
}

/// The kept plan when it may stand in for the planning call (`plan_reuse::reusable`).
/// Its session is cut off when its timeline file exists and has no
/// `session_end`; a missing file proves nothing, so it is not.
fn reusable_plan(root: &Path, fingerprint_now: &str, now_ms: u64) -> Option<plan_reuse::StoredPlan> {
    let stored = plan_reuse::load(root)?;
    let known = timeline::sessions(root).contains(&stored.session);
    let cut_off = known && !timeline::read(root, &stored.session).iter().any(|e| e.kind == "session_end");
    plan_reuse::reusable(&stored, now_ms, cut_off, fingerprint_now).then_some(stored)
}

/// Start's planning step (`start_plan`), with the kept plan (I4): when the
/// last session was cut off within 12 hours and the board is as that plan
/// left it (`reusable_plan`, the fingerprint read now), its stored answer
/// stands in for the planning call and the step's detail says
/// `reusing the plan from HH:MM`. It is validated as any answer; one that no
/// longer fits the board (`plan_rejected`, nothing touched) falls back to the
/// planning call, and the detail names the engine again. Returns the time the
/// kept plan was made when it was used.
fn plan_or_reuse(
    inputs: PlanInputs,
    loops: Vec<orchestrator::StoryLoop>,
    paths: &[String],
    call: &dyn Fn(&str) -> Result<String, outcome::WorkerOutcome>,
    foreign: &BranchCheck<'_>,
    keep: &KeepPlan<'_>,
) -> (StartPlan, Option<u64>) {
    let now = start_fingerprint(paths, inputs.selection.as_deref(), keep.roles_text);
    let Some(stored) = now.and_then(|fp| reusable_plan(keep.root, &fp, keep.now_ms)) else {
        return (start_plan(inputs, loops, paths, call, foreign), None);
    };
    (keep.detail)(&plan_reuse::step_detail(stored.at_ms));
    let kept = |_: &str| -> Result<String, outcome::WorkerOutcome> { Ok(stored.answer.clone()) };
    let sp = start_plan(inputs, loops, paths, &kept, foreign);
    if sp.answer.is_some() {
        return (sp, Some(stored.at_ms));
    }
    (keep.detail)(keep.engine);
    (start_plan(sp.inputs, sp.loops, paths, call, foreign), None)
}

/// Keep the plan of a session that now runs (I4): `answer` (`StartPlan::answer`)
/// with its splits emptied, made at `at_ms`, with the board's `fingerprint`
/// after it was applied. Only when the session's timeline is open, so its end
/// is written as `session_end`; anything else (no valid plan, no timeline, a
/// board that can't be read, a failed write) leaves no kept plan. Best-effort:
/// a failure is logged and never stops the run.
fn keep_start_plan(root: &Path, session: &str, timeline_open: bool, answer: Option<&str>, at_ms: u64, fingerprint: Option<String>) {
    let kept = match (timeline_open, answer, fingerprint) {
        (true, Some(answer), Some(fingerprint)) => plan_reuse::strip_splits(answer)
            .map(|answer| plan_reuse::StoredPlan { session: session.to_string(), at_ms, answer, fingerprint }),
        _ => Err(String::new()),
    };
    let saved = kept.and_then(|plan| plan_reuse::save(root, &plan));
    if let Err(e) = saved {
        plan_reuse::clear(root);
        if !e.is_empty() {
            eprintln!("[mezkaa] the plan was not kept: {e}");
        }
    }
}

/// The run's final feature grouping: one `features: <name> = <ids>` line per
/// feature its `Ready` stories are in, in board order, named as `names` (story
/// id → feature name) names its first story, else by its slug.
fn grouping_lines(loops: &[orchestrator::StoryLoop], names: &BTreeMap<String, String>) -> Vec<String> {
    let mut groups: Vec<(String, String, Vec<&str>)> = Vec::new();
    for l in loops.iter().filter(|l| l.phase == orchestrator::Phase::Ready && !l.feature.is_empty()) {
        match groups.iter_mut().find(|(slug, _, _)| *slug == l.feature) {
            Some((_, _, ids)) => ids.push(&l.id),
            None => {
                let name = names.get(&l.id).cloned().unwrap_or_else(|| l.feature.clone());
                groups.push((l.feature.clone(), name, vec![&l.id]));
            }
        }
    }
    groups.into_iter().map(|(_, name, ids)| format!("features: {name} = {}", ids.join(", "))).collect()
}

/// Settle the validated, split-mapped plan's `features` (story id → name)
/// against the board, which still has the provisional features, leaving in
/// `plan.features` only the entries to apply:
/// - an entry moving a story into a feature already delivered
///   (`features::is_delivered`) in one of its roots is dropped: its work
///   would land on an open PR;
/// - each feature that would take a story into a component root where it was
///   not before has its branch re-checked (`foreign`, as pre-flight does); one
///   that would collide sends every story the plan moved into it back to its
///   provisional feature, with one line;
/// - a story sent back can share a slug with a name still in the plan, so
///   those clashes are dropped again (`run_plan::drop_slug_collisions`);
/// - a regroup that would put features on a dependency cycle they are not on
///   with the provisional features (the plan's inferred dependencies counted
///   both ways) is undone whole.
///
/// Then every entry whose name differs from the story's current one is written
/// to its file (`features::apply_assignments`); a write that fails applies
/// none on the board. Returns the lines to log.
fn regroup_features(
    plan: &mut run_plan::RunPlan,
    loops: &[orchestrator::StoryLoop],
    inputs: &PlanInputs,
    paths: &[String],
    foreign: &BranchCheck<'_>,
) -> Vec<String> {
    let mut lines = Vec::new();
    let entries = &mut plan.features;
    entries.retain(|id, _| loops.iter().any(|l| &l.id == id));
    let joins_delivered = |l: &orchestrator::StoryLoop, slug: &str| {
        l.feature != slug
            && l.components.iter().filter(|c| !c.trim().is_empty()).any(|c| {
                features::is_delivered(Path::new(&orchestrator::resolve_component_root(c, paths)), slug)
            })
    };
    let delivered: Vec<String> = entries
        .iter()
        .filter(|(id, name)| loops.iter().any(|l| &l.id == *id && joins_delivered(l, &features::feature_slug(name))))
        .map(|(id, _)| id.clone())
        .collect();
    for id in delivered {
        entries.remove(&id);
        lines.push(format!("plan: feature for {id} kept (feature already delivered)"));
    }
    if entries.is_empty() {
        return lines;
    }
    let before = feature_roots(loops, paths);
    let mut after = loops.to_vec();
    for l in after.iter_mut() {
        if let Some(name) = entries.get(&l.id) {
            l.feature = features::feature_slug(name);
        }
    }
    let mut checked: Vec<String> = Vec::new();
    for (root, slug) in feature_roots(&after, paths) {
        if before.contains(&(root.clone(), slug.clone())) || checked.contains(&slug) {
            continue;
        }
        checked.push(slug.clone());
        let pairs: Vec<(String, String)> = feature_roots(&after, paths)
            .into_iter()
            .filter(|(r, s)| s == &slug && !before.contains(&(r.clone(), s.clone())))
            .collect();
        let issues = foreign(&pairs);
        if issues.is_empty() {
            continue;
        }
        // Only the stories the plan moved; one already in the feature stays.
        let moved: Vec<String> = entries
            .iter()
            .filter(|(id, n)| features::feature_slug(n) == slug && loops.iter().any(|l| &l.id == *id && l.feature != slug))
            .map(|(id, _)| id.clone())
            .collect();
        let name = moved.first().and_then(|id| entries.get(id)).cloned().unwrap_or_else(|| slug.clone());
        for id in &moved {
            entries.remove(id);
        }
        lines.push(format!(
            "plan: feature {name} not used, so {} keep their features ({})",
            moved.join(", "),
            issues.join("; ")
        ));
    }
    let current = run_plan::current_feature_names(loops, &inputs.feature_names);
    for (id, why) in run_plan::drop_slug_collisions(entries, &current) {
        lines.push(format!("plan: feature for {id} kept ({why})"));
    }
    if let Some(cycle) = new_feature_cycle(plan, loops) {
        lines.push(format!("plan: features not regrouped (would create a feature dependency cycle: {})", cycle.join(" → ")));
        plan.features.clear();
        return lines;
    }
    let entries = &mut plan.features;
    let writes: Vec<features::Assignment> = entries
        .iter()
        .filter(|(id, name)| current.get(*id) != Some(*name))
        .map(|(id, name)| features::Assignment { story_id: id.clone(), feature: Some(name.clone()), included: true })
        .collect();
    if !writes.is_empty() {
        if let Err(e) = features::apply_assignments(&inputs.parsed, &writes) {
            lines.push(format!(
                "plan: features not regrouped (write failed: {e}); some story files may already show the new feature — the next Start re-reads them"
            ));
            entries.clear();
        }
    }
    lines
}

/// Drops, from the plan's inferred dependencies, each one that would put a
/// feature on a dependency cycle it was not on before (kept ones counted), and
/// has the two stories run apart instead (a `conflicts` pair). The 2026-12-10
/// Tidepool run showed the Orchestrator's dependencies closing a loop between
/// features, which `new_feature_cycle` does not see because it only covers
/// regroups. A cycle already written in the stories stays. Returns the lines.
fn drop_cycle_deps(plan: &mut run_plan::RunPlan, loops: &[orchestrator::StoryLoop]) -> Vec<String> {
    let board = |depends: Vec<run_plan::InferredDep>| {
        let mut b = loops.to_vec();
        orchestrator::apply_run_plan(&mut b, &run_plan::RunPlan { depends, ..run_plan::RunPlan::default() }, true);
        restack(&mut b);
        b
    };
    let mut lines = Vec::new();
    let mut kept: Vec<run_plan::InferredDep> = Vec::new();
    for d in std::mem::take(&mut plan.depends) {
        let (before, after) = (board(kept.clone()), {
            let mut k = kept.clone();
            k.push(d.clone());
            board(k)
        });
        let slugs: BTreeSet<String> = after.iter().map(|l| l.feature.clone()).filter(|f| !f.is_empty()).collect();
        let cycle = slugs
            .into_iter()
            .filter(|s| features::dependency_cycle(s, &before).is_none())
            .find_map(|s| features::dependency_cycle(&s, &after));
        match cycle {
            Some(path) => {
                lines.push(format!(
                    "plan: {} waits on {} dropped (would create a feature dependency cycle: {}); they run apart instead",
                    d.story,
                    d.on,
                    path.join(" → ")
                ));
                plan.conflicts.push(vec![d.story.clone(), d.on.clone()]);
            }
            None => kept.push(d),
        }
    }
    plan.depends = kept;
    lines
}

/// The first feature-level dependency cycle (`features::dependency_cycle`)
/// that applying `plan` with its `features` gives the board and applying it
/// without them does not, through a feature not on a cycle before. Both
/// boards get the plan's inferred dependencies and are restacked.
fn new_feature_cycle(plan: &run_plan::RunPlan, loops: &[orchestrator::StoryLoop]) -> Option<Vec<String>> {
    let board = |features: BTreeMap<String, String>| {
        let mut b = loops.to_vec();
        orchestrator::apply_run_plan(&mut b, &run_plan::RunPlan { features, ..plan.clone() }, true);
        restack(&mut b);
        b
    };
    let (before, after) = (board(BTreeMap::new()), board(plan.features.clone()));
    let slugs: BTreeSet<String> = after.iter().map(|l| l.feature.clone()).filter(|f| !f.is_empty()).collect();
    slugs
        .into_iter()
        .filter(|s| features::dependency_cycle(s, &before).is_none())
        .find_map(|s| features::dependency_cycle(&s, &after))
}

/// `plan` with every id of a split parent (a key of `phases_of`) replaced by
/// its phases: an `order` entry by the phases in place; an `assign`, `reasons`,
/// `features`, `alone` or `conflicts` entry copied to each phase; a dependency
/// on (or of) the parent by one per phase. Its splits are dropped (already
/// written), and so are its `feature_notes` (the caller logs them).
fn map_split_ids(plan: &run_plan::RunPlan, phases_of: &HashMap<String, Vec<String>>) -> run_plan::RunPlan {
    let ids = |id: &String| phases_of.get(id).cloned().unwrap_or_else(|| vec![id.clone()]);
    let mut out = run_plan::RunPlan {
        summary: plan.summary.clone(),
        order: plan.order.iter().flat_map(ids).collect(),
        alone: plan.alone.iter().flat_map(ids).collect(),
        conflicts: plan.conflicts.iter().map(|g| g.iter().flat_map(ids).collect()).collect(),
        max_parallel: plan.max_parallel,
        ..Default::default()
    };
    for (id, why) in &plan.reasons {
        for p in ids(id) {
            out.reasons.insert(p, why.clone());
        }
    }
    for (id, a) in &plan.assign {
        for p in ids(id) {
            out.assign.insert(p, a.clone());
        }
    }
    for (id, name) in &plan.features {
        for p in ids(id) {
            out.features.insert(p, name.clone());
        }
    }
    for d in &plan.depends {
        for story in ids(&d.story) {
            for on in ids(&d.on) {
                out.depends.push(run_plan::InferredDep { story: story.clone(), on, why: d.why.clone() });
            }
        }
    }
    out
}

/// One re-plan at a time (spec §5.1.7): `trigger` marks the board changed;
/// `take_start` starts a re-plan when it changed and none is in flight;
/// `done` ends the one in flight. Triggers while one runs fold into one more.
#[derive(Debug, Default)]
struct ReplanGate {
    dirty: bool,
    inflight: bool,
}

impl ReplanGate {
    fn trigger(&mut self) {
        self.dirty = true;
    }

    fn take_start(&mut self) -> bool {
        if self.dirty && !self.inflight {
            self.dirty = false;
            self.inflight = true;
            true
        } else {
            false
        }
    }

    fn done(&mut self) {
        self.inflight = false;
    }

    /// `take_start`, only while the Orchestrator is `Up`: the engine to call.
    /// While it is `BackAt` or `Down` the trigger is kept and nothing is in
    /// flight, so no dependent is held (`Caps.replan_pending`) for a re-plan
    /// that cannot run.
    fn start_when_up(&mut self, orchestrator: &orchestrator::OrchestratorState) -> Option<String> {
        match orchestrator {
            orchestrator::OrchestratorState::Up(engine) if self.take_start() => Some(engine.clone()),
            _ => None,
        }
    }
}

/// A re-plan's planning call came back: validate its answer against the board
/// as it is now (`at_start = false`), and apply it (its `max_parallel`
/// replacing the last one in `plan_parallel`) or reject it (the last plan
/// stays). Whatever the result, the re-plan is `done`.
fn settle_replan(
    board: &Mutex<Vec<orchestrator::StoryLoop>>,
    result: &Result<String, outcome::WorkerOutcome>,
    inputs: &PlanInputs,
    gate: &mut ReplanGate,
    plan_parallel: &mut Option<usize>,
) -> orchestrator::JudgeEvent {
    gate.done();
    let text = match result {
        Ok(t) => t,
        Err(o) => {
            return orchestrator::JudgeEvent::plan_rejected(&format!("the re-plan did not complete: {}", o.label()))
        }
    };
    let mut loops = board.lock().unwrap_or_else(|p| p.into_inner());
    let plan = match run_plan::parse_and_validate(text, &inputs.ctx(&loops, false)) {
        Ok(p) => p,
        Err(errs) => return orchestrator::JudgeEvent::plan_rejected(&errs.join("; ")),
    };
    let applied = orchestrator::apply_run_plan(&mut loops, &plan, false);
    *plan_parallel = applied.max_parallel;
    let mut lines: Vec<String> = Vec::new();
    if !plan.summary.trim().is_empty() {
        lines.push(plan.summary.trim().to_string());
    }
    // A re-plan's features are all dropped (`run_plan::validate`): say so.
    lines.extend(plan.feature_notes.iter().cloned());
    lines.extend(applied.lines);
    if lines.is_empty() {
        lines.push("the plan changes nothing".into());
    }
    orchestrator::JudgeEvent::plan(&lines)
}

/// Whether the board still has work a plan can shape: a story `Ready`,
/// `Waiting` or in flight. A finished board is not re-planned.
fn board_has_work(loops: &[orchestrator::StoryLoop]) -> bool {
    loops.iter().any(|l| {
        matches!(
            l.phase,
            orchestrator::Phase::Ready
                | orchestrator::Phase::Waiting { .. }
                | orchestrator::Phase::AwaitingOrchestrator(_)
        )
            || orchestrator::is_in_flight(&l.phase)
    })
}

/// The engine to start a re-plan on now, if one should start: the board
/// changed (`gate`), the board still has work, the session is not stopping
/// nor over a limit (a call would spend for nothing), and the Orchestrator is
/// `Up` (`ReplanGate::start_when_up`).
fn take_replan(
    gate: &mut ReplanGate,
    caps: &orchestrator::Caps,
    board: &[orchestrator::StoryLoop],
    stopping: bool,
) -> Option<String> {
    if stopping || caps.over_wall_clock || !board_has_work(board) {
        return None;
    }
    gate.start_when_up(&caps.orchestrator)
}

/// A parallel cap under the plan: `min(configured, plan)`, at least 1. The
/// configured cap is the ceiling; a plan never raises it.
fn plan_parallel(configured: usize, plan: Option<usize>) -> usize {
    plan.map_or(configured, |p| configured.min(p.max(1)))
}

/// The timeline events that change the board enough to re-plan (spec §5.1.7):
/// a park, an answered ticket and each ticket it unblocked going back in, and
/// an engine pausing or resuming.
fn is_replan_trigger(kind: &str) -> bool {
    matches!(kind, "parked" | "answered" | "unblocked" | "engine_paused" | "engine_resumed")
}

/// The session's hard-Stop flag, shared with its `RealSteps`: a hard Stop sets
/// it, killing running checks and init; Start clears it.
#[derive(Default)]
struct SessionCancel(std::sync::Arc<AtomicBool>);

/// How many project briefs (Init) are being generated right now. Removing a
/// project is refused while any is.
#[derive(Default)]
struct BriefRuns(std::sync::Arc<std::sync::atomic::AtomicUsize>);

/// Releases one `BriefRuns` slot on drop. `Send`, so it can move into the
/// blocking worker that runs the pipeline.
struct BriefGuard(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl Drop for BriefGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl BriefRuns {
    fn begin(&self) -> BriefGuard {
        self.0.fetch_add(1, Ordering::SeqCst);
        BriefGuard(self.0.clone())
    }

    fn count(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

/// Start the deterministic autopilot for a project group: resolve its
/// components, build the merged board of approved stories, run pre-flight
/// (story dependencies and `delivery::preflight`), probe for authenticated engines,
/// baseline each component's checks on its start commit (refusing a machine
/// that can't run them), then spawn a background thread that drives the
/// concurrent `tick`/`reap` executor until drained/halted, emitting
/// `judge-progress` events along the way. Async, so a minutes-long baseline
/// never blocks the main thread; the session is `preparing` meanwhile, which
/// refuses another Start, and a Stop then cancels this one. The blocking
/// work (git, probes, baselines) runs on the blocking pool, never on an
/// async runtime worker.
/// `selection` is the crash auto-resume handing back the marker's Play
/// selection; omitted (`None`) runs every approved story, as before.
#[tauri::command]
async fn start_orchestration(
    group_id: i64,
    resumed: Option<bool>,
    selection: Option<Vec<String>>,
    app: tauri::AppHandle,
) -> Result<(), String> {
    crate::uitest::refuse_run()?;
    tauri::async_runtime::spawn_blocking(move || {
        let r = start_orchestration_blocking(group_id, resumed.unwrap_or(false), selection, Vec::new(), app.clone());
        if r.is_err() {
            pump_after_refused_start(&app);
        }
        r
    })
    .await
    .map_err(|e| format!("Start failed: {e}"))?
}

/// `start_orchestration`'s body, run on a blocking thread. Its `preparing`
/// guard resets the mode on any early return or panic. A `selection` limits
/// the board's `Ready` stories to those ids (see `build_group_board`) and is
/// recorded in the crash marker so a resumed run keeps it. `notes` are extra
/// info lines for the Log (Play's skipped stories).
fn start_orchestration_blocking(
    group_id: i64,
    resumed: bool,
    selection: Option<Vec<String>>,
    notes: Vec<String>,
    app: tauri::AppHandle,
) -> Result<(), String> {
    crate::uitest::refuse_run()?;
    keys_pending(&app, group_id)?;
    let st = app.state::<OrchState>();
    let cancel = app.state::<SessionCancel>().0.clone();
    {
        let mut g = st.0.lock().map_err(|e| e.to_string())?;
        begin_preparing(&mut g, group_id)?;
        // A fresh (unset) hard-Stop flag, cleared under the same lock Stop sets
        // it under: from here on a Stop cancels this Start. Network retries
        // are on again until a hard Stop.
        cancel.store(false, Ordering::SeqCst);
        git::allow_network_retries();
    }
    // The setting is read here only, with no other lock held; the checkbox
    // takes effect at the next run.
    let want_awake = {
        let db = app.state::<Db>();
        let on = match db.0.lock() {
            Ok(conn) => keep_awake_on(db::get_app_state(&conn, "keep_awake").ok().flatten().as_deref()),
            Err(_) => true,
        };
        on
    };
    app.state::<awake::Awake>().set(want_awake);
    // Tells the UI Start is over, on every return. Declared BEFORE `preparing`:
    // locals drop in reverse order, so this runs after the mode has left
    // `preparing` and the UI's re-read of the snapshot sees it.
    let app_over = app.clone();
    let _start_over = OnDrop(Some(move || {
        let _ = app_over.emit("start-progress", Option::<start_steps::StartStep>::None);
    }));
    let preparing = preparing_guard(st.inner(), app.state::<awake::Awake>().inner());
    // The steps Start goes through, shown in the snapshot and as
    // `start-progress`. The mutex is never held across the snapshot lock or
    // the emit.
    let start_log = Mutex::new(start_steps::StartSteps::default());
    let show_step = |step: start_steps::StartStep| {
        set_start_step(st.inner(), step.clone());
        let _ = app.emit("start-progress", &step);
        // The UI re-reads the snapshot on it, for the step's activity.
        let _ = app.emit("activity-changed", ());
    };
    let step = |label: &str, detail: Option<&str>| {
        let s = start_log.lock().unwrap_or_else(|p| p.into_inner()).begin(label, detail, orchestrator::unix_now());
        show_step(s);
    };
    let step_detail = |text: &str| {
        let s = start_log.lock().unwrap_or_else(|p| p.into_inner()).detail(text);
        if let Some(s) = s {
            show_step(s);
        }
    };
    let (paths, project_name) = {
        let db = app.state::<Db>();
        let conn = db.0.lock().map_err(|e| e.to_string())?;
        let paths = db::group_component_paths(&conn, group_id)?;
        // The name only labels a phone alert: unreadable is an empty name.
        let name = db::get_group(&conn, group_id).map(|g| g.name).unwrap_or_default();
        (paths, name)
    };
    if paths.is_empty() {
        return Err("this project has no components".into());
    }
    for p in &paths {
        let _ = crate::git::prune_worktrees(std::path::Path::new(p));
    }

    // Only approved stories run.
    let parsed = parse_component_stories(&paths)?;
    let mut loops = build_group_board(&parsed, selection.as_deref())?;
    if loops.is_empty() {
        return Err(NO_READY_STORIES.into());
    }
    // Read once, before any closure: the notices sent to the phone name the
    // project and link by repo, and the run's handlers must not read either.
    // After the refusals above, so a refused start runs no `git`.
    let repo_slugs = project_repo_slugs(&paths);

    // The global Engine roles and Limits, read once here for the whole run.
    let (global_roles, limits) = {
        let db = app.state::<Db>();
        let conn = db.0.lock().map_err(|e| e.to_string())?;
        (engine_roles::load(&conn), limits::load(&conn))
    };

    // Only the engines the effective roles name may run (spec §5): the global
    // roles plus the overrides of every root this run touches, and the first
    // component's, whose overrides the roles resolve with. `[engines] enabled`
    // is ignored. An engine no role names is not even probed.
    let roots = board_roots(&loops, &paths);
    let mut role_roots = roots.clone();
    if !role_roots.contains(&paths[0]) {
        role_roots.push(paths[0].clone());
    }
    let candidates = run_engines(global_roles.as_ref().unwrap_or(&Default::default()), &role_roots, &|r| config::load(r).ok());
    if candidates.is_empty() {
        return Err("no engine is named by the Engine roles — set them in Settings → Engine roles".into());
    }

    // Authenticated engines, project-wide (skip not-ok — quota awareness).
    // Probed before the network pre-flight, which is pointless without them.
    // The probes inherit the first component's `[env] pass`, the same list the
    // session's engine children get (RealSteps::env_pass), so an engine that
    // logs in through a passed key is not dropped as logged out.
    let probe_pass = orchestrator::component_env_pass(Path::new(&paths[0]));
    step(start_steps::SIGN_IN, Some(&candidates.join(", ")));
    let (engines, probe_signals): (Vec<String>, Vec<(String, outcome::StreamSignals)>) =
        engine::probe_engines_signals(&candidates, Path::new(&paths[0]), &probe_pass)
            .into_iter()
            .filter(|(p, _)| p.status == "ok")
            .map(|(p, sig)| (p.engine.clone(), (p.engine, sig)))
            .unzip();
    // Claude's listed MCP servers join the stored design servers (spec §6.5), so a server
    // seen at a Start gets its default tick. Only `Db`, only for this; a failure refuses nothing.
    // The value after is the session's snapshot of the user's design servers: pre-flight's
    // design access and every worker's reach read it (spec §6.6, §6.8). A poisoned lock still
    // reads the stored value (as the feedback-shots read below does): an empty store would fall
    // back to the known-name defaults and ignore the user's unticks.
    let design_store = {
        let db = app.state::<Db>();
        let conn = db.0.lock().unwrap_or_else(|p| p.into_inner());
        let _ = start_design_merge(&conn, &probe_signals);
        design_servers::load(&conn)
    };
    if engines.is_empty() {
        return Err(format!(
            "none of the engines the Engine roles name ({}) is signed in — sign in under Settings → General → Engine sign-in, or change Settings → Engine roles",
            candidates.join(", ")
        ));
    }

    // Every engine role, resolved once for this session from the global
    // Engine roles, the first component's `[orchestrator]` and the
    // authenticated engines (project → global → default per role). Only the
    // first component's overrides apply: a multi-component project sets its
    // roles there. Resolved here, before the answers below (a ticket parked
    // again for its engine is offered engines by the roles); the notes, and
    // the refusal when no implementer is left, join the pre-flight's report
    // below. A config.toml that fails to load applies no project override,
    // and says so.
    let (project_roles, project_roles_note) = match config::load(Path::new(&paths[0])) {
        Ok(cfg) => (cfg.orchestrator, None),
        Err(e) => (
            config::OrchestratorSettings::default(),
            Some(format!("The project's engine role overrides were not applied because config.toml failed to load: {e}")),
        ),
    };
    // Antigravity on a role: its safety check must have passed for the installed binary (run
    // here, bounded, when this binary has no outcome yet; no lock is held). A failure leaves it
    // out of the default pools as a signed-out engine would be, with a warning, or refuses
    // Start when the user set it on a role or no other engine is left (ruling R28). Resolved
    // before the answers and the pre-flight, which read the run's engines and roles.
    let mut agy_fence = || {
        // A version with no outcome yet is tested now: say so while it runs.
        if let Some(v) = agy_selftest::version_to_test() {
            step(&start_steps::agy_fence(&v), None);
        }
        agy_selftest::fence_ok()
    };
    let start_roles_of = match global_roles {
        Ok(global) => engine_roles::resolve_for_start(&global, &project_roles, &engines, &mut agy_fence),
        Err(e) => engine_roles::StartRoles { engines: engines.clone(), resolved: Err(e), blocking: Vec::new(), left_out: None },
    };
    let engines = start_roles_of.engines;
    let (resolved, agy_blocking, agy_left_out) = (start_roles_of.resolved, start_roles_of.blocking, start_roles_of.left_out);
    let start_roles = resolved.as_ref().map(|(r, _)| r.clone()).unwrap_or_default();

    // The answers to this board's tickets (spec §7.3): applied once the run's
    // engines and roles are known (an answer naming an engine the run lacks
    // parks its ticket again) and before the pre-flight, so a ticket an answer
    // put back is checked and baselined like any Ready one. The first
    // component's root holds the records and notices, as it holds the
    // timeline. The events go out with the other Start events once the
    // timeline is open.
    let answer_root = PathBuf::from(&paths[0]);
    let mut start_answers: Vec<orchestrator::JudgeEvent> = Vec::new();
    let at_start =
        answer_run::apply_at_start(&answer_root, &mut loops, &engines, &start_roles, &mut |e| start_answers.push(e));
    let went_back = at_start.went;
    // Until the run's thread has opened the desk, a Start that is refused (or
    // panics) puts the records it took back to waiting (spec §7.3), so the
    // pump can still carry them out; the story files stay as they are.
    // Declared after `preparing`, so it drops first.
    let mut start_takes = answer_run::StartTakes::new(&answer_root);
    start_takes.add(at_start.taken);
    // The answers this Start took, told again once it can no longer be refused.
    let mut start_took = at_start.took;
    // A ticket an answer put back runs in this run, selected or not (and a
    // crash's auto-resume keeps it), and its component is pre-flighted.
    let selection = selection.map(|mut ids| {
        for id in went_back.iter().flat_map(|w| &w.back) {
            if !ids.contains(id) {
                ids.push(id.clone());
            }
        }
        ids
    });
    let roots = board_roots(&loops, &paths);

    // Pre-flight, before the session is marked running: story dependencies,
    // then delivery (gh login, trusted origins, bases, push access, checks) for
    // every component the board touches. Every issue is reported at once.
    step(start_steps::ACCESS, None);
    let needs_checks = check_roots(&loops, &paths);
    let mut issues = unfinished_dependencies(&loops, &parsed);
    let delivery_ctx = match delivery::preflight(&roots, &needs_checks, &delivery::RealGh) {
        Ok(ctx) => ctx,
        Err(more) => {
            issues.extend(more);
            delivery::DeliveryContext::default()
        }
    };
    // Never adopt a feature branch the user made (checked on origin only once
    // pre-flight has a trusted URL for it).
    issues.extend(delivery::foreign_feature_branches(&feature_roots(&loops, &paths), &delivery_ctx));
    // Tools on the login-shell PATH, a writable worktree dir, Figma access,
    // and the hooks and plugins every worker will run.
    let mut report = preflight::run(
        &roots,
        &engines,
        &probe_signals,
        board_has_design(&loops, &parsed),
        &design_store,
        &preflight::RealLoginShell,
    );
    issues.extend(report.blocking.iter().cloned());
    // One advisory line when a single engine remains (author reviews itself).
    report.info.extend(preflight::single_engine_info(&engines));
    // The roles resolved above: a config.toml that failed to load says so
    // here, and no implementer left refuses Start, alongside the other issues.
    report.info.extend(project_roles_note);
    // The guardrails: the global Limits read above. The first component's
    // `[budgets]` and `[orchestration] max_parallel` are ignored, and USD is
    // never a limit. A store that can't be read runs at the defaults, and
    // says so; it never refuses Start.
    let (limits, limits_note) = limits;
    report.info.extend(limits_note);
    // Play's skipped stories (one line each), for the Log.
    report.info.extend(notes);
    let roles = match resolved {
        Ok((roles, notes)) => {
            report.info.insert(0, engine_roles::summary(&roles));
            report.info.extend(notes);
            roles
        }
        Err(e) => {
            issues.push(e);
            orchestrator::Roles::default()
        }
    };
    report.info.extend(preflight::same_engine_info(&roles));
    report.info.extend(preflight::self_review_info(&roles, &engines));
    // Antigravity's fence, asked with the roles above: its line refusing Start joins the other
    // issues, or the warning that it sat out this run's default pools is shown; while it holds
    // a role, the user's own global hooks, which run in every `agy` run, are named.
    issues.extend(agy_blocking);
    report.warnings.extend(agy_left_out);
    let agy_role = [&roles.orchestrator, &roles.munazir].into_iter().chain(&roles.implementers).chain(&roles.reviewers).any(|e| e == "agy");
    if agy_role {
        report.warnings.extend(preflight::agy_hooks_warning(&engine::agy_home()));
    }
    if !issues.is_empty() {
        return Err(issues.join("\n"));
    }

    // The baseline of every component's checks on the commit its stories
    // start from: after the pre-flight above (it needs the base refs, and is
    // pointless when Start is refused anyway). Never under the board lock.
    step(start_steps::BASE_CHECKS, None);
    let baselines = std::sync::Arc::new(baseline::SessionBaselines::default());
    let compute = |root: &str, sha: &str, checks: &config::Checks| {
        let env_pass = orchestrator::component_env_pass(Path::new(root));
        let env = baseline::BaselineEnv {
            root: Path::new(root),
            checks,
            env_pass: &env_pass,
            timeout: orchestrator::checks_timeout(checks),
            cancel: &cancel,
        };
        let folder = Path::new(root).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| root.to_string());
        baseline::compute(&env, sha, &mut |line| {
            if let Some(cmd) = line.strip_prefix("$ ") {
                step_detail(&format!("{folder}: {cmd}"));
            }
        })
    };
    let points = baseline_start_points(&loops, &paths, &delivery_ctx.base_refs);
    let (start_baselines, issues) = preflight_baselines(&points, &delivery_ctx.base_names, &baselines, &compute)?;
    if cancel.load(Ordering::SeqCst) {
        return Err("Start cancelled".into());
    }
    if !issues.is_empty() {
        return Err(issues.join("\n"));
    }
    let red_base = std::sync::Arc::new(baseline::RedBaseReporter::default());

    // The first component's config: its `[orchestrator]`, `[keepalive]`,
    // `[env]`, `[sandbox]` and the hidden `engine_parallel`/`qc_parallel`
    // overrides. The guardrails are the global `limits` read above.
    let cfg = config::load(Path::new(&paths[0])).unwrap_or_default();
    // Plan the run (spec §5.1): one read-only planning call on the
    // Orchestrator engine, in the first component, with the user's own
    // subagents on offer (never a project's: a worker under
    // `--setting-sources user` cannot load one, I2). Its cost is the
    // session's. Whatever it answers (or if it fails), Start goes on: an
    // unusable plan leaves the board to `RulePlanner`. Without a HOME there
    // are no subagents.
    let found_subagents = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|home| subagents::discover(Path::new(&home)))
        .unwrap_or_default();
    let usage = std::sync::Arc::new(std::sync::Mutex::new(engine::RunUsage::default()));
    let plan_cwd = paths[0].clone();
    let session_id = timeline::new_session_id();
    // Every planning call holds a run-registry slot, so a hard Stop kills it
    // like a story's run; the session's end kills a re-plan still running.
    let plan_calls = orchestrator::PlanCalls::new(
        app.state::<runtime::RunRegistry>().clone_handle(),
        format!("orchestrator-plan:{session_id}"),
        cancel.clone(),
    );
    step(start_steps::PLANNING, Some(&roles.orchestrator));
    // The kept plan (I4): a Start after a cut-off session reuses its plan
    // when the board is as that plan left it (`plan_or_reuse`).
    let plan_root = PathBuf::from(&paths[0]);
    let roles_text = plan_reuse::roles_text(&roles, &engines);
    let (StartPlan { inputs: plan_inputs, loops, events: plan_events, max_parallel: mut plan_max, call_outcome, rebuilt, answer: plan_answer }, plan_reused_at) = {
        let inputs = PlanInputs::new(
            parsed,
            engines.clone(),
            found_subagents.clone(),
            limits.at_once.max(1) as usize,
        )
        .with_roles(&roles)
        .with_selection(selection.clone());
        let call = |prompt: &str| {
            let full = engine::compose_prompt(Path::new(&plan_cwd), prompt, true);
            orchestrator::orchestrator_call_with(&roles.orchestrator, &plan_cwd, &full, &cfg.keepalive, &usage, &cfg.env.pass, &plan_calls)
        };
        // The pre-flight's feature-branch check, for the features the plan adds.
        let foreign = |f: &[(String, String)]| delivery::foreign_feature_branches(f, &delivery_ctx);
        let keep = KeepPlan {
            root: &plan_root,
            roles_text: &roles_text,
            now_ms: plan_reuse::now_ms(),
            detail: &step_detail,
            engine: &roles.orchestrator,
        };
        plan_or_reuse(inputs, loops, &paths, &call, &foreign, &keep)
    };
    // When the plan was made: now, or the kept plan's own time.
    let plan_at_ms = plan_reused_at.unwrap_or_else(plan_reuse::now_ms);
    // A Stop pressed while planning killed the call (`plan_rejected`) and
    // cancels Start.
    if cancel.load(Ordering::SeqCst) {
        return Err("Start cancelled".into());
    }
    // A board the plan's splits rebuilt from the files has lost the answers
    // applied above (the files and records still say what they did): they are
    // applied again, and only events not told already join the Start's.
    let mut loops = loops;
    if rebuilt {
        let mut again: Vec<orchestrator::JudgeEvent> = Vec::new();
        let at = answer_run::apply_at_start(&answer_root, &mut loops, &engines, &roles, &mut |e| again.push(e));
        start_takes.add(at.taken);
        start_took.extend(at.took);
        for e in again {
            if !start_answers.iter().any(|s| s.kind == e.kind && s.story == e.story) {
                start_answers.push(e);
            }
        }
    }
    let summary = {
        let mut s = start_log.lock().unwrap_or_else(|p| p.into_inner());
        s.finish(orchestrator::unix_now());
        (s.summary(), s.steps())
    };
    let (summary, start_steps_done) = summary;
    report.info.extend(summary);

    // The board is shared between the executor loop (tick/reap mutate it under
    // the lock) and the UI-snapshot reader below, so it lives behind an Arc<Mutex>.
    let story_titles: std::collections::HashMap<String, String> =
        loops.iter().map(|l| (l.id.clone(), l.title.clone())).collect();
    // Each feedback ticket's screenshots, from the store, before the run's
    // thread starts: `Db` alone, held only for these local reads.
    if loops.iter().any(|l| l.feedback_round.is_some()) {
        let db = app.state::<Db>();
        let conn = db.0.lock().unwrap_or_else(|p| p.into_inner());
        give_feedback_shots(&conn, group_id, &mut loops);
    }
    let first_files = orchestrator::unsettled_files(&loops);
    let board = std::sync::Arc::new(std::sync::Mutex::new(loops));
    app.state::<OrchState>().0.lock().unwrap_or_else(|p| p.into_inner()).board_files = first_files;
    let initial_queued = {
        let b = board.lock().map_err(|e| e.to_string())?;
        orchestrator::ready_count(&b)
    };
    let replan_on = cfg.orchestrator.replan;
    // `[orchestrator]`'s repair budget, read into every tick's caps.
    let orchestrator_settings = cfg.orchestrator.clone();
    let engine_parallel = cfg.orchestration.engine_parallel.clone();
    let qc_parallel = cfg.orchestration.qc_parallel;
    let keepalive = cfg.keepalive.clone();
    // Engine children get the first component's `[env] pass` and `[sandbox]`.
    let env_pass = cfg.env.pass.clone();
    let sandbox = cfg.sandbox.clone();
    // Everything this session does is written down, in the first component's
    // root. A failure to open it is not fatal.
    let timeline_file: Option<std::sync::Arc<timeline::Timeline>> =
        timeline::Timeline::open(Path::new(&paths[0]), &session_id).ok().map(std::sync::Arc::new);
    // How long each Start step took, for the run summary.
    if let Some(tl) = &timeline_file {
        for d in &start_steps_done {
            tl.append(&timeline::TimelineEvent::start_step(&d.name, d.since, d.secs));
        }
    }
    let halt_reason: std::sync::Arc<std::sync::Mutex<Option<String>>> = Default::default();
    // Set by a board change worth a re-plan (`is_replan_trigger`), from any
    // thread; the session loop takes it into its `ReplanGate`.
    let replan_dirty = std::sync::Arc::new(AtomicBool::new(false));
    // True while every enabled engine is paused for login (a real stop if the
    // session ends so).
    let auth_down = std::sync::Arc::new(AtomicBool::new(false));
    let record_judge: std::sync::Arc<dyn Fn(&orchestrator::JudgeEvent) + Send + Sync> = {
        let (tl, halt) = (timeline_file.clone(), halt_reason.clone());
        let dirty = replan_dirty.clone();
        let auth_down = auth_down.clone();
        let (app_notify, notify_root) = (app.clone(), PathBuf::from(&paths[0]));
        let paths_notify = paths.clone();
        let auth_watch = std::sync::Mutex::new(timeline::AuthWatch::new(&engines));
        let engines_notify = engines.clone();
        let (project_notify, slugs_notify) = (project_name.clone(), repo_slugs.clone());
        std::sync::Arc::new(move |ev: &orchestrator::JudgeEvent| {
            if ev.kind == "halt" {
                *halt.lock().unwrap_or_else(|p| p.into_inner()) = ev.reason.clone();
            }
            if is_replan_trigger(&ev.kind) {
                dirty.store(true, Ordering::SeqCst);
            }
            // A park, a machine that can't run a component's checks, or every
            // engine going down for login, is written down and sent to the OS
            // here, never from inside the orchestrator.
            if ev.kind == "parked" {
                let story = ev.story.clone().unwrap_or_default();
                let title = story_titles.get(&story).cloned().unwrap_or_default();
                let (reason, why, tried) = timeline::split_attempts(ev.reason.as_deref().unwrap_or(""));
                let options = timeline::options_for(&reason);
                let decisions = orchestrator::read_decisions_for(&notify_root.to_string_lossy(), &story);
                let report = incident::write_story_incident(
                    &notify_root,
                    &incident::StoryIncident { story: &story, title: &title, reason: &reason, why: &why, tried: &tried, decisions: &decisions, options: &options },
                );
                if let (Some(tl), Some(p)) = (&tl, &report) {
                    tl.append(&timeline::TimelineEvent::now(
                        "incident",
                        Some(story.clone()),
                        None,
                        serde_json::json!({ "path": p.to_string_lossy() }),
                    ));
                }
                let n = timeline::notify_parked(&notify_root, &story, &title, &reason, &tried, report.map(|p| p.to_string_lossy().into_owned()), &ev.offer.clone().unwrap_or_default());
                tell(&app_notify, group_id, &project_notify, &slugs_notify, &format!("Mezkaa: {story} parked"), &reason, &n);
            } else if ev.kind == "pr_failed" {
                // Spec §5.7: a PR that did not open gets an incident saying why.
                let feature = ev.feature.clone().unwrap_or_default();
                let reason = ev.reason.clone().unwrap_or_default();
                // A feature that already has a PR on record was not updated; one without did not open.
                let slug = features::feature_slug(&feature);
                let existed = paths_notify.iter().any(|p| delivery::load_pr_record(Path::new(p), &slug).is_some());
                let (report, n) = incident::report_pr_failed(&notify_root, &feature, &reason, existed);
                if let (Some(tl), Some(p)) = (&tl, &report) {
                    tl.append(&timeline::TimelineEvent::now(
                        "incident",
                        None,
                        None,
                        serde_json::json!({ "path": p.to_string_lossy(), "feature": feature }),
                    ));
                }
                tell(&app_notify, group_id, &project_notify, &slugs_notify, &format!("Mezkaa: {}", n.title), &reason, &n);
            } else if raises_pr_notice(ev) {
                // A `pr_opened` marked unchanged is only written down, below.
                let parked: Vec<String> = ev
                    .tickets
                    .iter()
                    .flatten()
                    .filter(|t| t.parked.is_some())
                    .map(|t| t.id.clone())
                    .collect();
                // The feature's open feedback round this update carried (`Db` alone).
                let feature = ev.feature.as_deref().unwrap_or("");
                let round = feedback_run::round_of_update(&AppFeedback(app_notify.clone()), group_id, feature, ev.tickets.as_deref().unwrap_or(&[]));
                let n = timeline::notify_pr_ready(
                    &notify_root,
                    &timeline::PrReady {
                        feature,
                        component: ev.reason.as_deref().unwrap_or(""),
                        url: ev.url.as_deref().unwrap_or(""),
                        updated: ev.verdict.as_deref() == Some("updated"),
                        incomplete: ev.incomplete.unwrap_or(false),
                        parked: &parked,
                        round,
                    },
                );
                tell(&app_notify, group_id, &project_notify, &slugs_notify, &format!("Mezkaa: {}", n.title), &n.reason, &n);
                // A round's end (spec §9), off the run's thread.
                check_after_update(&app_notify, group_id);
                // The PR's description: this delivery moved something, so the summary job is
                // queued; it runs on the job's own worker, never on the run's thread.
                let (component, url) = (ev.reason.as_deref().unwrap_or(""), ev.url.as_deref().unwrap_or(""));
                if let Some(key) = summary_key(group_id, &paths_notify, component, feature, url) {
                    pr_summary_run::start(std::sync::Arc::new(AppSummary(app_notify.clone())), vec![key]);
                }
            } else if ev.kind == "machine_paused" {
                let component = ev.component.clone().unwrap_or_default();
                let reason = ev.reason.clone().unwrap_or_default();
                let n = timeline::notify_machine_paused(&notify_root, &component, &reason);
                tell(&app_notify, group_id, &project_notify, &slugs_notify, &format!("Mezkaa: {component} can't run its checks"), &reason, &n);
            } else if auth_watch.lock().unwrap_or_else(|p| p.into_inner()).observe(ev) {
                auth_down.store(true, Ordering::SeqCst);
                let n = timeline::notify_all_auth_paused(&notify_root, &engines_notify);
                tell(&app_notify, group_id, &project_notify, &slugs_notify, "Mezkaa: every engine needs a login", &n.reason, &n);
            }
            if ev.kind == "engine_resumed" {
                auth_down.store(false, Ordering::SeqCst);
            }
            // An answer's `answered` line (story, label, from, note) is written
            // instead of the event; `answer_done` removes the answer's record.
            let answer_line = answer_run::record_event(&notify_root, ev);
            if let Some(tl) = &tl {
                tl.append(&answer_line.unwrap_or_else(|| timeline::TimelineEvent::from_judge(ev)));
            }
        })
    };

    // Mark running (the hard-Stop flag was cleared when preparing began). A
    // Stop pressed while preparing wins: Start is cancelled instead.
    {
        let mut g = st.0.lock().map_err(|e| e.to_string())?;
        enter_running(&mut g, &cancel, initial_queued)?;
    }
    preparing.disarm();
    // From here the Start cannot be refused: what it took stays in force,
    // before its `answered` events go out below, so no record is put back to
    // Waiting after its `answered` line was written. Should the run's thread
    // fail to open the desk (a panic), an in-force record is applied again by
    // the next Start.
    start_takes.disarm();
    // The plan this session runs is kept for a Start after a cut-off (I4):
    // only now that the session runs (a Stop while preparing won above) with
    // its timeline open, and before its thread can move a ticket. The board
    // is read from the files as the next Start reads it.
    keep_start_plan(
        &plan_root,
        &session_id,
        timeline_file.is_some(),
        plan_answer.as_deref(),
        plan_at_ms,
        start_fingerprint(&paths, plan_inputs.selection.as_deref(), &roles_text),
    );
    // Settings login oks queued while no session ran do not carry over: this
    // session's fleet starts fresh from the probes above.
    let login_ok = app.state::<orchestrator::LoginOkQueue>().inner().clone();
    login_ok.clear();
    let emit_judge_now = |ev: orchestrator::JudgeEvent| {
        record_judge(&ev);
        let _ = app.emit("judge-progress", ev);
    };
    emit_judge_now(orchestrator::JudgeEvent::started(initial_queued));
    // Show what pre-flight captured: the only URLs this run will push to.
    for line in delivery::preflight_log(&roots, &delivery_ctx) {
        emit_judge_now(orchestrator::JudgeEvent::preflight(&line));
    }
    for w in &report.warnings {
        emit_judge_now(orchestrator::JudgeEvent::preflight(&format!("⚠ {w}")));
    }
    for i in &report.info {
        emit_judge_now(orchestrator::JudgeEvent::preflight(&format!("ℹ {i}")));
    }
    // A red base is reported every session, even from a cached baseline: one
    // line per red component, and one notification covering them all.
    // The notice is stored before the events that make the UI reload (spec §6.5).
    let red = red_base_lines(&start_baselines, &red_base);
    let red_lines: Vec<String> = red.iter().map(|(_, line)| line.clone()).collect();
    let notify_red = !red_lines.is_empty() && red_base.take_notify();
    let mut red_notice = None;
    if notify_red {
        red_notice = Some(timeline::notify_red_base(Path::new(&paths[0]), &red_lines));
    }
    for (component, line) in &red {
        emit_judge_now(orchestrator::JudgeEvent::red_base(component, line));
    }
    if let Some(n) = &red_notice {
        tell(&app, group_id, &project_name, &repo_slugs, "Mezkaa: the base is already red", &red_lines.join("\n"), n);
    }
    // What the answers applied at Start did (`answered`, `unblocked`, and a
    // ticket parked again for its engine), then the plan for this run, or why
    // there is none.
    for ev in start_answers {
        emit_judge_now(ev);
    }
    // An answer whose user was told it waits for this Start: one more line.
    for t in answer_run::told_after_take(group_id, &start_took) {
        answer_run::AnswerDeps::tell_result(&AppAnswers(app.clone()), &t);
    }
    // Every answer this Start took: a refused Start's line on the phone
    // loses its "Try again" (only handed to the Telegram worker).
    for t in &start_took {
        telegram_run::settled(&app, group_id, &t.notice_id);
    }
    // The Start's plan was made on the board with those answers applied: they
    // ask for no re-plan of their own.
    replan_dirty.store(false, Ordering::SeqCst);
    for ev in plan_events {
        emit_judge_now(ev);
    }
    let design_access = report.design_access;
    let claude_mcp_servers = report.mcp_servers.get("claude").cloned();
    let base_names = delivery_ctx.base_names.clone();

    let registry = app.state::<runtime::RunRegistry>().clone_handle();
    let component_paths = paths.clone();
    let delivery_paths = paths.clone();
    std::thread::spawn(move || {
        // However this thread ends (a panic included), the session is stopped
        // again and the UI told, so a new Start is never refused forever.
        let app_end = app.clone();
        let (tl_end, halt_end, record_end) = (timeline_file.clone(), halt_reason.clone(), record_judge.clone());
        let plan_end = plan_calls.clone();
        let (project_end, slugs_end) = (project_name.clone(), repo_slugs.clone());
        let (board_end, root_end, session_end_id, auth_end) =
            (board.clone(), PathBuf::from(&paths[0]), session_id.clone(), auth_down.clone());
        // The fleet's offline streak as of the last loop pass, for the run
        // incident (the fleet itself lives in this thread's loop, below).
        let offline: std::sync::Arc<Mutex<Option<keepalive::OfflineSince>>> = Default::default();
        let offline_end = offline.clone();
        let _session_end = OnDrop(Some(move || {
            // A re-plan still running dies with the session.
            plan_end.close();
            let reason = halt_end.lock().unwrap_or_else(|p| p.into_inner()).clone().unwrap_or_else(|| "stopped".into());
            if let Some(tl) = &tl_end {
                tl.append(&timeline::TimelineEvent::now("session_end", None, None, serde_json::json!({ "reason": reason })));
            }
            // The run incident (a real stop only) and the summary: neither may
            // panic this guard, and a failed write is just a missing path.
            let snapshot = board_end.lock().unwrap_or_else(|p| p.into_inner()).clone();
            let halt = end_halt(&reason, auth_end.load(Ordering::SeqCst));
            let offline = offline_end.lock().unwrap_or_else(|p| p.into_inner()).clone();
            // Any halt, Stop included, clears the crash marker.
            if let Some(dir) = marker_dir(&app_end) {
                incident::end_session_cleanup(&dir);
            }
            let incident_path = incident::write_run_incident(&root_end, &session_end_id, &halt, &snapshot, offline.as_ref());
            let incident_written = incident_path.is_some();
            if let Some(p) = incident_path {
                let (title, why) = match halt.as_str() {
                    "wall_clock" if offline.is_some() => (
                        "Mezkaa stopped: time limit reached",
                        "The network or the engine's API was unreachable, and the limit was reached while stories waited.",
                    ),
                    "wall_clock" => ("Mezkaa stopped: time limit reached", "The time limit was reached; nothing more was started."),
                    "machine_not_ready" => ("Mezkaa stopped: a component can't run its checks", "A component can't run its checks on this machine."),
                    _ => ("Mezkaa stopped: every engine needs a login", "Every enabled engine is paused for login."),
                };
                let options = vec!["Open the incident report for what to do, then press ▶".to_string()];
                // What its "Start again" starts: the board's tickets not yet in review.
                let left = answer_run::unfinished(&snapshot);
                let report = Some(p.to_string_lossy().into_owned());
                let n = timeline::notify_run_stopped(&root_end, title, why, options, report, &session_end_id, left);
                tell(&app_end, group_id, &project_end, &slugs_end, title, why, &n);
            }
            let events = timeline::read(&root_end, &session_end_id);
            let text = incident::render_run_summary(&session_end_id, &events, &snapshot);
            let summary_path = incident::write_run_summary(&root_end, &session_end_id, &text);
            // The notice is stored before the event that reloads the UI.
            if timeline::finished_cleanly(&reason, incident_written) {
                let n = timeline::notify_run_finished(
                    &root_end,
                    &session_end_id,
                    &timeline::run_counts(&events),
                    summary_path.as_ref().map(|p| p.to_string_lossy().into_owned()),
                );
                tell(&app_end, group_id, &project_end, &slugs_end, "Mezkaa: run finished", &n.reason, &n);
            }
            match summary_path {
                Some(p) => {
                    let ev = orchestrator::JudgeEvent::run_summary(&p.to_string_lossy());
                    record_end(&ev);
                    let _ = app_end.emit("judge-progress", ev);
                }
                None => eprintln!("mezkaa: could not write the run summary for session {session_end_id}"),
            }
            record_end(&orchestrator::JudgeEvent::stopped());
            // A panic may have poisoned the lock; the mode must reset anyway.
            // Whether the user's Stop ended the run is read under the same lock.
            let st = app_end.state::<OrchState>();
            let by_user = end_session(&mut st.0.lock().unwrap_or_else(|p| p.into_inner()));
            // The lock above is already dropped; a Start that began since
            // keeps the child.
            app_end.state::<awake::Awake>().release_unless(|| mode_is_active(&st));
            let _ = app_end.emit("judge-progress", orchestrator::JudgeEvent::stopped());
            // Last: the answers that still wait are carried out now that no
            // run is active (spec §7.4), on a thread of their own, never this
            // run's thread. After the user's Stop nothing is started. Then,
            // on the same thread once the pump returns, the oldest feedback
            // round waiting for this run (spec §8.4); if the pump started a
            // run, that round's Start is not tried and it waits for that run.
            let app_pump = app_end.clone();
            std::thread::spawn(move || {
                answer_run::pump(&AppAnswers(app_pump.clone()), by_user);
                feedback_run::after_run(&AppFeedback(app_pump), by_user);
            });
        }));
        // A crash or power loss leaves this marker; a halt or quit clears it.
        // Written only once the guard above is armed, so no early exit can
        // strand it.
        if let Some(dir) = marker_dir(&app) {
            incident::mark_active(&dir, &incident::ActiveRun {
                group_id,
                session: session_id.clone(),
                started_ms: incident::now_ms(),
                resumed,
                selection: selection.clone(),
            });
        }
        let app_agent = app.clone();
        let tl_agent = timeline_file.clone();
        let emit_agent: std::sync::Arc<dyn Fn(runtime::AgentEvent) + Send + Sync> =
            std::sync::Arc::new(move |ev: runtime::AgentEvent| {
                if let (Some(tl), Some(te)) = (&tl_agent, timeline::TimelineEvent::from_agent(&ev)) {
                    tl.append(&te);
                }
                let _ = app_agent.emit("agent-progress", ev);
            });
        let real = std::sync::Arc::new(orchestrator::RealSteps {
                registry,
                usage: usage.clone(),
                emit_agent,
                component_paths,
                qc_enabled: QC_ENABLED,
                // `refs/remotes/origin/<base>` per component root, from pre-flight.
                base_refs: delivery_ctx.base_refs.clone(),
                // One lock for the whole session; every worker shares it via
                // this single `RealSteps` Arc.
                git_lock: std::sync::Arc::new(std::sync::Mutex::new(())),
                cancel,
                keepalive: keepalive.clone(),
                emit_judge: {
                    let app_judge = app.clone();
                    let record = record_judge.clone();
                    std::sync::Arc::new(move |ev: orchestrator::JudgeEvent| {
                        record(&ev);
                        let _ = app_judge.emit("judge-progress", ev);
                    })
                },
                run_usd: std::sync::Mutex::new(std::collections::HashMap::new()),
                run_health: std::sync::Mutex::new(std::collections::HashMap::new()),
                side_reports: std::sync::Mutex::new(std::collections::HashMap::new()),
                design_access,
                claude_mcp_servers,
                design_servers: design_store,
                env_pass,
                sandbox,
                baselines,
                red_base,
                base_names,
                roles: roles.clone(),
                debate_rounds: orchestrator_settings.debate_rounds,
                subagents: found_subagents,
                plan_calls: plan_calls.clone(),
            });
        let steps: std::sync::Arc<dyn orchestrator::RunSteps> = real.clone();
        // The concurrent executor's plumbing: worker threads post finished runs
        // over `tx`; the loop reaps them off `rx`. `inflight_by_engine`/`qc_inflight`
        // are the authoritative per-session slot counters the planner reads.
        let (tx, rx) = std::sync::mpsc::channel::<orchestrator::Completion>();
        let mut inflight_by_engine: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        let mut qc_inflight: usize = 0usize;
        // Features whose delivery was attempted this session; `delivery_ctx`
        // holds pre-flight's trusted origins and bases.
        let mut delivered: HashSet<String> = HashSet::new();
        let mut delivery_failed: HashSet<String> = HashSet::new();
        // Of those, the ones that failed only because they (or a feature they
        // are stacked on) had nothing to deliver: what waits on them is held
        // back quietly (`deliver_ready`).
        let mut delivery_quiet: HashSet<String> = HashSet::new();
        let started = std::time::Instant::now();
        let mut limit_announced = false;
        // Engine health (circuit breakers, usage pacing), owned by this thread.
        // (Design access lives in `RealSteps::design_access`, not the fleet.)
        let mut fleet = orchestrator::SessionFleet::default();
        // Start's planning call is a run of the Orchestrator engine like any.
        {
            let mut emit = |ev: orchestrator::JudgeEvent| {
                record_judge(&ev);
                let _ = app.emit("judge-progress", ev);
            };
            let ran = orchestrator::EngineReport::Ran {
                engine: roles.orchestrator.clone(),
                outcome: Some(call_outcome),
                rate_limit: None,
            };
            fleet.feed(&ran, orchestrator::unix_now(), &keepalive, &mut emit);
        }
        // One re-plan at a time, on a board change, while `[orchestrator] replan`.
        let mut replan = ReplanGate::default();
        // The desk: from here on an answer to this project wakes this loop,
        // which takes it itself (`answer_run::take_waiting`). Raised at once,
        // so an answer accepted while Start was preparing goes in at the first
        // pass. Declared after `_session_end`, so it drops first: a run that
        // is ending is already off the desk when the end guard does its work
        // (a record it never took stays waiting, for the pump).
        let wake = std::sync::Arc::new(AtomicBool::new(true));
        let _desk = answer_run::open_desk(
            app.state::<answer_run::Desk>().inner(),
            answer_run::Live { group_id, root: answer_root.clone(), wake: wake.clone() },
        );
        loop {
            // Cooperative stop check.
            let stopping = {
                let st = app.state::<OrchState>();
                st.0.lock().map(|g| g.mode != "running").unwrap_or(true)
            };
            // Spend is shown, never a limit.
            let usd = usage.lock().map(|u| engine::estimate_usd_all(&u)).unwrap_or(0.0);
            let elapsed_mins = started.elapsed().as_secs() / 60;
            let mut caps = orchestrator::caps_from(&limits, &orchestrator_settings, &engine_parallel, qc_parallel, elapsed_mins);
            // Only the session's implementers author, fix and repair, and only
            // its reviewers review; a recovery switch stays within the set.
            caps.implementers = roles.implementers.clone();
            caps.reviewers = roles.reviewers.clone();
            // The plan's parallelism, under the global stories-at-once and
            // the per-engine caps (never above).
            caps.max_parallel = plan_parallel(caps.max_parallel, plan_max);
            for cap in caps.engine_parallel.values_mut() {
                *cap = plan_parallel(*cap, plan_max);
            }
            let mut emit_judge = |ev: orchestrator::JudgeEvent| {
                record_judge(&ev);
                let _ = app.emit("judge-progress", ev);
            };
            // An answer given since the last pass (spec §7.2), before this
            // pass plans: the tickets go back in, their features are delivered
            // again once settled, and a re-plan is asked for. Not while the run
            // is ending or past its time limit: the answer then stays waiting
            // and is carried out after the run.
            // The flag is lowered whenever it is read, so a skipped take leaves
            // nothing for the idle wait to spin on.
            if answer_run::take_now(&wake, !stopping && !caps.over_wall_clock) {
                let mut took = false;
                let again = answer_run::take_waiting(&answer_root, &board, &engines, &roles, &mut |ev| {
                    took = true;
                    emit_judge(ev);
                });
                for slug in &again.slugs {
                    delivered.remove(slug);
                    delivery_failed.remove(slug);
                    delivery_quiet.remove(slug);
                }
                // An answer whose user was told it waits: one more line, the
                // take lock and the board released.
                for t in answer_run::told_after_take(group_id, &again.answers) {
                    answer_run::AnswerDeps::tell_result(&AppAnswers(app.clone()), &t);
                }
                for t in &again.answers {
                    telegram_run::settled(&app, group_id, &t.notice_id);
                }
                // Only for a board that changed: a wake with nothing to take
                // (the first pass, a record of a ticket not on this board)
                // costs no Orchestrator call.
                if took {
                    replan_dirty.store(true, Ordering::SeqCst);
                }
            }
            // Engine health drives dispatch: only engines the fleet allows, each
            // at its paced parallel cap. `base_caps` keeps the configured caps a
            // failed run's recovery view is computed from.
            let now = orchestrator::unix_now();
            // Settings login checks that passed lift their auth pauses before
            // this tick's caps (no board lock held), so the resume is told below.
            login_ok.drain_into(&mut fleet);
            fleet.announce_resumed(now, &mut emit_judge);
            *offline.lock().unwrap_or_else(|p| p.into_inner()) = fleet.fleet.offline();
            let base_caps = caps;
            let mut caps = fleet.caps(base_caps.clone(), &engines, now, &keepalive);
            // The snapshot is written before the event goes out, so the UI's
            // re-read on `engine_paced` sees it.
            {
                let view = fleet.pacing_view(&engines, &base_caps, now, &keepalive);
                let usage = fleet.usage_view(&engines, now, &keepalive);
                let st = app.state::<OrchState>();
                let mut g = st.0.lock().unwrap_or_else(|p| p.into_inner());
                g.pacing = view;
                merge_usage(&mut g.usage, usage);
            }
            fleet.announce_pacing(&engines, &base_caps, now, &keepalive, &mut emit_judge);
            caps.orchestrator = fleet.orchestrator_state(&roles.orchestrator, &caps, now, &keepalive);
            // Re-plan on a board change, one at a time, only while the
            // Orchestrator can be called (else the change waits for it, and
            // nothing is held), and never while stopping or over a limit.
            if replan_dirty.swap(false, Ordering::SeqCst) && replan_on && !stopping {
                replan.trigger();
            }
            if replan.dirty && !replan.inflight {
                let snapshot = board.lock().map(|b| b.clone()).unwrap_or_default();
                if let Some(engine) = take_replan(&mut replan, &caps, &snapshot, stopping) {
                    let full = engine::compose_prompt(Path::new(&plan_cwd), &plan_inputs.prompt(&snapshot, false), true);
                    let (tx, real, cwd) = (tx.clone(), real.clone(), plan_cwd.clone());
                    std::thread::spawn(move || {
                        let result = real.orchestrator_call(&engine, &cwd, &full);
                        let _ = tx.send(orchestrator::Completion::Replan { engine, result });
                    });
                }
            }
            caps.replan_pending = replan.inflight;
            let caps = if stopping { orchestrator::caps_halting(caps) } else { caps };
            // Say once why nothing new starts while running engines finish.
            let running_now: usize = inflight_by_engine.values().sum::<usize>() + qc_inflight;
            if caps.over_wall_clock && running_now > 0 && !limit_announced {
                limit_announced = true;
                emit_judge(orchestrator::JudgeEvent::limit_reached("wall_clock", running_now));
            }
            let stop = || {
                app.state::<OrchState>()
                    .0
                    .lock()
                    .map(|g| g.mode != "running")
                    .unwrap_or(true)
            };
            // One planning pass: dispatch whatever the planner allows onto worker
            // threads (each posts a Completion back over `tx`), applying terminal
            // decisions inline. tick never blocks on a run.
            let mode = orchestrator::tick(&board, &engines, &caps, &steps,
                &mut inflight_by_engine, &mut qc_inflight, &tx, &mut emit_judge, &stop);
            // Update the UI session snapshot under a BRIEF board lock.
            let mut activity_moved = false;
            if let Ok(mut g) = app.state::<OrchState>().0.lock() {
                g.usd_spent = usd;
                if let Ok(b) = board.lock() {
                    g.running = b.iter().filter(|l| orchestrator::is_in_flight(&l.phase)).count();
                    g.queued = orchestrator::ready_count(&b);
                    g.board_files = orchestrator::unsettled_files(&b);
                    let phases: Vec<&orchestrator::Phase> = b.iter().map(|l| &l.phase).collect();
                    let now_doing = orchestrator::activity(&g.mode, None, replan.inflight, &phases,
                        orchestrator::repair_in_flight(&b)).map(str::to_string);
                    activity_moved = g.activity != now_doing;
                    g.activity = now_doing;
                }
            }
            // A changed activity is pushed after the snapshot holds it, no
            // lock held: the UI re-reads the snapshot on it.
            if activity_moved {
                let _ = app.emit("activity-changed", ());
            }
            // Deliver features that just settled, outside any board lock.
            deliver_ready(
                &board,
                &mut delivered,
                &mut delivery_failed,
                &mut delivery_quiet,
                &delivery_ctx,
                &delivery_paths,
                &mut emit_judge,
            );
            if mode == orchestrator::SessionMode::Stopped {
                break;
            }
            // Reap: if work is in flight, block (bounded) for the next completion,
            // then drain every completion already ready before re-planning.
            let anything_running =
                inflight_by_engine.values().any(|&n| n > 0) || qc_inflight > 0 || replan.inflight;
            if anything_running {
                match rx.recv_timeout(std::time::Duration::from_millis(500)) {
                    Ok(first) => {
                        // Each reap sees the fleet as of the reports fed so far
                        // (a fresh view), then its own reports are fed in.
                        let mut settle = |c: orchestrator::Completion| {
                            if let orchestrator::Completion::Replan { result, .. } = &c {
                                let ev = settle_replan(&board, result, &plan_inputs, &mut replan, &mut plan_max);
                                emit_judge(ev);
                            }
                            let now = orchestrator::unix_now();
                            let caps = fleet.caps(base_caps.clone(), &engines, now, &keepalive);
                            let view = fleet.view(&engines, &caps, now, &keepalive);
                            let reports = orchestrator::reap(&board, c, &mut inflight_by_engine,
                                &mut qc_inflight, &steps, &mut emit_judge, &keepalive, now, &view, &caps);
                            for r in &reports {
                                fleet.feed(r, now, &keepalive, &mut emit_judge);
                            }
                        };
                        settle(first);
                        while let Ok(c) = rx.try_recv() {
                            settle(c);
                        }
                    }
                    // Timeout: re-plan so a stop / halting / budget change is picked up.
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
            } else {
                // Nothing running and tick started nothing new. If the board is
                // idle, let one more tick emit Halt::Drained (→ Stopped); it will
                // converge in a bounded number of terminal-only passes. If the
                // board still shows an in-flight phase with no slot counter, no
                // completion will ever arrive to unblock it — treat it as drained
                // and break rather than busy-loop with no recv and no sleep.
                let idle = board
                    .lock()
                    .map(|b| b.iter().all(|l| !orchestrator::is_in_flight(&l.phase)))
                    .unwrap_or(true);
                if idle {
                    // Re-plan on the settled board: anything to do (a terminal
                    // step, a newly unblocked story, a halt) runs on the next
                    // tick at once. Nothing to do yet without halting means
                    // stories wait on a wake time or on engine health (R11):
                    // nothing will arrive on `rx`, so idle until the earliest
                    // wake, at most IDLE_STEP, waking early on a stop request.
                    let snapshot = board.lock().map(|b| b.clone()).unwrap_or_default();
                    if orchestrator::plan(&snapshot, &engines, &caps, &inflight_by_engine, qc_inflight).is_empty() {
                        let now = orchestrator::unix_now();
                        let wakes = [next_wake(&snapshot, now), fleet.next_change(&engines, now, &keepalive)];
                        // An answer wakes the loop early, as a stop does.
                        idle_wait(idle_sleep(now, &wakes), &|| stop() || wake.load(Ordering::SeqCst));
                    }
                    continue;
                }
                break;
            }
        }
    });
    Ok(())
}

/// The longest the idle session loop sleeps before it re-plans, so a stop
/// request, a guardrail or a login lifted elsewhere is seen within this bound.
const IDLE_STEP_SECS: u64 = 5;

/// The earliest `until` among the board's `Waiting` stories (it may already be
/// due), or `None` when nothing waits.
fn next_wake(board: &[orchestrator::StoryLoop], _now: u64) -> Option<u64> {
    board
        .iter()
        .filter_map(|l| match l.phase {
            orchestrator::Phase::Waiting { until, .. } => Some(until),
            _ => None,
        })
        .min()
}

/// How long the idle loop sleeps before re-planning: until the earliest wake
/// in `wakes` that is still ahead of `now`, at most `IDLE_STEP_SECS`, never
/// zero (a due wake the planner could not act on must not hot-spin the loop).
fn idle_sleep(now: u64, wakes: &[Option<u64>]) -> std::time::Duration {
    let ahead = wakes.iter().flatten().filter(|&&t| t > now).min();
    let secs = ahead.map_or(IDLE_STEP_SECS, |t| (t - now).min(IDLE_STEP_SECS));
    std::time::Duration::from_secs(secs)
}

/// Sleep for `total`, in short slices, returning early once `stop()` is true.
fn idle_wait(total: std::time::Duration, stop: &dyn Fn() -> bool) {
    let slice = std::time::Duration::from_millis(250);
    let end = std::time::Instant::now() + total;
    while !stop() {
        let left = end.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            break;
        }
        std::thread::sleep(left.min(slice));
    }
}

/// A notice the run raised: told to macOS, then handed to the Telegram queue
/// (which only formats and enqueues, never blocks).
fn tell(
    app: &tauri::AppHandle,
    group_id: i64,
    project: &str,
    slugs: &[String],
    os_title: &str,
    os_body: &str,
    n: &timeline::Notification,
) {
    os_notify(app, os_title, os_body);
    telegram_run::alert(app, group_id, project, slugs, n);
}

/// An OS notification; a failure (no permission, no daemon) is only logged.
fn os_notify(app: &tauri::AppHandle, title: &str, body: &str) {
    use tauri_plugin_notification::NotificationExt;
    if let Err(e) = app.notification().builder().title(title).body(body).show() {
        eprintln!("os notification failed: {e}");
    }
}

/// What needs the user for a project's component paths: parked stories, a run
/// that stopped for a real reason and PRs that did not open (the newest session
/// of the first component). Fails when the stories can't be read. Read by the
/// chat's project state (`chat_turn`); `list_notices` uses `needs_with`.
fn needs_you_in(paths: &[String]) -> Result<Vec<attention::NeedsYouItem>, String> {
    let stories = parse_component_stories(paths)?;
    Ok(needs_with(paths, &stories))
}

/// The needs of `paths` given their parsed `stories` (empty when they can't be
/// read: a stopped run and a failed PR still show).
fn needs_with(paths: &[String], stories: &[stories::ParsedStory]) -> Vec<attention::NeedsYouItem> {
    let Some(first) = paths.first() else { return Vec::new() };
    let root = Path::new(first);
    let last = timeline::sessions(root).into_iter().next().map(|id| {
        let events = timeline::read(root, &id);
        (id, events)
    });
    let last_ref = last.as_ref().map(|(id, events)| (id.as_str(), events.as_slice()));
    let needs = attention::derive(stories, last_ref, &root.join(".mezkaa/incidents"));
    without_dismissed(needs, &timeline::dismissed(root))
}

/// The needs the user has not dismissed. A parked ticket has no key and always stays.
/// The keys a dismissal may store: a stopped run's and a failed PR's. A parked
/// ticket's key, or anything else the UI sends, is dropped.
fn dismissable_keys(keys: Vec<String>) -> Vec<String> {
    keys.into_iter().filter(|k| k.starts_with("need:stopped:") || k.starts_with("need:pr:")).collect()
}

fn without_dismissed(needs: Vec<attention::NeedsYouItem>, dismissed: &[String]) -> Vec<attention::NeedsYouItem> {
    needs.into_iter().filter(|n| n.kind == "parked" || !n.dismiss_key.as_ref().is_some_and(|k| dismissed.contains(k))).collect()
}

/// The slug (`owner/name`) of each component's `origin`; a component without one is skipped.
fn project_repo_slugs(paths: &[String]) -> Vec<String> {
    paths.iter().filter_map(|p| git::remote_url(Path::new(p)).ok()).filter_map(|u| delivery::repo_slug(&u)).collect()
}

/// The Pull requests cards of a project group.
#[tauri::command]
fn list_pulls(group_id: i64, app: tauri::AppHandle) -> Result<Vec<pulls::PullCard>, String> {
    let paths = group_paths(&app, group_id)?;
    Ok(pulls::cards_for(&paths, &project_repo_slugs(&paths)))
}

/// The GitHub state of each trusted PR link of a group's cards. Read-only
/// (`gh pr view`), off the main thread; the UI test copy never asks.
#[tauri::command]
async fn pull_states(group_id: i64, app: tauri::AppHandle) -> Result<Vec<pulls::PullState>, String> {
    let paths = group_paths(&app, group_id)?;
    tauri::async_runtime::spawn_blocking(move || {
        let cards = pulls::cards_for(&paths, &project_repo_slugs(&paths));
        if uitest::refuse_github().is_err() {
            return Ok(pulls::not_asked(&cards));
        }
        Ok(pulls::states(&cards, &pulls::TimedGh))
    })
    .await
    .map_err(|e| format!("pull states task failed: {e}"))?
}

/// The feedback of a group's PRs, as the store holds it (no GitHub call).
#[tauri::command]
fn list_feedback(group_id: i64, app: tauri::AppHandle) -> Vec<feedback_run::FeedbackCard> {
    feedback_run::cards(&AppFeedback(app), group_id)
}

/// A check of a group's PRs (the screen opened, or its Refresh), then the
/// cards. Off the main thread; it waits for a check already running. The UI
/// test copy asks GitHub nothing (`AppFeedback::gh`).
#[tauri::command]
async fn feedback_refresh(group_id: i64, screen: bool, app: tauri::AppHandle) -> Result<Vec<feedback_run::FeedbackCard>, String> {
    // The user's check (opening the screen or Refresh), queued at the gate or running: the
    // line shows for both triggers, from here until the check ends.
    let name = feedback_run::FeedbackDeps::project_name(&AppFeedback(app.clone()), group_id);
    let busy_guard = busy(&app, busy::BusyKind::PrCheck, busy_name(&name));
    let why = if screen { feedback_run::Trigger::Screen } else { feedback_run::Trigger::Refresh };
    let app_later = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _busy = busy_guard;
        let cards = feedback_run::check_project(&AppFeedback(app), &feedback_run::GATE, group_id, why);
        // The user's Refresh also retries the PRs' descriptions (a missing or failed summary,
        // an old record, a changed merge order), on a thread of its own.
        if !screen {
            refresh_summaries_later(&app_later, vec![group_id], true);
        }
        cards
    })
    .await
        .map_err(|e| format!("feedback check failed: {e}"))
}

/// A point typed on a PR's card, with its staged screenshots; then the cards.
#[tauri::command]
fn feedback_add_point(group_id: i64, slug: String, text: String, shot_ids: Vec<String>, app: tauri::AppHandle) -> Result<Vec<feedback_run::FeedbackCard>, String> {
    let d = AppFeedback(app);
    feedback_run::add_point(&d, group_id, &slug, &text, &shot_ids)?;
    Ok(feedback_run::cards(&d, group_id))
}

/// A new typed point's text; then the cards.
#[tauri::command]
fn feedback_edit_point(group_id: i64, id: String, text: String, app: tauri::AppHandle) -> Result<Vec<feedback_run::FeedbackCard>, String> {
    let d = AppFeedback(app);
    feedback_run::edit_point(&d, group_id, &id, &text)?;
    Ok(feedback_run::cards(&d, group_id))
}

/// A new typed point and its screenshots removed; then the cards.
#[tauri::command]
fn feedback_delete_point(group_id: i64, id: String, app: tauri::AppHandle) -> Result<Vec<feedback_run::FeedbackCard>, String> {
    let d = AppFeedback(app);
    feedback_run::delete_point(&d, group_id, &id)?;
    Ok(feedback_run::cards(&d, group_id))
}

/// The user's tick on a new point; then the cards.
#[tauri::command]
fn feedback_tick(group_id: i64, id: String, ticked: bool, app: tauri::AppHandle) -> Result<Vec<feedback_run::FeedbackCard>, String> {
    let d = AppFeedback(app);
    feedback_run::tick(&d, group_id, &id, ticked)?;
    Ok(feedback_run::cards(&d, group_id))
}

/// A GitHub point ignored by hand, or brought back; then the cards.
#[tauri::command]
fn feedback_ignore(group_id: i64, id: String, ignored: bool, app: tauri::AppHandle) -> Result<Vec<feedback_run::FeedbackCard>, String> {
    let d = AppFeedback(app);
    feedback_run::ignore(&d, group_id, &id, ignored)?;
    Ok(feedback_run::cards(&d, group_id))
}

/// A picture the user picked or dropped, copied into Mezkaa's own folder
/// after its size and first bytes are checked; not yet on a point.
#[tauri::command]
fn feedback_stage_shot_path(group_id: i64, path: String, app: tauri::AppHandle) -> Result<feedback_run::ShotView, String> {
    feedback_run::stage_shot_path(&AppFeedback(app), group_id, Path::new(&path))
}

/// A pasted picture; more than `SHOT_MAX_BYTES` is refused before anything is written.
#[tauri::command]
fn feedback_stage_shot_bytes(group_id: i64, data: Vec<u8>, app: tauri::AppHandle) -> Result<feedback_run::ShotView, String> {
    if data.len() as u64 > feedback::SHOT_MAX_BYTES {
        return Err(feedback_store::TOO_BIG.into());
    }
    feedback_run::stage_shot_bytes(&AppFeedback(app), group_id, &data)
}

/// "Send feedback" (spec §8): the project and the feature only, every
/// point's text is read from the store. Off the main thread. Its Start is
/// `AppFeedback::start` (`play_blocking`, which refuses in the UI test copy,
/// where Send writes the round and its ticket and starts nothing).
#[tauri::command]
async fn feedback_send(group_id: i64, slug: String, shown: Vec<String>, app: tauri::AppHandle) -> Result<feedback_run::SendResult, String> {
    tauri::async_runtime::spawn_blocking(move || feedback_run::send(&AppFeedback(app), &feedback_run::GATE, group_id, &slug, &shown))
        .await
        .map_err(|e| format!("Send failed: {e}"))?
}

/// "Start now" on a round that did not start (spec §8.4). Off the main thread.
#[tauri::command]
async fn feedback_start_now(group_id: i64, slug: String, app: tauri::AppHandle) -> Result<feedback_run::SendResult, String> {
    tauri::async_runtime::spawn_blocking(move || feedback_run::start_now(&AppFeedback(app), group_id, &slug))
        .await
        .map_err(|e| format!("Start failed: {e}"))?
}

/// Every feedback ticket on `loops` gets its screenshots from Mezkaa's store
/// (`feedback_store::shots_for_ticket`, in the order of its points), mapped to
/// the loop's `orchestrator::FeedbackShot`; a loop without `feedback_round`
/// gets none. A read that fails leaves that ticket without screenshots (its
/// runs then see none) and is logged.
fn give_feedback_shots(conn: &Connection, group_id: i64, loops: &mut [orchestrator::StoryLoop]) {
    let mut by_ticket: std::collections::HashMap<String, Vec<orchestrator::FeedbackShot>> = Default::default();
    for l in loops.iter().filter(|l| l.feedback_round.is_some()) {
        match feedback_store::shots_for_ticket(conn, group_id, &l.id) {
            Ok(shots) => {
                let shots = shots.into_iter().map(|s| orchestrator::FeedbackShot { name: s.name, file: s.file }).collect();
                by_ticket.insert(l.id.clone(), shots);
            }
            Err(e) => eprintln!("[mezkaa] feedback: the screenshots of {} could not be read: {e}", l.id),
        }
    }
    orchestrator::give_shots(loops, &by_ticket);
}

/// `feedback_run::FeedbackDeps` for the app: its one production construction.
/// Locks: `Db` alone, or `OrchState` alone, each only inside one method, and
/// Send's step under `with_run_state` takes `Db` inside it (`OrchState`, then
/// `Db`); none is held across a `gh` call, a notice, an emit or a Start.
struct AppFeedback(tauri::AppHandle);

impl feedback_run::FeedbackDeps for AppFeedback {
    fn db(&self, f: &mut dyn FnMut(&Connection)) {
        let db = self.0.state::<Db>();
        let conn = db.0.lock().unwrap_or_else(|p| p.into_inner());
        f(&conn);
    }

    fn with_run_state(&self, f: &mut dyn FnMut(&str, Option<i64>)) {
        let st = self.0.state::<OrchState>();
        let g = st.0.lock().unwrap_or_else(|p| p.into_inner());
        f(&g.mode, g.group_id);
    }

    fn projects(&self) -> Vec<i64> {
        let db = self.0.state::<Db>();
        let Ok(conn) = db.0.lock() else { return Vec::new() };
        db::list_groups(&conn).unwrap_or_default().into_iter().map(|g| g.id).collect()
    }

    fn paths(&self, group_id: i64) -> Result<Vec<String>, String> {
        group_paths(&self.0, group_id)
    }

    fn project_name(&self, group_id: i64) -> String {
        let db = self.0.state::<Db>();
        let Ok(conn) = db.0.lock() else { return String::new() };
        db::get_group(&conn, group_id).map(|g| g.name).unwrap_or_default()
    }

    fn repo_slugs(&self, group_id: i64) -> Vec<String> {
        group_paths(&self.0, group_id).map(|p| project_repo_slugs(&p)).unwrap_or_default()
    }

    /// Bounded (15 seconds) and not retrying; none in the UI test copy.
    fn gh(&self) -> Option<&dyn delivery::Gh> {
        if uitest::refuse_github().is_err() {
            return None;
        }
        Some(&pulls::TimedGh)
    }

    /// The UI test copy's seeded comments (`<root>/.mezkaa/uitest-comments.json`);
    /// none in a normal build.
    fn seeded(&self, root: &Path) -> Option<String> {
        uitest::seeded_comments(root)
    }

    fn stories(&self, group_id: i64) -> Result<Vec<feedback_run::TicketNow>, String> {
        let parsed = parse_component_stories(&group_paths(&self.0, group_id)?)?;
        Ok(parsed
            .into_iter()
            .map(|s| feedback_run::TicketNow {
                components: s.frontmatter.components(),
                id: s.frontmatter.id,
                file: s.file,
                status: s.frontmatter.status,
                parked_reason: s.frontmatter.parked_reason,
                feature: s.frontmatter.feature,
                feedback_round: s.frontmatter.feedback_round,
            })
            .collect())
    }

    /// `<app data dir>/feedback` (spec §6.1, outside every project); an empty
    /// path when the data directory is not known (then nothing is stored).
    fn shots_dir(&self) -> PathBuf {
        self.0.path().app_data_dir().map(|d| d.join("feedback")).unwrap_or_default()
    }

    fn now_ms(&self) -> u64 {
        incident::now_ms()
    }

    /// Unique in this process and across launches (the clock, then a count).
    fn new_id(&self) -> String {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        format!("fb-{:x}-{:x}", incident::now_ms(), SEQ.fetch_add(1, Ordering::Relaxed))
    }

    /// macOS, then the Telegram queue, as a run's notices (`tell`).
    fn tell_comments(&self, group_id: i64, n: &timeline::Notification) {
        let (title, body) = feedback_run::os_text(n);
        tell(&self.0, group_id, &self.project_name(group_id), &self.repo_slugs(group_id), &title, &body, n);
    }

    fn changed(&self, group_id: i64) {
        let _ = self.0.emit("feedback-changed", serde_json::json!({ "group_id": group_id }));
    }

    /// Play's Start for exactly the round's ticket, as an answer's Start
    /// (`AppAnswers::start`): the same refusals, pre-flight, Limits and the
    /// test copy's `refuse_run`. It never pumps: its callers tell the refusal.
    fn start(&self, group_id: i64, ids: Vec<String>) -> Result<(), String> {
        play_blocking(group_id, Play::Named(ids), self.0.clone()).map(|_| ())
    }

    /// `feature/<slug>` as a local branch of `root` (`git rev-parse --verify`).
    fn feature_branch_exists(&self, root: &Path, slug: &str) -> bool {
        git::GitOps::branch_exists(&git::RealGit, root, &features::feature_branch(slug))
    }

    /// The project's counter, the one every ticket creator takes its id from.
    /// `Db` alone, briefly; Send calls it under the run state's lock (`OrchState`, then `Db`).
    fn next_ticket_id(&self, group_id: i64) -> Result<String, String> {
        reserve_id(&self.0, group_id)
    }

    /// As an answer's Start reads it: the user's Stop cancelled the Start.
    fn take_stop_mark(&self) -> bool {
        let st = self.0.state::<OrchState>();
        let mut g = st.0.lock().unwrap_or_else(|p| p.into_inner());
        take_stop_mark(&mut g)
    }

    /// The UI test copy never asks for a round's Start.
    fn runs_start(&self) -> bool {
        crate::uitest::refuse_run().is_ok()
    }

    /// Send's or Start now's refused Start: the pump and `after_run` on a
    /// thread of their own (no run end follows a refusal). `after_run`'s own
    /// Start never comes here, so this does not loop.
    fn after_refused_start(&self, by_user: bool) {
        spawn_pump(&self.0, by_user);
    }
}

/// The Notifications list of a project group: what needs the user, and the
/// earlier notices.
#[tauri::command]
fn list_notices(group_id: i64, app: tauri::AppHandle) -> Result<notices::Notices, String> {
    let paths = group_paths(&app, group_id)?;
    let mode = app.state::<OrchState>().0.lock().map_err(|e| e.to_string())?.mode.clone();
    Ok(notices_in(&paths, &mode))
}

/// The Notifications list of `paths`. When the tickets can't be read (spec
/// §6.2) the needs are derived with no stories, every stored notice stays and
/// no ticket file is known. `mode` is the run state's (it decides "Start again").
fn notices_in(paths: &[String], mode: &str) -> notices::Notices {
    let Some(first) = paths.first() else { return notices::Notices::default() };
    let root = Path::new(first);
    let all = timeline::list_notifications(root);
    let (needs, stored, story_files) = match parse_component_stories(paths) {
        Ok(stories) => {
            let ids: Vec<String> = stories.iter().map(|s| s.frontmatter.id.clone()).collect();
            let files: std::collections::HashMap<String, String> =
                stories.iter().map(|s| (s.frontmatter.id.clone(), s.file.clone())).collect();
            (needs_with(paths, &stories), timeline::notices_for_stories(all, &ids), files)
        }
        Err(_) => (needs_with(paths, &[]), all, std::collections::HashMap::new()),
    };
    let latest_session = timeline::sessions(root).into_iter().next();
    let last_end_ms = latest_session
        .as_deref()
        .and_then(|id| timeline::read(root, id).iter().rev().find(|e| e.kind == "session_end").map(|e| e.ts_ms));
    let slugs = project_repo_slugs(paths);
    let mut out = notices::merge(&needs, &stored, last_end_ms, &story_files, &|u| delivery::is_project_pr_url(u, &slugs));
    for n in out.needs.iter_mut().chain(out.earlier.iter_mut()) {
        let back = n.stored_ids.first().and_then(|id| stored.iter().find(|s| &s.id == id));
        n.can_start_again = back.is_some_and(|b| answer_run::may_start_again(b, latest_session.as_deref(), mode));
    }
    out
}

#[tauri::command]
fn mark_notifications_read(group_id: i64, ids: Vec<String>, app: tauri::AppHandle) -> Result<(), String> {
    let paths = group_paths(&app, group_id)?;
    if let Some(f) = paths.first() {
        timeline::mark_read(Path::new(f), &ids);
    }
    Ok(())
}

/// Dismiss Needs-you items (a stopped run, a failed PR) and mark their stored
/// notices read. Any other key, a parked ticket's included, is ignored. Writes
/// only the project's own `.mezkaa`.
#[tauri::command]
fn dismiss_needs(group_id: i64, keys: Vec<String>, stored_ids: Vec<String>, app: tauri::AppHandle) -> Result<(), String> {
    let paths = group_paths(&app, group_id)?;
    if let Some(f) = paths.first() {
        timeline::dismiss(Path::new(f), &dismissable_keys(keys));
        timeline::mark_read(Path::new(f), &stored_ids);
    }
    Ok(())
}

/// The session timeline of a project group (its first component's root): the
/// given session, or the newest when `session` is `None`.
#[tauri::command]
fn read_timeline(group_id: i64, session: Option<String>, app: tauri::AppHandle) -> Result<Vec<timeline::TimelineEvent>, String> {
    let paths = group_paths(&app, group_id)?;
    let Some(first) = paths.first() else { return Ok(Vec::new()) };
    let root = Path::new(first);
    let Some(id) = session.or_else(|| timeline::sessions(root).into_iter().next()) else {
        return Ok(Vec::new());
    };
    Ok(timeline::read(root, &id))
}

/// The text of an incident or run report of a project group; refuses any file
/// outside the first root's `.mezkaa/incidents` and `.mezkaa/runs`.
#[tauri::command]
fn read_report(group_id: i64, path: String, app: tauri::AppHandle) -> Result<String, String> {
    let paths = group_paths(&app, group_id)?;
    let first = paths.first().ok_or_else(|| "this project has no components".to_string())?;
    let file = incident::check_report_path(Path::new(first), &path)?;
    std::fs::read_to_string(&file).map_err(|e| format!("cannot read the report: {e}"))
}

/// Recorded session ids of a project group, newest first.
#[tauri::command]
fn list_timeline_sessions(group_id: i64, app: tauri::AppHandle) -> Result<Vec<String>, String> {
    let paths = group_paths(&app, group_id)?;
    Ok(paths.first().map(|f| timeline::sessions(Path::new(f))).unwrap_or_default())
}

/// The newest runs of a project group with their times, newest first (at most 50).
#[tauri::command]
fn list_runs(group_id: i64, app: tauri::AppHandle) -> Result<Vec<timeline::RunInfo>, String> {
    let paths = group_paths(&app, group_id)?;
    Ok(paths.first().map(|f| timeline::runs(Path::new(f), 50)).unwrap_or_default())
}

/// What `reconcile_after_restart` reports: its lines, the run a crash or power
/// loss interrupted (the marker found), if any, and whether to restart it.
#[derive(Serialize, Debug, PartialEq)]
struct Reconciled {
    lines: Vec<String>,
    crashed: Option<incident::ActiveRun>,
    resume: bool,
}

/// The reconcile logic: take the crash marker (once), save unfinished work in
/// the crashed run's group, and write the crash incident there. A crashed
/// group that no longer exists gets no incident elsewhere and no resume.
fn reconcile_core(
    dir: &Path,
    group_id: i64,
    paths_for: &dyn Fn(i64) -> Result<Vec<String>, String>,
    now_ms: u64,
) -> Result<Reconciled, String> {
    let crashed = incident::take_active(dir);
    let Some(c) = crashed else {
        let lines = timeline::reconcile_group(&paths_for(group_id)?);
        return Ok(Reconciled { lines, crashed: None, resume: false });
    };
    let paths = match paths_for(c.group_id) {
        Ok(p) if !p.is_empty() => p,
        _ => {
            let mut lines = timeline::reconcile_group(&paths_for(group_id).unwrap_or_default());
            lines.push("an interrupted run's project is gone; nothing to resume".to_string());
            return Ok(Reconciled { lines, crashed: None, resume: false });
        }
    };
    let mut lines = timeline::reconcile_group(&paths);
    let resume = incident::should_resume(&c, now_ms);
    let outcome = if resume {
        "unfinished work was saved and the run restarts now"
    } else {
        "unfinished work was saved; not resuming: the resumed run crashed again within 10 minutes"
    };
    let msg = format!("Mezkaa stopped unexpectedly (crash or power loss) during session {}; {outcome}", c.session);
    match incident::write_crash_incident(Path::new(&paths[0]), &c.session, outcome) {
        Some(p) => lines.push(format!("{msg} (incident: {})", p.display())),
        None => lines.push(msg),
    }
    Ok(Reconciled { lines, crashed: Some(c), resume })
}

/// The app data dir (the crash marker lives beside `mezkaa.db`).
fn marker_dir(app: &tauri::AppHandle) -> Option<PathBuf> {
    app.path().app_data_dir().ok()
}

/// After a restart: save unfinished worktree work and prune stale worktrees
/// (`timeline::reconcile_group`; an `in_progress` story keeps its status, and
/// ▶ or the resumed run picks it up). One line per change. When the previous
/// run was cut off by a crash or power loss (its marker is still there) the
/// marker is taken, a run incident written, and `crashed` returned so the UI
/// restarts that run. Does nothing while a session is running (the lock is
/// held so none can start meanwhile).
#[tauri::command]
fn reconcile_after_restart(group_id: i64, app: tauri::AppHandle) -> Result<Reconciled, String> {
    let st = app.state::<OrchState>();
    let g = st.0.lock().map_err(|e| e.to_string())?;
    if g.mode != "stopped" {
        return Ok(Reconciled { lines: Vec::new(), crashed: None, resume: false });
    }
    match marker_dir(&app) {
        Some(dir) => reconcile_core(&dir, group_id, &|gid| group_paths(&app, gid), incident::now_ms()),
        None => Ok(Reconciled { lines: timeline::reconcile_group(&group_paths(&app, group_id)?), crashed: None, resume: false }),
    }
}

/// Request a stop. First press: cooperative halt (drains in-flight work, no new
/// dispatches). Second press while already halting: hard-cancel every in-flight
/// engine process via the run registry. While Start is still preparing: the
/// same hard cancel, which kills a running baseline and cancels that Start.
#[tauri::command]
fn stop_orchestration(app: tauri::AppHandle) -> Result<(), String> {
    let st = app.state::<OrchState>();
    let mut g = st.0.lock().map_err(|e| e.to_string())?;
    // The flag is set under the lock, so a preparing Start sees it no later
    // than its move to running (`enter_running`).
    let hard = if request_stop(&mut g, &app.state::<SessionCancel>().0) {
        // A network step waits and retries no more (a soft Stop's deliveries
        // keep their retries).
        git::give_up_network_retries();
        true
    } else {
        false
    };
    // The kill comes after the run state's lock is let go, on a thread of its
    // own: an `agy` run's Stop may wait out its TERM grace
    // (`engine::AGY_TERM_GRACE`), which must hold neither the lock nor the
    // window (this command runs on the main thread).
    drop(g);
    if hard {
        // Hard: kill in-flight runs; the flag kills any checks, init or
        // baseline running between them.
        app.state::<runtime::RunRegistry>().cancel_all_in_background();
    }
    Ok(())
}

/// The user's answer to a parked ticket's notice, from Notifications (spec
/// §7): accepted under the run state's lock, then handed to the project's
/// active run, or a run is started for it, or it waits. The outcome is also
/// sent as `answer-result`. Carried out on a blocking thread, never the main
/// thread. Refused in the UI test copy.
#[tauri::command]
async fn answer_notice(
    group_id: i64,
    notice_id: String,
    kind: answers::Kind,
    note: Option<String>,
    app: tauri::AppHandle,
) -> Result<answer_run::Outcome, String> {
    crate::uitest::refuse_run()?;
    tauri::async_runtime::spawn_blocking(move || {
        answer_run::answer(&AppAnswers(app), group_id, &notice_id, kind, note, answers::Source::App)
    })
    .await
    .map_err(|e| format!("The answer failed: {e}"))
}

/// "Start again" on a "Run stopped" notice (spec §9): the notice is checked
/// and marked answered under the run state's lock, then Play's Start with the
/// stopped run's unfinished tickets (and those holding a waiting answer, with
/// the tickets stored to ride with such an answer) as its selection, never
/// every ready ticket. The result is also sent as
/// `answer-result`. Carried out on a blocking thread. Refused in the UI test
/// copy. Its own refused Start pumps (`AppAnswers::after_refused_start`), as
/// an answer's own Start does.
#[tauri::command]
async fn start_again(group_id: i64, notice_id: String, app: tauri::AppHandle) -> Result<answer_run::Again, String> {
    crate::uitest::refuse_run()?;
    tauri::async_runtime::spawn_blocking(move || {
        answer_run::start_again(&AppAnswers(app), group_id, &notice_id, answers::Source::App)
    })
    .await
    .map_err(|e| format!("Start again failed: {e}"))
}

/// An answer to a parked ticket from Telegram (`telegram_run`'s worker
/// thread, never the poller's or a run's): as `answer_notice`, with
/// `Source::Telegram`; its lines reach the phone through `tell_result`.
/// Refused in the UI test copy.
pub(crate) fn phone_answer(
    app: &tauri::AppHandle,
    group_id: i64,
    notice_id: &str,
    kind: answers::Kind,
    note: Option<String>,
) -> Result<answer_run::Outcome, String> {
    crate::uitest::refuse_run()?;
    Ok(answer_run::answer(&AppAnswers(app.clone()), group_id, notice_id, kind, note, answers::Source::Telegram))
}

/// "Start again" from Telegram (the worker thread), as `start_again`, with
/// `Source::Telegram`; a refused Start pumps, as there. Refused in the UI test copy.
pub(crate) fn phone_start_again(app: &tauri::AppHandle, group_id: i64, notice_id: &str) -> Result<answer_run::Again, String> {
    crate::uitest::refuse_run()?;
    Ok(answer_run::start_again(&AppAnswers(app.clone()), group_id, notice_id, answers::Source::Telegram))
}

/// "Try again" under a refused Start's line, from Telegram (the worker
/// thread, never the poller's or a run's): what waits for that project is
/// carried out as the pump does (`answer_run::retry_start`); its lines reach
/// the phone through `tell_result`. Refused in the UI test copy.
pub(crate) fn phone_retry_start(app: &tauri::AppHandle, group_id: i64, notice_id: &str) -> Result<answer_run::Retry, String> {
    crate::uitest::refuse_run()?;
    Ok(answer_run::retry_start(&AppAnswers(app.clone()), group_id, notice_id))
}

/// `answer_run::AnswerDeps` for the app: its one production construction.
/// Locks: `OrchState` alone, or `OrchState` then `Db`; `Desk` alone; none is
/// held across a Start or an emit.
struct AppAnswers(tauri::AppHandle);

impl answer_run::AnswerDeps for AppAnswers {
    fn with_run_state(&self, f: &mut dyn FnMut(&str, Option<i64>)) {
        let st = self.0.state::<OrchState>();
        let g = st.0.lock().unwrap_or_else(|p| p.into_inner());
        f(&g.mode, g.group_id);
    }

    fn desk(&self) -> Option<(i64, PathBuf, std::sync::Arc<AtomicBool>)> {
        let desk = self.0.state::<answer_run::Desk>();
        let d = desk.0.lock().unwrap_or_else(|p| p.into_inner());
        d.as_ref().map(|l| (l.group_id, l.root.clone(), l.wake.clone()))
    }

    fn project(&self, group_id: i64) -> Result<(PathBuf, String), String> {
        let db = self.0.state::<Db>();
        let conn = db.0.lock().map_err(|e| e.to_string())?;
        let paths = db::group_component_paths(&conn, group_id)?;
        let first = paths.first().ok_or("this project has no components")?;
        let name = db::get_group(&conn, group_id)?.name;
        Ok((PathBuf::from(first), name))
    }

    fn projects(&self) -> Vec<(i64, PathBuf)> {
        let db = self.0.state::<Db>();
        let Ok(conn) = db.0.lock() else { return Vec::new() };
        let groups = db::list_groups(&conn).unwrap_or_default();
        groups
            .into_iter()
            .filter_map(|g| {
                let first = db::group_component_paths(&conn, g.id).ok()?.into_iter().next()?;
                Some((g.id, PathBuf::from(first)))
            })
            .collect()
    }

    fn stories(&self, group_id: i64) -> Result<Vec<answer_run::StoryNow>, String> {
        let parsed = parse_component_stories(&group_paths(&self.0, group_id)?)?;
        Ok(parsed
            .into_iter()
            .map(|s| answer_run::StoryNow {
                id: s.frontmatter.id,
                status: s.frontmatter.status,
                file: PathBuf::from(s.file),
                depends_on: s.frontmatter.depends_on,
            })
            .collect())
    }

    /// As a Start reads them: the global roles (unreadable = unset) and the
    /// `[orchestrator]` of every component (`run_engines`).
    fn role_engines(&self, group_id: i64) -> Vec<String> {
        let (global, paths) = {
            let db = self.0.state::<Db>();
            let Ok(conn) = db.0.lock() else { return Vec::new() };
            (engine_roles::load(&conn).unwrap_or_default(), db::group_component_paths(&conn, group_id).unwrap_or_default())
        };
        run_engines(&global, &paths, &|r| config::load(r).ok()).into_iter().map(String::from).collect()
    }

    /// As a Start's run reads it (`RealSteps::edit_reach`): the ticket's
    /// components from its story file, the project's component paths, the
    /// first component's `[sandbox]` (as the run's). No grants: they only
    /// widen the write roots, and the check reads the denies, home and temp
    /// dir. `Db` alone, released before the files are read; `answer` calls
    /// it before it takes the run state's lock.
    fn allow_reach(&self, group_id: i64, story: &str) -> Option<orchestrator::EditReach> {
        let paths = group_paths(&self.0, group_id).ok()?;
        let parsed = parse_component_stories(&paths).ok()?;
        let s = parsed.iter().find(|s| s.frontmatter.id == story)?;
        let sandbox = paths.first().and_then(|p| config::load(Path::new(p)).ok()).map(|c| c.sandbox).unwrap_or_default();
        orchestrator::edit_reach_for(story, &s.frontmatter.components(), &paths, &[], &sandbox)
    }

    fn start(&self, group_id: i64, ids: Vec<String>) -> Result<(), String> {
        play_blocking(group_id, Play::Named(ids), self.0.clone()).map(|_| ())
    }

    /// "Start again"'s Start: its skips go to the Log as ▶'s do.
    fn restart(&self, group_id: i64, ids: Vec<String>) -> Result<(), String> {
        play_blocking(group_id, Play::Restart(ids), self.0.clone()).map(|_| ())
    }

    /// The app event; for a "Start again" from Telegram, the line is also
    /// queued for the phone, as a reply to its alert (the one path it takes).
    /// From any source, a notice it settled loses its alert's buttons.
    fn tell_again(&self, t: &answer_run::ToldAgain) {
        let _ = self.0.emit("answer-result", t);
        if t.from == answers::Source::Telegram {
            telegram_run::answer_result(&self.0, t.group_id, &t.notice_id, &t.line, false);
        }
        telegram_run::settled(&self.0, t.group_id, &t.notice_id);
    }

    /// The app event; for an answer from Telegram, the line is also queued for
    /// the phone, as a reply to its alert: the first line and every later one
    /// (a waiting answer's, after a restart too), a refused Start's with "Try
    /// again" (`answer_run::to_phone`). The one path a line takes. From any
    /// source, a notice it settled loses its alert's buttons (the worker does
    /// it; nothing waits here).
    fn tell_result(&self, t: &answer_run::Told) {
        let _ = self.0.emit("answer-result", t);
        if let Some((line, retry)) = answer_run::to_phone(t) {
            telegram_run::answer_result(&self.0, t.group_id, &t.notice_id, line, retry);
        }
        telegram_run::settled(&self.0, t.group_id, &t.notice_id);
    }

    fn now_ms(&self) -> u64 {
        incident::now_ms()
    }

    fn pump_gate(&self) -> &answer_run::PumpGate {
        &answer_run::PUMP
    }

    fn take_stop_mark(&self) -> bool {
        let st = self.0.state::<OrchState>();
        let mut g = st.0.lock().unwrap_or_else(|p| p.into_inner());
        take_stop_mark(&mut g)
    }

    /// The pump, on a thread of its own, as after a refused ▶.
    fn after_refused_start(&self, after_user_stop: bool) {
        spawn_pump(&self.0, after_user_stop);
    }
}

/// Whether the launch pump leaves the waiting answers to a crash's
/// auto-resume: a marker the UI will resume from (`should_resume`). That
/// run's Start applies its board's records and its end pumps; a run the pump
/// started first would make the UI skip the resume.
fn launch_pump_waits(marker: Option<&incident::ActiveRun>, now_ms: u64) -> bool {
    marker.is_some_and(|m| incident::should_resume(m, now_ms))
}

/// At launch, on its own thread: carry out the answers still waiting
/// (`answer_run::pump`), unless the UI test copy or a crash's auto-resume.
fn pump_at_launch(app: &tauri::AppHandle) {
    if crate::uitest::refuse_run().is_err() {
        return;
    }
    let marker = marker_dir(app).and_then(|d| incident::peek_active(&d));
    if launch_pump_waits(marker.as_ref(), incident::now_ms()) {
        return;
    }
    answer_run::pump(&AppAnswers(app.clone()), false);
}

/// After a Start's error, the mode back at `stopped`: whether the user's Stop
/// cancelled it, forgetting that mark so no later run's end reads it. With
/// another run active the mark is that run's and is left alone.
fn take_stop_mark(g: &mut OrchestrationState) -> bool {
    g.mode == "stopped" && std::mem::take(&mut g.stopped_by_user)
}

/// A Start ended in an error: one of the commands (`play_run`,
/// `start_orchestration`), or an answer's own Start or a "Start again"
/// (`answer_run` through `AppAnswers::after_refused_start`). An answer told
/// it would go in when that run finished starting is carried out now (spec
/// §7.4), on a thread of its own. A Start cancelled by the user's Stop counts
/// as the user's Stop: nothing is started. Never called from
/// `AppAnswers::start`, which is also the pump's own Start, so a refused one
/// cannot loop.
fn pump_after_refused_start(app: &tauri::AppHandle) {
    let by_user = {
        let st = app.state::<OrchState>();
        let mut g = st.0.lock().unwrap_or_else(|p| p.into_inner());
        take_stop_mark(&mut g)
    };
    spawn_pump(app, by_user);
}

/// The pump on a thread of its own (never the caller's: a run's end, a
/// command, the Telegram worker), as after the user's Stop when `by_user`.
/// Then, on the same thread, a feedback round that waited on the refused
/// Start (no run will end for it) starts, or gets its reason ("You stopped
/// the run." when `by_user`). No loop: `after_run`'s own Start is
/// `AppFeedback::start`, which never reaches this function.
fn spawn_pump(app: &tauri::AppHandle, by_user: bool) {
    let app = app.clone();
    std::thread::spawn(move || {
        answer_run::pump(&AppAnswers(app.clone()), by_user);
        feedback_run::after_run(&AppFeedback(app), by_user);
    });
}

/// Read the current orchestration session snapshot (for UI polling).
#[tauri::command]
fn get_orchestration_state(app: tauri::AppHandle) -> Result<OrchestrationState, String> {
    let st = app.state::<OrchState>();
    let g = st.0.lock().map_err(|e| e.to_string())?;
    Ok(snapshot_view(&g, orchestrator::unix_now()))
}

/// Pure device gate for a group's components. Returns every BlockingIssue.
pub fn gate_group(
    paths: &[String],
    probe: &dyn device::DeviceProbe,
    launcher: &dyn device::DeviceLauncher,
) -> Vec<device::BlockingIssue> {
    let mut issues = Vec::new();
    for p in paths {
        let cfg = match config::load(std::path::Path::new(p)) {
            Ok(c) => c,
            Err(_) => continue, // unreadable config → can't determine platform; skip gate
        };
        let (runner_type, dev) = match &cfg.runner {
            Some(r) => (r.kind.clone(), r.device.clone()),
            None => (String::new(), None),
        };
        let name = if cfg.name.trim().is_empty() { p.clone() } else { cfg.name.clone() };
        let req = device::required_device(&runner_type);
        if let Err(iss) = device::ensure_device(req, dev.as_deref(), &name, probe, launcher) {
            issues.push(iss);
        }
    }
    issues
}

/// Latest known device-gate blocking issues, refreshed by `recheck_devices`,
/// keyed by the `group_id` they were computed for — a single process-global
/// cache without the group id would leak one group's stale issues onto
/// another group's UI (e.g. blocking a healthy group's Play button).
struct BlockingState(std::sync::Mutex<Option<(i64, Vec<device::BlockingIssue>)>>);

/// Read the last computed set of device-gate blocking issues for `group_id`
/// (for UI polling). Returns empty if the cache holds a different group's issues.
#[tauri::command]
fn get_blocking_issues(group_id: i64, app: tauri::AppHandle) -> Result<Vec<device::BlockingIssue>, String> {
    let state = app.state::<BlockingState>();
    let g = state.0.lock().map_err(|e| e.to_string())?;
    Ok(match &*g {
        Some((gid, issues)) if *gid == group_id => issues.clone(),
        _ => Vec::new(),
    })
}

/// Re-run the device gate for a project group's components and cache the result.
#[tauri::command]
fn recheck_devices(group_id: i64, app: tauri::AppHandle) -> Result<Vec<device::BlockingIssue>, String> {
    let paths = {
        let db = app.state::<Db>();
        let conn = db.0.lock().map_err(|e| e.to_string())?;
        db::group_component_paths(&conn, group_id)?
    };
    let dev = device::RealDevice::default();
    let issues = gate_group(&paths, &dev, &dev);
    *app.state::<BlockingState>().0.lock().map_err(|e| e.to_string())? = Some((group_id, issues.clone()));
    Ok(issues)
}

/// Run a blocking command to completion, discarding stdout/stderr, and error
/// on a non-zero exit. Used for gradle install + `adb shell am/monkey` launch.
pub(crate) fn run_cmd(bin: &str, args: &[String], cwd: &Path) -> Result<(), String> {
    let status = Command::new(tools::resolve_tool_bin(bin))
        .args(args)
        .current_dir(cwd)
        .env("PATH", tools::child_path())
        .status()
        .map_err(|e| format!("spawn {bin}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{bin} exited with {status}"))
    }
}

/// Like `run_cmd`, but on failure carries the tool's own diagnostics instead of a
/// bare exit status. Maestro reports which step failed and why on stdout/stderr, and
/// that line is the whole value of the QC error.
pub(crate) fn run_cmd_diagnostic(bin: &str, args: &[String], cwd: &Path) -> Result<(), String> {
    let out = Command::new(tools::resolve_tool_bin(bin))
        .args(args)
        .current_dir(cwd)
        .env("PATH", tools::child_path())
        .output()
        .map_err(|e| format!("spawn {bin}: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    match tools::failure_line(&stderr, &stdout) {
        Some(line) => Err(line),
        None => Err(format!("{bin} exited with {}", out.status)),
    }
}

/// Run a blocking command and capture raw stdout bytes (e.g. `adb exec-out
/// screencap -p`, which streams a PNG on stdout).
pub(crate) fn run_cmd_stdout_bytes(args: &[String]) -> Result<Vec<u8>, String> {
    let out = Command::new(tools::resolve_tool_bin(&args[0]))
        .args(&args[1..])
        .env("PATH", tools::child_path())
        .output()
        .map_err(|e| format!("spawn {}: {e}", args[0]))?;
    if !out.status.success() {
        return Err(format!("{} failed: {}", args[0], String::from_utf8_lossy(&out.stderr)));
    }
    Ok(out.stdout)
}

/// Spawn a long-running process we don't wait on (e.g. the emulator). Returns
/// once spawned; the child runs independently. Resolves the binary + PATH the
/// same way run_cmd does, so a GUI-launched app (no inherited shell PATH) still
/// finds tools like `emulator`.
pub(crate) fn spawn_detached(argv: &[String]) -> Result<(), String> {
    let (bin, args) = argv.split_first().ok_or("empty argv")?;
    Command::new(tools::resolve_tool_bin(bin)).args(args)
        .env("PATH", tools::child_path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn().map(|_| ()).map_err(|e| format!("spawn {bin}: {e}"))
}

/// Kick off the visual-QC pipeline for one story/frame against a real device.
/// Builds the story's `agent/<id>` branch when it exists (so an engine-authored
/// Maestro flow is actually present), otherwise the component's own checkout.
/// Runs on a background thread; progress streams over `qc-progress` and the
/// terminal event carries either `phase: "result"` (verdict JSON) or
/// `phase: "error"`.
#[tauri::command]
fn qc_verify(
    component_root: String,
    story_path: String,
    frame: String,
    app: tauri::AppHandle,
    registry: tauri::State<runtime::RunRegistry>,
) -> Result<(), String> {
    crate::uitest::refuse_run()?;
    let root = PathBuf::from(&component_root);
    let story = stories::parse_story_file(Path::new(&story_path))?;
    let story_id = story.frontmatter.id.clone();

    // Don't verify a story the Judge loop is concurrently authoring or fixing: both
    // drive the one per-story worktree, so a manual build would read a half-edited
    // tree and could race the loop's commit. Refuse rather than produce a bogus
    // verdict — mirrors RunRegistry's one-run-per-story dedup for author/fix runs.
    if registry.is_running(&story_path) {
        return Err("this story is under an active autopilot run — stop it before verifying manually".into());
    }

    // Mirror the Judge loop's qc() guard. A multi-component story keeps its
    // worktrees under {project_root}/.mezkaa/wt/story-<id>/<base>, not the
    // single-component story_worktree path build_root_for would create — and
    // prune_story_worktrees' multi-component arm never visits that path, so the
    // worktree build_root_for makes here would leak permanently. Refuse cleanly,
    // exactly as the automated path does, rather than build the wrong tree.
    if story.frontmatter.component.iter().filter(|c| !c.trim().is_empty()).count() > 1 {
        return Err("visual QC is not yet supported for multi-component stories".into());
    }

    std::thread::spawn(move || {
        let build_root = qc_run::build_root_for(&root, &story_id);
        let graph_flow = qc_run::resolve_graph_flow(&root, &build_root, &story, "claude");
        let req = qc_run::QcRequest {
            artifacts: qc_run::manual_artifacts_dir(&root, &story_id),
            build_root,
            component_root: root.clone(),
            story_path: PathBuf::from(&story_path),
            frame,
            graph_flow,
        };
        let app2 = app.clone();
        let sp = story_path.clone();
        let mut emit = move |ev: qc::QcEvent| {
            let _ = app2.emit("qc-progress", ev.for_story(&sp));
        };
        match qc_run::run(&req, &mut emit) {
            Ok(run) => {
                let _ = app.emit(
                    "qc-progress",
                    qc::QcEvent::new("result", serde_json::to_string(&run.verdict).unwrap_or_default())
                        .for_story(&story_path),
                );
            }
            Err(e) => {
                let _ = app.emit("qc-progress", qc::QcEvent::new("error", e.to_string()).for_story(&story_path));
            }
        }
    });
    Ok(())
}

/// Pre-warm the nav graph for a component: explore every story-targeted screen
/// that has no verified flow yet. Returns one (screen, result) pair per attempt.
#[tauri::command]
fn nav_prewarm(component_path: String, engine: String) -> Result<Vec<(String, String)>, String> {
    crate::uitest::refuse_run()?;
    let root = PathBuf::from(&component_path);
    let package = config::load(&root)
        .ok()
        .and_then(|c| c.runner.and_then(|r| r.package))
        .ok_or("no Android package configured — set `[runner]` `package` in the component's .mezkaa/config.toml")?;
    let results = nav_build::prewarm_component(&root, &root, &package, &engine);
    Ok(results
        .into_iter()
        .map(|(k, o)| match o {
            nav_explore::Outcome::Reached => (k, "reached".to_string()),
            nav_explore::Outcome::Failed { reason } => (k, format!("failed: {reason}")),
        })
        .collect())
}

// ---- chat with Mohawer: thin wrappers over `chat_store` and `chat_turn` ----

#[tauri::command]
fn chat_list(db: tauri::State<Db>) -> Result<Vec<chat_store::Chat>, String> {
    let conn = db.0.lock().map_err(|e| e.to_string())?;
    chat_store::list_chats(&conn)
}

#[tauri::command]
fn chat_create(group_id: Option<i64>, db: tauri::State<Db>) -> Result<chat_store::Chat, String> {
    let conn = db.0.lock().map_err(|e| e.to_string())?;
    chat_store::create_chat(&conn, group_id, chat_turn::now_secs())
}

#[tauri::command]
fn chat_rename(chat_id: i64, title: String, db: tauri::State<Db>) -> Result<chat_store::Chat, String> {
    let conn = db.0.lock().map_err(|e| e.to_string())?;
    chat_store::rename_chat(&conn, chat_id, &title)
}

#[tauri::command]
fn chat_archive(chat_id: i64, archived: bool, db: tauri::State<Db>) -> Result<chat_store::Chat, String> {
    let conn = db.0.lock().map_err(|e| e.to_string())?;
    chat_store::set_archived(&conn, chat_id, archived)
}

/// Stops a running turn first.
#[tauri::command]
fn chat_delete(chat_id: i64, app: tauri::AppHandle) -> Result<(), String> {
    chat_turn::delete(&app, chat_id)
}

#[tauri::command]
fn chat_messages(chat_id: i64, db: tauri::State<Db>) -> Result<Vec<chat_store::Message>, String> {
    let conn = db.0.lock().map_err(|e| e.to_string())?;
    chat_store::messages(&conn, chat_id)
}

#[tauri::command]
fn chat_send(chat_id: i64, text: String, app: tauri::AppHandle) -> Result<chat_turn::ChatSent, String> {
    chat_turn::send(&app, chat_id, &text)
}

#[tauri::command]
fn chat_retry(chat_id: i64, app: tauri::AppHandle) -> Result<chat_turn::ChatSent, String> {
    chat_turn::retry(&app, chat_id)
}

#[tauri::command]
fn chat_cancel(chat_id: i64, runs: tauri::State<chat_turn::ChatRuns>) -> Result<(), String> {
    runs.stop(chat_id);
    Ok(())
}

#[tauri::command]
fn chat_undo(message_id: i64, index: usize, app: tauri::AppHandle) -> Result<chat_store::Message, String> {
    chat_turn::undo(&app, message_id, index)
}

/// The user tapped "Look it up" on the web lookup card at `index` of message `message_id`:
/// one research run (web only, in `<app data>/chat-web/`, on Mohawer's engine), then a closed
/// follow-up turn with its answer (`chat_turn::web_lookup`). Refused first in the UI test copy.
#[tauri::command]
fn chat_web_lookup(message_id: i64, index: usize, app: tauri::AppHandle) -> Result<chat_turn::ChatSent, String> {
    crate::uitest::refuse_run()?;
    chat_turn::web_lookup(&app, message_id, index)
}

// ---- a project from an idea (`idea_project`) ----

/// The chat's idea session as the chat shows it; `None` when the chat never
/// entered idea mode.
#[tauri::command]
fn idea_get(chat_id: i64, db: tauri::State<Db>, app: tauri::AppHandle) -> Result<Option<idea_project::IdeaView>, String> {
    let test_folder = app.path().app_data_dir().ok().and_then(|d| crate::uitest::idea_folder_shown(&d));
    let conn = db.0.lock().map_err(|e| e.to_string())?;
    let Some(s) = chat_store::idea_get(&conn, chat_id)? else {
        return Ok(None);
    };
    let closed = chat_store::idea_card_closed(&conn, chat_id)?;
    Ok(Some(idea_project::view(&s, closed, test_folder)))
}

/// "Not yet": the save card closes; the brief stays held, so `$project-end`
/// with nothing new said brings the card back without a writing run.
#[tauri::command]
fn idea_not_yet(chat_id: i64, db: tauri::State<Db>) -> Result<(), String> {
    let conn = db.0.lock().map_err(|e| e.to_string())?;
    chat_store::idea_close_card(&conn, chat_id)
}

/// The save card's "Create a new folder" (`pick` "new", `folder` the parent)
/// or "Use a folder I already have" (`pick` "existing"): the held brief made
/// into a project (`idea_project::save_from_chat`), off the main thread since
/// it runs git and may push the first commit it made (bounded in time). In
/// the UI test copy the folder is always a new one under
/// `uitest::idea_folder`, whatever was picked, and nothing is pushed. On success the UI hears the
/// ended session (with the new project) and gets the project's id; a failure
/// returns its words for the card and keeps the brief held.
#[tauri::command]
async fn idea_save(
    chat_id: i64,
    pick: String,
    folder: Option<String>,
    save: idea_project::Save,
    app: tauri::AppHandle,
) -> Result<i64, String> {
    let app_data = app.path().app_data_dir().map_err(|e| e.to_string())?;
    tauri::async_runtime::spawn_blocking(move || {
        let test_parent = crate::uitest::idea_folder(&app_data);
        if let Some(p) = &test_parent {
            std::fs::create_dir_all(p).map_err(|e| format!("cannot create {}: {e}", p.display()))?;
        }
        let pick = idea_project::pick_from(&pick, folder, test_parent)?;
        // The engines the New Project wizard writes for a new component.
        let engines = config::Engines::default().enabled;
        let db = app.state::<Db>();
        // The one caller of the second push path (spec §15.3): the save pushes
        // the first commit it made, and never in the UI test copy.
        let saved = idea_project::save_from_chat(
            &db.0,
            chat_id,
            &pick,
            &save,
            engines,
            chat_turn::now_secs(),
            &git::run_git,
            &delivery::push_first_commit,
        )?;
        let _ = app.emit(chat_turn::IDEA_EVENT, chat_turn::idea_event(&saved.session, chat_turn::test_folder(&app)));
        Ok(saved.group_id)
    })
    .await
    .map_err(|e| format!("Saving the project failed: {e}"))?
}

// ---- Telegram (thin wrappers over `telegram_run`) ----

/// The Settings section's state, from memory only (sync). In a UI test copy:
/// the "none" view, reading nothing, so Settings still draws.
#[tauri::command]
fn telegram_state(app: tauri::AppHandle) -> Result<telegram_run::TgView, String> {
    if !crate::uitest::telegram_allowed() {
        return Ok(telegram_run::TgView::none());
    }
    Ok(telegram_run::view(&app))
}

/// Checks the pasted token with Telegram (off the main thread) and saves it.
#[tauri::command]
async fn telegram_connect(token: String, app: tauri::AppHandle) -> Result<telegram_run::TgView, String> {
    crate::uitest::refuse_telegram()?;
    tauri::async_runtime::spawn_blocking(move || telegram_run::connect(&app, &token))
        .await
        .map_err(|_| "The Telegram task failed".to_string())?
}

/// Sync: memory and 24 bytes of `/dev/urandom` only (no network, no Keychain).
#[tauri::command]
fn telegram_new_link(app: tauri::AppHandle) -> Result<telegram_run::TgView, String> {
    crate::uitest::refuse_telegram()?;
    telegram_run::new_link(&app)
}

#[tauri::command]
async fn telegram_disconnect(app: tauri::AppHandle) -> Result<telegram_run::TgView, String> {
    crate::uitest::refuse_telegram()?;
    // It removes the token from the Keychain: off the main thread.
    tauri::async_runtime::spawn_blocking(move || telegram_run::disconnect(&app))
        .await
        .map_err(|_| "The Telegram task failed".to_string())?
}

/// Sync: one short database write; its lock is never held across a Keychain
/// or network call.
#[tauri::command]
fn telegram_set_alerts(on: bool, app: tauri::AppHandle) -> Result<telegram_run::TgView, String> {
    crate::uitest::refuse_telegram()?;
    telegram_run::set_alerts(&app, on)
}

/// Sends "Test message from Mezkaa." (off the main thread).
#[tauri::command]
async fn telegram_test(app: tauri::AppHandle) -> Result<(), String> {
    crate::uitest::refuse_telegram()?;
    tauri::async_runtime::spawn_blocking(move || telegram_run::test(&app))
        .await
        .map_err(|_| "The Telegram task failed".to_string())?
}

/// Development builds: sends the link-safety sample (off the main thread).
#[tauri::command]
async fn telegram_inert_check(app: tauri::AppHandle) -> Result<String, String> {
    crate::uitest::refuse_telegram()?;
    tauri::async_runtime::spawn_blocking(move || telegram_run::inert_check(&app))
        .await
        .map_err(|_| "The Telegram task failed".to_string())?
}

// ---- Roadmap (Part 3): the screen's commands, `AppRoadmap`, the events ----
//
// A generation runs on its own thread (`roadmap_run`), its engine runs only read: every argv
// comes from `engine::roadmap_argv` in `roadmap_engine_run` (`AppRoadmap::run` calls it), and a Codex run starts only after
// two `codex mcp list` showed every MCP server off for it (`roadmap_mcp_off`, which calls the gate in `engine.rs`, `engine::codex_mcp_gate`).
// The one exception is the rival research run, which reaches the web and nothing else: its argv
// comes from `engine::research_argv` in `research_engine_run`, and no other builder names a web tool. The commands
// write only Mezkaa's own store (`roadmap_store`). Locks: `RoadmapEdits` (held for an edit's
// check, load, change and save, and for a Generate's or a Continue's start, never across a run),
// the registry's and `RoadmapEnginesState`'s (each only inside one call), `Db` alone; never `OrchState`.

/// What the Roadmap screen shows (`src/types.ts` `RoadmapView`).
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
struct RoadmapView {
    /// `None` when no roadmap is stored yet, or when a store file cannot be read.
    roadmap: Option<roadmap_features::Roadmap>,
    generation: roadmap_store::Generation,
    /// The running rows' latest lines (row index, line).
    lines: Vec<(usize, String)>,
    /// Why "Generate" is disabled, in words; None when it can start.
    blocked: Option<String>,
    /// A generation's engines (Bahes and Naqed spec §5.3), as `engine_label` names them.
    bahes: String,
    naqed: String,
    /// Ticket writing's engines.
    orchestrator: String,
    munazir: String,
    store_error: Option<String>,
    /// The ticket writing's progress (`writing.json`); the default when none was started.
    writing: roadmap_store::Writing,
    /// The project's Board tickets, for a feature's state (spec §8.5).
    board: Vec<BoardTicket>,
}

/// A Board ticket as the Roadmap screen reads it (`src/types.ts` `BoardTicket`).
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
struct BoardTicket {
    id: String,
    title: String,
    state: String,
    component: String,
    /// The roadmap feature the ticket was approved from; empty when it has none.
    roadmap_feature: String,
}

/// A story as a `BoardTicket`: `roadmap_ticket`'s id, title, state and component, and its `roadmap_feature`.
fn board_ticket(s: &stories::ParsedStory) -> BoardTicket {
    let t = roadmap_ticket(s);
    BoardTicket {
        id: t.id,
        title: t.title,
        state: t.state,
        component: t.component,
        roadmap_feature: s.frontmatter.roadmap_feature.clone().unwrap_or_default(),
    }
}

/// Serialises the commands that write `roadmap.json` (and Generate's, Continue's and Start
/// over's start) per app: an edit's check and save cannot interleave with a start's claim.
#[derive(Default)]
struct RoadmapEdits(Mutex<()>);

fn roadmap_edit_lock(app: &tauri::AppHandle) -> std::sync::MutexGuard<'_, ()> {
    app.state::<RoadmapEdits>().inner().0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The one production `rekey::RekeyDb` (project keys spec §4.3): project `group_id`'s SQLite
/// fields, with `Db` held only for their transactions (the story files are listed before it is
/// taken), then the crash marker beside `mezkaa.db`, with no lock.
struct AppRekeyDb {
    app: tauri::AppHandle,
    group_id: i64,
}

impl rekey::RekeyDb for AppRekeyDb {
    fn rekey(&self, roots: &[PathBuf], j: &rekey::Journal) -> Result<(), String> {
        let files = rekey::story_files(roots);
        {
            let db = self.app.state::<Db>();
            let conn = db.0.lock().map_err(|e| e.to_string())?;
            rekey::rekey_sqlite(&conn, self.group_id, roots, j, &|p| files.contains(p))?;
        }
        match marker_dir(&self.app) {
            Some(dir) => rekey::rekey_marker(&dir, self.group_id, roots, j),
            None => Ok(()),
        }
    }
}

/// The one-time switch of every project's tickets and roadmap features to its key (project keys
/// spec §4), at launch, right after the roadmap move and before anything else reads an id or opens
/// a timeline: `rekey::launch` per project (the wait rule, the journal, `apply`, the counter, the
/// notices). `Db` is held only to read the project and, inside, for the SQLite rewrite and the
/// counter; the roadmap edit lock is held around each project (edit lock, then `Db`).
fn rekey_at_launch(app: &tauri::AppHandle) {
    for id in all_project_ids(app) {
        let facts = {
            let db = app.state::<Db>();
            let Ok(conn) = db.0.lock() else { continue };
            db::get_group(&conn, id).and_then(|g| Ok((g.name, db::project_key(&conn, id)?, db::group_component_paths(&conn, id)?)))
        };
        let (name, key, paths) = match facts {
            Ok(f) => f,
            Err(e) => {
                eprintln!("[mezkaa] ticket keys: project {id}: {e}");
                continue;
            }
        };
        let roots: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
        let rdb = AppRekeyDb { app: app.clone(), group_id: id };
        // `reserve_numbers` with none to reserve: `last_n` becomes max(stored, n).
        let set_counter = |n: u32| -> Result<(), String> {
            let db = app.state::<Db>();
            let conn = db.0.lock().map_err(|e| e.to_string())?;
            db::reserve_numbers(&conn, id, n, 0).map(drop)
        };
        let _edits = roadmap_edit_lock(app);
        match rekey::launch(&name, &key, &roots, &rdb, &set_counter) {
            rekey::Launch::Nothing => {}
            rekey::Launch::Renamed => eprintln!("[mezkaa] ticket keys: project {id} switched to {key}-n"),
            rekey::Launch::Waits => eprintln!("[mezkaa] ticket keys: project {id} waits for its running tickets"),
            rekey::Launch::Failed(e) => eprintln!("[mezkaa] ticket keys: project {id} could not be switched: {e}"),
        }
    }
}

/// The one-time move of every project's old roadmap folder into its first component's
/// `.mezkaa/roadmap/` (spec §4.3), under the roadmap edit lock. A project with no component
/// or whose first folder is missing is skipped, its old files stay.
fn move_roadmaps_at_launch(app: &tauri::AppHandle) {
    let base = match app.path().app_data_dir() {
        Ok(d) if !d.as_os_str().is_empty() => d.join("roadmap"),
        _ => {
            eprintln!("[mezkaa] roadmap move: app data folder unknown");
            return;
        }
    };
    for id in all_project_ids(app) {
        let _edits = roadmap_edit_lock(app);
        let Some(root) = group_paths(app, id).ok().and_then(|p| p.into_iter().next()).map(PathBuf::from) else { continue };
        if !root.is_dir() {
            continue;
        }
        let result = roadmap_store::move_into_project(&roadmap_store::old_dir(&base, id), &roadmap_store::project_dir(&root));
        git::exclude_locally(&root, ".mezkaa/roadmap/");
        match result {
            Ok(roadmap_store::Moved::KeptBoth) => {
                eprintln!("[mezkaa] roadmap move: project {id} already has its roadmap in the project; the old folder was left as it is");
            }
            Err(e) => eprintln!("[mezkaa] roadmap move: project {id}: {e}"),
            Ok(_) => {}
        }
    }
}

/// A project's four roadmap engines, or why they could not be resolved.
type RoadmapResolved = Result<roadmap_run::RoadmapEngines, String>;

/// The live resolution of each project's roadmap engines (pure, by group id). Only an
/// `Ok` is kept, and it is kept until it is forgotten: no expiry.
#[derive(Default)]
struct EngineCache(HashMap<i64, roadmap_run::RoadmapEngines>);

impl EngineCache {
    fn get(&self, group_id: i64) -> Option<roadmap_run::RoadmapEngines> {
        self.0.get(&group_id).cloned()
    }

    /// Keeps an `Ok`; an `Err` changes nothing.
    fn put(&mut self, group_id: i64, r: RoadmapResolved) {
        if let Ok(engines) = r {
            self.0.insert(group_id, engines);
        }
    }

    fn forget(&mut self, group_id: i64) {
        self.0.remove(&group_id);
    }
}

/// The managed state around `EngineCache`; each call holds its lock only for the one step.
#[derive(Default)]
struct RoadmapEnginesState(Mutex<EngineCache>);

impl RoadmapEnginesState {
    fn kept(&self, group_id: i64) -> Option<roadmap_run::RoadmapEngines> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(group_id)
    }

    fn keep(&self, group_id: i64, r: RoadmapResolved) {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).put(group_id, r);
    }

    /// Also forgets the PR summary's kept Orchestrator (`SUMMARY_ORCHESTRATOR`), each lock
    /// taken alone.
    fn forget(&self, group_id: i64) {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).forget(group_id);
        SUMMARY_ORCHESTRATOR.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&group_id);
    }
}

const NO_UNDERSTANDING: &str = "There is no understanding yet. Generate the roadmap first.";
/// The refusal's words while the project's roadmap is busy, by the job that holds its claim
/// (`None`: the generation is only stored as running).
fn roadmap_wait(job: Option<roadmap_run::Job>) -> &'static str {
    match job {
        Some(roadmap_run::Job::Tickets) => "Wait for the ticket writing, or stop it.",
        Some(roadmap_run::Job::Generation) | None => "Wait for the generation, or stop it.",
    }
}
/// The roadmap job that holds the registry's claim for this project, if any.
fn roadmap_job_of(app: &tauri::AppHandle, group_id: i64) -> Option<roadmap_run::Job> {
    app.state::<roadmap_run::Registry>().job().filter(|(g, _)| *g == group_id).map(|(_, j)| j)
}
/// Whether a project's roadmap may be edited now: not while its generation or ticket writing
/// is claimed in the registry (`job`), or its generation is stored as running (the pipeline
/// writes back the roadmap it read).
fn roadmap_may_edit(job: Option<roadmap_run::Job>, status: &roadmap_store::Status) -> Result<(), String> {
    if job.is_some() || *status == roadmap_store::Status::Running {
        return Err(roadmap_wait(job).into());
    }
    Ok(())
}

/// Dismiss of "Ticket writing stopped": a stopped writing's status goes back to no writing
/// (`Status::None`), so it stays dismissed after a restart; its features, notes, rows and
/// drafts' data stay. Refused while the project's roadmap job (`job`) holds the claim (its
/// thread writes `writing.json`), and when the writing is not stopped.
fn roadmap_dismiss_writing(dir: &Path, job: Option<roadmap_run::Job>) -> Result<(), String> {
    if job.is_some() {
        return Err("A roadmap job is running.".into());
    }
    let mut w = roadmap_store::load_writing(dir)?;
    if !matches!(w.status, roadmap_store::Status::Stopped { .. }) {
        return Err("There is no stopped ticket writing to dismiss.".into());
    }
    w.status = roadmap_store::Status::None;
    roadmap_store::save_writing(dir, &w)
}

/// What `roadmap_run::start` checks before it claims, gathered without a side effect.
struct StartFacts {
    base_known: bool,
    comps: Result<Vec<roadmap_features::Comp>, String>,
    /// The first component whose folder is gone.
    gone: Option<roadmap_features::Comp>,
    /// Every component has no code and no idea file.
    no_code_no_idea: bool,
    engines: RoadmapResolved,
    /// Bahes's engine can make a roadmap run.
    can_study: bool,
    store_error: Option<String>,
    /// The registry's refusal (`Registry::refusal`).
    busy: Option<String>,
}

/// The sentence `start` would refuse with, in its order; `None` when it would start.
fn start_blocked(f: &StartFacts) -> Option<String> {
    if !f.base_known {
        return Some(roadmap_run::NO_DATA_DIR.into());
    }
    match &f.comps {
        Err(e) => return Some(e.clone()),
        Ok(c) if c.is_empty() => return Some(roadmap_run::NO_COMPONENT.into()),
        Ok(_) => {}
    }
    if let Some(c) = &f.gone {
        return Some(roadmap_run::folder_gone(c));
    }
    if f.no_code_no_idea {
        return Some(roadmap_run::NO_CODE_NO_IDEA.into());
    }
    if let Err(e) = &f.engines {
        return Some(e.clone());
    }
    if !f.can_study {
        return Some(roadmap_run::NO_BAHES.into());
    }
    if let Some(e) = &f.store_error {
        return Some(e.clone());
    }
    f.busy.clone()
}

/// An engine as the rest of the UI names it: "claude" is "Claude".
fn engine_label(engine: &str) -> String {
    let mut c = engine.chars();
    c.next().map(|first| first.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// The stored roadmap, or `None` when nothing is stored yet.
fn shown_roadmap(r: roadmap_features::Roadmap) -> Option<roadmap_features::Roadmap> {
    (r != roadmap_features::Roadmap::default()).then_some(r)
}

/// The tickets of these component roots, as a roadmap sees them.
fn roadmap_tickets_of(paths: &[String]) -> Result<Vec<roadmap_features::Ticket>, String> {
    let parsed = parse_component_stories(paths)?;
    Ok(parsed.iter().map(roadmap_ticket).collect())
}

/// A Board ticket as a roadmap run is shown it: its state's key (a parked ticket's
/// `needs_human`), its feature and its component's name.
fn roadmap_ticket(s: &stories::ParsedStory) -> roadmap_features::Ticket {
    let f = &s.frontmatter;
    roadmap_features::Ticket {
        id: f.id.clone(),
        title: f.title.clone(),
        state: board::state_of_status(f.status.as_deref()).map_or("needs_human", |st| st.key()).to_string(),
        feature: f.feature.clone().unwrap_or_default(),
        component: f.component.first().map(|c| chat_turn::folder_name(c)).unwrap_or_default(),
    }
}

/// The MCP servers a roadmap run of `engine` in `cwd` switches off by name. Claude (and any
/// other engine) asks for no listing: its argv carries an empty strict MCP configuration. For
/// Codex the gate is `engine::codex_mcp_gate` (two listings, every row of the second off).
fn roadmap_mcp_off(engine: &str, cwd: &Path, list: &dyn Fn(&[String], &Path) -> engine::McpListing) -> Result<Vec<String>, String> {
    if engine != "codex" {
        return Ok(Vec::new());
    }
    engine::codex_mcp_gate(cwd, list)
}

/// One read-only run in `cwd` (the component's own checkout): nothing in the UI test copy,
/// Codex's MCP servers switched off and checked first, the argv from `roadmap_argv`, the
/// component's `[env] pass` as a chat turn's, and a usage sink of its own that nothing reads.
fn roadmap_engine_run(
    engine: &str,
    cwd: &Path,
    prompt: &str,
    limits: engine::RunLimits,
    on_line: &mut dyn FnMut(&str),
    on_spawn: &mut dyn FnMut(engine::KillHandle),
) -> engine::EngineRun {
    if let Err(e) = crate::uitest::refuse_run() {
        return not_started(e);
    }
    let env_pass = orchestrator::component_env_pass(cwd);
    let list = |argv: &[String], dir: &Path| {
        let (exit, stdout, stderr) = engine::run_short("codex", argv, dir, engine::MCP_LIST_TIMEOUT, &env_pass);
        engine::McpListing { exit, stdout, stderr }
    };
    let servers = match roadmap_mcp_off(engine, cwd, &list) {
        Ok(s) => s,
        Err(why) => return not_started(why),
    };
    let args = match engine::roadmap_argv(engine, prompt, &servers) {
        Ok(a) => a,
        Err(why) => return not_started(why),
    };
    // A roadmap run is no story's run: its usage counts against no session.
    let usage = std::sync::Arc::new(Mutex::new(engine::RunUsage::default()));
    engine::run_engine_observed_with(engine, &args, cwd, limits, on_line, on_spawn, &usage, &env_pass)
}

/// One rival research run on Bahes's `engine` in `cwd` (an empty folder, never a checkout): the
/// web and nothing else (`engine::research_argv`, which refuses an engine other than Claude or
/// Codex in words), nothing in the UI test copy, the folder's `[env] pass` and a usage sink of
/// its own that nothing reads. Codex's run has no MCP gate (Bahes and Naqed Task 3 ruling):
/// `codex mcp list` cannot ignore the user's config, so it would prove nothing, and a server
/// switched off by name under `--ignore-user-config` makes the run fail; that switch and the
/// empty folder are the guarantee.
pub(crate) fn research_engine_run(
    engine: &str,
    cwd: &Path,
    prompt: &str,
    limits: engine::RunLimits,
    on_line: &mut dyn FnMut(&str),
    on_spawn: &mut dyn FnMut(engine::KillHandle),
) -> engine::EngineRun {
    if let Err(e) = crate::uitest::refuse_run() {
        return not_started(e);
    }
    let env_pass = orchestrator::component_env_pass(cwd);
    let args = match engine::research_argv(engine, prompt) {
        Ok(a) => a,
        Err(why) => return not_started(why),
    };
    let usage = std::sync::Arc::new(Mutex::new(engine::RunUsage::default()));
    if engine == "claude" {
        // No CLAUDE.md and no auto memory: the research env, for Claude's run only.
        return engine::run_engine_observed_env("claude", &args, cwd, limits, on_line, on_spawn, &usage, &env_pass, engine::RESEARCH_ENV);
    }
    // Codex or Antigravity, the other engines `research_argv` builds for.
    engine::run_engine_observed_with(engine, &args, cwd, limits, on_line, on_spawn, &usage, &env_pass)
}

fn not_started(why: String) -> engine::EngineRun {
    engine::EngineRun { exit: engine::RunExit::SpawnFailed(why), output: String::new(), signals: outcome::StreamSignals::default() }
}

/// The global roles, the first component's `[orchestrator]` and the project's paths.
fn roadmap_roles(app: &tauri::AppHandle, group_id: i64) -> Result<(engine_roles::EngineRoles, config::OrchestratorSettings, Vec<String>), String> {
    let global = {
        let db = app.state::<Db>();
        let conn = db.0.lock().map_err(|e| e.to_string())?;
        engine_roles::load(&conn)?
    };
    let paths = group_paths(app, group_id)?;
    let project = paths.first().and_then(|p| config::load(Path::new(p)).ok()).map(|c| c.orchestrator).unwrap_or_default();
    Ok((global, project, paths))
}

/// The engines a project's roadmap may use: the ones the build roles name (`role_engines`),
/// and the ones Bahes's and Naqed's layers name. In `KNOWN_ENGINES`' order.
fn roadmap_role_names(global: &engine_roles::EngineRoles, project: &config::OrchestratorSettings) -> Vec<String> {
    let named = engine_roles::role_engines(global, std::slice::from_ref(project));
    let layers = [&project.bahes, &global.bahes, &project.naqed, &global.naqed];
    roles::KNOWN_ENGINES
        .iter()
        .filter(|e| named.contains(e) || layers.iter().any(|l| l.as_str() == **e))
        .map(|e| e.to_string())
        .collect()
}

/// The four roadmap engines over `usable` (signed in, or only named): the Orchestrator and
/// Munazir exactly as the brief resolves them, over the engines the build roles name, then
/// Bahes and Naqed from those over all of `usable` (`engine_roles::resolve_bahes_naqed`).
fn roadmap_engines_over(
    global: &engine_roles::EngineRoles,
    project: &config::OrchestratorSettings,
    usable: &[String],
) -> RoadmapResolved {
    let named = engine_roles::role_engines(global, std::slice::from_ref(project));
    let build: Vec<String> = usable.iter().filter(|e| named.contains(&e.as_str())).cloned().collect();
    let r = engine_roles::resolve_orchestrator_munazir(global, project, &build);
    let (bahes, naqed) = engine_roles::resolve_bahes_naqed(global, project, usable, &r.orchestrator, &r.munazir)?;
    Ok(roadmap_run::RoadmapEngines { bahes, naqed, orchestrator: r.orchestrator, munazir: r.munazir })
}

/// The four roadmap engines as the brief resolves its Orchestrator and Munazir
/// (`init_component_brief`): the installed engines the roles name (`roadmap_role_names`), the
/// ones of those signed in (a live check, with the first component's `[env] pass` as its runs
/// get it), then the roles over those (`roadmap_engines_over`).
fn roadmap_engines_signed_in(app: &tauri::AppHandle, group_id: i64) -> RoadmapResolved {
    let (global, project, paths) = roadmap_roles(app, group_id)?;
    let names = roadmap_role_names(&global, &project);
    let candidates: Vec<String> = engine::available_engines().into_iter().filter(|e| names.contains(e)).collect();
    if candidates.is_empty() {
        return Err("None of the engines Settings → General → Engine roles names is installed.".into());
    }
    let env_pass = paths.first().map(|p| orchestrator::component_env_pass(Path::new(p))).unwrap_or_default();
    let probed: Vec<&str> = candidates.iter().map(String::as_str).collect();
    let (ok, dead): (Vec<engine::EngineProbe>, Vec<engine::EngineProbe>) = engine::probe_engines_signals(&probed, &std::env::temp_dir(), &env_pass)
        .into_iter()
        .map(|(p, _)| p)
        .partition(|p| p.status == "ok");
    if ok.is_empty() {
        let dead: Vec<String> = dead.iter().map(|p| format!("{} [{}]", p.engine, p.status)).collect();
        return Err(format!(
            "No engine the Engine roles name is signed in ({}). Sign in under Settings → General → Engine sign-in.",
            dead.join(", ")
        ));
    }
    let signed_in: Vec<String> = ok.into_iter().map(|p| p.engine).collect();
    roadmap_engines_over(&global, &project, &signed_in)
}

/// The engines the Roadmap screen names, without starting anything: the kept live resolution
/// (an `Ok` only), else the roles over the engines they name.
fn roadmap_view_engines(app: &tauri::AppHandle, group_id: i64) -> RoadmapResolved {
    if let Some(kept) = app.state::<RoadmapEnginesState>().kept(group_id) {
        return Ok(kept);
    }
    let (global, project, _) = roadmap_roles(app, group_id)?;
    roadmap_engines_over(&global, &project, &roadmap_role_names(&global, &project))
}

/// `roadmap_run::RoadmapDeps` for the app: its one production construction (`roadmap_deps`,
/// and the launch pass). Each method takes at most one lock (`Db`, the registry's or
/// `RoadmapEnginesState`'s) and none across a run, a notice or an emit.
struct AppRoadmap(tauri::AppHandle);

fn roadmap_deps(app: &tauri::AppHandle) -> std::sync::Arc<AppRoadmap> {
    std::sync::Arc::new(AppRoadmap(app.clone()))
}

/// Every project's id.
fn all_project_ids(app: &tauri::AppHandle) -> Vec<i64> {
    let db = app.state::<Db>();
    let Ok(conn) = db.0.lock() else { return Vec::new() };
    db::list_groups(&conn).unwrap_or_default().into_iter().map(|g| g.id).collect()
}

impl roadmap_run::RoadmapDeps for AppRoadmap {
    /// `<app data dir>/roadmap`, outside every project: the rival research runs' folders.
    fn base_dir(&self) -> PathBuf {
        self.0.path().app_data_dir().map(|d| d.join("roadmap")).unwrap_or_default()
    }

    /// The first component's `.mezkaa/roadmap/` (`resolve_store_dir`). Takes the `Db` lock
    /// (through `components`) and never the roadmap edit lock, which a caller may hold.
    fn store_dir(&self, group_id: i64) -> Result<PathBuf, String> {
        let roots: Vec<PathBuf> = self.components(group_id)?.into_iter().map(|c| c.root).collect();
        resolve_store_dir(&roots)
    }

    fn project_name(&self, group_id: i64) -> String {
        let db = self.0.state::<Db>();
        let Ok(conn) = db.0.lock() else { return String::new() };
        db::get_group(&conn, group_id).map(|g| g.name).unwrap_or_default()
    }

    /// Each path's folder name, as the chat's ticket actions name a component.
    fn components(&self, group_id: i64) -> Result<Vec<roadmap_features::Comp>, String> {
        let paths = group_paths(&self.0, group_id)?;
        Ok(paths.iter().map(|p| roadmap_features::Comp { name: chat_turn::folder_name(p), root: PathBuf::from(p) }).collect())
    }

    fn tickets(&self, group_id: i64) -> Result<Vec<roadmap_features::Ticket>, String> {
        roadmap_tickets_of(&group_paths(&self.0, group_id)?)
    }

    fn brief(&self, root: &Path) -> Option<String> {
        std::fs::read_to_string(brief::brief_path(root)).ok()
    }

    fn head(&self, root: &Path) -> Option<String> {
        let argv = ["rev-parse".to_string(), "--verify".into(), "--quiet".into(), "HEAD^{commit}".into()];
        git::run_git(root, &argv).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    }

    fn exists(&self, p: &Path) -> bool {
        p.exists()
    }

    fn slug_taken(&self, root: &Path, slug: &str) -> bool {
        features::slug_taken(root, slug)
    }

    /// The engines `roadmap_generate`/`roadmap_continue` resolved and kept, with no expiry and
    /// no probe; only when nothing is kept, a live sign-in check (`roadmap_engines_signed_in`),
    /// whose `Ok` is kept. Never in the UI test copy, where no process starts.
    fn engines(&self, group_id: i64) -> RoadmapResolved {
        crate::uitest::refuse_run()?;
        let kept = self.0.state::<RoadmapEnginesState>();
        if let Some(engines) = kept.kept(group_id) {
            return Ok(engines);
        }
        let r = roadmap_engines_signed_in(&self.0, group_id);
        kept.keep(group_id, r.clone());
        r
    }

    fn at_once(&self) -> usize {
        let db = self.0.state::<Db>();
        let conn = db.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        limits::load(&conn).0.at_once as usize
    }

    /// `[keepalive] stall_mins_edit` of the running project's first component, as a worker
    /// run's; its default with no component.
    fn stall(&self) -> std::time::Duration {
        let first = self.0.state::<roadmap_run::Registry>().running().and_then(|g| group_paths(&self.0, g).ok()).and_then(|p| p.into_iter().next());
        let mins = first
            .and_then(|p| config::load(Path::new(&p)).ok())
            .map_or_else(|| config::KeepAlive::default().stall_mins_edit, |c| c.keepalive.stall_mins_edit);
        std::time::Duration::from_secs(u64::from(mins) * 60)
    }

    /// One read-only run in `cwd` (the component's own checkout): nothing in the UI test copy,
    /// Codex's MCP servers switched off and checked first, the argv from `roadmap_argv`, the
    /// component's `[env] pass` as a chat turn's, and a usage sink of its own that nothing reads.
    fn run(
        &self,
        engine: &str,
        cwd: &Path,
        prompt: &str,
        limits: engine::RunLimits,
        on_line: &mut dyn FnMut(&str),
        on_spawn: &mut dyn FnMut(engine::KillHandle),
    ) -> engine::EngineRun {
        roadmap_engine_run(engine, cwd, prompt, limits, on_line, on_spawn)
    }

    /// The rival research on `engine` (Bahes) in `cwd` (the store's emptied research folder):
    /// the web and nothing else, nothing in the UI test copy.
    fn research(
        &self,
        engine: &str,
        cwd: &Path,
        prompt: &str,
        limits: engine::RunLimits,
        on_line: &mut dyn FnMut(&str),
        on_spawn: &mut dyn FnMut(engine::KillHandle),
    ) -> engine::EngineRun {
        research_engine_run(engine, cwd, prompt, limits, on_line, on_spawn)
    }

    fn can_study(&self, engine: &str) -> Result<(), String> {
        engine::roadmap_argv(engine, "", &[]).map(|_| ())
    }

    /// Written to the notices of the project's first component, then macOS and the Telegram
    /// queue, as a "New comments" notice (`AppFeedback::tell_comments`).
    fn tell(&self, group_id: i64, what: roadmap_run::Told) {
        let Ok(paths) = group_paths(&self.0, group_id) else { return };
        let Some(first) = paths.first() else { return };
        let root = Path::new(first);
        let n = match what {
            roadmap_run::Told::Understanding => timeline::notify_roadmap_understanding(root),
            roadmap_run::Told::Ready { features } => timeline::notify_roadmap_ready(root, features),
            roadmap_run::Told::Stopped { reason } => timeline::notify_roadmap_stopped(root, &reason),
            roadmap_run::Told::Tickets { features } => timeline::notify_roadmap_tickets(root, features),
        };
        let (title, body) = feedback_run::os_text(&n);
        tell(&self.0, group_id, &self.project_name(group_id), &project_repo_slugs(&paths), &title, &body, &n);
    }

    /// Also the end of a generation: the pipeline's release frees the registry and then says
    /// `changed`, so a project no longer claimed forgets its kept engines here (the claimed
    /// project's start says `changed` too, and keeps them).
    fn changed(&self, group_id: i64) {
        if self.0.state::<roadmap_run::Registry>().running() != Some(group_id) {
            self.0.state::<RoadmapEnginesState>().forget(group_id);
        }
        let _ = self.0.emit("roadmap-changed", serde_json::json!({ "group_id": group_id }));
    }

    fn progress(&self, group_id: i64, rows: &[roadmap_store::Row], lines: &[(usize, String)]) {
        let _ = self.0.emit("roadmap-progress", serde_json::json!({ "group_id": group_id, "rows": rows, "lines": lines }));
    }

    /// The body of the story `id` among the project's components' stories; `None` when no
    /// story has that id or the stories cannot be read.
    fn ticket_body(&self, group_id: i64, id: &str) -> Option<String> {
        let paths = group_paths(&self.0, group_id).ok()?;
        parse_component_stories(&paths).ok()?.into_iter().find(|s| s.frontmatter.id == id).map(|s| s.body)
    }

    fn writing_progress(&self, group_id: i64, rows: &[roadmap_store::Row], lines: &[(usize, String)]) {
        let _ = self
            .0
            .emit("roadmap-progress", serde_json::json!({ "group_id": group_id, "job": "tickets", "rows": rows, "lines": lines }));
    }

    fn now_ms(&self) -> u64 {
        incident::now_ms()
    }

    /// The project's counter (`reserve_ids`): `Db` only, briefly; never the roadmap edit lock,
    /// which a caller may hold.
    fn reserve(&self, group_id: i64, k: u32) -> Result<Vec<String>, String> {
        reserve_ids(&self.0, group_id, k)
    }
}

// ---- PR summaries ------------------------------------------------------------------

/// The PR summary run's child (one summary run at a time in the whole app), kept so a quit
/// kills it as it kills every other engine run. Its mutex is a leaf: held only to read or
/// change these two fields, never across a kill, a run or another lock.
#[derive(Default)]
struct SummarySlot(Mutex<SummarySlotState>);

#[derive(Default)]
struct SummarySlotState {
    kill: Option<engine::KillHandle>,
    quitting: bool,
}

static SUMMARY_SLOT: SummarySlot = SummarySlot(Mutex::new(SummarySlotState { kill: None, quitting: false }));

impl SummarySlot {
    fn state(&self) -> std::sync::MutexGuard<'_, SummarySlotState> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `Err` once Mezkaa is quitting: no summary run starts then.
    fn open(&self) -> Result<(), String> {
        if self.state().quitting {
            Err("Mezkaa is closing".into())
        } else {
            Ok(())
        }
    }

    /// The running child's handle; a child that appears after the quit is killed at once.
    fn set(&self, kill: engine::KillHandle) {
        let kill_now = {
            let mut s = self.state();
            if !s.quitting {
                s.kill = Some(kill.clone());
            }
            s.quitting
        };
        if kill_now {
            engine::kill_run(&kill);
        }
    }

    /// The run ended: its child is no longer the slot's.
    fn clear(&self) {
        self.state().kill = None;
    }

    /// Mezkaa quits: no summary run starts any more, and the running one's child is killed,
    /// after the lock is let go.
    fn quit(&self) {
        let kill = {
            let mut s = self.state();
            s.quitting = true;
            s.kill.take()
        };
        if let Some(k) = kill {
            engine::kill_run(&k);
        }
    }
}

/// A summary run's reply on a clean exit; else why not. A run that was stopped (only a quit
/// stops it), or ended any other way once Mezkaa is `closing`, is a quit (ruling R14: nothing is
/// stored and the PR is not edited); any other end is `summary_failure` of
/// `outcome::classify`'s outcome.
fn summary_reply(engine: &str, run: &engine::EngineRun, closing: bool) -> Result<String, pr_summary_run::RunError> {
    use pr_summary_run::RunError;
    match run.exit {
        engine::RunExit::Ok => Ok(run.output.clone()),
        engine::RunExit::Cancelled => Err(RunError::Quit("the summary run was stopped".into())),
        _ if closing => Err(RunError::Quit("Mezkaa is closing".into())),
        _ => {
            let spawn_failed = matches!(run.exit, engine::RunExit::SpawnFailed(_));
            Err(summary_failure(&outcome::classify(engine, &run.exit, &run.signals), spawn_failed))
        }
    }
}

/// A failed summary run's outcome as the job takes it (ruling R15): a rate limit, the network
/// or a sign-in is a blip (`Transient`: nothing stored, the body shown without its "Writing…"
/// line); a cancel is a quit; anything else is stored and shown by its kind alone
/// (`spawn_failed`: the run never started), with `label()` only as the local log's detail.
fn summary_failure(o: &outcome::WorkerOutcome, spawn_failed: bool) -> pr_summary_run::RunError {
    use outcome::WorkerOutcome as W;
    use pr_summary_run::{FailKind, RunError};
    let detail = delivery::one_line(&o.label());
    match o {
        W::RateLimited { .. } | W::Offline { .. } | W::AuthFailure { .. } => RunError::Transient(detail),
        W::Cancelled => RunError::Quit(detail),
        W::Timeout => RunError::Failed(FailKind::TimedOut, detail),
        W::Stalled { .. } => RunError::Failed(FailKind::Stalled, detail),
        _ if spawn_failed => RunError::Failed(FailKind::CouldNotStart, detail),
        _ => RunError::Failed(FailKind::Crashed, detail),
    }
}

/// The PRs of project `paths` the launch and Refresh pass may work on: each component's saved
/// records (`pulls::load_saved`) whose URL is a PR of that component's own `origin`
/// repository and whose state reads `OPEN` (`gh pr view`, a read). A record of another
/// repository is never read; a state that cannot be read leaves its PR out, logged.
fn summary_open_prs(group_id: i64, paths: &[String], gh: &dyn delivery::Gh) -> Vec<pr_summary_run::PrKey> {
    let mut out = Vec::new();
    for p in paths {
        for saved in pulls::load_saved(std::slice::from_ref(p)) {
            let Some(own) = saved.own_repo else { continue };
            let rec = &saved.record;
            if !rec.repo.eq_ignore_ascii_case(&own) || !delivery::is_project_pr_url(&rec.url, std::slice::from_ref(&own)) {
                continue;
            }
            match gh.run(&delivery::gh_state_argv(&rec.url, &own)) {
                Ok(state) if delivery::one_line(&state) == "OPEN" => {
                    out.push(pr_summary_run::PrKey { group_id, root: PathBuf::from(p), slug: saved.slug });
                }
                Ok(_) => {}
                Err(e) => eprintln!("[mezkaa] PR refresh: leaving out {}: gh pr view failed: {}", rec.url, delivery::one_line(&e)),
            }
        }
    }
    out
}

/// The summary job's key for a `pr_opened` of `feature` in `component` (a folder name, as
/// delivery names it) at `url`: the session's path of that name whose saved record for the
/// feature is that PR. `None` when there is none.
fn summary_key(group_id: i64, paths: &[String], component: &str, feature: &str, url: &str) -> Option<pr_summary_run::PrKey> {
    let slug = features::feature_slug(feature);
    paths
        .iter()
        .map(PathBuf::from)
        .filter(|root| root.file_name().is_some_and(|n| n.to_string_lossy() == component))
        .find(|root| delivery::load_pr_record(root, &slug).is_some_and(|r| r.url == url))
        .map(|root| pr_summary_run::PrKey { group_id, root, slug })
}

/// The Orchestrator over the signed-in engines `signed_in` (already only those the build roles
/// name), as the brief and the roadmap pick it (`engine_roles::resolve_orchestrator_munazir`);
/// `Err` when none is signed in.
fn orchestrator_over(
    global: &engine_roles::EngineRoles,
    project: &config::OrchestratorSettings,
    signed_in: &[String],
) -> Result<String, String> {
    let o = engine_roles::resolve_orchestrator_munazir(global, project, signed_in).orchestrator;
    if o.is_empty() {
        Err("No engine the Engine roles name is signed in. Sign in under Settings → General → Engine sign-in.".into())
    } else {
        Ok(o)
    }
}

/// The PR summary run's engine (ruling R14): the project's Orchestrator alone. The roadmap's
/// kept answer when there is one (as before, no probe); else a live sign-in check of only the
/// installed engines the build roles name (`installed_role_engines`, never Bahes's or Naqed's
/// layers), whose Orchestrator is kept per project (`SUMMARY_ORCHESTRATOR`) until a Settings
/// save forgets the roadmap's engines. Refused in the UI test copy. Takes `Db` briefly
/// (through `roadmap_roles`) and the leaf caches' mutexes, none across the probe.
fn summary_orchestrator(app: &tauri::AppHandle, group_id: i64) -> Result<String, String> {
    crate::uitest::refuse_run()?;
    if let Some(kept) = app.state::<RoadmapEnginesState>().kept(group_id) {
        return Ok(kept.orchestrator);
    }
    if let Some(o) = SUMMARY_ORCHESTRATOR.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&group_id) {
        return Ok(o.clone());
    }
    let (global, project, paths) = roadmap_roles(app, group_id)?;
    let candidates = installed_role_engines(&global, &project, &engine::available_engines());
    if candidates.is_empty() {
        return Err("None of the engines Settings → General → Engine roles names is installed.".into());
    }
    let env_pass = paths.first().map(|p| orchestrator::component_env_pass(Path::new(p))).unwrap_or_default();
    let probed: Vec<&str> = candidates.iter().map(String::as_str).collect();
    let signed_in: Vec<String> = engine::probe_engines_signals(&probed, &std::env::temp_dir(), &env_pass)
        .into_iter()
        .map(|(p, _)| p)
        .filter(|p| p.status == "ok")
        .map(|p| p.engine)
        .collect();
    let o = orchestrator_over(&global, &project, &signed_in)?;
    SUMMARY_ORCHESTRATOR.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(group_id, o.clone());
    Ok(o)
}

/// `summary_orchestrator`'s kept answers by project. A leaf: held only to read or change the
/// map. Cleared with the roadmap's kept engines (`RoadmapEnginesState::forget`).
static SUMMARY_ORCHESTRATOR: std::sync::LazyLock<Mutex<HashMap<i64, String>>> = std::sync::LazyLock::new(Default::default);

/// Answers every `gh` call with the UI test copy's refusal: no PR is read or edited there.
struct NoGithub;

impl delivery::Gh for NoGithub {
    fn run(&self, _args: &[String]) -> Result<String, String> {
        Err(crate::uitest::refuse_github().err().unwrap_or_else(|| "GitHub is switched off here.".into()))
    }
}

/// `pr_summary_run::SummaryDeps` for the app: its one production construction (the
/// `pr_opened` notice branch and the launch and Refresh thread). A method takes at most the
/// `Db` lock (through `group_paths` or the roadmap's engines) or the summary slot's, briefly,
/// and none across a run or a `gh` call.
struct AppSummary(tauri::AppHandle);

impl pr_summary_run::SummaryDeps for AppSummary {
    /// The project's Orchestrator engine alone (`summary_orchestrator`; refused in the UI test
    /// copy).
    fn orchestrator(&self, group_id: i64) -> Result<String, String> {
        summary_orchestrator(&self.0, group_id)
    }

    /// The closed read-only run (`roadmap_engine_run`: on Claude Read/Glob/Grep only, on Codex
    /// the guarded read-only run, on Antigravity the reader) in `<app data>/pr-summary/`,
    /// removed and made again first, never a checkout: everything it reads is in the prompt.
    /// Nothing in the UI test copy or once Mezkaa is quitting; the child is the summary slot's
    /// while it runs, so a quit kills it.
    fn run(&self, engine: &str, prompt: &str) -> Result<String, pr_summary_run::RunError> {
        // The UI test copy and a quit: nothing is stored and the PR is not touched.
        crate::uitest::refuse_run().map_err(pr_summary_run::RunError::Quit)?;
        SUMMARY_SLOT.open().map_err(pr_summary_run::RunError::Quit)?;
        // Before the run starts nothing is learned about the PR: every other refusal is a blip.
        let transient = pr_summary_run::RunError::Transient;
        let base = self.0.path().app_data_dir().map_err(|e| transient(format!("no app data folder: {e}")))?;
        let dir = base.join("pr-summary");
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(transient(format!("could not empty {}: {e}", dir.display()))),
        }
        std::fs::create_dir_all(&dir).map_err(|e| transient(format!("could not make {}: {e}", dir.display())))?;
        let limits = engine::RunLimits {
            timeout: std::time::Duration::from_secs(600),
            stall: Some(std::time::Duration::from_secs(180)),
        };
        let run = roadmap_engine_run(engine, &dir, prompt, limits, &mut |_: &str| {}, &mut |k: engine::KillHandle| SUMMARY_SLOT.set(k));
        SUMMARY_SLOT.clear();
        summary_reply(engine, &run, SUMMARY_SLOT.open().is_err())
    }

    /// The Pull requests screen's bounded `gh` (`pulls::TimedGh`, 15 seconds a call, so the
    /// pass never hangs); in the UI test copy one that refuses every call.
    fn gh(&self) -> &dyn delivery::Gh {
        if crate::uitest::refuse_github().is_err() {
            return &NoGithub;
        }
        &pulls::TimedGh
    }

    fn open_prs(&self, group_id: i64) -> Vec<pr_summary_run::PrKey> {
        match group_paths(&self.0, group_id) {
            Ok(paths) => summary_open_prs(group_id, &paths, self.gh()),
            Err(e) => {
                eprintln!("[mezkaa] PR refresh: the components of project {group_id}: {e}");
                Vec::new()
            }
        }
    }

    fn now_ms(&self) -> u64 {
        incident::now_ms()
    }

    /// The working line's "Writing PR descriptions (n of m)", for one drain of the queue. The
    /// text is built first and nothing is locked here; dropping the handle drops the guard.
    fn busy(&self) -> Box<dyn pr_summary_run::SummaryBusy> {
        let guard = busy(&self.0, busy::BusyKind::PrSummary, None);
        let set = guard.progress_handle();
        Box::new(AppSummaryBusy { set, _guard: guard })
    }
}

/// A drain's entry on the working line; the guard goes when the handle does.
struct AppSummaryBusy {
    set: std::sync::Arc<dyn Fn(u32, u32) + Send + Sync>,
    _guard: busy::BusyGuard,
}

impl pr_summary_run::SummaryBusy for AppSummaryBusy {
    fn set(&self, done: u32, total: u32) {
        (self.set)(done, total);
    }
}

/// The launch and Refresh pass over projects `ids` (`pr_summary_run::refresh_project`, which
/// may run queued summary runs on its calling thread, up to 600 s each) on a thread of its
/// own, never the window's, the launch's or a run's. Only the user's Refresh
/// (`retry_failed`) runs a stored failure again (ruling R16).
fn refresh_summaries_later(app: &tauri::AppHandle, ids: Vec<i64>, retry_failed: bool) {
    let app = app.clone();
    let spawned = std::thread::Builder::new().name("mezkaa-pr-refresh".into()).spawn(move || {
        let d = AppSummary(app);
        for id in ids {
            pr_summary_run::refresh_project(&d, id, retry_failed);
        }
    });
    if let Err(e) = spawned {
        eprintln!("[mezkaa] PR refresh: could not start its thread: {e}");
    }
}

/// The project's store folder (`RoadmapDeps::store_dir`); `Err` in words when it does not resolve.
fn roadmap_dir(d: &dyn roadmap_run::RoadmapDeps, group_id: i64) -> Result<PathBuf, String> {
    d.store_dir(group_id)
}

/// `store_dir`'s refusal for a project with no component.
const NO_COMPONENT_FOLDER: &str = "This project has no component folder.";

/// The roadmap store folder of a project whose components' roots are `roots`, in order: the
/// first root's `.mezkaa/roadmap/` (`roadmap_store::project_dir`), after the local exclude
/// `.mezkaa/roadmap/` is written (once; never `.gitignore`). Refused in words with no root, a
/// first root that is not a folder, or while the one-time move into the folder is unfinished
/// (`roadmap_store::MOVING` is there; its text, or "it was cut off" when it holds none, is the
/// reason), and while the project's key rename is pending (`keys_pending_at`: every roadmap
/// command and job reaches the store through here; the Roadmap screen's read uses
/// `read_store_dir`). Creates nothing but the exclude line.
fn resolve_store_dir(roots: &[PathBuf]) -> Result<PathBuf, String> {
    let first = roots.first().map(|r| r.to_string_lossy().into_owned());
    keys_pending_at(first.as_deref())?;
    read_store_dir(roots)
}

/// `resolve_store_dir` without the key rename's guard: for reading what is on disk.
fn read_store_dir(roots: &[PathBuf]) -> Result<PathBuf, String> {
    let root = roots.first().ok_or_else(|| NO_COMPONENT_FOLDER.to_string())?;
    if !root.is_dir() {
        return Err(format!("The project's first component folder is missing: {}", root.display()));
    }
    git::exclude_locally(root, ".mezkaa/roadmap/");
    let dir = roadmap_store::project_dir(root);
    let moving = dir.join(roadmap_store::MOVING);
    if moving.symlink_metadata().is_ok() {
        let text = std::fs::read_to_string(&moving).unwrap_or_default();
        let reason = match text.trim() {
            "" => "it was cut off",
            t => t,
        };
        return Err(format!("The roadmap could not be moved into the project: {reason}. Restart Mezkaa to try again."));
    }
    Ok(dir)
}

/// The UI test copy's seeded roadmap (the seed file of the first component's `.mezkaa` folder, see `uitest.rs`)
/// loaded into the project's own store folder when its text changed (`uitest::apply_roadmap_seed`).
/// Called first by every roadmap command that does not refuse; a normal build has no body.
#[cfg(feature = "uitest")]
fn roadmap_seed(app: &tauri::AppHandle, group_id: i64) {
    use roadmap_run::RoadmapDeps;
    let d = roadmap_deps(app);
    let Some(comp) = d.components(group_id).ok().and_then(|c| c.into_iter().next()) else { return };
    // A store folder that does not resolve gets no seed.
    let Ok(dir) = d.store_dir(group_id) else { return };
    let _edits = roadmap_edit_lock(app);
    if let Err(e) = uitest::apply_roadmap_seed(uitest::seeded_roadmap(&comp.root).as_deref(), &dir) {
        eprintln!("[mezkaa] roadmap seed: {e}");
    }
}
#[cfg(not(feature = "uitest"))]
fn roadmap_seed(_app: &tauri::AppHandle, _group_id: i64) {}

/// One change of the roadmap by the user: refused while the generation runs, and under the
/// edit lock the check, the load, `apply` (pure) and the save; the event after the lock.
fn roadmap_edit(
    app: &tauri::AppHandle,
    group_id: i64,
    apply: impl FnOnce(&mut roadmap_features::Roadmap) -> Result<(), String>,
) -> Result<roadmap_features::Roadmap, String> {
    roadmap_seed(app, group_id);
    let d = roadmap_deps(app);
    let dir = roadmap_dir(&*d, group_id)?;
    let r = {
        let _edits = roadmap_edit_lock(app);
        let job = roadmap_job_of(app, group_id);
        roadmap_may_edit(job, &roadmap_store::load_generation(&dir)?.status)?;
        let mut r = roadmap_store::load_roadmap(&dir)?;
        apply(&mut r)?;
        roadmap_store::save_roadmap(&dir, &r)?;
        r
    };
    d.changed(group_id);
    Ok(r)
}

/// A fresh sign-in check of the project's engines (never a kept answer): an `Ok` is kept for
/// the generation that follows, an `Err` is returned and kept nowhere.
fn resolve_roadmap_engines(app: &tauri::AppHandle, group_id: i64) -> Result<(), String> {
    let r = roadmap_engines_signed_in(app, group_id);
    let kept = app.state::<RoadmapEnginesState>();
    kept.forget(group_id);
    kept.keep(group_id, r.clone());
    r.map(drop)
}

/// A roadmap job's line, named by its project (read before the tracker is asked).
fn roadmap_busy(app: &tauri::AppHandle, kind: busy::BusyKind, group_id: i64) -> busy::BusyGuard {
    let name = roadmap_run::RoadmapDeps::project_name(&*roadmap_deps(app), group_id);
    busy(app, kind, busy_name(&name))
}

/// The lenses by their keys; an unknown key is refused.
fn roadmap_lenses(keys: &[String]) -> Result<Vec<roadmap::Lens>, String> {
    keys.iter().map(|k| roadmap::Lens::from_key(k).ok_or_else(|| format!("Unknown lens: {k}"))).collect()
}

/// The Roadmap screen of a project (spec §10). Starts nothing and writes nothing in a normal
/// build (the UI test copy's seed writes the project's store folder): a store file that cannot
/// be read is `store_error`, and "Start over" stays possible.
#[tauri::command]
fn roadmap_get(group_id: i64, app: tauri::AppHandle) -> Result<RoadmapView, String> {
    roadmap_seed(&app, group_id);
    let d = roadmap_deps(&app);
    let reg = app.state::<roadmap_run::Registry>();
    let base = d.base_dir();
    // What is on disk shows while a key rename is pending (project keys spec §4.4); the guard's
    // text is the screen's refusal, and every command refuses with it.
    let keys = keys_pending(&app, group_id).err();
    let read_dir = d.components(group_id).and_then(|c| read_store_dir(&c.into_iter().map(|c| c.root).collect::<Vec<_>>()));
    let loaded = read_dir.and_then(|dir| {
        roadmap_store::load_generation(&dir).and_then(|g| {
            roadmap_store::load_studies(&dir)?;
            let w = roadmap_store::load_writing(&dir)?;
            Ok((g, roadmap_store::load_roadmap(&dir)?, w))
        })
    });
    let (roadmap, generation, writing, store_error) = match loaded {
        Ok((g, r, w)) => (shown_roadmap(r), g, w, None),
        Err(e) => (None, roadmap_store::Generation::default(), roadmap_store::Writing::default(), Some(e)),
    };
    // A Board that cannot be read shows no tickets: the features then read as not on the Board.
    let board = group_paths(&app, group_id)
        .and_then(|p| parse_component_stories(&p))
        .map(|all| all.iter().map(board_ticket).collect())
        .unwrap_or_default();
    let comps = d.components(group_id);
    let engines = roadmap_view_engines(&app, group_id);
    let facts = StartFacts {
        base_known: !base.as_os_str().is_empty(),
        gone: comps.as_ref().ok().and_then(|c| c.iter().find(|c| !c.root.exists()).cloned()),
        no_code_no_idea: comps.as_ref().is_ok_and(|c| !c.is_empty() && roadmap_run::no_code_no_idea(&*d, c)),
        comps,
        can_study: engines.as_ref().is_ok_and(|e| d.can_study(&e.bahes).is_ok()),
        engines: engines.clone(),
        store_error: store_error.clone(),
        busy: reg.refusal(),
    };
    let roadmap_run::RoadmapEngines { bahes, naqed, orchestrator, munazir } = engines.unwrap_or_default();
    Ok(RoadmapView {
        roadmap,
        generation,
        lines: reg.lines(group_id),
        blocked: keys.or_else(|| start_blocked(&facts)),
        bahes: engine_label(&bahes),
        naqed: engine_label(&naqed),
        orchestrator: engine_label(&orchestrator),
        munazir: engine_label(&munazir),
        store_error,
        writing,
        board,
    })
}

/// "Generate roadmap" and "Generate again" (spec §6.1); `research` is the rival research switch
/// (rival research spec §6.1). Off the main thread: the engines'
/// sign-in check starts their probes, before the edit lock; the start under it is quick.
#[tauri::command]
async fn roadmap_generate(group_id: i64, direction: String, lenses: Vec<String>, research: bool, app: tauri::AppHandle) -> Result<(), String> {
    crate::uitest::refuse_run()?;
    let lenses = roadmap_lenses(&lenses)?;
    let busy_guard = roadmap_busy(&app, busy::BusyKind::Roadmap, group_id);
    tauri::async_runtime::spawn_blocking(move || {
        let d = roadmap_deps(&app);
        let reg = app.state::<roadmap_run::Registry>().inner().clone();
        // The cheap refusals come first (a claim held; no lens: `start` refuses it before it
        // asks for the engines). Then a fresh probe, kept for `start` and the pipeline.
        if let Some(busy) = reg.refusal() {
            return Err(busy);
        }
        if !lenses.is_empty() {
            resolve_roadmap_engines(&app, group_id)?;
        }
        let (keep, back) = roadmap_run::hand_back(busy_guard);
        let started = {
            let _edits = roadmap_edit_lock(&app);
            let started = roadmap_run::start(d, reg.clone(), group_id, direction, lenses, research, keep);
            if started.is_err() {
                forget_engines_unless_running(&app, &reg, group_id);
            }
            started
        };
        // After the edit lock: a refused start's guard came back and drops here (spec §4.1).
        drop(back);
        started
    })
    .await
    .map_err(|e| format!("Generate failed: {e}"))?
}

/// "Continue" (spec §6.6): at the first stop, and after a stop. Off the main thread like
/// Generate: the engines' sign-in check starts their probes, before the edit lock.
#[tauri::command]
async fn roadmap_continue(group_id: i64, app: tauri::AppHandle) -> Result<(), String> {
    crate::uitest::refuse_run()?;
    let busy_guard = roadmap_busy(&app, busy::BusyKind::Roadmap, group_id);
    tauri::async_runtime::spawn_blocking(move || {
        let d = roadmap_deps(&app);
        let reg = app.state::<roadmap_run::Registry>().inner().clone();
        if let Some(busy) = reg.refusal() {
            return Err(busy);
        }
        // Nothing to continue is refused before the probe (a read only; `resume` checks again).
        let stored = roadmap_dir(&*d, group_id).and_then(|dir| roadmap_store::load_generation(&dir));
        if let Ok(g) = stored {
            if matches!(g.status, roadmap_store::Status::None | roadmap_store::Status::Done) {
                return Err(roadmap_run::NOTHING_TO_CONTINUE.into());
            }
        }
        resolve_roadmap_engines(&app, group_id)?;
        let (keep, back) = roadmap_run::hand_back(busy_guard);
        let resumed = {
            let _edits = roadmap_edit_lock(&app);
            let resumed = roadmap_run::resume(d, reg.clone(), group_id, keep);
            if resumed.is_err() {
                forget_engines_unless_running(&app, &reg, group_id);
            }
            resumed
        };
        // After the edit lock: a refused Continue's guard came back and drops here (spec §4.1).
        drop(back);
        resumed
    })
    .await
    .map_err(|e| format!("Continue failed: {e}"))?
}

/// "Write tickets for N kept" (`Ask::Kept`).
#[tauri::command]
async fn roadmap_write_tickets(group_id: i64, app: tauri::AppHandle) -> Result<(), String> {
    crate::uitest::refuse_run()?;
    let busy_guard = roadmap_busy(&app, busy::BusyKind::Tickets, group_id);
    tauri::async_runtime::spawn_blocking(move || roadmap_write_start(&app, group_id, roadmap_write::Ask::Kept, busy_guard))
        .await
        .map_err(|e| format!("Writing tickets failed: {e}"))?
}

/// "Write again" for one feature, with the user's note to the writer.
#[tauri::command]
async fn roadmap_write_again(group_id: i64, feature: String, note: String, app: tauri::AppHandle) -> Result<(), String> {
    crate::uitest::refuse_run()?;
    let busy_guard = roadmap_busy(&app, busy::BusyKind::Tickets, group_id);
    tauri::async_runtime::spawn_blocking(move || roadmap_write_start(&app, group_id, roadmap_write::Ask::Again { feature, note }, busy_guard))
        .await
        .map_err(|e| format!("Writing tickets failed: {e}"))?
}

/// The start of a ticket writing, off the main thread like Generate: the cheap refusal, then
/// the fresh engine probe, then under the edit lock `roadmap_write::write` (its checks and its
/// claim), so no edit interleaves with the claim. The job's thread holds `busy_guard`; a
/// refusal drops it here, after the edit lock (`roadmap_run::hand_back`, spec §4.1).
fn roadmap_write_start(app: &tauri::AppHandle, group_id: i64, ask: roadmap_write::Ask, busy_guard: busy::BusyGuard) -> Result<(), String> {
    let d = roadmap_deps(app);
    let reg = app.state::<roadmap_run::Registry>().inner().clone();
    if let Some(busy) = reg.refusal() {
        return Err(busy);
    }
    resolve_roadmap_engines(app, group_id)?;
    let progress = busy_guard.progress_handle();
    let (keep, back) = roadmap_run::hand_back(busy_guard);
    let started = {
        let _edits = roadmap_edit_lock(app);
        let started = roadmap_write::write(d, reg.clone(), group_id, ask, keep, progress);
        if started.is_err() {
            forget_engines_unless_running(app, &reg, group_id);
        }
        started
    };
    drop(back);
    started
}

/// A refused start forgets the project's kept engines, unless the registry shows the project
/// running: a second click that lost the race must not drop the first one's entry.
fn forget_engines_unless_running(app: &tauri::AppHandle, reg: &roadmap_run::Registry, group_id: i64) {
    if reg.running() != Some(group_id) {
        app.state::<RoadmapEnginesState>().forget(group_id);
    }
}

/// A Settings save (the global Engine roles or a project's config) may change any roadmap
/// engine, so every project's kept engines are forgotten and the Roadmap view resolves them
/// again; the running job's project keeps the engines it started with.
fn forget_roadmap_engines_after_save(app: &tauri::AppHandle) {
    let reg = app.state::<roadmap_run::Registry>();
    for id in all_project_ids(app) {
        forget_engines_unless_running(app, &reg, id);
    }
}

/// "Stop": every process of the project's running generation ends; its thread stores the stop.
#[tauri::command]
fn roadmap_stop(group_id: i64, app: tauri::AppHandle) -> Result<(), String> {
    roadmap_seed(&app, group_id);
    let d = roadmap_deps(&app);
    roadmap_run::stop(&*d, app.state::<roadmap_run::Registry>().inner(), group_id);
    Ok(())
}

/// "Start over" (spec §6.6): refused while the project's generation or ticket writing runs; a store file that
/// cannot be read is set aside (`<name>.unreadable`, or `.unreadable.<n>` beside an earlier
/// one), then the generation is forgotten.
#[tauri::command]
fn roadmap_start_over(group_id: i64, app: tauri::AppHandle) -> Result<(), String> {
    roadmap_seed(&app, group_id);
    let d = roadmap_deps(&app);
    {
        let _edits = roadmap_edit_lock(&app);
        let reg = app.state::<roadmap_run::Registry>();
        // The project's generation (`STOP_FIRST`) or its ticket writing, which reads the studies.
        if let Some(why) = roadmap_run::start_over_refusal(reg.inner(), group_id) {
            return Err(why);
        }
        let set = roadmap_store::set_aside_unreadable(&roadmap_dir(&*d, group_id)?)?;
        if !set.is_empty() {
            eprintln!("[mezkaa] roadmap {group_id}: set aside {}", set.join(", "));
        }
        roadmap_run::start_over(&*d, reg.inner(), group_id)?;
    }
    d.changed(group_id);
    Ok(())
}

/// A change of the understanding (spec §6.5, §10.3).
#[tauri::command]
fn roadmap_edit_understanding(group_id: i64, edit: roadmap::UnderstandingEdit, app: tauri::AppHandle) -> Result<roadmap::Understanding, String> {
    let r = roadmap_edit(&app, group_id, |r| match r.understanding.as_mut() {
        Some(u) => roadmap::apply_edit(u, edit),
        None => Err(NO_UNDERSTANDING.into()),
    })?;
    r.understanding.ok_or_else(|| NO_UNDERSTANDING.to_string())
}

/// Keep, Drop, or back to undecided (spec §10.4).
#[tauri::command]
fn roadmap_decide(group_id: i64, feature: String, decision: roadmap_features::Decision, app: tauri::AppHandle) -> Result<roadmap_features::Roadmap, String> {
    roadmap_edit(&app, group_id, |r| roadmap_features::decide(r, &feature, decision))
}

#[tauri::command]
fn roadmap_edit_feature(group_id: i64, feature: String, edit: roadmap_features::FeatureEdit, app: tauri::AppHandle) -> Result<roadmap_features::Roadmap, String> {
    roadmap_edit(&app, group_id, |r| roadmap_features::edit(r, &feature, edit))
}

/// "Add feature": the user's own, kept, with the project counter's next id (taken under the
/// edit lock, after the title passed, before the save).
#[tauri::command]
fn roadmap_add_feature(group_id: i64, title: String, what: String, app: tauri::AppHandle) -> Result<roadmap_features::Roadmap, String> {
    let mut next_id = || reserve_id(&app, group_id);
    roadmap_edit(&app, group_id, |r| roadmap_features::add_by_hand(r, &title, &what, &mut next_id).map(drop))
}

/// "Add as feature" on an unused finding, with the project counter's next id.
#[tauri::command]
fn roadmap_add_from_finding(group_id: i64, finding: String, app: tauri::AppHandle) -> Result<roadmap_features::Roadmap, String> {
    let mut next_id = || reserve_id(&app, group_id);
    roadmap_edit(&app, group_id, |r| roadmap_features::add_from_finding(r, &finding, &mut next_id).map(drop))
}

/// A change of one ticket draft (spec §8.4).
#[tauri::command]
fn roadmap_edit_ticket(
    group_id: i64,
    feature: String,
    key: String,
    edit: roadmap_features::TicketEdit,
    app: tauri::AppHandle,
) -> Result<roadmap_features::Roadmap, String> {
    roadmap_edit(&app, group_id, |r| roadmap_features::edit_ticket(r, &feature, &key, edit))
}

/// Deletes one ticket draft.
#[tauri::command]
fn roadmap_delete_ticket(group_id: i64, feature: String, key: String, app: tauri::AppHandle) -> Result<roadmap_features::Roadmap, String> {
    roadmap_edit(&app, group_id, |r| roadmap_features::delete_ticket(r, &feature, &key))
}

/// One feature's approval, under the edit lock the caller holds: the Board read fresh (an
/// earlier approval wrote files), each id from the project's counter (`reserve_id`: `Db`
/// only inside that call, the edit lock then `Db`) and the roadmap saved after each file.
fn roadmap_approve_locked(
    app: &tauri::AppHandle,
    d: &dyn roadmap_run::RoadmapDeps,
    dir: &Path,
    group_id: i64,
    r: &mut roadmap_features::Roadmap,
    feature: &str,
) -> Result<roadmap_approve::Approved, String> {
    let paths = group_paths(app, group_id)?;
    let comps = d.components(group_id)?;
    let stories = parse_component_stories(&paths)?;
    let exists = |p: &Path| d.exists(p);
    let slug_taken = |root: &Path, slug: &str| d.slug_taken(root, slug);
    let board = roadmap_approve::Board { comps: &comps, paths: &paths, stories: &stories, exists: &exists, slug_taken: &slug_taken };
    let mut next_id = || reserve_id(app, group_id);
    let mut save = |r: &roadmap_features::Roadmap| roadmap_store::save_roadmap(dir, r);
    roadmap_approve::approve(r, feature, &board, &mut next_id, &mut save)
}

/// The Board's refresh (the UI reloads its columns) and the roadmap's.
fn roadmap_approval_told(app: &tauri::AppHandle, d: &dyn roadmap_run::RoadmapDeps, group_id: i64) {
    d.changed(group_id);
    let _ = app.emit("board-changed", serde_json::json!({ "group_id": group_id }));
}

/// "Approve" on a feature (spec §8.4): its drafts go to the Board's Ready column. Refused while
/// the project's generation or ticket writing is claimed. An `Approved` with `failed` set is
/// still an `Ok`: the screen shows it as an error.
#[tauri::command]
fn roadmap_approve(group_id: i64, feature: String, app: tauri::AppHandle) -> Result<roadmap_approve::Approved, String> {
    roadmap_seed(&app, group_id);
    let d = roadmap_deps(&app);
    let dir = roadmap_dir(&*d, group_id)?;
    let done = {
        let _edits = roadmap_edit_lock(&app);
        let job = roadmap_job_of(&app, group_id);
        roadmap_may_edit(job, &roadmap_store::load_generation(&dir)?.status)?;
        let mut r = roadmap_store::load_roadmap(&dir)?;
        roadmap_approve_locked(&app, &*d, &dir, group_id, &mut r, &feature)
    };
    roadmap_approval_told(&app, &*d, group_id);
    done
}

/// Dismiss on the "Ticket writing stopped" banner. Starts nothing: under the edit lock (a
/// writing's claim is made under it) the project's claim is checked and the store changed;
/// the event after the lock.
#[tauri::command]
fn roadmap_writing_dismiss(group_id: i64, app: tauri::AppHandle) -> Result<(), String> {
    roadmap_seed(&app, group_id);
    let d = roadmap_deps(&app);
    let dir = roadmap_dir(&*d, group_id)?;
    {
        let _edits = roadmap_edit_lock(&app);
        let job = roadmap_job_of(&app, group_id);
        roadmap_dismiss_writing(&dir, job)?;
    };
    d.changed(group_id);
    Ok(())
}

/// "Approve all written": every approvable feature in roadmap order; one refusal does not stop
/// the others, and each reads the Board afresh.
#[tauri::command]
fn roadmap_approve_all(group_id: i64, app: tauri::AppHandle) -> Result<Vec<Result<roadmap_approve::Approved, String>>, String> {
    roadmap_seed(&app, group_id);
    let d = roadmap_deps(&app);
    let dir = roadmap_dir(&*d, group_id)?;
    let done = {
        let _edits = roadmap_edit_lock(&app);
        let job = roadmap_job_of(&app, group_id);
        roadmap_may_edit(job, &roadmap_store::load_generation(&dir)?.status)?;
        let mut r = roadmap_store::load_roadmap(&dir)?;
        let mut all = Vec::new();
        for feature in roadmap_features::approvable(&r) {
            all.push(roadmap_approve_locked(&app, &*d, &dir, group_id, &mut r, &feature));
        }
        all
    };
    roadmap_approval_told(&app, &*d, group_id);
    Ok(done)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Before any thread starts: an app opened from Finder has a bare PATH (`tools::adopt_login_path`).
    tools::adopt_login_path();
    let context = tauri::generate_context!();
    // A build carrying the driver (the UI test copy, the demo copy) never opens
    // the real app's data: it runs only under its own identifier (`.uitest`,
    // `.demo`), whichever way that was set. Checked before any plugin
    // registers, since the driver starts its server in its own setup.
    #[cfg(feature = "webdriver")]
    if !uitest::identifier_ok(&context.config().identifier) {
        eprintln!("[mezkaa] this build must run under an identifier ending in {}", uitest::expected_suffix());
        std::process::exit(2);
    }
    let builder = tauri::Builder::default();
    // The driver of the UI test copy (`/verify-ui`, spec §6.6) and the demo
    // copy, first of the plugins.
    #[cfg(feature = "webdriver")]
    let builder = builder.plugin(tauri_plugin_webdriver::init());
    builder
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        // The update check and install (`updater.rs`); the window gets no permission for
        // the plugin's own commands, only `update_status` and `update_install`.
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            // Open the registry DB in the app-data dir. If that fails (rare:
            // unwritable data dir), fall back to an in-memory DB so the app
            // still runs and on-file config editing keeps working — the
            // registry is just non-persistent for that session.
            let conn = (|| -> Result<Connection, String> {
                let dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
                std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                db::open(&dir.join(db::DB_FILE))
            })()
            .unwrap_or_else(|e| {
                eprintln!("[mezkaa] DB unavailable, using in-memory registry: {e}");
                let c = Connection::open_in_memory().expect("in-memory db");
                db::migrate(&c).expect("migrate in-memory db");
                c
            });
            // A reply still `streaming` was cut off when the app last closed.
            if let Err(e) = chat_store::fail_interrupted(&conn) {
                eprintln!("[mezkaa] could not mark interrupted chat replies: {e}");
            }
            app.manage(Db(Mutex::new(conn)));
            // Where Antigravity's safety check keeps its outcome; until set, no `agy` prompt runs.
            // The same app data holds the empty folder every plain `agy` command starts in.
            match app.path().app_data_dir() {
                Ok(dir) => {
                    engine::init_agy_plain_dir(&dir);
                    agy_selftest::init(dir.join("agy_fence.json"))
                }
                Err(e) => eprintln!("[mezkaa] no app data dir: Antigravity cannot run ({e})"),
            }
            let busy_app = app.handle().clone();
            app.manage(std::sync::Arc::new(busy::Busy::new(Box::new(move |l| {
                let _ = busy_app.emit("busy-changed", l);
            }))));
            app.manage(runtime::RunRegistry::new());
            app.manage(chat_turn::ChatRuns::default());
            app.manage(import_registry::ImportRegistry::new());
            app.manage(OrchState::default());
            app.manage(SessionCancel::default());
            app.manage(BriefRuns::default());
            app.manage(orchestrator::LoginOkQueue::default());
            app.manage(BlockingState(std::sync::Mutex::new(None)));
            app.manage(telegram_run::TgState::new());
            app.manage(awake::Awake::default());
            app.manage(answer_run::Desk::default());
            app.manage(roadmap_run::Registry::default());
            app.manage(RoadmapEdits::default());
            app.manage(RoadmapEnginesState::default());
            // Each project's old roadmap folder moves into its first component before any
            // roadmap job is looked at (spec §4.3).
            move_roadmaps_at_launch(app.handle());
            // Then each project's tickets and features switch to its key (project keys spec §4.4),
            // before every other `at_launch`, thread or timeline handle below reads an id.
            rekey_at_launch(app.handle());
            // A feedback round left waiting when Mezkaa quit does not start by
            // itself (spec §13 call 4): it is "not started" before any thread
            // below can start a run. Staged screenshots a day old go.
            feedback_run::at_launch(&AppFeedback(app.handle().clone()));
            // The open PRs' descriptions (missing or failed summaries, old records, changed
            // merge orders), on a thread of its own: it may run summary runs.
            refresh_summaries_later(app.handle(), all_project_ids(app.handle()), false);
            // A roadmap generation the store shows as running was cut off when Mezkaa last
            // closed: it is stopped before any command can arrive (spec §6.6).
            roadmap_run::at_launch(&AppRoadmap(app.handle().clone()), &all_project_ids(app.handle()));
            // A ticket writing the store shows as running is stopped the same way.
            roadmap_write::at_launch(&*roadmap_deps(app.handle()), &all_project_ids(app.handle()));
            // After `Db` is managed: it reads the stored pairing.
            telegram_run::start_at_launch(app.handle());
            // After the Telegram threads: the answers left waiting when Mezkaa
            // last quit, on a thread of its own.
            let app_pump = app.handle().clone();
            std::thread::spawn(move || pump_at_launch(&app_pump));
            // The PRs' comments, in the background, on a thread of its own
            // (never joined; it holds no lock while it sleeps or reads).
            let app_feedback = app.handle().clone();
            std::thread::spawn(move || {
                feedback_run::run_checker(
                    &AppFeedback(app_feedback),
                    &feedback_run::GATE,
                    &|secs| std::thread::sleep(std::time::Duration::from_secs(secs)),
                    &|| false,
                )
            });
            // The update check, 10 s after launch and then daily, on a thread of its own;
            // none in a test build, and in a debug build only with `MEZKAA_UPDATE_FEED`.
            app.manage(updater::Updater::default());
            updater::spawn_checker(app.handle());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            agy_fence_state,
            agy_fence_check,
            engine_models,
            design_servers_get,
            design_servers_set_tick,
            design_servers_refresh,
            busy_list,
            preflight,
            install_tool,
            stories::parse_stories,
            scaffold_story,
            next_ticket_id,
            suggest_checks,
            read_project_config,
            save_project_config,
            board_view,
            component_board,
            board_reorder_columns,
            get_app_state,
            set_app_state,
            save_integration_credentials,
            integration_status,
            clear_integration_credentials,
            save_test_account,
            test_account_status,
            qc_verify,
            nav_prewarm,
            inspect_component_folder,
            create_project_group,
            list_project_groups,
            get_project_group,
            remove_project_group,
            get_role_pipeline,
            set_role_pipeline,
            get_engine_roles,
            set_engine_roles,
            get_limits,
            set_limits,
            read_component_brief,
            init_component_brief,
            read_story_decisions,
            available_engines,
            probe_engine_auth,
            get_engine_health,
            start_agent_run,
            cancel_agent_run,
            propose_feature_groups,
            approve_run,
            play_run,
            start_orchestration,
            read_timeline,
            read_report,
            list_timeline_sessions,
            list_runs,
            list_notices,
            list_pulls,
            pull_states,
            list_feedback,
            feedback_refresh,
            feedback_add_point,
            feedback_edit_point,
            feedback_delete_point,
            feedback_tick,
            feedback_ignore,
            feedback_stage_shot_path,
            feedback_stage_shot_bytes,
            feedback_send,
            feedback_start_now,
            mark_notifications_read,
            dismiss_needs,
            reconcile_after_restart,
            stop_orchestration,
            move_story,
            story_set_design_links,
            get_orchestration_state,
            get_blocking_issues,
            recheck_devices,
            trello::trello_connect,
            trello::trello_status,
            trello::trello_disconnect,
            trello::trello_boards,
            trello::trello_lists,
            trello::trello_import,
            cancel_trello_import,
            get_import_status,
            chat_list,
            chat_create,
            chat_rename,
            chat_archive,
            chat_delete,
            chat_messages,
            chat_send,
            chat_retry,
            chat_cancel,
            chat_undo,
            chat_web_lookup,
            idea_get,
            idea_not_yet,
            idea_save,
            telegram_state,
            telegram_connect,
            telegram_new_link,
            telegram_disconnect,
            telegram_set_alerts,
            telegram_test,
            get_keep_awake,
            set_keep_awake,
            telegram_inert_check,
            answer_notice,
            start_again,
            roadmap_get,
            roadmap_generate,
            roadmap_continue,
            roadmap_stop,
            roadmap_start_over,
            roadmap_edit_understanding,
            roadmap_decide,
            roadmap_edit_feature,
            roadmap_add_feature,
            roadmap_add_from_finding,
            roadmap_write_tickets,
            roadmap_write_again,
            roadmap_edit_ticket,
            roadmap_delete_ticket,
            roadmap_approve,
            roadmap_approve_all,
            roadmap_writing_dismiss,
            updater::update_status,
            updater::update_install
        ])
        .build(context)
        .expect("error while building tauri application")
        .run(|app, event| {
            if let tauri::RunEvent::ExitRequested { .. } = event {
                // Quitting on purpose counts as Stop: no auto-resume.
                if let Some(dir) = marker_dir(app) {
                    incident::end_session_cleanup(&dir);
                }
                let reg = app.state::<runtime::RunRegistry>();
                // The runs, the chat turns and the roadmap job are stopped together: each
                // `agy` run among them may wait out its TERM grace (`engine::AGY_TERM_GRACE`,
                // 5 s), so the quit waits one grace at most, not one per kind or per run.
                std::thread::scope(|s| {
                    s.spawn(|| reg.cancel_all());
                    // Chat turns' engine children too.
                    s.spawn(|| app.state::<chat_turn::ChatRuns>().cancel_all());
                    // And a roadmap generation's, marked closed, not stopped by the user: its
                    // thread stores "Mezkaa was closed" and tells nothing (the launch pass
                    // stores the same, if its own thread has not).
                    s.spawn(|| {
                        app.state::<roadmap_run::Registry>().stop_for_quit();
                    });
                    // And the PR summary run's, if one runs; none starts after this.
                    s.spawn(|| SUMMARY_SLOT.quit());
                    // Force-kill any in-flight Trello import's engine child too, so it
                    // isn't orphaned (and left burning API quota) after the app quits.
                    s.spawn(|| {
                        let ir = app.state::<import_registry::ImportRegistry>();
                        if let Some(snap) = ir.snapshot() {
                            ir.cancel(&snap.import_id);
                        }
                    });
                });
                // Telegram's threads end at their next check; the queue goes.
                telegram_run::quit(app);
                app.state::<awake::Awake>().set(false);
                let git = git::RealGit;
                for (root, wt) in reg.worktrees() {
                    let _ = git.remove_worktree(Path::new(&root), Path::new(&wt));
                    let _ = std::fs::remove_dir_all(&wt);
                }
            }
        });
}

#[cfg(test)]
mod tests {
    /// The update gate's reader sees each kind of work, and an idle app as idle.
    #[test]
    fn activity_of_reads_each_kind_of_work() {
        use super::{activity_of, busy, chat_turn, roadmap_run, runtime, update_gate, OrchState};
        let tracker = std::sync::Arc::new(busy::Busy::new(Box::new(|_| {})));
        let orch = OrchState::default();
        let runs = runtime::RunRegistry::new();
        let roadmap = roadmap_run::Registry::default();
        let chats = chat_turn::ChatRuns::default();
        let read = || activity_of(&tracker, &orch, &runs, &roadmap, &chats);
        assert_eq!(read(), update_gate::Activity::default());
        assert_eq!(update_gate::waiting_reason(&read()), None);

        let guard = tracker.start(busy::BusyKind::Chat, "t".into());
        orch.0.lock().unwrap().mode = "running".into();
        runs.reserve("s.md").unwrap();
        roadmap.claim(7, "Tidepool").unwrap();
        chats.begin(3, 9).unwrap();
        assert_eq!(
            read(),
            update_gate::Activity { busy_jobs: 1, session_active: true, build_runs: 1, roadmap_job: true, chat_turns: 1 }
        );

        drop(guard);
        orch.0.lock().unwrap().mode = "stopped".into();
        chats.end(3);
        roadmap.release(7);
        assert_eq!(read(), update_gate::Activity { build_runs: 1, ..Default::default() });
    }

    /// `activity_of` takes no lock itself and holds no guard across a read, so it
    /// never holds two locks at once (lock order: `Awake`, `OrchState`, `Db`).
    #[test]
    fn activity_of_holds_no_two_locks_at_once() {
        let src = include_str!("lib.rs");
        let f = &src[src.find("fn activity_of(").unwrap()..];
        let f = &f[..f.find("\n}\n").unwrap()];
        assert!(!f.contains(".lock("), "activity_of locks by itself:\n{f}");
        for read in ["busy.snapshot().jobs.len()", "mode_is_active(orch)", "runs.count()", "roadmap.running().is_some()", "chats.count()"] {
            assert!(f.contains(&format!("= {read};")), "{read} is not its own statement:\n{f}");
        }
    }

    #[test]
    fn dismissed_needs_are_dropped_and_a_parked_one_never() {
        let mk = |id: &str, kind: &str, key: Option<&str>| attention::NeedsYouItem {
            id: id.into(), kind: kind.into(), feature: None, story: None, title: "t".into(), what_to_do: "w".into(), report: None, dismiss_key: key.map(String::from),
        };
        let needs = vec![
            mk("need:parked:S1", "parked", None),
            mk("need:stopped:r1", "stopped", Some("need:stopped:r1")),
            mk("need:pr:f", "pr_failed", Some("need:pr:f:r1:5")),
            mk("need:pr:g", "pr_failed", Some("need:pr:g:r2:9")),
        ];
        let listed = vec!["need:stopped:r1".to_string(), "need:pr:f:r1:5".to_string(), "need:parked:S1".to_string()];
        let left: Vec<_> = without_dismissed(needs, &listed).into_iter().map(|n| n.id).collect();
        assert_eq!(left, ["need:parked:S1", "need:pr:g"]);
    }

    #[test]
    fn only_a_stopped_run_or_a_failed_pr_can_be_dismissed() {
        let sent = ["need:parked:S1", "need:stopped:r1", "need:pr:f:r1:5", "parked", "", "need:stoppedX"].map(String::from).to_vec();
        assert_eq!(dismissable_keys(sent), ["need:stopped:r1", "need:pr:f:r1:5"]);
    }

    use super::*;

    /// A fresh temp folder for the store resolve's tests.
    fn store_tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mezkaa-lib-store-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn store_dir_is_first_component() {
        let d = store_tmp("first");
        let (a, b) = (d.join("app"), d.join("web"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        assert_eq!(resolve_store_dir(&[a.clone(), b]).unwrap(), a.join(".mezkaa/roadmap"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn store_dir_writes_the_exclude_once() {
        let d = store_tmp("exclude");
        let root = d.join("app");
        std::fs::create_dir_all(&root).unwrap();
        git::run_git(&root, &["init".into(), "-q".into()]).unwrap();
        resolve_store_dir(std::slice::from_ref(&root)).unwrap();
        resolve_store_dir(std::slice::from_ref(&root)).unwrap();
        let text = std::fs::read_to_string(root.join(".git/info/exclude")).unwrap();
        assert_eq!(text.lines().filter(|l| *l == ".mezkaa/roadmap/").count(), 1, "{text}");
        std::fs::create_dir_all(root.join(".mezkaa/roadmap")).unwrap();
        std::fs::write(root.join(".mezkaa/roadmap/roadmap.json"), "{}").unwrap();
        assert!(git::run_git(&root, &["check-ignore".into(), "-q".into(), ".mezkaa/roadmap/roadmap.json".into()]).is_ok());
        assert!(!root.join(".gitignore").exists(), "Mezkaa never writes .gitignore");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// `AppRoadmap::store_dir` runs under the roadmap edit lock (`roadmap_edit`, Start over,
    /// Generate) and so never takes it.
    #[test]
    fn store_dir_takes_no_roadmap_edit_lock() {
        let src = include_str!("lib.rs");
        let body = |head: &str, end: &str| {
            let at = src.find(head).unwrap_or_else(|| panic!("{head}"));
            let rest = &src[at..];
            rest[..rest.find(end).unwrap()].to_string()
        };
        for (head, end) in [
            ("    fn store_dir(&self, group_id: i64) -> Result<PathBuf, String> {", "\n    }\n"),
            ("fn resolve_store_dir(roots: &[PathBuf])", "\n}\n"),
        ] {
            let b = body(head, end);
            assert!(b.contains("resolve_store_dir") || b.contains("project_dir"), "{b}");
            assert!(!b.contains("roadmap_edit_lock") && !b.contains("RoadmapEdits"), "{b}");
        }
    }

    #[test]
    fn store_dir_refuses_no_component() {
        assert_eq!(resolve_store_dir(&[]).unwrap_err(), "This project has no component folder.");
    }

    #[test]
    fn store_dir_refuses_missing_folder() {
        let d = store_tmp("missing");
        let gone = d.join("gone");
        assert_eq!(
            resolve_store_dir(&[gone.clone(), d.clone()]).unwrap_err(),
            format!("The project's first component folder is missing: {}", gone.display())
        );
        let file = d.join("a-file");
        std::fs::write(&file, "x").unwrap();
        assert_eq!(
            resolve_store_dir(std::slice::from_ref(&file)).unwrap_err(),
            format!("The project's first component folder is missing: {}", file.display())
        );
        assert!(!gone.exists(), "nothing is made");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn store_dir_refuses_while_moving() {
        let d = store_tmp("moving");
        let root = d.join("app");
        let dir = roadmap_store::project_dir(&root);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(roadmap_store::MOVING), "disk full\n").unwrap();
        assert_eq!(
            resolve_store_dir(std::slice::from_ref(&root)).unwrap_err(),
            "The roadmap could not be moved into the project: disk full. Restart Mezkaa to try again."
        );
        std::fs::write(dir.join(roadmap_store::MOVING), "").unwrap();
        assert_eq!(
            resolve_store_dir(std::slice::from_ref(&root)).unwrap_err(),
            "The roadmap could not be moved into the project: it was cut off. Restart Mezkaa to try again."
        );
        std::fs::remove_file(dir.join(roadmap_store::MOVING)).unwrap();
        assert_eq!(resolve_store_dir(std::slice::from_ref(&root)).unwrap(), dir);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_feedback_loop_gets_its_shots_at_start() {
        let c = Connection::open_in_memory().unwrap();
        db::migrate(&c).unwrap();
        let dir = std::env::temp_dir().join(format!("mezkaa-lib-shots-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let point = |id: &str, created_ms: u64| feedback::Point {
            id: id.into(), group_id: 1, slug: "sort".into(), component: "web".into(), source: feedback::Source::App,
            gh_id: None, parts: vec![], author: "you".into(), bot: false, text: "wrong".into(), context: None,
            path: None, line: None, url: None, created_ms, ticked: true, state: feedback::PointState::New,
            round: None, reported: None,
        };
        let png = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3];
        let mut files: Vec<String> = Vec::new();
        for (pid, at, shots) in [("p1", 3, 2), ("p2", 8, 1)] {
            feedback_store::add_point(&c, &point(pid, at)).unwrap();
            let ids: Vec<String> = (0..shots)
                .map(|i| {
                    let s = feedback_store::stage_bytes(&c, &dir, 1, &png, &format!("{pid}-{i}"), 1).unwrap();
                    files.push(s.file.clone());
                    s.id
                })
                .collect();
            feedback_store::attach_shots(&c, pid, &ids).unwrap();
        }
        let round = feedback_store::RoundRow {
            group_id: 1, slug: "sort".into(), n: 1, ticket: "S-6".into(), ticket_file: "/x/S-6.md".into(),
            sent_ms: 5, waiting: false, not_started: None, ended: None, summaries: vec![],
        };
        // Send numbers a round's shots in one run across its points.
        let renames: Vec<(String, String)> =
            ["p1-0", "p1-1", "p2-0"].iter().enumerate().map(|(i, id)| (id.to_string(), format!("shot-{}.png", i + 1))).collect();
        feedback_store::name_shots(&c, &renames).unwrap();
        feedback_store::store_round(&c, &round, &["p1".into(), "p2".into()], &[], &[]).unwrap();
        let ticket = |id: &str, extra: &str| {
            let s = stories::parse_story_str(&format!("---\nid: {id}\ntitle: T\nstatus: ready\n{extra}---\nbody\n")).unwrap();
            orchestrator::StoryLoop::from_parsed(&s, 0)
        };
        // The feedback ticket, a plain ticket, and a feedback ticket with no stored round.
        let mut loops = vec![ticket("S-6", "feedback_round: 1\n"), ticket("S-7", ""), ticket("S-8", "feedback_round: 2\n")];
        give_feedback_shots(&c, 1, &mut loops);
        let want: Vec<orchestrator::FeedbackShot> = [("shot-1.png", 0), ("shot-2.png", 1), ("shot-3.png", 2)]
            .iter()
            .map(|(n, i)| orchestrator::FeedbackShot { name: n.to_string(), file: files[*i].clone() })
            .collect();
        assert_eq!(loops[0].shots, want, "in the order of the round's points");
        assert!(loops[1].shots.is_empty(), "not a feedback ticket");
        assert!(loops[2].shots.is_empty(), "no round stored for it");
        // Another project's store gives nothing.
        let mut other = vec![ticket("S-6", "feedback_round: 1\n")];
        give_feedback_shots(&c, 2, &mut other);
        assert!(other[0].shots.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_notice_is_told_to_macos_alone() {
        let src = include_str!("lib.rs");
        let code = src.split("\nmod tests").next().unwrap();
        let calls = code.lines().filter(|l| !l.trim_start().starts_with("//") && l.contains("os_notify(")).count();
        assert_eq!(calls, 2, "only the definition of os_notify and the call inside tell may name it");
    }

    #[test]
    fn the_device_row_is_built_only_with_visual_qc_on() {
        let row = |name: &str| tools::ToolStatus {
            name: name.into(),
            command: String::new(),
            category: String::new(),
            found: true,
            version: String::new(),
            note: String::new(),
            docs_url: String::new(),
            install_display: String::new(),
            upgrade_display: String::new(),
            requires_missing: String::new(),
            supported: true,
        };
        let names = |rows: Vec<tools::ToolStatus>| rows.into_iter().map(|r| r.name).collect::<Vec<_>>();
        // QC off (Part 1): the row's reader (the old active_component_path key) never runs.
        let off = with_device_row(vec![row("git")], false, || panic!("the device row is read with QC off"));
        assert_eq!(names(off), vec!["git"]);
        assert_eq!(names(with_device_row(vec![row("git")], true, || Some(row("Device (live)")))), vec!["git", "Device (live)"]);
        assert_eq!(names(with_device_row(vec![row("git")], true, || None)), vec!["git"]);
        // Part 1 ships with QC off.
        const { assert!(!QC_ENABLED) };
    }

    #[test]
    fn end_halt_keeps_a_deliberate_stop() {
        assert_eq!(end_halt("stopped", true), "stopped");
        assert_eq!(end_halt("drained", true), incident::HALT_ENGINES_NEED_LOGIN);
        assert_eq!(end_halt("drained", false), "drained");
        assert_eq!(end_halt("wall_clock", true), "wall_clock");
    }

    #[test]
    fn reconcile_reports_a_crash_once() {
        let base = std::env::temp_dir().join(format!("mezkaa_recon_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (dir, root) = (base.join("data"), base.join("proj"));
        std::fs::create_dir_all(&root).unwrap();
        let roots = vec![root.to_string_lossy().to_string()];
        let paths_for = |_g: i64| Ok(roots.clone());
        // No marker: nothing crashed.
        assert_eq!(reconcile_core(&dir, 3, &paths_for, 10).unwrap().crashed, None);
        let run = incident::ActiveRun { group_id: 3, session: "s1".into(), started_ms: 1, resumed: false, selection: Some(vec!["S-1".into()]) };
        incident::mark_active(&dir, &run);
        let first = reconcile_core(&dir, 3, &paths_for, 10).unwrap();
        assert_eq!(first.crashed, Some(run));
        assert!(first.resume);
        assert!(first.lines.iter().any(|l| l.contains("Mezkaa stopped unexpectedly (crash or power loss) during session s1")), "{:?}", first.lines);
        assert!(std::fs::read_dir(root.join(".mezkaa/incidents")).unwrap().count() == 1);
        assert_eq!(reconcile_core(&dir, 3, &paths_for, 10).unwrap().crashed, None);
    }

    #[test]
    fn notices_survive_an_unreadable_stories_folder() {
        let base = std::env::temp_dir().join(format!("mezkaa_notices_unreadable_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("proj");
        std::fs::create_dir_all(root.join(".mezkaa")).unwrap();
        // A file where the stories folder should be: parsing the stories fails.
        std::fs::write(root.join(".mezkaa/stories"), "not a folder").unwrap();
        let paths = vec![root.to_string_lossy().to_string()];
        assert!(parse_component_stories(&paths).is_err());
        let tl = timeline::Timeline::open(&root, "20261120-100000").unwrap();
        tl.append(&timeline::TimelineEvent::now("pr_failed", None, None, serde_json::json!({"feature": "Login", "reason": "no auth"})));
        tl.append(&timeline::TimelineEvent::now("session_end", None, None, serde_json::json!({"reason": "error"})));
        timeline::notify_parked(&root, "S-9", "S-9 parked", "checks failed", &[], None, &answers::Offer::default());
        let n = notices_in(&paths, "stopped");
        let ids: Vec<&str> = n.needs.iter().map(|x| x.id.as_str()).collect();
        assert!(ids.contains(&"need:stopped:20261120-100000"), "{ids:?}");
        assert!(ids.contains(&"need:pr:login"), "{ids:?}");
        // The stored notice of a ticket that can't be checked stays.
        let parked: Vec<_> = n.earlier.iter().filter(|x| x.story.as_deref() == Some("S-9")).collect();
        assert_eq!(parked.len(), 1);
        assert_eq!(parked[0].story_file, None);
        assert!(n.needs.iter().chain(n.earlier.iter()).all(|x| x.story_file.is_none()));
        // The chat's needs keep failing when the stories can't be read.
        assert!(needs_you_in(&paths).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_crashed_runs_in_progress_story_is_dispatched_by_the_resumed_run() {
        let (paths, dir) = play_fixture("recon_ip", &[
            ("S-1", "feature: F\nstatus: in_progress\n"),
            ("S-2", "feature: F\nstatus: ready\n"),
        ]);
        let data = dir.parent().unwrap().parent().unwrap().parent().unwrap().join("data");
        let paths_for = |_g: i64| Ok(paths.clone());
        let run = incident::ActiveRun { group_id: 3, session: "s1".into(), started_ms: 1, resumed: false, selection: Some(ids(&["S-1"])) };
        incident::mark_active(&data, &run);
        let r = reconcile_core(&data, 3, &paths_for, 10).unwrap();
        assert!(r.resume);
        assert!(!r.lines.iter().any(|l| l.contains("S-1")), "{:?}", r.lines);
        // The UI restarts with the marker's selection: Start's board holds S-1, ready to dispatch.
        let parsed = parse_component_stories(&paths).unwrap();
        let board = build_group_board(&parsed, r.crashed.unwrap().selection.as_deref()).unwrap();
        assert_eq!(board.iter().map(|l| l.id.as_str()).collect::<Vec<_>>(), ["S-1"]);
        assert_eq!(board[0].phase, orchestrator::Phase::Ready);
        assert_eq!(board[0].prior_status, "in_progress");
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn a_quick_second_crash_is_reported_but_not_resumed() {
        let base = std::env::temp_dir().join(format!("mezkaa_recon_loop_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (dir, root) = (base.join("data"), base.join("proj"));
        std::fs::create_dir_all(&root).unwrap();
        let roots = vec![root.to_string_lossy().to_string()];
        let paths_for = |_g: i64| Ok(roots.clone());
        let run = incident::ActiveRun { group_id: 3, session: "s2".into(), started_ms: 1_000, resumed: true, selection: None };
        incident::mark_active(&dir, &run);
        let r = reconcile_core(&dir, 3, &paths_for, 1_000 + 60_000).unwrap();
        assert!(r.crashed.is_some() && !r.resume);
        assert!(r.lines.iter().any(|l| l.contains("not resuming: the resumed run crashed again within 10 minutes")), "{:?}", r.lines);
        let inc = std::fs::read_dir(root.join(".mezkaa/incidents")).unwrap().next().unwrap().unwrap().path();
        assert!(std::fs::read_to_string(inc).unwrap().contains("not resuming"));
        // Hours later: resumes.
        incident::mark_active(&dir, &run);
        assert!(reconcile_core(&dir, 3, &paths_for, 1_000 + 4 * 3_600_000).unwrap().resume);
    }

    #[test]
    fn a_crashed_group_that_is_gone_gets_no_incident_and_no_resume() {
        let base = std::env::temp_dir().join(format!("mezkaa_recon_gone_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (dir, root) = (base.join("data"), base.join("other"));
        std::fs::create_dir_all(&root).unwrap();
        let roots = vec![root.to_string_lossy().to_string()];
        let paths_for = |g: i64| if g == 9 { Err("no such group".to_string()) } else { Ok(roots.clone()) };
        incident::mark_active(&dir, &incident::ActiveRun { group_id: 9, session: "s".into(), started_ms: 1, resumed: false, selection: None });
        let r = reconcile_core(&dir, 3, &paths_for, 10).unwrap();
        assert!(r.crashed.is_none() && !r.resume);
        assert!(r.lines.iter().any(|l| l == "an interrupted run's project is gone; nothing to resume"), "{:?}", r.lines);
        assert!(!root.join(".mezkaa/incidents").exists(), "no incident filed in another project");
    }

    #[test]
    fn fill_report_extras_keys_by_folder_name_and_reads_merged_stories_only() {
        use orchestrator::{Phase, StoryLoop};
        let base = std::env::temp_dir().join(format!("mezkaa_extras_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (a, b) = (base.join("compA"), base.join("compB"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let rec = |f: &[&str], x: &[&str]| baseline::StoryBaselineRecord {
            still_failing: f.iter().map(|s| s.to_string()).collect(),
            fixed: x.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        };
        baseline::save_story_record(&a, "S1", &rec(&["t::a", "t::b"], &["t::c"])).unwrap();
        baseline::save_story_record(&b, "S1", &rec(&["t::z"], &[])).unwrap();
        baseline::save_story_record(&a, "S2", &rec(&["t::parked"], &[])).unwrap(); // parked: excluded
        // S3 is merged but has no record: skipped.
        let kept = |f: &str| scope::ScopeRecord {
            kept: vec![scope::ScopeKept { finding: f.into(), justification: "why".into() }],
            removed: vec![],
        };
        scope::save(&a, "S1", &kept("in first root")).unwrap();
        scope::save(&b, "S1", &kept("in second root")).unwrap();
        scope::save(&a, "S2", &kept("parked")).unwrap();
        let lp = |id: &str, comps: &[&str], phase: Phase| StoryLoop {
            id: id.into(), title: id.into(), file: String::new(),
            components: comps.iter().map(|s| s.to_string()).collect(),
            depends_on: vec![], priority: 1, order: 0, phase, iter: 0, author: None,
            prior_status: "ready".into(), decisions: 0, continuation: None, feature: "f".into(),
            stacked_on: vec![], retry: Default::default(), attempts: vec![], avoid_engine: None,
            fix_issues: vec![], judge_pending: None, repairs: vec![], grants: vec![], consult_pending: None, spent_secs: 0, spent_usd: 0.0, findings: vec![], subagent: None, plan_rank: None, inferred: vec![], alone: false, conflicts: vec![], assigned_author: None, assigned_reviewer: None, merge_feature: false, consult_retried: false, owner_note: None, swap_engine: None, answer_grant: None, waiting_on: vec![], answered: false, feedback_round: None, shots: vec![],
        };
        let loops = vec![
            lp("S1", &["compA", "compB"], Phase::InReview),
            lp("S2", &["compA"], Phase::Parked("x".into())),
            lp("S3", &["compB"], Phase::InReview),
        ];
        let paths = vec![a.to_string_lossy().to_string(), b.to_string_lossy().to_string()];
        let mut ctx = delivery::DeliveryContext::default();
        ctx.base_names.insert(paths[0].clone(), "main".into());
        ctx.base_names.insert(paths[1].clone(), "develop".into());
        let mut report = features::feature_report("f", &loops, "F");
        fill_report_extras(&mut report, &loops, &paths, &ctx);
        let mut keys: Vec<_> = report.base_health.keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, vec!["compA", "compB"]);
        assert_eq!(report.base_health["compA"], delivery::BaseHealth {
            base: "main".into(), still_failing: vec!["t::a".into(), "t::b".into()], fixed: vec!["t::c".into()] });
        assert_eq!(report.base_health["compB"].still_failing, vec!["t::z"]);
        assert_eq!(report.base_health["compB"].base, "develop");
        assert_eq!(report.scope_kept.len(), 1, "first root only, merged only: {:?}", report.scope_kept);
        assert_eq!(report.scope_kept[0].0, "S1");
        assert_eq!(report.scope_kept[0].1.finding, "in first root");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn fill_report_extras_collects_flagged_rulings_of_finished_and_parked_stories() {
        use orchestrator::{Phase, StoryLoop};
        let base = std::env::temp_dir().join(format!("mezkaa_confirm_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (a, b) = (base.join("compA"), base.join("compB"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let entry = |q: &str, ans: &str, flag: bool| decision::format_decision_log_entry(q, ans, &decision::Basis::Assumption, flag, &[]);
        let put = |root: &Path, id: &str, lines: &[String]| {
            let p = orchestrator::decisions_path(root, id);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, lines.join("\n") + "\n").unwrap();
        };
        put(&a, "S1", &[entry("Unit?", "decimal", true), entry("Fine?", "yes", false)]);
        put(&a, "S2", &[entry("Rounding?", "half-up", true)]);
        put(&b, "S2", &[entry("Other root?", "ignored", true)]);
        let lp = |id: &str, comps: &[&str], phase: Phase| StoryLoop {
            id: id.into(), title: id.into(), file: String::new(),
            components: comps.iter().map(|s| s.to_string()).collect(),
            depends_on: vec![], priority: 1, order: 0, phase, iter: 0, author: None,
            prior_status: "ready".into(), decisions: 0, continuation: None, feature: "f".into(),
            stacked_on: vec![], retry: Default::default(), attempts: vec![], avoid_engine: None,
            fix_issues: vec![], judge_pending: None, repairs: vec![], grants: vec![], consult_pending: None, spent_secs: 0, spent_usd: 0.0, findings: vec![], subagent: None, plan_rank: None, inferred: vec![], alone: false, conflicts: vec![], assigned_author: None, assigned_reviewer: None, merge_feature: false, consult_retried: false, owner_note: None, swap_engine: None, answer_grant: None, waiting_on: vec![], answered: false, feedback_round: None, shots: vec![],
        };
        let loops = vec![
            lp("S1", &["compA"], Phase::InReview),
            lp("S2", &["compA", "compB"], Phase::Parked("x".into())),
            lp("S3", &["compA"], Phase::InReview),
        ];
        let paths = vec![a.to_string_lossy().to_string(), b.to_string_lossy().to_string()];
        let ctx = delivery::DeliveryContext::default();
        let mut report = features::feature_report("f", &loops, "F");
        fill_report_extras(&mut report, &loops, &paths, &ctx);
        assert_eq!(report.to_confirm, vec![
            ("S1".to_string(), "Unit?".to_string(), "decimal".to_string()),
            ("S2".to_string(), "Rounding?".to_string(), "half-up".to_string()),
        ]);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn validate_project_type_accepts_known_rejects_unknown() {
        assert!(validate_project_type("coding").is_ok());
        assert!(validate_project_type("content creating").is_ok());
        assert!(validate_project_type("widget").is_err());
    }

    #[test]
    fn inspect_reports_config_presence_and_label() {
        let dir = std::env::temp_dir().join(format!("mezkaa_probe_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // No .mezkaa yet.
        let probe = inspect_component_folder(dir.to_string_lossy().to_string());
        assert!(!probe.has_config);
        assert!(probe.label.is_none());

        // Scaffold a component, then probe again.
        config::scaffold(&dir).unwrap();
        let probe = inspect_component_folder(dir.to_string_lossy().to_string());
        assert!(probe.has_config);
        assert_eq!(probe.label.as_deref(), Some(dir.file_name().unwrap().to_str().unwrap()));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_group_board_unions_components_and_rejects_dup_ids() {
        let base = std::env::temp_dir().join(format!("mezkaa_board_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let a = base.join("compA/.mezkaa/stories");
        let b = base.join("compB/.mezkaa/stories");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("s1.md"), "---\nid: A1\ntitle: T\ncomponent: compA\nfeature: \"F\"\n---\nx\n").unwrap();
        std::fs::write(b.join("s2.md"), "---\nid: B1\ntitle: T\ncomponent: compB\nfeature: \"F\"\n---\nx\n").unwrap();
        // Not approved: no feature, or explicitly excluded.
        std::fs::write(a.join("s3.md"), "---\nid: A2\ntitle: T\ncomponent: compA\n---\nx\n").unwrap();
        std::fs::write(b.join("s4.md"), "---\nid: B2\ntitle: T\ncomponent: compB\nfeature: \"F\"\nstatus: excluded\n---\nx\n").unwrap();
        let paths = vec![
            base.join("compA").to_string_lossy().to_string(),
            base.join("compB").to_string_lossy().to_string(),
            base.join("compMissing").to_string_lossy().to_string(),
        ];
        let board = build_group_board(&parse_component_stories(&paths).unwrap(), None).unwrap();
        assert_eq!(board.len(), 2, "unions both components' approved stories");
        assert_eq!(board[0].feature, "f");

        // Duplicate id across components → error.
        std::fs::write(b.join("dup.md"), "---\nid: A1\ntitle: T\ncomponent: compB\n---\nx\n").unwrap();
        assert!(build_group_board(&parse_component_stories(&paths).unwrap(), None).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn build_group_board_stacks_features_on_their_dependencies() {
        let base = std::env::temp_dir().join(format!("mezkaa_board_stack_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let a = base.join("compA/.mezkaa/stories");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::write(a.join("s1.md"), "---\nid: A1\ntitle: First\nfeature: \"Trips\"\n---\nx\n").unwrap();
        std::fs::write(a.join("s2.md"), "---\nid: B1\ntitle: T\nfeature: \"Trip Details\"\ndepends_on: [A1]\n---\nx\n").unwrap();
        let board = build_group_board(&parse_component_stories(&[base.join("compA").to_string_lossy().to_string()]).unwrap(), None).unwrap();
        let b1 = board.iter().find(|l| l.id == "B1").unwrap();
        assert_eq!(b1.feature, "trip-details");
        assert_eq!(b1.stacked_on, vec!["trips"]);
        let a1 = board.iter().find(|l| l.id == "A1").unwrap();
        assert!(a1.stacked_on.is_empty());
        assert_eq!(a1.title, "First");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A fresh component `app` under a temp dir holding `stories` as
    /// `(id, extra frontmatter)`. Returns the component paths and its stories dir.
    fn play_fixture(tag: &str, stories: &[(&str, &str)]) -> (Vec<String>, PathBuf) {
        let base = std::env::temp_dir().join(format!("mezkaa_play_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let comp = base.join("app");
        let dir = config::stories_path(&comp);
        std::fs::create_dir_all(&dir).unwrap();
        for (id, extra) in stories {
            std::fs::write(dir.join(format!("{id}.md")), format!("---\nid: {id}\ntitle: Title {id}\n{extra}---\n\nbody\n")).unwrap();
        }
        (vec![comp.to_string_lossy().to_string()], dir)
    }

    /// No feature slug is taken anywhere (see `FeatureTaken`).
    fn free(_: &stories::ParsedStory, _: &str) -> bool {
        false
    }

    /// No story has a run of its own (see `RunningOnItsOwn`).
    fn idle(_: &stories::ParsedStory) -> bool {
        false
    }

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn empty_status_story_is_playable_and_blocked_is_not() {
        let st = |extra: &str| stories::parse_story_str(&format!("---\nid: X\ntitle: T\n{extra}---\nb\n")).unwrap();
        assert!(is_playable(&st("")), "no status line");
        assert!(is_playable(&st("status: \"\"\n")), "empty status");
        assert!(is_playable(&st("status: ready\n")));
        assert!(is_playable(&st("status: \" Ready \"\n")), "trimmed, lower-cased");
        for s in ["blocked", "excluded", "backlog", "needs_human", "split", "in_review", "ready_for_test", "done", "merged", "approved", "later"] {
            assert!(!is_playable(&st(&format!("status: {s}\n"))), "{s} is not playable");
        }
        let mut errored = st("status: ready\n");
        errored.error = Some("bad frontmatter".into());
        assert!(!is_playable(&errored), "a parse error is never playable");
    }

    #[test]
    fn in_progress_is_playable_and_backlog_is_not() {
        let st = |extra: &str| stories::parse_story_str(&format!("---\nid: X\ntitle: T\n{extra}---\nb\n")).unwrap();
        assert!(is_playable(&st("status: in_progress\n")));
        assert!(is_playable(&st("status: \" In_Progress \"\n")), "trimmed, lower-cased");
        assert!(is_playable(&st("status: ready\n")));
        assert!(is_playable(&st("")), "no status line");
        assert!(!is_playable(&st("status: backlog\n")));
        assert!(!is_playable(&st("status: \" Backlog \"\n")));
        let mut errored = st("status: in_progress\n");
        errored.error = Some("bad frontmatter".into());
        assert!(!is_playable(&errored), "a parse error is never playable");
    }

    #[test]
    fn build_group_board_leaves_out_a_backlog_story_with_a_feature() {
        let (paths, dir) = play_fixture("board_backlog", &[
            ("R", "feature: F\nstatus: ready\n"),
            ("BL", "feature: F\nstatus: backlog\n"),
            ("BU", "feature: F\nstatus: \" Backlog \"\n"),
            ("EX", "feature: F\nstatus: excluded\n"),
        ]);
        let parsed = parse_component_stories(&paths).unwrap();
        for sel in [None, Some(ids(&["R", "BL", "BU", "EX"]))] {
            let board = build_group_board(&parsed, sel.as_deref()).unwrap();
            assert_eq!(board.iter().map(|l| l.id.as_str()).collect::<Vec<_>>(), ["R"], "{sel:?}");
        }
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn a_card_run_is_refused_outside_ready_and_in_progress() {
        let st = |extra: &str| stories::parse_story_str(&format!("---\nid: X\ntitle: T\n{extra}---\nb\n")).unwrap();
        let refused = |status: &str| ensure_runnable(&st(&format!("status: {status}\n"))).unwrap_err();
        for (status, label) in [
            ("backlog", "Backlog"),
            ("excluded", "Backlog"),
            ("in_review", "In Review"),
            ("ready_for_test", "Testing"),
            ("approved", "Testing"),
            ("done", "Done"),
            ("merged", "Done"),
        ] {
            assert_eq!(refused(status), format!("Story is in {label}; move it to Ready or In progress before running."), "{status}");
        }
        assert_eq!(refused("needs_human"), "Story needs you; move it to Ready or In progress before running.");
        assert_eq!(
            refused("blocked"),
            "Story is blocked (needs input); resolve it and set status: ready before running.",
            "today's message"
        );
        assert!(ensure_runnable(&st("status: split\n")).is_err(), "a split story is refused");
        for ok in ["status: ready\n", "status: in_progress\n", "status: \" In_Progress \"\n", ""] {
            assert!(ensure_runnable(&st(ok)).is_ok(), "{ok:?}");
        }
    }

    /// A feedback ticket run alone from its card would skip its round: no
    /// feature branch, no screenshots, no review, no delivery, and a round
    /// that reads as working for ever. Its round starts from the PR's card.
    #[test]
    fn a_feedback_ticket_is_not_run_alone_from_its_card() {
        let st = |extra: &str| stories::parse_story_str(&format!("---\nid: X\ntitle: T\n{extra}---\nb\n")).unwrap();
        for status in ["ready", "in_progress"] {
            assert_eq!(
                ensure_runnable(&st(&format!("status: {status}\nfeedback_round: 1\n"))).unwrap_err(),
                "A feedback round runs from its PR card (Start now).",
                "{status}"
            );
        }
        // `start_agent_run`, the card's single run, is the one caller.
        let code = include_str!("lib.rs").split("\nmod tests").next().unwrap();
        assert_eq!(code.matches("ensure_runnable(&story)?;").count(), 1);
        assert!(fn_text(code, "start_agent_run").contains("ensure_runnable(&story)?;"));
        assert_eq!(code.matches("registry.reserve(").count(), 1, "no other single run");
    }

    /// Each feedback ticket of a Start gets its screenshots from the store
    /// before the board is built. The Start needs a running app, so the call
    /// is pinned by its tokens (white space aside).
    #[test]
    fn a_start_gives_feedback_tickets_their_shots_before_the_board() {
        let tokens = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
        let code = include_str!("lib.rs").split("\nmod tests").next().unwrap();
        let start = tokens(fn_text(code, "start_orchestration_blocking"));
        let at = |what: &str| start.find(&tokens(what)).unwrap_or_else(|| panic!("{what}"));
        let call = "if loops.iter().any(|l| l.feedback_round.is_some()) {
            let db = app.state::<Db>();
            let conn = db.0.lock().unwrap_or_else(|p| p.into_inner());
            give_feedback_shots(&conn, group_id, &mut loops);
        }";
        assert!(at(call) < at("let board = std::sync::Arc::new(std::sync::Mutex::new(loops));"));
        assert_eq!(tokens(code).matches("give_feedback_shots(&conn,group_id,&mutloops);").count(), 1);
    }

    #[test]
    fn a_dependency_in_review_without_a_feature_does_not_satisfy() {
        let (paths, dir) = play_fixture("dep_nofeature", &[
            ("A", "status: ready\ndepends_on: [R]\n"),
            ("R", "status: in_review\n"),
            ("B", "status: ready\ndepends_on: [T]\n"),
            ("T", "status: approved\n"),
            ("C", "status: ready\ndepends_on: [L]\n"),
            ("L", "status: backlog\nfeature: F\n"),
            ("D", "status: ready\ndepends_on: [M]\n"),
            ("M", "status: done\n"),
        ]);
        let parsed = parse_component_stories(&paths).unwrap();
        let e = play_core("stopped", &parsed, &Play::Named(ids(&["A", "B", "C"])), &free, &idle, &|_, _| Ok(())).unwrap_err();
        assert_eq!(
            e.lines().collect::<Vec<_>>(),
            [
                "A needs R, which is in In Review and was not built by Mezkaa; it counts once it is Done; fix it or leave A out",
                "B needs T, which is in Testing and was not built by Mezkaa; it counts once it is Done; fix it or leave B out",
                "C needs L, which is backlog; fix it or leave C out",
            ]
        );
        // ▶ skips the dependents, and runs the one whose dependency is Done.
        let r = play_core("stopped", &parsed, &Play::All, &free, &idle, &|_, _| Ok(())).unwrap();
        assert_eq!(
            r.skipped,
            ids(&[
                "A skipped: waits on R (in review, not built by Mezkaa)",
                "B skipped: waits on T (testing, not built by Mezkaa)",
                "C skipped: waits on L (backlog)",
            ])
        );
        assert_eq!(r.stories, 1, "{r:?}");
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn a_dependency_in_review_with_a_feature_still_satisfies() {
        let (paths, dir) = play_fixture("dep_feature", &[
            ("A", "status: ready\ndepends_on: [R, T]\n"),
            ("R", "status: in_review\nfeature: F\n"),
            ("T", "status: approved\nfeature: \" F \"\n"),
            ("B", "status: ready\ndepends_on: [W]\n"),
            ("W", "status: in_review\nfeature: \"  \"\n"),
        ]);
        let parsed = parse_component_stories(&paths).unwrap();
        let r = play_core("stopped", &parsed, &Play::Named(ids(&["A"])), &free, &idle, &|_, _| Ok(())).unwrap();
        assert_eq!(r, PlayStarted { stories: 1, added: vec![], skipped: vec![] });
        let e = play_core("stopped", &parsed, &Play::Named(ids(&["B"])), &free, &idle, &|_, _| Ok(())).unwrap_err();
        assert!(e.contains("B needs W, which is in In Review and was not built by Mezkaa"), "a blank feature is none: {e}");
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn started_stories_names_the_stories_with_a_story_branch() {
        let (paths, dir) = play_fixture("started", &[
            ("IP-B", "feature: F\nstatus: in_progress\n"),
            ("IP-N", "feature: F\nstatus: in_progress\n"),
            ("R-B", "feature: F\nstatus: ready\n"),
        ]);
        let root = PathBuf::from(&paths[0]);
        git_in(&root, &["init", "-q", "-b", "main"]);
        git_in(&root, &["config", "user.email", "t@t.dev"]);
        git_in(&root, &["config", "user.name", "Test"]);
        commit_file(&root, "a.txt");
        git_in(&root, &["branch", &format!("agent/{}", runtime::sanitize_branch("IP-B"))]);
        git_in(&root, &["branch", &format!("agent/{}", runtime::sanitize_branch("R-B"))]);
        // A branch of another name is not the story's.
        git_in(&root, &["branch", "agent/IP-N-old"]);
        let board = build_group_board(&parse_component_stories(&paths).unwrap(), None).unwrap();
        let want: HashSet<String> = ["IP-B".to_string(), "R-B".to_string()].into();
        assert_eq!(started_stories(&board, &paths), want);
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn play_with_nothing_ready_errors_and_starts_no_session() {
        let (paths, dir) = play_fixture("none", &[("B", "status: blocked\n"), ("R", "status: in_review\nfeature: F\n"), ("P", "status: backlog\nfeature: F\n")]);
        let before: Vec<Vec<u8>> = ["B", "R", "P"].iter().map(|id| std::fs::read(dir.join(format!("{id}.md"))).unwrap()).collect();
        let parsed = parse_component_stories(&paths).unwrap();
        let started = std::cell::Cell::new(false);
        let start = |_sel: Vec<String>, _notes: Vec<String>| -> Result<(), String> {
            started.set(true);
            Ok(())
        };
        assert_eq!(play_core("stopped", &parsed, &Play::All, &free, &idle, &start).unwrap_err(), "Nothing is ready to run");
        // A selection of only unready or unknown stories is empty too.
        assert_eq!(play_core("stopped", &parsed, &Play::Named(ids(&["B", "P", "NOPE"])), &free, &idle, &start).unwrap_err(), "Nothing is ready to run");
        assert!(!started.get(), "no session starts");
        // Refused while a session runs or halts, even with stories ready.
        let (paths2, dir2) = play_fixture("busy", &[("N", "status: ready\n")]);
        let parsed2 = parse_component_stories(&paths2).unwrap();
        let n_before = std::fs::read(dir2.join("N.md")).unwrap();
        for mode in ["running", "halting", "preparing"] {
            let e = play_core(mode, &parsed2, &Play::All, &free, &idle, &start).unwrap_err();
            assert!(e.starts_with(&format!("a run is in progress ({mode})")), "{e}");
        }
        assert!(!started.get(), "no session starts");
        assert_eq!(std::fs::read(dir2.join("N.md")).unwrap(), n_before, "a refused Play writes nothing");
        for (id, b) in ["B", "R", "P"].iter().zip(before) {
            assert_eq!(std::fs::read(dir.join(format!("{id}.md"))).unwrap(), b, "{id} untouched");
        }
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
        let _ = std::fs::remove_dir_all(dir2.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn play_gives_provisional_features_only_to_selected_stories() {
        let (paths, dir) = play_fixture("select", &[
            ("A", "status: ready\nfeature: \"Trips\"\n"),
            ("B", "status: ready\nlabels: [ops]\n"),
            ("C", ""),
        ]);
        let a_before = std::fs::read(dir.join("A.md")).unwrap();
        let parsed = parse_component_stories(&paths).unwrap();
        let got = std::cell::RefCell::new(None);
        let start = |sel: Vec<String>, _notes: Vec<String>| -> Result<(), String> {
            *got.borrow_mut() = Some(sel);
            Ok(())
        };
        let r = play_core("stopped", &parsed, &Play::Named(ids(&["B", "C"])), &free, &idle, &start).unwrap();
        assert_eq!(r, PlayStarted { stories: 2, added: vec![], skipped: vec![] });
        assert_eq!(got.borrow().clone(), Some(ids(&["B", "C"])), "Start gets exactly the selection");
        assert_eq!(std::fs::read(dir.join("A.md")).unwrap(), a_before, "the unselected story is byte-identical");
        let read = |id: &str| stories::parse_story_file(&dir.join(format!("{id}.md"))).unwrap().frontmatter;
        assert_eq!(read("B").feature.as_deref(), Some("ops"));
        assert_eq!(read("C").feature.as_deref(), Some("C"), "no feature or label: the story id");
        assert_eq!(read("C").status.as_deref(), Some("ready"));
        // The board Start would build holds the selected stories only.
        let board = build_group_board(&parse_component_stories(&paths).unwrap(), Some(&ids(&["B", "C"]))).unwrap();
        assert_eq!(board.iter().map(|l| l.id.as_str()).collect::<Vec<_>>(), ["B", "C"]);

        // None means every ready story; an existing feature is kept.
        let parsed = parse_component_stories(&paths).unwrap();
        assert_eq!(play_core("stopped", &parsed, &Play::All, &free, &idle, &start).unwrap(), PlayStarted { stories: 3, added: vec![], skipped: vec![] });
        assert_eq!(got.borrow().clone(), Some(ids(&["A", "B", "C"])));
        assert_eq!(read("A").feature.as_deref(), Some("Trips"));
        // A Start that fails comes back unchanged.
        let fail = |_sel: Vec<String>, _notes: Vec<String>| -> Result<(), String> { Err("first issue\nsecond issue".into()) };
        assert_eq!(play_core("stopped", &parsed, &Play::All, &free, &idle, &fail).unwrap_err(), "first issue\nsecond issue");
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    /// Every story file's bytes, by id, so a test can prove nothing was written.
    fn snapshot(dir: &Path, ids: &[&str]) -> Vec<Vec<u8>> {
        ids.iter().map(|id| std::fs::read(dir.join(format!("{id}.md"))).unwrap()).collect()
    }

    #[test]
    fn selected_story_pulls_in_its_ready_dependency_transitively() {
        let (paths, dir) = play_fixture("closure", &[
            ("A", "status: ready\ndepends_on: [B]\n"),
            ("B", "status: ready\nlabels: [ops]\ndepends_on: [C]\n"),
            ("C", "depends_on: [A]\n"),
            ("D", "status: ready\n"),
        ]);
        let d_before = std::fs::read(dir.join("D.md")).unwrap();
        let parsed = parse_component_stories(&paths).unwrap();
        let got = std::cell::RefCell::new(None);
        let start = |sel: Vec<String>, _notes: Vec<String>| -> Result<(), String> {
            *got.borrow_mut() = Some(sel);
            Ok(())
        };
        let r = play_core("stopped", &parsed, &Play::Named(ids(&["A"])), &free, &idle, &start).unwrap();
        assert_eq!(r, PlayStarted { stories: 3, added: ids(&["B", "C"]), skipped: vec![] }, "a cycle back to A adds nothing twice");
        assert_eq!(got.borrow().clone(), Some(ids(&["A", "B", "C"])), "Start runs the dependencies too");
        let feature = |id: &str| stories::parse_story_file(&dir.join(format!("{id}.md"))).unwrap().frontmatter.feature;
        assert_eq!((feature("A").as_deref(), feature("B").as_deref(), feature("C").as_deref()), (Some("A"), Some("ops"), Some("C")));
        assert_eq!(std::fs::read(dir.join("D.md")).unwrap(), d_before, "an unrelated story is untouched");
        // A dependency on a split parent pulls in its ready phases.
        let (paths, dir) = play_fixture("closure_split", &[
            ("A", "status: ready\ndepends_on: [S]\n"),
            ("S", "status: split\nfeature: F\n"),
            ("S-P1", "status: ready\nfeature: F\nsplit_from: S\n"),
            ("S-P2", "status: in_review\nfeature: F\nsplit_from: S\n"),
        ]);
        let parsed = parse_component_stories(&paths).unwrap();
        assert_eq!(play_core("stopped", &parsed, &Play::Named(ids(&["A"])), &free, &idle, &start).unwrap(), PlayStarted { stories: 2, added: ids(&["S-P1"]), skipped: vec![] });
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
        let _ = std::fs::remove_dir_all(std::env::temp_dir().join(format!("mezkaa_play_closure_{}", std::process::id())));
    }

    #[test]
    fn blocked_dependency_refuses_before_any_write() {
        let all = ["A", "B", "C", "E", "F", "P", "G", "H", "X"];
        let (paths, dir) = play_fixture("blocked_dep", &[
            ("A", "status: ready\ndepends_on: [B]\n"),
            ("B", "status: ready\ndepends_on: [C]\n"),
            ("C", "status: blocked\nblocked_reasons: [no-ac]\n"),
            ("E", "status: ready\ndepends_on: [NOPE]\n"),
            ("F", "status: ready\ndepends_on: [P]\n"),
            ("P", "status: backlog\nfeature: F\n"),
            ("G", "status: ready\ndepends_on: [H, X]\n"),
            ("H", "status: needs_human\nparked_reason: \"which API key?\"\n"),
            ("X", "status: excluded\n"),
        ]);
        let before = snapshot(&dir, &all);
        let parsed = parse_component_stories(&paths).unwrap();
        let started = std::cell::Cell::new(false);
        let start = |_sel: Vec<String>, _notes: Vec<String>| -> Result<(), String> {
            started.set(true);
            Ok(())
        };
        let e = play_core("stopped", &parsed, &Play::Named(ids(&["A", "E", "F", "G"])), &free, &idle, &start).unwrap_err();
        assert_eq!(
            e.lines().collect::<Vec<_>>(),
            [
                "B needs C, which is blocked (no-ac); fix it or leave A out",
                "E needs NOPE, which is not a story in this project; fix it or leave E out",
                "F needs P, which is backlog; fix it or leave F out",
                "G needs H, which is needs_human (which API key?); fix it or leave G out",
                "G needs X, which is excluded; fix it or leave G out",
            ],
            "every issue at once, one per line"
        );
        assert!(!started.get(), "no session starts");
        assert_eq!(snapshot(&dir, &all), before, "nothing is written, not even the valid stories");
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn a_story_already_ready_for_test_is_not_marked_again() {
        let (_paths, dir) = play_fixture("readymark", &[
            ("A", "status: ready_for_test\n"),
            ("B", "status: in_review\n"),
            ("C", ""),
            ("D", "status: approved\n"),
            ("E", "status: done\n"),
            ("F", "status: merged\n"),
        ]);
        let by = |id: &str| dir.join(format!("{id}.md"));
        assert!(!needs_ready_mark(&by("A")));
        assert!(needs_ready_mark(&by("B")));
        assert!(needs_ready_mark(&by("C")));
        assert!(!needs_ready_mark(&by("D")));
        assert!(!needs_ready_mark(&by("E")));
        assert!(!needs_ready_mark(&by("F")));
        assert!(needs_ready_mark(Path::new("/no/such/story.md")));
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn finished_dependency_is_not_added() {
        let deps = ["D", "M", "R", "T"];
        let (paths, dir) = play_fixture("finished_dep", &[
            ("A", "status: ready\ndepends_on: [D, M, R, T]\n"),
            ("D", "status: done\n"),
            ("M", "status: merged\n"),
            ("R", "status: in_review\nfeature: F\n"),
            ("T", "status: ready_for_test\nfeature: F\n"),
        ]);
        let before = snapshot(&dir, &deps);
        let parsed = parse_component_stories(&paths).unwrap();
        let got = std::cell::RefCell::new(None);
        let start = |sel: Vec<String>, _notes: Vec<String>| -> Result<(), String> {
            *got.borrow_mut() = Some(sel);
            Ok(())
        };
        assert_eq!(play_core("stopped", &parsed, &Play::Named(ids(&["A"])), &free, &idle, &start).unwrap(), PlayStarted { stories: 1, added: vec![], skipped: vec![] });
        assert_eq!(got.borrow().clone(), Some(ids(&["A"])));
        assert_eq!(snapshot(&dir, &deps), before, "finished dependencies are left alone");
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn play_gives_one_name_to_labels_that_share_a_branch() {
        let (paths, dir) = play_fixture("slug", &[("A", "labels: [Trips]\n"), ("B", "labels: [trips]\n")]);
        let parsed = parse_component_stories(&paths).unwrap();
        assert_eq!(play_core("stopped", &parsed, &Play::All, &free, &idle, &|_, _| Ok(())).unwrap(), PlayStarted { stories: 2, added: vec![], skipped: vec![] });
        let read = |id: &str| stories::parse_story_file(&dir.join(format!("{id}.md"))).unwrap().frontmatter.feature;
        assert_eq!((read("A").as_deref(), read("B").as_deref()), (Some("Trips"), Some("Trips")));
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn play_skips_the_dependents_of_a_parked_ticket_and_runs_the_others() {
        let (paths, dir) = play_fixture("skip", &[
            ("A", "status: ready\ndepends_on: [H]\n"),
            ("B", "status: ready\n"),
            ("C", "status: ready\ndepends_on: [A]\n"),
            ("H", "status: needs_human\nparked_reason: \"which API key?\"\n"),
            ("K", "status: ready\ndepends_on: [X]\n"),
            ("X", "status: blocked\nblocked_reasons: [no-ac]\n"),
        ]);
        let skipped_before = snapshot(&dir, &["A", "C", "K"]);
        let parsed = parse_component_stories(&paths).unwrap();
        let got = std::cell::RefCell::new(None);
        let start = |sel: Vec<String>, notes: Vec<String>| -> Result<(), String> {
            *got.borrow_mut() = Some((sel, notes));
            Ok(())
        };
        let lines = ids(&[
            "A skipped: waits on H (needs you)",
            "C skipped: waits on H (needs you)",
            "K skipped: waits on X (blocked)",
        ]);
        let r = play_core("stopped", &parsed, &Play::All, &free, &idle, &start).unwrap();
        assert_eq!(r, PlayStarted { stories: 1, added: vec![], skipped: lines.clone() });
        assert_eq!(got.borrow().clone(), Some((ids(&["B"]), lines)), "B runs; one Log line per skipped story");
        assert_eq!(snapshot(&dir, &["A", "C", "K"]), skipped_before, "a skipped story is not written");
        let feature = |id: &str| stories::parse_story_file(&dir.join(format!("{id}.md"))).unwrap().frontmatter.feature;
        assert_eq!(feature("B").as_deref(), Some("B"));
        // ☰ naming the dependent still refuses, before any write.
        let parsed = parse_component_stories(&paths).unwrap();
        let e = play_core("stopped", &parsed, &Play::Named(ids(&["A", "B"])), &free, &idle, &start).unwrap_err();
        assert_eq!(e, "A needs H, which is needs_human (which API key?); fix it or leave A out");
        // ▶ with only dependents left: nothing is ready, and the skips say why.
        let (paths, dir2) = play_fixture("skip_all", &[
            ("A", "status: ready\ndepends_on: [H]\n"),
            ("H", "status: needs_human\n"),
        ]);
        let parsed = parse_component_stories(&paths).unwrap();
        let started = std::cell::Cell::new(false);
        let e = play_core("stopped", &parsed, &Play::All, &free, &idle, &|_, _| {
            started.set(true);
            Ok(())
        })
        .unwrap_err();
        assert_eq!(e.lines().collect::<Vec<_>>(), ["Nothing is ready to run", "A skipped: waits on H (needs you)"]);
        assert!(!started.get());
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
        let _ = std::fs::remove_dir_all(dir2.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    /// "Start again"'s list skips a dependent of a ticket that cannot run, as
    /// ▶ does, and starts the rest; a Guided Play naming the same tickets
    /// still refuses.
    #[test]
    fn a_restart_skips_a_blocked_dependent_and_runs_the_others() {
        let (paths, dir) = play_fixture("restart_skip", &[
            ("A", "status: needs_human\nparked_reason: \"which API key?\"\n"),
            ("B", "status: ready\ndepends_on: [A]\n"),
            ("C", "status: ready\n"),
            ("D", "status: ready\n"),
        ]);
        let before = snapshot(&dir, &["A", "B", "D"]);
        let parsed = parse_component_stories(&paths).unwrap();
        let got = std::cell::RefCell::new(None);
        let start = |sel: Vec<String>, notes: Vec<String>| -> Result<(), String> {
            *got.borrow_mut() = Some((sel, notes));
            Ok(())
        };
        let line = ids(&["B skipped: waits on A (needs you)"]);
        let r = play_core("stopped", &parsed, &Play::Restart(ids(&["A", "B", "C"])), &free, &idle, &start).unwrap();
        assert_eq!(r, PlayStarted { stories: 1, added: vec![], skipped: line.clone() });
        assert_eq!(got.borrow().clone(), Some((ids(&["C"]), line.clone())), "C runs; the skip reaches the Log");
        assert_eq!(snapshot(&dir, &["A", "B", "D"]), before, "neither the skipped story nor one off the list is written");
        // Guided Play naming the same tickets refuses, as before.
        let parsed = parse_component_stories(&paths).unwrap();
        let e = play_core("stopped", &parsed, &Play::Named(ids(&["A", "B", "C"])), &free, &idle, &start).unwrap_err();
        assert_eq!(e, "B needs A, which is needs_human (which API key?); fix it or leave B out");
        // Only blocked tickets left: ▶'s refusal, with the skip line.
        let started = std::cell::Cell::new(false);
        let e = play_core("stopped", &parsed, &Play::Restart(ids(&["A", "B"])), &free, &idle, &|_, _| {
            started.set(true);
            Ok(())
        })
        .unwrap_err();
        assert_eq!(e.lines().collect::<Vec<_>>(), ["Nothing is ready to run", "B skipped: waits on A (needs you)"]);
        assert!(!started.get());
        // An empty list: nothing is ready, never every ready ticket.
        let e = play_core("stopped", &parsed, &Play::Restart(vec![]), &free, &idle, &|_, _| {
            started.set(true);
            Ok(())
        })
        .unwrap_err();
        assert_eq!(e, "Nothing is ready to run");
        assert!(!started.get());
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    /// A `RunningOnItsOwn` that marks the stories whose file is `dir/{id}.md`.
    fn running_in(dir: &Path, ids: &[&str]) -> impl Fn(&stories::ParsedStory) -> bool {
        let files: HashSet<String> = ids.iter().map(|id| dir.join(format!("{id}.md")).to_string_lossy().to_string()).collect();
        move |s| files.contains(&s.file)
    }

    #[test]
    fn a_story_with_a_live_card_run_is_not_played() {
        let (paths, dir) = play_fixture("live_card", &[("A", "status: ready\n"), ("B", "status: in_progress\n")]);
        let before = snapshot(&dir, &["B"]);
        let parsed = parse_component_stories(&paths).unwrap();
        let running = running_in(&dir, &["B"]);
        assert!(parsed.iter().any(&running), "the predicate names B's file as parsed");
        let got = std::cell::RefCell::new(None);
        let start = |sel: Vec<String>, notes: Vec<String>| -> Result<(), String> {
            *got.borrow_mut() = Some((sel, notes));
            Ok(())
        };
        let line = "B skipped: it is running on its own; wait for that run to end".to_string();
        let r = play_core("stopped", &parsed, &Play::All, &free, &running, &start).unwrap();
        assert_eq!(r, PlayStarted { stories: 1, added: vec![], skipped: vec![line.clone()] });
        assert_eq!(got.borrow().clone(), Some((ids(&["A"]), vec![line.clone()])), "only A is dispatched");
        assert_eq!(snapshot(&dir, &["B"]), before, "the running story's file is not written");
        // Guided Play naming it leaves it out the same way.
        let parsed = parse_component_stories(&paths).unwrap();
        let r = play_core("stopped", &parsed, &Play::Named(ids(&["A", "B"])), &free, &running, &start).unwrap();
        assert_eq!(r, PlayStarted { stories: 1, added: vec![], skipped: vec![line.clone()] });
        assert_eq!(snapshot(&dir, &["B"]), before, "not written by Guided Play either");
        // Only the running story: nothing is ready, and the line says why.
        let e = play_core("stopped", &parsed, &Play::Named(ids(&["B"])), &free, &running, &start).unwrap_err();
        assert_eq!(e.lines().collect::<Vec<_>>(), ["Nothing is ready to run", line.as_str()]);
        assert_eq!(snapshot(&dir, &["B"]), before);
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn a_story_that_depends_on_a_running_card_waits() {
        let (paths, dir) = play_fixture("dep_live_card", &[("A", "status: ready\ndepends_on: [B]\n"), ("B", "status: in_progress\n")]);
        let before = snapshot(&dir, &["A", "B"]);
        let parsed = parse_component_stories(&paths).unwrap();
        let running = running_in(&dir, &["B"]);
        let started = std::cell::Cell::new(false);
        let start = |_sel: Vec<String>, _notes: Vec<String>| -> Result<(), String> {
            started.set(true);
            Ok(())
        };
        let e = play_core("stopped", &parsed, &Play::All, &free, &running, &start).unwrap_err();
        assert_eq!(
            e.lines().collect::<Vec<_>>(),
            [
                "Nothing is ready to run",
                "A skipped: waits on B (running on its own)",
                "B skipped: it is running on its own; wait for that run to end",
            ]
        );
        let e = play_core("stopped", &parsed, &Play::Named(ids(&["A"])), &free, &running, &start).unwrap_err();
        assert_eq!(e, "A needs B, which is running on its own; fix it or leave A out");
        assert!(!started.get(), "nothing is dispatched");
        assert_eq!(snapshot(&dir, &["A", "B"]), before, "nothing is written");
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn an_in_progress_story_without_a_card_run_is_still_played() {
        let (paths, dir) = play_fixture("dep_no_card", &[("A", "status: ready\ndepends_on: [B]\n"), ("B", "status: in_progress\n")]);
        let parsed = parse_component_stories(&paths).unwrap();
        let got = std::cell::RefCell::new(None);
        let start = |sel: Vec<String>, _notes: Vec<String>| -> Result<(), String> {
            *got.borrow_mut() = Some(sel);
            Ok(())
        };
        // Another story's run does not hold B back.
        let running = running_in(&dir, &["Z"]);
        let r = play_core("stopped", &parsed, &Play::All, &free, &running, &start).unwrap();
        assert_eq!(r, PlayStarted { stories: 2, added: vec![], skipped: vec![] });
        assert_eq!(got.borrow().clone(), Some(ids(&["A", "B"])));
        let parsed = parse_component_stories(&paths).unwrap();
        let r = play_core("stopped", &parsed, &Play::Named(ids(&["A"])), &free, &running, &start).unwrap();
        assert_eq!(r, PlayStarted { stories: 2, added: ids(&["B"]), skipped: vec![] });
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn a_provisional_name_never_reuses_a_delivered_feature() {
        let (paths, dir) = play_fixture("delivered", &[
            ("L", "status: ready\nlabels: [Ops]\n"),
            ("T", "status: ready\nfeature: \"Trips\"\n"),
            ("U", "status: ready\nlabels: [Trips]\n"),
        ]);
        let root = Path::new(&paths[0]);
        let features_dir = root.join(".mezkaa").join("features");
        std::fs::create_dir_all(&features_dir).unwrap();
        // `ops` has a PR record; `trips` a branch marker from an earlier run.
        std::fs::write(features_dir.join("ops.json"), "{}").unwrap();
        std::fs::write(features_dir.join("trips.branch"), "feature/trips\n").unwrap();
        let parsed = parse_component_stories(&paths).unwrap();
        let taken = |_: &stories::ParsedStory, slug: &str| features::slug_taken(root, slug);
        play_core("stopped", &parsed, &Play::All, &taken, &idle, &|_, _| Ok(())).unwrap();
        let feature = |id: &str| stories::parse_story_file(&dir.join(format!("{id}.md"))).unwrap().frontmatter.feature;
        assert_eq!(feature("L").as_deref(), Some("L"), "the delivered label gives a fresh name of its own");
        assert_eq!(feature("U").as_deref(), Some("U"), "a label naming a delivered feature is fresh too");
        assert_eq!(feature("T").as_deref(), Some("Trips"), "a feature already in the file is kept");
        // Only the feature that was in the file before Play locks.
        let board = build_group_board(&parse_component_stories(&paths).unwrap(), None).unwrap();
        let want: HashSet<String> = ["T".to_string()].into();
        assert_eq!(locked_stories(&board, &paths), want);
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn a_provisional_name_never_adopts_an_existing_branch() {
        let (paths, dir) = play_fixture("userbranch", &[
            ("B", "status: ready\nlabels: [ops]\n"),
            ("Q", "status: ready\n"),
        ]);
        let root = PathBuf::from(&paths[0]);
        git_in(&root, &["init", "-q", "-b", "main"]);
        git_in(&root, &["config", "user.email", "t@t.dev"]);
        git_in(&root, &["config", "user.name", "Test"]);
        let base = commit_file(&root, "a.txt");
        // The user's own branches: `feature/ops`, `feature/b` and a fetched `feature/q`.
        git_in(&root, &["branch", "feature/ops"]);
        git_in(&root, &["branch", "feature/b"]);
        git_in(&root, &["update-ref", "refs/remotes/origin/feature/q", &base]);
        assert!(features::slug_taken(&root, "ops") && features::slug_taken(&root, "q"));
        assert!(!features::slug_taken(&root, "b-2"));
        let parsed = parse_component_stories(&paths).unwrap();
        let taken = |s: &stories::ParsedStory, slug: &str| {
            s.frontmatter.components().iter().any(|c| {
                features::slug_taken(Path::new(&orchestrator::resolve_component_root(c, &paths)), slug)
            })
        };
        play_core("stopped", &parsed, &Play::All, &taken, &idle, &|_, _| Ok(())).unwrap();
        let feature = |id: &str| stories::parse_story_file(&dir.join(format!("{id}.md"))).unwrap().frontmatter.feature;
        assert_eq!(feature("B").as_deref(), Some("B-2"), "the label's and the id's branches exist: a short suffix");
        assert_eq!(feature("Q").as_deref(), Some("Q-2"));
        // Pre-flight's foreign-branch check has nothing to refuse.
        let board = build_group_board(&parse_component_stories(&paths).unwrap(), None).unwrap();
        assert!(delivery::foreign_feature_branches(&feature_roots(&board, &paths), &delivery::DeliveryContext::default()).is_empty());
        assert!(locked_stories(&board, &paths).is_empty());
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn a_replayed_story_whose_feature_branch_exists_stays_locked() {
        let (paths, dir) = play_fixture("replay", &[("R", "status: ready\nfeature: \"Checkout\"\nlabels: [ops]\n")]);
        let root = Path::new(&paths[0]);
        std::fs::create_dir_all(root.join(".mezkaa/features")).unwrap();
        std::fs::write(root.join(".mezkaa/features/checkout.branch"), "feature/checkout\n").unwrap();
        let parsed = parse_component_stories(&paths).unwrap();
        let taken = |_: &stories::ParsedStory, slug: &str| features::slug_taken(root, slug);
        play_core("stopped", &parsed, &Play::All, &taken, &idle, &|_, _| Ok(())).unwrap();
        let read = stories::parse_story_file(&dir.join("R.md")).unwrap().frontmatter;
        assert_eq!(read.feature.as_deref(), Some("Checkout"), "an earlier run's feature stays");
        let board = build_group_board(&parse_component_stories(&paths).unwrap(), None).unwrap();
        let want: HashSet<String> = ["R".to_string()].into();
        assert_eq!(locked_stories(&board, &paths), want);
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn start_refusal_texts_point_at_ready_and_play() {
        assert_eq!(NO_READY_STORIES, "no ready stories — set the ticket to Ready, then press ▶");
        assert!(!NO_READY_STORIES.contains("Review & Approve"));
    }

    #[test]
    fn board_with_selection_keeps_only_selected_ready_loops_and_their_split_phases() {
        let (paths, dir) = play_fixture("board_sel", &[
            ("R1", "feature: F\nstatus: ready\n"),
            ("R2", "feature: F\nstatus: ready\n"),
            ("IP", "feature: F\nstatus: in_progress\n"),
            ("S-2", "feature: F\nstatus: split\n"),
            ("S-2-P1", "feature: F\nstatus: ready\nsplit_from: S-2\n"),
            ("S-2-P2", "feature: F\nstatus: ready\nsplit_from: S-2\n"),
            ("D", "feature: F\nstatus: done\n"),
            ("NH", "feature: F\nstatus: needs_human\n"),
        ]);
        let parsed = parse_component_stories(&paths).unwrap();
        let on = |sel: Option<&[String]>| {
            let mut v: Vec<String> = build_group_board(&parsed, sel).unwrap().into_iter().map(|l| l.id).collect();
            v.sort();
            v
        };
        assert_eq!(on(None), ids(&["D", "IP", "NH", "R1", "R2", "S-2-P1", "S-2-P2"]), "no selection: as before");
        // A selected split parent brings its phases; unselected Ready loops (an
        // interrupted one too) leave; done and parked stay as dependency context.
        assert_eq!(on(Some(&ids(&["R1", "S-2"]))), ids(&["D", "NH", "R1", "S-2-P1", "S-2-P2"]));
        // A phase selected by its own id comes alone.
        assert_eq!(on(Some(&ids(&["S-2-P2"]))), ids(&["D", "NH", "S-2-P2"]));
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    fn dl(id: &str, feature: &str, comps: &[&str], phase: orchestrator::Phase) -> orchestrator::StoryLoop {
        orchestrator::StoryLoop { id: id.into(), title: id.into(), file: String::new(),
            components: comps.iter().map(|c| c.to_string()).collect(), depends_on: vec![], priority: 1,
            order: 0, phase, iter: 0, author: None, prior_status: "ready".into(), decisions: 0,
            continuation: None, feature: feature.into(), stacked_on: vec![], retry: Default::default(),
            attempts: vec![], avoid_engine: None, fix_issues: vec![], judge_pending: None, repairs: vec![], grants: vec![], consult_pending: None, spent_secs: 0, spent_usd: 0.0, findings: vec![], subagent: None, plan_rank: None, inferred: vec![], alone: false, conflicts: vec![], assigned_author: None, assigned_reviewer: None, merge_feature: false, consult_retried: false, owner_note: None, swap_engine: None, answer_grant: None, waiting_on: vec![], answered: false, feedback_round: None, shots: vec![] }
    }

    #[test]
    fn delivery_plan_lists_each_merged_component_once_and_needs_trusted_origins() {
        use orchestrator::Phase::*;
        let paths = vec!["/p/app".to_string(), "/p/api".to_string(), "/p/web".to_string()];
        let loops = vec![
            dl("S1", "f", &["app"], InReview),
            dl("S2", "f", &["/p/api", "app"], InReview),
            dl("S3", "f", &["web"], Parked("x".into())),
            dl("X1", "g", &["web"], InReview),
        ];
        let mut ctx = delivery::DeliveryContext::default();
        for (root, url) in [("/p/app", "git@github.com:o/app.git"), ("/p/api", "https://github.com/o/api")] {
            ctx.base_names.insert(root.into(), "main".into());
            ctx.urls.insert(root.into(), url.into());
        }
        let plan = delivery_plan("f", &loops, &paths, &ctx).unwrap();
        assert_eq!(plan, vec![
            ("/p/app".to_string(), "main".to_string(), "git@github.com:o/app.git".to_string()),
            ("/p/api".to_string(), "main".to_string(), "https://github.com/o/api".to_string()),
        ], "app once despite two stories; web (parked story only) left out");

        assert_eq!(delivery_plan("g", &loops, &paths, &ctx).unwrap_err(),
            "no trusted origin for /p/web; run pre-flight");
        let mut no_base = ctx.clone();
        no_base.base_names.remove("/p/api");
        assert!(delivery_plan("f", &loops, &paths, &no_base).unwrap_err().contains("/p/api"));
        assert!(delivery_plan("f", &loops, &paths, &delivery::DeliveryContext::default()).is_err(),
            "until pre-flight fills the context nothing is delivered");
    }

    #[test]
    fn deliver_ready_without_preflight_fails_each_feature_once_and_holds_its_dependents() {
        use orchestrator::Phase::*;
        let mut b = dl("B1", "b", &["app"], InReview);
        b.stacked_on = vec!["a".into()];
        let board = std::sync::Arc::new(Mutex::new(vec![dl("A1", "a", &["app"], InReview), b]));
        let paths = vec!["/p/app".to_string()];
        let (mut delivered, mut failed, mut quiet) = (HashSet::new(), HashSet::new(), HashSet::new());
        let mut events: Vec<orchestrator::JudgeEvent> = Vec::new();
        let ctx = delivery::DeliveryContext::default();
        deliver_ready(&board, &mut delivered, &mut failed, &mut quiet, &ctx, &paths, &mut |e| events.push(e));
        let got: Vec<(&str, &str, &str)> = events.iter()
            .map(|e| (e.kind.as_str(), e.feature.as_deref().unwrap_or(""), e.reason.as_deref().unwrap_or("")))
            .collect();
        assert_eq!(got, vec![
            ("pr_failed", "a", "no trusted origin for /p/app; run pre-flight"),
            ("pr_failed", "b", "waits for feature/a, whose delivery failed"),
        ]);
        let both: HashSet<String> = ["a".to_string(), "b".to_string()].into();
        assert_eq!((&delivered, &failed), (&both, &both));
        events.clear();
        deliver_ready(&board, &mut delivered, &mut failed, &mut quiet, &ctx, &paths, &mut |e| events.push(e));
        assert!(events.is_empty(), "each feature is tried once per session");
    }

    #[test]
    fn only_a_pr_delivery_changed_raises_a_notice() {
        let ev = || orchestrator::JudgeEvent::pr_opened("F", "app", "https://github.com/o/app/pull/1", true);
        assert!(raises_pr_notice(&ev()), "an updated PR that changed");
        assert!(raises_pr_notice(&orchestrator::JudgeEvent::pr_opened("F", "app", "u", false)), "a new PR");
        assert!(!raises_pr_notice(&ev().unchanged()), "an unchanged PR stays quiet");
        assert!(!raises_pr_notice(&orchestrator::JudgeEvent::nothing_to_deliver("F", features::NOTHING_TO_DELIVER)));
        assert!(!raises_pr_notice(&orchestrator::JudgeEvent::pr_failed("F", "boom")), "a failure has its own path");
    }

    #[test]
    fn deliver_ready_fails_fully_parked_features_and_cycles_and_holds_their_dependents() {
        use orchestrator::Phase::*;
        let stacked = |mut l: orchestrator::StoryLoop, on: &str| { l.stacked_on = vec![on.into()]; l };
        let board = std::sync::Arc::new(Mutex::new(vec![
            dl("P1", "p", &["app"], Parked("merge conflict".into())),
            dl("P2", "p", &["app"], Errored),
            stacked(dl("Q1", "q", &["app"], InReview), "p"),
            stacked(dl("R1", "r", &["app"], InReview), "q"),
            stacked(dl("A1", "a", &["app"], InReview), "b"),
            stacked(dl("B1", "b", &["app"], InReview), "a"),
            stacked(dl("C1", "c", &["app"], InReview), "a"),
        ]));
        let paths = vec!["/p/app".to_string()];
        let (mut delivered, mut failed, mut quiet) = (HashSet::new(), HashSet::new(), HashSet::new());
        let mut events: Vec<orchestrator::JudgeEvent> = Vec::new();
        deliver_ready(&board, &mut delivered, &mut failed, &mut quiet, &delivery::DeliveryContext::default(), &paths,
            &mut |e| events.push(e));
        let got: Vec<(&str, &str, &str)> = events.iter()
            .map(|e| (e.kind.as_str(), e.feature.as_deref().unwrap_or(""), e.reason.as_deref().unwrap_or("")))
            .collect();
        // The all-parked feature had nothing to deliver: a quiet skip, no
        // `pr_failed` (so no notice, incident or alert), yet still failed for
        // the session, so the feature stacked on it is held back.
        // What is stacked on it, and on that, is held back quietly too; a
        // dependent of a feature whose delivery really failed still fails.
        assert_eq!(got, vec![
            ("pr_failed", "a", "feature dependency cycle: a → b → a"),
            ("pr_failed", "b", "feature dependency cycle: b → a → b"),
            ("pr_skipped", "p", "no stories finished; nothing to deliver"),
            ("pr_failed", "c", "waits for feature/a, whose delivery failed"),
            ("pr_skipped", "q", "waits for feature/p, which has nothing to deliver yet"),
            ("pr_skipped", "r", "waits for feature/q, which has nothing to deliver yet"),
        ]);
        let all: HashSet<String> = ["a", "b", "c", "p", "q", "r"].map(String::from).into();
        assert_eq!((&delivered, &failed), (&all, &all));
        events.clear();
        deliver_ready(&board, &mut delivered, &mut failed, &mut quiet, &delivery::DeliveryContext::default(), &paths,
            &mut |e| events.push(e));
        assert!(events.is_empty(), "each feature is reported once");
    }

    /// A feature whose all-parked dependency failed in an earlier call of
    /// the session (nothing to deliver then) is held back quietly too.
    #[test]
    fn deliver_ready_holds_a_dependent_quietly_in_a_later_call() {
        use orchestrator::Phase::*;
        let stacked = |mut l: orchestrator::StoryLoop, on: &str| { l.stacked_on = vec![on.into()]; l };
        let board = std::sync::Arc::new(Mutex::new(vec![
            dl("P1", "p", &["app"], Parked("merge conflict".into())),
            stacked(dl("Q1", "q", &["app"], Ready), "p"),
        ]));
        let paths = vec!["/p/app".to_string()];
        let (mut delivered, mut failed, mut quiet) = (HashSet::new(), HashSet::new(), HashSet::new());
        let mut events: Vec<orchestrator::JudgeEvent> = Vec::new();
        let ctx = delivery::DeliveryContext::default();
        deliver_ready(&board, &mut delivered, &mut failed, &mut quiet, &ctx, &paths, &mut |e| events.push(e));
        assert_eq!(events.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(), ["pr_skipped"]);
        board.lock().unwrap()[1].phase = InReview;
        events.clear();
        deliver_ready(&board, &mut delivered, &mut failed, &mut quiet, &ctx, &paths, &mut |e| events.push(e));
        let got: Vec<(&str, &str, &str)> = events.iter()
            .map(|e| (e.kind.as_str(), e.feature.as_deref().unwrap_or(""), e.reason.as_deref().unwrap_or("")))
            .collect();
        assert_eq!(got, vec![("pr_skipped", "q", "waits for feature/p, which has nothing to deliver yet")]);
        assert!(failed.contains("q"), "still held back for the session");
    }

    /// The session keeps the quietly failed features: a feature stacked on
    /// one held back quietly in an earlier call is held back quietly too,
    /// and one whose dependency really failed stays loud in a later call.
    #[test]
    fn deliver_ready_keeps_the_quiet_ones_for_the_session() {
        use orchestrator::Phase::*;
        let stacked = |mut l: orchestrator::StoryLoop, on: &[&str]| { l.stacked_on = on.iter().map(|s| s.to_string()).collect(); l };
        let board = std::sync::Arc::new(Mutex::new(vec![
            dl("P1", "p", &["app"], Parked("merge conflict".into())),
            stacked(dl("Q1", "q", &["app"], InReview), &["p"]),
            stacked(dl("R1", "r", &["app"], Ready), &["q"]),
            dl("A1", "a", &["app"], InReview),
            stacked(dl("B1", "b", &["app"], Ready), &["a"]),
            // One dependency failed quietly, the other really failed: the reason names the real one.
            stacked(dl("D1", "d", &["app"], Ready), &["p", "a"]),
        ]));
        let paths = vec!["/p/app".to_string()];
        let (mut delivered, mut failed, mut quiet) = (HashSet::new(), HashSet::new(), HashSet::new());
        let mut events: Vec<orchestrator::JudgeEvent> = Vec::new();
        let ctx = delivery::DeliveryContext::default();
        let got = |events: &[orchestrator::JudgeEvent]| -> Vec<(String, String, String)> {
            events.iter()
                .map(|e| (e.kind.clone(), e.feature.clone().unwrap_or_default(), e.reason.clone().unwrap_or_default()))
                .collect()
        };
        let row = |k: &str, f: &str, r: &str| (k.to_string(), f.to_string(), r.to_string());
        deliver_ready(&board, &mut delivered, &mut failed, &mut quiet, &ctx, &paths, &mut |e| events.push(e));
        assert_eq!(got(&events), vec![
            row("pr_skipped", "p", "no stories finished; nothing to deliver"),
            row("pr_failed", "a", "no trusted origin for /p/app; run pre-flight"),
            row("pr_skipped", "q", "waits for feature/p, which has nothing to deliver yet"),
        ]);
        let pq: HashSet<String> = ["p", "q"].map(String::from).into();
        assert_eq!(quiet, pq);
        // Later in the session r's, b's and d's tickets finish.
        for l in board.lock().unwrap().iter_mut().filter(|l| ["R1", "B1", "D1"].contains(&l.id.as_str())) {
            l.phase = InReview;
        }
        events.clear();
        deliver_ready(&board, &mut delivered, &mut failed, &mut quiet, &ctx, &paths, &mut |e| events.push(e));
        assert_eq!(got(&events), vec![
            row("pr_failed", "b", "waits for feature/a, whose delivery failed"),
            row("pr_failed", "d", "waits for feature/a, whose delivery failed"),
            row("pr_skipped", "r", "waits for feature/q, which has nothing to deliver yet"),
        ]);
        assert!(failed.contains("r") && quiet.contains("r") && !quiet.contains("b") && !quiet.contains("d"));
    }

    /// W3: ▶'s "every ready ticket" (`Play::All`) is built in one place,
    /// `play_run` with no selection; an answer's Start names its tickets.
    #[test]
    fn every_ready_ticket_is_asked_for_only_by_play_run() {
        let src = include_str!("lib.rs");
        let code = src.split("\nmod tests").next().unwrap();
        let built: Vec<&str> = code
            .lines()
            .map(str::trim)
            .filter(|l| l.contains("Play::All") && !l.starts_with("//") && !l.starts_with("Play::All =>"))
            .collect();
        assert_eq!(built, ["let r = play_blocking(group_id, story_ids.map_or(Play::All, Play::Named), app.clone());"]);
        assert!(fn_text(code, "play_run").contains("story_ids.map_or(Play::All, Play::Named)"));
        let own = method_text(code, "impl answer_run::AnswerDeps for AppAnswers {", "start");
        assert!(own.starts_with("fn start(&self, group_id: i64, ids: Vec<String>)"), "{own}");
        assert!(own.contains("Play::Named(ids)"), "{own}");
    }

    /// Spec §9.3 and §9.1: a PR update names the feedback round it carried,
    /// and checks its project on a thread of its own (never the run's thread),
    /// which settles the round and posts its summary.
    #[test]
    fn a_pr_update_names_its_round_and_checks_its_project_off_the_run() {
        let src = include_str!("lib.rs");
        let code = src.split("\nmod tests").next().unwrap();
        let start = fn_text(code, "start_orchestration_blocking");
        let branch = &start[start.find("} else if raises_pr_notice(ev) {").unwrap()..start.find("} else if ev.kind == \"machine_paused\" {").unwrap()];
        assert!(branch.contains("feedback_run::round_of_update(&AppFeedback(app_notify.clone()), group_id, feature, ev.tickets.as_deref().unwrap_or(&[]));"));
        assert!(branch.contains("                        round,\n"));
        assert!(branch.find("tell(&app_notify").unwrap() < branch.find("check_after_update(&app_notify, group_id);").unwrap(), "after the notice");
        assert_eq!(code.matches("check_after_update(").count(), 2, "the definition and the notice branch");
        let helper = fn_text(code, "check_after_update");
        let spawn = helper.find("std::thread::spawn(move || {").expect("a thread of its own");
        let check = helper.find("feedback_run::check_project(&AppFeedback(app), &feedback_run::GATE, group_id, feedback_run::Trigger::AfterUpdate);").unwrap();
        assert!(spawn < check, "the check runs on the spawned thread");
        assert_eq!(code.matches("Trigger::AfterUpdate").count(), 1);
    }

    /// W4: a delivery that changed nothing is marked `unchanged` on its
    /// `pr_opened`, and the run's notice branch asks `raises_pr_notice`.
    #[test]
    fn an_unchanged_delivery_is_marked_and_the_notice_branch_checks_it() {
        let src = include_str!("lib.rs");
        let code = src.split("\nmod tests").next().unwrap();
        let deliver = fn_text(code, "deliver_ready");
        assert!(deliver.contains("emit(if done.unchanged.contains(&r.component) { ev.unchanged() } else { ev });"));
        assert_eq!(code.matches("raises_pr_notice(").count(), 2, "the definition and the notice branch");
        let start = fn_text(code, "start_orchestration_blocking");
        assert!(start.contains("} else if raises_pr_notice(ev) {"));
        assert!(!start.contains("ev.kind == \"pr_opened\""), "no other path raises a PR notice");
    }

    const SUMMARY_IMPL: &str = "impl pr_summary_run::SummaryDeps for AppSummary {";

    /// PR descriptions: the summary run is the closed read-only run (`roadmap_engine_run`, whose
    /// argv only `roadmap_argv` builds) in `<app data>/pr-summary/`, removed and made again
    /// before each run (never a checkout), bounded to 600 s with a 180 s stall. Nothing else in
    /// this file builds a roadmap argv.
    #[test]
    fn the_pr_summary_runs_only_through_the_closed_reader() {
        let code = lib_code();
        let run = method_text(code, SUMMARY_IMPL, "run");
        assert!(run.contains("roadmap_engine_run("), "{run}");
        for other in ["agent_argv(", "chat_argv(", "research_argv(", "review_argv(", "research_engine_run(", "engine_argv(",
                      "run_engine_observed"] {
            assert!(!run.contains(other), "{other} in AppSummary::run");
        }
        assert_eq!(code.matches("roadmap_argv(").count(), 2, "the existing count holds");
        let at = |w: &str| run.find(w).unwrap_or_else(|| panic!("{w} in {run}"));
        assert!(run.contains(".app_data_dir()"), "{run}");
        assert!(run.contains(".join(\"pr-summary\")"), "{run}");
        assert!(at("remove_dir_all(") < at("create_dir_all("), "removed, then made again");
        assert!(at("create_dir_all(") < at("roadmap_engine_run("), "the folder is ready before the run");
        assert!(run.contains("timeout: std::time::Duration::from_secs(600)"), "{run}");
        assert!(run.contains("stall: Some(std::time::Duration::from_secs(180))"), "{run}");
        assert_eq!(code.matches("struct AppSummary(").count(), 1);
        // The deps' one production construction is the notice branch's and the refresh thread's.
        assert_eq!(code.matches("AppSummary(app").count(), 2, "the notice branch and the refresh thread");
        // GitHub: the delivery's own `gh`, or the test copy's refusal.
        let gh = method_text(code, SUMMARY_IMPL, "gh");
        assert!(gh.contains("uitest::refuse_github()"), "{gh}");
        assert!(gh.contains("&pulls::TimedGh"), "bounded, as the screen's reads: {gh}");
        assert!(!gh.contains("RealGh"), "{gh}");
        // Ruling R9: every refusal before the run is transient; a stop or a quit too.
        assert!(run.contains("crate::uitest::refuse_run().map_err(pr_summary_run::RunError::Quit)?;"), "{run}");
        assert!(run.contains("SUMMARY_SLOT.open().map_err(pr_summary_run::RunError::Quit)?;"), "{run}");
        assert!(run.contains("summary_reply(engine, &run, SUMMARY_SLOT.open().is_err())"), "{run}");
        assert!(!run[..at("roadmap_engine_run(")].contains("RunError::Failed"), "a refusal before the run is shown on the PR");
    }

    /// PR descriptions: no summary work on the run's thread. Delivery only composes and edits;
    /// the job is queued from the `pr_opened` notice branch, beside `check_after_update`, only
    /// for a delivery that moved something (`raises_pr_notice`), and runs on the queue's own
    /// worker. The launch and Refresh passes run on a thread of their own.
    #[test]
    fn the_pr_summary_starts_off_the_run_thread() {
        let code = lib_code();
        let start = fn_text(code, "start_orchestration_blocking");
        let call = &start[start.find("deliver_ready(\n").expect("the run loop delivers")..];
        let call = &call[..call.find(");\n").unwrap()];
        assert!(!call.contains("summarize("), "{call}");
        let deliver = fn_text(code, "deliver_ready");
        for w in ["pr_summary_run::", "summarize(", "AppSummary"] {
            assert!(!deliver.contains(w), "{w} in deliver_ready");
        }
        assert!(!code.contains("summarize("), "the job runs only on the queue's worker or the refresh thread");
        let branch = &start[start.find("} else if raises_pr_notice(ev) {").unwrap()..start.find("} else if ev.kind == \"machine_paused\" {").unwrap()];
        assert!(branch.contains("check_after_update(&app_notify, group_id);"), "{branch}");
        assert!(
            branch.contains("pr_summary_run::start(std::sync::Arc::new(AppSummary(app_notify.clone())), vec![key]);"),
            "{branch}"
        );
        assert_eq!(code.matches("pr_summary_run::start(").count(), 1, "only after a delivery that moved something");
        // The launch and Refresh passes: one call, on a thread of its own.
        assert_eq!(code.matches("pr_summary_run::refresh_project(").count(), 1);
        let later = fn_text(code, "refresh_summaries_later");
        assert!(
            later.find("std::thread::Builder::new()").unwrap() < later.find("pr_summary_run::refresh_project(").unwrap(),
            "{later}"
        );
        let run = &code[code.find("pub fn run() {").unwrap()..];
        let at = |w: &str| run.find(w).unwrap_or_else(|| panic!("{w} in run()"));
        // Ruling R16: the launch pass leaves a stored failure alone; the user's Refresh retries it.
        assert!(at("feedback_run::at_launch(") < at("refresh_summaries_later(app.handle(), all_project_ids(app.handle()), false);"));
        let refresh = fn_text(code, "feedback_refresh");
        let check = refresh.find("feedback_run::check_project(").unwrap();
        assert!(check < refresh.find("refresh_summaries_later(&app_later, vec![group_id], true);").unwrap(), "{refresh}");
        assert_eq!(code.matches("refresh_summaries_later(").count(), 3, "the definition, the launch and Refresh");
    }

    fn summary_git(d: &Path, args: &[&str]) {
        git::run_git(d, &args.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap();
    }

    /// A component folder `<test>/<name>` with `origin` on github.com as `o/<name>`.
    fn summary_component(test: &str, name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mezkaa_lib_summary_{test}_{}", std::process::id())).join(name);
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        summary_git(&d, &["init", "-q", "-b", "main"]);
        summary_git(&d, &["remote", "add", "origin", &format!("https://github.com/o/{name}.git")]);
        d
    }

    fn summary_record(repo: &str, n: u32) -> delivery::PrRecord {
        delivery::PrRecord {
            component: "c".into(),
            repo: repo.into(),
            url: format!("https://github.com/{repo}/pull/{n}"),
            base: "main".into(),
            incomplete: false,
            tickets: vec![],
            title: "T".into(),
            body_rest: "## Stories\n".into(),
            body_hash: String::new(),
            default_base: String::new(),
        }
    }

    struct StateGh {
        calls: Mutex<Vec<Vec<String>>>,
    }

    impl delivery::Gh for StateGh {
        fn run(&self, args: &[String]) -> Result<String, String> {
            self.calls.lock().unwrap().push(args.to_vec());
            match args.get(2).map(String::as_str) {
                Some("https://github.com/o/app/pull/1") => Ok("OPEN\n".into()),
                Some("https://github.com/o/app/pull/2") => Ok("MERGED".into()),
                Some("https://github.com/o/api/pull/3") => Ok("OPEN".into()),
                _ => Err("no".into()),
            }
        }
    }

    /// Review focus 4 and the safety rule on foreign PRs: the launch and Refresh pass works only
    /// on a component's own PRs whose state reads `OPEN`; a merged or closed one, one whose
    /// state cannot be read and one of another repository are left out, and the foreign one is
    /// never even read.
    #[test]
    fn the_summary_pass_takes_only_open_prs_of_each_components_repository() {
        let (app, api) = (summary_component("open", "app"), summary_component("open", "api"));
        delivery::save_pr_record(&app, "open", &summary_record("o/app", 1)).unwrap();
        delivery::save_pr_record(&app, "merged", &summary_record("o/app", 2)).unwrap();
        delivery::save_pr_record(&app, "unread", &summary_record("o/app", 9)).unwrap();
        delivery::save_pr_record(&app, "foreign", &summary_record("evil/x", 4)).unwrap();
        delivery::save_pr_record(&app, "elsewhere", &summary_record("o/api", 3)).unwrap();
        delivery::save_pr_record(&api, "other", &summary_record("o/api", 3)).unwrap();
        let gh = StateGh { calls: Mutex::new(vec![]) };
        let paths = vec![app.to_string_lossy().into_owned(), api.to_string_lossy().into_owned()];
        let keys = summary_open_prs(7, &paths, &gh);
        assert_eq!(
            keys,
            vec![
                pr_summary_run::PrKey { group_id: 7, root: app.clone(), slug: "open".into() },
                pr_summary_run::PrKey { group_id: 7, root: api.clone(), slug: "other".into() },
            ]
        );
        let calls = gh.calls.lock().unwrap().clone();
        assert!(calls.iter().all(|c| c[..2] == ["pr".to_string(), "view".to_string()] && c.ends_with(&[".state".to_string()])), "{calls:?}");
        assert!(!calls.iter().any(|c| c.iter().any(|a| a.contains("evil/x"))), "a foreign PR was read: {calls:?}");
        assert!(!calls.iter().any(|c| c[2] == "https://github.com/o/api/pull/3" && c[4] == "o/app"), "{calls:?}");
        assert!(calls.iter().any(|c| c[2] == "https://github.com/o/app/pull/1" && c[4] == "o/app"), "{calls:?}");
        let _ = std::fs::remove_dir_all(app.parent().unwrap());
    }

    /// The job's key after a delivery: the component the event names among the session's paths
    /// (by folder name, as delivery names it), whose saved record is the event's PR.
    #[test]
    fn the_summary_key_is_the_events_component_and_pr() {
        let (app, api) = (summary_component("key", "app"), summary_component("key", "api"));
        delivery::save_pr_record(&app, "scan-folders", &summary_record("o/app", 1)).unwrap();
        let paths = vec![api.to_string_lossy().into_owned(), app.to_string_lossy().into_owned()];
        let app_name = app.file_name().unwrap().to_string_lossy().into_owned();
        let key = summary_key(3, &paths, &app_name, "Scan folders", "https://github.com/o/app/pull/1");
        assert_eq!(key, Some(pr_summary_run::PrKey { group_id: 3, root: app.clone(), slug: "scan-folders".into() }));
        // Another PR's URL, an unknown component or feature: no job.
        assert_eq!(summary_key(3, &paths, &app_name, "Scan folders", "https://github.com/o/app/pull/2"), None);
        assert_eq!(summary_key(3, &paths, "nope", "Scan folders", "https://github.com/o/app/pull/1"), None);
        assert_eq!(summary_key(3, &paths, &app_name, "Other", "https://github.com/o/app/pull/1"), None);
        let _ = std::fs::remove_dir_all(app.parent().unwrap());
    }

    /// A summary run's end (rulings R9, R14, R15): the reply only on a clean exit; a run's own
    /// failure is stored and shown by its kind alone, the detail kept for the local log; a
    /// stop, or any end once Mezkaa is closing, is a quit; a rate limit, the network or a
    /// sign-in is a blip.
    #[test]
    fn a_summary_run_that_did_not_end_well_is_one_line() {
        use pr_summary_run::{FailKind, RunError};
        let run = |exit: engine::RunExit| engine::EngineRun { exit, output: "reply".into(), signals: outcome::StreamSignals::default() };
        assert_eq!(summary_reply("codex", &run(engine::RunExit::Ok), false), Ok("reply".to_string()));
        assert!(matches!(summary_reply("codex", &run(engine::RunExit::TimedOut), false), Err(RunError::Failed(FailKind::TimedOut, _))));
        let stalled = summary_reply("codex", &run(engine::RunExit::Stalled { silent_secs: 180 }), false);
        assert!(matches!(stalled, Err(RunError::Failed(FailKind::Stalled, _))), "{stalled:?}");
        let Err(RunError::Failed(kind, detail)) =
            summary_reply("claude", &run(engine::RunExit::SpawnFailed("no\n/opt/bin/claude".into())), false)
        else {
            panic!("a run that did not start is its own outcome")
        };
        assert_eq!(kind, FailKind::CouldNotStart);
        assert!(!detail.contains('\n') && detail.contains("did not start"), "the detail is for the log: {detail}");
        let crashed = summary_reply("codex", &run(engine::RunExit::Failed("x\ny".into())), false);
        assert!(matches!(crashed, Err(RunError::Failed(FailKind::Crashed, _))), "{crashed:?}");
        // A quit or a stop never reaches the PR.
        assert!(matches!(summary_reply("codex", &run(engine::RunExit::Cancelled), false), Err(RunError::Quit(_))));
        assert!(matches!(summary_reply("agy", &run(engine::RunExit::Failed("killed".into())), true), Err(RunError::Quit(_))));
        assert_eq!(summary_reply("codex", &run(engine::RunExit::Ok), true), Ok("reply".to_string()), "a finished reply is kept");
        // Blips: the network, and Antigravity signed out.
        assert!(matches!(summary_reply("codex", &run(engine::RunExit::Unreachable { secs: 90 }), false), Err(RunError::Transient(_))));
        let signed_out = summary_reply("agy", &run(engine::RunExit::SpawnFailed("refusing to run agy: not signed in".into())), false);
        assert!(matches!(signed_out, Err(RunError::Transient(_))), "{signed_out:?}");
    }

    /// Ruling R15: a rate limit, the network and a sign-in are blips, never stored; every other
    /// outcome is one of the five kinds, and no stored text carries a path, a time or stderr.
    #[test]
    fn a_summary_failure_is_a_kind_or_a_blip() {
        use outcome::WorkerOutcome as W;
        use pr_summary_run::{FailKind, RunError};
        for o in [
            W::RateLimited { resets_at: Some(1_700_000_000) },
            W::RateLimited { resets_at: None },
            W::Offline { detail: "connection refused".into() },
            W::AuthFailure { detail: "token expired".into() },
        ] {
            assert!(matches!(summary_failure(&o, false), RunError::Transient(_)), "{o:?}");
        }
        assert!(matches!(summary_failure(&W::Cancelled, false), RunError::Quit(_)));
        let cases = [
            (W::Timeout, false, FailKind::TimedOut),
            (W::Stalled { silent_secs: 200 }, false, FailKind::Stalled),
            (W::Crashed { detail: "/Users/me/.codex/x.log at 14:05: panic".into() }, false, FailKind::Crashed),
            (W::ContextExhausted, false, FailKind::Crashed),
            (W::TurnLimit, false, FailKind::Crashed),
            (W::PermissionDenied { detail: "Bash".into() }, false, FailKind::Crashed),
            (W::HookBlocked { detail: "/repo/.agents/hooks.json".into() }, true, FailKind::CouldNotStart),
            (W::Crashed { detail: "did not start: /opt/homebrew/bin/codex: not found".into() }, true, FailKind::CouldNotStart),
        ];
        for (o, spawn, want) in cases {
            let RunError::Failed(kind, _) = summary_failure(&o, spawn) else { panic!("{o:?} is not stored") };
            assert_eq!(kind, want, "{o:?}");
            let shown = kind.text();
            assert!(
                ["timed out", "stalled", "crashed", "could not start", "the answer had no readable summary"].contains(&shown),
                "{shown}"
            );
            assert!(!shown.contains('/') && !shown.contains(':') && !shown.chars().any(|c| c.is_ascii_digit()), "{shown}");
        }
    }

    /// Ruling R14: the summary job resolves only the Orchestrator (the brief's rule over the
    /// engines the build roles name), never every roadmap role, and keeps the roadmap's
    /// cached answer when there is one.
    #[test]
    fn the_summary_resolves_only_the_orchestrator() {
        let code = lib_code();
        let orch = method_text(code, SUMMARY_IMPL, "orchestrator");
        assert!(orch.contains("summary_orchestrator(&self.0, group_id)"), "{orch}");
        let f = fn_text(code, "summary_orchestrator");
        for banned in ["roadmap_deps(", ".engines(", "roadmap_engines_signed_in(", "roadmap_role_names("] {
            assert!(!f.contains(banned), "{banned} in summary_orchestrator: {f}");
        }
        assert!(f.contains("crate::uitest::refuse_run()?"), "{f}");
        assert!(f.contains("RoadmapEnginesState>().kept(group_id)"), "{f}");
        assert!(f.contains("installed_role_engines("), "{f}");
        let g = engine_roles::EngineRoles { orchestrator: "codex".into(), munazir: "claude".into(), ..Default::default() };
        let none = config::OrchestratorSettings::default();
        assert_eq!(orchestrator_over(&g, &none, &strings(&["claude", "codex"])), Ok("codex".to_string()));
        assert_eq!(orchestrator_over(&g, &none, &strings(&["claude"])), Ok("claude".to_string()));
        assert!(orchestrator_over(&g, &none, &[]).is_err());
        // The same Orchestrator the roadmap's engines name.
        let r = roadmap_engines_over(&g, &none, &strings(&["claude", "codex"])).unwrap();
        assert_eq!(orchestrator_over(&g, &none, &strings(&["claude", "codex"])), Ok(r.orchestrator));
    }

    fn summary_sleeper() -> engine::KillHandle {
        use std::os::unix::process::CommandExt;
        let child = std::process::Command::new("sleep").arg("30").process_group(0).spawn().unwrap();
        std::sync::Arc::new(Mutex::new(Some(child)))
    }

    /// Who owns the summary run's child: the slot, until the run ends. A quit kills it; a run
    /// that starts after the quit is killed as soon as its child exists, and refused before.
    #[test]
    fn a_quit_kills_the_summary_run_and_any_that_starts_after() {
        let slot = SummarySlot::default();
        assert!(slot.open().is_ok());
        let k = summary_sleeper();
        slot.set(k.clone());
        slot.quit();
        assert!(k.lock().unwrap().is_none(), "the running child was killed");
        assert!(slot.open().is_err(), "no run starts after a quit");
        let late = summary_sleeper();
        slot.set(late.clone());
        assert!(late.lock().unwrap().is_none(), "a child that appeared after the quit is killed at once");
        // A run that ended lets its child go: a quit then kills nothing it no longer owns.
        let s2 = SummarySlot::default();
        let done = summary_sleeper();
        s2.set(done.clone());
        s2.clear();
        s2.quit();
        assert!(done.lock().unwrap().is_some(), "a finished run's handle is not the slot's");
        engine::kill_run(&done);
    }

    /// Spec §11 rules 1 and 2: the gathering code (a check, the background
    /// pass, the checker and what they call) cannot write a ticket, start a
    /// run or change a tick.
    #[test]
    fn the_gathering_code_cannot_write_a_ticket_or_start() {
        let src = include_str!("feedback_run.rs");
        let code = src.split("\nmod tests").next().unwrap();
        for name in [
            "check_project", "check_all", "run_checker", "check_gated", "check_locked", "check_pr", "tell_found", "can_check",
            // A round's end: it stores ends and posts the summary, never more.
            "settle", "settle_open", "end_round", "drop_round", "post_summaries", "fill_links",
        ] {
            let body = fn_text(code, name);
            for banned in ["start(", "ticket_text", "ticket_body", "set_tick", "store_round", "next_ticket_id", "create_new"] {
                assert!(!body.contains(banned), "{name} holds {banned}");
            }
        }
    }

    #[test]
    fn preflight_roots_are_the_keys_feature_bases_and_delivery_look_up() {
        use orchestrator::Phase::*;
        let base = std::env::temp_dir().join(format!("mezkaa_roots_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (app, api) = (base.join("app"), base.join("api"));
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir_all(&api).unwrap();
        let paths = vec![app.to_string_lossy().to_string(), api.to_string_lossy().to_string()];
        // By basename, by the group's own path, and by a path spelled differently.
        let api_slash = format!("{}/", paths[1]);
        let board = vec![
            dl("S1", "f", &["app"], InReview),
            dl("S2", "f", &[paths[0].as_str(), ""], InReview),
            dl("S3", "f", &[api_slash.as_str()], InReview),
        ];
        let roots = board_roots(&board, &paths);
        assert_eq!(roots, vec![paths[0].clone(), api_slash.clone()]);
        // What pre-flight would fill: one entry per root it was given.
        let mut ctx = delivery::DeliveryContext::default();
        for r in &roots {
            ctx.urls.insert(r.clone(), "https://github.com/o/r".into());
            ctx.base_names.insert(r.clone(), "main".into());
            ctx.base_refs.insert(r.clone(), "refs/remotes/origin/main".into());
        }
        for c in board.iter().flat_map(|l| &l.components).filter(|c| !c.is_empty()) {
            // `RealSteps` looks feature bases up under this key.
            assert!(ctx.base_refs.contains_key(&orchestrator::resolve_component_root(c, &paths)), "{c}");
        }
        assert_eq!(delivery_plan("f", &board, &paths, &ctx).unwrap().len(), 2, "delivery finds every root");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn checks_are_needed_only_where_a_story_can_still_run() {
        use orchestrator::Phase::*;
        let paths = vec!["/p/app".to_string(), "/p/api".to_string(), "/p/web".to_string()];
        let board = vec![
            dl("S1", "f", &["app"], Ready),
            dl("S2", "f", &["api"], InReview),
            dl("S3", "f", &["web"], Parked("x".into())),
        ];
        let want: HashSet<String> = ["/p/app".to_string()].into();
        assert_eq!(check_roots(&board, &paths), want);
        assert_eq!(board_roots(&board, &paths).len(), 3, "delivery still covers every root");
    }

    /// Start's engine selection, end to end over the pure steps: the engines
    /// the roles name (`run_engines`), the signed-in ones among them (the
    /// probe, here `signed_in`), then the roles resolved over those with the
    /// first root's override (`engine_roles::resolve_with_notes`).
    fn session_roles(
        global: &engine_roles::EngineRoles,
        roots: &[String],
        cfg: &dyn Fn(&Path) -> Option<config::ProjectConfig>,
        signed_in: &[&str],
    ) -> (Vec<&'static str>, Result<orchestrator::Roles, String>) {
        let candidates = run_engines(global, roots, cfg);
        let auth: Vec<String> = candidates.iter().filter(|e| signed_in.contains(e)).map(|e| e.to_string()).collect();
        let project = cfg(Path::new(&roots[0])).map(|c| c.orchestrator).unwrap_or_default();
        (candidates, engine_roles::resolve_with_notes(global, &project, &auth).map(|(r, _)| r))
    }

    #[test]
    fn the_brief_and_intake_use_the_installed_engines_the_roles_name() {
        let v = |xs: &[&str]| xs.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let installed = v(&["claude", "codex", "agy"]);
        let global = engine_roles::EngineRoles {
            orchestrator: "codex".into(),
            munazir: "claude".into(),
            mohawer: String::new(),
            bahes: String::new(),
            naqed: String::new(),
            implementers: v(&["claude"]),
            reviewers: v(&["codex"]),
        };
        let none = config::OrchestratorSettings::default();
        assert_eq!(installed_role_engines(&global, &none, &installed), v(&["claude", "codex"]));
        assert_eq!(installed_role_engines(&global, &none, &v(&["claude"])), v(&["claude"]), "codex not installed");
        assert_eq!(installed_role_engines(&engine_roles::EngineRoles::default(), &none, &installed), installed, "no roles set");
        // The resolver then falls back over the ones that are signed in.
        let r = engine_roles::resolve_orchestrator_munazir(&global, &none, &v(&["claude"]));
        assert_eq!((r.orchestrator.as_str(), r.munazir.as_str()), ("claude", "claude"));
    }

    #[test]
    fn role_engines_run_even_when_a_component_enables_only_claude() {
        // Lumen cmp: `[engines] enabled = ["claude"]`, no role overrides.
        let cfg = |r: &Path| {
            let mut c = config::ProjectConfig::default();
            if r == Path::new("/p/cmp") {
                c.engines.enabled = vec!["claude".into()];
            }
            Some(c)
        };
        let v = |xs: &[&str]| xs.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let global = engine_roles::EngineRoles {
            orchestrator: "codex".into(),
            munazir: "claude".into(),
            mohawer: String::new(),
            bahes: String::new(),
            naqed: String::new(),
            implementers: v(&["claude"]),
            reviewers: v(&["codex"]),
        };
        let roots = v(&["/p/cmp"]);
        let (candidates, roles) = session_roles(&global, &roots, &cfg, &["claude", "codex"]);
        assert_eq!(candidates, vec!["claude", "codex"], "`enabled` is ignored: the roles name codex");
        let roles = roles.unwrap();
        assert_eq!(roles.reviewers, v(&["codex"]), "claude never reviews its own code");
        assert_eq!(roles.orchestrator, "codex");
        assert_eq!(roles.implementers, v(&["claude"]));
        // codex not signed in: Task 18's fallbacks over what is.
        let (_, roles) = session_roles(&global, &roots, &cfg, &["claude"]);
        let roles = roles.unwrap();
        assert_eq!((roles.orchestrator.as_str(), roles.munazir.as_str()), ("claude", "claude"));
        assert_eq!(roles.reviewers, v(&["claude"]), "every signed-in engine reviews (the single-engine warning)");
        assert_eq!(roles.implementers, v(&["claude"]));
        assert!(preflight::single_engine_info(&v(&["claude"])).is_some(), "the single-engine warning still shows");
        // A second touched root's override adds its engines; an unreadable config adds none.
        let cfg2 = |r: &Path| match r.to_str() {
            Some("/p/admin") => {
                let mut c = config::ProjectConfig::default();
                c.orchestrator.reviewers = v(&["agy"]);
                Some(c)
            }
            Some("/p/cmp") => cfg(r),
            _ => None,
        };
        assert_eq!(run_engines(&global, &v(&["/p/cmp", "/p/admin"]), &cfg2), vec!["claude", "codex", "agy"]);
        assert_eq!(run_engines(&global, &v(&["/p/broken"]), &cfg2), vec!["claude", "codex"]);
    }

    #[test]
    fn the_session_end_guard_runs_when_the_thread_panics() {
        let ran = std::sync::Arc::new(AtomicBool::new(false));
        let flag = ran.clone();
        let joined = std::thread::spawn(move || {
            let _end = OnDrop(Some(move || flag.store(true, Ordering::SeqCst)));
            panic!("session thread blew up");
        })
        .join();
        assert!(joined.is_err());
        assert!(ran.load(Ordering::SeqCst), "mode is reset even on a panic");
    }

    #[test]
    fn feature_roots_pair_each_feature_with_every_root_its_stories_touch_once() {
        use orchestrator::Phase::*;
        let paths = vec!["/p/app".to_string(), "/p/api".to_string()];
        let board = vec![
            dl("S1", "trips", &["app"], Ready),
            dl("S2", "trips", &["/p/app", "api", ""], InReview),
            dl("S3", "maps", &["api"], Ready),
            dl("L1", "", &["app"], Ready),
        ];
        let pair = |r: &str, f: &str| (r.to_string(), f.to_string());
        assert_eq!(feature_roots(&board, &paths),
            vec![pair("/p/app", "trips"), pair("/p/api", "trips"), pair("/p/api", "maps")]);
    }

    fn claude_listed(names: &[&str]) -> design_servers::DesignServers {
        let mut d = design_servers::DesignServers::new();
        design_servers::merge_listing(&mut d, "claude", &strings(names));
        d
    }

    #[test]
    fn card_mcp_reach_without_listing_is_none_with_note() {
        let note = "No design servers listed yet; built from the links' text only. Open Settings → Design servers.";
        assert_eq!(card_mcp_reach(true, &design_servers::DesignServers::new()), (sandbox::McpReach::None, Some(note)));
        // Only Codex listed: Claude still has no listing.
        let mut codex_only = design_servers::DesignServers::new();
        design_servers::merge_listing(&mut codex_only, "codex", &strings(&["figma"]));
        assert_eq!(card_mcp_reach(true, &codex_only), (sandbox::McpReach::None, Some(note)));
        assert_eq!(sandbox::mcp_denies(&card_mcp_reach(true, &codex_only).0), vec!["mcp__*"]);
    }

    #[test]
    fn card_mcp_reach_with_listing_is_design_only() {
        // Every name ever listed (`listed`), not only the last listing's (`now`), is denied unless ticked.
        let mut d = claude_listed(&["claude.ai Figma", "github", "penpot", "my-figma-clone"]);
        design_servers::set_tick(&mut d, "claude", "my-figma-clone", false);
        design_servers::merge_listing(&mut d, "claude", &strings(&["github"]));
        let (reach, note) = card_mcp_reach(true, &d);
        assert_eq!(note, None);
        assert_eq!(
            reach,
            sandbox::McpReach::DesignOnly {
                servers: strings(&["claude.ai Figma", "github", "penpot", "my-figma-clone"]),
                design: strings(&["claude.ai Figma", "penpot"]),
            }
        );
        assert_eq!(sandbox::mcp_denies(&reach), vec!["mcp__github", "mcp__my-figma-clone"]);
    }

    #[test]
    fn card_mcp_reach_without_design_is_none() {
        for d in [design_servers::DesignServers::new(), claude_listed(&["claude.ai Figma", "github"])] {
            assert_eq!(card_mcp_reach(false, &d), (sandbox::McpReach::None, None));
        }
    }

    #[test]
    fn board_has_design_needs_a_figma_file_or_frames_on_a_board_story() {
        use orchestrator::Phase::*;
        let parse = |src: &str| stories::parse_story_str(src).unwrap();
        let parsed = vec![
            parse("---\nid: A\ntitle: T\ndesign:\n  figma_file: https://figma.com/x\n---\nb\n"),
            parse("---\nid: B\ntitle: T\n---\nb\n"),
        ];
        assert!(board_has_design(&[dl("A", "f", &[], Ready)], &parsed));
        assert!(!board_has_design(&[dl("B", "f", &[], Ready)], &parsed));
    }

    #[test]
    fn one_story_has_a_design_with_a_figma_file_or_a_frame_only() {
        let fm = |src: &str| stories::parse_story_str(src).unwrap().frontmatter;
        assert!(stories::has_design(&fm("---\nid: A\ntitle: T\ndesign:\n  figma_file: https://figma.com/x\n---\nb\n")));
        assert!(stories::has_design(&fm("---\nid: A\ntitle: T\ndesign:\n  frames:\n    - name: Home\n      node: \"1:2\"\n---\nb\n")));
        assert!(!stories::has_design(&fm("---\nid: A\ntitle: T\ndesign:\n  figma_file: \"  \"\n---\nb\n")));
        assert!(!stories::has_design(&fm("---\nid: B\ntitle: T\n---\nb\n")));
    }

    #[test]
    fn unfinished_dependencies_outside_the_run_are_preflight_issues() {
        use orchestrator::Phase::*;
        let parse = |src: &str| stories::parse_story_str(src).unwrap();
        let parsed = vec![
            parse("---\nid: D1\ntitle: T\nstatus: done\n---\nb\n"),
            parse("---\nid: D2\ntitle: T\nstatus: \" Merged \"\n---\nb\n"),
            parse("---\nid: D3\ntitle: T\nstatus: ready\n---\nb\n"),
            parse("---\nid: D4\ntitle: T\n---\nb\n"),
            parse("---\nid: D5\ntitle: T\nstatus: in_review\n---\nb\n"),
            parse("---\nid: D6\ntitle: T\nstatus: approved\n---\nb\n"),
        ];
        let mut s1 = dl("S1", "f", &[], Ready);
        s1.depends_on = ["S2", "D1", "D2", "D3", "D4", "D5", "D6", "GONE"].map(String::from).to_vec();
        let board = vec![s1, dl("S2", "f", &[], Ready)];
        let issue = |dep: &str| format!("S1 depends on {dep}, which is not finished and not in this run; merge its PR first");
        assert_eq!(unfinished_dependencies(&board, &parsed), ["D3", "D4", "D5", "D6", "GONE"].map(issue).to_vec(),
            "in the run (S2) or merged (D1, D2) is fine; in_review and approved are not merged yet");
    }

    #[test]
    fn starting_and_approving_are_refused_unless_the_session_is_stopped() {
        assert_eq!(OrchestrationState::default().mode, "stopped", "no session yet counts as stopped");
        for action in ["start another", "change which stories are approved"] {
            assert!(ensure_stopped("stopped", action).is_ok());
            for mode in ["running", "halting"] {
                assert_eq!(ensure_stopped(mode, action).unwrap_err(),
                    format!("a run is in progress ({mode}); {action} once it has stopped"));
            }
        }
    }

    #[test]
    fn feature_name_reads_the_first_merged_story_and_falls_back_to_the_slug() {
        use orchestrator::Phase::*;
        let dir = std::env::temp_dir().join(format!("mezkaa_feat_name_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("s2.md");
        std::fs::write(&file, "---\nid: S2\ntitle: T\nfeature: \"  Trip Details \"\n---\nx\n").unwrap();
        let mut merged = dl("S2", "trip-details", &[], InReview);
        merged.file = file.to_string_lossy().to_string();
        let loops = vec![dl("S1", "trip-details", &[], Parked("x".into())), merged];
        assert_eq!(feature_name("trip-details", &loops), "Trip Details");
        let gone = vec![dl("S9", "trip-details", &[], InReview)];
        assert_eq!(feature_name("trip-details", &gone), "trip-details");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn blocked_story_is_rejected_with_reasons() {
        let mut fm = stories::Frontmatter::default();
        fm.id = "S1".into();
        fm.title = "T".into();
        fm.status = Some("blocked".into());
        fm.blocked_reasons = vec!["ui-story-missing-figma".into()];
        let s = stories::ParsedStory { frontmatter: fm, body: String::new(), file: String::new(), error: None };
        let err = ensure_runnable(&s).unwrap_err();
        assert!(err.contains("blocked"));
        assert!(err.contains("ui-story-missing-figma"));
    }

    #[test]
    fn ready_story_is_runnable() {
        let mut fm = stories::Frontmatter::default();
        fm.id = "S1".into();
        fm.title = "T".into();
        fm.status = Some("ready".into());
        let s = stories::ParsedStory { frontmatter: fm, body: String::new(), file: String::new(), error: None };
        assert!(ensure_runnable(&s).is_ok());
    }

    /// A component dir with a valid `.mezkaa/config.toml` whose `[runner]` is
    /// `type = "android"` (mirrors `config::scaffold` + `config::save`, the
    /// pattern used by config.rs's own tests).
    fn tempdir_with_android_runner() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mezkaa_gate_group_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut cfg = config::scaffold(&dir).unwrap();
        cfg.runner = Some(config::Runner { kind: "android".into(), ..Default::default() });
        config::save(&dir, &cfg).unwrap();
        dir
    }

    #[test]
    fn gate_group_collects_issues_per_component() {
        // Fake that reports every emulator dead and launch impossible.
        struct Dead;
        impl crate::device::DeviceProbe for Dead {
            fn emulator_live(&self) -> bool { false }
            fn simulator_live(&self) -> bool { false }
        }
        impl crate::device::DeviceLauncher for Dead {
            fn launch_emulator(&self, _d: Option<&str>) -> Result<(), String> { Err("no AVDs".into()) }
            fn launch_simulator(&self, _d: Option<&str>) -> Result<(), String> { Err("n/a".into()) }
        }
        // A temp component dir with an android runner config.
        let dir = tempdir_with_android_runner();
        let issues = gate_group(&[dir.to_string_lossy().into_owned()], &Dead, &Dead);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].platform, "android");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn idle_wait_until_earliest_waiting_story() {
        use crate::keepalive::Step;
        use orchestrator::Phase;
        let now = 1_800_000_000;
        let waiting = |id: &str, until: u64| {
            dl(id, "", &["app"], Phase::Waiting { step: Step::Author, until, reason: "r".into() })
        };
        assert_eq!(next_wake(&[dl("A", "", &["app"], Phase::Ready)], now), None, "nothing waits");
        let board = vec![
            waiting("A", now + 900),
            dl("B", "", &["app"], Phase::InReview),
            waiting("C", now + 300),
            waiting("D", now + 600),
        ];
        assert_eq!(next_wake(&board, now), Some(now + 300));
        // A due wait is still the earliest wake (the planner decides what it can run).
        assert_eq!(next_wake(&[waiting("A", now + 900), waiting("E", now - 5)], now), Some(now - 5));
    }

    #[test]
    fn idle_sleep_is_never_zero_and_at_most_one_step() {
        let now = 1_000;
        let s = |secs: u64| std::time::Duration::from_secs(secs);
        assert_eq!(idle_sleep(now, &[]), s(IDLE_STEP_SECS), "nothing to wake for: one step");
        assert_eq!(idle_sleep(now, &[None, None]), s(IDLE_STEP_SECS), "an auth pause has no wake");
        assert_eq!(idle_sleep(now, &[Some(now + 3)]), s(3), "wakes at the earliest wake");
        assert_eq!(idle_sleep(now, &[Some(now + 3600), Some(now + 2)]), s(2));
        assert_eq!(idle_sleep(now, &[Some(now + 3600)]), s(IDLE_STEP_SECS), "a far wake still re-plans each step");
        assert_eq!(idle_sleep(now, &[Some(now), Some(now - 10)]), s(IDLE_STEP_SECS),
            "a wake already due that the planner could not act on does not spin the loop");
        assert_eq!(idle_sleep(now, &[Some(now), Some(now + 4)]), s(4));
    }

    #[test]
    fn idle_wait_ends_early_on_a_stop_request() {
        let started = std::time::Instant::now();
        idle_wait(std::time::Duration::from_secs(IDLE_STEP_SECS), &|| true);
        assert!(started.elapsed() < std::time::Duration::from_millis(500), "{:?}", started.elapsed());
        let calls = std::cell::Cell::new(0);
        let started = std::time::Instant::now();
        idle_wait(std::time::Duration::from_secs(IDLE_STEP_SECS), &|| {
            calls.set(calls.get() + 1);
            calls.get() > 2
        });
        assert!(started.elapsed() < std::time::Duration::from_secs(2), "stops within a few slices: {:?}", started.elapsed());
    }

    // ---- the snapshot names the project and carries usage (Part 1D) -----

    fn usage(engine: &str, fraction: f64, until: u64) -> orchestrator::EngineUsage {
        orchestrator::EngineUsage { engine: engine.into(), fraction, until, observed_at: 1 }
    }

    #[test]
    fn begin_preparing_records_the_project() {
        let mut g = OrchestrationState::default();
        begin_preparing(&mut g, 7).unwrap();
        assert_eq!((g.mode.as_str(), g.group_id), ("preparing", Some(7)));
    }

    #[test]
    fn preparing_guard_clears_the_project() {
        let st = OrchState::default();
        begin_preparing(&mut st.0.lock().unwrap(), 7).unwrap();
        drop(preparing_guard(&st, &awake::Awake::default()));
        let g = st.0.lock().unwrap();
        assert_eq!((g.mode.as_str(), g.group_id), ("stopped", None));
    }

    #[test]
    fn enter_running_keeps_project_and_usage() {
        let mut g = OrchestrationState::default();
        begin_preparing(&mut g, 7).unwrap();
        g.usage = vec![usage("claude", 0.4, 500)];
        enter_running(&mut g, &AtomicBool::new(false), 3).unwrap();
        assert_eq!((g.mode.as_str(), g.group_id, g.queued, g.usage.len()), ("running", Some(7), 3, 1));
    }

    #[test]
    fn end_session_clears_project_keeps_usage() {
        let mut g = OrchestrationState { mode: "running".into(), group_id: Some(7), ..OrchestrationState::default() };
        g.usage = vec![usage("claude", 0.4, 500)];
        end_session(&mut g);
        assert_eq!((g.group_id, g.usage.len()), (None, 1));
    }

    #[test]
    fn the_users_stop_is_told_from_other_ends() {
        let cancel = AtomicBool::new(false);
        // A run that ends by itself (drained, a limit, a panic): not the user's Stop.
        let mut g = OrchestrationState::default();
        begin_preparing(&mut g, 7).unwrap();
        enter_running(&mut g, &cancel, 1).unwrap();
        assert!(!end_session(&mut g));
        // The user's Stop, soft then hard: the end says so, once.
        begin_preparing(&mut g, 7).unwrap();
        enter_running(&mut g, &cancel, 1).unwrap();
        request_stop(&mut g, &cancel);
        assert_eq!(g.mode, "halting");
        request_stop(&mut g, &cancel);
        assert!(end_session(&mut g), "ended by the user's Stop");
        assert!(!g.stopped_by_user, "forgotten at the end");
        // A Stop pressed with nothing running marks nothing; a new Start forgets an old mark.
        let mut g = OrchestrationState::default();
        request_stop(&mut g, &cancel);
        assert!(!g.stopped_by_user);
        g.stopped_by_user = true;
        begin_preparing(&mut g, 7).unwrap();
        assert!(!g.stopped_by_user);
        // Never shown to the UI.
        let v = serde_json::to_value(snapshot_view(&g, 0)).unwrap();
        assert!(v.get("stopped_by_user").is_none(), "{v}");
    }

    #[test]
    fn a_cancelled_starts_pump_runs_as_after_stop_and_the_mark_goes() {
        let st = OrchState::default();
        let aw = awake::Awake::default();
        let cancel = AtomicBool::new(false);
        // Stop pressed while Start prepares: the Start is cancelled and its
        // guard resets the mode.
        let start = |stop: bool| -> Result<(), String> {
            begin_preparing(&mut st.0.lock().unwrap(), 1)?;
            let _preparing = preparing_guard(&st, &aw);
            if stop {
                request_stop(&mut st.0.lock().unwrap(), &cancel);
            }
            enter_running(&mut st.0.lock().unwrap(), &cancel, 1)?;
            Err("refused after running".into())
        };
        assert_eq!(start(true).unwrap_err(), "Start cancelled");
        assert_eq!(st.0.lock().unwrap().mode, "stopped");
        assert!(take_stop_mark(&mut st.0.lock().unwrap()), "that pump runs as after the user's Stop");
        assert!(!st.0.lock().unwrap().stopped_by_user, "the mark does not survive to a later run's end");
        assert!(!take_stop_mark(&mut st.0.lock().unwrap()));
        // A Start refused for another reason: a plain pump.
        cancel.store(false, Ordering::SeqCst);
        st.0.lock().unwrap().mode = "stopped".into();
        assert!(begin_preparing(&mut st.0.lock().unwrap(), 1).is_ok());
        st.0.lock().unwrap().mode = "stopped".into();
        assert!(!take_stop_mark(&mut st.0.lock().unwrap()));
        // Refused because another run is active, which the user stopped: its
        // mark is left for its own end.
        let mut g = OrchestrationState { mode: "running".into(), ..OrchestrationState::default() };
        request_stop(&mut g, &cancel);
        assert!(!take_stop_mark(&mut g));
        assert!(g.stopped_by_user);
    }

    /// The text of `fn <name>(` in this file up to the end of its body.
    fn fn_text<'a>(code: &'a str, name: &str) -> &'a str {
        let at = code.find(&format!("fn {name}(")).unwrap_or_else(|| panic!("fn {name}"));
        let rest = &code[at..];
        &rest[..rest.find("\n}\n").or_else(|| rest.find("\n    }\n")).unwrap()]
    }

    /// The text of method `name` of the `impl` block that opens with `head`.
    fn method_text<'a>(code: &'a str, head: &str, name: &str) -> &'a str {
        let imp = &code[code.find(head).unwrap_or_else(|| panic!("{head}"))..];
        // Up to the impl's closing brace, the newline before it kept.
        let imp = &imp[..imp.find("\n}\n").unwrap() + 1];
        fn_text(imp, name)
    }

    /// Spec §7.4: a Start that ends in an error pumps (on its own thread):
    /// one the commands make, and an answer's own Start or a "Start again"
    /// (`answer_run` calls `AppAnswers::after_refused_start`). The Start
    /// `AppAnswers::start` makes, which is also the pump's own, never pumps,
    /// so a refused one cannot loop.
    /// Only a hard Stop ends network retries, and every Start turns them on
    /// again where it resets the hard-Stop flag. Every way to start a run
    /// (▶ and Guided Play through `play_blocking`, an answer's own Start, the
    /// pump's and "Start again" through `AppAnswers`) reaches that place.
    #[test]
    fn a_hard_stop_ends_network_retries_and_every_start_turns_them_on_again() {
        let src = include_str!("lib.rs");
        let code = src.split("\nmod tests").next().unwrap();
        let stop = fn_text(code, "stop_orchestration");
        let hard = &stop[stop.find("if request_stop(").unwrap()..];
        let hard = &hard[..hard.find("\n    }").unwrap()];
        assert!(hard.contains("git::give_up_network_retries();"), "{stop}");
        assert_eq!(code.matches("git::give_up_network_retries()").count(), 1, "the hard Stop only");

        let start = fn_text(code, "start_orchestration_blocking");
        let lock = &start[start.find("begin_preparing(&mut g, group_id)?;").unwrap()..];
        let lock = &lock[..lock.find("\n    }").unwrap()];
        assert!(lock.contains("cancel.store(false, Ordering::SeqCst);\n        git::allow_network_retries();"), "{lock}");
        assert_eq!(code.matches("git::allow_network_retries()").count(), 1);
        assert_eq!(code.matches("start_orchestration_blocking(").count(), 3, "the definition, `start_orchestration` and Play");
        assert!(fn_text(code, "start_orchestration").contains("start_orchestration_blocking("));
        assert!(fn_text(code, "play_blocking").contains("start_orchestration_blocking("));
        let answers = "impl answer_run::AnswerDeps for AppAnswers {";
        for m in ["start", "restart"] {
            assert!(method_text(code, answers, m).contains("play_blocking("), "AppAnswers::{m}");
        }
    }

    #[test]
    fn the_pump_runs_after_a_refused_start_but_never_from_the_pumps_own() {
        let src = include_str!("lib.rs");
        let code = src.split("\nmod tests").next().unwrap();
        for name in ["play_run", "start_orchestration"] {
            assert!(fn_text(code, name).contains("pump_after_refused_start(&app"), "fn {name}");
        }
        let answers = "impl answer_run::AnswerDeps for AppAnswers {";
        assert!(method_text(code, answers, "after_refused_start").contains("spawn_pump(&self.0, after_user_stop);"));
        assert!(method_text(code, answers, "take_stop_mark").contains("take_stop_mark(&mut g)"));
        let own = method_text(code, answers, "start");
        assert!(own.starts_with("fn start(&self, group_id: i64, ids: Vec<String>)"), "{own}");
        assert!(!own.contains("pump_after_refused_start("));
        // "Start again"'s Start: the same, its caller pumps on a refusal.
        let again = method_text(code, answers, "restart");
        assert!(again.starts_with("fn restart(&self, group_id: i64, ids: Vec<String>)"), "{again}");
        assert!(again.contains("Play::Restart(ids)"), "{again}");
        assert!(!again.contains("pump_after_refused_start("));
        for name in ["play_blocking", "start_orchestration_blocking"] {
            assert!(!fn_text(code, name).contains("pump_after_refused_start("), "fn {name}");
        }
        assert_eq!(code.matches("pump_after_refused_start(").count(), 3, "the definition and the two commands");
        assert_eq!(code.matches("spawn_pump(").count(), 4, "the definition, `pump_after_refused_start`, `AppAnswers` and `AppFeedback`");
        for name in ["play_blocking", "start_orchestration_blocking"] {
            assert!(!fn_text(code, name).contains("spawn_pump("), "fn {name}");
        }
        assert!(!own.contains("spawn_pump(") && !again.contains("spawn_pump("));
        let pump = fn_text(code, "pump_after_refused_start");
        assert!(pump.contains("take_stop_mark("));
        assert!(pump.contains("spawn_pump(app, by_user);"));
        assert!(fn_text(code, "spawn_pump").contains("std::thread::spawn(move || {\n        answer_run::pump(&AppAnswers(app.clone()), by_user);"));
    }

    /// Spec §8.4, follow-up: a round that waited on a Start that was then
    /// refused (no run ends) is not left waiting. Where a refused Start
    /// pumps (`spawn_pump`: `pump_after_refused_start` for ▶ and Start, and
    /// `AppAnswers::after_refused_start` for an answer's own Start or "Start
    /// again"), `after_run` follows the pump on the same spawned thread, never
    /// the caller's, with the same `by_user`. Fix round 1: a refused Start of
    /// Send or Start now reaches it too (`AppFeedback::after_refused_start`,
    /// called by `feedback_run::send` and `start_now` after `start_round`).
    /// No loop: `after_run`'s own Start is `start_round`, which calls neither
    /// the hook nor `after_run`; `AppFeedback::start` (`play_blocking`),
    /// `play_blocking` and `start_orchestration_blocking` reach no hook.
    #[test]
    fn a_refused_start_runs_after_run_off_the_main_thread_and_feedbacks_own_start_does_not() {
        let src = include_str!("lib.rs");
        let code = src.split("\nmod tests").next().unwrap();
        let spawn = fn_text(code, "spawn_pump");
        let thread = "std::thread::spawn(move || {\n        answer_run::pump(&AppAnswers(app.clone()), by_user);\n        feedback_run::after_run(&AppFeedback(app), by_user);\n    });";
        assert!(spawn.contains(thread), "{spawn}");
        // Both refused-Start hooks go through it, with the Stop mark as `by_user`.
        let pump = fn_text(code, "pump_after_refused_start");
        assert!(pump.contains("take_stop_mark(&mut g)") && pump.contains("spawn_pump(app, by_user);"), "{pump}");
        let answers = "impl answer_run::AnswerDeps for AppAnswers {";
        assert!(method_text(code, answers, "after_refused_start").contains("spawn_pump(&self.0, after_user_stop);"));
        // `after_run`'s own Start never reaches a hook that calls `after_run` again.
        let fb = "impl feedback_run::FeedbackDeps for AppFeedback {";
        let own = method_text(code, fb, "start");
        for banned in ["spawn_pump(", "pump_after_refused_start(", "after_refused_start(", "after_run("] {
            assert!(!own.contains(banned), "AppFeedback::start holds {banned}");
        }
        // A refused Start returns from these before any run exists; the one
        // `after_run(` in `start_orchestration_blocking` is its run's end guard
        // (a run that did start), checked above.
        for name in ["play_blocking", "start_orchestration_blocking"] {
            for banned in ["spawn_pump(", "pump_after_refused_start(", "after_refused_start("] {
                assert!(!fn_text(code, name).contains(banned), "fn {name} holds {banned}");
            }
        }
        assert!(!fn_text(code, "play_blocking").contains("after_run("));
        // Send's and Start now's refused Start: the same hook, on its own thread.
        let hook = method_text(code, fb, "after_refused_start");
        assert!(hook.contains("spawn_pump(&self.0, by_user);"), "{hook}");
        let run = include_str!("feedback_run.rs");
        let run = run.split("\nmod tests").next().unwrap();
        assert!(!run.contains("spawn_pump("));
        assert_eq!(run.matches("d.after_refused_start(").count(), 2, "Send and Start now only");
        for name in ["send", "start_now"] {
            assert!(fn_text(run, name).contains("d.after_refused_start("), "fn {name}");
        }
        for name in ["start_round", "after_run", "give_up", "set_start"] {
            let body = fn_text(run, name);
            let body = &body[body.find('{').unwrap()..];
            assert!(!body.contains("after_refused_start(") && !body.contains("after_run("), "fn {name} hooks again");
        }
    }

    /// Spec §8.2 and the one-path rule: a line of an answer or a "Start
    /// again" from Telegram reaches the phone only through `AppAnswers`'s
    /// `tell_result` / `tell_again` (`telegram_run::answer_result`), after the
    /// app event and only for `Source::Telegram`; nothing else in the app
    /// queues it. The phone's entries use `Source::Telegram`.
    #[test]
    fn an_answers_line_reaches_the_phone_by_one_path() {
        let src = include_str!("lib.rs");
        let code = src.split("\nmod tests").next().unwrap();
        assert_eq!(code.matches("telegram_run::answer_result(").count(), 2, "tell_result and tell_again only");
        // The source is checked by `answer_run::to_phone` for an answer (an
        // app answer is told in the app only), in place for a "Start again".
        for (name, gate, call) in [
            ("tell_result", "if let Some((line, retry)) = answer_run::to_phone(t) {", "telegram_run::answer_result(&self.0, t.group_id, &t.notice_id, line, retry);"),
            ("tell_again", "if t.from == answers::Source::Telegram {", "telegram_run::answer_result(&self.0, t.group_id, &t.notice_id, &t.line, false);"),
        ] {
            let body = fn_text(code, name);
            let emit = body.find("self.0.emit(\"answer-result\", t)").unwrap_or_else(|| panic!("fn {name} emits"));
            let gate = body.find(gate).unwrap_or_else(|| panic!("fn {name} checks the source"));
            let phone = body.find(call).unwrap_or_else(|| panic!("fn {name}: {call}"));
            assert!(emit < gate && gate < phone, "fn {name}");
            let settle = body.find("telegram_run::settled(&self.0, t.group_id, &t.notice_id);").unwrap_or_else(|| panic!("fn {name} settles"));
            assert!(emit < settle, "fn {name}: every source's answer clears the alert's buttons, after the event");
            assert!(phone < settle, "fn {name}: the line reaches the Telegram worker before the settle");
        }
        for name in ["phone_answer", "phone_start_again"] {
            assert!(fn_text(code, name).contains("answers::Source::Telegram)"), "fn {name}");
        }
    }

    /// The records a Start took stay in force from the moment it can no
    /// longer be refused, before its `answered` events go out; the answers
    /// told `Waits` are told again only then too.
    #[test]
    fn a_starts_answers_go_out_once_it_can_no_longer_be_refused() {
        let src = include_str!("lib.rs");
        let code = src.split("\nmod tests").next().unwrap();
        let start = fn_text(code, "start_orchestration_blocking");
        let at = |what: &str| start.find(what).unwrap_or_else(|| panic!("{what}"));
        assert_eq!(start.matches("start_takes.disarm();").count(), 1);
        assert!(at("enter_running(&mut g, &cancel, initial_queued)?;") < at("start_takes.disarm();"));
        assert!(at("start_takes.disarm();") < at("for ev in start_answers {"));
        assert!(at("for ev in start_answers {") < at("answer_run::told_after_take(group_id, &start_took)"));
        // The live run's take: the flag is read (and lowered) first, then told after the take.
        assert!(start.contains("answer_run::take_now(&wake, !stopping && !caps.over_wall_clock)"));
        assert!(at("answer_run::take_waiting(") < at("answer_run::told_after_take(group_id, &again.answers)"));
        // Every answer a Start or the live run took: its refused Start's line
        // on the phone loses "Try again"; the run's thread only hands it over.
        assert!(at("answer_run::told_after_take(group_id, &start_took)") < at("for t in &start_took {"));
        assert!(start.contains("for t in &start_took {\n        telegram_run::settled(&app, group_id, &t.notice_id);\n    }"));
        assert!(at("answer_run::told_after_take(group_id, &again.answers)") < at("for t in &again.answers {"));
        assert!(start.contains("for t in &again.answers {\n                    telegram_run::settled(&app, group_id, &t.notice_id);"));
        // A feature an answer reopens is tried again, loud or quiet as it then is.
        assert!(start.contains("delivered.remove(slug);\n                    delivery_failed.remove(slug);\n                    delivery_quiet.remove(slug);"));
        assert!(start.contains("&mut delivery_failed,\n                &mut delivery_quiet,"));
    }

    #[test]
    fn the_launch_pump_leaves_the_answers_to_a_crash_resume() {
        let run = |resumed: bool, started_ms: u64| incident::ActiveRun {
            group_id: 1,
            session: "s".into(),
            started_ms,
            resumed,
            selection: None,
        };
        let now = 100 * 60 * 1000;
        assert!(!launch_pump_waits(None, now), "no crash: the pump runs");
        assert!(launch_pump_waits(Some(&run(false, 1)), now), "the UI resumes that run");
        assert!(launch_pump_waits(Some(&run(true, 1)), now), "a resume that ran a while is resumed again");
        assert!(!launch_pump_waits(Some(&run(true, now - 1000)), now), "a crash loop is not resumed: the pump runs");
    }

    /// The run's end guard carries out what waits last of all, on a thread of
    /// its own, after the mode is `stopped` and the keep-awake child is let
    /// go; the launch does it after the Telegram threads start.
    #[test]
    fn the_pump_is_spawned_at_the_end_of_a_run_and_at_launch() {
        let src = include_str!("lib.rs");
        let code = src.split("\nmod tests").next().unwrap();
        let guard = &code[code.find("let _session_end = OnDrop(Some(move || {").expect("the end guard")..];
        let guard = &guard[..guard.find("}));").unwrap()];
        let at = |what: &str| guard.find(what).unwrap_or_else(|| panic!("{what} in the end guard"));
        assert!(at("let by_user = end_session(") < at("release_unless("));
        assert!(at("release_unless(") < at("std::thread::spawn(move || {\n                answer_run::pump(&AppAnswers(app_pump.clone()), by_user);"));
        assert_eq!(guard.matches("answer_run::pump(").count(), 1);
        let run = &code[code.find("pub fn run() {").unwrap()..];
        let start = run.find("telegram_run::start_at_launch(app.handle());").unwrap();
        let pump = run.find("std::thread::spawn(move || pump_at_launch(&app_pump));").expect("the launch pump");
        assert!(start < pump);
        assert_eq!(code.matches("answer_run::pump(").count(), 3, "the end guard, the launch and a refused Start");
    }

    /// Task 6: a round's Start is Play's Start for exactly its ticket, with
    /// the same refusals, pre-flight, Limits and the test copy's `refuse_run`.
    #[test]
    fn feedback_start_goes_through_play_blocking() {
        let src = include_str!("lib.rs");
        let code = src.split("\nmod tests").next().unwrap();
        let fb = "impl feedback_run::FeedbackDeps for AppFeedback {";
        let own = method_text(code, fb, "start");
        assert!(own.starts_with("fn start(&self, group_id: i64, ids: Vec<String>)"), "{own}");
        assert!(own.contains("play_blocking(group_id, Play::Named(ids), self.0.clone()).map(|_| ())"), "{own}");
        assert!(!own.contains("pump_after_refused_start(") && !own.contains("spawn_pump("), "{own}");
        // The test copy is told by the same refusal; the stop mark as an answer's Start reads it.
        assert!(method_text(code, fb, "runs_start").contains("crate::uitest::refuse_run().is_ok()"));
        assert!(method_text(code, fb, "take_stop_mark").contains("take_stop_mark(&mut g)"));
        // The branch check is a real one, of a local branch.
        let branch = method_text(code, fb, "feature_branch_exists");
        assert!(branch.contains("git::GitOps::branch_exists(&git::RealGit, root, &features::feature_branch(slug))"), "{branch}");
        assert!(method_text(code, fb, "next_ticket_id").contains("reserve_id(&self.0, group_id)"));
        assert!(method_text(code, fb, "shots_dir").contains(".join(\"feedback\")"));
    }

    /// Spec §11 rule 14 and §6.6 guard 4: the feedback commands that can start
    /// a run reach Start only through `AppFeedback::start`, that is
    /// `play_blocking`, whose first statement is the test copy's refusal; no
    /// other way to a Start is in them.
    #[test]
    fn the_feedback_commands_that_start_refuse_in_the_test_copy() {
        let src = include_str!("lib.rs");
        let code = src.split("\nmod tests").next().unwrap();
        let play = fn_text(code, "play_blocking");
        let first = play[play.find('{').unwrap() + 1..].trim_start();
        assert!(first.starts_with("crate::uitest::refuse_run()?;"), "{first}");
        for (name, args, call) in [
            (
                "feedback_send",
                "group_id: i64, slug: String, shown: Vec<String>, app: tauri::AppHandle",
                "feedback_run::send(&AppFeedback(app), &feedback_run::GATE, group_id, &slug, &shown)",
            ),
            ("feedback_start_now", "group_id: i64, slug: String, app: tauri::AppHandle", "feedback_run::start_now(&AppFeedback(app), group_id, &slug)"),
        ] {
            let body = fn_text(code, name);
            assert!(body.contains(call), "fn {name}: {body}");
            // The project, the feature and (for Send) point ids: no text comes in.
            assert!(body.starts_with(&format!("fn {name}({args})")), "{body}");
            for other in ["play_blocking(", "start_orchestration_blocking(", "answer_run::", "Play::"] {
                assert!(!body.contains(other), "fn {name} holds {other}");
            }
        }
        // The other feedback commands start nothing.
        for name in ["feedback_add_point", "feedback_edit_point", "feedback_delete_point", "feedback_tick", "feedback_ignore", "feedback_stage_shot_path", "feedback_stage_shot_bytes"] {
            let body = fn_text(code, name);
            for banned in ["send(", "start_now(", "start(", "play_blocking("] {
                assert!(!body.contains(banned), "fn {name} holds {banned}");
            }
        }
        // `feedback_run` reaches a Start through `FeedbackDeps::start` only.
        let run = include_str!("feedback_run.rs");
        let run = run.split("\nmod tests").next().unwrap();
        assert!(!run.contains("play_blocking(") && !run.contains("start_orchestration"));
        assert_eq!(run.matches("d.start(").count(), 1, "one Start, in `start_round`");
        assert!(fn_text(run, "start_round").contains("if !d.runs_start() {"));
    }

    /// Spec §8.4: a waiting round starts after the run's end, on the thread
    /// the end already spawns for the pump, after the pump: never on the
    /// run's own thread, and after the user's Stop it starts nothing.
    #[test]
    fn after_run_runs_on_the_pumps_thread_not_the_runs() {
        let src = include_str!("lib.rs");
        let code = src.split("\nmod tests").next().unwrap();
        let guard = &code[code.find("let _session_end = OnDrop(Some(move || {").expect("the end guard")..];
        let guard = &guard[..guard.find("}));").unwrap()];
        let spawned = "std::thread::spawn(move || {\n                answer_run::pump(&AppAnswers(app_pump.clone()), by_user);\n                feedback_run::after_run(&AppFeedback(app_pump), by_user);\n            });";
        assert!(guard.contains(spawned), "{guard}");
        assert_eq!(code.matches("feedback_run::after_run(").count(), 2, "that thread, and a refused Start's (`spawn_pump`)");
        // At launch: before any thread that could start a run.
        let run = &code[code.find("pub fn run() {").unwrap()..];
        let at = |what: &str| run.find(what).unwrap_or_else(|| panic!("{what}"));
        assert!(at("feedback_run::at_launch(&AppFeedback(app.handle().clone()));") < at("telegram_run::start_at_launch(app.handle());"));
        assert!(at("app.manage(answer_run::Desk::default());") < at("feedback_run::at_launch("));
        assert_eq!(code.matches("feedback_run::at_launch(").count(), 1);
        // A round's `feedback_sent` line is Send's (`feedback_run::record_sent`): a Start writes none.
        assert!(!code.contains("feedback_sent") && !code.contains("sent_rounds"));
    }

    #[test]
    fn merge_usage_replaces_same_engine_keeps_others() {
        let mut kept = vec![usage("claude", 0.2, 100), usage("codex", 0.5, 200)];
        merge_usage(&mut kept, vec![usage("claude", 0.4, 300)]);
        assert_eq!(kept, vec![usage("claude", 0.4, 300), usage("codex", 0.5, 200)]);
    }

    #[test]
    fn merge_usage_keeps_the_newer_reading() {
        let at = |engine: &str, fraction: f64, observed_at: u64| orchestrator::EngineUsage {
            engine: engine.into(),
            fraction,
            until: 900,
            observed_at,
        };
        let mut kept = vec![at("claude", 0.9, 200)];
        // An older fresh reading (a session's fleet, behind a chat turn's) does not replace it.
        merge_usage(&mut kept, vec![at("claude", 0.3, 100)]);
        assert_eq!(kept, vec![at("claude", 0.9, 200)]);
        // A reading as new or newer does.
        merge_usage(&mut kept, vec![at("claude", 0.5, 200)]);
        assert_eq!(kept, vec![at("claude", 0.5, 200)]);
        merge_usage(&mut kept, vec![at("claude", 0.6, 300), at("codex", 0.1, 50)]);
        assert_eq!(kept, vec![at("claude", 0.6, 300), at("codex", 0.1, 50)]);
    }

    #[test]
    fn snapshot_view_drops_expired_usage() {
        let mut g = OrchestrationState::default();
        g.usage = vec![usage("claude", 0.4, 100), usage("codex", 0.5, 300)];
        assert_eq!(snapshot_view(&g, 200).usage, vec![usage("codex", 0.5, 300)]);
        assert_eq!(g.usage.len(), 2); // the stored snapshot is not changed
    }

    #[test]
    fn the_activity_is_null_once_stopped() {
        let mut g = OrchestrationState { mode: "running".into(), activity: Some("coding".into()), ..OrchestrationState::default() };
        assert_eq!(snapshot_view(&g, 0).activity.as_deref(), Some("coding"));
        // A stale value never shows on a stopped snapshot.
        g.mode = "stopped".into();
        assert_eq!(snapshot_view(&g, 0).activity, None);
        // The session's end clears it.
        g.mode = "halting".into();
        end_session(&mut g);
        assert_eq!(g.activity, None);
        // A Start's planning step is "planning", its other steps "working".
        let st = OrchState::default();
        st.0.lock().unwrap().mode = "preparing".into();
        let at = |label: &str| start_steps::StartStep { label: label.into(), detail: None, since: 1 };
        assert!(set_start_step(&st, at(start_steps::SIGN_IN)));
        assert_eq!(st.0.lock().unwrap().activity.as_deref(), Some("working"));
        assert!(set_start_step(&st, at(start_steps::PLANNING)));
        assert_eq!(st.0.lock().unwrap().activity.as_deref(), Some("planning"));
        // A Start that ends while preparing drops it; so does entering running.
        drop(preparing_guard(&st, &awake::Awake::default()));
        assert_eq!(st.0.lock().unwrap().activity, None);
        let mut g = OrchestrationState { mode: "preparing".into(), activity: Some("planning".into()), ..OrchestrationState::default() };
        enter_running(&mut g, &AtomicBool::new(false), 2).unwrap();
        assert_eq!(g.activity, None, "the run loop sets it from the board");
    }

    // ---- the pre-flight baseline at Start (Task 8) ----------------------

    #[test]
    fn start_is_refused_while_another_start_is_preparing() {
        assert_eq!(ensure_stopped("preparing", "start another").unwrap_err(),
            "a run is in progress (preparing); start another once it has stopped");
        let mut g = OrchestrationState::default();
        begin_preparing(&mut g, 1).unwrap();
        assert_eq!(g.mode, "preparing");
        assert!(begin_preparing(&mut g, 1).is_err(), "a second Start is refused while the first prepares");
        assert!(ensure_stopped(&g.mode, "change which stories are approved").is_err());
    }

    #[test]
    fn the_sessions_end_empties_the_pacing_and_the_step() {
        let mut g = OrchestrationState { mode: "halting".into(), usd_spent: 1.5, running: 0, queued: 2, ..OrchestrationState::default() };
        g.pacing = vec![orchestrator::EnginePacing { engine: "claude".into(), state: "stopped".into(), percent: 99, until: 10 }];
        g.step = Some(start_steps::StartStep { label: "x".into(), detail: None, since: 1 });
        end_session(&mut g);
        assert_eq!((g.mode.as_str(), g.pacing.len(), g.step.clone()), ("stopped", 0, None));
        assert_eq!((g.usd_spent, g.queued), (1.5, 2));
    }

    #[test]
    fn keep_awake_defaults_on() {
        assert!(keep_awake_on(None));
        assert!(!keep_awake_on(Some("0")));
        assert!(keep_awake_on(Some("1")));
    }

    #[test]
    fn the_preparing_guard_resets_the_mode_on_an_early_return() {
        let st = OrchState::default();
        let aw = awake::Awake::default();
        let early = |st: &OrchState, aw: &awake::Awake| -> Result<(), String> {
            begin_preparing(&mut st.0.lock().unwrap(), 1)?;
            let _preparing = preparing_guard(st, aw);
            Err("pre-flight refused".into())
        };
        assert!(early(&st, &aw).is_err());
        assert_eq!(st.0.lock().unwrap().mode, "stopped", "an early return frees Start again");

        // Disarmed once running: the session owns the mode from then on.
        begin_preparing(&mut st.0.lock().unwrap(), 1).unwrap();
        let guard = preparing_guard(&st, &aw);
        enter_running(&mut st.0.lock().unwrap(), &AtomicBool::new(false), 3).unwrap();
        guard.disarm();
        let g = st.0.lock().unwrap().clone();
        assert_eq!((g.mode.as_str(), g.queued), ("running", 3));

        // A guard never clobbers a mode it does not own.
        let guard = preparing_guard(&st, &aw);
        drop(guard);
        assert_eq!(st.0.lock().unwrap().mode, "running");
    }

    #[test]
    fn stop_while_preparing_hard_cancels_and_the_start_never_runs() {
        let cancel = AtomicBool::new(false);
        let mut g = OrchestrationState::default();
        begin_preparing(&mut g, 1).unwrap();
        assert!(request_stop(&mut g, &cancel), "preparing takes the hard-cancel branch");
        assert!(cancel.load(Ordering::SeqCst));
        assert_eq!(g.mode, "preparing", "the Start itself resets the mode when it returns");
        assert_eq!(enter_running(&mut g, &cancel, 1).unwrap_err(), "Start cancelled",
            "a Stop that lands after the baselines still wins over the Start");
        assert_eq!(g.mode, "preparing");

        let mut g = OrchestrationState { mode: "running".into(), ..OrchestrationState::default() };
        let cancel = AtomicBool::new(false);
        assert!(!request_stop(&mut g, &cancel), "first Stop while running is soft");
        assert_eq!(g.mode, "halting");
        assert!(!cancel.load(Ordering::SeqCst));
        assert!(request_stop(&mut g, &cancel), "second Stop is hard");
        assert!(cancel.load(Ordering::SeqCst));
    }

    #[test]
    fn the_start_step_is_cleared_when_start_ends_either_way() {
        let step = start_steps::StartStep { label: "x".into(), detail: None, since: 1 };
        // entering running clears it
        let mut g = OrchestrationState::default();
        begin_preparing(&mut g, 1).unwrap();
        g.step = Some(step.clone());
        enter_running(&mut g, &AtomicBool::new(false), 2).unwrap();
        assert_eq!((g.mode.as_str(), g.step.clone()), ("running", None));
        // an early return (the guard dropping) clears it
        let st = OrchState::default();
        {
            let mut g = st.0.lock().unwrap();
            begin_preparing(&mut g, 1).unwrap();
            g.step = Some(step.clone());
        }
        drop(preparing_guard(&st, &awake::Awake::default()));
        let g = st.0.lock().unwrap();
        assert_eq!((g.mode.as_str(), g.step.clone()), ("stopped", None));
    }

    #[test]
    fn a_step_is_only_shown_while_start_prepares() {
        let step = start_steps::StartStep { label: "x".into(), detail: Some("y".into()), since: 1 };
        let st = OrchState::default();
        st.0.lock().unwrap().mode = "preparing".into();
        assert!(set_start_step(&st, step.clone()));
        assert_eq!(st.0.lock().unwrap().step, Some(step.clone()));
        for mode in ["running", "halting", "stopped"] {
            let st = OrchState::default();
            st.0.lock().unwrap().mode = mode.into();
            assert!(!set_start_step(&st, step.clone()), "{mode}");
            assert_eq!(st.0.lock().unwrap().step, None, "{mode}");
        }
    }

    fn git_in(d: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git").args(args).current_dir(d).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn commit_file(d: &Path, name: &str) -> String {
        std::fs::write(d.join(name), name).unwrap();
        git_in(d, &["add", "-A"]);
        git_in(d, &["commit", "-q", "-m", name]);
        git_in(d, &["rev-parse", "HEAD"])
    }

    #[test]
    fn baseline_start_points_prefer_feature_tip_then_dependency_then_base() {
        use orchestrator::Phase::*;
        let d = std::env::temp_dir().join(format!("mezkaa_startpoints_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        git_in(&d, &["init", "-q", "-b", "main"]);
        git_in(&d, &["config", "user.email", "t@t.dev"]);
        git_in(&d, &["config", "user.name", "Test"]);
        let base = commit_file(&d, "a.txt");
        git_in(&d, &["update-ref", "refs/remotes/origin/main", &base]);
        git_in(&d, &["checkout", "-q", "-b", "feature/dep"]);
        let dep = commit_file(&d, "b.txt");
        git_in(&d, &["checkout", "-q", "-b", "feature/top"]);
        let top = commit_file(&d, "c.txt");
        git_in(&d, &["checkout", "-q", "main"]);
        let head = commit_file(&d, "d.txt");

        let root = d.to_string_lossy().to_string();
        let paths = vec![root.clone()];
        let refs: HashMap<String, String> = [(root.clone(), "refs/remotes/origin/main".to_string())].into();
        let story = |id: &str, feature: &str, stacked: &[&str], phase: orchestrator::Phase| {
            let mut l = dl(id, feature, &[&root], phase);
            l.stacked_on = stacked.iter().map(|s| s.to_string()).collect();
            l
        };
        let board = vec![
            story("S1", "top", &["dep"], Ready),     // its feature exists: the tip
            story("S2", "new", &["dep"], Ready),     // no feature yet: its dependency
            story("S3", "lone", &[], Ready),         // neither: the base ref
            story("S4", "gone", &["missing"], Ready), // a missing dependency: the base ref
            story("S5", "", &[], Ready),             // no feature: HEAD
            story("S6", "parked", &[], Parked("x".into())), // runs no checks
        ];
        let pt = |sha: &str| (root.clone(), sha.to_string());
        assert_eq!(baseline_start_points(&board, &paths, &refs), vec![pt(&top), pt(&dep), pt(&base), pt(&head)],
            "deduplicated, in board order");
        assert!(baseline_start_points(&board[..1], &paths, &HashMap::new()) == vec![pt(&top)]);
        assert!(baseline_start_points(&board[2..3], &paths, &HashMap::new()).is_empty(),
            "no ref to resolve gives no start point");
        let _ = std::fs::remove_dir_all(&d);
    }

    fn red(root: &str, commit: &str, ids: &[&str]) -> baseline::Baseline {
        baseline::Baseline {
            version: baseline::BASELINE_FORMAT,
            root: root.into(),
            commit: commit.into(),
            commands: vec!["go test ./...".into()],
            results: vec![baseline::CommandBaseline {
                cmd: "go test ./...".into(),
                status: if ids.is_empty() { baseline::CmdStatus::Passed } else { baseline::CmdStatus::Failed },
                failures: ids.iter().map(|i| testids::Failure::test(i)).collect(),
                tests_ran: true,
            }],
            derived_from: None,
        }
    }

    fn sb(root: &str, commit: &str, ids: &[&str]) -> StartBaseline {
        let name = Path::new(root).file_name().unwrap().to_string_lossy().to_string();
        StartBaseline { root: root.into(), component: name, base: "main".into(), baseline: std::sync::Arc::new(red(root, commit, ids)) }
    }

    #[test]
    fn red_base_is_reported_once_per_component_and_notified_once_per_session() {
        let reporter = baseline::RedBaseReporter::default();
        let started = vec![
            sb("/p/api", "a1", &[]),              // green start point: says nothing, and doesn't use up api's report
            sb("/p/api", "a2", &["m/p.TestOld", "m/p.TestOld"]),
            sb("/p/api", "a3", &["m/p.TestOther"]), // api already reported
            sb("/p/web", "w1", &[]),
            sb("/p/app", "b1", &["A.t"]),
        ];
        let lines = red_base_lines(&started, &reporter);
        assert_eq!(lines, vec![
            ("api".to_string(), "⚠ api: main already fails 1 test: m/p.TestOld. Stories run anyway; these failures are not counted against them.".to_string()),
            ("app".to_string(), "⚠ app: main already fails 1 test: A.t. Stories run anyway; these failures are not counted against them.".to_string()),
        ]);
        assert!(red_base_lines(&started, &reporter).is_empty(), "each component once per session");
        assert!(reporter.take_notify(), "one notification for the session");
        assert!(!reporter.take_notify());
        // A new session (a new reporter) reports a cached red base again.
        assert_eq!(red_base_lines(&started, &baseline::RedBaseReporter::default()).len(), 2);
    }

    #[test]
    fn preflight_baselines_collect_every_issue_and_a_cancel_refuses_start() {
        let d = std::env::temp_dir().join(format!("mezkaa_pfb_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (api, web) = (d.join("api"), d.join("web"));
        for (r, name) in [(&api, "api"), (&web, "web")] {
            std::fs::create_dir_all(r).unwrap();
            let mut cfg = config::ProjectConfig { name: name.into(), ..Default::default() };
            cfg.checks.commands = vec!["go test ./...".into()];
            config::save(r, &cfg).unwrap();
        }
        let (api_s, web_s) = (api.to_string_lossy().to_string(), web.to_string_lossy().to_string());
        let names: HashMap<String, String> = [(api_s.clone(), "main".to_string()), (web_s.clone(), "dev".to_string())].into();
        let points = vec![(api_s.clone(), "a".repeat(40)), (web_s.clone(), "b".repeat(40))];
        let s = baseline::SessionBaselines::default();
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let compute = |root: &str, sha: &str, _: &config::Checks| -> Result<baseline::Baseline, String> {
            calls.fetch_add(1, Ordering::SeqCst);
            if root.ends_with("web") { Err("could not create the base worktree: boom".into()) } else { Ok(red(root, sha, &["m/p.TestOld"])) }
        };
        let (started, issues) = preflight_baselines(&points, &names, &s, &compute).unwrap();
        assert_eq!(issues, vec!["web: could not create the base worktree: boom. Fix it, then press ▶".to_string()]);
        assert_eq!(started.len(), 1);
        assert_eq!((started[0].component.as_str(), started[0].base.as_str()), ("api", "main"));
        // The session already holds api's baseline: no second compute.
        let _ = preflight_baselines(&points, &names, &s, &compute).unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 3, "api once, web twice (an error is never remembered)");

        let cancelled = |_: &str, _: &str, _: &config::Checks| -> Result<baseline::Baseline, String> { Err("cancelled".into()) };
        let fresh = baseline::SessionBaselines::default();
        let other = vec![(web_s.clone(), "c".repeat(40))];
        assert_eq!(preflight_baselines(&other, &names, &fresh, &cancelled).err().as_deref(), Some("Start cancelled"));
        let _ = std::fs::remove_dir_all(&d);
    }

    // ---- Part 1C Task 6: planning at Start and re-planning ----

    const CRITERIA3: &str = "# Login\n\n## Acceptance Criteria\n- [ ] one\n- [ ] two\n- [ ] three\n";

    /// One component `app` under a fresh temp dir with ready stories S-1 (one
    /// criterion), S-2 (three), S-3 (written dependency on S-2) and S-4, all in
    /// feature F. Returns the component paths and its stories dir.
    fn plan_fixture(tag: &str) -> (Vec<String>, PathBuf) {
        let base = std::env::temp_dir().join(format!("mezkaa_plan_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let comp = base.join("app");
        let dir = config::stories_path(&comp);
        std::fs::create_dir_all(&dir).unwrap();
        let story = |id: &str, deps: &str, body: &str| {
            std::fs::write(
                dir.join(format!("{id}.md")),
                format!("---\nid: {id}\ntitle: Title {id}\nfeature: \"F\"\nstatus: ready\ndepends_on: [{deps}]\n---\n\n{body}"),
            )
            .unwrap();
        };
        story("S-1", "", "# One\n\n## Acceptance Criteria\n- [ ] only\n");
        story("S-2", "", CRITERIA3);
        story("S-3", "S-2", "# Three\n\nbody\n");
        story("S-4", "", "# Four\n\nbody\n");
        (vec![comp.to_string_lossy().to_string()], dir)
    }

    fn plan_inputs(paths: &[String]) -> (PlanInputs, Vec<orchestrator::StoryLoop>) {
        let parsed = parse_component_stories(paths).unwrap();
        let loops = build_group_board(&parsed, None).unwrap();
        (PlanInputs::new(parsed, vec!["claude".into(), "codex".into()], vec![], 4), loops)
    }

    fn find<'a>(loops: &'a [orchestrator::StoryLoop], id: &str) -> &'a orchestrator::StoryLoop {
        loops.iter().find(|l| l.id == id).unwrap_or_else(|| panic!("{id} not on the board"))
    }

    const VALID_PLAN: &str = r#"Here is the plan.
```json
{"summary": "split the login story", "order": ["S-2", "S-1", "S-3"],
 "depends": [{"story": "S-3", "on": "S-1", "why": "shares the form"}, {"story": "S-4", "on": "S-2", "why": "needs the api"}],
 "splits": [{"story": "S-2", "phases": [{"scope": "api", "criteria": [1, 2], "depends_on": []}, {"scope": "ui", "criteria": [3], "depends_on": ["S-1"]}]}],
 "alone": ["S-2"],
 "assign": {"S-2": {"author": "claude", "reviewer": "codex"}},
 "max_parallel": 2}
```"#;

    #[test]
    fn start_plan_applies_a_valid_plan_and_writes_splits() {
        let (paths, dir) = plan_fixture("valid");
        let (inputs, loops) = plan_inputs(&paths);
        let prompts = std::cell::RefCell::new(Vec::new());
        let call = |p: &str| -> Result<String, outcome::WorkerOutcome> {
            prompts.borrow_mut().push(p.to_string());
            Ok(VALID_PLAN.to_string())
        };
        let sp = start_plan(inputs, loops, &paths, &call, &no_foreign);
        assert_eq!(prompts.borrow().len(), 1, "one planning call");
        assert!(prompts.borrow()[0].contains("This is the start of the run: yes"), "at_start");
        assert_eq!(sp.call_outcome, outcome::WorkerOutcome::Completed);
        // The split is on disk and the board was rebuilt from the files.
        assert!(sp.rebuilt, "the caller applies the answers again on a rebuilt board");
        assert!(dir.join("S-2-P1.md").exists() && dir.join("S-2-P2.md").exists());
        let parent = stories::parse_story_file(&dir.join("S-2.md")).unwrap();
        assert_eq!(parent.frontmatter.status.as_deref(), Some("split"));
        assert!(sp.loops.iter().all(|l| l.id != "S-2"), "the parent is off the board");
        assert!(sp.inputs.parsed.iter().any(|s| s.frontmatter.id == "S-2-P1"), "re-parsed");
        // Plan ids on the parent map to its phases: order in place, assign to each.
        let rank = |id: &str| find(&sp.loops, id).plan_rank;
        assert_eq!([rank("S-2-P1"), rank("S-2-P2"), rank("S-1"), rank("S-3")], [Some(0), Some(1), Some(2), Some(3)]);
        for p in ["S-2-P1", "S-2-P2"] {
            assert_eq!(find(&sp.loops, p).assigned_author.as_deref(), Some("claude"));
            assert_eq!(find(&sp.loops, p).assigned_reviewer.as_deref(), Some("codex"));
            assert!(find(&sp.loops, p).alone);
        }
        // A dependency on the parent waits for every phase.
        let s4 = find(&sp.loops, "S-4");
        assert!(s4.depends_on.contains(&"S-2-P1".to_string()) && s4.depends_on.contains(&"S-2-P2".to_string()));
        assert_eq!(s4.inferred.len(), 2);
        let s3 = find(&sp.loops, "S-3");
        assert!(s3.depends_on.contains(&"S-1".to_string()), "inferred dependency applied");
        assert!(s3.depends_on.contains(&"S-2-P2".to_string()), "written dependency expanded");
        assert_eq!(find(&sp.loops, "S-2-P2").depends_on, vec!["S-2-P1", "S-1"]);
        assert_eq!(sp.max_parallel, Some(2));
        // One `plan` line: the summary, the split, then what was applied.
        assert_eq!(sp.events.len(), 1);
        assert_eq!(sp.events[0].kind, "plan");
        let why = sp.events[0].reason.clone().unwrap_or_default();
        for needle in ["split the login story", "S-2 split into S-2-P1, S-2-P2", "S-3 waits on S-1: shares the form"] {
            assert!(why.contains(needle), "{needle} missing from: {why}");
        }
        assert!(why.starts_with("split the login story"), "{why}");
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn start_plan_drops_the_split_of_a_feedback_ticket_and_applies_the_rest() {
        let (paths, dir) = plan_fixture("feedback");
        std::fs::write(
            dir.join("S-6.md"),
            "---\nid: S-6\ntitle: \"Feedback round 1: F\"\nfeature: \"F\"\nstatus: ready\nfeedback_round: 1\n---\n\n## Points\n\n1. a\n\n## Acceptance Criteria\n\n- [ ] one\n- [ ] two\n",
        )
        .unwrap();
        let (inputs, loops) = plan_inputs(&paths);
        assert_eq!(find(&loops, "S-6").feedback_round, Some(1));
        assert_eq!(inputs.criteria.get("S-6").map(|c| c.len()), Some(2), "a feedback ticket has two real criteria: the plan could split it");
        let plan = r#"{"order": ["S-4", "S-6", "S-1"],
 "splits": [{"story": "S-6", "phases": [{"criteria": [1]}, {"criteria": [2]}]},
            {"story": "S-2", "phases": [{"criteria": [1, 2]}, {"criteria": [3]}]}]}"#;
        let sp = start_plan(inputs, loops, &paths, &|_| Ok(plan.to_string()), &no_foreign);
        assert_eq!(sp.events.len(), 1);
        assert_eq!(sp.events[0].kind, "plan", "{:?}", sp.events[0].reason);
        let why = sp.events[0].reason.clone().unwrap_or_default();
        assert!(why.contains("plan: split of S-6 dropped (feedback ticket)"), "{why}");
        assert!(why.contains("S-2 split into S-2-P1, S-2-P2"), "the other split is written: {why}");
        assert!(!dir.join("S-6-P1.md").exists() && dir.join("S-2-P1.md").exists());
        assert_eq!(find(&sp.loops, "S-6").phase, orchestrator::Phase::Ready, "the ticket stays whole");
        assert_eq!(find(&sp.loops, "S-6").feedback_round, Some(1));
        assert_eq!(find(&sp.loops, "S-4").plan_rank, Some(0), "the order is applied");
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn start_plan_rebuilds_a_split_board_within_the_selection() {
        let (paths, dir) = plan_fixture("selection");
        // An unselected ready story must not join the board the split rebuilds.
        std::fs::write(dir.join("S-5.md"), "---\nid: S-5\ntitle: Five\nfeature: \"F\"\nstatus: ready\n---\n\nbody\n").unwrap();
        let sel = ids(&["S-1", "S-2", "S-3", "S-4"]);
        let parsed = parse_component_stories(&paths).unwrap();
        let loops = build_group_board(&parsed, Some(&sel)).unwrap();
        assert!(loops.iter().all(|l| l.id != "S-5"));
        let inputs = PlanInputs::new(parsed, vec!["claude".into(), "codex".into()], vec![], 4).with_selection(Some(sel.clone()));
        let sp = start_plan(inputs, loops, &paths, &|_| Ok(VALID_PLAN.to_string()), &no_foreign);
        assert!(dir.join("S-2-P1.md").exists(), "the split was written");
        let mut on: Vec<&str> = sp.loops.iter().map(|l| l.id.as_str()).collect();
        on.sort();
        assert_eq!(on, ["S-1", "S-2-P1", "S-2-P2", "S-3", "S-4"]);
        assert_eq!(sp.inputs.selection, Some(sel), "the rebuilt inputs keep the selection");
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn start_plan_validates_assignments_against_the_session_roles() {
        // Implementers [codex]: the plan's claude author is a validation error,
        // fail-closed (the board runs on rules, nothing applied).
        let (paths, dir) = plan_fixture("roles_reject");
        let (inputs, loops) = plan_inputs(&paths);
        let only = |i: &str, r: &str| orchestrator::Roles {
            implementers: vec![i.to_string()],
            reviewers: vec![r.to_string()],
            ..Default::default()
        };
        let sp = start_plan(inputs.with_roles(&only("codex", "claude")), loops, &paths, &|_| Ok(VALID_PLAN.to_string()), &no_foreign);
        assert_eq!(sp.events[0].kind, "plan_rejected");
        let why = sp.events[0].reason.clone().unwrap_or_default();
        assert!(why.contains("author claude is not an implementer") && why.contains("reviewer codex is not a reviewer"), "{why}");
        assert!(!dir.join("S-2-P1.md").exists(), "nothing split");
        assert!(sp.loops.iter().all(|l| l.assigned_author.is_none()));
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
        // The same plan under implementers [claude], reviewers [codex] applies,
        // and the inputs a re-plan uses keep the roles after the split.
        let (paths, dir) = plan_fixture("roles_keep");
        let (inputs, loops) = plan_inputs(&paths);
        let sp = start_plan(inputs.with_roles(&only("claude", "codex")), loops, &paths, &|_| Ok(VALID_PLAN.to_string()), &no_foreign);
        assert_eq!(sp.events[0].kind, "plan");
        assert!(dir.join("S-2-P1.md").exists());
        assert_eq!((sp.inputs.implementers.clone(), sp.inputs.reviewers.clone()), (vec!["claude".to_string()], vec!["codex".to_string()]));
        assert!(sp.inputs.prompt(&sp.loops, false).contains("Implementers (author, fix and repair): claude"));
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn start_plan_failed_split_keeps_the_parent_and_applies_the_rest() {
        let (paths, dir) = plan_fixture("splitfail");
        // Not a story (no frontmatter), but it blocks writing phase 2.
        std::fs::write(dir.join("S-2-P2.md"), "notes\n").unwrap();
        let (inputs, loops) = plan_inputs(&paths);
        let sp = start_plan(inputs, loops, &paths, &|_| Ok(VALID_PLAN.to_string()), &no_foreign);
        assert!(!dir.join("S-2-P1.md").exists(), "no phase left behind");
        let parent = stories::parse_story_file(&dir.join("S-2.md")).unwrap();
        assert_eq!(parent.frontmatter.status.as_deref(), Some("ready"));
        // The split's mapping stays on the parent; the rest of the plan applies.
        let s2 = find(&sp.loops, "S-2");
        assert_eq!(s2.plan_rank, Some(0));
        assert_eq!(s2.assigned_author.as_deref(), Some("claude"));
        assert!(s2.alone);
        assert_eq!(find(&sp.loops, "S-4").depends_on, vec!["S-2"]);
        assert!(find(&sp.loops, "S-3").depends_on.contains(&"S-1".to_string()));
        assert_eq!(sp.events.len(), 1);
        assert_eq!(sp.events[0].kind, "plan");
        let why = sp.events[0].reason.clone().unwrap_or_default();
        assert!(why.contains("S-2 not split") && why.contains("already exists"), "{why}");
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn start_plan_rejected_runs_rule_planner_and_says_why() {
        let (paths, dir) = plan_fixture("rejected");
        for (answer, why) in [
            (r#"{"order": ["S-9"], "splits": [{"story": "S-2", "phases": [{"criteria": [1, 2, 3]}, {"criteria": [3]}]}]}"#, "S-9"),
            ("I could not decide.", "no JSON"),
        ] {
            let (inputs, loops) = plan_inputs(&paths);
            let before = format!("{loops:?}");
            let sp = start_plan(inputs, loops, &paths, &|_| Ok(answer.to_string()), &no_foreign);
            assert_eq!(format!("{:?}", sp.loops), before, "the board is untouched: RulePlanner alone");
            assert_eq!(sp.max_parallel, None);
            // Then the provisional grouping that stands (M1).
            assert_eq!(sp.events.len(), 2);
            assert_eq!(sp.events[0].kind, "plan_rejected");
            assert_eq!(sp.events[1].reason.as_deref(), Some("features: F = S-1, S-2, S-3, S-4"));
            let reason = sp.events[0].reason.clone().unwrap_or_default();
            assert!(reason.contains(why), "{why} missing from: {reason}");
            assert!(!dir.join("S-2-P1.md").exists(), "an invalid plan splits nothing");
        }
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn start_plan_engine_failure_never_refuses_start() {
        let (paths, dir) = plan_fixture("enginefail");
        for failure in [
            outcome::WorkerOutcome::RateLimited { resets_at: None },
            outcome::WorkerOutcome::Timeout,
            outcome::WorkerOutcome::Crashed { detail: "did not start: x".into() },
            // A Stop pressed during the call killed it.
            outcome::WorkerOutcome::Cancelled,
        ] {
            let (inputs, loops) = plan_inputs(&paths);
            let before = format!("{loops:?}");
            let f = failure.clone();
            let sp = start_plan(inputs, loops, &paths, &move |_| Err(f.clone()), &no_foreign);
            assert_eq!(format!("{:?}", sp.loops), before);
            assert!(!sp.rebuilt);
            assert_eq!(sp.call_outcome, failure, "fed to the fleet like any run");
            assert_eq!(sp.events.len(), 2, "plan_rejected, then the grouping that stands");
            assert_eq!(sp.events[0].kind, "plan_rejected");
            let reason = sp.events[0].reason.clone().unwrap_or_default();
            assert!(reason.contains(&failure.label()), "{reason}");
        }
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    // ---- I4: the kept plan after a cut-off ----

    const REUSE_ROLES: &str = "orchestrator=claude";

    /// Plans `paths` as a Start does (VALID_PLAN, which splits S-2), then
    /// keeps the plan as the session `session` does once it runs, its
    /// timeline open; `ended` writes that session's `session_end`.
    fn keep_a_plan(paths: &[String], session: &str, ended: bool) {
        let root = Path::new(&paths[0]);
        let (inputs, loops) = plan_inputs(paths);
        let keep = KeepPlan { root, roles_text: REUSE_ROLES, now_ms: plan_reuse::now_ms(), detail: &|_| {}, engine: "claude" };
        let (sp, reused) = plan_or_reuse(inputs, loops, paths, &|_| Ok(VALID_PLAN.to_string()), &no_foreign, &keep);
        assert_eq!(reused, None, "nothing kept yet: the model planned");
        assert!(sp.answer.is_some(), "a valid plan was applied");
        let tl = timeline::Timeline::open(root, session).unwrap();
        tl.append(&timeline::TimelineEvent::now("started", None, None, serde_json::json!({})));
        if ended {
            tl.append(&timeline::TimelineEvent::now("session_end", None, None, serde_json::json!({ "reason": "drained" })));
        }
        let fp = start_fingerprint(paths, sp.inputs.selection.as_deref(), REUSE_ROLES);
        keep_start_plan(root, session, true, sp.answer.as_deref(), plan_reuse::now_ms(), fp);
    }

    /// A planning call that counts its calls and answers `answer`.
    fn counting_call<'a>(n: &'a std::cell::Cell<usize>, answer: &'static str) -> impl Fn(&str) -> Result<String, outcome::WorkerOutcome> + 'a {
        move |_| {
            n.set(n.get() + 1);
            Ok(answer.to_string())
        }
    }

    #[test]
    fn a_cut_off_start_reuses_the_stored_plan_without_calling_the_model() {
        let (paths, dir) = plan_fixture("reuse");
        let root = PathBuf::from(&paths[0]);
        keep_a_plan(&paths, "20261210-153400", false);
        let stored = plan_reuse::load(&root).expect("the plan was kept");
        assert_eq!(stored.session, "20261210-153400");
        let kept: serde_json::Value = serde_json::from_str(&stored.answer).unwrap();
        assert_eq!(kept["splits"], serde_json::json!([]), "splits already written are not kept");
        assert_eq!(kept["order"], serde_json::json!(["S-2-P1", "S-2-P2", "S-1", "S-3"]), "the post-apply plan");
        // The cut-off run had started S-1 (as TIDE-61): the run's own status
        // write is not a board change.
        stories::set_story_status(&dir.join("S-1.md"), "in_progress").unwrap();
        let (inputs, loops) = plan_inputs(&paths);
        let details = std::cell::RefCell::new(Vec::<String>::new());
        let record = |d: &str| details.borrow_mut().push(d.to_string());
        let keep = KeepPlan { root: &root, roles_text: REUSE_ROLES, now_ms: plan_reuse::now_ms(), detail: &record, engine: "claude" };
        let call = |_: &str| -> Result<String, outcome::WorkerOutcome> { panic!("the model was called") };
        let (sp, reused) = plan_or_reuse(inputs, loops, &paths, &call, &no_foreign, &keep);
        assert_eq!(reused, Some(stored.at_ms));
        assert_eq!(*details.borrow(), vec![format!("reusing the plan from {}", outcome::local_hhmm(stored.at_ms / 1000))]);
        // The stored plan is applied: order, assignments, alone, dependencies, max_parallel.
        assert_eq!(sp.events[0].kind, "plan");
        assert!(sp.answer.is_some());
        assert!(!sp.rebuilt, "no split is written again");
        let rank = |id: &str| find(&sp.loops, id).plan_rank;
        assert_eq!([rank("S-2-P1"), rank("S-2-P2"), rank("S-1"), rank("S-3")], [Some(0), Some(1), Some(2), Some(3)]);
        for p in ["S-2-P1", "S-2-P2"] {
            assert_eq!(find(&sp.loops, p).assigned_author.as_deref(), Some("claude"));
            assert_eq!(find(&sp.loops, p).assigned_reviewer.as_deref(), Some("codex"));
            assert!(find(&sp.loops, p).alone);
        }
        assert!(find(&sp.loops, "S-3").depends_on.contains(&"S-1".to_string()));
        assert_eq!(sp.max_parallel, Some(2));
        let files: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert!(files.iter().all(|f| !f.contains("-P1-P")), "{files:?}");
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn a_start_after_a_normal_end_plans_again() {
        let (paths, dir) = plan_fixture("reuse_ended");
        let root = PathBuf::from(&paths[0]);
        keep_a_plan(&paths, "20261210-153400", true);
        let n = std::cell::Cell::new(0);
        let (inputs, loops) = plan_inputs(&paths);
        let keep = KeepPlan { root: &root, roles_text: REUSE_ROLES, now_ms: plan_reuse::now_ms(), detail: &|_| {}, engine: "claude" };
        let (_, reused) = plan_or_reuse(inputs, loops, &paths, &counting_call(&n, r#"{"order": ["S-1"]}"#), &no_foreign, &keep);
        assert_eq!((n.get(), reused), (1, None), "a session with session_end is never reused");
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn a_kept_plan_is_not_reused_after_the_board_changed() {
        type Change = fn(&[String], &Path) -> Option<Vec<String>>;
        let changes: [(&str, Change); 5] = [
            ("edit", |_, dir| {
                let f = dir.join("S-4.md");
                std::fs::write(&f, std::fs::read_to_string(&f).unwrap().replace("body", "body, edited")).unwrap();
                None
            }),
            ("add", |_, dir| {
                std::fs::write(dir.join("S-9.md"), "---\nid: S-9\ntitle: New\nfeature: \"F\"\nstatus: ready\n---\n\nnew\n").unwrap();
                None
            }),
            ("move", |_, dir| {
                stories::set_story_status(&dir.join("S-4.md"), "backlog").unwrap();
                None
            }),
            ("feature", |_, dir| {
                stories::set_frontmatter_line(&dir.join("S-4.md"), "feature", Some("feature: \"G\"")).unwrap();
                None
            }),
            ("selection", |_, _| Some(vec!["S-1".to_string()])),
        ];
        for (tag, change) in changes {
            let (paths, dir) = plan_fixture(&format!("reuse_changed_{tag}"));
            let root = PathBuf::from(&paths[0]);
            keep_a_plan(&paths, "20261210-153400", false);
            let selection = change(&paths, &dir);
            let parsed = parse_component_stories(&paths).unwrap();
            let loops = build_group_board(&parsed, selection.as_deref()).unwrap();
            let inputs = PlanInputs::new(parsed, vec!["claude".into(), "codex".into()], vec![], 4).with_selection(selection);
            let n = std::cell::Cell::new(0);
            let keep = KeepPlan { root: &root, roles_text: REUSE_ROLES, now_ms: plan_reuse::now_ms(), detail: &|_| {}, engine: "claude" };
            let (_, reused) = plan_or_reuse(inputs, loops, &paths, &counting_call(&n, r#"{"order": ["S-1"]}"#), &no_foreign, &keep);
            assert_eq!((n.get(), reused), (1, None), "{tag}: the model plans again");
            let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
        }
        // Other roles plan again too.
        let (paths, dir) = plan_fixture("reuse_changed_roles");
        let root = PathBuf::from(&paths[0]);
        keep_a_plan(&paths, "20261210-153400", false);
        let (inputs, loops) = plan_inputs(&paths);
        let n = std::cell::Cell::new(0);
        let keep = KeepPlan { root: &root, roles_text: "orchestrator=codex", now_ms: plan_reuse::now_ms(), detail: &|_| {}, engine: "codex" };
        let (_, reused) = plan_or_reuse(inputs, loops, &paths, &counting_call(&n, r#"{"order": ["S-1"]}"#), &no_foreign, &keep);
        assert_eq!((n.get(), reused), (1, None), "roles: the model plans again");
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn a_kept_plan_that_no_longer_validates_falls_back_to_the_model() {
        let (paths, dir) = plan_fixture("reuse_invalid");
        let root = PathBuf::from(&paths[0]);
        let fp = start_fingerprint(&paths, None, REUSE_ROLES).unwrap();
        // The board's fingerprint, but a plan naming a ticket not on it.
        let stored = plan_reuse::StoredPlan { session: "20261210-153400".into(), at_ms: plan_reuse::now_ms(), answer: r#"{"order": ["S-77"], "splits": []}"#.into(), fingerprint: fp };
        timeline::Timeline::open(&root, &stored.session).unwrap();
        plan_reuse::save(&root, &stored).unwrap();
        let (inputs, loops) = plan_inputs(&paths);
        let n = std::cell::Cell::new(0);
        let details = std::cell::RefCell::new(Vec::<String>::new());
        let record = |d: &str| details.borrow_mut().push(d.to_string());
        let keep = KeepPlan { root: &root, roles_text: REUSE_ROLES, now_ms: plan_reuse::now_ms(), detail: &record, engine: "claude" };
        let (sp, reused) = plan_or_reuse(inputs, loops, &paths, &counting_call(&n, r#"{"order": ["S-4", "S-1"]}"#), &no_foreign, &keep);
        assert_eq!((n.get(), reused), (1, None));
        assert_eq!(details.borrow().last().map(String::as_str), Some("claude"), "the step names the engine again");
        assert_eq!(sp.events[0].kind, "plan", "the model's plan applies");
        assert_eq!(find(&sp.loops, "S-4").plan_rank, Some(0));
        // A session whose timeline file is missing is not known to be cut off.
        let _ = std::fs::remove_dir_all(timeline::timeline_dir(&root));
        let n = std::cell::Cell::new(0);
        let (inputs, loops) = plan_inputs(&paths);
        let ok = r#"{"order": ["S-1"], "splits": []}"#;
        let fp = start_fingerprint(&paths, None, REUSE_ROLES).unwrap();
        plan_reuse::save(&root, &plan_reuse::StoredPlan { answer: ok.into(), fingerprint: fp, ..stored }).unwrap();
        let (_, reused) = plan_or_reuse(inputs, loops, &paths, &counting_call(&n, ok), &no_foreign, &keep);
        assert_eq!((n.get(), reused), (1, None));
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn only_a_running_session_with_a_valid_plan_keeps_it() {
        let (paths, dir) = plan_fixture("reuse_keep");
        let root = PathBuf::from(&paths[0]);
        let plan = r#"{"order": ["S-1"], "splits": [{"story": "S-2", "phases": []}]}"#;
        let board_fp = || start_fingerprint(&paths, None, REUSE_ROLES);
        keep_start_plan(&root, "s1", true, Some(plan), 7, board_fp());
        let kept = plan_reuse::load(&root).unwrap();
        assert_eq!((kept.session.as_str(), kept.at_ms, kept.fingerprint.clone()), ("s1", 7, board_fp().unwrap()));
        assert_eq!(serde_json::from_str::<serde_json::Value>(&kept.answer).unwrap()["splits"], serde_json::json!([]));
        // No valid plan, no open timeline (no `session_end` could ever be
        // written) or an unreadable board: nothing is kept.
        for (open, answer, fp) in [(true, None, board_fp()), (false, Some(plan), board_fp()), (true, Some(plan), None)] {
            keep_start_plan(&root, "s1", true, Some(plan), 7, board_fp());
            assert!(plan_reuse::load(&root).is_some());
            keep_start_plan(&root, "s2", open, answer, 8, fp);
            assert_eq!(plan_reuse::load(&root), None);
        }
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn start_keeps_its_plan_only_once_the_session_runs() {
        let code = lib_code();
        let f = &code[code.find("fn start_orchestration_blocking(").unwrap()..];
        let f = &f[..f.find("\n}\n").unwrap()];
        let at = |s: &str| f.find(s).unwrap_or_else(|| panic!("{s}"));
        assert_eq!(f.matches("plan_or_reuse(").count(), 1);
        assert_eq!(f.matches("start_plan(").count(), f.matches("keep_start_plan(").count(), "Start plans only through plan_or_reuse");
        assert_eq!(f.matches("keep_start_plan(").count(), 1);
        // After the session went running (a Stop while preparing wins, and its
        // timeline exists), before the run's thread can move a ticket.
        assert!(at("enter_running(&mut g") < at("keep_start_plan("));
        assert!(at("Timeline::open(") < at("keep_start_plan("));
        assert!(at("keep_start_plan(") < at("std::thread::spawn("));
    }

    // ---- UI cleanup Task 3: the Orchestrator groups stories into features ----

    /// No feature branch is foreign.
    fn no_foreign(_: &[(String, String)]) -> Vec<String> {
        vec![]
    }

    /// One component `app` under a fresh temp dir with ready stories given as
    /// `(id, feature, depends_on)`. Returns the component paths, its stories
    /// dir and the temp dir to remove.
    fn feature_fixture(tag: &str, stories: &[(&str, &str, &str)]) -> (Vec<String>, PathBuf, PathBuf) {
        let base = std::env::temp_dir().join(format!("mezkaa_feat_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let comp = base.join("app");
        let dir = config::stories_path(&comp);
        std::fs::create_dir_all(&dir).unwrap();
        for (id, feature, deps) in stories {
            std::fs::write(
                dir.join(format!("{id}.md")),
                format!("---\nid: {id}\ntitle: Title {id}\nfeature: \"{feature}\"\nstatus: ready\ndepends_on: [{deps}]\n---\n\nbody\n"),
            )
            .unwrap();
        }
        (vec![comp.to_string_lossy().to_string()], dir, base)
    }

    fn file_feature(dir: &Path, id: &str) -> Option<String> {
        stories::parse_story_file(&dir.join(format!("{id}.md"))).unwrap().frontmatter.feature
    }

    #[test]
    fn locked_story_keeps_its_feature() {
        let (paths, dir, base) = feature_fixture("locked", &[("S-1", "old", ""), ("S-2", "free", "")]);
        let features_dir = Path::new(&paths[0]).join(".mezkaa").join("features");
        std::fs::create_dir_all(&features_dir).unwrap();
        std::fs::write(features_dir.join("old.json"), "{}").unwrap();
        let before = std::fs::read(dir.join("S-1.md")).unwrap();
        let (inputs, loops) = plan_inputs(&paths);
        let prompts = std::cell::RefCell::new(Vec::new());
        let call = |p: &str| -> Result<String, outcome::WorkerOutcome> {
            prompts.borrow_mut().push(p.to_string());
            Ok(r#"{"features": {"S-1": "new", "S-2": "Other"}}"#.to_string())
        };
        let sp = start_plan(inputs, loops, &paths, &call, &no_foreign);
        assert!(prompts.borrow()[0].contains("- feature: old (locked"), "the prompt marks it: {}", prompts.borrow()[0]);
        assert_eq!(find(&sp.loops, "S-1").feature, "old");
        assert_eq!(std::fs::read(dir.join("S-1.md")).unwrap(), before, "the story file is unchanged");
        let why = sp.events[0].reason.clone().unwrap_or_default();
        assert_eq!(sp.events[0].kind, "plan");
        assert!(why.contains("plan: feature for S-1 kept ("), "{why}");
        // The rest of the plan applies.
        assert_eq!(find(&sp.loops, "S-2").feature, "other");
        assert_eq!(file_feature(&dir, "S-2").as_deref(), Some("Other"));
        // A `.branch` marker locks a feature too.
        std::fs::remove_file(features_dir.join("old.json")).unwrap();
        assert!(!features::is_delivered(Path::new(&paths[0]), "old"));
        std::fs::write(features_dir.join("old.branch"), "feature/old\nmain\n").unwrap();
        assert!(features::is_delivered(Path::new(&paths[0]), "old"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn start_plan_regroups_two_stories_into_one_feature_and_restacks() {
        let (paths, dir, base) = feature_fixture("regroup", &[("S-1", "A", ""), ("S-2", "B", "S-1"), ("S-3", "C", "S-2")]);
        let (inputs, loops) = plan_inputs(&paths);
        assert_eq!(find(&loops, "S-3").stacked_on, vec!["b"]);
        let s3_before = std::fs::read(dir.join("S-3.md")).unwrap();
        let s1_before = std::fs::read_to_string(dir.join("S-1.md")).unwrap();
        let checked = std::cell::RefCell::new(Vec::new());
        let foreign = |f: &[(String, String)]| -> Vec<String> {
            checked.borrow_mut().extend(f.iter().cloned());
            vec![]
        };
        let answer = r#"{"features": {"S-1": "Trips", "S-2": "Trips", "S-3": "C"}}"#;
        let sp = start_plan(inputs, loops, &paths, &|_| Ok(answer.to_string()), &foreign);
        assert_eq!(sp.events[0].kind, "plan");
        assert_eq!((find(&sp.loops, "S-1").feature.as_str(), find(&sp.loops, "S-2").feature.as_str()), ("trips", "trips"));
        assert_eq!(file_feature(&dir, "S-1").as_deref(), Some("Trips"));
        assert_eq!(file_feature(&dir, "S-2").as_deref(), Some("Trips"));
        assert_eq!(std::fs::read(dir.join("S-3.md")).unwrap(), s3_before, "a kept feature is not rewritten");
        assert_eq!(
            std::fs::read_to_string(dir.join("S-1.md")).unwrap(),
            s1_before.replace("feature: \"A\"", "feature: \"Trips\""),
            "a ready story's file changes only in its feature: line"
        );
        // Restacked: S-2 now shares S-1's feature; S-3 builds on Trips.
        assert!(find(&sp.loops, "S-2").stacked_on.is_empty());
        assert_eq!(find(&sp.loops, "S-3").stacked_on, vec!["trips"]);
        // Only the new feature's branch is re-checked.
        assert_eq!(*checked.borrow(), vec![(paths[0].clone(), "trips".to_string())]);
        let why = sp.events[0].reason.clone().unwrap_or_default();
        assert!(why.contains("features: Trips = S-1, S-2"), "{why}");
        assert!(why.contains("features: C = S-3"), "{why}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_foreign_branch_sends_the_feature_s_stories_back_to_their_provisional_feature() {
        let (paths, dir, base) = feature_fixture("foreign", &[("S-1", "A", ""), ("S-2", "B", ""), ("S-3", "C", "")]);
        let (inputs, loops) = plan_inputs(&paths);
        let before: Vec<Vec<u8>> = ["S-1", "S-2"].iter().map(|id| std::fs::read(dir.join(format!("{id}.md"))).unwrap()).collect();
        let foreign = |f: &[(String, String)]| -> Vec<String> {
            f.iter().filter(|(_, s)| s == "trips").map(|_| "app: feature/trips already exists".to_string()).collect()
        };
        let answer = r#"{"features": {"S-1": "Trips", "S-2": "Trips", "S-3": "Maps"}}"#;
        let sp = start_plan(inputs, loops, &paths, &|_| Ok(answer.to_string()), &foreign);
        assert_eq!((find(&sp.loops, "S-1").feature.as_str(), find(&sp.loops, "S-2").feature.as_str()), ("a", "b"));
        let after: Vec<Vec<u8>> = ["S-1", "S-2"].iter().map(|id| std::fs::read(dir.join(format!("{id}.md"))).unwrap()).collect();
        assert_eq!(after, before, "their files keep the provisional features");
        assert_eq!(find(&sp.loops, "S-3").feature, "maps", "another feature still applies");
        assert_eq!(file_feature(&dir, "S-3").as_deref(), Some("Maps"));
        let why = sp.events[0].reason.clone().unwrap_or_default();
        assert!(why.contains("Trips") && why.contains("S-1, S-2") && why.contains("feature/trips already exists"), "{why}");
        assert!(!why.contains("features: Trips"), "{why}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn start_plan_always_records_the_final_grouping() {
        let (paths, _dir, base) = feature_fixture("grouping", &[("S-1", "A", ""), ("S-2", "A", ""), ("S-3", "B", "")]);
        let grouping = |ev: &orchestrator::JudgeEvent| -> Vec<String> {
            ev.reason.clone().unwrap_or_default().lines().filter(|l| l.starts_with("features: ")).map(String::from).collect()
        };
        let provisional = ids(&["features: A = S-1, S-2", "features: B = S-3"]);
        // A plan that names no feature keeps the provisional ones, and says so.
        let (inputs, loops) = plan_inputs(&paths);
        let sp = start_plan(inputs, loops, &paths, &|_| Ok(r#"{"order": ["S-3"]}"#.to_string()), &no_foreign);
        assert!(!sp.rebuilt, "no split: the board given is the board returned");
        assert_eq!(sp.events.len(), 1);
        assert_eq!(sp.events[0].kind, "plan");
        assert_eq!(grouping(&sp.events[0]), provisional);
        // A rejected plan, or an Orchestrator that is down: the fallback grouping,
        // as a `plan` event after the `plan_rejected` one.
        let fail = |_: &str| -> Result<String, outcome::WorkerOutcome> { Err(outcome::WorkerOutcome::Timeout) };
        let garbage = |_: &str| -> Result<String, outcome::WorkerOutcome> { Ok("no JSON here".to_string()) };
        let calls: [&dyn Fn(&str) -> Result<String, outcome::WorkerOutcome>; 2] = [&garbage, &fail];
        for call in calls {
            let (inputs, loops) = plan_inputs(&paths);
            let sp = start_plan(inputs, loops, &paths, call, &no_foreign);
            assert_eq!(sp.events.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(), ["plan_rejected", "plan"]);
            assert_eq!(grouping(&sp.events[1]), provisional);
            // The run summary shows it too.
            let tl: Vec<timeline::TimelineEvent> = sp.events.iter().map(timeline::TimelineEvent::from_judge).collect();
            let summary = incident::render_run_summary("s", &tl, &sp.loops);
            assert!(summary.contains("features: A = S-1, S-2") && summary.contains("features: B = S-3"), "{summary}");
        }
        // A regroup: every feature once, with the stories it ends with.
        let (inputs, loops) = plan_inputs(&paths);
        let sp = start_plan(inputs, loops, &paths, &|_| Ok(r#"{"features": {"S-3": "A"}}"#.to_string()), &no_foreign);
        assert_eq!(grouping(&sp.events[0]), ids(&["features: A = S-1, S-2, S-3"]));
        assert!(!sp.events[0].reason.clone().unwrap_or_default().contains("the plan changes nothing"), "a regroup is a change");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn story_cannot_join_a_delivered_feature() {
        let (paths, dir, base) = feature_fixture("joindelivered", &[("S-1", "Trips", ""), ("S-9", "Other", "")]);
        let features_dir = Path::new(&paths[0]).join(".mezkaa").join("features");
        std::fs::create_dir_all(&features_dir).unwrap();
        std::fs::write(features_dir.join("trips.json"), "{}").unwrap();
        let before: Vec<Vec<u8>> = ["S-1", "S-9"].iter().map(|id| std::fs::read(dir.join(format!("{id}.md"))).unwrap()).collect();
        let (inputs, loops) = plan_inputs(&paths);
        let answer = r#"{"features": {"S-1": "Trips", "S-9": "Trips"}}"#;
        let sp = start_plan(inputs, loops, &paths, &|_| Ok(answer.to_string()), &no_foreign);
        assert_eq!((find(&sp.loops, "S-1").feature.as_str(), find(&sp.loops, "S-9").feature.as_str()), ("trips", "other"));
        let after: Vec<Vec<u8>> = ["S-1", "S-9"].iter().map(|id| std::fs::read(dir.join(format!("{id}.md"))).unwrap()).collect();
        assert_eq!(after, before, "no story file changes");
        let why = sp.events[0].reason.clone().unwrap_or_default();
        assert!(why.contains("plan: feature for S-9 kept (feature already delivered)"), "{why}");
        assert!(!why.contains("feature for S-1 kept"), "staying in its own feature is a no-op: {why}");
        // A `.branch` marker counts as delivered too.
        std::fs::remove_file(features_dir.join("trips.json")).unwrap();
        std::fs::write(features_dir.join("trips.branch"), "feature/trips\nmain\n").unwrap();
        let (inputs, loops) = plan_inputs(&paths);
        let sp = start_plan(inputs, loops, &paths, &|_| Ok(answer.to_string()), &no_foreign);
        assert_eq!(find(&sp.loops, "S-9").feature, "other");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn inferred_deps_that_close_a_feature_cycle_are_dropped_and_kept_apart() {
        // A = {S-1, S-3}, B = {S-2, S-4}. S-2 → S-1 makes B wait on A; S-3 → S-4 would make A wait on B.
        let (paths, _dir, base) = feature_fixture("infcycle", &[("S-1", "A", ""), ("S-2", "B", ""), ("S-3", "A", ""), ("S-4", "B", "")]);
        let (inputs, loops) = plan_inputs(&paths);
        let answer = r#"{"order": ["S-3"], "depends": [{"story": "S-2", "on": "S-1", "why": "x"}, {"story": "S-3", "on": "S-4", "why": "y"}]}"#;
        let sp = start_plan(inputs, loops, &paths, &|_| Ok(answer.to_string()), &no_foreign);
        assert!(find(&sp.loops, "S-2").depends_on.contains(&"S-1".to_string()), "the first dependency is kept");
        assert!(!find(&sp.loops, "S-3").depends_on.contains(&"S-4".to_string()), "the closing dependency is dropped");
        assert!(find(&sp.loops, "S-3").conflicts.contains(&"S-4".to_string()));
        assert!(find(&sp.loops, "S-4").conflicts.contains(&"S-3".to_string()));
        let why = sp.events[0].reason.clone().unwrap_or_default();
        assert!(why.contains("plan: S-3 waits on S-4 dropped (would create a feature dependency cycle: a → b → a); they run apart instead"), "{why}");
        assert_eq!(find(&sp.loops, "S-3").plan_rank, Some(0), "the rest of the plan applies");
        assert!(features::dependency_cycle("a", &sp.loops).is_none());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn inferred_dep_on_a_written_feature_cycle_is_kept() {
        // Written: S-1 (A) → S-2 (B) and S-3 (B) → S-4 (A): A and B already wait on each other.
        let (paths, _dir, base) = feature_fixture("wrcycle", &[("S-1", "A", "S-2"), ("S-2", "B", ""), ("S-3", "B", "S-4"), ("S-4", "A", "")]);
        let (inputs, loops) = plan_inputs(&paths);
        let answer = r#"{"depends": [{"story": "S-3", "on": "S-1", "why": "z"}]}"#;
        let sp = start_plan(inputs, loops, &paths, &|_| Ok(answer.to_string()), &no_foreign);
        assert!(find(&sp.loops, "S-3").depends_on.contains(&"S-1".to_string()));
        let why = sp.events[0].reason.clone().unwrap_or_default();
        assert!(!why.contains("dropped (would create a feature dependency cycle"), "{why}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn regroup_that_creates_a_feature_cycle_is_reverted() {
        // S-2 waits on S-1 and S-4 on S-3: A={S-1,S-4}, B={S-2,S-3} would make
        // A and B wait on each other.
        let (paths, dir, base) =
            feature_fixture("cycle", &[("S-1", "A", ""), ("S-2", "B", "S-1"), ("S-3", "C", ""), ("S-4", "D", "S-3")]);
        let ids4 = ["S-1", "S-2", "S-3", "S-4"];
        let before: Vec<Vec<u8>> = ids4.iter().map(|id| std::fs::read(dir.join(format!("{id}.md"))).unwrap()).collect();
        let (inputs, loops) = plan_inputs(&paths);
        let answer = r#"{"order": ["S-3"], "features": {"S-3": "B", "S-4": "A"}}"#;
        let sp = start_plan(inputs, loops, &paths, &|_| Ok(answer.to_string()), &no_foreign);
        let feats: Vec<&str> = ids4.iter().map(|id| find(&sp.loops, id).feature.as_str()).collect();
        assert_eq!(feats, ["a", "b", "c", "d"], "every story keeps its provisional feature");
        assert_eq!(find(&sp.loops, "S-2").stacked_on, vec!["a"]);
        assert_eq!(find(&sp.loops, "S-4").stacked_on, vec!["c"]);
        let after: Vec<Vec<u8>> = ids4.iter().map(|id| std::fs::read(dir.join(format!("{id}.md"))).unwrap()).collect();
        assert_eq!(after, before, "no story file changes");
        let why = sp.events[0].reason.clone().unwrap_or_default();
        assert!(why.contains("plan: features not regrouped (would create a feature dependency cycle: a → b → a)"), "{why}");
        // The grouping that stands is still recorded, one line per feature.
        for line in ["features: A = S-1", "features: B = S-2", "features: C = S-3", "features: D = S-4"] {
            assert!(why.lines().any(|l| l == line), "{line} missing from: {why}");
        }
        assert_eq!(find(&sp.loops, "S-3").plan_rank, Some(0), "the rest of the plan applies");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_reverted_feature_lists_only_the_stories_the_plan_moved() {
        let base = std::env::temp_dir().join(format!("mezkaa_feat_moved_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let write = |comp: &str, id: &str, feature: &str| {
            let dir = config::stories_path(&base.join(comp));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join(format!("{id}.md")),
                format!("---\nid: {id}\ntitle: T\ncomponent: [{comp}]\nfeature: \"{feature}\"\nstatus: ready\n---\n\nbody\n"),
            )
            .unwrap();
        };
        write("app", "S-1", "Trips");
        write("web", "S-2", "B");
        let paths: Vec<String> = ["app", "web"].iter().map(|c| base.join(c).to_string_lossy().to_string()).collect();
        let (inputs, loops) = plan_inputs(&paths);
        // Trips is new only in web, where its branch is foreign.
        let foreign = |f: &[(String, String)]| -> Vec<String> {
            f.iter().filter(|(r, _)| r.ends_with("web")).map(|_| "web: feature/trips already exists".to_string()).collect()
        };
        let answer = r#"{"features": {"S-1": "Trips", "S-2": "Trips"}}"#;
        let sp = start_plan(inputs, loops, &paths, &|_| Ok(answer.to_string()), &foreign);
        assert_eq!((find(&sp.loops, "S-1").feature.as_str(), find(&sp.loops, "S-2").feature.as_str()), ("trips", "b"));
        let why = sp.events[0].reason.clone().unwrap_or_default();
        assert!(why.contains("plan: feature Trips not used, so S-2 keep their features"), "{why}");
        assert!(!why.contains("S-1, S-2"), "S-1 was already in Trips: {why}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_failed_feature_write_says_the_files_may_already_show_it() {
        let (paths, dir, base) = feature_fixture("writefail", &[("S-1", "A", "")]);
        let (inputs, loops) = plan_inputs(&paths);
        // The story file disappears between parsing and writing.
        std::fs::remove_file(dir.join("S-1.md")).unwrap();
        let sp = start_plan(inputs, loops, &paths, &|_| Ok(r#"{"features": {"S-1": "Trips"}}"#.to_string()), &no_foreign);
        assert_eq!(find(&sp.loops, "S-1").feature, "a", "the board keeps the provisional feature");
        let why = sp.events[0].reason.clone().unwrap_or_default();
        assert!(why.contains("plan: features not regrouped (write failed: "), "{why}");
        assert!(why.contains("); some story files may already show the new feature — the next Start re-reads them"), "{why}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn an_invalid_plan_regroups_nothing() {
        let (paths, dir, base) = feature_fixture("invalid", &[("S-1", "A", ""), ("S-2", "B", "")]);
        let (inputs, loops) = plan_inputs(&paths);
        let before = std::fs::read(dir.join("S-1.md")).unwrap();
        let answer = r#"{"order": ["S-404"], "features": {"S-1": "Trips"}}"#;
        let sp = start_plan(inputs, loops, &paths, &|_| Ok(answer.to_string()), &no_foreign);
        assert_eq!(sp.events[0].kind, "plan_rejected");
        assert_eq!(find(&sp.loops, "S-1").feature, "a");
        assert_eq!(std::fs::read(dir.join("S-1.md")).unwrap(), before);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_split_story_s_new_feature_goes_to_its_phases() {
        let (paths, dir) = plan_fixture("splitfeature");
        let (inputs, loops) = plan_inputs(&paths);
        let answer = r#"{"splits": [{"story": "S-2", "phases": [{"criteria": [1, 2]}, {"criteria": [3]}]}],
                         "features": {"S-2": "Login"}}"#;
        let sp = start_plan(inputs, loops, &paths, &|_| Ok(answer.to_string()), &no_foreign);
        for p in ["S-2-P1", "S-2-P2"] {
            assert_eq!(find(&sp.loops, p).feature, "login", "{p}");
            assert_eq!(file_feature(&dir, p).as_deref(), Some("Login"), "{p}");
        }
        assert_eq!(find(&sp.loops, "S-3").stacked_on, vec!["login"], "S-3 waits on the phases");
        let why = sp.events[0].reason.clone().unwrap_or_default();
        assert!(why.contains("features: Login = S-2-P1, S-2-P2"), "{why}");
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn replan_never_changes_features() {
        use orchestrator::{Phase, StoryLoop};
        let board: Mutex<Vec<StoryLoop>> = Mutex::new(vec![dl("S-1", "f", &["app"], Phase::Ready)]);
        let inputs = PlanInputs::new(vec![], vec!["claude".into(), "codex".into()], vec![], 4);
        let (mut g, mut pp) = (ReplanGate::default(), None);
        g.trigger();
        assert!(g.take_start());
        let text = Ok(r#"{"order": ["S-1"], "features": {"S-1": "Other"}}"#.to_string());
        let ev = settle_replan(&board, &text, &inputs, &mut g, &mut pp);
        assert_eq!(ev.kind, "plan", "the rest of the re-plan applies");
        assert_eq!(board.lock().unwrap()[0].feature, "f");
        assert_eq!(board.lock().unwrap()[0].plan_rank, Some(0));
        let why = ev.reason.clone().unwrap_or_default();
        assert!(why.contains("plan: feature for S-1 kept ("), "{why}");
        // Applying a plan mid-run ignores its features, even unvalidated.
        let mut loops = vec![dl("S-1", "f", &["app"], Phase::Ready)];
        let mut plan = run_plan::RunPlan::default();
        plan.features.insert("S-1".into(), "Other".into());
        let applied = orchestrator::apply_run_plan(&mut loops, &plan, false);
        assert_eq!(loops[0].feature, "f");
        assert!(applied.lines.iter().all(|l| !l.starts_with("features:")), "{:?}", applied.lines);
    }

    #[test]
    fn replan_is_debounced_to_one_in_flight() {
        let mut g = ReplanGate::default();
        assert!(!g.take_start(), "nothing changed");
        g.trigger();
        assert!(g.take_start());
        assert!(g.inflight && !g.dirty);
        // Triggers while one runs fold into one more re-plan.
        g.trigger();
        g.trigger();
        assert!(!g.take_start(), "one at a time");
        g.done();
        assert!(g.take_start(), "the folded triggers");
        g.done();
        assert!(!g.take_start());
        assert!(!g.inflight && !g.dirty);
    }

    #[test]
    fn replan_starts_only_while_the_orchestrator_is_up() {
        use orchestrator::OrchestratorState;
        let mut g = ReplanGate::default();
        g.trigger();
        for down in [OrchestratorState::Down, OrchestratorState::BackAt(99)] {
            assert_eq!(g.start_when_up(&down), None);
            assert!(g.dirty, "the trigger is kept for when it is back");
            assert!(!g.inflight, "no hold: dependents park as before");
        }
        assert_eq!(g.start_when_up(&OrchestratorState::Up("codex".into())).as_deref(), Some("codex"));
        assert!(g.inflight && !g.dirty);
        assert_eq!(g.start_when_up(&OrchestratorState::Up("codex".into())), None, "one in flight");
    }

    #[test]
    fn a_replan_completion_applies_or_rejects_and_always_clears_the_hold() {
        use orchestrator::{Phase, StoryLoop};
        let mut a = dl("S-1", "f", &["app"], Phase::Ready);
        a.order = 0;
        let mut b = dl("S-3", "f", &["app"], Phase::Ready);
        b.order = 1;
        let board: Mutex<Vec<StoryLoop>> = Mutex::new(vec![a, b]);
        let inputs = PlanInputs::new(vec![], vec!["claude".into(), "codex".into()], vec![], 4);
        let mut plan_parallel = Some(3);
        let mut g = ReplanGate::default();
        let settle = |r: Result<String, outcome::WorkerOutcome>, g: &mut ReplanGate, pp: &mut Option<usize>| {
            g.trigger();
            assert!(g.take_start());
            let ev = settle_replan(&board, &r, &inputs, g, pp);
            assert!(!g.inflight, "replan_pending clears on every completion");
            ev
        };
        let ev = settle(Ok(r#"{"summary": "S-3 first", "order": ["S-3", "S-1"], "max_parallel": 1}"#.into()), &mut g, &mut plan_parallel);
        assert_eq!(ev.kind, "plan");
        assert!(ev.reason.clone().unwrap_or_default().starts_with("S-3 first"));
        assert_eq!(plan_parallel, Some(1), "a re-plan replaces the last clamp");
        assert_eq!(board.lock().unwrap()[1].plan_rank, Some(0));
        // Invalid (a split mid-run) and failed calls change nothing.
        let invalid = r#"{"order": ["S-1"], "splits": [{"story": "S-1", "phases": []}]}"#;
        for r in [Ok(invalid.to_string()), Err(outcome::WorkerOutcome::Timeout), Err(outcome::WorkerOutcome::Crashed { detail: "x".into() })] {
            let ev = settle(r, &mut g, &mut plan_parallel);
            assert_eq!(ev.kind, "plan_rejected");
            assert_eq!(plan_parallel, Some(1));
            assert_eq!(board.lock().unwrap()[1].plan_rank, Some(0), "the last plan stays");
        }
        // A valid re-plan without max_parallel lifts the clamp.
        let ev = settle(Ok(r#"{"order": ["S-1", "S-3"]}"#.into()), &mut g, &mut plan_parallel);
        assert_eq!(ev.kind, "plan");
        assert_eq!(plan_parallel, None);
        assert_eq!(board.lock().unwrap()[0].plan_rank, Some(0));
    }

    #[test]
    fn start_plan_rolls_the_splits_back_when_the_board_cannot_be_rebuilt() {
        let (paths, dir) = plan_fixture("rollback");
        let (inputs, loops) = plan_inputs(&paths);
        let before = std::fs::read(dir.join("S-2.md")).unwrap();
        let board_before = format!("{loops:?}");
        // The re-read also finds a second component whose story reuses S-1, so
        // the rebuilt board refuses the duplicate id.
        let other = dir.parent().unwrap().parent().unwrap().parent().unwrap().join("web");
        let other_dir = config::stories_path(&other);
        std::fs::create_dir_all(&other_dir).unwrap();
        std::fs::write(other_dir.join("dup.md"), "---\nid: S-1\ntitle: Dup\nfeature: \"F\"\nstatus: ready\n---\nx\n").unwrap();
        let reread = vec![paths[0].clone(), other.to_string_lossy().to_string()];
        let sp = start_plan(inputs, loops, &reread, &|_| Ok(VALID_PLAN.to_string()), &no_foreign);
        assert_eq!(sp.events.len(), 2, "plan_rejected, then the grouping that stands");
        assert_eq!(sp.events[0].kind, "plan_rejected");
        assert!(sp.events[0].reason.clone().unwrap_or_default().contains("re-read"));
        // Disk and board agree: nothing split on either.
        assert_eq!(std::fs::read(dir.join("S-2.md")).unwrap(), before, "the parent is restored byte for byte");
        assert!(!dir.join("S-2-P1.md").exists() && !dir.join("S-2-P2.md").exists(), "phases removed");
        assert_eq!(format!("{:?}", sp.loops), board_before);
        assert_eq!(sp.max_parallel, None);
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn replan_is_not_started_on_a_finished_board_or_while_stopping() {
        use orchestrator::{OrchestratorState, Phase};
        let up = OrchestratorState::Up("claude".into());
        let caps = |orchestrator: OrchestratorState| {
            let mut c = orchestrator::caps_from(&Default::default(), &Default::default(), &HashMap::new(), 1, 0);
            c.orchestrator = orchestrator;
            c
        };
        let finished = vec![
            dl("S-1", "f", &["app"], Phase::InReview),
            dl("S-2", "f", &["app"], Phase::Parked("blocked".into())),
            dl("S-3", "f", &["app"], Phase::Errored),
        ];
        let mut g = ReplanGate::default();
        g.trigger();
        assert_eq!(take_replan(&mut g, &caps(up.clone()), &finished, false), None, "nothing left to plan");
        assert!(!g.inflight);
        let live = |phase: Phase| {
            let mut b = finished.clone();
            b.push(dl("S-4", "f", &["app"], phase));
            b
        };
        let ready = live(Phase::Ready);
        assert_eq!(take_replan(&mut g, &caps(up.clone()), &ready, true), None, "never while stopping");
        assert!(!g.inflight);
        let mut over = caps(up.clone());
        over.over_wall_clock = true;
        assert_eq!(take_replan(&mut g, &over, &ready, false), None, "never over a limit");
        for phase in [
            Phase::Ready,
            Phase::Authoring,
            Phase::Waiting { step: keepalive::Step::Author, until: 0, reason: "rate limited".into() },
        ] {
            let mut g = ReplanGate::default();
            g.trigger();
            assert_eq!(take_replan(&mut g, &caps(up.clone()), &live(phase.clone()), false).as_deref(), Some("claude"), "{phase:?}");
            assert!(g.inflight);
        }
    }

    #[test]
    fn a_story_awaiting_the_orchestrator_is_live_work_for_a_replan() {
        use orchestrator::Phase;
        let b = intervention::Blocker {
            kind: intervention::BlockerKind::Stuck,
            step: keepalive::Step::Author,
            detail: "d".into(),
            signature: "s".into(),
            completed: false,
        };
        assert!(board_has_work(&[dl("S-1", "f", &["app"], Phase::AwaitingOrchestrator(b))]));
        assert!(!board_has_work(&[dl("S-1", "f", &["app"], Phase::InReview)]));
    }

    #[test]
    fn the_plan_clamps_max_parallel_and_never_raises_it() {
        assert_eq!(plan_parallel(4, Some(2)), 2);
        assert_eq!(plan_parallel(2, Some(9)), 2, "the configured value is the ceiling");
        assert_eq!(plan_parallel(3, None), 3);
        assert_eq!(plan_parallel(3, Some(0)), 1);
    }

    #[test]
    fn replan_triggers_are_parks_and_engine_pauses_and_resumes() {
        for k in ["parked", "answered", "unblocked", "engine_paused", "engine_resumed"] {
            assert!(is_replan_trigger(k), "{k}");
        }
        for k in ["plan", "plan_rejected", "outcome", "waiting", "started", "engine_paced", "answer_done"] {
            assert!(!is_replan_trigger(k), "{k}");
        }
    }

    #[test]
    fn answered_and_unblocked_ask_for_a_replan() {
        // A ticket going back in, and each one it unblocked, change the board
        // as a park does; the answer's end does not.
        assert!(is_replan_trigger("answered"));
        assert!(is_replan_trigger("unblocked"));
        assert!(!is_replan_trigger("answer_done"));
    }

    #[test]
    fn removing_a_project_is_refused_while_anything_runs() {
        assert!(ensure_removable("stopped", 0, 0, false).is_ok());
        for mode in ["preparing", "running", "halting"] {
            assert_eq!(ensure_removable(mode, 0, 0, false).unwrap_err(),
                format!("a run is in progress ({mode}); remove a project once it has stopped"));
        }
        assert_eq!(ensure_removable("stopped", 1, 0, false).unwrap_err(),
            "an agent run is in progress; remove a project once it has finished");
        assert_eq!(ensure_removable("stopped", 0, 1, false).unwrap_err(),
            "a project brief is being generated; remove a project once it has finished");
        assert_eq!(ensure_removable("stopped", 0, 0, true).unwrap_err(),
            "a Trello import is in progress; remove a project once it has finished");
    }

    #[test]
    fn brief_runs_count_until_each_guard_drops() {
        let runs = BriefRuns::default();
        assert_eq!(runs.count(), 0);
        let a = runs.begin();
        let b = runs.begin();
        assert_eq!(runs.count(), 2);
        drop(a);
        assert_eq!(runs.count(), 1);
        drop(b);
        assert_eq!(runs.count(), 0);
    }

    #[test]
    fn a_brief_guard_moved_to_another_thread_releases_there() {
        let runs = BriefRuns::default();
        let guard = runs.begin();
        std::thread::spawn(move || drop(guard)).join().unwrap();
        assert_eq!(runs.count(), 0);
    }

    #[test]
    fn save_project_config_keeps_the_board_on_disk() {
        let root = std::env::temp_dir().join(format!("mezkaa_save_board_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut cfg = config::scaffold(&root).unwrap();
        let board = config::BoardConfig {
            source: "trello".into(),
            source_board_id: "b1".into(),
            source_board: "Tidepool".into(),
            columns: vec![config::BoardColumn { id: "l1".into(), name: "Ready".into(), state: "ready".into() }],
        };
        cfg.board = Some(board.clone());
        config::save(&root, &cfg).unwrap();
        // A draft loaded before the import: no board, another name.
        let mut draft = cfg.clone();
        draft.board = None;
        draft.name = "renamed".into();
        write_project_config(root.display().to_string(), draft).unwrap();
        let back = config::load(&root).unwrap();
        assert_eq!(back.board, Some(board));
        assert_eq!(back.name, "renamed");
        // Even a draft carrying an older board does not replace it.
        let mut older = back.clone();
        older.board = Some(config::BoardConfig { source_board: "Old".into(), ..Default::default() });
        write_project_config(root.display().to_string(), older).unwrap();
        assert_eq!(config::load(&root).unwrap().board, back.board);
        // No file yet: the given config is written as is.
        let fresh = std::env::temp_dir().join(format!("mezkaa_save_board_new_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&fresh);
        let mut first = back.clone();
        first.board = None;
        write_project_config(fresh.display().to_string(), first.clone()).unwrap();
        assert_eq!(config::load(&fresh).unwrap().board, None);
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&fresh);
    }


    #[test]
    fn board_reorder_columns_saves_only_the_order() {
        let root = std::env::temp_dir().join(format!("mezkaa_reorder_board_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let col = |id: &str, state: &str| config::BoardColumn { id: id.into(), name: id.to_uppercase(), state: state.into() };
        let mut cfg = config::scaffold(&root).unwrap();
        cfg.board = Some(config::BoardConfig {
            source: "trello".into(),
            source_board_id: "bid".into(),
            source_board: "Bn".into(),
            columns: vec![col("a", "backlog"), col("b", "ready"), col("c", "done")],
        });
        config::save(&root, &cfg).unwrap();
        let before = config::load(&root).unwrap();
        let dir = root.display().to_string();
        board_reorder_columns(dir.clone(), vec!["b".into(), "c".into(), "a".into()]).unwrap();
        let after = config::load(&root).unwrap();
        let got: Vec<_> = after.board.as_ref().unwrap().columns.iter().map(|c| c.id.clone()).collect();
        assert_eq!(got, vec!["b", "c", "a"]);
        let mut expected = before.clone();
        expected.board.as_mut().unwrap().columns.sort_by_key(|c| ["b", "c", "a"].iter().position(|i| *i == c.id).unwrap());
        assert_eq!(after, expected);
        // No board: refused.
        let mut bare = before;
        bare.board = None;
        config::save(&root, &bare).unwrap();
        assert_eq!(board_reorder_columns(dir, vec![]), Err("This component has no imported board.".to_string()));
        let _ = std::fs::remove_dir_all(&root);
    }

    // ---- the Roadmap screen's commands (Part 3, plan A, Task 9) ----

    const ROADMAP_COMMANDS: [&str; 17] = [
        "roadmap_get",
        "roadmap_generate",
        "roadmap_continue",
        "roadmap_stop",
        "roadmap_start_over",
        "roadmap_edit_understanding",
        "roadmap_decide",
        "roadmap_edit_feature",
        "roadmap_add_feature",
        "roadmap_add_from_finding",
        "roadmap_write_tickets",
        "roadmap_write_again",
        "roadmap_edit_ticket",
        "roadmap_delete_ticket",
        "roadmap_approve",
        "roadmap_approve_all",
        "roadmap_writing_dismiss",
    ];
    const ROADMAP_EDITS: [&str; 7] = [
        "roadmap_edit_understanding",
        "roadmap_decide",
        "roadmap_edit_feature",
        "roadmap_add_feature",
        "roadmap_add_from_finding",
        "roadmap_edit_ticket",
        "roadmap_delete_ticket",
    ];
    const ROADMAP_IMPL: &str = "impl roadmap_run::RoadmapDeps for AppRoadmap {";

    fn lib_code() -> &'static str {
        include_str!("lib.rs").split("\nmod tests").next().unwrap()
    }

    /// An `agy` run's Stop may wait out its TERM grace (`engine::AGY_TERM_GRACE`): a hard Stop
    /// kills after the run state's lock is let go, and a quit stops the runs, the chat turns
    /// and the roadmap job together, so it waits out one grace, not one per kind.
    #[test]
    fn no_stop_holds_the_run_state_lock_across_a_kill() {
        let code = lib_code();
        let stop = &code[code.find("fn stop_orchestration(").unwrap()..];
        let stop = &stop[..stop.find("\n}\n").unwrap()];
        assert!(stop.find("drop(g);").unwrap() < stop.find(".cancel_all_in_background();").unwrap(), "{stop}");
        let run = &code[code.find("pub fn run() {").unwrap()..];
        let quit = &run[run.find("tauri::RunEvent::ExitRequested").unwrap()..];
        let together = &quit[quit.find("std::thread::scope(").expect("the stops run together")..];
        let together = &together[..together.find("\n                });").unwrap()];
        for kill in ["reg.cancel_all()", "ChatRuns>().cancel_all()", "Registry>().stop_for_quit();", "ir.cancel(&snap.import_id);",
                     "SUMMARY_SLOT.quit()"] {
            assert!(together.contains(kill), "{kill} in {together}");
        }
    }

    /// R16: every Stop pressed in the app (a sync command, on the main thread) marks what it
    /// stops and leaves the kill to a thread of its own, so an `agy` run's TERM grace never
    /// freezes the window: a card run's Stop, the hard Stop, a Trello import's Cancel, a chat
    /// turn's Stop (`ChatRuns::stop`) and the roadmap's Stop (`Registry::stop`).
    #[test]
    fn every_stop_command_kills_in_the_background() {
        let code = lib_code();
        let body = |name: &str| {
            let f = &code[code.find(&format!("fn {name}(")).unwrap_or_else(|| panic!("{name}"))..];
            f[..f.find("\n}\n").unwrap()].to_string()
        };
        assert!(body("cancel_agent_run").contains("registry.cancel_in_background(&run_id);"));
        assert!(body("stop_orchestration").contains(".cancel_all_in_background();"));
        assert!(!body("stop_orchestration").contains(".cancel_all();"));
        assert!(body("cancel_trello_import").contains("registry.cancel_in_background(&import_id);"));
        assert!(body("chat_cancel").contains("runs.stop(chat_id);"));
        assert!(body("roadmap_stop").contains("roadmap_run::stop("));
        let chat = include_str!("chat_turn.rs");
        let stop = &chat[chat.find("pub fn stop(&self, chat_id: i64) -> bool {").unwrap()..];
        assert!(stop[..stop.find("\n    }\n").unwrap()].contains("engine::kill_runs_later("));
    }

    #[test]
    fn the_roadmap_commands_are_registered() {
        let code = lib_code();
        let h = &code[code.find("tauri::generate_handler![").unwrap()..];
        let h = &h[..h.find(']').unwrap()];
        let names: Vec<&str> = h.lines().skip(1).map(|l| l.trim().trim_end_matches(',')).collect();
        for c in ROADMAP_COMMANDS {
            assert!(names.contains(&c), "{c} is not in generate_handler!");
            let sync = format!("#[tauri::command]\nfn {c}(");
            let not_sync = format!("#[tauri::command]\nasync fn {c}(");
            assert!(code.contains(&sync) || code.contains(&not_sync), "{c} is not a command");
        }
    }

    #[test]
    fn the_roadmap_deps_have_one_construction() {
        let code = lib_code();
        let at: Vec<&str> = code.lines().filter(|l| l.contains("AppRoadmap(")).map(str::trim).collect();
        assert_eq!(
            at,
            [
                "struct AppRoadmap(tauri::AppHandle);",
                "std::sync::Arc::new(AppRoadmap(app.clone()))",
                "roadmap_run::at_launch(&AppRoadmap(app.handle().clone()), &all_project_ids(app.handle()));",
            ]
        );
        assert!(fn_text(code, "roadmap_deps").contains("std::sync::Arc::new(AppRoadmap(app.clone()))"));
        // Every command reaches the deps through that helper.
        for c in ROADMAP_COMMANDS.iter().filter(|c| !ROADMAP_EDITS.contains(c) && !c.starts_with("roadmap_write_")) {
            assert!(fn_text(code, c).contains("roadmap_deps(&app)"), "{c}");
        }
        assert!(fn_text(code, "roadmap_write_start").contains("roadmap_deps(app)"));
        assert!(fn_text(code, "roadmap_edit").contains("roadmap_deps(app)"));
    }

    /// Bahes, Naqed, the Orchestrator and Munazir.
    fn four(b: &str, n: &str, o: &str, m: &str) -> roadmap_run::RoadmapEngines {
        roadmap_run::RoadmapEngines { bahes: b.into(), naqed: n.into(), orchestrator: o.into(), munazir: m.into() }
    }

    #[test]
    fn an_error_is_never_kept() {
        let mut c = EngineCache::default();
        c.put(1, Err("no engine signed in".into()));
        assert_eq!(c.get(1), None);
        c.put(1, Ok(four("codex", "claude", "codex", "claude")));
        c.put(1, Err("later failure".into()));
        assert_eq!(c.get(1), Some(four("codex", "claude", "codex", "claude")), "an Err does not replace an Ok");
    }

    #[test]
    fn a_kept_answer_does_not_expire_while_it_is_kept() {
        let mut c = EngineCache::default();
        c.put(1, Ok(four("codex", "claude", "codex", "claude")));
        assert_eq!(c.get(1), Some(four("codex", "claude", "codex", "claude")));
        assert_eq!(c.get(1), Some(four("codex", "claude", "codex", "claude")));
        // The cache holds no time, so nothing can end it: its type and methods name no clock.
        let code = lib_code();
        let at = code.find("struct EngineCache(").unwrap();
        let def = &code[at..code.find("/// The managed state around `EngineCache`").unwrap()];
        for w in ["Instant", "Duration", "SystemTime"] {
            assert!(!def.contains(w), "{w} in EngineCache: {def}");
        }
    }

    #[test]
    fn roadmap_continue_does_not_run_on_the_main_thread() {
        let code = lib_code();
        for c in ["roadmap_generate", "roadmap_continue"] {
            assert!(code.contains(&format!("#[tauri::command]\nasync fn {c}(")), "{c} is not async");
            let t = fn_text(code, c);
            let at = |w: &str| t.find(w).unwrap_or_else(|| panic!("{w} in {c}"));
            assert!(at("spawn_blocking(") < at("resolve_roadmap_engines("), "{c}: the probe is inside spawn_blocking");
            assert_eq!(t.matches("resolve_roadmap_engines(").count(), 1, "{c}");
            assert!(t.trim_start_matches(|ch| ch != '{')[1..].trim_start().starts_with("crate::uitest::refuse_run()?;"), "{c}");
        }
    }

    #[test]
    fn nothing_to_continue_is_refused_before_the_probe() {
        let t = fn_text(lib_code(), "roadmap_continue");
        let at = |w: &str| t.find(w).unwrap_or_else(|| panic!("{w} in {t}"));
        assert!(at("roadmap_store::load_generation(") < at("resolve_roadmap_engines("));
        assert!(at("roadmap_run::NOTHING_TO_CONTINUE") < at("resolve_roadmap_engines("));
        assert!(t.contains("roadmap_store::Status::None | roadmap_store::Status::Done"));
        assert!(at("reg.refusal()") < at("roadmap_store::load_generation("));
    }

    #[test]
    fn a_refused_start_forgets_the_engines_only_of_a_project_not_running() {
        let code = lib_code();
        let f = fn_text(code, "forget_engines_unless_running");
        assert!(f.contains("if reg.running() != Some(group_id) {"), "{f}");
        for c in ["roadmap_generate", "roadmap_continue"] {
            let t = fn_text(code, c);
            assert!(t.contains("forget_engines_unless_running(&app, &reg, group_id)"), "{c}");
            assert!(!t.contains("state::<RoadmapEnginesState>().forget("), "{c} forgets unguarded");
        }
    }

    #[test]
    fn dropping_a_project_forgets_only_that_project() {
        let mut c = EngineCache::default();
        c.put(1, Ok(four("codex", "claude", "codex", "claude")));
        c.put(2, Ok(four("claude", "codex", "claude", "codex")));
        c.forget(1);
        assert_eq!(c.get(1), None);
        assert_eq!(c.get(2), Some(four("claude", "codex", "claude", "codex")));
    }

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn roadmap_engines_with_no_bahes_or_naqed_are_todays() {
        let g = engine_roles::EngineRoles { orchestrator: "codex".into(), munazir: "claude".into(), ..Default::default() };
        let none = config::OrchestratorSettings::default();
        assert_eq!(roadmap_engines_over(&g, &none, &strings(&["claude", "codex"])), Ok(four("codex", "claude", "codex", "claude")));
    }

    #[test]
    fn roadmap_engines_take_bahes_and_naqed_from_their_layers() {
        let g = engine_roles::EngineRoles {
            orchestrator: "claude".into(),
            munazir: "claude".into(),
            implementers: strings(&["claude"]),
            reviewers: strings(&["claude"]),
            bahes: "codex".into(),
            ..Default::default()
        };
        let p = config::OrchestratorSettings { naqed: "codex".into(), ..Default::default() };
        // Codex is named only by Bahes's and Naqed's layers: it is a candidate, and the build
        // pair resolves over the engines the build roles name, as before.
        assert_eq!(roadmap_role_names(&g, &p), strings(&["claude", "codex"]));
        assert_eq!(roadmap_engines_over(&g, &p, &strings(&["claude", "codex"])), Ok(four("codex", "codex", "claude", "claude")));
        // Signed out, Codex's layers are skipped.
        assert_eq!(roadmap_engines_over(&g, &p, &strings(&["claude"])), Ok(four("claude", "claude", "claude", "claude")));
        // With Claude signed out the Orchestrator and Munazir stay unresolved, as before (ticket
        // writing then refuses): Bahes's engine never becomes theirs.
        assert_eq!(roadmap_engines_over(&g, &p, &strings(&["codex"])), Ok(four("codex", "codex", "", "")));
    }

    #[test]
    fn an_agy_build_pair_drives_bahes_and_naqed_directly() {
        let agy = engine_roles::EngineRoles {
            orchestrator: "agy".into(),
            munazir: "agy".into(),
            implementers: strings(&["agy"]),
            reviewers: strings(&["agy"]),
            ..Default::default()
        };
        let none = config::OrchestratorSettings::default();
        assert_eq!(roadmap_role_names(&agy, &none), strings(&["agy"]), "no fallback candidates");
        let all = strings(&["agy", "claude", "codex"]);
        assert_eq!(roadmap_engines_over(&agy, &none, &all), Ok(four("agy", "agy", "agy", "agy")));
        assert_eq!(
            roadmap_engines_over(&agy, &none, &[]),
            Err("Bahes needs a signed-in engine.".to_string()),
            "the Roadmap refuses in words"
        );
        // Every role unset already names every engine.
        let empty = engine_roles::EngineRoles::default();
        assert_eq!(roadmap_role_names(&empty, &none), strings(&["claude", "codex", "agy"]));
        let only = engine_roles::EngineRoles { orchestrator: "claude".into(), munazir: "claude".into(), implementers: strings(&["claude"]), reviewers: strings(&["claude"]), ..Default::default() };
        assert_eq!(roadmap_role_names(&only, &none), strings(&["claude"]), "nothing more is probed");
    }

    #[test]
    fn get_engine_roles_says_when_a_gemini_was_dropped() {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        db::migrate(&c).unwrap();
        db::set_app_state(&c, engine_roles::ENGINE_ROLES_KEY, r#"{"orchestrator":"gemini","reviewers":["codex"]}"#).unwrap();
        let (roles, dropped) = engine_roles::load_noted(&c).unwrap();
        let v = serde_json::to_value(EngineRolesView::new(roles, dropped)).unwrap();
        assert_eq!(v["gemini_dropped"], true);
        assert_eq!(v["gemini_note"], engine_roles::GEMINI_GONE);
        assert_eq!(v["orchestrator"], "", "the roles' own fields stay at the top level");
        assert_eq!(v["reviewers"], serde_json::json!(["codex"]));
    }

    /// Every Codex card run is guarded: a ticket without a design by the plain guard, a design
    /// ticket keeping only its ticked design servers on (spec §6.6); the reach and its note come
    /// from the store loaded before the run's thread.
    #[test]
    fn a_card_run_is_guarded_on_codex_with_or_without_a_design() {
        let code = lib_code();
        let f = &code[code.find("let mut run_engine = move |on_line").expect("closure")..];
        let f = &f[..f.find("spawn_and_stream_agent(").unwrap()];
        let p = |w: &str| f.find(w).unwrap_or_else(|| panic!("{w} in {f}"));
        assert_eq!(f.matches("CodexGuard::Worker").count(), 2, "{f}");
        assert!(p("card_mcp_reach(design_story, &design_store)") < p("agent_argv("));
        assert!(p("agent_argv(") < p("if design_story"));
        assert!(p("if design_story") < p("codex_guarded_keeping("));
        assert!(p("codex_guarded_keeping(") < p("engine::codex_guarded("));
        assert!(f.contains("design_servers::is_design(&design_store, \"codex\""), "{f}");
        let cmd = fn_text(code, "start_agent_run");
        let load = cmd.find("design_servers::load(").expect("the store is loaded");
        assert!(load < cmd.find("std::thread::spawn(").unwrap(), "loaded before the run's thread");
        assert!(!cmd.contains("OrchState"), "no other lock is taken with the Db's");
    }

    /// I2, fix round 1: Start offers the Orchestrator only the user's own subagents. A Claude
    /// worker runs under `--setting-sources user`, which loads no project agent, so no
    /// component's `.claude/agents/` is read, not even as a stand-in for a missing HOME.
    #[test]
    fn start_offers_only_the_users_subagents() {
        let code = lib_code();
        assert_eq!(code.matches("subagents::discover(").count(), 1);
        let at = code.find("subagents::discover(").unwrap();
        let line = code[at..].lines().next().unwrap();
        assert_eq!(line, "subagents::discover(Path::new(&home)))", "only HOME is read: {line}");
        let around = &code[at.saturating_sub(600)..at + 200];
        assert!(!around.contains("component_roots"), "no component stands in for HOME: {around}");
        assert!(around.contains(".unwrap_or_default()"), "no HOME, no subagents: {around}");
    }

    /// I2: a Codex card run whose worktree holds `.codex/config.toml` does not start: the check
    /// comes first in the Codex arm, before either guard's `codex mcp list`, and its words end
    /// the run as its error.
    #[test]
    fn a_codex_card_run_refuses_a_worktree_with_codex_config() {
        let code = lib_code();
        let f = &code[code.find("let mut run_engine = move |on_line").expect("closure")..];
        let f = &f[..f.find("spawn_and_stream_agent(").unwrap()];
        let p = |w: &str| f.find(w).unwrap_or_else(|| panic!("{w} in {f}"));
        assert!(p("if eng == \"codex\"") < p("engine::codex_worker_gate(&wt)?;"));
        assert!(p("engine::codex_worker_gate(&wt)?;") < p("codex_guarded_keeping("));
        assert!(p("engine::codex_worker_gate(&wt)?;") < p("engine::codex_guarded("));
        assert_eq!(f.matches("codex_worker_gate(").count(), 1, "{f}");
    }

    /// Spec §11 rule 1: a roadmap run's argv comes from `engine::roadmap_argv` alone, after the
    /// test copy's refusal and, for Codex, after both listings passed; it starts one engine.
    #[test]
    fn a_roadmap_run_is_built_by_roadmap_argv_only() {
        let code = lib_code();
        let run = fn_text(code, "roadmap_engine_run");
        assert!(run.contains("engine::roadmap_argv("), "{run}");
        let method = method_text(code, ROADMAP_IMPL, "run");
        assert!(method.contains("roadmap_engine_run("), "{method}");
        for moved in ["run_engine_observed_with(", "roadmap_argv(", "run_short("] {
            assert!(!method.contains(moved), "{moved} in AppRoadmap::run");
        }
        for other in ["agent_argv(", "chat_argv(", "review_argv(", "review_argv_with_images(", "engine_argv("] {
            assert!(!run.contains(other), "{other} in roadmap_engine_run");
        }
        let body = &run[run.find("{\n").unwrap() + 2..];
        let first = body.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with("//")).unwrap();
        assert_eq!(first, "if let Err(e) = crate::uitest::refuse_run() {", "the test copy starts no process, listing included");
        let at = |w: &str| run.find(w).unwrap_or_else(|| panic!("{w} in {run}"));
        assert!(at("crate::uitest::refuse_run()") < at("roadmap_mcp_off("));
        assert!(at("roadmap_mcp_off(") < at("engine::roadmap_argv("));
        assert!(at("engine::roadmap_argv(") < at("engine::run_engine_observed_with("));
        assert_eq!(run.matches("run_engine_observed_with(").count(), 1);
        assert_eq!(run.matches("run_short(").count(), 1, "the listing");
        // A failed listing returns before any engine starts, with its words, never defaulted.
        let off = &run[at("roadmap_mcp_off(")..at("engine::roadmap_argv(")];
        assert!(off.contains("Err(why) => return not_started(why),"), "{off}");
        assert!(!off.contains("unwrap_or"), "{off}");
        assert!(!run.contains("roadmap_mcp_off(engine, cwd, &list).unwrap"), "{run}");
        // The listing gets the run's environment pass list and folder.
        assert_eq!(run.matches("component_env_pass(").count(), 1);
        assert!(run.contains("let env_pass = orchestrator::component_env_pass(cwd);"));
        assert!(run.contains("engine::run_short(\"codex\", argv, dir, engine::MCP_LIST_TIMEOUT, &env_pass)"));
        assert!(run.contains("roadmap_mcp_off(engine, cwd, &list)"));
        assert!(run.contains("engine::run_engine_observed_with(engine, &args, cwd, limits, on_line, on_spawn, &usage, &env_pass)"));
        // No writable folder, no worktree, no transcript of a story.
        for w in ["--add-dir", "worktree", "transcript", "OrchState"] {
            assert!(!run.contains(w), "{w} in roadmap_engine_run");
        }
        // Nothing else in this file builds a roadmap argv; `can_study` asks whether one would build.
        assert_eq!(code.matches("roadmap_argv(").count(), 2);
        assert!(method_text(code, ROADMAP_IMPL, "can_study").contains("engine::roadmap_argv(engine, \"\", &[])"));
    }

    #[test]
    fn a_research_run_is_built_by_research_argv_only() {
        let code = lib_code();
        let run = fn_text(code, "research_engine_run");
        let body = &run[run.find("{\n").unwrap() + 2..];
        let first = body.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with("//")).unwrap();
        assert_eq!(first, "if let Err(e) = crate::uitest::refuse_run() {");
        let at = |w: &str| run.find(w).unwrap_or_else(|| panic!("{w} in {run}"));
        // The engine's argv or its refusal in words, before anything starts.
        assert!(run.contains("let args = match engine::research_argv(engine, prompt) {"), "{run}");
        assert!(run.contains("Err(why) => return not_started(why),"), "{run}");
        assert!(at("engine::research_argv(") < at("engine::run_engine_observed_env("));
        assert!(at("engine::research_argv(") < at("engine::run_engine_observed_with("));
        // Claude's run alone gets the research env (no CLAUDE.md or auto memory), given here
        // and nowhere else; Codex's runs as every Codex run does, in the same empty folder.
        assert!(run.contains("if engine == \"claude\" {"), "{run}");
        assert!(run.contains(
            "return engine::run_engine_observed_env(\"claude\", &args, cwd, limits, on_line, on_spawn, &usage, &env_pass, engine::RESEARCH_ENV);"
        ));
        assert!(run.contains("engine::run_engine_observed_with(engine, &args, cwd, limits, on_line, on_spawn, &usage, &env_pass)"), "{run}");
        assert_eq!(code.matches("RESEARCH_ENV").count(), 1, "only the research run gets the research env");
        assert_eq!(code.matches("run_engine_observed_env(").count(), 1, "only the research run sets extra env");
        // No MCP gate for Codex's research (Task 3 ruling): `--ignore-user-config` and the
        // empty folder are the guarantee, and a server switched off by name breaks the run.
        for gate in ["roadmap_mcp_off(", "codex_mcp_gate(", "codex_guard", "mcp_servers", "run_short("] {
            assert!(!run.contains(gate), "{gate} in research_engine_run");
        }
        for other in ["roadmap_argv(", "agent_argv(", "chat_argv(", "review_argv(", "engine_argv("] {
            assert!(!run.contains(other), "{other} in research_engine_run");
        }
        // The pipeline's research run goes through it and nothing else (Task 6, R1), on the
        // engine the pipeline names (Bahes).
        let method = method_text(code, ROADMAP_IMPL, "research");
        assert!(method.contains("research_engine_run(engine, cwd, prompt, limits, on_line, on_spawn)"), "{method}");
        for moved in ["run_engine_observed_with(", "research_argv(", "roadmap_engine_run(", "roadmap_argv("] {
            assert!(!method.contains(moved), "{moved} in AppRoadmap::research");
        }
        assert!(!method_text(code, ROADMAP_IMPL, "run").contains("research_engine_run("), "a read-only run never reaches the web");
        assert_eq!(code.matches("engine::research_argv(").count(), 1, "one builder call, in research_engine_run");
    }

    #[test]
    fn a_settings_save_forgets_the_kept_roadmap_engines() {
        let code = lib_code();
        let f = fn_text(code, "forget_roadmap_engines_after_save");
        assert!(f.contains("all_project_ids(app)"), "{f}");
        // The running job keeps the engines it started with.
        assert!(f.contains("forget_engines_unless_running(app, &reg, id)"), "{f}");
        assert!(!f.contains("state::<RoadmapEnginesState>().forget("), "forgets unguarded: {f}");
        for (c, save) in [("set_engine_roles", "engine_roles::save(&conn, &roles)?;"), ("save_project_config", "write_project_config(root_path, config)?;")] {
            let t = fn_text(code, c);
            let at = |w: &str| t.find(w).unwrap_or_else(|| panic!("{w} in {t}"));
            // Only after a save that worked.
            assert!(at(save) < at("forget_roadmap_engines_after_save(&app);"), "{c}");
            assert_eq!(t.matches("forget_roadmap_engines_after_save(").count(), 1, "{c}");
        }
        // The Db lock is let go before the forget, which lists the projects through it.
        let t = fn_text(code, "set_engine_roles");
        let between = &t[t.find("engine_roles::save(").unwrap()..t.find("forget_roadmap_engines_after_save(").unwrap()];
        assert!(between.contains("\n    }\n"), "the lock's block ends before the forget: {t}");
    }

    #[test]
    fn no_roadmap_command_takes_the_run_state() {
        let code = lib_code();
        for c in ROADMAP_COMMANDS.iter().chain(["roadmap_deps", "roadmap_edit", "roadmap_mcp_off", "roadmap_view_engines"].iter()) {
            assert!(!fn_text(code, c).contains("OrchState"), "{c}");
        }
        let imp = &code[code.find(ROADMAP_IMPL).unwrap()..];
        let imp = &imp[..imp.find("\n}\n").unwrap()];
        assert!(!imp.contains("OrchState") && !imp.contains("with_run_state"), "{imp}");
    }

    /// "May this project's roadmap be edited now": not while its generation or ticket writing
    /// is claimed, or its generation is stored as running; at the first stop and after any stop
    /// it may.
    #[test]
    fn a_roadmap_is_edited_only_when_no_roadmap_job_runs() {
        use roadmap_run::Job;
        use roadmap_store::Status;
        let gen = Err("Wait for the generation, or stop it.".to_string());
        let writing = Err("Wait for the ticket writing, or stop it.".to_string());
        let stopped = Status::Stopped { reason: "r".into(), by_user: true };
        for s in [Status::None, Status::WaitsUnderstanding, stopped.clone(), Status::Done] {
            assert_eq!(roadmap_may_edit(None, &s), Ok(()), "{s:?}");
            assert_eq!(roadmap_may_edit(Some(Job::Generation), &s), gen, "{s:?}");
            assert_eq!(roadmap_may_edit(Some(Job::Tickets), &s), writing, "{s:?}");
        }
        assert_eq!(roadmap_may_edit(None, &Status::Running), gen);
        assert_eq!(roadmap_may_edit(Some(Job::Generation), &Status::Running), gen);
        assert_eq!(roadmap_may_edit(Some(Job::Tickets), &Status::Running), writing);
    }

    /// The words of a refusal follow the job that holds the project's claim.
    #[test]
    fn roadmap_wait_names_the_job() {
        use roadmap_run::Job;
        assert_eq!(roadmap_wait(None), "Wait for the generation, or stop it.");
        assert_eq!(roadmap_wait(Some(Job::Generation)), "Wait for the generation, or stop it.");
        assert_eq!(roadmap_wait(Some(Job::Tickets)), "Wait for the ticket writing, or stop it.");
    }

    /// The editing and approval commands pass the project's own claimed job, not a yes/no.
    #[test]
    fn roadmap_refusals_take_the_claimed_job() {
        let code = lib_code();
        for c in ["roadmap_edit", "roadmap_approve", "roadmap_approve_all"] {
            let t = fn_text(code, c);
            assert!(t.contains("let job = roadmap_job_of(app") || t.contains("let job = roadmap_job_of(&app"), "{c}");
            assert!(t.contains("roadmap_may_edit(job,"), "{c}");
        }
    }

    /// The editing commands go through `roadmap_edit`: the check, the load, the pure function
    /// and the save under one lock, the event after it is let go. Generate and Continue take the
    /// same lock for their start, Start over for its setting aside and forgetting.
    #[test]
    fn every_roadmap_edit_is_checked_and_serialised() {
        let code = lib_code();
        for c in ROADMAP_EDITS {
            let t = fn_text(code, c);
            assert!(t.contains("roadmap_edit(&app, group_id,"), "{c}");
            assert!(!t.contains("save_roadmap(") && !t.contains("roadmap_edit_lock("), "{c} saves only through roadmap_edit");
        }
        let e = fn_text(code, "roadmap_edit");
        let at = |w: &str| e.find(w).unwrap_or_else(|| panic!("{w} in {e}"));
        assert!(at("let _edits = roadmap_edit_lock(app);") < at("roadmap_may_edit("));
        assert!(at("roadmap_may_edit(") < at("roadmap_store::load_roadmap("));
        assert!(at("roadmap_store::load_roadmap(") < at("roadmap_store::save_roadmap("));
        let held = &e[at("let _edits")..at("d.changed(group_id)")];
        assert!(held.trim_end().ends_with("};"), "the lock is let go before the event: {held}");
        assert!(!held.contains("emit(") && !held.contains(".changed("));
        for (c, start) in [("roadmap_generate", "roadmap_run::start("), ("roadmap_continue", "roadmap_run::resume(")] {
            let t = fn_text(code, c);
            let at = |w: &str| t.find(w).unwrap_or_else(|| panic!("{w} in {c}"));
            assert!(at("let _edits = roadmap_edit_lock(&app);") < at(start), "{c}");
        }
        let so = fn_text(code, "roadmap_start_over");
        let at = |w: &str| so.find(w).unwrap_or_else(|| panic!("{w} in {so}"));
        assert!(at("let _edits = roadmap_edit_lock(&app);") < at("roadmap_run::start_over_refusal("));
        assert!(at("roadmap_run::start_over_refusal(") < at("roadmap_store::set_aside_unreadable("));
        assert!(at("roadmap_store::set_aside_unreadable(") < at("roadmap_run::start_over("));
        // The sign-in check (engine processes) is made afresh before the lock is taken, after
        // the cheap refusals.
        for c in ["roadmap_generate", "roadmap_continue", "roadmap_write_start"] {
            let g = fn_text(code, c);
            let at = |w: &str| g.find(w).unwrap_or_else(|| panic!("{w} in {c}"));
            assert!(at("reg.refusal()") < at("resolve_roadmap_engines("), "{c}");
            assert!(at("resolve_roadmap_engines(") < at("roadmap_edit_lock("), "{c}");
        }
        // Both write commands run `roadmap_write_start`, whose claim is made under the edit lock.
        for c in ["roadmap_write_tickets", "roadmap_write_again"] {
            assert!(fn_text(code, c).contains("roadmap_write_start(&app, group_id,"), "{c}");
        }
        let w = fn_text(code, "roadmap_write_start");
        let at = |x: &str| w.find(x).unwrap_or_else(|| panic!("{x} in {w}"));
        assert!(at("let _edits = roadmap_edit_lock(app);") < at("roadmap_write::write("));
    }

    /// Approval holds the edit lock for the whole call, refuses while the project is claimed,
    /// reads the Board fresh for each feature, and tells after the lock is let go.
    #[test]
    fn approval_is_serialised_and_reads_the_board_fresh() {
        let code = lib_code();
        let one = fn_text(code, "roadmap_approve_locked");
        assert!(one.contains("parse_component_stories(&paths)") && one.contains("roadmap_approve::approve("), "{one}");
        assert!(one.contains("reserve_id(app, group_id)"));
        let told = fn_text(code, "roadmap_approval_told");
        assert!(told.contains("d.changed(group_id)") && told.contains("emit(\"board-changed\""), "{told}");
        for c in ["roadmap_approve", "roadmap_approve_all"] {
            let t = fn_text(code, c);
            let at = |w: &str| t.find(w).unwrap_or_else(|| panic!("{w} in {c}"));
            assert!(at("let _edits = roadmap_edit_lock(&app);") < at("roadmap_may_edit("), "{c}");
            assert!(at("roadmap_may_edit(") < at("roadmap_approve_locked("), "{c}");
            assert!(at("roadmap_approve_locked(") < at("roadmap_approval_told("), "{c}");
            let held = &t[at("let _edits")..at("roadmap_approval_told(")];
            assert!(held.trim_end().ends_with("};"), "{c}: the lock is let go before the events");
        }
    }

    /// M9: Dismiss clears only a stopped writing, and only while no roadmap job of the project
    /// holds the claim; the features, rows and drafts' data stay.
    #[test]
    fn dismiss_clears_only_a_stopped_writing() {
        use roadmap_store::{Row, RowState, Stage, Status, Writing};
        let dir = std::env::temp_dir().join(format!("mezkaa_dismiss_writing_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let row = Row {
            stage: Stage::Tickets,
            component: "f-1".into(),
            label: "Draft".into(),
            engine: "claude".into(),
            state: RowState::Waiting,
        };
        let stopped = Writing {
            status: Status::Stopped { reason: "Stopped by you".into(), by_user: true },
            features: vec!["f-1".into()],
            notes: [("f-1".to_string(), "Shorter".to_string())].into_iter().collect(),
            rows: vec![row],
            written: vec!["f-1".into()],
            started_ms: 7,
            ..Writing::default()
        };
        let save = |w: &Writing| roadmap_store::save_writing(&dir, w).unwrap();
        let load = || roadmap_store::load_writing(&dir).unwrap();
        // A claimed job refuses, whatever the file says.
        save(&stopped);
        for job in [roadmap_run::Job::Tickets, roadmap_run::Job::Generation] {
            assert_eq!(roadmap_dismiss_writing(&dir, Some(job)), Err("A roadmap job is running.".to_string()));
        }
        assert_eq!(load(), stopped);
        // Stopped, nothing claimed: back to no writing, the rest kept.
        assert_eq!(roadmap_dismiss_writing(&dir, None), Ok(()));
        assert_eq!(load(), Writing { status: Status::None, ..stopped.clone() });
        // Idle, running or done: nothing to dismiss.
        for status in [Status::None, Status::Running, Status::Done] {
            let w = Writing { status, ..stopped.clone() };
            save(&w);
            assert_eq!(roadmap_dismiss_writing(&dir, None), Err("There is no stopped ticket writing to dismiss.".to_string()));
            assert_eq!(load(), w);
        }
        let _ = std::fs::remove_dir_all(&dir);
        // The command checks the claim and saves under the edit lock, and tells after it.
        let t = fn_text(lib_code(), "roadmap_writing_dismiss");
        let at = |w: &str| t.find(w).unwrap_or_else(|| panic!("{w} in {t}"));
        assert!(at("let _edits = roadmap_edit_lock(&app);") < at("roadmap_job_of(&app, group_id)"));
        assert!(at("roadmap_job_of(&app, group_id)") < at("roadmap_dismiss_writing("));
        let held = &t[at("let _edits")..at("d.changed(group_id)")];
        assert!(held.trim_end().ends_with("};"), "the lock is let go before the event: {held}");
        assert!(!t.contains("uitest::refuse_run") && !t.contains("OrchState"));
    }

    #[test]
    fn board_ticket_reads_roadmap_feature() {
        let s = |text: &str| stories::parse_story_str(text).unwrap();
        let t = board_ticket(&s(
            "---\nid: S-3\ntitle: Scan\nstatus: in_review\nfeature: scan\nroadmap_feature: f-2\ncomponent: /u/me/tidepool\n---\nb\n",
        ));
        assert_eq!(
            t,
            BoardTicket { id: "S-3".into(), title: "Scan".into(), state: "in_review".into(), component: "tidepool".into(), roadmap_feature: "f-2".into() }
        );
        assert_eq!(board_ticket(&s("---\nid: S-4\ntitle: T\n---\nb\n")).roadmap_feature, "");
    }

    /// `roadmap_get` never starts anything and never writes, and asks no engine.
    #[test]
    fn the_roadmap_view_writes_nothing() {
        let code = lib_code();
        for f in ["roadmap_get", "roadmap_view_engines"] {
            let t = fn_text(code, f);
            for w in ["save_", "forget_", "set_aside", "start(", "resume(", "probe", "available_engines", ".engines(", "fs::write", "refuse_run"] {
                assert!(!t.contains(w), "{w} in {f}");
            }
        }
    }

    #[test]
    fn the_roadmap_view_is_the_shape_the_screen_reads() {
        let v = RoadmapView {
            roadmap: None,
            generation: roadmap_store::Generation::default(),
            lines: vec![(2, "reading Sources/A.swift".into())],
            blocked: Some("why".into()),
            bahes: "Codex".into(),
            naqed: "Claude".into(),
            orchestrator: "Codex".into(),
            munazir: "Claude".into(),
            store_error: None,
            writing: roadmap_store::Writing::default(),
            board: Vec::new(),
        };
        let j = serde_json::to_value(&v).unwrap();
        let keys: BTreeSet<&str> = j.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            ["bahes", "blocked", "board", "generation", "lines", "munazir", "naqed", "orchestrator", "roadmap", "store_error", "writing"].into_iter().collect()
        );
        assert_eq!(j["lines"], serde_json::json!([[2, "reading Sources/A.swift"]]));
        assert_eq!(j["roadmap"], serde_json::Value::Null);
        assert_eq!(j["store_error"], serde_json::Value::Null);
        assert_eq!(j["generation"]["status"], serde_json::json!({ "state": "none" }));
        // No roadmap stored yet is `null` (the screen offers "Generate roadmap", not "again").
        assert_eq!(shown_roadmap(roadmap_features::Roadmap::default()), None);
        let r = roadmap_features::Roadmap { next_n: 2, ..Default::default() };
        assert_eq!(shown_roadmap(r.clone()), Some(r));
        assert_eq!(engine_label("claude"), "Claude");
        assert_eq!(engine_label("codex"), "Codex");
        assert_eq!(engine_label(""), "");
    }

    /// The view's `blocked` is the sentence `roadmap_run::start` would refuse with, in its order.
    #[test]
    fn what_blocks_generate_is_what_start_would_refuse() {
        let comp = |n: &str| roadmap_features::Comp { name: n.into(), root: PathBuf::from(format!("/p/{n}")) };
        let ok = || StartFacts {
            base_known: true,
            comps: Ok(vec![comp("tidepool")]),
            gone: None,
            no_code_no_idea: false,
            engines: Ok(four("codex", "claude", "codex", "claude")),
            can_study: true,
            store_error: None,
            busy: None,
        };
        assert_eq!(start_blocked(&ok()), None);
        let f = |change: &dyn Fn(&mut StartFacts)| {
            let mut x = ok();
            change(&mut x);
            start_blocked(&x)
        };
        assert_eq!(f(&|x| x.base_known = false), Some(roadmap_run::NO_DATA_DIR.to_string()));
        assert_eq!(f(&|x| x.comps = Ok(vec![])), Some(roadmap_run::NO_COMPONENT.to_string()));
        assert_eq!(f(&|x| x.comps = Err("db".into())), Some("db".to_string()));
        assert_eq!(f(&|x| x.gone = Some(comp("tidepool"))), Some(roadmap_run::folder_gone(&comp("tidepool"))));
        assert_eq!(f(&|x| x.no_code_no_idea = true), Some(roadmap_run::NO_CODE_NO_IDEA.to_string()));
        assert_eq!(f(&|x| x.engines = Err("not signed in".into())), Some("not signed in".to_string()));
        assert_eq!(f(&|x| x.can_study = false), Some(roadmap_run::NO_BAHES.to_string()));
        assert_eq!(f(&|x| x.store_error = Some("roadmap.json could not be read".into())), Some("roadmap.json could not be read".to_string()));
        assert_eq!(f(&|x| x.busy = Some("A roadmap is being generated for Other.".into())), Some("A roadmap is being generated for Other.".to_string()));
        // The first refusal wins, as in `start`.
        assert_eq!(
            f(&|x| {
                x.can_study = false;
                x.busy = Some("busy".into());
            }),
            Some(roadmap_run::NO_BAHES.to_string())
        );
    }

    #[test]
    fn a_ticket_is_shown_to_a_roadmap_run_with_its_board_state() {
        let s = |text: &str| stories::parse_story_str(text).unwrap();
        let t = roadmap_ticket(&s("---\nid: S-3\ntitle: Scan\nstatus: in_review\nfeature: scan\ncomponent: /u/me/tidepool\n---\nb\n"));
        assert_eq!(
            t,
            roadmap_features::Ticket { id: "S-3".into(), title: "Scan".into(), state: "in_review".into(), feature: "scan".into(), component: "tidepool".into() }
        );
        assert_eq!(roadmap_ticket(&s("---\nid: S-4\ntitle: T\nstatus: approved\n---\nb\n")).state, "testing");
        assert_eq!(roadmap_ticket(&s("---\nid: S-5\ntitle: T\nstatus: needs_human\n---\nb\n")).state, "needs_human");
        assert_eq!(roadmap_ticket(&s("---\nid: S-6\ntitle: T\n---\nb\n")).feature, "");
    }

    fn mcp_listing(exit: engine::RunExit, stdout: &str, stderr: &str) -> engine::McpListing {
        engine::McpListing { exit, stdout: stdout.into(), stderr: stderr.into() }
    }

    /// A fake `codex mcp list`: each call answers the next of `answers`, and every argv and
    /// folder it was asked with is kept.
    struct FakeLister {
        answers: std::cell::RefCell<std::collections::VecDeque<engine::McpListing>>,
        asked: std::cell::RefCell<Vec<(Vec<String>, PathBuf)>>,
    }

    impl FakeLister {
        fn new(answers: Vec<engine::McpListing>) -> FakeLister {
            FakeLister { answers: std::cell::RefCell::new(answers.into()), asked: std::cell::RefCell::default() }
        }
        fn list(&self, argv: &[String], cwd: &Path) -> engine::McpListing {
            self.asked.borrow_mut().push((argv.to_vec(), cwd.to_path_buf()));
            self.answers.borrow_mut().pop_front().expect("a listing nobody expected")
        }
        fn asked(&self) -> Vec<(Vec<String>, PathBuf)> {
            self.asked.borrow().clone()
        }
    }

    const MCP_PREFIX: &str = "Codex's MCP servers could not be switched off for this run: ";
    const ALL_OFF: &str = r#"[{"name":"code-review-graph","enabled":false},{"name":"node_repl","enabled":false},{"name":"old","enabled":false}]"#;

    #[test]
    fn a_codex_run_switches_off_what_the_listing_names() {
        let cwd = Path::new("/u/me/tidepool");
        let first = r#"[{"name":"code-review-graph","enabled":true},{"name":"node_repl","enabled":true},{"name":"old","enabled":false}]"#;
        let fake = FakeLister::new(vec![mcp_listing(engine::RunExit::Ok, first, ""), mcp_listing(engine::RunExit::Ok, ALL_OFF, "")]);
        let names = roadmap_mcp_off("codex", cwd, &|a, c| fake.list(a, c)).unwrap();
        assert_eq!(names, ["code-review-graph", "node_repl", "old"]);
        // Both listings in the run's own folder; the second with the run's switches.
        assert_eq!(
            fake.asked(),
            [(engine::codex_mcp_list_argv(&[]).unwrap(), cwd.to_path_buf()), (engine::codex_mcp_list_argv(&names).unwrap(), cwd.to_path_buf())]
        );
        // The run's argv switches off exactly those names.
        let argv = engine::roadmap_argv("codex", "p", &names).unwrap();
        for n in &names {
            let flag = format!("mcp_servers.{n}.enabled=false");
            assert!(argv.windows(2).any(|w| w[0] == "-c" && w[1] == flag), "{flag}");
        }
        // No server at all: both listings still asked, nothing to switch off.
        let fake = FakeLister::new(vec![mcp_listing(engine::RunExit::Ok, "[]\n", ""), mcp_listing(engine::RunExit::Ok, "[]", "")]);
        assert_eq!(roadmap_mcp_off("codex", cwd, &|a, c| fake.list(a, c)).unwrap(), Vec::<String>::new());
        assert_eq!(fake.asked().len(), 2);
    }

    #[test]
    fn a_listing_that_fails_starts_no_run() {
        let cwd = Path::new("/u/me/tidepool");
        let failed = |exit: engine::RunExit, stdout: &str, stderr: &str| {
            let fake = FakeLister::new(vec![mcp_listing(exit, stdout, stderr)]);
            let got = roadmap_mcp_off("codex", cwd, &|a, c| fake.list(a, c));
            assert_eq!(fake.asked().len(), 1, "no second listing after the first failed");
            got.unwrap_err()
        };
        let bad_config = "\n  Error: failed to load bootstrap configuration\nCaused by:\n  0: config.toml:1:6";
        assert_eq!(
            failed(engine::RunExit::Failed("tail".into()), "", bad_config),
            format!("{MCP_PREFIX}Error: failed to load bootstrap configuration")
        );
        let long = "x".repeat(500);
        assert_eq!(failed(engine::RunExit::Failed(String::new()), "", &long), format!("{MCP_PREFIX}{}", "x".repeat(200)));
        assert_eq!(failed(engine::RunExit::TimedOut, "", ""), format!("{MCP_PREFIX}the listing did not answer"));
        assert_eq!(
            failed(engine::RunExit::SpawnFailed("failed to run codex: No such file or directory (os error 2)".into()), "", ""),
            format!("{MCP_PREFIX}failed to run codex: No such file or directory (os error 2)")
        );
        let unread = failed(engine::RunExit::Ok, "not json", "");
        assert!(unread.starts_with(&format!("{MCP_PREFIX}Codex's list of MCP servers could not be read")), "{unread}");
        // A name Mezkaa cannot put in a switch: no second listing, no run.
        let odd = failed(engine::RunExit::Ok, r#"[{"name":"a b","enabled":true}]"#, "");
        assert!(odd.starts_with(&format!("{MCP_PREFIX}Codex has an MCP server Mezkaa cannot switch off")), "{odd}");
        // The second listing failing is the same failure.
        let fake = FakeLister::new(vec![
            mcp_listing(engine::RunExit::Ok, r#"[{"name":"node_repl","enabled":true}]"#, ""),
            mcp_listing(engine::RunExit::Failed(String::new()), "", "Error: invalid transport in mcp_servers.node_repl"),
        ]);
        assert_eq!(
            roadmap_mcp_off("codex", cwd, &|a, c| fake.list(a, c)).unwrap_err(),
            format!("{MCP_PREFIX}Error: invalid transport in mcp_servers.node_repl")
        );
    }

    #[test]
    fn a_server_still_on_starts_no_run() {
        let cwd = Path::new("/u/me/tidepool");
        let first = r#"[{"name":"node_repl","enabled":true}]"#;
        for (second, on) in [
            (r#"[{"name":"node_repl","enabled":true}]"#, "node_repl"),
            // A row without `enabled` is not off.
            (r#"[{"name":"node_repl"}]"#, "node_repl"),
            // Whatever rows the second listing has, each must be off.
            (r#"[{"name":"node_repl","enabled":false},{"name":"late","enabled":true}]"#, "late"),
        ] {
            let fake = FakeLister::new(vec![mcp_listing(engine::RunExit::Ok, first, ""), mcp_listing(engine::RunExit::Ok, second, "")]);
            assert_eq!(roadmap_mcp_off("codex", cwd, &|a, c| fake.list(a, c)).unwrap_err(), format!("{MCP_PREFIX}still enabled: {on}"));
        }
    }

    #[test]
    fn a_claude_run_asks_for_no_listing() {
        let fake = FakeLister::new(vec![]);
        for engine in ["claude", "agy"] {
            assert_eq!(roadmap_mcp_off(engine, Path::new("/u/me/tidepool"), &|a, c| fake.list(a, c)).unwrap(), Vec::<String>::new());
        }
        assert!(fake.asked().is_empty());
    }

    /// The Codex stream on this machine carries `item.completed` items of type `error` (a
    /// config warning) on every run; a run that then exits 0 is completed and its answer read.
    #[test]
    fn a_codex_config_warning_does_not_fail_a_roadmap_run() {
        let warning = r#"{"type":"item.completed","item":{"id":"item_0","type":"error","message":"Codex is ignoring 1 unrecognized configuration setting: `mcp_servers.code-review-graph.type` is ignored"}}"#;
        let answer = r#"{"type":"item.completed","item":{"id":"item_2","type":"agent_message","text":"Done.\n```mezkaa-roadmap\n{}\n```"}}"#;
        let mut s = outcome::StreamSignals::default();
        for l in [r#"{"type":"thread.started","thread_id":"t"}"#, warning, warning, answer, r#"{"type":"turn.completed","usage":{"input_tokens":5,"output_tokens":2}}"#] {
            s.observe_codex(l);
        }
        assert_eq!(s.error_messages.len(), 2);
        assert_eq!(outcome::classify("codex", &engine::RunExit::Ok, &s), outcome::WorkerOutcome::Completed);
        assert!(s.final_text.as_deref().unwrap().ends_with("```mezkaa-roadmap\n{}\n```"));
    }

    /// Review Focus 3 (project keys): every entry that reads or writes a ticket asks the key
    /// rename's guard first (after the test copy's refusal), or reaches a core that does: Start
    /// and its card run, the Board's moves and edits, the New ticket form, the roadmap store, a
    /// chat Undo and the Trello import here; answers, Start again, the phone's taps and the pump
    /// in `answer_run`, feedback Send and Start now in `feedback_run`, chat actions in
    /// `chat_actions` (each tested there with the verbatim text).
    #[test]
    fn every_ticket_entry_asks_the_key_guard_first() {
        let code = lib_code();
        let first_step = |body: &str| -> String {
            let body = &body[body.find("{\n").expect("a body") + 2..];
            body.lines()
                .map(str::trim)
                .find(|l| !l.is_empty() && !l.starts_with("//") && *l != "crate::uitest::refuse_run()?;")
                .unwrap_or_default()
                .to_string()
        };
        for f in [
            "start_agent_run",
            "move_story_in",
            "story_set_design_links",
            "next_ticket_id",
            "scaffold_story",
            "approve_run",
            "play_blocking",
            "start_orchestration_blocking",
        ] {
            let step = first_step(fn_text(code, f));
            assert!(step.starts_with("keys_pending"), "{f}: {step}");
        }
        assert!(first_step(fn_text(code, "resolve_store_dir")).starts_with("let first"));
        assert!(fn_text(code, "resolve_store_dir").contains("keys_pending_at(first.as_deref())?;"));
        // The commands reach those cores.
        assert!(fn_text(code, "move_story").contains("move_story_in(&app,"));
        assert!(fn_text(code, "play_run").contains("play_blocking("));
        assert!(fn_text(code, "start_orchestration").contains("start_orchestration_blocking("));
        assert!(method_text(code, "impl roadmap_run::RoadmapDeps for AppRoadmap", "store_dir").contains("resolve_store_dir(&roots)"));
        assert!(fn_text(code, "roadmap_dir").contains("d.store_dir(group_id)"));
        for (f, core) in [
            ("answer_notice", "answer_run::answer("),
            ("start_again", "answer_run::start_again("),
            ("phone_answer", "answer_run::answer("),
            ("phone_start_again", "answer_run::start_again("),
            ("phone_retry_start", "answer_run::retry_start("),
            ("feedback_send", "feedback_run::send("),
            ("feedback_start_now", "feedback_run::start_now("),
        ] {
            assert!(fn_text(code, f).contains(core), "{f}");
        }
        // The Roadmap screen's read shows what is on disk, with the guard's text as its refusal.
        let get = fn_text(code, "roadmap_get");
        assert!(get.contains("read_store_dir(") && !get.contains("roadmap_dir("), "{get}");
        assert!(get.contains("blocked: keys.or_else(|| start_blocked(&facts)),"));
        // A chat Undo and the Trello import.
        let undo = include_str!("chat_turn.rs");
        let undo = &undo[undo.find("pub fn undo(app: &tauri::AppHandle").unwrap()..];
        assert!(undo.find("crate::keys_pending_for(app, &action.component_path)?;").unwrap() < undo.find("apply_undo(").unwrap());
        let trello = include_str!("trello.rs");
        let imp = &trello[trello.find("pub fn trello_import(").unwrap()..];
        assert!(imp.find("crate::keys_pending_for(&app, component_path.trim())?;").unwrap() < imp.find("cards_of_lists(").unwrap());
    }

    #[test]
    fn the_key_guard_refuses_with_the_journals_text() {
        let d = store_tmp("keys-guard");
        let root = d.join("app");
        std::fs::create_dir_all(&root).unwrap();
        let r = root.to_string_lossy().into_owned();
        assert_eq!(keys_pending_at(Some(&r)), Ok(()));
        assert!(resolve_store_dir(std::slice::from_ref(&root)).is_ok());
        let j = rekey::Journal {
            key: "TIDE".into(),
            project: "Tidepool".into(),
            tickets: Default::default(),
            features: Default::default(),
            last_n: 0,
            error: Some("roadmap.json could not be read".into()),
        };
        rekey::write_journal(&root, &j).unwrap();
        let text = "Ticket keys for Tidepool could not be switched: roadmap.json could not be read. Fix it and restart Mezkaa.";
        assert_eq!(keys_pending_at(Some(&r)).unwrap_err(), text);
        assert_eq!(resolve_store_dir(std::slice::from_ref(&root)).unwrap_err(), text, "every roadmap command");
        assert_eq!(read_store_dir(std::slice::from_ref(&root)).unwrap(), root.join(".mezkaa/roadmap"), "the screen still reads");
        assert_eq!(keys_pending_at(None), Ok(()));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Project keys spec §4.4: the rename runs once at launch, after the roadmap move and before
    /// every other launch step, thread or timeline writer.
    #[test]
    fn rekey_runs_right_after_the_roadmap_move() {
        let code = lib_code();
        let setup = &code[code.find(".setup(|app| {").unwrap()..code.find(".invoke_handler(").unwrap()];
        let at = |w: &str| setup.find(w).unwrap_or_else(|| panic!("{w}"));
        assert_eq!(setup.matches("rekey_at_launch(").count(), 1);
        assert_eq!(code.matches("rekey_at_launch(app.handle());").count(), 1);
        assert!(at("move_roadmaps_at_launch(app.handle());") < at("rekey_at_launch(app.handle());"));
        let after = &setup[at("move_roadmaps_at_launch(app.handle());")..at("rekey_at_launch(app.handle());")];
        assert!(after.lines().skip(1).all(|l| l.trim().is_empty() || l.trim().starts_with("//")), "nothing between: {after}");
        for later in [
            "feedback_run::at_launch(",
            "roadmap_run::at_launch(",
            "roadmap_write::at_launch(",
            "telegram_run::start_at_launch(",
            "pump_at_launch(",
            "feedback_run::run_checker(",
            "std::thread::spawn(",
        ] {
            assert!(at("rekey_at_launch(app.handle());") < at(later), "{later}");
        }
        // The production `RekeyDb` is constructed only there.
        assert_eq!(code.matches("AppRekeyDb { app:").count(), 1, "one construction, the launch's");
        assert!(fn_text(code, "rekey_at_launch").contains("AppRekeyDb { app: app.clone(), group_id: id }"));
    }

    /// The rename's SQLite step takes `Db` only after the story files are listed, and lets it go
    /// before the crash marker is written: no file I/O under the lock.
    #[test]
    fn rekey_db_lists_files_before_the_lock() {
        let code = lib_code();
        let body = &code[code.find("impl rekey::RekeyDb for AppRekeyDb").unwrap()..];
        let body = &body[..body.find("\n}\n").unwrap()];
        let at = |w: &str| body.find(w).unwrap_or_else(|| panic!("{w}"));
        assert!(at("rekey::story_files(roots)") < at("db.0.lock()"));
        assert!(at("db.0.lock()") < at("rekey::rekey_sqlite("));
        assert!(at("rekey::rekey_sqlite(") < at("        }\n        match marker_dir("), "the lock's scope ends first");
        assert!(at("match marker_dir(") < at("rekey::rekey_marker("));
    }

    #[test]
    fn roadmap_move_runs_before_roadmap_at_launch() {
        let code = lib_code();
        let run = &code[code.find("pub fn run() {").unwrap()..];
        let at = |w: &str| run.find(w).unwrap_or_else(|| panic!("{w}"));
        assert!(at("app.manage(RoadmapEdits::default());") < at("move_roadmaps_at_launch("));
        assert!(at("move_roadmaps_at_launch(") < at("feedback_run::at_launch("));
        assert!(at("move_roadmaps_at_launch(") < at("roadmap_run::at_launch("));
        assert!(at("move_roadmaps_at_launch(") < at("roadmap_write::at_launch("));
        assert_eq!(code.matches("move_roadmaps_at_launch(app.handle())").count(), 1);
    }

    /// At launch, before any command or thread: every project's running generation is stopped.
    #[test]
    fn the_roadmap_launch_pass_runs_before_any_command() {
        let code = lib_code();
        let run = &code[code.find("pub fn run() {").unwrap()..];
        let at = |w: &str| run.find(w).unwrap_or_else(|| panic!("{w}"));
        assert!(at("app.manage(Db(Mutex::new(conn)));") < at("roadmap_run::at_launch("));
        assert!(at("app.manage(roadmap_run::Registry::default());") < at("roadmap_run::at_launch("));
        assert!(at("app.manage(RoadmapEdits::default());") < at("roadmap_run::at_launch("));
        assert!(at("roadmap_run::at_launch(") < at("telegram_run::start_at_launch(app.handle());"));
        assert!(at("roadmap_run::at_launch(") < at(".invoke_handler("));
        assert_eq!(code.matches("roadmap_run::at_launch(").count(), 1);
        // A quit ends a running generation's processes, as it does a Trello import's, and
        // marks it closed, never the user's Stop (spec §6.6, §14 check 13).
        let quit = &run[at("tauri::RunEvent::ExitRequested")..];
        assert!(quit.contains("app.state::<roadmap_run::Registry>().stop_for_quit();"), "{quit}");
        assert!(!quit.contains("roadmaps.stop(") && !quit.contains("roadmap_run::stop("), "{quit}");
    }

    /// Spec §4.2 (roadmap tails): a short job takes its busy guard at the top of its command,
    /// before the work is handed off (`hand_off`), and the guard is moved into what does the
    /// work (`moved`, after `hand_off`), so the entry goes when that work ends on every path.
    /// One guard per command.
    fn busy_taken_then_moved(f: &str, name: &str, taken: &str, hand_off: &str, moved: &str) {
        let at = |w: &str| f.find(w).unwrap_or_else(|| panic!("{w} in {name}: {f}"));
        assert!(at(taken) < at(hand_off), "{name}: taken before the work is handed off");
        assert!(at(hand_off) < at(moved), "{name}: moved into the work");
        assert_eq!(f.matches("let busy_guard = ").count(), 1, "{name}: one guard");
    }

    #[test]
    fn busy_guard_taken_in_roadmap_generate() {
        let f = fn_text(lib_code(), "roadmap_generate");
        busy_taken_then_moved(f, "roadmap_generate", "busy(&app, busy::BusyKind::Roadmap,", "spawn_blocking(move || {", "roadmap_run::hand_back(busy_guard)");
        // Before the engines are probed, and into the pipeline's thread through `start`.
        assert!(f.find("busy(&app,").unwrap() < f.find("resolve_roadmap_engines(").unwrap());
        assert!(f.contains("roadmap_run::start(d, reg.clone(), group_id, direction, lenses, research, keep);"));
        guard_back_after_the_edit_lock(f, "roadmap_generate");
    }

    /// Final review M1 (spec §4.1): a roadmap start hands its guard over through
    /// `roadmap_run::hand_back`, takes the edit lock in an inner block, and drops the other end
    /// after that block, so a refused start's guard drops after the edit lock is let go.
    fn guard_back_after_the_edit_lock(f: &str, name: &str) {
        let at = |w: &str| f.find(w).unwrap_or_else(|| panic!("{w} in {name}: {f}"));
        assert_eq!(f.matches("roadmap_run::hand_back(busy_guard)").count(), 1, "{name}");
        assert!(!f.contains("Box::new(busy_guard)"), "{name}");
        assert!(at("roadmap_run::hand_back(busy_guard)") < at("let _edits = roadmap_edit_lock("), "{name}");
        let locked = &f[at("let _edits = roadmap_edit_lock(")..at("drop(back);")];
        assert!(locked.lines().any(|l| l.trim() == "};"), "{name}: the edit lock's block closes before the drop: {f}");
        assert_eq!(f.matches("let _edits = ").count(), 1, "{name}");
    }

    #[test]
    fn busy_guard_taken_in_roadmap_continue() {
        let f = fn_text(lib_code(), "roadmap_continue");
        busy_taken_then_moved(f, "roadmap_continue", "busy(&app, busy::BusyKind::Roadmap,", "spawn_blocking(move || {", "roadmap_run::hand_back(busy_guard)");
        assert!(f.find("busy(&app,").unwrap() < f.find("resolve_roadmap_engines(").unwrap());
        assert!(f.contains("roadmap_run::resume(d, reg.clone(), group_id, keep);"));
        guard_back_after_the_edit_lock(f, "roadmap_continue");
    }

    #[test]
    fn busy_guard_taken_in_roadmap_write_tickets_and_write_again() {
        let code = lib_code();
        for c in ["roadmap_write_tickets", "roadmap_write_again"] {
            let f = fn_text(code, c);
            busy_taken_then_moved(f, c, "busy(&app, busy::BusyKind::Tickets,", "spawn_blocking(move || roadmap_write_start(", "busy_guard))");
        }
        // `roadmap_write_start` probes the engines and hands the guard to the job's thread.
        let w = fn_text(code, "roadmap_write_start");
        assert!(w.contains("busy_guard: busy::BusyGuard"), "{w}");
        assert!(w.contains("roadmap_write::write(d, reg.clone(), group_id, ask, keep, progress);"), "{w}");
        guard_back_after_the_edit_lock(w, "roadmap_write_start");
    }

    #[test]
    fn busy_guard_taken_in_feedback_refresh() {
        let code = lib_code();
        let f = fn_text(code, "feedback_refresh");
        busy_taken_then_moved(f, "feedback_refresh", "busy(&app, busy::BusyKind::PrCheck,", "spawn_blocking(move || {", "let _busy = busy_guard;");
        // Taken whatever the trigger (Screen and Refresh alike): not inside a branch on it.
        let before = &f[..f.find("let busy_guard = ").unwrap()];
        assert!(!before.contains("if ") && !before.contains("match "), "{f}");
        assert!(f.contains("Trigger::Screen") && f.contains("Trigger::Refresh"));
        // Only the user's check registers: never the after-update or background one, and
        // `check_project` stays free of the app and of the tracker.
        assert_eq!(code.matches("BusyKind::PrCheck").count(), 1);
        assert!(!include_str!("feedback_run.rs").contains("busy"));
    }

    #[test]
    fn busy_guard_taken_in_init_component_brief() {
        let f = fn_text(lib_code(), "init_component_brief");
        busy_taken_then_moved(f, "init_component_brief", "busy(&app, busy::BusyKind::Brief,", "spawn_blocking(move || {", "let _busy = busy_guard;");
        assert!(f.contains("chat_turn::folder_name(&root_path)"), "the component's folder name");
    }

    #[test]
    fn busy_guard_taken_in_design_servers_refresh() {
        let f = fn_text(lib_code(), "design_servers_refresh");
        busy_taken_then_moved(f, "design_servers_refresh", "busy(&app, busy::BusyKind::SignIn, None)", "spawn_blocking(move || {", "let _busy = busy_guard;");
        // The folder is checked before anything is listed.
        assert!(f.find("registered_component(").unwrap() < f.find("spawn_blocking(").unwrap());
        // In the work, `Db` is taken only after every listing ended, once, to merge and store.
        let work = &f[f.find("spawn_blocking(").unwrap()..];
        assert!(work.find("refresh_with(").unwrap() < work.find(".lock()").unwrap(), "{work}");
        assert_eq!(work.matches(".lock()").count(), 1, "{work}");
        assert!(!f.contains("OrchState"), "{f}");
        // A fresh folder is removed on every exit.
        assert!(work.find("OnDrop(").unwrap() < work.find("refresh_with(").unwrap(), "{work}");
    }

    #[test]
    fn the_agy_fence_commands_are_registered_and_start_asks_the_fence() {
        let code = lib_code();
        let h = &code[code.find("tauri::generate_handler![").unwrap()..];
        let h = &h[..h.find(']').unwrap()];
        let names: Vec<&str> = h.lines().skip(1).map(|l| l.trim().trim_end_matches(',')).collect();
        for c in ["agy_fence_state", "agy_fence_check"] {
            assert!(names.contains(&c), "{c} is not in generate_handler!");
        }
        // The outcome file is set once, in the setup, in the app data.
        let setup = &code[code.find(".setup(|app| {").unwrap()..code.find(".invoke_handler(").unwrap()];
        assert_eq!(setup.matches("agy_selftest::init(").count(), 1);
        assert!(setup.contains("agy_selftest::init(dir.join(\"agy_fence.json\"))"));
        assert_eq!(code.matches("agy_selftest::init(").count(), 1, "init is called only in the setup");
        // Start: the roles are resolved with Antigravity's fence (ruling R28), before the answers
        // and the pre-flight read the run's engines and roles.
        let f = &code[code.find("fn start_orchestration_blocking(").unwrap()..];
        let f = &f[..f.find("\n}\n").unwrap()];
        let at = |s: &str| f.find(s).unwrap_or_else(|| panic!("{s}"));
        assert_eq!(f.matches("engine_roles::resolve_for_start(").count(), 1);
        assert!(!f.contains("engine_roles::resolve_with_notes("), "Start resolves only through resolve_for_start");
        assert!(at("engine_roles::resolve_for_start(") < at("answer_run::apply_at_start("));
        assert!(at("let engines = start_roles_of.engines;") < at("answer_run::apply_at_start("));
        // The fence is asked inside resolve_for_start's closure: a version still to be tested
        // shows its step line before the test runs.
        assert!(at("let mut agy_fence = ||") < at("engine_roles::resolve_for_start("));
        assert!(at("agy_selftest::version_to_test()") < at("step(&start_steps::agy_fence(&v), None);"));
        assert!(at("step(&start_steps::agy_fence(&v), None);") < at("agy_selftest::fence_ok()"));
        assert!(at("agy_selftest::fence_ok()") < at("engine_roles::resolve_for_start("));
        // A blocking fence line refuses Start with the other issues; agy left out of default
        // pools is a warning; the global hooks are named while agy holds a role.
        assert!(at("issues.extend(agy_blocking);") < at("if !issues.is_empty() {\n        return Err(issues.join(\"\\n\"));\n    }\n\n    // The baseline"));
        assert!(f.contains("report.warnings.extend(agy_left_out);"));
        assert!(f.contains("report.warnings.extend(preflight::agy_hooks_warning(&engine::agy_home()))"));
    }

    #[test]
    fn the_design_server_commands_are_registered() {
        let code = lib_code();
        let h = &code[code.find("tauri::generate_handler![").unwrap()..];
        let h = &h[..h.find(']').unwrap()];
        let names: Vec<&str> = h.lines().skip(1).map(|l| l.trim().trim_end_matches(',')).collect();
        for c in ["design_servers_get", "design_servers_set_tick", "design_servers_refresh"] {
            assert!(names.contains(&c), "{c} is not in generate_handler!");
        }
    }

    /// Settings lists only in a registered component's folder (or an empty folder in the app data).
    #[test]
    fn design_servers_list_only_in_a_registered_component() {
        let c = Connection::open_in_memory().unwrap();
        db::migrate(&c).unwrap();
        db::insert_group(&c, "P", "software", &["/a/app".to_string(), "/a/api".to_string()]).unwrap();
        assert_eq!(registered_component(&c, "/a/api"), Ok(true));
        assert_eq!(registered_component(&c, "/a"), Ok(false));
        assert_eq!(registered_component(&c, "/elsewhere"), Ok(false));
    }

    /// Spec §6.5, ruling R4: a Start merges Claude's listed servers (and nothing of another
    /// engine) into the stored value, keeping the user's ticks.
    #[test]
    fn a_start_merges_claudes_listing() {
        let c = Connection::open_in_memory().unwrap();
        db::migrate(&c).unwrap();
        let mut stored = design_servers::DesignServers::new();
        design_servers::merge_listing(&mut stored, "claude", &["github".to_string()]);
        design_servers::set_tick(&mut stored, "claude", "github", true);
        design_servers::save(&c, &stored).unwrap();
        let sig = |names: &[&str]| {
            let mut s = outcome::StreamSignals::default();
            s.mcp_servers = names.iter().map(|n| (n.to_string(), "connected".to_string())).collect();
            s
        };
        let probes = vec![("codex".to_string(), sig(&["codex-figma"])), ("claude".to_string(), sig(&["claude.ai Figma", "github"]))];
        start_design_merge(&c, &probes).unwrap();
        let s = design_servers::load(&c);
        assert_eq!(s["claude"].listed, vec!["github".to_string(), "claude.ai Figma".to_string()]);
        assert!(design_servers::is_design(&s, "claude", "claude.ai Figma"));
        assert!(design_servers::is_design(&s, "claude", "github"), "the user's tick stays");
        assert!(!s.contains_key("codex"), "only Claude's listing is merged at a Start");
        // No Claude probe: nothing is written.
        let before = db::get_app_state(&c, design_servers::KEY).unwrap();
        start_design_merge(&c, &[("codex".to_string(), sig(&["x"]))]).unwrap();
        assert_eq!(db::get_app_state(&c, design_servers::KEY).unwrap(), before);
    }

    /// The merge sits right after the sign-in probe, takes only `Db` (never `OrchState`) and a
    /// failed merge never refuses the Start.
    #[test]
    fn the_start_merge_follows_the_sign_in_probe() {
        let f = fn_text(lib_code(), "start_orchestration_blocking");
        let at = |w: &str| f.find(w).unwrap_or_else(|| panic!("{w}"));
        assert!(at("engine::probe_engines_signals(") < at("start_design_merge(&conn, &probe_signals)"));
        assert!(at("start_design_merge(&conn, &probe_signals)") < at("if engines.is_empty() {"));
        let m = fn_text(lib_code(), "start_design_merge");
        assert!(!m.contains("OrchState") && !m.contains("emit("), "{m}");
        let block = &f[at("engine::probe_engines_signals(")..at("if engines.is_empty() {")];
        assert!(!block.contains("start_design_merge(&conn, &probe_signals)?"), "a failed merge refuses no Start");
        assert!(!block.contains("OrchState") && !block.contains("st.0.lock"), "no run-state lock around the merge");
    }

    /// Fix wave item 3 (I4/m11): the links command's lock is `board::links_locked_for` alone,
    /// decided under the run state's lock before the links' check and the write.
    #[test]
    fn the_links_command_locks_through_links_locked_for() {
        let f = fn_text(lib_code(), "story_set_design_links");
        let at = |w: &str| f.find(w).unwrap_or_else(|| panic!("{w} in {f}"));
        assert!(at("st.0.lock()") < at("links_locked(&app"));
        assert!(at("links_locked(&app") < at("stories::check_design_links("));
        // The one helper, shared with the chat's edit, holds the rule itself.
        let h = fn_text(lib_code(), "links_locked");
        assert!(h.contains("board::links_locked_for("), "{h}");
        let e = fn_text(lib_code(), "edit_story_in");
        assert!(e.find("st.0.lock()").unwrap() < e.find("links_locked(app").unwrap());
        assert!(e.find("links_locked(app").unwrap() < e.find("compute(&before)").unwrap());
        assert!(!e.contains("board::move_allowed"), "an edit's lock rule is links_locked_for: {e}");
        assert!(at("stories::check_design_links(") < at("stories::set_design_links("));
        assert!(!f.contains("board::links_locked("), "no second composition: {f}");
        assert!(!f.contains("\"preparing\""), "the preparing rule lives in board.rs: {f}");
    }

    /// Fix wave item 1 (I2/m20): a poisoned `Db` lock at Start still reads the stored design
    /// servers (`into_inner`, as the feedback-shots read in the same function does); it never
    /// falls back to an empty store, whose known-name defaults would ignore the user's unticks.
    /// The card run keeps refusing on a poisoned lock: no run starts at all.
    #[test]
    fn a_poisoned_db_at_start_still_reads_the_users_design_servers() {
        let f = fn_text(lib_code(), "start_orchestration_blocking");
        let at = |w: &str| f.find(w).unwrap_or_else(|| panic!("{w}"));
        let block = &f[at("engine::probe_engines_signals(")..at("if engines.is_empty() {")];
        assert!(block.contains("let design_store = {"), "{block}");
        assert!(block.contains(".0.lock().unwrap_or_else(|p| p.into_inner());"), "{block}");
        assert!(!block.contains("DesignServers::new()"), "no empty store on a poisoned lock: {block}");
        let card = fn_text(lib_code(), "start_agent_run");
        let load = &card[card.find("let design_store = {").expect("card load")..];
        let load = &load[..load.find("design_servers::load(").unwrap()];
        assert!(load.contains(".0.lock().map_err(|e| e.to_string())?;"), "the card run refuses on a poisoned lock: {load}");
    }

    #[test]
    fn busy_guard_taken_in_probe_engine_auth() {
        let f = fn_text(lib_code(), "probe_engine_auth");
        busy_taken_then_moved(f, "probe_engine_auth", "busy(&app, busy::BusyKind::SignIn, None)", "spawn_blocking(move || {", "let _busy = busy_guard;");
    }

    #[test]
    fn busy_guard_taken_in_install_tool() {
        let f = fn_text(lib_code(), "install_tool");
        busy_taken_then_moved(f, "install_tool", "busy(&app, busy::BusyKind::Install,", "std::thread::spawn(move || {", "let _busy = busy_guard;");
        // `INSTALL_IN_PROGRESS` stays the install's own lock.
        assert!(f.contains("INSTALL_IN_PROGRESS.compare_exchange("));
    }

    #[test]
    fn busy_guard_taken_in_trello_import() {
        let code = include_str!("trello.rs").split("\nmod tests").next().unwrap();
        let f = fn_text(code, "trello_import");
        busy_taken_then_moved(f, "trello_import", "crate::busy(&app, crate::busy::BusyKind::Trello,", "std::thread::spawn(move || {", "let _busy = busy_guard;");
        let at = |w: &str| f.find(w).unwrap_or_else(|| panic!("{w}"));
        // Before the card fetch, named by the component's folder, gone after the import ends.
        assert!(at("let busy_guard = ") < at("creds_or_err()"));
        assert!(at("let busy_guard = ") < at("cards_of_lists("));
        assert!(f.contains("crate::chat_turn::folder_name(component_path.trim())"));
        assert!(at("let _busy = busy_guard;") < at("reg.finish(&id_thread);"));
        // Final review M2: off the main thread, so the window (the line too) repaints during
        // the card fetch; the arguments, results and errors are the sync command's.
        let head = &code[..code.find("pub fn trello_import(").unwrap()];
        let attrs = &head[head.rfind("///").unwrap()..];
        assert!(attrs.contains("#[tauri::command(async)]"), "{attrs}");
        assert!(!f.contains("main thread"), "{f}");
    }

    /// The tracker's helper: the text is built before `start`, no other state is touched.
    #[test]
    fn the_busy_helper_takes_no_other_lock() {
        let f = fn_text(lib_code(), "busy");
        assert!(f.contains("tracker.start(kind, busy::text(kind, name))"), "{f}");
        assert!(!f.contains("Db") && !f.contains("lock("), "{f}");
    }

    // ---- project keys: the counter every ticket creator takes its id from ----

    /// A fresh folder with components `names`, each with its stories folder.
    pub(crate) fn keys_project(tag: &str, names: &[&str]) -> (PathBuf, Vec<String>) {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let base = std::env::temp_dir().join(format!("mezkaa-keys-{tag}-{}-{nanos}", std::process::id()));
        let paths = names
            .iter()
            .map(|n| {
                let root = base.join(n);
                std::fs::create_dir_all(config::stories_path(&root)).unwrap();
                root.to_string_lossy().into_owned()
            })
            .collect();
        (base, paths)
    }

    pub(crate) fn keys_ticket(root: &str, id: &str) {
        let dir = config::stories_path(Path::new(root));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{id}.md")), format!("---\nid: {id}\ntitle: T {id}\nstatus: ready\n---\nbody\n")).unwrap();
    }

    /// A roadmap feature `id` with these placed ticket ids.
    pub(crate) fn keys_feature(id: &str, placed: &[&str]) -> roadmap_features::Feature {
        use roadmap_features::*;
        Feature {
            id: id.into(),
            title: format!("Feature {id}"),
            kind: Kind::Feature,
            what: "w".into(),
            why: "y".into(),
            evidence: vec![Evidence::User],
            builds_on: vec![],
            priority: Priority::Must,
            size: roadmap::Size::M,
            impact: roadmap::Level::Medium,
            horizon: Horizon::Now,
            components: vec![],
            depends_on: vec![],
            related_tickets: vec![],
            decision: Decision::Undecided,
            yours: vec![],
            by_user: false,
            fresh: false,
            objections: vec![],
            exists_warning: false,
            tickets: vec![],
            tickets_left_out: vec![],
            tickets_note: String::new(),
            tickets_failed: String::new(),
            tickets_unchallenged: false,
            placed: placed
                .iter()
                .map(|p| roadmap_features::Placed { key: p.to_string(), id: p.to_string(), component: "app".into(), title: "t".into() })
                .collect(),
        }
    }

    pub(crate) fn keys_roadmap(first: &str, features: Vec<roadmap_features::Feature>) {
        let r = roadmap_features::Roadmap { features, ..Default::default() };
        roadmap_store::save_roadmap(&roadmap_store::project_dir(Path::new(first)), &r).unwrap();
    }

    #[test]
    fn reserve_ids_counts_every_component_and_the_roadmap() {
        let (base, paths) = keys_project("reserve", &["app", "cli"]);
        keys_ticket(&paths[0], "STORY-3");
        keys_ticket(&paths[0], "TIDE-20-P1");
        keys_ticket(&paths[1], "TIDE-9");
        // A feature of the old form holds no number; a placed record counts even with its file gone.
        keys_roadmap(&paths[0], vec![keys_feature("TIDE-11", &["TIDE-14"]), keys_feature("f-30", &[])]);
        let (db, gid) = test_db_with_project("Tidepool", &paths);
        assert_eq!(reserve_ids_in(&db, gid, 2).unwrap(), ["TIDE-15", "TIDE-16"]);
        // The counter was stored before the ids were returned: nothing on disk changed, yet the next is past them.
        assert_eq!(reserve_ids_in(&db, gid, 1).unwrap(), ["TIDE-17"]);
        // A ticket written by hand past the counter moves it on.
        keys_ticket(&paths[1], "TIDE-40");
        assert_eq!(reserve_ids_in(&db, gid, 1).unwrap(), ["TIDE-41"]);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn retired_chat_counter_is_counted() {
        // `app` once made STORY-20 through the chat; its file is gone, but the number was used.
        let (base, paths) = keys_project("retired_counter", &["app", "cli"]);
        keys_ticket(&paths[1], "TIDE-3");
        let (db, gid) = test_db_with_project("Tidepool", &paths);
        {
            let conn = db.0.lock().unwrap();
            conn.execute("INSERT INTO chat_story_numbers (component_path, last_n) VALUES (?1, 20)", [&paths[0]]).unwrap();
            // Another project's component counts for nothing here.
            conn.execute("INSERT INTO chat_story_numbers (component_path, last_n) VALUES ('/elsewhere', 99)", []).unwrap();
        }
        assert_eq!(reserve_ids_in(&db, gid, 1).unwrap(), ["TIDE-21"]);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn reserve_ids_uses_the_stored_key() {
        let (base, paths) = keys_project("stored_key", &["app"]);
        let (db, gid) = test_db_with_project("my app!", &paths);
        assert_eq!(reserve_ids_in(&db, gid, 1).unwrap(), ["MYAP-1"]);
        db.0.lock().unwrap().execute("UPDATE project_groups SET name = 'Other' WHERE id = ?1", [gid]).unwrap();
        assert_eq!(reserve_ids_in(&db, gid, 1).unwrap(), ["MYAP-2"]);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn reserve_ids_refuses_an_unreadable_roadmap() {
        let (base, paths) = keys_project("bad_roadmap", &["app"]);
        let dir = roadmap_store::project_dir(Path::new(&paths[0]));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("roadmap.json"), "{not json").unwrap();
        let (db, gid) = test_db_with_project("Tidepool", &paths);
        let err = reserve_ids_in(&db, gid, 1).unwrap_err();
        assert!(err.contains("roadmap.json could not be read"), "{err}");
        let file = dir.join("roadmap.json");
        assert!(err.ends_with(&format!("Ticket numbers are read from {}: fix it or remove it.", file.display())), "{err}");
        // Nothing was reserved: the counter has no row.
        let rows: i64 = db.0.lock().unwrap().query_row("SELECT COUNT(*) FROM project_numbers", [], |r| r.get(0)).unwrap();
        assert_eq!(rows, 0);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Every creator reaches the counter through `reserve_ids`/`reserve_id`, and the old per-component counter is gone.
    #[test]
    fn every_ticket_creator_takes_the_project_counter() {
        let code = lib_code();
        assert!(fn_text(code, "next_ticket_id").contains("reserve_id(&app, group_id)"));
        assert!(fn_text(code, "roadmap_approve_locked").contains("let mut next_id = || reserve_id(app, group_id);"));
        let turn = include_str!("chat_turn.rs");
        assert!(turn.contains("crate::reserve_id(app, group_id)"));
        let trello = include_str!("trello.rs");
        assert!(trello.contains("crate::reserve_id(&app_ids, group_id)"));
        for (name, src) in [("lib.rs", code), ("chat_turn.rs", turn), ("trello.rs", trello)] {
            assert!(!src.contains(&["next_story", "_number("].concat()), "{name}");
        }
        let store = include_str!("chat_store.rs");
        assert!(!store.contains(&["fn next_story", "_number"].concat()));
    }

    /// A generation's features, a feature added by hand and a finding turned into a feature
    /// take their ids from the same counter as the tickets; no code makes an `f-<n>` id.
    #[test]
    fn every_feature_creator_takes_the_project_counter() {
        let code = lib_code();
        assert!(method_text(code, ROADMAP_IMPL, "reserve").contains("reserve_ids(&self.0, group_id, k)"));
        for c in ["roadmap_add_feature", "roadmap_add_from_finding"] {
            let f = fn_text(code, c);
            assert!(f.contains("let mut next_id = || reserve_id(&app, group_id);"), "{c}");
            assert!(f.contains("&mut next_id)"), "{c}");
        }
        let run = include_str!("roadmap_run.rs").split("\nmod tests").next().unwrap();
        assert!(run.contains("&mut |n| d.reserve(gid, n))"));
        let features = include_str!("roadmap_features.rs").split("\nmod tests").next().unwrap();
        assert!(!features.contains(&["format!(\"f-", "{"].concat()));
        assert!(!features.contains("fn next_id("));
    }

    /// `reserve_ids` called while the roadmap edit lock is held (as `roadmap_edit` holds it)
    /// does not wait for that lock, and two calls in one edit, before anything is saved, hand
    /// out two numbers: the counter's row is stored before an id is returned.
    #[test]
    fn reserving_inside_an_edit_never_repeats_a_number() {
        let (base, paths) = keys_project("edit", &["app"]);
        keys_roadmap(&paths[0], vec![keys_feature("TIDE-4", &[])]);
        let (db, gid) = test_db_with_project("Tidepool", &paths);
        let edits = RoadmapEdits::default();
        let _held = edits.0.lock().unwrap();
        // Two features made in one edit; roadmap.json on disk is not saved between them.
        let a = reserve_ids_in(&db, gid, 1).unwrap();
        let b = reserve_ids_in(&db, gid, 2).unwrap();
        assert_eq!((a, b), (vec!["TIDE-5".to_string()], vec!["TIDE-6".to_string(), "TIDE-7".to_string()]));
        let _ = std::fs::remove_dir_all(&base);
    }
}
