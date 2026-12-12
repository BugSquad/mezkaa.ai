//! The UI test copy's rules (spec `2026-11-20-verify-ui-design.md` §6.6).
//! The `uitest` Cargo feature builds the copy `/verify-ui` drives. The copy
//! never compiles as a release build, exits unless it runs under a `.uitest`
//! identifier, keeps its own keychain service, and refuses every build run
//! and every tool install. This module holds those rules' values and checks;
//! `lib.rs` calls them at each entry point (the identifier check at the top
//! of `run()`, the refusals as the first statement of each command), and
//! `secrets.rs` and `trello.rs` read the keychain name. A normal build gets
//! the real keychain name and runs as before. No I/O here, except
//! reading the test copy's seeded PR comments (`seeded_comments`) and its
//! seeded roadmap (`seeded_roadmap`), which `apply_roadmap_seed` loads into
//! the project's own roadmap store folder (and nowhere else), and the seeded
//! design servers (`seeded_design_servers`), which `apply_design_servers_seed`
//! writes into the test copy's own `mezkaa.db` when nothing is stored there.
//!
//! The demo copy is the `webdriver` feature alone (`uitest` implies it): the
//! same driver, debug-only fence and own keychain name, run only under a `.demo`
//! identifier, but none of the refusals or seeds, which read `uitest` only.

#[cfg(all(feature = "webdriver", not(debug_assertions)))]
compile_error!("the `webdriver` feature (the UI test copy and the demo copy) is for debug builds only");

#[cfg(all(feature = "uitest", not(debug_assertions)))]
compile_error!("the `uitest` feature is for debug builds only");

/// The demo copy's keychain service.
pub(crate) const DEMO_KEYRING_SERVICE: &str = "com.bugsquad.mezkaa.demo";

/// The keychain service of a build: the test copy's when `uitest`, the demo
/// copy's when only `webdriver`, the real app's otherwise.
pub(crate) const fn keyring_for(uitest: bool, webdriver: bool) -> &'static str {
    if uitest {
        "com.bugsquad.mezkaa.uitest"
    } else if webdriver {
        DEMO_KEYRING_SERVICE
    } else {
        "com.bugsquad.mezkaa"
    }
}

/// "com.bugsquad.mezkaa", "com.bugsquad.mezkaa.uitest" in a `uitest` build,
/// or "com.bugsquad.mezkaa.demo" in a `webdriver`-only (demo) build.
pub(crate) const KEYRING_SERVICE: &str = keyring_for(cfg!(feature = "uitest"), cfg!(feature = "webdriver"));

pub(crate) const RUN_REFUSED: &str = "Build runs are switched off in the UI test copy.";

/// The identifier suffix a build must run under: ".uitest" for `uitest`,
/// ".demo" for `webdriver` alone, none for a build without the driver.
#[cfg_attr(not(feature = "webdriver"), allow(dead_code))]
const fn suffix_for(uitest: bool, webdriver: bool) -> Option<&'static str> {
    if uitest {
        Some(".uitest")
    } else if webdriver {
        Some(".demo")
    } else {
        None
    }
}

/// True when `identifier` ends with the suffix of the build `uitest`/`webdriver`
/// describe; always true for a build with neither.
#[cfg_attr(not(feature = "webdriver"), allow(dead_code))]
pub(crate) fn identifier_ok_for(identifier: &str, uitest: bool, webdriver: bool) -> bool {
    suffix_for(uitest, webdriver).map_or(true, |s| identifier.ends_with(s))
}

/// [`identifier_ok_for`] for this build. `run()` calls it in a `webdriver` build only.
#[cfg_attr(not(feature = "webdriver"), allow(dead_code))]
pub(crate) fn identifier_ok(identifier: &str) -> bool {
    identifier_ok_for(identifier, cfg!(feature = "uitest"), cfg!(feature = "webdriver"))
}

/// The suffix this build must run under, for `run()`'s exit message; "" without the driver.
#[cfg_attr(not(feature = "webdriver"), allow(dead_code))]
pub(crate) fn expected_suffix() -> &'static str {
    suffix_for(cfg!(feature = "uitest"), cfg!(feature = "webdriver")).unwrap_or("")
}

/// True in a build that carries the driver (the UI test copy, the demo copy):
/// the updater never checks there (`updater::feed_choice`).
pub(crate) const fn has_driver() -> bool {
    cfg!(feature = "webdriver")
}

/// Ok in a normal build; Err(RUN_REFUSED) in a `uitest` build. While an update
/// installs, Err(`update_gate::UPDATING_REFUSED`) in every build.
pub(crate) fn refuse_run() -> Result<(), String> {
    crate::update_gate::refuse()?;
    if cfg!(feature = "uitest") {
        Err(RUN_REFUSED.to_string())
    } else {
        Ok(())
    }
}

pub(crate) const INSTALL_REFUSED: &str = "Installing tools is switched off in the UI test copy.";

/// Ok in a normal build; Err(INSTALL_REFUSED) in a `uitest` build, so a test
/// run never installs software on the user's machine. While an update installs,
/// Err(`update_gate::UPDATING_REFUSED`) in every build.
pub(crate) fn refuse_install() -> Result<(), String> {
    crate::update_gate::refuse()?;
    if cfg!(feature = "uitest") {
        Err(INSTALL_REFUSED.to_string())
    } else {
        Ok(())
    }
}

pub(crate) const GITHUB_REFUSED: &str = "GitHub is not asked in the UI test copy.";

/// Ok in a normal build; Err(GITHUB_REFUSED) in a `uitest` build, so a test
/// run makes no `gh` call.
pub(crate) fn refuse_github() -> Result<(), String> {
    if cfg!(feature = "uitest") {
        Err(GITHUB_REFUSED.to_string())
    } else {
        Ok(())
    }
}

pub(crate) const TELEGRAM_REFUSED: &str = "Telegram is switched off in the UI test copy.";

/// Ok in a normal build; Err(TELEGRAM_REFUSED) in a `uitest` build, so a test
/// run never talks to Telegram and never touches the bot's state.
pub(crate) fn refuse_telegram() -> Result<(), String> {
    if cfg!(feature = "uitest") {
        Err(TELEGRAM_REFUSED.to_string())
    } else {
        Ok(())
    }
}

/// The UI test copy's parent folder for a project made from an idea,
/// `<app data>/uitest-idea`: there the save card's folder buttons always make
/// a new folder under it (the native picker cannot be driven) and a project is
/// created nowhere else. `None` in a normal build, where the user picks.
pub(crate) fn idea_folder(app_data: &std::path::Path) -> Option<std::path::PathBuf> {
    if cfg!(feature = "uitest") {
        Some(app_data.join("uitest-idea"))
    } else {
        None
    }
}

/// [`idea_folder`] as text, for the save card: there "Create a new folder"
/// uses it instead of the native picker. `None` in a normal build.
pub(crate) fn idea_folder_shown(app_data: &std::path::Path) -> Option<String> {
    idea_folder(app_data).map(|p| p.to_string_lossy().into_owned())
}

/// False in a `uitest` build: the Telegram threads never start there.
pub(crate) fn telegram_allowed() -> bool {
    !cfg!(feature = "uitest")
}

/// The test copy's seeded PR comments, relative to a component root: one JSON
/// object from each saved PR link to the answer `gh api graphql` would give.
pub(crate) const SEED_FILE: &str = ".mezkaa/uitest-comments.json";

/// The text of `<root>/.mezkaa/uitest-comments.json` in a `uitest` build
/// (which runs only under a `.uitest` identifier, see `run()`); always `None`
/// in a normal build, which never opens a file of that name.
pub(crate) fn seeded_comments(root: &std::path::Path) -> Option<String> {
    if !cfg!(feature = "uitest") {
        return None;
    }
    std::fs::read_to_string(root.join(SEED_FILE)).ok()
}

/// The test copy's seeded roadmap, relative to a component root: one JSON object
/// `{ "roadmap": <Roadmap or null>, "generation": <Generation>, "studies": [..] }`.
#[cfg_attr(not(feature = "uitest"), allow(dead_code))]
pub(crate) const ROADMAP_SEED_FILE: &str = ".mezkaa/uitest-roadmap.json";

/// The text last loaded from the seed, kept beside the store's files.
const ROADMAP_SEED_LOADED: &str = "seed.loaded";

/// The text of `<root>/.mezkaa/uitest-roadmap.json` in a `uitest` build; always
/// `None` in a normal build, which never opens a file of that name.
#[cfg_attr(not(feature = "uitest"), allow(dead_code))]
pub(crate) fn seeded_roadmap(root: &std::path::Path) -> Option<String> {
    if !cfg!(feature = "uitest") {
        return None;
    }
    std::fs::read_to_string(root.join(ROADMAP_SEED_FILE)).ok()
}

#[derive(serde::Deserialize)]
struct RoadmapSeed {
    roadmap: Option<crate::roadmap_features::Roadmap>,
    generation: crate::roadmap_store::Generation,
    studies: Vec<crate::roadmap::ComponentStudy>,
}

/// Puts the seed's text into the project's store folder `dir` (its first component's
/// `.mezkaa/roadmap/`, from `RoadmapDeps::store_dir`; the only folder it writes) when it differs from the text last loaded (`seed.loaded`);
/// the same text again changes nothing, so the user's edits stay. `None` (the seed file is
/// gone) empties the store only when a seed filled it. A text that is not the seed's shape
/// is stored as it is, as `roadmap.json`, so the screen shows its broken view.
#[cfg_attr(not(feature = "uitest"), allow(dead_code))]
pub(crate) fn apply_roadmap_seed(seed: Option<&str>, dir: &std::path::Path) -> Result<(), String> {
    use crate::roadmap_store as store;
    let loaded = dir.join(ROADMAP_SEED_LOADED);
    let last = std::fs::read_to_string(&loaded).ok();
    let Some(text) = seed else {
        if last.is_some() {
            store::clear(dir)?;
            std::fs::remove_file(&loaded).map_err(|e| format!("seed.loaded could not be removed: {e}"))?;
        }
        return Ok(());
    };
    if last.as_deref() == Some(text) {
        return Ok(());
    }
    store::clear(dir)?;
    match serde_json::from_str::<RoadmapSeed>(text) {
        Ok(s) => {
            if let Some(r) = &s.roadmap {
                store::save_roadmap(dir, r)?;
            }
            store::save_generation(dir, &s.generation)?;
            store::save_studies(dir, &s.studies)?;
        }
        Err(_) => store::put_raw_roadmap(dir, text)?,
    }
    std::fs::write(&loaded, text).map_err(|e| format!("seed.loaded could not be written: {e}"))
}

/// The test copy's fixed design servers (design links ruling R6; its Refresh is refused):
/// Claude lists `claude.ai Figma` (ticked) and `github` (unticked), Codex lists `penpot-mcp`
/// (ticked), every name listed now and no error. See `tools/uitest/README.md`.
#[cfg_attr(not(feature = "uitest"), allow(dead_code))]
fn design_servers_seed() -> crate::design_servers::DesignServers {
    use crate::design_servers as ds;
    let mut s = ds::DesignServers::new();
    ds::merge_listing(&mut s, "claude", &["claude.ai Figma".to_string(), "github".to_string()]);
    ds::set_tick(&mut s, "claude", "github", false);
    ds::merge_listing(&mut s, "codex", &["penpot-mcp".to_string()]);
    s
}

/// The seeded design servers in a `uitest` build; always `None` in a normal build.
#[cfg_attr(not(feature = "uitest"), allow(dead_code))]
pub(crate) fn seeded_design_servers() -> Option<crate::design_servers::DesignServers> {
    cfg!(feature = "uitest").then(design_servers_seed)
}

/// Writes `seed` as the stored design servers of `conn` (the test copy's own `mezkaa.db`, in
/// its own app data) only when the stored value is empty, so a tick made in the test copy stays.
/// `None` writes nothing.
#[cfg_attr(not(feature = "uitest"), allow(dead_code))]
pub(crate) fn apply_design_servers_seed(
    seed: Option<&crate::design_servers::DesignServers>,
    conn: &rusqlite::Connection,
) -> Result<(), String> {
    use crate::design_servers as ds;
    let Some(seed) = seed else { return Ok(()) };
    if !ds::load(conn).is_empty() {
        return Ok(());
    }
    ds::save(conn, seed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fixture_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("tools").join("uitest").join("fixture")
    }

    /// A build carrying the driver runs only under its own suffix: the test copy
    /// under `.uitest` (never `.demo`), the demo copy under `.demo` (never `.uitest`
    /// or the real identifier); a build with neither feature never asks.
    #[test]
    fn identifier_suffix_for_each_build() {
        assert!(identifier_ok_for("com.bugsquad.mezkaa.uitest", true, true));
        assert!(!identifier_ok_for("com.bugsquad.mezkaa", true, true));
        assert!(!identifier_ok_for("com.bugsquad.mezkaa.demo", true, true));
        assert!(!identifier_ok_for("com.bugsquad.mezkaa.uitest.extra", true, true));
        assert!(!identifier_ok_for("", true, true));
        assert!(identifier_ok_for("com.bugsquad.mezkaa.demo", false, true));
        assert!(!identifier_ok_for("com.bugsquad.mezkaa", false, true));
        assert!(!identifier_ok_for("com.bugsquad.mezkaa.uitest", false, true));
        assert!(!identifier_ok_for("com.bugsquad.mezkaa.demo.x", false, true));
        assert!(!identifier_ok_for("", false, true));
        assert!(identifier_ok_for("com.bugsquad.mezkaa", false, false));
    }

    /// Each build keeps its own keychain service, so neither copy reads the real app's secrets.
    #[test]
    fn keyring_name_for_each_build() {
        assert_eq!(keyring_for(true, true), "com.bugsquad.mezkaa.uitest");
        assert_eq!(keyring_for(false, true), "com.bugsquad.mezkaa.demo");
        assert_eq!(keyring_for(false, true), DEMO_KEYRING_SERVICE);
        assert_eq!(DEMO_KEYRING_SERVICE, "com.bugsquad.mezkaa.demo");
        assert_eq!(keyring_for(false, false), "com.bugsquad.mezkaa");
        assert_eq!(KEYRING_SERVICE, keyring_for(cfg!(feature = "uitest"), cfg!(feature = "webdriver")));
    }

    /// The driver compiles only in a debug build, whichever copy carries it.
    #[test]
    fn the_driver_feature_is_debug_only() {
        let src = include_str!("uitest.rs");
        assert!(
            src.contains("#[cfg(all(feature = \"webdriver\", not(debug_assertions)))]\ncompile_error!("),
            "the webdriver feature is fenced to debug builds"
        );
    }

    /// The test copy turns the driver on through `webdriver`, so it keeps the
    /// driver's fences; the driver itself is the only thing `webdriver` adds.
    #[test]
    fn the_features_are_split_as_designed() {
        let toml = include_str!("../Cargo.toml");
        assert!(toml.contains("\nwebdriver = [\"dep:tauri-plugin-webdriver\"]\n"), "webdriver carries the driver");
        assert!(toml.contains("\nuitest = [\"webdriver\"]\n"), "uitest implies webdriver");
        if cfg!(feature = "uitest") {
            assert!(cfg!(feature = "webdriver"));
        }
    }

    /// The test copy's refusals and seeds read `uitest` only: a demo build
    /// (`webdriver` alone) refuses nothing and seeds nothing.
    #[test]
    fn refusals_stay_on_the_uitest_feature() {
        let src = include_str!("uitest.rs");
        for name in [
            "refuse_run",
            "refuse_install",
            "refuse_github",
            "refuse_telegram",
            "telegram_allowed",
            "idea_folder",
            "seeded_comments",
            "seeded_roadmap",
            "seeded_design_servers",
        ] {
            let body = body_of(src, name);
            let body = &body[..body.find("\n}\n").expect("the fn's end")];
            assert!(body.contains("feature = \"uitest\""), "fn {name} reads uitest");
            assert!(!body.contains("webdriver"), "fn {name} reads webdriver");
        }
    }

    /// The updater's "test build" is this build's driver flag (`uitest` implies `webdriver`).
    #[test]
    fn has_driver_follows_the_webdriver_feature() {
        assert_eq!(has_driver(), cfg!(feature = "webdriver"));
        assert!(include_str!("updater.rs").contains("crate::uitest::has_driver(),"));
    }

    /// `webdriver` gates only the driver and its identifier check: in `lib.rs`
    /// the two lines of `run()`, in no other source file but this one.
    #[test]
    fn webdriver_gates_only_the_driver() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if !name.ends_with(".rs") || name == "uitest.rs" {
                continue;
            }
            let src = std::fs::read_to_string(&path).unwrap();
            let want = if name == "lib.rs" { 2 } else { 0 };
            assert_eq!(src.matches("feature = \"webdriver\"").count(), want, "{name}");
        }
    }

    /// The test copy makes a project from an idea only under its own app data;
    /// a normal build has no such folder and uses the user's pick.
    #[test]
    fn the_idea_folder_exists_only_in_the_test_copy() {
        let data = PathBuf::from("/data");
        assert_eq!(idea_folder(&data), cfg!(feature = "uitest").then(|| data.join("uitest-idea")));
    }

    /// Spec §12: the save card's folder buttons use the test copy's folder
    /// instead of the native picker, so the chat's idea view carries it, and
    /// only in the test copy. `idea_get` and every idea event take it from
    /// `idea_folder_shown`.
    #[test]
    fn the_idea_view_carries_the_test_folder_only_in_the_test_copy() {
        let data = PathBuf::from("/data");
        let shown = idea_folder_shown(&data);
        assert_eq!(shown, cfg!(feature = "uitest").then(|| "/data/uitest-idea".to_string()));
        let s = crate::chat_store::IdeaSession {
            chat_id: 1,
            started_at: 1,
            ended_at: None,
            state: Default::default(),
            brief: None,
            brief_after: None,
            group_id: None,
            paused_at: None,
        };
        assert_eq!(crate::idea_project::view(&s, false, shown.clone()).test_folder, shown);
        let lib = include_str!("lib.rs");
        assert!(body_of(lib, "idea_get").contains("crate::uitest::idea_folder_shown("));
        let turn = include_str!("chat_turn.rs");
        assert!(body_of(turn, "test_folder").contains("crate::uitest::idea_folder_shown("));
    }

    /// `idea_save` takes the test copy's folder before it reads the pick.
    #[test]
    fn idea_save_uses_the_test_folder_in_the_test_copy() {
        let lib = include_str!("lib.rs");
        let body = body_of(lib, "idea_save");
        let at = |s: &str| body.find(s).unwrap_or_else(|| panic!("idea_save lacks {s}"));
        assert!(at("crate::uitest::idea_folder(") < at("idea_project::pick_from("));
    }

    fn seeded_root(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mezkaa_uitest_seed_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join(".mezkaa")).unwrap();
        std::fs::write(d.join(SEED_FILE), "{\"https://github.com/o/r/pull/1\": {}}").unwrap();
        d
    }

    #[cfg(feature = "uitest")]
    #[test]
    fn a_test_build_reads_seeded_comments_and_never_gh() {
        let d = seeded_root("test_build");
        assert_eq!(seeded_comments(&d).as_deref(), Some("{\"https://github.com/o/r/pull/1\": {}}"));
        assert_eq!(seeded_comments(&d.join("no-such-root")), None);
        assert!(refuse_github().is_err());
        std::fs::remove_dir_all(&d).unwrap();
        // The app's deps hand the seed to the check and no `gh` at all.
        let lib = include_str!("lib.rs");
        let at = lib.find("fn gh(&self) -> Option<&dyn delivery::Gh> {").unwrap();
        assert!(lib[at..at + 200].contains("uitest::refuse_github().is_err()"));
        let at = lib.find("fn seeded(&self, root: &Path) -> Option<String> {").unwrap();
        assert!(lib[at..at + 150].contains("uitest::seeded_comments(root)"));
    }

    #[cfg(not(feature = "uitest"))]
    #[test]
    fn a_normal_build_never_reads_the_seed_file() {
        let d = seeded_root("normal_build");
        assert!(d.join(SEED_FILE).is_file());
        assert_eq!(seeded_comments(&d), None, "a file of that name in a project is never opened");
        std::fs::remove_dir_all(&d).unwrap();
        let lib = include_str!("lib.rs");
        let at = lib.find("fn seeded(&self, root: &Path) -> Option<String> {").unwrap();
        assert!(lib[at..at + 150].contains("uitest::seeded_comments(root)"));
    }

    #[cfg(not(feature = "webdriver"))]
    #[test]
    fn a_normal_build_keeps_the_real_keychain_name_and_runs() {
        assert_eq!(KEYRING_SERVICE, "com.bugsquad.mezkaa");
        assert_eq!(refuse_run(), Ok(()));
    }

    /// The demo copy (`webdriver` alone) has its own keychain name and refuses
    /// nothing the test copy refuses.
    #[cfg(all(feature = "webdriver", not(feature = "uitest")))]
    #[test]
    fn a_demo_build_has_its_own_keychain_name_and_refuses_nothing() {
        assert_eq!(KEYRING_SERVICE, "com.bugsquad.mezkaa.demo");
        assert_eq!(refuse_run(), Ok(()));
        assert_eq!(refuse_install(), Ok(()));
        assert_eq!(refuse_github(), Ok(()));
        assert_eq!(refuse_telegram(), Ok(()));
        assert!(telegram_allowed());
        assert_eq!(idea_folder(std::path::Path::new("/x")), None);
    }

    #[cfg(not(feature = "uitest"))]
    #[test]
    fn a_normal_build_installs_tools() {
        assert_eq!(refuse_install(), Ok(()));
    }

    #[cfg(not(feature = "uitest"))]
    #[test]
    fn a_normal_build_asks_github() {
        assert_eq!(refuse_github(), Ok(()));
    }

    #[cfg(feature = "uitest")]
    #[test]
    fn a_test_build_does_not_ask_github() {
        assert_eq!(refuse_github(), Err("GitHub is not asked in the UI test copy.".to_string()));
    }

    #[cfg(not(feature = "uitest"))]
    #[test]
    fn a_normal_build_talks_to_telegram() {
        assert_eq!(refuse_telegram(), Ok(()));
        assert!(telegram_allowed());
    }

    #[cfg(feature = "uitest")]
    #[test]
    fn a_test_build_never_talks_to_telegram() {
        assert_eq!(refuse_telegram(), Err("Telegram is switched off in the UI test copy.".to_string()));
        assert!(!telegram_allowed());
    }

    /// Every Telegram command refuses before it does anything else; the state
    /// command alone answers the "none" view there, so Settings still draws.
    #[test]
    fn every_telegram_command_refuses_first() {
        let lib = include_str!("lib.rs");
        for name in [
            "telegram_connect",
            "telegram_new_link",
            "telegram_disconnect",
            "telegram_set_alerts",
            "telegram_test",
            "telegram_inert_check",
        ] {
            assert_eq!(first_statement(body_of(lib, name)), "crate::uitest::refuse_telegram()?;", "fn {name}");
        }
        let state = body_of(lib, "telegram_state");
        assert_eq!(first_statement(state), "if !crate::uitest::telegram_allowed() {");
        let after = &state[state.find("telegram_allowed() {").unwrap() + "telegram_allowed() {".len()..];
        assert_eq!(first_statement(after), "return Ok(telegram_run::TgView::none());");
        // the threads never start in a test copy
        let start = body_of(include_str!("telegram_run.rs"), "start_at_launch");
        assert_eq!(first_statement(start), "if !crate::uitest::telegram_allowed() {");
    }

    #[cfg(feature = "uitest")]
    #[test]
    fn a_test_build_has_its_own_keychain_name_and_refuses_runs() {
        assert_eq!(KEYRING_SERVICE, "com.bugsquad.mezkaa.uitest");
        assert_eq!(refuse_run(), Err("Build runs are switched off in the UI test copy.".to_string()));
    }

    #[cfg(feature = "uitest")]
    #[test]
    fn a_test_build_refuses_to_install_tools() {
        assert_eq!(refuse_install(), Err("Installing tools is switched off in the UI test copy.".to_string()));
    }

    /// The fixture covers the Board: six states plus one parked story.
    #[test]
    fn the_fixture_stories_cover_every_board_state_and_one_is_parked() {
        use crate::board::State;
        let dir = fixture_dir().join(".mezkaa").join("stories");
        let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()))
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "md"))
            .collect();
        files.sort();
        assert_eq!(files.len(), 7, "exactly seven stories: {files:?}");
        let mut ids = std::collections::HashSet::new();
        let mut states = Vec::new();
        let mut parked = Vec::new();
        for f in &files {
            let text = std::fs::read_to_string(f).unwrap();
            let s = crate::stories::parse_story_str(&text).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
            assert!(ids.insert(s.frontmatter.id.clone()), "duplicate id {}", s.frontmatter.id);
            match crate::board::state_of_status(s.frontmatter.status.as_deref()) {
                Some(state) => states.push(state),
                None => parked.push(s),
            }
        }
        let want: std::collections::HashSet<String> = (1..=7).map(|n| format!("UIT-{n}")).collect();
        assert_eq!(ids, want);
        assert_eq!(states.len(), 6);
        for state in State::ALL {
            assert_eq!(states.iter().filter(|s| **s == state).count(), 1, "{state:?} exactly once");
        }
        assert_eq!(parked.len(), 1, "exactly one parked story");
        let p = &parked[0];
        assert_eq!(p.frontmatter.status.as_deref(), Some("needs_human"));
        assert!(p.frontmatter.parked_reason.as_deref().is_some_and(|r| !r.trim().is_empty()));
    }

    #[test]
    fn the_fixture_config_loads() {
        let cfg = crate::config::load(&fixture_dir()).expect("fixture config loads");
        assert_eq!(cfg.name, "uitest-project");
    }

    // ---- the seeded roadmap (Part 3, plan A, Task 13) ----

    fn roadmap_fixture(state: &str) -> String {
        let p = fixture_dir().join(format!("roadmap-{state}.json"));
        std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
    }

    fn store_dir(name: &str) -> PathBuf {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let d = std::env::temp_dir().join(format!("mezkaa_uitest_roadmap_{name}_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    /// The fixture seeded through the helper's own path, and what the store then holds.
    fn seeded(state: &str) -> (PathBuf, crate::roadmap_features::Roadmap, crate::roadmap_store::Generation, Vec<crate::roadmap::ComponentStudy>) {
        use crate::roadmap_store as store;
        let dir = store_dir(state);
        apply_roadmap_seed(Some(&roadmap_fixture(state)), &dir).unwrap_or_else(|e| panic!("roadmap-{state}.json: {e}"));
        let r = store::load_roadmap(&dir).unwrap();
        let g = store::load_generation(&dir).unwrap();
        let s = store::load_studies(&dir).unwrap();
        (dir, r, g, s)
    }

    #[test]
    fn the_roadmap_fixture_shows_every_part_of_the_screen() {
        use crate::roadmap_features::{Decision, Evidence, Horizon, Note};
        let (dir, r, g, _) = seeded("roadmap");
        assert!(matches!(g.status, crate::roadmap_store::Status::Done));
        let f = &r.features;
        for d in [Decision::Undecided, Decision::Kept, Decision::Dropped] {
            assert!(f.iter().any(|x| x.decision == d), "a {d:?} feature");
        }
        for h in [Horizon::Now, Horizon::Next, Horizon::Later] {
            assert!(f.iter().any(|x| x.horizon == h), "a feature in {h:?}");
            assert!(f.iter().any(|x| x.horizon == h && x.decision == Decision::Kept), "a kept feature in {h:?}");
        }
        assert!(f.iter().any(|x| !x.objections.is_empty()), "an objection");
        assert!(f.iter().any(|x| x.fresh), "a fresh feature");
        assert!(f.iter().any(|x| x.by_user), "a hand-made feature");
        assert!(f.iter().any(|x| x.title.chars().count() >= 70 && x.title.chars().count() <= 80), "a long title");
        assert!(f.iter().any(|x| x.why.matches(". ").count() >= 3), "a long why");
        assert!(f.iter().any(|x| x.depends_on.len() > 0 && !x.related_tickets.is_empty()), "depends_on and tickets");
        let evidence = |m: fn(&Evidence) -> bool| f.iter().any(|x| x.evidence.iter().any(m));
        assert!(evidence(|e| matches!(e, Evidence::Path { .. })));
        assert!(evidence(|e| matches!(e, Evidence::Finding { .. })));
        assert!(evidence(|e| matches!(e, Evidence::Ticket { .. })));
        assert!(evidence(|e| matches!(e, Evidence::Understanding { .. })));
        assert!(evidence(|e| matches!(e, Evidence::Direction)));
        assert!(evidence(|e| matches!(e, Evidence::User)));
        assert!(evidence(|e| matches!(e, Evidence::Rival { .. })));
        assert!(!r.left_out.is_empty(), "a left-out entry");
        assert_eq!(r.unused.len(), 3, "three unused findings");
        assert_eq!(r.unused_points.len(), 2, "two unused rival points");
        assert!(r.notes.iter().any(|n| matches!(n, Note::NotChallenged { .. })));
        assert!(r.notes.iter().any(|n| matches!(n, Note::LensFailed { .. })));
        assert!(r.notes.iter().any(|n| matches!(n, Note::FindingsLeftOut { .. })));
        assert!(r.notes.iter().any(|n| matches!(n, Note::PointsLeftOut { count: 2 })));
        let u = r.understanding.as_ref().expect("an understanding");
        assert!(!u.today.is_empty() && !u.missing.is_empty() && !u.limits.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_understanding_fixture_stops_at_the_first_stop_with_all_six_parts() {
        use crate::roadmap_store::{RowState, Status};
        let (dir, r, g, s) = seeded("understanding");
        assert!(matches!(g.status, Status::WaitsUnderstanding));
        assert!(g.rows.iter().any(|x| matches!(x.state, RowState::Done { .. })));
        assert!(r.features.is_empty(), "no feature yet");
        assert!(!s.is_empty(), "the studies are there");
        let u = r.understanding.expect("an understanding");
        assert!(!u.product.text.is_empty() && !u.users.text.is_empty());
        for list in [&u.today, &u.missing, &u.limits] {
            assert!(list.len() >= 2, "several lines per list");
        }
        let all = || u.today.iter().chain(&u.missing).chain(&u.limits);
        assert!(all().any(|l| l.yours), "a line of the user's");
        assert!(all().any(|l| l.fresh), "a fresh line");
        assert!(u.missing.iter().any(|l| !l.why.is_empty() && !l.basis.is_empty()), "a missing line with why and basis");
        assert_eq!(u.questions.len(), 2);
        assert!(u.questions.iter().any(|q| !q.answer.is_empty()), "an answered question");
        assert!(u.questions.iter().any(|q| q.answer.is_empty() && !q.assumed.is_empty()), "an open one with its assumption");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_stopped_and_running_fixtures_have_rows_in_all_three_stages() {
        use crate::roadmap_store::{RowState, Stage, Status};
        for state in ["stopped", "running"] {
            let (dir, _, g, _) = seeded(state);
            for stage in [Stage::Study, Stage::Understanding, Stage::Features] {
                assert!(g.rows.iter().any(|r| r.stage == stage), "{state}: a row in {stage:?}");
            }
            let has = |m: fn(&RowState) -> bool| g.rows.iter().any(|r| m(&r.state));
            assert!(has(|s| matches!(s, RowState::Waiting)), "{state}: waiting");
            assert!(has(|s| matches!(s, RowState::Done { .. })), "{state}: done");
            if state == "stopped" {
                assert!(matches!(g.status, Status::Stopped { by_user: false, .. }));
                assert!(has(|s| matches!(s, RowState::Reused)) && has(|s| matches!(s, RowState::Failed { .. })));
                assert!(g.rows.iter().any(|r| r.stage == Stage::Understanding && matches!(r.state, RowState::Done { .. })));
                assert!(g.rows.iter().any(|r| r.stage == Stage::Features && matches!(r.state, RowState::Failed { .. })));
            } else {
                assert!(matches!(g.status, Status::Running));
                assert_eq!(g.rows.iter().filter(|r| matches!(r.state, RowState::Running)).count(), 3);
                assert!(has(|s| matches!(s, RowState::Reused)) && has(|s| matches!(s, RowState::Failed { .. })));
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn the_tickets_fixture_has_drafts_in_every_shape_and_nothing_on_the_board() {
        use crate::roadmap_features::Decision;
        let (dir, r, g, _) = seeded("tickets");
        assert!(matches!(g.status, crate::roadmap_store::Status::Done));
        let f = &r.features;
        assert!(f.iter().any(|x| x.tickets.iter().any(|t| t.large)), "a Large draft");
        assert!(f.iter().any(|x| x.tickets_unchallenged && !x.tickets.is_empty()), "unchallenged drafts");
        assert!(f.iter().any(|x| !x.tickets_note.is_empty() && !x.tickets_left_out.is_empty()), "a note and a left-out draft");
        assert!(f.iter().any(|x| !x.tickets_failed.is_empty() && x.tickets.is_empty()), "a failed feature");
        assert!(f.iter().any(|x| x.decision == Decision::Kept && x.tickets.is_empty() && x.tickets_failed.is_empty()), "kept, no drafts");
        assert!(f.iter().all(|x| x.placed.is_empty()), "nothing on the Board");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_on_board_fixture_places_tickets_on_existing_stories_and_one_removed() {
        let (dir, r, _, _) = seeded("on-board");
        let ids: Vec<&str> = r.features.iter().flat_map(|x| x.placed.iter().map(|p| p.id.as_str())).collect();
        assert_eq!(ids, ["UIT-2", "UIT-3", "UIT-9"]);
        let stories = fixture_dir().join(".mezkaa").join("stories");
        assert!(stories.join("UIT-2.md").exists() && stories.join("UIT-3.md").exists());
        assert!(!stories.join("UIT-9.md").exists(), "UIT-9 is not on the Board");
        assert!(r.features.iter().any(|x| !x.tickets.is_empty() && x.placed.is_empty()), "drafts waiting");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_stopped_fixture_has_an_understanding_and_no_features() {
        let (dir, r, _, _) = seeded("stopped");
        assert!(r.understanding.is_some());
        assert!(r.features.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_broken_fixture_does_not_parse_and_shows_as_a_store_error() {
        let text = roadmap_fixture("broken");
        assert!(serde_json::from_str::<serde_json::Value>(&text).is_err(), "not JSON");
        let dir = store_dir("broken");
        apply_roadmap_seed(Some(&text), &dir).unwrap();
        assert!(crate::roadmap_store::load_roadmap(&dir).is_err(), "the store's roadmap cannot be read");
        assert_eq!(std::fs::read_to_string(dir.join("roadmap.json")).unwrap(), text, "written as it is");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_seed_is_loaded_when_its_text_changed_and_not_otherwise() {
        use crate::roadmap_features::Decision;
        use crate::roadmap_store as store;
        let (dir, r, _, _) = seeded("roadmap");
        let first = r.features.iter().find(|f| f.decision == Decision::Undecided).unwrap().id.clone();
        let text = roadmap_fixture("roadmap");
        // The user keeps a feature; the same seed text again leaves that as it is.
        let mut edited = r.clone();
        crate::roadmap_features::decide(&mut edited, &first, Decision::Kept).unwrap();
        store::save_roadmap(&dir, &edited).unwrap();
        apply_roadmap_seed(Some(&text), &dir).unwrap();
        assert_eq!(store::load_roadmap(&dir).unwrap(), edited);
        // Another seed replaces what is there.
        apply_roadmap_seed(Some(&roadmap_fixture("understanding")), &dir).unwrap();
        assert!(store::load_roadmap(&dir).unwrap().features.is_empty());
        assert!(matches!(store::load_generation(&dir).unwrap().status, store::Status::WaitsUnderstanding));
        // And the roadmap again, as the fixture says it.
        apply_roadmap_seed(Some(&text), &dir).unwrap();
        assert_eq!(store::load_roadmap(&dir).unwrap(), r);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_removed_seed_empties_the_store_it_filled_and_only_that() {
        let (dir, _, _, _) = seeded("roadmap");
        apply_roadmap_seed(None, &dir).unwrap();
        for name in ["roadmap.json", "generation.json", "studies.json", "seed.loaded"] {
            assert!(!dir.join(name).exists(), "{name} is gone");
        }
        // A store that no seed filled is never touched.
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("roadmap.json"), "{}").unwrap();
        apply_roadmap_seed(None, &dir).unwrap();
        assert!(dir.join("roadmap.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The test copy with no seed never clears a real roadmap: a folder without `seed.loaded`
    /// (the project's own `.mezkaa/roadmap/`) keeps its files.
    #[test]
    fn seed_clear_leaves_a_folder_without_marker() {
        let dir = store_dir("unseeded");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("roadmap.json"), "{\"features\":[]}").unwrap();
        std::fs::write(dir.join("generation.json"), "{}").unwrap();
        apply_roadmap_seed(None, &dir).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("roadmap.json")).unwrap(), "{\"features\":[]}");
        assert!(dir.join("generation.json").exists());
        assert!(!dir.join(ROADMAP_SEED_LOADED).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The helper is in the test build only and every roadmap command but the two that
    /// refuse first calls it first; `lib.rs` never names the seed file itself.
    #[test]
    fn every_roadmap_command_that_does_not_refuse_loads_the_seed_first() {
        let lib = include_str!("lib.rs");
        for name in ["roadmap_get", "roadmap_stop", "roadmap_start_over"] {
            assert_eq!(first_statement(body_of(lib, name)), "roadmap_seed(&app, group_id);", "fn {name}");
        }
        assert_eq!(first_statement(body_of(lib, "roadmap_edit")), "roadmap_seed(app, group_id);");
        for name in ["roadmap_edit_understanding", "roadmap_decide", "roadmap_edit_feature", "roadmap_add_feature", "roadmap_add_from_finding"] {
            assert!(body_of(lib, name).contains("roadmap_edit(&app, group_id,"), "fn {name} goes through roadmap_edit");
        }
        assert!(lib.contains("#[cfg(feature = \"uitest\")]\nfn roadmap_seed("));
        assert!(lib.contains("#[cfg(not(feature = \"uitest\"))]\nfn roadmap_seed("));
        assert!(!lib.contains("uitest-roadmap"), "the file's name is spelled in uitest.rs only");
    }

    #[cfg(not(feature = "uitest"))]
    #[test]
    fn a_normal_build_never_reads_the_roadmap_seed() {
        let d = seeded_root("roadmap_normal");
        std::fs::write(d.join(ROADMAP_SEED_FILE), "{}").unwrap();
        assert_eq!(seeded_roadmap(&d), None);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(feature = "uitest")]
    #[test]
    fn a_test_build_reads_the_roadmap_seed_of_a_component() {
        let d = seeded_root("roadmap_test_build");
        assert_eq!(seeded_roadmap(&d), None);
        std::fs::write(d.join(ROADMAP_SEED_FILE), "{}").unwrap();
        assert_eq!(seeded_roadmap(&d).as_deref(), Some("{}"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    fn design_db() -> rusqlite::Connection {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::migrate(&c).unwrap();
        c
    }

    /// Fix wave item 4 (ruling R6): the seeded design servers, as `/verify-ui` checks them.
    #[test]
    fn the_design_servers_seed_has_the_fixed_ticks() {
        use crate::design_servers::is_design;
        let s = design_servers_seed();
        assert_eq!(s["claude"].listed, ["claude.ai Figma", "github"]);
        assert_eq!(s["claude"].now, s["claude"].listed, "every seeded name shows as listed now");
        assert!(is_design(&s, "claude", "claude.ai Figma"));
        assert!(!is_design(&s, "claude", "github"));
        assert_eq!(s["claude"].unticked, ["github"]);
        assert_eq!(s["codex"].listed, ["penpot-mcp"]);
        assert!(is_design(&s, "codex", "penpot-mcp"));
        assert!(s.values().all(|e| e.error.is_none()));
    }

    /// The seed is written only when nothing is stored, so the user's ticks in the test copy stay;
    /// `None` (a normal build) writes nothing.
    #[test]
    fn the_design_servers_seed_fills_only_an_empty_store() {
        use crate::design_servers as ds;
        let c = design_db();
        apply_design_servers_seed(None, &c).unwrap();
        assert!(crate::db::get_app_state(&c, ds::KEY).unwrap().is_none(), "no seed, nothing written");
        apply_design_servers_seed(Some(&design_servers_seed()), &c).unwrap();
        assert_eq!(ds::load(&c), design_servers_seed());
        let mut s = ds::load(&c);
        ds::set_tick(&mut s, "claude", "github", true);
        ds::save(&c, &s).unwrap();
        apply_design_servers_seed(Some(&design_servers_seed()), &c).unwrap();
        assert!(ds::is_design(&ds::load(&c), "claude", "github"), "the user's tick stays");
    }

    #[cfg(not(feature = "uitest"))]
    #[test]
    fn a_normal_build_seeds_no_design_servers() {
        assert_eq!(seeded_design_servers(), None);
    }

    #[cfg(feature = "uitest")]
    #[test]
    fn a_test_build_seeds_the_design_servers() {
        assert_eq!(seeded_design_servers(), Some(design_servers_seed()));
    }

    /// The Settings box's reads seed first, behind the feature; the refresh keeps refusing first.
    #[test]
    fn the_design_servers_seed_is_applied_by_the_settings_reads_in_the_test_build_only() {
        let lib = include_str!("lib.rs");
        for name in ["design_servers_get", "design_servers_set_tick"] {
            let b = body_of(lib, name);
            let at = |w: &str| b.find(w).unwrap_or_else(|| panic!("{w} in fn {name}"));
            assert!(at("design_servers_seed(&conn);") < at("design_servers::load(&conn)"), "fn {name}");
        }
        assert_eq!(first_statement(body_of(lib, "design_servers_refresh")), "crate::uitest::refuse_run()?;");
        let seed = lib.find("#[cfg(feature = \"uitest\")]\nfn design_servers_seed(").expect("test build helper");
        assert!(lib[seed..seed + 400].contains("uitest::seeded_design_servers()"));
        let normal = lib.find("#[cfg(not(feature = \"uitest\"))]\nfn design_servers_seed(").expect("normal build helper");
        assert!(lib[normal..].starts_with("#[cfg(not(feature = \"uitest\"))]\nfn design_servers_seed(_conn: &Connection) {}"));
    }

    /// Spec §6.6 guard 3: the keychain name lives here only; `secrets.rs` and
    /// `trello.rs` read it and never spell the service themselves.
    #[test]
    fn the_keychain_name_is_spelled_only_here() {
        for (file, src) in [("secrets.rs", include_str!("secrets.rs")), ("trello.rs", include_str!("trello.rs"))] {
            assert!(!src.contains("\"com.bugsquad.mezkaa"), "{file} spells the keychain service");
            assert!(src.contains("crate::uitest::KEYRING_SERVICE"), "{file} must read crate::uitest::KEYRING_SERVICE");
        }
    }

    /// The text of `fn <name>(` in `src` from just after the brace that ends
    /// its signature line (a signature never holds `{` then a line break).
    fn body_of<'a>(src: &'a str, name: &str) -> &'a str {
        let at = src.find(&format!("fn {name}(")).unwrap_or_else(|| panic!("fn {name} not found"));
        let rest = &src[at..];
        &rest[rest.find("{\n").expect("a body") + 2..]
    }

    fn first_statement(body: &str) -> &str {
        body.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with("//")).unwrap_or("")
    }

    /// While an update installs, every entry that asks `refuse_run` is refused
    /// first, in every build (ruling R2: a source test, since no test closes the
    /// app's gate). `every_engine_run_entry_refuses_first` pins who asks it.
    #[test]
    fn refuse_run_refuses_while_updating() {
        let body = body_of(include_str!("uitest.rs"), "refuse_run");
        assert_eq!(first_statement(body), "crate::update_gate::refuse()?;");
        let gate = crate::update_gate::Gate::new();
        let closed = gate.close(crate::update_gate::Activity::default, std::time::Duration::ZERO).unwrap();
        assert_eq!(gate.refuse(), Err(crate::update_gate::UPDATING_REFUSED.to_string()));
        drop(closed);
    }

    /// While an update installs, a tool install is refused first, in every build, the
    /// same way `refuse_run` is (ruling R2: a source test; no test closes the app's gate).
    #[test]
    fn refuse_install_refuses_while_updating() {
        let body = body_of(include_str!("uitest.rs"), "refuse_install");
        assert_eq!(first_statement(body), "crate::update_gate::refuse()?;");
        assert_eq!(first_statement(body_of(include_str!("lib.rs"), "install_tool")), "crate::uitest::refuse_install()?;");
    }

    /// The two entries that skip `refuse_run` while an update installs: the Trello import
    /// (it starts no engine without enhance, but writes tickets on a busy job the restart
    /// would cut) and the Settings sign-in test (it starts every engine's probe). Each asks
    /// the gate before anything else.
    #[test]
    fn the_import_and_the_sign_in_test_refuse_while_updating() {
        let trello = include_str!("trello.rs");
        assert_eq!(first_statement(body_of(trello, "trello_import")), "crate::update_gate::refuse()?;");
        let lib = include_str!("lib.rs");
        assert_eq!(first_statement(body_of(lib, "probe_engine_auth")), "crate::update_gate::refuse()?;");
    }

    /// `engine_models` spawns `agy models`, so the UI test copy answers an empty list first.
    #[test]
    fn engine_models_spawns_nothing_in_the_test_copy() {
        let body = body_of(include_str!("lib.rs"), "engine_models");
        assert_eq!(first_statement(body), "if cfg!(feature = \"uitest\") {");
        let guard = &body[..body.find("spawn_blocking").unwrap()];
        assert!(guard.contains("return Ok(Vec::new());"), "{guard}");
    }

    /// Spec §6.6 guard 4: every entry that starts an engine run (other than a
    /// chat turn and the Settings sign-in probe) refuses before it does
    /// anything else, so a `uitest` build changes nothing when it refuses.
    #[test]
    fn every_engine_run_entry_refuses_first() {
        let lib = include_str!("lib.rs");
        for name in [
            "start_orchestration",
            "start_orchestration_blocking",
            "play_run",
            "play_blocking",
            "answer_notice",
            "start_again",
            "phone_answer",
            "phone_start_again",
            "phone_retry_start",
            "start_agent_run",
            "init_component_brief",
            "qc_verify",
            "nav_prewarm",
            "roadmap_generate",
            "roadmap_continue",
            "roadmap_write_tickets",
            "roadmap_write_again",
            "design_servers_refresh",
            "agy_fence_check",
            "chat_web_lookup",
        ] {
            assert_eq!(first_statement(body_of(lib, name)), "crate::uitest::refuse_run()?;", "fn {name}");
        }
        // `AppSummary::run` shares its name with other impls' `run`: read inside its own impl.
        let summary = &lib[lib.find("impl pr_summary_run::SummaryDeps for AppSummary {").expect("AppSummary's impl")..];
        // Its refusal is a quit (rulings R9, R14): nothing is stored and the PR is not edited.
        assert_eq!(
            first_statement(body_of(summary, "run")),
            "crate::uitest::refuse_run().map_err(pr_summary_run::RunError::Quit)?;",
            "AppSummary::run"
        );
        // The Trello import runs an engine only when it enhances cards. The update gate
        // comes first (`the_import_and_the_sign_in_test_refuse_while_updating`).
        let trello = include_str!("trello.rs");
        let body = body_of(trello, "trello_import");
        let gate = "crate::update_gate::refuse()?;";
        assert_eq!(first_statement(body), gate);
        let body = &body[body.find(gate).unwrap() + gate.len()..];
        assert_eq!(first_statement(body), "if enhance {", "trello_import refuses an enhancing import first");
        let after = &body[body.find("if enhance {").unwrap() + "if enhance {".len()..];
        assert_eq!(first_statement(after), "crate::uitest::refuse_run()?;");
    }

    /// A UI test copy never installs software on the user's machine: the
    /// Preflight install refuses before it takes the one-install flag.
    #[test]
    fn the_tool_install_refuses_first() {
        assert_eq!(first_statement(body_of(include_str!("lib.rs"), "install_tool")), "crate::uitest::refuse_install()?;");
    }

    /// Spec §6.6 guard 2: the identifier check runs before the builder exists,
    /// so before any plugin registers (the driver starts its HTTP server in its
    /// own setup) and before the database opens. The driver is registered
    /// only under the feature, as the first plugin.
    #[test]
    fn the_identifier_check_runs_before_any_plugin_registers() {
        let lib = include_str!("lib.rs");
        let run = body_of(lib, "run");
        assert_eq!(lib.matches("generate_context!()").count(), 1, "exactly one generate_context!()");
        let context = run.find("let context = tauri::generate_context!();").expect("run() creates the context first");
        let check = run
            .find("uitest::identifier_ok(&context.config().identifier)")
            .expect("run() checks the context's identifier");
        let builder = run.find("tauri::Builder::default()").expect("run() makes the builder");
        let first_plugin = run.find(".plugin(").expect("run() registers plugins");
        let open = run.find("db::open(").expect("run() opens the database");
        assert!(context < check && check < builder, "the check comes after the context, before the builder");
        assert!(check < first_plugin && check < open, "the check comes before any plugin and the database");
        // Every build that carries the driver checks: the same gate guards both.
        assert!(
            run.contains("#[cfg(feature = \"webdriver\")]\n    if !uitest::identifier_ok(&context.config().identifier) {"),
            "the check is behind the driver's feature"
        );
        assert_eq!(run.matches("identifier_ok(").count(), 1, "one identifier check, not also in .setup");
        assert!(run.contains(".build(context)"), "the checked context is the one built");
        let plugin = run.find("tauri_plugin_webdriver::init()").expect("run() registers the driver");
        assert!(
            run.contains("#[cfg(feature = \"webdriver\")]\n    let builder = builder.plugin(tauri_plugin_webdriver::init());"),
            "the driver is behind its feature"
        );
        assert!(check < plugin, "the check comes before the driver registers");
        assert!(run[first_plugin..plugin].matches(".plugin(").count() == 1, "the driver is the first plugin");
    }
}
