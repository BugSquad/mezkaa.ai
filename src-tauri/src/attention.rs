//! The "Needs you" list: what the user must act on, derived from the stories
//! and the newest session's timeline.
//!
//! Only three things qualify: a story parked at `needs_human`, a run that
//! stopped for a real reason (anything but `drained`, a user `stopped` or a
//! legacy `budget` halt), and a PR that did not open. Waiting, rate limits,
//! offline streaks, rulings (`decision`) and grants are Mezkaa handling it
//! and never appear. Pure derivation: the only I/O is listing and reading the
//! incident files.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::stories::ParsedStory;
use crate::timeline::TimelineEvent;

const TODO_HEADING: &str = "## What you need to do";
const PARKED_FALLBACK: &str = "Fix the cause, then set the ticket back to Ready";
const RUN_FALLBACK: &str = "Open the report for what to do, then press ▶";

/// One thing that needs the user. `kind` is `"parked"`, `"stopped"` or `"pr_failed"`.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct NeedsYouItem {
    /// `need:parked:<ticket>`, `need:stopped:<run>` or `need:pr:<feature slug>`.
    pub id: String,
    pub kind: String,
    /// The feature a `pr_failed` item is about.
    pub feature: Option<String>,
    pub story: Option<String>,
    pub title: String,
    pub what_to_do: String,
    pub report: Option<String>,
    /// Names the occurrence behind a dismissable item (`need:stopped:<run>` or
    /// `need:pr:<slug>:<run>:<ts>`); a parked ticket has none and is never dismissed.
    pub dismiss_key: Option<String>,
}

/// Incident files as `(ts_ms, path)`, whose name is `<ts>-<tail>.md` with the
/// tail matching `want`, newest first.
fn incidents(dir: &Path, want: impl Fn(&str) -> bool) -> Vec<(u64, PathBuf)> {
    let mut v: Vec<(u64, PathBuf)> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| {
                    let name = e.file_name().to_str()?.to_string();
                    let stem = name.strip_suffix(".md")?;
                    let (ts, tail) = stem.split_once('-')?;
                    want(tail).then_some(())?;
                    Some((ts.parse::<u64>().ok()?, e.path()))
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort_by_key(|x| std::cmp::Reverse(x.0));
    v
}

/// The newest `pr-<feature>` incident report of a feature, if any.
pub fn pr_incident(incidents_dir: &Path, feature: &str) -> Option<PathBuf> {
    let safe = format!("pr-{}", crate::incident::sanitize(feature));
    incidents(incidents_dir, |tail| tail == safe).into_iter().next().map(|(_, p)| p)
}

/// The first bullet under "What you need to do", if the file has one.
fn first_todo(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let after = text.split(TODO_HEADING).nth(1)?;
    after
        .lines()
        .find_map(|l| l.trim().strip_prefix("- ").map(|b| b.trim().to_string()))
        .filter(|b| !b.is_empty())
}

/// The `# ` title line of a report, without the marker.
fn heading(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    text.lines().next()?.strip_prefix("# ").map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
}

/// "Stopped: <first line of What happened>", without a trailing `(halt: …)`.
fn what_happened(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let line = text.split("## What happened").nth(1)?.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#'))?;
    let line = match line.rfind("(halt:") {
        Some(i) if line.ends_with(')') => line[..i].trim_end(),
        _ => line,
    };
    (!line.is_empty()).then(|| format!("Stopped: {line}"))
}

fn item(id: String, kind: &str, story: Option<String>, title: String, report: Option<&PathBuf>, fallback: &str) -> NeedsYouItem {
    NeedsYouItem {
        id,
        kind: kind.into(),
        feature: None,
        story,
        title,
        what_to_do: report.and_then(|p| first_todo(p)).unwrap_or_else(|| fallback.into()),
        report: report.map(|p| p.to_string_lossy().into_owned()),
        dismiss_key: None,
    }
}

fn detail_str(ev: &TimelineEvent, key: &str) -> String {
    ev.detail.get(key).and_then(|v| v.as_str()).unwrap_or("").to_string()
}

/// The items for the stories and the newest session (`None` when there is none;
/// otherwise its run id with its events).
pub fn derive(stories: &[ParsedStory], last_session: Option<(&str, &[TimelineEvent])>, incidents_dir: &Path) -> Vec<NeedsYouItem> {
    let mut out = Vec::new();
    for s in stories {
        let f = &s.frontmatter;
        if f.status.as_deref() != Some("needs_human") {
            continue;
        }
        let safe = crate::incident::sanitize(&f.id);
        let report = incidents(incidents_dir, |tail| tail == safe).into_iter().next().map(|(_, p)| p);
        let why = f.parked_reason.as_deref().map(crate::timeline::park_head);
        let why = why.as_deref().unwrap_or("needs a human");
        out.push(item(format!("need:parked:{}", f.id), "parked", Some(f.id.clone()), format!("{} parked: {why}", f.id), report.as_ref(), PARKED_FALLBACK));
    }
    let Some((run_id, events)) = last_session else { return out };
    if let Some(end) = events.iter().rev().find(|e| e.kind == "session_end") {
        let reason = detail_str(end, "reason");
        // The run incident is written right after `session_end`, and only for a
        // real stop. `session_end` records the raw halt, so a login stop reads
        // `drained`; the incident is what tells it apart from a clean finish.
        let report = incidents(incidents_dir, |tail| tail.starts_with("run-"))
            .into_iter()
            .find(|(ts, _)| *ts >= end.ts_ms)
            .map(|(_, p)| p);
        let clean = matches!(reason.as_str(), "drained" | "stopped");
        // A legacy `budget` halt (USD no longer stops a run) is a clean end:
        // no item, and its old incident's advice is stale.
        let legacy = reason == "budget";
        if !legacy && (!clean || report.is_some()) {
            let from_file = report.as_ref().and_then(|p| heading(p));
            let said = report.as_ref().and_then(|p| what_happened(p));
            let title = match said {
                Some(t) => t,
                None => match reason.as_str() {
                "wall_clock" => "Mezkaa stopped: time limit reached".to_string(),
                "machine_not_ready" => "Mezkaa stopped: a component can't run its checks".to_string(),
                "" => from_file.unwrap_or_else(|| "Mezkaa stopped".to_string()),
                "drained" | "stopped" => from_file.unwrap_or_else(|| "Mezkaa stopped".to_string()),
                other => format!("Mezkaa stopped: {other}"),
                },
            };
            let mut it = item(format!("need:stopped:{run_id}"), "stopped", None, title, report.as_ref(), RUN_FALLBACK);
            it.dismiss_key = Some(format!("need:stopped:{run_id}"));
            out.push(it);
        }
    }
    // One need per feature: its newest failure, features in the order they first appear.
    let mut features: Vec<(String, &TimelineEvent)> = Vec::new();
    for ev in events.iter().filter(|e| e.kind == "pr_failed") {
        let feature = detail_str(ev, "feature");
        match features.iter_mut().find(|(f, _)| *f == feature) {
            Some(slot) => {
                if ev.ts_ms >= slot.1.ts_ms {
                    slot.1 = ev;
                }
            }
            None => features.push((feature, ev)),
        }
    }
    for (feature, ev) in features {
        let reason = detail_str(ev, "reason");
        let report = pr_incident(incidents_dir, &feature);
        // The report's own title says which it was: not opened, or not updated.
        let updated = crate::incident::pr_failed_words(true);
        let existed = report.as_ref().and_then(|p| heading(p)).is_some_and(|h| h.ends_with(updated));
        let words = crate::incident::pr_failed_words(existed);
        let title = if reason.is_empty() {
            format!("The PR for {feature} {words}")
        } else {
            format!("The PR for {feature} {words}: {reason}")
        };
        let (_, advice) = crate::incident::pr_failed_advice(&reason);
        let slug = crate::features::feature_slug(&feature);
        let mut it = item(format!("need:pr:{slug}"), "pr_failed", None, title, report.as_ref(), advice);
        it.dismiss_key = Some(format!("need:pr:{slug}:{run_id}:{}", ev.ts_ms));
        it.feature = Some(feature);
        out.push(it);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stories::Frontmatter;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mezkaa_attn_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn story(id: &str, status: &str, reason: Option<&str>) -> ParsedStory {
        let frontmatter = Frontmatter {
            id: id.into(),
            title: format!("title {id}"),
            status: Some(status.into()),
            parked_reason: reason.map(String::from),
            ..Default::default()
        };
        ParsedStory { frontmatter, body: String::new(), file: format!("{id}.md"), error: None }
    }

    fn ev(ts: u64, kind: &str, detail: serde_json::Value) -> TimelineEvent {
        TimelineEvent { ts_ms: ts, kind: kind.into(), story: None, engine: None, detail }
    }

    fn end(ts: u64, reason: &str) -> TimelineEvent {
        ev(ts, "session_end", serde_json::json!({ "reason": reason }))
    }

    #[test]
    fn needs_human_story_is_an_item_with_report() {
        let d = tmp("parked");
        std::fs::write(d.join("100-S1.md"), "# x\n\n## What you need to do\n\n- Install the JDK\n- other\n").unwrap();
        std::fs::write(d.join("200-S1.md"), "# x\n\n## What you need to do\n\n- Newest advice\n").unwrap();
        let stories = vec![story("S1", "needs_human", Some("no JDK")), story("S2", "ready", None), story("S10", "needs_human", None)];
        let items = derive(&stories, None, &d);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].kind, "parked");
        assert_eq!(items[0].title, "S1 parked: no JDK");
        assert_eq!(items[0].what_to_do, "Newest advice");
        assert!(items[0].report.as_deref().unwrap().ends_with("200-S1.md"));
        assert_eq!(items[1].what_to_do, PARKED_FALLBACK);
        assert!(items[1].report.is_none(), "S10 must not pick up S1's file");
        let tailed = vec![story("S3", "needs_human", Some("review/checks still failing after 1 fix round: x. Attempts: 1 fix round; 14:31 orchestrator: repair → y"))];
        assert_eq!(derive(&tailed, None, &d)[0].title, "S3 parked: review/checks still failing after 1 fix round: x");
    }

    #[test]
    fn drained_session_gives_no_item_and_wall_clock_gives_one() {
        let d = tmp("stop");
        assert!(derive(&[], Some(("s", &[end(10, "drained")])), &d).is_empty());
        assert!(derive(&[], Some(("s", &[end(10, "stopped")])), &d).is_empty());
        std::fs::write(d.join("5-run-old.md"), "## What you need to do\n\n- stale\n").unwrap();
        std::fs::write(d.join("11-run-s1.md"), "## What you need to do\n\n- Raise the limit, press play\n").unwrap();
        let items = derive(&[], Some(("s", &[end(10, "wall_clock")])), &d);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, "stopped");
        assert_eq!(items[0].title, "Mezkaa stopped: time limit reached");
        assert_eq!(items[0].what_to_do, "Raise the limit, press play");
        assert!(items[0].report.as_deref().unwrap().ends_with("11-run-s1.md"));
        let bare = derive(&[], Some(("s", &[end(10, "machine_not_ready")])), &tmp("stop2"));
        assert_eq!(bare[0].what_to_do, RUN_FALLBACK);
    }

    #[test]
    fn login_stop_with_drained_reason_is_an_item() {
        let d = tmp("login");
        std::fs::write(d.join("5-run-old.md"), "# Mezkaa stopped: session old\n\n## What you need to do\n\n- stale\n").unwrap();
        std::fs::write(
            d.join("11-run-s1.md"),
            "# Mezkaa stopped: session s1\n\n## What happened\n\nThe engines need you to sign in again. (halt: engines_need_login)\n\n## What you need to do\n\n- Log in to an engine, then press play\n",
        )
        .unwrap();
        let items = derive(&[], Some(("s", &[end(10, "drained")])), &d);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, "stopped");
        assert_eq!(items[0].title, "Stopped: The engines need you to sign in again.");
        assert_eq!(items[0].what_to_do, "Log in to an engine, then press play");
        assert!(items[0].report.as_deref().unwrap().ends_with("11-run-s1.md"));
    }

    #[test]
    fn drained_without_a_run_incident_is_not_an_item() {
        let d = tmp("clean");
        std::fs::write(d.join("5-run-old.md"), "# Mezkaa stopped: session old\n").unwrap();
        assert!(derive(&[], Some(("s", &[end(10, "drained")])), &d).is_empty());
    }

    #[test]
    fn a_legacy_budget_stop_is_a_clean_end() {
        // A run from before USD stopped counting: its incident's advice is stale.
        let d = tmp("budget");
        std::fs::write(
            d.join("11-run-s1.md"),
            "# Mezkaa stopped: session s1\n\n## What happened\n\nThe budget was reached. (halt: budget)\n\n## What you need to do\n\n- Raise Max spend (USD), then press play\n",
        )
        .unwrap();
        assert!(derive(&[], Some(("s", &[end(10, "budget")])), &d).is_empty());
        assert!(derive(&[], Some(("s", &[end(10, "budget")])), &tmp("budget2")).is_empty(), "with no incident either");
    }

    #[test]
    fn newer_session_clears_old_stop() {
        let d = tmp("newer");
        // The caller passes only the newest session: a clean one shows nothing.
        let newest = [ev(30, "started", serde_json::json!({})), end(40, "drained")];
        assert!(derive(&[], Some(("s", &newest)), &d).is_empty());
        // A newest session still running (no session_end) shows nothing either.
        assert!(derive(&[], Some(("s", &[ev(30, "started", serde_json::json!({}))])), &d).is_empty());
    }

    #[test]
    fn pr_failed_is_an_item() {
        let d = tmp("pr");
        std::fs::write(d.join("9-pr-checkout.md"), "## What you need to do\n\n- Run `gh auth login`\n").unwrap();
        let e = ev(8, "pr_failed", serde_json::json!({ "feature": "checkout", "reason": "401" }));
        let items = derive(&[], Some(("s", &[e.clone(), e])), &d);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, "pr_failed");
        assert_eq!(items[0].id, "need:pr:checkout");
        assert_eq!(items[0].feature.as_deref(), Some("checkout"));
        assert_eq!(items[0].title, "The PR for checkout did not open: 401");
        assert_eq!(items[0].what_to_do, "Run `gh auth login`");
        assert!(items[0].report.is_some());
        // A report that says the PR was not updated gives the item that title.
        let d = tmp("pr_updated");
        std::fs::write(d.join("9-pr-checkout.md"), "# Incident: the PR for checkout was not updated\n\n## What you need to do\n\n- Check the remote\n").unwrap();
        let e = ev(8, "pr_failed", serde_json::json!({ "feature": "checkout", "reason": "push failed" }));
        let items = derive(&[], Some(("s", &[e])), &d);
        assert_eq!(items[0].title, "The PR for checkout was not updated: push failed");
    }

    #[test]
    fn two_features_that_failed_are_two_needs_newest_reason_each() {
        let d = tmp("pr2");
        let f = |ts, feat: &str, why: &str| ev(ts, "pr_failed", serde_json::json!({ "feature": feat, "reason": why }));
        let events = [f(1, "F1", "a"), f(2, "F2", "b"), f(3, "F1", "c")];
        let items = derive(&[], Some(("s", &events)), &d);
        assert_eq!(items.len(), 2);
        assert!(items[0].title.ends_with(": c"), "{}", items[0].title);
        assert!(items[1].title.ends_with(": b"), "{}", items[1].title);
    }

    #[test]
    fn need_ids_name_the_ticket_and_the_run() {
        let d = tmp("ids");
        let items = derive(&[story("S1", "needs_human", None)], None, &d);
        assert_eq!(items[0].id, "need:parked:S1");
        assert_eq!(items[0].feature, None);
        let items = derive(&[], Some(("20261119-025923", &[end(10, "wall_clock")])), &d);
        assert_eq!(items[0].id, "need:stopped:20261119-025923");
    }

    #[test]
    fn dismiss_keys_by_kind() {
        let d = tmp("keys");
        let parked = derive(&[story("S1", "needs_human", None)], None, &d);
        assert_eq!(parked[0].dismiss_key, None);
        let stopped = derive(&[], Some(("run7", &[end(10, "wall_clock")])), &d);
        assert_eq!(stopped[0].dismiss_key.as_deref(), Some("need:stopped:run7"));
        let f = |ts| ev(ts, "pr_failed", serde_json::json!({ "feature": "About line", "reason": "x" }));
        let pr = derive(&[], Some(("run7", &[f(5), f(9)])), &d);
        let slug = crate::features::feature_slug("About line");
        assert_eq!(pr[0].dismiss_key, Some(format!("need:pr:{slug}:run7:9")));
        let other = derive(&[], Some(("run8", &[f(5)])), &d);
        assert_ne!(pr[0].dismiss_key, other[0].dismiss_key);
    }

    #[test]
    fn waiting_offline_and_rulings_are_never_items() {
        let d = tmp("never");
        let mut events: Vec<_> = ["waiting", "engine_paused", "offline", "decision", "grant", "rate_limited", "halt", "run_summary", "incident"]
            .iter()
            .map(|k| ev(1, k, serde_json::json!({ "reason": "wall_clock" })))
            .collect();
        events.push(end(2, "drained"));
        assert!(derive(&[story("S1", "in_progress", None)], Some(("s", &events)), &d).is_empty());
    }
}
