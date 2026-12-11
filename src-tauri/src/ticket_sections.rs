//! The pure text surgery behind Mohawer's `edit_ticket`: replacing whole
//! sections of a ticket (a story's Markdown file) and its title line. It takes
//! the file's text and returns the new text; it reads and writes no file, takes
//! no lock and starts nothing. Every byte it does not touch (BOM, line endings,
//! the other frontmatter lines and comments, the other sections) stays as it was.

use crate::chat_actions::{clean_body, clean_title, BODY_MAX};
use crate::stories::parse_story_str;

pub const HEADING_IN_TEXT: &str = "A section's text cannot hold its own heading.";

#[derive(Debug, Clone, PartialEq)]
pub struct SectionEdit {
    pub name: String,
    pub text: String,
}

pub struct Edited {
    pub text: String,
    pub changed: Vec<String>,
}

const NO_TITLE_LINE: &str = "The ticket's title line can't be changed; edit it by hand.";
const NOT_USABLE: &str = "The edit cannot be used.";

/// Byte offset just after the closing `---` line of the frontmatter (the same
/// fence tolerance as the story reader), or `None` with no frontmatter.
fn frontmatter_end(text: &str) -> Option<usize> {
    let start = if text.starts_with('\u{feff}') { '\u{feff}'.len_utf8() } else { 0 };
    let mut off = start;
    for (i, line) in text[start..].split_inclusive('\n').enumerate() {
        off += line.len();
        if i == 0 {
            if line.trim() != "---" {
                return None;
            }
        } else if line.trim() == "---" {
            return Some(off);
        }
    }
    None
}

fn line_end(line: &str) -> &str {
    if line.ends_with("\r\n") {
        "\r\n"
    } else if line.ends_with('\n') {
        "\n"
    } else {
        ""
    }
}

fn bare(line: &str) -> &str {
    let l = line.strip_suffix('\n').unwrap_or(line);
    l.strip_suffix('\r').unwrap_or(l)
}

fn norm(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

struct Head {
    start: usize,
    name: String,
}

/// Steps the fence state over one line (without its line break) and says
/// whether the line is a fence marker or inside a fence.
fn fenced(l: &str, fence: &mut Option<(char, usize)>) -> bool {
    let t = l.trim_start();
    let run = |c: char| t.chars().take_while(|&x| x == c).count();
    match *fence {
        Some((c, n)) => {
            if run(c) >= n && t.trim_start_matches(c).trim().is_empty() {
                *fence = None;
            }
            true
        }
        None => match ['`', '~'].into_iter().find(|&c| run(c) >= 3) {
            Some(c) => {
                *fence = Some((c, run(c)));
                true
            }
            None => false,
        },
    }
}

/// The `## ` lines of a body outside fences. An unclosed fence is an error.
fn scan(body: &str) -> Result<Vec<Head>, String> {
    let mut heads = Vec::new();
    let mut fence: Option<(char, usize)> = None;
    let mut off = 0;
    for line in body.split_inclusive('\n') {
        let l = bare(line);
        if !fenced(l, &mut fence) {
            if let Some(rest) = l.strip_prefix("## ") {
                heads.push(Head { start: off, name: rest.trim().to_string() });
            }
        }
        off += line.len();
    }
    if fence.is_some() {
        return Err("The ticket has an unclosed code block; fix the file by hand.".into());
    }
    Ok(heads)
}

/// New section text: its fences must close, and outside them no line may be a
/// `# ` or `## ` heading.
fn check_text(text: &str) -> Result<(), String> {
    let mut fence: Option<(char, usize)> = None;
    for l in text.lines() {
        if !fenced(l, &mut fence) && (l.starts_with("# ") || l.starts_with("## ")) {
            return Err(HEADING_IN_TEXT.into());
        }
    }
    if fence.is_some() {
        return Err("A section's text has an unclosed code block.".into());
    }
    Ok(())
}

fn expected_body(body: &str) -> String {
    let mut s = String::new();
    for l in body.lines() {
        s.push_str(l);
        s.push('\n');
    }
    s.trim_start_matches('\n').trim_end().to_string()
}

/// One section replaced or appended in `body`; `Ok(None)` when nothing changes.
/// The `String` is the section's name as the ticket (or the edit) spells it.
fn apply(body: &str, name: &str, text: &str, eol: &str) -> Result<Option<(String, String)>, String> {
    let heads = scan(body)?;
    let want = norm(name);
    let hits: Vec<usize> = (0..heads.len()).filter(|&i| norm(&heads[i].name) == want).collect();
    let text_eol = text.replace('\n', eol);
    if hits.len() > 1 {
        return Err(format!("The ticket has two {} sections; fix the file by hand.", heads[hits[0]].name));
    }
    let Some(&i) = hits.first() else {
        let display = name.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut out = body.to_string();
        if !out.is_empty() {
            if !out.ends_with('\n') {
                out.push_str(eol);
            }
            if !(out.ends_with("\n\n") || out.ends_with("\n\r\n")) {
                out.push_str(eol);
            }
        }
        out.push_str(&format!("## {display}{eol}{eol}{text_eol}{eol}"));
        return Ok(Some((out, display)));
    };
    let end = heads.get(i + 1).map_or(body.len(), |h| h.start);
    let range = &body[heads[i].start..end];
    let head_line = range.split_inclusive('\n').next().unwrap_or(range);
    if clean_body(&range[head_line.len()..]) == text {
        return Ok(None);
    }
    let mut new = String::from(bare(head_line));
    new.push_str(eol);
    new.push_str(eol);
    new.push_str(&text_eol);
    new.push_str(eol);
    if end != body.len() {
        new.push_str(eol);
    }
    let out = format!("{}{}{}", &body[..heads[i].start], new, &body[end..]);
    Ok(Some((out, heads[i].name.clone())))
}

pub fn edit_ticket_text(file_text: &str, title: Option<&str>, sections: &[SectionEdit]) -> Result<Edited, String> {
    let fm_end = frontmatter_end(file_text);
    let title = title.map(clean_title);
    if matches!(title.as_deref(), Some("")) {
        return Err("The title is empty.".into());
    }
    let Some(fm_end) = fm_end else {
        return Err(if title.is_some() { NO_TITLE_LINE } else { "The ticket has no frontmatter; fix the file by hand." }.into());
    };
    let (head, body) = file_text.split_at(fm_end);
    let eol = if body.contains("\r\n") { "\r\n" } else { "\n" };

    // The title line: the first top-level `title:` line inside the fences.
    let mut new_head = head.to_string();
    let mut changed: Vec<String> = Vec::new();
    if let Some(t) = &title {
        let mut off = 0;
        let lines: Vec<&str> = head.split_inclusive('\n').collect();
        let mut found = None;
        for (i, l) in lines.iter().enumerate() {
            if i > 0 && i + 1 < lines.len() && l.starts_with("title:") {
                found = Some((off, l.len(), line_end(l)));
                break;
            }
            off += l.len();
        }
        let (at, len, le) = found.ok_or(NO_TITLE_LINE)?;
        let old = parse_story_str(file_text).map_err(|_| NOT_USABLE.to_string())?.frontmatter.title;
        if old != *t {
            let quoted = serde_json::to_string(t).map_err(|e| e.to_string())?;
            new_head = format!("{}title: {quoted}{le}{}", &head[..at], &head[at + len..]);
            changed.push("title".into());
        }
    }

    let mut expected: Vec<String> = scan(body)?.iter().map(|h| norm(&h.name)).collect();
    let mut named: Vec<String> = Vec::new();
    for e in sections {
        let n = norm(&e.name);
        if named.contains(&n) {
            return Err(format!("The edit names {} twice.", e.name.trim()));
        }
        named.push(n);
    }
    let mut new_body = body.to_string();
    let mut touched: Vec<(String, String)> = Vec::new(); // (norm, display)
    for e in sections {
        if e.name.trim().is_empty() {
            return Err("The section name is empty.".into());
        }
        let text = clean_body(&e.text);
        if text.chars().count() > BODY_MAX {
            return Err("The text is too long.".into());
        }
        check_text(&text)?;
        if let Some((out, display)) = apply(&new_body, &e.name, &text, eol)? {
            new_body = out;
            let n = norm(&e.name);
            if !expected.contains(&n) {
                expected.push(n.clone());
            }
            if !touched.iter().any(|(k, _)| *k == n) {
                touched.push((n, display));
            }
        }
    }
    if changed.is_empty() && touched.is_empty() {
        return Ok(Edited { text: file_text.to_string(), changed });
    }
    if new_body.chars().count() > BODY_MAX {
        return Err("The text is too long.".into());
    }
    // Card order: the sections as the new body lays them out.
    let heads = scan(&new_body)?;
    if heads.iter().map(|h| norm(&h.name)).collect::<Vec<_>>() != expected {
        return Err(NOT_USABLE.into());
    }
    touched.sort_by_key(|(n, _)| heads.iter().position(|h| norm(&h.name) == *n).unwrap_or(usize::MAX));
    changed.extend(touched.into_iter().map(|(_, d)| d));

    let text = format!("{new_head}{new_body}");
    // Read-back: the new text must read as the old one with only the intended changes.
    let old = parse_story_str(file_text).map_err(|_| NOT_USABLE.to_string())?;
    let new = parse_story_str(&text).map_err(|_| NOT_USABLE.to_string())?;
    let old_title_text = old.frontmatter.title.clone();
    let mut old_fm = old.frontmatter;
    old_fm.title = new.frontmatter.title.clone();
    let same_fm = serde_yaml::to_string(&old_fm).ok() == serde_yaml::to_string(&new.frontmatter).ok();
    let want_title = title.unwrap_or(old_title_text);
    if new.error.is_some() || !same_fm || new.frontmatter.title != want_title || new.body != expected_body(&new_body) {
        return Err(NOT_USABLE.into());
    }
    Ok(Edited { text, changed })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TICKET: &str = "---\nid: TIDE-1\n# a comment\ntitle: Old title\nstatus: backlog\n---\n\nPreamble line.\n# Body\n\n## User Story\n\nAs a user.\n\n## Requirements\n\n- one\n- two\n\n## Acceptance Criteria\n\n- [ ] works\n";

    fn edit(name: &str, text: &str) -> SectionEdit {
        SectionEdit { name: name.into(), text: text.into() }
    }

    fn ok(text: &str, title: Option<&str>, s: &[SectionEdit]) -> Edited {
        edit_ticket_text(text, title, s).unwrap()
    }

    #[test]
    fn replaces_one_section_and_keeps_the_rest_byte_for_byte() {
        let e = ok(TICKET, None, &[edit("Requirements", "- new")]);
        assert_eq!(e.changed, vec!["Requirements"]);
        let want = TICKET.replace("- one\n- two\n", "- new\n");
        assert_eq!(e.text, want);
        let p = parse_story_str(&e.text).unwrap();
        assert!(p.body.contains("Preamble line.\n# Body"));
    }

    #[test]
    fn adds_a_missing_section_at_the_end() {
        let e = ok(TICKET, None, &[edit("Notes", "Remember this.")]);
        assert_eq!(e.changed, vec!["Notes"]);
        assert_eq!(e.text, format!("{TICKET}\n## Notes\n\nRemember this.\n"));
    }

    #[test]
    fn section_name_matches_case_and_space_insensitively() {
        let e = ok(TICKET, None, &[edit("acceptance   criteria ", "- [ ] better")]);
        assert_eq!(e.changed, vec!["Acceptance Criteria"]);
        assert!(e.text.contains("## Acceptance Criteria\n\n- [ ] better\n"));
        assert!(!e.text.contains("acceptance criteria"));
    }

    #[test]
    fn duplicate_section_is_refused() {
        let t = format!("{TICKET}\n## Requirements\n\nagain\n");
        let err = edit_ticket_text(&t, None, &[edit("requirements", "x")]).err().unwrap();
        assert_eq!(err, "The ticket has two Requirements sections; fix the file by hand.");
    }

    #[test]
    fn heading_inside_new_text_is_refused() {
        for bad in ["x\n## Sneaky", "# Top"] {
            let err = edit_ticket_text(TICKET, None, &[edit("Requirements", bad)]).err().unwrap();
            assert_eq!(err, HEADING_IN_TEXT);
        }
        let e = ok(TICKET, None, &[edit("Requirements", "### Sub\nbody")]);
        assert!(e.text.contains("### Sub\nbody"));
    }

    #[test]
    fn hashes_inside_a_fence_are_not_boundaries() {
        for fence in ["```", "~~~"] {
            let t = format!("---\nid: A-1\ntitle: T\n---\n\n## Context\n\n{fence}\n## not a heading\n{fence}\n\n## Requirements\n\n- r\n");
            let e = ok(&t, None, &[edit("Context", "new")]);
            assert_eq!(e.changed, vec!["Context"]);
            assert!(!e.text.contains("not a heading"));
            assert!(e.text.contains("## Requirements\n\n- r\n"));
            // an untouched Context keeps its fence content
            let e2 = ok(&t, None, &[edit("Requirements", "- q")]);
            assert!(e2.text.contains("## not a heading"));
            assert_eq!(e2.changed, vec!["Requirements"]);
        }
    }

    #[test]
    fn unclosed_fence_is_refused() {
        let t = "---\nid: A-1\ntitle: T\n---\n\n## Context\n\n```\ncode\n\n## Requirements\n\n- r\n";
        let err = edit_ticket_text(t, None, &[edit("Requirements", "x")]).err().unwrap();
        assert_eq!(err, "The ticket has an unclosed code block; fix the file by hand.");
    }

    #[test]
    fn h1_and_h3_lines_are_content() {
        let t = "---\nid: A-1\ntitle: T\n---\n\n# Body\n\n## Requirements\n\n### Sub\n\n- r\n";
        let e = ok(t, None, &[edit("Requirements", "- z")]);
        assert_eq!(e.text, "---\nid: A-1\ntitle: T\n---\n\n# Body\n\n## Requirements\n\n- z\n");
        // "### Sub" is not a section: asking for it adds a new one
        assert_eq!(edit_ticket_text(t, None, &[edit("Sub", "x")]).unwrap().changed, vec!["Sub"]);
    }

    #[test]
    fn same_text_is_no_change() {
        let e = ok(TICKET, None, &[edit("Requirements", "\n\n- one\r\n- two\n\n\n")]);
        assert!(e.changed.is_empty());
        assert_eq!(e.text, TICKET);
        let e = ok(TICKET, Some("Old title"), &[edit("Acceptance Criteria", "- [ ] works")]);
        assert!(e.changed.is_empty());
        assert_eq!(e.text, TICKET);
    }

    #[test]
    fn title_change_writes_json_quoted_line() {
        let e = ok(TICKET, Some("Fix: the \"quoted\" #1"), &[]);
        assert_eq!(e.changed[0], "title");
        assert!(e.text.contains("\ntitle: \"Fix: the \\\"quoted\\\" #1\"\n"));
    }

    #[test]
    fn title_with_yaml_specials_round_trips() {
        for t in ["a: b", "- x", "#1 & *star* [x] {y}", "'single' \"double\"", "true", "null", "12", "ünï – ✓", "x |", "> y"] {
            let e = ok(TICKET, Some(t), &[]);
            assert_eq!(parse_story_str(&e.text).unwrap().frontmatter.title, t, "{t}");
        }
    }

    #[test]
    fn no_top_level_title_line_refuses_a_title_change() {
        let want = "The ticket's title line can't be changed; edit it by hand.";
        let indented = "---\nid: A-1\nmeta:\n  title: T\n---\n\n## X\n\nx\n";
        let none = "---\nid: A-1\n---\n\n## X\n\nx\n";
        for t in [indented, none] {
            assert_eq!(edit_ticket_text(t, Some("New"), &[]).err().unwrap(), want);
        }
    }

    #[test]
    fn an_unreadable_read_back_is_refused() {
        let folded = "---\nid: A-1\ntitle: >\n  Folded title\n---\n\n## X\n\nx\n";
        assert_eq!(edit_ticket_text(folded, Some("New"), &[]).err().unwrap(), "The edit cannot be used.");
    }

    #[test]
    fn other_frontmatter_lines_and_comments_are_untouched() {
        let e = ok(TICKET, Some("New title"), &[]);
        assert_eq!(e.text, TICKET.replace("title: Old title", "title: \"New title\""));
    }

    #[test]
    fn crlf_and_bom_keep_untouched_bytes() {
        let t = format!("\u{feff}{}", TICKET.replace('\n', "\r\n"));
        let e = ok(&t, Some("Neu"), &[edit("Requirements", "- a\n- b"), edit("Notes", "n")]);
        assert_eq!(e.changed, vec!["title", "Requirements", "Notes"]);
        assert!(e.text.starts_with('\u{feff}'));
        for keep in ["Preamble line.\r\n# Body\r\n\r\n## User Story\r\n\r\nAs a user.\r\n\r\n", "## Acceptance Criteria\r\n\r\n- [ ] works\r\n"] {
            assert!(e.text.contains(keep), "{keep:?}");
        }
        assert!(e.text.contains("## Requirements\r\n\r\n- a\r\n- b\r\n\r\n## Acceptance"));
        assert!(e.text.ends_with("\r\n## Notes\r\n\r\nn\r\n"));
        assert!(!e.text.replace("\r\n", "").contains('\n'));
        let p = parse_story_str(&e.text).unwrap();
        assert_eq!(p.frontmatter.title, "Neu");
    }

    #[test]
    fn unbalanced_fence_in_new_text_is_refused() {
        for bad in ["```\ncode", "~~~\ncode", "```\ncode\n~~~"] {
            let err = edit_ticket_text(TICKET, None, &[edit("Requirements", bad)]).err().unwrap();
            assert_eq!(err, "A section's text has an unclosed code block.", "{bad}");
        }
    }

    #[test]
    fn fenced_hash_lines_in_new_text_are_allowed() {
        let e = ok(TICKET, None, &[edit("Requirements", "```sh\n# install\nnpm i\n```")]);
        assert_eq!(e.changed, vec!["Requirements"]);
        assert!(e.text.contains("## Acceptance Criteria\n\n- [ ] works\n"));
        let again = ok(&e.text, None, &[edit("Acceptance Criteria", "- [ ] more")]);
        assert_eq!(again.changed, vec!["Acceptance Criteria"]);
        assert_eq!(again.text.matches("## Acceptance Criteria").count(), 1);
        // outside a fence it is still a heading
        assert_eq!(edit_ticket_text(TICKET, None, &[edit("Requirements", "```\nx\n```\n# top")]).err().unwrap(), HEADING_IN_TEXT);
    }

    #[test]
    fn same_section_named_twice_in_one_call() {
        let err = edit_ticket_text(TICKET, None, &[edit("Requirements", "a"), edit(" requirements", "b")]).err().unwrap();
        assert_eq!(err, "The edit names requirements twice.");
    }

    #[test]
    fn too_long_is_refused() {
        let big = "x".repeat(BODY_MAX + 1);
        let err = edit_ticket_text(TICKET, None, &[edit("Requirements", &big)]).err().unwrap();
        assert_eq!(err, "The text is too long.");
    }
}
