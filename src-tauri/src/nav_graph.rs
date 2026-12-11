//! Per-component navigation graph: which screens have a verified path (a flow)
//! to reach them, persisted at `<component_root>/.mezkaa/nav/graph.json`. This
//! module is pure model + resolution; the builder that fills it and the QC path
//! that reads it live elsewhere.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ScreenStatus {
    /// A verified flow reaches this screen.
    Ready,
    /// The builder could not reach it (unreachable, destructive gate, missing
    /// credentials). Carries the reason for the operator; QC parks such a story
    /// Unavailable rather than screenshotting the wrong screen.
    NeedsAttention { reason: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScreenNode {
    /// Component-root-relative flow file, e.g. `qc/flows/notifications.yaml`.
    pub flow_path: String,
    /// Distinctive on-screen marker that confirms arrival (the flow's terminal
    /// assertion).
    pub signature: String,
    /// Nearest cached ancestor this screen was reached through, if any.
    #[serde(default)]
    pub parent: Option<String>,
    pub status: ScreenStatus,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NavGraph {
    #[serde(default)]
    pub screens: BTreeMap<String, ScreenNode>,
}

pub fn graph_path(component_root: &Path) -> PathBuf {
    component_root.join(".mezkaa").join("nav").join("graph.json")
}

pub fn load(component_root: &Path) -> NavGraph {
    std::fs::read_to_string(graph_path(component_root))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save(component_root: &Path, graph: &NavGraph) -> Result<(), String> {
    let path = graph_path(component_root);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("create nav dir: {e}"))?;
    }
    let json = serde_json::to_string_pretty(graph).map_err(|e| format!("serialize nav graph: {e}"))?;
    std::fs::write(&path, json).map_err(|e| format!("write nav graph: {e}"))
}

/// A stable key for a screen, derived from a story's `design.frames[].name`.
/// Lowercased; every run of non-alphanumeric characters becomes a single `-`;
/// leading/trailing `-` trimmed. "Notifications / List" -> "notifications-list".
pub fn screen_key(frame_name: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in frame_name.trim().to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

/// The screens Init should pre-warm: the key of every `design.frames[]` entry
/// that carries a non-empty `node` URL (i.e. is actually QC-able), across all
/// design-bearing stories, deduped, in first-seen order. Screens no story
/// targets are intentionally omitted — they are built on demand later.
pub fn story_target_screens(stories: &[crate::stories::ParsedStory]) -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    for story in stories {
        let Some(design) = story.frontmatter.design.as_ref() else { continue };
        for frame in &design.frames {
            let has_node = frame.node.as_deref().map(str::trim).is_some_and(|n| !n.is_empty());
            if !has_node {
                continue;
            }
            let key = screen_key(&frame.name);
            if !key.is_empty() && !keys.contains(&key) {
                keys.push(key);
            }
        }
    }
    keys
}

/// The flow that reaches this story's screen, or `None` if there isn't one yet.
/// An explicit `qc.nav_flow` override always wins. Otherwise the graph's entry
/// for the story's first node-bearing frame is used — but only when it is
/// `Ready`; a `NeedsAttention` entry (or no entry) returns `None`, so QC never
/// screenshots the wrong screen on the strength of an unverified path.
pub fn resolve_flow(graph: &NavGraph, story: &crate::stories::ParsedStory) -> Option<String> {
    if let Some(flow) = story
        .frontmatter
        .qc
        .as_ref()
        .and_then(|q| q.nav_flow.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(flow.to_string());
    }
    let design = story.frontmatter.design.as_ref()?;
    let frame = design
        .frames
        .iter()
        .find(|f| f.node.as_deref().map(str::trim).is_some_and(|n| !n.is_empty()))?;
    match graph.screens.get(&screen_key(&frame.name)) {
        Some(ScreenNode { flow_path, status: ScreenStatus::Ready, .. }) => Some(flow_path.clone()),
        _ => None,
    }
}

/// Load the component's graph and resolve this story's flow. The single entry
/// point the QC path uses to turn a story into a nav flow.
pub fn effective_nav_flow(component_root: &Path, story: &crate::stories::ParsedStory) -> Option<String> {
    resolve_flow(&load(component_root), story)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mezkaa_navgraph_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn ready(flow: &str, sig: &str) -> ScreenNode {
        ScreenNode { flow_path: flow.into(), signature: sig.into(), parent: None, status: ScreenStatus::Ready }
    }

    #[test]
    fn graph_path_is_under_mezkaa_nav() {
        assert_eq!(
            graph_path(Path::new("/repo/cmp")),
            Path::new("/repo/cmp/.mezkaa/nav/graph.json")
        );
    }

    #[test]
    fn load_returns_empty_graph_when_file_is_absent() {
        let root = tmp("absent");
        assert_eq!(load(&root), NavGraph::default());
        assert!(load(&root).screens.is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn save_then_load_round_trips_the_graph() {
        let root = tmp("round");
        let mut g = NavGraph::default();
        g.screens.insert("notifications-list".into(), ready("qc/flows/notifications.yaml", "Notifications"));
        g.screens.insert(
            "destination-details".into(),
            ScreenNode {
                flow_path: "qc/flows/destination-details.yaml".into(),
                signature: "Overview".into(),
                parent: Some("destinations".into()),
                status: ScreenStatus::NeedsAttention { reason: "no seeded destination".into() },
            },
        );
        save(&root, &g).unwrap();
        assert!(graph_path(&root).is_file(), "graph.json was written");
        assert_eq!(load(&root), g, "load reproduces exactly what was saved");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn screen_key_normalizes_names() {
        assert_eq!(screen_key("Notifications / List"), "notifications-list");
        assert_eq!(screen_key("  Home  "), "home");
        assert_eq!(screen_key("A//B"), "a-b");
        assert_eq!(screen_key("Destination Details"), "destination-details");
    }

    fn story_md(dir: &Path, body: &str) -> crate::stories::ParsedStory {
        std::fs::create_dir_all(dir).unwrap();
        let f = dir.join(format!("s{}.md", body.len()));
        std::fs::write(&f, body).unwrap();
        crate::stories::parse_story_file(&f).unwrap()
    }

    // A story whose first node-bearing frame is "Notifications / List", with an
    // optional explicit qc.nav_flow override.
    fn framed_story(dir: &Path, nav_flow: &str) -> crate::stories::ParsedStory {
        let qc = if nav_flow.is_empty() { String::new() } else { format!("qc:\n  nav_flow: {nav_flow}\n") };
        let body = format!(
            "---\nid: S\ntitle: T\ncomponent: cmp\n\
design:\n  figma_file: https://f/x\n  frames:\n    - name: Notifications / List\n      node: https://f/x?node-id=1-8716\n\
{qc}---\nbody\n"
        );
        story_md(dir, &body)
    }

    #[test]
    fn resolve_flow_prefers_an_explicit_override() {
        let dir = tmp("resolve_override");
        let story = framed_story(&dir.join("s"), "qc/flows/custom.yaml");
        let mut g = NavGraph::default();
        g.screens.insert("notifications-list".into(), ready("qc/flows/graph.yaml", "Notifications"));
        assert_eq!(resolve_flow(&g, &story), Some("qc/flows/custom.yaml".into()),
            "an explicit qc.nav_flow wins over the graph");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_flow_uses_a_ready_graph_entry_when_there_is_no_override() {
        let dir = tmp("resolve_ready");
        let story = framed_story(&dir.join("s"), "");
        let mut g = NavGraph::default();
        g.screens.insert("notifications-list".into(), ready("qc/flows/notifications.yaml", "Notifications"));
        assert_eq!(resolve_flow(&g, &story), Some("qc/flows/notifications.yaml".into()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_flow_is_none_for_needs_attention_or_missing_entry() {
        let dir = tmp("resolve_none");
        let story = framed_story(&dir.join("s"), "");
        // NeedsAttention -> None (QC will park it Unavailable, not screenshot wrong screen).
        let mut g = NavGraph::default();
        g.screens.insert(
            "notifications-list".into(),
            ScreenNode { flow_path: "qc/flows/notifications.yaml".into(), signature: "N".into(),
                parent: None, status: ScreenStatus::NeedsAttention { reason: "unreachable".into() } },
        );
        assert_eq!(resolve_flow(&g, &story), None, "NeedsAttention does not resolve to a flow");
        // Empty graph -> None.
        assert_eq!(resolve_flow(&NavGraph::default(), &story), None, "no entry -> None");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn effective_nav_flow_loads_the_graph_from_disk_and_resolves() {
        let root = tmp("effective");
        let story = framed_story(&root.join("s"), "");
        let mut g = NavGraph::default();
        g.screens.insert("notifications-list".into(), ready("qc/flows/notifications.yaml", "Notifications"));
        save(&root, &g).unwrap();
        assert_eq!(effective_nav_flow(&root, &story), Some("qc/flows/notifications.yaml".into()));
        // With no graph on disk, resolves to None (empty graph loaded).
        let bare = tmp("effective_bare");
        let story2 = framed_story(&bare.join("s"), "");
        assert_eq!(effective_nav_flow(&bare, &story2), None);
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&bare);
    }

    #[test]
    fn resolve_flow_falls_through_an_empty_nav_flow_override_to_the_graph() {
        let dir = tmp("resolve_empty_override");
        // Story with EXPLICIT qc.nav_flow: '' (empty override, not missing).
        // When a story has an empty override, it must be trimmed and treated as unset,
        // falling through to the graph's Ready entry (STORY-35 regression).
        let body = "---\nid: S\ntitle: T\ncomponent: cmp\n\
design:\n  figma_file: https://f/x\n  frames:\n    - name: Notifications / List\n      node: https://f/x?node-id=1-8716\n\
qc:\n  nav_flow: ''\n\
---\nbody\n";
        let story = story_md(&dir.join("s"), body);
        let mut g = NavGraph::default();
        g.screens.insert("notifications-list".into(), ready("qc/flows/notifications.yaml", "Notifications"));
        assert_eq!(resolve_flow(&g, &story), Some("qc/flows/notifications.yaml".into()),
            "empty qc.nav_flow override should be trimmed and fall through to the graph");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn story_target_screens_collects_framed_screens_deduped_and_skips_design_less() {
        let dir = tmp("worklist");
        // Has a design frame with a node → contributes "notifications-list".
        let a = story_md(&dir.join("a"), "---\nid: A\ntitle: T\ncomponent: cmp\n\
design:\n  figma_file: https://f/x\n  frames:\n    - name: Notifications / List\n      node: https://f/x?node-id=1-8716\n\
---\nbody\n");
        // Second story, SAME frame name → must dedupe to one key.
        let b = story_md(&dir.join("b"), "---\nid: B\ntitle: T\ncomponent: cmp\n\
design:\n  figma_file: https://f/x\n  frames:\n    - name: Notifications / List\n      node: https://f/x?node-id=1-8716\n\
---\nbody\n");
        // A frame with NO node → not QC-able → excluded.
        let c = story_md(&dir.join("c"), "---\nid: C\ntitle: T\ncomponent: cmp\n\
design:\n  figma_file: https://f/x\n  frames:\n    - name: No Node Screen\n\
---\nbody\n");
        // No design block at all → excluded.
        let d = story_md(&dir.join("d"), "---\nid: D\ntitle: T\ncomponent: cmp\n---\nbody\n");

        let keys = story_target_screens(&[a, b, c, d]);
        assert_eq!(keys, vec!["notifications-list".to_string()],
            "only framed-with-node screens, deduped: {keys:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
