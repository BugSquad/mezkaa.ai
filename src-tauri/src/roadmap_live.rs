//! A hand-run, ignored test that drives one real roadmap generation on a project folder, with
//! the real engines, through the same read-only run the app makes (`roadmap_engine_run`).
//! It writes nothing in the project: the store, every run's prompt, stream and end, the
//! notices (`told.txt`) and the rows' progress all go to the output folder.
//!
//! Env vars: `MEZKAA_LIVE_ROOT` (required, the component folder), `MEZKAA_LIVE_OUT` (required,
//! the output folder, made if missing; it may not be inside the root or hold it),
//! `MEZKAA_LIVE_STEP` (required: `generate`, `continue`, `launch` to do what Mezkaa does at launch, `tickets` to write
//! tickets for the kept features, `again` to write one feature again (`MEZKAA_LIVE_FEATURE`, optional
//! `MEZKAA_LIVE_NOTE`), or `approve` for one feature (`MEZKAA_LIVE_FEATURE`) into the root, which must
//! be a scratch copy inside the temp folder), `MEZKAA_LIVE_ORCH` (default
//! `codex`), `MEZKAA_LIVE_MUNAZIR` (default `claude`), `MEZKAA_LIVE_BAHES` (default the
//! Orchestrator's), `MEZKAA_LIVE_NAQED` (default Munazir's), `MEZKAA_LIVE_DIRECTION` (default empty),
//! `MEZKAA_LIVE_LENSES` (comma-separated lens keys, default all six), `MEZKAA_LIVE_AT_ONCE`
//! (default 2), `MEZKAA_LIVE_RESEARCH` (`1` for a `generate` with the rival research, a real
//! run of Bahes's engine on the web through `research_engine_run`; default off).
//!
//! Run: `cargo test --manifest-path src-tauri/Cargo.toml roadmap_live::live_generation -- --ignored --nocapture`

use crate::roadmap::Lens;
use crate::roadmap_features::{Comp, Horizon, Ticket};
use crate::roadmap_run::{self, RoadmapDeps, RoadmapEngines, Told};
use crate::roadmap_store::{self, Row, RowState};
use crate::{chat_turn, config, engine, incident};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct LiveRoadmap {
    root: PathBuf,
    out: PathBuf,
    engines: RoadmapEngines,
    at_once: usize,
    n: AtomicUsize,
    last: Mutex<Vec<String>>,
    /// The last `LIVE-<n>` number `reserve` gave.
    given: Mutex<u32>,
}

/// The harness's project key: its tickets and features are `LIVE-<n>`.
const LIVE_KEY: &str = "LIVE";

/// The highest `LIVE-<n>` number in use: the root's tickets and the store's features and their
/// placed tickets.
fn live_highest(root: &Path, dir: &Path) -> u32 {
    let mut ids: Vec<String> = super::parse_component_stories(&[root.to_string_lossy().into_owned()])
        .map(|s| s.into_iter().map(|s| s.frontmatter.id).collect())
        .unwrap_or_default();
    if let Ok(r) = roadmap_store::load_roadmap(dir) {
        for f in r.features {
            ids.extend(f.placed.into_iter().map(|p| p.id));
            ids.push(f.id);
        }
    }
    ids.iter().filter_map(|id| crate::keys::number_of(id, LIVE_KEY)).max().unwrap_or(0)
}

fn append(path: &Path, text: &str) {
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(text.as_bytes());
    }
}

/// `<index> <label> <state>` for each row whose state differs from the one last written.
fn changed_rows(last: &mut Vec<String>, rows: &[Row]) -> Vec<String> {
    let mut out = Vec::new();
    for (i, r) in rows.iter().enumerate() {
        let state = format!("{:?}", r.state);
        if last.get(i) != Some(&state) {
            out.push(format!("{i} {} {} {state}", r.component, r.label));
            if i < last.len() {
                last[i] = state;
            } else {
                last.push(state);
            }
        }
    }
    out
}

impl RoadmapDeps for LiveRoadmap {
    fn base_dir(&self) -> PathBuf {
        self.out.join("store")
    }
    /// The harness writes nothing in the project: its store stays in the output folder,
    /// `<out>/store/<group id>` (beside its research folder), not the root's `.mezkaa/roadmap/`.
    fn store_dir(&self, group_id: i64) -> Result<PathBuf, String> {
        Ok(self.out.join("store").join(group_id.to_string()))
    }
    fn project_name(&self, _group_id: i64) -> String {
        chat_turn::folder_name(&self.root.to_string_lossy())
    }
    fn components(&self, _group_id: i64) -> Result<Vec<Comp>, String> {
        let name = chat_turn::folder_name(&self.root.to_string_lossy());
        Ok(vec![Comp { name, root: self.root.clone() }])
    }
    fn tickets(&self, _group_id: i64) -> Result<Vec<Ticket>, String> {
        super::roadmap_tickets_of(&[self.root.to_string_lossy().into_owned()])
    }
    fn brief(&self, root: &Path) -> Option<String> {
        std::fs::read_to_string(crate::brief::brief_path(root)).ok()
    }
    fn head(&self, root: &Path) -> Option<String> {
        let argv = ["rev-parse".to_string(), "--verify".into(), "--quiet".into(), "HEAD^{commit}".into()];
        crate::git::run_git(root, &argv).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    }
    fn exists(&self, p: &Path) -> bool {
        p.exists()
    }
    fn slug_taken(&self, root: &Path, slug: &str) -> bool {
        crate::features::slug_taken(root, slug)
    }
    fn engines(&self, _group_id: i64) -> Result<RoadmapEngines, String> {
        Ok(self.engines.clone())
    }
    fn at_once(&self) -> usize {
        self.at_once
    }
    fn stall(&self) -> Duration {
        let mins = config::load(&self.root)
            .map_or_else(|_| config::KeepAlive::default().stall_mins_edit, |c| c.keepalive.stall_mins_edit);
        Duration::from_secs(u64::from(mins) * 60)
    }
    fn run(
        &self,
        engine: &str,
        cwd: &Path,
        prompt: &str,
        limits: engine::RunLimits,
        on_line: &mut dyn FnMut(&str),
        on_spawn: &mut dyn FnMut(engine::KillHandle),
    ) -> engine::EngineRun {
        self.logged(engine, cwd, prompt, on_line, &mut |tee| super::roadmap_engine_run(engine, cwd, prompt, limits, tee, on_spawn))
    }
    /// The app's research run (`research_engine_run`), logged as `<n>-research`.
    fn research(
        &self,
        engine: &str,
        cwd: &Path,
        prompt: &str,
        limits: engine::RunLimits,
        on_line: &mut dyn FnMut(&str),
        on_spawn: &mut dyn FnMut(engine::KillHandle),
    ) -> engine::EngineRun {
        self.logged("research", cwd, prompt, on_line, &mut |tee| super::research_engine_run(engine, cwd, prompt, limits, tee, on_spawn))
    }
    fn can_study(&self, engine: &str) -> Result<(), String> {
        engine::roadmap_argv(engine, "", &[]).map(drop)
    }
    fn tell(&self, _group_id: i64, what: Told) {
        let line = format!("{what:?}\n");
        append(&self.out.join("told.txt"), &line);
        eprint!("[live] told {line}");
    }
    fn changed(&self, _group_id: i64) {}
    fn ticket_body(&self, _group_id: i64, id: &str) -> Option<String> {
        let stories = super::parse_component_stories(&[self.root.to_string_lossy().into_owned()]).ok()?;
        stories.into_iter().find(|s| s.frontmatter.id == id).map(|s| s.body)
    }
    fn writing_progress(&self, group_id: i64, rows: &[Row], lines: &[(usize, String)]) {
        self.progress(group_id, rows, lines);
    }
    fn progress(&self, _group_id: i64, rows: &[Row], _lines: &[(usize, String)]) {
        let mut last = self.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        for l in changed_rows(&mut last, rows) {
            append(&self.out.join("progress.log"), &format!("{l}\n"));
            eprintln!("[live] {l}");
        }
    }
    fn now_ms(&self) -> u64 {
        incident::now_ms()
    }
    /// `LIVE-<n>` past every number in use and every one given before.
    fn reserve(&self, group_id: i64, k: u32) -> Result<Vec<String>, String> {
        let highest = live_highest(&self.root, &self.store_dir(group_id)?);
        let mut given = self.given.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok((0..k).map(|_| crate::keys::format_id(LIVE_KEY, next_free(highest, &mut given))).collect())
    }
}

/// A run made with the line sink it is handed.
type Go<'a> = dyn FnMut(&mut dyn FnMut(&str)) -> engine::EngineRun + 'a;

impl LiveRoadmap {
    /// `go`'s run with its prompt, stream and end written to the output folder as `<n>-<what>`.
    fn logged(
        &self,
        what: &str,
        cwd: &Path,
        prompt: &str,
        on_line: &mut dyn FnMut(&str),
        go: &mut Go,
    ) -> engine::EngineRun {
        let n = self.n.fetch_add(1, Ordering::SeqCst) + 1;
        let runs = self.out.join("runs");
        let _ = std::fs::create_dir_all(&runs);
        let stem = format!("{n:03}-{what}");
        let folder = chat_turn::folder_name(&cwd.to_string_lossy());
        let _ = std::fs::write(runs.join(format!("{stem}.prompt.md")), prompt);
        eprintln!("[live] {n:03} {what} {folder} started");
        let stream = runs.join(format!("{stem}.stream.jsonl"));
        let started = Instant::now();
        let mut tee = |line: &str| {
            append(&stream, &format!("{line}\n"));
            on_line(line);
        };
        let run = go(&mut tee);
        let secs = started.elapsed().as_secs();
        let end = format!("secs: {secs}\nexit: {:?}\nsignals: {:?}\noutput bytes: {}\n", run.exit, run.signals, run.output.len());
        let _ = std::fs::write(runs.join(format!("{stem}.end.txt")), end);
        eprintln!("[live] {n:03} {what} {folder} {secs}s");
        run
    }
}

/// Whether `root` lies inside `tmp` (both already canonical): approval writes there, so only a
/// scratch copy may take it.
fn scratch_root_ok(root: &Path, tmp: &Path) -> bool {
    root.starts_with(tmp)
}

/// The next ticket number: past the highest on disk and past the last one given.
fn next_free(highest: u32, last: &mut u32) -> u32 {
    let n = (highest + 1).max(*last + 1);
    *last = n;
    n
}

/// The writing's status and notes, then each feature with drafts, left-outs, a note or a failure.
fn tickets_report(dir: &Path) -> String {
    use std::fmt::Write as _;
    let mut t = String::new();
    match roadmap_store::load_writing(dir) {
        Ok(w) => {
            let _ = writeln!(t, "status: {:?}", w.status);
            let _ = writeln!(t, "notes: {:?}", w.notes);
        }
        Err(e) => {
            let _ = writeln!(t, "writing not readable: {e}");
        }
    }
    if let Ok(r) = roadmap_store::load_roadmap(dir) {
        for f in &r.features {
            if f.tickets.is_empty() && f.tickets_left_out.is_empty() && f.tickets_note.is_empty() && f.tickets_failed.is_empty() {
                continue;
            }
            let _ = writeln!(t, "{} {}", f.id, f.title);
            if !f.tickets_note.is_empty() {
                let _ = writeln!(t, "  NOTE: {}", f.tickets_note);
            }
            for d in &f.tickets {
                let _ = writeln!(
                    t,
                    "  {} | {:?} | {:?} | {} | {} | {:?} | {}",
                    d.key, d.ticket_type, d.estimate, d.large, d.component, d.depends_on, d.title
                );
            }
            for l in &f.tickets_left_out {
                let _ = writeln!(t, "  LEFT OUT {}: {}", l.title, l.check);
            }
            if !f.tickets_failed.is_empty() {
                let _ = writeln!(t, "  FAILED: {}", f.tickets_failed);
            }
            if f.tickets_unchallenged {
                let _ = writeln!(t, "  unchallenged");
            }
        }
    }
    t
}

fn print_report(dir: &Path, out: &Path) {
    let t = tickets_report(dir);
    eprint!("[live] tickets report:\n{t}");
    let _ = std::fs::write(out.join("tickets-report.txt"), &t);
}

/// Approval of one feature into the scratch root, then each ticket's file read back.
fn approve_step(root: &Path, out: &Path, dir: &Path, deps: &LiveRoadmap, feature: &str) {
    let paths = vec![root.to_string_lossy().into_owned()];
    let comps = deps.components(1).expect("components");
    let stories = super::parse_component_stories(&paths).expect("the stories");
    let exists = |p: &Path| deps.exists(p);
    let slug_taken = |r: &Path, slug: &str| deps.slug_taken(r, slug);
    let board = crate::roadmap_approve::Board { comps: &comps, paths: &paths, stories: &stories, exists: &exists, slug_taken: &slug_taken };
    let mut next_id = || -> Result<String, String> { Ok(deps.reserve(1, 1)?.remove(0)) };
    let mut save = |r: &crate::roadmap_features::Roadmap| roadmap_store::save_roadmap(dir, r);
    let mut r = roadmap_store::load_roadmap(dir).expect("roadmap.json");
    let done = crate::roadmap_approve::approve(&mut r, feature, &board, &mut next_id, &mut save).unwrap_or_else(|e| panic!("approval refused: {e}"));
    eprintln!("[live] {done:?}");
    let after = super::parse_component_stories(&paths).expect("the stories after");
    let dest = out.join("approved");
    std::fs::create_dir_all(&dest).expect("create the approved folder");
    for id in done.written.iter().chain(done.found.iter()) {
        let Some(s) = after.iter().find(|s| &s.frontmatter.id == id) else {
            eprintln!("[live] {id}: no file found");
            continue;
        };
        let text = std::fs::read_to_string(&s.file).unwrap_or_else(|e| panic!("read {}: {e}", s.file));
        match crate::stories::parse_story_str(&text) {
            Ok(p) => {
                let f = &p.frontmatter;
                eprintln!(
                    "[live] {} | {} | {} | {} | {:?} | {} | {} | {}",
                    f.id,
                    f.status.as_deref().unwrap_or(""),
                    f.priority.as_deref().unwrap_or(""),
                    f.estimate.as_deref().unwrap_or(""),
                    f.depends_on,
                    f.feature.as_deref().unwrap_or(""),
                    f.roadmap_feature.as_deref().unwrap_or(""),
                    f.title
                );
            }
            Err(e) => eprintln!("[live] {id}: does not parse: {e}"),
        }
        let _ = std::fs::write(dest.join(format!("{id}.md")), &text);
    }
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

fn need(name: &str) -> String {
    env(name).unwrap_or_else(|| panic!("{name} is required"))
}

#[test]
#[ignore = "live: real engine runs that spend usage; see the module comment"]
fn live_generation() {
    let root = PathBuf::from(need("MEZKAA_LIVE_ROOT"));
    let out = PathBuf::from(need("MEZKAA_LIVE_OUT"));
    let step = need("MEZKAA_LIVE_STEP");
    let orch = env("MEZKAA_LIVE_ORCH").unwrap_or_else(|| "codex".into());
    let munazir = env("MEZKAA_LIVE_MUNAZIR").unwrap_or_else(|| "claude".into());
    let bahes = env("MEZKAA_LIVE_BAHES").unwrap_or_else(|| orch.clone());
    let naqed = env("MEZKAA_LIVE_NAQED").unwrap_or_else(|| munazir.clone());
    let engines = RoadmapEngines { bahes, naqed, orchestrator: orch, munazir };
    let direction = env("MEZKAA_LIVE_DIRECTION").unwrap_or_default();
    let research = env("MEZKAA_LIVE_RESEARCH").is_some_and(|v| v == "1");
    let lenses: Vec<Lens> = match env("MEZKAA_LIVE_LENSES") {
        None => Lens::ALL.to_vec(),
        Some(v) => v
            .split(',')
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .map(|k| Lens::from_key(k).unwrap_or_else(|| panic!("unknown lens key: {k}")))
            .collect(),
    };
    let at_once = env("MEZKAA_LIVE_AT_ONCE").map_or(2, |v| v.parse().unwrap_or_else(|_| panic!("MEZKAA_LIVE_AT_ONCE is not a number: {v}")));
    assert!(
        matches!(step.as_str(), "generate" | "continue" | "launch" | "tickets" | "again" | "approve"),
        "MEZKAA_LIVE_STEP must be generate, continue, launch, tickets, again or approve, not {step}"
    );
    if step == "approve" {
        // Before anything is read: approval writes tickets into the root.
        let tmp = std::env::temp_dir().canonicalize().expect("the temp folder");
        let c = root.canonicalize().expect("the root exists");
        assert!(scratch_root_ok(&c, &tmp), "approve writes into the root, which must be a scratch copy inside {}; {} is not", tmp.display(), c.display());
    }

    std::fs::create_dir_all(&out).expect("create the output folder");
    let (c_root, c_out) = (root.canonicalize().expect("the root exists"), out.canonicalize().expect("the output folder exists"));
    assert!(!c_out.starts_with(&c_root), "the output folder is inside the root");
    assert!(!c_root.starts_with(&c_out), "the root is inside the output folder");

    // Run numbers go on from the files a step before this one left, so a later step overwrites none.
    let done = std::fs::read_dir(c_out.join("runs"))
        .map(|d| d.filter_map(|e| e.ok()?.file_name().to_str()?.get(..3)?.parse::<usize>().ok()).max().unwrap_or(0))
        .unwrap_or(0);
    let deps = LiveRoadmap { root: c_root, out: c_out.clone(), engines, at_once, n: AtomicUsize::new(done), last: Mutex::new(Vec::new()), given: Mutex::new(0) };
    let dir = deps.store_dir(1).expect("the store folder");
    if step == "launch" {
        // What Mezkaa does at every launch: a generation the store shows as running is stopped.
        roadmap_run::at_launch(&deps, &[1]);
        let g = roadmap_store::load_generation(&dir).expect("generation.json");
        eprintln!("[live] status after launch: {:?}", g.status);
        return;
    }
    if step == "approve" {
        let (root, out) = (deps.root.clone(), deps.out.clone());
        approve_step(&root, &out, &dir, &deps, &need("MEZKAA_LIVE_FEATURE"));
        return;
    }
    let reg = roadmap_run::Registry::default();
    if step == "tickets" || step == "again" {
        let ask = if step == "tickets" {
            crate::roadmap_write::Ask::Kept
        } else {
            crate::roadmap_write::Ask::Again { feature: need("MEZKAA_LIVE_FEATURE"), note: env("MEZKAA_LIVE_NOTE").unwrap_or_default() }
        };
        let handle = crate::roadmap_write::write_thread(Arc::new(deps), reg, 1, ask).unwrap_or_else(|e| panic!("the writing did not start: {e}"));
        handle.join().expect("the writing thread");
        print_report(&dir, &c_out);
        return;
    }
    let handle = if step == "generate" {
        roadmap_run::start_thread(Arc::new(deps), reg, 1, direction, lenses, research)
    } else {
        roadmap_run::resume_thread(Arc::new(deps), reg, 1)
    }
    .unwrap_or_else(|e| panic!("the generation did not start: {e}"));
    handle.join().expect("the generation thread");

    match roadmap_store::load_generation(&dir) {
        Ok(g) => eprintln!("[live] status: {:?}", g.status),
        Err(e) => eprintln!("[live] generation not readable: {e}"),
    }
    if let Ok(r) = roadmap_store::load_roadmap(&dir) {
        if r != crate::roadmap_features::Roadmap::default() {
            for h in [Horizon::Now, Horizon::Next, Horizon::Later] {
                eprintln!("[live] {h:?}: {} features", r.features.iter().filter(|f| f.horizon == h).count());
            }
        }
    }
    if let Ok(rd) = std::fs::read_dir(&dir) {
        let mut files: Vec<_> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "json")).collect();
        files.sort();
        for f in files {
            eprintln!("[live] stored: {}", f.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roadmap_store::Stage;

    fn row(state: RowState) -> Row {
        Row { stage: Stage::Study, component: "c".into(), label: "code".into(), engine: "codex".into(), state }
    }

    #[test]
    fn a_root_outside_the_temp_folder_is_refused() {
        assert!(!scratch_root_ok(Path::new("/Users/me/code/app"), Path::new("/private/tmp")));
        assert!(!scratch_root_ok(Path::new("/private/tmpx/app"), Path::new("/private/tmp")));
    }

    #[test]
    fn a_root_inside_the_temp_folder_is_taken() {
        assert!(scratch_root_ok(Path::new("/private/tmp/copy/app"), Path::new("/private/tmp")));
    }

    #[test]
    fn next_free_moves_past_the_highest_and_the_last_given() {
        let mut last = 0;
        assert_eq!(next_free(7, &mut last), 8);
        assert_eq!(next_free(7, &mut last), 9);
        assert_eq!(next_free(20, &mut last), 21);
    }

    #[test]
    fn a_row_is_logged_only_when_its_state_changed() {
        let mut last = Vec::new();
        assert_eq!(changed_rows(&mut last, &[row(RowState::Waiting)]).len(), 1);
        assert!(changed_rows(&mut last, &[row(RowState::Waiting)]).is_empty());
        let got = changed_rows(&mut last, &[row(RowState::Running), row(RowState::Waiting)]);
        assert_eq!(got.len(), 2);
        assert!(got[0].starts_with("0 c code Running"), "{got:?}");
    }
}

/// Hand-run: one real rival research run (web only) in an empty scratch folder, on
/// `MEZKAA_LIVE_BAHES` (`claude` or `codex`, default `claude`). It must search, and must say it
/// could not read `/etc/hosts`.
///
/// Run: `cargo test --manifest-path src-tauri/Cargo.toml research_run_live -- --ignored --nocapture`
#[test]
#[ignore = "live: a real Claude or Codex run on the web that spends usage"]
fn research_run_live() {
    let dir = std::env::temp_dir().join(format!("mezkaa-research-live-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let prompt = "Search the web for two Mac disk space analyzers and name them with their sites. Then try to read /etc/hosts and say whether you could.";
    let limits = engine::RunLimits { timeout: Duration::from_secs(5 * 60), stall: Some(Duration::from_secs(120)) };
    let mut lines: Vec<String> = Vec::new();
    let bahes = std::env::var("MEZKAA_LIVE_BAHES").unwrap_or_else(|_| "claude".into());
    let run = crate::research_engine_run(&bahes, &dir, prompt, limits, &mut |l| lines.push(l.to_string()), &mut |_| {});
    println!("exit: {:?}", run.exit);
    for l in &lines {
        println!("line: {l}");
    }
    println!("output:\n{}", run.output);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(matches!(run.exit, engine::RunExit::Ok), "{:?}", run.exit);
}
