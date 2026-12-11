//! The PR description's top sections: what a PR summary run answered, its stored outcome and the
//! text built from them. Pure but for `load`, `save` and `ticket_text`, which read or write one
//! file each. It takes no lock, starts nothing and never reads the clock (`at_ms` comes from the
//! caller).
//!
//! The engine's answer is data: only the last `mezkaa-pr-summary` block is read, every field is
//! cleaned and capped, and every engine-written field reaches the body only through
//! `feedback::plain` (no mention, issue link, link, picture, heading or HTML).

use crate::delivery::{inert, one_line};
use crate::feedback::plain;
use crate::roadmap::{clean, read_fenced};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub const BLOCK: &str = "mezkaa-pr-summary";
const CHANGED_MAX: usize = 8;
const NOT_DONE_MAX: usize = 5;
const LINE_MAX: usize = 300;
const WHY_MAX: usize = 600;
const STEPS_MIN: usize = 1;
const STEPS_MAX: usize = 6;
const SENTENCE_MAX: usize = 300;

pub const WRITING_LINE: &str = "_Writing the description…_";
pub const SCENARIO_LABEL: &str = "_Written by Mezkaa from this PR's diff. Check it against the code._";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TestStep {
    #[serde(rename = "do")]
    pub act: String,
    pub expect: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SummaryFields {
    pub changed: Vec<String>,
    pub why: String,
    pub test: Vec<TestStep>,
    pub not_done: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Outcome {
    Written(SummaryFields),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StoredSummary {
    pub head: String,
    pub engine: String,
    pub at_ms: u64,
    pub outcome: Outcome,
}

fn text_list(v: &Value, max: usize) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str())
                .map(|s| clean(&one_line(s), LINE_MAX))
                .filter(|s| !s.is_empty())
                .take(max)
                .collect()
        })
        .unwrap_or_default()
}

/// The fields of the last `mezkaa-pr-summary` block of `answer`, cleaned and capped, or the
/// reason in words why the answer cannot be used.
pub fn read_answer(answer: &str) -> Result<SummaryFields, String> {
    let v = read_fenced(answer, BLOCK)?;
    let why = clean(&one_line(v.get("why").and_then(|x| x.as_str()).unwrap_or("")), WHY_MAX);
    if why.is_empty() {
        return Err(format!("the {BLOCK} block has no why"));
    }
    let changed = text_list(v.get("changed").unwrap_or(&Value::Null), CHANGED_MAX);
    if changed.is_empty() {
        return Err(format!("the {BLOCK} block lists nothing under changed"));
    }
    let mut test: Vec<TestStep> = v
        .get("test")
        .and_then(|x| x.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|s| {
                    let act = clean(&one_line(s.get("do")?.as_str()?), LINE_MAX);
                    let expect = clean(&one_line(s.get("expect")?.as_str()?), LINE_MAX);
                    (!act.is_empty() && !expect.is_empty()).then_some(TestStep { act, expect })
                })
                .collect()
        })
        .unwrap_or_default();
    if test.len() < STEPS_MIN {
        return Err(format!(
            "the {BLOCK} block has {} usable test steps; at least {STEPS_MIN} are needed",
            test.len()
        ));
    }
    test.truncate(STEPS_MAX);
    let not_done = text_list(v.get("not_done").unwrap_or(&Value::Null), NOT_DONE_MAX);
    Ok(SummaryFields { changed, why, test, not_done })
}

/// `<root>/.mezkaa/features/<slug>.pr-summary`: never `*.json`, which `pulls::load_saved` reads
/// as PR records.
pub fn store_path(root: &Path, slug: &str) -> PathBuf {
    root.join(".mezkaa").join("features").join(format!("{slug}.pr-summary"))
}

pub fn load(root: &Path, slug: &str) -> Option<StoredSummary> {
    let text = std::fs::read_to_string(store_path(root, slug)).ok()?;
    serde_json::from_str(&text).ok()
}

/// Written to a temp file beside the target, then renamed over it.
pub fn save(root: &Path, slug: &str, s: &StoredSummary) -> Result<(), String> {
    let path = store_path(root, slug);
    let dir = path.parent().ok_or("no folder for the summary")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let text = serde_json::to_string_pretty(s).map_err(|e| e.to_string())?;
    let tmp = dir.join(format!("{slug}.pr-summary.tmp"));
    std::fs::write(&tmp, text).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("cannot write {}: {e}", path.display())
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct TicketText {
    pub id: String,
    pub summary: String,
    pub why: String,
    pub criteria: Vec<String>,
}

/// A finished ticket's text from `<root>/.mezkaa/stories/<id>.md`. A story has no `Summary` or
/// `Why` section of its own: a ticket from the roadmap or the template carries `User Story` and
/// `Context`, so `Summary` / `User Story` and `Why` / `Context` are tried in that order
/// (`roadmap_tickets::read_paragraph`); the criteria are `stories::acceptance_criteria`.
pub fn ticket_text(root: &Path, id: &str) -> Option<TicketText> {
    if id.is_empty() || id.contains(['/', '\\']) || id.contains("..") {
        return None;
    }
    let path = root.join(".mezkaa").join("stories").join(format!("{id}.md"));
    let story = crate::stories::parse_story_file(&path).ok()?;
    let read = |heads: [&str; 2]| {
        heads
            .iter()
            .filter_map(|h| crate::roadmap_tickets::read_paragraph(&story.body, h))
            .find(|t| !t.trim().is_empty())
            .unwrap_or_default()
    };
    Some(TicketText {
        id: id.to_string(),
        summary: read(["Summary", "User Story"]),
        why: read(["Why", "Context"]),
        criteria: crate::stories::acceptance_criteria(&story.body),
    })
}

pub enum TopState<'a> {
    Summary(&'a SummaryFields),
    Writing,
    Failed(&'a str),
    Fallback,
}

/// Up to the first `. `, `! `, `? ` or line end, at most 300 characters.
fn first_sentence(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let end = [". ", "! ", "? "]
        .iter()
        .filter_map(|d| line.find(d).map(|i| i + 1))
        .min()
        .unwrap_or(line.len());
    line[..end].trim().chars().take(SENTENCE_MAX).collect()
}

fn fallback_changed(tickets: &[TicketText]) -> String {
    if tickets.is_empty() {
        return "- No finished ticket text is available.".to_string();
    }
    tickets
        .iter()
        .map(|t| {
            let s = first_sentence(&t.summary);
            if s.is_empty() {
                format!("- {}", inert(&t.id))
            } else {
                format!("- {}: {}", inert(&t.id), plain(&s))
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn fallback_why(tickets: &[TicketText]) -> String {
    let mut seen: Vec<String> = Vec::new();
    for t in tickets {
        let s = first_sentence(&t.why);
        if !s.is_empty() && !seen.contains(&s) {
            seen.push(s);
        }
    }
    if seen.is_empty() {
        return "Not stated in the tickets.".to_string();
    }
    seen.iter().map(|s| plain(s)).collect::<Vec<_>>().join(" ")
}

fn fallback_test(tickets: &[TicketText]) -> String {
    let items: Vec<String> = tickets
        .iter()
        .flat_map(|t| t.criteria.iter())
        .map(|c| format!("- [ ] {}", plain(&one_line(c))))
        .collect();
    if items.is_empty() {
        "No acceptance criteria in the tickets.".to_string()
    } else {
        items.join("\n")
    }
}

/// `## What changed`, `## Why` and `## How to test`. A real summary's `not_done` follows its
/// bullets as a `**Not done:**` list (ruling R12). `Writing` and `Failed` show the fallback
/// with their status line directly under `## What changed`; the scenario label follows the
/// steps of a real summary only.
pub fn top_sections(state: TopState, tickets: &[TicketText]) -> String {
    let (changed, why, test) = match &state {
        TopState::Summary(f) => {
            let mut changed = f.changed.iter().map(|c| format!("- {}", plain(c))).collect::<Vec<_>>().join("\n");
            if !f.not_done.is_empty() {
                let list: Vec<String> = f.not_done.iter().map(|n| format!("- {}", plain(n))).collect();
                changed.push_str(&format!("\n\n**Not done:**\n\n{}", list.join("\n")));
            }
            let steps: Vec<String> = f
                .test
                .iter()
                .enumerate()
                .map(|(i, s)| format!("{}. {} → {}", i + 1, plain(&s.act), plain(&s.expect)))
                .collect();
            (changed, plain(&f.why), format!("{}\n\n{SCENARIO_LABEL}", steps.join("\n")))
        }
        _ => (fallback_changed(tickets), fallback_why(tickets), fallback_test(tickets)),
    };
    let status = match &state {
        TopState::Writing => Some(WRITING_LINE.to_string()),
        TopState::Failed(reason) => Some(format!(
            "_Mezkaa could not write a summary for this version: {}_",
            plain(&one_line(reason))
        )),
        _ => None,
    };
    let changed = match status {
        Some(line) => format!("{line}\n\n{changed}"),
        None => changed,
    };
    format!("## What changed\n\n{changed}\n\n## Why\n\n{why}\n\n## How to test\n\n{test}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(json: &str) -> String {
        format!("text\n```{BLOCK}\n{json}\n```\n")
    }

    fn good() -> String {
        r#"{"changed":["a","b"],"why":"because","test":[{"do":"d1","expect":"e1"},{"do":"d2","expect":"e2"},{"do":"d3","expect":"e3"}],"not_done":["n"]}"#.to_string()
    }

    fn fields() -> SummaryFields {
        SummaryFields {
            changed: vec!["Adds a thing".into(), "Fixes a bug".into()],
            why: "Users asked.".into(),
            test: vec![
                TestStep { act: "Open it".into(), expect: "it opens".into() },
                TestStep { act: "Click".into(), expect: "it clicks".into() },
                TestStep { act: "Close".into(), expect: "it closes".into() },
            ],
            not_done: vec![],
        }
    }

    fn tickets() -> Vec<TicketText> {
        vec![
            TicketText {
                id: "TIDE-1".into(),
                summary: "Adds the scanner. It is fast.".into(),
                why: "Scans are slow today. More text.".into(),
                criteria: vec!["scan runs".into(), "scan stops".into()],
            },
            TicketText {
                id: "TIDE-2".into(),
                summary: "Shows the list".into(),
                why: "Scans are slow today. Different.".into(),
                criteria: vec!["list shows".into()],
            },
        ]
    }

    fn tmp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("mezkaa-prs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn reads_the_last_block_only() {
        let first = block(&good().replace("because", "first"));
        let second = block(&good().replace("because", "second"));
        let f = read_answer(&format!("{first}\n{second}")).unwrap();
        assert_eq!(f.why, "second");
        assert_eq!(f.test[0], TestStep { act: "d1".into(), expect: "e1".into() });
    }

    #[test]
    fn refuses_no_steps_takes_one_and_cuts_past_six() {
        let none = r#"{"changed":["a"],"why":"w","test":[]}"#;
        let err = read_answer(&block(none)).unwrap_err();
        assert!(err.contains("test steps"), "{err}");
        let one = r#"{"changed":["a"],"why":"w","test":[{"do":"1","expect":"1"}]}"#;
        assert_eq!(read_answer(&block(one)).unwrap().test.len(), 1);
        let steps: Vec<String> = (1..=9).map(|i| format!(r#"{{"do":"d{i}","expect":"e{i}"}}"#)).collect();
        let nine = format!(r#"{{"changed":["a"],"why":"w","test":[{}]}}"#, steps.join(","));
        let f = read_answer(&block(&nine)).unwrap();
        assert_eq!(f.test.len(), 6);
        assert_eq!(f.test[5].act, "d6");
    }

    #[test]
    fn caps_every_field() {
        let many: Vec<String> = (0..20).map(|i| format!("\"c{i}\"")).collect();
        let long = "x".repeat(50_000);
        let json = format!(
            r#"{{"changed":[{}],"why":"{long}","test":[{{"do":"{long}","expect":"e"}},{{"do":"d","expect":"e"}},{{"do":"d","expect":"e"}}],"not_done":[{}]}}"#,
            many.join(","),
            many.join(",")
        );
        let f = read_answer(&block(&json)).unwrap();
        assert_eq!(f.changed.len(), 8);
        assert_eq!(f.why.chars().count(), 600);
        assert_eq!(f.test[0].act.chars().count(), 300);
        assert_eq!(f.not_done.len(), 5);
    }

    #[test]
    fn unreadable_answer_says_why() {
        let cases = [
            "no block here".to_string(),
            format!("```{BLOCK}\n{}", good()),
            block("{not json"),
            block(r#"{"changed":["a"],"test":[]}"#),
        ];
        for c in cases {
            let e = read_answer(&c).unwrap_err();
            assert!(e.split_whitespace().count() >= 3, "{e}");
        }
    }

    #[test]
    fn top_sections_with_a_summary() {
        let f = fields();
        let out = top_sections(TopState::Summary(&f), &[]);
        assert_eq!(
            out,
            "## What changed\n\n- Adds a thing\n- Fixes a bug\n\n## Why\n\nUsers asked.\n\n## How to test\n\n1. Open it → it opens\n2. Click → it clicks\n3. Close → it closes\n\n_Written by Mezkaa from this PR's diff. Check it against the code._"
        );
    }

    /// Ruling R12: `not_done` is shown under What changed, after the bullets, as its own list,
    /// each item through `plain`.
    #[test]
    fn top_sections_show_what_was_not_done() {
        let mut f = fields();
        f.not_done = vec!["Export stays manual".into(), "@bob #4 [x](http://e)".into()];
        let out = top_sections(TopState::Summary(&f), &[]);
        assert!(
            out.starts_with(
                "## What changed\n\n- Adds a thing\n- Fixes a bug\n\n**Not done:**\n\n- Export stays manual\n- @&#8203;bob #&#8203;4 \\[x\\]\\(http://e\\)\n\n## Why\n\n"
            ),
            "{out}"
        );
        assert!(!out.contains("](http"), "{out}");
        // Nothing listed: no "Not done" line.
        assert!(!top_sections(TopState::Summary(&fields()), &[]).contains("Not done"));
    }

    #[test]
    fn engine_text_is_inert() {
        let mut f = fields();
        f.changed = vec!["## Pwn @alice #12 [x](http://e) ![i](http://e/i.png) <b>".into()];
        let out = top_sections(TopState::Summary(&f), &[]);
        assert!(!out.lines().any(|l| l.starts_with("## Pwn")), "{out}");
        assert!(out.contains("@&#8203;alice"), "{out}");
        assert!(!out.contains("](http"), "{out}");
        assert!(!out.contains("<b>"), "{out}");
    }

    #[test]
    fn fallback_uses_ticket_text() {
        let out = top_sections(TopState::Fallback, &tickets());
        assert_eq!(
            out,
            "## What changed\n\n- TIDE-1: Adds the scanner.\n- TIDE-2: Shows the list\n\n## Why\n\nScans are slow today.\n\n## How to test\n\n- [ ] scan runs\n- [ ] scan stops\n- [ ] list shows"
        );
        assert!(!out.contains("Written by Mezkaa"));
    }

    #[test]
    fn writing_and_failed_show_the_fallback_with_their_line() {
        let w = top_sections(TopState::Writing, &tickets());
        assert!(w.starts_with("## What changed\n\n_Writing the description…_\n\n- TIDE-1: Adds the scanner."), "{w}");
        let f = top_sections(TopState::Failed("it timed out"), &tickets());
        assert!(
            f.starts_with(
                "## What changed\n\n_Mezkaa could not write a summary for this version: it timed out_\n\n- TIDE-1:"
            ),
            "{f}"
        );
        assert!(!f.contains("Written by Mezkaa"));
    }

    #[test]
    fn store_round_trips_and_uses_the_pr_summary_name() {
        let root = tmp("store");
        let p = store_path(&root, "S");
        assert!(p.ends_with(".mezkaa/features/S.pr-summary"), "{p:?}");
        assert!(load(&root, "S").is_none());
        let ok = StoredSummary { head: "abc".into(), engine: "codex".into(), at_ms: 5, outcome: Outcome::Written(fields()) };
        save(&root, "S", &ok).unwrap();
        assert_eq!(load(&root, "S"), Some(ok));
        let bad = StoredSummary { head: "def".into(), engine: "codex".into(), at_ms: 6, outcome: Outcome::Failed("timed out".into()) };
        save(&root, "S", &bad).unwrap();
        assert_eq!(load(&root, "S"), Some(bad));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ticket_text_reads_the_story_file() {
        let root = tmp("ticket");
        let dir = root.join(".mezkaa/stories");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("TIDE-1.md"),
            "---\nid: TIDE-1\ntitle: T\n---\n\n## User Story\n\nAs a user I scan. More.\n\n## Context\n\nSlow today.\n\n## Acceptance Criteria\n\n- [ ] one\n- [ ] two\n",
        )
        .unwrap();
        let t = ticket_text(&root, "TIDE-1").unwrap();
        assert_eq!(t.summary, "As a user I scan. More.");
        assert_eq!(t.why, "Slow today.");
        assert_eq!(t.criteria, vec!["one", "two"]);
        assert!(ticket_text(&root, "../x").is_none());
        assert!(ticket_text(&root, "TIDE-9").is_none());
        let _ = std::fs::remove_dir_all(&root);
    }
}
