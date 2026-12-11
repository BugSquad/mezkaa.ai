//! The global Limits: one set for every project and run (run time, time per
//! story, fix rounds per story, stories at once). They live in SQLite
//! `app_state` (`load`/`save`), never in a component's `config.toml`: a
//! session reads them once at Start and folds them into its `Caps`
//! (`orchestrator::caps_from`). A component's `[budgets]` and
//! `[orchestration] max_parallel` are parsed but ignored, and USD is never a
//! limit: it is recorded for the run summary only.

use crate::db;
use serde::{Deserialize, Serialize};

/// The global Limits. A zero `run_mins` or `story_mins` means "no limit";
/// `fix_rounds` and `at_once` must be at least 1 (`save` refuses 0). A field
/// missing from the stored JSON takes its default.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
#[serde(default)]
pub struct Limits {
    /// Minutes a run may take before it starts nothing new and stops (0 = off).
    pub run_mins: u32,
    /// Active engine minutes one story may use before it parks (0 = off).
    pub story_mins: u32,
    /// Fix rounds one story gets after a failed review.
    pub fix_rounds: u32,
    /// Stories worked on at once (the ceiling a plan can only lower).
    pub at_once: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self { run_mins: 120, story_mins: 120, fix_rounds: 6, at_once: 2 }
    }
}

pub const LIMITS_KEY: &str = "limits";

/// Every issue with `l`, at once: no fix rounds, or no story at a time.
pub fn validate(l: &Limits) -> Result<(), String> {
    let mut errs = Vec::new();
    if l.fix_rounds == 0 {
        errs.push("fix rounds per story must be at least 1");
    }
    if l.at_once == 0 {
        errs.push("stories at once must be at least 1");
    }
    if errs.is_empty() { Ok(()) } else { Err(errs.join("; ")) }
}

/// Load the global Limits from app_state: the defaults if never set. A
/// field the stored JSON lacks takes its default. A store that can't be read
/// or parsed gives the defaults too, with a note saying so: it never refuses
/// Start, and Settings can still show and save them.
pub fn load(conn: &rusqlite::Connection) -> (Limits, Option<String>) {
    let read = db::get_app_state(conn, LIMITS_KEY)
        .and_then(|json| json.map_or(Ok(Limits::default()), |j| serde_json::from_str(&j).map_err(|e| e.to_string())));
    match read {
        Ok(l) => (l, None),
        Err(e) => {
            let d = Limits::default();
            let note = format!(
                "The saved Limits could not be read ({e}), so this run uses the defaults: run time {} min, time per story {} min, {} fix rounds, {} at once. Save them again in Settings → Limits.",
                d.run_mins, d.story_mins, d.fix_rounds, d.at_once
            );
            (d, Some(note))
        }
    }
}

/// Validate then persist the global Limits as JSON in app_state.
pub fn save(conn: &rusqlite::Connection, l: &Limits) -> Result<(), String> {
    validate(l)?;
    let json = serde_json::to_string(l).map_err(|e| e.to_string())?;
    db::set_app_state(conn, LIMITS_KEY, &json)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_default_is_120_120_6_2() {
        assert_eq!(Limits::default(), Limits { run_mins: 120, story_mins: 120, fix_rounds: 6, at_once: 2 });
    }

    fn mem() -> rusqlite::Connection {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::migrate(&c).unwrap();
        c
    }

    #[test]
    fn a_missing_field_takes_its_default() {
        let c = mem();
        db::set_app_state(&c, LIMITS_KEY, r#"{"run_mins": 30, "at_once": 3}"#).unwrap();
        assert_eq!(load(&c), (Limits { run_mins: 30, story_mins: 120, fix_rounds: 6, at_once: 3 }, None));
        db::set_app_state(&c, LIMITS_KEY, "{}").unwrap();
        assert_eq!(load(&c), (Limits::default(), None));
    }

    #[test]
    fn garbage_gives_the_defaults_and_a_note() {
        let c = mem();
        db::set_app_state(&c, LIMITS_KEY, "not json {").unwrap();
        let (l, note) = load(&c);
        assert_eq!(l, Limits::default());
        let note = note.expect("a note");
        assert!(note.contains("120") && note.contains("Settings"), "{note}");
        // Saving repairs the store.
        save(&c, &Limits { at_once: 4, ..Limits::default() }).unwrap();
        assert_eq!(load(&c), (Limits { at_once: 4, ..Limits::default() }, None));
    }

    #[test]
    fn limits_round_trip_and_reject_zero_fix_rounds_and_at_once() {
        let c = mem();
        assert_eq!(load(&c).0, Limits::default(), "unset is the defaults");
        // Zero run time and time per story mean "no limit" and are kept.
        let target = Limits { run_mins: 0, story_mins: 0, fix_rounds: 3, at_once: 4 };
        save(&c, &target).unwrap();
        assert_eq!(load(&c).0, target);
        for (bad, says) in [
            (Limits { fix_rounds: 0, ..target }, "fix rounds"),
            (Limits { at_once: 0, ..target }, "stories at once"),
        ] {
            let err = save(&c, &bad).unwrap_err();
            assert!(err.contains(says), "{err}");
        }
        let err = save(&c, &Limits { fix_rounds: 0, at_once: 0, ..target }).unwrap_err();
        assert!(err.contains("fix rounds") && err.contains("stories at once"), "every issue at once: {err}");
        assert_eq!(load(&c).0, target, "a rejected save persists nothing");
        // What survives a restart is the stored JSON under the "limits" key.
        let json = crate::db::get_app_state(&c, LIMITS_KEY).unwrap().unwrap();
        assert_eq!(serde_json::from_str::<Limits>(&json).unwrap(), target);
    }
}
