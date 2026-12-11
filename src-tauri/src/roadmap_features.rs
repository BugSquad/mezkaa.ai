//! Roadmap generation, stage 3 (the features), the pure part: reading the
//! Bahes's draft, the checks in code that make a feature trustworthy
//! (its evidence exists, it repeats no ticket or feature, every finding is used
//! or explained), reading Naqed's challenge and Bahes's ruling,
//! and settling the ruling into the roadmap's features. An engine's answer is
//! data: nothing here touches an engine, a store, git or the network. What
//! exists on disk and which feature slugs are taken come in as closures
//! (`Known::exists`, `Known::slug_taken`). It also holds the stored roadmap and what the
//! user does to it: keep, drop, edit, add by hand, turn an unused finding into a feature,
//! and `take`, which puts a new generation in without touching the user's decisions.

use crate::roadmap::{
    clean, inside, list, norm, optional_text, text, Finding, Lens, Level, Size, Understanding,
    LIST_MAX, PARA_MAX, TITLE_MAX,
};
use crate::roadmap_tickets::TicketDraft;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};

pub const FEATURES_MAX: usize = 30;
pub const FEATURE_TITLE_MAX: usize = 80;
pub const LEFT_OUT_MAX: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Feature,
    Code,
    UiUx,
    Docs,
    Security,
    Performance,
    Quality,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Must,
    Should,
    Could,
}

/// In order: `Now` is earlier than `Next`, `Next` than `Later`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Horizon {
    Now,
    Next,
    Later,
}

impl Horizon {
    fn word(self) -> &'static str {
        match self {
            Horizon::Now => "now",
            Horizon::Next => "next",
            Horizon::Later => "later",
        }
    }
}

/// One piece of evidence, stored in words so it can be shown without the study.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Evidence {
    Path { component: String, path: String },
    Finding { id: String, lens: Lens, title: String },
    Ticket { id: String, title: String },
    Understanding { id: String, text: String },
    Direction,
    /// A point of the rival research, with its rival's name and link.
    Rival { id: String, rival: String, url: String, kind: crate::roadmap_research::PointType, text: String, source: String },
    User,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DraftFeature {
    pub key: String,
    pub title: String,
    pub kind: Kind,
    pub what: String,
    pub why: String,
    pub evidence: Vec<Evidence>,
    /// The evidence entries that did not resolve, as the engine wrote them.
    pub unresolved: Vec<String>,
    pub builds_on: Vec<String>,
    pub priority: Priority,
    pub size: Size,
    pub impact: Level,
    pub horizon: Horizon,
    pub components: Vec<String>,
    pub depends_on: Vec<String>,
    pub related_tickets: Vec<String>,
}

/// A rival point nobody used, kept in words so it shows without the research.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UnusedPoint {
    pub id: String,
    /// The rival's name.
    pub rival: String,
    #[serde(rename = "type")]
    pub kind: crate::roadmap_research::PointType,
    pub text: String,
    pub source: String,
    pub reason: String,
}

/// A finding nobody used, kept whole so it can become a feature later.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Unused {
    pub finding: Finding,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Draft {
    pub features: Vec<DraftFeature>,
    /// (finding id, reason)
    pub unused: Vec<(String, String)>,
    /// (rival point id, reason)
    #[serde(default)]
    pub unused_points: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Comp {
    pub name: String,
    pub root: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Ticket {
    pub id: String,
    pub title: String,
    pub state: String,
    pub feature: String,
    pub component: String,
}

/// Everything a check needs.
pub struct Known<'a> {
    pub components: &'a [Comp],
    pub findings: &'a [Finding],
    pub tickets: &'a [Ticket],
    pub understanding: &'a Understanding,
    pub has_direction: bool,
    /// The rival research's points and rivals, empty when it was not run.
    pub points: &'a [crate::roadmap_research::Point],
    pub rivals: &'a [crate::roadmap_research::Rival],
    /// The ids of the `has`/`asked` points the draft's prompt showed (`roadmap_prompt::points_shown`);
    /// only these must be used or explained. Empty when the research is off.
    pub points_shown: &'a [String],
    /// Kept, edited, hand-added: they stay as they are.
    pub on_roadmap: &'a [Feature],
    pub dropped: &'a [Feature],
    pub exists: &'a dyn Fn(&Path) -> bool,
    pub slug_taken: &'a dyn Fn(&Path, &str) -> bool,
}

/// A broken rule of spec §7.2; `key` is "" for a failure of the whole draft.
#[derive(Clone, Debug, PartialEq)]
pub struct Failure {
    pub key: String,
    pub check: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Keep,
    Change,
    Drop,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Opinion {
    pub key: String,
    pub verdict: Verdict,
    pub reason: String,
    /// Only paths that exist in one of the components.
    pub exists_at: Vec<String>,
    pub duplicates: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Missing {
    pub title: String,
    pub what: String,
    pub evidence: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Challenge {
    pub opinions: Vec<Opinion>,
    pub left_out: Vec<Missing>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    pub key: String,
    pub accepted: bool,
    pub reason: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectionKind {
    Drop,
    ExistsAt,
    Duplicates,
}

/// An objection of Naqed's that Bahes rejected: "Naqed disagrees".
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Objection {
    pub kind: ObjectionKind,
    pub munazir: String,
    pub paths: Vec<String>,
    pub other: String,
    pub answer: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Undecided,
    Kept,
    Dropped,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Feature {
    pub id: String,
    pub title: String,
    pub kind: Kind,
    pub what: String,
    pub why: String,
    pub evidence: Vec<Evidence>,
    pub builds_on: Vec<String>,
    pub priority: Priority,
    pub size: Size,
    pub impact: Level,
    pub horizon: Horizon,
    pub components: Vec<String>,
    /// Feature ids.
    pub depends_on: Vec<String>,
    pub related_tickets: Vec<String>,
    pub decision: Decision,
    /// The names of the fields the user edited.
    pub yours: Vec<String>,
    pub by_user: bool,
    pub fresh: bool,
    pub objections: Vec<Objection>,
    pub exists_warning: bool,
    /// The ticket drafts written for this feature (plan B).
    #[serde(default)]
    pub tickets: Vec<TicketDraft>,
    #[serde(default)]
    pub tickets_left_out: Vec<LeftOut>,
    /// The user's note to the writer of the last "Write again".
    #[serde(default)]
    pub tickets_note: String,
    /// Why the last writing left this feature without drafts; "" otherwise.
    #[serde(default)]
    pub tickets_failed: String,
    /// Munazir's run on these drafts did not finish.
    #[serde(default)]
    pub tickets_unchallenged: bool,
    /// The tickets approval wrote, in the order written.
    #[serde(default)]
    pub placed: Vec<Placed>,
}

/// A ticket approval wrote onto the Board.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Placed {
    pub key: String,
    pub id: String,
    pub component: String,
    pub title: String,
}

pub const ON_BOARD: &str = "This feature is on the Board. Change its tickets there.";

/// The feature has tickets on the Board.
pub fn on_board(f: &Feature) -> bool {
    !f.placed.is_empty()
}

/// The Roadmap screen's columns (`boardColumns` of `src/roadmap/roadmap.ts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Column {
    Proposed,
    Kept,
    Written,
    OnBoard,
    Dropped,
}

/// The columns a feature shows in, in the order `OnBoard`, then one of the rest: `OnBoard` when
/// it has tickets on the Board (whatever the decision); then `Dropped` if dropped, else
/// `Proposed` if not kept, else `Written` when an unplaced draft exists, else `Kept` when it is
/// not on the Board either.
pub fn columns(f: &Feature) -> Vec<Column> {
    let mut out = Vec::new();
    let board = on_board(f);
    if board {
        out.push(Column::OnBoard);
    }
    match f.decision {
        Decision::Dropped => out.push(Column::Dropped),
        Decision::Undecided => out.push(Column::Proposed),
        Decision::Kept => {
            if f.tickets.iter().any(|t| !f.placed.iter().any(|p| p.key == t.key)) {
                out.push(Column::Written);
            } else if !board {
                out.push(Column::Kept);
            }
        }
    }
    out
}

/// The distinct rival names of a feature's evidence, case ignored, in order (`rivalChip`).
pub fn rival_names(f: &Feature) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for e in &f.evidence {
        if let Evidence::Rival { rival, .. } = e {
            if !names.iter().any(|n| n.to_lowercase() == rival.to_lowercase()) {
                names.push(rival.clone());
            }
        }
    }
    names
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LeftOut {
    pub title: String,
    pub check: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Settled {
    pub features: Vec<Feature>,
    pub left_out: Vec<LeftOut>,
    pub unused: Vec<Unused>,
    #[serde(default)]
    pub unused_points: Vec<UnusedPoint>,
}

/// The array at `key` of `obj`, cut to `max` entries (`list` cuts to `LIST_MAX`); a missing
/// or null one is empty.
pub(crate) fn long_list<'a>(obj: &'a Value, key: &str, at: &str, max: usize) -> Result<&'a [Value], String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(&[]),
        Some(Value::Array(a)) => Ok(a.get(..a.len().min(max)).unwrap_or_default()),
        Some(_) => Err(format!("{at}{key} is not a list")),
    }
}

/// `list` for a list that may be left out when it is empty.
pub(crate) fn optional_list<'a>(obj: &'a Value, key: &str, at: &str) -> Result<&'a [Value], String> {
    long_list(obj, key, at, LIST_MAX)
}

/// The cleaned texts of the list at `key` of `obj`, which is required.
pub(crate) fn texts(obj: &Value, key: &str, at: &str, max: usize) -> Result<Vec<String>, String> {
    list(obj, key, at)?;
    optional_texts(obj, key, at, max)
}

/// The cleaned texts of the list at `key` of `obj`; a missing or null one is empty.
pub(crate) fn optional_texts(obj: &Value, key: &str, at: &str, max: usize) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for (i, v) in optional_list(obj, key, at)?.iter().enumerate() {
        match v.as_str() {
            Some(s) => out.push(clean(s, max)),
            None => return Err(format!("{at}{key}[{i}] is not a text")),
        }
    }
    Ok(out)
}

/// One of `options` named by the text at `key`; otherwise an error that lists `allowed`.
pub(crate) fn pick<T: Copy>(obj: &Value, key: &str, at: &str, options: &[(&str, T)], allowed: &str) -> Result<T, String> {
    let t = text(obj, key, at, TITLE_MAX)?;
    options
        .iter()
        .find(|(name, _)| *name == t)
        .map(|(_, v)| *v)
        .ok_or_else(|| format!("{at}{key} is not {allowed}"))
}

fn comp<'k>(k: &'k Known, name: &str) -> Option<&'k Comp> {
    k.components.iter().find(|c| c.name == name)
}

/// `raw` checked by `inside` against the first of `names` (components) where it exists.
fn path_in(k: &Known, names: &[String], raw: &str) -> Option<(String, String)> {
    path_in_comps(k.components, k.exists, names, raw)
}

/// `path_in` over any list of components and any `exists`; the ticket drafts reuse it.
pub(crate) fn path_in_comps(
    components: &[Comp],
    exists: &dyn Fn(&Path) -> bool,
    names: &[String],
    raw: &str,
) -> Option<(String, String)> {
    names.iter().find_map(|n| {
        let c = components.iter().find(|c| c.name == *n)?;
        inside(&c.root, raw, exists).map(|p| (c.name.clone(), p))
    })
}

/// One evidence entry: `Ok(Ok(_))` when it resolves, `Ok(Err(raw))` when it does not.
fn read_evidence(
    e: &Value,
    at: &str,
    components: &[String],
    k: &Known,
) -> Result<Result<Evidence, String>, String> {
    let has = |key: &str| e.get(key).is_some();
    if !e.is_object() || !["path", "finding", "ticket", "understanding", "direction", "point"].iter().any(|key| has(key)) {
        return Err(format!(
            "{} is not a path, finding, ticket, understanding, direction or point",
            at.trim_end_matches('.')
        ));
    }
    if has("path") {
        let raw = text(e, "path", at, PARA_MAX)?;
        let named = optional_text(e, "component", at, TITLE_MAX)?;
        let found = if named.is_empty() {
            path_in(k, components, &raw)
        } else {
            path_in(k, std::slice::from_ref(&named), &raw)
        };
        return Ok(found.map(|(component, path)| Evidence::Path { component, path }).ok_or(raw));
    }
    if has("finding") {
        let id = text(e, "finding", at, TITLE_MAX)?;
        let f = k.findings.iter().find(|f| f.id == id);
        return Ok(f
            .map(|f| Evidence::Finding { id: f.id.clone(), lens: f.lens, title: f.title.clone() })
            .ok_or(id));
    }
    if has("ticket") {
        let id = text(e, "ticket", at, TITLE_MAX)?;
        let t = k.tickets.iter().find(|t| t.id == id);
        return Ok(t.map(|t| Evidence::Ticket { id: t.id.clone(), title: t.title.clone() }).ok_or(id));
    }
    if has("understanding") {
        let id = text(e, "understanding", at, TITLE_MAX)?;
        let l = crate::roadmap::line(k.understanding, &id);
        return Ok(l.map(|l| Evidence::Understanding { id: l.id.clone(), text: l.text.clone() }).ok_or(id));
    }
    if has("point") {
        let id = text(e, "point", at, TITLE_MAX)?;
        let found = k.points.iter().find(|p| p.id == id).and_then(|p| {
            let r = k.rivals.iter().find(|r| r.id == p.rival)?;
            Some(Evidence::Rival {
                id: p.id.clone(),
                rival: r.name.clone(),
                url: r.url.clone(),
                kind: p.kind,
                text: p.text.clone(),
                source: p.source.clone(),
            })
        });
        return Ok(found.ok_or(id));
    }
    match e.get("direction") {
        Some(Value::Bool(true)) if k.has_direction => Ok(Ok(Evidence::Direction)),
        Some(Value::Bool(_)) => Ok(Err("direction".to_string())),
        _ => Err(format!("{at}direction is not true or false")),
    }
}

const KINDS: [(&str, Kind); 7] = [
    ("feature", Kind::Feature),
    ("code", Kind::Code),
    ("ui_ux", Kind::UiUx),
    ("docs", Kind::Docs),
    ("security", Kind::Security),
    ("performance", Kind::Performance),
    ("quality", Kind::Quality),
];
const PRIORITIES: [(&str, Priority); 3] =
    [("must", Priority::Must), ("should", Priority::Should), ("could", Priority::Could)];
const SIZES: [(&str, Size); 3] = [("S", Size::S), ("M", Size::M), ("L", Size::L)];
const LEVELS: [(&str, Level); 3] = [("high", Level::High), ("medium", Level::Medium), ("low", Level::Low)];
const HORIZONS: [(&str, Horizon); 3] =
    [("now", Horizon::Now), ("next", Horizon::Next), ("later", Horizon::Later)];

/// `f-<digits>`, the shape of an old roadmap feature's id (before project keys), which a
/// draft's `depends_on` may name.
fn is_feature_id(key: &str) -> bool {
    key.strip_prefix("f-")
        .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

/// A draft key a `depends_on` could not tell from a roadmap feature's id: an old `f-<n>` or the
/// id (`<KEY>-<n>`) of a feature on the roadmap or dropped.
fn looks_like_feature_id(key: &str, k: &Known) -> bool {
    is_feature_id(key) || k.on_roadmap.iter().chain(k.dropped).any(|f| f.id == key)
}

fn read_feature(f: &Value, at: &str, k: &Known) -> Result<DraftFeature, String> {
    let key = text(f, "key", at, TITLE_MAX)?;
    if key.is_empty() {
        return Err(format!("{at}key is empty"));
    }
    if looks_like_feature_id(&key, k) {
        return Err(format!("{at}key \"{key}\" looks like a roadmap id; use another key"));
    }
    let title = text(f, "title", at, TITLE_MAX)?;
    let kind = pick(f, "kind", at, &KINDS, "feature, code, ui_ux, docs, security, performance or quality")?;
    let what = text(f, "what", at, PARA_MAX)?;
    let why = text(f, "why", at, PARA_MAX)?;
    let components = texts(f, "components", at, TITLE_MAX)?;
    let mut evidence = Vec::new();
    let mut unresolved = Vec::new();
    for (i, e) in list(f, "evidence", at)?.iter().enumerate() {
        match read_evidence(e, &format!("{at}evidence[{i}]."), &components, k)? {
            Ok(ev) => evidence.push(ev),
            Err(raw) => unresolved.push(raw),
        }
    }
    let mut builds_on: Vec<String> = Vec::new();
    for raw in optional_texts(f, "builds_on", at, PARA_MAX)? {
        if let Some((_, p)) = path_in(k, &components, &raw) {
            if !builds_on.contains(&p) {
                builds_on.push(p);
            }
        }
    }
    let priority = pick(f, "priority", at, &PRIORITIES, "must, should or could")?;
    let size = pick(f, "size", at, &SIZES, "S, M or L")?;
    let impact = pick(f, "impact", at, &LEVELS, "high, medium or low")?;
    let horizon = pick(f, "horizon", at, &HORIZONS, "now, next or later")?;
    let depends_on = optional_texts(f, "depends_on", at, TITLE_MAX)?;
    let mut related_tickets: Vec<String> = Vec::new();
    for id in optional_texts(f, "related_tickets", at, TITLE_MAX)? {
        if k.tickets.iter().any(|t| t.id == id) && !related_tickets.contains(&id) {
            related_tickets.push(id);
        }
    }
    Ok(DraftFeature {
        key,
        title,
        kind,
        what,
        why,
        evidence,
        unresolved,
        builds_on,
        priority,
        size,
        impact,
        horizon,
        components,
        depends_on,
        related_tickets,
    })
}

/// The draft of features (§7.1): up to `FEATURES_MAX` features (the rest ignored), each
/// evidence entry resolved into words or kept as `unresolved`, missing `builds_on` paths and
/// tickets not on the Board removed.
pub fn read_draft(v: &Value, k: &Known) -> Result<Draft, String> {
    let mut features = Vec::new();
    for (i, f) in list(v, "features", "")?.iter().take(FEATURES_MAX).enumerate() {
        features.push(read_feature(f, &format!("features[{i}]."), k)?);
    }
    let mut unused = Vec::new();
    for (i, u) in long_list(v, "unused", "", k.findings.len().max(LIST_MAX))?.iter().enumerate() {
        let at = format!("unused[{i}].");
        unused.push((text(u, "finding", &at, TITLE_MAX)?, text(u, "reason", &at, PARA_MAX)?));
    }
    let mut unused_points = Vec::new();
    for (i, u) in long_list(v, "unused_points", "", crate::roadmap_research::POINTS_MAX)?.iter().enumerate() {
        let at = format!("unused_points[{i}].");
        unused_points.push((text(u, "point", &at, TITLE_MAX)?, text(u, "reason", &at, PARA_MAX)?));
    }
    Ok(Draft { features, unused, unused_points })
}

fn repeat_text(title: &str) -> String {
    format!("repeats the feature \"{title}\"")
}

/// The title of an earlier feature of the same draft that the feature at `i` repeats, when no
/// roadmap feature carries that title.
fn earlier_twin<'d>(d: &'d Draft, i: usize, k: &Known) -> Option<&'d str> {
    let t = norm(&d.features.get(i)?.title);
    if t.is_empty() || k.on_roadmap.iter().any(|r| norm(&r.title) == t) {
        return None;
    }
    d.features.iter().take(i).find(|g| norm(&g.title) == t).map(|g| g.title.as_str())
}

fn by_key(d: &Draft, key: &str) -> Option<usize> {
    d.features.iter().position(|f| f.key == key)
}

/// The shortest way from the feature at `start` back to itself through the draft's
/// dependencies, as keys starting and ending with its own.
fn cycle(d: &Draft, start: usize) -> Option<Vec<String>> {
    let deps = |i: usize| -> Vec<usize> {
        d.features
            .get(i)
            .map(|f| f.depends_on.iter().filter_map(|k| by_key(d, k)).collect())
            .unwrap_or_default()
    };
    let key = |i: usize| d.features.get(i).map(|f| f.key.clone()).unwrap_or_default();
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

/// A feature of the draft cites the rival point `id` as evidence.
fn point_used(d: &Draft, id: &str) -> bool {
    d.features.iter().any(|f| f.evidence.iter().any(|e| matches!(e, Evidence::Rival { id: x, .. } if x == id)))
}

/// Every broken rule of spec §7.2: per feature in the draft's order, each feature's in the
/// order of the rules; then the failures of the whole draft (key "").
pub fn check_draft(d: &Draft, k: &Known) -> Vec<Failure> {
    let mut out = Vec::new();
    for (i, f) in d.features.iter().enumerate() {
        let mut fail = |check: String| out.push(Failure { key: f.key.clone(), check });
        let same_key = d.features.iter().filter(|g| g.key == f.key).count();
        if same_key > 1 && by_key(d, &f.key) == Some(i) {
            fail(format!("two features share the key \"{}\"", f.key));
        }
        for (field, value) in [("title", &f.title), ("what", &f.what), ("why", &f.why)] {
            if value.is_empty() {
                fail(format!("{field} is empty"));
            }
        }
        if f.title.chars().count() > FEATURE_TITLE_MAX {
            fail(format!("the title is longer than {FEATURE_TITLE_MAX} characters"));
        }
        if f.evidence.is_empty() {
            fail(if f.unresolved.is_empty() {
                "no evidence that exists".to_string()
            } else {
                format!("no evidence that exists ({})", f.unresolved.join(", "))
            });
        }
        if f.components.is_empty() {
            fail("names no component".to_string());
        }
        for c in &f.components {
            if comp(k, c).is_none() {
                fail(format!("\"{c}\" is not a component of this project"));
            }
        }
        let horizon_of = |dep: &str| {
            by_key(d, dep)
                .and_then(|j| d.features.get(j))
                .map(|g| g.horizon)
                .or_else(|| k.on_roadmap.iter().find(|r| r.id == dep).map(|r| r.horizon))
        };
        for dep in &f.depends_on {
            if horizon_of(dep).is_none() {
                fail(format!("depends on \"{dep}\", which is not a feature"));
            }
        }
        if let Some(chain) = cycle(d, i) {
            fail(format!("depends on itself through {}", chain.join(" → ")));
        }
        for dep in &f.depends_on {
            if let Some(h) = horizon_of(dep).filter(|h| f.horizon < *h) {
                fail(format!(
                    "is planned for {} but depends on \"{dep}\", planned for {}",
                    f.horizon.word(),
                    h.word()
                ));
            }
        }
        let t = norm(&f.title);
        if !t.is_empty() {
            if let Some(ticket) = k.tickets.iter().find(|x| norm(&x.title) == t) {
                fail(format!("repeats the ticket {}", ticket.id));
            }
            if let Some(gone) = k.dropped.iter().find(|x| norm(&x.title) == t) {
                fail(format!("the user dropped \"{}\"", gone.title));
            }
            let on_roadmap = k.on_roadmap.iter().find(|r| norm(&r.title) == t).map(|r| r.title.as_str());
            if let Some(other) = on_roadmap.or_else(|| earlier_twin(d, i, k)) {
                fail(repeat_text(other));
            }
            let slug = crate::features::feature_slug(&f.title);
            for c in f.components.iter().filter_map(|c| comp(k, c)) {
                if (k.slug_taken)(&c.root, &slug) {
                    fail(format!("a feature named \"{}\" already exists in {}", f.title, c.name));
                }
            }
        }
    }
    let used = |id: &str| {
        d.features
            .iter()
            .any(|f| f.evidence.iter().any(|e| matches!(e, Evidence::Finding { id: x, .. } if x == id)))
    };
    for f in k.findings {
        if !used(&f.id) && !d.unused.iter().any(|(id, _)| *id == f.id) {
            out.push(Failure { key: String::new(), check: format!("the finding {} is neither used nor explained", f.id) });
        }
    }
    for (id, _) in &d.unused {
        if !k.findings.iter().any(|f| f.id == *id) {
            out.push(Failure { key: String::new(), check: format!("\"{id}\" is not a finding") });
        }
    }
    for id in k.points_shown {
        if !point_used(d, id) && !d.unused_points.iter().any(|(p, _)| p == id) {
            out.push(Failure { key: String::new(), check: format!("the rival point {id} is neither used nor explained") });
        }
    }
    for (id, _) in &d.unused_points {
        if !k.points.iter().any(|p| p.id == *id) {
            out.push(Failure { key: String::new(), check: format!("\"{id}\" is not a rival point") });
        }
    }
    out
}

/// Naqed's challenge (§7.3): an opinion per feature, every `exists_at` path checked against
/// all the components (only those that exist are kept), up to `LEFT_OUT_MAX` things left out.
pub fn read_challenge(v: &Value, k: &Known) -> Result<Challenge, String> {
    let names: Vec<String> = k.components.iter().map(|c| c.name.clone()).collect();
    let mut opinions = Vec::new();
    for (i, o) in list(v, "features", "")?.iter().enumerate() {
        let at = format!("features[{i}].");
        let key = text(o, "key", &at, TITLE_MAX)?;
        let verdict = pick(
            o,
            "verdict",
            &at,
            &[("keep", Verdict::Keep), ("change", Verdict::Change), ("drop", Verdict::Drop)],
            "keep, change or drop",
        )?;
        let reason = text(o, "reason", &at, PARA_MAX)?;
        let mut exists_at: Vec<String> = Vec::new();
        for raw in optional_texts(o, "exists_at", &at, PARA_MAX)? {
            if let Some((_, p)) = path_in(k, &names, &raw) {
                if !exists_at.contains(&p) {
                    exists_at.push(p);
                }
            }
        }
        let duplicates = optional_text(o, "duplicates", &at, TITLE_MAX)?;
        opinions.push(Opinion { key, verdict, reason, exists_at, duplicates });
    }
    let mut left_out = Vec::new();
    for (i, m) in optional_list(v, "left_out", "")?.iter().take(LEFT_OUT_MAX).enumerate() {
        let at = format!("left_out[{i}].");
        left_out.push(Missing {
            title: text(m, "title", &at, TITLE_MAX)?,
            what: text(m, "what", &at, PARA_MAX)?,
            evidence: text(m, "evidence", &at, PARA_MAX)?,
        });
    }
    Ok(Challenge { opinions, left_out })
}

/// The ruling (§7.4): a draft of the same shape, and an answer to Naqed's objections
/// (an absent `answers` list is empty).
pub fn read_ruling(v: &Value, k: &Known) -> Result<(Draft, Vec<Answer>), String> {
    let draft = read_draft(v, k)?;
    let mut answers = Vec::new();
    for (i, a) in optional_list(v, "answers", "")?.iter().enumerate() {
        let at = format!("answers[{i}].");
        answers.push(Answer {
            key: text(a, "key", &at, TITLE_MAX)?,
            accepted: pick(a, "answer", &at, &[("accepted", true), ("rejected", false)], "accepted or rejected")?,
            reason: text(a, "reason", &at, PARA_MAX)?,
        });
    }
    Ok((draft, answers))
}

/// The source of a settle's new feature ids: asked once for `k` ids (`k` > 0), in order, from
/// the project's counter (`RoadmapDeps::reserve`).
pub type Reserve<'a> = &'a mut dyn FnMut(u32) -> Result<Vec<String>, String>;

/// The final step: checks once more, leaves out what fails, gives the kept features the ids
/// `reserve` hands out for them in one call (none when nothing is kept), turns keys into ids,
/// attaches Naqed's rejected objections. `Err` only when the ids cannot be reserved; the
/// caller has written nothing yet.
pub fn settle(
    mut d: Draft,
    answers: &[Answer],
    challenge: Option<&Challenge>,
    k: &Known,
    reserve: Reserve<'_>,
) -> Result<Settled, String> {
    let mut left_out = Vec::new();
    loop {
        let failures = check_draft(&d, k);
        // Each feature's first failure, and whether it is a repeat of an earlier feature of
        // this answer. Those repeats wait for a round in which nothing else fails, so a twin
        // survives when the earlier one is left out for another reason.
        let first: Vec<Option<(String, bool)>> = d
            .features
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let x = failures.iter().find(|x| x.key == f.key)?;
                let twin = earlier_twin(&d, i, k).is_some_and(|t| x.check == repeat_text(t));
                Some((x.check.clone(), twin))
            })
            .collect();
        let others = first.iter().flatten().any(|(_, twin)| !twin);
        if first.iter().all(Option::is_none) {
            break;
        }
        let mut kept = Vec::new();
        for (f, failed) in std::mem::take(&mut d.features).into_iter().zip(first) {
            match failed {
                Some((check, twin)) if !(twin && others) => {
                    left_out.push(LeftOut { title: f.title, check })
                }
                _ => kept.push(f),
            }
        }
        d.features = kept;
    }
    let used = |id: &str| {
        d.features
            .iter()
            .any(|f| f.evidence.iter().any(|e| matches!(e, Evidence::Finding { id: x, .. } if x == id)))
    };
    let mut unused: Vec<Unused> = Vec::new();
    let explained = d.unused.iter().map(|(id, reason)| (id.as_str(), reason.as_str()));
    let unexplained = k.findings.iter().map(|f| (f.id.as_str(), "no reason given"));
    for (id, reason) in explained.chain(unexplained) {
        if used(id) || unused.iter().any(|u| u.finding.id == id) {
            continue;
        }
        if let Some(finding) = k.findings.iter().find(|f| f.id == id) {
            unused.push(Unused { finding: finding.clone(), reason: reason.to_string() });
        }
    }
    let mut unused_points: Vec<UnusedPoint> = Vec::new();
    let explained = d.unused_points.iter().map(|(id, reason)| (id.as_str(), reason.as_str()));
    let unexplained = k.points_shown.iter().map(|id| (id.as_str(), "no reason given"));
    for (id, reason) in explained.chain(unexplained) {
        if point_used(&d, id) || unused_points.iter().any(|u| u.id == id) {
            continue;
        }
        if let Some(p) = k.points.iter().find(|p| p.id == id) {
            let rival = k.rivals.iter().find(|r| r.id == p.rival).map_or(p.rival.clone(), |r| r.name.clone());
            unused_points.push(UnusedPoint {
                id: p.id.clone(),
                rival,
                kind: p.kind,
                text: p.text.clone(),
                source: p.source.clone(),
                reason: reason.to_string(),
            });
        }
    }
    let reserved = match u32::try_from(d.features.len()).map_err(|e| e.to_string())? {
        0 => Vec::new(),
        count => reserve(count)?,
    };
    if reserved.len() != d.features.len() {
        return Err(format!("{} feature ids were reserved for {} features.", reserved.len(), d.features.len()));
    }
    let ids: Vec<(String, String)> = d.features.iter().map(|f| f.key.clone()).zip(reserved).collect();
    let id_of = |dep: &str| ids.iter().find(|(key, _)| key == dep).map(|(_, id)| id.clone());
    let opinions: &[Opinion] = challenge.map(|c| c.opinions.as_slice()).unwrap_or_default();
    let mut features = Vec::new();
    for (f, (_, id)) in d.features.into_iter().zip(&ids) {
        // Naqed's first opinion of a feature is the one that counts.
        let objections: Vec<Objection> = opinions
            .iter()
            .find(|o| o.key == f.key)
            .and_then(|o| {
                let kind = if !o.exists_at.is_empty() {
                    ObjectionKind::ExistsAt
                } else if !o.duplicates.is_empty() {
                    ObjectionKind::Duplicates
                } else if o.verdict == Verdict::Drop {
                    ObjectionKind::Drop
                } else {
                    return None;
                };
                let answer = answers.iter().find(|a| a.key == o.key);
                if answer.is_some_and(|a| a.accepted) {
                    return None;
                }
                Some(Objection {
                    kind,
                    munazir: o.reason.clone(),
                    paths: o.exists_at.clone(),
                    other: o.duplicates.clone(),
                    answer: answer.map_or("Bahes gave no answer.".to_string(), |a| a.reason.clone()),
                })
            })
            .into_iter()
            .collect();
        let exists_warning = objections.iter().any(|o| o.kind == ObjectionKind::ExistsAt);
        let mut depends_on: Vec<String> = Vec::new();
        for dep in &f.depends_on {
            let id = id_of(dep).unwrap_or_else(|| dep.clone());
            if !depends_on.contains(&id) {
                depends_on.push(id);
            }
        }
        features.push(Feature {
            id: id.clone(),
            title: f.title,
            kind: f.kind,
            what: f.what,
            why: f.why,
            evidence: f.evidence,
            builds_on: f.builds_on,
            priority: f.priority,
            size: f.size,
            impact: f.impact,
            horizon: f.horizon,
            components: f.components,
            depends_on,
            related_tickets: f.related_tickets,
            decision: Decision::Undecided,
            yours: Vec::new(),
            by_user: false,
            fresh: true,
            objections,
            exists_warning,
            tickets: Vec::new(),
            tickets_left_out: Vec::new(),
            tickets_note: String::new(),
            tickets_failed: String::new(),
            tickets_unchallenged: false,
            placed: Vec::new(),
        });
    }
    Ok(Settled { features, left_out, unused, unused_points })
}

/// Something about a generation the screen says in words.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Note {
    NotChallenged { reason: String },
    LensFailed { lens: Lens, component: String },
    FindingsLeftOut { count: u32 },
    ResearchFailed { reason: String },
    NoRivals,
    PointsLeftOut { count: u32 },
}

/// The stored roadmap of one project.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Roadmap {
    pub understanding: Option<Understanding>,
    pub features: Vec<Feature>,
    pub left_out: Vec<LeftOut>,
    pub unused: Vec<Unused>,
    #[serde(default)]
    pub unused_points: Vec<UnusedPoint>,
    pub notes: Vec<Note>,
    pub direction: String,
    /// The old `f-<n>` counter: read and written back as it is, never used. New feature ids
    /// come from the project's counter (`RoadmapDeps::reserve`).
    #[serde(default)]
    pub next_n: u32,
    pub generated_ms: u64,
}

pub(crate) const GONE_FEATURE: &str = "That feature is gone. Reload the roadmap.";

/// `title` cleaned, when it is a title the roadmap accepts: not empty, within
/// `FEATURE_TITLE_MAX`, and not another feature's (`except` is the feature being edited).
fn checked_title(r: &Roadmap, title: &str, except: Option<&str>) -> Result<String, String> {
    let t = clean(title, TITLE_MAX);
    if t.is_empty() {
        return Err("A feature needs a title.".to_string());
    }
    if t.chars().count() > FEATURE_TITLE_MAX {
        return Err("Keep the title under 80 characters.".to_string());
    }
    let n = norm(&t);
    if r.features.iter().any(|f| Some(f.id.as_str()) != except && norm(&f.title) == n) {
        return Err("Another feature has that title.".to_string());
    }
    Ok(t)
}

/// Keeps, drops or undoes the decision on a feature.
pub fn decide(r: &mut Roadmap, id: &str, to: Decision) -> Result<(), String> {
    let f = r.features.iter_mut().find(|f| f.id == id).ok_or_else(|| GONE_FEATURE.to_string())?;
    if on_board(f) && to != Decision::Kept {
        return Err(ON_BOARD.to_string());
    }
    f.decision = to;
    Ok(())
}

/// What the user changes on a feature; a field left `None` stays.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct FeatureEdit {
    pub title: Option<String>,
    pub what: Option<String>,
    pub priority: Option<Priority>,
    pub size: Option<Size>,
    pub horizon: Option<Horizon>,
}

fn mark(f: &mut Feature, field: &str) {
    if !f.yours.iter().any(|y| y == field) {
        f.yours.push(field.to_string());
    }
}

/// Applies an edit; nothing changes when any part of it is refused.
pub fn edit(r: &mut Roadmap, id: &str, e: FeatureEdit) -> Result<(), String> {
    if !r.features.iter().any(|f| f.id == id) {
        return Err(GONE_FEATURE.to_string());
    }
    if r.features.iter().any(|f| f.id == id && on_board(f)) {
        return Err(ON_BOARD.to_string());
    }
    let title = match &e.title {
        Some(t) => Some(checked_title(r, t, Some(id))?),
        None => None,
    };
    let f = r.features.iter_mut().find(|f| f.id == id).ok_or_else(|| GONE_FEATURE.to_string())?;
    if let Some(t) = title.filter(|t| *t != f.title) {
        f.title = t;
        mark(f, "title");
    }
    if let Some(w) = e.what.map(|w| clean(&w, PARA_MAX)).filter(|w| *w != f.what) {
        f.what = w;
        mark(f, "what");
    }
    if let Some(p) = e.priority.filter(|p| *p != f.priority) {
        f.priority = p;
        mark(f, "priority");
    }
    if let Some(s) = e.size.filter(|s| *s != f.size) {
        f.size = s;
        mark(f, "size");
    }
    if let Some(h) = e.horizon.filter(|h| *h != f.horizon) {
        f.horizon = h;
        mark(f, "horizon");
    }
    Ok(())
}

/// A feature the user wrote: kept, theirs, with middling defaults. Returns its id, which
/// `next_id` (the project's counter) gives only after the title passed; on any refusal the
/// roadmap is unchanged.
pub fn add_by_hand(
    r: &mut Roadmap,
    title: &str,
    what: &str,
    next_id: &mut dyn FnMut() -> Result<String, String>,
) -> Result<String, String> {
    let title = checked_title(r, title, None)?;
    let id = next_id()?;
    r.features.push(Feature {
        id: id.clone(),
        title,
        kind: Kind::Feature,
        what: clean(what, PARA_MAX),
        why: String::new(),
        evidence: vec![Evidence::User],
        builds_on: Vec::new(),
        priority: Priority::Should,
        size: Size::M,
        impact: Level::Medium,
        horizon: Horizon::Next,
        components: Vec::new(),
        depends_on: Vec::new(),
        related_tickets: Vec::new(),
        decision: Decision::Kept,
        yours: vec!["title".to_string(), "what".to_string()],
        by_user: true,
        fresh: false,
        objections: Vec::new(),
        exists_warning: false,
        tickets: Vec::new(),
        tickets_left_out: Vec::new(),
        tickets_note: String::new(),
        tickets_failed: String::new(),
        tickets_unchallenged: false,
        placed: Vec::new(),
    });
    Ok(id)
}

/// `title` with ` (2)`, ` (3)`... added until no feature has it; cut to `FEATURE_TITLE_MAX`.
fn free_title(r: &Roadmap, title: &str) -> String {
    let cut = |t: &str, room: usize| t.chars().take(room).collect::<String>();
    let base = cut(title.trim(), FEATURE_TITLE_MAX);
    let taken = |t: &str| r.features.iter().any(|f| norm(&f.title) == norm(t));
    if !taken(&base) {
        return base;
    }
    let mut n: u32 = 2;
    loop {
        let suffix = format!(" ({n})");
        let room = FEATURE_TITLE_MAX.saturating_sub(suffix.chars().count());
        let candidate = format!("{}{}", cut(&base, room).trim_end(), suffix);
        if !taken(&candidate) || n == u32::MAX {
            return candidate;
        }
        n += 1;
    }
}

/// Turns an unused finding into a kept feature. Returns its id, which `next_id` (the
/// project's counter) gives only once the finding is found; on any refusal the roadmap is
/// unchanged.
pub fn add_from_finding(
    r: &mut Roadmap,
    finding_id: &str,
    next_id: &mut dyn FnMut() -> Result<String, String>,
) -> Result<String, String> {
    let at = r
        .unused
        .iter()
        .position(|u| u.finding.id == finding_id)
        .ok_or_else(|| "That finding is gone. Reload the roadmap.".to_string())?;
    let id = next_id()?;
    let Unused { finding, .. } = r.unused.remove(at);
    let kind = match finding.lens {
        Lens::Code => Kind::Code,
        Lens::UiUx => Kind::UiUx,
        Lens::Docs => Kind::Docs,
        Lens::Security => Kind::Security,
        Lens::Performance => Kind::Performance,
        Lens::Quality => Kind::Quality,
    };
    let title = free_title(r, &finding.title);
    r.features.push(Feature {
        id: id.clone(),
        title,
        kind,
        what: finding.what.clone(),
        why: finding.why.clone(),
        evidence: vec![Evidence::Finding { id: finding.id.clone(), lens: finding.lens, title: finding.title.clone() }],
        builds_on: Vec::new(),
        priority: Priority::Should,
        size: finding.effort,
        impact: finding.weight,
        horizon: Horizon::Next,
        components: vec![finding.component.clone()],
        depends_on: Vec::new(),
        related_tickets: Vec::new(),
        decision: Decision::Kept,
        yours: Vec::new(),
        by_user: false,
        fresh: false,
        objections: Vec::new(),
        exists_warning: false,
        tickets: Vec::new(),
        tickets_left_out: Vec::new(),
        tickets_note: String::new(),
        tickets_failed: String::new(),
        tickets_unchallenged: false,
        placed: Vec::new(),
    });
    Ok(id)
}

/// A feature with ticket drafts or on the Board stays untouched by a new generation (spec §9).
fn guarded(f: &Feature) -> bool {
    !f.tickets.is_empty() || on_board(f)
}

/// The features a new draft must leave alone (spec §9): kept, the user's, edited, with drafts
/// or on the Board (a dropped feature stays dropped, so `dropped` lists it instead).
pub fn stays(r: &Roadmap) -> Vec<Feature> {
    r.features
        .iter()
        .filter(|f| {
            f.decision != Decision::Dropped && (guarded(f) || f.decision == Decision::Kept || f.by_user || !f.yours.is_empty())
        })
        .cloned()
        .collect()
}

/// The features the user dropped.
pub fn dropped(r: &Roadmap) -> Vec<Feature> {
    r.features.iter().filter(|f| f.decision == Decision::Dropped).cloned().collect()
}

/// Puts a settled generation into the roadmap: undecided, unedited proposals are replaced.
/// Every remaining feature, dropped ones included, loses a `depends_on` id that names no
/// feature any more; nothing else of it changes but `fresh`. `next_n` is left as it is.
pub fn take(r: &mut Roadmap, s: Settled, notes: Vec<Note>, direction: &str, now_ms: u64) {
    r.features.retain(|f| f.decision != Decision::Undecided || f.by_user || !f.yours.is_empty() || guarded(f));
    for f in &mut r.features {
        f.fresh = false;
    }
    r.features.extend(s.features);
    let ids: Vec<String> = r.features.iter().map(|f| f.id.clone()).collect();
    for f in &mut r.features {
        f.depends_on.retain(|d| ids.contains(d));
    }
    r.left_out = s.left_out;
    r.unused = s.unused;
    r.unused_points = s.unused_points;
    r.notes = notes;
    r.direction = direction.to_string();
    r.generated_ms = now_ms;
}

/// Kept, not on the Board, without drafts: what "Write tickets for N kept" writes.
pub fn writable(r: &Roadmap) -> Vec<String> {
    r.features
        .iter()
        .filter(|f| f.decision == Decision::Kept && !on_board(f) && f.tickets.is_empty())
        .map(|f| f.id.clone())
        .collect()
}

/// Kept, with drafts, not every draft placed: what "Approve all written" approves.
pub fn approvable(r: &Roadmap) -> Vec<String> {
    r.features
        .iter()
        .filter(|f| {
            f.decision == Decision::Kept
                && !f.tickets.is_empty()
                && !f.tickets.iter().all(|t| f.placed.iter().any(|p| p.key == t.key))
        })
        .map(|f| f.id.clone())
        .collect()
}

/// The writing's result for one feature: replaces its drafts, left-outs, note and marks.
/// A non-empty `failed` keeps the old drafts and sets `tickets_failed` (a failed Write again
/// loses nothing). When every ticket failed the checks (`drafts` empty, `left_out` not), the
/// reasons are stored too, but only on a feature without drafts: old drafts keep their own
/// left-outs, so the lists never mix.
pub fn put_tickets(
    r: &mut Roadmap,
    feature: &str,
    drafts: Vec<TicketDraft>,
    left_out: Vec<LeftOut>,
    unchallenged: bool,
    note: &str,
    failed: &str,
) -> Result<(), String> {
    let f = r.features.iter_mut().find(|f| f.id == feature).ok_or_else(|| GONE_FEATURE.to_string())?;
    if on_board(f) {
        return Err(ON_BOARD.to_string());
    }
    if !failed.is_empty() {
        if drafts.is_empty() && !left_out.is_empty() && f.tickets.is_empty() {
            f.tickets_left_out = left_out;
        }
        f.tickets_failed = failed.to_string();
        return Ok(());
    }
    let mut drafts = drafts;
    for d in &mut drafts {
        let n = norm(&d.title);
        if let Some(old) = f.tickets.iter().find(|o| !o.design_links.is_empty() && norm(&o.title) == n) {
            d.design_links = old.design_links.clone();
        }
    }
    f.tickets = drafts;
    f.tickets_left_out = left_out;
    f.tickets_unchallenged = unchallenged;
    f.tickets_note = clean(note, NOTE_MAX);
    f.tickets_failed = String::new();
    Ok(())
}

const GONE_TICKET: &str = "That ticket is gone. Reload the roadmap.";
const PLACED_TICKET: &str = "That ticket is on the Board. Change it there.";
/// The longest note to the writer of a "Write again" (spec §8).
pub(crate) const NOTE_MAX: usize = 500;

/// What the user changes on a draft; a field left `None` stays.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct TicketEdit {
    pub title: Option<String>,
    pub user_story: Option<String>,
    pub context: Option<String>,
    pub requirements: Option<Vec<String>>,
    pub acceptance: Option<Vec<String>>,
    pub ui_notes: Option<String>,
    pub data_contract: Option<String>,
    /// The user's design links; set on their own they do not mark the draft edited.
    pub design_links: Option<Vec<crate::stories::DesignLink>>,
}

/// The feature and the index of the draft `key`, refusing a placed or unknown one.
fn find_draft(r: &Roadmap, feature: &str, key: &str) -> Result<(usize, usize), String> {
    let fi = r.features.iter().position(|f| f.id == feature).ok_or_else(|| GONE_FEATURE.to_string())?;
    let f = &r.features[fi];
    let ti = f.tickets.iter().position(|t| t.key == key).ok_or_else(|| GONE_TICKET.to_string())?;
    if f.placed.iter().any(|p| p.key == key) {
        return Err(PLACED_TICKET.to_string());
    }
    Ok((fi, ti))
}

fn one_line(s: &str, max: usize) -> String {
    let spaced: String = s
        .chars()
        .map(|c| if matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}') { ' ' } else { c })
        .collect();
    clean(&spaced, max).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A list's lines cleaned, empty lines dropped, cut to `LIST_MAX`.
fn clean_lines(v: &[String]) -> Vec<String> {
    v.iter().map(|l| one_line(l, PARA_MAX)).filter(|l| !l.is_empty()).take(LIST_MAX).collect()
}

/// Applies an edit to a draft; nothing changes when any part is refused.
pub fn edit_ticket(r: &mut Roadmap, feature: &str, key: &str, e: TicketEdit) -> Result<(), String> {
    let (fi, ti) = find_draft(r, feature, key)?;
    let title = match &e.title {
        Some(t) => {
            let t = one_line(t, TITLE_MAX);
            if t.is_empty() {
                return Err("A ticket needs a title.".to_string());
            }
            let n = norm(&t);
            let twin = r.features.iter().any(|f| f.tickets.iter().any(|d| !(f.id == feature && d.key == key) && norm(&d.title) == n));
            if twin {
                return Err("Another ticket has that title.".to_string());
            }
            Some(t)
        }
        None => None,
    };
    let story = match &e.user_story {
        Some(s) => {
            let s = clean(s, PARA_MAX);
            if s.is_empty() {
                return Err("A ticket needs a user story.".to_string());
            }
            Some(s)
        }
        None => None,
    };
    let context = match &e.context {
        Some(s) => {
            let s = clean(s, PARA_MAX);
            if s.is_empty() {
                return Err("A ticket needs its context.".to_string());
            }
            Some(s)
        }
        None => None,
    };
    let requirements = match &e.requirements {
        Some(v) => {
            let v = clean_lines(v);
            if v.is_empty() {
                return Err("A ticket needs at least one requirement.".to_string());
            }
            Some(v)
        }
        None => None,
    };
    let acceptance = match &e.acceptance {
        Some(v) => {
            let v = clean_lines(v);
            if v.is_empty() {
                return Err("A ticket needs at least one acceptance line.".to_string());
            }
            Some(v)
        }
        None => None,
    };
    let ui_notes = e.ui_notes.as_ref().map(|s| clean(s, PARA_MAX));
    let data_contract = e.data_contract.as_ref().map(|s| clean(s, PARA_MAX));
    let links = match &e.design_links {
        Some(v) => Some(crate::stories::check_design_links(v)?),
        None => None,
    };
    let d = &mut r.features[fi].tickets[ti];
    let mut changed = false;
    if let Some(v) = title.filter(|v| *v != d.title) {
        d.title = v;
        changed = true;
    }
    if let Some(v) = story.filter(|v| *v != d.user_story) {
        d.user_story = v;
        changed = true;
    }
    if let Some(v) = context.filter(|v| *v != d.context) {
        d.context = v;
        changed = true;
    }
    if let Some(v) = requirements.filter(|v| *v != d.requirements) {
        d.requirements = v;
        changed = true;
    }
    if let Some(v) = acceptance.filter(|v| *v != d.acceptance) {
        d.acceptance = v;
        changed = true;
    }
    if let Some(v) = ui_notes.filter(|v| *v != d.ui_notes) {
        d.ui_notes = v;
        changed = true;
    }
    if let Some(v) = data_contract.filter(|v| *v != d.data_contract) {
        d.data_contract = v;
        changed = true;
    }
    if changed {
        d.edited = true;
    }
    if let Some(v) = links {
        d.design_links = v;
    }
    Ok(())
}

/// Removes the draft and its key from the other drafts' `depends_on`.
pub fn delete_ticket(r: &mut Roadmap, feature: &str, key: &str) -> Result<(), String> {
    let (fi, ti) = find_draft(r, feature, key)?;
    let f = &mut r.features[fi];
    f.tickets.remove(ti);
    for t in &mut f.tickets {
        t.depends_on.retain(|d| d != key);
    }
    Ok(())
}

/// Sort key inside a horizon: priority, impact (high first), size (S first), title.
// Not called: the screen orders each horizon itself (`src/roadmap/roadmap.ts`), by this rule.
#[allow(dead_code)]
pub fn order(features: &mut [Feature]) {
    let rank = |p: Priority| match p {
        Priority::Must => 0,
        Priority::Should => 1,
        Priority::Could => 2,
    };
    features.sort_by(|a, b| {
        rank(a.priority)
            .cmp(&rank(b.priority))
            .then(a.impact.cmp(&b.impact))
            .then(a.size.cmp(&b.size))
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roadmap::Line;
    use serde_json::json;
    use std::sync::atomic::{AtomicU32, Ordering};

    static N: AtomicU32 = AtomicU32::new(0);

    /// The project counter of a test: `TIDE-<n>` from `first` on, `k` at a time.
    fn seq(first: u32) -> impl FnMut(u32) -> Result<Vec<String>, String> {
        let mut n = first;
        move |k| {
            let ids = (n..n + k).map(|i| format!("TIDE-{i}")).collect();
            n += k;
            Ok(ids)
        }
    }

    /// One id at a time from `seq(first)`, as a command's `next_id`.
    fn one_by_one(first: u32) -> impl FnMut() -> Result<String, String> {
        let mut ids = seq(first);
        move || Ok(ids(1)?.remove(0))
    }

    struct Fx {
        dir: PathBuf,
        comps: Vec<Comp>,
        findings: Vec<Finding>,
        tickets: Vec<Ticket>,
        u: Understanding,
        roadmap: Vec<Feature>,
        dropped: Vec<Feature>,
        direction: bool,
        points: Vec<crate::roadmap_research::Point>,
        rivals: Vec<crate::roadmap_research::Rival>,
        points_shown: Vec<String>,
        exists: Box<dyn Fn(&Path) -> bool>,
        taken: Box<dyn Fn(&Path, &str) -> bool>,
    }

    impl Fx {
        fn known(&self) -> Known<'_> {
            Known {
                components: &self.comps,
                findings: &self.findings,
                tickets: &self.tickets,
                understanding: &self.u,
                has_direction: self.direction,
                points: &self.points,
                rivals: &self.rivals,
                points_shown: &self.points_shown,
                on_roadmap: &self.roadmap,
                dropped: &self.dropped,
                exists: &*self.exists,
                slug_taken: &*self.taken,
            }
        }
    }

    impl Drop for Fx {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn fnd(id: &str, lens: Lens, title: &str) -> Finding {
        Finding {
            id: id.into(),
            lens,
            component: "app".into(),
            title: title.into(),
            what: "w".into(),
            why: "y".into(),
            paths: vec!["Sources/A.swift".into()],
            effort: Size::S,
            weight: Level::High,
        }
    }

    fn feature(id: &str, title: &str, horizon: Horizon) -> Feature {
        Feature {
            id: id.into(),
            title: title.into(),
            kind: Kind::Feature,
            what: "w".into(),
            why: "y".into(),
            evidence: vec![Evidence::User],
            builds_on: Vec::new(),
            priority: Priority::Should,
            size: Size::M,
            impact: Level::Medium,
            horizon,
            components: vec!["app".into()],
            depends_on: Vec::new(),
            related_tickets: Vec::new(),
            decision: Decision::Kept,
            yours: Vec::new(),
            by_user: false,
            fresh: false,
            objections: Vec::new(),
            exists_warning: false,
            tickets: Vec::new(),
            tickets_left_out: Vec::new(),
            tickets_note: String::new(),
            tickets_failed: String::new(),
            tickets_unchallenged: false,
            placed: Vec::new(),
        }
    }

    /// Two components (`app` with `Sources/A.swift`, `cli` with `main.rs`), three findings,
    /// one ticket, one roadmap feature `f-1` (later), one dropped feature, a direction.
    fn known() -> Fx {
        let dir = std::env::temp_dir().join(format!(
            "mezkaa-roadmap-features-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("app/Sources")).unwrap();
        std::fs::create_dir_all(dir.join("cli")).unwrap();
        std::fs::write(dir.join("app/Sources/A.swift"), "x").unwrap();
        std::fs::write(dir.join("cli/main.rs"), "x").unwrap();
        let mut u = Understanding::default();
        u.missing.push(Line {
            id: "u-1".into(),
            text: "No way to find big folders".into(),
            why: String::new(),
            basis: String::new(),
            yours: false,
            fresh: false,
        });
        Fx {
            comps: vec![
                Comp { name: "app".into(), root: dir.join("app") },
                Comp { name: "cli".into(), root: dir.join("cli") },
            ],
            dir,
            findings: vec![
                fnd("sec-1", Lens::Security, "Deletes without asking"),
                fnd("sec-2", Lens::Security, "Logs full paths"),
                fnd("ux-1", Lens::UiUx, "No progress while scanning"),
            ],
            tickets: vec![Ticket {
                id: "STORY-1".into(),
                title: "Sort by size".into(),
                state: "ready".into(),
                feature: "Sorting".into(),
                component: "app".into(),
            }],
            u,
            roadmap: vec![feature("f-1", "Scan progress", Horizon::Later)],
            dropped: vec![feature("f-2", "Export PDF", Horizon::Next)],
            direction: true,
            points: vec![crate::roadmap_research::Point {
                id: "P1".into(),
                rival: "R1".into(),
                kind: crate::roadmap_research::PointType::Complaint,
                text: "Scans are slow".into(),
                source: "https://example.com/review".into(),
            }],
            rivals: vec![crate::roadmap_research::Rival {
                id: "R1".into(),
                name: "DaisyDisk".into(),
                url: "https://daisydisk.com".into(),
                why: "Same job".into(),
            }],
            exists: Box::new(|p| p.exists()),
            taken: Box::new(|_, _| false),
            points_shown: Vec::new(),
        }
    }

    /// The JSON of a clean draft feature with this key and title.
    fn fj(key: &str, title: &str) -> Value {
        json!({
            "key": key, "title": title, "kind": "feature", "what": "w", "why": "y",
            "evidence": [{"path": "Sources/A.swift", "component": "app"}],
            "builds_on": [], "priority": "must", "size": "S", "impact": "high",
            "horizon": "next", "components": ["app"], "depends_on": [], "related_tickets": []
        })
    }

    fn drafted(mut f: Feature, keys: &[&str], placed: &[&str]) -> Feature {
        f.tickets = keys
            .iter()
            .map(|k| TicketDraft {
                key: (*k).into(),
                title: (*k).into(),
                ticket_type: crate::roadmap_tickets::TicketType::Feature,
                component: "app".into(),
                estimate: Size::S,
                depends_on: vec![],
                user_story: String::new(),
                context: String::new(),
                requirements: vec![],
                acceptance: vec![],
                references: vec![],
                ui_notes: String::new(),
                data_contract: String::new(),
                large: false,
                edited: false,
                design_links: vec![],
            })
            .collect();
        f.placed = placed
            .iter()
            .map(|k| Placed { key: (*k).into(), id: format!("STORY-{k}"), component: "app".into(), title: (*k).into() })
            .collect();
        f
    }

    #[test]
    fn columns_follow_the_screen_rule() {
        let mut f = feature("f-1", "A", Horizon::Now);
        f.decision = Decision::Undecided;
        assert_eq!(columns(&f), vec![Column::Proposed]);
        let k = feature("f-1", "A", Horizon::Now);
        assert_eq!(columns(&k), vec![Column::Kept]);
        assert_eq!(columns(&drafted(k.clone(), &["a"], &[])), vec![Column::Written]);
        assert_eq!(columns(&drafted(k.clone(), &["a"], &["a"])), vec![Column::OnBoard]);
        assert_eq!(
            columns(&drafted(k.clone(), &["a", "b"], &["a"])),
            vec![Column::OnBoard, Column::Written]
        );
        let mut d = drafted(k.clone(), &["a"], &["a"]);
        d.decision = Decision::Dropped;
        assert_eq!(columns(&d), vec![Column::OnBoard, Column::Dropped]);
        let mut d = k;
        d.decision = Decision::Dropped;
        assert_eq!(columns(&d), vec![Column::Dropped]);
    }

    #[test]
    fn rival_names_are_distinct_ignoring_case() {
        let mut f = feature("f-1", "A", Horizon::Now);
        for n in ["Acme", "acme", "Zed"] {
            f.evidence.push(Evidence::Rival {
                id: "p".into(),
                rival: n.into(),
                url: String::new(),
                kind: crate::roadmap_research::PointType::Has,
                text: String::new(),
                source: String::new(),
            });
        }
        assert_eq!(rival_names(&f), vec!["Acme".to_string(), "Zed".to_string()]);
    }

    #[test]
    fn point_evidence_resolves() {
        let fx = known();
        let mut f = fj("a", "Faster scans");
        f["evidence"] = json!([{"point": "P1"}]);
        let d = read_draft(&json!({"features": [f], "unused": []}), &fx.known()).unwrap();
        assert!(d.features[0].unresolved.is_empty());
        assert_eq!(
            d.features[0].evidence,
            vec![Evidence::Rival {
                id: "P1".into(),
                rival: "DaisyDisk".into(),
                url: "https://daisydisk.com".into(),
                kind: crate::roadmap_research::PointType::Complaint,
                text: "Scans are slow".into(),
                source: "https://example.com/review".into(),
            }]
        );
    }

    #[test]
    fn unknown_point_and_rival_ids_are_unresolved() {
        let fx = known();
        let mut f = fj("a", "Faster scans");
        f["evidence"] = json!([{"point": "P9"}, {"point": "R1"}, {"path": "Sources/A.swift", "component": "app"}]);
        let d = read_draft(&json!({"features": [f], "unused": []}), &fx.known()).unwrap();
        assert_eq!(d.features[0].unresolved, vec!["P9".to_string(), "R1".to_string()]);
        assert_eq!(d.features[0].evidence.len(), 1);
    }

    #[test]
    fn a_feature_on_rival_evidence_alone_passes_the_checks() {
        let fx = known();
        let mut f = fj("a", "Faster scans");
        f["evidence"] = json!([{"point": "P1"}]);
        let d = read_draft(&json!({"features": [f], "unused": []}), &fx.known()).unwrap();
        let failures = check_draft(&d, &fx.known());
        assert!(!failures.iter().any(|x| x.key == "a" && x.check.contains("evidence")), "{failures:?}");
    }

    #[test]
    fn evidence_without_a_known_key_names_point() {
        let fx = known();
        let mut f = fj("a", "x");
        f["evidence"] = json!([{"x": 1}]);
        let e = read_draft(&json!({"features": [f], "unused": []}), &fx.known()).unwrap_err();
        assert_eq!(e, "features[0].evidence[0] is not a path, finding, ticket, understanding, direction or point");
    }

    #[test]
    fn rival_evidence_round_trips() {
        let e = Evidence::Rival {
            id: "P1".into(),
            rival: "DaisyDisk".into(),
            url: "https://daisydisk.com".into(),
            kind: crate::roadmap_research::PointType::Complaint,
            text: "Scans are slow".into(),
            source: "https://example.com/review".into(),
        };
        let v = serde_json::to_value(&e).unwrap();
        assert_eq!(v["type"], "rival");
        assert_eq!(v["id"], "P1");
        assert_eq!(v["rival"], "DaisyDisk");
        assert_eq!(v["url"], "https://daisydisk.com");
        assert_eq!(v["kind"], "complaint");
        assert_eq!(serde_json::from_value::<Evidence>(v).unwrap(), e);
    }

    #[test]
    fn notes_round_trip() {
        for (n, tag) in [
            (Note::ResearchFailed { reason: "stalled".into() }, "research_failed"),
            (Note::NoRivals, "no_rivals"),
            (Note::PointsLeftOut { count: 3 }, "points_left_out"),
        ] {
            let v = serde_json::to_value(&n).unwrap();
            assert_eq!(v["kind"], tag);
            assert_eq!(serde_json::from_value::<Note>(v).unwrap(), n);
        }
    }

    #[test]
    fn read_draft_turns_evidence_into_words() {
        let fx = known();
        let mut f = fj("a", "Find big folders");
        f["components"] = json!(["app", "cli"]);
        f["evidence"] = json!([
            {"finding": "sec-1"},
            {"ticket": "STORY-1"},
            {"understanding": "u-1"},
            {"path": "Sources/A.swift:12", "component": "app"},
            {"path": "main.rs"},
            {"direction": true}
        ]);
        let v = json!({"features": [f], "unused": [{"finding": "ux-1", "reason": "later"}]});
        let d = read_draft(&v, &fx.known()).unwrap();
        let a = &d.features[0];
        assert_eq!(
            a.evidence,
            vec![
                Evidence::Finding { id: "sec-1".into(), lens: Lens::Security, title: "Deletes without asking".into() },
                Evidence::Ticket { id: "STORY-1".into(), title: "Sort by size".into() },
                Evidence::Understanding { id: "u-1".into(), text: "No way to find big folders".into() },
                Evidence::Path { component: "app".into(), path: "Sources/A.swift".into() },
                Evidence::Path { component: "cli".into(), path: "main.rs".into() },
                Evidence::Direction,
            ]
        );
        assert!(a.unresolved.is_empty());
        assert_eq!((a.key.as_str(), a.title.as_str()), ("a", "Find big folders"));
        assert_eq!((a.kind, a.priority, a.size, a.impact, a.horizon), (Kind::Feature, Priority::Must, Size::S, Level::High, Horizon::Next));
        assert_eq!(d.unused, vec![("ux-1".to_string(), "later".to_string())]);
        let ev = serde_json::to_value(&a.evidence[0]).unwrap();
        assert_eq!(ev["type"], "finding");
        assert_eq!(serde_json::to_value(Kind::UiUx).unwrap(), "ui_ux");
    }

    #[test]
    fn read_draft_keeps_what_does_not_resolve_as_unresolved() {
        let fx = known();
        let mut f = fj("a", "Find big folders");
        f["evidence"] = json!([{"path": "Nope.swift"}]);
        let d = read_draft(&json!({"features": [f.clone()], "unused": []}), &fx.known()).unwrap();
        assert_eq!(d.features[0].unresolved, vec!["Nope.swift"]);
        assert!(d.features[0].evidence.is_empty());
        f["evidence"] = json!([
            {"finding": "sec-9"},
            {"ticket": "STORY-9"},
            {"understanding": "u-99"},
            {"path": "../../etc/passwd", "component": "app"},
            {"path": "main.rs", "component": "app"},
            {"path": "Sources/A.swift", "component": "web"}
        ]);
        let d = read_draft(&json!({"features": [f], "unused": []}), &fx.known()).unwrap();
        assert!(d.features[0].evidence.is_empty());
        assert_eq!(
            d.features[0].unresolved,
            vec!["sec-9", "STORY-9", "u-99", "../../etc/passwd", "main.rs", "Sources/A.swift"]
        );
    }

    #[test]
    fn a_direction_evidence_needs_a_direction() {
        let mut fx = known();
        fx.direction = false;
        let mut f = fj("a", "Find big folders");
        f["evidence"] = json!([{"direction": true}]);
        let d = read_draft(&json!({"features": [f], "unused": []}), &fx.known()).unwrap();
        assert!(d.features[0].evidence.is_empty());
        assert_eq!(d.features[0].unresolved, vec!["direction"]);
    }

    #[test]
    fn read_draft_drops_missing_builds_on_and_ignores_features_past_thirty() {
        let fx = known();
        let mut f = fj("a", "Find big folders");
        f["components"] = json!(["app", "cli"]);
        f["builds_on"] = json!(["Sources/A.swift", "Nope.swift", "main.rs:3", "/etc/passwd"]);
        f["related_tickets"] = json!(["STORY-1", "STORY-9"]);
        let d = read_draft(&json!({"features": [f], "unused": []}), &fx.known()).unwrap();
        assert_eq!(d.features[0].builds_on, vec!["Sources/A.swift", "main.rs"]);
        assert_eq!(d.features[0].related_tickets, vec!["STORY-1"]);
        let many: Vec<_> = (0..40).map(|i| fj(&format!("k{i}"), &format!("t{i}"))).collect();
        let d = read_draft(&json!({"features": many, "unused": []}), &fx.known()).unwrap();
        assert_eq!(d.features.len(), FEATURES_MAX);
        let long = fj("a", &"x".repeat(100));
        let d = read_draft(&json!({"features": [long], "unused": []}), &fx.known()).unwrap();
        assert_eq!(d.features[0].title.chars().count(), 100);
    }

    #[test]
    fn read_draft_names_the_bad_key_and_the_allowed_values() {
        let fx = known();
        let k = fx.known();
        let with = |key: &str, val: Value| {
            let mut f = fj("a", "Find big folders");
            f[key] = val;
            read_draft(&json!({"features": [fj("z", "Other"), f], "unused": []}), &k).unwrap_err()
        };
        assert_eq!(with("priority", json!("urgent")), "features[1].priority is not must, should or could");
        assert_eq!(
            with("kind", json!("epic")),
            "features[1].kind is not feature, code, ui_ux, docs, security, performance or quality"
        );
        assert_eq!(with("size", json!("XL")), "features[1].size is not S, M or L");
        assert_eq!(with("impact", json!("huge")), "features[1].impact is not high, medium or low");
        assert_eq!(with("horizon", json!("soon")), "features[1].horizon is not now, next or later");
        assert_eq!(with("title", json!(5)), "features[1].title is not a text");
        assert_eq!(with("key", json!("  ")), "features[1].key is empty");
        assert_eq!(with("components", json!([3])), "features[1].components[0] is not a text");
        assert_eq!(with("evidence", json!(["Sources/A.swift"])), "features[1].evidence[0] is not a path, finding, ticket, understanding, direction or point");
        assert_eq!(with("evidence", json!([{"finding": 3}])), "features[1].evidence[0].finding is not a text");
        assert_eq!(with("evidence", json!([{"direction": "yes"}])), "features[1].evidence[0].direction is not true or false");
        assert_eq!(with("evidence", Value::Null), "features[1].evidence is missing");
        assert_eq!(
            read_draft(&json!({"features": [], "unused": [{"finding": "sec-1"}]}), &k).unwrap_err(),
            "unused[0].reason is missing"
        );
    }

    /// A clean draft feature: evidence a path of `app`, horizon next.
    fn df(key: &str, title: &str) -> DraftFeature {
        DraftFeature {
            key: key.into(),
            title: title.into(),
            kind: Kind::Feature,
            what: "w".into(),
            why: "y".into(),
            evidence: vec![Evidence::Path { component: "app".into(), path: "Sources/A.swift".into() }],
            unresolved: Vec::new(),
            builds_on: Vec::new(),
            priority: Priority::Should,
            size: Size::M,
            impact: Level::Medium,
            horizon: Horizon::Next,
            components: vec!["app".into()],
            depends_on: Vec::new(),
            related_tickets: Vec::new(),
        }
    }

    /// A draft of these features that explains every finding of `known()` in `unused`.
    fn draft(features: Vec<DraftFeature>) -> Draft {
        let unused = ["sec-1", "sec-2", "ux-1"].iter().map(|id| (id.to_string(), "later".to_string())).collect();
        Draft { features, unused, unused_points: Vec::new() }
    }

    fn fails(d: &Draft, fx: &Fx) -> Vec<(String, String)> {
        check_draft(d, &fx.known()).into_iter().map(|f| (f.key, f.check)).collect()
    }

    fn one(key: &str, check: &str) -> Vec<(String, String)> {
        vec![(key.to_string(), check.to_string())]
    }

    #[test]
    fn a_clean_draft_has_no_failure() {
        let fx = known();
        let mut b = fj("b", "Find duplicates");
        b["depends_on"] = json!(["a", "f-1"]);
        b["horizon"] = json!("later");
        b["evidence"] = json!([{"finding": "sec-1"}, {"path": "Nope.swift"}]);
        let v = json!({
            "features": [fj("a", "Find big folders"), b],
            "unused": [{"finding": "sec-2", "reason": "minor"}, {"finding": "ux-1", "reason": "later"}]
        });
        let d = read_draft(&v, &fx.known()).unwrap();
        assert_eq!(check_draft(&d, &fx.known()), Vec::new());
    }

    #[test]
    fn every_rule_of_the_table_fails_with_its_words() {
        let fx = known();
        // duplicate key: once, under the key
        let d = draft(vec![df("a", "One"), df("a", "Two")]);
        assert_eq!(fails(&d, &fx), one("a", "two features share the key \"a\""));
        // empty title, what or why
        for field in ["title", "what", "why"] {
            let mut f = df("a", "One");
            match field {
                "title" => f.title.clear(),
                "what" => f.what.clear(),
                _ => f.why.clear(),
            }
            assert_eq!(fails(&draft(vec![f]), &fx), one("a", &format!("{field} is empty")));
        }
        // title over 80 characters
        assert_eq!(fails(&draft(vec![df("a", &"x".repeat(80))]), &fx), Vec::new());
        assert_eq!(
            fails(&draft(vec![df("a", &"x".repeat(81))]), &fx),
            one("a", "the title is longer than 80 characters")
        );
        // no evidence resolved
        let mut f = df("a", "One");
        f.evidence.clear();
        f.unresolved = vec!["Nope.swift".into(), "sec-9".into()];
        assert_eq!(fails(&draft(vec![f]), &fx), one("a", "no evidence that exists (Nope.swift, sec-9)"));
        // unknown component, or none
        let mut f = df("a", "One");
        f.components.push("web".into());
        assert_eq!(fails(&draft(vec![f]), &fx), one("a", "\"web\" is not a component of this project"));
        let mut f = df("a", "One");
        f.components.clear();
        assert_eq!(fails(&draft(vec![f]), &fx), one("a", "names no component"));
        // unknown dependency
        let mut f = df("a", "One");
        f.depends_on = vec!["zz".into()];
        assert_eq!(fails(&draft(vec![f]), &fx), one("a", "depends on \"zz\", which is not a feature"));
        // dependency cycle, named from each feature on it
        let (mut a, mut b) = (df("a", "One"), df("b", "Two"));
        a.depends_on = vec!["b".into()];
        b.depends_on = vec!["a".into()];
        assert_eq!(
            fails(&draft(vec![a, b]), &fx),
            vec![
                ("a".to_string(), "depends on itself through a → b → a".to_string()),
                ("b".to_string(), "depends on itself through b → a → b".to_string()),
            ]
        );
        let mut a = df("a", "One");
        a.depends_on = vec!["a".into()];
        assert_eq!(fails(&draft(vec![a]), &fx), one("a", "depends on itself through a → a"));
        // earlier horizon than a dependency, in the draft or on the roadmap
        let (mut a, mut b) = (df("a", "One"), df("b", "Two"));
        a.horizon = Horizon::Now;
        a.depends_on = vec!["b".into()];
        b.horizon = Horizon::Later;
        assert_eq!(
            fails(&draft(vec![a, b]), &fx),
            one("a", "is planned for now but depends on \"b\", planned for later")
        );
        let mut a = df("a", "One");
        a.depends_on = vec!["f-1".into()];
        assert_eq!(
            fails(&draft(vec![a]), &fx),
            one("a", "is planned for next but depends on \"f-1\", planned for later")
        );
        // title equals a Board ticket's
        assert_eq!(fails(&draft(vec![df("a", "Sort by size")]), &fx), one("a", "repeats the ticket STORY-1"));
        // title equals a dropped feature's
        assert_eq!(fails(&draft(vec![df("a", "Export PDF")]), &fx), one("a", "the user dropped \"Export PDF\""));
        // title equals a roadmap feature's or another draft's (the later one repeats)
        assert_eq!(
            fails(&draft(vec![df("a", "Scan progress")]), &fx),
            one("a", "repeats the feature \"Scan progress\"")
        );
        assert_eq!(
            fails(&draft(vec![df("a", "Big folders"), df("b", "Big Folders")]), &fx),
            one("b", "repeats the feature \"Big folders\"")
        );
        // slug taken in one of its components
        let mut fx2 = known();
        let slug = crate::features::feature_slug("Find duplicates");
        let cli = fx2.comps[1].root.clone();
        fx2.taken = Box::new(move |root, s| root == cli && s == slug);
        let mut f = df("a", "Find duplicates");
        f.components = vec!["app".into(), "cli".into()];
        assert_eq!(
            fails(&draft(vec![f]), &fx2),
            one("a", "a feature named \"Find duplicates\" already exists in cli")
        );
        // a finding neither used nor in unused
        let mut d = draft(vec![df("a", "One")]);
        d.unused.retain(|(id, _)| id != "ux-1");
        assert_eq!(fails(&d, &fx), one("", "the finding ux-1 is neither used nor explained"));
        // an unused id that is no finding
        let mut d = draft(vec![df("a", "One")]);
        d.unused.push(("nope".into(), "r".into()));
        assert_eq!(fails(&d, &fx), one("", "\"nope\" is not a finding"));
        // several rules for one feature: in the table's order, then the draft's
        let mut f = df("a", "Sort by size");
        f.what.clear();
        f.components.clear();
        let mut d = draft(vec![f]);
        d.unused.pop();
        assert_eq!(
            fails(&d, &fx),
            vec![
                ("a".to_string(), "what is empty".to_string()),
                ("a".to_string(), "names no component".to_string()),
                ("a".to_string(), "repeats the ticket STORY-1".to_string()),
                (String::new(), "the finding ux-1 is neither used nor explained".to_string()),
            ]
        );
    }

    #[test]
    fn titles_are_compared_without_case_and_punctuation() {
        let fx = known();
        assert_eq!(fails(&draft(vec![df("a", "sort by size!")]), &fx), one("a", "repeats the ticket STORY-1"));
        assert_eq!(fails(&draft(vec![df("a", "  export, PDF.")]), &fx), one("a", "the user dropped \"Export PDF\""));
        assert_eq!(
            fails(&draft(vec![df("a", "SCAN-progress")]), &fx),
            one("a", "repeats the feature \"Scan progress\"")
        );
    }

    #[test]
    fn read_challenge_drops_exists_at_paths_that_do_not_exist() {
        let fx = known();
        let left: Vec<_> = (0..7)
            .map(|i| json!({"title": format!("m{i}"), "what": "w", "evidence": "Sources/A.swift"}))
            .collect();
        let v = json!({
            "features": [
                {"key": "a", "verdict": "drop", "reason": "Already there",
                 "exists_at": ["Sources/A.swift", "Nope.swift", "../../etc/passwd", "/etc/passwd", "main.rs:4", "Sources/A.swift:9"],
                 "duplicates": ""},
                {"key": "zz", "verdict": "keep", "reason": "fine", "exists_at": [], "duplicates": "STORY-1"}
            ],
            "left_out": left
        });
        let c = read_challenge(&v, &fx.known()).unwrap();
        assert_eq!(
            c.opinions,
            vec![
                Opinion {
                    key: "a".into(),
                    verdict: Verdict::Drop,
                    reason: "Already there".into(),
                    exists_at: vec!["Sources/A.swift".into(), "main.rs".into()],
                    duplicates: String::new(),
                },
                Opinion {
                    key: "zz".into(),
                    verdict: Verdict::Keep,
                    reason: "fine".into(),
                    exists_at: Vec::new(),
                    duplicates: "STORY-1".into(),
                },
            ]
        );
        assert_eq!(c.left_out.len(), LEFT_OUT_MAX);
        assert_eq!(
            c.left_out[0],
            Missing { title: "m0".into(), what: "w".into(), evidence: "Sources/A.swift".into() }
        );
        let bad = json!({"features": [{"key": "a", "verdict": "maybe", "reason": "r", "exists_at": [], "duplicates": ""}], "left_out": []});
        assert_eq!(
            read_challenge(&bad, &fx.known()).unwrap_err(),
            "features[0].verdict is not keep, change or drop"
        );
        assert_eq!(read_challenge(&json!({"left_out": []}), &fx.known()).unwrap_err(), "features is missing");
    }

    /// A draft feature with only the keys that are required.
    fn minimal(key: &str, title: &str) -> Value {
        json!({
            "key": key, "title": title, "kind": "feature", "what": "w", "why": "y",
            "evidence": [{"path": "Sources/A.swift", "component": "app"}],
            "priority": "must", "size": "S", "impact": "high", "horizon": "next", "components": ["app"]
        })
    }

    #[test]
    fn a_block_may_leave_out_its_empty_lists() {
        let fx = known();
        let k = fx.known();
        let full = read_draft(&json!({"features": [fj("a", "Find big folders")], "unused": []}), &k).unwrap();
        let d = read_draft(&json!({"features": [minimal("a", "Find big folders")]}), &k).unwrap();
        assert_eq!(d, full);
        let nulls = json!({"features": [minimal("a", "Find big folders")], "unused": null});
        assert_eq!(read_draft(&nulls, &k).unwrap(), full);
        let (r, answers) = read_ruling(&json!({"features": [minimal("a", "Find big folders")]}), &k).unwrap();
        assert_eq!((r, answers), (full, Vec::new()));
        let c = read_challenge(&json!({"features": [{"key": "a", "verdict": "keep", "reason": "fine"}]}), &k).unwrap();
        assert_eq!(
            c,
            Challenge {
                opinions: vec![Opinion {
                    key: "a".into(),
                    verdict: Verdict::Keep,
                    reason: "fine".into(),
                    exists_at: Vec::new(),
                    duplicates: String::new(),
                }],
                left_out: Vec::new(),
            }
        );
        // present with the wrong type: still an error that names the key
        let with = |key: &str, val: Value| {
            let mut f = minimal("a", "Find big folders");
            f[key] = val;
            read_draft(&json!({"features": [f]}), &k).unwrap_err()
        };
        assert_eq!(with("depends_on", json!(3)), "features[0].depends_on is not a list");
        assert_eq!(with("builds_on", json!("Sources/A.swift")), "features[0].builds_on is not a list");
        assert_eq!(with("related_tickets", json!({})), "features[0].related_tickets is not a list");
        assert_eq!(with("depends_on", json!([1])), "features[0].depends_on[0] is not a text");
        assert_eq!(
            read_draft(&json!({"features": [], "unused": 3}), &k).unwrap_err(),
            "unused is not a list"
        );
        let op = |key: &str, val: Value| {
            let mut o = json!({"key": "a", "verdict": "keep", "reason": "fine"});
            o[key] = val;
            read_challenge(&json!({"features": [o]}), &k).unwrap_err()
        };
        assert_eq!(op("exists_at", json!("Sources/A.swift")), "features[0].exists_at is not a list");
        assert_eq!(op("duplicates", json!(3)), "features[0].duplicates is not a text");
        assert_eq!(
            read_challenge(&json!({"features": [], "left_out": {}}), &k).unwrap_err(),
            "left_out is not a list"
        );
        // the required lists stay required
        for key in ["evidence", "components"] {
            let mut f = minimal("a", "Find big folders");
            f.as_object_mut().unwrap().remove(key);
            assert_eq!(
                read_draft(&json!({"features": [f]}), &k).unwrap_err(),
                format!("features[0].{key} is missing")
            );
        }
    }

    #[test]
    fn a_draft_key_that_looks_like_a_roadmap_id_is_refused() {
        let fx = known();
        let k = fx.known();
        assert_eq!(
            read_draft(&json!({"features": [minimal("a", "One"), minimal("f-12", "Two")]}), &k).unwrap_err(),
            "features[1].key \"f-12\" looks like a roadmap id; use another key"
        );
        for fine in ["f-", "f-x", "ff-1", "f-1a", "F-1", "TIDE-9"] {
            assert!(read_draft(&json!({"features": [minimal(fine, "One")]}), &k).is_ok(), "{fine}");
        }
    }

    #[test]
    fn a_draft_key_that_is_a_feature_id_is_refused() {
        let mut fx = known();
        fx.roadmap = vec![feature("TIDE-3", "Scan progress", Horizon::Later)];
        fx.dropped = vec![feature("TIDE-4", "Export PDF", Horizon::Next)];
        let k = fx.known();
        for id in ["TIDE-3", "TIDE-4"] {
            assert_eq!(
                read_draft(&json!({"features": [minimal(id, "One")]}), &k).unwrap_err(),
                format!("features[0].key \"{id}\" looks like a roadmap id; use another key")
            );
        }
    }

    #[test]
    fn a_cycle_of_three_is_named_along_its_way() {
        let fx = known();
        let (mut a, mut b, mut c) = (df("a", "One"), df("b", "Two"), df("c", "Three"));
        a.depends_on = vec!["b".into()];
        b.depends_on = vec!["c".into()];
        c.depends_on = vec!["a".into()];
        let f = fails(&draft(vec![a, b, c]), &fx);
        assert_eq!(f[0], ("a".to_string(), "depends on itself through a → b → c → a".to_string()));
        assert_eq!(f.len(), 3);
    }

    #[test]
    fn read_ruling_reads_the_draft_and_the_answers() {
        let fx = known();
        let v = json!({
            "features": [fj("a", "Find big folders")],
            "unused": [{"finding": "sec-1", "reason": "r"}],
            "answers": [
                {"key": "a", "answer": "rejected", "reason": "Only a stub"},
                {"key": "b", "answer": "accepted", "reason": "Fair"}
            ]
        });
        let (d, answers) = read_ruling(&v, &fx.known()).unwrap();
        assert_eq!(d, read_draft(&v, &fx.known()).unwrap());
        assert_eq!(
            answers,
            vec![
                Answer { key: "a".into(), accepted: false, reason: "Only a stub".into() },
                Answer { key: "b".into(), accepted: true, reason: "Fair".into() },
            ]
        );
        let (_, none) = read_ruling(&json!({"features": [], "unused": []}), &fx.known()).unwrap();
        assert!(none.is_empty());
        let bad = json!({"features": [], "unused": [], "answers": [{"key": "a", "answer": "maybe", "reason": "r"}]});
        assert_eq!(read_ruling(&bad, &fx.known()).unwrap_err(), "answers[0].answer is not accepted or rejected");
        let bad = json!({"features": [], "unused": [], "answers": "none"});
        assert_eq!(read_ruling(&bad, &fx.known()).unwrap_err(), "answers is not a list");
    }

    fn uses(mut f: DraftFeature, finding: &str) -> DraftFeature {
        let fi = known().findings.iter().find(|x| x.id == finding).cloned().unwrap();
        f.evidence = vec![Evidence::Finding { id: fi.id, lens: fi.lens, title: fi.title }];
        f
    }

    fn titles(s: &Settled) -> Vec<&str> {
        s.features.iter().map(|f| f.title.as_str()).collect()
    }

    #[test]
    fn settle_leaves_out_a_failing_feature_and_then_its_dependent() {
        let fx = known();
        let mut b = df("b", "Find duplicates");
        b.depends_on = vec!["a".into()];
        let mut c = df("c", "Free space chart");
        c.depends_on = vec!["b".into()];
        let d = draft(vec![df("a", "Sort by size"), b, c, df("e", "Quick look")]);
        let mut asked = Vec::new();
        let s = settle(d, &[], None, &fx.known(), &mut |k| {
            asked.push(k);
            Ok(vec!["TIDE-1".to_string()])
        })
        .unwrap();
        assert_eq!(titles(&s), vec!["Quick look"]);
        assert_eq!(
            s.left_out,
            vec![
                LeftOut { title: "Sort by size".into(), check: "repeats the ticket STORY-1".into() },
                LeftOut { title: "Find duplicates".into(), check: "depends on \"a\", which is not a feature".into() },
                LeftOut { title: "Free space chart".into(), check: "depends on \"b\", which is not a feature".into() },
            ]
        );
        // Ids only for what is kept, reserved in one call.
        assert_eq!(asked, vec![1]);
    }

    #[test]
    fn settle_puts_an_unexplained_finding_in_unused_with_no_reason_given() {
        let fx = known();
        // `a` uses sec-1 (also in unused: removed there); `x` uses ux-1 but is left out.
        let d = Draft {
            features: vec![uses(df("a", "Confirm deletes"), "sec-1"), uses(df("x", "Sort by size"), "ux-1")],
            unused: vec![
                ("sec-1".into(), "dup".into()),
                ("sec-2".into(), "not now".into()),
                ("sec-2".into(), "again".into()),
                ("nope".into(), "r".into()),
            ],
            unused_points: Vec::new(),
        };
        let s = settle(d, &[], None, &fx.known(), &mut seq(1)).unwrap();
        assert_eq!(titles(&s), vec!["Confirm deletes"]);
        let unused: Vec<_> = s.unused.iter().map(|u| (u.finding.id.as_str(), u.reason.as_str())).collect();
        assert_eq!(unused, vec![("sec-2", "not now"), ("ux-1", "no reason given")]);
        assert_eq!(s.unused[1].finding, fx.findings[2]);
    }

    fn opinion(key: &str, verdict: Verdict, exists_at: &[&str], duplicates: &str) -> Opinion {
        Opinion {
            key: key.into(),
            verdict,
            reason: "Already there".into(),
            exists_at: exists_at.iter().map(|p| p.to_string()).collect(),
            duplicates: duplicates.into(),
        }
    }

    #[test]
    fn settle_keeps_munazirs_rejected_objection_on_the_feature() {
        let fx = known();
        let d = draft(vec![df("a", "One"), df("b", "Two"), df("c", "Three")]);
        let challenge = Challenge {
            opinions: vec![
                opinion("a", Verdict::Drop, &["Sources/A.swift"], ""),
                opinion("b", Verdict::Change, &[], "STORY-1"),
                opinion("c", Verdict::Drop, &[], ""),
                opinion("gone", Verdict::Drop, &[], ""),
            ],
            left_out: Vec::new(),
        };
        let answers = vec![
            Answer { key: "a".into(), accepted: false, reason: "Only a stub".into() },
            Answer { key: "c".into(), accepted: false, reason: "Users asked".into() },
        ];
        let s = settle(d, &answers, Some(&challenge), &fx.known(), &mut seq(1)).unwrap();
        let a = &s.features[0];
        assert_eq!(
            a.objections,
            vec![Objection {
                kind: ObjectionKind::ExistsAt,
                munazir: "Already there".into(),
                paths: vec!["Sources/A.swift".into()],
                other: String::new(),
                answer: "Only a stub".into(),
            }]
        );
        assert!(a.exists_warning);
        let b = &s.features[1];
        assert_eq!(b.objections.len(), 1);
        assert_eq!(b.objections[0].kind, ObjectionKind::Duplicates);
        assert_eq!(b.objections[0].other, "STORY-1");
        assert_eq!(b.objections[0].answer, "Bahes gave no answer.");
        assert!(!b.exists_warning);
        let c = &s.features[2];
        assert_eq!((c.objections[0].kind, c.objections[0].answer.as_str()), (ObjectionKind::Drop, "Users asked"));
        assert!(!c.exists_warning);
    }

    #[test]
    fn an_accepted_objection_is_not_shown() {
        let fx = known();
        let d = draft(vec![df("a", "One"), df("b", "Two")]);
        let challenge = Challenge {
            opinions: vec![opinion("a", Verdict::Drop, &["Sources/A.swift"], "STORY-1"), opinion("b", Verdict::Keep, &[], "")],
            left_out: Vec::new(),
        };
        let answers = vec![Answer { key: "a".into(), accepted: true, reason: "Fair".into() }];
        let s = settle(d.clone(), &answers, Some(&challenge), &fx.known(), &mut seq(1)).unwrap();
        assert_eq!(titles(&s), vec!["One", "Two"]);
        assert!(s.features.iter().all(|f| f.objections.is_empty() && !f.exists_warning));
        let s = settle(d, &[], None, &fx.known(), &mut seq(1)).unwrap();
        assert_eq!(titles(&s), vec!["One", "Two"]);
        assert!(s.features.iter().all(|f| f.objections.is_empty() && !f.exists_warning));
    }

    #[test]
    fn settle_takes_reserved_ids() {
        let fx = known();
        let mut b = df("b", "Two");
        b.depends_on = vec!["a".into()];
        let mut c = df("c", "Three");
        c.depends_on = vec!["b".into(), "f-1".into()];
        c.horizon = Horizon::Later;
        let mut asked = Vec::new();
        let mut counter = seq(7);
        let s = settle(draft(vec![df("a", "One"), b, c]), &[], None, &fx.known(), &mut |k| {
            asked.push(k);
            counter(k)
        })
        .unwrap();
        // Three new features, three reserved ids in the draft's order, from one call.
        assert_eq!(s.features.iter().map(|f| f.id.as_str()).collect::<Vec<_>>(), vec!["TIDE-7", "TIDE-8", "TIDE-9"]);
        assert_eq!(asked, vec![3]);
        // Keys become the reserved ids; an old `f-<n>` on the roadmap stays as it is.
        assert_eq!(s.features[1].depends_on, vec!["TIDE-7"]);
        assert_eq!(s.features[2].depends_on, vec!["TIDE-8", "f-1"]);
    }

    #[test]
    fn settle_refuses_when_the_ids_cannot_be_reserved() {
        let fx = known();
        let failing = settle(draft(vec![df("a", "One")]), &[], None, &fx.known(), &mut |_| Err("db is locked".into()));
        assert_eq!(failing.unwrap_err(), "db is locked");
        let short = settle(draft(vec![df("a", "One"), df("b", "Two")]), &[], None, &fx.known(), &mut |_| Ok(vec!["TIDE-1".into()]));
        assert_eq!(short.unwrap_err(), "1 feature ids were reserved for 2 features.");
    }

    #[test]
    fn settle_turns_keys_into_ids() {
        let fx = known();
        let mut b = df("b", "Two");
        b.depends_on = vec!["a".into(), "f-1".into(), "a".into(), "f-1".into()];
        b.horizon = Horizon::Later;
        b.builds_on = vec!["Sources/A.swift".into()];
        b.related_tickets = vec!["STORY-1".into()];
        let s = settle(draft(vec![df("a", "One"), b]), &[], None, &fx.known(), &mut seq(4)).unwrap();
        assert_eq!(s.features.iter().map(|f| f.id.as_str()).collect::<Vec<_>>(), vec!["TIDE-4", "TIDE-5"]);
        assert_eq!(s.features[1].depends_on, vec!["TIDE-4", "f-1"]);
        let f = &s.features[1];
        assert_eq!((f.title.as_str(), f.what.as_str(), f.why.as_str()), ("Two", "w", "y"));
        assert_eq!((f.kind, f.priority, f.size, f.impact, f.horizon), (Kind::Feature, Priority::Should, Size::M, Level::Medium, Horizon::Later));
        assert_eq!(f.evidence, df("b", "Two").evidence);
        assert_eq!(f.builds_on, vec!["Sources/A.swift"]);
        assert_eq!(f.related_tickets, vec!["STORY-1"]);
        assert_eq!(f.components, vec!["app"]);
        assert!(s.features.iter().all(|f| f.decision == Decision::Undecided
            && f.fresh
            && f.yours.is_empty()
            && !f.by_user));
        assert!(s.left_out.is_empty());
    }

    #[test]
    fn settle_of_an_empty_draft_is_empty_and_every_finding_is_unused() {
        let fx = known();
        let mut asked = 0;
        let empty = Draft { features: Vec::new(), unused: Vec::new(), unused_points: Vec::new() };
        let s = settle(empty, &[], None, &fx.known(), &mut |_| {
            asked += 1;
            Ok(Vec::new())
        })
        .unwrap();
        assert!(s.features.is_empty() && s.left_out.is_empty());
        assert_eq!(s.unused.iter().map(|u| u.finding.clone()).collect::<Vec<_>>(), fx.findings);
        assert!(s.unused.iter().all(|u| u.reason == "no reason given"));
        // Nothing kept: no number taken.
        assert_eq!(asked, 0);
    }

    #[test]
    fn a_repeat_survives_when_the_earlier_twin_is_left_out() {
        let fx = known();
        let mut a = df("a", "Big folders");
        a.evidence.clear();
        let s = settle(draft(vec![a, df("b", "Big folders")]), &[], None, &fx.known(), &mut seq(1)).unwrap();
        assert_eq!(s.features.iter().map(|f| (f.id.as_str(), f.title.as_str())).collect::<Vec<_>>(), vec![("TIDE-1", "Big folders")]);
        assert_eq!(s.left_out, vec![LeftOut { title: "Big folders".into(), check: "no evidence that exists".into() }]);
        // a repeat of a roadmap feature's title is left out at once
        let s = settle(draft(vec![df("a", "Scan progress")]), &[], None, &fx.known(), &mut seq(1)).unwrap();
        assert!(s.features.is_empty());
        assert_eq!(s.left_out[0].check, "repeats the feature \"Scan progress\"");
    }

    #[test]
    fn of_two_fine_twins_the_first_survives() {
        let fx = known();
        let mut b = df("b", "Big Folders!");
        b.what = "other".into();
        let s = settle(draft(vec![df("a", "Big folders"), b]), &[], None, &fx.known(), &mut seq(1)).unwrap();
        assert_eq!(titles(&s), vec!["Big folders"]);
        assert_eq!(s.features[0].what, "w");
        assert_eq!(
            s.left_out,
            vec![LeftOut { title: "Big Folders!".into(), check: "repeats the feature \"Big folders\"".into() }]
        );
    }

    #[test]
    fn an_objection_with_a_path_and_a_duplicate_is_one_exists_at() {
        let fx = known();
        let challenge = Challenge {
            opinions: vec![opinion("a", Verdict::Change, &["Sources/A.swift"], "STORY-1")],
            left_out: Vec::new(),
        };
        let answers = vec![Answer { key: "a".into(), accepted: false, reason: "Only a stub".into() }];
        let s = settle(draft(vec![df("a", "One")]), &answers, Some(&challenge), &fx.known(), &mut seq(1)).unwrap();
        assert_eq!(
            s.features[0].objections,
            vec![Objection {
                kind: ObjectionKind::ExistsAt,
                munazir: "Already there".into(),
                paths: vec!["Sources/A.swift".into()],
                other: "STORY-1".into(),
                answer: "Only a stub".into(),
            }]
        );
        assert!(s.features[0].exists_warning);
    }

    fn plain(id: &str, title: &str) -> Feature {
        Feature { decision: Decision::Undecided, ..feature(id, title, Horizon::Next) }
    }

    fn ids(features: &[Feature]) -> Vec<&str> {
        features.iter().map(|f| f.id.as_str()).collect()
    }

    fn unfresh(f: &Feature) -> Feature {
        Feature { fresh: false, ..f.clone() }
    }

    #[test]
    fn take_replaces_only_what_the_user_has_not_decided() {
        let mut edited = plain("f-3", "Three");
        edited.yours = vec!["title".into()];
        let mut by_user = plain("f-5", "Five");
        by_user.by_user = true;
        by_user.fresh = true;
        let mut r = Roadmap {
            features: vec![
                feature("f-1", "One", Horizon::Now),
                plain("f-2", "Two"),
                edited,
                Feature { decision: Decision::Dropped, ..plain("f-4", "Four") },
                by_user,
            ],
            next_n: 8,
            ..Roadmap::default()
        };
        let before: Vec<Feature> = r.features.iter().map(unfresh).collect();
        let new = Settled {
            features: vec![Feature { fresh: true, ..plain("f-6", "Six") }, Feature { fresh: true, ..plain("f-7", "Seven") }],
            left_out: vec![LeftOut { title: "x".into(), check: "c".into() }],
            unused: Vec::new(),
            unused_points: Vec::new(),
        };
        take(&mut r, new, vec![Note::FindingsLeftOut { count: 2 }], "Go mobile", 99);
        assert_eq!(ids(&r.features), vec!["f-1", "f-3", "f-4", "f-5", "f-6", "f-7"]);
        for (i, old) in [(0, 0), (1, 2), (2, 3), (3, 4)] {
            assert_eq!(r.features[i], before[old]);
        }
        assert!(r.features[4].fresh && r.features[5].fresh);
        assert_eq!(r.left_out.len(), 1);
        assert_eq!(r.notes, vec![Note::FindingsLeftOut { count: 2 }]);
        assert_eq!((r.direction.as_str(), r.generated_ms), ("Go mobile", 99));
    }

    #[test]
    fn take_of_nothing_keeps_the_roadmap_and_says_so() {
        let mut r = Roadmap {
            features: vec![feature("f-1", "One", Horizon::Now), plain("f-2", "Two")],
            unused: vec![Unused { finding: fnd("sec-1", Lens::Security, "S"), reason: "r".into() }],
            ..Roadmap::default()
        };
        let note = Note::NotChallenged { reason: "Munazir failed".into() };
        let empty = Settled { features: Vec::new(), left_out: Vec::new(), unused: Vec::new(), unused_points: Vec::new() };
        take(&mut r, empty, vec![note.clone()], "", 5);
        assert_eq!(ids(&r.features), vec!["f-1"]);
        assert!(r.unused.is_empty());
        assert_eq!(r.notes, vec![note]);
        assert_eq!(r.generated_ms, 5);
    }

    #[test]
    fn take_drops_a_dependency_on_a_feature_that_went_away() {
        let mut keeper = feature("f-1", "One", Horizon::Now);
        keeper.depends_on = vec!["f-2".into(), "f-3".into(), "f-6".into()];
        let mut gone = Feature { decision: Decision::Dropped, ..plain("f-4", "Four") };
        gone.depends_on = vec!["f-2".into(), "f-3".into()];
        let mut r = Roadmap {
            features: vec![keeper, plain("f-2", "Two"), feature("f-3", "Three", Horizon::Now), gone.clone()],
            ..Roadmap::default()
        };
        let s = Settled { features: vec![plain("f-6", "Six")], left_out: Vec::new(), unused: Vec::new(), unused_points: Vec::new() };
        take(&mut r, s, Vec::new(), "", 1);
        assert_eq!(r.features[0].depends_on, vec!["f-3", "f-6"]);
        // a dropped feature loses exactly the id that went away, and nothing else changes
        assert_eq!(ids(&r.features), vec!["f-1", "f-3", "f-4", "f-6"]);
        assert_eq!(r.features[2], Feature { depends_on: vec!["f-3".into()], ..gone });
    }

    #[test]
    fn take_leaves_the_old_counter_alone() {
        let mut r = Roadmap { features: vec![feature("f-1", "One", Horizon::Now)], next_n: 2, ..Roadmap::default() };
        let s = Settled { features: vec![plain("TIDE-5", "Five"), plain("f-6", "Six")], left_out: Vec::new(), unused: Vec::new(), unused_points: Vec::new() };
        take(&mut r, s, Vec::new(), "", 1);
        assert_eq!(r.next_n, 2);
        assert_eq!(ids(&r.features), vec!["f-1", "TIDE-5", "f-6"]);
    }

    #[test]
    fn a_roadmap_without_the_old_counter_reads() {
        let mut v = serde_json::to_value(Roadmap { features: vec![plain("TIDE-3", "Three")], ..Roadmap::default() }).unwrap();
        v.as_object_mut().unwrap().remove("next_n");
        let r: Roadmap = serde_json::from_value(v).unwrap();
        assert_eq!((r.next_n, ids(&r.features)), (0, vec!["TIDE-3"]));
    }

    #[test]
    fn add_by_hand_takes_one() {
        let mut r = Roadmap { features: vec![plain("f-1", "One")], next_n: 2, ..Roadmap::default() };
        let mut calls = 0;
        let id = add_by_hand(&mut r, "Mine", "", &mut || {
            calls += 1;
            Ok("TIDE-12".to_string())
        })
        .unwrap();
        assert_eq!((id.as_str(), calls), ("TIDE-12", 1));
        assert_eq!(ids(&r.features), vec!["f-1", "TIDE-12"]);
        // The old counter is not used.
        assert_eq!(r.next_n, 2);
    }

    #[test]
    fn refused_add_writes_nothing() {
        let u = |f: Finding| Unused { finding: f, reason: "r".into() };
        let r0 = Roadmap {
            features: vec![plain("TIDE-1", "One")],
            unused: vec![u(fnd("ux-1", Lens::UiUx, "No progress"))],
            ..Roadmap::default()
        };
        // A refused title or a gone finding takes no number and changes nothing.
        let mut calls = 0;
        let mut counting = || -> Result<String, String> {
            calls += 1;
            Ok("TIDE-2".to_string())
        };
        let mut r = r0.clone();
        assert_eq!(add_by_hand(&mut r, "one", "", &mut counting).unwrap_err(), "Another feature has that title.");
        assert_eq!(add_by_hand(&mut r, " ", "", &mut counting).unwrap_err(), "A feature needs a title.");
        assert_eq!(add_from_finding(&mut r, "gone-1", &mut counting).unwrap_err(), "That finding is gone. Reload the roadmap.");
        assert_eq!((calls, &r), (0, &r0));
        // A counter that refuses: the refusal is the answer and the roadmap is unchanged.
        let mut refusing = || -> Result<String, String> { Err("No ticket number was reserved.".into()) };
        assert_eq!(add_by_hand(&mut r, "Two", "", &mut refusing).unwrap_err(), "No ticket number was reserved.");
        assert_eq!(add_from_finding(&mut r, "ux-1", &mut refusing).unwrap_err(), "No ticket number was reserved.");
        assert_eq!(r, r0);
    }

    #[test]
    fn decide_moves_between_decisions_and_knows_unknown_ids() {
        let mut r = Roadmap { features: vec![plain("f-1", "One")], ..Roadmap::default() };
        decide(&mut r, "f-1", Decision::Dropped).unwrap();
        decide(&mut r, "f-1", Decision::Kept).unwrap();
        assert_eq!(r.features[0].decision, Decision::Kept);
        assert_eq!(decide(&mut r, "f-9", Decision::Kept).unwrap_err(), "That feature is gone. Reload the roadmap.");
    }

    #[test]
    fn stays_and_dropped_pick_the_users_features() {
        let mut edited = plain("f-3", "Three");
        edited.yours = vec!["what".into()];
        let mut mine = plain("f-5", "Five");
        mine.by_user = true;
        let mut gone_edited = Feature { decision: Decision::Dropped, ..plain("f-6", "Six") };
        gone_edited.yours = vec!["what".into()];
        let r = Roadmap {
            features: vec![
                feature("f-1", "One", Horizon::Now),
                plain("f-2", "Two"),
                edited,
                Feature { decision: Decision::Dropped, ..plain("f-4", "Four") },
                mine,
                gone_edited,
            ],
            ..Roadmap::default()
        };
        assert_eq!(ids(&stays(&r)), vec!["f-1", "f-3", "f-5"]);
        assert_eq!(ids(&dropped(&r)), vec!["f-4", "f-6"]);
    }

    #[test]
    fn an_edit_marks_fields_and_refuses_a_taken_title() {
        let mut r = Roadmap {
            features: vec![plain("f-1", "One"), Feature { decision: Decision::Dropped, ..plain("f-2", "Two") }],
            ..Roadmap::default()
        };
        let e = FeatureEdit {
            title: Some("  New title \u{7}".into()),
            what: Some("w".into()),
            priority: Some(Priority::Must),
            size: Some(Size::L),
            horizon: Some(Horizon::Later),
        };
        edit(&mut r, "f-1", e.clone()).unwrap();
        let f = &r.features[0];
        assert_eq!((f.title.as_str(), f.what.as_str()), ("New title", "w"));
        assert_eq!((f.priority, f.size, f.horizon), (Priority::Must, Size::L, Horizon::Later));
        // "what" already was "w": not marked
        assert_eq!(f.yours, vec!["title", "priority", "size", "horizon"]);
        edit(&mut r, "f-1", FeatureEdit { title: Some("Newer".into()), ..FeatureEdit::default() }).unwrap();
        assert_eq!(r.features[0].yours, vec!["title", "priority", "size", "horizon"]);
        // the same value again adds nothing; a same-title edit of itself is fine
        edit(&mut r, "f-2", FeatureEdit { title: Some("Two".into()), size: Some(Size::M), ..FeatureEdit::default() }).unwrap();
        assert!(r.features[1].yours.is_empty());
        // refusals
        let titled = |t: &str| FeatureEdit { title: Some(t.into()), what: Some("changed".into()), ..FeatureEdit::default() };
        let snapshot = r.clone();
        assert_eq!(edit(&mut r, "f-1", titled("  ")).unwrap_err(), "A feature needs a title.");
        assert_eq!(edit(&mut r, "f-1", titled(&"x".repeat(81))).unwrap_err(), "Keep the title under 80 characters.");
        assert_eq!(edit(&mut r, "f-1", titled("two")).unwrap_err(), "Another feature has that title.");
        assert_eq!(edit(&mut r, "f-9", titled("Fine")).unwrap_err(), "That feature is gone. Reload the roadmap.");
        assert_eq!(r, snapshot);
        edit(&mut r, "f-1", titled(&"x".repeat(80))).unwrap();
    }

    #[test]
    fn a_hand_made_feature_is_kept_and_the_users() {
        let mut r = Roadmap { features: vec![plain("f-1", "One")], next_n: 2, ..Roadmap::default() };
        let mut next = one_by_one(2);
        let id = add_by_hand(&mut r, " Dark mode ", "", &mut next).unwrap();
        assert_eq!(id, "TIDE-2");
        assert_eq!(r.features[1].what, "");
        let mut empty = Roadmap::default();
        let mut next = one_by_one(1);
        assert_eq!(add_by_hand(&mut empty, "A", "", &mut next).unwrap(), "TIDE-1");
        assert_eq!(add_by_hand(&mut empty, "B", "b", &mut next).unwrap(), "TIDE-2");
        let f = &empty.features[1];
        assert_eq!((f.decision, f.by_user, f.kind), (Decision::Kept, true, Kind::Feature));
        assert_eq!((f.priority, f.size, f.impact, f.horizon), (Priority::Should, Size::M, Level::Medium, Horizon::Next));
        assert_eq!(f.evidence, vec![Evidence::User]);
        assert_eq!(f.yours, vec!["title", "what"]);
        assert_eq!(empty.next_n, 0);
        assert_eq!(add_by_hand(&mut empty, "a", "", &mut next).unwrap_err(), "Another feature has that title.");
        assert_eq!(add_by_hand(&mut empty, "", "", &mut next).unwrap_err(), "A feature needs a title.");
        assert_eq!(add_by_hand(&mut empty, &"y".repeat(81), "", &mut next).unwrap_err(), "Keep the title under 80 characters.");
        assert_eq!(empty.features.len(), 2);
        assert_eq!(add_by_hand(&mut r, "Dark mode", "x", &mut next).unwrap_err(), "Another feature has that title.");
    }

    #[test]
    fn a_finding_becomes_a_kept_feature_and_leaves_unused() {
        let u = |f: Finding| Unused { finding: f, reason: "r".into() };
        let mut r = Roadmap {
            unused: vec![u(fnd("sec-1", Lens::Security, "Deletes without asking")), u(fnd("ux-1", Lens::UiUx, "No progress"))],
            next_n: 4,
            ..Roadmap::default()
        };
        let mut next = one_by_one(4);
        let id = add_from_finding(&mut r, "ux-1", &mut next).unwrap();
        assert_eq!(id, "TIDE-4");
        assert_eq!(r.next_n, 4);
        assert_eq!(r.unused.len(), 1);
        let f = &r.features[0];
        assert_eq!((f.title.as_str(), f.what.as_str(), f.why.as_str()), ("No progress", "w", "y"));
        assert_eq!((f.kind, f.decision, f.by_user), (Kind::UiUx, Decision::Kept, false));
        assert_eq!((f.size, f.impact, f.priority, f.horizon), (Size::S, Level::High, Priority::Should, Horizon::Next));
        assert_eq!(f.components, vec!["app"]);
        assert_eq!(f.evidence, vec![Evidence::Finding { id: "ux-1".into(), lens: Lens::UiUx, title: "No progress".into() }]);
        assert!(f.yours.is_empty());
        assert_eq!(add_from_finding(&mut r, "ux-1", &mut next).unwrap_err(), "That finding is gone. Reload the roadmap.");
        assert_eq!(r.features.len(), 1);
        assert_eq!(add_from_finding(&mut r, "sec-1", &mut next).unwrap(), "TIDE-5");
        assert_eq!(r.features[1].kind, Kind::Security);
    }

    #[test]
    fn a_finding_whose_title_is_taken_gets_a_number() {
        let u = |id: &str| Unused { finding: fnd(id, Lens::Code, "Same title"), reason: "r".into() };
        let mut r = Roadmap {
            features: vec![plain("f-1", "same title")],
            unused: vec![u("code-1"), u("code-2")],
            next_n: 2,
            ..Roadmap::default()
        };
        let mut next = one_by_one(2);
        add_from_finding(&mut r, "code-1", &mut next).unwrap();
        add_from_finding(&mut r, "code-2", &mut next).unwrap();
        assert_eq!(r.features[1].title, "Same title (2)");
        assert_eq!(r.features[2].title, "Same title (3)");
    }

    #[test]
    fn order_is_priority_then_impact_then_size_then_title() {
        let f = |t: &str, p: Priority, i: Level, s: Size| Feature {
            priority: p,
            impact: i,
            size: s,
            ..feature("f-1", t, Horizon::Now)
        };
        use Level::*;
        use Priority::*;
        use Size as Sz;
        let mut v = vec![
            f("b", Could, High, Sz::S),
            f("c", Should, Low, Sz::S),
            f("a", Must, Low, Sz::L),
            f("z", Must, High, Sz::M),
            f("Y", Must, High, Sz::S),
            f("x", Must, High, Sz::S),
            f("d", Should, Medium, Sz::S),
        ];
        order(&mut v);
        let t: Vec<&str> = v.iter().map(|f| f.title.as_str()).collect();
        assert_eq!(t, vec!["x", "Y", "z", "a", "d", "c", "b"]);
    }

    #[test]
    fn of_two_opinions_for_one_key_the_first_wins() {
        let fx = known();
        let mut first = opinion("a", Verdict::Drop, &[], "");
        first.reason = "First".into();
        let mut second = opinion("a", Verdict::Change, &["Sources/A.swift"], "");
        second.reason = "Second".into();
        let challenge = Challenge { opinions: vec![first, second], left_out: Vec::new() };
        let s = settle(draft(vec![df("a", "One")]), &[], Some(&challenge), &fx.known(), &mut seq(1)).unwrap();
        let a = &s.features[0];
        assert_eq!(a.objections.len(), 1);
        assert_eq!((a.objections[0].kind, a.objections[0].munazir.as_str()), (ObjectionKind::Drop, "First"));
        assert!(!a.exists_warning);
        // a first opinion with nothing to object to wins too: no objection
        let keep = opinion("a", Verdict::Keep, &[], "");
        let drop = opinion("a", Verdict::Drop, &[], "");
        let challenge = Challenge { opinions: vec![keep, drop], left_out: Vec::new() };
        let s = settle(draft(vec![df("a", "One")]), &[], Some(&challenge), &fx.known(), &mut seq(1)).unwrap();
        assert!(s.features[0].objections.is_empty());
    }

    // ---- Plan B: drafts on the feature ----

    use crate::roadmap_tickets::TicketType;

    fn td(key: &str, title: &str) -> TicketDraft {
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

    fn placed(key: &str) -> Placed {
        Placed { key: key.into(), id: format!("S-{key}"), component: "app".into(), title: key.into() }
    }

    fn with_drafts(id: &str, drafts: Vec<TicketDraft>) -> Feature {
        Feature { tickets: drafts, ..feature(id, id, Horizon::Now) }
    }

    fn rm(features: Vec<Feature>) -> Roadmap {
        Roadmap { features, ..Roadmap::default() }
    }

    fn nothing_new() -> Settled {
        Settled { features: Vec::new(), left_out: Vec::new(), unused: Vec::new(), unused_points: Vec::new() }
    }

    #[test]
    fn a_plan_a_roadmap_file_still_loads() {
        let mut v = serde_json::to_value(feature("f-1", "One", Horizon::Now)).unwrap();
        for k in ["tickets", "tickets_left_out", "tickets_note", "tickets_failed", "tickets_unchallenged", "placed"] {
            v.as_object_mut().unwrap().remove(k);
        }
        let f: Feature = serde_json::from_value(v).unwrap();
        assert!(f.tickets.is_empty() && f.placed.is_empty() && f.tickets_left_out.is_empty());
        assert!(f.tickets_note.is_empty() && f.tickets_failed.is_empty() && !f.tickets_unchallenged);
    }

    #[test]
    fn a_feature_on_the_board_cannot_be_dropped_undecided_or_edited() {
        let mut r = rm(vec![Feature { placed: vec![placed("a")], ..feature("f-1", "One", Horizon::Now) }]);
        assert_eq!(decide(&mut r, "f-1", Decision::Dropped), Err(ON_BOARD.to_string()));
        assert_eq!(decide(&mut r, "f-1", Decision::Undecided), Err(ON_BOARD.to_string()));
        assert_eq!(decide(&mut r, "f-1", Decision::Kept), Ok(()));
        let e = FeatureEdit { what: Some("new".into()), ..FeatureEdit::default() };
        assert_eq!(edit(&mut r, "f-1", e), Err(ON_BOARD.to_string()));
        assert_eq!(r.features[0].what, "w");
        assert_eq!(r.features[0].decision, Decision::Kept);
    }

    #[test]
    fn take_keeps_an_undecided_feature_that_has_drafts() {
        let mut r = rm(vec![
            Feature { decision: Decision::Undecided, ..with_drafts("f-1", vec![td("a", "A")]) },
            Feature { decision: Decision::Undecided, ..feature("f-2", "Two", Horizon::Now) },
        ]);
        assert_eq!(stays(&r).len(), 1);
        take(&mut r, nothing_new(), Vec::new(), "", 5);
        assert_eq!(r.features.len(), 1);
        assert_eq!(r.features[0].id, "f-1");
        assert_eq!(r.features[0].tickets.len(), 1);
    }

    #[test]
    fn take_keeps_a_feature_on_the_board() {
        let mut on = Feature {
            decision: Decision::Undecided,
            placed: vec![placed("a")],
            depends_on: vec!["f-9".into()],
            ..feature("f-1", "One", Horizon::Now)
        };
        on.fresh = true;
        let mut r = rm(vec![on]);
        assert_eq!(stays(&r).len(), 1);
        take(&mut r, nothing_new(), Vec::new(), "", 5);
        assert_eq!(r.features.len(), 1);
        assert!(!r.features[0].fresh);
        assert!(r.features[0].depends_on.is_empty());
        assert_eq!(r.features[0].placed.len(), 1);
        let mut u = Feature { decision: Decision::Undecided, placed: vec![placed("a")], ..feature("f-2", "Two", Horizon::Now) };
        u.depends_on = vec!["f-1".into()];
        let mut r = rm(vec![feature("f-1", "One", Horizon::Now), u]);
        take(&mut r, nothing_new(), Vec::new(), "", 5);
        assert_eq!(r.features.len(), 2);
        assert_eq!(r.features[1].decision, Decision::Undecided);
        assert_eq!(r.features[1].depends_on, vec!["f-1".to_string()]);
    }

    #[test]
    fn writable_and_approvable_follow_the_decision_drafts_and_placed() {
        let kept_plain = feature("f-1", "One", Horizon::Now);
        let kept_drafts = with_drafts("f-2", vec![td("a", "A"), td("b", "B")]);
        let half = Feature { placed: vec![placed("a")], ..with_drafts("f-3", vec![td("a", "A2"), td("b", "B2")]) };
        let all = Feature { placed: vec![placed("a"), placed("b")], ..with_drafts("f-4", vec![td("a", "A3"), td("b", "B3")]) };
        let dropped = Feature { decision: Decision::Dropped, ..with_drafts("f-5", vec![td("a", "A4")]) };
        let undecided = Feature { decision: Decision::Undecided, ..feature("f-6", "Six", Horizon::Now) };
        let r = rm(vec![kept_plain, kept_drafts, half, all, dropped, undecided]);
        assert_eq!(writable(&r), vec!["f-1".to_string()]);
        assert_eq!(approvable(&r), vec!["f-2".to_string(), "f-3".to_string()]);
        assert!(on_board(&r.features[2]) && !on_board(&r.features[1]));
    }

    #[test]
    fn a_failed_write_again_keeps_the_old_drafts() {
        let mut r = rm(vec![with_drafts("f-1", vec![td("a", "A")])]);
        put_tickets(&mut r, "f-1", Vec::new(), Vec::new(), true, "note", "The writer did not finish.").unwrap();
        assert_eq!(r.features[0].tickets, vec![td("a", "A")]);
        assert_eq!(r.features[0].tickets_failed, "The writer did not finish.");
        assert!(!r.features[0].tickets_unchallenged);
        assert!(r.features[0].tickets_note.is_empty());
        assert!(put_tickets(&mut r, "f-9", Vec::new(), Vec::new(), false, "", "").is_err());
    }

    #[test]
    fn put_tickets_keeps_the_reasons_when_every_ticket_failed() {
        let out = vec![LeftOut { title: "X".into(), check: "c".into() }];
        let mut r = rm(vec![feature("f-1", "One", Horizon::Now)]);
        put_tickets(&mut r, "f-1", Vec::new(), out.clone(), false, "", "Every ticket failed the checks.").unwrap();
        assert!(r.features[0].tickets.is_empty());
        assert_eq!(r.features[0].tickets_left_out, out);
        assert_eq!(r.features[0].tickets_failed, "Every ticket failed the checks.");
        // A failure with nothing left out (the writer did not finish) keeps the reasons it had.
        put_tickets(&mut r, "f-1", Vec::new(), Vec::new(), false, "", "The writer did not finish.").unwrap();
        assert_eq!(r.features[0].tickets_left_out, out);
        // Old drafts keep their own left-outs: a failed Write again does not mix the lists.
        let old = vec![LeftOut { title: "Old".into(), check: "o".into() }];
        let mut r = rm(vec![Feature { tickets_left_out: old.clone(), ..with_drafts("f-1", vec![td("a", "A")]) }]);
        put_tickets(&mut r, "f-1", Vec::new(), out, false, "", "Every ticket failed the checks.").unwrap();
        assert_eq!(r.features[0].tickets, vec![td("a", "A")]);
        assert_eq!(r.features[0].tickets_left_out, old);
    }

    #[test]
    fn put_tickets_replaces_drafts_and_clears_the_failure() {
        let mut r = rm(vec![Feature { tickets_failed: "old".into(), ..with_drafts("f-1", vec![td("a", "A")]) }]);
        let out = vec![LeftOut { title: "X".into(), check: "c".into() }];
        put_tickets(&mut r, "f-1", vec![td("b", "B")], out.clone(), true, "  make it smaller ", "").unwrap();
        let f = &r.features[0];
        assert_eq!(f.tickets, vec![td("b", "B")]);
        assert_eq!(f.tickets_left_out, out);
        assert!(f.tickets_unchallenged);
        assert_eq!(f.tickets_note, "make it smaller");
        assert!(f.tickets_failed.is_empty());
    }

    fn link(u: &str) -> crate::stories::DesignLink {
        crate::stories::DesignLink { url: u.into(), label: String::new() }
    }

    #[test]
    fn edit_ticket_sets_and_validates_links() {
        let mut r = rm(vec![with_drafts("f-1", vec![td("a", "A")])]);
        let ok = TicketEdit { design_links: Some(vec![link("https://figma.com/x")]), ..Default::default() };
        edit_ticket(&mut r, "f-1", "a", ok).unwrap();
        assert_eq!(r.features[0].tickets[0].design_links, vec![link("https://figma.com/x")]);
        assert!(!r.features[0].tickets[0].edited);
        let bad = TicketEdit { design_links: Some(vec![link("http://figma.com/y")]), ..Default::default() };
        assert!(edit_ticket(&mut r, "f-1", "a", bad).is_err());
        assert_eq!(r.features[0].tickets[0].design_links, vec![link("https://figma.com/x")]);
        let mut p = rm(vec![Feature { placed: vec![placed("a")], ..with_drafts("f-1", vec![td("a", "A")]) }]);
        let e = TicketEdit { design_links: Some(vec![link("https://figma.com/x")]), ..Default::default() };
        assert_eq!(edit_ticket(&mut p, "f-1", "a", e).unwrap_err(), PLACED_TICKET);
    }

    #[test]
    fn put_tickets_keeps_links_by_title() {
        let mut sort = td("a", "Sort list");
        sort.design_links = vec![link("https://figma.com/s")];
        let mut filter = td("b", "Filter");
        filter.design_links = vec![link("https://figma.com/f")];
        let mut r = rm(vec![with_drafts("f-1", vec![sort, filter])]);
        put_tickets(&mut r, "f-1", vec![td("c", "sort list "), td("d", "Search")], vec![], false, "", "").unwrap();
        let t = &r.features[0].tickets;
        assert_eq!(t[0].design_links, vec![link("https://figma.com/s")]);
        assert!(t[1].design_links.is_empty());
    }

    #[test]
    fn edit_ticket_marks_edited_and_refuses_as_a_whole() {
        let mut r = rm(vec![with_drafts("f-1", vec![td("a", "A")])]);
        let same = TicketEdit { title: Some("A".into()), ..TicketEdit::default() };
        edit_ticket(&mut r, "f-1", "a", same).unwrap();
        assert!(!r.features[0].tickets[0].edited);
        let e = TicketEdit {
            title: Some("New\nstatus: done".into()),
            requirements: Some(vec!["one".into(), "  ".into(), "two".into()]),
            ui_notes: Some("ui".into()),
            ..TicketEdit::default()
        };
        edit_ticket(&mut r, "f-1", "a", e).unwrap();
        let t = &r.features[0].tickets[0];
        assert!(t.edited);
        assert_eq!(t.title, "New status: done");
        assert_eq!(t.requirements, vec!["one".to_string(), "two".to_string()]);
        assert_eq!(t.ui_notes, "ui");
        let before = r.clone();
        let bad = |e: TicketEdit| edit_ticket(&mut r.clone(), "f-1", "a", e).unwrap_err();
        let good = Some("fine".to_string());
        assert_eq!(bad(TicketEdit { context: good.clone(), title: Some(" ".into()), ..Default::default() }), "A ticket needs a title.");
        assert_eq!(bad(TicketEdit { user_story: Some("".into()), ..Default::default() }), "A ticket needs a user story.");
        assert_eq!(bad(TicketEdit { context: Some("".into()), ..Default::default() }), "A ticket needs its context.");
        assert_eq!(bad(TicketEdit { requirements: Some(vec![" ".into()]), ..Default::default() }), "A ticket needs at least one requirement.");
        assert_eq!(bad(TicketEdit { acceptance: Some(vec![]), ..Default::default() }), "A ticket needs at least one acceptance line.");
        let both = TicketEdit { context: good, acceptance: Some(vec![]), ..Default::default() };
        assert!(edit_ticket(&mut r, "f-1", "a", both).is_err());
        assert_eq!(r, before);
    }

    #[test]
    fn edit_ticket_refuses_a_title_another_draft_has() {
        let mut r = rm(vec![with_drafts("f-1", vec![td("a", "Alpha"), td("b", "Beta")]), with_drafts("f-2", vec![td("a", "Gamma")])]);
        let e = |t: &str| TicketEdit { title: Some(t.into()), ..Default::default() };
        assert_eq!(edit_ticket(&mut r, "f-1", "a", e("beta!")), Err("Another ticket has that title.".to_string()));
        assert_eq!(edit_ticket(&mut r, "f-1", "a", e("GAMMA")), Err("Another ticket has that title.".to_string()));
        assert_eq!(r.features[0].tickets[0].title, "Alpha");
        assert_eq!(edit_ticket(&mut r, "f-1", "a", e("alpha")), Ok(()));
    }

    #[test]
    fn delete_ticket_removes_its_key_from_depends_on() {
        let mut b = td("b", "B");
        b.depends_on = vec!["a".into(), "DEV-1".into()];
        let mut r = rm(vec![with_drafts("f-1", vec![td("a", "A"), b])]);
        delete_ticket(&mut r, "f-1", "a").unwrap();
        assert_eq!(r.features[0].tickets.len(), 1);
        assert_eq!(r.features[0].tickets[0].depends_on, vec!["DEV-1".to_string()]);
        assert_eq!(delete_ticket(&mut r, "f-1", "a"), Err("That ticket is gone. Reload the roadmap.".to_string()));
    }

    #[test]
    fn a_placed_ticket_cannot_be_edited_or_deleted() {
        let mut r = rm(vec![Feature { placed: vec![placed("a")], ..with_drafts("f-1", vec![td("a", "A"), td("b", "B")]) }]);
        let msg = "That ticket is on the Board. Change it there.".to_string();
        let e = TicketEdit { title: Some("Z".into()), ..Default::default() };
        assert_eq!(edit_ticket(&mut r, "f-1", "a", e.clone()), Err(msg.clone()));
        assert_eq!(delete_ticket(&mut r, "f-1", "a"), Err(msg));
        assert_eq!(r.features[0].tickets.len(), 2);
        assert_eq!(edit_ticket(&mut r, "f-1", "zz", e), Err("That ticket is gone. Reload the roadmap.".to_string()));
    }

    #[test]
    fn a_dropped_feature_with_drafts_stays_dropped_and_is_not_on_the_stays_list() {
        let d = Feature { decision: Decision::Dropped, ..with_drafts("f-1", vec![td("a", "A")]) };
        let b = Feature { decision: Decision::Dropped, placed: vec![placed("a")], ..feature("f-2", "Two", Horizon::Now) };
        let mut r = rm(vec![d.clone(), b.clone()]);
        assert!(stays(&r).is_empty());
        assert_eq!(dropped(&r), vec![d.clone(), b.clone()]);
        take(&mut r, nothing_new(), Vec::new(), "", 5);
        assert_eq!(r.features, vec![d, b]);
    }

    #[test]
    fn put_tickets_refuses_a_feature_that_reached_the_board() {
        let mut r = rm(vec![Feature { placed: vec![placed("a")], ..with_drafts("f-1", vec![td("a", "A")]) }]);
        let before = r.clone();
        assert_eq!(put_tickets(&mut r, "f-1", vec![td("z", "Z")], Vec::new(), false, "n", ""), Err(ON_BOARD.to_string()));
        assert_eq!(put_tickets(&mut r, "f-1", Vec::new(), Vec::new(), false, "", "failed"), Err(ON_BOARD.to_string()));
        assert_eq!(r, before);
    }

    /// The fixture with a `has` point P2 and an `asked` point P3 of R1, both shown.
    fn with_points() -> Fx {
        let mut fx = known();
        let pt = |id: &str, kind| crate::roadmap_research::Point {
            id: id.into(),
            rival: "R1".into(),
            kind,
            text: format!("text of {id}"),
            source: format!("https://example.com/{id}"),
        };
        fx.points.push(pt("P2", crate::roadmap_research::PointType::Has));
        fx.points.push(pt("P3", crate::roadmap_research::PointType::Asked));
        fx.points_shown = vec!["P2".into(), "P3".into()];
        fx
    }

    fn cites_point(mut f: DraftFeature, fx: &Fx, id: &str) -> DraftFeature {
        let p = fx.points.iter().find(|p| p.id == id).unwrap();
        f.evidence.push(Evidence::Rival {
            id: p.id.clone(),
            rival: "DaisyDisk".into(),
            url: "https://daisydisk.com".into(),
            kind: p.kind,
            text: p.text.clone(),
            source: p.source.clone(),
        });
        f
    }

    fn point_failures(d: &Draft, k: &Known) -> Vec<String> {
        check_draft(d, k).into_iter().map(|f| f.check).filter(|c| c.contains("rival point")).collect()
    }

    #[test]
    fn reads_unused_points() {
        let fx = known();
        let v = json!({"features": [], "unused": [], "unused_points": [{"point": "P2", "reason": "Already shown"}]});
        let d = read_draft(&v, &fx.known()).unwrap();
        assert_eq!(d.unused_points, vec![("P2".to_string(), "Already shown".to_string())]);
        let v = json!({"features": [], "unused": [], "unused_points": [{"point": "P2"}]});
        assert_eq!(read_draft(&v, &fx.known()).unwrap_err(), "unused_points[0].reason is missing");
        let d = read_draft(&json!({"features": [], "unused": []}), &fx.known()).unwrap();
        assert!(d.unused_points.is_empty());
    }

    #[test]
    fn an_unexplained_point_fails() {
        let fx = with_points();
        let d = Draft {
            features: vec![cites_point(df("a", "Sort by size"), &fx, "P2")],
            unused: Vec::new(),
            unused_points: Vec::new(),
        };
        let k = fx.known();
        assert!(check_draft(&d, &k).iter().any(|f| f.check == "the rival point P3 is neither used nor explained"));
        assert_eq!(point_failures(&d, &k), vec!["the rival point P3 is neither used nor explained"]);
    }

    #[test]
    fn a_listed_unknown_point_fails() {
        let fx = with_points();
        let mut d = Draft { features: Vec::new(), unused: Vec::new(), unused_points: Vec::new() };
        d.unused_points = vec![("P2".into(), "r".into()), ("P3".into(), "r".into()), ("P99".into(), "r".into())];
        assert_eq!(point_failures(&d, &fx.known()), vec!["\"P99\" is not a rival point"]);
    }

    #[test]
    fn only_has_and_asked_points_are_accounted() {
        use crate::roadmap_research::{Point, PointType, Research, Rival};
        let pt = |id: &str, kind| Point { id: id.into(), rival: "R1".into(), kind, text: "t".into(), source: "s".into() };
        let r = Research {
            rivals: vec![Rival { id: "R1".into(), name: "A".into(), url: "u".into(), why: "w".into() }],
            points: vec![
                pt("P1", PointType::Has),
                pt("P2", PointType::Praised),
                pt("P3", PointType::Complaint),
                pt("P4", PointType::Asked),
            ],
            dropped: 0,
        };
        assert_eq!(crate::roadmap_prompt::points_shown(&r), vec!["P1".to_string(), "P4".to_string()]);
    }

    #[test]
    fn unshown_points_need_no_account() {
        let mut fx = with_points();
        fx.points_shown = vec!["P2".into()];
        let d = Draft {
            features: Vec::new(),
            unused: Vec::new(),
            unused_points: vec![("P2".into(), "r".into())],
        };
        assert!(point_failures(&d, &fx.known()).is_empty());
    }

    #[test]
    fn settle_keeps_unexplained_points() {
        let mut fx = with_points();
        let more = crate::roadmap_research::Point {
            id: "P4".into(),
            rival: "R1".into(),
            kind: crate::roadmap_research::PointType::Has,
            text: "text of P4".into(),
            source: "https://example.com/P4".into(),
        };
        fx.points.push(more);
        fx.points_shown = vec!["P2".into(), "P3".into(), "P4".into()];
        let d = Draft {
            features: vec![cites_point(df("a", "Quick look"), &fx, "P4")],
            unused: Vec::new(),
            unused_points: vec![("P2".into(), "Already shown".into()), ("P4".into(), "dup".into())],
        };
        let s = settle(d, &[], None, &fx.known(), &mut seq(1)).unwrap();
        let got: Vec<(&str, &str)> = s.unused_points.iter().map(|u| (u.id.as_str(), u.reason.as_str())).collect();
        assert_eq!(got, vec![("P2", "Already shown"), ("P3", "no reason given")]);
        assert_eq!(s.unused_points[0].rival, "DaisyDisk");
        assert_eq!(s.unused_points[1].text, "text of P3");
        assert_eq!(s.unused_points[1].kind, crate::roadmap_research::PointType::Asked);
        let v = serde_json::to_value(&s.unused_points[0]).unwrap();
        assert_eq!(v["type"], "has");
    }

    #[test]
    fn no_research_no_point_failures() {
        let fx = known();
        let d = Draft { features: Vec::new(), unused: Vec::new(), unused_points: Vec::new() };
        assert!(point_failures(&d, &fx.known()).is_empty());
    }

    #[test]
    fn old_roadmap_loads_without_unused_points() {
        let text = serde_json::to_string(&Roadmap::default()).unwrap();
        let mut v: Value = serde_json::from_str(&text).unwrap();
        v.as_object_mut().unwrap().remove("unused_points");
        let r: Roadmap = serde_json::from_value(v).unwrap();
        assert!(r.unused_points.is_empty());
    }
}
