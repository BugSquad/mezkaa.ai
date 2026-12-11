//! Splitting an already-approved story into phases at planning time (Part 1C).
//! A split needs no re-approval: the parent gets status `split`, the phases are
//! `<id>-P<k>.md` beside it, and dependents of the parent wait for every phase.

use crate::orchestrator::StoryLoop;
use crate::run_plan::Split;
use crate::stories::{self, Frontmatter, ParsedStory};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Write the phase files of `split` beside `parent`, then mark the parent
/// `split`. See `write_phases_with`.
pub fn write_phases(parent: &ParsedStory, split: &Split) -> Result<Vec<PathBuf>, String> {
    write_phases_with(parent, split, &|path, content| std::fs::write(path, content))
}

/// `write_phases` with the file writer injected. Any failure removes the phase
/// files already written and leaves the parent's status unchanged.
pub fn write_phases_with(
    parent: &ParsedStory,
    split: &Split,
    write: &dyn Fn(&Path, &str) -> std::io::Result<()>,
) -> Result<Vec<PathBuf>, String> {
    write_phases_inner(parent, split, write, &stories::set_story_status)
}

fn write_phases_inner(
    parent: &ParsedStory,
    split: &Split,
    write: &dyn Fn(&Path, &str) -> std::io::Result<()>,
    set_status: &dyn Fn(&Path, &str) -> Result<(), String>,
) -> Result<Vec<PathBuf>, String> {
    let status = parent.frontmatter.status.as_deref().unwrap_or_default().trim().to_lowercase();
    if !status.is_empty() && status != "ready" {
        return Err(format!("{} is {status}, only a ready story can be split", parent.frontmatter.id));
    }
    let parent_path = Path::new(&parent.file);
    let dir = parent_path.parent().ok_or("story file has no directory")?;
    let pfm = &parent.frontmatter;
    let n = split.phases.len();
    if n == 0 {
        return Err("a split needs at least one phase".into());
    }
    let items = stories::acceptance_criteria(&parent.body);
    let mut files: Vec<(PathBuf, String)> = Vec::with_capacity(n);
    for (i, phase) in split.phases.iter().enumerate() {
        let k = i + 1;
        let id = format!("{}-P{k}", pfm.id);
        let mut depends_on = pfm.depends_on.clone();
        if k > 1 {
            depends_on.push(format!("{}-P{}", pfm.id, k - 1));
        }
        depends_on.extend(phase.depends_on.iter().cloned());
        let mut seen = std::collections::HashSet::new();
        depends_on.retain(|d| seen.insert(d.clone()));
        let fm = Frontmatter {
            id: id.clone(),
            title: format!("{} (phase {k}/{n})", pfm.title),
            component: pfm.component.clone(),
            priority: pfm.priority.clone(),
            status: Some("ready".into()),
            depends_on,
            labels: pfm.labels.clone(),
            feature: pfm.feature.clone(),
            design: pfm.design.clone(),
            references: pfm.references.clone(),
            split_from: Some(pfm.id.clone()),
            ..Default::default()
        };
        let subset: Vec<String> =
            phase.criteria.iter().filter_map(|&c| c.checked_sub(1).and_then(|i| items.get(i)).cloned()).collect();
        let body = format!(
            "> Phase {k} of {n} of {}: {}\n\n{}",
            pfm.id,
            phase.scope,
            stories::with_acceptance_criteria(parent.body.trim_start_matches('\n'), &subset)
        );
        let path = dir.join(format!("{id}.md"));
        if path.exists() {
            return Err(format!("{} already exists", path.display()));
        }
        files.push((path, stories::render_story(&fm, &body)?));
    }
    // `set_story_status` is several writes; the snapshot restores the parent
    // if any fails. Read before any phase is written, so a parent that can't
    // be read leaves nothing behind.
    let snapshot = std::fs::read(parent_path).map_err(|e| format!("cannot read story: {e}"))?;
    let mut written: Vec<PathBuf> = Vec::new();
    let cleanup = |written: &[PathBuf]| {
        for p in written {
            let _ = std::fs::remove_file(p);
        }
    };
    for (path, content) in &files {
        if let Err(e) = write(path, content) {
            cleanup(&written);
            let _ = std::fs::remove_file(path); // a partial write may have left it
            return Err(format!("cannot write {}: {e}", path.display()));
        }
        written.push(path.clone());
    }
    if let Err(e) = set_status(parent_path, "split") {
        let _ = std::fs::write(parent_path, snapshot);
        cleanup(&written);
        return Err(e);
    }
    Ok(written)
}

/// A dependency on a split parent is replaced by all of its phases. `parents`
/// maps parent id to phase ids. Order is kept; duplicates are dropped.
pub fn expand_split_dependencies(loops: &mut [StoryLoop], parents: &HashMap<String, Vec<String>>) {
    for l in loops.iter_mut() {
        if !l.depends_on.iter().any(|d| parents.contains_key(d)) {
            continue;
        }
        let mut out: Vec<String> = Vec::new();
        for d in &l.depends_on {
            match parents.get(d) {
                Some(phases) => out.extend(phases.iter().cloned()),
                None => out.push(d.clone()),
            }
        }
        let mut seen = std::collections::HashSet::new();
        out.retain(|d| seen.insert(d.clone()));
        l.depends_on = out;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run_plan::{Split, SplitPhase};
    use crate::stories::{self, ParsedStory};
    use std::collections::HashMap;
    use std::fs;
    use std::path::{Path, PathBuf};

    const BODY: &str = "# Login\n\nIntro.\n\n## Acceptance Criteria\n<!-- Testable. -->\n- [ ] one\n- [x] two\n- three\n\n## Out of Scope\n- nothing\n";

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mezkaa_split_{tag}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn parent_file(dir: &Path, id: &str, deps: &str) -> ParsedStory {
        let f = dir.join(format!("{id}.md"));
        fs::write(
            &f,
            format!("---\nid: {id}\ntitle: Login\ncomponent: app\nfeature: Auth\nstatus: ready\ndepends_on: [{deps}]\nsource:\n  platform: trello\n  card_id: abc\n---\n\n{BODY}"),
        )
        .unwrap();
        stories::parse_story_file(&f).unwrap()
    }

    fn two_phases(id: &str) -> Split {
        Split {
            story: id.into(),
            phases: vec![
                SplitPhase { scope: "first half".into(), criteria: vec![1, 2], depends_on: vec![] },
                SplitPhase { scope: "second half".into(), criteria: vec![3], depends_on: vec!["S-9".into()] },
            ],
        }
    }

    #[test]
    fn criteria_round_trip_keeps_the_body() {
        let items = stories::acceptance_criteria(BODY);
        assert_eq!(items, vec!["one", "two", "three"]);
        assert_eq!(stories::with_acceptance_criteria(BODY, &items), BODY);
        let subset = stories::with_acceptance_criteria(BODY, &["three".to_string()]);
        assert_eq!(stories::acceptance_criteria(&subset), vec!["three"]);
        assert!(subset.contains("Intro.") && subset.contains("## Out of Scope\n- nothing\n"));
    }

    #[test]
    fn write_phases_partitions_criteria_and_chains_phases() {
        let dir = temp_dir("write");
        let parent = parent_file(&dir, "S-2", "S-1");
        let paths = write_phases(&parent, &two_phases("S-2")).unwrap();
        assert_eq!(paths, vec![dir.join("S-2-P1.md"), dir.join("S-2-P2.md")]);
        let p1 = stories::parse_story_file(&paths[0]).unwrap();
        let p2 = stories::parse_story_file(&paths[1]).unwrap();
        assert_eq!(p1.frontmatter.id, "S-2-P1");
        assert_eq!(p1.frontmatter.title, "Login (phase 1/2)");
        assert_eq!(p1.frontmatter.split_from.as_deref(), Some("S-2"));
        assert_eq!(p1.frontmatter.status.as_deref(), Some("ready"));
        assert_eq!(p1.frontmatter.feature.as_deref(), Some("Auth"));
        assert_eq!(p1.frontmatter.depends_on, vec!["S-1"]);
        assert_eq!(p2.frontmatter.depends_on, vec!["S-1", "S-2-P1", "S-9"]);
        assert_eq!(stories::acceptance_criteria(&p1.body), vec!["one", "two"]);
        assert_eq!(stories::acceptance_criteria(&p2.body), vec!["three"]);
        assert!(p1.body.trim_start().starts_with("> Phase 1 of 2 of S-2: first half"));
        assert!(p1.frontmatter.source.is_none() && p2.frontmatter.source.is_none());
        let reread = stories::parse_story_file(&dir.join("S-2.md")).unwrap();
        assert_eq!(reread.frontmatter.status.as_deref(), Some("split"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_split_leaves_the_parent_ready() {
        let dir = temp_dir("fail");
        let parent = parent_file(&dir, "S-2", "");
        let calls = std::cell::Cell::new(0);
        let write = |p: &Path, c: &str| -> std::io::Result<()> {
            calls.set(calls.get() + 1);
            if calls.get() == 2 {
                return Err(std::io::Error::other("disk full"));
            }
            fs::write(p, c)
        };
        let err = write_phases_with(&parent, &two_phases("S-2"), &write).unwrap_err();
        assert!(err.contains("disk full"), "{err}");
        assert!(!dir.join("S-2-P1.md").exists(), "written phase removed");
        assert!(!dir.join("S-2-P2.md").exists());
        let reread = stories::parse_story_file(&dir.join("S-2.md")).unwrap();
        assert_eq!(reread.frontmatter.status.as_deref(), Some("ready"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_status_write_restores_the_parent_byte_for_byte() {
        let dir = temp_dir("statusfail");
        let parent = parent_file(&dir, "S-2", "");
        let before = fs::read(dir.join("S-2.md")).unwrap();
        // Fails after the first of its writes landed, like set_story_status.
        let set_status = |p: &Path, _s: &str| -> Result<(), String> {
            stories::set_frontmatter_line(p, "status", Some("status: split"))?;
            Err("second write failed".into())
        };
        let err = write_phases_inner(&parent, &two_phases("S-2"), &|p, c| fs::write(p, c), &set_status).unwrap_err();
        assert!(err.contains("second write failed"));
        assert_eq!(fs::read(dir.join("S-2.md")).unwrap(), before);
        assert!(!dir.join("S-2-P1.md").exists() && !dir.join("S-2-P2.md").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn partial_write_leaves_no_file_and_only_ready_stories_split() {
        let dir = temp_dir("partial");
        let parent = parent_file(&dir, "S-2", "");
        let torn = |p: &Path, _c: &str| -> std::io::Result<()> {
            fs::write(p, "trunc")?;
            Err(std::io::Error::other("torn"))
        };
        assert!(write_phases_with(&parent, &two_phases("S-2"), &torn).is_err());
        assert!(!dir.join("S-2-P1.md").exists(), "truncated file removed");
        let mut done = parent_file(&dir, "S-4", "");
        done.frontmatter.status = Some("in_progress".into());
        assert!(write_phases(&done, &two_phases("S-4")).unwrap_err().contains("only a ready story"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unreadable_parent_writes_no_phase() {
        let dir = temp_dir("unreadable");
        let parent = parent_file(&dir, "S-1", "");
        // The parent can't be snapshotted (gone since it was parsed): nothing
        // may be written, since nothing could be restored.
        fs::remove_file(&parent.file).unwrap();
        let e = write_phases(&parent, &two_phases("S-1")).unwrap_err();
        assert!(e.contains("cannot read story"), "{e}");
        let left: Vec<_> = fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name()).collect();
        assert!(left.is_empty(), "no phase file is left behind: {left:?}");
    }

    #[test]
    fn dependents_of_a_split_parent_wait_for_every_phase() {
        let dir = temp_dir("board");
        let parent = parent_file(&dir, "S-2", "");
        fs::write(
            dir.join("S-3.md"),
            "---\nid: S-3\ntitle: After\ncomponent: app\nfeature: Auth\nstatus: ready\ndepends_on: [S-2]\n---\nbody\n",
        )
        .unwrap();
        write_phases(&parent, &two_phases("S-2")).unwrap();
        let all = stories::parse_stories(dir.display().to_string()).unwrap();
        let board = crate::build_group_board(&all, None).unwrap();
        assert!(board.iter().all(|l| l.id != "S-2"), "split parent is off the board");
        let s3 = board.iter().find(|l| l.id == "S-3").unwrap();
        assert_eq!(s3.depends_on, vec!["S-2-P1", "S-2-P2"]);
        assert!(board.iter().any(|l| l.id == "S-2-P1") && board.iter().any(|l| l.id == "S-2-P2"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn expand_replaces_a_split_parent_and_dedups() {
        let mut parsed = vec![];
        let dir = temp_dir("expand");
        parsed.push(parent_file(&dir, "S-3", "S-2, S-2-P1"));
        let mut loops = vec![crate::orchestrator::StoryLoop::from_parsed(&parsed[0], 0)];
        let mut m = HashMap::new();
        m.insert("S-2".to_string(), vec!["S-2-P1".to_string(), "S-2-P2".to_string()]);
        expand_split_dependencies(&mut loops, &m);
        assert_eq!(loops[0].depends_on, vec!["S-2-P1", "S-2-P2"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reapproval_keeps_a_split_parent_split() {
        let dir = temp_dir("reapprove");
        let parent = parent_file(&dir, "S-2", "");
        write_phases(&parent, &two_phases("S-2")).unwrap();
        let all = stories::parse_stories(dir.display().to_string()).unwrap();
        let parent = all.iter().find(|s| s.frontmatter.id == "S-2").unwrap();
        assert_eq!(parent.frontmatter.status.as_deref(), Some("split"));
        let a = [crate::features::Assignment { story_id: "S-2".into(), feature: Some("Auth".into()), included: true }];
        crate::features::apply_assignments(&all, &a).unwrap();
        let reread = stories::parse_story_file(&dir.join("S-2.md")).unwrap();
        assert_eq!(reread.frontmatter.status.as_deref(), Some("split"));
        let _ = fs::remove_dir_all(&dir);
    }
}
