//! What a chat with Mohawer may do to the Board: move a ticket, create a
//! ticket and edit a ticket's sections or title, and Undo any of them; and the
//! one thing it may ask for besides: a web lookup, which only becomes a card
//! the user taps (`chat_turn::web_lookup` runs it). The chat engine itself is read-only; it may end a
//! reply with `mezkaa-action` fenced JSON blocks. This module reads those blocks
//! out of the reply (`parse_reply`), checks each against the Board's own rules,
//! carries it out (`run_actions`) and records what Undo needs (`undo`). An
//! Undo the Board's move rules refuse (a run is active) keeps its button
//! (`UndoRefusal::keep_undo`); any other refusal is final.
//!
//! Boundaries: no Tauri handle here. Every side effect that needs the app (the
//! run-state lock, the Board's hand move, the project's id counter, the
//! roadmap's feature ids) comes in
//! through `Deps`, whose one production construction lives with the chat
//! commands. The only files this module writes itself are a new story file
//! (created, never overwritten), an Undo's restore of a moved story (inside
//! `Deps::guarded`), an edit and its Undo (inside `Deps::edit_story`, under the
//! same lock), and an Undo's delete of a story it created.

use crate::board::{self, MoveTarget, State};
use crate::chat_store::{ActionResult, Undo};
use crate::config::{self, BoardColumn};
use crate::stories::{Frontmatter, ParsedStory};
use crate::ticket_sections::{edit_ticket_text, SectionEdit};
use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use std::io::Write as _;
use std::path::Path;

pub const MAX_ACTIONS: usize = 10;
pub const TITLE_MAX: usize = 120;
pub const BODY_MAX: usize = 20_000;
/// A web lookup's question, in characters, after trimming.
pub const QUESTION_MAX: usize = 300;
/// A web lookup card's line before its question; `chat_turn::accept_lookup` reads the
/// question back from it.
pub const LOOKUP_LINE: &str = "Look this up on the web: ";
const SECOND_LOOKUP: &str = "One web lookup per reply.";
const FOLLOW_UP_LOOKUP: &str = "A web answer can't ask for another lookup.";
/// A ticket action in a web lookup's follow-up turn, which a web page steers.
const FOLLOW_UP_TICKETS: &str = "A web answer can't change tickets. Ask again in a new message.";

/// The fence info string that marks an action block.
const ACTION_INFO: &str = "mezkaa-action";
/// The story types a created story may carry; anything else is `feature`.
const STORY_TYPES: [&str; 6] = ["ui", "feature", "bug", "refactor", "chore", "api"];
/// How many taken file names a create steps over before it gives up.
const CREATE_TRIES: usize = 1000;

const NOTHING_TO_UNDO: &str = "There is nothing to undo.";
const MOVE_CHANGED: &str = "This story has changed since. Move it by hand on the Board.";
const CREATE_CHANGED: &str = "This story has changed since. Delete it by hand if you still want to.";
const FILE_GONE: &str = "The story file is gone.";
const EDIT_CHANGED_TAIL: &str = "has changed since. Edit it by hand if you still want to undo.";
const FOREIGN: &str = "That story does not belong to this component.";

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Move { story: String, to: String, component: Option<String> },
    Create { component: Option<String>, title: String, body: String, story_type: Option<String> },
    Edit { story: String, title: Option<String>, sections: Vec<SectionEdit>, component: Option<String> },
    /// One question for the web, on one line; it only becomes a card.
    WebLookup { question: String },
}

pub struct Parsed {
    pub shown: String,
    pub blocks: Vec<Result<Action, String>>,
}

// ---- reading a reply ----

/// The whitespace the fence code knows: spaces and tabs only. Not `str::trim`,
/// which also strips U+0085, U+00A0 and other Unicode whitespace; the UI's
/// `splitReply` uses this same set, so both agree on what is a fence.
const FENCE_WS: [char; 2] = [' ', '\t'];

/// A line's fence run, CommonMark style: at most three leading spaces, then
/// three or more of one fence character (backtick or `~`). Returns the
/// character, the run's length and the rest of the line. The line break is
/// removed first: one `\n`, then one `\r`. A line indented four or more
/// spaces, or with a tab before the run, is never a fence line.
fn fence_run(line: &str) -> Option<(char, usize, &str)> {
    let line = line.strip_suffix('\n').unwrap_or(line);
    let line = line.strip_suffix('\r').unwrap_or(line);
    let indent = line.bytes().take_while(|&b| b == b' ').count();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let ch = rest.chars().next().filter(|&c| c == '`' || c == '~')?;
    let len = rest.chars().take_while(|&c| c == ch).count();
    if len < 3 {
        return None;
    }
    Some((ch, len, &rest[len..]))
}

/// An opening fence line: the fence character, its count and the trimmed info
/// string, trimmed of spaces and tabs only (may be empty). A backtick fence's
/// info string has no backtick.
pub(crate) fn fence_open(line: &str) -> Option<(char, usize, &str)> {
    let (ch, len, info) = fence_run(line)?;
    if ch == '`' && info.contains('`') {
        return None;
    }
    Some((ch, len, info.trim_matches(FENCE_WS)))
}

/// A closing fence line for a fence of `ch` × `len`: only that character, at
/// least as many, then optional spaces and tabs.
pub(crate) fn fence_closes(line: &str, ch: char, len: usize) -> bool {
    matches!(fence_run(line), Some((c, n, rest)) if c == ch && n >= len && rest.chars().all(|c| FENCE_WS.contains(&c)))
}

struct OpenFence {
    ch: char,
    len: usize,
    action: bool,
    content: String,
}

/// Splits a finished reply into the text the user sees and the action blocks.
/// Fences follow CommonMark (backtick or tilde, at most three spaces of
/// indent). Only top-level fences count: a fence inside another open fence is
/// that fence's text, so an action block quoted inside any other fence is
/// shown as text and never carried out. An action fence still open at the end
/// is an unreadable block, hidden like any other.
pub fn parse_reply(text: &str) -> Parsed {
    let mut shown = String::new();
    let mut blocks = Vec::new();
    let mut open: Option<OpenFence> = None;
    for line in text.split_inclusive('\n') {
        if let Some(f) = open.as_mut() {
            if fence_closes(line, f.ch, f.len) {
                let f = open.take().expect("fence is open");
                if f.action {
                    blocks.push(read_block(&f.content));
                } else {
                    shown.push_str(line);
                }
            } else if f.action {
                f.content.push_str(line);
            } else {
                shown.push_str(line);
            }
            continue;
        }
        match fence_open(line) {
            Some((ch, len, info)) => {
                let action = info == ACTION_INFO;
                if !action {
                    shown.push_str(line);
                }
                open = Some(OpenFence { ch, len, action, content: String::new() });
            }
            None => shown.push_str(line),
        }
    }
    if let Some(f) = open {
        if f.action {
            blocks.push(Err(raw_of(&f.content)));
        }
    }
    Parsed { shown: shown.trim_end().to_string(), blocks }
}

/// A block's content as kept for an unreadable card: its lines without the last line break.
fn raw_of(content: &str) -> String {
    content.trim_end_matches(['\n', '\r']).to_string()
}

/// One action block's JSON. Anything but the known shapes is `Err(content)`.
fn read_block(content: &str) -> Result<Action, String> {
    let raw = raw_of(content);
    let bad = || raw.clone();
    let v: Value = serde_json::from_str(content).map_err(|_| bad())?;
    let obj = v.as_object().ok_or_else(bad)?;
    let required = |k: &str| obj.get(k).and_then(Value::as_str).map(str::to_string).ok_or_else(bad);
    let optional = |k: &str| match obj.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(bad()),
    };
    match obj.get("action").and_then(Value::as_str) {
        Some("move_ticket") => Ok(Action::Move {
            story: required("story")?,
            to: required("to")?,
            component: optional("component")?,
        }),
        Some("create_ticket") => Ok(Action::Create {
            component: optional("component")?,
            title: required("title")?,
            body: required("body")?,
            story_type: optional("type")?,
        }),
        Some("edit_ticket") => {
            // `Value` sorts its keys, so the typed second parse keeps the order of `sections`.
            let b: EditBlock = serde_json::from_str(content).map_err(|_| bad())?;
            let sections: Vec<SectionEdit> = b
                .sections
                .map(|o| o.0.into_iter().map(|(name, text)| SectionEdit { name, text }).collect())
                .unwrap_or_default();
            if sections.is_empty() && b.title.is_none() {
                return Err(bad());
            }
            Ok(Action::Edit { story: b.story, title: b.title, sections, component: b.component })
        }
        Some("web_lookup") => {
            let question = required("question")?;
            let trimmed = question.trim();
            // The user taps the question as shown: nothing invisible may ride along in it.
            if trimmed.is_empty() || trimmed.chars().count() > QUESTION_MAX || trimmed.chars().any(invisible) {
                return Err(bad());
            }
            Ok(Action::WebLookup { question: one_line(trimmed) })
        }
        _ => Err(bad()),
    }
}

/// An `edit_ticket` block, read typed so `sections` keeps the order it was written in.
#[derive(Deserialize)]
struct EditBlock {
    story: String,
    title: Option<String>,
    component: Option<String>,
    sections: Option<OrderedSections>,
}

/// A JSON object of string to string, in the order written (a duplicate name stays, for
/// `edit_ticket_text` to refuse).
struct OrderedSections(Vec<(String, String)>);

impl<'de> Deserialize<'de> for OrderedSections {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = OrderedSections;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an object of section names to texts")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some(entry) = m.next_entry::<String, String>()? {
                    out.push(entry);
                }
                Ok(OrderedSections(out))
            }
        }
        d.deserialize_map(V)
    }
}

// ---- checking an action ----

pub struct Component {
    pub name: String,
    pub path: String,
    pub columns: Vec<BoardColumn>,
    pub stories: Vec<ParsedStory>,
}

fn same_name(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

/// The column (or, with no board, the state) a move's `to` names, with the
/// name to show. Matched trimmed and ignoring case.
pub fn resolve_target(columns: &[BoardColumn], to: &str) -> Result<(MoveTarget, String), String> {
    let want = to.trim();
    let none = || format!("No column named \"{want}\".");
    if want.is_empty() {
        return Err(none());
    }
    if columns.is_empty() {
        return State::ALL
            .into_iter()
            .find(|s| same_name(s.label(), want) || same_name(s.key(), want))
            .map(|s| (MoveTarget::State(s), s.label().to_string()))
            .ok_or_else(none);
    }
    let hits: Vec<&BoardColumn> = columns.iter().filter(|c| same_name(&c.name, want)).collect();
    match hits.as_slice() {
        [] => Err(none()),
        [c] => Ok((MoveTarget::Column(c.id.clone()), c.name.clone())),
        _ => Err(format!("Two columns are named \"{want}\".")),
    }
}

/// The title as written, on one line: every line break and control character
/// becomes a space, runs of whitespace collapse to one space, then it is
/// trimmed and cut to `TITLE_MAX` characters.
pub(crate) fn clean_title(title: &str) -> String {
    one_line(title).chars().take(TITLE_MAX).collect()
}

/// Whether `c` shows nothing, or nothing certain, on screen (a control character (Cc) is not
/// counted: [`one_line`] makes it a space). Explicit ranges, with no Unicode table crate:
/// - every format character (Cf, checked against Unicode 17): the soft hyphen, the Arabic and Syriac number
///   signs and marks, the zero-width and bidi controls (U+200B–U+200F, U+202A–U+202E,
///   U+2060–U+206F with its unassigned U+2065), the byte order mark, the interlinear annotation
///   characters, and the format characters of the supplementary planes (Kaithi, Egyptian
///   hieroglyph controls, shorthand format, musical symbol beams, tags U+E0000–U+E007F);
/// - the invisible letters and marks that are not Cf: the combining grapheme joiner, the Hangul
///   fillers, the Khmer inherent vowels, the Mongolian free variation selectors and the
///   variation selectors (U+FE00–U+FE0F, U+E0100–U+E01EF);
/// - private use (Co: U+E000–U+F8FF, planes 15 and 16) and the noncharacters;
/// - unassigned code points, as far as a range can say: planes 4 to 13 and all of plane 14
///   besides the above, none of which is assigned. A scattered unassigned point inside an
///   assigned block (planes 0 to 3) is not caught without a table.
pub(crate) fn invisible(c: char) -> bool {
    let u = c as u32;
    matches!(
        u,
        0x00AD
            | 0x034F
            | 0x0600..=0x0605
            | 0x061C
            | 0x06DD
            | 0x070F
            | 0x0890..=0x0891
            | 0x08E2
            | 0x115F..=0x1160
            | 0x17B4..=0x17B5
            | 0x180B..=0x180F
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x206F
            | 0x3164
            | 0xE000..=0xF8FF
            | 0xFDD0..=0xFDEF
            | 0xFE00..=0xFE0F
            | 0xFEFF
            | 0xFFA0
            | 0xFFF0..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0x40000..=0x10FFFF
    ) || u & 0xFFFE == 0xFFFE
}

/// A text on one line: every line break and control character becomes a space, runs of
/// whitespace collapse to one space, trimmed.
fn one_line(text: &str) -> String {
    let spaced: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    spaced.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The body as written: line breaks normalised to `\n` (the story reader reads
/// lines without their `\r`), then trimmed.
pub(crate) fn clean_body(body: &str) -> String {
    body.replace("\r\n", "\n").replace('\r', "\n").trim().to_string()
}

/// A new Backlog story's file text. Mezkaa's code owns the frontmatter: id,
/// title, type, priority P2 and status backlog, nothing else.
pub fn new_story_text(id: &str, title: &str, body: &str, story_type: Option<&str>) -> Result<String, String> {
    let title = clean_title(title);
    if title.is_empty() {
        return Err("The title is empty.".into());
    }
    let body = clean_body(body);
    if body.is_empty() {
        return Err("The text is empty.".into());
    }
    if body.chars().count() > BODY_MAX {
        return Err("The text is too long.".into());
    }
    let story_type = story_type
        .map(|t| t.trim().to_lowercase())
        .filter(|t| STORY_TYPES.contains(&t.as_str()))
        .unwrap_or_else(|| "feature".to_string());
    let fm = Frontmatter {
        id: id.to_string(),
        title,
        story_type: Some(story_type),
        priority: Some("P2".into()),
        status: Some(State::Backlog.status().into()),
        ..Default::default()
    };
    render_checked(&fm, &body)
}

/// `render_story`, then read the text back the way the Board will: it must
/// parse, hold exactly the frontmatter written (same id, title and status
/// backlog, nothing added) and the same body. Otherwise the text is refused
/// rather than written as a story that reads differently.
fn render_checked(fm: &Frontmatter, body: &str) -> Result<String, String> {
    const BAD_TITLE: &str = "The title cannot be used.";
    let text = crate::stories::render_story(fm, body)?;
    let back = crate::stories::parse_story_str(&text).map_err(|_| BAD_TITLE)?;
    let same_frontmatter = back.error.is_none()
        && back.frontmatter.id == fm.id
        && back.frontmatter.title == fm.title
        && back.frontmatter.status.as_deref() == Some(State::Backlog.status())
        && serde_yaml::to_string(&back.frontmatter).ok() == serde_yaml::to_string(fm).ok();
    if !same_frontmatter {
        return Err(BAD_TITLE.into());
    }
    if back.body.trim() != body.trim() {
        return Err("The text cannot be used.".into());
    }
    Ok(text)
}

// ---- carrying actions out ----

/// `Deps::move_story`'s type: `(story file, component path, target)` to the
/// file's text before and after. Spelled as an alias only to keep clippy's
/// type-complexity lint quiet; `&'a MoveStoryFn<'a>` is `&'a dyn Fn(..)`.
pub type MoveStoryFn<'a> = dyn Fn(&str, &str, MoveTarget) -> Result<(String, String), String> + 'a;
/// `Deps::guarded`'s type: `(story file, write)`.
pub type GuardedFn<'a> = dyn Fn(&str, &mut dyn FnMut() -> Result<(), String>) -> Result<(), String> + 'a;

/// Why `Deps::edit_story` refused. `locked` is true only when the lock rule refused before
/// the closure ran (a run is using the ticket); that keeps an Undo's button.
#[derive(Debug, Clone, PartialEq)]
pub struct EditRefusal {
    pub reason: String,
    pub locked: bool,
}
/// `Deps::edit_story`'s type: `(story file, component path, compute)`, where `compute` gets
/// the file's current text and returns the new text. Returns the text before and after;
/// writes only when they differ. All of it runs under the lock.
pub type EditStoryFn<'a> = dyn Fn(&str, &str, &mut dyn FnMut(&str) -> Result<String, String>) -> Result<(String, String), EditRefusal>
    + 'a;

pub struct Deps<'a> {
    /// The Board's hand move: checks, then writes, under the run-state lock. Returns the file's text before and after.
    pub move_story: &'a MoveStoryFn<'a>,
    /// Runs `write` under the run-state lock after the Board's move check for `story file`.
    pub guarded: &'a GuardedFn<'a>,
    /// The project's next ticket id (`<KEY>-<n>`), reserved from its counter.
    pub next_id: &'a dyn Fn() -> Result<String, String>,
    /// The roadmap feature whose id is this one (case ignored), as stored; `None` when no
    /// feature has it.
    pub feature_id: &'a dyn Fn(&str) -> Option<String>,
    /// The Board's lock rule plus a read-compute-write of a ticket's file, under the run-state lock.
    pub edit_story: &'a EditStoryFn<'a>,
}

/// A move naming a roadmap feature's key: features are kept or dropped on the Roadmap.
pub fn feature_not_ticket(key: &str) -> String {
    format!("{key} is a roadmap feature, not a ticket; keep or drop it on the Roadmap screen.")
}

/// A reason as the tail of a card's sentence: its first letter lowered.
fn lower_first(reason: &str) -> String {
    let mut c = reason.chars();
    match c.next() {
        Some(first) => first.to_lowercase().chain(c).collect(),
        None => String::new(),
    }
}

/// Carries out a finished reply's blocks, in order; one failing does not stop
/// the next. More than `MAX_ACTIONS` blocks change nothing at all. A turn that
/// may ask for a web lookup: [`run_actions_with`] with `follow_up` false.
#[cfg(test)]
pub fn run_actions(components: &[Component], blocks: &[Result<Action, String>], deps: &Deps) -> Vec<ActionResult> {
    run_actions_with(components, blocks, deps, false)
}

/// [`run_actions`] for a turn that is (`follow_up`) or is not a web lookup's follow-up. A
/// web lookup changes nothing: its card is all it is (`chat_turn::web_lookup` runs it on
/// the user's tap). The first in a reply is the card; a later one is refused, and every one
/// in a follow-up turn is refused. A follow-up turn, which a web page steers, also refuses
/// every ticket action (move, create, edit) with [`FOLLOW_UP_TICKETS`], changing nothing.
pub fn run_actions_with(components: &[Component], blocks: &[Result<Action, String>], deps: &Deps, follow_up: bool) -> Vec<ActionResult> {
    if blocks.len() > MAX_ACTIONS {
        return vec![ActionResult {
            kind: "too_many".into(),
            ok: false,
            line: format!(
                "Mohawer asked for {} changes at once; Mezkaa does at most {MAX_ACTIONS} per reply. Nothing was changed.",
                blocks.len()
            ),
            ..Default::default()
        }];
    }
    // A pending key rename refuses every action with its text (project keys spec §4.4): the
    // components are the project's, the first first, and the journal lives in the first.
    if let Some(why) = components.first().and_then(|c| crate::rekey::pending(Path::new(&c.path))) {
        return blocks.iter().map(|b| refused_by_keys(b, &why)).collect();
    }
    let mut asked = false;
    blocks
        .iter()
        .map(|b| match b {
            Err(raw) => ActionResult {
                kind: "unreadable".into(),
                ok: false,
                line: "Mohawer asked for something Mezkaa did not understand.".into(),
                note: Some(raw.clone()),
                ..Default::default()
            },
            // A web page steers a follow-up turn: it changes no ticket.
            Ok(Action::Move { .. } | Action::Create { .. } | Action::Edit { .. }) if follow_up => refused_by_keys(b, FOLLOW_UP_TICKETS),
            Ok(Action::Move { story, to, component }) => run_move(components, story, to, component.as_deref(), deps),
            Ok(Action::Create { component, title, body, story_type }) => {
                run_create(components, component.as_deref(), title, body, story_type.as_deref(), deps)
            }
            Ok(Action::Edit { story, title, sections, component }) => {
                run_edit(components, story, title.as_deref(), sections, component.as_deref(), deps)
            }
            Ok(Action::WebLookup { question }) => {
                let refused = |line: &str| ActionResult { kind: "refused".into(), ok: false, line: line.into(), ..Default::default() };
                if follow_up {
                    refused(FOLLOW_UP_LOOKUP)
                } else if std::mem::replace(&mut asked, true) {
                    refused(SECOND_LOOKUP)
                } else {
                    ActionResult { kind: "web_lookup".into(), ok: true, line: format!("{LOOKUP_LINE}{question}"), ..Default::default() }
                }
            }
        })
        .collect()
}

/// A block's result while a key rename is pending (or in a web follow-up): its kind, not done,
/// the refusal's text.
fn refused_by_keys(block: &Result<Action, String>, why: &str) -> ActionResult {
    let (kind, story_id) = match block {
        Ok(Action::Move { story, .. }) => ("move", story.trim().to_string()),
        Ok(Action::Create { .. }) => ("create", String::new()),
        Ok(Action::Edit { story, .. }) => ("edit", story.trim().to_string()),
        Ok(Action::WebLookup { .. }) => ("web_lookup", String::new()),
        Err(_) => ("unreadable", String::new()),
    };
    ActionResult { kind: kind.into(), ok: false, line: why.to_string(), story_id, ..Default::default() }
}

fn run_move(components: &[Component], story: &str, to: &str, component: Option<&str>, deps: &Deps) -> ActionResult {
    let want = story.trim();
    let fail = |reason: &str| ActionResult {
        kind: "move".into(),
        ok: false,
        line: format!("Could not move {want}: {}", lower_first(reason)),
        story_id: want.to_string(),
        ..Default::default()
    };
    let hits: Vec<(&Component, &ParsedStory)> = components
        .iter()
        .filter(|c| component.is_none_or(|n| same_name(&c.name, n)))
        .flat_map(|c| c.stories.iter().map(move |s| (c, s)))
        .filter(|(_, s)| !want.is_empty() && same_name(&s.frontmatter.id, want))
        .collect();
    let (comp, s) = match hits.as_slice() {
        [] => match (deps.feature_id)(want).filter(|_| !want.is_empty()) {
            Some(key) => return ActionResult { line: feature_not_ticket(&key), ..fail("") },
            None => return fail("no such story in this project."),
        },
        [one] => *one,
        _ => return fail("more than one component has it; say which component."),
    };
    let (target, column_name) = match resolve_target(&comp.columns, to) {
        Ok(t) => t,
        Err(e) => return fail(&e),
    };
    match (deps.move_story)(&s.file, &comp.path, target) {
        Err(e) => ActionResult { story_file: s.file.clone(), component_path: comp.path.clone(), ..fail(&e) },
        Ok((before, after)) => ActionResult {
            kind: "move".into(),
            ok: true,
            line: format!("Moved {} \"{}\" to {column_name}", s.frontmatter.id, s.frontmatter.title),
            story_id: s.frontmatter.id.clone(),
            story_file: s.file.clone(),
            component_path: comp.path.clone(),
            undo: Some(Undo::Move { before, after }),
            ..Default::default()
        },
    }
}

/// The ticket's id and text-free refusals of `run_edit`'s `compute`, in the order the brief gives.
fn edit_refusal(s: &ParsedStory, title: Option<&str>) -> Option<String> {
    let fm = &s.frontmatter;
    let id = &fm.id;
    if fm.feedback_round.is_some() {
        return Some(format!("{id} is a PR feedback ticket; Mezkaa writes those itself."));
    }
    let status = fm.status.as_deref();
    if status.unwrap_or("").trim().eq_ignore_ascii_case("split") {
        return Some(format!("{id} was split; edit its parts instead."));
    }
    if let Some(state @ (State::InProgress | State::InReview | State::Testing | State::Done)) = board::state_of_status(status) {
        return Some(format!("{id} is {}; its code is already built from this text.", state.label()));
    }
    if fm.roadmap_feature.is_some() && title.is_some_and(|t| clean_title(t) != fm.title) {
        return Some(format!("{id} came from the Roadmap, which finds it by its title; change its sections only."));
    }
    None
}

fn run_edit(
    components: &[Component],
    story: &str,
    title: Option<&str>,
    sections: &[SectionEdit],
    component: Option<&str>,
    deps: &Deps,
) -> ActionResult {
    let want = story.trim();
    // A reason that opens with the ticket's id keeps its capital; any other has its first letter lowered.
    let sentence = |id: &str, reason: &str| {
        let tail = if reason.starts_with(id) { reason.to_string() } else { lower_first(reason) };
        format!("Could not edit {id}: {tail}")
    };
    let fail = |reason: &str| ActionResult {
        kind: "edit".into(),
        ok: false,
        line: sentence(want, reason),
        story_id: want.to_string(),
        ..Default::default()
    };
    let hits: Vec<(&Component, &ParsedStory)> = components
        .iter()
        .filter(|c| component.is_none_or(|n| same_name(&c.name, n)))
        .flat_map(|c| c.stories.iter().map(move |s| (c, s)))
        .filter(|(_, s)| !want.is_empty() && same_name(&s.frontmatter.id, want))
        .collect();
    let (comp, s) = match hits.as_slice() {
        [] => match (deps.feature_id)(want).filter(|_| !want.is_empty()) {
            Some(key) => {
                let line = feature_not_ticket(&key).replace("keep or drop it on the Roadmap screen", "edit it on the Roadmap screen");
                return ActionResult { line, ..fail("") };
            }
            None => return fail("no such story in this project."),
        },
        [one] => *one,
        _ => return fail("more than one component has it; say which component."),
    };
    let id = s.frontmatter.id.clone();
    let fail_here = |reason: &str| ActionResult {
        line: sentence(&id, reason),
        story_id: id.clone(),
        story_file: s.file.clone(),
        component_path: comp.path.clone(),
        ..fail("")
    };
    let mut changed: Vec<String> = Vec::new();
    let mut compute = |current: &str| -> Result<String, String> {
        let parsed = crate::stories::parse_story_str(current).map_err(|_| format!("{id}'s file has an error; fix it first."))?;
        if let Some(why) = edit_refusal(&parsed, title) {
            return Err(why);
        }
        let edited = edit_ticket_text(current, title, sections)?;
        changed = edited.changed;
        Ok(edited.text)
    };
    match (deps.edit_story)(&s.file, &comp.path, &mut compute) {
        Err(e) if e.locked => fail_here(&format!("A run is using {id}. Edit it when the run has stopped.")),
        Err(e) => fail_here(&e.reason),
        Ok((before, after)) => {
            let now = title.map(clean_title).unwrap_or_else(|| s.frontmatter.title.clone());
            let ok = ActionResult {
                kind: "edit".into(),
                ok: true,
                story_id: id.clone(),
                story_file: s.file.clone(),
                component_path: comp.path.clone(),
                ..Default::default()
            };
            if before == after {
                ActionResult { line: format!("{id} already says that."), ..ok }
            } else {
                ActionResult {
                    line: format!("Edited {id} \"{now}\": {}", changed.join(", ")),
                    undo: Some(Undo::Edit { before, after }),
                    ..ok
                }
            }
        }
    }
}

/// The component a create goes to: the named one, or the only one.
fn create_component<'c>(components: &'c [Component], named: Option<&str>) -> Result<&'c Component, String> {
    match named {
        Some(n) => {
            let hits: Vec<&Component> = components.iter().filter(|c| same_name(&c.name, n)).collect();
            match hits.as_slice() {
                [] => Err(format!("no component named \"{}\".", n.trim())),
                [c] => Ok(c),
                _ => Err(format!("more than one component is named \"{}\".", n.trim())),
            }
        }
        None => match components {
            [] => Err("this project has no component.".into()),
            [c] => Ok(c),
            _ => {
                let names: Vec<&str> = components.iter().map(|c| c.name.as_str()).collect();
                Err(format!("say which component ({}).", names.join(", ")))
            }
        },
    }
}

fn run_create(
    components: &[Component],
    component: Option<&str>,
    title: &str,
    body: &str,
    story_type: Option<&str>,
    deps: &Deps,
) -> ActionResult {
    let shown_title = clean_title(title);
    let fail = |reason: &str| ActionResult {
        kind: "create".into(),
        ok: false,
        line: format!("Could not create \"{shown_title}\": {}", lower_first(reason)),
        ..Default::default()
    };
    let comp = match create_component(components, component) {
        Ok(c) => c,
        Err(e) => return fail(&e),
    };
    // Check the text before a number is taken, so a refused create burns none.
    if let Err(e) = new_story_text("X-0", title, body, story_type) {
        return fail(&e);
    }
    match write_new_story(comp, title, body, story_type, deps) {
        Err(e) => ActionResult { component_path: comp.path.clone(), ..fail(&e) },
        Ok((id, file, written)) => ActionResult {
            kind: "create".into(),
            ok: true,
            line: format!("Created {id} \"{shown_title}\" in Backlog"),
            story_id: id,
            story_file: file,
            component_path: comp.path.clone(),
            undo: Some(Undo::Create { written }),
            ..Default::default()
        },
    }
}

/// Writes `<id>.md` with a fresh id from the project's counter. The file is
/// created, never overwritten: while the name is taken, the next id is asked for.
/// Returns the id, the file and the text written.
fn write_new_story(
    comp: &Component,
    title: &str,
    body: &str,
    story_type: Option<&str>,
    deps: &Deps,
) -> Result<(String, String, String), String> {
    let dir = stories_dir_inside(Path::new(&comp.path))?;
    let mut id = (deps.next_id)()?;
    for _ in 0..CREATE_TRIES {
        let path = dir.join(format!("{id}.md"));
        let text = new_story_text(&id, title, body, story_type)?;
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => {
                if let Err(e) = f.write_all(text.as_bytes()).and_then(|_| f.sync_all()) {
                    drop(f);
                    let _ = std::fs::remove_file(&path);
                    return Err(format!("Cannot write the story: {e}"));
                }
                return Ok((id, path.to_string_lossy().to_string(), text));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                id = (deps.next_id)()?;
            }
            Err(e) => return Err(format!("Cannot write the story: {e}")),
        }
    }
    Err("No free ticket number was found.".into())
}

/// The component's stories folder (`config::stories_path`, spelled from the
/// component path as given, like the Board's story paths), made when missing.
/// Each step (`.mezkaa`, then `stories`) must canonicalise to a folder inside
/// the canonical component root, and is checked before the next is made, so a
/// symlink pointing out of the component never gets a folder or a story made
/// through it. A round's feedback ticket is written there too (`feedback_run`).
pub(crate) fn stories_dir_inside(root: &Path) -> Result<std::path::PathBuf, String> {
    let canon_root = std::fs::canonicalize(root).map_err(|_| FOREIGN)?;
    let stories = config::stories_path(root);
    let mezkaa = stories.parent().ok_or(FOREIGN)?.to_path_buf();
    for step in [&mezkaa, &stories] {
        if std::fs::symlink_metadata(step).is_err() {
            std::fs::create_dir(step).map_err(|e| format!("Cannot make the stories folder: {e}"))?;
        }
        let canon = std::fs::canonicalize(step).map_err(|_| FOREIGN)?;
        if !canon.starts_with(&canon_root) || !canon.is_dir() {
            return Err(FOREIGN.into());
        }
    }
    Ok(stories)
}

// ---- undo ----

/// Refuses a recorded file that does not lie in its component's stories folder.
fn check_inside(result: &ActionResult) -> Result<(), String> {
    let dir = std::fs::canonicalize(config::stories_path(Path::new(&result.component_path))).map_err(|_| FOREIGN)?;
    let file = std::fs::canonicalize(&result.story_file).map_err(|_| FOREIGN)?;
    if file.starts_with(&dir) {
        Ok(())
    } else {
        Err(FOREIGN.into())
    }
}

/// The file's exact bytes; a missing file is "gone".
fn read_bytes(path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => FILE_GONE.to_string(),
        _ => format!("Cannot read the story: {e}"),
    })
}

/// Why an Undo was refused. `keep_undo` is set only when the Board's move
/// rules refused it (a run is active), so the same Undo can work later; every
/// other refusal (file gone, changed, outside the component, a write error)
/// is final.
#[derive(Debug, Clone, PartialEq)]
pub struct UndoRefusal {
    pub reason: String,
    pub keep_undo: bool,
}

impl From<String> for UndoRefusal {
    fn from(reason: String) -> Self {
        UndoRefusal { reason, keep_undo: false }
    }
}

/// Undoes one carried-out action. A move's saved text is written back only
/// when the file still holds exactly what the move left, checked and written
/// under `Deps::guarded`; a create's file is deleted only when it still holds
/// exactly what was written. The caller marks the result undone on `Ok`.
pub fn undo(result: &ActionResult, deps: &Deps) -> Result<(), UndoRefusal> {
    if result.undone {
        return Err(NOTHING_TO_UNDO.to_string().into());
    }
    match &result.undo {
        None => Err(NOTHING_TO_UNDO.to_string().into()),
        Some(Undo::Move { before, after }) => {
            let path = Path::new(&result.story_file);
            if !path.exists() {
                return Err(FILE_GONE.to_string().into());
            }
            check_inside(result)?;
            // `guarded` refusing without entering the write means the Board's
            // move rules said no; that refusal keeps the Undo.
            let mut entered = false;
            (deps.guarded)(&result.story_file, &mut || {
                entered = true;
                if read_bytes(path)? != after.as_bytes() {
                    return Err(MOVE_CHANGED.into());
                }
                std::fs::write(path, before).map_err(|e| format!("Cannot write the story: {e}"))
            })
            .map_err(|reason| UndoRefusal { reason, keep_undo: !entered })
        }
        Some(Undo::Edit { before, after }) => {
            let path = Path::new(&result.story_file);
            if !path.exists() {
                return Err(FILE_GONE.to_string().into());
            }
            check_inside(result)?;
            let id = &result.story_id;
            let mut compute = |current: &str| -> Result<String, String> {
                if current == after {
                    Ok(before.clone())
                } else {
                    Err(format!("{id} {EDIT_CHANGED_TAIL}"))
                }
            };
            (deps.edit_story)(&result.story_file, &result.component_path, &mut compute)
                .map(|_| ())
                .map_err(|e| UndoRefusal { reason: e.reason, keep_undo: e.locked })
        }
        Some(Undo::Create { written }) => {
            let path = Path::new(&result.story_file);
            if !path.exists() {
                return Err(FILE_GONE.to_string().into());
            }
            check_inside(result)?;
            if read_bytes(path)? != written.as_bytes() {
                return Err(CREATE_CHANGED.to_string().into());
            }
            std::fs::remove_file(path).map_err(|e| format!("Cannot delete the story: {e}").into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{board, stories};
    use std::cell::{Cell, RefCell};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    /// A fresh temp directory, unique per call.
    fn tmp(tag: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("mezkaa_chat_actions_{tag}_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn col(id: &str, name: &str, state: &str) -> BoardColumn {
        BoardColumn { id: id.into(), name: name.into(), state: state.into() }
    }

    fn board3() -> Vec<BoardColumn> {
        vec![col("b", "Backlog", "backlog"), col("r", "Ready", "ready"), col("d", "Done", "done")]
    }

    const STORY_1: &str = "---\nid: STORY-1\ntitle: Export CSV\nstatus: ready\n---\n\n# Body\n\nkeep me\n";

    fn write_story(root: &Path, file: &str, text: &str) -> PathBuf {
        let dir = config::stories_path(root);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join(file);
        std::fs::write(&f, text).unwrap();
        f
    }

    fn component(name: &str, root: &Path, columns: Vec<BoardColumn>) -> Component {
        let dir = config::stories_path(root);
        let stories = if dir.exists() { stories::parse_stories(dir.to_string_lossy().to_string()).unwrap() } else { vec![] };
        Component { name: name.into(), path: root.to_string_lossy().to_string(), columns, stories }
    }

    fn read(p: &Path) -> String {
        std::fs::read_to_string(p).unwrap()
    }

    fn mv(story: &str, to: &str) -> Result<Action, String> {
        Ok(Action::Move { story: story.into(), to: to.into(), component: None })
    }

    fn create(component: Option<&str>, title: &str) -> Result<Action, String> {
        Ok(Action::Create {
            component: component.map(str::to_string),
            title: title.into(),
            body: "## Goal\n\nExport the report.".into(),
            story_type: None,
        })
    }

    /// The test double for `Deps`. `move_story` reads, calls `board::apply_move`
    /// with `columns`, reads; `guarded` runs the closure unless `refuse` is set
    /// (and first runs `before_write`, to simulate a change racing the lock);
    /// `next_id` hands out `TIDE-<next>`, counting up; `feature_id` finds `features`.
    struct Fake {
        columns: Vec<BoardColumn>,
        next: Cell<u32>,
        features: Vec<String>,
        move_err: Option<String>,
        refuse: Cell<bool>,
        before_write: RefCell<Option<Box<dyn Fn()>>>,
        guarded_calls: Cell<usize>,
        /// When set, `edit_story` refuses as the lock rule would, before running `compute`.
        edit_locked: Cell<bool>,
    }

    impl Fake {
        fn new(columns: Vec<BoardColumn>) -> Self {
            Fake {
                columns,
                next: Cell::new(1),
                features: Vec::new(),
                move_err: None,
                refuse: Cell::new(false),
                before_write: RefCell::new(None),
                guarded_calls: Cell::new(0),
                edit_locked: Cell::new(false),
            }
        }

        fn with<R>(&self, f: impl FnOnce(&Deps) -> R) -> R {
            let move_story = |file: &str, _component: &str, target: MoveTarget| -> Result<(String, String), String> {
                if let Some(e) = &self.move_err {
                    return Err(e.clone());
                }
                let before = std::fs::read_to_string(file).map_err(|e| e.to_string())?;
                board::apply_move(Path::new(file), &self.columns, &target)?;
                let after = std::fs::read_to_string(file).map_err(|e| e.to_string())?;
                Ok((before, after))
            };
            let guarded = |_file: &str, write: &mut dyn FnMut() -> Result<(), String>| -> Result<(), String> {
                self.guarded_calls.set(self.guarded_calls.get() + 1);
                if self.refuse.get() {
                    return Err("A run is active. Move the card when it has stopped.".into());
                }
                if let Some(hook) = self.before_write.borrow().as_ref() {
                    hook();
                }
                write()
            };
            let next_id = || -> Result<String, String> {
                let n = self.next.get();
                self.next.set(n + 1);
                Ok(format!("TIDE-{n}"))
            };
            let feature_id = |id: &str| self.features.iter().find(|f| f.eq_ignore_ascii_case(id)).cloned();
            let edit_story = |file: &str,
                              _component: &str,
                              compute: &mut dyn FnMut(&str) -> Result<String, String>|
             -> Result<(String, String), EditRefusal> {
                if self.edit_locked.get() {
                    return Err(EditRefusal { reason: "A run is active.".into(), locked: true });
                }
                let before = std::fs::read_to_string(file).map_err(|e| EditRefusal { reason: e.to_string(), locked: false })?;
                let after = compute(&before).map_err(|reason| EditRefusal { reason, locked: false })?;
                if after != before {
                    std::fs::write(file, &after).map_err(|e| EditRefusal { reason: e.to_string(), locked: false })?;
                }
                Ok((before, after))
            };
            let deps = Deps {
                move_story: &move_story,
                guarded: &guarded,
                next_id: &next_id,
                feature_id: &feature_id,
                edit_story: &edit_story,
            };
            f(&deps)
        }
    }

    // ---- parse_reply ----

    #[test]
    fn parse_reply_reads_move_and_create_and_strips_them() {
        let text = "Done, I moved it.\n\n```mezkaa-action\n{\"action\":\"move_ticket\",\"story\":\"STORY-12\",\"to\":\"Ready\"}\n```\nAnd a new one:\n```mezkaa-action\n{\"action\":\"create_ticket\",\"component\":\"tidepool\",\"title\":\"Add CSV\",\"body\":\"## Goal\",\"type\":\"bug\"}\n```\n";
        let p = parse_reply(text);
        assert_eq!(p.shown, "Done, I moved it.\n\nAnd a new one:");
        assert!(!p.shown.contains("mezkaa-action"));
        assert_eq!(
            p.blocks,
            vec![
                Ok(Action::Move { story: "STORY-12".into(), to: "Ready".into(), component: None }),
                Ok(Action::Create {
                    component: Some("tidepool".into()),
                    title: "Add CSV".into(),
                    body: "## Goal".into(),
                    story_type: Some("bug".into()),
                }),
            ]
        );
    }

    #[test]
    fn unclosed_action_fence_is_an_unreadable_block_and_hidden() {
        let text = "Here goes.\n```mezkaa-action\n{\"action\":";
        let p = parse_reply(text);
        assert_eq!(p.shown, "Here goes.");
        assert_eq!(p.blocks, vec![Err("{\"action\":".to_string())]);
    }

    const MOVE_JSON: &str = "{\"action\":\"move_ticket\",\"story\":\"STORY-1\",\"to\":\"Done\"}";

    fn a_move() -> Result<Action, String> {
        Ok(Action::Move { story: "STORY-1".into(), to: "Done".into(), component: None })
    }

    #[test]
    fn action_fence_inside_a_tilde_fence_is_text() {
        let text = format!("Quoted:\n~~~\n```mezkaa-action\n{MOVE_JSON}\n```\n~~~\nEnd.\n");
        let p = parse_reply(&text);
        assert!(p.blocks.is_empty());
        assert_eq!(p.shown, text.trim_end());
    }

    #[test]
    fn tildes_do_not_close_a_backtick_fence() {
        let text = format!("Quoted:\n```text\nquote\n~~~\n```mezkaa-action\n{MOVE_JSON}\n```\nEnd.\n");
        let p = parse_reply(&text);
        assert!(p.blocks.is_empty());
        assert_eq!(p.shown, text.trim_end());
        // and backticks do not close a tilde fence
        let text = format!("~~~\n```\n~~~mezkaa-action\n{MOVE_JSON}\n~~~\n");
        let p = parse_reply(&text);
        assert!(p.blocks.is_empty());
    }

    #[test]
    fn action_fence_indented_four_spaces_or_a_tab_is_text() {
        for indent in ["    ", "\t", "  \t"] {
            let text = format!("Code:\n{indent}```mezkaa-action\n{indent}{MOVE_JSON}\n{indent}```\n");
            let p = parse_reply(&text);
            assert!(p.blocks.is_empty(), "{indent:?}");
            assert_eq!(p.shown, text.trim_end());
        }
    }

    #[test]
    fn action_fence_indented_three_spaces_is_an_action() {
        let text = format!("Ok.\n   ```mezkaa-action\n{MOVE_JSON}\n   ```  \nAfter.\n");
        let p = parse_reply(&text);
        assert_eq!(p.blocks, vec![a_move()]);
        assert_eq!(p.shown, "Ok.\nAfter.");
    }

    #[test]
    fn tilde_action_fence_is_an_action() {
        let text = format!("Ok.\n~~~mezkaa-action\n{MOVE_JSON}\n~~~~\n");
        let p = parse_reply(&text);
        assert_eq!(p.blocks, vec![a_move()]);
        assert_eq!(p.shown, "Ok.");
    }

    #[test]
    fn closing_fence_indented_four_spaces_does_not_close() {
        let text = format!("Ok.\n```mezkaa-action\n{MOVE_JSON}\n    ```\nmore\n");
        let p = parse_reply(&text);
        assert_eq!(p.blocks, vec![Err(format!("{MOVE_JSON}\n    ```\nmore"))]);
        assert_eq!(p.shown, "Ok.");
    }

    #[test]
    fn unicode_whitespace_after_the_info_string_makes_it_text() {
        for ws in ['\u{85}', '\u{a0}'] {
            let text = format!("Look:\n```mezkaa-action{ws}\n{MOVE_JSON}\n```\n");
            let p = parse_reply(&text);
            assert!(p.blocks.is_empty(), "{ws:?}");
            assert_eq!(p.shown, text.trim_end());
            assert!(p.shown.contains(&format!("mezkaa-action{ws}")));
        }
        // spaces and tabs around the info string are still trimmed
        let p = parse_reply(&format!("```\t mezkaa-action \t\n{MOVE_JSON}\n```"));
        assert_eq!(p.blocks, vec![a_move()]);
    }

    #[test]
    fn crlf_reply_yields_the_action_and_hides_it() {
        let text = format!("Moved it.\r\n```mezkaa-action\r\n{MOVE_JSON}\r\n```\r\nBye.\r\n");
        let p = parse_reply(&text);
        assert_eq!(p.blocks, vec![a_move()]);
        assert_eq!(p.shown, "Moved it.\r\nBye.");
    }

    #[test]
    fn closing_fence_followed_by_nbsp_does_not_close() {
        let text = format!("Ok.\n```mezkaa-action\n{MOVE_JSON}\n```\u{a0}\n");
        let p = parse_reply(&text);
        assert_eq!(p.blocks, vec![Err(format!("{MOVE_JSON}\n```\u{a0}"))]);
        assert_eq!(p.shown, "Ok.");
        // spaces and tabs after a closing fence are fine
        let p = parse_reply(&format!("```mezkaa-action\n{MOVE_JSON}\n``` \t\n"));
        assert_eq!(p.blocks, vec![a_move()]);
        // only one trailing `\r` is a line ending; a second is content
        let p = parse_reply(&format!("```mezkaa-action\n{MOVE_JSON}\n```\r\r\n"));
        assert!(matches!(p.blocks.as_slice(), [Err(_)]), "{:?}", p.blocks);
    }

    #[test]
    fn trailing_text_after_the_json_is_unreadable() {
        let text = format!("```mezkaa-action\n{MOVE_JSON} and more\n```\n");
        let p = parse_reply(&text);
        assert_eq!(p.blocks, vec![Err(format!("{MOVE_JSON} and more"))]);
    }

    #[test]
    fn other_info_strings_are_text() {
        for info in ["mezkaa-action json", "Mezkaa-Action", "mezkaa-actions"] {
            let text = format!("Look:\n```{info}\n{MOVE_JSON}\n```\n");
            let p = parse_reply(&text);
            assert!(p.blocks.is_empty(), "{info}");
            assert_eq!(p.shown, text.trim_end());
            assert!(p.shown.contains(info));
        }
        let p = parse_reply(&format!("```  mezkaa-action  \n{MOVE_JSON}\n```"));
        assert_eq!(p.blocks, vec![a_move()]);
    }

    #[test]
    fn action_fence_inside_a_longer_fence_is_text() {
        let text = "The file says:\n````text\n```mezkaa-action\n{\"action\":\"move_ticket\",\"story\":\"STORY-1\",\"to\":\"Done\"}\n```\n````\nThat is all.\n";
        let p = parse_reply(text);
        assert!(p.blocks.is_empty());
        assert_eq!(p.shown, text.trim());
    }

    #[test]
    fn action_fence_inside_a_bare_fence_is_text() {
        let text = "Quoted:\n```\n```mezkaa-action\n{\"action\":\"move_ticket\",\"story\":\"STORY-1\",\"to\":\"Done\"}\n```\n";
        let p = parse_reply(text);
        assert!(p.blocks.is_empty());
        assert_eq!(p.shown, text.trim_end());
    }

    #[test]
    fn bad_json_or_unknown_action_is_err() {
        for content in ["{\"action\":\"delete_ticket\"}", "not json", "{\"action\":\"move_ticket\",\"story\":\"STORY-1\"}"] {
            let p = parse_reply(&format!("x\n```mezkaa-action\n{content}\n```\n"));
            assert_eq!(p.blocks, vec![Err(content.to_string())], "{content}");
            assert_eq!(p.shown, "x");
        }
        let p = parse_reply("```mezkaa-action\n{\"action\":\"create_ticket\",\"title\":7,\"body\":\"b\"}\n```");
        assert!(p.blocks[0].is_err());
    }

    #[test]
    fn plain_reply_has_no_blocks() {
        let text = "STORY-3 is parked because its tests fail.\n\n```rust\nfn main() {}\n```\n\n";
        let p = parse_reply(text);
        assert!(p.blocks.is_empty());
        assert_eq!(p.shown, text.trim_end());
    }

    // ---- resolve_target ----

    #[test]
    fn resolve_target_by_name_ignoring_case() {
        let (t, name) = resolve_target(&board3(), "  done ").unwrap();
        assert_eq!(t, MoveTarget::Column("d".into()));
        assert_eq!(name, "Done");
    }

    #[test]
    fn resolve_target_no_board_uses_states() {
        for to in ["in progress", "in_progress", "In Progress"] {
            let (t, name) = resolve_target(&[], to).unwrap();
            assert_eq!(t, MoveTarget::State(State::InProgress));
            assert_eq!(name, "In progress");
        }
        assert!(resolve_target(&[], "doing").is_err());
    }

    #[test]
    fn resolve_target_unknown_and_ambiguous() {
        assert_eq!(resolve_target(&board3(), "Later"), Err("No column named \"Later\".".into()));
        let twice = vec![col("a", "Ready", "ready"), col("b", "ready", "ready")];
        assert_eq!(resolve_target(&twice, "READY"), Err("Two columns are named \"READY\".".into()));
        assert_eq!(resolve_target(&board3(), "in_progress"), Err("No column named \"in_progress\".".into()));
    }

    // ---- numbers and new stories ----

    #[test]
    fn a_chat_ticket_carries_no_design() {
        let t = new_story_text(
            "STORY-3", "Match the mockup", "Use the design: https://www.figma.com/design/A and links: https://x.io", Some("ui"),
        ).unwrap();
        let p = stories::parse_story_str(&t).unwrap();
        assert!(p.frontmatter.design.is_none());
        let fm_text = t.split("\n---\n").next().unwrap();
        assert!(!fm_text.contains("design"), "{fm_text}");
    }

    #[test]
    fn new_story_text_parses_back_as_backlog() {
        let t = new_story_text("STORY-13", "  Add CSV export  ", "\n## Goal\n\nExport.\n\n", Some("spaceship")).unwrap();
        let p = stories::parse_story_str(&t).unwrap();
        assert!(p.error.is_none());
        assert_eq!(p.frontmatter.id, "STORY-13");
        assert_eq!(p.frontmatter.title, "Add CSV export");
        assert_eq!(p.frontmatter.status.as_deref(), Some("backlog"));
        assert_eq!(p.frontmatter.story_type.as_deref(), Some("feature"));
        assert_eq!(p.frontmatter.priority.as_deref(), Some("P2"));
        assert!(p.frontmatter.feature.is_none() && p.frontmatter.column.is_none());
        assert_eq!(p.body.trim(), "## Goal\n\nExport.");
        let bug = new_story_text("STORY-1", "t", "b", Some("bug")).unwrap();
        assert_eq!(stories::parse_story_str(&bug).unwrap().frontmatter.story_type.as_deref(), Some("bug"));
        let long = new_story_text("STORY-1", &"é".repeat(200), "b", None).unwrap();
        assert_eq!(stories::parse_story_str(&long).unwrap().frontmatter.title.chars().count(), 120);
    }

    #[test]
    fn new_story_text_title_cannot_break_the_frontmatter() {
        let titles = [
            ("x\n---\ny", "x --- y"),
            ("a\r\nstatus: done\r\n", "a status: done"),
            ("tab\there\u{0}and\u{1b}esc\u{85}nel", "tab here and esc nel"),
            ("line\u{2028}sep   wide", "line sep wide"),
            ("---", "---"),
        ];
        for (raw, want) in titles {
            let t = new_story_text("STORY-1", raw, "body", None).unwrap();
            let p = stories::parse_story_str(&t).unwrap();
            assert_eq!(p.frontmatter.title, want, "{raw:?}");
            assert_eq!(p.frontmatter.status.as_deref(), Some("backlog"), "{raw:?}");
            assert_eq!(p.frontmatter.id, "STORY-1");
            assert_eq!(p.body.trim(), "body");
        }
        assert_eq!(new_story_text("STORY-1", "\n\r\t\u{0}", "b", None), Err("The title is empty.".into()));
    }

    #[test]
    fn new_story_text_body_cannot_reach_the_frontmatter() {
        let bodies = [
            "---\nstatus: done\n---\nhi",
            "intro\n---\nstatus: done\nfeature: x\n---\n",
            "---",
            "\u{feff}---\nid: STORY-9\n---",
        ];
        for body in bodies {
            match new_story_text("STORY-1", "T", body, None) {
                Ok(t) => {
                    let p = stories::parse_story_str(&t).unwrap();
                    assert_eq!(p.frontmatter.status.as_deref(), Some("backlog"), "{body:?}");
                    assert_eq!(p.frontmatter.id, "STORY-1", "{body:?}");
                    assert!(p.frontmatter.feature.is_none(), "{body:?}");
                    assert_eq!(p.body.trim(), body.trim(), "{body:?}");
                }
                Err(e) => assert_eq!(e, "The text cannot be used.", "{body:?}"),
            }
        }
        // CRLF line endings in the body are written as LF, and still round-trip.
        let t = new_story_text("STORY-1", "T", "a\r\nb\r\n", None).unwrap();
        assert_eq!(stories::parse_story_str(&t).unwrap().body.trim(), "a\nb");
    }

    #[test]
    fn render_checked_refuses_a_text_that_does_not_read_back() {
        let fm = |title: &str| Frontmatter {
            id: "STORY-1".into(),
            title: title.into(),
            story_type: Some("feature".into()),
            priority: Some("P2".into()),
            status: Some("backlog".into()),
            ..Default::default()
        };
        // Without the title clean-up, serde_yaml writes this as an indented
        // `|-` block whose `---` line closes the frontmatter early.
        assert_eq!(render_checked(&fm("x\n---\ny"), "b"), Err("The title cannot be used.".into()));
        assert!(render_checked(&fm("x --- y"), "b").is_ok());
    }

    #[test]
    fn new_story_text_rejects_empty_and_long() {
        assert_eq!(new_story_text("STORY-1", "   ", "b", None), Err("The title is empty.".into()));
        assert_eq!(new_story_text("STORY-1", "t", " \n ", None), Err("The text is empty.".into()));
        assert_eq!(new_story_text("STORY-1", "t", &"x".repeat(BODY_MAX + 1), None), Err("The text is too long.".into()));
        assert!(new_story_text("STORY-1", "t", &"x".repeat(BODY_MAX), None).is_ok());
    }

    // ---- run_actions: move ----

    #[test]
    fn move_action_moves_and_records_undo() {
        let root = tmp("move");
        let f = write_story(&root, "STORY-1.md", STORY_1);
        let comps = [component("app", &root, board3())];
        let fake = Fake::new(board3());
        let r = fake.with(|d| run_actions(&comps, &[mv("story-1", "done")], d));
        assert_eq!(r.len(), 1);
        let r = &r[0];
        assert!(r.ok, "{}", r.line);
        assert_eq!(r.kind, "move");
        assert_eq!(r.line, "Moved STORY-1 \"Export CSV\" to Done");
        assert_eq!(r.story_id, "STORY-1");
        assert_eq!(r.story_file, f.to_string_lossy());
        assert_eq!(r.component_path, root.to_string_lossy());
        let now = read(&f);
        assert_eq!(stories::parse_story_file(&f).unwrap().frontmatter.status.as_deref(), Some("done"));
        assert_eq!(r.undo, Some(Undo::Move { before: STORY_1.to_string(), after: now }));
    }

    #[test]
    fn a_pending_key_rename_refuses_every_action() {
        let root = tmp("keys");
        let f = write_story(&root, "STORY-1.md", STORY_1);
        let j = crate::rekey::Journal {
            key: "TIDE".into(),
            project: "Tidepool".into(),
            tickets: Default::default(),
            features: Default::default(),
            last_n: 0,
            error: Some("roadmap.json could not be read".into()),
        };
        crate::rekey::write_journal(&root, &j).unwrap();
        let text = "Ticket keys for Tidepool could not be switched: roadmap.json could not be read. Fix it and restart Mezkaa.";
        let comps = [component("app", &root, board3())];
        let fake = Fake::new(board3());
        let r = fake.with(|d| run_actions(&comps, &[mv("story-1", "done"), create(None, "Add CSV")], d));
        assert_eq!(r.len(), 2);
        assert_eq!((r[0].kind.as_str(), r[0].ok, r[0].line.as_str(), r[0].story_id.as_str()), ("move", false, text, "story-1"));
        assert_eq!((r[1].kind.as_str(), r[1].ok, r[1].line.as_str()), ("create", false, text));
        assert!(r.iter().all(|x| x.undo.is_none()));
        assert_eq!(read(&f), STORY_1, "nothing moved");
        assert_eq!(fake.next.get(), 1, "no number taken");
        let names: Vec<String> = std::fs::read_dir(f.parent().unwrap()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["STORY-1.md"], "nothing created");
    }

    #[test]
    fn move_action_refused_by_the_board_says_why() {
        let root = tmp("refused");
        let f = write_story(&root, "STORY-1.md", STORY_1);
        let comps = [component("app", &root, board3())];
        let mut fake = Fake::new(board3());
        fake.move_err = Some("A run is active. Move the card when it has stopped.".into());
        let r = fake.with(|d| run_actions(&comps, &[mv("STORY-1", "Done")], d));
        assert!(!r[0].ok);
        assert_eq!(r[0].kind, "move");
        assert_eq!(r[0].line, "Could not move STORY-1: a run is active. Move the card when it has stopped.");
        assert_eq!(r[0].undo, None);
        assert_eq!(read(&f), STORY_1);
    }

    #[test]
    fn move_action_unknown_story_and_ambiguous_story() {
        let a = tmp("amb_a");
        let b = tmp("amb_b");
        write_story(&a, "STORY-1.md", STORY_1);
        write_story(&b, "STORY-1.md", STORY_1);
        let comps = [component("app", &a, board3()), component("web", &b, board3())];
        let fake = Fake::new(board3());
        let r = fake.with(|d| {
            run_actions(
                &comps,
                &[
                    mv("STORY-7", "Done"),
                    mv("STORY-1", "Done"),
                    Ok(Action::Move { story: "STORY-1".into(), to: "Later".into(), component: Some("WEB".into()) }),
                    Ok(Action::Move { story: "STORY-1".into(), to: "Done".into(), component: Some("nope".into()) }),
                ],
                d,
            )
        });
        assert_eq!(r[0].line, "Could not move STORY-7: no such story in this project.");
        assert_eq!(r[1].line, "Could not move STORY-1: more than one component has it; say which component.");
        assert_eq!(r[2].line, "Could not move STORY-1: no column named \"Later\".");
        assert_eq!(r[3].line, "Could not move STORY-1: no such story in this project.");
        assert!(r.iter().all(|x| !x.ok && x.kind == "move" && x.undo.is_none()));
        assert_eq!(read(&config::stories_path(&a).join("STORY-1.md")), STORY_1);
        assert_eq!(read(&config::stories_path(&b).join("STORY-1.md")), STORY_1);
    }

    #[test]
    fn move_action_named_component_picks_one() {
        let a = tmp("named_a");
        let b = tmp("named_b");
        write_story(&a, "STORY-1.md", STORY_1);
        let fb = write_story(&b, "STORY-1.md", STORY_1);
        let comps = [component("app", &a, board3()), component("web", &b, board3())];
        let fake = Fake::new(board3());
        let r = fake.with(|d| {
            run_actions(
                &comps,
                &[Ok(Action::Move { story: "STORY-1".into(), to: "Done".into(), component: Some(" Web ".into()) })],
                d,
            )
        });
        assert!(r[0].ok, "{}", r[0].line);
        assert_eq!(r[0].story_file, fb.to_string_lossy());
        assert_eq!(read(&config::stories_path(&a).join("STORY-1.md")), STORY_1);
    }

    #[test]
    fn move_ticket_refuses_a_feature_key() {
        let root = tmp("feature_key");
        let f = write_story(&root, "STORY-1.md", STORY_1);
        let comps = [component("app", &root, board3())];
        let mut fake = Fake::new(board3());
        fake.features = vec!["TIDE-3".into()];
        let r = fake.with(|d| {
            run_actions(
                &comps,
                &[mv(" tide-3 ", "Done"), Ok(Action::Move { story: "TIDE-3".into(), to: "Done".into(), component: Some("app".into()) }), mv("TIDE-4", "Done")],
                d,
            )
        });
        let line = "TIDE-3 is a roadmap feature, not a ticket; keep or drop it on the Roadmap screen.";
        assert_eq!((r[0].ok, r[0].kind.as_str(), r[0].line.as_str()), (false, "move", line));
        assert_eq!((r[1].ok, r[1].line.as_str()), (false, line));
        assert_eq!(r[2].line, "Could not move TIDE-4: no such story in this project.");
        assert!(r.iter().all(|x| x.undo.is_none()));
        assert_eq!(fake.guarded_calls.get(), 0);
        assert_eq!(read(&f), STORY_1);
    }

    // ---- run_actions: create ----

    #[test]
    fn create_action_writes_a_backlog_story() {
        let root = tmp("create");
        write_story(&root, "STORY-12.md", &STORY_1.replace("STORY-1", "STORY-12"));
        let comps = [component("app", &root, vec![])];
        let fake = Fake::new(vec![]);
        fake.next.set(13);
        let r = fake.with(|d| run_actions(&comps, &[create(None, "  Add CSV export ")], d));
        let r = &r[0];
        assert!(r.ok, "{}", r.line);
        assert_eq!(r.kind, "create");
        assert_eq!(r.line, "Created TIDE-13 \"Add CSV export\" in Backlog");
        assert_eq!(r.story_id, "TIDE-13");
        let f = config::stories_path(&root).join("TIDE-13.md");
        assert_eq!(r.story_file, f.to_string_lossy());
        assert_eq!(r.component_path, root.to_string_lossy());
        let text = read(&f);
        assert_eq!(r.undo, Some(Undo::Create { written: text.clone() }));
        let p = stories::parse_story_str(&text).unwrap();
        assert_eq!(p.frontmatter.status.as_deref(), Some("backlog"));
        assert_eq!(p.frontmatter.id, "TIDE-13");
    }

    /// Runs `blocks` on the project's components with the production counter (`reserve_ids_in`).
    fn run_counted(db: &crate::db::Db, gid: i64, paths: &[String], blocks: &[Result<Action, String>]) -> Vec<ActionResult> {
        let comps: Vec<Component> = paths.iter().enumerate().map(|(i, p)| component(&format!("c{i}"), Path::new(p), vec![])).collect();
        let fake = Fake::new(vec![]);
        let next_id = || -> Result<String, String> { crate::reserve_ids_in(db, gid, 1)?.pop().ok_or_else(|| "none".to_string()) };
        let no_feature = |_: &str| None;
        fake.with(|d| {
            let deps = Deps { next_id: &next_id, feature_id: &no_feature, ..*d };
            run_actions(&comps, blocks, &deps)
        })
    }

    #[test]
    fn chat_create_uses_project_key() {
        let (base, paths) = crate::tests::keys_project("chat_key", &["app", "cli"]);
        crate::tests::keys_ticket(&paths[0], "STORY-12");
        let (db, gid) = crate::test_db_with_project("Tidepool", &paths);
        let r = run_counted(&db, gid, &paths, &[create(Some("c0"), "One"), create(Some("c1"), "Two")]);
        assert_eq!(r[0].line, "Created TIDE-13 \"One\" in Backlog");
        assert_eq!(r[1].line, "Created TIDE-14 \"Two\" in Backlog", "numbers run across the components");
        assert!(config::stories_path(Path::new(&paths[1])).join("TIDE-14.md").is_file());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn chat_ticket_after_features_skips_their_numbers() {
        let (base, paths) = crate::tests::keys_project("chat_features", &["app"]);
        let features = ["TIDE-1", "TIDE-2", "TIDE-3"].iter().map(|id| crate::tests::keys_feature(id, &[])).collect();
        crate::tests::keys_roadmap(&paths[0], features);
        let (db, gid) = crate::test_db_with_project("Tidepool", &paths);
        let r = run_counted(&db, gid, &paths, &[create(None, "After the roadmap")]);
        assert_eq!(r[0].story_id, "TIDE-4", "{}", r[0].line);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn create_action_gives_up_when_every_id_is_taken() {
        let root = tmp("all_taken");
        write_story(&root, "TIDE-1.md", "---\nid: CSV-1\ntitle: Other\n---\n\nmine\n");
        let comps = [component("app", &root, vec![])];
        let fake = Fake::new(vec![]);
        let same = || -> Result<String, String> { Ok("TIDE-1".into()) };
        let r = fake.with(|d| run_actions(&comps, &[create(None, "Add CSV")], &Deps { next_id: &same, ..*d }));
        assert_eq!(r[0].line, "Could not create \"Add CSV\": no free ticket number was found.");
        assert!(!r[0].ok && r[0].undo.is_none());
    }

    #[test]
    fn create_action_makes_the_stories_dir() {
        let root = tmp("create_dir");
        let comps = [component("app", &root, vec![])];
        let r = Fake::new(vec![]).with(|d| run_actions(&comps, &[create(Some("APP"), "First")], d));
        assert!(r[0].ok, "{}", r[0].line);
        assert_eq!(r[0].line, "Created TIDE-1 \"First\" in Backlog");
        assert!(config::stories_path(&root).join("TIDE-1.md").is_file());
    }

    #[test]
    fn create_action_needs_a_component_when_several() {
        let a = tmp("several_a");
        let b = tmp("several_b");
        let comps = [component("app", &a, vec![]), component("web", &b, vec![])];
        let r = Fake::new(vec![]).with(|d| {
            run_actions(&comps, &[create(None, "Add CSV"), create(Some("ios"), "Add CSV"), create(None, "  ")], d)
        });
        assert_eq!(r[0].line, "Could not create \"Add CSV\": say which component (app, web).");
        assert_eq!(r[1].line, "Could not create \"Add CSV\": no component named \"ios\".");
        assert!(r.iter().all(|x| !x.ok && x.kind == "create" && x.undo.is_none()));
        assert!(!config::stories_path(&a).exists() && !config::stories_path(&b).exists());
    }

    #[test]
    fn create_action_reports_a_bad_text() {
        let root = tmp("bad_text");
        let comps = [component("app", &root, vec![])];
        let bad = Ok(Action::Create { component: None, title: "T".into(), body: " ".into(), story_type: None });
        let r = Fake::new(vec![]).with(|d| run_actions(&comps, &[create(None, " "), bad], d));
        assert_eq!(r[0].line, "Could not create \"\": the title is empty.");
        assert_eq!(r[1].line, "Could not create \"T\": the text is empty.");
        assert!(!config::stories_path(&root).exists());
    }

    #[cfg(unix)]
    #[test]
    fn create_action_refuses_a_stories_dir_outside_the_component() {
        for link in [".mezkaa/stories", ".mezkaa"] {
            let root = tmp("link_root");
            let outside = tmp("link_outside");
            let at = root.join(link);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            if link == ".mezkaa" {
                std::fs::create_dir_all(outside.join("stories")).unwrap();
            }
            std::os::unix::fs::symlink(&outside, &at).unwrap();
            let comps = [component("app", &root, vec![])];
            let r = Fake::new(vec![]).with(|d| run_actions(&comps, &[create(None, "Add CSV")], d));
            assert!(!r[0].ok, "{link}");
            assert_eq!(r[0].line, "Could not create \"Add CSV\": that story does not belong to this component.");
            assert_eq!(r[0].undo, None);
            let left: Vec<_> = walk(&outside);
            assert!(left.iter().all(|p| p.is_dir()), "{link}: {left:?}");
        }
    }

    /// Every path under `dir`, recursively.
    fn walk(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                out.extend(walk(&p));
            }
            out.push(p);
        }
        out
    }

    #[test]
    fn create_action_skips_an_existing_file() {
        let root = tmp("skip");
        // A file named TIDE-1.md whose id is not a key: the counter says 1, the file is taken.
        let taken = write_story(&root, "TIDE-1.md", "---\nid: CSV-1\ntitle: Other\n---\n\nmine\n");
        let comps = [component("app", &root, vec![])];
        let fake = Fake::new(vec![]);
        let r = fake.with(|d| run_actions(&comps, &[create(None, "Add CSV")], d));
        assert!(r[0].ok, "{}", r[0].line);
        assert_eq!(r[0].line, "Created TIDE-2 \"Add CSV\" in Backlog");
        assert_eq!(read(&taken), "---\nid: CSV-1\ntitle: Other\n---\n\nmine\n");
        assert!(config::stories_path(&root).join("TIDE-2.md").is_file());
        assert_eq!(fake.next.get(), 3, "the taken name cost one id, the file the next");
    }

    // ---- run_actions: limits and order ----

    #[test]
    fn ten_actions_run_eleven_change_nothing() {
        let root = tmp("too_many");
        let f = write_story(&root, "STORY-1.md", STORY_1);
        let comps = [component("app", &root, board3())];
        let blocks: Vec<_> = (0..11).map(|_| mv("STORY-1", "Done")).collect();
        let r = Fake::new(board3()).with(|d| run_actions(&comps, &blocks, d));
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].kind, "too_many");
        assert!(!r[0].ok);
        assert_eq!(r[0].line, "Mohawer asked for 11 changes at once; Mezkaa does at most 10 per reply. Nothing was changed.");
        assert_eq!(read(&f), STORY_1);
        let ten: Vec<_> = (0..10).map(|_| mv("STORY-1", "Done")).collect();
        assert_eq!(Fake::new(board3()).with(|d| run_actions(&comps, &ten, d)).len(), 10);
    }

    #[test]
    fn one_bad_block_does_not_stop_the_next() {
        let root = tmp("order");
        let f = write_story(&root, "STORY-1.md", STORY_1);
        let comps = [component("app", &root, board3())];
        let blocks = vec![Err("not json".to_string()), mv("STORY-9", "Done"), mv("STORY-1", "Done"), create(None, "New")];
        let r = Fake::new(board3()).with(|d| run_actions(&comps, &blocks, d));
        assert_eq!(r.len(), 4);
        assert_eq!(r[0].kind, "unreadable");
        assert!(!r[0].ok);
        assert_eq!(r[0].line, "Mohawer asked for something Mezkaa did not understand.");
        assert_eq!(r[0].note.as_deref(), Some("not json"));
        assert!(!r[1].ok);
        assert!(r[2].ok, "{}", r[2].line);
        assert!(r[3].ok, "{}", r[3].line);
        assert_eq!(r[3].line, "Created TIDE-1 \"New\" in Backlog");
        assert!(read(&f).contains("status: done"));
    }

    // ---- web_lookup ----

    fn lookup(q: &str) -> Result<Action, String> {
        Ok(Action::WebLookup { question: q.into() })
    }

    #[test]
    fn parse_web_lookup() {
        let text = "I can't see that from here.\n\n```mezkaa-action\n{\"action\": \"web_lookup\", \"question\": \"  What is the latest SwiftUI Table API?  \"}\n```\n";
        let p = parse_reply(text);
        assert_eq!(p.shown, "I can't see that from here.");
        assert_eq!(p.blocks, vec![lookup("What is the latest SwiftUI Table API?")]);
        // Line breaks inside the question become one line.
        let p = parse_reply("```mezkaa-action\n{\"action\": \"web_lookup\", \"question\": \"a\\nb\\t c\"}\n```\n");
        assert_eq!(p.blocks, vec![lookup("a b c")]);
    }

    #[test]
    fn web_lookup_empty_or_long_question_is_unreadable() {
        let block = |q: &str| format!("```mezkaa-action\n{}\n```\n", serde_json::json!({"action": "web_lookup", "question": q}));
        for q in ["", "   ", "\n\t "] {
            assert!(parse_reply(&block(q)).blocks[0].is_err(), "{q:?}");
        }
        let long = "x".repeat(QUESTION_MAX + 1);
        assert!(parse_reply(&block(&long)).blocks[0].is_err());
        let at_max = "é".repeat(QUESTION_MAX);
        assert_eq!(parse_reply(&block(&format!("  {at_max} "))).blocks, vec![lookup(&at_max)], "counted in characters, after trimming");
        // No question, or not a string.
        for raw in [r#"{"action": "web_lookup"}"#, r#"{"action": "web_lookup", "question": 3}"#] {
            assert!(parse_reply(&format!("```mezkaa-action\n{raw}\n```\n")).blocks[0].is_err(), "{raw}");
        }
        assert_eq!(QUESTION_MAX, 300);
    }

    #[test]
    fn web_lookup_question_with_an_invisible_character_is_unreadable() {
        // A question the user taps must be all they can see: no format, private-use, tag,
        // bidi-control, zero-width, variation-selector or unassigned character in it.
        let block = |q: &str| format!("```mezkaa-action\n{}\n```\n", serde_json::json!({"action": "web_lookup", "question": q}));
        for (name, c) in [
            ("zero-width space", '\u{200B}'),
            ("zero-width joiner", '\u{200D}'),
            ("bidi override", '\u{202E}'),
            ("bidi isolate", '\u{2066}'),
            ("arabic letter mark", '\u{061C}'),
            ("word joiner", '\u{2060}'),
            ("byte order mark", '\u{FEFF}'),
            ("soft hyphen", '\u{00AD}'),
            ("tag letter", '\u{E0041}'),
            ("tag cancel", '\u{E007F}'),
            ("private use", '\u{E000}'),
            ("supplementary private use", '\u{F0000}'),
            ("variation selector", '\u{FE0F}'),
            ("variation selector supplement", '\u{E0100}'),
            ("mongolian vowel separator", '\u{180E}'),
            ("hangul filler", '\u{3164}'),
            ("combining grapheme joiner", '\u{034F}'),
            ("noncharacter", '\u{FDD0}'),
            ("unassigned plane", '\u{50000}'),
            ("interlinear annotation", '\u{FFF9}'),
        ] {
            let q = format!("Is SwiftData{c} stable?");
            assert!(parse_reply(&block(&q)).blocks[0].is_err(), "{name}: U+{:04X}", c as u32);
            assert!(invisible(c), "{name}");
        }
        // Visible text of any script still reads, and line breaks and tabs become spaces.
        for q in ["Is SwiftData stable on macOS 15?", "ما هو أحدث إصدار من Swift؟", "Café crème — 2026 ☕ 日本語", "a\nb\tc"] {
            assert!(parse_reply(&block(q)).blocks[0].is_ok(), "{q}");
        }
    }

    #[test]
    fn web_lookup_card_runs_nothing() {
        let root = tmp("lookup_card");
        let f = write_story(&root, "STORY-1.md", STORY_1);
        let comps = [component("app", &root, board3())];
        let before = walk(&root);
        let fake = Fake::new(board3());
        let r = fake.with(|d| run_actions(&comps, &[lookup("Is SwiftData stable on macOS 15?")], d));
        assert_eq!(
            r,
            vec![ActionResult {
                kind: "web_lookup".into(),
                ok: true,
                line: "Look this up on the web: Is SwiftData stable on macOS 15?".into(),
                ..Default::default()
            }]
        );
        assert!(r[0].undo.is_none() && !r[0].undone && r[0].note.is_none());
        // Nothing was asked of the Board or the counter, and no file changed.
        assert_eq!(fake.guarded_calls.get(), 0);
        assert_eq!(fake.next.get(), 1);
        assert_eq!(read(&f), STORY_1);
        assert_eq!(walk(&root), before, "no file made");
    }

    #[test]
    fn second_web_lookup_is_refused() {
        let root = tmp("lookup_twice");
        write_story(&root, "STORY-1.md", STORY_1);
        let comps = [component("app", &root, board3())];
        let blocks = vec![lookup("first"), mv("STORY-1", "Done"), lookup("second")];
        let r = Fake::new(board3()).with(|d| run_actions(&comps, &blocks, d));
        assert_eq!(r.len(), 3);
        assert_eq!((r[0].kind.as_str(), r[0].ok), ("web_lookup", true));
        assert!(r[1].ok, "{}", r[1].line);
        assert_eq!((r[2].kind.as_str(), r[2].ok, r[2].line.as_str()), ("refused", false, "One web lookup per reply."));
        // An unreadable lookup block is not a lookup: the next readable one still counts as the first.
        let r = Fake::new(board3()).with(|d| run_actions(&comps, &[Err("{\"action\":\"web_lookup\"}".into()), lookup("q")], d));
        assert_eq!((r[1].kind.as_str(), r[1].ok), ("web_lookup", true));
    }

    #[test]
    fn follow_up_turn_refuses_web_lookup() {
        let root = tmp("lookup_follow_up");
        let f = write_story(&root, "STORY-1.md", STORY_1);
        let comps = [component("app", &root, board3())];
        let blocks = vec![lookup("again?")];
        let r = Fake::new(board3()).with(|d| run_actions_with(&comps, &blocks, d, true));
        assert_eq!(
            (r[0].kind.as_str(), r[0].ok, r[0].line.as_str()),
            ("refused", false, "A web answer can't ask for another lookup.")
        );
        assert_eq!(read(&f), STORY_1);
        // `run_actions` is the turn that may ask.
        let r = Fake::new(board3()).with(|d| run_actions(&comps, &[lookup("q")], d));
        assert!(r[0].ok);
    }

    #[test]
    fn follow_up_turn_refuses_every_ticket_action() {
        // A web page steers the follow-up turn: it changes no ticket (ruling, final fix wave);
        // the user can ask again in a new message.
        let root = tmp("follow_up_tickets");
        let f = write_story(&root, "STORY-1.md", STORY_1);
        let comps = [component("app", &root, board3())];
        let before = walk(&root);
        let blocks = vec![
            mv("STORY-1", "Done"),
            create(None, "New"),
            edit("STORY-1", Some("Renamed"), vec![]),
            lookup("again?"),
            Err("not json".to_string()),
        ];
        let fake = Fake::new(board3());
        let r = fake.with(|d| run_actions_with(&comps, &blocks, d, true));
        let line = "A web answer can't change tickets. Ask again in a new message.";
        let got: Vec<(&str, bool, &str, &str)> = r.iter().map(|x| (x.kind.as_str(), x.ok, x.line.as_str(), x.story_id.as_str())).collect();
        assert_eq!(
            got,
            vec![
                ("move", false, line, "STORY-1"),
                ("create", false, line, ""),
                ("edit", false, line, "STORY-1"),
                ("refused", false, "A web answer can't ask for another lookup.", ""),
                ("unreadable", false, "Mohawer asked for something Mezkaa did not understand.", ""),
            ]
        );
        assert!(r.iter().all(|x| x.undo.is_none()), "nothing to undo: {r:?}");
        assert_eq!(fake.guarded_calls.get(), 0, "the Board was not asked");
        assert_eq!(fake.next.get(), 1, "no number taken");
        assert_eq!(read(&f), STORY_1);
        assert_eq!(walk(&root), before, "no file made");
        // The same blocks in a normal turn run.
        let r = Fake::new(board3()).with(|d| run_actions_with(&comps, &blocks[..1], d, false));
        assert!(r[0].ok, "{}", r[0].line);
    }

    // ---- undo ----

    /// An Undo refusal that clears the card's Undo.
    fn cleared(reason: &str) -> Result<(), UndoRefusal> {
        Err(UndoRefusal { reason: reason.into(), keep_undo: false })
    }

    /// An Undo refusal from the Board's move rules: the Undo stays.
    fn kept(reason: &str) -> Result<(), UndoRefusal> {
        Err(UndoRefusal { reason: reason.into(), keep_undo: true })
    }

    #[test]
    fn undo_move_restores_the_file_exactly() {
        let root = tmp("undo_move");
        let original = "\u{feff}---\nid: STORY-1\ntitle: Export CSV\nstatus: blocked\nfeature: csv\nblocked_reasons:\n  - tests fail\n  - no fixture\nparked_reason: old\n---\n\n# Body\n\n- keep me\n";
        let f = write_story(&root, "STORY-1.md", original);
        let comps = [component("app", &root, vec![])];
        let fake = Fake::new(vec![]);
        let r = fake.with(|d| run_actions(&comps, &[mv("STORY-1", "backlog")], d));
        assert!(r[0].ok, "{}", r[0].line);
        assert_eq!(r[0].line, "Moved STORY-1 \"Export CSV\" to Backlog");
        let moved = read(&f);
        assert!(!moved.contains("blocked_reasons") && !moved.contains("feature:"));
        fake.with(|d| undo(&r[0], d)).unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), original.as_bytes());
        assert_eq!(fake.guarded_calls.get(), 1);
    }

    #[test]
    fn undo_move_restores_crlf_bytes() {
        let root = tmp("undo_crlf");
        let original = "---\r\nid: STORY-1\r\ntitle: Export CSV\r\nstatus: ready\r\n---\r\n\r\nbody\r\n";
        let f = write_story(&root, "STORY-1.md", original);
        let comps = [component("app", &root, board3())];
        let fake = Fake::new(board3());
        let r = fake.with(|d| run_actions(&comps, &[mv("STORY-1", "Done")], d));
        assert!(r[0].ok, "{}", r[0].line);
        assert_ne!(read(&f), original);
        fake.with(|d| undo(&r[0], d)).unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), original.as_bytes());
    }

    #[test]
    fn undo_move_refused_when_file_changed() {
        let root = tmp("undo_changed");
        let f = write_story(&root, "STORY-1.md", STORY_1);
        let comps = [component("app", &root, board3())];
        let fake = Fake::new(board3());
        let r = fake.with(|d| run_actions(&comps, &[mv("STORY-1", "Done")], d));
        let changed = format!("{}x", read(&f));
        std::fs::write(&f, &changed).unwrap();
        assert_eq!(fake.with(|d| undo(&r[0], d)), cleared("This story has changed since. Move it by hand on the Board."));
        assert_eq!(read(&f), changed);
    }

    #[test]
    fn undo_move_compares_inside_the_guard() {
        // A change that lands while Undo waits for the lock must still refuse it:
        // the comparison happens under the guard, not before it.
        let root = tmp("undo_race");
        let f = write_story(&root, "STORY-1.md", STORY_1);
        let comps = [component("app", &root, board3())];
        let fake = Fake::new(board3());
        let r = fake.with(|d| run_actions(&comps, &[mv("STORY-1", "Done")], d));
        let f2 = f.clone();
        *fake.before_write.borrow_mut() = Some(Box::new(move || {
            let t = std::fs::read_to_string(&f2).unwrap();
            std::fs::write(&f2, format!("{t}late\n")).unwrap();
        }));
        // Refused inside the guard, after the move rules let it through: cleared.
        assert_eq!(fake.with(|d| undo(&r[0], d)), cleared("This story has changed since. Move it by hand on the Board."));
        assert!(read(&f).ends_with("late\n"));
    }

    #[test]
    fn undo_move_refused_when_guard_refuses() {
        let root = tmp("undo_guard");
        let f = write_story(&root, "STORY-1.md", STORY_1);
        let comps = [component("app", &root, board3())];
        let fake = Fake::new(board3());
        let r = fake.with(|d| run_actions(&comps, &[mv("STORY-1", "Done")], d));
        let moved = read(&f);
        fake.refuse.set(true);
        // Only the Board's move rules refused it: the Undo stays for later.
        assert_eq!(fake.with(|d| undo(&r[0], d)), kept("A run is active. Move the card when it has stopped."));
        assert_eq!(read(&f), moved);
        // Once the rules allow it, the same action undoes.
        fake.refuse.set(false);
        fake.with(|d| undo(&r[0], d)).unwrap();
        assert_eq!(read(&f), STORY_1);
    }

    #[test]
    fn undo_move_refused_when_file_gone_clears() {
        let root = tmp("undo_move_gone");
        let f = write_story(&root, "STORY-1.md", STORY_1);
        let comps = [component("app", &root, board3())];
        let fake = Fake::new(board3());
        let r = fake.with(|d| run_actions(&comps, &[mv("STORY-1", "Done")], d));
        std::fs::remove_file(&f).unwrap();
        assert_eq!(fake.with(|d| undo(&r[0], d)), cleared("The story file is gone."));
    }

    #[test]
    fn undo_create_deletes_the_file() {
        let root = tmp("undo_create");
        let comps = [component("app", &root, vec![])];
        let fake = Fake::new(vec![]);
        let r = fake.with(|d| run_actions(&comps, &[create(None, "Add CSV")], d));
        let f = PathBuf::from(&r[0].story_file);
        assert!(f.is_file());
        fake.with(|d| undo(&r[0], d)).unwrap();
        assert!(!f.exists());
    }

    #[test]
    fn undo_create_refused_when_file_changed() {
        let root = tmp("undo_create_changed");
        let comps = [component("app", &root, vec![])];
        let fake = Fake::new(vec![]);
        let r = fake.with(|d| run_actions(&comps, &[create(None, "Add CSV")], d));
        let f = PathBuf::from(&r[0].story_file);
        let changed = format!("{}more\n", read(&f));
        std::fs::write(&f, &changed).unwrap();
        assert_eq!(
            fake.with(|d| undo(&r[0], d)),
            cleared("This story has changed since. Delete it by hand if you still want to.")
        );
        assert_eq!(read(&f), changed);
    }

    #[test]
    fn undo_create_refused_when_file_gone() {
        let root = tmp("undo_create_gone");
        let comps = [component("app", &root, vec![])];
        let fake = Fake::new(vec![]);
        let r = fake.with(|d| run_actions(&comps, &[create(None, "Add CSV")], d));
        std::fs::remove_file(&r[0].story_file).unwrap();
        assert_eq!(fake.with(|d| undo(&r[0], d)), cleared("The story file is gone."));
    }

    #[test]
    fn undo_twice_is_refused() {
        let root = tmp("undo_twice");
        write_story(&root, "STORY-1.md", STORY_1);
        let comps = [component("app", &root, board3())];
        let fake = Fake::new(board3());
        let mut r = fake.with(|d| run_actions(&comps, &[mv("STORY-1", "Done")], d)).remove(0);
        fake.with(|d| undo(&r, d)).unwrap();
        r.undone = true;
        assert_eq!(fake.with(|d| undo(&r, d)), cleared("There is nothing to undo."));
        let none = ActionResult { kind: "move".into(), ..Default::default() };
        assert_eq!(fake.with(|d| undo(&none, d)), cleared("There is nothing to undo."));
    }

    #[test]
    fn undo_refuses_a_file_outside_the_component() {
        let root = tmp("outside_root");
        let other = tmp("outside_other");
        let victim = other.join("notes.md");
        std::fs::write(&victim, "keep").unwrap();
        let forged = ActionResult {
            kind: "create".into(),
            ok: true,
            story_file: victim.to_string_lossy().to_string(),
            component_path: root.to_string_lossy().to_string(),
            undo: Some(Undo::Create { written: "keep".into() }),
            ..Default::default()
        };
        let fake = Fake::new(vec![]);
        assert_eq!(fake.with(|d| undo(&forged, d)), cleared("That story does not belong to this component."));
        let forged_move =
            ActionResult { undo: Some(Undo::Move { before: "x".into(), after: "keep".into() }), ..forged.clone() };
        assert_eq!(fake.with(|d| undo(&forged_move, d)), cleared("That story does not belong to this component."));
        assert_eq!(read(&victim), "keep");
    }

    // ---- edit_ticket ----

    fn edit_json(extra: &str) -> String {
        format!("```mezkaa-action\n{{\"action\":\"edit_ticket\",\"story\":\"TIDE-12\"{extra}}}\n```\n")
    }

    fn sec(name: &str, text: &str) -> SectionEdit {
        SectionEdit { name: name.into(), text: text.into() }
    }

    fn edit(story: &str, title: Option<&str>, sections: Vec<SectionEdit>) -> Result<Action, String> {
        Ok(Action::Edit { story: story.into(), title: title.map(str::to_string), sections, component: None })
    }

    const TIDE_12: &str = "---\nid: TIDE-12\ntitle: Export CSV\nstatus: ready\n---\n\n## Requirements\n\nold text\n\n## Notes\n\nkeep\n";

    fn with_status(status: &str) -> String {
        TIDE_12.replace("status: ready", &format!("status: {status}"))
    }

    fn edit_run(text: &str, action: Result<Action, String>) -> (ActionResult, PathBuf, Component) {
        let root = tmp("edit");
        let f = write_story(&root, "TIDE-12.md", text);
        let comps = component("app", &root, board3());
        let r = Fake::new(board3()).with(|d| run_actions(std::slice::from_ref(&comps), &[action], d));
        (r.into_iter().next().unwrap(), f, comps)
    }

    #[test]
    fn parses_edit_block_with_sections_title_component() {
        let json = edit_json(",\"title\":\"New\",\"component\":\"app\",\"sections\":{\"Requirements\":\"a\",\"Goal\":\"b\",\"Another\":\"c\"}");
        let p = parse_reply(&json);
        assert_eq!(
            p.blocks,
            vec![Ok(Action::Edit {
                story: "TIDE-12".into(),
                title: Some("New".into()),
                sections: vec![sec("Requirements", "a"), sec("Goal", "b"), sec("Another", "c")],
                component: Some("app".into()),
            })]
        );
        // The order as written, not sorted.
        let Ok(Action::Edit { sections, .. }) = &p.blocks[0] else { panic!() };
        let names: Vec<&str> = sections.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["Requirements", "Goal", "Another"]);
        let only_title = parse_reply(&edit_json(",\"title\":\"T\""));
        assert!(matches!(only_title.blocks.as_slice(), [Ok(Action::Edit { title: Some(_), .. })]));
    }

    #[test]
    fn edit_block_with_nothing_to_change_is_unreadable() {
        for extra in ["", ",\"sections\":{}", ",\"component\":\"app\"", ",\"sections\":null"] {
            let p = parse_reply(&edit_json(extra));
            assert!(matches!(p.blocks.as_slice(), [Err(_)]), "{extra}: {:?}", p.blocks);
        }
        let p = parse_reply("```mezkaa-action\n{\"action\":\"edit_ticket\",\"sections\":{\"A\":\"b\"}}\n```");
        assert!(matches!(p.blocks.as_slice(), [Err(_)]), "story is required");
    }

    #[test]
    fn edit_block_section_value_not_string_is_unreadable() {
        for extra in [",\"sections\":{\"A\":7}", ",\"sections\":{\"A\":null}", ",\"sections\":[\"A\"]", ",\"sections\":{\"A\":\"x\"},\"title\":3"] {
            let p = parse_reply(&edit_json(extra));
            assert!(matches!(p.blocks.as_slice(), [Err(_)]), "{extra}: {:?}", p.blocks);
        }
    }

    #[test]
    fn edit_applies_and_records_undo() {
        let (r, f, _) = edit_run(TIDE_12, edit("tide-12", None, vec![sec("requirements", "new text")]));
        assert!(r.ok, "{}", r.line);
        assert_eq!(r.kind, "edit");
        assert_eq!(r.line, "Edited TIDE-12 \"Export CSV\": Requirements");
        assert_eq!(r.story_id, "TIDE-12");
        assert_eq!(r.story_file, f.to_string_lossy());
        let after = read(&f);
        assert!(after.contains("new text") && !after.contains("old text") && after.contains("keep"));
        assert_eq!(r.undo, Some(Undo::Edit { before: TIDE_12.into(), after }));
    }

    #[test]
    fn edit_shows_the_title_as_now_and_joins_changes() {
        let (r, _, _) = edit_run(TIDE_12, edit("TIDE-12", Some("Export PDF"), vec![sec("Requirements", "x"), sec("Notes", "y")]));
        assert!(r.ok, "{}", r.line);
        assert!(r.line.starts_with("Edited TIDE-12 \"Export PDF\": "), "{}", r.line);
        assert_eq!(r.line, "Edited TIDE-12 \"Export PDF\": title, Requirements, Notes", "{}", r.line);
    }

    #[test]
    fn edit_no_change_has_no_undo() {
        let (r, f, _) = edit_run(TIDE_12, edit("TIDE-12", None, vec![sec("Requirements", "old text")]));
        assert!(r.ok, "{}", r.line);
        assert_eq!(r.line, "TIDE-12 already says that.");
        assert!(r.undo.is_none());
        assert_eq!(read(&f), TIDE_12);
    }

    #[test]
    fn edit_refuses_in_review_and_split_and_feedback() {
        let sections = || vec![sec("Requirements", "new")];
        let (r, f, _) = edit_run(&with_status("in_review"), edit("TIDE-12", None, sections()));
        assert!(!r.ok);
        assert_eq!(r.line, "Could not edit TIDE-12: TIDE-12 is In Review; its code is already built from this text.");
        assert!(r.undo.is_none());
        assert_eq!(read(&f), with_status("in_review"));

        let (r, _, _) = edit_run(&with_status("split"), edit("TIDE-12", None, sections()));
        assert_eq!(r.line, "Could not edit TIDE-12: TIDE-12 was split; edit its parts instead.");

        let fb = TIDE_12.replace("status: ready", "status: ready\nfeedback_round: 2");
        let (r, _, _) = edit_run(&fb, edit("TIDE-12", None, sections()));
        assert_eq!(r.line, "Could not edit TIDE-12: TIDE-12 is a PR feedback ticket; Mezkaa writes those itself.");

        for status in ["in_progress", "ready_for_test", "approved", "done", "merged"] {
            let (r, _, _) = edit_run(&with_status(status), edit("TIDE-12", None, sections()));
            assert!(!r.ok && r.line.contains("its code is already built"), "{status}: {}", r.line);
        }
        let broken = "---\nid: TIDE-12\ntitle: [oops\n---\n\n## Requirements\n\nx\n";
        let (r, _, _) = edit_run(broken, edit("TIDE-12", None, sections()));
        assert!(!r.ok);
        assert_eq!(r.line, "Could not edit TIDE-12: TIDE-12's file has an error; fix it first.");
    }

    #[test]
    fn edit_allows_blocked_needs_human_and_unknown_status() {
        for status in ["blocked", "needs_human", "backlog", "excluded", "whatever"] {
            let (r, _, _) = edit_run(&with_status(status), edit("TIDE-12", None, vec![sec("Requirements", "new")]));
            assert!(r.ok, "{status}: {}", r.line);
        }
        let none = TIDE_12.replace("status: ready\n", "");
        let (r, _, _) = edit_run(&none, edit("TIDE-12", None, vec![sec("Requirements", "new")]));
        assert!(r.ok, "{}", r.line);
    }

    #[test]
    fn edit_refuses_title_on_roadmap_ticket_but_allows_sections() {
        let rm = TIDE_12.replace("status: ready", "status: ready\nroadmap_feature: TIDE-3");
        let (r, f, _) = edit_run(&rm, edit("TIDE-12", Some("Other"), vec![]));
        assert!(!r.ok);
        assert_eq!(
            r.line,
            "Could not edit TIDE-12: TIDE-12 came from the Roadmap, which finds it by its title; change its sections only."
        );
        assert_eq!(read(&f), rm);
        let (r, _, _) = edit_run(&rm, edit("TIDE-12", None, vec![sec("Requirements", "new")]));
        assert!(r.ok, "{}", r.line);
    }

    #[test]
    fn roadmap_ticket_accepts_its_unchanged_title() {
        let rm = TIDE_12.replace("status: ready", "status: ready\nroadmap_feature: TIDE-3");
        let (r, f, _) = edit_run(&rm, edit("TIDE-12", Some("  Export CSV "), vec![sec("Requirements", "new")]));
        assert!(r.ok, "{}", r.line);
        assert!(read(&f).contains("new"));
    }

    #[test]
    fn edit_of_a_roadmap_feature_key_points_to_the_roadmap() {
        let root = tmp("edit_feature");
        write_story(&root, "TIDE-12.md", TIDE_12);
        let comps = [component("app", &root, board3())];
        let mut fake = Fake::new(board3());
        fake.features = vec!["TIDE-3".into()];
        let r = fake.with(|d| run_actions(&comps, &[edit("TIDE-3", None, vec![sec("A", "b")])], d));
        assert!(!r[0].ok);
        assert_eq!(r[0].kind, "edit");
        assert!(r[0].line.contains("TIDE-3 is a roadmap feature, not a ticket"), "{}", r[0].line);
        assert!(r[0].line.contains("edit it on the Roadmap screen"), "{}", r[0].line);
        let r = fake.with(|d| run_actions(&comps, &[edit("TIDE-99", None, vec![sec("A", "b")])], d));
        assert_eq!(r[0].line, "Could not edit TIDE-99: no such story in this project.");
    }

    #[test]
    fn edit_refused_by_lock_has_no_undo() {
        let root = tmp("edit_lock");
        let f = write_story(&root, "TIDE-12.md", TIDE_12);
        let comps = [component("app", &root, board3())];
        let fake = Fake::new(board3());
        fake.edit_locked.set(true);
        let r = fake.with(|d| run_actions(&comps, &[edit("TIDE-12", None, vec![sec("Requirements", "new")])], d));
        assert!(!r[0].ok);
        assert_eq!(r[0].line, "Could not edit TIDE-12: a run is using TIDE-12. Edit it when the run has stopped.");
        assert!(r[0].undo.is_none());
        assert_eq!(read(&f), TIDE_12);
    }

    fn edited_card(root: &Path) -> (ActionResult, PathBuf, Component) {
        let f = write_story(root, "TIDE-12.md", TIDE_12);
        let comps = component("app", root, board3());
        let r = Fake::new(board3())
            .with(|d| run_actions(std::slice::from_ref(&comps), &[edit("TIDE-12", None, vec![sec("Requirements", "new text")])], d));
        assert!(r[0].ok, "{}", r[0].line);
        (r.into_iter().next().unwrap(), f, comps)
    }

    #[test]
    fn undo_edit_restores_when_unchanged() {
        let root = tmp("undo_edit");
        let (r, f, _) = edited_card(&root);
        Fake::new(board3()).with(|d| undo(&r, d)).unwrap();
        assert_eq!(read(&f), TIDE_12);
    }

    #[test]
    fn undo_edit_refuses_when_changed_since() {
        let root = tmp("undo_edit_changed");
        let (r, f, _) = edited_card(&root);
        let changed = format!("{}\nextra\n", read(&f));
        std::fs::write(&f, &changed).unwrap();
        let e = Fake::new(board3()).with(|d| undo(&r, d)).unwrap_err();
        assert_eq!(e.reason, "TIDE-12 has changed since. Edit it by hand if you still want to undo.");
        assert!(!e.keep_undo);
        assert_eq!(read(&f), changed);
    }

    #[test]
    fn undo_edit_refused_by_lock_keeps_undo() {
        let root = tmp("undo_edit_lock");
        let (r, f, _) = edited_card(&root);
        let after = read(&f);
        let fake = Fake::new(board3());
        fake.edit_locked.set(true);
        let e = fake.with(|d| undo(&r, d)).unwrap_err();
        assert!(e.keep_undo);
        assert_eq!(read(&f), after);
    }

    #[test]
    fn undo_edit_of_a_gone_or_foreign_file_is_final() {
        let root = tmp("undo_edit_gone");
        let (r, f, _) = edited_card(&root);
        std::fs::remove_file(&f).unwrap();
        let e = Fake::new(board3()).with(|d| undo(&r, d)).unwrap_err();
        assert_eq!(e.reason, "The story file is gone.");
        assert!(!e.keep_undo);
    }
}
