//! MEZKAA.md generation: the prompts for each pipeline stage, the file path,
//! and the Mezkaa-managed footer. Orchestration lives in `generate_brief`
//! (Task 7). Prompts are engine-agnostic.

use crate::engine::EngineRunner;
use crate::roles::ResolvedPipeline;
use serde::Serialize;
use std::path::{Path, PathBuf};

/// Path to a component's generated brief: `<root>/.mezkaa/MEZKAA.md`.
pub fn brief_path(root: &Path) -> PathBuf {
    root.join(".mezkaa").join("MEZKAA.md")
}

/// A progress event emitted per stage, streamed to the Activity feed.
#[derive(Serialize, Debug, Clone)]
pub struct BriefEvent {
    pub path: String,
    pub stage: String,   // "primary" | "secondary" | "judge"
    pub status: String,  // "started" | "finished"
    pub engine: String,
    pub model: String,
    pub message: String,
}

/// Run the single-pass pipeline: Primary drafts → Secondary revises → Judge
/// merges. The brief is written to `<root>/.mezkaa/MEZKAA.md` ONLY on full
/// success (a mid-pipeline failure leaves any existing file untouched). The
/// generation stages never inject the brief (they author it). Returns the
/// final written content (judge output + footer).
pub fn generate_brief<R: EngineRunner>(
    runner: &R,
    resolved: &ResolvedPipeline,
    root: &Path,
    footer: &str,
    mut emit: impl FnMut(BriefEvent),
) -> Result<String, String> {
    let path_str = root.display().to_string();
    let stage = |b: &crate::roles::RoleBinding, name: &str, prompt: &str, run_emit: &mut dyn FnMut(BriefEvent)| -> Result<String, String> {
        run_emit(BriefEvent {
            path: path_str.clone(), stage: name.into(), status: "started".into(),
            engine: b.engine.clone(), model: b.model.clone(), message: format!("{name} running"),
        });
        let out = {
            // Stream each progress line the engine emits as a `log` event so a
            // long-running stage shows live output instead of going silent.
            let mut on_line = |line: &str| {
                run_emit(BriefEvent {
                    path: path_str.clone(), stage: name.into(), status: "log".into(),
                    engine: b.engine.clone(), model: b.model.clone(), message: line.to_string(),
                });
            };
            runner.run(&b.engine, &b.model, root, prompt, false, &mut on_line, &mut |_| {})?
        };
        run_emit(BriefEvent {
            path: path_str.clone(), stage: name.into(), status: "finished".into(),
            engine: b.engine.clone(), model: b.model.clone(), message: format!("{name} done"),
        });
        Ok(out)
    };

    let draft_a = stage(&resolved.primary, "primary", PRIMARY_PROMPT, &mut emit)?;
    let draft_b = stage(&resolved.secondary, "secondary", &secondary_prompt(&draft_a), &mut emit)?;
    let merged = stage(&resolved.judge, "judge", &judge_prompt(&draft_a, &draft_b), &mut emit)?;

    let final_doc = format!("{}\n\n{}", merged.trim(), footer);
    let dir = root.join(".mezkaa");
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    std::fs::write(brief_path(root), &final_doc).map_err(|e| format!("cannot write MEZKAA.md: {e}"))?;
    Ok(final_doc)
}

/// Prompt for the Primary (author) stage. Runs with cwd = component root, so it
/// can explore the repo and read docs with its own tools.
pub const PRIMARY_PROMPT: &str = "\
You are analyzing a software component to produce MEZKAA.md — a concise, durable \
project brief that an AI engineer loads before doing any work in this repository. \
Explore the repository and read its README and any files under docs/. \
Produce a Markdown document with exactly these sections, as H2 headings, in order: \
Header, Tech stack & platform, Build / run / test commands, Architecture overview, \
Where the UI lives, Conventions & patterns to follow, Gotchas / pitfalls, Key references. \
Cite real commands taken from the actual manifests (package.json, Cargo.toml, go.mod, etc.). \
Invent nothing — if something is unknown, say so. Output only the Markdown document.";

/// Prompt for the Secondary (reviewer) stage: a full revision of the draft.
pub fn secondary_prompt(draft_a: &str) -> String {
    format!(
        "Below is a draft MEZKAA.md authored by another engine for this repository. \
Verify it against the actual code, correct inaccuracies, fill gaps, and tighten it. \
Return a COMPLETE revised MEZKAA.md (not a diff or commentary). Output only the Markdown document.\n\n\
--- DRAFT ---\n{draft_a}"
    )
}

/// Prompt for the Judge (merge) stage: reconcile the two full documents.
pub fn judge_prompt(a: &str, b: &str) -> String {
    format!(
        "Two versions of MEZKAA.md for the same repository follow, [A] and [B]. \
Produce the single best final version: reconcile conflicts favoring accuracy, keep the \
union of correct and useful content, and stay concise. Return ONLY the final Markdown document.\n\n\
--- [A] ---\n{a}\n\n--- [B] ---\n{b}"
    )
}

/// The Mezkaa-managed footer appended to every generated brief: which engines/
/// models produced it, when, and how to refresh. Deterministic (not engine output).
pub fn managed_footer(p: &ResolvedPipeline, generated_at: &str) -> String {
    let line = |b: &crate::roles::RoleBinding| {
        if b.model.is_empty() { b.engine.clone() } else { format!("{} ({})", b.engine, b.model) }
    };
    let mut s = format!(
        "---\n\n_Generated by Mezkaa on {generated_at} — Primary: {}, Secondary: {}, Judge: {}. \
Regenerate to refresh._",
        line(&p.primary),
        line(&p.secondary),
        line(&p.judge),
    );
    if !p.substitutions.is_empty() {
        let subs: Vec<String> = p
            .substitutions
            .iter()
            .map(|x| format!("{}: {}→{}", x.role, x.from, x.to))
            .collect();
        s.push_str(&format!(" Substitutions: {}.", subs.join(", ")));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roles::{ResolvedPipeline, RoleBinding};

    fn resolved() -> ResolvedPipeline {
        ResolvedPipeline {
            primary: RoleBinding { engine: "codex".into(), model: String::new() },
            secondary: RoleBinding { engine: "claude".into(), model: "opus".into() },
            judge: RoleBinding { engine: "agy".into(), model: String::new() },
            substitutions: vec![],
        }
    }

    #[test]
    fn brief_path_is_under_dot_mezkaa() {
        let p = brief_path(Path::new("/x/repo"));
        assert!(p.ends_with(".mezkaa/MEZKAA.md"));
    }

    #[test]
    fn primary_prompt_names_all_sections() {
        assert!(PRIMARY_PROMPT.contains("Where the UI lives"));
        assert!(PRIMARY_PROMPT.contains("Gotchas"));
    }

    #[test]
    fn secondary_prompt_embeds_the_draft() {
        let s = secondary_prompt("DRAFT_MARKER");
        assert!(s.contains("DRAFT_MARKER"));
        assert!(s.contains("COMPLETE revised"));
    }

    #[test]
    fn judge_prompt_embeds_both_versions() {
        let s = judge_prompt("AAA", "BBB");
        assert!(s.contains("AAA") && s.contains("BBB"));
    }

    #[test]
    fn footer_lists_bindings_and_model() {
        let f = managed_footer(&resolved(), "2026-07-03 10:00:00");
        assert!(f.contains("Primary: codex"));
        assert!(f.contains("Secondary: claude (opus)"));
        assert!(f.contains("2026-07-03 10:00:00"));
    }

    #[test]
    fn footer_notes_substitutions_when_present() {
        let mut r = resolved();
        r.substitutions.push(crate::roles::Substitution {
            role: "primary".into(), from: "codex".into(), to: "claude".into(),
        });
        assert!(managed_footer(&r, "t").contains("primary: codex→claude"));
    }

    use crate::engine::EngineRunner;
    use std::cell::RefCell;

    struct MockRunner {
        outputs: Vec<Result<String, String>>,
        calls: RefCell<Vec<(String, String)>>, // (engine, prompt)
        idx: RefCell<usize>,
    }
    impl EngineRunner for MockRunner {
        fn run(&self, engine: &str, _model: &str, _cwd: &Path, prompt: &str, inject: bool, _on_line: &mut dyn FnMut(&str), _on_spawn: &mut dyn FnMut(crate::engine::KillHandle)) -> Result<String, String> {
            assert!(!inject, "generation stages must not inject the brief");
            self.calls.borrow_mut().push((engine.to_string(), prompt.to_string()));
            let i = *self.idx.borrow();
            *self.idx.borrow_mut() += 1;
            self.outputs[i].clone()
        }
    }

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mezkaa_brief_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn runs_three_stages_in_order_and_writes_file() {
        let root = tmp("ok");
        let runner = MockRunner {
            outputs: vec![Ok("A".into()), Ok("B".into()), Ok("FINAL".into())],
            calls: RefCell::new(vec![]), idx: RefCell::new(0),
        };
        let mut events = vec![];
        let out = generate_brief(&runner, &resolved(), &root, "FOOTER", |e| events.push(e)).unwrap();

        let calls = runner.calls.borrow();
        assert_eq!(calls[0].0, "codex");   // primary
        assert_eq!(calls[1].0, "claude");  // secondary
        assert_eq!(calls[2].0, "agy");  // judge
        assert!(calls[1].1.contains("A"), "secondary sees draft A");
        assert!(calls[2].1.contains("A") && calls[2].1.contains("B"), "judge sees A and B");

        assert!(out.contains("FINAL") && out.contains("FOOTER"));
        assert_eq!(std::fs::read_to_string(brief_path(&root)).unwrap(), out);
        assert_eq!(events.len(), 6, "started+finished per 3 stages");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn failure_midway_leaves_prior_brief_untouched() {
        let root = tmp("fail");
        std::fs::create_dir_all(root.join(".mezkaa")).unwrap();
        std::fs::write(brief_path(&root), "OLD BRIEF").unwrap();
        let runner = MockRunner {
            outputs: vec![Ok("A".into()), Err("secondary boom".into())],
            calls: RefCell::new(vec![]), idx: RefCell::new(0),
        };
        let mut events = vec![];
        let res = generate_brief(&runner, &resolved(), &root, "FOOTER", |e| events.push(e));
        assert!(res.is_err());
        assert_eq!(std::fs::read_to_string(brief_path(&root)).unwrap(), "OLD BRIEF");
        let _ = std::fs::remove_dir_all(&root);
    }
}
