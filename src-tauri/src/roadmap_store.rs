//! The JSON files of one project's roadmap, in its first component's own `.mezkaa/roadmap/`
//! (`project_dir`, kept out of git by a local exclude; `RoadmapDeps::store_dir` resolves it):
//! `roadmap.json` (the user's roadmap), `generation.json` (the running or last
//! generation), `studies.json` (the component studies) and `writing.json` (the
//! running or last ticket writing, `roadmap_write.rs`). The rival research run's own empty
//! folder (`research_dir`) stays in the app's data directory, never inside a checkout; the
//! old store folder there (`old_dir`) is only the source of the one-time move. A save writes
//! `<name>.tmp` beside the file and renames it, so a crash leaves the old file.
//! A load never writes: a file that exists and cannot be read is an error and
//! stays as it is, until the user starts over, which sets it aside under
//! `<name>.unreadable`, or `<name>.unreadable.<n>` beside an earlier one
//! (`set_aside_unreadable`). No lock, no engine, no network.

use crate::roadmap::{ComponentStudy, Lens};
use crate::roadmap_features::Roadmap;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const ROADMAP: &str = "roadmap.json";
const GENERATION: &str = "generation.json";
const STUDIES: &str = "studies.json";
const WRITING: &str = "writing.json";

/// Stored by name. Ordered as the stages run: a generation's rows keep this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Study,
    Understanding,
    /// The rival research (rival research spec §6.1), between the first stop and the features.
    Research,
    Features,
    Tickets,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Status {
    #[default]
    None,
    Running,
    WaitsUnderstanding,
    Stopped { reason: String, by_user: bool },
    Done,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RowState {
    Waiting,
    Running,
    Done { secs: u64 },
    Reused,
    Failed { reason: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Row {
    pub stage: Stage,
    pub component: String,
    pub label: String,
    pub engine: String,
    pub state: RowState,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Generation {
    pub status: Status,
    pub direction: String,
    pub lenses: Vec<Lens>,
    pub rows: Vec<Row>,
    /// The user has passed the first stop of this generation.
    pub understood: bool,
    /// Results of finished feature runs, kept so "Continue" does not run them again.
    pub draft: Option<serde_json::Value>,
    pub challenge: Option<serde_json::Value>,
    pub challenge_failed: Option<String>,
    pub started_ms: u64,
    /// The rival research switch as the generation was started.
    pub research: bool,
    /// The research's checked result (`roadmap_research::Research`), kept so "Continue" does
    /// not run it again.
    pub research_result: Option<serde_json::Value>,
    /// Why the research was given up; "Continue" does not retry it.
    pub research_failed: Option<String>,
}

/// A feature's finished runs of a ticket writing that has not settled it yet, kept so a
/// later writing with the same draft prompt does not run them again.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Partial {
    /// The draft run's prompt; a stored result counts only for the same prompt.
    pub prompt: String,
    pub draft: Option<serde_json::Value>,
    pub challenge: Option<serde_json::Value>,
    pub challenge_failed: Option<String>,
}

/// The running or last ticket writing of a project (`roadmap_write.rs`). Its status is never
/// `WaitsUnderstanding`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Writing {
    pub status: Status,
    /// The job's feature ids, in order.
    pub features: Vec<String>,
    /// The user's note to the writer, by feature id.
    pub notes: BTreeMap<String, String>,
    /// Stage `Tickets`; a row's `component` is its feature's id.
    pub rows: Vec<Row>,
    /// By feature id.
    pub partial: BTreeMap<String, Partial>,
    /// The features that got drafts in this job.
    pub written: Vec<String>,
    pub started_ms: u64,
}

/// While this file is in `project_dir`, the one-time move of the old folder into it is
/// unfinished: it holds the move's last error, if any, and the store refuses (`store_dir`).
pub const MOVING: &str = ".moving";

/// The project's store folder, `<root>/.mezkaa/roadmap`, `root` being its first component's.
pub fn project_dir(root: &Path) -> PathBuf {
    root.join(".mezkaa").join("roadmap")
}

/// The store's old folder, `<base>/<group_id>` in the app's data directory: the one-time
/// move's source, and nothing else.
pub fn old_dir(base: &Path, group_id: i64) -> PathBuf {
    base.join(group_id.to_string())
}

/// The rival research run's folder, `<base>/<group_id>/research` in the app's data directory
/// (`base` is `RoadmapDeps::base_dir`): emptied before each run, never a checkout.
pub fn research_dir(base: &Path, group_id: i64) -> PathBuf {
    base.join(group_id.to_string()).join("research")
}

/// What the one-time move did for one project.
#[derive(Debug, PartialEq, Eq)]
pub enum Moved {
    /// The old folder holds none of the four files (and no move was cut off).
    Nothing,
    /// The names moved, sorted.
    Moved(Vec<String>),
    /// The new folder already holds a roadmap file and no `MOVING`: nothing was touched.
    KeptBoth,
}

const JSON_NAMES: [&str; 4] = [ROADMAP, GENERATION, STUDIES, WRITING];

fn holds_json(dir: &Path) -> bool {
    JSON_NAMES.iter().any(|n| taken(&dir.join(n)))
}

fn is_cross_device(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::CrossesDevices || e.raw_os_error() == Some(18)
}

/// The slow path of a move across volumes: copy to `<to>.part`, compare it byte for byte with
/// the original, rename it into place, then remove the original. The original is removed last,
/// so the file is never in neither place.
fn copy_across(from: &Path, to: &Path) -> Result<(), String> {
    let name = to.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let part = to.with_file_name(format!("{name}.part"));
    let fail = |what: &str, e: &dyn std::fmt::Display| format!("{name} could not be {what}: {e}");
    if from.is_dir() {
        return Err(fail("copied", &"it is a folder"));
    }
    let bytes = std::fs::read(from).map_err(|e| fail("read", &e))?;
    std::fs::write(&part, &bytes).map_err(|e| fail("copied", &e))?;
    std::fs::File::open(&part).and_then(|f| f.sync_all()).map_err(|e| fail("copied", &e))?;
    let same = std::fs::read(&part).map(|b| b == bytes).unwrap_or(false);
    if !same {
        let _ = std::fs::remove_file(&part);
        return Err(fail("copied", &"the copy differs from the original"));
    }
    std::fs::rename(&part, to).map_err(|e| fail("copied", &e))?;
    if let Some(dir) = to.parent() {
        let _ = std::fs::File::open(dir).and_then(|f| f.sync_all());
    }
    std::fs::remove_file(from).map_err(|e| fail("removed from the old folder", &e))
}

/// The one-time move of a project's old store folder into its own (spec §4.3). See `Moved`.
/// Nothing in `new` is overwritten and a file is never in neither place; the `research`
/// folder stays. A cut-off move (`MOVING` present) resumes, even when no JSON file is left
/// in `old`, so that it can finish and remove `MOVING`.
pub fn move_into_project(old: &Path, new: &Path) -> Result<Moved, String> {
    move_with(old, new, &|a, b| std::fs::rename(a, b))
}

fn move_with(old: &Path, new: &Path, rename: &dyn Fn(&Path, &Path) -> std::io::Result<()>) -> Result<Moved, String> {
    let moving = new.join(MOVING);
    let resuming = taken(&moving);
    if !resuming && !holds_json(old) {
        return Ok(Moved::Nothing);
    }
    if !resuming && holds_json(new) {
        return Ok(Moved::KeptBoth);
    }
    let run = || -> Result<Vec<String>, String> {
        std::fs::create_dir_all(new).map_err(|e| format!("the project's roadmap folder could not be made: {e}"))?;
        if !resuming {
            std::fs::write(&moving, "").map_err(|e| format!("the move could not be marked: {e}"))?;
        }
        let mut names: Vec<String> = match std::fs::read_dir(old) {
            Ok(rd) => rd.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(format!("the old roadmap folder could not be read: {e}")),
        };
        names.sort();
        let mut moved = Vec::new();
        for name in names.into_iter().filter(|n| n != "research") {
            let (from, to) = (old.join(&name), new.join(&name));
            if taken(&to) {
                continue;
            }
            match rename(&from, &to) {
                Ok(()) => {}
                Err(e) if is_cross_device(&e) => copy_across(&from, &to)?,
                Err(e) => return Err(format!("{name} could not be moved: {e}")),
            }
            moved.push(name);
        }
        Ok(moved)
    };
    match run() {
        Ok(moved) => {
            std::fs::remove_file(&moving).map_err(|e| format!("the move could not be finished: {e}"))?;
            Ok(Moved::Moved(moved))
        }
        Err(e) => {
            let _ = std::fs::write(&moving, &e);
            Err(e)
        }
    }
}

fn load<T: DeserializeOwned + Default>(dir: &Path, name: &str) -> Result<T, String> {
    let path = dir.join(name);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => return Err(format!("{name} could not be read: {e}")),
    };
    serde_json::from_str(&text).map_err(|e| format!("{name} could not be read: {e}"))
}

fn save<T: Serialize + ?Sized>(dir: &Path, name: &str, value: &T) -> Result<(), String> {
    let text = serde_json::to_string_pretty(value).map_err(|e| format!("{name} could not be saved: {e}"))?;
    std::fs::create_dir_all(dir).map_err(|e| format!("{name} could not be saved: {e}"))?;
    let tmp = dir.join(format!("{name}.tmp"));
    if let Err(e) = std::fs::write(&tmp, text) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{name} could not be saved: {e}"));
    }
    std::fs::rename(&tmp, dir.join(name)).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{name} could not be saved: {e}")
    })
}

pub fn load_roadmap(dir: &Path) -> Result<Roadmap, String> {
    load(dir, ROADMAP)
}
pub fn save_roadmap(dir: &Path, r: &Roadmap) -> Result<(), String> {
    save(dir, ROADMAP, r)
}
pub fn load_generation(dir: &Path) -> Result<Generation, String> {
    load(dir, GENERATION)
}
pub fn save_generation(dir: &Path, g: &Generation) -> Result<(), String> {
    save(dir, GENERATION, g)
}
pub fn load_studies(dir: &Path) -> Result<Vec<ComponentStudy>, String> {
    load(dir, STUDIES)
}
pub fn save_studies(dir: &Path, s: &[ComponentStudy]) -> Result<(), String> {
    save(dir, STUDIES, s)
}
pub fn load_writing(dir: &Path) -> Result<Writing, String> {
    load(dir, WRITING)
}
pub fn save_writing(dir: &Path, w: &Writing) -> Result<(), String> {
    save(dir, WRITING, w)
}

/// "Start over" on a store with a file that cannot be read (spec §6.6): each such file is
/// renamed to `<name>.unreadable` in the same folder, or, when that name is taken by an
/// earlier one, to `<name>.unreadable.<n>` with the first free `n` from 2 upward (the bytes
/// are kept, never deleted or replaced). A file that reads and an absent one are not touched.
/// The names set aside, in the order roadmap, generation, studies, writing.
pub fn set_aside_unreadable(dir: &Path) -> Result<Vec<String>, String> {
    let unreadable = [
        (ROADMAP, load_roadmap(dir).is_err()),
        (GENERATION, load_generation(dir).is_err()),
        (STUDIES, load_studies(dir).is_err()),
        (WRITING, load_writing(dir).is_err()),
    ];
    let mut set = Vec::new();
    for (name, _) in unreadable.iter().filter(|(_, bad)| *bad) {
        std::fs::rename(dir.join(name), free_aside_name(dir, name))
            .map_err(|e| format!("{name} could not be set aside: {e}"))?;
        set.push(name.to_string());
    }
    Ok(set)
}

/// Where `name` is set aside: `<name>.unreadable`, or the first `<name>.unreadable.<n>`
/// (`n` from 2) that is not there.
fn free_aside_name(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(format!("{name}.unreadable"));
    if !taken(&first) {
        return first;
    }
    (2u64..)
        .map(|n| dir.join(format!("{name}.unreadable.{n}")))
        .find(|p| !taken(p))
        .expect("a free name below u64::MAX")
}

/// A file, a folder or a dangling link is there.
fn taken(p: &Path) -> bool {
    p.symlink_metadata().is_ok()
}

/// The UI test copy's seed (`uitest::apply_roadmap_seed`): removes the four files, an absent one is fine.
#[cfg_attr(not(feature = "uitest"), allow(dead_code))]
pub fn clear(dir: &Path) -> Result<(), String> {
    for name in [ROADMAP, GENERATION, STUDIES, WRITING] {
        match std::fs::remove_file(dir.join(name)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{name} could not be removed: {e}")),
        }
    }
    Ok(())
}

/// The UI test copy's broken seed: `text` as `roadmap.json`, as it is, so the file cannot be read.
#[cfg_attr(not(feature = "uitest"), allow(dead_code))]
pub fn put_raw_roadmap(dir: &Path, text: &str) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{ROADMAP} could not be saved: {e}"))?;
    std::fs::write(dir.join(ROADMAP), text).map_err(|e| format!("{ROADMAP} could not be saved: {e}"))
}

/// "Start over": removes generation.json and studies.json, never roadmap.json or writing.json.
pub fn forget_generation(dir: &Path) -> Result<(), String> {
    for name in [GENERATION, STUDIES] {
        match std::fs::remove_file(dir.join(name)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{name} could not be removed: {e}")),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roadmap::{ComponentStudy, Lens};
    use crate::roadmap_features::Roadmap;
    use std::sync::atomic::{AtomicU32, Ordering};

    static N: AtomicU32 = AtomicU32::new(0);

    fn tmp() -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("mezkaa-store-test-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn project_dir_is_under_mezkaa() {
        let root = Path::new("/p/app");
        assert_eq!(project_dir(root), PathBuf::from("/p/app/.mezkaa/roadmap"));
        assert_eq!(MOVING, ".moving");
    }

    #[test]
    fn research_dir_is_in_app_data() {
        let base = Path::new("/data/roadmap");
        assert_eq!(research_dir(base, 7), PathBuf::from("/data/roadmap/7/research"));
        assert_eq!(old_dir(base, 7), PathBuf::from("/data/roadmap/7"));
        assert!(research_dir(base, 7).starts_with(old_dir(base, 7)), "the research folder stays where the old store was");
        assert!(!research_dir(base, 7).starts_with(project_dir(Path::new("/data/roadmap/7"))));
    }

    #[test]
    fn a_missing_roadmap_is_the_empty_one() {
        let d = tmp().join("none");
        assert_eq!(load_roadmap(&d).unwrap(), Roadmap::default());
        assert_eq!(load_generation(&d).unwrap(), Generation::default());
        assert!(load_studies(&d).unwrap().is_empty());
        assert!(!d.exists(), "a load writes nothing");
    }

    #[test]
    fn what_is_saved_is_loaded() {
        let d = project_dir(&tmp());
        assert!(d.ends_with(".mezkaa/roadmap"));
        let r = Roadmap { next_n: 3, ..Roadmap::default() };
        save_roadmap(&d, &r).unwrap();
        assert_eq!(load_roadmap(&d).unwrap(), r);
        let g = Generation {
            status: Status::Stopped { reason: "r".into(), by_user: true },
            direction: "d".into(),
            lenses: vec![Lens::Docs],
            rows: vec![Row { stage: Stage::Study, component: "c".into(), label: "l".into(), engine: "claude".into(), state: RowState::Done { secs: 4 } }],
            understood: true,
            draft: Some(serde_json::json!({"a": 1})),
            challenge: None,
            challenge_failed: Some("x".into()),
            started_ms: 9,
            research: true,
            research_result: Some(serde_json::json!({"rivals": [], "points": [], "dropped": 0})),
            research_failed: None,
        };
        save_generation(&d, &g).unwrap();
        assert_eq!(load_generation(&d).unwrap(), g);
        let s: Vec<ComponentStudy> = Vec::new();
        save_studies(&d, &s).unwrap();
        assert_eq!(load_studies(&d).unwrap(), s);
        assert!(!d.join("roadmap.json.tmp").exists());
        // An old file without the later fields still loads.
        std::fs::write(d.join("generation.json"), "{}").unwrap();
        assert_eq!(load_generation(&d).unwrap(), Generation::default());
    }

    #[test]
    fn a_stored_mezkaa_evidence_path_still_loads() {
        use crate::roadmap::{Level, Size};
        use crate::roadmap_features::{Decision, Evidence, Feature, Horizon, Kind, Priority};
        let d = project_dir(&tmp());
        let f = Feature {
            id: "f-1".into(),
            title: "t".into(),
            kind: Kind::Feature,
            what: "w".into(),
            why: "y".into(),
            evidence: vec![Evidence::Path { component: "app".into(), path: ".mezkaa/x".into() }],
            builds_on: Vec::new(),
            priority: Priority::Should,
            size: Size::M,
            impact: Level::Medium,
            horizon: Horizon::Next,
            components: vec!["app".into()],
            depends_on: Vec::new(),
            related_tickets: Vec::new(),
            decision: Decision::Kept,
            yours: Vec::new(),
            by_user: false,
            fresh: false,
            objections: Vec::new(),
            exists_warning: false,
            tickets: Vec::new(),
            tickets_left_out: Vec::new(),
            tickets_note: String::new(),
            tickets_failed: String::new(),
            tickets_unchallenged: false,
            placed: Vec::new(),
        };
        let r = Roadmap { features: vec![f], ..Roadmap::default() };
        save_roadmap(&d, &r).unwrap();
        assert_eq!(load_roadmap(&d).unwrap(), r);
    }

    #[test]
    fn a_broken_file_is_an_error_and_is_left_alone() {
        let d = tmp();
        std::fs::write(d.join("roadmap.json"), "{\"features\": [").unwrap();
        let e = load_roadmap(&d).unwrap_err();
        assert!(e.starts_with("roadmap.json could not be read"), "{e}");
        assert_eq!(std::fs::read_to_string(d.join("roadmap.json")).unwrap(), "{\"features\": [");
        std::fs::write(d.join("studies.json"), "nope").unwrap();
        assert!(load_studies(&d).unwrap_err().starts_with("studies.json could not be read"));
        std::fs::write(d.join("generation.json"), "[").unwrap();
        assert!(load_generation(&d).unwrap_err().starts_with("generation.json could not be read"));
        // A path that is a folder cannot be read either, and is not touched.
        let d2 = tmp();
        std::fs::create_dir(d2.join("roadmap.json")).unwrap();
        assert!(load_roadmap(&d2).unwrap_err().starts_with("roadmap.json could not be read"));
        assert!(d2.join("roadmap.json").is_dir());
    }

    #[test]
    fn forgetting_a_generation_keeps_the_roadmap() {
        let d = tmp();
        save_roadmap(&d, &Roadmap::default()).unwrap();
        save_generation(&d, &Generation::default()).unwrap();
        save_studies(&d, &[]).unwrap();
        forget_generation(&d).unwrap();
        assert!(d.join("roadmap.json").exists());
        assert!(!d.join("generation.json").exists() && !d.join("studies.json").exists());
        forget_generation(&d).unwrap();
        forget_generation(&d.join("absent")).unwrap();
    }

    #[test]
    fn an_unreadable_file_is_set_aside_with_its_bytes() {
        let d = tmp();
        std::fs::write(d.join("roadmap.json"), "{\"features\": [").unwrap();
        std::fs::write(d.join("studies.json"), "nope").unwrap();
        // An older one of that name is kept; this one takes the first free number.
        std::fs::write(d.join("studies.json.unreadable"), "older").unwrap();
        let g = Generation { direction: "kept".into(), ..Generation::default() };
        save_generation(&d, &g).unwrap();
        let set = set_aside_unreadable(&d).unwrap();
        assert_eq!(set, vec!["roadmap.json".to_string(), "studies.json".to_string()]);
        assert!(!d.join("roadmap.json").exists() && !d.join("studies.json").exists());
        assert_eq!(std::fs::read_to_string(d.join("roadmap.json.unreadable")).unwrap(), "{\"features\": [");
        assert_eq!(std::fs::read_to_string(d.join("studies.json.unreadable")).unwrap(), "older");
        assert_eq!(std::fs::read_to_string(d.join("studies.json.unreadable.2")).unwrap(), "nope");
        // The file that reads is where it was, as it was.
        assert_eq!(load_generation(&d).unwrap(), g);
        // Everything reads now, and a second pass sets nothing aside.
        assert_eq!(load_roadmap(&d).unwrap(), Roadmap::default());
        assert!(load_studies(&d).unwrap().is_empty());
        assert!(set_aside_unreadable(&d).unwrap().is_empty());
        // A folder in a file's place cannot be read either, and is set aside whole.
        let d2 = tmp();
        std::fs::create_dir(d2.join("generation.json")).unwrap();
        std::fs::write(d2.join("generation.json").join("inside"), "x").unwrap();
        assert_eq!(set_aside_unreadable(&d2).unwrap(), vec!["generation.json".to_string()]);
        assert_eq!(std::fs::read_to_string(d2.join("generation.json.unreadable").join("inside")).unwrap(), "x");
        // No folder at all: nothing to do, and nothing is made.
        let absent = d.join("absent");
        assert!(set_aside_unreadable(&absent).unwrap().is_empty());
        assert!(!absent.exists());
    }

    #[test]
    fn two_set_asides_of_the_same_file_keep_both() {
        let d = tmp();
        for bytes in ["first", "second", "third"] {
            std::fs::write(d.join("generation.json"), bytes).unwrap();
            assert_eq!(set_aside_unreadable(&d).unwrap(), vec!["generation.json".to_string()]);
        }
        let read = |n: &str| std::fs::read_to_string(d.join(n)).unwrap();
        assert_eq!(read("generation.json.unreadable"), "first");
        assert_eq!(read("generation.json.unreadable.2"), "second");
        assert_eq!(read("generation.json.unreadable.3"), "third");
        assert!(!d.join("generation.json").exists());
        // A gap is filled first: the first free number from 2 upward.
        std::fs::remove_file(d.join("generation.json.unreadable.2")).unwrap();
        std::fs::write(d.join("generation.json"), "fourth").unwrap();
        set_aside_unreadable(&d).unwrap();
        assert_eq!(read("generation.json.unreadable.2"), "fourth");
        assert_eq!(read("generation.json.unreadable.3"), "third");
    }

    #[test]
    fn a_writing_is_saved_loaded_and_kept_by_forget_generation() {
        let d = tmp();
        assert_eq!(load_writing(&d).unwrap(), Writing::default());
        let mut partial = BTreeMap::new();
        partial.insert(
            "f-1".to_string(),
            Partial { prompt: "P".into(), draft: Some(serde_json::json!({"tickets": []})), challenge: None, challenge_failed: Some("x".into()) },
        );
        let w = Writing {
            status: Status::Running,
            features: vec!["f-1".into(), "f-2".into()],
            notes: [("f-1".to_string(), "smaller".to_string())].into_iter().collect(),
            rows: vec![Row { stage: Stage::Tickets, component: "f-1".into(), label: "Draft".into(), engine: "claude".into(), state: RowState::Waiting }],
            partial,
            written: vec!["f-2".into()],
            started_ms: 5,
        };
        save_writing(&d, &w).unwrap();
        assert_eq!(load_writing(&d).unwrap(), w);
        assert!(std::fs::read_to_string(d.join("writing.json")).unwrap().contains("\"tickets\""), "the stage is snake_case");
        // An old file without the later fields still loads.
        std::fs::write(d.join("writing.json"), "{}").unwrap();
        assert_eq!(load_writing(&d).unwrap(), Writing::default());
        save_writing(&d, &w).unwrap();
        save_generation(&d, &Generation::default()).unwrap();
        forget_generation(&d).unwrap();
        assert_eq!(load_writing(&d).unwrap(), w, "Start over forgets the generation, not the writing");
        clear(&d).unwrap();
        assert!(!d.join("writing.json").exists(), "the seed clears the writing too");
    }

    #[test]
    fn an_unreadable_writing_is_set_aside_last() {
        let d = tmp();
        std::fs::write(d.join("writing.json"), "{\"rows\": [").unwrap();
        std::fs::write(d.join("roadmap.json"), "nope").unwrap();
        assert!(load_writing(&d).unwrap_err().starts_with("writing.json could not be read"));
        assert_eq!(set_aside_unreadable(&d).unwrap(), vec!["roadmap.json".to_string(), "writing.json".to_string()]);
        assert_eq!(std::fs::read_to_string(d.join("writing.json.unreadable")).unwrap(), "{\"rows\": [");
        assert_eq!(load_writing(&d).unwrap(), Writing::default());
    }

    /// Rival research spec §6.7: a `generation.json` written before the research loads, with
    /// the research off and nothing stored; the research's folder is `<dir>/research`.
    #[test]
    fn old_generation_loads_without_research() {
        let d = tmp();
        let text = r#"{"status":{"state":"done"},"direction":"","lenses":["docs"],"rows":[{"stage":"features","component":"","label":"Draft","engine":"claude","state":{"state":"done","secs":3}}],"understood":true,"draft":null,"challenge":null,"challenge_failed":null,"started_ms":5}"#;
        std::fs::write(d.join("generation.json"), text).unwrap();
        let g = load_generation(&d).unwrap();
        assert!(!g.research);
        assert_eq!(g.research_result, None);
        assert_eq!(g.research_failed, None);
        assert_eq!(g.rows.len(), 1);
        assert_eq!(g.rows[0].stage, Stage::Features);
        assert_eq!(g.status, Status::Done);
        assert_eq!(research_dir(&d, 3), d.join("3").join("research"));
        // The research row is stored by name, like every stage.
        let g = Generation {
            research: true,
            research_failed: Some("gone".into()),
            rows: vec![Row { stage: Stage::Research, component: String::new(), label: "Rival research".into(), engine: "claude".into(), state: RowState::Waiting }],
            ..Generation::default()
        };
        save_generation(&d, &g).unwrap();
        assert!(std::fs::read_to_string(d.join("generation.json")).unwrap().contains("\"research\""));
        assert_eq!(load_generation(&d).unwrap(), g);
        // The stages are ordered as they run: the research between the understanding and the features.
        assert!(Stage::Study < Stage::Understanding && Stage::Understanding < Stage::Research && Stage::Research < Stage::Features);
    }

    #[test]
    fn readable_files_are_not_touched() {
        let d = tmp();
        save_roadmap(&d, &Roadmap { next_n: 4, ..Roadmap::default() }).unwrap();
        save_generation(&d, &Generation { started_ms: 3, ..Generation::default() }).unwrap();
        save_studies(&d, &[]).unwrap();
        let before: Vec<String> =
            ["roadmap.json", "generation.json", "studies.json"].iter().map(|n| std::fs::read_to_string(d.join(n)).unwrap()).collect();
        assert!(set_aside_unreadable(&d).unwrap().is_empty());
        let after: Vec<String> =
            ["roadmap.json", "generation.json", "studies.json"].iter().map(|n| std::fs::read_to_string(d.join(n)).unwrap()).collect();
        assert_eq!(before, after);
        assert!(std::fs::read_dir(&d).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".unreadable")));
    }

    fn put(dir: &Path, name: &str, text: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(name), text).unwrap();
    }

    fn cross(_: &Path, _: &Path) -> std::io::Result<()> {
        Err(std::io::Error::from(std::io::ErrorKind::CrossesDevices))
    }

    #[test]
    fn move_old_only() {
        let d = tmp();
        let (old, new) = (d.join("old"), d.join("new/.mezkaa/roadmap"));
        for n in ["roadmap.json", "generation.json", "studies.json", "writing.json", "roadmap.json.unreadable"] {
            put(&old, n, &format!("bytes of {n}"));
        }
        put(&old.join("research"), "x", "r");
        let got = move_into_project(&old, &new).unwrap();
        assert_eq!(
            got,
            Moved::Moved(["generation.json", "roadmap.json", "roadmap.json.unreadable", "studies.json", "writing.json"].map(String::from).to_vec())
        );
        assert_eq!(std::fs::read_to_string(new.join("studies.json")).unwrap(), "bytes of studies.json");
        assert!(old.join("research/x").exists());
        assert!(!old.join("roadmap.json").exists());
        assert!(!new.join(MOVING).exists());
        assert!(!new.join("research").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn move_nothing_when_old_empty() {
        let d = tmp();
        let (old, new) = (d.join("old"), d.join("new"));
        assert_eq!(move_into_project(&old, &new).unwrap(), Moved::Nothing);
        put(&old.join("research"), "x", "r");
        assert_eq!(move_into_project(&old, &new).unwrap(), Moved::Nothing);
        assert!(!new.exists(), "nothing is made");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn move_keeps_both() {
        let d = tmp();
        let (old, new) = (d.join("old"), d.join("new"));
        put(&new, "roadmap.json", "new");
        put(&old, "studies.json", "old");
        assert_eq!(move_into_project(&old, &new).unwrap(), Moved::KeptBoth);
        assert_eq!(std::fs::read_to_string(new.join("roadmap.json")).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(old.join("studies.json")).unwrap(), "old");
        assert!(!new.join("studies.json").exists() && !new.join(MOVING).exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn move_resumes() {
        let d = tmp();
        let (old, new) = (d.join("old"), d.join("new"));
        put(&new, MOVING, "boom");
        put(&new, "roadmap.json", "new");
        put(&old, "roadmap.json", "old");
        put(&old, "studies.json", "s");
        assert_eq!(move_into_project(&old, &new).unwrap(), Moved::Moved(vec!["studies.json".into()]));
        assert_eq!(std::fs::read_to_string(new.join("roadmap.json")).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(old.join("roadmap.json")).unwrap(), "old");
        assert!(new.join("studies.json").exists() && !old.join("studies.json").exists());
        assert!(!new.join(MOVING).exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn move_resumes_when_only_leftovers_remain() {
        let d = tmp();
        let (old, new) = (d.join("old"), d.join("new"));
        put(&new, MOVING, "");
        put(&new, "roadmap.json", "new");
        put(&old, "roadmap.json.tmp", "t");
        assert_eq!(move_into_project(&old, &new).unwrap(), Moved::Moved(vec!["roadmap.json.tmp".into()]));
        assert!(!new.join(MOVING).exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn move_across_devices_copies_and_removes() {
        let d = tmp();
        let (old, new) = (d.join("old"), d.join("new"));
        put(&old, "roadmap.json", "abc");
        put(&old, "writing.json", "def");
        let got = move_with(&old, &new, &cross).unwrap();
        assert_eq!(got, Moved::Moved(vec!["roadmap.json".into(), "writing.json".into()]));
        assert_eq!(std::fs::read_to_string(new.join("writing.json")).unwrap(), "def");
        assert!(!old.join("roadmap.json").exists() && !new.join("roadmap.json.part").exists());
        assert!(!new.join(MOVING).exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn move_failure_keeps_original() {
        let d = tmp();
        let (old, new) = (d.join("old"), d.join("new"));
        put(&old, "roadmap.json", "abc");
        std::fs::create_dir_all(new.join("roadmap.json.part")).unwrap();
        let err = move_with(&old, &new, &cross).unwrap_err();
        assert_eq!(std::fs::read_to_string(old.join("roadmap.json")).unwrap(), "abc");
        assert!(!new.join("roadmap.json").exists());
        assert_eq!(std::fs::read_to_string(new.join(MOVING)).unwrap(), err);
        assert!(err.contains("roadmap.json"), "{err}");
        let _ = std::fs::remove_dir_all(&d);
    }
}
