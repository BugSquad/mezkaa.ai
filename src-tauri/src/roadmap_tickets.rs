//! Roadmap ticket writing, the pure part: reading a feature's ticket drafts from an engine's
//! `mezkaa-roadmap` block, the checks of spec §8.2, Munazir's challenge of the tickets,
//! settling (what the checks leave out), and the order in which a feature's tickets are
//! approved. An engine's answer is data: nothing here touches an engine, a store, git or the
//! network; what exists on disk comes in as a closure (`TicketKnown::exists`). Writing a
//! ticket's file is not here.

use crate::stories::Frontmatter;
use crate::roadmap::{list, norm, optional_text, text, Size, PARA_MAX, TITLE_MAX};
use crate::roadmap_features::{
    optional_list, optional_texts, path_in_comps, pick, texts, Comp, Failure, LeftOut, Missing, Priority, Ticket, Verdict,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::path::Path;

pub const TICKETS_MAX: usize = 8;
pub const TICKET_MISSING_MAX: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketType {
    Ui,
    Feature,
    Bug,
    Refactor,
    Chore,
    Api,
}

impl TicketType {
    /// The word the story's frontmatter uses.
    pub fn key(self) -> &'static str {
        match self {
            TicketType::Ui => "ui",
            TicketType::Feature => "feature",
            TicketType::Bug => "bug",
            TicketType::Refactor => "refactor",
            TicketType::Chore => "chore",
            TicketType::Api => "api",
        }
    }
}

const TYPES: [(&str, TicketType); 6] = [
    ("ui", TicketType::Ui),
    ("feature", TicketType::Feature),
    ("bug", TicketType::Bug),
    ("refactor", TicketType::Refactor),
    ("chore", TicketType::Chore),
    ("api", TicketType::Api),
];
const SIZES: [(&str, Size); 3] = [("S", Size::S), ("M", Size::M), ("L", Size::L)];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TicketDraft {
    pub key: String,
    pub title: String,
    #[serde(rename = "type")]
    pub ticket_type: TicketType,
    /// A component's name.
    pub component: String,
    pub estimate: Size,
    /// Keys of this feature's drafts, or Board ticket ids.
    pub depends_on: Vec<String>,
    pub user_story: String,
    pub context: String,
    /// One line each.
    pub requirements: Vec<String>,
    /// One line each, Given / When / Then.
    pub acceptance: Vec<String>,
    /// Checked paths in `component`.
    pub references: Vec<String>,
    #[serde(default)]
    pub ui_notes: String,
    #[serde(default)]
    pub data_contract: String,
    /// An `L` the ruling kept.
    #[serde(default)]
    pub large: bool,
    /// The user changed it.
    #[serde(default)]
    pub edited: bool,
    /// Design links the user attached; never read from an engine's block.
    #[serde(default)]
    pub design_links: Vec<crate::stories::DesignLink>,
}

pub struct TicketKnown<'a> {
    /// The feature's components; every project component when the feature names none.
    pub components: &'a [Comp],
    /// The Board.
    pub tickets: &'a [Ticket],
    /// Titles of every other feature's drafts on the roadmap.
    pub other_titles: &'a [String],
    pub exists: &'a dyn Fn(&Path) -> bool,
}

/// Every line break (also the Unicode separators) becomes a space.
fn one_line(s: &str) -> String {
    let spaced: String = s
        .chars()
        .map(|c| if matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}') { ' ' } else { c })
        .collect();
    spaced.trim().to_string()
}

fn lines(obj: &Value, key: &str, at: &str) -> Result<Vec<String>, String> {
    Ok(texts(obj, key, at, PARA_MAX)?.iter().map(|s| one_line(s)).collect())
}

fn read_ticket(t: &Value, at: &str, k: &TicketKnown) -> Result<TicketDraft, String> {
    let key = text(t, "key", at, TITLE_MAX)?;
    if key.is_empty() {
        return Err(format!("{at}key is empty"));
    }
    let title = one_line(&text(t, "title", at, TITLE_MAX)?);
    let ticket_type = pick(t, "type", at, &TYPES, "ui, feature, bug, refactor, chore or api")?;
    let component = text(t, "component", at, TITLE_MAX)?;
    let estimate = pick(t, "estimate", at, &SIZES, "S, M or L")?;
    let depends_on = optional_texts(t, "depends_on", at, TITLE_MAX)?;
    let user_story = text(t, "user_story", at, PARA_MAX)?;
    let context = text(t, "context", at, PARA_MAX)?;
    let requirements = lines(t, "requirements", at)?;
    let acceptance = lines(t, "acceptance", at)?;
    // Only the draft's own component's root counts; an unknown component keeps nothing.
    let mut references: Vec<String> = Vec::new();
    for raw in optional_texts(t, "references", at, PARA_MAX)? {
        let names = [component.clone()];
        if let Some((_, p)) = path_in_comps(k.components, k.exists, &names, &raw) {
            if !references.contains(&p) {
                references.push(p);
            }
        }
    }
    Ok(TicketDraft {
        key,
        title,
        ticket_type,
        component,
        estimate,
        depends_on,
        user_story,
        context,
        requirements,
        acceptance,
        references,
        ui_notes: optional_text(t, "ui_notes", at, PARA_MAX)?,
        data_contract: optional_text(t, "data_contract", at, PARA_MAX)?,
        large: false,
        edited: false,
        design_links: Vec::new(),
    })
}

/// A feature's tickets (§8.1) from the block of a draft or a ruling: up to `TICKETS_MAX`
/// (the rest ignored); a reference outside the draft's own component is removed; a key shaped
/// like a Board id is renamed (`rename_board_shaped`).
pub fn read_tickets(v: &Value, k: &TicketKnown) -> Result<Vec<TicketDraft>, String> {
    let mut out = Vec::new();
    for (i, t) in list(v, "tickets", "")?.iter().take(TICKETS_MAX).enumerate() {
        out.push(read_ticket(t, &format!("tickets[{i}]."), k)?);
    }
    rename_board_shaped(&mut out);
    Ok(out)
}

/// `STORY-<digits>`, in any case: the shape of a Board id.
fn board_shaped(key: &str) -> bool {
    let digits = match key.get(..6) {
        Some(p) if p.eq_ignore_ascii_case("story-") => &key[6..],
        _ => return false,
    };
    !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
}

/// A key shaped like a Board id would hide that id in `depends_on` (a key wins over an id),
/// so it becomes `t-<key lowercased>`, with `-2`, `-3`, … when that is taken by another key,
/// and every `depends_on` entry of the answer naming the old key follows. Drafts sharing one
/// old key share its new one, so the check of a key shared by two tickets still sees them.
fn rename_board_shaped(t: &mut [TicketDraft]) {
    let mut renamed: Vec<(String, String)> = Vec::new();
    for i in 0..t.len() {
        let old = t[i].key.clone();
        if !board_shaped(&old) || renamed.iter().any(|(o, _)| *o == old) {
            continue;
        }
        let base = format!("t-{}", old.to_lowercase());
        let mut new = base.clone();
        let mut n = 2;
        while t.iter().any(|x| x.key == new) || renamed.iter().any(|(_, r)| *r == new) {
            new = format!("{base}-{n}");
            n += 1;
        }
        renamed.push((old, new));
    }
    let new_of = |k: &str| renamed.iter().find(|(o, _)| o == k).map(|(_, r)| r.clone());
    for x in t.iter_mut() {
        if let Some(r) = new_of(&x.key) {
            x.key = r;
        }
        for d in &mut x.depends_on {
            if let Some(r) = new_of(d) {
                *d = r;
            }
        }
    }
}

fn by_key(t: &[TicketDraft], key: &str) -> Option<usize> {
    t.iter().position(|x| x.key == key)
}

/// The shortest way from the draft at `start` back to itself through the drafts'
/// dependencies, as keys starting and ending with its own.
fn cycle(t: &[TicketDraft], start: usize) -> Option<Vec<String>> {
    let deps = |i: usize| -> Vec<usize> {
        t.get(i).map(|x| x.depends_on.iter().filter_map(|d| by_key(t, d)).collect()).unwrap_or_default()
    };
    let key = |i: usize| t.get(i).map(|x| x.key.clone()).unwrap_or_default();
    let mut parent: HashMap<usize, usize> = HashMap::new();
    let mut queue = VecDeque::from([start]);
    while let Some(i) = queue.pop_front() {
        for j in deps(i) {
            if j == start {
                let mut chain = vec![i];
                let mut c = i;
                while let Some(&p) = parent.get(&c) {
                    chain.push(p);
                    c = p;
                }
                chain.reverse();
                chain.push(start);
                return Some(chain.into_iter().map(key).collect());
            }
            if let std::collections::hash_map::Entry::Vacant(e) = parent.entry(j) {
                e.insert(i);
                queue.push_back(j);
            }
        }
    }
    None
}

/// The failures with the index of the draft they belong to (`None` for the whole list).
fn failures_at(t: &[TicketDraft], k: &TicketKnown, first: bool) -> Vec<(Option<usize>, Failure)> {
    let mut out = Vec::new();
    if t.is_empty() {
        out.push((None, Failure { key: String::new(), check: "no tickets".to_string() }));
    }
    for (i, x) in t.iter().enumerate() {
        let mut fail = |check: String| out.push((Some(i), Failure { key: x.key.clone(), check }));
        if t.iter().filter(|g| g.key == x.key).count() > 1 && by_key(t, &x.key) == Some(i) {
            fail(format!("two tickets share the key \"{}\"", x.key));
        }
        for (field, value) in [("title", &x.title), ("user_story", &x.user_story), ("context", &x.context)] {
            if value.is_empty() {
                fail(format!("{field} is empty"));
            }
        }
        if x.requirements.is_empty() {
            fail("no requirement".to_string());
        }
        if x.acceptance.is_empty() {
            fail("no acceptance line".to_string());
        }
        if x.requirements.iter().any(|r| r.is_empty()) {
            fail("a requirement is empty".to_string());
        }
        if x.acceptance.iter().any(|a| a.is_empty()) {
            fail("an acceptance line is empty".to_string());
        }
        if !k.components.iter().any(|c| c.name == x.component) {
            fail(format!("\"{}\" is not a component of this feature", x.component));
        }
        for d in &x.depends_on {
            if by_key(t, d).is_none() && !k.tickets.iter().any(|b| b.id == *d) {
                fail(format!("depends on \"{d}\", which is neither a ticket here nor on the Board"));
            }
        }
        if let Some(chain) = cycle(t, i) {
            fail(format!("depends on itself through {}", chain.join(" → ")));
        }
        let n = norm(&x.title);
        if !n.is_empty() {
            if let Some(b) = k.tickets.iter().find(|b| norm(&b.title) == n) {
                fail(format!("repeats the ticket {}", b.id));
            }
            if let Some(o) = k.other_titles.iter().find(|o| norm(o) == n) {
                fail(format!("repeats \"{o}\", a ticket of another feature"));
            }
            if let Some(g) = t.iter().take(i).find(|g| norm(&g.title) == n) {
                fail(format!("repeats \"{}\" in this feature", g.title));
            }
        }
        if first && x.estimate == Size::L {
            fail("is L: split it into smaller tickets".to_string());
        }
    }
    out
}

/// Every broken rule of spec §8.2, per draft in the answer's order and each draft's in the
/// order of the rules; "no tickets" (key "") for an empty list. `first`: an `L` estimate is a
/// failure (the ruling is asked to split it).
pub fn check_tickets(t: &[TicketDraft], k: &TicketKnown, first: bool) -> Vec<Failure> {
    failures_at(t, k, first).into_iter().map(|(_, f)| f).collect()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TicketOpinion {
    pub key: String,
    pub verdict: Verdict,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TicketChallenge {
    pub opinions: Vec<TicketOpinion>,
    pub missing: Vec<Missing>,
}

/// Munazir's challenge of a feature's tickets (§8.3): an opinion per ticket and up to
/// `TICKET_MISSING_MAX` things missing (the list may be left out).
pub fn read_ticket_challenge(v: &Value) -> Result<TicketChallenge, String> {
    let mut opinions = Vec::new();
    for (i, o) in list(v, "tickets", "")?.iter().enumerate() {
        let at = format!("tickets[{i}].");
        opinions.push(TicketOpinion {
            key: text(o, "key", &at, TITLE_MAX)?,
            verdict: pick(
                o,
                "verdict",
                &at,
                &[("keep", Verdict::Keep), ("change", Verdict::Change), ("drop", Verdict::Drop)],
                "keep, change or drop",
            )?,
            reason: text(o, "reason", &at, PARA_MAX)?,
        });
    }
    let mut missing = Vec::new();
    for (i, m) in optional_list(v, "missing", "")?.iter().take(TICKET_MISSING_MAX).enumerate() {
        let at = format!("missing[{i}].");
        missing.push(Missing {
            title: text(m, "title", &at, TITLE_MAX)?,
            what: text(m, "what", &at, PARA_MAX)?,
            evidence: text(m, "evidence", &at, PARA_MAX)?,
        });
    }
    Ok(TicketChallenge { opinions, missing })
}

/// A ruling follows a check failure or an objection (a verdict other than keep, or anything
/// missing).
pub fn needs_ruling(failures: &[Failure], c: Option<&TicketChallenge>) -> bool {
    !failures.is_empty()
        || c.is_some_and(|c| c.opinions.iter().any(|o| o.verdict != Verdict::Keep) || !c.missing.is_empty())
}

/// Checks with `first = false`, leaves out every failing draft and every draft that depends on
/// a left-out one (repeated until none), marks a kept `L` as `large`.
pub fn settle_tickets(t: Vec<TicketDraft>, k: &TicketKnown) -> (Vec<TicketDraft>, Vec<LeftOut>) {
    let mut kept = t;
    let mut out: Vec<LeftOut> = Vec::new();
    let name = |x: &TicketDraft| if x.title.is_empty() { x.key.clone() } else { x.title.clone() };
    loop {
        let mut reasons: Vec<(usize, String)> = Vec::new();
        for (i, f) in failures_at(&kept, k, false) {
            if let Some(i) = i {
                if !reasons.iter().any(|(j, _)| *j == i) {
                    reasons.push((i, f.check));
                }
            }
        }
        if reasons.is_empty() {
            break;
        }
        let mut gone: Vec<String> = Vec::new();
        for (i, check) in &reasons {
            if let Some(x) = kept.get(*i) {
                out.push(LeftOut { title: name(x), check: check.clone() });
                gone.push(x.key.clone());
            }
        }
        let drop_at: Vec<usize> = reasons.iter().map(|(i, _)| *i).collect();
        kept = kept.into_iter().enumerate().filter(|(i, _)| !drop_at.contains(i)).map(|(_, x)| x).collect();
        // A dependent of a left-out ticket goes too, and so on.
        loop {
            let hit = kept.iter().position(|x| {
                x.depends_on.iter().any(|d| gone.contains(d) && by_key(&kept, d).is_none())
            });
            let Some(i) = hit else { break };
            let x = kept.remove(i);
            let on = x.depends_on.iter().find(|d| gone.contains(d) && by_key(&kept, d).is_none());
            out.push(LeftOut {
                title: name(&x),
                check: format!("depends on \"{}\", which was left out", on.cloned().unwrap_or_default()),
            });
            gone.push(x.key);
        }
    }
    for x in &mut kept {
        x.large = x.estimate == Size::L;
    }
    (kept, out)
}

/// Indices of `t` so that every draft comes after the drafts it depends on; ties keep the
/// answer's order; a draft in a cycle comes after the acyclic ones, in answer order. A
/// dependency that is not a draft here (a Board ticket) holds nothing back.
pub fn approval_order(t: &[TicketDraft]) -> Vec<usize> {
    let mut placed: Vec<usize> = Vec::new();
    loop {
        let next = (0..t.len()).find(|i| {
            !placed.contains(i)
                && t.get(*i).is_some_and(|x| {
                    x.depends_on.iter().all(|d| {
                        let at: Vec<usize> = (0..t.len()).filter(|j| t.get(*j).is_some_and(|y| y.key == *d)).collect();
                        at.iter().all(|j| placed.contains(j))
                    })
                })
        });
        match next {
            Some(i) => placed.push(i),
            None => break,
        }
    }
    let rest: Vec<usize> = (0..t.len()).filter(|i| !placed.contains(i)).collect();
    placed.extend(rest);
    placed
}

/// What the file's frontmatter takes from the roadmap, besides the draft.
pub struct FileFields<'a> {
    pub id: &'a str,
    /// The component as the frontmatter names it (`roadmap_approve` resolves it).
    pub component: &'a str,
    pub priority: Priority,
    /// `depends_on` with this feature's keys already turned into ids.
    pub depends_on: &'a [String],
    pub feature_title: &'a str,
    pub feature_id: &'a str,
}

/// A paragraph's text with every line break (also `\r` and the Unicode separators) a `\n`,
/// trimmed: what a draft's paragraph reads back as.
fn plain(s: &str) -> String {
    let norm = s.replace("\r\n", "\n").replace(['\r', '\u{2028}', '\u{2029}'], "\n");
    norm.lines().collect::<Vec<_>>().join("\n").trim().to_string()
}

/// A line a Markdown reader could take for more than text: an ATX heading (`#`), a Setext
/// underline (only `-` or only `=`, one or more) or a thematic break (three or more `*`, `-`
/// or `_`, spaces between allowed). Leading `\`s are looked past, so a line the draft already
/// wrote with a `\` is escaped once more and reads back exactly.
fn marks_up(l: &str) -> bool {
    let t = l.trim().trim_start_matches('\\');
    if t.is_empty() {
        return false;
    }
    if t.starts_with('#') || t.chars().all(|c| c == '-') || t.chars().all(|c| c == '=') {
        return true;
    }
    let packed: Vec<char> = t.chars().filter(|c| *c != ' ' && *c != '\t').collect();
    packed.len() >= 3 && ['*', '-', '_'].iter().any(|m| packed.iter().all(|c| c == m))
}

/// A paragraph with every line break normalised, and a `\` before the first character of a
/// line that `marks_up`, so it cannot add a heading, turn the line above into one, or draw a
/// rule. `read_paragraph` takes the `\`s out again.
fn paragraph(s: &str) -> String {
    plain(s)
        .lines()
        .map(|l| {
            if marks_up(l) {
                let at = l.len() - l.trim_start().len();
                format!("{}\\{}", &l[..at], &l[at..])
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The text of the paragraph section `## <head>` of a ticket file's body, with `paragraph`'s
/// escapes taken out: the draft's text as `plain` gives it. `None` when there is no such
/// section. A paragraph's own line never starts with `## ` (`paragraph` escapes it), so the
/// next such line is the next section.
pub fn read_paragraph(body: &str, head: &str) -> Option<String> {
    let want = format!("## {head}");
    let mut lines = body.lines();
    lines.find(|l| *l == want)?;
    let text: Vec<String> = lines
        .take_while(|l| !l.starts_with("## "))
        .map(|l| {
            let at = l.len() - l.trim_start().len();
            if l[at..].starts_with('\\') && marks_up(l) {
                format!("{}{}", &l[..at], &l[at + 1..])
            } else {
                l.to_string()
            }
        })
        .collect();
    Some(text.join("\n").trim().to_string())
}

pub fn priority_word(p: Priority) -> &'static str {
    match p {
        Priority::Must => "P1",
        Priority::Should => "P2",
        Priority::Could => "P3",
    }
}

fn size_word(s: Size) -> &'static str {
    match s {
        Size::S => "S",
        Size::M => "M",
        Size::L => "L",
    }
}

/// The story file of an approved draft, read back with `parse_story_str` and refused
/// (`The ticket "<title>" cannot be written as it reads back differently.`, the key when the
/// title is empty) when the frontmatter, a paragraph's text (`read_paragraph`) or the
/// acceptance criteria come back different. The draft's design links pass
/// `stories::check_design_links` first (spec §7 rule 2); a failure refuses the write.
pub fn ticket_file_text(d: &TicketDraft, f: &FileFields) -> Result<String, String> {
    let name = if d.title.trim().is_empty() { d.key.clone() } else { one_line(&d.title) };
    let refused = || format!("The ticket \"{name}\" cannot be written as it reads back differently.");
    // Spec §7 rule 2: the user's links pass the one check again before they are written.
    let links = crate::stories::check_design_links(&d.design_links)
        .map_err(|e| format!("The ticket \"{name}\" cannot be written: its design links do not pass the check ({e})."))?;
    let fm = Frontmatter {
        id: f.id.to_string(),
        title: one_line(&d.title),
        story_type: Some(d.ticket_type.key().to_string()),
        component: vec![one_line(f.component)],
        priority: Some(priority_word(f.priority).to_string()),
        status: Some("ready".to_string()),
        estimate: Some(size_word(d.estimate).to_string()),
        depends_on: f.depends_on.iter().map(|x| one_line(x)).collect(),
        feature: Some(one_line(f.feature_title)),
        roadmap_feature: Some(one_line(f.feature_id)),
        design: if links.is_empty() { None } else { Some(crate::stories::Design { links, ..Default::default() }) },
        ..Default::default()
    };
    let acceptance: Vec<String> = d.acceptance.iter().map(|a| one_line(a)).collect();

    let mut parts: Vec<String> = Vec::new();
    let mut section = |head: &str, text: String| {
        if !text.is_empty() {
            parts.push(format!("## {head}\n\n{text}"));
        }
    };
    let paragraphs =
        [("User Story", &d.user_story), ("Context", &d.context), ("UI / Design Notes", &d.ui_notes), ("Data / API Contract", &d.data_contract)];
    section(paragraphs[0].0, paragraph(paragraphs[0].1));
    section(paragraphs[1].0, paragraph(paragraphs[1].1));
    let reqs: Vec<String> =
        d.requirements.iter().enumerate().map(|(i, r)| format!("{}. {}", i + 1, one_line(r))).collect();
    section("Requirements", reqs.join("\n"));
    section(paragraphs[2].0, paragraph(paragraphs[2].1));
    section(paragraphs[3].0, paragraph(paragraphs[3].1));
    let boxes: Vec<String> = acceptance.iter().map(|a| format!("- [ ] {a}")).collect();
    section("Acceptance Criteria", boxes.join("\n"));
    let refs: Vec<String> =
        d.references.iter().map(|r| format!("- Read first: `{}`", one_line(r).replace('`', "'"))).collect();
    section("Technical Notes / Constraints", refs.join("\n"));
    let body = parts.join("\n\n");

    let text = crate::stories::render_story(&fm, &body).map_err(|_| refused())?;
    let back = crate::stories::parse_story_str(&text).map_err(|_| refused())?;
    let same = back.error.is_none()
        && serde_yaml::to_string(&back.frontmatter).ok() == serde_yaml::to_string(&fm).ok()
        && paragraphs.iter().all(|(head, text)| read_paragraph(&back.body, head).unwrap_or_default() == plain(text))
        && crate::stories::acceptance_criteria(&back.body) == acceptance;
    if same {
        Ok(text)
    } else {
        Err(refused())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::{Path, PathBuf};

    fn comps() -> Vec<Comp> {
        vec![
            Comp { name: "app".into(), root: PathBuf::from("/p/app") },
            Comp { name: "cli".into(), root: PathBuf::from("/p/cli") },
        ]
    }

    fn board() -> Vec<Ticket> {
        vec![Ticket {
            id: "STORY-3".into(),
            title: "Sort by size".into(),
            state: "ready".into(),
            feature: "Sorting".into(),
            component: "app".into(),
        }]
    }

    fn exists(p: &Path) -> bool {
        p == Path::new("/p/app/Sources/A.swift") || p == Path::new("/p/cli/main.rs")
    }

    fn with_known<R>(others: &[&str], f: impl FnOnce(&TicketKnown) -> R) -> R {
        let c = comps();
        let b = board();
        let o: Vec<String> = others.iter().map(|s| s.to_string()).collect();
        let k = TicketKnown { components: &c, tickets: &b, other_titles: &o, exists: &exists };
        f(&k)
    }

    fn tj(key: &str, title: &str) -> Value {
        json!({
            "key": key, "title": title, "type": "feature", "component": "app", "estimate": "S",
            "depends_on": [], "user_story": "As a user I want it", "context": "Because",
            "requirements": ["Do it"], "acceptance": ["Given a, when b, then c"],
            "references": ["Sources/A.swift"], "ui_notes": "", "data_contract": ""
        })
    }

    fn draft() -> TicketDraft {
        TicketDraft {
            key: "t1".into(),
            title: "Sort by size".into(),
            ticket_type: TicketType::Feature,
            component: "app".into(),
            estimate: Size::M,
            depends_on: vec![],
            user_story: "As a user I want it".into(),
            context: "Because".into(),
            requirements: vec!["Do it".into(), "Then this".into()],
            acceptance: vec!["Given a, when b, then c".into()],
            references: vec!["Sources/A.swift".into()],
            ui_notes: String::new(),
            data_contract: String::new(),
            large: false,
            edited: false,
            design_links: vec![],
        }
    }

    fn fields<'a>(deps: &'a [String], p: Priority) -> FileFields<'a> {
        FileFields { id: "STORY-9", component: "app", priority: p, depends_on: deps, feature_title: "Sorting", feature_id: "f-2" }
    }

    fn read(text: &str) -> crate::stories::ParsedStory {
        crate::stories::parse_story_str(text).unwrap()
    }

    #[test]
    fn a_ticket_file_reads_back_as_ready_with_its_feature() {
        let deps = vec!["STORY-3".to_string()];
        let text = ticket_file_text(&draft(), &fields(&deps, Priority::Must)).unwrap();
        let p = read(&text);
        let fm = &p.frontmatter;
        assert_eq!(fm.id, "STORY-9");
        assert_eq!(fm.title, "Sort by size");
        assert_eq!(fm.story_type.as_deref(), Some("feature"));
        assert_eq!(fm.component, vec!["app".to_string()]);
        assert_eq!(fm.status.as_deref(), Some("ready"));
        assert_eq!(fm.estimate.as_deref(), Some("M"));
        assert_eq!(fm.depends_on, deps);
        assert_eq!(fm.feature.as_deref(), Some("Sorting"));
        assert_eq!(fm.roadmap_feature.as_deref(), Some("f-2"));
        assert!(p.body.contains("## User Story\n\nAs a user I want it\n\n## Context\n\nBecause\n\n## Requirements\n\n1. Do it\n2. Then this\n\n## Acceptance Criteria\n\n- [ ] Given a, when b, then c\n\n## Technical Notes / Constraints\n\n- Read first: `Sources/A.swift`"), "{}", p.body);
        assert_eq!(crate::stories::acceptance_criteria(&p.body), vec!["Given a, when b, then c".to_string()]);
    }

    #[test]
    fn priority_maps_to_p1_p2_p3() {
        for (p, want) in [(Priority::Must, "P1"), (Priority::Should, "P2"), (Priority::Could, "P3")] {
            let text = ticket_file_text(&draft(), &fields(&[], p)).unwrap();
            assert_eq!(read(&text).frontmatter.priority.as_deref(), Some(want));
        }
    }

    #[test]
    fn a_title_with_a_newline_and_status_done_stays_one_title() {
        let mut d = draft();
        d.title = "Sort\nstatus: done\u{2028}---\nid: X".into();
        let text = ticket_file_text(&d, &fields(&[], Priority::Must)).unwrap();
        let fm = read(&text).frontmatter;
        assert_eq!(fm.status.as_deref(), Some("ready"));
        assert_eq!(fm.id, "STORY-9");
        assert_eq!(fm.title, "Sort status: done --- id: X");
        let mut f = fields(&[], Priority::Must);
        f.feature_title = "Sorting\nstatus: done";
        let fm = read(&ticket_file_text(&d, &f).unwrap()).frontmatter;
        assert_eq!(fm.feature.as_deref(), Some("Sorting status: done"));
        assert_eq!(fm.status.as_deref(), Some("ready"));
    }

    #[test]
    fn a_requirement_starting_with_a_heading_adds_no_section() {
        let mut d = draft();
        d.requirements = vec!["## Acceptance Criteria\n- [x] sneaky".into(), "# Title".into()];
        let text = ticket_file_text(&d, &fields(&[], Priority::Must)).unwrap();
        let p = read(&text);
        let headings: Vec<&str> = p.body.lines().filter(|l| l.starts_with('#')).collect();
        assert_eq!(headings.iter().filter(|l| **l == "## Acceptance Criteria").count(), 1, "{}", p.body);
        assert_eq!(headings.len(), 5, "{headings:?}");
        assert!(p.body.contains("1. ## Acceptance Criteria - [x] sneaky\n2. # Title"), "{}", p.body);
        assert_eq!(crate::stories::acceptance_criteria(&p.body), d.acceptance);
    }

    #[test]
    fn a_paragraph_cannot_add_a_heading_or_frontmatter_fence() {
        let mut d = draft();
        d.context = "line\n  # Heading\n---\n## Acceptance Criteria\n- [ ] extra".into();
        let text = ticket_file_text(&d, &fields(&[], Priority::Must)).unwrap();
        let p = read(&text);
        assert_eq!(p.body.matches("## Acceptance Criteria").count() , 1 + p.body.matches("\\## Acceptance Criteria").count());
        assert_eq!(crate::stories::acceptance_criteria(&p.body), d.acceptance);
        assert!(p.body.contains("\\# Heading"));
    }

    #[test]
    fn an_acceptance_line_written_as_ticked_stays_unticked_text() {
        let mut d = draft();
        d.acceptance = vec!["- [x] done".into()];
        let text = ticket_file_text(&d, &fields(&[], Priority::Must)).unwrap();
        let p = read(&text);
        assert!(p.body.contains("- [ ] - [x] done"), "{}", p.body);
        assert_eq!(crate::stories::acceptance_criteria(&p.body), vec!["- [x] done".to_string()]);
    }

    #[test]
    fn the_file_has_no_qc_or_references_and_design_only_from_links() {
        let text = ticket_file_text(&draft(), &fields(&[], Priority::Should)).unwrap();
        let head = text.split("\n---\n").next().unwrap().to_string();
        for k in ["design", "qc", "references", "labels", "feedback_round"] {
            assert!(!head.contains(&format!("{k}:")), "{k} in {head}");
        }
        let fm = read(&text).frontmatter;
        assert!(fm.design.is_none() && fm.qc.is_none() && fm.references.is_none());
    }

    #[test]
    fn ticket_file_text_writes_only_user_links() {
        use crate::stories::DesignLink;
        let mut d = draft();
        let links = vec![
            DesignLink { url: "https://figma.com/design/a".into(), label: "Home".into() },
            DesignLink { url: "https://penpot.app/b".into(), label: String::new() },
        ];
        d.design_links = links.clone();
        let text = ticket_file_text(&d, &fields(&[], Priority::Should)).unwrap();
        let design = read(&text).frontmatter.design.expect("design");
        assert_eq!(design.links, links);
        assert!(design.figma_file.is_none() && design.frames.is_empty());
        // B3 (spec §6.4): nothing else under `design:` but `links:`.
        assert!(!text.contains("figma_file") && !text.contains("frames") && !text.contains("theme_ref"), "{text}");
    }

    /// Fix wave item 12 (spec §7 rule 2): the draft's links pass `check_design_links` again
    /// before the file is composed; a link that fails refuses the write in words.
    #[test]
    fn ticket_file_text_checks_the_links_again() {
        use crate::stories::DesignLink;
        let link = |u: &str, l: &str| DesignLink { url: u.into(), label: l.into() };
        let bad = [
            vec![link("https://a.com/ x", "")],
            vec![link("http://figma.com/design/a", "Home")],
            vec![link("https://figma.com/design/a", ""), link("https://figma.com/design/a", "again")],
            vec![link("https://figma.com/design/a", &"x".repeat(61))],
            (0..21).map(|i| link(&format!("https://figma.com/design/{i}"), "")).collect(),
        ];
        for links in bad {
            let mut d = draft();
            d.design_links = links.clone();
            let e = ticket_file_text(&d, &fields(&[], Priority::Should)).unwrap_err();
            let name = one_line(&d.title);
            assert!(e.starts_with(&format!("The ticket \"{name}\" cannot be written: its design links do not pass the check (")), "{e} for {links:?}");
        }
        // A link the check cleans is written cleaned (and reads back so).
        let mut d = draft();
        d.design_links = vec![link("  https://figma.com/design/a  ", "Home")];
        let text = ticket_file_text(&d, &fields(&[], Priority::Should)).unwrap();
        assert_eq!(read(&text).frontmatter.design.unwrap().links, vec![link("https://figma.com/design/a", "Home")]);
    }

    #[test]
    fn read_tickets_never_fills_design_links() {
        let k = TicketKnown { components: &comps(), tickets: &board(), other_titles: &[], exists: &|_| true };
        let v = json!({"tickets":[{
            "key":"t1","title":"T","type":"feature","component":"app","estimate":"S",
            "user_story":"s","context":"c","requirements":["r"],"acceptance":["a"],
            "design_links":[{"url":"https://x.io"}],
            "design":{"links":[{"url":"https://x.io"}],"figma_file":"https://figma.com/f"}
        }]});
        let out = read_tickets(&v, &k).unwrap();
        assert_eq!(out.len(), 1);
        assert!(out[0].design_links.is_empty());
    }

    #[test]
    fn empty_ui_notes_and_data_contract_leave_their_sections_out() {
        let text = ticket_file_text(&draft(), &fields(&[], Priority::Must)).unwrap();
        assert!(!text.contains("UI / Design Notes") && !text.contains("Data / API Contract"));
        let mut d = draft();
        d.ui_notes = "A sheet".into();
        d.data_contract = "GET /x".into();
        let text = ticket_file_text(&d, &fields(&[], Priority::Must)).unwrap();
        assert!(text.contains("## UI / Design Notes\n\nA sheet\n\n## Data / API Contract\n\nGET /x\n\n## Acceptance Criteria"));
    }

    /// A Setext underline or a thematic break under a sentence stays a line of text in the
    /// file, and the read-back gives the draft's text unchanged (M11).
    #[test]
    fn underline_line_cannot_become_a_heading() {
        let bare = |l: &str| {
            let t = l.trim();
            !t.is_empty() && (t.chars().all(|c| c == '-') || t.chars().all(|c| c == '='))
        };
        let breaks = |l: &str| {
            let t: String = l.trim().chars().filter(|c| *c != ' ' && *c != '\t').collect();
            t.len() >= 3 && ['*', '-', '_'].iter().any(|m| t.chars().all(|c| c == *m))
        };
        for context in ["Sizes\n---\nmore", "Sizes\n====", "Sizes\n***", "Sizes\n- - -", "Sizes\n-", "a\n\\---\n\\# b", "Sizes\n  ___  \nend"] {
            let mut d = draft();
            d.context = context.into();
            let text = ticket_file_text(&d, &fields(&[], Priority::Must)).unwrap();
            let p = read(&text);
            assert_eq!(read_paragraph(&p.body, "Context").as_deref(), Some(context), "{}", p.body);
            let lines: Vec<&str> = p.body.lines().collect();
            for w in lines.windows(2) {
                let after_text = !w[0].trim().is_empty() && !w[0].starts_with("## ");
                assert!(!(after_text && (bare(w[1]) || breaks(w[1]))), "{:?} follows text in {}", w[1], p.body);
            }
            assert_eq!(crate::stories::acceptance_criteria(&p.body), d.acceptance);
        }
    }

    /// Trailing spaces, tabs inside and at the end of a line, and CRLF line ends in every
    /// paragraph read back equal (as `plain` gives the text) and are not refused.
    #[test]
    fn paragraphs_with_odd_whitespace_read_back_equal() {
        let mut d = draft();
        d.user_story = "As a user   \r\nI want\tit\t\r\nnow  ".into();
        d.context = "Because  \r\n\tindented\ttab\t\r\n---  \r\nend\t".into();
        d.ui_notes = "A sheet \t\r\n\r\n  with gap   ".into();
        d.data_contract = "GET /x\t\r\n  ===\t\r\n{ }  ".into();
        let text = ticket_file_text(&d, &fields(&[], Priority::Must)).unwrap();
        let p = read(&text);
        for (head, want) in [
            ("User Story", "As a user   \nI want\tit\t\nnow"),
            ("Context", "Because  \n\tindented\ttab\t\n---  \nend"),
            ("UI / Design Notes", "A sheet \t\n\n  with gap"),
            ("Data / API Contract", "GET /x\t\n  ===\t\n{ }"),
        ] {
            assert_eq!(read_paragraph(&p.body, head).as_deref(), Some(want), "{head} in {}", p.body);
        }
        assert!(!text.contains('\r'));
        assert_eq!(crate::stories::acceptance_criteria(&p.body), d.acceptance);
    }

    /// A key shaped like a Board id is renamed, and the answer's `depends_on` follows; a real
    /// Board id stays (M12).
    #[test]
    fn a_key_shaped_like_a_board_id_is_renamed() {
        let mut b = tj("story-7", "Second");
        b["depends_on"] = json!(["STORY-7"]);
        let mut c = tj("t3", "Third");
        c["depends_on"] = json!(["story-7", "STORY-3"]);
        let got = with_known(&[], |k| read_tickets(&block(vec![tj("STORY-7", "First"), b, c]), k)).unwrap();
        let keys: Vec<&str> = got.iter().map(|t| t.key.as_str()).collect();
        assert_eq!(keys, vec!["t-story-7", "t-story-7-2", "t3"]);
        assert_eq!(got[1].depends_on, vec!["t-story-7".to_string()]);
        assert_eq!(got[2].depends_on, vec!["t-story-7-2".to_string(), "STORY-3".to_string()]);
        assert_eq!(fails(&got, &[], false), Vec::new());
        // Two drafts sharing a Board-shaped key keep sharing their new key: the check still sees it.
        let got = with_known(&[], |k| read_tickets(&block(vec![tj("STORY-9", "A"), tj("STORY-9", "B")]), k)).unwrap();
        assert_eq!(got[0].key, "t-story-9");
        assert_eq!(got[1].key, "t-story-9");
        // A key that is only close to the shape is kept.
        let got = with_known(&[], |k| read_tickets(&block(vec![tj("STORY-", "A"), tj("story-7a", "B"), tj("xSTORY-1", "C")]), k)).unwrap();
        let keys: Vec<&str> = got.iter().map(|t| t.key.as_str()).collect();
        assert_eq!(keys, vec!["STORY-", "story-7a", "xSTORY-1"]);
    }

    fn block(tickets: Vec<Value>) -> Value {
        json!({ "tickets": tickets })
    }

    fn d(key: &str, title: &str) -> TicketDraft {
        TicketDraft {
            key: key.into(),
            title: title.into(),
            ticket_type: TicketType::Feature,
            component: "app".into(),
            estimate: Size::S,
            depends_on: Vec::new(),
            user_story: "s".into(),
            context: "c".into(),
            requirements: vec!["r".into()],
            acceptance: vec!["a".into()],
            references: Vec::new(),
            ui_notes: String::new(),
            data_contract: String::new(),
            large: false,
            edited: false,
            design_links: vec![],
        }
    }

    fn dep(mut t: TicketDraft, on: &[&str]) -> TicketDraft {
        t.depends_on = on.iter().map(|s| s.to_string()).collect();
        t
    }

    fn fails(t: &[TicketDraft], others: &[&str], first: bool) -> Vec<(String, String)> {
        with_known(others, |k| check_tickets(t, k, first))
            .into_iter()
            .map(|f| (f.key, f.check))
            .collect()
    }

    fn one(key: &str, check: &str) -> Vec<(String, String)> {
        vec![(key.to_string(), check.to_string())]
    }

    #[test]
    fn reads_a_full_ticket_and_drops_a_missing_reference() {
        let mut j = tj("t1", "Scan view");
        j["references"] = json!(["Sources/A.swift", "Sources/Gone.swift", "../x", "main.rs"]);
        j["ui_notes"] = json!("A progress bar");
        j["data_contract"] = json!("{}");
        j["depends_on"] = json!(["STORY-3"]);
        let got = with_known(&[], |k| read_tickets(&block(vec![j]), k)).unwrap();
        assert_eq!(got.len(), 1);
        let t = &got[0];
        assert_eq!((t.key.as_str(), t.title.as_str()), ("t1", "Scan view"));
        assert_eq!(t.ticket_type, TicketType::Feature);
        assert_eq!(t.estimate, Size::S);
        assert_eq!(t.references, vec!["Sources/A.swift".to_string()]);
        assert_eq!(t.depends_on, vec!["STORY-3".to_string()]);
        assert_eq!(t.ui_notes, "A progress bar");
        assert_eq!(t.data_contract, "{}");
        assert!(!t.large && !t.edited);
    }

    #[test]
    fn a_reference_is_checked_against_its_own_component() {
        let mut j = tj("t1", "Cli thing");
        j["component"] = json!("cli");
        j["references"] = json!(["main.rs", "Sources/A.swift"]);
        let got = with_known(&[], |k| read_tickets(&block(vec![j]), k)).unwrap();
        assert_eq!(got[0].references, vec!["main.rs".to_string()]);
        let mut j = tj("t1", "Nowhere");
        j["component"] = json!("nope");
        let got = with_known(&[], |k| read_tickets(&block(vec![j]), k)).unwrap();
        assert!(got[0].references.is_empty());
        assert_eq!(fails(&got, &[], false), one("t1", "\"nope\" is not a component of this feature"));
    }

    #[test]
    fn a_wrong_type_or_estimate_fails_the_block_by_name() {
        let mut bad = tj("t2", "B");
        bad["type"] = json!("epic");
        let e = with_known(&[], |k| read_tickets(&block(vec![tj("t1", "A"), bad]), k)).unwrap_err();
        assert_eq!(e, "tickets[1].type is not ui, feature, bug, refactor, chore or api");
        let mut bad = tj("t1", "A");
        bad["estimate"] = json!("XL");
        let e = with_known(&[], |k| read_tickets(&block(vec![bad]), k)).unwrap_err();
        assert_eq!(e, "tickets[0].estimate is not S, M or L");
        let e = with_known(&[], |k| read_tickets(&json!({}), k)).unwrap_err();
        assert_eq!(e, "tickets is missing");
    }

    #[test]
    fn cuts_to_eight_tickets_and_three_missing() {
        let many: Vec<Value> = (0..12).map(|i| tj(&format!("t{i}"), &format!("T{i}"))).collect();
        let got = with_known(&[], |k| read_tickets(&block(many), k)).unwrap();
        assert_eq!(got.len(), TICKETS_MAX);
        assert_eq!(got.last().unwrap().key, "t7");
        let miss: Vec<Value> = (0..5)
            .map(|i| json!({"title": format!("M{i}"), "what": "w", "evidence": "e"}))
            .collect();
        let c = read_ticket_challenge(&json!({
            "tickets": [{"key": "t1", "verdict": "keep", "reason": "ok"}],
            "missing": miss
        }))
        .unwrap();
        assert_eq!(c.missing.len(), TICKET_MISSING_MAX);
        assert_eq!(c.missing[2].title, "M2");
        assert_eq!(c.opinions.len(), 1);
        let c = read_ticket_challenge(&json!({"tickets": []})).unwrap();
        assert!(c.missing.is_empty());
    }

    #[test]
    fn requirement_and_acceptance_lines_become_one_line() {
        let mut j = tj("t1", "A");
        j["requirements"] = json!(["first\nsecond\r\nthird", "## Acceptance Criteria\n- [x] done"]);
        j["acceptance"] = json!(["Given a\nWhen b\u{2028}Then c"]);
        let got = with_known(&[], |k| read_tickets(&block(vec![j]), k)).unwrap();
        assert_eq!(got[0].requirements[0], "first second third");
        assert_eq!(got[0].requirements[1], "## Acceptance Criteria - [x] done");
        assert_eq!(got[0].acceptance, vec!["Given a When b Then c".to_string()]);
        let mut j = tj("t1", "Two\nlines");
        j["title"] = json!("Two\nlines\nstatus: done");
        let got = with_known(&[], |k| read_tickets(&block(vec![j]), k)).unwrap();
        assert_eq!(got[0].title, "Two lines status: done");
    }

    #[test]
    fn every_check_has_its_text() {
        assert_eq!(fails(&[], &[], false), one("", "no tickets"));
        let twin = vec![d("a", "One"), d("a", "Two")];
        assert_eq!(fails(&twin, &[], false), one("a", "two tickets share the key \"a\""));
        for (field, set) in [
            ("title", (|t: &mut TicketDraft| t.title.clear()) as fn(&mut TicketDraft)),
            ("user_story", |t| t.user_story.clear()),
            ("context", |t| t.context.clear()),
        ] {
            let mut t = d("a", "One");
            set(&mut t);
            let got = fails(&[t], &[], false);
            assert_eq!(got, one("a", &format!("{field} is empty")));
        }
        let mut t = d("a", "One");
        t.requirements.clear();
        assert_eq!(fails(&[t], &[], false), one("a", "no requirement"));
        let mut t = d("a", "One");
        t.acceptance.clear();
        assert_eq!(fails(&[t], &[], false), one("a", "no acceptance line"));
        let mut t = d("a", "One");
        t.requirements = vec!["".into()];
        assert_eq!(fails(&[t], &[], false), one("a", "a requirement is empty"));
        let mut t = d("a", "One");
        t.acceptance = vec!["".into()];
        assert_eq!(fails(&[t], &[], false), one("a", "an acceptance line is empty"));
        let mut t = d("a", "One");
        t.component = "web".into();
        assert_eq!(fails(&[t], &[], false), one("a", "\"web\" is not a component of this feature"));
        let t = dep(d("a", "One"), &["ghost"]);
        assert_eq!(
            fails(&[t], &[], false),
            one("a", "depends on \"ghost\", which is neither a ticket here nor on the Board")
        );
        assert_eq!(fails(&[d("a", "sort by SIZE!")], &[], false), one("a", "repeats the ticket STORY-3"));
        assert_eq!(
            fails(&[d("a", "Export PDF")], &["export pdf"], false),
            one("a", "repeats \"export pdf\", a ticket of another feature")
        );
        assert_eq!(
            fails(&[d("a", "Scan"), d("b", "scan.")], &[], false),
            one("b", "repeats \"Scan\" in this feature")
        );
    }

    #[test]
    fn an_l_fails_only_the_first_time() {
        let mut t = d("a", "Big");
        t.estimate = Size::L;
        assert_eq!(fails(&[t.clone()], &[], true), one("a", "is L: split it into smaller tickets"));
        assert!(fails(&[t], &[], false).is_empty());
    }

    #[test]
    fn a_cycle_and_a_self_dependency_are_named() {
        let own = dep(d("a", "A"), &["a"]);
        assert_eq!(fails(&[own], &[], false), one("a", "depends on itself through a → a"));
        let ring = vec![dep(d("a", "A"), &["b"]), dep(d("b", "B"), &["a"])];
        assert_eq!(
            fails(&ring, &[], false),
            vec![
                ("a".to_string(), "depends on itself through a → b → a".to_string()),
                ("b".to_string(), "depends on itself through b → a → b".to_string()),
            ]
        );
    }

    #[test]
    fn a_board_id_in_depends_on_resolves_exactly() {
        let ok = dep(d("a", "A"), &["STORY-3"]);
        assert!(fails(&[ok], &[], false).is_empty());
        let wrong = dep(d("a", "A"), &["story-3"]);
        assert_eq!(
            fails(&[wrong], &[], false),
            one("a", "depends on \"story-3\", which is neither a ticket here nor on the Board")
        );
    }

    #[test]
    fn settle_leaves_out_a_dependent_of_a_left_out_ticket() {
        let mut bad = d("a", "Bad");
        bad.context.clear();
        let t = vec![bad, dep(d("b", "B"), &["a"]), dep(d("c", "C"), &["b"]), d("e", "E")];
        let (kept, out) = with_known(&[], |k| settle_tickets(t, k));
        assert_eq!(kept.iter().map(|x| x.key.as_str()).collect::<Vec<_>>(), vec!["e"]);
        let got: Vec<(&str, &str)> = out.iter().map(|l| (l.title.as_str(), l.check.as_str())).collect();
        assert_eq!(
            got,
            vec![
                ("Bad", "context is empty"),
                ("B", "depends on \"a\", which was left out"),
                ("C", "depends on \"b\", which was left out"),
            ]
        );
    }

    #[test]
    fn settle_marks_a_kept_l_large() {
        let mut t = d("a", "Big");
        t.estimate = Size::L;
        let (kept, out) = with_known(&[], |k| settle_tickets(vec![t, d("b", "Small")], k));
        assert!(out.is_empty());
        assert!(kept[0].large);
        assert!(!kept[1].large);
    }

    #[test]
    fn needs_ruling_only_on_a_failure_or_an_objection() {
        let fail = Failure { key: "a".into(), check: "x".into() };
        let op = |v| TicketOpinion { key: "a".into(), verdict: v, reason: "r".into() };
        let calm = TicketChallenge { opinions: vec![op(Verdict::Keep)], missing: Vec::new() };
        assert!(!needs_ruling(&[], None));
        assert!(!needs_ruling(&[], Some(&calm)));
        assert!(needs_ruling(&[fail], Some(&calm)));
        for v in [Verdict::Change, Verdict::Drop] {
            let c = TicketChallenge { opinions: vec![op(v)], missing: Vec::new() };
            assert!(needs_ruling(&[], Some(&c)));
        }
        let m = Missing { title: "t".into(), what: "w".into(), evidence: "e".into() };
        let c = TicketChallenge { opinions: Vec::new(), missing: vec![m] };
        assert!(needs_ruling(&[], Some(&c)));
    }

    #[test]
    fn approval_order_puts_dependencies_first_and_a_cycle_last() {
        let t = vec![
            dep(d("a", "A"), &["c"]),
            d("b", "B"),
            d("c", "C"),
            dep(d("x", "X"), &["y"]),
            dep(d("y", "Y"), &["x"]),
            dep(d("s", "S"), &["s"]),
            dep(d("g", "G"), &["STORY-3", "unknown"]),
        ];
        // a waits for c; the first ready one is taken each time.
        assert_eq!(approval_order(&t), vec![1, 2, 0, 6, 3, 4, 5]);
        assert_eq!(approval_order(&[]), Vec::<usize>::new());
    }
}
