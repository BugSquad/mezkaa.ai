//! The Notifications list: the current "needs you" items and the stored notices
//! merged into two groups, "Needs you" and "Earlier". Pure: no I/O, no clock.
//! A need folds in the stored notice that backs it; every other stored notice
//! lands in Earlier. It does not read or write files, and it does not decide
//! what a need is (`attention`). A row also carries what its stored notice
//! offers as an answer (`answers::offered`) and the answer it was given.

use std::collections::HashMap;

use serde::Serialize;

use crate::answers::{offered, Answered, Kind};
use crate::attention::NeedsYouItem;
use crate::timeline::{notice_feature, notice_kind, Notification};

/// One row of the Notifications list.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Notice {
    pub id: String,
    pub kind: String,
    pub ts_ms: Option<u64>,
    pub title: String,
    pub reason: String,
    pub tried: Vec<String>,
    pub what_to_do: Vec<String>,
    pub report: Option<String>,
    pub story: Option<String>,
    pub story_file: Option<String>,
    pub component_path: Option<String>,
    pub feature: Option<String>,
    pub url: Option<String>,
    pub session: Option<String>,
    pub unread: bool,
    pub settled: bool,
    /// The stored notices this row stands for (what "mark read" touches).
    pub stored_ids: Vec<String>,
    /// The answers the stored notice offers (`answers::offered`): empty for a
    /// need with no stored notice, one that waits for another ticket, or an
    /// answered one.
    pub offer_kinds: Vec<Kind>,
    /// The folder an "Allow once" would open, as the stored notice names it.
    pub allow_path: Option<String>,
    /// The parked tickets this one waits for.
    pub waits_for: Vec<String>,
    /// The answer a stored notice carries.
    pub answered: Option<Answered>,
    /// Whether "Start again" is offered (`answer_run::may_start_again`). Set by
    /// the caller, which knows the run state; `merge` leaves it false.
    pub can_start_again: bool,
    /// Set when the row can be dismissed (`NeedsYouItem::dismiss_key`); an Earlier row has none.
    pub dismiss_key: Option<String>,
}

/// The two groups of the list.
#[derive(Serialize, Default, Debug)]
pub struct Notices {
    pub needs: Vec<Notice>,
    pub earlier: Vec<Notice>,
}

/// `<component>/.mezkaa/stories/<name>` gives `<component>`; anything else `None`.
pub fn component_of_story_file(file: &str) -> Option<String> {
    let (dir, _name) = file.rsplit_once('/')?;
    let comp = dir.strip_suffix("/.mezkaa/stories")?;
    (!comp.is_empty()).then(|| comp.to_string())
}

fn need_kind(n: &NeedsYouItem) -> &'static str {
    match n.kind.as_str() {
        "parked" => "parked",
        "stopped" => "run_stopped",
        _ => "pr_failed",
    }
}

/// The newest stored notice backing `need`.
fn backing<'a>(need: &NeedsYouItem, stored: &'a [Notification], last_end_ms: Option<u64>) -> Option<&'a Notification> {
    let kind = need_kind(need);
    let slug = need.feature.as_deref().map(crate::features::feature_slug);
    stored
        .iter()
        .filter(|n| notice_kind(n) == kind)
        .filter(|n| match kind {
            "parked" => Some(n.story.as_str()) == need.story.as_deref(),
            "run_stopped" => last_end_ms.is_some_and(|end| n.ts_ms >= end),
            _ => notice_feature(n).map(|f| crate::features::feature_slug(&f)) == slug,
        })
        .max_by_key(|n| n.ts_ms)
}

/// Fill the fields both groups share: the ticket's file and component, the trusted link.
fn decorate(n: &mut Notice, story_files: &HashMap<String, String>, link: Option<&str>, trusted: &dyn Fn(&str) -> bool) {
    if let Some(file) = n.story.as_ref().and_then(|s| story_files.get(s)) {
        n.story_file = Some(file.clone());
        n.component_path = component_of_story_file(file);
    }
    n.url = link.filter(|u| trusted(u)).map(String::from);
}

pub fn merge(
    needs: &[NeedsYouItem],
    stored: &[Notification],
    last_end_ms: Option<u64>,
    story_files: &HashMap<String, String>,
    trusted: &dyn Fn(&str) -> bool,
) -> Notices {
    let mut out = Notices::default();
    let mut used: Vec<&str> = Vec::new();
    for need in needs {
        let back = backing(need, stored, last_end_ms);
        if let Some(b) = back {
            used.push(&b.id);
        }
        let mut what_to_do = vec![need.what_to_do.clone()];
        if let Some(b) = back {
            what_to_do.extend(b.options.iter().filter(|o| **o != need.what_to_do).cloned());
        }
        let mut n = Notice {
            id: need.id.clone(),
            kind: need_kind(need).into(),
            ts_ms: back.map(|b| b.ts_ms),
            title: need.title.clone(),
            reason: back.map(|b| b.reason.clone()).unwrap_or_default(),
            tried: back.map(|b| b.tried.clone()).unwrap_or_default(),
            what_to_do,
            report: need.report.clone(),
            story: need.story.clone(),
            story_file: None,
            component_path: None,
            feature: need.feature.clone(),
            url: None,
            // A stopped run's need names its run (`need:stopped:<run id>`).
            session: back.and_then(|b| b.session.clone()).or_else(|| {
                need.id.strip_prefix("need:stopped:").filter(|_| need.kind == "stopped").map(String::from)
            }),
            unread: false,
            settled: false,
            stored_ids: back.map(|b| vec![b.id.clone()]).unwrap_or_default(),
            offer_kinds: back.map(offered).unwrap_or_default(),
            allow_path: back.and_then(|b| b.allow_path.clone()),
            waits_for: back.map(|b| b.waits_for.clone()).unwrap_or_default(),
            answered: back.and_then(|b| b.answered.clone()),
            can_start_again: false,
            dismiss_key: need.dismiss_key.clone(),
        };
        decorate(&mut n, story_files, back.and_then(|b| b.url.as_deref()), trusted);
        out.needs.push(n);
    }
    let mut rest: Vec<&Notification> = stored.iter().filter(|n| !used.contains(&n.id.as_str())).collect();
    rest.sort_by_key(|n| std::cmp::Reverse(n.ts_ms));
    for s in rest {
        let kind = notice_kind(s);
        let settled = matches!(kind, "parked" | "run_stopped" | "pr_failed");
        let mut n = Notice {
            id: s.id.clone(),
            kind: kind.into(),
            ts_ms: Some(s.ts_ms),
            title: if kind == "parked" { format!("{} parked", s.story) } else { s.title.clone() },
            reason: s.reason.clone(),
            tried: s.tried.clone(),
            what_to_do: s.options.clone(),
            report: s.report.clone(),
            story: (!s.story.is_empty()).then(|| s.story.clone()),
            story_file: None,
            component_path: None,
            feature: notice_feature(s),
            url: None,
            session: s.session.clone(),
            unread: !s.read && !settled,
            settled,
            stored_ids: vec![s.id.clone()],
            // An older park of a ticket (settled) is no longer answered.
            offer_kinds: if settled { Vec::new() } else { offered(s) },
            allow_path: s.allow_path.clone(),
            waits_for: s.waits_for.clone(),
            answered: s.answered.clone(),
            can_start_again: false,
            dismiss_key: None,
        };
        decorate(&mut n, story_files, s.url.as_deref(), trusted);
        out.earlier.push(n);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attention::NeedsYouItem;
    use crate::timeline::Notification;
    use std::collections::HashMap;

    fn need(kind: &str, story: &str, feature: &str) -> NeedsYouItem {
        let (id, story, feature) = match kind {
            "parked" => (format!("need:parked:{story}"), Some(story.to_string()), None),
            "stopped" => ("need:stopped:run1".to_string(), None, None),
            _ => (format!("need:pr:{}", crate::features::feature_slug(feature)), None, Some(feature.to_string())),
        };
        let dismiss_key = (kind != "parked").then(|| format!("key:{id}"));
        NeedsYouItem { id, kind: kind.into(), story, feature, title: format!("{kind} title"), what_to_do: "A".into(), report: Some("/r.md".into()), dismiss_key }
    }

    fn stored(id: &str, ts: u64, kind: &str, story: &str, title: &str, read: bool) -> Notification {
        Notification {
            id: id.into(),
            ts_ms: ts,
            story: story.into(),
            title: title.into(),
            reason: format!("why {id}"),
            tried: vec!["1 fix round".into()],
            options: vec!["A".into(), "B".into()],
            read,
            report: None,
            kind: kind.into(),
            feature: None,
            url: None,
            session: Some("sess".into()),
            allow_path: None,
            engines: vec![],
            waits_for: vec![],
            answered: None,
            unfinished: vec![],
        }
    }

    fn go(needs: &[NeedsYouItem], st: &[Notification], end: Option<u64>) -> Notices {
        merge(needs, st, end, &HashMap::new(), &|_| true)
    }

    #[test]
    fn a_parked_need_folds_its_newest_park_notice() {
        let st = [stored("n100", 100, "parked", "S1", "t", false), stored("n200", 200, "parked", "S1", "t", false)];
        let r = go(&[need("parked", "S1", "")], &st, None);
        assert_eq!(r.needs.len(), 1);
        let n = &r.needs[0];
        assert_eq!(n.ts_ms, Some(200));
        assert_eq!(n.tried, vec!["1 fix round"]);
        assert_eq!(n.what_to_do, vec!["A", "B"]);
        assert_eq!(n.stored_ids, vec!["n200"]);
        assert_eq!(n.id, "need:parked:S1");
        assert!(!n.unread && !n.settled);
    }

    #[test]
    fn an_older_park_of_a_reparked_ticket_is_settled() {
        let st = [stored("n100", 100, "parked", "S1", "t", false), stored("n200", 200, "parked", "S1", "t", false)];
        let r = go(&[need("parked", "S1", "")], &st, None);
        assert_eq!(r.earlier.len(), 1);
        assert_eq!(r.earlier[0].id, "n100");
        assert!(r.earlier[0].settled);
        assert!(!r.earlier[0].unread);
        assert_eq!(r.earlier[0].title, "S1 parked");
    }

    #[test]
    fn a_need_without_a_stored_notice_still_shows() {
        let r = go(&[need("parked", "S1", "")], &[], None);
        assert_eq!(r.needs.len(), 1);
        assert!(r.needs[0].tried.is_empty());
        assert!(r.needs[0].stored_ids.is_empty());
        assert_eq!(r.needs[0].ts_ms, None);
    }

    #[test]
    fn a_stopped_need_takes_the_notice_written_at_or_after_the_runs_end() {
        let st = [stored("n400", 400, "run_stopped", "", "Mezkaa stopped", false), stored("n510", 510, "run_stopped", "", "Mezkaa stopped", false)];
        let r = go(&[need("stopped", "", "")], &st, Some(500));
        assert_eq!(r.needs[0].stored_ids, vec!["n510"]);
        assert_eq!(r.earlier.len(), 1);
        assert_eq!(r.earlier[0].id, "n400");
        assert!(r.earlier[0].settled);
        let none = go(&[need("stopped", "", "")], &st, None);
        assert!(none.needs[0].stored_ids.is_empty());
        assert_eq!(none.earlier.len(), 2);
    }

    #[test]
    fn a_stopped_need_without_a_notice_opens_its_own_run() {
        let mut n = need("stopped", "", "");
        n.id = "need:stopped:20261119-025923".into();
        let r = go(&[n], &[], Some(500));
        assert_eq!(r.needs[0].session.as_deref(), Some("20261119-025923"));
        let st = [stored("n510", 510, "run_stopped", "", "Mezkaa stopped", false)];
        let backed = go(&[need("stopped", "", "")], &st, Some(500));
        assert_eq!(backed.needs[0].session.as_deref(), Some("sess"));
        assert_eq!(go(&[need("parked", "S1", "")], &[], None).needs[0].session, None);
    }

    #[test]
    fn an_old_pr_failed_line_backs_its_need_by_the_feature_in_its_title() {
        let st = [stored("p1", 50, "", "", "The PR for Maps v2 did not open", false)];
        let r = go(&[need("pr_failed", "", "Maps v2")], &st, None);
        assert_eq!(r.needs[0].stored_ids, vec!["p1"]);
        assert!(r.earlier.is_empty());
    }

    #[test]
    fn news_is_unread_until_read_and_a_settled_need_is_never_unread() {
        let st = [
            stored("a", 1, "pr_ready", "", "PR ready: X", false),
            stored("b", 2, "pr_ready", "", "PR ready: Y", true),
            stored("c", 3, "parked", "S9", "t", false),
        ];
        let r = go(&[], &st, None);
        let by = |id: &str| r.earlier.iter().find(|n| n.id == id).unwrap().clone();
        assert!(by("a").unread);
        assert!(!by("b").unread);
        assert!(by("c").settled);
        assert!(!by("c").unread);
    }

    #[test]
    fn earlier_is_newest_first() {
        let st = [stored("a", 1, "news", "", "x", true), stored("c", 3, "news", "", "x", true), stored("b", 2, "news", "", "x", true)];
        let ids: Vec<_> = go(&[], &st, None).earlier.into_iter().map(|n| n.id).collect();
        assert_eq!(ids, vec!["c", "b", "a"]);
    }

    #[test]
    fn a_link_is_kept_only_when_trusted() {
        let mut a = stored("a", 1, "pr_ready", "", "x", true);
        a.url = Some("https://github.com/o/tidepool/pull/1".into());
        let mut b = stored("b", 2, "pr_ready", "", "x", true);
        b.url = Some("https://github.com/o/other/pull/1".into());
        let r = merge(&[], &[a, b], None, &HashMap::new(), &|u| u.contains("/tidepool/"));
        let by = |id: &str| r.earlier.iter().find(|n| n.id == id).unwrap().url.clone();
        assert!(by("a").is_some());
        assert!(by("b").is_none());
    }

    #[test]
    fn the_ticket_file_and_component_come_from_the_story_index() {
        let files = HashMap::from([("S1".to_string(), "/p/app/.mezkaa/stories/S1.md".to_string())]);
        let st = [stored("a", 1, "parked", "S1", "t", false), stored("b", 2, "parked", "S2", "t", false)];
        let r = merge(&[], &st, None, &files, &|_| true);
        let by = |id: &str| r.earlier.iter().find(|n| n.id == id).unwrap().clone();
        assert_eq!(by("a").story_file.as_deref(), Some("/p/app/.mezkaa/stories/S1.md"));
        assert_eq!(by("a").component_path.as_deref(), Some("/p/app"));
        assert_eq!(by("b").story_file, None);
        assert_eq!(by("b").component_path, None);
    }

    #[test]
    fn the_answer_fields_are_filled_from_the_stored_notice() {
        let mut p = stored("n1", 100, "parked", "S1", "t", false);
        p.allow_path = Some("/cache/x".into());
        p.engines = vec!["codex".into()];
        p.waits_for = vec!["S0".into()];
        let r = go(&[need("parked", "S1", "")], &[p.clone()], None);
        let n = &r.needs[0];
        assert_eq!(n.allow_path.as_deref(), Some("/cache/x"));
        assert_eq!(n.waits_for, vec!["S0"]);
        // It waits for another ticket, so it offers nothing.
        assert!(n.offer_kinds.is_empty());
        assert!(n.answered.is_none());
        assert!(!n.can_start_again);

        p.waits_for.clear();
        let r = go(&[need("parked", "S1", "")], &[p.clone()], None);
        assert_eq!(
            r.needs[0].offer_kinds,
            vec![crate::answers::Kind::Retry, crate::answers::Kind::Allow, crate::answers::Kind::Engine("codex".into())]
        );

        p.answered = Some(crate::answers::Answered {
            kind: crate::answers::Kind::Retry,
            note: Some("x".into()),
            from: crate::answers::Source::Telegram,
            ts_ms: 7,
        });
        let r = go(&[], &[p], None);
        let e = &r.earlier[0];
        assert!(e.offer_kinds.is_empty());
        assert_eq!(e.answered.as_ref().map(|a| a.ts_ms), Some(7));
    }

    /// Only a parked ticket's row carries answers: a stopped run's need, a
    /// failed PR's need, and every other notice in Earlier carry none.
    #[test]
    fn a_row_that_is_not_a_parked_ticket_carries_no_answers() {
        let st = [
            stored("s", 510, "run_stopped", "", "Mezkaa stopped", false),
            stored("p", 50, "pr_failed", "", "The PR for Maps did not open", false),
        ];
        let r = go(&[need("stopped", "", ""), need("pr_failed", "", "Maps")], &st, Some(500));
        assert_eq!(r.needs[0].stored_ids, vec!["s"]);
        assert_eq!(r.needs[1].stored_ids, vec!["p"]);
        for n in &r.needs {
            assert!(n.offer_kinds.is_empty(), "{}: {:?}", n.kind, n.offer_kinds);
        }
        let earlier = [
            stored("a", 1, "run_stopped", "", "Mezkaa stopped", false),
            stored("b", 2, "pr_ready", "", "PR ready: X", false),
            stored("c", 3, "run_finished", "", "Run finished", false),
            stored("d", 4, "red_base", "", "The base is already red", false),
            stored("e", 5, "machine_paused", "", "app can't run its checks", false),
            stored("f", 6, "news", "", "x", false),
        ];
        let r = go(&[], &earlier, None);
        assert_eq!(r.earlier.len(), 6);
        for n in &r.earlier {
            assert!(n.offer_kinds.is_empty(), "{}: {:?}", n.kind, n.offer_kinds);
        }
    }

    #[test]
    fn a_need_with_no_stored_notice_offers_nothing() {
        let r = go(&[need("parked", "S1", "")], &[], None);
        let n = &r.needs[0];
        assert!(n.offer_kinds.is_empty());
        assert_eq!(n.allow_path, None);
        assert!(n.waits_for.is_empty());
        assert!(n.answered.is_none());
        assert!(!n.can_start_again);
    }

    #[test]
    fn component_of_story_file_wants_the_stories_folder() {
        assert_eq!(component_of_story_file("/p/app/.mezkaa/stories/S1.md").as_deref(), Some("/p/app"));
        assert_eq!(component_of_story_file("/p/app/S1.md"), None);
    }

    #[test]
    fn dismiss_key_is_copied_from_the_need_and_absent_in_earlier() {
        let needs = [need("parked", "S1", ""), need("stopped", "", "")];
        let st = [stored("n9", 5, "pr_failed", "", "old", false)];
        let out = go(&needs, &st, None);
        assert_eq!(out.needs[0].dismiss_key, None);
        assert_eq!(out.needs[1].dismiss_key.as_deref(), Some("key:need:stopped:run1"));
        assert!(out.earlier.iter().all(|n| n.dismiss_key.is_none()));
    }
}
