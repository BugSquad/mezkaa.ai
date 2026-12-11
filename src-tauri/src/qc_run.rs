//! Production wiring for the visual-QC pipeline: artifact paths, frame
//! selection, and the real adb / gradle / Maestro / Figma closures. This is the
//! ONE place `QcDeps` is built outside tests — both the Judge loop and the
//! manual "Verify visually" command call `run`, so they cannot drift.

use crate::qc::{self, QcError, QcRun};
use std::path::{Path, PathBuf};

/// Where a QC run's evidence lands: the reference JSON, the screenshot, and the
/// verdict. Deliberately OUTSIDE any worktree — a worktree is pruned at the end
/// of the story's loop, and anything inside it would also be swept into the next
/// fix run's `commit_all`, putting screenshots on the story branch. Scoped by
/// iteration so a fix→re-QC cycle keeps the evidence of what it fixed.
pub fn artifacts_dir(component_root: &Path, story_id: &str, iter: u32) -> PathBuf {
    component_root
        .join(".mezkaa")
        .join("qc")
        .join(crate::runtime::sanitize_branch(story_id))
        .join(iter.to_string())
}

/// Where a MANUAL "Verify visually" run's evidence lands. Distinct from the loop's
/// per-iteration dirs (a `manual` leaf instead of a numeric `iter`), so an operator
/// re-verifying a story the loop has already QC'd cannot overwrite the loop's
/// evidence for iteration 0 (or any iteration) — the two never collide.
pub fn manual_artifacts_dir(component_root: &Path, story_id: &str) -> PathBuf {
    component_root
        .join(".mezkaa")
        .join("qc")
        .join(crate::runtime::sanitize_branch(story_id))
        .join("manual")
}

/// The frame this story's QC compares against: the first entry in
/// `design.frames` that carries a `node:` URL. Multi-frame QC is not expressible
/// today — `qc.route`/`qc.nav_flow` are per-story, not per-frame, so there is no
/// way to say how to reach a second frame.
pub fn first_frame_name(story: &crate::stories::ParsedStory) -> Result<String, QcError> {
    let design = story.frontmatter.design.as_ref()
        .ok_or_else(|| QcError::Design("story has no `design:` block — cannot QC".into()))?;
    design.frames.iter()
        .find(|f| f.node.as_ref().is_some_and(|n| !n.trim().is_empty()))
        .map(|f| f.name.clone())
        .ok_or_else(|| QcError::Design("no frame in `design.frames` has a `node:` URL".into()))
}

/// One QC invocation. `component_root` is the real repo — config, secrets, and
/// the Figma token come from there. `build_root` is what actually gets built and
/// screenshotted: the story's worktree in the loop, or a transient worktree for
/// the manual command. Keeping them separate is what lets QC verify a story
/// branch while still reading `.mezkaa/config.toml` (which is not committed).
pub struct QcRequest {
    pub component_root: PathBuf,
    pub build_root: PathBuf,
    pub story_path: PathBuf,
    pub frame: String,
    pub artifacts: PathBuf,
    /// The flow resolved by the caller for this story: the story's own
    /// `qc.nav_flow` override, or the nav-flow graph's `Ready` entry, else an
    /// on-demand build (see `resolve_graph_flow`). `None` means QC falls back
    /// to the story's own route/plain-launch behavior.
    pub graph_flow: Option<String>,
}

/// One emulator, one QC at a time. The planner already schedules a single
/// `Action::Qc` per tick, but the manual "Verify visually" command does not go
/// through the planner — without this, an operator clicking Verify during a loop
/// run would have two processes driving the same device and both verdicts would
/// be garbage.
static QC_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Replace every occurrence of each secret value with a redaction marker. Used
/// on any diagnostic leaving the Maestro run: Maestro can echo a substituted
/// `${param}` value into its failure output, and that text flows into QC's
/// error -> the story's `issues` -> the prompt handed to the next engine.
fn scrub_secrets(msg: &str, secrets: &[String]) -> String {
    let mut out = msg.to_string();
    for s in secrets {
        if !s.is_empty() {
            out = out.replace(s.as_str(), "***");
        }
    }
    out
}

/// Resolve the nav-flow graph's flow for QC: the graph's `Ready` entry (an
/// explicit `qc.nav_flow` override wins first) when there is one, otherwise an
/// on-demand exploration of the story's first node-bearing frame. Returns
/// `None` when there is no such frame, no package configured, or exploration
/// fails/errors — an exploration failure must never abort or fail QC itself.
pub(crate) fn resolve_graph_flow(
    component_root: &Path,
    build_root: &Path,
    story: &crate::stories::ParsedStory,
    engine: &str,
) -> Option<String> {
    if let Some(flow) = crate::nav_graph::effective_nav_flow(component_root, story) {
        return Some(flow);
    }
    let design = story.frontmatter.design.as_ref()?;
    let frame = design
        .frames
        .iter()
        .find(|f| f.node.as_deref().map(str::trim).is_some_and(|n| !n.is_empty()))?;
    let package = crate::config::load(component_root).ok().and_then(|c| c.runner.and_then(|r| r.package))?;
    let req = crate::nav_build::BuildRequest {
        component_root: component_root.to_path_buf(),
        build_root: build_root.to_path_buf(),
        package,
        engine: engine.to_string(),
        screen_key: crate::nav_graph::screen_key(&frame.name),
        target: frame.name.clone(),
        signature: frame.name.clone(),
    };
    crate::nav_build::ensure_screen(&req).ok().flatten()
}

/// Build the real dependency set and run the pipeline. The ONE production
/// construction site for `QcDeps`.
///
/// Operational contract: `build_root` is a git worktree that `prune_story_worktrees`
/// force-removes once it reports no uncommitted changes (`git status --porcelain`
/// empty). This QC run builds INSIDE that worktree (gradle writes `build/` there),
/// so the component repo MUST gitignore its build output — otherwise the untracked
/// build artifacts keep the worktree looking dirty forever and it can never be
/// pruned. QC's OWN evidence (`req.artifacts`) is deliberately kept outside any
/// worktree (see `artifacts_dir`) so it never contributes to this problem; the
/// requirement is solely on the component project's own `.gitignore`.
pub fn run(req: &QcRequest, emit: &mut dyn FnMut(qc::QcEvent)) -> Result<QcRun, QcError> {
    // Held for the whole run. Poisoning is not meaningful here (the guard protects
    // a device, not data), so recover rather than propagate a panic.
    let _guard = QC_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let token = crate::secrets::get_secret("figma", "token")
        .map_err(|e| QcError::Environment(format!("read Figma token: {e}")))?
        .ok_or_else(|| QcError::Environment(
            "no Figma token set — add one in Integrations → Figma".into()))?;

    // Config comes from the REAL repo: `.mezkaa/` is not committed, so it does
    // not exist inside a worktree.
    let package = crate::config::load(&req.component_root)
        .ok()
        .and_then(|c| c.runner.and_then(|r| r.package))
        .ok_or_else(|| QcError::Design(
            "no Android package configured — set `[runner]` `package` in the component's .mezkaa/config.toml".into()))?;

    std::fs::create_dir_all(&req.artifacts)
        .map_err(|e| QcError::Environment(format!("create qc artifacts dir: {e}")))?;

    let build_root = req.build_root.clone();
    // Auto-launch the emulator before failing: if no device is live, ensure_device
    // boots the configured/first AVD; a still-unrecoverable device Errs, which QC
    // maps to QcError::Environment and parks the story (graceful halt).
    let device_opt: Option<String> = crate::config::load(&req.component_root)
        .ok()
        .and_then(|c| c.runner.and_then(|r| r.device));
    let component_label: String = req
        .component_root
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| req.component_root.display().to_string());
    let mut check_device = || -> Result<(), String> {
        let dev = crate::device::RealDevice::default();
        crate::device::ensure_device(
            crate::device::DeviceReq::Emulator,
            device_opt.as_deref(),
            &component_label,
            &dev,
            &dev,
        )
        .map_err(|iss| format!("{} — {}", iss.reason, iss.remedy))
    };
    let mut fetch_spec = |fk: &str, nid: &str, frame_name: &str| {
        crate::figma::fetch_design_spec(fk, nid, &token, frame_name)
    };
    let pkg = package.clone();
    // TODO(1B): apply worker lockdown when QC is revived
    let mut install_launch = |root: &Path, route: Option<&str>| {
        crate::android::install_and_launch(root, &pkg, route, &mut |bin, args, cwd| {
            crate::run_cmd(bin, args, cwd)
        })
    };
    let mut install_only = |root: &Path| {
        crate::android::gradle_install(root, &mut |bin, args, cwd| crate::run_cmd(bin, args, cwd))
    };
    let cred_root = req.component_root.clone();
    let mut run_flow = |flow_abs: &Path| {
        // Resolve any ${name} the flow references from the component's test
        // account, so credential params exist only in the process argv.
        let src = std::fs::read_to_string(flow_abs)
            .map_err(|e| format!("read flow to resolve credentials: {e}"))?;
        let mut params: Vec<(String, String)> = Vec::new();
        for name in crate::maestro::flow_params(&src) {
            match crate::secrets::test_account_secret(&cred_root.to_string_lossy(), &name) {
                Ok(Some(v)) => params.push((name, v)),
                Ok(None) => return Err(format!("flow needs credential '{name}' — set the component's test account")),
                Err(e) => return Err(format!("could not read credential '{name}': {e}")),
            }
        }
        // Any secret value resolved above must never leak into the diagnostic
        // pipeline: Maestro can echo a substituted value into its failure
        // output, and that output becomes a `QcError::Build` embedded verbatim
        // in the next engine's fix prompt.
        let values: Vec<String> = params.iter().map(|(_, v)| v.clone()).collect();
        crate::maestro::run_flow(flow_abs, &build_root, &params, &mut |bin, args, cwd| {
            crate::run_cmd_diagnostic(bin, args, cwd)
        })
        .map_err(|e| scrub_secrets(&e, &values))
    };
    let mut settle = |ms: u64| std::thread::sleep(std::time::Duration::from_millis(ms));
    let mut capture = |out: &Path| {
        crate::android::capture_screenshot(out, &mut |args| crate::run_cmd_stdout_bytes(args))
    };
    let review_dir = req.artifacts.clone();
    let mut review = |spec: &crate::figma::DesignSpec, shot: &str| {
        qc::run_visual_review(spec, shot, &review_dir, &mut |prompt| {
            qc::claude_review_runner(prompt, &review_dir)
        })
    };

    let mut deps = qc::QcDeps {
        qc_dir: &req.artifacts,
        package: &package,
        check_device: &mut check_device,
        fetch_spec: &mut fetch_spec,
        install_launch: &mut install_launch,
        install_only: &mut install_only,
        run_flow: &mut run_flow,
        settle: &mut settle,
        capture: &mut capture,
        review: &mut review,
        emit,
    };
    // The BUILD root is what gets compiled, navigated, and screenshotted.
    qc::verify_story(&req.build_root, &req.story_path, &req.frame, req.graph_flow.as_deref(), &mut deps)
}

/// What the manual "Verify visually" command should build. When the story has an
/// `agent/<id>` branch, QC must see THAT tree — otherwise it verifies whatever
/// the component repo happens to have checked out (normally the default branch),
/// where an engine-authored Maestro flow does not exist yet. Reuses the loop's
/// per-story worktree when it is already on disk; creates it otherwise. Falls
/// back to `component_root` when there is no story branch (or no git repo).
pub fn build_root_for(component_root: &Path, story_id: &str) -> PathBuf {
    use crate::git::GitOps;
    let git = crate::git::RealGit;
    let branch = format!("agent/{}", crate::runtime::sanitize_branch(story_id));
    if !git.is_git_repo(component_root) || !git.branch_exists(component_root, &branch) {
        return component_root.to_path_buf();
    }
    let wt = crate::orchestrator::story_worktree(component_root, story_id);
    if wt.is_dir() {
        return wt;
    }
    match git.create_worktree_at(component_root, &wt, &branch) {
        Ok(()) => wt,
        // Could not attach the branch — verifying the checked-out tree is wrong
        // but visible, and better than failing the operator's manual request.
        Err(_) => component_root.to_path_buf(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artifacts_live_outside_any_worktree_and_are_iteration_scoped() {
        let d = artifacts_dir(Path::new("/repo/cmp"), "STORY-12", 0);
        assert_eq!(d, Path::new("/repo/cmp/.mezkaa/qc/STORY-12/0"));
        assert_ne!(d, artifacts_dir(Path::new("/repo/cmp"), "STORY-12", 1),
            "each fix iteration keeps its own evidence");
        let s = d.to_string_lossy().to_string();
        assert!(!s.contains("/wt/"), "must not live under a worktree — prune would delete it");
    }

    #[test]
    fn artifact_paths_sanitize_the_story_id() {
        let d = artifacts_dir(Path::new("/repo"), "feat/login screen", 0);
        assert_eq!(d, Path::new("/repo/.mezkaa/qc/feat-login-screen/0"));
    }

    #[test]
    fn manual_artifacts_never_collide_with_a_loop_iteration() {
        let m = manual_artifacts_dir(Path::new("/repo/cmp"), "STORY-12");
        assert_eq!(m, Path::new("/repo/cmp/.mezkaa/qc/STORY-12/manual"));
        // Distinct from every loop iteration, so a manual re-verify cannot clobber
        // the loop's evidence for iter 0 (or any iter).
        for iter in 0..5 {
            assert_ne!(m, artifacts_dir(Path::new("/repo/cmp"), "STORY-12", iter));
        }
        assert!(!m.to_string_lossy().contains("/wt/"), "manual evidence also lives outside any worktree");
    }

    #[test]
    fn first_frame_name_takes_the_first_frame_with_a_node() {
        let dir = std::env::temp_dir().join(format!("qcrun_frame_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // NOTE: the plan's version of this fixture used `\`-newline string
        // continuations, which silently strip the next line's leading
        // whitespace and mangle the YAML indentation under `frames:` into an
        // unparseable document (confirmed: "did not find expected key at line
        // 7 column 1"). A raw string keeps the indentation exactly as written.
        let md = r#"---
id: S
title: T
component: cmp
design:
  figma_file: https://figma.com/design/KEY/App
  frames:
    - name: NoNode
    - name: List
      node: https://figma.com/design/KEY/App?node-id=1-2
---
body
"#;
        let p = dir.join("S.md");
        std::fs::write(&p, md).unwrap();
        let story = crate::stories::parse_story_file(&p).unwrap();
        assert_eq!(first_frame_name(&story).unwrap(), "List",
            "a frame without a node: URL cannot be QC'd, so it is skipped");
    }

    #[test]
    fn first_frame_name_reports_a_design_error_when_nothing_is_qcable() {
        let dir = std::env::temp_dir().join(format!("qcrun_noframe_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let md = "---\nid: S\ntitle: T\ncomponent: cmp\n---\nbody\n";
        let p = dir.join("S.md");
        std::fs::write(&p, md).unwrap();
        let story = crate::stories::parse_story_file(&p).unwrap();
        let e = first_frame_name(&story).unwrap_err();
        assert!(matches!(e, QcError::Design(_)), "a story with no design block is a story defect, got {e:?}");
    }

    #[test]
    fn build_root_falls_back_to_the_component_root_without_a_story_branch() {
        let dir = std::env::temp_dir().join(format!("qcrun_root_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Not a git repo, so `agent/<id>` cannot exist.
        assert_eq!(build_root_for(&dir, "STORY-1"), dir,
            "no story branch → verify what is checked out, exactly as before");
    }

    #[test]
    fn build_root_prefers_the_story_worktree_when_the_branch_exists() {
        let dir = std::env::temp_dir().join(format!("qcrun_wt_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sh = |args: &[&str]| {
            std::process::Command::new("git").args(args).current_dir(&dir).output().unwrap()
        };
        sh(&["init", "-q"]);
        sh(&["config", "user.email", "t@t"]);
        sh(&["config", "user.name", "t"]);
        std::fs::write(dir.join("f.txt"), "x").unwrap();
        sh(&["add", "."]);
        sh(&["commit", "-qm", "init"]);
        sh(&["branch", "agent/STORY-1"]);

        let root = build_root_for(&dir, "STORY-1");
        assert!(root.join("f.txt").is_file(), "a real checkout of the story branch: {root:?}");
        assert_ne!(root, dir, "must not build the component's own checkout");
    }

    #[test]
    fn scrub_secrets_redacts_every_occurrence() {
        let msg = "failed: expected s3cr3t but saw s3cr3t (user@test.dev)";
        let out = scrub_secrets(msg, &["s3cr3t".to_string(), "user@test.dev".to_string()]);
        assert_eq!(out, "failed: expected *** but saw *** (***)");
        assert!(!out.contains("s3cr3t"));
        assert!(!out.contains("user@test.dev"));
    }

    #[test]
    fn scrub_secrets_ignores_empty_and_passes_clean_text_through() {
        assert_eq!(scrub_secrets("all good", &[]), "all good");
        assert_eq!(scrub_secrets("all good", &[String::new()]), "all good", "an empty secret must not redact everything");
    }

    #[test]
    fn the_qc_lock_serializes_and_survives_a_poisoned_guard() {
        // A panic while holding the lock must not wedge every later QC run.
        let poisoned = std::thread::spawn(|| {
            let _g = QC_LOCK.lock().unwrap();
            panic!("simulated QC panic");
        })
        .join();
        assert!(poisoned.is_err(), "the helper thread panicked as intended");
        let _g = QC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    }
}
