//! The answers to a parked ticket: the kinds of answer, what a notice offers,
//! whether an answer is accepted, and the per-ticket record an accepted answer
//! is written to (`<root>/.mezkaa/answers/<story>.json`).
//!
//! Everything here is pure or a plain file read/write. Who calls it:
//! `answer_run` (accepting, carrying out and taking a record), `notices`
//! and the Telegram alert (`offered`, `label`).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::timeline::Notification;

/// The longest note an answer may carry, in characters.
pub const NOTE_MAX: usize = 2000;

/// What a park offers besides "Try again", decided by the run when it parks.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Offer {
    pub allow_path: Option<String>,
    pub engines: Vec<String>,
    pub waits_for: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "engine", rename_all = "snake_case")]
pub enum Kind {
    Retry,
    Allow,
    Engine(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    App,
    Telegram,
}

/// The answer as stored on its notice.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Answered {
    pub kind: Kind,
    pub note: Option<String>,
    pub from: Source,
    pub ts_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Waiting,
    InForce,
}

/// The per-ticket record of an accepted answer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    pub story: String,
    pub notice_id: String,
    pub kind: Kind,
    pub note: Option<String>,
    pub allow_path: Option<String>,
    pub from: Source,
    pub ts_ms: u64,
    pub state: State,
    /// The tickets that went back with this one when the answer was first
    /// carried out (set Ready for its Start), so every later carrying-out
    /// starts them too. Empty on a record written before it existed.
    #[serde(default)]
    pub with: Vec<String>,
}

#[derive(Debug, PartialEq)]
pub enum Refused {
    MovedOn,
    NotOffered,
    NoteTooLong,
    WaitsFor(Vec<String>),
}

/// The kinds a notice offers, in button order: Retry, Allow, Engine(..).
/// Empty unless it is a parked ticket's notice (`timeline::notice_kind`), and
/// empty when it waits for others or is answered.
pub fn offered(n: &Notification) -> Vec<Kind> {
    if crate::timeline::notice_kind(n) != "parked" || !n.waits_for.is_empty() || n.answered.is_some() {
        return Vec::new();
    }
    let mut v = vec![Kind::Retry];
    if n.allow_path.is_some() {
        v.push(Kind::Allow);
    }
    // A stored notice may still offer Gemini CLI, which is gone: read as not offered.
    v.extend(n.engines.iter().filter(|e| e.as_str() != "gemini").map(|e| Kind::Engine(e.clone())));
    v
}

/// The pure half of acceptance. `status` is the story file's status now; `latest` the latest parked notice of the story.
pub fn accept(
    status: Option<&str>,
    latest: Option<&Notification>,
    notice_id: &str,
    kind: Kind,
    note: Option<&str>,
    from: Source,
    now_ms: u64,
) -> Result<Answer, Refused> {
    if status.map(|s| s.trim().to_lowercase()).as_deref() != Some("needs_human") {
        return Err(Refused::MovedOn);
    }
    let n = match latest {
        Some(n) if n.id == notice_id && n.answered.is_none() => n,
        _ => return Err(Refused::MovedOn),
    };
    if !n.waits_for.is_empty() {
        return Err(Refused::WaitsFor(n.waits_for.clone()));
    }
    if !offered(n).contains(&kind) {
        return Err(Refused::NotOffered);
    }
    if note.is_some_and(|t| t.chars().count() > NOTE_MAX) {
        return Err(Refused::NoteTooLong);
    }
    let note = note.filter(|t| !t.trim().is_empty()).map(String::from);
    let allow_path = if kind == Kind::Allow { n.allow_path.clone() } else { None };
    Ok(Answer {
        story: n.story.clone(),
        notice_id: n.id.clone(),
        kind,
        note,
        allow_path,
        from,
        ts_ms: now_ms,
        state: State::Waiting,
        with: Vec::new(),
    })
}

fn dir(root: &Path) -> PathBuf {
    root.join(".mezkaa").join("answers")
}

fn id_ok(story: &str) -> bool {
    !story.is_empty() && !story.contains(['/', '\\']) && !story.contains("..")
}

fn path(root: &Path, story: &str) -> Option<PathBuf> {
    id_ok(story).then(|| dir(root).join(format!("{story}.json")))
}

/// `<root>/.mezkaa/answers/<story>.json`: write (replaces), read, remove, and every record under root.
pub fn store(root: &Path, a: &Answer) -> Result<(), String> {
    let p = path(root, &a.story).ok_or_else(|| "the ticket id cannot name a file".to_string())?;
    let d = dir(root);
    std::fs::create_dir_all(&d).map_err(|e| format!("cannot create {}: {e}", d.display()))?;
    crate::git::exclude_locally(root, ".mezkaa/answers/");
    let text = serde_json::to_string(a).map_err(|e| e.to_string())?;
    // Beside the record, then renamed over it: a kill mid-write keeps the old one.
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, text).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &p).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("cannot write {}: {e}", p.display())
    })
}

pub fn load(root: &Path, story: &str) -> Option<Answer> {
    let text = std::fs::read_to_string(path(root, story)?).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn remove(root: &Path, story: &str) {
    if let Some(p) = path(root, story) {
        let _ = std::fs::remove_file(p);
    }
}

/// Every record under `root`, sorted by `ts_ms`.
pub fn all(root: &Path) -> Vec<Answer> {
    let Ok(rd) = std::fs::read_dir(dir(root)) else { return Vec::new() };
    let mut v: Vec<Answer> = rd
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| serde_json::from_str(&std::fs::read_to_string(e.path()).ok()?).ok())
        .collect();
    v.sort_by_key(|a| a.ts_ms);
    v
}

/// Marks a Waiting record InForce and returns it. `None` = there is none or it was taken already
/// (the "taken once" step; callers hold `answer_run::TAKE`).
pub fn take(root: &Path, story: &str) -> Option<Answer> {
    let mut a = load(root, story)?;
    if a.state != State::Waiting {
        return None;
    }
    a.state = State::InForce;
    store(root, &a).ok()?;
    Some(a)
}

/// Puts an InForce record back to Waiting (a Start that took it was refused).
/// true = this call did it. Callers hold the lock `answer_run` takes records under.
pub fn untake(root: &Path, story: &str) -> bool {
    let Some(mut a) = load(root, story) else { return false };
    if a.state != State::InForce {
        return false;
    }
    a.state = State::Waiting;
    store(root, &a).is_ok()
}

pub fn label(k: &Kind, note: bool) -> String {
    match k {
        Kind::Retry if note => "Try again with a note".into(),
        Kind::Retry => "Try again".into(),
        Kind::Allow => "Allow once".into(),
        Kind::Engine(e) => {
            let known = crate::roles::engine_label(e);
            let name: String = if known != e.as_str() {
                known.to_string()
            } else {
                let mut c = e.chars();
                c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
            };
            format!("Use {name} instead")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notice(extra: serde_json::Value) -> Notification {
        let mut base = serde_json::json!({"id": "n1", "ts_ms": 0, "story": "S1", "title": "t", "reason": "r",
            "tried": [], "options": [], "read": false, "kind": "parked"});
        for (k, v) in extra.as_object().unwrap() {
            base[k] = v.clone();
        }
        serde_json::from_value(base).unwrap()
    }

    fn full() -> Notification {
        notice(serde_json::json!({"allow_path": "/p/x", "engines": ["codex", "agy"]}))
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mezkaa_ans_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn acc(latest: &Notification, kind: Kind, note: Option<&str>) -> Result<Answer, Refused> {
        accept(Some("needs_human"), Some(latest), "n1", kind, note, Source::App, 5)
    }

    #[test]
    fn a_notice_offers_retry_then_allow_then_engines() {
        assert_eq!(
            offered(&full()),
            vec![Kind::Retry, Kind::Allow, Kind::Engine("codex".into()), Kind::Engine("agy".into())]
        );
    }

    #[test]
    fn a_gemini_offer_in_a_stored_notice_is_dropped() {
        let n = notice(serde_json::json!({"engines": ["gemini", "codex"]}));
        assert_eq!(offered(&n), vec![Kind::Retry, Kind::Engine("codex".into())]);
        assert_eq!(acc(&n, Kind::Engine("gemini".into()), None), Err(Refused::NotOffered));
    }

    #[test]
    fn a_notice_that_waits_offers_nothing() {
        let w = notice(serde_json::json!({"waits_for": ["S0"]}));
        assert!(offered(&w).is_empty());
        let mut a = full();
        a.answered = Some(Answered { kind: Kind::Retry, note: None, from: Source::App, ts_ms: 1 });
        assert!(offered(&a).is_empty());
    }

    /// Only a parked ticket's notice is answered: a stopped run, a ready PR
    /// and the rest offer nothing, also when unanswered and waiting for no one.
    #[test]
    fn a_notice_that_is_not_a_parked_ticket_offers_nothing() {
        for kind in ["run_stopped", "pr_ready", "pr_failed", "run_finished", "red_base", "machine_paused", "news"] {
            let n = notice(serde_json::json!({"kind": kind, "story": "", "allow_path": "/p/x", "engines": ["codex"]}));
            assert!(offered(&n).is_empty(), "{kind}");
            assert_eq!(
                accept(Some("needs_human"), Some(&n), "n1", Kind::Retry, None, Source::App, 1),
                Err(Refused::NotOffered),
                "{kind}"
            );
        }
        // An old line with no kind is read by its title: a stopped run's offers nothing.
        let old: Notification = serde_json::from_str(
            r#"{"id":"1","ts_ms":0,"story":"","title":"Mezkaa stopped: time limit reached","reason":"r","tried":[],"options":[],"read":false}"#,
        )
        .unwrap();
        assert!(offered(&old).is_empty());
    }

    #[test]
    fn an_old_notice_offers_retry_only() {
        let n: Notification = serde_json::from_str(
            r#"{"id":"1","ts_ms":0,"story":"S1","title":"t","reason":"r","tried":[],"options":[],"read":false}"#,
        )
        .unwrap();
        assert_eq!(offered(&n), vec![Kind::Retry]);
    }

    #[test]
    fn accept_refuses_a_ticket_that_moved_on() {
        let n = full();
        assert_eq!(accept(Some("ready"), Some(&n), "n1", Kind::Retry, None, Source::App, 1), Err(Refused::MovedOn));
        assert_eq!(accept(None, Some(&n), "n1", Kind::Retry, None, Source::App, 1), Err(Refused::MovedOn));
        assert_eq!(
            accept(Some(" Needs_Human "), Some(&n), "other", Kind::Retry, None, Source::App, 1),
            Err(Refused::MovedOn)
        );
        assert_eq!(accept(Some("needs_human"), None, "n1", Kind::Retry, None, Source::App, 1), Err(Refused::MovedOn));
        let mut a = full();
        a.answered = Some(Answered { kind: Kind::Retry, note: None, from: Source::App, ts_ms: 1 });
        assert_eq!(acc(&a, Kind::Retry, None), Err(Refused::MovedOn));
        let w = notice(serde_json::json!({"waits_for": ["S0"]}));
        assert_eq!(acc(&w, Kind::Retry, None), Err(Refused::WaitsFor(vec!["S0".into()])));
    }

    #[test]
    fn accept_refuses_what_is_not_offered() {
        let n = notice(serde_json::json!({"engines": ["codex"]}));
        assert_eq!(acc(&n, Kind::Allow, None), Err(Refused::NotOffered));
        assert_eq!(acc(&n, Kind::Engine("agy".into()), None), Err(Refused::NotOffered));
        assert!(acc(&n, Kind::Engine("codex".into()), None).is_ok());
    }

    #[test]
    fn accept_takes_the_path_from_the_notice_not_the_caller() {
        let n = full();
        let a = acc(&n, Kind::Allow, None).unwrap();
        assert_eq!(a.allow_path.as_deref(), Some("/p/x"));
        assert_eq!(a.story, "S1");
        assert_eq!(a.notice_id, "n1");
        assert_eq!(a.state, State::Waiting);
        assert_eq!(acc(&n, Kind::Retry, None).unwrap().allow_path, None);
        assert_eq!(acc(&n, Kind::Engine("codex".into()), None).unwrap().allow_path, None);
    }

    #[test]
    fn a_note_over_2000_characters_is_refused_and_a_blank_one_dropped() {
        let n = full();
        let long = "é".repeat(NOTE_MAX + 1);
        assert_eq!(acc(&n, Kind::Retry, Some(&long)), Err(Refused::NoteTooLong));
        assert!(acc(&n, Kind::Retry, Some(&"é".repeat(NOTE_MAX))).unwrap().note.is_some());
        assert_eq!(acc(&n, Kind::Retry, Some("  \n ")).unwrap().note, None);
        assert_eq!(acc(&n, Kind::Retry, Some("use the v2 api")).unwrap().note.as_deref(), Some("use the v2 api"));
    }

    #[test]
    fn a_record_round_trips_and_take_marks_it_once() {
        let root = tmp("rt");
        let mut a = acc(&full(), Kind::Engine("codex".into()), Some("hi")).unwrap();
        store(&root, &a).unwrap();
        assert_eq!(load(&root, "S1"), Some(a.clone()));
        a.story = "S0".into();
        a.ts_ms = 1;
        store(&root, &a).unwrap();
        assert_eq!(all(&root).iter().map(|x| x.story.as_str()).collect::<Vec<_>>(), vec!["S0", "S1"]);
        let t = take(&root, "S1").unwrap();
        assert_eq!(t.state, State::InForce);
        assert_eq!(take(&root, "S1"), None);
        assert_eq!(load(&root, "S1").unwrap().state, State::InForce);
        remove(&root, "S1");
        assert_eq!(load(&root, "S1"), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_story_id_with_a_slash_is_refused() {
        let root = tmp("bad");
        for id in ["a/b", "a\\b", "..", "x..y", ""] {
            let mut a = acc(&full(), Kind::Retry, None).unwrap();
            a.story = id.into();
            assert!(store(&root, &a).is_err(), "{id}");
            assert_eq!(load(&root, id), None);
        }
        assert!(all(&root).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn labels() {
        assert_eq!(label(&Kind::Retry, false), "Try again");
        assert_eq!(label(&Kind::Retry, true), "Try again with a note");
        assert_eq!(label(&Kind::Allow, false), "Allow once");
        assert_eq!(label(&Kind::Engine("codex".into()), false), "Use Codex instead");
        assert_eq!(label(&Kind::Engine("agy".into()), false), "Use Antigravity instead");
    }
}
