//! The Orchestrator's planning contract (Part 1C, spec §5.1): the JSON a
//! planning call returns, the prompt that asks for it, tolerant JSON
//! extraction, parsing and fail-closed validation. Pure: no I/O. An invalid
//! plan is rejected whole; nothing is applied partly. The one exception is
//! `features`: a bad entry is dropped on its own and the story keeps its
//! feature, as a failed split keeps its parent.

use crate::features::{feature_branch, feature_slug};
use crate::orchestrator::{Phase, StoryLoop};
use crate::stories::ParsedStory;
use crate::subagents::Subagent;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct InferredDep {
    pub story: String,
    pub on: String,
    #[serde(default)]
    pub why: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SplitPhase {
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub criteria: Vec<usize>,
    #[serde(default)]
    pub depends_on: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Split {
    pub story: String,
    #[serde(default)]
    pub phases: Vec<SplitPhase>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Assignment {
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub subagent: Option<String>,
    #[serde(default)]
    pub reviewer: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RunPlan {
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub order: Vec<String>,
    #[serde(default)]
    pub reasons: BTreeMap<String, String>,
    #[serde(default)]
    pub depends: Vec<InferredDep>,
    #[serde(default)]
    pub splits: Vec<Split>,
    #[serde(default)]
    pub alone: Vec<String>,
    #[serde(default)]
    pub conflicts: Vec<Vec<String>>,
    #[serde(default)]
    pub assign: BTreeMap<String, Assignment>,
    #[serde(default)]
    pub max_parallel: Option<usize>,
    /// Story id → the feature (one branch, one PR) it belongs in. Only at the
    /// start of the run; validated per entry (see `validate`).
    #[serde(default)]
    pub features: BTreeMap<String, String>,
    /// One `plan: feature for <id> kept (<reason>)` line per `features` entry
    /// `validate` dropped, and one `plan: split of <id> dropped (feedback
    /// ticket)` line per split of a feedback ticket it dropped. Mezkaa's own:
    /// never read from the answer.
    #[serde(skip)]
    pub feature_notes: Vec<String>,
}

pub struct PlanContext<'a> {
    pub loops: &'a [StoryLoop],
    /// Story id → its acceptance criteria.
    pub criteria: &'a HashMap<String, Vec<String>>,
    pub engines: &'a [String],
    /// The session's implementers (`orchestrator::Roles`): only these may be
    /// assigned as an author. Empty = every engine.
    pub implementers: &'a [String],
    /// The session's reviewers: only these may be assigned as a reviewer.
    /// Empty = every engine.
    pub reviewers: &'a [String],
    pub subagents: &'a [Subagent],
    /// Story id → its current feature name (its trimmed `feature:`). A story
    /// missing here goes by its slug.
    pub feature_names: &'a HashMap<String, String>,
    /// Stories whose current feature already has a pushed branch or a PR
    /// (`features::is_delivered`): locked, so the plan cannot move them.
    pub locked: &'a HashSet<String>,
    /// Stories with a story branch (`agent/<sanitized id>`) in one of their
    /// component roots. A story is already started only when it is in here
    /// and is not `ready` by status or was answered (see `already_started`). The set is
    /// built once at Start and is not rebuilt for a re-plan; that is correct
    /// only because every guard that reads it applies at the start of a run.
    pub started: &'a HashSet<String>,
    pub at_start: bool,
}

impl PlanContext<'_> {
    /// Whether `l`'s work has begun on its own story branch: it has a story
    /// branch and its status is not `ready` (trimmed, lower-cased), or it
    /// was answered (`StoryLoop::answered`, set by `apply_at_start` before the
    /// plan: an answer sets the file `ready`, and its work so far is kept,
    /// spec §6). An `in_progress` story without a branch (an imported or
    /// hand-moved card) is planned like a ready one.
    fn already_started(&self, l: &StoryLoop) -> bool {
        (l.prior_status.trim().to_lowercase() != "ready" || l.answered) && self.started.contains(&l.id)
    }

    /// A `Ready` story that is not `already_started`.
    fn fresh(&self, l: &StoryLoop) -> bool {
        matches!(l.phase, Phase::Ready) && !self.already_started(l)
    }

    /// The engines a plan may name as an author, in `engines` order.
    fn author_engines(&self) -> Vec<&str> {
        self.engines
            .iter()
            .filter(|e| self.implementers.is_empty() || self.implementers.contains(e))
            .map(String::as_str)
            .collect()
    }

    /// The engines a plan may name as a reviewer, in `engines` order.
    fn reviewer_engines(&self) -> Vec<&str> {
        self.engines
            .iter()
            .filter(|e| self.reviewers.is_empty() || self.reviewers.contains(e))
            .map(String::as_str)
            .collect()
    }

    /// Every board story's current feature name (see `current_feature_names`).
    fn current_names(&self) -> BTreeMap<String, String> {
        current_feature_names(self.loops, self.feature_names)
    }
}

/// Every board story with a feature → its current name: its entry in `names`
/// (trimmed), else its slug.
pub(crate) fn current_feature_names(loops: &[StoryLoop], names: &HashMap<String, String>) -> BTreeMap<String, String> {
    loops
        .iter()
        .filter_map(|l| {
            let named = names.get(&l.id).map(|n| n.trim()).filter(|n| !n.is_empty());
            let name = named.map(str::to_string).or_else(|| (!l.feature.is_empty()).then(|| l.feature.clone()))?;
            Some((l.id.clone(), name))
        })
        .collect()
}

/// Drop each `features` entry whose name shares a slug (one branch) with a
/// different name some other story ends up with: a story the plan does not
/// move keeps its `current` name; of two moved stories, the one with the
/// higher id is dropped. Repeated until none clash, since a dropped story
/// goes back to its current name. Returns `(story id, reason)` per drop.
pub(crate) fn drop_slug_collisions(
    features: &mut BTreeMap<String, String>,
    current: &BTreeMap<String, String>,
) -> Vec<(String, String)> {
    let mut dropped = Vec::new();
    loop {
        let ids: BTreeSet<&String> = current.keys().chain(features.keys()).collect();
        let name_of = |id: &str| features.get(id).or_else(|| current.get(id)).map(|n| n.trim());
        let clash = features.iter().find_map(|(id, name)| {
            let (name, slug) = (name.trim(), feature_slug(name.trim()));
            ids.iter()
                .filter(|o| *o != &id && (!features.contains_key(o.as_str()) || o.as_str() < id.as_str()))
                .filter_map(|o| name_of(o))
                .find(|other| *other != name && feature_slug(other) == slug)
                .map(|other| {
                    let why = format!("\"{name}\" shares the branch {} with \"{other}\"", feature_branch(&slug));
                    (id.clone(), why)
                })
        });
        match clash {
            Some((id, why)) => {
                features.remove(&id);
                dropped.push((id, why));
            }
            None => return dropped,
        }
    }
}

/// The plan's `features` entries that may apply, and one note per dropped
/// entry: one whose story is unknown or not a fresh `Ready` story (an
/// `in_progress` one with a story branch is already started), whose name is blank,
/// whose story is locked (unless it names the story's own feature exactly),
/// or whose slug collides with a different name
/// (`drop_slug_collisions`). Every entry of a re-plan is dropped: features
/// are set only at the start. Names come back trimmed.
fn accept_features(plan: &RunPlan, ctx: &PlanContext) -> (BTreeMap<String, String>, Vec<String>) {
    let mut notes = Vec::new();
    let kept = |id: &str, why: &str| format!("plan: feature for {id} kept ({why})");
    let mut accepted = BTreeMap::new();
    for (id, name) in &plan.features {
        let name = name.trim();
        let why = match ctx.loops.iter().find(|l| &l.id == id) {
            _ if !ctx.at_start => Some("features change only at the start of the run"),
            None => Some("not a story on the board"),
            Some(l) if l.phase != Phase::Ready => Some("not ready"),
            // A resumed story's work is on its old feature's branch (as `splits`).
            Some(l) if ctx.already_started(l) => Some("already started"),
            Some(_) if name.is_empty() => Some("blank name"),
            // Naming a locked story's own feature exactly is a no-op.
            Some(_) if ctx.locked.contains(id) && ctx.current_names().get(id).map(String::as_str) != Some(name) => {
                Some("its feature already has a pushed branch or PR")
            }
            Some(_) => None,
        };
        match why {
            Some(why) => notes.push(kept(id, why)),
            None => {
                accepted.insert(id.clone(), name.to_string());
            }
        }
    }
    for (id, why) in drop_slug_collisions(&mut accepted, &ctx.current_names()) {
        notes.push(kept(&id, &why));
    }
    (accepted, notes)
}

/// The last fenced ```json block that parses, else the last balanced
/// top-level `{...}` that parses. Prose around it is ignored.
pub(crate) fn extract_json(text: &str) -> Option<serde_json::Value> {
    let mut fenced = None;
    let mut rest = text;
    while let Some(i) = rest.find("```json") {
        let after = &rest[i + "```json".len()..];
        let (block, next) = match after.find("```") {
            Some(j) => (&after[..j], &after[j + 3..]),
            None => (after, ""),
        };
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(block.trim()) {
            fenced = Some(v);
        }
        rest = next;
    }
    if fenced.is_some() {
        return fenced;
    }
    let bytes = text.as_bytes();
    let mut last = None;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'{' {
            i += 1;
            continue;
        }
        // Find the matching close, honouring strings and escapes.
        let (mut depth, mut in_str, mut esc, mut end) = (0usize, false, false, None);
        for (k, &c) in bytes.iter().enumerate().skip(i) {
            if in_str {
                if esc {
                    esc = false;
                } else if c == b'\\' {
                    esc = true;
                } else if c == b'"' {
                    in_str = false;
                }
                continue;
            }
            match c {
                b'"' => in_str = true,
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(k);
                        break;
                    }
                }
                _ => {}
            }
        }
        match end {
            Some(e) => {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text[i..=e]) {
                    last = Some(v);
                    i = e + 1;
                } else {
                    i += 1;
                }
            }
            None => i += 1,
        }
    }
    last
}

/// The most characters of one story's text the planning prompt carries.
pub const PLAN_STORY_TEXT_MAX: usize = 4000;

/// The "story text" block of one story for the planning prompt.
fn story_text_block(body: &str, file: &str) -> String {
    let body = body.trim();
    if body.is_empty() {
        return String::new();
    }
    let mut out = format!("- story text (from {file}):\n<<<\n");
    if body.chars().count() > PLAN_STORY_TEXT_MAX {
        let cut: String = body.chars().take(PLAN_STORY_TEXT_MAX).collect();
        out.push_str(&format!("{cut}\n… (cut; read the rest in {file})\n>>>\n"));
    } else {
        out.push_str(&format!("{body}\n>>>\n"));
    }
    out
}

/// The most characters of story text, across all stories, one planning prompt carries.
pub const PLAN_STORY_TEXT_TOTAL_MAX: usize = 60_000;

/// The story's text block, or a pointer line when it would take `used` over the total budget.
/// `used` counts the characters of body text included so far.
fn story_text_or_pointer(body: &str, file: &str, used: &mut usize) -> String {
    let n = body.trim().chars().count().min(PLAN_STORY_TEXT_MAX);
    if n == 0 {
        return String::new();
    }
    if *used + n > PLAN_STORY_TEXT_TOTAL_MAX {
        return format!("- story text: not included, the prompt is full; read {file}\n");
    }
    *used += n;
    story_text_block(body, file)
}

pub fn build_plan_prompt(ctx: &PlanContext, stories: &[ParsedStory], max_parallel: usize) -> String {
    let mut p = String::new();
    p.push_str(
        "You are the Orchestrator for an unattended coding run. Plan this run: order the stories, \
infer missing dependencies, split oversized stories, mark stories that must run alone, name \
conflicting pairs, choose each story's author, subagent and reviewer, and group the stories \
into features. Each story's full text is given under \"story text\"; plan from it.\n\
This call is read-only: you may read the component code to judge dependencies and conflicts, \
but you must not change anything.\n\n## Ready stories\n",
    );
    let mut text_used = 0usize;
    for s in stories {
        let Some(l) = ctx.loops.iter().find(|l| l.id == s.frontmatter.id && matches!(l.phase, Phase::Ready)) else {
            continue;
        };
        let feature = match ctx.feature_names.get(&l.id).map(|n| n.trim()).filter(|n| !n.is_empty()) {
            Some(name) => name,
            None if l.feature.is_empty() => "(none)",
            None => &l.feature,
        };
        let locked = if ctx.locked.contains(&l.id) { " (locked: it already has a pushed branch or PR; keep it)" } else { "" };
        p.push_str(&format!(
            "\n### {} - {}\n- feature: {feature}{locked}\n- components: {}\n- priority: {}\n- depends_on (written): {}\n- acceptance criteria:\n",
            l.id,
            s.frontmatter.title,
            l.components.join(", "),
            s.frontmatter.priority.as_deref().unwrap_or("medium"),
            if l.depends_on.is_empty() { "(none)".to_string() } else { l.depends_on.join(", ") },
        ));
        for (i, c) in ctx.criteria.get(&l.id).map(|v| v.as_slice()).unwrap_or(&[]).iter().enumerate() {
            p.push_str(&format!("  {}. {}\n", i + 1, c));
        }
        p.push_str(&story_text_or_pointer(&s.body, &s.file, &mut text_used));
    }
    if !ctx.at_start {
        // A re-plan plans Ready stories only; these keep their marks
        // (`orchestrator::apply_run_plan`), so plan around them.
        let running: Vec<&StoryLoop> = ctx
            .loops
            .iter()
            .filter(|l| !matches!(l.phase, Phase::Ready | Phase::InReview | Phase::Parked(_) | Phase::Errored))
            .collect();
        if !running.is_empty() {
            p.push_str("\n## Running stories\nAlready started: their marks stay as they are, so plan the ready stories around them.\n");
        }
        for l in running {
            let mut marks: Vec<String> = Vec::new();
            if l.alone {
                marks.push("runs alone".into());
            }
            if !l.conflicts.is_empty() {
                marks.push(format!("never together with {}", l.conflicts.join(", ")));
            }
            if let Some(a) = l.author.as_ref().or(l.assigned_author.as_ref()) {
                marks.push(format!("author {a}"));
            }
            if let Some(r) = &l.assigned_reviewer {
                marks.push(format!("reviewer {r}"));
            }
            if let Some(s) = &l.subagent {
                marks.push(format!("subagent {s}"));
            }
            p.push_str(&format!(
                "- {} (feature {}; components {}): {}\n",
                l.id,
                if l.feature.is_empty() { "(none)" } else { &l.feature },
                l.components.join(", "),
                if marks.is_empty() { "no marks".to_string() } else { marks.join("; ") },
            ));
        }
    }
    p.push_str(&format!(
        "\n## Engines\n{}\nImplementers (author, fix and repair): {}\nReviewers: {}\n\n## Subagents\n",
        ctx.engines.join(", "),
        ctx.author_engines().join(", "),
        ctx.reviewer_engines().join(", "),
    ));
    if ctx.subagents.is_empty() {
        p.push_str("(none)\n");
    }
    for s in ctx.subagents {
        p.push_str(&format!("- {} (engine {}): {}\n", s.name, s.engine, s.description));
    }
    p.push_str(&format!(
        "\n## Limits\nAt most {max_parallel} stories run in parallel. This is the start of the run: {}.\n",
        if ctx.at_start { "yes, splits and cross-feature dependencies are allowed" } else { "no, splits and cross-feature dependencies are not allowed" }
    ));
    p.push_str(
        r#"
## Answer format
{ "summary": "...", "order": ["S-3"], "reasons": {"S-3": "why"},
  "depends": [{"story": "S-1", "on": "S-3", "why": "..."}],
  "splits": [{"story": "S-2", "phases": [{"scope": "...", "criteria": [1, 2], "depends_on": []}, {"scope": "...", "criteria": [3], "depends_on": ["S-5"]}]}],
  "alone": ["S-7"], "conflicts": [["S-1", "S-4"]],
  "assign": {"S-1": {"author": "claude", "subagent": "android-dev", "reviewer": "codex"}},
  "features": {"S-1": "Trip planning", "S-3": "Trip planning"},
  "max_parallel": 3 }

Every field is optional. Rules (a plan that breaks any rule is discarded whole, except that a bad features entry is dropped on its own):
- summary: a few lines on the plan for this run.
- order: story ids, most urgent first, each at most once; only ids listed above.
- reasons: story id to a one-line reason for its place.
- depends: a dependency the written depends_on misses. story and on differ, it must not form a cycle with the written dependencies, and it may cross features only at the start of the run and before any story of the dependent's feature has left Ready.
- splits: only at the start of the run, only for a fresh ready story with at least 2 criteria. Give at least 2 phases whose criteria numbers (1-based) cover every criterion exactly once. A phase's depends_on lists story ids on the board.
- alone: stories that must run with nothing else in parallel.
- conflicts: groups of story ids that touch the same code and must not run together.
- assign: author must be one of the implementers; reviewer must be one of the reviewers and differ from the author unless the author is the only reviewer; subagent must be a listed name and belongs to the author's engine, so name the author too. A subagent becomes the story's implementing developer, so assign one only when its description fits implementing that whole story (a domain or platform implementer). Never assign a subagent whose specialty is testing, reviewing, debugging, documentation, planning, exploring or cleanup. When none clearly fits, omit subagent: the default developer is better.
- features: only at the start of the run. A fresh ready story id to the feature it belongs in. A feature is one branch and one PR, so give stories that belong in one PR the same name. A story may keep its current feature; to join a listed feature, use its name exactly as written. Keep a locked story's feature as it is.
- max_parallel: at least 1 and at most the cap above.

"#,
    );
    p.push_str("Answer with one JSON object in a ```json block.");
    p
}

pub fn validate(plan: &RunPlan, ctx: &PlanContext) -> Result<RunPlan, Vec<String>> {
    let mut errs: Vec<String> = Vec::new();
    let board: HashSet<&str> = ctx.loops.iter().map(|l| l.id.as_str()).collect();
    let known = |id: &str, whence: &str, errs: &mut Vec<String>| {
        if !board.contains(id) {
            errs.push(format!("{whence}: {id} is not a story on the board"));
        }
    };

    // Ids on the board; `order` unique.
    let mut seen = HashSet::new();
    for id in &plan.order {
        known(id, "order", &mut errs);
        if !seen.insert(id.as_str()) {
            errs.push(format!("order: {id} appears more than once"));
        }
    }
    for id in plan.reasons.keys() {
        known(id, "reasons", &mut errs);
    }
    for id in &plan.alone {
        known(id, "alone", &mut errs);
    }
    for id in plan.conflicts.iter().flatten() {
        known(id, "conflicts", &mut errs);
    }
    for id in plan.assign.keys() {
        known(id, "assign", &mut errs);
    }

    // depends
    let by_id: HashMap<&str, &StoryLoop> = ctx.loops.iter().map(|l| (l.id.as_str(), l)).collect();
    for d in &plan.depends {
        known(&d.story, "depends", &mut errs);
        known(&d.on, "depends", &mut errs);
        if d.story == d.on {
            errs.push(format!("depends: {} cannot depend on itself", d.story));
        }
    }
    // Whole graph: written + inferred edges over board stories.
    let mut edges: HashMap<&str, Vec<&str>> = HashMap::new();
    for l in ctx.loops {
        for on in &l.depends_on {
            if board.contains(on.as_str()) {
                edges.entry(l.id.as_str()).or_default().push(on.as_str());
            }
        }
    }
    for d in &plan.depends {
        if board.contains(d.story.as_str()) && board.contains(d.on.as_str()) {
            edges.entry(d.story.as_str()).or_default().push(d.on.as_str());
        }
    }
    // A split story's phases wait on their `depends_on`, so those are edges of
    // the split story: once it is split, a cycle through it is a cycle of phases.
    for sp in &plan.splits {
        for dep in sp.phases.iter().flat_map(|p| p.depends_on.iter()) {
            if dep != &sp.story && board.contains(sp.story.as_str()) && board.contains(dep.as_str()) {
                edges.entry(sp.story.as_str()).or_default().push(dep.as_str());
            }
        }
    }
    let reaches = |from: &str, target: &str| -> bool {
        let mut stack = vec![from];
        let mut vis = HashSet::new();
        while let Some(n) = stack.pop() {
            if n == target {
                return true;
            }
            if vis.insert(n) {
                if let Some(next) = edges.get(n) {
                    stack.extend(next.iter().copied());
                }
            }
        }
        false
    };
    for d in &plan.depends {
        if d.story != d.on
            && board.contains(d.story.as_str())
            && board.contains(d.on.as_str())
            && reaches(d.on.as_str(), d.story.as_str())
        {
            errs.push(format!("depends: {} on {} closes a dependency cycle", d.story, d.on));
        }
        if let (Some(a), Some(b)) = (by_id.get(d.story.as_str()), by_id.get(d.on.as_str())) {
            if a.feature != b.feature {
                let untouched = ctx
                    .loops
                    .iter()
                    .filter(|l| l.feature == a.feature)
                    .all(|l| ctx.fresh(l));
                if !(ctx.at_start && untouched) {
                    errs.push(format!(
                        "depends: {} on {} crosses features, allowed only at the start before the feature has started",
                        d.story, d.on
                    ));
                }
            }
        }
    }

    // splits
    let is_feedback = |id: &str| by_id.get(id).is_some_and(|l| l.feedback_round.is_some());
    let mut split_seen = HashSet::new();
    for sp in &plan.splits {
        let id = sp.story.as_str();
        // A feedback ticket is never split: dropped below, not judged here.
        if is_feedback(id) {
            continue;
        }
        known(id, "splits", &mut errs);
        if !split_seen.insert(id) {
            errs.push(format!("splits: {id} appears more than once"));
        }
        if !ctx.at_start {
            errs.push(format!("splits: {id} cannot be split after the run has started"));
        }
        if let Some(l) = by_id.get(id) {
            if !ctx.fresh(l) {
                errs.push(format!("splits: {id} is not a fresh ready story"));
            }
        }
        if sp.phases.len() < 2 {
            errs.push(format!("splits: {id} needs at least 2 phases"));
        }
        let n = ctx.criteria.get(id).map(|v| v.len()).unwrap_or(0);
        if n < 2 {
            errs.push(format!("splits: {id} has {n} acceptance criteria; at least 2 are needed to split"));
        } else {
            let mut count = vec![0usize; n + 1];
            let mut stray = false;
            for c in sp.phases.iter().flat_map(|p| p.criteria.iter()) {
                if *c >= 1 && *c <= n {
                    count[*c] += 1;
                } else {
                    stray = true;
                }
            }
            if stray || count[1..].iter().any(|&c| c != 1) {
                errs.push(format!("splits: {id} phases must cover criteria 1..={n} exactly once each"));
            }
        }
        if sp.phases.iter().any(|p| p.criteria.is_empty()) {
            errs.push(format!("splits: {id} has a phase with no criteria"));
        }
        for dep in sp.phases.iter().flat_map(|p| p.depends_on.iter()) {
            known(dep, &format!("splits ({id}) phase depends_on"), &mut errs);
            if dep == id {
                errs.push(format!("splits: a phase of {id} cannot depend on its own story"));
            } else if board.contains(id) && board.contains(dep.as_str()) && reaches(dep.as_str(), id) {
                errs.push(format!("splits: a phase of {id} waiting on {dep} closes a dependency cycle"));
            }
        }
    }

    // assign
    let engine_ok = |e: &str| ctx.engines.iter().any(|x| x == e);
    let (authors, reviewers) = (ctx.author_engines(), ctx.reviewer_engines());
    for (id, a) in &plan.assign {
        if let Some(author) = &a.author {
            if !engine_ok(author) {
                errs.push(format!("assign: {id} author {author} is not an enabled engine"));
            }
            if engine_ok(author) && !authors.contains(&author.as_str()) {
                errs.push(format!("assign: {id} author {author} is not an implementer ({})", authors.join(", ")));
            }
        }
        if let Some(rev) = &a.reviewer {
            if !engine_ok(rev) {
                errs.push(format!("assign: {id} reviewer {rev} is not an enabled engine"));
            } else if !reviewers.contains(&rev.as_str()) {
                errs.push(format!("assign: {id} reviewer {rev} is not a reviewer ({})", reviewers.join(", ")));
            }
            // A reviewer set of only the author: it reviews itself.
            let another = reviewers.iter().any(|r| *r != rev.as_str());
            if ctx.engines.len() > 1 && another && a.author.as_deref() == Some(rev.as_str()) {
                errs.push(format!("assign: {id} reviewer must differ from the author"));
            }
        }
        if let Some(name) = &a.subagent {
            match ctx.subagents.iter().find(|s| &s.name == name) {
                None => errs.push(format!("assign: {id} subagent {name} is not a discovered subagent")),
                Some(s) => match &a.author {
                    Some(author) if *author == s.engine => {}
                    _ => errs.push(format!(
                        "assign: {id} subagent {name} needs the author to be its engine ({})",
                        s.engine
                    )),
                },
            }
        }
    }

    if plan.max_parallel == Some(0) {
        errs.push("max_parallel must be at least 1".to_string());
    }

    if errs.is_empty() {
        let (features, mut feature_notes) = accept_features(plan, ctx);
        // The plan never splits a feedback ticket: that split alone is dropped.
        let (dropped, splits): (Vec<Split>, Vec<Split>) =
            plan.splits.iter().cloned().partition(|sp| is_feedback(&sp.story));
        feature_notes.extend(dropped.iter().map(|sp| format!("plan: split of {} dropped (feedback ticket)", sp.story)));
        Ok(RunPlan { features, feature_notes, splits, ..plan.clone() })
    } else {
        Err(errs)
    }
}

pub fn parse_and_validate(text: &str, ctx: &PlanContext) -> Result<RunPlan, Vec<String>> {
    let value = extract_json(text).ok_or_else(|| vec!["the answer contains no JSON object".to_string()])?;
    let plan: RunPlan =
        serde_json::from_value(value).map_err(|e| vec![format!("the plan JSON does not match the contract: {e}")])?;
    validate(&plan, ctx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stories::Frontmatter;

    fn story(id: &str, feature: &str, status: &str, deps: &[&str]) -> StoryLoop {
        let fm = Frontmatter {
            id: id.into(),
            title: format!("Title {id}"),
            component: vec!["app".into()],
            status: Some(status.into()),
            depends_on: deps.iter().map(|s| s.to_string()).collect(),
            feature: if feature.is_empty() { None } else { Some(feature.into()) },
            ..Default::default()
        };
        let p = ParsedStory { frontmatter: fm, body: String::new(), file: format!("{id}.md"), error: None };
        StoryLoop::from_parsed(&p, 0)
    }

    fn sub(name: &str, engine: &str) -> Subagent {
        Subagent { name: name.into(), description: "d".into(), engine: engine.into(), source: "s".into() }
    }

    fn engines(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn crit(n: usize) -> Vec<String> {
        (1..=n).map(|i| format!("c{i}")).collect()
    }

    /// Runs `f` with a context over S-1..S-3 (feature "f1"), S-5 (feature "f2").
    fn with_ctx<R>(at_start: bool, eng: &[&str], f: impl FnOnce(&PlanContext) -> R) -> R {
        let loops = vec![
            story("S-1", "f1", "ready", &[]),
            story("S-2", "f1", "ready", &["S-1"]),
            story("S-3", "f1", "ready", &[]),
            story("S-5", "f2", "ready", &[]),
        ];
        let mut criteria = HashMap::new();
        criteria.insert("S-2".to_string(), crit(3));
        criteria.insert("S-1".to_string(), crit(1));
        let engines = engines(eng);
        let subs = vec![sub("android-dev", "claude")];
        let ctx = PlanContext { loops: &loops, criteria: &criteria, engines: &engines, implementers: &[], reviewers: &[], subagents: &subs, feature_names: &HashMap::new(), locked: &HashSet::new(), started: &HashSet::new(), at_start };
        f(&ctx)
    }

    fn errs(r: Result<RunPlan, Vec<String>>) -> String {
        r.expect_err("expected Err").join(" | ")
    }

    #[test]
    fn extract_json_tolerates_prose_and_fences() {
        let a = "Here you go:\n```json\n{\"summary\": \"x\"}\n```\nthanks";
        assert_eq!(extract_json(a).unwrap()["summary"], "x");
        let b = "Plan follows. {\"summary\": \"bare {brace} in string\"} done";
        assert_eq!(extract_json(b).unwrap()["summary"], "bare {brace} in string");
        let c = "```json\n{\"n\": 1}\n```\nrevised:\n```json\n{\"n\": 2}\n```";
        assert_eq!(extract_json(c).unwrap()["n"], 2);
        let d = "{\"n\": 1} then {\"n\": 2}";
        assert_eq!(extract_json(d).unwrap()["n"], 2);
        assert!(extract_json("no json here { unbalanced").is_none());
        assert!(extract_json("").is_none());
    }

    #[test]
    fn a_split_of_a_feedback_ticket_is_dropped_and_the_rest_applies() {
        let mut fb = story("S-9", "f1", "ready", &[]);
        fb.feedback_round = Some(1);
        let loops = vec![story("S-1", "f1", "ready", &[]), story("S-2", "f1", "ready", &[]), fb];
        let mut criteria = HashMap::new();
        criteria.insert("S-2".to_string(), crit(3));
        criteria.insert("S-9".to_string(), crit(2)); // splittable by the rules: only the feedback rule stops it
        let eng = engines(&["claude", "codex"]);
        let (names, locked, started) = (HashMap::new(), HashSet::new(), HashSet::new());
        for at_start in [true, false] {
            let ctx = PlanContext { loops: &loops, criteria: &criteria, engines: &eng, implementers: &[], reviewers: &[], subagents: &[], feature_names: &names, locked: &locked, started: &started, at_start };
            let text = r#"{"order":["S-1","S-9"],
              "splits":[{"story":"S-9","phases":[{"criteria":[1]},{"criteria":[2]}]}]}"#;
            let plan = parse_and_validate(text, &ctx).unwrap();
            assert!(plan.splits.is_empty(), "the split is dropped");
            assert_eq!(plan.order, vec!["S-1", "S-9"], "the rest stays");
            assert!(plan.feature_notes.contains(&"plan: split of S-9 dropped (feedback ticket)".to_string()), "{:?}", plan.feature_notes);
        }
        // Another story's split is kept; the invalid rest still fails the plan.
        let ctx = PlanContext { loops: &loops, criteria: &criteria, engines: &eng, implementers: &[], reviewers: &[], subagents: &[], feature_names: &names, locked: &locked, started: &started, at_start: true };
        let two = r#"{"splits":[{"story":"S-9","phases":[{"criteria":[1]},{"criteria":[2]}]},
            {"story":"S-2","phases":[{"criteria":[1,2]},{"criteria":[3]}]}]}"#;
        let plan = parse_and_validate(two, &ctx).unwrap();
        assert_eq!(plan.splits.len(), 1);
        assert_eq!(plan.splits[0].story, "S-2");
        let bad = r#"{"splits":[{"story":"S-9","phases":[]},{"story":"S-2","phases":[{"criteria":[1]}]}]}"#;
        assert!(parse_and_validate(bad, &ctx).unwrap_err().iter().any(|e| e.contains("S-2")));
    }

    #[test]
    fn valid_plan_passes_unchanged() {
        with_ctx(true, &["claude", "codex"], |ctx| {
            let text = r#"```json
            {"summary":"s","order":["S-3","S-1"],"reasons":{"S-3":"first"},
             "depends":[{"story":"S-3","on":"S-1","why":"w"}],
             "splits":[{"story":"S-2","phases":[{"scope":"a","criteria":[1,2],"depends_on":[]},{"scope":"b","criteria":[3],"depends_on":["S-3"]}]}],
             "alone":["S-1"],"conflicts":[["S-1","S-3"]],
             "assign":{"S-1":{"author":"claude","subagent":"android-dev","reviewer":"codex"}},
             "max_parallel":2}
            ```"#;
            let plan: RunPlan = serde_json::from_value(extract_json(text).unwrap()).unwrap();
            assert_eq!(validate(&plan, ctx).unwrap(), plan);
            assert_eq!(parse_and_validate(text, ctx).unwrap(), plan);
            assert!(validate(&RunPlan::default(), ctx).is_ok());
        });
    }

    /// I2, fix round 1: a plan that names a project agent (one from a component's
    /// `.claude/agents/`, which a worker under `--setting-sources user` cannot load) is
    /// rejected whole, because `subagents::discover` no longer offers it. So a kept plan from
    /// before the change (`plan_reuse`) falls back to the planning call, and a fresh answer
    /// naming one leaves the board to the rules: no run is given `--agent` with that name.
    #[test]
    fn a_plan_naming_a_project_agent_is_rejected() {
        let base = std::env::temp_dir().join(format!("mezkaa_i2_project_agent_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (home, root) = (base.join("home"), base.join("root"));
        for (dir, name) in [(&home, "android-dev"), (&root, "proj-dev")] {
            let d = dir.join(".claude").join("agents");
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join(format!("{name}.md")), format!("---\nname: {name}\ndescription: builds it\n---\nbody")).unwrap();
        }
        let subs = crate::subagents::discover(&home);
        let loops = vec![story("S-1", "f1", "ready", &[])];
        let engines = engines(&["claude", "codex"]);
        let criteria = HashMap::new();
        let ctx = PlanContext { loops: &loops, criteria: &criteria, engines: &engines, implementers: &[], reviewers: &[], subagents: &subs, feature_names: &HashMap::new(), locked: &HashSet::new(), started: &HashSet::new(), at_start: true };
        let plan = |sub: &str| {
            let mut p = RunPlan::default();
            p.assign.insert("S-1".into(), Assignment { author: Some("claude".into()), subagent: Some(sub.into()), reviewer: None });
            p
        };
        assert!(validate(&plan("android-dev"), &ctx).is_ok(), "a user agent is still offered");
        assert!(errs(validate(&plan("proj-dev"), &ctx)).contains("assign: S-1 subagent proj-dev is not a discovered subagent"));
        assert!(!build_plan_prompt(&ctx, &[], 2).contains("proj-dev"), "the prompt never offers it");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn one_bad_item_rejects_the_whole_plan_and_all_violations_are_listed() {
        with_ctx(true, &["claude", "codex"], |ctx| {
            let mut plan = RunPlan::default();
            plan.order = vec!["S-1".into(), "S-1".into(), "S-9".into()];
            plan.assign.insert("S-77".into(), Assignment::default());
            plan.reasons.insert("S-88".into(), "x".into());
            plan.alone = vec!["S-66".into()];
            plan.conflicts = vec![vec!["S-1".into(), "S-55".into()]];
            plan.max_parallel = Some(0);
            let e = errs(validate(&plan, ctx));
            for id in ["S-9", "S-77", "S-88", "S-66", "S-55", "S-1"] {
                assert!(e.contains(id), "{id} missing from: {e}");
            }
            assert!(e.contains("max_parallel"), "{e}");
            let mut ok = RunPlan::default();
            ok.assign.insert("S-77".into(), Assignment::default());
            assert!(errs(validate(&ok, ctx)).contains("S-77"));
        });
    }

    #[test]
    fn parse_failures_become_err() {
        with_ctx(true, &["claude"], |ctx| {
            assert!(parse_and_validate("nothing", ctx).is_err());
            assert!(parse_and_validate("{\"order\": \"S-1\"}", ctx).is_err());
        });
    }

    #[test]
    fn inferred_dependency_cycle_is_rejected() {
        with_ctx(true, &["claude"], |ctx| {
            // written S-2 -> S-1; inferred S-1 -> S-2 closes the cycle.
            let mut plan = RunPlan::default();
            plan.depends = vec![InferredDep { story: "S-1".into(), on: "S-2".into(), why: "".into() }];
            let e = errs(validate(&plan, ctx));
            assert!(e.contains("cycle") && e.contains("S-1"), "{e}");
            let mut self_dep = RunPlan::default();
            self_dep.depends = vec![InferredDep { story: "S-3".into(), on: "S-3".into(), why: "".into() }];
            assert!(errs(validate(&self_dep, ctx)).contains("S-3"));
            // An acyclic inference passes.
            let mut fine = RunPlan::default();
            fine.depends = vec![InferredDep { story: "S-3".into(), on: "S-2".into(), why: "".into() }];
            assert!(validate(&fine, ctx).is_ok());
        });
    }

    #[test]
    fn cross_feature_dependency_only_at_start_and_before_the_feature_starts() {
        let mut plan = RunPlan::default();
        plan.depends = vec![InferredDep { story: "S-3".into(), on: "S-5".into(), why: "".into() }];
        with_ctx(true, &["claude"], |ctx| assert!(validate(&plan, ctx).is_ok()));
        with_ctx(false, &["claude"], |ctx| assert!(errs(validate(&plan, ctx)).contains("S-3")));
        // A story of the dependent's feature has left Ready (it has a story branch).
        let loops = vec![
            story("S-1", "f1", "in_progress", &[]),
            story("S-3", "f1", "ready", &[]),
            story("S-5", "f2", "ready", &[]),
        ];
        let criteria = HashMap::new();
        let eng = engines(&["claude"]);
        let started: HashSet<String> = ["S-1".to_string()].into();
        let ctx = PlanContext { loops: &loops, criteria: &criteria, engines: &eng, implementers: &[], reviewers: &[], subagents: &[], feature_names: &HashMap::new(), locked: &HashSet::new(), started: &started, at_start: true };
        assert!(errs(validate(&plan, &ctx)).contains("S-3"));
    }

    #[test]
    fn split_must_partition_the_criteria_exactly() {
        let mk = |phases: Vec<Vec<usize>>| {
            let mut plan = RunPlan::default();
            plan.splits = vec![Split {
                story: "S-2".into(),
                phases: phases.into_iter().map(|c| SplitPhase { scope: "x".into(), criteria: c, depends_on: vec![] }).collect(),
            }];
            plan
        };
        with_ctx(true, &["claude"], |ctx| {
            assert!(validate(&mk(vec![vec![1, 2], vec![3]]), ctx).is_ok());
            assert!(errs(validate(&mk(vec![vec![1], vec![3]]), ctx)).contains("S-2"));
            assert!(errs(validate(&mk(vec![vec![1, 2], vec![2, 3]]), ctx)).contains("S-2"));
            assert!(errs(validate(&mk(vec![vec![1, 2, 3], vec![]]), ctx)).contains("S-2"));
            assert!(errs(validate(&mk(vec![vec![1, 2, 3]]), ctx)).contains("S-2"));
            assert!(errs(validate(&mk(vec![vec![1, 2], vec![0, 3]]), ctx)).contains("S-2"));
            // S-1 has one criterion: cannot be split.
            let mut one = mk(vec![vec![1], vec![]]);
            one.splits[0].story = "S-1".into();
            assert!(errs(validate(&one, ctx)).contains("S-1"));
            // phase dependency must be on the board
            let mut bad = mk(vec![vec![1, 2], vec![3]]);
            bad.splits[0].phases[1].depends_on = vec!["S-404".into()];
            assert!(errs(validate(&bad, ctx)).contains("S-404"));
        });
        with_ctx(false, &["claude"], |ctx| {
            assert!(errs(validate(&mk(vec![vec![1, 2], vec![3]]), ctx)).contains("S-2"));
        });
        // Not a fresh `ready` story (started: it has a story branch): refused.
        let loops = vec![story("S-2", "f1", "in_progress", &[])];
        let mut criteria = HashMap::new();
        criteria.insert("S-2".to_string(), crit(3));
        let eng = engines(&["claude"]);
        let started: HashSet<String> = ["S-2".to_string()].into();
        let ctx = PlanContext { loops: &loops, criteria: &criteria, engines: &eng, implementers: &[], reviewers: &[], subagents: &[], feature_names: &HashMap::new(), locked: &HashSet::new(), started: &started, at_start: true };
        assert!(errs(validate(&mk(vec![vec![1, 2], vec![3]]), &ctx)).contains("S-2"));
    }

    /// A plan that sets S-7's feature, splits S-7, and makes S-7 (feature f2)
    /// wait on S-5 (feature f1), over a board where S-7 is `in_progress`.
    /// `started` says which stories have a story branch.
    fn plan_an_in_progress_story(started: &HashSet<String>) -> (Result<RunPlan, Vec<String>>, Result<RunPlan, Vec<String>>) {
        let loops = vec![story("S-5", "f1", "ready", &[]), story("S-7", "f2", "in_progress", &[])];
        let criteria: HashMap<String, Vec<String>> = [("S-7".to_string(), crit(3))].into();
        let eng = engines(&["claude"]);
        let names = HashMap::new();
        let locked = HashSet::new();
        let ctx = PlanContext {
            loops: &loops, criteria: &criteria, engines: &eng, implementers: &[], reviewers: &[], subagents: &[],
            feature_names: &names, locked: &locked, started, at_start: true,
        };
        let mut features = RunPlan::default();
        features.features.insert("S-7".into(), "Trips".into());
        let mut shape = RunPlan::default();
        shape.splits = vec![split_of("S-7", &[])];
        shape.depends = vec![InferredDep { story: "S-7".into(), on: "S-5".into(), why: "".into() }];
        (validate(&features, &ctx), validate(&shape, &ctx))
    }

    #[test]
    fn an_in_progress_story_without_a_branch_is_planned_as_fresh() {
        let (features, shape) = plan_an_in_progress_story(&HashSet::new());
        let features = features.expect("feature entries never reject the plan");
        assert_eq!(features.features, BTreeMap::from([("S-7".to_string(), "Trips".to_string())]), "feature accepted");
        assert!(features.feature_notes.is_empty(), "{:?}", features.feature_notes);
        let shape = shape.expect("split and cross-feature dependency accepted");
        assert_eq!(shape.splits.len(), 1);
        assert_eq!(shape.depends.len(), 1);
    }

    #[test]
    fn an_in_progress_story_with_a_branch_is_already_started() {
        let started: HashSet<String> = ["S-7".to_string()].into();
        let (features, shape) = plan_an_in_progress_story(&started);
        let features = features.expect("feature entries never reject the plan");
        assert!(features.features.is_empty());
        assert_eq!(features.feature_notes, vec!["plan: feature for S-7 kept (already started)".to_string()]);
        let e = errs(shape);
        assert!(e.contains("splits: S-7 is not a fresh ready story"), "{e}");
        assert!(
            e.contains("depends: S-7 on S-5 crosses features, allowed only at the start before the feature has started"),
            "{e}"
        );
    }

    /// Spec §6 ("its work so far is kept"): an answered ticket is `ready` by
    /// status (the answer set it so) but its work is on its story branch, so
    /// Start's plan neither splits it nor moves its feature. One with no
    /// branch yet is planned as fresh.
    #[test]
    fn an_answered_ticket_with_a_branch_is_already_started() {
        let plan = |answered: bool, started: &HashSet<String>| {
            let mut s7 = story("S-7", "f2", "ready", &[]);
            s7.answered = answered;
            let loops = vec![story("S-5", "f1", "ready", &[]), s7];
            let criteria: HashMap<String, Vec<String>> = [("S-7".to_string(), crit(3))].into();
            let eng = engines(&["claude"]);
            let (names, locked) = (HashMap::new(), HashSet::new());
            let ctx = PlanContext {
                loops: &loops, criteria: &criteria, engines: &eng, implementers: &[], reviewers: &[], subagents: &[],
                feature_names: &names, locked: &locked, started, at_start: true,
            };
            let mut features = RunPlan::default();
            features.features.insert("S-7".into(), "Trips".into());
            let mut shape = RunPlan::default();
            shape.splits = vec![split_of("S-7", &[])];
            (validate(&features, &ctx), validate(&shape, &ctx))
        };
        let branch: HashSet<String> = ["S-7".to_string()].into();
        let (features, shape) = plan(true, &branch);
        let features = features.expect("feature entries never reject the plan");
        assert!(features.features.is_empty(), "its feature is not moved: {:?}", features.features);
        assert_eq!(features.feature_notes, vec!["plan: feature for S-7 kept (already started)".to_string()]);
        assert!(errs(shape).contains("splits: S-7 is not a fresh ready story"));
        // No branch: nothing was kept, so it is planned as fresh.
        let (features, shape) = plan(true, &HashSet::new());
        assert_eq!(features.unwrap().features.len(), 1);
        assert!(shape.is_ok());
        // A ready ticket that was not answered stays fresh (its branch is an old one).
        let (features, shape) = plan(false, &branch);
        assert_eq!(features.unwrap().features.len(), 1);
        assert!(shape.is_ok());
    }

    fn split_of(id: &str, deps2: &[&str]) -> Split {
        Split {
            story: id.into(),
            phases: vec![
                SplitPhase { scope: "a".into(), criteria: vec![1, 2], depends_on: vec![] },
                SplitPhase { scope: "b".into(), criteria: vec![3], depends_on: deps2.iter().map(|d| d.to_string()).collect() },
            ],
        }
    }

    #[test]
    fn a_story_is_split_at_most_once() {
        with_ctx(true, &["claude"], |ctx| {
            let mut plan = RunPlan::default();
            plan.splits = vec![split_of("S-2", &[]), split_of("S-2", &[])];
            let e = errs(validate(&plan, ctx));
            assert!(e.contains("S-2") && e.contains("more than once"), "{e}");
            plan.splits.pop();
            assert!(validate(&plan, ctx).is_ok());
        });
    }

    #[test]
    fn a_split_phase_cannot_depend_on_its_own_story() {
        with_ctx(true, &["claude"], |ctx| {
            let mut plan = RunPlan::default();
            plan.splits = vec![split_of("S-2", &["S-2"])];
            let e = errs(validate(&plan, ctx));
            assert!(e.contains("S-2") && e.contains("its own story"), "{e}");
        });
    }

    #[test]
    fn split_phase_dependencies_count_in_the_cycle_check() {
        with_ctx(true, &["claude"], |ctx| {
            // A phase of S-2 waits on S-3, and the plan makes S-3 wait on S-2:
            // once S-2 is split, S-3 and S-2-P2 would wait on each other.
            let mut plan = RunPlan::default();
            plan.splits = vec![split_of("S-2", &["S-3"])];
            plan.depends = vec![InferredDep { story: "S-3".into(), on: "S-2".into(), why: "".into() }];
            let e = errs(validate(&plan, ctx));
            assert!(e.contains("cycle") && e.contains("S-3"), "{e}");
            // The phase dependency alone is fine.
            plan.depends.clear();
            assert!(validate(&plan, ctx).is_ok());
        });
    }

    #[test]
    fn assignment_rules() {
        let one = |a: Assignment| {
            let mut plan = RunPlan::default();
            plan.assign.insert("S-1".into(), a);
            plan
        };
        let asg = |author: Option<&str>, sub: Option<&str>, rev: Option<&str>| Assignment {
            author: author.map(Into::into),
            subagent: sub.map(Into::into),
            reviewer: rev.map(Into::into),
        };
        with_ctx(true, &["claude", "codex", "agy"], |ctx| {
            assert!(validate(&one(asg(Some("agy"), None, None)), ctx).is_ok(), "agy may author");
            assert!(errs(validate(&one(asg(Some("claude"), None, Some("claude"))), ctx)).contains("S-1"));
            assert!(errs(validate(&one(asg(Some("nope"), None, None)), ctx)).contains("S-1"));
            assert!(errs(validate(&one(asg(None, None, Some("nope"))), ctx)).contains("S-1"));
            assert!(errs(validate(&one(asg(Some("claude"), Some("ghost"), None)), ctx)).contains("S-1"));
            assert!(errs(validate(&one(asg(Some("claude"), Some("--foo"), None)), ctx)).contains("S-1"));
            // subagent's engine must be the author's
            assert!(errs(validate(&one(asg(Some("codex"), Some("android-dev"), None)), ctx)).contains("S-1"));
            assert!(validate(&one(asg(Some("claude"), Some("android-dev"), Some("codex"))), ctx).is_ok());
        });
        with_ctx(true, &["claude"], |ctx| {
            assert!(validate(&one(asg(Some("claude"), None, Some("claude"))), ctx).is_ok());
        });
    }

    #[test]
    fn replan_prompt_lists_running_stories_and_their_marks() {
        let mut loops = vec![story("S-1", "f1", "ready", &[]), story("S-2", "f1", "ready", &[]), story("S-4", "f1", "ready", &[])];
        loops[0].phase = Phase::Fixing;
        loops[0].alone = true;
        loops[0].conflicts = vec!["S-2".into()];
        loops[0].author = Some("claude".into());
        loops[0].assigned_reviewer = Some("codex".into());
        loops[0].subagent = Some("android-dev".into());
        loops[2].phase = Phase::InReview;
        let criteria = HashMap::new();
        let engines = engines(&["claude", "codex"]);
        let (names, locked, started) = (HashMap::new(), HashSet::new(), HashSet::new());
        let mk = |at_start| PlanContext { loops: &loops, criteria: &criteria, engines: &engines, implementers: &[], reviewers: &[], subagents: &[], feature_names: &names, locked: &locked, started: &started, at_start };
        let text = build_plan_prompt(&mk(false), &[], 3);
        let section = text.split("## Running stories").nth(1).expect("a running-stories section").split("\n## ").next().unwrap();
        assert!(section.contains("S-1"), "{section}");
        for mark in ["runs alone", "never together with S-2", "author claude", "reviewer codex", "subagent android-dev"] {
            assert!(section.contains(mark), "{mark} missing: {section}");
        }
        assert!(!section.contains("S-2 -") && !section.contains("S-4"), "only running stories: {section}");
        assert!(!build_plan_prompt(&mk(true), &[], 3).contains("## Running stories"), "the start has none");
    }

    #[test]
    fn prompt_lists_ready_stories_and_the_contract() {
        with_ctx(true, &["claude", "codex"], |ctx| {
            let p = ParsedStory {
                frontmatter: Frontmatter { id: "S-1".into(), title: "Login".into(), ..Default::default() },
                body: String::new(),
                file: "S-1.md".into(),
                error: None,
            };
            let text = build_plan_prompt(ctx, &[p], 3);
            for needle in ["S-1", "Login", "1. c1", "claude", "codex", "android-dev", "3", "read-only"] {
                assert!(text.contains(needle), "{needle} missing");
            }
            assert!(text.trim_end().ends_with("Answer with one JSON object in a ```json block."));
        });
    }

    #[test]
    fn plan_features_parse_and_default_empty() {
        with_ctx(true, &["claude"], |ctx| {
            let plan = parse_and_validate(r#"{"features": {"S-1": "Trips", "S-3": "Trips"}}"#, ctx).unwrap();
            assert_eq!(plan.features.get("S-1").map(String::as_str), Some("Trips"));
            assert_eq!(plan.features.get("S-3").map(String::as_str), Some("Trips"));
            assert!(plan.feature_notes.is_empty());
            assert!(parse_and_validate(r#"{"order": ["S-1"]}"#, ctx).unwrap().features.is_empty());
            assert!(RunPlan::default().features.is_empty());
            // Notes are Mezkaa's own: an answer cannot carry them.
            let forged = parse_and_validate(r#"{"feature_notes": ["plan: x"]}"#, ctx).unwrap();
            assert!(forged.feature_notes.is_empty());
        });
    }

    #[test]
    fn invalid_feature_entries_are_dropped_and_the_rest_applies() {
        let loops = vec![
            story("S-1", "f1", "ready", &[]),
            story("S-2", "f1", "ready", &[]),
            story("S-3", "f1", "ready", &[]),
            story("S-4", "old", "ready", &[]),
            story("S-5", "f2", "ready", &[]),
            story("S-6", "f2", "in_review", &[]),
            story("S-7", "f2", "in_progress", &[]),
        ];
        let criteria = HashMap::new();
        let eng = engines(&["claude"]);
        let names: HashMap<String, String> =
            [("S-1", "f1"), ("S-2", "f1"), ("S-3", "f1"), ("S-4", "old"), ("S-5", "f2"), ("S-6", "f2")]
                .iter()
                .map(|(i, n)| (i.to_string(), n.to_string()))
                .collect();
        let locked: HashSet<String> = ["S-4".to_string()].into();
        // S-7 has a story branch: resumed.
        let started: HashSet<String> = ["S-7".to_string()].into();
        let mk = |at_start| PlanContext {
            loops: &loops, criteria: &criteria, engines: &eng, implementers: &[], reviewers: &[], subagents: &[],
            feature_names: &names, locked: &locked, started: &started, at_start,
        };
        let mut plan = RunPlan { order: vec!["S-1".into()], ..Default::default() };
        for (id, name) in [
            ("S-1", "Trips"),   // accepted
            ("S-3", "trips"),   // its slug is S-1's "Trips"
            ("S-2", "  "),      // blank
            ("S-9", "X"),       // not on the board
            ("S-6", "X"),       // not ready
            ("S-4", "New"),     // locked
            ("S-5", "F1"),      // its slug is S-2's kept "f1"
            ("S-7", "Y"),       // resumed: its work started on f2
        ] {
            plan.features.insert(id.into(), name.into());
        }
        let ok = validate(&plan, &mk(true)).expect("feature entries never reject the plan");
        assert_eq!(ok.order, vec!["S-1".to_string()], "the rest applies");
        assert_eq!(ok.features, BTreeMap::from([("S-1".to_string(), "Trips".to_string())]));
        let notes = ok.feature_notes.join(" | ");
        for id in ["S-2", "S-3", "S-4", "S-5", "S-6", "S-7", "S-9"] {
            assert!(notes.contains(&format!("plan: feature for {id} kept (")), "{id} missing from: {notes}");
        }
        assert_eq!(ok.feature_notes.len(), 7, "{notes}");
        assert!(notes.contains("feature for S-7 kept (already started)"), "{notes}");
        assert!(notes.contains("feature for S-4 kept (its feature already has a pushed branch or PR)"), "{notes}");
        // A re-plan never regroups.
        let later = validate(&plan, &mk(false)).unwrap();
        assert!(later.features.is_empty());
        assert_eq!(later.feature_notes.len(), 8);
        // Another field's violation still rejects the whole plan.
        let mut bad = plan.clone();
        bad.order.push("S-77".into());
        assert!(errs(validate(&bad, &mk(true))).contains("S-77"));
    }

    #[test]
    fn the_prompt_shows_current_feature_names_and_marks_locked_stories() {
        let loops = vec![story("S-1", "trips", "ready", &[]), story("S-2", "old", "ready", &[])];
        let criteria = HashMap::new();
        let eng = engines(&["claude"]);
        let names: HashMap<String, String> = [("S-1".to_string(), "Trips".to_string())].into();
        let locked: HashSet<String> = ["S-2".to_string()].into();
        let ctx = PlanContext {
            loops: &loops, criteria: &criteria, engines: &eng, implementers: &[], reviewers: &[], subagents: &[],
            feature_names: &names, locked: &locked, started: &HashSet::new(), at_start: true,
        };
        let parsed = |id: &str| ParsedStory {
            frontmatter: Frontmatter { id: id.into(), title: "T".into(), ..Default::default() },
            body: String::new(),
            file: format!("{id}.md"),
            error: None,
        };
        let text = build_plan_prompt(&ctx, &[parsed("S-1"), parsed("S-2")], 2);
        assert!(text.contains("- feature: Trips\n"), "{text}");
        assert!(text.contains("- feature: old (locked"), "{text}");
        assert!(text.contains("\"features\""), "{text}");
        assert!(text.contains("one PR"), "{text}");
    }

    #[test]
    fn the_plan_prompt_gives_each_story_its_text() {
        let f = "/r/.mezkaa/stories/S-1.md";
        assert_eq!(
            story_text_block("  Requirement 2: bands are A and B.\n", f),
            "- story text (from /r/.mezkaa/stories/S-1.md):\n<<<\nRequirement 2: bands are A and B.\n>>>\n"
        );
        assert_eq!(story_text_block("", f), "");
        assert_eq!(story_text_block(" \n\t ", f), "");
        let long = story_text_block(&"é".repeat(4100), f);
        let want = format!(
            "- story text (from {f}):\n<<<\n{}\n… (cut; read the rest in {f})\n>>>\n",
            "é".repeat(4000)
        );
        assert_eq!(long, want);
        assert_eq!(story_text_block("a <<< b >>> c", f), format!("- story text (from {f}):\n<<<\na <<< b >>> c\n>>>\n"));

        let loops = vec![story("S-1", "f", "ready", &[]), story("S-2", "f", "ready", &[])];
        let criteria: HashMap<String, Vec<String>> = [("S-1".to_string(), vec!["Bands work".to_string()])].into();
        let eng = engines(&["claude"]);
        let ctx = PlanContext {
            loops: &loops, criteria: &criteria, engines: &eng, implementers: &[], reviewers: &[], subagents: &[],
            feature_names: &HashMap::new(), locked: &HashSet::new(), started: &HashSet::new(), at_start: true,
        };
        let parsed = |id: &str, body: &str| ParsedStory {
            frontmatter: Frontmatter { id: id.into(), title: "T".into(), ..Default::default() },
            body: body.into(),
            file: f.into(),
            error: None,
        };
        let text = build_plan_prompt(&ctx, &[parsed("S-1", "Requirement 2: bands are A and B."), parsed("S-2", "")], 2);
        let block = story_text_block("Requirement 2: bands are A and B.", f);
        let at = text.find(&block).unwrap_or_else(|| panic!("{text}"));
        assert!(text.find("1. Bands work").unwrap() < at, "{text}");
        assert!(at < text.find("### S-2").unwrap(), "{text}");
        assert!(text.contains("Each story's full text is given under \"story text\"; plan from it."), "{text}");
    }

    #[test]
    fn the_story_texts_share_one_budget() {
        let eng = engines(&["claude"]);
        let prompt_for = |bodies: &[String]| {
            let loops: Vec<_> = (1..=bodies.len()).map(|i| story(&format!("S-{i:02}"), "f", "ready", &[])).collect();
            let criteria: HashMap<String, Vec<String>> = HashMap::new();
            let ctx = PlanContext {
                loops: &loops, criteria: &criteria, engines: &eng, implementers: &[], reviewers: &[], subagents: &[],
                feature_names: &HashMap::new(), locked: &HashSet::new(), started: &HashSet::new(), at_start: true,
            };
            let parsed: Vec<ParsedStory> = bodies
                .iter()
                .enumerate()
                .map(|(i, b)| ParsedStory {
                    frontmatter: Frontmatter { id: format!("S-{:02}", i + 1), title: "T".into(), ..Default::default() },
                    body: b.clone(),
                    file: format!("/r/S-{:02}.md", i + 1),
                    error: None,
                })
                .collect();
            build_plan_prompt(&ctx, &parsed, 2)
        };
        let pointer = |n: usize| format!("- story text: not included, the prompt is full; read /r/S-{n:02}.md\n");
        let has_block = |t: &str, n: usize| t.contains(&format!("- story text (from /r/S-{n:02}.md):\n<<<\n"));
        let big = "x".repeat(4000);

        let mut bodies: Vec<String> = vec![big.clone(); 17];
        bodies.push("short".into());
        let t = prompt_for(&bodies);
        for n in 1..=15 {
            assert!(has_block(&t, n), "S-{n}");
            assert!(!t.contains(&pointer(n)), "S-{n}");
        }
        for n in 16..=18 {
            assert!(t.contains(&pointer(n)), "S-{n}");
            assert!(!has_block(&t, n), "S-{n}");
        }
        assert_eq!(t.matches("<<<\n").count(), 15);

        let mut bodies: Vec<String> = vec![big.clone(); 14];
        bodies.push("short".into());
        bodies.push(big.clone());
        bodies.push("tiny".into());
        let t = prompt_for(&bodies);
        for n in [1, 14, 15, 17] {
            assert!(has_block(&t, n), "S-{n}");
        }
        assert!(t.contains(&pointer(16)) && !has_block(&t, 16));
        assert_eq!(t.matches("<<<\n").count(), 16);
    }

    #[test]
    fn plan_assigning_a_non_implementer_is_rejected() {
        let loops = vec![story("S-1", "f1", "ready", &[])];
        let criteria = HashMap::new();
        let (eng, imp, rev) = (engines(&["claude", "codex"]), engines(&["claude"]), engines(&["codex"]));
        let ctx = PlanContext {
            loops: &loops, criteria: &criteria, engines: &eng, implementers: &imp, reviewers: &rev, subagents: &[], feature_names: &HashMap::new(), locked: &HashSet::new(), started: &HashSet::new(), at_start: true,
        };
        let one = |author: &str, reviewer: Option<&str>| {
            let mut plan = RunPlan::default();
            let a = Assignment { author: Some(author.into()), subagent: None, reviewer: reviewer.map(Into::into) };
            plan.assign.insert("S-1".into(), a);
            plan
        };
        let e = errs(validate(&one("codex", None), &ctx));
        assert!(e.contains("S-1 author codex is not an implementer"), "{e}");
        let e = errs(validate(&one("claude", Some("claude")), &ctx));
        assert!(e.contains("S-1 reviewer claude is not a reviewer"), "{e}");
        assert!(validate(&one("claude", Some("codex")), &ctx).is_ok());
        // Reviewers that are only the author: it reviews itself.
        let ctx_self = PlanContext { reviewers: &imp, ..ctx };
        assert!(validate(&one("claude", Some("claude")), &ctx_self).is_ok());
        // The prompt names who may author and who may review.
        let text = build_plan_prompt(&ctx, &[], 2);
        assert!(text.contains("Implementers (author, fix and repair): claude"), "{text}");
        assert!(text.contains("Reviewers: codex"), "{text}");
    }

    #[test]
    fn plan_prompt_pins_the_subagent_assignment_rule() {
        let (criteria, names, locked) = (HashMap::new(), HashMap::new(), HashSet::new());
        let eng = vec!["claude".to_string()];
        let ctx = PlanContext {
            loops: &[], criteria: &criteria, engines: &eng, implementers: &[], reviewers: &[], subagents: &[],
            feature_names: &names, locked: &locked, started: &HashSet::new(), at_start: true,
        };
        let text = build_plan_prompt(&ctx, &[], 2);
        assert!(text.contains("A subagent becomes the story's implementing developer"), "{text}");
        assert!(text.contains("fits implementing that whole story"), "{text}");
        assert!(text.contains("Never assign a subagent whose specialty is testing, reviewing, debugging, documentation, planning, exploring or cleanup"), "{text}");
        assert!(text.contains("When none clearly fits, omit subagent"), "{text}");
    }
}
