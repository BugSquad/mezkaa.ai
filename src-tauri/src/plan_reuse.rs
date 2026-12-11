//! The kept Start plan (issue I4). Start's planning call takes minutes, and a
//! run cut off right after it (a crash, a quit) used to plan again from
//! scratch. Once a Start's session is running with its timeline open, the plan
//! it applied is kept in `<first component>/.mezkaa/last-plan.json`
//! (`StoredPlan`): the post-apply plan JSON with its `splits` emptied (they
//! are already written), the session, the time the plan was made and a
//! fingerprint of what it was made for. A session with no valid plan removes
//! the file (`clear`).
//!
//! The next Start uses it in place of the planning call only when the session
//! it belongs to was cut off (its timeline has no `session_end`: a Stop, a
//! limit and a normal end all write one), the plan is at most 12 hours old
//! (`MAX_AGE_MS`) and the fingerprint of the board now equals the stored one
//! (`reusable`). The stored answer is data: it passes the same validation as a
//! model's answer, and a kept plan that no longer fits the board falls back to
//! the planning call (`lib.rs` `plan_or_reuse`).
//!
//! The fingerprint (`fingerprint`) covers what the plan decided over: the
//! board's `Ready` tickets (ids and file texts), the resolved roles and
//! signed-in engines (`roles_text`), Play's selection and every board ticket's
//! feature. A ticket's `status:` and `parked_reason:` frontmatter lines are
//! left out of its text (`planned_text`): those are what a run writes itself
//! (`ready` to `in_progress` when it starts a ticket), and a ticket that
//! leaves `Ready` leaves the set anyway.
//!
//! Pure except `now_ms`, `load`, `save` and `clear`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The oldest a kept plan may be and still be used: 12 hours.
pub const MAX_AGE_MS: u64 = 12 * 60 * 60 * 1000;

/// The store's file name under `<first component>/.mezkaa/`.
const FILE: &str = "last-plan.json";

/// The plan a Start applied, kept for the next Start after a cut-off.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StoredPlan {
    /// The session that ran this plan (its timeline's file name).
    pub session: String,
    /// When the plan was made (Unix ms); a reused plan keeps its first time.
    pub at_ms: u64,
    /// The post-apply plan JSON, `splits` emptied (`strip_splits`).
    pub answer: String,
    /// `fingerprint` of the board after the plan was applied.
    pub fingerprint: String,
}

/// A ticket's file text as the fingerprint sees it: line by line (so a
/// rewrite that changes line endings changes nothing), without a BOM, and
/// without the frontmatter's `status:` and `parked_reason:` lines, which a run
/// writes itself.
pub fn planned_text(text: &str) -> String {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let lines: Vec<&str> = text.lines().collect();
    let close = (lines.first().map(|l| l.trim()) == Some("---"))
        .then(|| lines.iter().enumerate().skip(1).find(|(_, l)| l.trim() == "---").map(|(i, _)| i))
        .flatten();
    let run_written = |l: &str| {
        let l = l.trim_start();
        l.starts_with("status:") || l.starts_with("parked_reason:")
    };
    lines
        .iter()
        .enumerate()
        .filter(|(i, l)| !(close.is_some_and(|c| *i > 0 && *i < c) && run_written(l)))
        .map(|(_, l)| *l)
        .collect::<Vec<_>>()
        .join("\n")
}

/// One field, length-prefixed so no two inputs run together.
fn field(out: &mut String, s: &str) {
    out.push_str(&format!("{}:{s};", s.len()));
}

/// A stable hex hash of what a plan was made for (see the module comment):
/// `ready` holds (ticket id, file text) pairs, `roles` the resolved roles as
/// text (`roles_text`), `selection` Play's ids (`None` = every ready ticket),
/// `features` (ticket id, feature slug) pairs. Every list is sorted inside, so
/// order never matters; a file's text goes through `planned_text`.
pub fn fingerprint(ready: &[(String, String)], roles: &str, selection: Option<&[String]>, features: &[(String, String)]) -> String {
    let mut ready: Vec<(&str, String)> = ready.iter().map(|(id, t)| (id.as_str(), planned_text(t))).collect();
    ready.sort();
    let mut features: Vec<&(String, String)> = features.iter().collect();
    features.sort();
    let mut out = String::from("ready;");
    for (id, text) in &ready {
        field(&mut out, id);
        field(&mut out, text);
    }
    out.push_str("roles;");
    field(&mut out, roles);
    match selection {
        None => out.push_str("selection:all;"),
        Some(ids) => {
            let mut ids: Vec<&String> = ids.iter().collect();
            ids.sort();
            ids.dedup();
            out.push_str("selection;");
            for id in ids {
                field(&mut out, id);
            }
        }
    }
    out.push_str("features;");
    for (id, slug) in features {
        field(&mut out, id);
        field(&mut out, slug);
    }
    crate::delivery::body_hash(&out)
}

/// The session's resolved roles and signed-in engines as one stable text, for
/// `fingerprint`: an engine signed out, or a role changed, plans again.
pub fn roles_text(roles: &crate::orchestrator::Roles, engines: &[String]) -> String {
    format!(
        "orchestrator={}\nmunazir={}\nimplementers={}\nreviewers={}\nengines={}",
        roles.orchestrator,
        roles.munazir,
        roles.implementers.join(","),
        roles.reviewers.join(","),
        engines.join(",")
    )
}

/// The plan JSON in `answer` (bare or in a ```json block, as
/// `run_plan::extract_json` reads it) with `splits` emptied and every other
/// key kept. An answer with no JSON object is an error.
pub fn strip_splits(answer: &str) -> Result<String, String> {
    let mut value = crate::run_plan::extract_json(answer).ok_or("the plan contains no JSON object")?;
    let obj = value.as_object_mut().ok_or("the plan is not a JSON object")?;
    obj.insert("splits".into(), serde_json::Value::Array(Vec::new()));
    serde_json::to_string(&value).map_err(|e| e.to_string())
}

/// Whether `stored` may stand in for the planning call: its session was
/// `cut_off`, it is at most `MAX_AGE_MS` old at `now_ms` (never from the
/// future) and `fingerprint_now` equals its fingerprint.
pub fn reusable(stored: &StoredPlan, now_ms: u64, cut_off: bool, fingerprint_now: &str) -> bool {
    cut_off
        && stored.at_ms <= now_ms
        && now_ms - stored.at_ms <= MAX_AGE_MS
        && !stored.fingerprint.is_empty()
        && stored.fingerprint == fingerprint_now
        && !stored.answer.trim().is_empty()
}

/// The planning step's detail while a kept plan is used.
pub fn step_detail(at_ms: u64) -> String {
    format!("reusing the plan from {}", crate::outcome::local_hhmm(at_ms / 1000))
}

/// Now, in Unix ms.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// `<root>/.mezkaa/last-plan.json`.
pub fn path(root: &Path) -> PathBuf {
    root.join(".mezkaa").join(FILE)
}

/// The kept plan, or `None` when there is none or it can't be read.
pub fn load(root: &Path) -> Option<StoredPlan> {
    let text = std::fs::read_to_string(path(root)).ok()?;
    serde_json::from_str(&text).ok()
}

/// Keep `plan`: written whole to a temp file beside the store, then renamed
/// over it, both kept out of git by a local exclude.
pub fn save(root: &Path, plan: &StoredPlan) -> Result<(), String> {
    let target = path(root);
    let dir = target.parent().ok_or("no folder for the kept plan")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    crate::git::exclude_locally(root, &format!(".mezkaa/{FILE}"));
    crate::git::exclude_locally(root, &format!(".mezkaa/{FILE}.tmp"));
    let tmp = dir.join(format!("{FILE}.tmp"));
    let json = serde_json::to_string_pretty(plan).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, json).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &target).map_err(|e| format!("cannot replace {}: {e}", target.display()))
}

/// Drop the kept plan (a session that runs no valid plan). A missing file is fine.
pub fn clear(root: &Path) {
    let _ = std::fs::remove_file(path(root));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    const A: &str = "---\nid: A\nfeature: \"F\"\nstatus: ready\n---\n\nbody A\n";
    const B: &str = "---\nid: B\nfeature: \"F\"\nstatus: ready\n---\n\nbody B\n";

    #[test]
    fn fingerprint_ignores_order_but_not_content() {
        let sel = vec!["A".to_string(), "B".to_string()];
        let sel_rev = vec!["B".to_string(), "A".to_string()];
        let base = fingerprint(&pairs(&[("A", A), ("B", B)]), "r", Some(&sel), &pairs(&[("A", "f"), ("B", "f")]));
        let reordered = fingerprint(&pairs(&[("B", B), ("A", A)]), "r", Some(&sel_rev), &pairs(&[("B", "f"), ("A", "f")]));
        assert_eq!(base, reordered, "order never matters");
        assert_eq!(base, fingerprint(&pairs(&[("A", A), ("B", B)]), "r", Some(&sel), &pairs(&[("A", "f"), ("B", "f")])), "stable");
        // Each input counts: a ticket's text, a ticket added, the roles, the
        // selection, a feature.
        let edited = A.replace("body A", "body A, edited");
        let changed = [
            fingerprint(&pairs(&[("A", &edited), ("B", B)]), "r", Some(&sel), &pairs(&[("A", "f"), ("B", "f")])),
            fingerprint(&pairs(&[("A", A), ("B", B), ("C", B)]), "r", Some(&sel), &pairs(&[("A", "f"), ("B", "f")])),
            fingerprint(&pairs(&[("A", A)]), "r", Some(&sel), &pairs(&[("A", "f"), ("B", "f")])),
            fingerprint(&pairs(&[("A", A), ("B", B)]), "r2", Some(&sel), &pairs(&[("A", "f"), ("B", "f")])),
            fingerprint(&pairs(&[("A", A), ("B", B)]), "r", None, &pairs(&[("A", "f"), ("B", "f")])),
            fingerprint(&pairs(&[("A", A), ("B", B)]), "r", Some(&sel[..1]), &pairs(&[("A", "f"), ("B", "f")])),
            fingerprint(&pairs(&[("A", A), ("B", B)]), "r", Some(&sel), &pairs(&[("A", "f"), ("B", "g")])),
            // The same texts under swapped ids.
            fingerprint(&pairs(&[("A", B), ("B", A)]), "r", Some(&sel), &pairs(&[("A", "f"), ("B", "f")])),
        ];
        for (i, c) in changed.iter().enumerate() {
            assert_ne!(&base, c, "change {i} must change the fingerprint");
        }
        assert!(base.chars().all(|c| c.is_ascii_hexdigit() || c == '-'), "{base}");
    }

    #[test]
    fn fingerprint_ignores_the_runs_own_status_writes() {
        // A run starting A writes `status: in_progress` (and a park reason goes
        // when a park ends): the plan decided over the same ticket.
        let started = A.replace("status: ready", "status: in_progress");
        let crlf = A.replace('\n', "\r\n");
        let no_status = A.replace("status: ready\n", "");
        let with_reason = A.replace("status: ready", "status: in_progress\nparked_reason: \"x\"");
        let fp = |a: &str| fingerprint(&pairs(&[("A", a)]), "r", None, &pairs(&[("A", "f")]));
        for other in [&started, &crlf, &no_status, &with_reason] {
            assert_eq!(fp(A), fp(other), "{other:?}");
        }
        // A `status:` line in the body is text, and counts.
        let body_status = A.replace("body A", "status: ready");
        assert_ne!(fp(A), fp(&body_status));
        assert_eq!(planned_text(A), "---\nid: A\nfeature: \"F\"\n---\n\nbody A");
    }

    #[test]
    fn strip_splits_keeps_everything_else() {
        let answer = r#"Plan:
```json
{"summary": "s", "order": ["A", "B"], "splits": [{"story": "A", "phases": [{"scope": "x", "criteria": [1]}]}],
 "assign": {"A": {"author": "claude"}}, "features": {"B": "Trips"}, "max_parallel": 2, "extra": {"k": [1, 2]}}
```"#;
        let out: serde_json::Value = serde_json::from_str(&strip_splits(answer).unwrap()).unwrap();
        assert_eq!(out["splits"], serde_json::json!([]));
        assert_eq!(out["summary"], "s");
        assert_eq!(out["order"], serde_json::json!(["A", "B"]));
        assert_eq!(out["assign"]["A"]["author"], "claude");
        assert_eq!(out["features"]["B"], "Trips");
        assert_eq!(out["max_parallel"], 2);
        assert_eq!(out["extra"], serde_json::json!({"k": [1, 2]}));
        // A plan with no splits gets an empty list; no JSON is an error.
        let bare: serde_json::Value = serde_json::from_str(&strip_splits(r#"{"order": ["A"]}"#).unwrap()).unwrap();
        assert_eq!(bare, serde_json::json!({"order": ["A"], "splits": []}));
        assert!(strip_splits("no plan here").is_err());
    }

    #[test]
    fn reusable_only_when_cut_off_fresh_and_unchanged() {
        let now = 1_800_000_000_000u64;
        let hour = 60 * 60 * 1000;
        let stored = StoredPlan { session: "20261210-153400".into(), at_ms: now - 2 * hour, answer: "{}".into(), fingerprint: "fp".into() };
        // Not cut off: the session ended (a normal end, a Stop or a limit).
        assert!(!reusable(&stored, now, false, "fp"));
        // 13 h old.
        assert!(!reusable(&StoredPlan { at_ms: now - 13 * hour, ..stored.clone() }, now, true, "fp"));
        // The board changed.
        assert!(!reusable(&stored, now, true, "other"));
        // All good.
        assert!(reusable(&stored, now, true, "fp"));
        // The edges: exactly 12 h is still fresh; a time in the future is not.
        assert!(reusable(&StoredPlan { at_ms: now - MAX_AGE_MS, ..stored.clone() }, now, true, "fp"));
        assert!(!reusable(&StoredPlan { at_ms: now - MAX_AGE_MS - 1, ..stored.clone() }, now, true, "fp"));
        assert!(!reusable(&StoredPlan { at_ms: now + 1, ..stored.clone() }, now, true, "fp"));
        // An empty answer or fingerprint is never used.
        assert!(!reusable(&StoredPlan { answer: " ".into(), ..stored.clone() }, now, true, "fp"));
        assert!(!reusable(&StoredPlan { fingerprint: String::new(), ..stored.clone() }, now, true, ""));
    }

    #[test]
    fn store_round_trips() {
        let root = std::env::temp_dir().join(format!("mezkaa_kept_plan_store_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        assert_eq!(load(&root), None, "nothing kept yet");
        let plan = StoredPlan { session: "20261210-153400".into(), at_ms: 42, answer: "{\"order\":[\"A\"],\"splits\":[]}".into(), fingerprint: "9-abc".into() };
        save(&root, &plan).unwrap();
        assert_eq!(path(&root), root.join(".mezkaa").join("last-plan.json"));
        assert_eq!(load(&root), Some(plan.clone()));
        assert!(!root.join(".mezkaa").join("last-plan.json.tmp").exists(), "the temp file was renamed");
        // A second save replaces it whole.
        let next = StoredPlan { session: "20261210-160000".into(), ..plan };
        save(&root, &next).unwrap();
        assert_eq!(load(&root), Some(next));
        // An unreadable file is no plan; clear removes it, twice is fine.
        std::fs::write(path(&root), "{not json").unwrap();
        assert_eq!(load(&root), None);
        clear(&root);
        clear(&root);
        assert!(!path(&root).exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn step_detail_names_the_plans_time() {
        let d = step_detail(1_800_000_000_000);
        let hm = d.strip_prefix("reusing the plan from ").unwrap();
        assert_eq!(hm, crate::outcome::local_hhmm(1_800_000_000));
        assert!(hm.len() == 5 && hm.as_bytes()[2] == b':', "{hm}");
    }
}
