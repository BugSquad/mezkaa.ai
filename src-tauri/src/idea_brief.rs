//! The writing run's pure parts (spec §7.2): the conversation it is shown,
//! the reader of its one `mezkaa-brief` block (cleaned and capped, a missing
//! or empty stop a gap), the held brief read back, the save card built from
//! it and the rule that brings the card back without a second run. Nothing
//! here touches an engine, a store or the disk; the engine's answer is data.

use crate::chat_store::Message;
use crate::idea::{self, SaveCardView, STOPS};
use crate::roadmap::{clean, read_fenced};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// The longest conversation the writing run is given, in characters.
pub const CONVERSATION_MAX: usize = 400_000;
/// The longest writing-run prompt, in UTF-8 bytes: it goes on the engine's
/// argv, and macOS caps argv and the environment at 1,048,576 bytes together.
pub const PROMPT_MAX_BYTES: usize = 800_000;
/// The note answering a `$project-end` whose conversation is over the cap.
pub const BRIEF_TOO_LONG: &str = "This brainstorm is too long to write in one pass.";

/// True when the writing run cannot be given `conversation` in one pass:
/// over [`CONVERSATION_MAX`] characters, or a composed prompt
/// (`chat_prompt::brief_prompt`) over [`PROMPT_MAX_BYTES`] bytes. Checked
/// before any run.
pub fn too_long(state: &idea::IdeaState, conversation: &str) -> bool {
    conversation.chars().count() > CONVERSATION_MAX || crate::chat_prompt::brief_prompt(state, conversation).len() > PROMPT_MAX_BYTES
}

/// The answer block's fence name.
const BLOCK: &str = "mezkaa-brief";
const NAME_MAX: usize = 80;
const PITCH_MAX: usize = 300;
const STOP_MAX: usize = 6000;
const ITEM_MAX: usize = 300;
const CHECKS_MAX: usize = 20;
const QUESTIONS_MAX: usize = 30;

/// The brief as Mezkaa holds it: every text cleaned and capped.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Brief {
    pub name: String,
    pub pitch: String,
    /// Every stop's text, by key; none empty.
    pub stops: BTreeMap<String, String>,
    /// The stops that were Mohawer's call, agreed (known keys only).
    pub calls: Vec<String>,
    /// Proposed build and test commands: data, never run by this module.
    pub checks: Vec<String>,
    pub look_and_feel: String,
    pub open_questions: Vec<String>,
}

/// What the writing run's answer says.
#[derive(Clone, Debug, PartialEq)]
pub enum BriefRead {
    Ok(Brief),
    /// The stops it could not fill: (key, question), in track order.
    Gaps(Vec<(String, String)>),
}

fn known(key: &str) -> bool {
    STOPS.iter().any(|(k, _)| *k == key)
}

/// `yyyy-mm-dd hh:mm` (UTC) of a Unix time (civil-from-days).
fn utc_minute(unix: i64) -> String {
    let days = unix.div_euclid(86_400);
    let secs = unix.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}", secs / 3600, secs % 3600 / 60)
}

/// The conversation the writing run reads: the user's and Mohawer's
/// messages only (no note of Mezkaa's), `complete` or `stopped`, the user's
/// keyword messages left out, every `mezkaa-idea` block removed; each as
/// `### {You|Mohawer} — {yyyy-mm-dd hh:mm}` (UTC), a blank line and its text.
/// A message left empty by the stripping is left out.
pub fn conversation(messages: &[Message]) -> String {
    messages
        .iter()
        .filter(|m| m.role == "user" || m.role == "mohawer")
        // Said while idea mode was paused: ordinary chat (spec §15.2).
        .filter(|m| !m.idea_off)
        .filter(|m| m.state == "complete" || m.state == "stopped")
        .filter(|m| !(m.role == "user" && idea::keyword(&m.text).is_some()))
        .filter_map(|m| {
            let text = idea::strip_idea_blocks(&m.text);
            let text = text.trim();
            if text.is_empty() {
                return None;
            }
            let who = if m.role == "user" { "You" } else { "Mohawer" };
            Some(format!("### {who} — {}\n\n{text}", utc_minute(m.created_at)))
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn text(obj: &Map<String, Value>, key: &str, max: usize) -> String {
    obj.get(key).and_then(Value::as_str).map(|s| clean(s, max)).unwrap_or_default()
}

/// A list of texts: non-text and empty items dropped, each capped, at most `most`.
fn list(obj: &Map<String, Value>, key: &str, most: usize) -> Vec<String> {
    obj.get(key)
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(|s| clean(s, ITEM_MAX)).filter(|s| !s.is_empty()).take(most).collect())
        .unwrap_or_default()
}

/// Reads the last `mezkaa-brief` block of the writing run's answer. Every text
/// is cleaned and capped; a stop with an empty or missing text is a gap
/// `(key, "")`; a `gaps` entry with a known key is a gap with its question,
/// even when the stop has a text. `Err` only when the block is missing, not
/// closed, not JSON or not a JSON object.
pub fn read_brief(answer: &str) -> Result<BriefRead, String> {
    let v = read_fenced(answer, BLOCK)?;
    let obj = v.as_object().ok_or_else(|| format!("the {BLOCK} block is not a JSON object"))?;
    let empty = Map::new();
    let stop_texts = obj.get("stops").and_then(Value::as_object).unwrap_or(&empty);
    let mut asked: BTreeMap<String, String> = BTreeMap::new();
    for g in obj.get("gaps").and_then(Value::as_array).into_iter().flatten() {
        let Some(g) = g.as_object() else { continue };
        let key = g.get("stop").and_then(Value::as_str).unwrap_or("");
        if known(key) && !asked.contains_key(key) {
            asked.insert(key.to_string(), text(g, "question", ITEM_MAX));
        }
    }
    let mut stops = BTreeMap::new();
    let mut gaps = Vec::new();
    for (key, _) in STOPS {
        let t = text(stop_texts, key, STOP_MAX);
        if let Some(q) = asked.get(key) {
            gaps.push((key.to_string(), q.clone()));
        } else if t.is_empty() {
            gaps.push((key.to_string(), String::new()));
        } else {
            stops.insert(key.to_string(), t);
        }
    }
    if !gaps.is_empty() {
        return Ok(BriefRead::Gaps(gaps));
    }
    let mut calls: Vec<String> = Vec::new();
    for c in list(obj, "calls", usize::MAX) {
        if known(&c) && !calls.contains(&c) {
            calls.push(c);
        }
    }
    Ok(BriefRead::Ok(Brief {
        name: text(obj, "name", NAME_MAX),
        pitch: text(obj, "pitch", PITCH_MAX),
        stops,
        calls,
        checks: list(obj, "checks", CHECKS_MAX),
        look_and_feel: text(obj, "look_and_feel", STOP_MAX),
        open_questions: list(obj, "open_questions", QUESTIONS_MAX),
    }))
}

/// The line added to the writing run's prompt when its first answer could not be read.
pub fn retry_line(failure: &str) -> String {
    format!("Your last answer could not be used: {failure}. Answer again in full, ending with one {BLOCK} block.")
}

/// A held brief read back from the store; `None` when it does not read as one.
pub fn held(v: &Value) -> Option<Brief> {
    serde_json::from_value(v.clone()).ok()
}

/// The save card of a held brief.
pub fn card(b: &Brief) -> SaveCardView {
    SaveCardView { name: b.name.clone(), checks: b.checks.clone() }
}

/// The id of the last user message before message `end_id`. Notes are not
/// something the user said.
pub fn last_user_before(messages: &[Message], end_id: i64) -> Option<i64> {
    messages.iter().filter(|m| m.id < end_id && m.role == "user").map(|m| m.id).max()
}

/// `yyyy-mm-dd` (UTC) of a Unix time: the date the idea files name.
pub fn utc_date(unix: i64) -> String {
    utc_minute(unix)[..10].to_string()
}

/// The six idea files of `.mezkaa/idea/` (spec §8), rendered from the brief's
/// typed fields only; `conversation_md` is [`conversation`]'s text.
/// Each file opens with Mezkaa's line and its title; a stop that was
/// Mohawer's call, agreed, says so on its heading; no open question reads
/// "None".
pub fn files(brief: &Brief, conversation_md: &str, date: &str) -> Vec<(&'static str, String)> {
    let head = |title: &str| format!("_Written by Mezkaa from the brainstorm of {date}._\n\n# {title}\n");
    let stop = |key: &str| -> String {
        let label = STOPS.iter().find(|(k, _)| *k == key).map_or(key, |(_, l)| l);
        let call = if brief.calls.iter().any(|c| c == key) { " (Mohawer's call, agreed)" } else { "" };
        let text = brief.stops.get(key).map(String::as_str).unwrap_or("");
        format!("\n## {label}{call}\n\n{text}\n")
    };
    let stops = |keys: &[&str]| keys.iter().map(|k| stop(k)).collect::<String>();
    let mut idea = head(&brief.name);
    if !brief.pitch.is_empty() {
        idea.push_str(&format!("\n{}\n", brief.pitch));
    }
    idea.push_str(&stop("problem"));
    let mut scope = head("Scope") + &stops(&["must_haves", "out_of_scope", "constraints"]);
    if !brief.look_and_feel.is_empty() {
        scope.push_str(&format!("\n## Look and feel\n\n{}\n", brief.look_and_feel));
    }
    let flows = head("Users and flows") + &stop("flows");
    let stack = head("Stack") + &stops(&["platform", "stack", "storage", "services", "components", "testing"]);
    let questions = if brief.open_questions.is_empty() {
        "None\n".to_string()
    } else {
        brief.open_questions.iter().map(|q| format!("- {q}\n")).collect()
    };
    let open = head("Open questions") + "\n" + &questions;
    let talk = conversation_md.trim();
    let brainstorm = head("Brainstorm") + &if talk.is_empty() { String::new() } else { format!("\n{talk}\n") };
    vec![
        ("idea.md", idea),
        ("scope.md", scope),
        ("users-and-flows.md", flows),
        ("stack.md", stack),
        ("open-questions.md", open),
        ("brainstorm.md", brainstorm),
    ]
}

/// A `$project-end` brings the held brief's card back, with no writing run,
/// when the brief was held for the user's last message before it
/// (`last_before_end`): nothing was said since.
pub fn card_again(brief_after: Option<i64>, last_before_end: i64) -> bool {
    brief_after == Some(last_before_end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat_store::{Message, ROLE_NOTE};

    fn m(id: i64, role: &str, text: &str, state: &str) -> Message {
        Message {
            id,
            chat_id: 1,
            role: role.into(),
            text: text.into(),
            engine: String::new(),
            state: state.into(),
            error: None,
            actions: Vec::new(),
            // 2026-12-07 10:05 UTC plus `id` minutes.
            created_at: 1_796_637_900 + id * 60,
            idea_off: false,
        }
    }

    const ALL: [&str; 11] = [
        "problem", "must_haves", "out_of_scope", "flows", "platform", "stack", "storage", "services", "components", "testing", "constraints",
    ];

    fn full_block(extra: &str) -> String {
        let stops: Vec<String> = ALL.iter().map(|k| format!("\"{k}\": \"About {k}.\"")).collect();
        format!(
            "Here it is.\n```mezkaa-brief\n{{\"name\": \"Tidepool\", \"pitch\": \"See what fills your disk.\", \"stops\": {{{}}}, \"calls\": [\"stack\", \"bogus\"], \"checks\": [\"swift build\", \"swift test\"], \"look_and_feel\": \"Native.\", \"open_questions\": [\"Dark mode?\"], \"gaps\": []{extra}}}\n```\n",
            stops.join(", ")
        )
    }

    #[test]
    fn conversation_leaves_out_notes_keywords_and_blocks() {
        let msgs = vec![
            m(1, "user", "$project-start", "complete"),
            m(2, "mohawer", "What problem?\n```mezkaa-idea\n{\"stops\":{},\"now\":\"problem\"}\n```\n", "complete"),
            m(3, "user", "Disk fills up.", "complete"),
            m(4, ROLE_NOTE, "This chat is already brainstorming an idea.", "complete"),
            m(5, "mohawer", "half", "failed"),
            m(6, "mohawer", "Cut short", "stopped"),
            m(7, "user", " $PROJECT-END ", "complete"),
            m(8, "mohawer", "", "streaming"),
        ];
        let c = conversation(&msgs);
        assert_eq!(
            c,
            "### Mohawer — 2026-12-07 10:07\n\nWhat problem?\n\n\
             ### You — 2026-12-07 10:08\n\nDisk fills up.\n\n\
             ### Mohawer — 2026-12-07 10:11\n\nCut short"
        );
        assert!(!c.contains("mezkaa-idea"));
        assert!(!c.contains("$project"));
        assert!(!c.contains("already brainstorming"));
    }

    #[test]
    fn reads_a_full_brief() {
        let BriefRead::Ok(b) = read_brief(&full_block("")).unwrap() else { panic!("gaps") };
        assert_eq!(b.name, "Tidepool");
        assert_eq!(b.pitch, "See what fills your disk.");
        assert_eq!(b.stops.len(), 11);
        assert_eq!(b.stops["testing"], "About testing.");
        assert_eq!(b.calls, vec!["stack".to_string()], "unknown keys dropped");
        assert_eq!(b.checks, vec!["swift build".to_string(), "swift test".to_string()]);
        assert_eq!(b.look_and_feel, "Native.");
        assert_eq!(b.open_questions, vec!["Dark mode?".to_string()]);
        assert_eq!(card(&b), crate::idea::SaveCardView { name: "Tidepool".into(), checks: b.checks.clone() });
        // A held brief reads back as itself.
        assert_eq!(held(&serde_json::to_value(&b).unwrap()), Some(b));
        assert_eq!(held(&serde_json::json!({"name": 3})), None);
    }

    #[test]
    fn empty_stop_text_is_a_gap() {
        let answer = full_block("").replace("\"About storage.\"", "\"  \"").replace("\"About flows.\"", "\"\\u0007\"");
        assert_eq!(
            read_brief(&answer).unwrap(),
            BriefRead::Gaps(vec![("flows".into(), String::new()), ("storage".into(), String::new())])
        );
        // A missing stop is a gap too.
        let answer = full_block("").replace("\"constraints\": \"About constraints.\"", "\"bogus\": \"x\"");
        assert_eq!(read_brief(&answer).unwrap(), BriefRead::Gaps(vec![("constraints".into(), String::new())]));
        // A `gaps` entry with a known key wins, even over a filled stop, and keeps its question;
        // unknown keys are dropped; the gaps come in track order.
        let answer = full_block("").replace(
            "\"gaps\": []",
            "\"gaps\": [{\"stop\": \"testing\", \"question\": \"Unit tests only?\"}, {\"stop\": \"bogus\", \"question\": \"?\"}, {\"stop\": \"problem\", \"question\": \"Whose disk?\"}]",
        );
        assert_eq!(
            read_brief(&answer).unwrap(),
            BriefRead::Gaps(vec![("problem".into(), "Whose disk?".into()), ("testing".into(), "Unit tests only?".into())])
        );
        // Only unknown gap keys: no gap.
        let answer = full_block("").replace("\"gaps\": []", "\"gaps\": [{\"stop\": \"bogus\", \"question\": \"?\"}]");
        assert!(matches!(read_brief(&answer).unwrap(), BriefRead::Ok(_)));
    }

    #[test]
    fn missing_block_is_an_error() {
        assert!(read_brief("No block here.").is_err());
        assert!(read_brief("```mezkaa-brief\n{not json\n```").is_err());
        assert!(read_brief("```mezkaa-brief\n{\"name\": \"x\"}\n").is_err(), "not closed");
        assert!(read_brief("```mezkaa-brief\n[1, 2]\n```").is_err(), "not an object");
        // The last block is the one read.
        let two = format!("```mezkaa-brief\n{{not json\n```\n{}", full_block(""));
        assert!(matches!(read_brief(&two).unwrap(), BriefRead::Ok(_)));
    }

    #[test]
    fn texts_are_cleaned_and_capped() {
        let long = |n: usize| "x".repeat(n);
        let checks: Vec<String> = (0..25).map(|i| format!("\"check {i}\"")).collect();
        let questions: Vec<String> = (0..35).map(|i| format!("\"q {i}\"")).collect();
        let answer = full_block("")
            .replace("\"Tidepool\"", &format!("\"  Ti\\u0000depool{}\"", long(100)))
            .replace("\"See what fills your disk.\"", &format!("\"{}\"", long(400)))
            .replace("\"About stack.\"", &format!("\"{}\"", long(7000)))
            .replace("[\"swift build\", \"swift test\"]", &format!("[\"\", {}, 7]", checks.join(", ")))
            .replace("[\"Dark mode?\"]", &format!("[\"{}\", {}]", long(400), questions.join(", ")));
        let BriefRead::Ok(b) = read_brief(&answer).unwrap() else { panic!("gaps") };
        assert_eq!(b.name.chars().count(), 80);
        assert!(b.name.starts_with("Tidepool"));
        assert_eq!(b.pitch.chars().count(), 300);
        assert_eq!(b.stops["stack"].chars().count(), 6000);
        assert_eq!(b.checks.len(), 20, "empty and non-text items dropped, then capped");
        assert_eq!(b.checks[0], "check 0");
        assert_eq!(b.open_questions.len(), 30);
        assert_eq!(b.open_questions[0].chars().count(), 300);
    }

    /// Spec §7.2: the brief is held until a new message; the next `$project-end`
    /// with nothing said since brings the card back, anything newer writes again.
    #[test]
    fn held_brief_survives_only_until_a_new_message() {
        assert!(card_again(Some(10), 10));
        assert!(!card_again(Some(10), 12), "a newer user message");
        assert!(!card_again(None, 10), "nothing held");
        let msgs = vec![
            m(9, "user", "Swift.", "complete"),
            m(10, "user", "$project-end", "complete"),
            m(11, ROLE_NOTE, "The brief is written.", "complete"),
            m(12, "user", "$project-end", "complete"),
        ];
        assert_eq!(last_user_before(&msgs, 12), Some(10), "notes are not something said");
        assert_eq!(last_user_before(&msgs, 10), Some(9));
        assert_eq!(last_user_before(&msgs, 9), None);
    }

    #[test]
    fn the_retry_line_asks_for_the_brief_block() {
        assert_eq!(
            retry_line("the answer has no mezkaa-brief block"),
            "Your last answer could not be used: the answer has no mezkaa-brief block. Answer again in full, ending with one mezkaa-brief block."
        );
        assert_eq!(BRIEF_TOO_LONG, "This brainstorm is too long to write in one pass.");
        assert_eq!(CONVERSATION_MAX, 400_000);
        assert_eq!(PROMPT_MAX_BYTES, 800_000);
    }

    /// Mn1: the prompt goes on argv (macOS ARG_MAX is 1,048,576 bytes), so
    /// the cap is on the composed prompt's UTF-8 bytes as well as on the
    /// conversation's characters: a CJK or emoji brainstorm under 400,000
    /// characters can still be too long.
    #[test]
    fn the_cap_counts_the_prompts_bytes() {
        let st = idea::IdeaState::default();
        assert!(!too_long(&st, "Swift and SQLite."));
        assert!(!too_long(&st, &"a".repeat(300_000)));
        assert!(too_long(&st, &"a".repeat(CONVERSATION_MAX + 1)), "the character cap stays");
        let cjk = "漢".repeat(300_000);
        assert!(cjk.chars().count() < CONVERSATION_MAX && cjk.len() > PROMPT_MAX_BYTES);
        assert!(too_long(&st, &cjk), "multi-byte text over the byte cap");
        let emoji = "🙂".repeat(210_000);
        assert!(too_long(&st, &emoji));
        assert!(!too_long(&st, &"🙂".repeat(150_000)), "600,000 bytes fit");
    }

    /// Spec §8: six files, each opening with Mezkaa's line; a stop that was
    /// Mohawer's call says so after its heading; no open question reads "None".
    #[test]
    fn files_mark_mohawers_calls() {
        let BriefRead::Ok(mut b) = read_brief(&full_block("")).unwrap() else { panic!("gaps") };
        b.calls = vec!["stack".into(), "constraints".into()];
        let fs = files(&b, "### You — 2026-12-07 10:08\n\nDisk fills up.", "2026-12-07");
        let names: Vec<&str> = fs.iter().map(|(n, _)| *n).collect();
        assert_eq!(names, ["idea.md", "scope.md", "users-and-flows.md", "stack.md", "open-questions.md", "brainstorm.md"]);
        for (n, t) in &fs {
            assert!(t.starts_with("_Written by Mezkaa from the brainstorm of 2026-12-07._\n"), "{n}: {t}");
        }
        let get = |name: &str| fs.iter().find(|(n, _)| *n == name).unwrap().1.clone();
        let idea = get("idea.md");
        assert!(idea.contains("# Tidepool\n\nSee what fills your disk."), "{idea}");
        assert!(idea.contains("## Problem\n\nAbout problem."), "{idea}");
        let scope = get("scope.md");
        for part in ["## Must-haves\n\nAbout must_haves.", "## Out of scope\n\nAbout out_of_scope.", "## Look and feel\n\nNative."] {
            assert!(scope.contains(part), "{part}: {scope}");
        }
        assert!(scope.contains("## Constraints (Mohawer's call, agreed)\n\nAbout constraints."), "{scope}");
        assert!(get("users-and-flows.md").contains("## Flows\n\nAbout flows."));
        let stack = get("stack.md");
        assert!(stack.contains("## Stack (Mohawer's call, agreed)\n\nAbout stack."), "{stack}");
        assert!(stack.contains("## Platform\n\nAbout platform."), "{stack}");
        for label in ["Storage", "Services", "Components", "Testing"] {
            assert!(stack.contains(&format!("## {label}\n\n")), "{label}: {stack}");
        }
        assert_eq!(stack.matches("Mohawer's call").count(), 1, "only the stop that was a call");
        assert!(get("open-questions.md").contains("- Dark mode?"));
        assert!(get("brainstorm.md").contains("### You — 2026-12-07 10:08\n\nDisk fills up."));
        // No open question, no look and feel.
        b.open_questions.clear();
        b.look_and_feel.clear();
        let fs = files(&b, "", "2026-12-07");
        let get = |name: &str| fs.iter().find(|(n, _)| *n == name).unwrap().1.clone();
        assert!(get("open-questions.md").ends_with("\n\nNone\n"), "{}", get("open-questions.md"));
        assert!(!get("scope.md").contains("Look and feel"));
        assert_eq!(utc_date(1_796_637_900), "2026-12-07");
    }

    #[test]
    fn dates_are_utc_minutes() {
        assert_eq!(utc_minute(0), "1970-01-01 00:00");
        assert_eq!(utc_minute(951_782_400 + 3_600 + 59), "2000-02-29 01:00");
        assert_eq!(utc_minute(-60), "1969-12-31 23:59");
    }
}
