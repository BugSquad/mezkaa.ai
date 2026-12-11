//! The ONE production construction site for `nav_explore::ExploreDeps` — the
//! real device + engine dependencies behind the exploration loop, mirroring how
//! `qc_run::run` is the single site for `QcDeps`. Not unit-tested: every piece
//! it composes is, and this layer is exercised by the operator verification.

use crate::nav_explore::{ExploreDeps, Outcome, Step};
use crate::ui_driver::UiElement;
use std::path::{Path, PathBuf};

/// Wait after a tap so the screen can transition before the next dump. Without
/// it the loop reads a mid-transition hierarchy and mis-reports "stuck".
pub const SETTLE_MS: u64 = 900;

pub struct BuildRequest {
    /// The real repo — config, secrets, and the graph live here.
    pub component_root: PathBuf,
    /// What gets built/launched (the story worktree, or the component root).
    pub build_root: PathBuf,
    pub package: String,
    /// Engine id used for the per-step decision (e.g. "claude").
    pub engine: String,
    /// Graph key for the target screen.
    pub screen_key: String,
    /// Human-readable screen name, shown to the engine.
    pub target: String,
    /// Marker that confirms arrival.
    pub signature: String,
}

/// Explore toward one screen on a real device and record the result in the graph.
pub fn explore_screen(req: &BuildRequest) -> Result<Outcome, String> {
    let build_root = req.build_root.clone();
    let package = req.package.clone();
    let cred_root = req.component_root.to_string_lossy().to_string();
    let engine = req.engine.clone();
    let target = req.target.clone();
    let signature = req.signature.clone();
    let engine_cwd = req.component_root.clone();

    let mut launch = || {
        crate::android::install_and_launch(&build_root, &package, None, &mut |bin, args, cwd| {
            crate::run_cmd(bin, args, cwd)
        })
    };
    let mut dump = || crate::ui_driver::dump_ui(&mut |args| crate::run_cmd_stdout_bytes(args));
    let mut tap_text = |text: &str| -> Result<(), String> {
        let els = crate::ui_driver::dump_ui(&mut |args| crate::run_cmd_stdout_bytes(args))?;
        let el = crate::ui_driver::find_clickable_by_text(&els, text)
            .ok_or_else(|| format!("no clickable element with text '{text}'"))?;
        let (x, y) = el.center();
        crate::ui_driver::tap(&mut |args| crate::run_cmd(&args[0], &args[1..], Path::new(".")), x, y)?;
        std::thread::sleep(std::time::Duration::from_millis(SETTLE_MS));
        Ok(())
    };
    let mut type_text = |t: &str| {
        crate::ui_driver::type_text(&mut |args| crate::run_cmd(&args[0], &args[1..], Path::new(".")), t)
    };
    let mut resolve_credential = |field: &str| -> Result<String, String> {
        crate::secrets::test_account_secret(&cred_root, field)?
            .ok_or_else(|| format!("no test-account '{field}' set for this component"))
    };
    let mut decide = |els: &[UiElement], hist: &[String]| -> Step {
        let prompt = crate::nav_explore::build_decide_prompt(&target, &signature, els, hist);
        // An engine transport/quota failure must fail CLOSED to Stuck, never a
        // blind tap — the loop then records NeedsAttention.
        match engine_reply(&engine, &prompt, &engine_cwd) {
            Ok(reply) => crate::nav_explore::parse_step(&reply),
            Err(e) => Step::Stuck { reason: format!("engine error: {e}") },
        }
    };

    let mut deps = ExploreDeps {
        launch: &mut launch,
        dump: &mut dump,
        tap_text: &mut tap_text,
        type_text: &mut type_text,
        resolve_credential: &mut resolve_credential,
        decide: &mut decide,
    };
    let (path, outcome) = crate::nav_explore::explore(&req.signature, &mut deps);
    crate::nav_explore::record_outcome(
        &req.component_root, &req.screen_key, &req.package, &req.signature, &path, &outcome,
    )?;
    Ok(outcome)
}

/// One prompt -> one reply from an engine, mirroring `qc::claude_review_runner`.
/// The run is a plain read-only review argv (closed tool set on Claude): the exploration
/// decision is a pure judgment over the dumped UI elements, never a file edit.
fn engine_reply(engine: &str, prompt: &str, cwd: &Path) -> Result<String, String> {
    let args = crate::engine::review_argv(engine, "", prompt)?;
    let usage = std::sync::Arc::new(std::sync::Mutex::new(crate::engine::RunUsage::default()));
    let acc = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let acc2 = acc.clone();
    let mut on_line = move |line: &str| {
        let mut s = acc2.lock().unwrap();
        s.push_str(line);
        s.push('\n');
    };
    crate::engine::spawn_and_stream_agent_metered(engine, &args, cwd, &mut on_line, &mut |_kill| {}, &usage)?;
    let out = acc.lock().unwrap().clone();
    Ok(out)
}

/// The flow that reaches this screen, following the graph's recorded status:
/// - `Ready` → return the flow, no exploration.
/// - `NeedsAttention` → return `None`, no exploration (a known-unreachable
///   screen is not retried on demand).
/// - No entry at all → explore on demand.
///
/// The retry path for a `NeedsAttention` screen is the explicit
/// operator-triggered pre-warm sweep (`prewarm_component`/`nav_prewarm`),
/// which deliberately re-attempts anything not `Ready`; that split is
/// intentional, so this function must not be changed to also re-explore here.
pub fn ensure_screen(req: &BuildRequest) -> Result<Option<String>, String> {
    let graph = crate::nav_graph::load(&req.component_root);
    if let Some(node) = graph.screens.get(&req.screen_key) {
        match node.status {
            crate::nav_graph::ScreenStatus::Ready => return Ok(Some(node.flow_path.clone())),
            crate::nav_graph::ScreenStatus::NeedsAttention { .. } => return Ok(None),
        }
    }
    match explore_screen(req)? {
        Outcome::Reached => Ok(crate::nav_graph::load(&req.component_root)
            .screens
            .get(&req.screen_key)
            .map(|n| n.flow_path.clone())),
        Outcome::Failed { .. } => Ok(None),
    }
}

/// Pre-warm every story-targeted screen that has no `Ready` flow yet. A screen
/// that cannot be reached is recorded `NeedsAttention` and the sweep continues.
pub fn prewarm_component(
    component_root: &Path,
    build_root: &Path,
    package: &str,
    engine: &str,
) -> Vec<(String, Outcome)> {
    let dir = crate::config::stories_path(component_root).to_string_lossy().to_string();
    let stories = crate::stories::parse_stories(dir).unwrap_or_default();
    let mut out: Vec<(String, Outcome)> = Vec::new();
    let graph = crate::nav_graph::load(component_root);
    for story in &stories {
        let Some(design) = story.frontmatter.design.as_ref() else { continue };
        for frame in &design.frames {
            let has_node = frame.node.as_deref().map(str::trim).is_some_and(|n| !n.is_empty());
            if !has_node {
                continue;
            }
            let key = crate::nav_graph::screen_key(&frame.name);
            if key.is_empty() || out.iter().any(|(k, _)| k == &key) {
                continue;
            }
            if graph.screens.get(&key).map(|n| n.status == crate::nav_graph::ScreenStatus::Ready).unwrap_or(false) {
                continue; // already have a verified flow
            }
            let req = BuildRequest {
                component_root: component_root.to_path_buf(),
                build_root: build_root.to_path_buf(),
                package: package.to_string(),
                engine: engine.to_string(),
                screen_key: key.clone(),
                target: frame.name.clone(),
                signature: frame.name.clone(),
            };
            let outcome = match explore_screen(&req) {
                Ok(o) => o,
                Err(e) => Outcome::Failed { reason: e },
            };
            out.push((key, outcome));
        }
    }
    out
}
