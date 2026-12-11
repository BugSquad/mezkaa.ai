//! Out-of-scope changes as review findings. A reviewer marks a behaviour
//! change the story did not ask for as `[blocking][scope]`; the tag survives
//! `parse_review` as a `[scope] ` prefix. When the Judge decides to keep such
//! a change, the decision is recorded per story at
//! `<root>/.mezkaa/scope/<story>.json`, and `apply_kept` filters those kept
//! findings out of later reviews so they are not flagged again.
//!
//! The author may argue for a scope change in its fix run with a `SCOPE:`
//! justification (`parse_justifications`); `pick_justification` decides
//! whether it goes to the Judge as a keep/remove decision (`scope_decision`)
//! or, for a change the Judge already ruled remove, parks the story.
//!
//! Pure text and file logic only: it never runs an engine, never touches git
//! and never decides whether a change is kept (the Judge does; `ruling` only
//! reads its answer).

use crate::orchestrator::Verdict;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const SCOPE_TAG: &str = "[scope] ";

pub const SCOPE_RULE: &str = "An edit that changes behaviour outside what the story asks for (code, config, data or generated artifacts the story did not need) is `[blocking][scope]`. Formatting, imports and test helpers the story needs are not scope findings; only behaviour changes are.";

/// Whether a parsed review issue is a scope finding.
pub fn is_scope(issue: &str) -> bool {
    issue.to_lowercase().starts_with(SCOPE_TAG)
}

/// A scope finding the Judge accepted, with the author's justification.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ScopeKept {
    pub finding: String,
    pub justification: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct ScopeRecord {
    pub kept: Vec<ScopeKept>,
    pub removed: Vec<String>,
}

pub fn record_path(root: &Path, story_id: &str) -> PathBuf {
    root.join(".mezkaa")
        .join("scope")
        .join(format!("{}.json", crate::runtime::sanitize_branch(story_id)))
}

/// The story's record, `Default` when absent or unparsable.
pub fn load(root: &Path, story_id: &str) -> ScopeRecord {
    std::fs::read_to_string(record_path(root, story_id))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Atomic write (temp file, then rename).
pub fn save(root: &Path, story_id: &str, r: &ScopeRecord) -> Result<(), String> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let path = record_path(root, story_id);
    let err = |e: &dyn std::fmt::Display| format!("could not save the story's scope record at {}: {e}", path.display());
    std::fs::create_dir_all(path.parent().unwrap_or(root)).map_err(|e| err(&e))?;
    crate::git::exclude_locally(root, ".mezkaa/scope/");
    let json = serde_json::to_string_pretty(r).map_err(|e| err(&e))?;
    let tmp = path.with_extension(format!("json.tmp-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
    std::fs::write(&tmp, json).map_err(|e| err(&e))?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        err(&e)
    })
}

/// Strip a leading `[scope]` tag (any case) so the tag never counts in a match.
pub(crate) fn strip_tag(s: &str) -> &str {
    let t = s.trim_start();
    match t.get(..SCOPE_TAG.trim_end().len()) {
        Some(h) if h.eq_ignore_ascii_case(SCOPE_TAG.trim_end()) => t[h.len()..].trim_start(),
        _ => t,
    }
}

/// (basenames of the path-like tokens, word set of everything else). A path
/// token is a whitespace-separated token, with surrounding punctuation
/// trimmed, that contains `/` or ends in an extension: a last `.`-segment of
/// two or more letters (`build.go`, `App.tsx`; not `e.g`, `i.e` or `1.2`,
/// which would otherwise count as a shared basename and fail open).
fn split_paths(s: &str) -> (std::collections::HashSet<String>, std::collections::HashSet<String>) {
    let mut paths = std::collections::HashSet::new();
    let mut rest = Vec::new();
    for tok in strip_tag(s).split_whitespace() {
        let t = tok.trim_matches(|c: char| !(c.is_alphanumeric() || c == '/' || c == '.' || c == '_' || c == '-'));
        let t = t.trim_matches('.');
        let ext = t.contains('.')
            && t.rsplit('.').next().is_some_and(|e| e.chars().count() >= 2 && e.chars().all(char::is_alphabetic));
        if ext || t.contains('/') {
            if let Some(base) = t.rsplit('/').next().filter(|b| !b.is_empty()) {
                paths.insert(base.to_lowercase());
            }
        } else {
            rest.push(tok);
        }
    }
    (paths, crate::orchestrator::issue_words(&rest.join(" ")))
}

fn jaccard(a: &std::collections::HashSet<String>, b: &std::collections::HashSet<String>) -> f64 {
    let union = a.union(b).count();
    if union == 0 { 0.0 } else { a.intersection(b).count() as f64 / union as f64 }
}

/// Whether `issue` restates the kept `finding`. Stricter than
/// `orchestrator::recurring` on purpose: a false match here fails OPEN (a
/// behaviour change slips through unreviewed), whereas in the park rule a
/// false match fails closed (the story parks). So: with paths on both sides
/// they must share a basename and the other words must overlap >= 0.5; with
/// no paths on either side the words must overlap >= 0.8; anything else is no
/// match. Also `pick_justification`'s "already kept" test, for the same
/// reason.
pub(crate) fn same_finding(finding: &str, issue: &str) -> bool {
    let (fp, fw) = split_paths(finding);
    let (ip, iw) = split_paths(issue);
    match (fp.is_empty(), ip.is_empty()) {
        (false, false) => fp.intersection(&ip).next().is_some() && jaccard(&fw, &iw) >= 0.5,
        (true, true) => jaccard(&fw, &iw) >= 0.8,
        _ => false,
    }
}

/// Drop the scope issues the Judge already kept (see `same_finding`).
/// Non-scope issues are never dropped; a `Fail` left with no issue becomes
/// `Pass`.
pub fn apply_kept(v: Verdict, kept: &[ScopeKept]) -> Verdict {
    let Verdict::Fail(issues) = v else { return v };
    let left: Vec<String> = issues
        .into_iter()
        .filter(|i| !(is_scope(i) && kept.iter().any(|k| same_finding(&k.finding, i))))
        .collect();
    if left.is_empty() { Verdict::Pass } else { Verdict::Fail(left) }
}

// ---- Task 13: the author's `SCOPE:` justification and the Judge's ruling ----

/// Appended to each `[scope]` issue in a fix prompt (spec §5.6).
pub const SCOPE_FIX_NOTE: &str = "Remove this change, or, if the story cannot be done without it, keep it and explain why in a `SCOPE:` justification.";

/// Appended once to a fix prompt that carries any `[scope]` issue: the block
/// `parse_justifications` reads.
pub const SCOPE_CONTRACT: &str = "\n\n## Keeping an out-of-scope change\n\
For each `[scope]` change you keep instead of removing, write this block in your reply:\n\n\
SCOPE:\n\
finding: <the scope finding, as the reviewer wrote it>\n\
why: <why the story cannot be done without this change>\n";

/// Appended to a scope finding the Judge ruled remove, making the next fix
/// round's issue (see `orchestrator::reap`).
pub const REMOVE_RULING: &str = " — the Judge ruled: remove this change; do not justify it again";

/// One `SCOPE:` block from an author's output.
#[derive(Clone, Debug, PartialEq)]
pub struct ScopeJustification {
    pub finding: String,
    pub why: String,
}

fn is_block_start(line: &str) -> bool {
    line.trim().eq_ignore_ascii_case("SCOPE:")
}

/// The trimmed value of a `key: value` line whose key is `key` (any case).
fn value_of(line: &str, key: &str) -> Option<String> {
    let (k, v) = line.trim().split_once(':')?;
    k.trim().eq_ignore_ascii_case(key).then(|| v.trim().to_string())
}

/// Every `SCOPE:` block in `output`, in order. A block is a `SCOPE:` line
/// followed by a `finding:` and a `why:` line (any order, keys any case); a
/// `why:` may continue onto the following lines (joined by a space) up to a
/// blank line or the next `SCOPE:`. A block ends at a blank line, the next
/// `SCOPE:`, or any other line outside a `why:`. Values are trimmed; a block
/// missing either value, or with an empty one, is skipped.
pub fn parse_justifications(output: &str) -> Vec<ScopeJustification> {
    let lines: Vec<&str> = output.lines().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if !is_block_start(lines[i]) {
            i += 1;
            continue;
        }
        i += 1;
        let (mut finding, mut why): (Option<String>, Option<String>) = (None, None);
        let mut in_why = false;
        while i < lines.len() && !is_block_start(lines[i]) {
            let t = lines[i].trim();
            if t.is_empty() {
                break;
            }
            if let Some(v) = value_of(t, "finding") {
                finding = Some(v);
                in_why = false;
            } else if let Some(v) = value_of(t, "why") {
                why = Some(v);
                in_why = true;
            } else if in_why {
                let w = why.get_or_insert_with(String::new);
                if !w.is_empty() {
                    w.push(' ');
                }
                w.push_str(t);
            } else {
                break;
            }
            i += 1;
        }
        if let (Some(finding), Some(why)) = (finding, why) {
            if !finding.is_empty() && !why.is_empty() {
                out.push(ScopeJustification { finding, why });
            }
        }
    }
    out
}

/// What to do with an edit run's justifications (see `pick_justification`).
#[derive(Clone, Debug, PartialEq)]
pub enum Picked {
    /// Nothing for the Judge: the run completes as usual.
    None,
    /// Ask the Judge to keep or remove this change.
    Route(ScopeJustification),
    /// The author justified again a change the Judge ruled remove (its
    /// finding, as the author wrote it): the story parks.
    Repeat(String),
}

/// A finding reduced to what it says: the `[scope]` tag and a Judge's
/// remove ruling (`REMOVE_RULING`) dropped, so neither counts in a match.
fn finding_core(s: &str) -> String {
    let t = strip_tag(s);
    t.strip_suffix(REMOVE_RULING).unwrap_or(t).trim().to_string()
}

/// Whether `finding` restates one of `among` (by `orchestrator::recurring`,
/// on `finding_core`s).
fn mentions(among: &[String], finding: &str) -> bool {
    first_mentioned(among, finding).is_some()
}

/// The first of `among` that `finding` restates (as `mentions`).
fn first_mentioned<'a>(among: &'a [String], finding: &str) -> Option<&'a String> {
    let f = [finding_core(finding)];
    among.iter().find(|a| !crate::orchestrator::recurring(&[finding_core(a)], &f).is_empty())
}

/// Whether a fix-round issue is a scope finding the author may still justify:
/// a `[scope]` issue that does not carry the Judge's remove ruling.
pub fn open_to_justify(issue: &str) -> bool {
    is_scope(issue) && !issue.trim_end().ends_with(REMOVE_RULING.trim_end())
}

/// Which of the author's justifications `js` goes to the Judge.
/// - Only a justification whose finding refers to a scope issue of this fix
///   round (`fix_issues`) counts; the first such issue is the one it matched.
/// - The first counted one that refers to a change the Judge ruled remove
///   (`rec.removed`), by its own wording or the issue it matched, gives
///   `Repeat` with the matched issue, even behind one that would route.
/// - One whose matched issue the Judge already kept (`rec.kept`) is ignored.
/// - Otherwise the first counted one gives `Route`; with none, `None`.
///
/// `Route` and `Repeat` carry the reviewer's issue, not the author's wording
/// (Ruling R13a): the matched issue with its tag and any remove ruling
/// stripped (`finding_core`), with the author's `why`. So what the Judge
/// keeps is recorded in the reviewer's words, and `apply_kept`'s strict
/// `same_finding` later compares the reviewer's wording with the
/// reviewer's rewording.
///
/// Two matchers, chosen by which way a false match fails (Ruling R13):
/// "refers to a scope issue" and "refers to a removed change" use the
/// lenient `orchestrator::recurring`, since a false match there routes to the
/// Judge or parks, which both fail closed. "Already kept" uses the strict
/// `same_finding`, since a false match there ignores the justification, the
/// lenient outcome, so it must not over-match.
pub fn pick_justification(js: &[ScopeJustification], fix_issues: &[String], rec: &ScopeRecord) -> Picked {
    let scope_issues: Vec<String> = fix_issues.iter().filter(|i| is_scope(i)).cloned().collect();
    let mut route = None;
    for j in js {
        let Some(issue) = first_mentioned(&scope_issues, &j.finding) else { continue };
        let issue = finding_core(issue);
        if mentions(&rec.removed, &j.finding) || mentions(&rec.removed, &issue) {
            return Picked::Repeat(issue);
        }
        if route.is_none() && !rec.kept.iter().any(|k| same_finding(&k.finding, &issue)) {
            route = Some(ScopeJustification { finding: issue, why: j.why.clone() });
        }
    }
    route.map_or(Picked::None, Picked::Route)
}

/// The Judge's keep/remove question on a justified scope change, for the
/// existing decision path. The recommendation is B (remove), overriding the
/// brief's A (Ruling R13c): when the Orchestrator can't decide and the policy falls
/// back to the recommendation, the change is removed, which fails closed
/// like `ruling`.
pub fn scope_decision(j: &ScopeJustification) -> crate::decision::PendingDecision {
    crate::decision::PendingDecision {
        question: format!("Keep this out-of-scope change? {}", j.finding),
        options: vec![format!("A: keep — {}", j.why), "B: remove".to_string()],
        recommendation: Some("B".to_string()),
        context: j.why.clone(),
        scope_finding: Some(j.finding.clone()),
    }
}

/// The Judge's ruling on a scope change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScopeRuling {
    Keep,
    Remove,
}

/// Read a resolved decision's answer as a ruling. The Judge answers with the
/// option's key or its text (`decision::parse_judge_decision`), and the
/// fallback is the recommended option's text ("B: remove").
/// On the trimmed, lowercased answer, `Keep` only for exactly `a`; `a`
/// followed (after optional whitespace) by `:` or `)`; or the word `keep`
/// followed by a non-alphabetic character or the end. Anything else is
/// `Remove` (fail-closed), so prose such as "A removal is warranted" or
/// "Keeping it out" never reads as keep.
pub fn ruling(answer: &str) -> ScopeRuling {
    let t = answer.trim().to_lowercase();
    let option_a = t
        .strip_prefix('a')
        .map(|rest| rest.is_empty() || rest.trim_start().starts_with([':', ')']))
        .unwrap_or(false);
    let word_keep = t
        .strip_prefix("keep")
        .map(|rest| rest.chars().next().is_none_or(|c| !c.is_alphabetic()))
        .unwrap_or(false);
    if option_a || word_keep { ScopeRuling::Keep } else { ScopeRuling::Remove }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orchestrator::parse_review;

    fn kept(f: &str) -> ScopeKept {
        ScopeKept { finding: f.into(), justification: "needed".into() }
    }

    #[test]
    fn a_reworded_scope_finding_the_judge_kept_is_dropped() {
        let (v, _) = parse_review("VERDICT: FAIL\n- [blocking][scope] build.go production archive classifier changed");
        let k = [kept("changes the production archive classifier in cmd/prod-sql/build.go")];
        assert_eq!(apply_kept(v, &k), Verdict::Pass);
    }

    fn dropped(kept_f: &str, issue: &str) -> bool {
        apply_kept(Verdict::Fail(vec![issue.into()]), &[kept(kept_f)]) == Verdict::Pass
    }

    #[test]
    fn a_different_scope_finding_is_not_dropped() {
        assert!(!dropped("[scope] changes prod config", "[scope] changes prod secrets"));
        assert!(!dropped("[scope] migrations", "[scope] migrations dropped"));
        assert!(!dropped("edits cmd/a/build.go classifier", "[scope] edits cmd/b/main.go classifier"));
    }

    #[test]
    fn an_abbreviation_or_a_number_is_not_a_path() {
        // Minor #43: `e.g.` shared by two different findings must not count as
        // a shared basename (a false match fails open).
        assert!(!dropped("changes prod config e.g. foo", "[scope] changes prod secrets e.g. bar"));
        assert!(!dropped("changes prod config i.e. foo", "[scope] changes prod secrets i.e. bar"));
        assert!(!dropped("bumps prod config to 1.2", "[scope] bumps prod secrets to 1.2"));
        // Real file names still count.
        assert!(dropped("changes the production archive classifier in cmd/prod-sql/build.go", "[scope] build.go production archive classifier changed"));
        assert!(dropped("edits App.tsx header layout", "[scope] App.tsx header layout edited"));
    }

    #[test]
    fn a_kept_entry_that_already_carries_the_tag_still_matches() {
        assert!(dropped(
            "[scope] changes the production archive classifier in cmd/prod-sql/build.go",
            "[scope] build.go production archive classifier changed"
        ));
    }

    #[test]
    fn apply_kept_never_drops_non_scope_issues() {
        let v = Verdict::Fail(vec!["missing test for archive classifier".into(), "[scope] other thing entirely".into()]);
        let k = [kept("missing test for archive classifier")];
        assert_eq!(apply_kept(v.clone(), &k), v);
    }

    #[test]
    fn record_round_trips_and_defaults() {
        let dir = std::env::temp_dir().join(format!("mezkaa_scope_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(load(&dir, "S/1"), ScopeRecord::default());
        let r = ScopeRecord { kept: vec![kept("x")], removed: vec!["y".into()] };
        save(&dir, "S/1", &r).unwrap();
        assert_eq!(load(&dir, "S/1"), r);
        std::fs::write(record_path(&dir, "S/1"), "garbage").unwrap();
        assert_eq!(load(&dir, "S/1"), ScopeRecord::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- Task 13 ----

    const ISSUE: &str = "[scope] edits cmd/prod-sql/build.go archive classifier";

    fn just(f: &str, why: &str) -> ScopeJustification {
        ScopeJustification { finding: f.into(), why: why.into() }
    }

    #[test]
    fn parse_justifications_reads_finding_and_why() {
        let out = "I kept the classifier change.\n\
SCOPE:\n\
finding: [scope] edits cmd/prod-sql/build.go archive classifier\n\
why: the story's export needs the new\n\
  archive classifier to read v2 files\n\
\n\
SCOPE:\n\
finding: a block with no why is skipped\n\
SCOPE:\n\
why: a block with no finding is skipped\n\
\n\
Scope:\n\
  Finding:   second one  \n\
  Why:  because  \n\
SCOPE:\n\
finding: third\n\
why:\n\
\n\
NEEDS_DECISION:\n";
        assert_eq!(parse_justifications(out), vec![
            just(ISSUE, "the story's export needs the new archive classifier to read v2 files"),
            just("second one", "because"),
        ]);
        assert!(parse_justifications("no blocks here").is_empty());
    }

    #[test]
    fn a_justification_for_an_unrelated_finding_is_ignored() {
        let issues = vec![ISSUE.to_string(), "missing test for the export".to_string()];
        let none = ScopeRecord::default();
        // Not about any scope issue of this round.
        assert_eq!(pick_justification(&[just("[scope] rewrites the README badges", "w")], &issues, &none), Picked::None);
        // About a non-scope issue: only scope issues can be justified.
        assert_eq!(pick_justification(&[just("missing test for the export", "w")], &issues, &none), Picked::None);
        // Already kept by the Judge: nothing to route.
        let kept = ScopeRecord { kept: vec![ScopeKept { finding: ISSUE.into(), justification: "w".into() }], removed: vec![] };
        assert_eq!(pick_justification(&[just(ISSUE, "w")], &issues, &kept), Picked::None);
        // The related one routes, tag or no tag, and the first related one
        // wins, carrying the reviewer's issue (untagged), not the author's
        // wording (Ruling R13a).
        let js = [just("[scope] rewrites the README badges", "w0"), just("changes the build.go archive classifier for prod", "w1"), just(ISSUE, "w2")];
        assert_eq!(pick_justification(&js, &issues, &none), Picked::Route(just("edits cmd/prod-sql/build.go archive classifier", "w1")));
    }

    #[test]
    fn ruling_is_fail_closed_to_remove() {
        for a in ["A", "a", "A: keep — the export reads v2", "a) keep", "A : keep", "a )", "keep", "Keep.", "Keep the change", "KEEP", "  A: keep  "] {
            assert_eq!(ruling(a), ScopeRuling::Keep, "{a:?}");
        }
        for a in [
            "B: remove", "B", "remove", "", "   ", "Apply A", "Option A", "AB", "A.", "CANNOT_DECIDE", "ambiguous",
            // Fix round 1: prose that only starts with "A " or "keep…" is not a keep.
            "A removal is warranted", "A change like this should go", "Keeping it out", "A keep it", "keeps", "keeper",
        ] {
            assert_eq!(ruling(a), ScopeRuling::Remove, "{a:?}");
        }
    }

    #[test]
    fn scope_decision_is_a_two_option_keep_remove_question() {
        let p = scope_decision(&just(ISSUE, "the export reads v2 archives"));
        assert_eq!(p.question, format!("Keep this out-of-scope change? {ISSUE}"));
        assert_eq!(p.options, vec!["A: keep — the export reads v2 archives".to_string(), "B: remove".to_string()]);
        // Ruling R13c: undecided means remove.
        assert_eq!(p.recommendation.as_deref(), Some("B"));
        assert_eq!(p.context, "the export reads v2 archives");
        assert_eq!(p.scope_finding.as_deref(), Some(ISSUE));
        // The fallback (the recommended option's text) reads as remove.
        assert_eq!(p.fallback_answer().as_deref(), Some("B: remove"));
        assert_eq!(ruling(&p.fallback_answer().unwrap()), ScopeRuling::Remove);
    }

    #[test]
    fn the_contract_carries_the_block_format() {
        assert!(SCOPE_CONTRACT.contains("SCOPE:\nfinding: <the scope finding, as the reviewer wrote it>\nwhy: <why the story cannot be done without this change>"));
    }
}
