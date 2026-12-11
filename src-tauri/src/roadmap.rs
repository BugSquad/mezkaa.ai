//! Roadmap generation, the pure part: reading an engine's answer (the last
//! fenced `mezkaa-roadmap` block), cleaning its texts, checking its paths
//! against the project's root, and the study's types and readers (the survey
//! and the findings of each lens), and the understanding (what the product
//! is, which the user corrects) with the user's edits and the merge of a new
//! generation's understanding into the old one. An engine's answer is data: nothing here
//! touches the network, an engine or a store, and nothing is stored that was
//! not read and checked here first.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

pub const BLOCK: &str = "mezkaa-roadmap";
pub const TITLE_MAX: usize = 120;
pub const PARA_MAX: usize = 1500;
pub const LIST_MAX: usize = 30;
pub const FINDINGS_PER_LENS: usize = 8;

/// The JSON of the last ```mezkaa-roadmap fenced block of `answer`.
pub fn read_block(answer: &str) -> Result<Value, String> {
    read_fenced(answer, BLOCK)
}

/// The JSON of the last fenced block named `name` in `answer`.
pub fn read_fenced(answer: &str, name: &str) -> Result<Value, String> {
    let open = format!("```{name}");
    let lines: Vec<&str> = answer.lines().collect();
    let Some(start) = lines.iter().rposition(|l| l.trim_end() == open) else {
        return Err(format!("the answer has no {name} block"));
    };
    let Some(len) = lines[start + 1..].iter().position(|l| l.trim_end() == "```") else {
        return Err(format!(
            "the {name} block is not closed (the answer may have been cut off)"
        ));
    };
    let body = lines[start + 1..start + 1 + len].join("\n");
    serde_json::from_str(&body).map_err(|e| format!("the {name} block is not JSON: {e}"))
}

/// Trimmed, control characters removed (`\n` kept), cut to `max` characters.
pub fn clean(text: &str, max: usize) -> String {
    let kept: String = text
        .chars()
        .filter(|c| *c == '\n' || !c.is_control())
        .collect();
    kept.trim().chars().take(max).collect()
}

/// Whether `root` holds anything of the project's own: any entry other than `.git`, `.mezkaa`
/// and the starter files of a new folder (`idea_project::is_starter`). A folder that cannot be
/// read holds none.
pub fn has_code(root: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(root) else { return false };
    rd.filter_map(|e| e.ok()).any(|e| {
        let n = e.file_name().to_string_lossy().into_owned();
        n != ".mezkaa" && !crate::idea_project::is_starter(&n)
    })
}

/// One file of a component's idea brief (`<root>/.mezkaa/idea/*.md`), cleaned.
#[derive(Clone, Debug, PartialEq)]
pub struct IdeaDoc {
    pub component: String,
    pub file: String,
    pub text: String,
}

/// The longest idea file, and the most idea text one component gives, in characters.
const IDEA_FILE_MAX: usize = 40_000;
const IDEA_TOTAL_MAX: usize = 120_000;
/// The idea files Mezkaa writes (spec §8), in the order they are read; the user's own `.md`
/// files follow, and `brainstorm.md`, the longest, comes last so it is the first to be cut.
const IDEA_ORDER: [&str; 5] = ["idea.md", "scope.md", "users-and-flows.md", "stack.md", "open-questions.md"];
const IDEA_LAST: &str = "brainstorm.md";

/// The non-empty `.md` files (regular files, not links) of `<root>/.mezkaa/idea/`, read as they
/// are on disk, each cleaned to 40,000 characters and the component's total cut to 120,000
/// (later files first).
pub fn idea_docs(component: &str, root: &Path) -> Vec<IdeaDoc> {
    let dir = root.join(".mezkaa").join("idea");
    // A link in place of either folder could lead out of the project: read nothing.
    let plain = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
    if !plain(&root.join(".mezkaa")) || !plain(&dir) {
        return Vec::new();
    }
    let Ok(rd) = std::fs::read_dir(&dir) else { return Vec::new() };
    let mut names: Vec<String> = rd
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".md"))
        .collect();
    let rank = |n: &String| match IDEA_ORDER.iter().position(|k| k == n) {
        Some(i) => (0, i, String::new()),
        None if n == IDEA_LAST => (2, 0, String::new()),
        None => (1, 0, n.clone()),
    };
    names.sort_by_key(rank);
    let mut left = IDEA_TOTAL_MAX;
    let mut out = Vec::new();
    for file in names {
        let Ok(raw) = std::fs::read_to_string(dir.join(&file)) else { continue };
        let text = clean(&raw, IDEA_FILE_MAX.min(left));
        if text.is_empty() {
            continue;
        }
        left -= text.chars().count();
        out.push(IdeaDoc { component: component.to_string(), file, text });
    }
    out
}

/// `raw` as a path relative to `root`, when it lies inside `root` and exists.
pub fn inside(root: &Path, raw: &str, exists: &dyn Fn(&Path) -> bool) -> Option<String> {
    let mut p = raw.trim();
    if let Some(i) = p.rfind(':') {
        let suffix = &p[i + 1..];
        let mut parts = suffix.splitn(2, '-');
        let a = parts.next().unwrap_or("");
        let b = parts.next();
        let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
        if digits(a) && b.is_none_or(digits) {
            p = &p[..i];
        }
    }
    if p.is_empty()
        || p.starts_with('/')
        || p.starts_with('~')
        || p.contains('\\')
        || p.chars().any(|c| c.is_control())
    {
        return None;
    }
    let mut segs = Vec::new();
    for s in p.split('/') {
        match s {
            ".." => return None,
            "" | "." => {}
            s => segs.push(s),
        }
    }
    if segs.is_empty() {
        return None;
    }
    // Mezkaa's own folder is not evidence; only the idea files in `.mezkaa/idea/` are, since a
    // project made from an idea has no code and cites them.
    if segs[0].eq_ignore_ascii_case(".mezkaa") && !(segs.len() > 1 && segs[1].eq_ignore_ascii_case("idea")) {
        return None;
    }
    let rel = segs.join("/");
    let full = root.join(&rel);
    if !exists(&full) {
        return None;
    }
    if let (Ok(c), Ok(r)) = (std::fs::canonicalize(&full), std::fs::canonicalize(root)) {
        if !c.starts_with(&r) {
            return None;
        }
    }
    Some(rel)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lens {
    Code,
    UiUx,
    Docs,
    Security,
    Performance,
    Quality,
}

impl Lens {
    pub const ALL: [Lens; 6] = [
        Lens::Code,
        Lens::UiUx,
        Lens::Docs,
        Lens::Security,
        Lens::Performance,
        Lens::Quality,
    ];
    pub fn key(self) -> &'static str {
        match self {
            Lens::Code => "code",
            Lens::UiUx => "ui_ux",
            Lens::Docs => "docs",
            Lens::Security => "security",
            Lens::Performance => "performance",
            Lens::Quality => "quality",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Lens::Code => "Code improvements",
            Lens::UiUx => "UI/UX",
            Lens::Docs => "Documentation",
            Lens::Security => "Security",
            Lens::Performance => "Performance",
            Lens::Quality => "Code quality",
        }
    }
    pub fn prefix(self) -> &'static str {
        match self {
            Lens::Code => "code",
            Lens::UiUx => "ux",
            Lens::Docs => "docs",
            Lens::Security => "sec",
            Lens::Performance => "perf",
            Lens::Quality => "qual",
        }
    }
    pub fn from_key(k: &str) -> Option<Lens> {
        Lens::ALL.into_iter().find(|l| l.key() == k)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Size {
    S,
    M,
    L,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    High,
    Medium,
    Low,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Capability {
    pub name: String,
    pub what: String,
    pub paths: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Unfinished {
    pub what: String,
    pub paths: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Survey {
    pub summary: String,
    pub stack: String,
    pub capabilities: Vec<Capability>,
    pub unfinished: Vec<Unfinished>,
    pub tests: String,
    pub docs: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    pub id: String,
    pub lens: Lens,
    pub component: String,
    pub title: String,
    pub what: String,
    pub why: String,
    pub paths: Vec<String>,
    pub effort: Size,
    pub weight: Level,
}

/// The cleaned text at `at` (a path like `findings[2].title`) of `obj`.
pub(crate) fn text(obj: &Value, key: &str, at: &str, max: usize) -> Result<String, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Err(format!("{at}{key} is missing")),
        Some(Value::String(s)) => Ok(clean(s, max)),
        Some(_) => Err(format!("{at}{key} is not a text")),
    }
}

/// The array at `key` of `obj`, cut to `LIST_MAX`.
pub(crate) fn list<'a>(obj: &'a Value, key: &str, at: &str) -> Result<&'a [Value], String> {
    match obj.get(key) {
        None | Some(Value::Null) => Err(format!("{at}{key} is missing")),
        Some(Value::Array(a)) => Ok(&a[..a.len().min(LIST_MAX)]),
        Some(_) => Err(format!("{at}{key} is not a list")),
    }
}

/// The paths of `obj`, only those that pass `inside`, without repeats.
fn paths(
    obj: &Value,
    at: &str,
    root: &Path,
    exists: &dyn Fn(&Path) -> bool,
) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for (i, p) in list(obj, "paths", at)?.iter().enumerate() {
        let Some(s) = p.as_str() else {
            return Err(format!("{at}paths[{i}] is not a text"));
        };
        if let Some(rel) = inside(root, s, exists) {
            if !out.contains(&rel) {
                out.push(rel);
            }
        }
    }
    Ok(out)
}

/// The survey and how many entries were dropped for having no path left.
pub fn read_survey(
    v: &Value,
    root: &Path,
    exists: &dyn Fn(&Path) -> bool,
) -> Result<(Survey, u32), String> {
    let mut dropped = 0;
    let mut capabilities = Vec::new();
    for (i, c) in list(v, "capabilities", "")?.iter().enumerate() {
        let at = format!("capabilities[{i}].");
        let name = text(c, "name", &at, TITLE_MAX)?;
        let what = text(c, "what", &at, PARA_MAX)?;
        let paths = paths(c, &at, root, exists)?;
        if paths.is_empty() {
            dropped += 1;
        } else {
            capabilities.push(Capability { name, what, paths });
        }
    }
    let mut unfinished = Vec::new();
    for (i, u) in list(v, "unfinished", "")?.iter().enumerate() {
        let at = format!("unfinished[{i}].");
        let what = text(u, "what", &at, PARA_MAX)?;
        let paths = paths(u, &at, root, exists)?;
        if paths.is_empty() {
            dropped += 1;
        } else {
            unfinished.push(Unfinished { what, paths });
        }
    }
    let survey = Survey {
        summary: text(v, "summary", "", PARA_MAX)?,
        stack: text(v, "stack", "", PARA_MAX)?,
        capabilities,
        unfinished,
        tests: text(v, "tests", "", PARA_MAX)?,
        docs: text(v, "docs", "", PARA_MAX)?,
    };
    Ok((survey, dropped))
}

/// Up to `FINDINGS_PER_LENS` findings (the rest ignored), ids left empty, and the dropped count.
pub fn read_findings(
    v: &Value,
    lens: Lens,
    component: &str,
    root: &Path,
    exists: &dyn Fn(&Path) -> bool,
) -> Result<(Vec<Finding>, u32), String> {
    let mut out = Vec::new();
    let mut dropped = 0;
    for (i, f) in list(v, "findings", "")?.iter().enumerate() {
        if out.len() == FINDINGS_PER_LENS {
            break;
        }
        let at = format!("findings[{i}].");
        let title = text(f, "title", &at, TITLE_MAX)?;
        let what = text(f, "what", &at, PARA_MAX)?;
        let why = text(f, "why", &at, PARA_MAX)?;
        let paths = paths(f, &at, root, exists)?;
        let effort = match text(f, "effort", &at, 10)?.as_str() {
            "S" => Size::S,
            "M" => Size::M,
            "L" => Size::L,
            _ => return Err(format!("{at}effort is not S, M or L")),
        };
        let weight = match text(f, "weight", &at, 10)?.as_str() {
            "high" => Level::High,
            "medium" => Level::Medium,
            "low" => Level::Low,
            _ => return Err(format!("{at}weight is not high, medium or low")),
        };
        if paths.is_empty() {
            dropped += 1;
            continue;
        }
        out.push(Finding {
            id: String::new(),
            lens,
            component: component.to_string(),
            title,
            what,
            why,
            paths,
            effort,
            weight,
        });
    }
    Ok((out, dropped))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum LensResult {
    Done { findings: Vec<Finding>, dropped: u32 },
    Failed { reason: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ComponentStudy {
    pub component: String,
    pub root: String,
    pub commit: Option<String>,
    pub survey: Option<Survey>,
    pub survey_dropped: u32,
    pub lenses: BTreeMap<Lens, LensResult>,
}

/// The fixed note of a component with no code yet (its study has no survey run and no lens).
pub const NO_CODE_NOTE: &str = "No code yet: work from the idea brief.";

impl ComponentStudy {
    /// The study of a component with no code: a survey that is only the fixed note, no lens.
    pub fn no_code(component: &str, root: &str, commit: Option<String>) -> ComponentStudy {
        ComponentStudy {
            component: component.to_string(),
            root: root.to_string(),
            commit,
            survey: Some(Survey {
                summary: NO_CODE_NOTE.into(),
                stack: String::new(),
                capabilities: Vec::new(),
                unfinished: Vec::new(),
                tests: String::new(),
                docs: String::new(),
            }),
            survey_dropped: 0,
            lenses: BTreeMap::new(),
        }
    }

    /// Whether this is the study `no_code` makes.
    pub fn is_no_code(&self) -> bool {
        self.survey.as_ref().is_some_and(|s| s.summary == NO_CODE_NOTE)
    }
}

/// Gives every finding its id, `<prefix>-<n>`, counted per lens across the components in order.
pub fn assign_ids(studies: &mut [ComponentStudy]) {
    let mut counts: BTreeMap<Lens, u32> = BTreeMap::new();
    for s in studies.iter_mut() {
        for (lens, r) in s.lenses.iter_mut() {
            if let LensResult::Done { findings, .. } = r {
                for f in findings.iter_mut() {
                    let n = counts.entry(*lens).or_insert(0);
                    *n += 1;
                    f.id = format!("{}-{}", lens.prefix(), n);
                }
            }
        }
    }
}

pub fn all_findings(studies: &[ComponentStudy]) -> Vec<Finding> {
    studies
        .iter()
        .flat_map(|s| s.lenses.values())
        .filter_map(|r| match r {
            LensResult::Done { findings, .. } => Some(findings.iter().cloned()),
            LensResult::Failed { .. } => None,
        })
        .flatten()
        .collect()
}

pub const QUESTIONS_MAX: usize = 6;
const LINE_MAX: usize = TITLE_MAX * 2;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Text {
    pub text: String,
    pub yours: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Line {
    pub id: String,
    pub text: String,
    pub why: String,
    pub basis: String,
    pub yours: bool,
    pub fresh: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Question {
    pub id: String,
    pub text: String,
    pub assumed: String,
    pub answer: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Understanding {
    pub product: Text,
    pub users: Text,
    pub today: Vec<Line>,
    pub missing: Vec<Line>,
    pub limits: Vec<Line>,
    pub questions: Vec<Question>,
    /// Normalised texts of lines the user deleted; a later generation does not bring them back.
    pub removed: Vec<String>,
    pub next_id: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ListKind {
    Today,
    Missing,
    Limits,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum UnderstandingEdit {
    Product { text: String },
    Users { text: String },
    SetLine { list: ListKind, id: String, text: String, why: String },
    AddLine { list: ListKind, text: String, why: String },
    RemoveLine { list: ListKind, id: String },
    Answer { id: String, text: String },
}

/// Lower-cased, punctuation removed, whitespace collapsed.
pub fn norm(text: &str) -> String {
    let spaced: String = text
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    spaced.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The cleaned text at `key` of `obj`, empty when it is missing or null.
pub(crate) fn optional_text(obj: &Value, key: &str, at: &str, max: usize) -> Result<String, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(String::new()),
        _ => text(obj, key, at, max),
    }
}

/// A fresh understanding from a block: ids `u-1`…, nothing `yours`, nothing `fresh`.
pub fn read_understanding(v: &Value) -> Result<Understanding, String> {
    let mut n = 1u32;
    let mut next = || {
        let id = format!("u-{n}");
        n += 1;
        id
    };
    let product = Text { text: text(v, "product", "", PARA_MAX)?, yours: false };
    let users = Text { text: text(v, "users", "", PARA_MAX)?, yours: false };
    let mut lines = Vec::new();
    for key in ["today", "missing", "limits"] {
        let mut out = Vec::new();
        for (i, l) in list(v, key, "")?.iter().enumerate() {
            let at = format!("{key}[{i}].");
            let t = text(l, "text", &at, LINE_MAX)?;
            let why = optional_text(l, "why", &at, PARA_MAX)?;
            let basis = optional_text(l, "basis", &at, PARA_MAX)?;
            let n = norm(&t);
            if n.is_empty() || out.iter().any(|o: &Line| norm(&o.text) == n) {
                continue;
            }
            out.push(Line { id: next(), text: t, why, basis, yours: false, fresh: false });
        }
        lines.push(out);
    }
    let mut questions = Vec::new();
    for (i, q) in list(v, "questions", "")?.iter().enumerate() {
        if questions.len() == QUESTIONS_MAX {
            break;
        }
        let at = format!("questions[{i}].");
        let t = text(q, "text", &at, LINE_MAX)?;
        let assumed = optional_text(q, "assumed", &at, PARA_MAX)?;
        let n = norm(&t);
        if n.is_empty() || questions.iter().any(|o: &Question| norm(&o.text) == n) {
            continue;
        }
        questions.push(Question { id: next(), text: t, assumed, answer: String::new() });
    }
    let limits = lines.pop().unwrap_or_default();
    let missing = lines.pop().unwrap_or_default();
    let today = lines.pop().unwrap_or_default();
    Ok(Understanding {
        product,
        users,
        today,
        missing,
        limits,
        questions,
        removed: Vec::new(),
        next_id: n,
    })
}

fn list_mut(u: &mut Understanding, kind: ListKind) -> &mut Vec<Line> {
    match kind {
        ListKind::Today => &mut u.today,
        ListKind::Missing => &mut u.missing,
        ListKind::Limits => &mut u.limits,
    }
}

const GONE: &str = "That line is gone. Reload the page.";

pub fn apply_edit(u: &mut Understanding, e: UnderstandingEdit) -> Result<(), String> {
    let nonempty = |t: &str, max: usize| {
        let t = clean(t, max);
        if t.is_empty() {
            Err("Say what it is.".to_string())
        } else {
            Ok(t)
        }
    };
    match e {
        UnderstandingEdit::Product { text } => {
            u.product = Text { text: nonempty(&text, PARA_MAX)?, yours: true };
        }
        UnderstandingEdit::Users { text } => {
            u.users = Text { text: nonempty(&text, PARA_MAX)?, yours: true };
        }
        UnderstandingEdit::SetLine { list, id, text, why } => {
            let text = nonempty(&text, LINE_MAX)?;
            let l = list_mut(u, list)
                .iter_mut()
                .find(|l| l.id == id)
                .ok_or(GONE)?;
            let was = norm(&l.text);
            let changed = was != norm(&text);
            l.text = text;
            l.why = clean(&why, PARA_MAX);
            l.yours = true;
            l.fresh = false;
            if changed && !was.is_empty() && !u.removed.contains(&was) {
                u.removed.push(was);
            }
        }
        UnderstandingEdit::AddLine { list, text, why } => {
            let text = nonempty(&text, LINE_MAX)?;
            let id = format!("u-{}", u.next_id);
            u.next_id = u.next_id.saturating_add(1);
            list_mut(u, list).push(Line {
                id,
                text,
                why: clean(&why, PARA_MAX),
                basis: String::new(),
                yours: true,
                fresh: false,
            });
        }
        UnderstandingEdit::RemoveLine { list, id } => {
            let v = list_mut(u, list);
            let i = v.iter().position(|l| l.id == id).ok_or(GONE)?;
            let gone = norm(&v.remove(i).text);
            if !gone.is_empty() && !u.removed.contains(&gone) {
                u.removed.push(gone);
            }
        }
        UnderstandingEdit::Answer { id, text } => {
            let q = u.questions.iter_mut().find(|q| q.id == id).ok_or(GONE)?;
            q.answer = clean(&text, PARA_MAX);
        }
    }
    Ok(())
}

/// The highest `u-<n>` among the ids of lines and questions (0 when none).
fn highest_id(u: &Understanding) -> u32 {
    u.today
        .iter()
        .chain(&u.missing)
        .chain(&u.limits)
        .map(|l| &l.id)
        .chain(u.questions.iter().map(|q| &q.id))
        .filter_map(|id| id.strip_prefix("u-")?.parse::<u32>().ok())
        .max()
        .unwrap_or(0)
}

/// What a new generation's understanding becomes next to the old one (spec §9).
pub fn merge_understanding(old: &Understanding, new: Understanding) -> Understanding {
    let mut counter = old.next_id.max(highest_id(old).saturating_add(1)).max(highest_id(&new).saturating_add(1));
    let mut fresh_id = || {
        let id = format!("u-{counter}");
        counter = counter.saturating_add(1);
        id
    };
    let merge_list = |old_list: &[Line], new_list: Vec<Line>, fresh_id: &mut dyn FnMut() -> String| {
        let mut out: Vec<Line> = old_list
            .iter()
            .filter(|l| l.yours)
            .cloned()
            .map(|mut l| {
                l.fresh = false;
                l
            })
            .collect();
        let mut seen: Vec<String> = out.iter().map(|l| norm(&l.text)).collect();
        for mut l in new_list {
            let n = norm(&l.text);
            if n.is_empty() || seen.contains(&n) || old.removed.contains(&n) {
                continue;
            }
            seen.push(n.clone());
            let same = old_list.iter().find(|o| norm(&o.text) == n);
            l.yours = false;
            l.fresh = same.is_none();
            l.id = match same {
                Some(o) if !out.iter().any(|x| x.id == o.id) => o.id.clone(),
                _ => fresh_id(),
            };
            out.push(l);
        }
        out
    };
    let Understanding { product, users, today, missing, limits, questions, .. } = new;
    let today = merge_list(&old.today, today, &mut fresh_id);
    let missing = merge_list(&old.missing, missing, &mut fresh_id);
    let limits = merge_list(&old.limits, limits, &mut fresh_id);
    let mut qs: Vec<Question> = old.questions.iter().filter(|q| !q.answer.is_empty()).cloned().collect();
    let mut seen: Vec<String> = qs.iter().map(|q| norm(&q.text)).collect();
    let mut open = 0;
    for mut q in questions {
        let n = norm(&q.text);
        if n.is_empty() || seen.contains(&n) {
            continue;
        }
        if open == QUESTIONS_MAX {
            break;
        }
        open += 1;
        seen.push(n);
        q.id = fresh_id();
        q.answer = String::new();
        qs.push(q);
    }
    Understanding {
        product: if old.product.yours { old.product.clone() } else { product },
        users: if old.users.yours { old.users.clone() } else { users },
        today,
        missing,
        limits,
        questions: qs,
        removed: old.removed.clone(),
        next_id: counter,
    }
}

/// The line with this id in any list, for evidence that names it.
pub fn line<'a>(u: &'a Understanding, id: &str) -> Option<&'a Line> {
    u.today
        .iter()
        .chain(&u.missing)
        .chain(&u.limits)
        .find(|l| l.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicU32, Ordering};

    static N: AtomicU32 = AtomicU32::new(0);

    fn tmp() -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "mezkaa-roadmap-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn root_with_file() -> std::path::PathBuf {
        let d = tmp();
        std::fs::create_dir_all(d.join("Sources")).unwrap();
        std::fs::write(d.join("Sources/A.swift"), "x").unwrap();
        d
    }

    #[test]
    fn has_code_ignores_starter_files_git_and_mezkaa() {
        let d = tmp();
        assert!(!has_code(&d.join("missing")));
        assert!(!has_code(&d));
        for n in [".git", ".mezkaa", ".gitignore", "README.md", "LICENSE", ".DS_Store"] {
            std::fs::create_dir_all(d.join(n)).unwrap();
        }
        assert!(!has_code(&d));
        std::fs::write(d.join("main.swift"), "x").unwrap();
        assert!(has_code(&d));
        let _ = std::fs::remove_dir_all(&d);
    }

    fn put_idea(root: &Path, name: &str, text: &str) {
        let dir = root.join(".mezkaa/idea");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(name), text).unwrap();
    }

    #[test]
    fn idea_docs_reads_in_order_and_skips_empty() {
        let d = tmp();
        put_idea(&d, "brainstorm.md", "talk");
        put_idea(&d, "stack.md", "swift");
        put_idea(&d, "idea.md", "pitch");
        put_idea(&d, "zz-mine.md", "mine");
        put_idea(&d, "scope.md", "  \n ");
        put_idea(&d, "notes.txt", "not markdown");
        let docs = idea_docs("app", &d);
        let files: Vec<&str> = docs.iter().map(|x| x.file.as_str()).collect();
        assert_eq!(files, ["idea.md", "stack.md", "zz-mine.md", "brainstorm.md"]);
        assert_eq!(docs[0], IdeaDoc { component: "app".into(), file: "idea.md".into(), text: "pitch".into() });
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn idea_docs_cut_each_file_and_the_total_with_brainstorm_first_to_go() {
        let d = tmp();
        put_idea(&d, "idea.md", &"a".repeat(50_000));
        put_idea(&d, "scope.md", &"b".repeat(40_000));
        put_idea(&d, "stack.md", &"c".repeat(40_000));
        put_idea(&d, "brainstorm.md", &"d".repeat(40_000));
        let docs = idea_docs("app", &d);
        assert_eq!(docs[0].text.chars().count(), 40_000);
        let total: usize = docs.iter().map(|x| x.text.chars().count()).sum();
        assert_eq!(total, 120_000);
        assert_eq!(docs.len(), 3);
        assert!(docs.iter().all(|x| x.file != "brainstorm.md"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn idea_docs_ignores_a_symlinked_idea_folder() {
        let d = tmp();
        let outside = tmp();
        std::fs::write(outside.join("idea.md"), "secret").unwrap();
        std::fs::create_dir_all(d.join(".mezkaa")).unwrap();
        std::os::unix::fs::symlink(&outside, d.join(".mezkaa/idea")).unwrap();
        assert!(idea_docs("app", &d).is_empty());
        let e = tmp();
        std::fs::create_dir_all(outside.join("idea")).unwrap();
        std::fs::write(outside.join("idea/idea.md"), "secret").unwrap();
        std::os::unix::fs::symlink(&outside, e.join(".mezkaa")).unwrap();
        assert!(idea_docs("app", &e).is_empty());
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&e);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn empty_idea_files_count_as_none() {
        let d = tmp();
        assert!(idea_docs("app", &d).is_empty());
        put_idea(&d, "idea.md", "");
        put_idea(&d, "brainstorm.md", "\n\n");
        assert!(idea_docs("app", &d).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    fn on_disk(p: &Path) -> bool {
        p.exists()
    }

    #[test]
    fn read_block_takes_the_last_block_and_ignores_prose() {
        let a = "text\n```mezkaa-roadmap\n{\"a\":1}\n```\nmore\n```mezkaa-roadmap\n{\"a\":2}\n```\nbye";
        assert_eq!(read_block(a).unwrap()["a"], 2);
    }

    #[test]
    fn read_block_says_what_is_wrong() {
        assert_eq!(
            read_block("no block").unwrap_err(),
            "the answer has no mezkaa-roadmap block"
        );
        assert!(read_block("```mezkaa-roadmap\n{\"a\":")
            .unwrap_err()
            .starts_with("the mezkaa-roadmap block is not closed"));
        assert!(read_block("```mezkaa-roadmap\n{a}\n```")
            .unwrap_err()
            .starts_with("the mezkaa-roadmap block is not JSON"));
    }

    #[test]
    fn clean_trims_caps_and_drops_control_characters() {
        assert_eq!(clean("  a\u{7}b\u{0}\n c  ", 100), "ab\n c");
        assert_eq!(clean("éééé", 2), "éé");
    }

    #[test]
    fn inside_keeps_only_paths_in_the_root_that_exist() {
        let root = root_with_file();
        for ok in ["Sources/A.swift", "Sources/A.swift:12", "Sources/A.swift:3-9"] {
            assert_eq!(
                inside(&root, ok, &on_disk),
                Some("Sources/A.swift".to_string()),
                "{ok}"
            );
        }
        for bad in [
            "../x",
            "/etc/passwd",
            "~/.ssh/id_rsa",
            "Sources\\A.swift",
            "",
            "Sources/Missing.swift",
        ] {
            assert_eq!(inside(&root, bad, &on_disk), None, "{bad}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn inside_refuses_mezkaa_paths() {
        let root = tmp();
        for d in [".mezkaa/roadmap", ".mezkaa/stories", "src", ".mezkaa/idea"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for f in [
            ".mezkaa/roadmap/roadmap.json",
            ".mezkaa/stories/a.md",
            "src/.mezkaa_notes.md",
            ".mezkaa/idea/brief.md",
        ] {
            std::fs::write(root.join(f), "x").unwrap();
        }
        for bad in [".mezkaa/roadmap/roadmap.json", "./.mezkaa/stories/a.md", ".mezkaa"] {
            assert_eq!(inside(&root, bad, &on_disk), None, "{bad}");
        }
        assert_eq!(
            inside(&root, "src/.mezkaa_notes.md", &on_disk),
            Some("src/.mezkaa_notes.md".to_string())
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn inside_refuses_mezkaa_paths_in_any_case() {
        // Refused before `exists` matters, whatever the volume's case rules.
        let always = |_: &Path| true;
        let root = tmp();
        for bad in [".MEZKAA/roadmap/roadmap.json", ".Mezkaa/stories/a.md", ".MEZKAA"] {
            assert_eq!(inside(&root, bad, &always), None, "{bad}");
        }
        std::fs::create_dir_all(root.join(".mezkaa/Idea")).unwrap();
        std::fs::write(root.join(".mezkaa/Idea/brief.md"), "x").unwrap();
        assert_eq!(
            inside(&root, ".mezkaa/Idea/brief.md", &on_disk),
            Some(".mezkaa/Idea/brief.md".to_string())
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn inside_allows_idea_files() {
        let root = tmp();
        std::fs::create_dir_all(root.join(".mezkaa/idea")).unwrap();
        std::fs::write(root.join(".mezkaa/idea/brief.md"), "x").unwrap();
        assert_eq!(
            inside(&root, ".mezkaa/idea/brief.md", &on_disk),
            Some(".mezkaa/idea/brief.md".to_string())
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn inside_refuses_a_symlink_that_leaves_the_root() {
        let root = tmp();
        let other = tmp();
        std::fs::write(other.join("f"), "x").unwrap();
        std::os::unix::fs::symlink(&other, root.join("out")).unwrap();
        assert_eq!(inside(&root, "out/f", &on_disk), None);
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&other);
    }

    fn finding(title: &str, path: &str) -> serde_json::Value {
        json!({"title": title, "what": "w", "why": "y", "paths": [path], "effort": "S", "weight": "high"})
    }

    #[test]
    fn read_findings_drops_what_has_no_file_and_counts_it() {
        let root = root_with_file();
        let v = json!({"findings": [
            finding("a", "Sources/A.swift"),
            finding("b", "Sources/Missing.swift"),
            finding("c", "Sources/A.swift:4"),
        ]});
        let (f, dropped) = read_findings(&v, Lens::Code, "app", &root, &on_disk).unwrap();
        assert_eq!(f.len(), 2);
        assert_eq!(dropped, 1);
        assert_eq!(f[0].paths, vec!["Sources/A.swift"]);
        assert_eq!(f[0].component, "app");
        assert_eq!(f[0].lens, Lens::Code);
        assert_eq!(f[0].effort, Size::S);
        assert_eq!(f[0].weight, Level::High);
        assert_eq!(f[0].id, "");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn read_findings_keeps_eight() {
        let root = root_with_file();
        let list: Vec<_> = (0..12).map(|i| finding(&format!("t{i}"), "Sources/A.swift")).collect();
        let v = json!({ "findings": list });
        let (f, _) = read_findings(&v, Lens::Docs, "app", &root, &on_disk).unwrap();
        assert_eq!(f.len(), 8);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn read_findings_names_the_bad_key() {
        let root = root_with_file();
        let mut bad = finding("a", "Sources/A.swift");
        bad["title"] = json!(5);
        let v = json!({"findings": [bad]});
        assert_eq!(
            read_findings(&v, Lens::Code, "app", &root, &on_disk).unwrap_err(),
            "findings[0].title is not a text"
        );
        let v = json!({"findings": [finding("a", "Sources/A.swift"), {"what": "w"}]});
        assert_eq!(
            read_findings(&v, Lens::Code, "app", &root, &on_disk).unwrap_err(),
            "findings[1].title is missing"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn read_survey_reads_every_part_and_caps_lists() {
        let root = root_with_file();
        let caps: Vec<_> = (0..40)
            .map(|i| json!({"name": format!("c{i}"), "what": "w", "paths": ["Sources/A.swift"]}))
            .collect();
        let v = json!({
            "summary": "s", "stack": "swift",
            "capabilities": caps,
            "unfinished": [
                {"what": "todo", "paths": ["Sources/A.swift"]},
                {"what": "ghost", "paths": ["Nope.swift"]}
            ],
            "tests": "t", "docs": "d", "extra": 1
        });
        let (s, dropped) = read_survey(&v, &root, &on_disk).unwrap();
        assert_eq!(s.summary, "s");
        assert_eq!(s.stack, "swift");
        assert_eq!(s.capabilities.len(), 30);
        assert_eq!(s.unfinished.len(), 1);
        assert_eq!(s.tests, "t");
        assert_eq!(s.docs, "d");
        assert_eq!(dropped, 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn fnd(lens: Lens) -> Finding {
        Finding {
            id: String::new(),
            lens,
            component: "c".into(),
            title: "t".into(),
            what: "w".into(),
            why: "y".into(),
            paths: vec!["a".into()],
            effort: Size::M,
            weight: Level::Low,
        }
    }

    fn study(name: &str, findings: Vec<Finding>) -> ComponentStudy {
        let mut lenses = BTreeMap::new();
        lenses.insert(Lens::Security, LensResult::Done { findings, dropped: 0 });
        ComponentStudy {
            component: name.into(),
            root: "/r".into(),
            commit: None,
            survey: None,
            survey_dropped: 0,
            lenses,
        }
    }

    #[test]
    fn assign_ids_counts_per_lens_across_components() {
        let mut s = vec![
            study("a", vec![fnd(Lens::Security), fnd(Lens::Security)]),
            study("b", vec![fnd(Lens::Security)]),
        ];
        assign_ids(&mut s);
        let ids: Vec<_> = all_findings(&s).into_iter().map(|f| f.id).collect();
        assert_eq!(ids, vec!["sec-1", "sec-2", "sec-3"]);
    }

    #[test]
    fn enums_serialise_as_the_brief_says() {
        assert_eq!(serde_json::to_string(&Size::L).unwrap(), "\"L\"");
        assert_eq!(serde_json::to_string(&Lens::UiUx).unwrap(), "\"ui_ux\"");
        let r = LensResult::Failed { reason: "x".into() };
        assert_eq!(serde_json::to_value(&r).unwrap()["state"], "failed");
        assert_eq!(Lens::from_key("ui_ux"), Some(Lens::UiUx));
        assert_eq!(Lens::UiUx.prefix(), "ux");
    }

    fn ln(id: &str, t: &str, yours: bool) -> Line {
        Line { id: id.into(), text: t.into(), why: String::new(), basis: String::new(), yours, fresh: false }
    }

    fn qn(id: &str, t: &str, answer: &str) -> Question {
        Question { id: id.into(), text: t.into(), assumed: "a".into(), answer: answer.into() }
    }

    #[test]
    fn read_understanding_gives_ids_and_cuts_questions() {
        let qs: Vec<_> = (0..8).map(|i| json!({"text": format!("q{i}"), "assumed": "a"})).collect();
        let v = json!({
            "product": "P", "users": "U",
            "today": [{"text": "t1"}],
            "missing": [{"text": "m1", "why": "w", "basis": "b"}],
            "limits": [{"text": "l1"}],
            "questions": qs
        });
        let u = read_understanding(&v).unwrap();
        assert_eq!(u.questions.len(), 6);
        assert_eq!(u.today[0].id, "u-1");
        assert_eq!(u.missing[0].id, "u-2");
        assert_eq!((u.missing[0].why.as_str(), u.missing[0].basis.as_str()), ("w", "b"));
        assert_eq!(u.limits[0].id, "u-3");
        assert_eq!(u.questions[0].id, "u-4");
        assert_eq!(u.questions[5].id, "u-9");
        assert_eq!(u.next_id, 10);
        assert!(!u.product.yours && !u.users.yours);
        assert!(u.today.iter().chain(&u.missing).all(|l| !l.yours && !l.fresh));
        assert_eq!(u.today[0].why, "");
        assert_eq!(
            read_understanding(&json!({"product": 5})).unwrap_err(),
            "product is not a text"
        );
    }

    #[test]
    fn an_edit_marks_the_line_as_the_users() {
        let mut u = Understanding { next_id: 5, ..Default::default() };
        u.today.push(ln("u-1", "old", false));
        apply_edit(
            &mut u,
            UnderstandingEdit::SetLine { list: ListKind::Today, id: "u-1".into(), text: "new".into(), why: "y".into() },
        )
        .unwrap();
        assert!(u.today[0].yours);
        assert_eq!((u.today[0].text.as_str(), u.today[0].why.as_str()), ("new", "y"));
        assert_eq!(
            apply_edit(&mut u, UnderstandingEdit::Product { text: String::new() }),
            Err("Say what it is.".to_string())
        );
        apply_edit(&mut u, UnderstandingEdit::Users { text: "me".into() }).unwrap();
        assert!(u.users.yours);
        apply_edit(&mut u, UnderstandingEdit::AddLine { list: ListKind::Limits, text: "x".into(), why: String::new() }).unwrap();
        assert_eq!((u.limits[0].id.as_str(), u.next_id, u.limits[0].yours), ("u-5", 6, true));
        assert_eq!(
            apply_edit(&mut u, UnderstandingEdit::RemoveLine { list: ListKind::Today, id: "zz".into() }),
            Err("That line is gone. Reload the page.".to_string())
        );
        assert_eq!(
            apply_edit(&mut u, UnderstandingEdit::Answer { id: "zz".into(), text: "a".into() }),
            Err("That line is gone. Reload the page.".to_string())
        );
    }

    #[test]
    fn an_answer_is_set_and_cleared() {
        let mut u = Understanding::default();
        u.questions.push(qn("u-1", "q?", ""));
        apply_edit(&mut u, UnderstandingEdit::Answer { id: "u-1".into(), text: " yes ".into() }).unwrap();
        assert_eq!(u.questions[0].answer, "yes");
        apply_edit(&mut u, UnderstandingEdit::Answer { id: "u-1".into(), text: String::new() }).unwrap();
        assert_eq!(u.questions[0].answer, "");
    }

    #[test]
    fn a_removed_line_is_remembered() {
        let mut u = Understanding::default();
        u.missing.push(ln("u-1", "No Dupes, here!", false));
        apply_edit(&mut u, UnderstandingEdit::RemoveLine { list: ListKind::Missing, id: "u-1".into() }).unwrap();
        assert!(u.missing.is_empty());
        assert_eq!(u.removed, vec!["no dupes here"]);
        assert_eq!(norm("  Été—ok\n 2x "), "été ok 2x");
    }

    fn old_and_new() -> (Understanding, Understanding) {
        let mut old = Understanding { next_id: 5, ..Default::default() };
        old.product = Text { text: "P1".into(), yours: true };
        old.users = Text { text: "U1".into(), yours: false };
        old.missing = vec![ln("m1", "No duplicates finder", true), ln("m2", "Old AI line", false)];
        old.questions = vec![qn("q1", "Is it paid?", "yes"), qn("q2", "Unanswered?", "")];
        let mut new = Understanding { next_id: 4, ..Default::default() };
        new.product = Text { text: "P2".into(), yours: false };
        new.users = Text { text: "U2".into(), yours: false };
        new.missing = vec![ln("u-1", "no duplicates finder!", false), ln("u-2", "Old AI line", false), ln("u-3", "Brand new", false)];
        new.questions = vec![qn("u-4", "is it paid", ""), qn("u-5", "Another?", "")];
        (old, new)
    }

    #[test]
    fn merge_keeps_the_users_lines_and_answers() {
        let (old, new) = old_and_new();
        let m = merge_understanding(&old, new);
        assert_eq!(m.product.text, "P1");
        assert_eq!(m.users.text, "U2");
        let texts: Vec<_> = m.missing.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, vec!["No duplicates finder", "Old AI line", "Brand new"]);
        assert_eq!(m.missing.iter().map(|l| l.fresh).collect::<Vec<_>>(), vec![false, false, true]);
        assert_eq!(m.missing[1].id, "m2");
        assert!(m.missing[0].yours && !m.missing[1].yours);
        assert_eq!(m.questions.len(), 2);
        assert_eq!((m.questions[0].id.as_str(), m.questions[0].answer.as_str()), ("q1", "yes"));
        assert_eq!(m.questions[1].text, "Another?");
        // ids never repeat; next_id only grows
        assert_eq!(m.missing[2].id, "u-6");
        assert_eq!(m.questions[1].id, "u-7");
        assert_eq!(m.next_id, 8);
    }

    /// An id at the top of `u32` (an engine's or a hand-edited file's) does not overflow.
    #[test]
    fn merge_with_the_highest_id_at_u32_max_does_not_overflow() {
        let mut old = Understanding::default();
        old.missing = vec![ln(&format!("u-{}", u32::MAX), "Kept", false)];
        let mut new = Understanding::default();
        new.missing = vec![ln("u-1", "One", false), ln("u-2", "Two", false)];
        new.questions = vec![qn(&format!("u-{}", u32::MAX), "Asked?", "")];
        let m = merge_understanding(&old, new);
        assert_eq!(m.missing.len(), 2);
        assert_eq!(m.next_id, u32::MAX);
    }

    #[test]
    fn merge_does_not_bring_back_a_removed_line() {
        let (mut old, new) = old_and_new();
        old.removed.push(norm("Brand new"));
        let m = merge_understanding(&old, new);
        let texts: Vec<_> = m.missing.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, vec!["No duplicates finder", "Old AI line"]);
        assert_eq!(m.removed, old.removed);
    }

    #[test]
    fn merge_with_an_empty_new_keeps_the_users_part() {
        let (old, _) = old_and_new();
        let m = merge_understanding(&old, Understanding::default());
        assert_eq!(m.missing.len(), 1);
        assert_eq!(m.missing[0].text, "No duplicates finder");
        assert!(m.today.is_empty() && m.limits.is_empty());
        assert_eq!(m.questions.len(), 1);
        assert_eq!(m.users.text, "");
        assert_eq!(m.next_id, 5);
        assert_eq!(line(&m, "m1").map(|l| l.text.as_str()), Some("No duplicates finder"));
        assert!(line(&m, "zz").is_none());
    }

    #[test]
    fn an_edited_lines_old_text_does_not_come_back() {
        let mut old = Understanding { next_id: 2, ..Default::default() };
        old.today = vec![ln("u-1", "Scans a folder", false)];
        apply_edit(
            &mut old,
            UnderstandingEdit::SetLine {
                list: ListKind::Today,
                id: "u-1".into(),
                text: "Scans a volume or a folder".into(),
                why: String::new(),
            },
        )
        .unwrap();
        assert_eq!(old.removed, vec!["scans a folder"]);
        // the same text again, or a punctuation-only change, adds nothing
        apply_edit(
            &mut old,
            UnderstandingEdit::SetLine {
                list: ListKind::Today,
                id: "u-1".into(),
                text: "Scans a volume or a folder!".into(),
                why: "w".into(),
            },
        )
        .unwrap();
        assert_eq!(old.removed, vec!["scans a folder"]);
        let mut new = Understanding { next_id: 3, ..Default::default() };
        new.today = vec![ln("u-1", "Scans a folder", false), ln("u-2", "Shows a tree", false)];
        let m = merge_understanding(&old, new);
        let texts: Vec<_> = m.today.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, vec!["Scans a volume or a folder!", "Shows a tree"]);
    }

    #[test]
    fn two_new_lines_that_say_the_same_are_one() {
        let old = Understanding { next_id: 1, ..Default::default() };
        let mut new = Understanding { next_id: 4, ..Default::default() };
        new.missing = vec![ln("u-1", "Foo", false), ln("u-2", "foo!", false)];
        new.questions = vec![qn("u-3", "Why?", ""), qn("u-4", "why", "")];
        let m = merge_understanding(&old, new);
        assert_eq!(m.missing.len(), 1);
        assert_eq!(m.missing[0].text, "Foo");
        assert_eq!(m.questions.len(), 1);
        let v = json!({
            "product": "P", "users": "U",
            "today": [{"text": "Foo"}, {"text": "foo!"}, {"text": "Bar"}],
            "missing": [], "limits": [],
            "questions": [{"text": "Why?"}, {"text": "why"}, {"text": "Who?"}]
        });
        let u = read_understanding(&v).unwrap();
        assert_eq!(u.today.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), vec!["Foo", "Bar"]);
        assert_eq!(u.questions.iter().map(|q| q.text.as_str()).collect::<Vec<_>>(), vec!["Why?", "Who?"]);
        assert_eq!(u.next_id, 5);
    }

    #[test]
    fn a_line_with_no_letters_is_skipped_and_never_suppresses_others() {
        let v = json!({
            "product": "P", "users": "U",
            "today": [{"text": "???"}, {"text": "Real"}],
            "missing": [], "limits": [],
            "questions": [{"text": "..."}]
        });
        let u = read_understanding(&v).unwrap();
        assert_eq!(u.today.len(), 1);
        assert!(u.questions.is_empty());
        // merge skips an empty-norm new line, and an empty entry in `removed` suppresses nothing
        let mut old = Understanding { next_id: 1, ..Default::default() };
        old.removed = vec![String::new()];
        let mut new = Understanding { next_id: 5, ..Default::default() };
        new.today = vec![ln("u-1", "!!!", false), ln("u-2", "Real", false)];
        new.questions = vec![qn("u-3", "?", "")];
        let m = merge_understanding(&old, new);
        assert_eq!(m.today.len(), 1);
        assert!(m.questions.is_empty());
        // removing or editing to a line with no letters never records an empty norm
        let mut u = Understanding { next_id: 3, ..Default::default() };
        u.today = vec![ln("u-1", "???", false), ln("u-2", "Real", false)];
        apply_edit(&mut u, UnderstandingEdit::RemoveLine { list: ListKind::Today, id: "u-1".into() }).unwrap();
        apply_edit(
            &mut u,
            UnderstandingEdit::SetLine { list: ListKind::Today, id: "u-2".into(), text: "???".into(), why: String::new() },
        )
        .unwrap();
        assert_eq!(u.removed, vec!["real"]);
    }

    #[test]
    fn a_merge_keeps_every_answer_and_at_most_six_open_questions() {
        let mut old = Understanding { next_id: 7, ..Default::default() };
        old.questions = (1..=6).map(|i| qn(&format!("u-{i}"), &format!("old {i}"), "yes")).collect();
        let mut new = Understanding { next_id: 7, ..Default::default() };
        new.questions = (1..=6).map(|i| qn(&format!("u-{i}"), &format!("new {i}"), "")).collect();
        let m = merge_understanding(&old, new);
        assert_eq!(m.questions.len(), 12);
        assert_eq!(m.questions.iter().filter(|q| !q.answer.is_empty()).count(), 6);
        let old = Understanding { next_id: 1, ..Default::default() };
        let mut new = Understanding { next_id: 10, ..Default::default() };
        new.questions = (1..=9).map(|i| qn(&format!("u-{i}"), &format!("new {i}"), "")).collect();
        let m = merge_understanding(&old, new);
        assert_eq!(m.questions.len(), 6);
        assert_eq!(m.questions[5].text, "new 6");
    }

    #[test]
    fn a_removed_line_in_today_or_limits_is_not_brought_back() {
        let mut old = Understanding { next_id: 3, ..Default::default() };
        old.today = vec![ln("u-1", "Scans", false)];
        old.limits = vec![ln("u-2", "Mac only", false)];
        apply_edit(&mut old, UnderstandingEdit::RemoveLine { list: ListKind::Today, id: "u-1".into() }).unwrap();
        apply_edit(&mut old, UnderstandingEdit::RemoveLine { list: ListKind::Limits, id: "u-2".into() }).unwrap();
        let mut new = Understanding { next_id: 4, ..Default::default() };
        new.today = vec![ln("u-1", "scans.", false), ln("u-2", "Other", false)];
        new.limits = vec![ln("u-3", "Mac only!", false)];
        let m = merge_understanding(&old, new);
        assert_eq!(m.today.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), vec!["Other"]);
        assert!(m.limits.is_empty());
    }

    #[test]
    fn merge_ids_stay_different_when_next_id_is_too_low() {
        let mut old = Understanding { next_id: 1, ..Default::default() };
        old.missing = vec![ln("u-5", "Mine", true), ln("u-6", "AI", false)];
        old.questions = vec![qn("u-7", "Q?", "a")];
        let mut new = Understanding { next_id: 3, ..Default::default() };
        new.missing = vec![ln("u-1", "Fresh", false), ln("u-9", "AI", false)];
        new.questions = vec![qn("u-2", "Other?", "")];
        let m = merge_understanding(&old, new);
        let mut ids: Vec<String> = m
            .missing
            .iter()
            .map(|l| l.id.clone())
            .chain(m.questions.iter().map(|q| q.id.clone()))
            .collect();
        let n = ids.len();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), n, "{ids:?}");
        assert!(ids.iter().all(|id| id != "u-1" && id != "u-2" && id != "u-3"));
        assert!(m.next_id > 9);
    }
}
