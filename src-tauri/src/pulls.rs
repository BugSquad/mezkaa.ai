//! The Pull requests screen's data: one card per feature, built from the saved
//! PR records (`.mezkaa/features/<slug>.json`) and the `pr_*` events of past
//! runs, plus a read-only `gh pr view` for each trusted link. `build` is pure.
//! Limits: a link is shown or asked about only after `delivery::is_project_pr_url`
//! passed it; this module's only GitHub call is `gh pr view`, bounded to 15 seconds
//! (the feedback read and the summary post live in `feedback_gh.rs`); this
//! module never pushes, merges or edits anything.

use crate::delivery::{self, run_limited, Gh, PrRecord, PrTicket, GH_LIMIT};
use crate::features::feature_slug;
use crate::timeline::TimelineEvent;
use serde::Serialize;
use std::collections::HashMap;
use std::path::Path;

const GITHUB: &str = "https://github.com/";

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct PullRow {
    pub component: String,
    pub repo: Option<String>,
    pub number: Option<u64>,
    pub url: Option<String>,
    pub base: Option<String>,
    pub incomplete: Option<bool>,
    pub merge_after: Option<String>,
    pub unrecognised: bool,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct PullFailure {
    pub reason: String,
    pub report: Option<String>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct PullCard {
    pub feature: String,
    pub slug: String,
    pub opened_ms: Option<u64>,
    pub touched_ms: u64,
    pub rows: Vec<PullRow>,
    pub tickets: Vec<PrTicket>,
    pub failed: Option<PullFailure>,
}

/// A PR record read from a component folder.
pub struct SavedPr {
    pub slug: String,
    pub record: PrRecord,
    /// The `owner/name` of the component the record was found in.
    pub own_repo: Option<String>,
    pub modified_ms: u64,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct PullState {
    pub url: String,
    pub state: String,
    pub error: Option<String>,
}

#[derive(Default)]
struct Acc {
    name: Option<(u64, String)>,
    rows: Vec<PullRow>,
    seen: Vec<String>,
    saved_tickets: Vec<PrTicket>,
    event_tickets: Option<(u64, Vec<PrTicket>)>,
    opened: Vec<u64>,
    touched: Vec<u64>,
    modified: Vec<u64>,
    failed: Option<(u64, String, String)>,
}

fn text<'a>(ev: &'a TimelineEvent, key: &str) -> Option<&'a str> {
    ev.detail.get(key)?.as_str().map(str::trim).filter(|s| !s.is_empty())
}

/// The digits after the last `/pull/` of a link.
fn pull_number(url: &str) -> Option<u64> {
    url.rsplit_once("/pull/")?.1.parse().ok()
}

/// The `owner/name` of the project repo a trusted link points into, in the link's own spelling.
fn link_repo(url: &str, repos: &[String]) -> Option<String> {
    repos
        .iter()
        .find(|s| delivery::is_project_pr_url(url, std::slice::from_ref(*s)))
        .and_then(|s| url.get(GITHUB.len()..GITHUB.len() + s.len()))
        .map(String::from)
}

/// A saved record's row. Its `repo` is the component's own (the one the link
/// was checked against); the record's `repo` field is untrusted text and unused.
fn saved_row(s: &SavedPr) -> PullRow {
    let r = &s.record;
    let own = s.own_repo.as_ref().filter(|own| delivery::is_project_pr_url(&r.url, std::slice::from_ref(*own)));
    let trusted = own.is_some();
    PullRow {
        component: r.component.clone(),
        repo: own.cloned(),
        number: if trusted { pull_number(&r.url) } else { None },
        url: trusted.then(|| r.url.clone()),
        base: Some(r.base.clone()),
        incomplete: Some(r.incomplete),
        merge_after: None,
        unrecognised: !trusted,
    }
}

fn history_row(ev: &TimelineEvent, url: &str, repos: &[String]) -> PullRow {
    let repo = link_repo(url, repos);
    PullRow {
        component: text(ev, "reason").unwrap_or("").to_string(),
        number: repo.as_ref().and_then(|_| pull_number(url)),
        url: repo.as_ref().map(|_| url.to_string()),
        unrecognised: repo.is_none(),
        repo,
        base: None,
        incomplete: ev.detail.get("incomplete").and_then(|v| v.as_bool()),
        merge_after: None,
    }
}

/// The cards, newest touched first. `runs` is oldest first; the last is the newest run.
pub fn build(
    saved: &[SavedPr],
    runs: &[Vec<TimelineEvent>],
    repos: &[String],
    report_for: &dyn Fn(&str) -> Option<String>,
) -> Vec<PullCard> {
    let mut accs: HashMap<String, Acc> = HashMap::new();
    for s in saved {
        let a = accs.entry(s.slug.clone()).or_default();
        a.rows.push(saved_row(s));
        a.seen.push(s.record.url.to_lowercase());
        a.modified.push(s.modified_ms);
        if a.saved_tickets.is_empty() {
            a.saved_tickets = s.record.tickets.clone();
        }
    }
    let mut has_opened: Vec<String> = Vec::new();
    for (i, run) in runs.iter().enumerate() {
        let newest_run = i + 1 == runs.len();
        for ev in run {
            if !matches!(ev.kind.as_str(), "pr_opened" | "pr_skipped" | "pr_failed") {
                continue;
            }
            let Some(feature) = text(ev, "feature") else { continue };
            let slug = feature_slug(feature);
            if ev.kind == "pr_opened" {
                let Some(url) = text(ev, "url") else { continue };
                let a = accs.entry(slug.clone()).or_default();
                a.opened.push(ev.ts_ms);
                if !has_opened.contains(&slug) {
                    has_opened.push(slug.clone());
                }
                let lower = url.to_lowercase();
                if !a.seen.contains(&lower) {
                    a.seen.push(lower);
                    a.rows.push(history_row(ev, url, repos));
                }
                let tickets: Vec<PrTicket> =
                    ev.detail.get("tickets").and_then(|t| serde_json::from_value(t.clone()).ok()).unwrap_or_default();
                if !tickets.is_empty() && a.event_tickets.as_ref().is_none_or(|(ts, _)| ev.ts_ms >= *ts) {
                    a.event_tickets = Some((ev.ts_ms, tickets));
                }
            } else if ev.kind == "pr_failed" && newest_run {
                let a = accs.entry(slug.clone()).or_default();
                if a.failed.as_ref().is_none_or(|(ts, _, _)| ev.ts_ms >= *ts) {
                    a.failed = Some((ev.ts_ms, text(ev, "reason").unwrap_or("").to_string(), feature.to_string()));
                }
            }
            let a = accs.entry(slug).or_default();
            a.touched.push(ev.ts_ms);
            if a.name.as_ref().is_none_or(|(ts, _)| ev.ts_ms >= *ts) {
                a.name = Some((ev.ts_ms, feature.to_string()));
            }
        }
    }
    let mut cards: Vec<PullCard> = accs
        .into_iter()
        .filter(|(slug, a)| !a.saved_tickets.is_empty() || !a.rows.is_empty() || has_opened.contains(slug) || a.failed.is_some())
        .map(|(slug, a)| {
            let failed = a.failed.as_ref().map(|(_, reason, feature)| PullFailure { reason: reason.clone(), report: report_for(feature) });
            let touched_ms = a.touched.iter().max().or_else(|| a.modified.iter().max()).copied().unwrap_or(0);
            let opened_ms = a.opened.iter().min().or_else(|| a.modified.iter().min()).copied();
            let tickets = if !a.saved_tickets.is_empty() {
                a.saved_tickets
            } else {
                a.event_tickets.map(|(_, t)| t).unwrap_or_default()
            };
            PullCard {
                feature: a.name.map(|(_, n)| n).unwrap_or_else(|| slug.clone()),
                slug,
                opened_ms,
                touched_ms,
                rows: a.rows,
                tickets,
                failed,
            }
        })
        .collect();
    cards.sort_by(|a, b| b.touched_ms.cmp(&a.touched_ms).then_with(|| a.slug.cmp(&b.slug)));
    let names: HashMap<String, String> = cards.iter().map(|c| (c.slug.clone(), c.feature.clone())).collect();
    for row in cards.iter_mut().flat_map(|c| c.rows.iter_mut()) {
        if let Some(base) = row.base.as_deref().filter(|b| b.starts_with("feature/")) {
            let rest = &base["feature/".len()..];
            row.merge_after = Some(names.get(rest).cloned().unwrap_or_else(|| base.to_string()));
        }
    }
    cards
}

/// The read-only call: `gh pr view <link> --repo <owner/name> --json state,isDraft`.
pub fn state_argv(url: &str, repo: &str) -> Vec<String> {
    ["pr", "view", url, "--repo", repo, "--json", "state,isDraft"].iter().map(|s| s.to_string()).collect()
}

/// `open | draft | merged | closed` from `gh`'s JSON; anything else is an error.
pub fn parse_state(out: &str) -> Result<&'static str, String> {
    let v: serde_json::Value = serde_json::from_str(out.trim()).map_err(|e| format!("unreadable answer: {e}"))?;
    let draft = v.get("isDraft").and_then(|d| d.as_bool()).ok_or("unreadable answer: no isDraft")?;
    match v.get("state").and_then(|s| s.as_str()) {
        Some("OPEN") if draft => Ok("draft"),
        Some("OPEN") => Ok("open"),
        Some("MERGED") => Ok("merged"),
        Some("CLOSED") => Ok("closed"),
        other => Err(format!("unknown state {other:?}")),
    }
}

/// Every row of the cards that has both a link and a repo, in card order.
fn askable(cards: &[PullCard]) -> impl Iterator<Item = (&str, &str)> {
    cards.iter().flat_map(|c| c.rows.iter()).filter_map(|r| Some((r.url.as_deref()?, r.repo.as_deref()?)))
}

/// Ask `gh` about each trusted link; a failed or unreadable answer is `unknown`.
pub fn states(cards: &[PullCard], gh: &dyn Gh) -> Vec<PullState> {
    askable(cards)
        .map(|(url, repo)| {
            let answer = gh.run(&state_argv(url, repo)).and_then(|out| parse_state(&out).map(String::from));
            match answer {
                Ok(state) => PullState { url: url.into(), state, error: None },
                Err(e) => PullState {
                    url: url.into(),
                    state: "unknown".into(),
                    error: Some(e.lines().next().unwrap_or("").trim().to_string()),
                },
            }
        })
        .collect()
}

/// The same entries without asking (the UI test copy).
pub fn not_asked(cards: &[PullCard]) -> Vec<PullState> {
    askable(cards).map(|(url, _)| PullState { url: url.into(), state: "not_asked".into(), error: None }).collect()
}

/// Runs the real `gh` like `delivery::RealGh` (same binary lookup and `PATH`)
/// but gives up after `GH_LIMIT`. The one production construction site.
pub struct TimedGh;

impl Gh for TimedGh {
    fn run(&self, args: &[String]) -> Result<String, String> {
        let mut cmd = std::process::Command::new(crate::tools::resolve_tool_bin("gh"));
        cmd.args(args).env("PATH", crate::tools::child_path());
        run_limited(cmd, GH_LIMIT)
    }
}

/// Every readable PR record under each component's `.mezkaa/features/`.
pub fn load_saved(paths: &[String]) -> Vec<SavedPr> {
    let mut out = Vec::new();
    for p in paths {
        let root = Path::new(p);
        let own_repo = crate::git::remote_url(root).ok().and_then(|u| delivery::repo_slug(&u));
        let Ok(rd) = std::fs::read_dir(root.join(".mezkaa").join("features")) else { continue };
        let mut files: Vec<_> = rd.flatten().collect();
        files.sort_by_key(|e| e.file_name());
        for e in files {
            let name = e.file_name();
            let Some(slug) = name.to_str().and_then(|n| n.strip_suffix(".json")) else { continue };
            let Some(record) = delivery::load_pr_record(root, slug) else { continue };
            let modified_ms = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_millis() as u64);
            out.push(SavedPr { slug: slug.to_string(), record, own_repo: own_repo.clone(), modified_ms });
        }
    }
    out
}

/// Every run of `root`, oldest first.
pub fn load_runs(root: &Path) -> Vec<Vec<TimelineEvent>> {
    crate::timeline::sessions(root).iter().rev().map(|id| crate::timeline::read(root, id)).collect()
}

/// The cards of a project's component paths (`repos` are their `owner/name`s).
pub fn cards_for(paths: &[String], repos: &[String]) -> Vec<PullCard> {
    let Some(first) = paths.first() else { return Vec::new() };
    let root = Path::new(first);
    let incidents = root.join(".mezkaa/incidents");
    let report_for = |feature: &str| crate::attention::pr_incident(&incidents, feature).map(|p| p.to_string_lossy().into_owned());
    build(&load_saved(paths), &load_runs(root), repos, &report_for)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delivery::{Gh, PrRecord, PrTicket};
    use crate::timeline::TimelineEvent;
    use serde_json::json;
    use std::cell::RefCell;

    fn ev(ts: u64, kind: &str, detail: serde_json::Value) -> TimelineEvent {
        TimelineEvent { ts_ms: ts, kind: kind.into(), story: None, engine: None, detail }
    }
    fn opened(ts: u64, feature: &str, url: &str, reason: &str) -> TimelineEvent {
        ev(ts, "pr_opened", json!({"feature": feature, "url": url, "reason": reason}))
    }
    fn rec(url: &str, base: &str) -> PrRecord {
        PrRecord { component: "web".into(), repo: "o/r".into(), url: url.into(), base: base.into(), incomplete: false, tickets: vec![], title: String::new(), body_rest: String::new(), body_hash: String::new(), default_base: String::new() }
    }
    fn saved(slug: &str, record: PrRecord, own: Option<&str>, modified_ms: u64) -> SavedPr {
        SavedPr { slug: slug.into(), record, own_repo: own.map(String::from), modified_ms }
    }
    fn no_report(_: &str) -> Option<String> {
        None
    }
    fn repos(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }
    fn tk(id: &str) -> PrTicket {
        PrTicket { id: id.into(), title: format!("t {id}"), parked: None }
    }

    #[test]
    fn state_argv_is_a_read_only_view() {
        let a = state_argv("https://github.com/o/r/pull/9", "o/r");
        let want: Vec<String> =
            ["pr", "view", "https://github.com/o/r/pull/9", "--repo", "o/r", "--json", "state,isDraft"].iter().map(|s| s.to_string()).collect();
        assert_eq!(a, want);
        for bad in ["merge", "edit", "ready", "close", "comment", "create"] {
            assert!(!a.iter().any(|x| x == bad), "{bad}");
        }
    }

    #[test]
    fn parse_state_reads_the_four_states() {
        assert_eq!(parse_state(r#"{"state":"OPEN","isDraft":false}"#), Ok("open"));
        assert_eq!(parse_state(r#"{"state":"OPEN","isDraft":true}"#), Ok("draft"));
        assert_eq!(parse_state(r#"{"state":"MERGED","isDraft":false}"#), Ok("merged"));
        assert_eq!(parse_state(r#"{"state":"CLOSED","isDraft":false}"#), Ok("closed"));
        assert!(parse_state("{}").is_err());
        assert!(parse_state("not json").is_err());
        assert!(parse_state(r#"{"state":"WEIRD","isDraft":false}"#).is_err());
    }

    #[test]
    fn a_record_and_its_event_are_one_row() {
        let s = [saved("login", rec("https://github.com/o/r/pull/9", "main"), Some("o/r"), 50)];
        let runs = vec![vec![opened(100, "Login", "https://github.com/O/R/pull/9", "web")]];
        let cards = build(&s, &runs, &repos(&["o/r"]), &no_report);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].rows.len(), 1);
        assert_eq!(cards[0].rows[0].number, Some(9));
        assert_eq!(cards[0].rows[0].base.as_deref(), Some("main"));
        assert_eq!(cards[0].opened_ms, Some(100));
        assert_eq!(cards[0].feature, "Login");
    }

    #[test]
    fn history_alone_lists_the_pr() {
        let t = "https://github.com/BugSquad/tidepool/pull/1";
        let c = "https://github.com/BugSquad/tidepool/pull/2";
        let runs = vec![
            vec![opened(10, "Dogfood-test", t, "tidepool"), opened(11, "Dogfood-check", c, "tidepool")],
            vec![opened(20, "Dogfood-test", t, "tidepool"), opened(21, "Dogfood-test", t, "tidepool")],
            vec![ev(30, "pr_opened", json!({"feature":"Dogfood-check","url":c,"reason":"tidepool","verdict":"updated"}))],
        ];
        let cards = build(&[], &runs, &repos(&["BugSquad/tidepool"]), &no_report);
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].feature, "Dogfood-check");
        assert_eq!(cards[1].feature, "Dogfood-test");
        for card in &cards {
            assert_eq!(card.rows.len(), 1);
            let r = &card.rows[0];
            assert_eq!(r.base, None);
            assert_eq!(r.incomplete, None);
            assert_eq!(r.repo.as_deref(), Some("BugSquad/tidepool"));
            assert_eq!(r.component, "tidepool");
            assert!(!r.unrecognised);
        }
        assert_eq!(cards[0].rows[0].number, Some(2));
        assert_eq!(cards[0].opened_ms, Some(11));
        assert_eq!(cards[0].touched_ms, 30);
    }

    #[test]
    fn a_record_naming_another_repos_pr_is_unrecognised() {
        let s = [saved("login", rec("https://github.com/o/other/pull/3", "main"), Some("o/r"), 5)];
        let cards = build(&s, &[], &repos(&["o/r", "o/other"]), &no_report);
        let r = &cards[0].rows[0];
        assert!(r.unrecognised);
        assert_eq!(r.url, None);
        assert_eq!(r.repo, None);
        assert_eq!(r.number, None);
        assert_eq!(r.base.as_deref(), Some("main"));
        assert_eq!(r.component, "web");
        assert_eq!(cards[0].feature, "login");
        assert_eq!(cards[0].opened_ms, Some(5));
        let none = [saved("login", rec("https://github.com/o/r/pull/3", "main"), None, 5)];
        assert!(build(&none, &[], &repos(&["o/r"]), &no_report)[0].rows[0].unrecognised);
    }

    #[test]
    fn a_trusted_record_uses_the_components_own_repo_not_its_repo_field() {
        let mut r = rec("https://github.com/o/r/pull/7", "main");
        r.repo = "evil/x".into();
        let s = [saved("login", r, Some("o/r"), 1)];
        let cards = build(&s, &[], &repos(&["o/r"]), &no_report);
        let row = &cards[0].rows[0];
        assert!(!row.unrecognised);
        assert_eq!(row.repo.as_deref(), Some("o/r"));
        let gh = FakeGh { calls: RefCell::new(vec![]), answer: Ok(r#"{"state":"OPEN","isDraft":false}"#.into()) };
        states(&cards, &gh);
        assert_eq!(gh.calls.borrow().as_slice(), &[state_argv("https://github.com/o/r/pull/7", "o/r")]);
        assert!(!gh.calls.borrow()[0].iter().any(|a| a.contains("evil")));
    }

    #[test]
    fn a_history_link_outside_the_project_is_unrecognised() {
        let runs = vec![vec![opened(1, "Login", "https://github.com/evil/x/pull/1", "web")]];
        let cards = build(&[], &runs, &repos(&["o/r"]), &no_report);
        assert_eq!(cards[0].rows.len(), 1);
        let r = &cards[0].rows[0];
        assert!(r.unrecognised);
        assert_eq!((r.url.clone(), r.repo.clone(), r.number), (None, None, None));
    }

    #[test]
    fn a_stacked_pr_says_what_to_merge_first() {
        let s = [
            saved("login", rec("https://github.com/o/r/pull/1", "main"), Some("o/r"), 1),
            saved("profile", rec("https://github.com/o/r/pull/2", "feature/login"), Some("o/r"), 2),
            saved("pay", rec("https://github.com/o/r/pull/3", "feature/payments"), Some("o/r"), 3),
        ];
        let runs = vec![vec![opened(10, "Login", "https://github.com/o/r/pull/1", "web")]];
        let cards = build(&s, &runs, &repos(&["o/r"]), &no_report);
        let row = |slug: &str| cards.iter().find(|c| c.slug == slug).unwrap().rows[0].clone();
        assert_eq!(row("profile").merge_after.as_deref(), Some("Login"));
        assert_eq!(row("pay").merge_after.as_deref(), Some("feature/payments"));
        assert_eq!(row("login").merge_after, None);
    }

    #[test]
    fn tickets_come_from_the_record_then_the_newest_event() {
        let mut r1 = rec("https://github.com/o/r/pull/1", "main");
        r1.tickets = vec![tk("A-1")];
        let s = [saved("login", r1, Some("o/r"), 1)];
        let runs = vec![vec![ev(5, "pr_opened", json!({"feature":"Login","url":"https://github.com/o/r/pull/1","reason":"web","tickets":[{"id":"E-1","title":"e"}]}))]];
        assert_eq!(build(&s, &runs, &repos(&["o/r"]), &no_report)[0].tickets, vec![tk("A-1")]);

        let runs = vec![
            vec![ev(5, "pr_opened", json!({"feature":"Pay","url":"https://github.com/o/r/pull/2","reason":"web","tickets":[{"id":"OLD","title":"o"}]}))],
            vec![ev(9, "pr_opened", json!({"feature":"Pay","url":"https://github.com/o/r/pull/2","reason":"web","tickets":[{"id":"NEW","title":"n"}]}))],
        ];
        let c = build(&[], &runs, &repos(&["o/r"]), &no_report);
        assert_eq!(c[0].tickets[0].id, "NEW");
        let bare = vec![vec![opened(1, "Bare", "https://github.com/o/r/pull/4", "web")]];
        assert!(build(&[], &bare, &repos(&["o/r"]), &no_report)[0].tickets.is_empty());
    }

    #[test]
    fn a_failure_counts_only_in_the_newest_run() {
        let url = "https://github.com/o/r/pull/1";
        let failed = |ts, why: &str| ev(ts, "pr_failed", json!({"feature":"Login","reason":why}));
        let old = vec![vec![opened(1, "Login", url, "web"), failed(2, "old")], vec![opened(3, "Login", url, "web")]];
        assert_eq!(build(&[], &old, &repos(&["o/r"]), &no_report)[0].failed, None);

        let new = vec![vec![opened(1, "Login", url, "web")], vec![failed(5, "first"), failed(6, "second")]];
        let cards = build(&[], &new, &repos(&["o/r"]), &|f| (f == "Login").then(|| "/x/pr-login.md".to_string()));
        assert_eq!(cards[0].failed, Some(PullFailure { reason: "second".into(), report: Some("/x/pr-login.md".into()) }));
    }

    #[test]
    fn a_feature_that_only_failed_is_a_card_without_rows() {
        let runs = vec![vec![ev(5, "pr_failed", json!({"feature":"Login Page","reason":"no auth"}))]];
        let cards = build(&[], &runs, &[], &no_report);
        assert_eq!(cards.len(), 1);
        assert!(cards[0].rows.is_empty());
        assert_eq!(cards[0].feature, "Login Page");
        assert_eq!(cards[0].opened_ms, None);
        assert_eq!(cards[0].touched_ms, 5);
        assert!(cards[0].failed.is_some());
    }

    #[test]
    fn events_without_a_feature_or_url_are_skipped() {
        let runs = vec![vec![
            ev(1, "pr_opened", json!({"url":"https://github.com/o/r/pull/1"})),
            ev(2, "pr_opened", json!({"feature":"X"})),
        ]];
        assert!(build(&[], &runs, &repos(&["o/r"]), &no_report).is_empty());
    }

    #[test]
    fn cards_are_newest_touched_first() {
        let s = [saved("old", rec("https://github.com/o/r/pull/1", "main"), Some("o/r"), 10)];
        let runs = vec![vec![
            opened(50, "Mid", "https://github.com/o/r/pull/2", "web"),
            ev(90, "pr_skipped", json!({"feature":"Mid"})),
            opened(70, "Late", "https://github.com/o/r/pull/3", "web"),
        ]];
        let cards = build(&s, &runs, &repos(&["o/r"]), &no_report);
        let names: Vec<&str> = cards.iter().map(|c| c.feature.as_str()).collect();
        assert_eq!(names, vec!["Mid", "Late", "old"]);
    }

    struct FakeGh {
        calls: RefCell<Vec<Vec<String>>>,
        answer: Result<String, String>,
    }
    impl Gh for FakeGh {
        fn run(&self, args: &[String]) -> Result<String, String> {
            self.calls.borrow_mut().push(args.to_vec());
            self.answer.clone()
        }
    }
    fn two_row_cards() -> Vec<PullCard> {
        let s = [
            saved("a", rec("https://github.com/o/r/pull/1", "main"), Some("o/r"), 1),
            saved("b", rec("https://github.com/o/other/pull/2", "main"), Some("o/r"), 0),
        ];
        build(&s, &[], &repos(&["o/r"]), &no_report)
    }

    #[test]
    fn states_asks_only_about_trusted_links() {
        let gh = FakeGh { calls: RefCell::new(vec![]), answer: Ok(r#"{"state":"OPEN","isDraft":true}"#.into()) };
        let out = states(&two_row_cards(), &gh);
        assert_eq!(gh.calls.borrow().len(), 1);
        assert_eq!(gh.calls.borrow()[0], state_argv("https://github.com/o/r/pull/1", "o/r"));
        assert_eq!(out, vec![PullState { url: "https://github.com/o/r/pull/1".into(), state: "draft".into(), error: None }]);
    }

    #[test]
    fn a_failed_call_is_unknown_with_the_first_error_line() {
        let gh = FakeGh { calls: RefCell::new(vec![]), answer: Err("HTTP 401: Bad credentials\nmore".into()) };
        let out = states(&two_row_cards(), &gh);
        assert_eq!(out[0].state, "unknown");
        assert_eq!(out[0].error.as_deref(), Some("HTTP 401: Bad credentials"));
        let junk = FakeGh { calls: RefCell::new(vec![]), answer: Ok("garbage".into()) };
        let out = states(&two_row_cards(), &junk);
        assert_eq!(out[0].state, "unknown");
        assert!(out[0].error.is_some());
    }

    #[test]
    fn not_asked_lists_the_same_links() {
        let out = not_asked(&two_row_cards());
        assert_eq!(out, vec![PullState { url: "https://github.com/o/r/pull/1".into(), state: "not_asked".into(), error: None }]);
    }

    #[test]
    fn a_slow_command_is_killed_and_reports_a_timeout() {
        let mut cmd = std::process::Command::new("sleep");
        cmd.arg("30");
        let started = std::time::Instant::now();
        let err = run_limited(cmd, std::time::Duration::from_millis(300)).unwrap_err();
        assert!(err.contains("timed out"), "{err}");
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }

    #[test]
    fn a_fast_command_returns_its_output_and_a_failing_one_its_error() {
        let mut ok = std::process::Command::new("echo");
        ok.arg("hi");
        assert_eq!(run_limited(ok, std::time::Duration::from_secs(5)), Ok("hi".to_string()));
        let mut bad = std::process::Command::new("sh");
        bad.args(["-c", "echo nope >&2; exit 3"]);
        assert_eq!(run_limited(bad, std::time::Duration::from_secs(5)), Err("nope".to_string()));
    }
}
