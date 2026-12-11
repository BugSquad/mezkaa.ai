//! The rules of idea mode, pure: the eleven stops of the track, the three
//! keywords (start, pause, end), the `mezkaa-idea` block of a reply (read, stripped, merged into
//! the state) and the end gate that decides between asking about open stops
//! and writing the project. Nothing here touches an engine, a store or the
//! disk; an engine's block is data and only known keys and values survive.

use crate::chat_actions::{fence_closes, fence_open};
use crate::roadmap::read_fenced;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The reply block's fence name.
const BLOCK: &str = "mezkaa-idea";

/// Stop keys and labels, in track order.
pub const STOPS: [(&str, &str); 11] = [
    ("problem", "Problem"),
    ("must_haves", "Must-haves"),
    ("out_of_scope", "Out of scope"),
    ("flows", "Flows"),
    ("platform", "Platform"),
    ("stack", "Stack"),
    ("storage", "Storage"),
    ("services", "Services"),
    ("components", "Components"),
    ("testing", "Testing"),
    ("constraints", "Constraints"),
];

pub const IDEA_ONLY_GENERAL: &str = "Idea mode starts in a General chat. This chat belongs to {project}.";
pub const IDEA_ALREADY: &str = "This chat is already brainstorming an idea.";
pub const IDEA_NOT_STARTED: &str = "Type $project-start first to brainstorm a new project.";
pub const IDEA_PHONE: &str = "Start, pause and end idea mode in the Mezkaa app.";
/// The note after `$project-pause` (spec §15.2).
pub const IDEA_PAUSED: &str = "Idea mode paused. Your progress is kept on this chat; type $project-start to pick up where you left off.";
/// `$project-pause` outside an active session.
pub const IDEA_NOT_ON: &str = "Idea mode is not on in this chat.";
/// `$project-end` on a paused chat.
pub const IDEA_END_PAUSED: &str = "Idea mode is paused. Type $project-start to pick up where you left off, then $project-end.";

/// `IDEA_ONLY_GENERAL` with the project's name filled in.
pub fn only_general(project: &str) -> String {
    IDEA_ONLY_GENERAL.replace("{project}", project)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopState {
    Open,
    Settled,
    AgreedCall,
}

impl StopState {
    /// An agreed call counts as settled.
    pub fn settled(self) -> bool {
        !matches!(self, StopState::Open)
    }
    fn word(self) -> &'static str {
        match self {
            StopState::Open => "open",
            StopState::Settled => "settled",
            StopState::AgreedCall => "agreed_call",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct IdeaState {
    pub stops: BTreeMap<String, StopState>,
    pub now: Option<String>,
}

impl IdeaState {
    /// A missing key is `Open`.
    pub fn get(&self, key: &str) -> StopState {
        self.stops.get(key).copied().unwrap_or(StopState::Open)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keyword {
    Start,
    Pause,
    End,
}

/// Where a chat's idea session stands: none (or ended), on, or paused (the
/// stops kept, the chat answering as a normal chat until `$project-start`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdeaMode {
    Off,
    Active,
    Paused,
}

/// A keyword is the whole message, trimmed, any case.
pub fn keyword(text: &str) -> Option<Keyword> {
    match text.trim().to_lowercase().as_str() {
        "$project-start" => Some(Keyword::Start),
        "$project-pause" => Some(Keyword::Pause),
        "$project-end" => Some(Keyword::End),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct IdeaBlock {
    pub stops: BTreeMap<String, StopState>,
    pub now: Option<String>,
}

fn known(key: &str) -> bool {
    STOPS.iter().any(|(k, _)| *k == key)
}

/// The last `mezkaa-idea` block of a reply; unknown keys and values are
/// dropped, `now` is kept only when it is a known key. None when absent or
/// unreadable.
pub fn read_idea_block(reply: &str) -> Option<IdeaBlock> {
    let v = read_fenced(reply, BLOCK).ok()?;
    let obj = v.as_object()?;
    let mut stops = BTreeMap::new();
    if let Some(m) = obj.get("stops").and_then(|s| s.as_object()) {
        for (k, val) in m {
            if !known(k) {
                continue;
            }
            if let Ok(st) = serde_json::from_value::<StopState>(val.clone()) {
                stops.insert(k.clone(), st);
            }
        }
    }
    let now = obj
        .get("now")
        .and_then(|n| n.as_str())
        .filter(|n| known(n))
        .map(str::to_string);
    Some(IdeaBlock { stops, now })
}

/// The text without any top-level `mezkaa-idea` fence (same fence rules as
/// `chat_actions::parse_reply`), trailing whitespace trimmed.
pub fn strip_idea_blocks(text: &str) -> String {
    let mut out = String::new();
    let mut open: Option<(char, usize, bool)> = None;
    for line in text.split_inclusive('\n') {
        if let Some((ch, len, hide)) = open {
            if fence_closes(line, ch, len) {
                open = None;
                if !hide {
                    out.push_str(line);
                }
            } else if !hide {
                out.push_str(line);
            }
            continue;
        }
        match fence_open(line) {
            Some((ch, len, info)) => {
                let hide = info == BLOCK;
                if !hide {
                    out.push_str(line);
                }
                open = Some((ch, len, hide));
            }
            None => out.push_str(line),
        }
    }
    out.trim_end().to_string()
}

/// Block keys overwrite, other stops stay; `now` is replaced (also by None).
pub fn merge(state: &IdeaState, block: &IdeaBlock) -> IdeaState {
    let mut next = state.clone();
    for (k, v) in &block.stops {
        next.stops.insert(k.clone(), *v);
    }
    next.now = block.now.clone();
    next
}

/// Keys of the stops not settled, in track order.
pub fn open_stops(state: &IdeaState) -> Vec<&'static str> {
    STOPS
        .iter()
        .filter(|(k, _)| !state.get(k).settled())
        .map(|(k, _)| *k)
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub enum Gate {
    AskOpen(Vec<&'static str>),
    Write,
}

pub fn gate(state: &IdeaState) -> Gate {
    let open = open_stops(state);
    if open.is_empty() {
        Gate::Write
    } else {
        Gate::AskOpen(open)
    }
}

/// Known keys go back to `Open`; others are ignored.
pub fn reopen(state: &IdeaState, keys: &[String]) -> IdeaState {
    let mut next = state.clone();
    for k in keys.iter().filter(|k| known(k)) {
        next.stops.insert(k.clone(), StopState::Open);
    }
    next
}

/// One line per stop: `- {key} ({label}): {state}`.
pub fn stops_text(state: &IdeaState) -> String {
    STOPS
        .iter()
        .map(|(k, l)| format!("- {k} ({l}): {}", state.get(k).word()))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A saved card as the UI shows it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SaveCardView {
    pub name: String,
    pub checks: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyword_is_the_whole_message_only() {
        assert_eq!(keyword("  $Project-Start \n"), Some(Keyword::Start));
        assert_eq!(keyword("$project-end"), Some(Keyword::End));
        assert_eq!(keyword("let's $project-end now"), None);
        assert_eq!(keyword("$project-ended"), None);
    }
    /// Spec §15.2: `$project-pause` follows the same whole-message rule.
    #[test]
    fn pause_keyword_is_read() {
        assert_eq!(keyword("$project-pause"), Some(Keyword::Pause));
        assert_eq!(keyword(" \t$PROJECT-Pause\n"), Some(Keyword::Pause));
        assert_eq!(keyword("please $project-pause"), None);
        assert_eq!(keyword("$project-paused"), None);
        assert_eq!(IDEA_PAUSED, "Idea mode paused. Your progress is kept on this chat; type $project-start to pick up where you left off.");
        assert_eq!(IDEA_NOT_ON, "Idea mode is not on in this chat.");
        assert_eq!(IDEA_PHONE, "Start, pause and end idea mode in the Mezkaa app.");
    }
    #[test]
    fn reads_the_last_block_and_drops_unknowns() {
        let r = "hi\n```mezkaa-idea\n{\"stops\":{\"problem\":\"settled\"}}\n```\nmore\n```mezkaa-idea\n{\"stops\":{\"stack\":\"agreed_call\",\"bogus\":\"settled\",\"flows\":\"maybe\"},\"now\":\"storage\"}\n```\n";
        let b = read_idea_block(r).unwrap();
        assert_eq!(b.stops.len(), 1);
        assert_eq!(b.stops["stack"], StopState::AgreedCall);
        assert_eq!(b.now.as_deref(), Some("storage"));
    }
    #[test]
    fn garbled_block_changes_nothing() {
        assert!(read_idea_block("```mezkaa-idea\n{not json\n```").is_none());
        assert!(read_idea_block("no block").is_none());
    }
    #[test]
    fn merge_keeps_unmentioned_stops_and_can_reopen() {
        let mut s = IdeaState::default();
        s.stops.insert("problem".into(), StopState::Settled);
        let b = IdeaBlock { stops: [("stack".into(), StopState::Settled)].into(), now: None };
        let m = merge(&s, &b);
        assert_eq!(m.get("problem"), StopState::Settled);
        let back = merge(&m, &IdeaBlock { stops: [("problem".into(), StopState::Open)].into(), now: Some("problem".into()) });
        assert_eq!(back.get("problem"), StopState::Open);
    }
    #[test]
    fn gate_writes_only_when_all_eleven_are_settled() {
        let mut s = IdeaState::default();
        for (k, _) in STOPS {
            s.stops.insert(k.into(), StopState::Settled);
        }
        s.stops.insert("testing".into(), StopState::AgreedCall);
        assert!(matches!(gate(&s), Gate::Write));
        s.stops.insert("storage".into(), StopState::Open);
        assert!(matches!(gate(&s), Gate::AskOpen(v) if v == vec!["storage"]));
    }
    #[test]
    fn strip_removes_idea_blocks_only() {
        let t = "Answer.\n```mezkaa-idea\n{}\n```\n```chart\n{}\n```\n";
        assert_eq!(strip_idea_blocks(t), "Answer.\n```chart\n{}\n```");
    }
    #[test]
    fn strip_leaves_an_idea_block_quoted_inside_another_fence() {
        let t = "```text\n```mezkaa-idea\n{}\n```\n";
        assert!(strip_idea_blocks(t).contains("mezkaa-idea"));
    }
    #[test]
    fn reopen_and_text_and_texts() {
        let mut s = IdeaState::default();
        s.stops.insert("problem".into(), StopState::Settled);
        let r = reopen(&s, &["problem".into(), "bogus".into()]);
        assert_eq!(r.get("problem"), StopState::Open);
        assert!(!r.stops.contains_key("bogus"));
        assert!(stops_text(&s).starts_with("- problem (Problem): settled\n- must_haves (Must-haves): open"));
        assert_eq!(only_general("Tidepool"), "Idea mode starts in a General chat. This chat belongs to Tidepool.");
    }

    /// Mn4: a chat note and the Generate panel show their text as it is (no
    /// Markdown), so the texts that name a keyword carry no backticks.
    #[test]
    fn shown_texts_carry_no_backticks() {
        assert_eq!(IDEA_NOT_STARTED, "Type $project-start first to brainstorm a new project.");
        assert_eq!(crate::idea_project::NO_BRIEF, "There is no brief to save. Type $project-end first.");
        assert_eq!(
            crate::roadmap_run::NO_CODE_NO_IDEA,
            "This project has no code and no idea brief yet. Brainstorm it in Chat: type $project-start, and finish with $project-end."
        );
        use crate::idea_project as p;
        for t in [IDEA_ONLY_GENERAL, IDEA_ALREADY, IDEA_PHONE, IDEA_PAUSED, IDEA_NOT_ON, IDEA_END_PAUSED, p::READY, p::NEEDS_CHECKS, p::NEEDS_ORIGIN, p::NEEDS_PUSH, p::NO_IDENTITY, crate::idea_brief::BRIEF_TOO_LONG] {
            assert!(!t.contains('`'), "{t}");
        }
    }
}
