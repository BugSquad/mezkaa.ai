//! Feature grouping: propose how imported stories cluster into features, from
//! their card labels, and derive each feature's slug, branch and worktree.
//!
//! The user reviews and confirms the proposal; `apply_assignments` then writes
//! the confirmed group name to each story's `feature:` (the only function here
//! that writes to disk; `is_delivered` only reads) and everything downstream
//! keys off `feature_slug(name)`.
//! The board helpers at the end derive feature-level state from story loops.

use crate::delivery::FeatureReport;
use crate::orchestrator::{Phase, StoryLoop};
use crate::stories::ParsedStory;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

/// Labels that park a card: its story is proposed as excluded from the build.
/// Compared lowercase and trimmed.
pub const EXCLUDE_LABELS: &[&str] = &["postponed", "on-hold", "on hold", "icebox", "later"];

/// Labels too broad to name a feature (kind, layer, priority). Compared
/// lowercase and trimmed.
const GENERIC_LABELS: &[&str] = &["bug", "chore", "refactor", "api", "ui", "feature", "p0", "p1", "p2", "p3"];

/// Prefix Trello import gives an unnamed label: `color:<colour>`.
const COLOR_LABEL_PREFIX: &str = "color:";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct StoryChip {
    pub id: String,
    pub title: String,
    pub file: String,
    pub labels: Vec<String>,
    /// The story's confirmed `feature:`, if any.
    pub feature: Option<String>,
    /// The label `suggest_feature` picks, kept on every chip so the review
    /// screen can offer it even for a story that landed in `excluded`.
    pub suggested: Option<String>,
    pub status: String,
    /// Why the story is `blocked` (empty otherwise), shown on the review screen.
    #[serde(default)]
    pub blocked_reasons: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct FeatureGroup {
    pub name: String,
    pub slug: String,
    pub color: Option<String>,
    pub stories: Vec<StoryChip>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct GroupingProposal {
    pub groups: Vec<FeatureGroup>,
    pub unlabelled: Vec<StoryChip>,
    pub excluded: Vec<StoryChip>,
}

/// The user's confirmed choice for one story on the review screen.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Assignment {
    pub story_id: String,
    pub feature: Option<String>,
    pub included: bool,
}

fn normalize(label: &str) -> String {
    label.trim().to_lowercase()
}

/// True when any label parks the card (see `EXCLUDE_LABELS`).
pub fn is_excluded(labels: &[String]) -> bool {
    labels.iter().any(|l| EXCLUDE_LABELS.contains(&normalize(l).as_str()))
}

/// The first label, in card order, specific enough to name a feature: not
/// blank, not an exclude label and not a generic one.
pub fn suggest_feature(labels: &[String]) -> Option<String> {
    labels
        .iter()
        .find(|l| {
            let n = normalize(l);
            !n.is_empty() && !EXCLUDE_LABELS.contains(&n.as_str()) && !GENERIC_LABELS.contains(&n.as_str())
        })
        .cloned()
}

/// The feature Play gives a story before the Orchestrator regroups it: its own
/// trimmed `feature:` if it has one; otherwise its first label, in card order,
/// that is neither blank nor an exclude label (`EXCLUDE_LABELS`), as written
/// (`feature_slug` slugs it downstream); otherwise the story id.
pub fn provisional_feature(s: &ParsedStory) -> String {
    if let Some(f) = s.frontmatter.feature.as_deref().map(str::trim).filter(|f| !f.is_empty()) {
        return f.to_string();
    }
    s.frontmatter
        .labels
        .iter()
        .find(|l| {
            let n = normalize(l);
            !n.is_empty() && !EXCLUDE_LABELS.contains(&n.as_str())
        })
        .map(|l| l.trim().to_string())
        .unwrap_or_else(|| s.frontmatter.id.clone())
}

/// Lowercase ASCII alphanumerics kept, every other run collapsed to one `-`,
/// outer `-` trimmed. May be empty.
fn slugify(s: &str) -> String {
    let mut out = String::new();
    let mut pending_dash = false;
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            if pending_dash && !out.is_empty() {
                out.push('-');
            }
            pending_dash = false;
            out.push(c.to_ascii_lowercase());
        } else {
            pending_dash = true;
        }
    }
    out
}

/// 32-bit FNV-1a: stable across runs and platforms, unlike `DefaultHasher`.
fn fnv1a32(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811c_9dc5u32, |h, b| (h ^ u32::from(*b)).wrapping_mul(0x0100_0193))
}

/// Longest readable part of a slug; a longer one is cut here and gets a hash.
const SLUG_MAX: usize = 48;

/// A branch- and path-safe slug for a feature name. A raw `color:<c>` label
/// becomes `label-<c>`; a name with no ASCII alphanumerics (e.g. Arabic)
/// becomes `f-` plus 8 hex digits of its FNV-1a hash. A slug longer than
/// `SLUG_MAX` is cut to it and gets `-` plus the hash of the full name, so
/// two long names that share a prefix stay distinct. Never empty.
pub fn feature_slug(name: &str) -> String {
    if let Some(colour) = name.trim().strip_prefix(COLOR_LABEL_PREFIX) {
        let c = slugify(colour);
        if !c.is_empty() {
            return format!("label-{c}");
        }
    }
    let slug = slugify(name);
    if slug.is_empty() {
        format!("f-{:08x}", fnv1a32(name.as_bytes()))
    } else if slug.len() > SLUG_MAX {
        // ASCII only, so byte slicing is safe.
        format!("{}-{:08x}", slug[..SLUG_MAX].trim_end_matches('-'), fnv1a32(name.as_bytes()))
    } else {
        slug
    }
}

pub fn feature_branch(slug: &str) -> String {
    format!("feature/{slug}")
}

/// Whether feature `slug` already went out from component `root`: its PR
/// record (`.mezkaa/features/<slug>.json`) or its branch marker
/// (`<slug>.branch`) exists. A story in a delivered feature is locked: the
/// Orchestrator's plan cannot move it to another feature.
pub fn is_delivered(root: &Path, slug: &str) -> bool {
    crate::delivery::pr_record_path(root, slug).is_file()
        || crate::git::feature_marker_path(root, &feature_branch(slug)).is_some_and(|m| m.is_file())
}

/// Whether feature `slug` is already used in component `root`, so Play must
/// not give it as a fresh provisional name: it is delivered (`is_delivered`),
/// or `feature/<slug>` exists locally or as a fetched `origin` branch, marked
/// or not. A root that is not a git repository has no branches.
pub fn slug_taken(root: &Path, slug: &str) -> bool {
    let branch = feature_branch(slug);
    let has_ref = |r: String| {
        crate::git::run_git(root, &["show-ref".into(), "--verify".into(), "--quiet".into(), r]).is_ok()
    };
    is_delivered(root, slug) || has_ref(format!("refs/heads/{branch}")) || has_ref(format!("refs/remotes/origin/{branch}"))
}

pub fn feature_worktree(root: &Path, slug: &str) -> PathBuf {
    root.join(".mezkaa").join("wt").join(format!("feature-{slug}"))
}

/// The human name for a label: `color:green` → `Green label`; any other label
/// is returned unchanged.
pub fn display_name(label: &str) -> String {
    match label.strip_prefix(COLOR_LABEL_PREFIX) {
        Some(colour) if !colour.is_empty() => {
            let mut chars = colour.chars();
            let first: String = chars.next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
            format!("{first}{} label", chars.as_str())
        }
        _ => label.to_string(),
    }
}

/// A chip for the review screen. Repeated labels (Trello can carry them) are
/// shown once.
fn chip(s: &ParsedStory) -> StoryChip {
    let fm = &s.frontmatter;
    let mut labels: Vec<String> = Vec::new();
    for l in &fm.labels {
        if !labels.contains(l) {
            labels.push(l.clone());
        }
    }
    StoryChip {
        id: fm.id.clone(),
        title: fm.title.clone(),
        file: s.file.clone(),
        suggested: suggest_feature(&labels),
        labels,
        feature: fm.feature.clone(),
        status: fm.status.clone().unwrap_or_else(|| "ready".into()),
        blocked_reasons: fm.blocked_reasons.clone(),
    }
}

/// The colour of the story's label that names `group`, if the card has one.
/// Looking it up by display name means a confirmed `feature: Green label`
/// still picks up the `color:green` label's colour.
fn group_color(s: &ParsedStory, group: &str) -> Option<String> {
    let fm = &s.frontmatter;
    fm.labels
        .iter()
        .filter(|l| display_name(l) == group)
        .find_map(|l| fm.label_colors.get(l).cloned())
}

enum Bucket {
    Group(String),
    Unlabelled,
    Excluded,
}

/// Which bucket a story is proposed into; the first matching rule wins.
fn bucket(s: &ParsedStory) -> Bucket {
    let fm = &s.frontmatter;
    if fm.status.as_deref().map(str::trim) == Some("excluded") {
        return Bucket::Excluded;
    }
    // A confirmed feature wins over exclude labels: the user pulled it back.
    if let Some(f) = fm.feature.as_deref().map(str::trim).filter(|f| !f.is_empty()) {
        return Bucket::Group(f.to_string());
    }
    if is_excluded(&fm.labels) {
        return Bucket::Excluded;
    }
    match suggest_feature(&fm.labels) {
        Some(l) => Bucket::Group(display_name(&l)),
        None => Bucket::Unlabelled,
    }
}

/// Propose a grouping of `stories` into features. Error cards are skipped.
/// Per story: `status: excluded` → excluded; a confirmed `feature:` → that
/// group; an exclude label → excluded; a specific label → the group named
/// after it; otherwise unlabelled. Groups are sorted by name, stories by id.
pub fn propose(stories: &[ParsedStory]) -> GroupingProposal {
    let mut groups: BTreeMap<String, FeatureGroup> = BTreeMap::new();
    let mut proposal = GroupingProposal::default();
    for s in stories.iter().filter(|s| s.error.is_none()) {
        match bucket(s) {
            Bucket::Group(name) => {
                let g = groups.entry(name.clone()).or_insert_with(|| FeatureGroup {
                    slug: feature_slug(&name),
                    name: name.clone(),
                    color: None,
                    stories: Vec::new(),
                });
                if g.color.is_none() {
                    g.color = group_color(s, &name);
                }
                g.stories.push(chip(s));
            }
            Bucket::Unlabelled => proposal.unlabelled.push(chip(s)),
            Bucket::Excluded => proposal.excluded.push(chip(s)),
        }
    }
    proposal.groups = groups.into_values().collect();
    for g in &mut proposal.groups {
        g.stories.sort_by(|a, b| crate::keys::cmp_ids(&a.id, &b.id));
    }
    proposal.unlabelled.sort_by(|a, b| crate::keys::cmp_ids(&a.id, &b.id));
    proposal.excluded.sort_by(|a, b| crate::keys::cmp_ids(&a.id, &b.id));
    proposal
}

/// Check the user's confirmed assignments: each story is assigned once, every
/// included story needs a feature, and two distinct feature names must not
/// share a slug (they would collide on one branch and worktree).
pub fn validate_assignments(a: &[Assignment]) -> Result<(), String> {
    let mut seen: HashSet<&str> = HashSet::new();
    if let Some(dup) = a.iter().find(|asg| !seen.insert(asg.story_id.as_str())) {
        return Err(format!("story {} is assigned more than once", dup.story_id));
    }
    let mut by_slug: BTreeMap<String, &str> = BTreeMap::new();
    for asg in a.iter().filter(|asg| asg.included) {
        let name = asg
            .feature
            .as_deref()
            .map(str::trim)
            .filter(|f| !f.is_empty())
            .ok_or_else(|| format!("story {} is included but has no feature", asg.story_id))?;
        let slug = feature_slug(name);
        match by_slug.get(&slug) {
            Some(other) if *other != name => {
                return Err(format!(
                    "features \"{other}\" and \"{name}\" would share the branch {}; rename one",
                    feature_branch(&slug)
                ));
            }
            Some(_) => {}
            None => {
                by_slug.insert(slug, name);
            }
        }
    }
    Ok(())
}

/// Statuses `apply_assignments` keeps on an included story: work on it has
/// already started or finished, so it must not be reset to `ready`.
const PROGRESSED_STATUSES: &[&str] = &["in_progress", "in_review", "ready_for_test", "done", "merged", "approved", "split"];

/// Write the user's confirmed assignments into the stories' frontmatter.
/// Included: `feature: "<name>"` (trimmed, quoted) and `status: ready` unless
/// work is under way (`PROGRESSED_STATUSES`). Excluded: no `feature:` line and
/// `status: excluded`, except that a `blocked` or progressed status is kept.
/// A `blocked` story can't be included: approval must not clear what blocked
/// it. Every assignment is validated and every story id resolved before
/// anything is written, so on any error no file changes. Returns the number of
/// included stories.
pub fn apply_assignments(stories: &[ParsedStory], a: &[Assignment]) -> Result<usize, String> {
    validate_assignments(a)?;
    let mut targets = Vec::with_capacity(a.len());
    for asg in a {
        let story = stories
            .iter()
            .find(|s| s.error.is_none() && s.frontmatter.id == asg.story_id)
            .ok_or_else(|| format!("unknown story {}", asg.story_id))?;
        let status = story.frontmatter.status.as_deref().unwrap_or_default().trim().to_lowercase();
        if asg.included && status == "blocked" {
            let reasons = &story.frontmatter.blocked_reasons;
            let why = if reasons.is_empty() { "no reason recorded".to_string() } else { reasons.join(", ") };
            return Err(format!("{} is blocked ({why}); fix the card or exclude it", asg.story_id));
        }
        targets.push((story, asg, status));
    }
    let mut included = 0;
    for (story, asg, status) in targets {
        let path = Path::new(&story.file);
        if asg.included {
            // `validate_assignments` guarantees a non-blank name here.
            let name = asg.feature.as_deref().unwrap_or_default().trim();
            let line = format!("feature: {}", crate::trello::yaml_scalar(name));
            crate::stories::set_frontmatter_line(path, "feature", Some(&line))?;
            if !PROGRESSED_STATUSES.contains(&status.as_str()) {
                crate::stories::set_story_status(path, "ready")?;
            }
            included += 1;
        } else {
            crate::stories::set_frontmatter_line(path, "feature", None)?;
            if status != "blocked" && !PROGRESSED_STATUSES.contains(&status.as_str()) {
                crate::stories::set_story_status(path, "excluded")?;
            }
        }
    }
    Ok(included)
}

/// The features `slug` builds on: the sorted, unique feature slugs of every
/// on-board `depends_on` target of its stories, excluding `slug` itself and
/// featureless stories.
pub fn stacked_on(slug: &str, loops: &[StoryLoop]) -> Vec<String> {
    let mut out = BTreeSet::new();
    for l in loops.iter().filter(|l| l.feature == slug) {
        for dep in &l.depends_on {
            if let Some(target) = loops.iter().find(|t| &t.id == dep) {
                if !target.feature.is_empty() && target.feature != slug {
                    out.insert(target.feature.clone());
                }
            }
        }
    }
    out.into_iter().collect()
}

/// True once a story will not move again this session.
fn is_terminal(phase: &Phase) -> bool {
    matches!(phase, Phase::InReview | Phase::Parked(_) | Phase::Errored)
}

/// Sorted slugs of the features whose every story is terminal.
pub fn completed_features(loops: &[StoryLoop]) -> Vec<String> {
    let mut done: BTreeMap<&str, bool> = BTreeMap::new();
    for l in loops.iter().filter(|l| !l.feature.is_empty()) {
        *done.entry(l.feature.as_str()).or_insert(true) &= is_terminal(&l.phase);
    }
    done.into_iter().filter(|(_, d)| *d).map(|(f, _)| f.to_string()).collect()
}

/// Completed features ready to deliver now, sorted by slug: not yet
/// `delivered`, with at least one story `InReview` (something to merge), and
/// every slug in their loops' `stacked_on` already delivered or absent from the
/// board. A dependent therefore surfaces only on a later call, after its
/// dependencies are delivered.
pub fn ready_for_delivery(loops: &[StoryLoop], delivered: &HashSet<String>) -> Vec<String> {
    let on_board: HashSet<&str> = loops.iter().map(|l| l.feature.as_str()).collect();
    completed_features(loops)
        .into_iter()
        .filter(|f| !delivered.contains(f))
        .filter(|f| {
            let mine = || loops.iter().filter(move |l| &l.feature == f);
            mine().any(|l| l.phase == Phase::InReview)
                && mine()
                    .flat_map(|l| &l.stacked_on)
                    .all(|dep| delivered.contains(dep) || !on_board.contains(dep.as_str()))
        })
        .collect()
}

/// `undeliverable`'s reason for a feature none of whose stories finished.
pub const NOTHING_TO_DELIVER: &str = "no stories finished; nothing to deliver";

/// Completed, not yet `delivered` features that can never be delivered, sorted
/// by slug, each with the reason: no story reached `InReview` (all parked or
/// errored), or the feature sits on a feature-level dependency cycle (it would
/// otherwise wait for itself forever). The caller fails them, which in turn
/// holds back whatever is stacked on them.
pub fn undeliverable(loops: &[StoryLoop], delivered: &HashSet<String>) -> Vec<(String, String)> {
    completed_features(loops)
        .into_iter()
        .filter(|f| !delivered.contains(f))
        .filter_map(|f| {
            let reason = if !loops.iter().any(|l| l.feature == f && l.phase == Phase::InReview) {
                NOTHING_TO_DELIVER.to_string()
            } else {
                format!("feature dependency cycle: {}", dependency_cycle(&f, loops)?.join(" → "))
            };
            Some((f, reason))
        })
        .collect()
}

/// The feature-level dependency cycle through `slug`, as the path of slugs from
/// `slug` back to itself (e.g. `["a", "b", "a"]`); `None` when there is none.
pub fn dependency_cycle(slug: &str, loops: &[StoryLoop]) -> Option<Vec<String>> {
    fn walk(at: &str, goal: &str, loops: &[StoryLoop], path: &mut Vec<String>, seen: &mut HashSet<String>) -> bool {
        let deps: BTreeSet<&String> = loops.iter().filter(|l| l.feature == at).flat_map(|l| &l.stacked_on).collect();
        for dep in deps {
            path.push(dep.clone());
            if dep == goal || (seen.insert(dep.clone()) && walk(dep, goal, loops, path, seen)) {
                return true;
            }
            path.pop();
        }
        false
    }
    let mut path = vec![slug.to_string()];
    walk(slug, slug, loops, &mut path, &mut HashSet::new()).then_some(path)
}

/// The first feature `slug` is stacked on whose delivery `failed` this
/// session. Such a feature must not be delivered against the default branch:
/// its PR would carry the dependency's unreviewed commits without their PR.
pub fn failed_dependency(slug: &str, loops: &[StoryLoop], failed: &HashSet<String>) -> Option<String> {
    loops
        .iter()
        .filter(|l| l.feature == slug)
        .flat_map(|l| &l.stacked_on)
        .find(|dep| failed.contains(*dep))
        .cloned()
}

/// The delivery report for feature `slug` under the display `name`: its
/// `InReview` stories are merged; `Parked` ones are parked with their reason
/// and `Errored` ones with "run errored". `stacked_on` is the same on every
/// loop of a feature, so any one supplies it.
pub fn feature_report(slug: &str, loops: &[StoryLoop], name: &str) -> FeatureReport {
    let mine = || loops.iter().filter(move |l| l.feature == slug);
    let mut report = FeatureReport {
        name: name.to_string(),
        slug: slug.to_string(),
        merged: Vec::new(),
        parked: Vec::new(),
        stacked_on: mine().next().map(|l| l.stacked_on.clone()).unwrap_or_default(),
        base_health: Default::default(),
        scope_kept: Vec::new(),
        to_confirm: Vec::new(),
    };
    for l in mine() {
        match &l.phase {
            Phase::InReview => report.merged.push((l.id.clone(), l.title.clone())),
            Phase::Parked(reason) => report.parked.push((l.id.clone(), l.title.clone(), reason.clone())),
            Phase::Errored => report.parked.push((l.id.clone(), l.title.clone(), "run errored".into())),
            _ => {}
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    fn story(id: &str, extra: &str) -> ParsedStory {
        crate::stories::parse_story_str(&format!("---\nid: {id}\ntitle: T{id}\n{extra}---\nb\n")).unwrap()
    }

    #[test]
    fn propose_groups_by_first_specific_label_and_routes_excluded_and_unlabelled() {
        let s = vec![
            story("S1", "labels: [ui, destinations]\nlabel_colors:\n  destinations: blue\n"),
            story("S2", "labels: [destinations, list]\n"),
            story("S3", "labels: [postponed, trips]\n"),
            story("S4", "labels: [ui, P2]\n"),
            story("S5", "labels: [\"color:green\"]\nlabel_colors:\n  \"color:green\": green\n"),
        ];
        let p = propose(&s);
        let names: Vec<_> = p.groups.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, vec!["Green label", "destinations"]);
        let dest = p.groups.iter().find(|g| g.name == "destinations").unwrap();
        assert_eq!(dest.stories.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), vec!["S1", "S2"]);
        assert_eq!(dest.color.as_deref(), Some("blue"));
        assert_eq!(dest.slug, "destinations");
        assert_eq!(p.excluded.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), vec!["S3"]);
        assert_eq!(p.unlabelled.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), vec!["S4"]);
    }

    #[test]
    fn confirmed_feature_wins_and_excluded_status_wins_over_everything() {
        let p = propose(&[
            story("S1", "labels: [postponed]\nfeature: \"Trips\"\n"),
            story("S2", "labels: [trips]\nfeature: \"Trips\"\nstatus: excluded\n"),
        ]);
        assert_eq!(p.groups.len(), 1);
        assert_eq!(p.groups[0].stories[0].id, "S1");
        assert_eq!(p.excluded[0].id, "S2");
    }

    #[test]
    fn feature_slug_handles_non_ascii_slashes_and_spaces() {
        assert_eq!(feature_slug("Trip Details/v2"), "trip-details-v2");
        assert_eq!(feature_slug("  Visual  Alignment!! "), "visual-alignment");
        assert_eq!(feature_slug("color:green"), "label-green");
        let ar = feature_slug("الوجهات");
        assert!(ar.starts_with("f-") && ar.len() == 10, "{ar}");
        assert_eq!(ar, feature_slug("الوجهات"), "stable");
        assert_ne!(ar, feature_slug("الرحلات"));
        assert_eq!(feature_slug("🚀"), feature_slug("🚀"));
        assert!(!feature_slug("🚀").is_empty());
    }

    #[test]
    fn feature_slug_caps_long_names_and_keeps_them_distinct() {
        let exact = "a".repeat(SLUG_MAX);
        assert_eq!(feature_slug(&exact), exact, "at the cap: untouched");
        let long_a = "Trip details screen with the map, the list and every filter, version one";
        let long_b = "Trip details screen with the map, the list and every filter, version two";
        let (a, b) = (feature_slug(long_a), feature_slug(long_b));
        assert_ne!(a, b, "same first 48 chars, still distinct");
        // "trip-details-screen-with-the-map-the-list-and-ev" is 48 chars.
        assert!(a.starts_with("trip-details-screen-with-the-map-the-list-and-ev-"), "{a}");
        assert_eq!(a.len(), SLUG_MAX + 9, "{a}");
        assert_eq!(a, feature_slug(long_a), "stable");
        // A cut that lands on a dash doesn't double it.
        let dashy = feature_slug(&format!("{} {}", "b".repeat(SLUG_MAX - 1), "tail"));
        assert!(dashy.starts_with(&format!("{}-", "b".repeat(SLUG_MAX - 1))) && !dashy.contains("--"), "{dashy}");
    }

    #[test]
    fn validate_assignments_requires_features_and_unique_slugs() {
        let a = |id: &str, f: Option<&str>, inc: bool| Assignment { story_id: id.into(), feature: f.map(Into::into), included: inc };
        assert!(validate_assignments(&[a("S1", Some("Trips"), true), a("S2", None, false)]).is_ok());
        assert!(validate_assignments(&[a("S1", None, true)]).unwrap_err().contains("S1"));
        let e = validate_assignments(&[a("S1", Some("Trip Details"), true), a("S2", Some("trip-details"), true)]).unwrap_err();
        assert!(e.contains("Trip Details") && e.contains("trip-details"));
    }

    #[test]
    fn validate_assignments_rejects_a_story_assigned_twice() {
        let a = |id: &str, f: Option<&str>, inc: bool| Assignment { story_id: id.into(), feature: f.map(Into::into), included: inc };
        let e = validate_assignments(&[a("S1", Some("Trips"), true), a("S2", Some("Trips"), true), a("S1", None, false)]).unwrap_err();
        assert_eq!(e, "story S1 is assigned more than once");
    }

    #[test]
    fn colour_label_group_slug_matches_its_name_and_a_confirmed_feature_keeps_its_colour() {
        let p = propose(&[
            story("S1", "labels: [\"color:green\"]\nlabel_colors:\n  \"color:green\": green\n"),
            story("S2", "labels: [\"color:green\"]\nfeature: \"Green label\"\nlabel_colors:\n  \"color:green\": green\n"),
        ]);
        assert_eq!(p.groups.len(), 1);
        let g = &p.groups[0];
        assert_eq!(g.slug, "green-label");
        assert_eq!(g.slug, feature_slug(&g.name));
        assert_eq!(g.color.as_deref(), Some("green"));
        assert_eq!(g.stories.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), vec!["S1", "S2"]);
        assert_eq!(g.stories[0].suggested.as_deref(), Some("color:green"));
    }

    #[test]
    fn repeated_labels_place_a_story_once_and_chips_carry_story_fields() {
        let p = propose(&[story("S1", "labels: [trips, trips, ui]\n")]);
        assert_eq!(p.groups.len(), 1);
        let c = &p.groups[0].stories[0];
        assert_eq!(p.groups[0].stories.len(), 1);
        assert_eq!(c.labels, vec!["trips", "ui"]);
        assert_eq!(c.title, "TS1");
        assert_eq!(c.status, "ready");
        assert_eq!(c.feature, None);
        assert!(c.blocked_reasons.is_empty());
        assert!(serde_json::to_string(c).unwrap().contains("\"blocked_reasons\":[]"), "always serialized");

        let p = propose(&[story("S2", "status: blocked\nblocked_reasons: [no-ac]\n")]);
        let all: Vec<&StoryChip> = p.groups.iter().flat_map(|g| &g.stories).chain(&p.unlabelled).chain(&p.excluded).collect();
        assert_eq!(all[0].blocked_reasons, vec!["no-ac"]);
    }

    #[test]
    fn error_cards_are_skipped_and_buckets_sort_by_id() {
        let mut broken = story("S0", "labels: [trips]\n");
        broken.error = Some("bad".into());
        let p = propose(&[
            broken,
            story("S9", "labels: [icebox]\n"),
            story("S2", "labels: [\" On Hold \"]\n"),
            story("S7", ""),
            story("S3", "labels: [bug]\n"),
        ]);
        assert!(p.groups.is_empty());
        assert_eq!(p.excluded.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), vec!["S2", "S9"]);
        assert_eq!(p.unlabelled.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), vec!["S3", "S7"]);
    }

    #[test]
    fn label_helpers() {
        let l = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(is_excluded(&l(&["ui", " LATER "])));
        assert!(!is_excluded(&l(&["trips"])));
        assert_eq!(suggest_feature(&l(&["P1", " ", "Feature", "Trips", "list"])).as_deref(), Some("Trips"));
        assert_eq!(suggest_feature(&l(&["chore", "on-hold"])), None);
        assert_eq!(display_name("color:green"), "Green label");
        assert_eq!(display_name("destinations"), "destinations");
        assert_eq!(feature_branch("trips"), "feature/trips");
        assert_eq!(feature_worktree(Path::new("/repo"), "trips"), PathBuf::from("/repo/.mezkaa/wt/feature-trips"));
    }

    #[test]
    fn provisional_feature_prefers_feature_then_label_then_id() {
        assert_eq!(provisional_feature(&story("S1", "feature: \"  Trips \"\nlabels: [ops]\n")), "Trips");
        // A blank feature falls through to the labels.
        assert_eq!(provisional_feature(&story("S2", "feature: \" \"\nlabels: [ops]\n")), "ops");
        // Exclude and blank labels are skipped; the raw text is kept (slugged downstream).
        assert_eq!(provisional_feature(&story("S3", "labels: [On-Hold, \" \", \" Trip Details \", ops]\n")), "Trip Details");
        assert_eq!(provisional_feature(&story("S4", "labels: [postponed, later]\n")), "S4");
        assert_eq!(provisional_feature(&story("S5", "")), "S5");
    }

    #[test]
    fn apply_assignments_writes_feature_and_status() {
        let d = std::env::temp_dir().join(format!("mezkaa_feat_apply_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let p1 = d.join("S1.md");
        std::fs::write(&p1, "---\nid: S1\ntitle: T\nstatus: ready\nlabels: [postponed]\n---\nb\n").unwrap();
        let p2 = d.join("S2.md");
        std::fs::write(&p2, "---\nid: S2\ntitle: T\nstatus: ready\n---\nb\n").unwrap();
        let stories = crate::stories::parse_stories(d.to_string_lossy().to_string()).unwrap();
        let n = apply_assignments(&stories, &[
            Assignment { story_id: "S1".into(), feature: Some("Trips \"v2\"".into()), included: true },
            Assignment { story_id: "S2".into(), feature: None, included: false },
        ]).unwrap();
        assert_eq!(n, 1);
        let s1 = crate::stories::parse_story_file(&p1).unwrap();
        assert_eq!(s1.frontmatter.feature.as_deref(), Some("Trips \"v2\""));
        assert_eq!(s1.frontmatter.status.as_deref(), Some("ready"));
        let s2 = crate::stories::parse_story_file(&p2).unwrap();
        assert_eq!(s2.frontmatter.status.as_deref(), Some("excluded"));
        assert!(apply_assignments(&stories, &[Assignment { story_id: "NOPE".into(), feature: Some("x".into()), included: true }]).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn reapproval_keeps_ready_for_test() {
        let d = std::env::temp_dir().join(format!("mezkaa_feat_rft_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let p1 = d.join("S1.md");
        std::fs::write(&p1, "---\nid: S1\ntitle: T\nstatus: ready_for_test\nfeature: \"Trips\"\n---\nb\n").unwrap();
        let stories = crate::stories::parse_stories(d.to_string_lossy().to_string()).unwrap();
        let a = |inc: bool| Assignment { story_id: "S1".into(), feature: Some("Trips".into()), included: inc };
        apply_assignments(&stories, &[a(true)]).unwrap();
        assert_eq!(crate::stories::parse_story_file(&p1).unwrap().frontmatter.status.as_deref(), Some("ready_for_test"));
        apply_assignments(&stories, &[a(false)]).unwrap();
        assert_eq!(crate::stories::parse_story_file(&p1).unwrap().frontmatter.status.as_deref(), Some("ready_for_test"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn apply_assignments_keeps_progressed_status_trims_names_and_writes_nothing_on_error() {
        let d = std::env::temp_dir().join(format!("mezkaa_feat_apply2_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let p1 = d.join("S1.md");
        let s1_src = "---\nid: S1\ntitle: T\nstatus: in_review\n---\nb\n";
        std::fs::write(&p1, s1_src).unwrap();
        let p2 = d.join("S2.md");
        std::fs::write(&p2, "---\nid: S2\ntitle: T\nstatus: excluded\nfeature: \"Old\"\n---\nb\n").unwrap();
        let stories = crate::stories::parse_stories(d.to_string_lossy().to_string()).unwrap();
        let a = |id: &str, f: Option<&str>, inc: bool| Assignment { story_id: id.into(), feature: f.map(Into::into), included: inc };

        // A valid S1 plus an unknown id: nothing is written, S1 included.
        assert!(apply_assignments(&stories, &[a("S1", Some("Trips"), true), a("NOPE", Some("x"), true)]).is_err());
        assert_eq!(std::fs::read_to_string(&p1).unwrap(), s1_src);
        // An invalid assignment (included, no feature) also writes nothing.
        assert!(apply_assignments(&stories, &[a("S1", Some("Trips"), true), a("S2", None, true)]).is_err());
        assert_eq!(std::fs::read_to_string(&p1).unwrap(), s1_src);

        let n = apply_assignments(&stories, &[a("S1", Some("  C:\\Trips  "), true), a("S2", Some("Trips 2"), true)]).unwrap();
        assert_eq!(n, 2);
        let s1 = crate::stories::parse_story_file(&p1).unwrap();
        assert_eq!(s1.frontmatter.feature.as_deref(), Some("C:\\Trips"), "trimmed, backslash round-trips");
        assert_eq!(s1.frontmatter.status.as_deref(), Some("in_review"), "work under way keeps its status");
        let s2 = crate::stories::parse_story_file(&p2).unwrap();
        assert_eq!(s2.frontmatter.feature.as_deref(), Some("Trips 2"));
        assert_eq!(s2.frontmatter.status.as_deref(), Some("ready"), "re-included story becomes ready");

        assert_eq!(apply_assignments(&stories, &[a("S2", Some("Trips 2"), false)]).unwrap(), 0);
        let s2 = crate::stories::parse_story_file(&p2).unwrap();
        assert_eq!(s2.frontmatter.feature, None, "excluding removes the feature");
        assert_eq!(s2.frontmatter.status.as_deref(), Some("excluded"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn apply_assignments_refuses_blocked_stories_and_never_downgrades_progress() {
        let d = std::env::temp_dir().join(format!("mezkaa_feat_apply3_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let (pb, pr, pn) = (d.join("B.md"), d.join("R.md"), d.join("N.md"));
        let b_src = "---\nid: B\ntitle: T\nstatus: blocked\nblocked_reasons: [ui-story-missing-figma, no-ac]\n---\nb\n";
        let r_src = "---\nid: R\ntitle: T\nstatus: in_review\nfeature: \"Trips\"\n---\nb\n";
        let n_src = "---\nid: N\ntitle: T\nstatus: ready\n---\nb\n";
        std::fs::write(&pb, b_src).unwrap();
        std::fs::write(&pr, r_src).unwrap();
        std::fs::write(&pn, n_src).unwrap();
        let stories = crate::stories::parse_stories(d.to_string_lossy().to_string()).unwrap();
        let a = |id: &str, f: Option<&str>, inc: bool| Assignment { story_id: id.into(), feature: f.map(Into::into), included: inc };

        // Including a blocked story is refused, and nothing is written (N comes first).
        assert_eq!(
            apply_assignments(&stories, &[a("N", Some("Trips"), true), a("B", Some("Trips"), true)]).unwrap_err(),
            "B is blocked (ui-story-missing-figma, no-ac); fix the card or exclude it"
        );
        for (p, src) in [(&pb, b_src), (&pr, r_src), (&pn, n_src)] {
            assert_eq!(std::fs::read_to_string(p).unwrap(), src);
        }

        // Excluding keeps blocked and in_review statuses; only a plain story becomes excluded.
        let n = apply_assignments(&stories, &[a("B", None, false), a("R", None, false), a("N", None, false)]).unwrap();
        assert_eq!(n, 0);
        let status = |p: &std::path::PathBuf| crate::stories::parse_story_file(p).unwrap().frontmatter.status;
        assert_eq!(status(&pb).as_deref(), Some("blocked"));
        assert_eq!(status(&pr).as_deref(), Some("in_review"), "excluding never erases progress");
        assert_eq!(status(&pn).as_deref(), Some("excluded"));
        assert_eq!(crate::stories::parse_story_file(&pr).unwrap().frontmatter.feature, None, "it leaves the run");
        let _ = std::fs::remove_dir_all(&d);
    }

    fn lp(id: &str, feature: &str, deps: &[&str], phase: crate::orchestrator::Phase) -> crate::orchestrator::StoryLoop {
        crate::orchestrator::StoryLoop { id: id.into(), title: id.into(), file: String::new(), components: vec![],
            depends_on: deps.iter().map(|s| s.to_string()).collect(), priority: 1, order: 0, phase, iter: 0,
            author: None, prior_status: "ready".into(), decisions: 0, continuation: None,
            feature: feature.into(), stacked_on: vec![], retry: Default::default(), attempts: vec![],
            avoid_engine: None, fix_issues: vec![], judge_pending: None, repairs: vec![], grants: vec![], consult_pending: None, spent_secs: 0, spent_usd: 0.0, findings: vec![], subagent: None, plan_rank: None, inferred: vec![], alone: false, conflicts: vec![], assigned_author: None, assigned_reviewer: None, merge_feature: false, consult_retried: false, owner_note: None, swap_engine: None, answer_grant: None, waiting_on: vec![], answered: false, feedback_round: None, shots: vec![] }
    }

    #[test]
    fn stacking_completion_and_delivery_order() {
        use crate::orchestrator::Phase::*;
        let mut loops = vec![
            lp("A1", "a", &[], InReview),
            lp("B1", "b", &["A1"], InReview),
            lp("B2", "b", &[], Parked("x".into())),
            lp("C1", "c", &[], Ready),
            lp("D1", "d", &[], Parked("x".into())),
        ];
        assert_eq!(stacked_on("b", &loops), vec!["a"]);
        assert!(stacked_on("a", &loops).is_empty());
        let st: Vec<Vec<String>> = loops.iter().map(|l| stacked_on(&l.feature, &loops)).collect();
        for (l, s) in loops.iter_mut().zip(st) { l.stacked_on = s; }
        assert_eq!(completed_features(&loops), vec!["a", "b", "d"]);
        let mut delivered = std::collections::HashSet::new();
        assert_eq!(ready_for_delivery(&loops, &delivered), vec!["a"], "b waits for a; d has nothing merged");
        delivered.insert("a".to_string());
        assert_eq!(ready_for_delivery(&loops, &delivered), vec!["b"]);
    }

    #[test]
    fn stacked_on_ignores_self_unfeatured_and_off_board_deps() {
        use crate::orchestrator::Phase::*;
        let loops = vec![
            lp("A1", "a", &[], InReview),
            lp("B1", "b", &["B2", "A1", "X1", "N1"], Ready),
            lp("B2", "b", &["A1", "C1"], Ready),
            lp("C1", "c", &[], Ready),
            lp("N1", "", &[], Errored),
        ];
        assert_eq!(stacked_on("b", &loops), vec!["a", "c"], "sorted, unique, no self, no \"\", no off-board X1");
        assert_eq!(completed_features(&loops), vec!["a"], "the terminal featureless N1 adds no \"\" entry");

        let mut solo = vec![lp("E1", "e", &[], InReview)];
        solo[0].stacked_on = vec!["gone".into()];
        assert_eq!(ready_for_delivery(&solo, &HashSet::new()), vec!["e"], "a dependency off the board doesn't block");
        let legacy = vec![lp("L1", "", &[], InReview)];
        assert!(ready_for_delivery(&legacy, &HashSet::new()).is_empty(), "featureless stories are never delivered");
    }

    #[test]
    fn undeliverable_names_fully_parked_features_and_dependency_cycles() {
        use crate::orchestrator::Phase::*;
        let mut loops = vec![
            lp("P1", "parked", &[], Parked("x".into())),
            lp("P2", "parked", &[], Errored),
            lp("A1", "a", &["B1"], InReview),
            lp("B1", "b", &["C1"], InReview),
            lp("C1", "c", &["A2"], InReview),
            lp("A2", "a", &[], InReview),
            lp("D1", "d", &["A1"], InReview),
            lp("R1", "running", &["P1"], Ready),
        ];
        let st: Vec<Vec<String>> = loops.iter().map(|l| stacked_on(&l.feature, &loops)).collect();
        for (l, s) in loops.iter_mut().zip(st) { l.stacked_on = s; }
        let none = HashSet::new();
        assert_eq!(undeliverable(&loops, &none), vec![
            ("a".to_string(), "feature dependency cycle: a → b → c → a".to_string()),
            ("b".to_string(), "feature dependency cycle: b → c → a → b".to_string()),
            ("c".to_string(), "feature dependency cycle: c → a → b → c".to_string()),
            ("parked".to_string(), "no stories finished; nothing to deliver".to_string()),
        ], "d is only stacked on the cycle; an incomplete feature is not judged yet");
        assert!(ready_for_delivery(&loops, &none).is_empty(), "no cycle member is ever ready");
        let done: HashSet<String> = ["a", "b", "c", "parked"].map(String::from).into();
        assert!(undeliverable(&loops, &done).is_empty(), "each is reported once");
    }

    #[test]
    fn failed_dependency_names_a_stacked_feature_that_failed_to_deliver() {
        use crate::orchestrator::Phase::*;
        let mut b = lp("B1", "b", &["A1"], InReview);
        b.stacked_on = vec!["a".into(), "c".into()];
        let loops = vec![lp("A1", "a", &[], InReview), b, lp("C1", "c", &[], InReview)];
        let failed = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<HashSet<String>>();
        assert_eq!(failed_dependency("b", &loops, &failed(&[])), None);
        assert_eq!(failed_dependency("b", &loops, &failed(&["c"])).as_deref(), Some("c"));
        assert_eq!(failed_dependency("b", &loops, &failed(&["x", "a"])).as_deref(), Some("a"));
        assert_eq!(failed_dependency("a", &loops, &failed(&["a", "c"])), None, "its own failure is not a dependency");
    }

    #[test]
    fn feature_report_collects_merged_parked_and_errored() {
        use crate::orchestrator::Phase::*;
        let mut a = lp("S1", "f", &[], InReview); a.title = "List".into();
        let mut b = lp("S2", "f", &[], Parked("merge conflict".into())); b.title = "Detail".into();
        let mut c = lp("S3", "f", &[], Errored); c.title = "Map".into();
        let other = lp("X", "g", &[], InReview);
        let r = feature_report("f", &[a, b, c, other], "Trips");
        assert_eq!(r.name, "Trips");
        assert_eq!(r.merged, vec![("S1".to_string(), "List".to_string())]);
        assert_eq!(r.parked, vec![("S2".into(), "Detail".into(), "merge conflict".into()), ("S3".into(), "Map".into(), "run errored".into())]);
    }
}
