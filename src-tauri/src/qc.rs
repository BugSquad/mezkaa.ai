//! Visual QC: types, the reviewer prompt, verdict parsing, and the verify_story
//! pipeline. The reviewer judges a rendered screenshot against a DesignSpec.

use crate::figma;
use std::path::Path;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct Finding {
    pub severity: String,
    pub area: String,
    pub expected: String,
    pub actual: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct QcVerdict {
    pub pass: bool,
    pub score: u8,
    pub findings: Vec<Finding>,
    pub notes: String,
}

/// Why a QC run ended without a verdict. The variant decides routing in the
/// Judge loop, so it is chosen by WHICH pipeline step failed — never by matching
/// substrings in an error message.
#[derive(Debug, Clone, PartialEq)]
pub enum QcError {
    /// The story's own design metadata is wrong (no `design:` block, unknown
    /// frame, unparseable node URL). No engine edit can fix it.
    Design(String),
    /// The engine's output is at fault: gradle compile/install failure, an
    /// invalid Maestro flow, or a flow that could not reach the screen. Fixable.
    Build(String),
    /// The machine is not ready: no emulator, adb missing, Figma unreachable or
    /// unauthorized, artifact directory unwritable. Not engine-fixable.
    Environment(String),
}

impl QcError {
    pub fn message(&self) -> &str {
        match self {
            QcError::Design(m) | QcError::Build(m) | QcError::Environment(m) => m,
        }
    }
}

impl std::fmt::Display for QcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = match self {
            QcError::Design(_) => "design",
            QcError::Build(_) => "build",
            QcError::Environment(_) => "environment",
        };
        write!(f, "{kind}: {}", self.message())
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct QcEvent {
    pub phase: String,
    pub message: String,
    /// Which story this event belongs to. The pipeline leaves this empty; the
    /// emit site stamps it, so the UI can ignore events from a run the user has
    /// already navigated away from instead of showing them under another story.
    pub story_path: String,
}

impl QcEvent {
    pub fn new(phase: &str, message: impl Into<String>) -> Self {
        QcEvent { phase: phase.into(), message: message.into(), story_path: String::new() }
    }

    pub fn for_story(mut self, story_path: &str) -> Self {
        self.story_path = story_path.to_string();
        self
    }
}

/// Convention: the reviewer ends with a line `QC_VERDICT: { ...json... }`.
/// Fail closed if no parseable verdict is found (same defensive posture as
/// `orchestrator::parse_verdict`).
pub fn parse_qc_verdict(engine_output: &str) -> QcVerdict {
    for line in engine_output.lines().rev() {
        if let Some(json) = line.trim().strip_prefix("QC_VERDICT:") {
            if let Ok(v) = serde_json::from_str::<QcVerdict>(json.trim()) {
                return v;
            }
        }
    }
    QcVerdict {
        pass: false,
        score: 0,
        findings: vec![Finding {
            severity: "blocker".into(),
            area: "reviewer".into(),
            expected: "a QC_VERDICT json line".into(),
            actual: "none".into(),
        }],
        notes: "no parseable verdict from reviewer".into(),
    }
}

/// Build the read-only QC prompt: read the rendered screenshot, compare it to
/// the exact structured spec, and emit a single machine-readable verdict line.
pub fn build_qc_prompt(spec: &figma::DesignSpec, screenshot_abs_path: &str) -> String {
    let spec_json = serde_json::to_string_pretty(spec).unwrap_or_else(|_| "{}".into());
    format!(
"You are a visual QC reviewer. DO NOT edit any files — this is read-only judgment.

Read the rendered screenshot image at this path: {path}

Compare what actually rendered against the EXACT design spec below. The spec lists \
each element with its required tokens (fill hex, corner_radius in dp, padding \
[top,right,bottom,left], text, font, font_size, font_weight). Flag every concrete \
deviation you can see: wrong or off color, wrong text, wrong/missing element, clearly \
wrong spacing or radius, wrong font size/weight. Judge only what is visible in the \
screenshot; when a token cannot be verified visually, do not flag it.

DESIGN SPEC (frame {frame}, {w}x{h}):
{spec}

Then output, as the VERY LAST line, exactly one verdict in this form (compact JSON, no \
code fence):
QC_VERDICT: {{\"pass\": <bool>, \"score\": <0-100>, \"findings\": [{{\"severity\":\"low|med|high|blocker\",\"area\":\"<element>\",\"expected\":\"<value>\",\"actual\":\"<what you saw>\"}}], \"notes\": \"<one line>\"}}
Set pass=false if any high/blocker finding exists.",
        path = screenshot_abs_path,
        frame = spec.frame,
        w = spec.width, h = spec.height,
        spec = spec_json,
    )
}

/// Judge the screenshot against the spec. `run_engine(prompt)` returns the
/// engine's full stdout; injected so this is testable without spawning Claude.
pub fn run_visual_review(
    spec: &figma::DesignSpec,
    screenshot_abs_path: &str,
    _cwd: &Path,
    run_engine: &mut dyn FnMut(&str) -> Result<String, String>,
) -> QcVerdict {
    let prompt = build_qc_prompt(spec, screenshot_abs_path);
    match run_engine(&prompt) {
        Ok(output) => parse_qc_verdict(&output),
        Err(e) => QcVerdict {
            pass: false,
            score: 0,
            findings: vec![Finding {
                severity: "blocker".into(),
                area: "reviewer".into(),
                expected: "a completed review run".into(),
                actual: e.clone(),
            }],
            notes: format!("reviewer engine failed: {e}"),
        },
    }
}

/// Production runner: headless `claude` run in `cwd` (the component's `qc/` dir).
/// QC is read-only judgment: the reviewer's tool set is closed (`Read`, `Glob`, `Grep`, no MCP;
/// `engine::claude_closed_read_flags`), enough to open the screenshot PNG, but it cannot edit the component even if the story
/// or Figma content tries to talk it into doing so. Accumulates streamed stdout
/// into one string for `parse_qc_verdict`.
pub fn claude_review_runner(prompt: &str, cwd: &Path) -> Result<String, String> {
    let args = crate::engine::review_argv("claude", "", prompt)?;
    let usage = std::sync::Arc::new(std::sync::Mutex::new(crate::engine::RunUsage::default()));
    let acc = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let acc2 = acc.clone();
    let mut on_line = move |line: &str| {
        let mut s = acc2.lock().unwrap();
        s.push_str(line);
        s.push('\n');
    };
    crate::engine::spawn_and_stream_agent_metered(
        "claude", &args, cwd, &mut on_line, &mut |_kill| {}, &usage,
    )?;
    let out = acc.lock().unwrap().clone();
    Ok(out)
}

/// Pull the frame's Figma file URL, node URL, and (optional) deep-link route from
/// a parsed story. Errors clearly if the story isn't QC-ready.
pub fn resolve_frame(
    story: &crate::stories::ParsedStory,
    frame_name: &str,
) -> Result<(String, String, Option<String>), String> {
    let design = story.frontmatter.design.as_ref()
        .ok_or("story has no `design:` block — cannot QC")?;
    let file_url = design.figma_file.clone()
        .ok_or("story `design.figma_file` is empty")?;
    let frame = design.frames.iter().find(|f| f.name == frame_name)
        .ok_or_else(|| format!("frame '{frame_name}' not found in story design.frames"))?;
    let node_url = frame.node.clone()
        .ok_or_else(|| format!("frame '{frame_name}' has no `node:` URL"))?;
    let route = story.frontmatter.qc.as_ref().and_then(|q| q.route.clone())
        .filter(|r| !r.is_empty());
    Ok((file_url, node_url, route))
}

/// How QC reaches the screen to capture. Resolved from the story's `qc` block by
/// precedence — a story is expected to set one; precedence only disambiguates an
/// accidental combination.
#[derive(Debug, PartialEq)]
pub enum NavMode {
    /// Screencap whatever is already on the device (no install, no launch).
    SkipLaunch,
    /// Run the Maestro flow at this component-root-relative path; the flow launches.
    Flow(String),
    /// Install + deep-link launch (`am start -d <route>`).
    Route(String),
    /// Install + plain launcher start.
    PlainLaunch,
}

/// Precedence: skip_launch > nav_flow > route > plain. Empty strings are unset.
pub fn resolve_nav_mode(qc: Option<&crate::stories::Qc>) -> NavMode {
    resolve_nav_mode_with(qc, None)
}

/// Nav mode with an optional graph-provided flow. Precedence:
/// skip_launch > the story's explicit `qc.nav_flow` > the graph's flow > `qc.route` > plain launch.
/// The story's own nav_flow stays an override so an author can pin a specific
/// flow; the graph fills the (common) case where the story declares none.
pub fn resolve_nav_mode_with(qc: Option<&crate::stories::Qc>, graph_flow: Option<&str>) -> NavMode {
    if qc.and_then(|q| q.skip_launch).unwrap_or(false) {
        return NavMode::SkipLaunch;
    }
    if let Some(f) = qc.and_then(|q| q.nav_flow.as_deref()).map(str::trim).filter(|s| !s.is_empty()) {
        return NavMode::Flow(f.to_string());
    }
    if let Some(f) = graph_flow.map(str::trim).filter(|s| !s.is_empty()) {
        return NavMode::Flow(f.to_string());
    }
    if let Some(r) = qc.and_then(|q| q.route.as_ref()).filter(|s| !s.is_empty()) {
        return NavMode::Route(r.clone());
    }
    NavMode::PlainLaunch
}

#[derive(Debug)]
pub struct QcRun {
    pub verdict: QcVerdict,
    pub reference_json: String,
    pub screenshot_png: String,
    pub thumbnail_png: Option<String>,
}

/// Default wait after launch before screenshotting, so a splash / transition
/// settles and the target screen composes. Overridable per story via
/// `qc.capture_delay_ms`.
pub const DEFAULT_CAPTURE_DELAY_MS: u64 = 6000;

/// All the impure steps the pipeline needs, injected so the orchestration is
/// unit-testable and the production wiring (Task 6) supplies real closures.
pub struct QcDeps<'a> {
    pub qc_dir: &'a Path,
    pub package: &'a str,
    /// Probe that a device/emulator is actually connected. Runs BEFORE any build,
    /// so a later gradle failure is unambiguously the engine's fault rather than
    /// a missing device. Err → `QcError::Environment`.
    pub check_device: &'a mut dyn FnMut() -> Result<(), String>,
    pub fetch_spec: &'a mut dyn FnMut(&str, &str, &str) -> Result<figma::DesignSpec, String>,
    pub install_launch: &'a mut dyn FnMut(&Path, Option<&str>) -> Result<(), String>,
    /// Build+install the APK without launching (nav_flow mode; the flow launches).
    pub install_only: &'a mut dyn FnMut(&Path) -> Result<(), String>,
    /// Run the Maestro flow at the given ABSOLUTE path. Err ends the run.
    pub run_flow: &'a mut dyn FnMut(&Path) -> Result<(), String>,
    /// Block for the given number of milliseconds (real sleep in production,
    /// a no-op in tests) so the launched screen can settle before capture.
    pub settle: &'a mut dyn FnMut(u64),
    pub capture: &'a mut dyn FnMut(&Path) -> Result<(), String>,
    pub review: &'a mut dyn FnMut(&figma::DesignSpec, &str) -> QcVerdict,
    pub emit: &'a mut dyn FnMut(QcEvent),
}

/// The QC pipeline: resolve → design spec → install+launch → screenshot → review →
/// persist. Emits a `QcEvent` per phase. Any step's Err ends the run with a typed
/// error (never hangs).
pub fn verify_story(
    component_root: &Path,
    story_path: &Path,
    frame_name: &str,
    graph_flow: Option<&str>,
    deps: &mut QcDeps,
) -> Result<QcRun, QcError> {
    let story = crate::stories::parse_story_file(story_path).map_err(QcError::Design)?;
    let (file_url, node_url, _route) = resolve_frame(&story, frame_name).map_err(QcError::Design)?;
    let file_key = figma::figma_file_key(&file_url).map_err(QcError::Design)?;
    let node_id = figma::figma_node_id(&node_url).map_err(QcError::Design)?;
    let slug: String = frame_name.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();

    // Device first: everything below either builds or talks to the device, and a
    // dead device would otherwise surface as an unfixable "build" failure.
    (deps.check_device)().map_err(QcError::Environment)?;

    (deps.emit)(QcEvent::new("design", format!("fetching Figma node {node_id}")));
    let spec = (deps.fetch_spec)(&file_key, &node_id, frame_name).map_err(QcError::Environment)?;
    let ref_path = deps.qc_dir.join(format!("reference-{slug}.json"));
    std::fs::write(&ref_path, serde_json::to_string_pretty(&spec).unwrap_or_default())
        .map_err(|e| QcError::Environment(format!("write reference json: {e}")))?;

    let nav = resolve_nav_mode_with(story.frontmatter.qc.as_ref(), graph_flow);
    let settle_ms = story.frontmatter.qc.as_ref()
        .and_then(|q| q.capture_delay_ms)
        .unwrap_or(DEFAULT_CAPTURE_DELAY_MS);
    match &nav {
        NavMode::SkipLaunch => {
            (deps.emit)(QcEvent::new("launch",
                "skip_launch — capturing the app already on screen (no rebuild/relaunch)".to_string()));
        }
        NavMode::Flow(rel) => {
            // Validate the flow before any expensive build. Shared with the author
            // run (Slice 2b) so a flow that passes at author time cannot fail here.
            let flow_abs = crate::maestro::validate_flow(component_root, rel, deps.package)
                .map_err(QcError::Build)?;
            (deps.emit)(QcEvent::new("flow", format!("running {rel}")));
            (deps.install_only)(component_root).map_err(QcError::Build)?; // gradle install; the flow launches
            (deps.run_flow)(&flow_abs).map_err(QcError::Build)?;
            (deps.emit)(QcEvent::new("settle", format!("waiting {settle_ms}ms for the screen to settle")));
            (deps.settle)(settle_ms);
        }
        other => {
            // Route or PlainLaunch: install + (deep-link | plain) launch, then settle.
            let route_opt = match other { NavMode::Route(r) => Some(r.as_str()), _ => None };
            (deps.emit)(QcEvent::new("launch", "gradle install + launch on emulator".to_string()));
            (deps.install_launch)(component_root, route_opt).map_err(QcError::Build)?;
            (deps.emit)(QcEvent::new("settle", format!("waiting {settle_ms}ms for the screen to settle")));
            (deps.settle)(settle_ms);
        }
    }

    (deps.emit)(QcEvent::new("capture", "screencap".to_string()));
    let shot_path = deps.qc_dir.join(format!("screenshot-{slug}.png"));
    (deps.capture)(&shot_path).map_err(QcError::Environment)?;

    (deps.emit)(QcEvent::new("review", "visual review vs design spec".to_string()));
    let shot_abs = shot_path.to_string_lossy().to_string();
    let verdict = (deps.review)(&spec, &shot_abs);
    std::fs::write(deps.qc_dir.join("verdict.json"),
        serde_json::to_string_pretty(&verdict).unwrap_or_default())
        .map_err(|e| QcError::Environment(format!("write verdict json: {e}")))?;

    (deps.emit)(QcEvent::new("done",
        format!("verdict: {} ({}%)", if verdict.pass { "PASS" } else { "FAIL" }, verdict.score)));
    Ok(QcRun {
        verdict,
        reference_json: ref_path.to_string_lossy().to_string(),
        screenshot_png: shot_path.to_string_lossy().to_string(),
        thumbnail_png: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_story(dir: &Path, body: &str) -> std::path::PathBuf {
        let p = dir.join("STORY-QC.md");
        std::fs::write(&p, body).unwrap();
        p
    }

    #[test]
    fn resolve_frame_reads_figma_and_route() {
        let dir = std::env::temp_dir().join(format!("qc_story_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let md = "---\nid: STORY-QC\ntitle: T\ncomponent: cmp\nplatform: android\n\
design:\n  figma_file: https://figma.com/design/KEY/App\n  frames:\n    - name: List\n      node: https://figma.com/design/KEY/App?node-id=1-2\n\
qc:\n  route: app://destinations\n---\nbody\n";
        let path = write_story(&dir, md);
        let story = crate::stories::parse_story_file(&path).unwrap();
        let (file_url, node_url, route) = resolve_frame(&story, "List").unwrap();
        assert!(file_url.contains("KEY"));
        assert!(node_url.contains("node-id=1-2"));
        assert_eq!(route.as_deref(), Some("app://destinations"));

        assert!(resolve_frame(&story, "DoesNotExist").is_err());
    }

    #[test]
    fn verify_story_runs_all_phases_and_writes_artifacts() {
        let dir = std::env::temp_dir().join(format!("qc_run_{}", std::process::id()));
        let qcdir = dir.join("qc");
        std::fs::create_dir_all(&qcdir).unwrap();
        let md = "---\nid: STORY-QC\ntitle: T\ncomponent: cmp\nplatform: android\n\
design:\n  figma_file: https://figma.com/design/KEY/App\n  frames:\n    - name: List\n      node: https://figma.com/design/KEY/App?node-id=1-2\n\
qc:\n  route: app://destinations\n---\nbody\n";
        let story_path = dir.join("STORY-QC.md");
        std::fs::write(&story_path, md).unwrap();

        let spec = figma::DesignSpec { frame: "List".into(), width: 360.0, height: 800.0, elements: vec![] };
        let mut phases: Vec<String> = Vec::new();
        let mut settled: Vec<u64> = Vec::new();
        let mut deps = QcDeps {
            qc_dir: &qcdir,
            package: "com.example.app",
            check_device: &mut || Ok(()),
            fetch_spec: &mut |_fk, _nid, _frame| Ok(spec.clone()),
            install_launch: &mut |_root, _route| Ok(()),
            install_only: &mut |_root| Ok(()),
            run_flow: &mut |_flow| Ok(()),
            settle: &mut |ms| settled.push(ms),
            capture: &mut |out| { std::fs::write(out, vec![0x89, b'P',b'N',b'G']).map_err(|e| e.to_string()) },
            review: &mut |_spec, _shot| QcVerdict { pass: true, score: 90, findings: vec![], notes: "ok".into() },
            emit: &mut |ev: QcEvent| phases.push(ev.phase),
        };
        let run = verify_story(std::path::Path::new("/repo"), &story_path, "List", None, &mut deps).unwrap();

        assert!(run.verdict.pass);
        assert!(std::path::Path::new(&run.reference_json).exists());
        assert!(std::path::Path::new(&run.screenshot_png).exists());
        assert!(phases.iter().any(|p| p == "design"));
        assert!(phases.iter().any(|p| p == "settle"));
        assert!(phases.iter().any(|p| p == "capture"));
        assert!(phases.iter().any(|p| p == "review"));
        assert!(phases.iter().any(|p| p == "done"));
        // Settle ran once between launch and capture with the default delay.
        assert_eq!(settled, vec![DEFAULT_CAPTURE_DELAY_MS]);
    }

    #[test]
    fn verify_story_skip_launch_captures_current_screen_without_launch_or_settle() {
        let dir = std::env::temp_dir().join(format!("qc_skip_{}", std::process::id()));
        let qcdir = dir.join("qc");
        std::fs::create_dir_all(&qcdir).unwrap();
        let md = "---\nid: STORY-QC\ntitle: T\ncomponent: cmp\nplatform: android\n\
design:\n  figma_file: https://figma.com/design/KEY/App\n  frames:\n    - name: List\n      node: https://figma.com/design/KEY/App?node-id=1-2\n\
qc:\n  skip_launch: true\n---\nbody\n";
        let story_path = dir.join("STORY-QC-SKIP.md");
        std::fs::write(&story_path, md).unwrap();

        let spec = figma::DesignSpec { frame: "List".into(), width: 360.0, height: 800.0, elements: vec![] };
        let mut phases: Vec<String> = Vec::new();
        let mut launched = 0u32;
        let mut settled = 0u32;
        let mut deps = QcDeps {
            qc_dir: &qcdir,
            package: "com.example.app",
            check_device: &mut || Ok(()),
            fetch_spec: &mut |_fk, _nid, _frame| Ok(spec.clone()),
            install_launch: &mut |_root, _route| { launched += 1; Ok(()) },
            install_only: &mut |_root| Ok(()),
            run_flow: &mut |_flow| Ok(()),
            settle: &mut |_ms| { settled += 1; },
            capture: &mut |out| { std::fs::write(out, vec![0x89, b'P',b'N',b'G']).map_err(|e| e.to_string()) },
            review: &mut |_spec, _shot| QcVerdict { pass: true, score: 90, findings: vec![], notes: "ok".into() },
            emit: &mut |ev: QcEvent| phases.push(ev.phase),
        };
        verify_story(std::path::Path::new("/repo"), &story_path, "List", None, &mut deps).unwrap();

        assert_eq!(launched, 0, "skip_launch must not install/launch");
        assert_eq!(settled, 0, "skip_launch must not settle");
        assert!(phases.iter().any(|p| p == "capture"));
        assert!(!phases.iter().any(|p| p == "settle"));
    }

    #[test]
    fn nav_mode_precedence() {
        use crate::stories::Qc;
        let mk = |skip: Option<bool>, flow: Option<&str>, route: Option<&str>| Qc {
            route: route.map(String::from),
            nav_flow: flow.map(String::from),
            test_env: None,
            states_to_capture: vec![],
            capture_delay_ms: None,
            skip_launch: skip,
        };
        // skip_launch wins over everything
        assert_eq!(resolve_nav_mode(Some(&mk(Some(true), Some("f.yaml"), Some("app://x")))), NavMode::SkipLaunch);
        // nav_flow beats route
        assert_eq!(resolve_nav_mode(Some(&mk(None, Some("f.yaml"), Some("app://x")))), NavMode::Flow("f.yaml".into()));
        // route when no flow
        assert_eq!(resolve_nav_mode(Some(&mk(None, None, Some("app://x")))), NavMode::Route("app://x".into()));
        // nothing set -> plain
        assert_eq!(resolve_nav_mode(Some(&mk(None, None, None))), NavMode::PlainLaunch);
        // no qc block -> plain
        assert_eq!(resolve_nav_mode(None), NavMode::PlainLaunch);
        // empty strings are treated as unset
        assert_eq!(resolve_nav_mode(Some(&mk(Some(false), Some(""), Some("")))), NavMode::PlainLaunch);
    }

    #[test]
    fn resolve_nav_mode_trims_nav_flow_and_treats_blank_as_unset() {
        // Author-time (runtime::flow_deliverable) trims; QC must agree, or a
        // padded value validates at author time and 404s at QC time.
        use crate::stories::Qc;
        let mk = |flow: Option<&str>| Qc {
            route: None,
            nav_flow: flow.map(String::from),
            test_env: None,
            states_to_capture: vec![],
            capture_delay_ms: None,
            skip_launch: None,
        };
        let padded = mk(Some("  qc/flows/login.yaml  "));
        assert_eq!(resolve_nav_mode(Some(&padded)), NavMode::Flow("qc/flows/login.yaml".into()));
        let blank = mk(Some("   "));
        assert_ne!(
            resolve_nav_mode(Some(&blank)),
            NavMode::Flow("   ".into()),
            "a whitespace-only nav_flow is unset, not a flow"
        );
        assert_eq!(resolve_nav_mode(Some(&blank)), NavMode::PlainLaunch);
    }

    #[test]
    fn resolve_nav_mode_with_graph_flow_precedence() {
        use crate::stories::Qc;
        let mk = |flow: Option<&str>, route: Option<&str>| Qc {
            route: route.map(String::from),
            nav_flow: flow.map(String::from),
            test_env: None,
            states_to_capture: vec![],
            capture_delay_ms: None,
            skip_launch: None,
        };
        // graph flow used when the story has no nav_flow and no route
        assert_eq!(
            resolve_nav_mode_with(Some(&mk(None, None)), Some("qc/flows/graph.yaml")),
            NavMode::Flow("qc/flows/graph.yaml".into())
        );
        // no qc block at all -> graph flow still used
        assert_eq!(
            resolve_nav_mode_with(None, Some("qc/flows/graph.yaml")),
            NavMode::Flow("qc/flows/graph.yaml".into())
        );
        // story's explicit nav_flow WINS over a graph flow
        assert_eq!(
            resolve_nav_mode_with(Some(&mk(Some("qc/flows/story.yaml"), None)), Some("qc/flows/graph.yaml")),
            NavMode::Flow("qc/flows/story.yaml".into())
        );
        // skip_launch still wins over everything, including a graph flow
        let mut skip = mk(None, None);
        skip.skip_launch = Some(true);
        assert_eq!(
            resolve_nav_mode_with(Some(&skip), Some("qc/flows/graph.yaml")),
            NavMode::SkipLaunch
        );
        // a whitespace-only graph flow is unset -> falls through to route
        assert_eq!(
            resolve_nav_mode_with(Some(&mk(None, Some("app://x"))), Some("   ")),
            NavMode::Route("app://x".into())
        );
        // a whitespace-only graph flow with no route -> plain launch
        assert_eq!(resolve_nav_mode_with(Some(&mk(None, None)), Some("   ")), NavMode::PlainLaunch);
        // graph flow takes precedence over route
        assert_eq!(
            resolve_nav_mode_with(Some(&mk(None, Some("app://x"))), Some("qc/flows/graph.yaml")),
            NavMode::Flow("qc/flows/graph.yaml".into())
        );
    }

    #[test]
    fn verify_story_nav_flow_installs_runs_flow_then_captures() {
        let dir = std::env::temp_dir().join(format!("qc_flow_{}", std::process::id()));
        let qcdir = dir.join("qc");
        let flowsdir = qcdir.join("flows");
        std::fs::create_dir_all(&flowsdir).unwrap();
        // A flow whose appId matches the runner package below.
        std::fs::write(flowsdir.join("login.yaml"),
            "appId: com.example.app\n---\n- launchApp\n- tapOn: Sign in\n").unwrap();
        let md = "---\nid: STORY-QC\ntitle: T\ncomponent: cmp\nplatform: android\n\
design:\n  figma_file: https://figma.com/design/KEY/App\n  frames:\n    - name: List\n      node: https://figma.com/design/KEY/App?node-id=1-2\n\
qc:\n  nav_flow: qc/flows/login.yaml\n---\nbody\n";
        let story_path = dir.join("STORY-QC-FLOW.md");
        std::fs::write(&story_path, md).unwrap();

        let spec = figma::DesignSpec { frame: "List".into(), width: 360.0, height: 800.0, elements: vec![] };
        let mut phases: Vec<String> = Vec::new();
        let mut install_only_calls = 0u32;
        let mut am_launch_calls = 0u32;
        let mut flow_calls: Vec<String> = Vec::new();
        let mut settled: Vec<u64> = Vec::new();
        {
            let mut deps = QcDeps {
                qc_dir: &qcdir,
                package: "com.example.app",
                check_device: &mut || Ok(()),
                fetch_spec: &mut |_fk, _nid, _frame| Ok(spec.clone()),
                install_launch: &mut |_root, _route| { am_launch_calls += 1; Ok(()) },
                install_only: &mut |_root| { install_only_calls += 1; Ok(()) },
                run_flow: &mut |flow_abs| { flow_calls.push(flow_abs.display().to_string()); Ok(()) },
                settle: &mut |ms| settled.push(ms),
                capture: &mut |out| { std::fs::write(out, vec![0x89, b'P', b'N', b'G']).map_err(|e| e.to_string()) },
                review: &mut |_spec, _shot| QcVerdict { pass: true, score: 90, findings: vec![], notes: "ok".into() },
                emit: &mut |ev: QcEvent| phases.push(ev.phase),
            };
            let run = verify_story(dir.as_path(), &story_path, "List", None, &mut deps).unwrap();
            assert!(run.verdict.pass);
        }
        assert_eq!(install_only_calls, 1, "APK installed exactly once");
        assert_eq!(am_launch_calls, 0, "no am start — the flow's launchApp launches (no double-launch)");
        assert_eq!(flow_calls.len(), 1);
        assert!(flow_calls[0].ends_with("qc/flows/login.yaml"), "flow run with absolute path: {}", flow_calls[0]);
        assert!(phases.iter().any(|p| p == "flow"));
        assert!(phases.iter().any(|p| p == "capture"));
        assert!(phases.iter().any(|p| p == "done"));
        assert_eq!(settled, vec![DEFAULT_CAPTURE_DELAY_MS]);
    }

    #[test]
    fn verify_story_nav_flow_rejects_appid_mismatch() {
        let dir = std::env::temp_dir().join(format!("qc_flow_bad_{}", std::process::id()));
        let qcdir = dir.join("qc");
        let flowsdir = qcdir.join("flows");
        std::fs::create_dir_all(&flowsdir).unwrap();
        std::fs::write(flowsdir.join("login.yaml"),
            "appId: com.WRONG.app\n---\n- launchApp\n").unwrap();
        let md = "---\nid: STORY-QC\ntitle: T\ncomponent: cmp\nplatform: android\n\
design:\n  figma_file: https://figma.com/design/KEY/App\n  frames:\n    - name: List\n      node: https://figma.com/design/KEY/App?node-id=1-2\n\
qc:\n  nav_flow: qc/flows/login.yaml\n---\nbody\n";
        let story_path = dir.join("STORY-QC-BAD.md");
        std::fs::write(&story_path, md).unwrap();

        let spec = figma::DesignSpec { frame: "List".into(), width: 360.0, height: 800.0, elements: vec![] };
        let mut flow_calls = 0u32;
        let mut deps = QcDeps {
            qc_dir: &qcdir,
            package: "com.example.app",
            check_device: &mut || Ok(()),
            fetch_spec: &mut |_fk, _nid, _frame| Ok(spec.clone()),
            install_launch: &mut |_root, _route| Ok(()),
            install_only: &mut |_root| Ok(()),
            run_flow: &mut |_flow| { flow_calls += 1; Ok(()) },
            settle: &mut |_ms| {},
            capture: &mut |out| std::fs::write(out, vec![0x89]).map_err(|e| e.to_string()),
            review: &mut |_spec, _shot| QcVerdict { pass: true, score: 90, findings: vec![], notes: "ok".into() },
            emit: &mut |_ev| {},
        };
        let e = verify_story(dir.as_path(), &story_path, "List", None, &mut deps).unwrap_err();
        assert!(matches!(e, QcError::Build(_)), "an appId mismatch is engine-fixable, got {e:?}");
        assert!(e.message().contains("appId"));
        assert!(e.message().contains("com.WRONG.app") && e.message().contains("com.example.app"), "error names both ids: {e}");
        assert_eq!(flow_calls, 0, "must not run the flow on appId mismatch");
    }

    #[test]
    fn verify_story_nav_flow_errors_when_file_missing() {
        let dir = std::env::temp_dir().join(format!("qc_flow_missing_{}", std::process::id()));
        let qcdir = dir.join("qc");
        std::fs::create_dir_all(&qcdir).unwrap();
        let md = "---\nid: STORY-QC\ntitle: T\ncomponent: cmp\nplatform: android\n\
design:\n  figma_file: https://figma.com/design/KEY/App\n  frames:\n    - name: List\n      node: https://figma.com/design/KEY/App?node-id=1-2\n\
qc:\n  nav_flow: qc/flows/does-not-exist.yaml\n---\nbody\n";
        let story_path = dir.join("STORY-QC-MISSING.md");
        std::fs::write(&story_path, md).unwrap();

        let spec = figma::DesignSpec { frame: "List".into(), width: 360.0, height: 800.0, elements: vec![] };
        let mut deps = QcDeps {
            qc_dir: &qcdir,
            package: "com.example.app",
            check_device: &mut || Ok(()),
            fetch_spec: &mut |_fk, _nid, _frame| Ok(spec.clone()),
            install_launch: &mut |_root, _route| Ok(()),
            install_only: &mut |_root| Ok(()),
            run_flow: &mut |_flow| Ok(()),
            settle: &mut |_ms| {},
            capture: &mut |out| std::fs::write(out, vec![0x89]).map_err(|e| e.to_string()),
            review: &mut |_spec, _shot| QcVerdict { pass: true, score: 90, findings: vec![], notes: "ok".into() },
            emit: &mut |_ev| {},
        };
        let e = verify_story(dir.as_path(), &story_path, "List", None, &mut deps).unwrap_err();
        assert!(matches!(e, QcError::Build(_)), "a missing flow file is engine-fixable, got {e:?}");
        assert!(e.message().contains("nav_flow file not found"), "got: {e:?}");
    }

    #[test]
    fn parses_valid_pass_verdict() {
        let out = "some log\nthinking...\nQC_VERDICT: {\"pass\":true,\"score\":92,\"findings\":[],\"notes\":\"matches\"}\n";
        let v = parse_qc_verdict(out);
        assert!(v.pass);
        assert_eq!(v.score, 92);
        assert!(v.findings.is_empty());
    }

    #[test]
    fn parses_fail_verdict_with_findings() {
        let out = "QC_VERDICT: {\"pass\":false,\"score\":40,\"findings\":[{\"severity\":\"high\",\"area\":\"SaveButton\",\"expected\":\"#1A73E8\",\"actual\":\"green\"}],\"notes\":\"wrong color\"}";
        let v = parse_qc_verdict(out);
        assert!(!v.pass);
        assert_eq!(v.findings.len(), 1);
        assert_eq!(v.findings[0].expected, "#1A73E8");
    }

    #[test]
    fn unparseable_output_fails_closed() {
        let v = parse_qc_verdict("the model rambled but emitted no verdict line");
        assert!(!v.pass);
        assert_eq!(v.score, 0);
        assert_eq!(v.findings.len(), 1);
        assert!(v.notes.to_lowercase().contains("no parseable verdict"));
    }

    #[test]
    fn visual_review_feeds_prompt_and_parses_verdict() {
        let spec = figma::DesignSpec { frame: "F".into(), width: 1.0, height: 1.0, elements: vec![] };
        let mut seen_prompt = String::new();
        let mut fake_engine = |prompt: &str| -> Result<String, String> {
            seen_prompt = prompt.to_string();
            Ok("blah\nQC_VERDICT: {\"pass\":true,\"score\":88,\"findings\":[],\"notes\":\"ok\"}".into())
        };
        let v = run_visual_review(&spec, "/abs/shot.png", std::path::Path::new("/tmp"), &mut fake_engine);
        assert!(seen_prompt.contains("/abs/shot.png"));
        assert!(v.pass && v.score == 88);
    }

    #[test]
    fn visual_review_engine_error_fails_closed() {
        let spec = figma::DesignSpec { frame: "F".into(), width: 1.0, height: 1.0, elements: vec![] };
        let mut boom = |_p: &str| -> Result<String, String> { Err("engine died".into()) };
        let v = run_visual_review(&spec, "/abs/shot.png", std::path::Path::new("/tmp"), &mut boom);
        assert!(!v.pass);
        assert!(v.notes.to_lowercase().contains("engine died") || v.notes.to_lowercase().contains("reviewer"));
    }

    #[test]
    fn prompt_includes_spec_values_path_and_output_contract() {
        let spec = figma::DesignSpec {
            frame: "Destinations / List".into(),
            width: 360.0, height: 800.0,
            elements: vec![figma::DesignEl {
                name: "SaveButton".into(), kind: "FRAME".into(),
                fill: Some("#1A73E8".into()), corner_radius: Some(8.0),
                padding: Some([12.0,16.0,12.0,16.0]), text: None,
                font: None, font_size: None, font_weight: None,
            }],
        };
        let p = build_qc_prompt(&spec, "/abs/qc/screenshot-list.png");
        assert!(p.contains("/abs/qc/screenshot-list.png"));
        assert!(p.contains("#1A73E8"));
        assert!(p.contains("QC_VERDICT:")); // instructs the exact output contract
        assert!(p.to_lowercase().contains("do not edit"));
    }

    /// Story fixture with a design block and a plain launch (no route, no flow).
    fn qc_story(dir: &Path, name: &str) -> std::path::PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let md = "---\nid: STORY-QC\ntitle: T\ncomponent: cmp\nplatform: android\n\
design:\n  figma_file: https://figma.com/design/KEY/App\n  frames:\n    - name: List\n      node: https://figma.com/design/KEY/App?node-id=1-2\n---\nbody\n";
        let p = dir.join(name);
        std::fs::write(&p, md).unwrap();
        p
    }

    #[test]
    fn verify_story_classifies_a_dead_device_as_environment() {
        let dir = std::env::temp_dir().join(format!("qc_dev_{}", std::process::id()));
        let qcdir = dir.join("qc");
        std::fs::create_dir_all(&qcdir).unwrap();
        let story_path = qc_story(&dir, "STORY-DEV.md");

        let spec = figma::DesignSpec { frame: "List".into(), width: 360.0, height: 800.0, elements: vec![] };
        let installed = std::cell::Cell::new(false);
        let mut deps = QcDeps {
            qc_dir: &qcdir,
            package: "com.example.app",
            check_device: &mut || Err("no devices/emulators found".into()),
            fetch_spec: &mut |_fk, _nid, _frame| Ok(spec.clone()),
            install_launch: &mut |_root, _route| { installed.set(true); Ok(()) },
            install_only: &mut |_root| Ok(()),
            run_flow: &mut |_flow| Ok(()),
            settle: &mut |_ms| {},
            capture: &mut |out| std::fs::write(out, b"png").map_err(|e| e.to_string()),
            review: &mut |_s, _p| QcVerdict { pass: true, score: 90, findings: vec![], notes: "ok".into() },
            emit: &mut |_ev| {},
        };
        let err = verify_story(Path::new("/repo"), &story_path, "List", None, &mut deps).unwrap_err();

        assert!(matches!(err, QcError::Environment(_)), "dead device is an environment error, got {err:?}");
        assert!(err.message().contains("no devices"), "carries the underlying reason");
        assert!(!installed.get(), "must not attempt a build when no device is present");
    }

    #[test]
    fn verify_story_classifies_a_gradle_failure_as_build() {
        let dir = std::env::temp_dir().join(format!("qc_build_{}", std::process::id()));
        let qcdir = dir.join("qc");
        std::fs::create_dir_all(&qcdir).unwrap();
        let story_path = qc_story(&dir, "STORY-BUILD.md");

        let spec = figma::DesignSpec { frame: "List".into(), width: 360.0, height: 800.0, elements: vec![] };
        let mut deps = QcDeps {
            qc_dir: &qcdir,
            package: "com.example.app",
            check_device: &mut || Ok(()),
            fetch_spec: &mut |_fk, _nid, _frame| Ok(spec.clone()),
            install_launch: &mut |_root, _route| Err("compileDebugKotlin FAILED".into()),
            install_only: &mut |_root| Ok(()),
            run_flow: &mut |_flow| Ok(()),
            settle: &mut |_ms| {},
            capture: &mut |out| std::fs::write(out, b"png").map_err(|e| e.to_string()),
            review: &mut |_s, _p| QcVerdict { pass: true, score: 90, findings: vec![], notes: "ok".into() },
            emit: &mut |_ev| {},
        };
        let err = verify_story(Path::new("/repo"), &story_path, "List", None, &mut deps).unwrap_err();

        assert!(matches!(err, QcError::Build(_)), "a gradle failure is fixable by the engine, got {err:?}");
        assert!(err.message().contains("compileDebugKotlin"));
    }

    #[test]
    fn verify_story_classifies_a_missing_frame_as_design() {
        let dir = std::env::temp_dir().join(format!("qc_design_{}", std::process::id()));
        let qcdir = dir.join("qc");
        std::fs::create_dir_all(&qcdir).unwrap();
        let story_path = qc_story(&dir, "STORY-DESIGN.md");

        let spec = figma::DesignSpec { frame: "List".into(), width: 360.0, height: 800.0, elements: vec![] };
        let mut deps = QcDeps {
            qc_dir: &qcdir,
            package: "com.example.app",
            check_device: &mut || Ok(()),
            fetch_spec: &mut |_fk, _nid, _frame| Ok(spec.clone()),
            install_launch: &mut |_root, _route| Ok(()),
            install_only: &mut |_root| Ok(()),
            run_flow: &mut |_flow| Ok(()),
            settle: &mut |_ms| {},
            capture: &mut |out| std::fs::write(out, b"png").map_err(|e| e.to_string()),
            review: &mut |_s, _p| QcVerdict { pass: true, score: 90, findings: vec![], notes: "ok".into() },
            emit: &mut |_ev| {},
        };
        let err = verify_story(Path::new("/repo"), &story_path, "NoSuchFrame", None, &mut deps).unwrap_err();

        assert!(matches!(err, QcError::Design(_)), "an unknown frame is a story defect, got {err:?}");
    }

    #[test]
    fn verify_story_classifies_a_figma_fetch_failure_as_environment() {
        let dir = std::env::temp_dir().join(format!("qc_figma_{}", std::process::id()));
        let qcdir = dir.join("qc");
        std::fs::create_dir_all(&qcdir).unwrap();
        let story_path = qc_story(&dir, "STORY-FIGMA.md");

        let mut deps = QcDeps {
            qc_dir: &qcdir,
            package: "com.example.app",
            check_device: &mut || Ok(()),
            fetch_spec: &mut |_fk, _nid, _frame| Err("figma api 401".into()),
            install_launch: &mut |_root, _route| Ok(()),
            install_only: &mut |_root| Ok(()),
            run_flow: &mut |_flow| Ok(()),
            settle: &mut |_ms| {},
            capture: &mut |out| std::fs::write(out, b"png").map_err(|e| e.to_string()),
            review: &mut |_s, _p| QcVerdict { pass: true, score: 90, findings: vec![], notes: "ok".into() },
            emit: &mut |_ev| {},
        };
        let err = verify_story(Path::new("/repo"), &story_path, "List", None, &mut deps).unwrap_err();

        assert!(matches!(err, QcError::Environment(_)), "a Figma 401 is not engine-fixable, got {err:?}");
    }
}
