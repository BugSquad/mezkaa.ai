//! AI intake: turn a raw imported card into a template-conforming, AI-ready
//! story. This module holds the pure pieces (link extraction, red-flag rules,
//! prompt assembly) plus the engine-runner-driven enhancement, all unit-tested
//! with a mock runner. Wiring into the import command lives in `trello.rs`.

use std::path::Path;

use crate::engine::EngineRunner;
use crate::stories::{self, Frontmatter, ParsedStory};
use crate::trello::{TrelloAttachment, TrelloCard};

/// URLs pulled from a card, split into Figma vs everything else.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct IntakeLinks {
    pub figma: Vec<String>,
    pub other: Vec<String>,
}

fn is_figma(url: &str) -> bool {
    url.contains("figma.com")
}

/// Extract every URL from the description text and the attachment list, then
/// classify each as Figma or other. Dedups while preserving first-seen order.
pub fn extract_links(desc: &str, attachments: &[TrelloAttachment]) -> IntakeLinks {
    let mut seen = std::collections::HashSet::new();
    let mut links = IntakeLinks::default();
    let mut push = |url: &str| {
        let u = url.trim().trim_end_matches(['.', ',', ')', ']']).to_string();
        if u.is_empty() || !seen.insert(u.clone()) {
            return;
        }
        if is_figma(&u) {
            links.figma.push(u);
        } else {
            links.other.push(u);
        }
    };
    // URLs embedded in the description text.
    for tok in desc.split_whitespace() {
        if tok.starts_with("http://") || tok.starts_with("https://") {
            push(tok);
        }
    }
    // Attachment URLs (where Figma links usually live).
    for a in attachments {
        if a.url.starts_with("http://") || a.url.starts_with("https://") {
            push(&a.url);
        }
    }
    links
}

/// Does the body's `## Requirements` section contain any real content? Scans
/// from the `## Requirements` heading to the next `## ` heading, strips HTML
/// comments and list/number markers, and checks whether anything remains.
fn requirements_empty(body: &str) -> bool {
    let mut in_section = false;
    for line in body.lines() {
        let t = line.trim();
        if t.starts_with("## ") {
            if in_section {
                break; // reached the next section
            }
            in_section = t[3..].trim().eq_ignore_ascii_case("Requirements");
            continue;
        }
        if !in_section {
            continue;
        }
        // Strip an HTML comment line and leading list/number markers.
        if t.is_empty() || t.starts_with("<!--") {
            continue;
        }
        let stripped = t
            .trim_start_matches(|c: char| c.is_ascii_digit() || c == '.' || c == '-' || c == '*' || c == ' ');
        if !stripped.trim().is_empty() {
            return false; // found real content
        }
    }
    true
}

/// The deterministic critical-gap checks, run in code on the produced story.
/// Returns the `blocked_reasons` slugs (empty ⇒ not blocked).
pub fn red_flags(fm: &Frontmatter, body: &str) -> Vec<String> {
    let mut out = Vec::new();

    let is_ui = fm.story_type.as_deref() == Some("ui");
    let has_figma = fm.design.as_ref().is_some_and(|d| {
        d.figma_file.as_deref().is_some_and(|s| !s.trim().is_empty())
            || d.frames.iter().any(|f| f.node.as_deref().is_some_and(|n| !n.trim().is_empty()))
    }) || stories::has_design(fm);
    if is_ui && !has_figma {
        out.push("ui-story-missing-figma".to_string());
    }
    if requirements_empty(body) {
        out.push("no-requirement".to_string());
    }
    out
}

const STORY_TEMPLATE: &str = include_str!("../templates/story-template.md");

/// The verbatim rule sheet handed to the engine (the anti-fabrication guardrail).
const RULE_SHEET: &str = "\
Rewrite the ticket below into ONE Mezkaa story that matches the template exactly.
RULES — follow strictly:
- Clarify and restructure ONLY what the ticket supports. Make implicit requirements
  explicit (e.g. spell out Loading/Empty/Error/Success states for a list screen), but
  NEVER invent new scope or features.
- NO plans, NO implementation details, NO technology choices — requirements and behavior only.
- Where an essential piece is missing or ambiguous, DO NOT guess — insert an inline
  `⚠️ Needs clarification: …` note.
- Propose Given/When/Then acceptance criteria from the requirements; if none can be
  derived, say so with a `⚠️` note rather than fabricating.
- Put every Figma URL listed under FIGMA LINKS into `design.figma_file` / `design.frames`.
  Put other links into `references` or Context. Do NOT add links that were not provided.
- Output ONLY the story markdown: a `---` YAML frontmatter block, then the body. No prose
  before or after, no code fences.";

/// Build the enhancement prompt: rule sheet + template + the raw card content.
pub fn build_intake_prompt(card: &TrelloCard, links: &IntakeLinks, component: &str) -> String {
    let checklists: String = card
        .checklists
        .iter()
        .flat_map(|c| c.check_items.iter())
        .map(|i| format!("- [{}] {}\n", if i.state == "complete" { "x" } else { " " }, i.name))
        .collect();
    let labels = card.labels.iter().map(|l| l.name.as_str()).collect::<Vec<_>>().join(", ");
    format!(
        "{RULE_SHEET}\n\n\
         TARGET COMPONENT: {component}\n\
         FIGMA LINKS:\n{figma}\n\
         OTHER LINKS:\n{other}\n\n\
         === TICKET ===\n\
         Title: {title}\n\
         Labels: {labels}\n\
         Description:\n{desc}\n\
         Checklist items:\n{checklists}\n\
         === END TICKET ===\n\n\
         === TEMPLATE (match this structure) ===\n{template}\n=== END TEMPLATE ===\n",
        figma = if links.figma.is_empty() { "(none)".into() } else { links.figma.join("\n") },
        other = if links.other.is_empty() { "(none)".into() } else { links.other.join("\n") },
        title = card.name,
        desc = card.desc,
        template = STORY_TEMPLATE,
    )
}

/// Outcome of enhancing one card.
pub enum EnhanceOutcome {
    /// The engine returned a story that parsed cleanly.
    Enhanced(ParsedStory),
    /// The engine failed / timed out / returned unparseable output. Carries the
    /// `blocked_reasons` slug the caller should attach.
    Fallback(String),
}

/// Strip a leading/trailing markdown code fence if the engine wrapped its output.
fn strip_code_fence(s: &str) -> String {
    let t = s.trim();
    if let Some(rest) = t.strip_prefix("```") {
        // drop the ```lang line and a trailing ```
        let after_lang = rest.splitn(2, '\n').nth(1).unwrap_or("");
        return after_lang.trim_end().trim_end_matches("```").trim_end().to_string();
    }
    t.to_string()
}

/// Run one card through the engine, retrying once, and validate the output.
/// `on_spawn` receives the engine child's kill handle right after spawn so a
/// supervisor (the import loop) can force-cancel a running enhancement.
#[allow(clippy::too_many_arguments)]
pub fn enhance_card(
    runner: &dyn EngineRunner,
    engine: &str,
    model: &str,
    cwd: &Path,
    card: &TrelloCard,
    links: &IntakeLinks,
    component: &str,
    on_spawn: &mut dyn FnMut(crate::engine::KillHandle),
) -> EnhanceOutcome {
    let prompt = build_intake_prompt(card, links, component);
    let mut sink = |_: &str| {};
    for _ in 0..2 {
        // inject_brief = false: enhancement must not prepend the component brief.
        let raw = match runner.run(engine, model, cwd, &prompt, false, &mut sink, on_spawn) {
            Ok(s) => s,
            Err(_) => continue,
        };
        if let Ok(story) = stories::parse_story_str(&strip_code_fence(&raw)) {
            return EnhanceOutcome::Enhanced(story);
        }
    }
    EnhanceOutcome::Fallback("enhancement-failed".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stories::{Design, Frame, Frontmatter};

    fn att(url: &str) -> TrelloAttachment {
        TrelloAttachment { url: url.into(), name: "a".into() }
    }

    #[test]
    fn extracts_and_classifies_from_desc_and_attachments() {
        let desc = "See https://figma.com/file/abc and docs https://example.com/spec.";
        let atts = [att("https://www.figma.com/file/def"), att("https://jira.example/BR-1")];
        let links = extract_links(desc, &atts);
        assert_eq!(links.figma, vec!["https://figma.com/file/abc", "https://www.figma.com/file/def"]);
        assert_eq!(links.other, vec!["https://example.com/spec", "https://jira.example/BR-1"]);
    }

    #[test]
    fn dedups_repeated_urls() {
        let links = extract_links("https://figma.com/x https://figma.com/x", &[]);
        assert_eq!(links.figma.len(), 1);
    }

    fn fm_ui() -> Frontmatter {
        let mut f = Frontmatter::default();
        f.id = "STORY-1".into();
        f.title = "T".into();
        f.story_type = Some("ui".into());
        f
    }

    const REQ_BODY: &str = "## Requirements\n1. Show a list of items.\n";

    #[test]
    fn ui_without_figma_is_blocked() {
        let flags = red_flags(&fm_ui(), REQ_BODY);
        assert!(flags.contains(&"ui-story-missing-figma".to_string()));
    }

    #[test]
    fn ui_with_figma_is_not_flagged_for_figma() {
        let mut f = fm_ui();
        f.design = Some(Design {
            figma_file: Some("https://figma.com/file/x".into()),
            frames: vec![Frame { name: "L".into(), node: None, state: None }],
            theme_ref: None,
            links: vec![],
        });
        let flags = red_flags(&f, REQ_BODY);
        assert!(!flags.contains(&"ui-story-missing-figma".to_string()));
    }

    #[test]
    fn red_flags_counts_a_link_as_design() {
        let mut f = fm_ui();
        f.design = Some(Design {
            links: vec![crate::stories::DesignLink { url: "https://x.io".into(), label: String::new() }],
            ..Default::default()
        });
        assert!(!red_flags(&f, REQ_BODY).contains(&"ui-story-missing-figma".to_string()));
    }

    #[test]
    fn empty_requirements_is_blocked() {
        let mut f = fm_ui();
        f.story_type = Some("feature".into()); // not ui, so only the requirement rule applies
        let flags = red_flags(&f, "## Requirements\n<!-- none -->\n\n## Context\nhi\n");
        assert_eq!(flags, vec!["no-requirement"]);
    }

    use std::cell::Cell;

    struct MockRunner {
        out: Result<String, String>,
        calls: Cell<u32>,
    }
    impl crate::engine::EngineRunner for MockRunner {
        fn run(
            &self,
            _engine: &str,
            _model: &str,
            _cwd: &std::path::Path,
            _prompt: &str,
            _inject_brief: bool,
            _on_line: &mut dyn FnMut(&str),
            _on_spawn: &mut dyn FnMut(crate::engine::KillHandle),
        ) -> Result<String, String> {
            self.calls.set(self.calls.get() + 1);
            self.out.clone()
        }
    }

    fn a_card() -> crate::trello::TrelloCard {
        crate::trello::TrelloCard { name: "Build list".into(), desc: "show items".into(), ..Default::default() }
    }

    #[test]
    fn prompt_contains_rules_card_and_component() {
        let p = build_intake_prompt(&a_card(), &IntakeLinks::default(), "lumen-cmp");
        assert!(p.contains("NEVER invent new scope"));
        assert!(p.contains("Build list"));
        assert!(p.contains("lumen-cmp"));
        assert!(p.contains("=== TEMPLATE"));
    }

    #[test]
    fn valid_engine_output_is_enhanced() {
        let runner = MockRunner {
            out: Ok("---\nid: X\ntitle: T\ntype: feature\n---\n## Requirements\n1. do it\n".into()),
            calls: Cell::new(0),
        };
        match enhance_card(&runner, "claude", "", std::path::Path::new("/tmp"), &a_card(), &IntakeLinks::default(), "cmp", &mut |_| {}) {
            EnhanceOutcome::Enhanced(s) => assert_eq!(s.frontmatter.title, "T"),
            EnhanceOutcome::Fallback(_) => panic!("expected Enhanced"),
        }
    }

    #[test]
    fn garbage_output_falls_back_after_retry() {
        let runner = MockRunner { out: Ok("not a story".into()), calls: Cell::new(0) };
        match enhance_card(&runner, "claude", "", std::path::Path::new("/tmp"), &a_card(), &IntakeLinks::default(), "cmp", &mut |_| {}) {
            EnhanceOutcome::Fallback(r) => assert_eq!(r, "enhancement-failed"),
            EnhanceOutcome::Enhanced(_) => panic!("expected Fallback"),
        }
        assert_eq!(runner.calls.get(), 2, "should retry once before giving up");
    }

    #[test]
    fn strips_code_fence_wrapper() {
        let runner = MockRunner {
            out: Ok("```markdown\n---\nid: X\ntitle: T\n---\nbody\n```".into()),
            calls: Cell::new(0),
        };
        assert!(matches!(
            enhance_card(&runner, "claude", "", std::path::Path::new("/tmp"), &a_card(), &IntakeLinks::default(), "cmp", &mut |_| {}),
            EnhanceOutcome::Enhanced(_)
        ));
    }

    struct SpawningRunner;
    impl crate::engine::EngineRunner for SpawningRunner {
        fn run(
            &self,
            _engine: &str,
            _model: &str,
            _cwd: &std::path::Path,
            _prompt: &str,
            _inject_brief: bool,
            _on_line: &mut dyn FnMut(&str),
            on_spawn: &mut dyn FnMut(crate::engine::KillHandle),
        ) -> Result<String, String> {
            // Hand back a dummy (child-less) kill handle, as a real spawn would.
            on_spawn(std::sync::Arc::new(std::sync::Mutex::new(None)));
            Ok("---\nid: X\ntitle: T\n---\nbody\n".into())
        }
    }

    #[test]
    fn enhance_card_forwards_on_spawn_handle() {
        let runner = SpawningRunner;
        let seen = std::cell::Cell::new(0u32);
        let mut on_spawn = |_h: crate::engine::KillHandle| seen.set(seen.get() + 1);
        let out = enhance_card(
            &runner, "claude", "", std::path::Path::new("/tmp"),
            &a_card(), &IntakeLinks::default(), "cmp", &mut on_spawn,
        );
        assert!(matches!(out, EnhanceOutcome::Enhanced(_)));
        assert_eq!(seen.get(), 1, "enhance_card must forward the spawn handle to its caller");
    }
}
