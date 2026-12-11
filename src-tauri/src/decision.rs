//! Pure primitives for Judge-mediated decision resolution: parse an engine's
//! `NEEDS_DECISION:` block, parse the Judge engine's `DECISION:` verdict, and
//! route a ruling through the decision policy. It also renders a story's
//! decision log as a prompt section for later runs (`rulings_section`). No process I/O —
//! the loop (Slice 3) supplies the engine output these functions parse.

use crate::stories::ParsedStory;

/// Appended to every edit-capable engine prompt (author + fix runs). Tells the
/// engine it is running unattended and, instead of stopping to ask a human,
/// to emit a `NEEDS_DECISION:` block the Judge loop parses with
/// `parse_needs_decision`. Kept as one shared constant so the author and fix
/// prompts can never drift on the block format.
pub const DECISION_CONTRACT: &str = "\n\n---\n\n\
You are running UNATTENDED — no human will answer questions during this run. Do NOT \
stop to ask for permission, confirmation, or a decision. Resolve routine choices \
yourself from the story, its acceptance criteria, the linked design, and the \
conventions of the existing code, and keep working until the story is complete.\n\n\
Only if you hit a genuine fork you cannot resolve from those sources, STOP and emit \
EXACTLY this block as the last thing you output (nothing after it) so the Judge can \
decide for you:\n\n\
NEEDS_DECISION:\n\
question: <one line — what you need decided>\n\
options:\n\
  - A: <first option>\n\
  - B: <second option>\n\
recommendation: <A | B | none>\n\
context: <why you cannot proceed without this>\n";

/// A question a working engine emitted instead of finishing, parsed from a
/// `NEEDS_DECISION:` block in its terminal output.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingDecision {
    pub question: String,
    /// Option lines verbatim after the leading `- `, e.g. "A: use a Dialog".
    pub options: Vec<String>,
    /// The option key the agent leans to (e.g. "A"), if any and not "none".
    pub recommendation: Option<String>,
    pub context: String,
    /// `Some(finding)` when this is the keep/remove decision on an
    /// out-of-scope change the author justified (`scope::scope_decision`).
    /// `finding` is the reviewer's scope issue the justification matched,
    /// untagged (Ruling R13a), never the author's wording;
    /// `reap` then applies the answer as a scope ruling instead of handing
    /// the developer a continuation. `None` for an engine's own question.
    pub scope_finding: Option<String>,
}

impl PendingDecision {
    /// The answer to use if the Judge itself cannot decide (full-mode fallback):
    /// the recommended option's full text, else the first option, else None.
    pub fn fallback_answer(&self) -> Option<String> {
        if let Some(key) = &self.recommendation {
            if let Some(opt) = self.options.iter().find(|o| {
                o.split(':').next().map(|k| k.trim().eq_ignore_ascii_case(key)).unwrap_or(false)
            }) {
                return Some(opt.clone());
            }
        }
        self.options.first().cloned()
    }
}

/// Parse a `NEEDS_DECISION:` block from an engine's terminal output. Mirrors the
/// `VERDICT:` convention: scan for the LAST `NEEDS_DECISION:` line, then read the
/// `question:` / `options:` / `recommendation:` / `context:` keys beneath it until
/// the next blank line or a line that is neither a key nor an `-` option. Returns
/// None when no block is present → the run is treated as Completed by the loop.
pub fn parse_needs_decision(output: &str) -> Option<PendingDecision> {
    let lines: Vec<&str> = output.lines().collect();
    let start = lines
        .iter()
        .rposition(|l| l.trim().eq_ignore_ascii_case("NEEDS_DECISION:"))?;

    let mut question = String::new();
    let mut options: Vec<String> = Vec::new();
    let mut recommendation: Option<String> = None;
    let mut context = String::new();
    let mut in_options = false;

    for raw in &lines[start + 1..] {
        let line = raw.trim();
        if line.is_empty() {
            if in_options { continue; } // allow no blank inside options; a blank ends the block otherwise
            break;
        }
        if let Some(rest) = line.strip_prefix("- ") {
            if in_options { options.push(rest.trim().to_string()); continue; }
        }
        let (key, val) = match line.split_once(':') {
            Some((k, v)) => (k.trim().to_lowercase(), v.trim().to_string()),
            None => break,
        };
        in_options = false;
        match key.as_str() {
            "question" => question = val,
            "options" => in_options = true,
            "recommendation" => {
                let v = val.to_lowercase();
                recommendation = (!v.is_empty() && v != "none").then_some(val);
            }
            "context" => context = val,
            _ => break,
        }
    }

    Some(PendingDecision { question, options, recommendation, context, scope_finding: None })
}

/// How well-grounded the Judge's answer is. `Assumption` is the fail-closed
/// default for any garbled verdict — an unparseable answer is never treated as
/// spec-backed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Basis {
    SpecDerived,
    Assumption,
    CannotDecide,
    /// No option can be carried out by the developer in this run: something
    /// outside the story's code must change first. The answer says what.
    Blocked,
}

/// The Judge engine's answer to a `PendingDecision`.
#[derive(Clone, Debug, PartialEq)]
pub struct JudgeDecision {
    /// The decided answer to hand back to the developer. Non-empty for any
    /// actionable verdict; empty exactly when `basis == CannotDecide` (no
    /// actionable answer could be recovered).
    pub answer: String,
    pub basis: Basis,
    pub rationale: String,
    /// The debate that produced this ruling, one entry per step
    /// (`"Orchestrator draft: …"`, `"Munazir: …"`, `"Ruling: …"`), each at
    /// most `DEBATE_ENTRY_CHARS` chars. Empty for an undebated answer.
    pub debate: Vec<String>,
}

/// The most chars one debate entry keeps.
pub const DEBATE_ENTRY_CHARS: usize = 1500;

/// Parse the Judge engine's `DECISION:` / `BASIS:` / `RATIONALE:` output. Anchors
/// on the LAST `DECISION:` line and reads `BASIS`/`RATIONALE` only from at or after
/// it, so a stale `BASIS: spec-derived` from an EARLIER block can never pair with a
/// later answer — this mirrors the coherent last-`VERDICT:` scan in
/// `orchestrator::parse_verdict`. Fail-closed: a missing or unrecognized `BASIS`
/// resolves to `Assumption`, never `SpecDerived`. An answer of literally
/// `CANNOT_DECIDE` or `-`, or `BASIS: cannot_decide`, yields `Basis::CannotDecide`.
/// If no actionable answer can be recovered, the verdict is coerced to
/// `CannotDecide` so "answer empty ⇔ CannotDecide" holds and the loop never
/// proceeds on empty/garbage.
pub fn parse_judge_decision(output: &str) -> JudgeDecision {
    let lines: Vec<&str> = output.lines().collect();
    fn is_key(l: &str, name: &str) -> bool {
        l.trim().split_once(':').map(|(k, _)| k.trim().eq_ignore_ascii_case(name)).unwrap_or(false)
    }
    fn value_of(l: &str) -> String {
        l.trim().split_once(':').map(|(_, v)| v.trim().to_string()).unwrap_or_default()
    }

    // The block to read is the one that begins at the last `DECISION:` line.
    let dec_idx = lines.iter().rposition(|l| is_key(l, "DECISION"));
    let field_after = |name: &str| -> Option<String> {
        let start = dec_idx.map(|i| i + 1).unwrap_or(lines.len());
        lines[start..].iter().find(|l| is_key(l, name)).map(|l| value_of(l))
    };

    let raw_answer = dec_idx.map(|i| value_of(lines[i]));
    let raw_basis = field_after("BASIS").map(|s| s.to_lowercase());

    let answer_is_cannot = raw_answer.as_deref()
        .map(|a| a.trim().eq_ignore_ascii_case("CANNOT_DECIDE") || a.trim() == "-")
        .unwrap_or(false);

    let mut basis = match raw_basis.as_deref() {
        Some("blocked") => Basis::Blocked,
        _ if answer_is_cannot => Basis::CannotDecide,
        Some("cannot_decide") | Some("cannot-decide") => Basis::CannotDecide,
        Some("spec-derived") | Some("spec_derived") => Basis::SpecDerived,
        _ => Basis::Assumption, // fail-closed
    };

    let mut answer = match &basis {
        Basis::CannotDecide => String::new(),
        // `blocked` with no usable answer still says something the owner can read.
        Basis::Blocked => raw_answer.clone().filter(|a| !a.trim().is_empty() && !answer_is_cannot)
            .unwrap_or_else(|| BLOCKED_NO_ANSWER.to_string()),
        _ => raw_answer.clone().filter(|a| !a.trim().is_empty()).unwrap_or_else(|| {
            // No usable DECISION value: fall back to the last non-empty line that is
            // NOT a labeled field (so BASIS/RATIONALE/etc. never leak in as the
            // "answer") and is not an option bullet.
            lines.iter().rev()
                .map(|l| l.trim())
                .find(|l| !l.is_empty() && !is_labeled_line(l))
                .unwrap_or("")
                .to_string()
        }),
    };

    // Honor "answer empty ⇔ CannotDecide": if no actionable answer survived,
    // coerce to CannotDecide so the loop uses the developer's own
    // fallback rather than proceeding on an empty/garbage answer.
    if !matches!(basis, Basis::CannotDecide) && answer.trim().is_empty() {
        basis = Basis::CannotDecide;
        answer = String::new();
    }

    let rationale = field_after("RATIONALE").unwrap_or_default();
    JudgeDecision { answer, basis, rationale, debate: Vec::new() }
}

/// True if a line begins with a recognized `key:` label or an option bullet, so
/// the answer fallback can skip it and never surface a label's own text as the
/// answer.
fn is_labeled_line(line: &str) -> bool {
    let t = line.trim();
    if t.starts_with("- ") { return true; }
    matches!(
        t.split_once(':').map(|(k, _)| k.trim().to_lowercase()).as_deref(),
        Some("decision") | Some("basis") | Some("rationale")
            | Some("question") | Some("options") | Some("recommendation") | Some("context")
    )
}

/// The answer of a `blocked` ruling that came with none.
const BLOCKED_NO_ANSWER: &str = "the owner must unblock this story";

/// What the loop should do with a Judge ruling.
#[derive(Clone, Debug, PartialEq)]
pub enum DecisionAction {
    /// Re-dispatch the developer carrying `answer`. `flagged` marks the decision
    /// for prominent scrutiny at the PR gate.
    Proceed { answer: String, flagged: bool },
    /// Park the story into NEEDS_HUMAN and let the autopilot pull the next one.
    Park { reason: String },
}

/// Build the prompt that drives the Judge engine to answer one `PendingDecision`
/// as the empowered human. It gets the story + acceptance criteria, the engine's
/// question/options/context, and any decisions already made for this story (so
/// successive answers stay consistent). It must end with the `DECISION` contract
/// `parse_judge_decision` reads.
pub fn build_judge_decision_prompt(
    story: &ParsedStory,
    pending: &PendingDecision,
    decision_log: &[String],
) -> String {
    let options = if pending.options.is_empty() {
        "(none offered)".to_string()
    } else {
        pending.options.iter().map(|o| format!("  - {o}")).collect::<Vec<_>>().join("\n")
    };
    // A scope decision states the author's case and the fail-closed default
    // instead of the lean (Ruling R13d): its recommendation is B (remove,
    // see `scope::scope_decision`), which is not what the author argued.
    let lean = match pending.scope_finding {
        Some(_) => "The author argues to keep this change (option A). If you cannot decide, the default is B (remove), because out-of-scope changes block by default.".to_string(),
        None => format!("Developer's own lean: {}", pending.recommendation.as_deref().unwrap_or("none")),
    };
    let prior = if decision_log.is_empty() {
        String::new()
    } else {
        format!(
            "\n\n## Earlier decisions on this story (stay consistent with these)\n{}",
            decision_log.iter().map(|d| format!("- {d}")).collect::<Vec<_>>().join("\n")
        )
    };
    format!(
        "# Decision needed on {id} — {title}\n\n\
You are the Judge. A developer engine working UNATTENDED on this story hit a fork it \
could not resolve and asked for a decision. Decide as the empowered human would: pick \
the answer most consistent with the story, its acceptance criteria, the linked design, \
and the conventions of the existing code. Do NOT ask a question back.\n\n\
## Story\n{body}\n\n\
## The developer's question\n{question}\n\n## Options\n{options}\n\n\
{lean}\n\n## Why they are blocked\n{context}{prior}\n\n\
---\n\n\
End your reply with EXACTLY these three lines and nothing after (no backticks, no bullets):\n\
DECISION: <the answer to act on, or the literal CANNOT_DECIDE>\n\
BASIS: spec-derived | assumption | cannot_decide | blocked \
(spec-derived = follows from the story/ACs/design/conventions; assumption = a \
defensible best-guess with no spec support; cannot_decide = you can form no \
defensible answer; blocked = no option can be carried out by the developer in this \
run, because something outside the story's code must change first (a project check, \
a setting, an access): then DECISION says what the owner must change)\n\
RATIONALE: <one line>",
        id = story.frontmatter.id,
        title = story.frontmatter.title,
        body = story.body,
        question = pending.question,
        options = options,
        lean = lean,
        context = pending.context,
        prior = prior,
    )
}

/// Defuse the separators `timeline::split_attempts` reads back, in text that
/// goes inside a park reason.
pub(crate) fn defuse_separators(s: &str) -> String {
    s.replace(". Why: ", ". Why - ").replace(". Attempts: ", ". Attempts - ")
}

/// A Judge's free-text answer as the text of a park reason: one line, the
/// reason separators defused, cut to 300 characters plus `…`.
fn park_text(answer: &str) -> String {
    let one = defuse_separators(&answer.split_whitespace().collect::<Vec<_>>().join(" "));
    if one.chars().count() > 300 {
        format!("{}\u{2026}", one.chars().take(300).collect::<String>())
    } else {
        one
    }
}

/// Route a ruling. A fork always gets a ruling: a non-empty answer proceeds
/// (flagged for the PR gate unless it is spec-derived); a `CannotDecide`
/// proceeds on the developer's own `fallback` (recommendation, else first
/// option), flagged; only a question that offered no options can park. A
/// `Blocked` ruling parks at once, unless `scope` is true (a scope decision).
pub fn resolve_policy(decision: &JudgeDecision, fallback: Option<&str>, scope: bool) -> DecisionAction {
    let has_answer = !decision.answer.trim().is_empty();
    match &decision.basis {
        // A `Blocked` ruling parks at once. A scope decision is always
        // decidable, so there it falls to the default below, as `CannotDecide`.
        Basis::Blocked if !scope => DecisionAction::Park {
            reason: format!("needs the owner: {}", park_text(&decision.answer)),
        },
        Basis::SpecDerived if has_answer => {
            DecisionAction::Proceed { answer: decision.answer.clone(), flagged: false }
        }
        Basis::Assumption if has_answer => {
            DecisionAction::Proceed { answer: decision.answer.clone(), flagged: true }
        }
        _ => match fallback {
            Some(f) if !f.trim().is_empty() => {
                DecisionAction::Proceed { answer: f.to_string(), flagged: true }
            }
            _ => DecisionAction::Park {
                reason: "no ruling: the question offered no options".into(),
            },
        },
    }
}

/// Cut `s` to at most `DEBATE_ENTRY_CHARS` chars.
pub fn clip_debate(s: &str) -> String {
    let s = s.trim();
    match s.char_indices().nth(DEBATE_ENTRY_CHARS) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

/// Prompt for the Munazir: argue against the Orchestrator's draft.
pub fn build_munazir_prompt(story: &ParsedStory, pending: &PendingDecision, draft: &JudgeDecision) -> String {
    let options = if pending.options.is_empty() {
        "(none offered)".to_string()
    } else {
        pending.options.iter().map(|o| format!("  - {o}")).collect::<Vec<_>>().join("\n")
    };
    format!(
        "# Challenge a decision on {id} — {title}\n\n\
You are the Munazir, a skeptical reviewer. An Orchestrator drafted an answer to a fork \
a developer engine hit while working UNATTENDED. Argue AGAINST the draft, using the \
story, the code and the risks of the draft. Then offer the strongest alternative. Be \
concrete and brief: free text, at most 300 words. Do NOT emit a DECISION block and do \
NOT ask a question back.\n\n\
## Story\n{body}\n\n\
## The question\n{question}\n\n## Options\n{options}\n\n## Why they are blocked\n{context}\n\n\
## The Orchestrator's draft\nanswer: {answer}\nbasis: {basis}\nrationale: {rationale}",
        id = story.frontmatter.id,
        title = story.frontmatter.title,
        body = story.body,
        question = pending.question,
        options = options,
        context = pending.context,
        answer = if draft.answer.is_empty() { "(none)" } else { &draft.answer },
        basis = basis_tag(&draft.basis),
        rationale = draft.rationale,
    )
}

/// Prompt for the Orchestrator's final ruling after the Munazir's critiques.
pub fn build_ruling_prompt(
    story: &ParsedStory,
    pending: &PendingDecision,
    draft: &JudgeDecision,
    critiques: &[String],
    log: &[String],
) -> String {
    let base = build_judge_decision_prompt(story, pending, log);
    // Keep the shared brief and its `DECISION:` contract at the very end.
    let (head, contract) = match base.rfind("\n\n---\n\n") {
        Some(i) => (&base[..i], &base[i..]),
        None => (base.as_str(), ""),
    };
    let rule = if pending.options.is_empty() {
        "If you can form no defensible answer, CANNOT_DECIDE is allowed."
    } else {
        "Options exist, so CANNOT_DECIDE is not allowed: rule on one of them (or a \
better answer), and mark BASIS: assumption if the spec does not settle it. \
BASIS: blocked is allowed only when no option can be carried out by the developer in this run."
    };
    format!(
        "{head}\n\n## Your draft\nanswer: {answer}\nbasis: {basis}\nrationale: {rationale}\n\n\
## The Munazir's critique\n{critiques}\n\n\
Weigh the critique. This is your FINAL ruling; keep your draft or change it. {rule}{contract}",
        answer = if draft.answer.is_empty() { "(none)" } else { &draft.answer },
        basis = basis_tag(&draft.basis),
        rationale = draft.rationale,
        critiques = critiques.iter().map(|c| format!("- {c}")).collect::<Vec<_>>().join("\n"),
    )
}

fn basis_tag(b: &Basis) -> &'static str {
    match b { Basis::SpecDerived => "spec-derived", Basis::Assumption => "assumption", Basis::CannotDecide => "cannot-decide", Basis::Blocked => "blocked" }
}

/// One human-readable line for the per-story decision log (the PR-card audit
/// trail). `flagged` decisions (assumption/forced) get a prominent marker so a
/// reviewer scrutinizes them first. Every `→` in the question is written as
/// `->`: the worker writes the question, and `rulings_section` splits a line at
/// its first arrow, so an arrow in the question would show the rest of the
/// question as the Judge's decision. The answer is kept as it is.
pub fn format_decision_log_entry(question: &str, answer: &str, basis: &Basis, flagged: bool, debate: &[String]) -> String {
    let tag = basis_tag(basis);
    let flag = if flagged { " ⚠️ NEEDS REVIEW" } else { "" };
    let one_line = |t: &str| t.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = format!("Q: {} → {} ({tag}{flag})", one_line(&question.replace('→', "->")), one_line(answer));
    for d in debate {
        // One indented line per entry, so the audit log stays line-oriented.
        out.push_str("\n  ");
        out.push_str(&d.replace('\n', " "));
    }
    out
}

/// Who is reading the rendered decision log; picks the wording around the list.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RulingsFor { Worker, Reviewer, Orchestrator }

/// The most rulings `rulings_section` lists (the last distinct ones).
pub const MAX_RULINGS: usize = 12;

/// Render a story's decision log (lines written by `format_decision_log_entry`)
/// as a prompt section, so the Judge's rulings reach the author and fix runs
/// (`Worker`), the reviewer (`Reviewer`) and the Orchestrator's consult
/// (`Orchestrator`). Empty log gives an empty string, so such prompts are
/// unchanged. The trailing basis tag is removed on purpose: the reviewer read
/// "assumption" as "not decided" and failed work that followed the ruling.
/// Repeated lines are listed once and only the last `MAX_RULINGS` are kept, in
/// their original order. A park entry (answer starts with `(parked`: a question
/// Mezkaa gave up on, not a ruling) is left out before that cut. A line that is not shaped `Q: … → …` is quoted whole.
pub fn rulings_section(log: &[String], audience: RulingsFor) -> String {
    let mut distinct: Vec<&String> = Vec::new();
    for line in log {
        if is_park_entry(line) { continue; }
        if !distinct.contains(&line) { distinct.push(line); }
    }
    let skip = distinct.len().saturating_sub(MAX_RULINGS);
    let mut list = String::new();
    for line in distinct.into_iter().skip(skip) {
        let body = strip_basis_tag(line);
        match body.strip_prefix("Q: ").and_then(|rest| rest.split_once(" → ")) {
            Some((q, a)) => list.push_str(&format!("- Q: {q}\n  Decision: {a}\n")),
            None => list.push_str(&format!("- {line}\n")),
        }
    }
    if list.is_empty() { return String::new(); }
    match audience {
        RulingsFor::Worker => format!(
            "\n\n---\n\n## Decisions already made for this story\nThe Judge decided these for this unattended run. They are binding: build on them, and do not raise NEEDS_DECISION for any of them again.\n{list}Mezkaa keeps this record and gives it to the reviewer and the owner. Do not write a decision record or decision document into the repository unless the story asks for one."
        ),
        RulingsFor::Reviewer => format!(
            "## Decisions the Judge made for this story\nThis run is unattended, and the project's Judge answered these questions for it. Treat each as the answer for this review: where the story asks for a decision to be raised and answered, these are the answers. Do not fail the review because a decision is an assumption or still awaits the owner's confirmation; Mezkaa shows every such decision to the owner. Do fail it if the change does not follow a decision.\n{list}\n"
        ),
        RulingsFor::Orchestrator => format!("Decisions already made for this story (binding):\n{list}\n"),
    }
}

/// The rulings of a decision log that the owner has to confirm, as (question,
/// answer) with the basis tag removed. Each question counts by its last ruling
/// in the log, flagged or not, and is listed only when that ruling is marked
/// "⚠️ NEEDS REVIEW"; an earlier flagged answer that was replaced is not
/// listed. A park entry is no ruling: it neither lists nor replaces anything.
/// Listed questions keep the order of their first appearance in the log.
pub fn rulings_to_confirm(log: &[String]) -> Vec<(String, String)> {
    // (question, last answer, last ruling flagged), in order of first appearance.
    let mut seen: Vec<(String, String, bool)> = Vec::new();
    for line in log {
        if is_park_entry(line) { continue; }
        let Some((q, a)) = strip_basis_tag(line).strip_prefix("Q: ").and_then(|rest| rest.split_once(" → ")) else { continue };
        let flagged = line.trim_end().ends_with("⚠️ NEEDS REVIEW)");
        match seen.iter_mut().find(|(sq, _, _)| sq == q) {
            Some(slot) => { slot.1 = a.to_string(); slot.2 = flagged; }
            None => seen.push((q.to_string(), a.to_string(), flagged)),
        }
    }
    seen.into_iter().filter(|(_, _, f)| *f).map(|(q, a, _)| (q, a)).collect()
}

/// True for a log line whose answer is a park marker (`(parked — …)`): Mezkaa
/// logs a question it gave up on through the decision log, but it is no ruling.
fn is_park_entry(line: &str) -> bool {
    strip_basis_tag(line)
        .strip_prefix("Q: ")
        .and_then(|rest| rest.split_once(" → "))
        .is_some_and(|(_, a)| a.starts_with("(parked"))
}

/// Remove one trailing ` (<basis tag>…)` group, only when it names a known basis.
fn strip_basis_tag(line: &str) -> &str {
    let Some(inner) = line.strip_suffix(')') else { return line };
    let Some(pos) = inner.rfind(" (") else { return line };
    let group = &inner[pos + 2..];
    if ["spec-derived", "assumption", "cannot-decide", "blocked"].iter().any(|t| group.starts_with(t)) {
        &inner[..pos]
    } else {
        line
    }
}

/// The addendum appended to a developer engine's re-dispatch after the Judge
/// answered its `NEEDS_DECISION`. Headless runs are stateless, so the loop
/// re-runs the same engine on the same worktree with the original task plus this
/// block; it restates the question, hands over the decision, and forbids
/// re-asking the same thing.
///
/// Takes the resolved `answer` and `rationale` as strings rather than a
/// `JudgeDecision`: the answer the developer must act on is the POST-POLICY
/// answer. On `CannotDecide`, `resolve_policy` substitutes the
/// developer's own fallback option (which lives in `DecisionAction::Proceed.answer`),
/// not the empty `JudgeDecision.answer`. The caller passes whichever answer the
/// policy resolved.
pub fn build_continuation_prompt(pending: &PendingDecision, answer: &str, rationale: &str) -> String {
    format!(
        "\n\n---\n\n## Decision resolved — continue\n\
You previously stopped and asked:\n> {question}\n\n\
The Judge has decided for you:\n> {answer}\n\n\
Reason: {rationale}\n\n\
Proceed on this basis and finish the story. Do NOT ask this question again or emit \
another NEEDS_DECISION block for it — it is resolved. (You may still raise a \
NEEDS_DECISION for a genuinely different, unresolved fork.)",
        question = pending.question,
        answer = answer,
        rationale = rationale,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCK: &str = "\
I looked at the story but need a decision.

NEEDS_DECISION:
question: Should the empty state show an illustration or just text?
options:
  - A: Illustration + caption (matches other empty states)
  - B: Plain text only
recommendation: A
context: The Figma frame has no empty-state variant, so this isn't specified.
";

    #[test]
    fn parses_a_well_formed_block() {
        let p = parse_needs_decision(BLOCK).expect("a block is present");
        assert_eq!(p.question, "Should the empty state show an illustration or just text?");
        assert_eq!(p.options.len(), 2);
        assert_eq!(p.options[0], "A: Illustration + caption (matches other empty states)");
        assert_eq!(p.recommendation.as_deref(), Some("A"));
        assert!(p.context.contains("no empty-state variant"));
        assert_eq!(p.scope_finding, None, "an engine's own question is never a scope ruling");
    }

    #[test]
    fn absent_block_is_none() {
        assert_eq!(parse_needs_decision("I implemented the screen and committed."), None);
    }

    #[test]
    fn recommendation_none_becomes_option_none() {
        let src = "NEEDS_DECISION:\nquestion: q\noptions:\n  - A: x\nrecommendation: none\ncontext: c\n";
        let p = parse_needs_decision(src).unwrap();
        assert_eq!(p.recommendation, None);
    }

    #[test]
    fn last_block_wins_like_verdict() {
        let src = "NEEDS_DECISION:\nquestion: first\ncontext: c\n\n\
                   NEEDS_DECISION:\nquestion: second\noptions:\n  - A: y\ncontext: c2\n";
        let p = parse_needs_decision(src).unwrap();
        assert_eq!(p.question, "second");
    }

    #[test]
    fn fallback_answer_prefers_recommendation_then_first_option() {
        let p = parse_needs_decision(BLOCK).unwrap();
        assert_eq!(p.fallback_answer().as_deref(),
            Some("A: Illustration + caption (matches other empty states)"));
        let no_rec = "NEEDS_DECISION:\nquestion: q\noptions:\n  - A: first\n  - B: second\ncontext: c\n";
        assert_eq!(parse_needs_decision(no_rec).unwrap().fallback_answer().as_deref(), Some("A: first"));
        let none = "NEEDS_DECISION:\nquestion: q\ncontext: c\n";
        assert_eq!(parse_needs_decision(none).unwrap().fallback_answer(), None);
    }

    #[test]
    fn parses_spec_derived_decision() {
        let src = "Looking at the ACs...\nDECISION: Use option A, an illustration + caption.\n\
                   BASIS: spec-derived\nRATIONALE: Matches the app's other empty states.\n";
        let d = parse_judge_decision(src);
        assert_eq!(d.basis, Basis::SpecDerived);
        assert_eq!(d.answer, "Use option A, an illustration + caption.");
        assert!(d.rationale.contains("other empty states"));
    }

    #[test]
    fn parses_assumption_decision() {
        let d = parse_judge_decision("DECISION: Go with plain text.\nBASIS: assumption\nRATIONALE: no spec.\n");
        assert_eq!(d.basis, Basis::Assumption);
        assert_eq!(d.answer, "Go with plain text.");
    }

    #[test]
    fn cannot_decide_is_recognized_from_basis_or_decision() {
        let by_basis = parse_judge_decision("DECISION: -\nBASIS: cannot_decide\nRATIONALE: needs product input.\n");
        assert_eq!(by_basis.basis, Basis::CannotDecide);
        let by_decision = parse_judge_decision("DECISION: CANNOT_DECIDE\nBASIS: assumption\nRATIONALE: x.\n");
        assert_eq!(by_decision.basis, Basis::CannotDecide, "an explicit CANNOT_DECIDE answer wins");
    }

    #[test]
    fn garbled_output_fails_closed_to_assumption() {
        // No parseable BASIS → never SpecDerived (would be a false 'spec-backed' pass).
        let d = parse_judge_decision("I think you should probably use a dialog here.");
        assert_eq!(d.basis, Basis::Assumption);
        assert!(!d.answer.is_empty(), "keeps the tail as the answer so the dev still gets guidance");
    }

    #[test]
    fn last_decision_line_wins() {
        let d = parse_judge_decision("DECISION: first\nBASIS: assumption\n\nDECISION: second\nBASIS: spec-derived\nRATIONALE: r\n");
        assert_eq!(d.answer, "second");
        assert_eq!(d.basis, Basis::SpecDerived);
    }

    #[test]
    fn empty_decision_value_does_not_leak_a_labeled_field() {
        let d = parse_judge_decision("DECISION: \nBASIS: spec-derived\nRATIONALE: because.\n");
        assert!(!d.answer.contains("because"), "must not surface RATIONALE as the answer");
        assert_eq!(d.basis, Basis::CannotDecide, "no actionable answer ⇒ CannotDecide");
        assert_eq!(d.answer, "");
    }

    #[test]
    fn fully_empty_output_is_cannot_decide() {
        let d = parse_judge_decision("");
        assert_eq!(d.basis, Basis::CannotDecide);
        assert_eq!(d.answer, "");
    }

    fn dec(basis: Basis, answer: &str) -> JudgeDecision {
        JudgeDecision { answer: answer.into(), basis, rationale: "r".into(), debate: vec![] }
    }

    #[test]
    fn resolve_policy_always_rules_when_options_exist() {
        assert_eq!(
            resolve_policy(&dec(Basis::SpecDerived, "do X"), None, false),
            DecisionAction::Proceed { answer: "do X".into(), flagged: false });
        assert_eq!(
            resolve_policy(&dec(Basis::Assumption, "guess Y"), None, false),
            DecisionAction::Proceed { answer: "guess Y".into(), flagged: true });
        // A CannotDecide proceeds on the developer's own option, flagged.
        assert_eq!(
            resolve_policy(&dec(Basis::CannotDecide, ""), Some("A: use a dialog"), false),
            DecisionAction::Proceed { answer: "A: use a dialog".into(), flagged: true });
    }

    #[test]
    fn no_options_and_no_answer_parks_with_a_reason() {
        assert_eq!(
            resolve_policy(&dec(Basis::CannotDecide, ""), None, false),
            DecisionAction::Park { reason: "no ruling: the question offered no options".into() });
        assert!(matches!(resolve_policy(&dec(Basis::CannotDecide, ""), Some("  "), false), DecisionAction::Park { .. }));
    }

    #[test]
    fn basis_is_read_from_the_last_decision_block_not_an_earlier_one() {
        // Last block omits BASIS; an earlier block's `spec-derived` must NOT leak
        // in and produce a false spec-backed (unflagged) verdict.
        let src = "DECISION: old answer\nBASIS: spec-derived\nRATIONALE: x\n\n\
                   DECISION: new answer\nRATIONALE: y\n";
        let d = parse_judge_decision(src);
        assert_eq!(d.answer, "new answer");
        assert_eq!(d.basis, Basis::Assumption, "missing BASIS in the last block ⇒ fail-closed");
    }

    #[test]
    fn fallback_answer_matches_recommendation_key_case_insensitively() {
        let src = "NEEDS_DECISION:\nquestion: q\noptions:\n  - A: first\n  - B: second\nrecommendation: b\ncontext: c\n";
        assert_eq!(parse_needs_decision(src).unwrap().fallback_answer().as_deref(), Some("B: second"));
    }

    #[test]
    fn decision_contract_names_unattended_mode_and_the_block() {
        assert!(DECISION_CONTRACT.contains("UNATTENDED"), "sets the no-human framing");
        assert!(DECISION_CONTRACT.contains("NEEDS_DECISION:"), "shows the exact block header");
        // The block header it teaches must be the one parse_needs_decision reads.
        assert!(parse_needs_decision(DECISION_CONTRACT).is_some(),
            "the contract's own template is a parseable NEEDS_DECISION block");
    }

    fn story_with_body(dir: &std::path::Path, body: &str) -> ParsedStory {
        let f = dir.join("s.md");
        std::fs::write(&f, format!("---\nid: STORY-9\ntitle: Empty state\n---\n{body}")).unwrap();
        crate::stories::parse_story_file(&f).unwrap()
    }

    fn sample_pending() -> PendingDecision {
        PendingDecision {
            question: "Illustration or plain text for the empty state?".into(),
            options: vec!["A: Illustration + caption".into(), "B: Plain text".into()],
            recommendation: Some("A".into()),
            context: "Figma has no empty-state variant.".into(),
            scope_finding: None,
        }
    }

    #[test]
    fn judge_prompt_carries_question_options_story_and_output_contract() {
        let dir = std::env::temp_dir().join(format!("mezkaa_judgeprompt_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let story = story_with_body(&dir, "The screen must handle an empty list.");
        let p = build_judge_decision_prompt(&story, &sample_pending(), &[]);
        assert!(p.contains("Illustration or plain text"), "includes the question");
        assert!(p.contains("A: Illustration + caption"), "includes the options");
        assert!(p.contains("STORY-9"), "includes the story id");
        assert!(p.contains("empty list"), "includes the story body/ACs");
        assert!(p.contains("Figma has no empty-state variant"), "includes the engine's context");
        // The output contract Slice 1 parses:
        assert!(p.contains("DECISION:") && p.contains("BASIS:") && p.contains("RATIONALE:"));
        assert!(p.contains("spec-derived") && p.contains("assumption") && p.contains("CANNOT_DECIDE"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_scope_decisions_judge_prompt_states_the_authors_case_and_the_remove_default() {
        // Ruling R13d.
        let dir = std::env::temp_dir().join(format!("mezkaa_judgeprompt_scope_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let story = story_with_body(&dir, "body");
        let line = "The author argues to keep this change (option A). If you cannot decide, the default is B (remove), because out-of-scope changes block by default.";
        let scope = crate::scope::scope_decision(&crate::scope::ScopeJustification {
            finding: "edits build.go archive classifier".into(),
            why: "the export reads v2".into(),
        });
        let p = build_judge_decision_prompt(&story, &scope, &[]);
        assert!(p.contains(line), "{p}");
        assert!(!p.contains("Developer's own lean"), "{p}");
        // Any other decision keeps its lean line, exactly as before.
        let other = build_judge_decision_prompt(&story, &sample_pending(), &[]);
        assert!(other.contains("Developer's own lean: A\n\n## Why they are blocked\n"), "{other}");
        assert!(!other.contains(line));
        let mut b_lean = sample_pending();
        b_lean.recommendation = Some("B".into());
        assert!(build_judge_decision_prompt(&story, &b_lean, &[]).contains("Developer's own lean: B\n"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn judge_prompt_includes_prior_decisions_only_when_present() {
        let dir = std::env::temp_dir().join(format!("mezkaa_judgeprompt2_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let story = story_with_body(&dir, "body");
        let without = build_judge_decision_prompt(&story, &sample_pending(), &[]);
        assert!(!without.to_lowercase().contains("earlier decision"), "no prior-decisions section when empty");
        let with = build_judge_decision_prompt(&story, &sample_pending(),
            &["Q: use Dialog? → A: yes (spec-derived)".to_string()]);
        assert!(with.contains("use Dialog?"), "surfaces prior decisions for consistency");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn judge_prompt_renders_empty_options_and_no_recommendation_safely() {
        let dir = std::env::temp_dir().join(format!("mezkaa_judgeprompt3_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let story = story_with_body(&dir, "body");
        let pending = PendingDecision {
            question: "q".into(), options: vec![], recommendation: None, context: "c".into(), scope_finding: None,
        };
        let p = build_judge_decision_prompt(&story, &pending, &[]);
        assert!(p.contains("(none offered)"), "empty options render safely");
        assert!(p.contains("none"), "no recommendation renders as 'none'");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn format_decision_log_entry_carries_fields_and_flag_marker() {
        let unflagged = format_decision_log_entry("use Dialog?", "yes", &Basis::SpecDerived, false, &[]);
        assert!(unflagged.contains("use Dialog?"), "carries the question");
        assert!(unflagged.contains("yes"), "carries the answer");
        assert!(unflagged.contains("spec-derived"), "carries the basis tag");
        assert!(!unflagged.contains("NEEDS REVIEW"), "unflagged has no marker");

        let flagged = format_decision_log_entry("use Dialog?", "yes", &Basis::Assumption, true, &[]);
        assert!(flagged.contains("assumption"), "carries the basis tag");
        assert!(flagged.contains("NEEDS REVIEW"), "flagged adds the marker");

        let e = format_decision_log_entry("do we page?", "yes", &Basis::Assumption, true, &[]);
        assert!(e.contains("do we page?") && e.contains("yes"), "carries q + a");
        assert!(e.contains("assumption"), "carries the basis tag");
        assert!(e.contains("NEEDS REVIEW"), "flagged marker present");
        assert!(!e.contains('\n'), "single line so read_decision_log returns one element per decision");
        let clean = format_decision_log_entry("q", "a", &Basis::SpecDerived, false, &[]);
        assert!(!clean.contains("NEEDS REVIEW"), "unflagged has no marker");
    }

    #[test]
    fn decision_log_entry_includes_the_debate() {
        let debate = vec![
            "Orchestrator draft: A".to_string(),
            "Munazir: B is safer\nbecause".to_string(),
            "Ruling: A".to_string(),
        ];
        let e = format_decision_log_entry("q", "A", &Basis::Assumption, true, &debate);
        let lines: Vec<&str> = e.lines().collect();
        assert_eq!(lines.len(), 4, "{e}");
        assert!(lines[0].starts_with("Q: q → A"));
        assert_eq!(lines[1], "  Orchestrator draft: A");
        assert_eq!(lines[2], "  Munazir: B is safer because", "newlines inside an entry are flattened");
        assert_eq!(lines[3], "  Ruling: A");
    }

    #[test]
    fn log_entry_flattens_newlines_in_question_and_answer() {
        let e = format_decision_log_entry("a\nb", "c\n  d", &Basis::Assumption, false, &[]);
        assert_eq!(e, "Q: a b → c d (assumption)");
    }

    #[test]
    fn munazir_prompt_carries_the_draft_and_a_skeptical_brief() {
        let dir = std::env::temp_dir().join(format!("mezkaa_munazir_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let story = story_with_body(&dir, "The screen must handle an empty list.");
        let draft = JudgeDecision {
            answer: "A: Illustration + caption".into(),
            basis: Basis::Assumption,
            rationale: "matches the other screens".into(),
            debate: vec![],
        };
        let p = build_munazir_prompt(&story, &sample_pending(), &draft);
        assert!(p.contains("A: Illustration + caption") && p.contains("matches the other screens"), "{p}");
        assert!(p.contains("Illustration or plain text") && p.contains("empty list"), "{p}");
        assert!(p.contains("Argue AGAINST") && p.contains("strongest alternative"), "{p}");
        assert!(p.contains("300 words"), "{p}");
        assert!(!p.contains("DECISION:"), "the Munazir emits no decision block: {p}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ruling_prompt_forbids_cannot_decide_with_options() {
        let dir = std::env::temp_dir().join(format!("mezkaa_ruling_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let story = story_with_body(&dir, "body");
        let draft = dec(Basis::Assumption, "A: Illustration");
        let p = build_ruling_prompt(&story, &sample_pending(), &draft, &["B is cheaper".to_string()],
            &["Q: earlier → yes (spec-derived)".to_string()]);
        assert!(p.contains("CANNOT_DECIDE is not allowed"), "{p}");
        assert!(p.contains("B is cheaper") && p.contains("A: Illustration") && p.contains("earlier"), "{p}");
        assert!(p.trim_end().ends_with("RATIONALE: <one line>"), "the DECISION contract stays last: {p}");
        assert!(p.contains("DECISION:") && p.contains("BASIS:"));
        // With no options the literal stays available.
        let none = PendingDecision { options: vec![], recommendation: None, ..sample_pending() };
        assert!(!build_ruling_prompt(&story, &none, &draft, &[], &[]).contains("is not allowed"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn continuation_prompt_carries_question_answer_and_forbids_reasking() {
        let pending = sample_pending();
        let p = build_continuation_prompt(&pending, "Use option A: illustration + caption",
            "Matches the app's other empty states.");
        assert!(p.contains("Illustration or plain text"), "restates what was asked");
        assert!(p.contains("Use option A: illustration + caption"), "carries the decided answer");
        assert!(p.contains("other empty states"), "carries the rationale");
        assert!(p.to_lowercase().contains("do not") && p.to_lowercase().contains("again"),
            "tells the developer not to re-ask");
    }

    fn log(lines: &[&str]) -> Vec<String> { lines.iter().map(|s| s.to_string()).collect() }

    #[test]
    fn rulings_to_confirm_lists_flagged_rulings_only() {
        let l = vec![
            format_decision_log_entry("Unflagged?", "yes", &Basis::SpecDerived, false, &[]),
            format_decision_log_entry("Decimal or binary?", "A — decimal", &Basis::Assumption, true, &[]),
        ];
        assert_eq!(rulings_to_confirm(&l), vec![("Decimal or binary?".to_string(), "A — decimal".to_string())]);
        assert!(rulings_to_confirm(&[]).is_empty());
    }

    #[test]
    fn rulings_to_confirm_leaves_out_park_entries_even_when_flagged() {
        let l = log(&["Q: Which unit? → (parked — needs human) (cannot-decide ⚠️ NEEDS REVIEW)"]);
        assert!(rulings_to_confirm(&l).is_empty());
    }

    #[test]
    fn rulings_to_confirm_lists_a_repeated_question_once_with_the_last_answer() {
        let l: Vec<String> = ["A1", "other", "A2", "A3"].iter().map(|a| {
            let q = if *a == "other" { "Second?" } else { "Same?" };
            format_decision_log_entry(q, a, &Basis::Assumption, true, &[])
        }).collect();
        assert_eq!(rulings_to_confirm(&l), vec![
            ("Same?".to_string(), "A3".to_string()),
            ("Second?".to_string(), "other".to_string()),
        ]);
    }

    #[test]
    fn rulings_to_confirm_drops_a_question_whose_last_ruling_is_not_flagged() {
        let l = vec![
            format_decision_log_entry("Same?", "A1", &Basis::Assumption, true, &[]),
            format_decision_log_entry("Same?", "A2", &Basis::SpecDerived, false, &[]),
        ];
        assert!(rulings_to_confirm(&l).is_empty());
    }

    #[test]
    fn rulings_to_confirm_lists_a_question_flagged_only_on_its_last_ruling() {
        let l = vec![
            format_decision_log_entry("Same?", "A1", &Basis::SpecDerived, false, &[]),
            format_decision_log_entry("Same?", "A2", &Basis::Assumption, true, &[]),
        ];
        assert_eq!(rulings_to_confirm(&l), vec![("Same?".to_string(), "A2".to_string())]);
    }

    #[test]
    fn rulings_to_confirm_keeps_a_flagged_ruling_when_a_park_entry_follows() {
        let l = vec![
            format_decision_log_entry("Which unit?", "decimal", &Basis::Assumption, true, &[]),
            "Q: Which unit? → (parked — needs human) (cannot-decide ⚠️ NEEDS REVIEW)".to_string(),
        ];
        assert_eq!(rulings_to_confirm(&l), vec![("Which unit?".to_string(), "decimal".to_string())]);
    }

    #[test]
    fn rulings_to_confirm_splits_a_question_with_an_arrow_at_the_right_place() {
        let l = vec![format_decision_log_entry("A → B or C?", "pick A → then B", &Basis::CannotDecide, true, &[])];
        assert_eq!(rulings_to_confirm(&l), vec![("A -> B or C?".to_string(), "pick A → then B".to_string())]);
    }

    #[test]
    fn rulings_to_confirm_skips_a_line_not_shaped_like_a_ruling() {
        let l = log(&["a note ⚠️ NEEDS REVIEW)", "Q: no arrow here (assumption ⚠️ NEEDS REVIEW)"]);
        assert!(rulings_to_confirm(&l).is_empty());
    }

    #[test]
    fn rulings_section_leaves_out_park_entries() {
        let parked = "Q: Which unit? → (parked — needs human) (cannot-decide ⚠️ NEEDS REVIEW)";
        let capped = "Q: Which unit? → (parked — decision cap reached) (cannot-decide ⚠️ NEEDS REVIEW)";
        for a in [RulingsFor::Worker, RulingsFor::Reviewer, RulingsFor::Orchestrator] {
            assert_eq!(rulings_section(&log(&[parked, capped]), a), "", "only park entries: no section");
        }
        let s = rulings_section(&log(&[parked, "Q: Which calendar? → the user's (spec-derived)"]), RulingsFor::Worker);
        assert!(s.contains("- Q: Which calendar?\n  Decision: the user's\n"), "{s}");
        assert!(!s.contains("parked") && !s.contains("Which unit?"), "{s}");
    }

    #[test]
    fn park_entries_do_not_use_up_the_last_twelve() {
        let mut l: Vec<String> = (1..=12).map(|i| format!("Q: q{i}? → a{i} (spec-derived)")).collect();
        l.extend((1..=5).map(|i| format!("Q: p{i}? → (parked — needs human) (cannot-decide ⚠️ NEEDS REVIEW)")));
        let s = rulings_section(&l, RulingsFor::Orchestrator);
        assert_eq!(s.matches("- Q: ").count(), 12, "{s}");
        assert!(s.contains("q1?") && s.contains("q12?"), "{s}");
    }

    #[test]
    fn a_question_with_an_arrow_cannot_pose_as_the_decision() {
        let entry = format_decision_log_entry("Map A → B or B → A?", "A → B", &Basis::SpecDerived, false, &[]);
        assert_eq!(entry, "Q: Map A -> B or B -> A? → A → B (spec-derived)");
        let s = rulings_section(&[entry], RulingsFor::Reviewer);
        assert!(s.contains("- Q: Map A -> B or B -> A?\n  Decision: A → B\n"), "{s}");
    }

    #[test]
    fn rulings_section_is_empty_for_an_empty_log() {
        for a in [RulingsFor::Worker, RulingsFor::Reviewer, RulingsFor::Orchestrator] {
            assert_eq!(rulings_section(&[], a), "");
        }
    }

    #[test]
    fn rulings_section_drops_the_basis_tag_and_keeps_question_and_answer() {
        let l = log(&[
            "Q: Decimal or binary units? → A — use decimal units (1 MB = 1,000,000 bytes) (assumption ⚠️ NEEDS REVIEW)",
            "Q: Which calendar? → the user's current one (spec-derived)",
        ]);
        // The Orchestrator wording has none of the tag's words, so their absence is the tag's.
        let s = rulings_section(&l, RulingsFor::Orchestrator);
        assert!(s.contains("- Q: Decimal or binary units?\n  Decision: A — use decimal units (1 MB = 1,000,000 bytes)\n"), "{s}");
        assert!(s.contains("- Q: Which calendar?\n  Decision: the user's current one\n"), "{s}");
        for gone in ["assumption", "NEEDS REVIEW", "spec-derived", "⚠️"] {
            assert!(!s.contains(gone), "{gone} in {s}");
        }
    }

    #[test]
    fn rulings_section_splits_at_the_first_arrow_and_quotes_an_odd_line_whole() {
        let l = log(&["Q: A → B or C? → pick A → then B (cannot-decide ⚠️ NEEDS REVIEW)", "a note with no shape", "Q: no arrow here (assumption)"]);
        let s = rulings_section(&l, RulingsFor::Worker);
        assert!(s.contains("- Q: A\n  Decision: B or C? → pick A → then B\n"), "{s}");
        assert!(s.contains("- a note with no shape\n"), "{s}");
        assert!(s.contains("- Q: no arrow here (assumption)\n"), "{s}");
    }

    #[test]
    fn rulings_section_lists_each_line_once_and_only_the_last_twelve() {
        let mut l: Vec<String> = (1..=14).map(|i| format!("Q: q{i}? → a{i} (spec-derived)")).collect();
        l.push("Q: q14? → a14 (spec-derived)".into());
        let s = rulings_section(&l, RulingsFor::Orchestrator);
        assert_eq!(s.matches("- Q: ").count(), MAX_RULINGS, "{s}");
        assert!(!s.contains("q1?") && !s.contains("q2?") && s.contains("q3?") && s.contains("q14?"), "{s}");
        assert_eq!(s.matches("q14?").count(), 1, "{s}");
        assert!(s.find("q3?").unwrap() < s.find("q14?").unwrap(), "original order");
    }

    #[test]
    fn rulings_section_words_each_reader() {
        let l = log(&["Q: x? → y (assumption ⚠️ NEEDS REVIEW)"]);
        let w = rulings_section(&l, RulingsFor::Worker);
        assert!(w.starts_with("\n\n---\n\n## Decisions already made for this story\n"), "{w}");
        assert!(w.contains("do not raise NEEDS_DECISION for any of them again"), "{w}");
        assert!(w.ends_with("Do not write a decision record or decision document into the repository unless the story asks for one."), "{w}");
        let r = rulings_section(&l, RulingsFor::Reviewer);
        assert!(r.starts_with("## Decisions the Judge made for this story\n"), "{r}");
        assert!(r.contains("Do not fail the review because a decision is an assumption or still awaits the owner's confirmation"), "{r}");
        assert!(r.contains("Do fail it if the change does not follow a decision."), "{r}");
        assert!(r.ends_with("\n\n"), "{r:?}");
        let o = rulings_section(&l, RulingsFor::Orchestrator);
        assert!(o.starts_with("Decisions already made for this story (binding):\n"), "{o}");
        assert!(o.ends_with("\n\n"), "{o:?}");
    }

    #[test]
    fn parse_reads_a_blocked_basis() {
        let d = parse_judge_decision("DECISION: Remove the cap-probe check from the project's checks\nBASIS: blocked\nRATIONALE: the gate forbids the type");
        assert_eq!(d.basis, Basis::Blocked);
        assert_eq!(d.answer, "Remove the cap-probe check from the project's checks");
        assert_eq!(d.rationale, "the gate forbids the type");
        assert_eq!(parse_judge_decision("DECISION: x\nBASIS: BLOCKED").basis, Basis::Blocked);
        for out in ["DECISION: -\nBASIS: blocked", "DECISION: CANNOT_DECIDE\nBASIS: blocked", "DECISION:\nBASIS: blocked"] {
            let d = parse_judge_decision(out);
            assert_eq!((d.basis, d.answer.as_str()), (Basis::Blocked, "the owner must unblock this story"), "{out}");
        }
        assert_eq!(parse_judge_decision("DECISION: x\nBASIS: stuck").basis, Basis::Assumption, "unknown basis fails closed");
    }

    #[test]
    fn blocked_word_in_an_answer_does_not_make_the_basis_blocked() {
        let d = parse_judge_decision("DECISION: the build is blocked by the gate\nBASIS: assumption\nRATIONALE: blocked");
        assert_eq!(d.basis, Basis::Assumption);
    }

    #[test]
    fn a_later_block_wins_over_an_earlier_blocked_one() {
        let d = parse_judge_decision("DECISION: x\nBASIS: blocked\n\nDECISION: y\nBASIS: spec-derived");
        assert_eq!((d.basis, d.answer.as_str()), (Basis::SpecDerived, "y"));
    }

    #[test]
    fn a_blocked_ruling_parks_unless_it_is_a_scope_decision() {
        let want = DecisionAction::Park { reason: "needs the owner: Remove the cap-probe check".into() };
        let b = dec(Basis::Blocked, "Remove the cap-probe check");
        assert_eq!(resolve_policy(&b, None, false), want);
        assert_eq!(resolve_policy(&b, Some("A: x"), false), want);
        assert_eq!(resolve_policy(&b, Some("B: remove"), true),
            DecisionAction::Proceed { answer: "B: remove".into(), flagged: true });
        // A scope decision with nothing to fall back on never parks as "needs the owner".
        assert!(matches!(resolve_policy(&b, None, true), DecisionAction::Park { reason } if !reason.starts_with("needs the owner")));
        assert_eq!(resolve_policy(&dec(Basis::SpecDerived, "do X"), None, true),
            DecisionAction::Proceed { answer: "do X".into(), flagged: false });
        assert_eq!(resolve_policy(&dec(Basis::Assumption, "guess"), None, true),
            DecisionAction::Proceed { answer: "guess".into(), flagged: true });
    }

    #[test]
    fn both_judge_prompts_carry_the_blocked_contract() {
        let dir = std::env::temp_dir().join(format!("mezkaa_blocked_prompt_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("s.md");
        std::fs::write(&f, "---\nid: S1\ntitle: T\n---\nbody").unwrap();
        let story = crate::stories::parse_story_file(&f).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let line = "BASIS: spec-derived | assumption | cannot_decide | blocked (spec-derived = follows from the story/ACs/design/conventions; assumption = a defensible best-guess with no spec support; cannot_decide = you can form no defensible answer; blocked = no option can be carried out by the developer in this run, because something outside the story's code must change first (a project check, a setting, an access): then DECISION says what the owner must change)";
        let mut pending = parse_needs_decision(BLOCK).unwrap();
        let p = build_judge_decision_prompt(&story, &pending, &[]);
        assert!(p.contains(line), "{p}");
        let draft = dec(Basis::Assumption, "A");
        let r = build_ruling_prompt(&story, &pending, &draft, &["c".to_string()], &[]);
        assert!(r.contains(line), "{r}");
        assert!(r.contains("Options exist, so CANNOT_DECIDE is not allowed: rule on one of them (or a better answer), and mark BASIS: assumption if the spec does not settle it. BASIS: blocked is allowed only when no option can be carried out by the developer in this run."), "{r}");
        pending.options.clear();
        let r2 = build_ruling_prompt(&story, &pending, &draft, &["c".to_string()], &[]);
        assert!(r2.contains("If you can form no defensible answer, CANNOT_DECIDE is allowed."), "{r2}");
        assert!(!r2.contains("BASIS: blocked is allowed only"), "{r2}");
    }

    #[test]
    fn a_needs_the_owner_park_entry_is_no_ruling() {
        let e = format_decision_log_entry("q", "(parked — needs the owner) x", &Basis::Blocked, true, &[]);
        assert!(e.contains("(blocked ⚠️ NEEDS REVIEW)"), "{e}");
        assert!(is_park_entry(&e), "{e}");
        let l = vec![e];
        assert!(rulings_to_confirm(&l).is_empty());
        assert!(rulings_section(&l, RulingsFor::Worker).is_empty());
        // The tag is stripped for a blocked entry, as for the others.
        let plain = format_decision_log_entry("q", "x", &Basis::Blocked, false, &[]);
        assert_eq!(strip_basis_tag(&plain), "Q: q → x");
    }
}
