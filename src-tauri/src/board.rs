//! The board model of a component: the six states, how a story's status maps
//! to one, a guess at a tracker list's state, and where each story sits on the
//! Board. Pure: it does no I/O (apart from `apply_move`, added in a later task).
//! The columns themselves live in `config::BoardConfig`; a story's place is
//! decided here from its status and its optional `column:` line.

use crate::config::BoardColumn;
use crate::stories;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

// ---- types ----

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Backlog,
    Ready,
    InProgress,
    InReview,
    Testing,
    Done,
}

impl State {
    pub const ALL: [State; 6] =
        [State::Backlog, State::Ready, State::InProgress, State::InReview, State::Testing, State::Done];

    /// Trimmed and lower-cased; anything that is not a state key is `Backlog`.
    pub fn from_key(key: &str) -> State {
        let key = key.trim().to_lowercase();
        State::ALL.into_iter().find(|s| s.key() == key).unwrap_or(State::Backlog)
    }
    pub fn key(self) -> &'static str {
        match self {
            State::Backlog => "backlog",
            State::Ready => "ready",
            State::InProgress => "in_progress",
            State::InReview => "in_review",
            State::Testing => "testing",
            State::Done => "done",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            State::Backlog => "Backlog",
            State::Ready => "Ready",
            State::InProgress => "In progress",
            State::InReview => "In Review",
            State::Testing => "Testing",
            State::Done => "Done",
        }
    }
    /// The status a hand move or an import writes.
    pub fn status(self) -> &'static str {
        match self {
            State::Testing => "ready_for_test",
            other => other.key(),
        }
    }
}

// ---- table ----

/// The state a status is shown in. `None` only for `needs_human`.
pub fn state_of_status(status: Option<&str>) -> Option<State> {
    let status = status.unwrap_or("").trim().to_lowercase();
    match status.as_str() {
        "backlog" | "excluded" => Some(State::Backlog),
        "in_progress" => Some(State::InProgress),
        "in_review" => Some(State::InReview),
        "ready_for_test" | "approved" => Some(State::Testing),
        "done" | "merged" => Some(State::Done),
        "needs_human" => None,
        // ready, blocked, split, no status, anything unknown
        _ => Some(State::Ready),
    }
}

// ---- guess ----

/// Guess a tracker list's state from its name (spec 5.8).
pub fn guess_state(list_name: &str) -> State {
    const WORDS: [(State, &[&str]); 6] = [
        (
            State::Backlog,
            &["not ready", "backlog", "future", "roadmap", "idea", "later", "someday", "icebox", "inbox", "wishlist"],
        ),
        (State::Done, &["done", "cancel", "closed", "complete", "shipped", "released", "archive"]),
        (State::Testing, &["test", "qa", "verify", "uat"]),
        (State::InReview, &["review"]),
        (State::InProgress, &["progress", "doing", "implement", "working", "wip", "in dev"]),
        (State::Ready, &["ready", "todo", "to do", "next", "selected"]),
    ];
    let name = list_name.trim().to_lowercase();
    WORDS
        .iter()
        .find(|(_, words)| words.iter().any(|w| name.contains(w)))
        .map(|(state, _)| *state)
        .unwrap_or(State::Backlog)
}

// ---- view ----

pub struct StoryPlace {
    pub file: String,
    pub status: Option<String>,
    pub column: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ViewColumn {
    pub key: String,
    pub label: String,
    pub state: Option<State>,
    /// "board", "state" or "needs_you"
    pub kind: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct BoardView {
    pub columns: Vec<ViewColumn>,
    /// story file -> column key
    pub placement: BTreeMap<String, String>,
}

fn state_column(state: State) -> ViewColumn {
    ViewColumn {
        key: format!("state:{}", state.key()),
        label: state.label().to_string(),
        state: Some(state),
        kind: "state".to_string(),
    }
}

/// The columns to show and the column each story sits in (spec 5.3 and 5.4).
/// With no board columns the six states are the columns.
pub fn view(columns: &[BoardColumn], stories: &[StoryPlace]) -> BoardView {
    let has_board = !columns.is_empty();
    let mut cols: Vec<ViewColumn> = if has_board {
        columns
            .iter()
            .map(|c| ViewColumn {
                key: c.id.clone(),
                label: c.name.clone(),
                state: Some(State::from_key(&c.state)),
                kind: "board".to_string(),
            })
            .collect()
    } else {
        State::ALL.into_iter().map(state_column).collect()
    };

    let mut placement = BTreeMap::new();
    let mut needs_you = false;
    let mut added: Vec<State> = Vec::new();
    for s in stories {
        let Some(state) = state_of_status(s.status.as_deref()) else {
            needs_you = true;
            placement.insert(s.file.clone(), "needs_you".to_string());
            continue;
        };
        let by_column = s
            .column
            .as_ref()
            .and_then(|id| cols.iter().find(|c| c.kind == "board" && &c.key == id && c.state == Some(state)));
        let key = match by_column.or_else(|| cols.iter().find(|c| c.kind == "board" && c.state == Some(state))) {
            Some(c) => c.key.clone(),
            None => {
                if !cols.iter().any(|c| c.kind == "state" && c.state == Some(state)) && !added.contains(&state) {
                    added.push(state);
                }
                format!("state:{}", state.key())
            }
        };
        placement.insert(s.file.clone(), key);
    }

    // Added state columns go in the order of the six states, each directly after
    // the last column whose state comes at or before it.
    let index_of = |st: State| State::ALL.iter().position(|x| *x == st).unwrap_or(0);
    for state in State::ALL.into_iter().filter(|s| added.contains(s)) {
        let at = cols
            .iter()
            .rposition(|c| c.state.is_some_and(|cs| index_of(cs) <= index_of(state)))
            .map_or(0, |i| i + 1);
        cols.insert(at, state_column(state));
    }

    if needs_you {
        let last = |st: State| cols.iter().rposition(|c| c.state == Some(st));
        let at = last(State::InProgress).or_else(|| last(State::Ready)).map_or(0, |i| i + 1);
        cols.insert(
            at,
            ViewColumn {
                key: "needs_you".to_string(),
                label: "Needs you".to_string(),
                state: None,
                kind: "needs_you".to_string(),
            },
        );
    }
    BoardView { columns: cols, placement }
}

// ---- hand move ----

/// Where a hand move puts a card: a board column (by id) or a state.
#[derive(Debug, Clone, PartialEq)]
pub enum MoveTarget {
    Column(String),
    State(State),
}

/// Writes the move into the story file. `columns` is the component's board (empty when it has none).
/// Everything is checked before the first write, so a refusal leaves the file's bytes as they were.
pub fn apply_move(story_file: &Path, columns: &[BoardColumn], target: &MoveTarget) -> Result<(), String> {
    let story = stories::parse_story_file(story_file)
        .map_err(|_| "This story's file has an error; fix it first.".to_string())?;
    let status = story.frontmatter.status.as_deref();
    if status.unwrap_or("").trim().to_lowercase() == "split" {
        return Err("A split story cannot be moved.".into());
    }
    let current = state_of_status(status);
    let (target_state, column_id) = match target {
        MoveTarget::Column(id) => {
            let c = columns.iter().find(|c| &c.id == id).ok_or("That column no longer exists.")?;
            (State::from_key(&c.state), Some(id.as_str()))
        }
        MoveTarget::State(s) => (*s, None),
    };
    let same_state = current == Some(target_state);
    if column_id.is_none() && same_state {
        return Ok(());
    }
    // A JSON string is a valid YAML double-quoted scalar.
    let column_line = match column_id {
        Some(id) => Some(format!("column: {}", serde_json::to_string(id).map_err(|e| e.to_string())?)),
        None => None,
    };

    if !same_state {
        remove_key_block(story_file, "blocked_reasons")?;
        stories::set_story_status(story_file, target_state.status())?;
    }
    stories::set_frontmatter_line(story_file, "column", column_line.as_deref())?;
    if target_state == State::Backlog {
        stories::set_frontmatter_line(story_file, "feature", None)?;
    }
    Ok(())
}

/// Remove a top-level frontmatter key with every line that belongs to it: an
/// inline value, an indented continuation, or a block list (`- item` lines at
/// any indent when the key has no inline value). Everything else, the BOM and
/// the body included, stays byte for byte.
fn remove_key_block(path: &Path, key: &str) -> Result<(), String> {
    let content = std::fs::read_to_string(path).map_err(|e| format!("cannot read story: {e}"))?;
    let (bom, rest) = match content.strip_prefix('\u{feff}') {
        Some(r) => ("\u{feff}", r),
        None => ("", content.as_str()),
    };
    let lines: Vec<&str> = rest.split_inclusive('\n').collect();
    if lines.first().map(|l| l.trim()) != Some("---") {
        return Err("story has no frontmatter".into());
    }
    let Some(close) = (1..lines.len()).find(|&i| lines[i].trim() == "---") else {
        return Err("unterminated frontmatter".into());
    };
    let prefix = format!("{key}:");
    let Some(start) = (1..close).find(|&i| lines[i].starts_with(&prefix)) else {
        return Ok(());
    };
    let inline = !lines[start][prefix.len()..].trim().is_empty();
    let belongs = |l: &str| {
        l.starts_with(' ') || l.starts_with('\t') || (!inline && (l.trim_end() == "-" || l.starts_with("- ")))
    };
    let mut end = start + 1;
    let mut i = start + 1;
    while i < close {
        if lines[i].trim().is_empty() {
            i += 1; // blank lines count only when more of the block follows
        } else if belongs(lines[i]) {
            i += 1;
            end = i;
        } else {
            break;
        }
    }
    let mut out = String::from(bom);
    for (n, l) in lines.iter().enumerate() {
        if n < start || n >= end {
            out.push_str(l);
        }
    }
    std::fs::write(path, out).map_err(|e| format!("cannot write story: {e}"))
}

/// Err with the message to show when a move may not happen now.
pub fn move_allowed(run_mode: &str, starting: bool, story_running: bool) -> Result<(), String> {
    if run_mode != "stopped" || starting {
        return Err("A run is active. Move the card when it has stopped.".into());
    }
    if story_running {
        return Err("This story is running. Move it when the run has ended.".into());
    }
    Ok(())
}

/// The reason Trello's import gives a UI ticket with no Figma link.
const MISSING_FIGMA: &str = "ui-story-missing-figma";

/// Whether a ticket's design links may not change now: its story is on the
/// board of a run whose mode is not `stopped`, or its card run is going.
pub fn links_locked(run_mode: &str, on_run_board: bool, card_running: bool) -> bool {
    (run_mode != "stopped" && on_run_board) || card_running
}

/// `story_set_design_links`'s whole lock rule, pure: a `preparing` Start locks
/// every file (its board is not known yet); a run that is not `stopped` locks a
/// file its board lists, raw (`file`) or by its canonical path (`canonical`);
/// a going card run locks. `board_files` may hold raw and canonical paths.
pub fn links_locked_for(
    run_mode: &str,
    board_files: &[String],
    file: &str,
    canonical: Option<&str>,
    card_running: bool,
) -> bool {
    let on_board = run_mode == "preparing"
        || board_files.iter().any(|f| f == file || Some(f.as_str()) == canonical);
    links_locked(run_mode, on_board, card_running)
}

/// A ticket just got a design link: drop the `ui-story-missing-figma` block.
/// When no reason remains and the status is `blocked`, the ticket becomes
/// `ready`. Any other reason stays; a ticket without that reason is untouched.
pub fn unblock_for_design(path: &Path) -> Result<(), String> {
    let story = stories::parse_story_file(path)
        .map_err(|_| "This story's file has an error; fix it first.".to_string())?;
    let reasons = &story.frontmatter.blocked_reasons;
    if !reasons.iter().any(|r| r == MISSING_FIGMA) {
        return Ok(());
    }
    let rest: Vec<&String> = reasons.iter().filter(|r| *r != MISSING_FIGMA).collect();
    remove_key_block(path, "blocked_reasons")?;
    if rest.is_empty() {
        if story.frontmatter.status.as_deref().map(|s| s.trim().to_lowercase()).as_deref() == Some("blocked") {
            stories::set_story_status(path, "ready")?;
        }
    } else {
        let line = format!(
            "blocked_reasons: [{}]",
            rest.iter().map(|r| r.as_str()).collect::<Vec<_>>().join(", ")
        );
        stories::set_frontmatter_line(path, "blocked_reasons", Some(&line))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_keys_labels_and_statuses_match_the_table() {
        let rows = [
            (State::Backlog, "backlog", "Backlog", "backlog"),
            (State::Ready, "ready", "Ready", "ready"),
            (State::InProgress, "in_progress", "In progress", "in_progress"),
            (State::InReview, "in_review", "In Review", "in_review"),
            (State::Testing, "testing", "Testing", "ready_for_test"),
            (State::Done, "done", "Done", "done"),
        ];
        assert_eq!(State::ALL.len(), 6);
        for (i, (s, key, label, status)) in rows.iter().enumerate() {
            assert_eq!(State::ALL[i], *s);
            assert_eq!(s.key(), *key);
            assert_eq!(s.label(), *label);
            assert_eq!(s.status(), *status);
            assert_eq!(State::from_key(key), *s);
        }
        assert_eq!(State::from_key("  TESTING "), State::Testing);
        assert_eq!(State::from_key("nonsense"), State::Backlog);
        assert_eq!(State::from_key(""), State::Backlog);
    }

    #[test]
    fn state_of_status_covers_every_status() {
        let table = [
            ("backlog", State::Backlog),
            ("excluded", State::Backlog),
            ("ready", State::Ready),
            ("blocked", State::Ready),
            ("split", State::Ready),
            ("in_progress", State::InProgress),
            ("in_review", State::InReview),
            ("ready_for_test", State::Testing),
            ("approved", State::Testing),
            ("done", State::Done),
            ("merged", State::Done),
        ];
        for (status, state) in table {
            assert_eq!(state_of_status(Some(status)), Some(state), "{status}");
        }
        for odd in [None, Some(""), Some("split"), Some("blocked"), Some("something else")] {
            assert_eq!(state_of_status(odd), Some(State::Ready), "{odd:?}");
        }
        assert_eq!(state_of_status(Some(" In_Review ")), Some(State::InReview));
        assert_eq!(state_of_status(Some("needs_human")), None);
    }

    #[test]
    fn guess_state_follows_the_word_order() {
        let cases = [
            ("Not ready", State::Backlog),
            ("Ready for test", State::Testing),
            ("Ready for review", State::InReview),
            ("Ready for dev", State::Ready),
            ("In test", State::Testing),
            ("Cancelled", State::Done),
            ("Roadmap", State::Backlog),
            ("Future", State::Backlog),
            ("ToDo", State::Ready),
            ("To Do", State::Ready),
            ("Implementing", State::InProgress),
            ("In Progress", State::InProgress),
            ("Done", State::Done),
        ];
        for (name, state) in cases {
            assert_eq!(guess_state(name), state, "{name}");
        }
    }

    #[test]
    fn guess_state_ignores_case_and_decoration_and_defaults_to_backlog() {
        assert_eq!(guess_state("  BACKLOG "), State::Backlog);
        assert_eq!(guess_state("🚀 Done ✅"), State::Done);
        for name in ["", "🚀", "Misc"] {
            assert_eq!(guess_state(name), State::Backlog, "{name:?}");
        }
    }

    fn col(id: &str, state: &str) -> BoardColumn {
        BoardColumn { id: id.into(), name: format!("name {id}"), state: state.into() }
    }

    fn story(file: &str, status: &str, column: Option<&str>) -> StoryPlace {
        StoryPlace { file: file.into(), status: Some(status.into()), column: column.map(str::to_string) }
    }

    fn keys(v: &BoardView) -> Vec<&str> {
        v.columns.iter().map(|c| c.key.as_str()).collect()
    }

    #[test]
    fn view_without_columns_shows_the_six_states() {
        let v = view(&[], &[]);
        assert_eq!(
            keys(&v),
            ["state:backlog", "state:ready", "state:in_progress", "state:in_review", "state:testing", "state:done"]
        );
        assert!(v.columns.iter().all(|c| c.kind == "state"));
        assert_eq!(v.columns[4].label, "Testing");
        assert_eq!(v.columns[4].state, Some(State::Testing));

        let v = view(&[], &[story("t.md", "ready_for_test", None)]);
        assert_eq!(v.placement["t.md"], "state:testing");

        let v = view(&[], &[story("n.md", "needs_human", None)]);
        assert_eq!(
            keys(&v),
            [
                "state:backlog",
                "state:ready",
                "state:in_progress",
                "needs_you",
                "state:in_review",
                "state:testing",
                "state:done"
            ]
        );
        let ny = &v.columns[3];
        assert_eq!((ny.kind.as_str(), ny.label.as_str(), ny.state), ("needs_you", "Needs you", None));
        assert_eq!(v.placement["n.md"], "needs_you");
    }

    #[test]
    fn view_places_a_story_by_its_column_then_by_state() {
        let cols = [col("a", "backlog"), col("b", "backlog"), col("c", "ready")];
        let stories = [
            story("by_col.md", "backlog", Some("b")),
            story("other_state.md", "backlog", Some("c")),
            story("gone.md", "backlog", Some("gone")),
            story("none.md", "backlog", None),
            story("ready.md", "ready", None),
        ];
        let v = view(&cols, &stories);
        assert_eq!(v.placement["by_col.md"], "b");
        assert_eq!(v.placement["other_state.md"], "a");
        assert_eq!(v.placement["gone.md"], "a");
        assert_eq!(v.placement["none.md"], "a");
        assert_eq!(v.placement["ready.md"], "c");
        assert_eq!(v.columns[0].kind, "board");
        assert_eq!(v.columns[0].label, "name a");
    }

    #[test]
    fn view_adds_a_state_column_only_when_a_story_needs_it() {
        let cols = [col("a", "backlog"), col("b", "backlog"), col("c", "ready")];
        assert_eq!(keys(&view(&cols, &[])), ["a", "b", "c"]);
        let v = view(&cols, &[story("r.md", "in_review", None)]);
        assert_eq!(keys(&v), ["a", "b", "c", "state:in_review"]);
        assert_eq!(v.placement["r.md"], "state:in_review");
        assert_eq!(v.columns[3].kind, "state");
        assert_eq!(v.columns[3].label, "In Review");
        let v = view(
            &cols,
            &[story("r.md", "in_review", None), story("p.md", "in_progress", None), story("d.md", "done", None)],
        );
        assert_eq!(keys(&v), ["a", "b", "c", "state:in_progress", "state:in_review", "state:done"]);
    }

    #[test]
    fn view_puts_needs_you_after_in_progress_or_ready_or_first() {
        let n = [story("n.md", "needs_human", None)];
        let with_p = [col("a", "backlog"), col("c", "ready"), col("p", "in_progress"), col("d", "done")];
        assert_eq!(keys(&view(&with_p, &n)), ["a", "c", "p", "needs_you", "d"]);
        let no_p = [col("a", "backlog"), col("c", "ready"), col("d", "done")];
        assert_eq!(keys(&view(&no_p, &n)), ["a", "c", "needs_you", "d"]);
        let only_d = [col("d", "done")];
        assert_eq!(keys(&view(&only_d, &n)), ["needs_you", "d"]);
    }

    // ---- hand move ----

    fn temp_story(tag: &str, text: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("mezkaa_board_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("S1.md");
        std::fs::write(&f, text).unwrap();
        f
    }

    fn story_text(extra: &str, status: &str) -> String {
        format!("---\nid: S1\ntitle: Hi\nstatus: {status}\n{extra}---\n# Body\n\n- keep me\n---\ntail\n")
    }

    fn read(f: &std::path::Path) -> String {
        std::fs::read_to_string(f).unwrap()
    }

    fn board() -> Vec<BoardColumn> {
        vec![col("l1", "backlog"), col("l2", "ready"), col("l3", "ready"), col("l4", "done")]
    }

    fn frontmatter_of(text: &str) -> String {
        let t = text.strip_prefix('\u{feff}').unwrap_or(text);
        t.split("\n---\n").next().unwrap().to_string()
    }

    #[test]
    fn a_move_to_a_column_of_another_state_sets_status_and_column() {
        let f = temp_story("another", &story_text("", "ready"));
        apply_move(&f, &board(), &MoveTarget::Column("l4".into())).unwrap();
        let out = read(&f);
        assert!(out.contains("status: done\n"));
        assert!(out.contains("column: \"l4\"\n"));
        let p = crate::stories::parse_story_file(&f).unwrap();
        assert_eq!(p.frontmatter.column.as_deref(), Some("l4"));
        assert!(out.ends_with("# Body\n\n- keep me\n---\ntail\n"));
        // a testing target writes ready_for_test
        let g = temp_story("testing", &story_text("", "ready"));
        let cols = [col("t", "testing")];
        apply_move(&g, &cols, &MoveTarget::Column("t".into())).unwrap();
        assert!(read(&g).contains("status: ready_for_test\n"));
    }

    #[test]
    fn a_move_within_a_state_changes_only_the_column_and_keeps_a_block() {
        let f = temp_story("within", &story_text("blocked_reasons: [waits]\ncolumn: \"l2\"\n", "blocked"));
        apply_move(&f, &board(), &MoveTarget::Column("l3".into())).unwrap();
        let out = read(&f);
        assert!(out.contains("status: blocked\n"));
        assert!(out.contains("blocked_reasons: [waits]\n"));
        assert!(out.contains("column: \"l3\"\n"));
        assert!(!out.contains("l2"));
    }

    #[test]
    fn a_move_to_a_state_sets_status_and_removes_the_column_line() {
        let f = temp_story("state", &story_text("column: \"l2\"\n", "ready"));
        apply_move(&f, &[], &MoveTarget::State(State::InReview)).unwrap();
        let out = read(&f);
        assert!(out.contains("status: in_review\n"));
        assert!(!out.contains("column:"));
        // same state: nothing changes
        let g = temp_story("statesame", &story_text("column: \"l2\"\nblocked_reasons: [a]\n", "blocked"));
        let before = read(&g);
        apply_move(&g, &[], &MoveTarget::State(State::Ready)).unwrap();
        assert_eq!(read(&g), before);
    }

    #[test]
    fn a_move_to_another_state_lifts_a_block() {
        let one = temp_story("blk1", &story_text("blocked_reasons: [a, b]\nlabels: [x]\n", "blocked"));
        let multi = temp_story(
            "blk2",
            &story_text("blocked_reasons:\n- first\n- second, with comma\n  continued\nlabels: [x]\n", "blocked"),
        );
        let indented = temp_story("blk3", &story_text("blocked_reasons:\n  - first\n  - second\nlabels: [x]\n", "blocked"));
        for f in [&one, &multi, &indented] {
            apply_move(f, &board(), &MoveTarget::Column("l4".into())).unwrap();
            let out = read(f);
            let p = crate::stories::parse_story_file(f).unwrap();
            assert!(p.frontmatter.blocked_reasons.is_empty());
            assert_eq!(p.frontmatter.labels, vec!["x".to_string()]);
            let fm = frontmatter_of(&out);
            assert!(!fm.contains("blocked_reasons"));
            assert!(!fm.lines().any(|l| l.starts_with("- ")), "orphan item in: {fm}");
            assert!(out.ends_with("# Body\n\n- keep me\n---\ntail\n"));
        }
        // by state too
        let g = temp_story("blk4", &story_text("blocked_reasons:\n- a\n", "blocked"));
        apply_move(&g, &[], &MoveTarget::State(State::InProgress)).unwrap();
        assert!(!read(&g).contains("blocked_reasons"));
        assert!(!read(&g).contains("- a"));
    }

    #[test]
    fn a_move_out_of_needs_you_clears_the_park_reason() {
        let f = temp_story("park", &story_text("parked_reason: \"stuck\"\n", "needs_human"));
        apply_move(&f, &board(), &MoveTarget::Column("l2".into())).unwrap();
        let out = read(&f);
        assert!(out.contains("status: ready\n"));
        assert!(!out.contains("parked_reason"));
    }

    #[test]
    fn a_move_to_backlog_removes_the_feature_line() {
        let f = temp_story("feat1", &story_text("feature: Login\n", "ready"));
        apply_move(&f, &board(), &MoveTarget::Column("l1".into())).unwrap();
        assert!(!read(&f).contains("feature:"));
        let g = temp_story("feat2", &story_text("feature: Login\n", "ready"));
        apply_move(&g, &[], &MoveTarget::State(State::Backlog)).unwrap();
        assert!(!read(&g).contains("feature:"));
        assert!(read(&g).contains("status: backlog\n"));
    }

    #[test]
    fn a_move_elsewhere_keeps_the_feature_line() {
        let f = temp_story("feat3", &story_text("feature: Login\n", "ready"));
        apply_move(&f, &board(), &MoveTarget::Column("l4".into())).unwrap();
        assert!(read(&f).contains("feature: Login\n"));
    }

    #[test]
    fn a_move_keeps_a_bom_and_the_body() {
        let text = format!("\u{feff}{}", story_text("blocked_reasons:\n- a\n", "blocked"));
        let f = temp_story("bom", &text);
        apply_move(&f, &board(), &MoveTarget::Column("l4".into())).unwrap();
        let out = read(&f);
        assert!(out.starts_with('\u{feff}'));
        assert!(out.ends_with("# Body\n\n- keep me\n---\ntail\n"));
        assert!(crate::stories::parse_story_file(&f).is_ok());
        assert!(!out.contains("blocked_reasons"));
    }

    #[test]
    fn a_move_is_refused_for_a_split_story_an_unknown_column_and_a_broken_file() {
        let split = temp_story("split", &story_text("", "split"));
        let ok = temp_story("okfile", &story_text("", "ready"));
        let broken = temp_story("broken", "---\nid: S1\ntitle: [unclosed\nstatus: ready\n---\nbody\n");
        let cases: [(&std::path::Path, MoveTarget, &str); 4] = [
            (&split, MoveTarget::Column("l4".into()), "A split story cannot be moved."),
            (&split, MoveTarget::State(State::Done), "A split story cannot be moved."),
            (&ok, MoveTarget::Column("gone".into()), "That column no longer exists."),
            (&broken, MoveTarget::Column("l4".into()), "This story's file has an error; fix it first."),
        ];
        for (f, target, msg) in cases {
            let before = std::fs::read(f).unwrap();
            assert_eq!(apply_move(f, &board(), &target), Err(msg.to_string()));
            assert_eq!(std::fs::read(f).unwrap(), before);
        }
        // a column target on a component with no board is an unknown column too
        let before = std::fs::read(&ok).unwrap();
        assert_eq!(apply_move(&ok, &[], &MoveTarget::Column("l4".into())), Err("That column no longer exists.".into()));
        assert_eq!(std::fs::read(&ok).unwrap(), before);
    }

    #[test]
    fn move_allowed_refuses_during_a_run_and_for_a_running_story() {
        let run = "A run is active. Move the card when it has stopped.";
        let story = "This story is running. Move it when the run has ended.";
        assert_eq!(move_allowed("running", false, false), Err(run.into()));
        assert_eq!(move_allowed("halting", false, false), Err(run.into()));
        assert_eq!(move_allowed("stopped", true, false), Err(run.into()));
        assert_eq!(move_allowed("stopped", false, true), Err(story.into()));
        assert_eq!(move_allowed("stopped", false, false), Ok(()));
    }
    #[test]
    fn links_locked_only_while_running() {
        assert!(!links_locked("stopped", false, false));
        assert!(links_locked("running", true, false));
        assert!(!links_locked("running", false, false));
        assert!(links_locked("stopped", false, true));
    }

    /// Fix wave item 3 (I4/m11): the command's whole lock composition.
    #[test]
    fn links_locked_for_composes_the_commands_lock() {
        let board = vec!["/p/.mezkaa/stories/a.md".to_string(), "/private/p/.mezkaa/stories/b.md".to_string()];
        let none: Vec<String> = vec![];
        // `preparing` locks every file, on the board or not, even with no board yet.
        assert!(links_locked_for("preparing", &none, "/p/.mezkaa/stories/z.md", None, false));
        assert!(links_locked_for("preparing", &board, "/p/.mezkaa/stories/z.md", Some("/private/p/.mezkaa/stories/z.md"), false));
        // A running board locks a file listed raw …
        assert!(links_locked_for("running", &board, "/p/.mezkaa/stories/a.md", None, false));
        // … or listed by its canonical path.
        assert!(links_locked_for("running", &board, "/p/.mezkaa/stories/b.md", Some("/private/p/.mezkaa/stories/b.md"), false));
        assert!(links_locked_for("halting", &board, "/p/.mezkaa/stories/a.md", None, false));
        // A file not on the board is free while the run goes.
        assert!(!links_locked_for("running", &board, "/p/.mezkaa/stories/z.md", Some("/private/p/.mezkaa/stories/z.md"), false));
        // A card run locks, whatever the run's mode.
        assert!(links_locked_for("stopped", &none, "/p/.mezkaa/stories/z.md", None, true));
        assert!(links_locked_for("running", &board, "/p/.mezkaa/stories/z.md", None, true));
        // Stopped with no card run is free, even for a file left in a stale board list.
        assert!(!links_locked_for("stopped", &board, "/p/.mezkaa/stories/a.md", None, false));
        assert!(!links_locked_for("stopped", &none, "/p/.mezkaa/stories/z.md", None, false));
    }

    #[test]
    fn unblock_for_design_clears_only_the_figma_reason() {
        let only = temp_story("ub1", &story_text("blocked_reasons: [ui-story-missing-figma]\n", "blocked"));
        unblock_for_design(&only).unwrap();
        let out = read(&only);
        assert!(out.contains("status: ready\n"), "{out}");
        assert!(!out.contains("blocked_reasons"), "{out}");

        let two = temp_story("ub2", &story_text("blocked_reasons: [ui-story-missing-figma, no-requirement]\n", "blocked"));
        unblock_for_design(&two).unwrap();
        let p = stories::parse_story_file(&two).unwrap();
        assert_eq!(p.frontmatter.status.as_deref(), Some("blocked"));
        assert_eq!(p.frontmatter.blocked_reasons, vec!["no-requirement"]);

        let ready_text = story_text("labels: [x]\n", "ready");
        let ready = temp_story("ub3", &ready_text);
        unblock_for_design(&ready).unwrap();
        assert_eq!(read(&ready), ready_text);

        let other_text = story_text("blocked_reasons: [no-requirement]\n", "blocked");
        let other = temp_story("ub4", &other_text);
        unblock_for_design(&other).unwrap();
        assert_eq!(read(&other), other_text);
    }

}
