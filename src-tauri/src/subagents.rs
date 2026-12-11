//! Discovery of the user's Claude subagent definitions (`~/.claude/agents/*.md`),
//! so the Orchestrator can assign a story to one. Read-only: nothing here runs
//! an agent.
//!
//! A project's own `.claude/agents/*.md` is never offered. A Claude worker loads
//! only the user's settings sources (`--setting-sources user`, `engine::agent_argv`,
//! I2), and under it a project agent does not load: `--agent <project agent>`
//! exits 1 with "not found" (probed on claude 2.1.341,
//! `.superpowers/sdd/2026-12-10-open-issues-fixes/cli-facts-setting-sources-scope.md`).
//!
//! Only `name` and `description` are read from the YAML frontmatter. The
//! definition's own `model:` applies when it runs (spec §4), and Mezkaa never
//! picks a model. Codex has no subagent concept, so every result is `claude`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Subagent {
    pub name: String,
    pub description: String,
    pub engine: String,
    /// The definition file it came from.
    pub source: String,
}

#[derive(serde::Deserialize)]
struct Header {
    name: Option<String>,
    description: Option<String>,
}

/// Parse one definition file; `None` when it lacks a `name` or `description`.
fn parse(path: &Path) -> Option<Subagent> {
    let text = std::fs::read_to_string(path).ok()?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let mut lines = text.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    let mut fm = String::new();
    let mut closed = false;
    for l in lines {
        if l.trim() == "---" {
            closed = true;
            break;
        }
        fm.push_str(l);
        fm.push('\n');
    }
    if !closed {
        return None;
    }
    let h: Header = serde_yaml::from_str(&fm).ok()?;
    let name = h.name?.trim().to_string();
    let description = h.description?.trim().to_string();
    if name.is_empty() || description.is_empty() {
        return None;
    }
    Some(Subagent { name, description, engine: "claude".into(), source: path.to_string_lossy().into_owned() })
}

fn read_dir(dir: &Path, into: &mut BTreeMap<String, Subagent>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<PathBuf> =
        rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "md")).collect();
    files.sort();
    for f in files {
        if let Some(s) = parse(&f) {
            into.insert(s.name.clone(), s);
        }
    }
}

/// The user's subagents (`<home>/.claude/agents/*.md`), sorted by name. No
/// project's agents: a worker could not run one (module doc).
pub fn discover(home: &Path) -> Vec<Subagent> {
    let mut by_name = BTreeMap::new();
    read_dir(&home.join(".claude").join("agents"), &mut by_name);
    by_name.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, file: &str, text: &str) {
        let d = dir.join(".claude").join("agents");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join(file), text).unwrap();
    }

    /// I2, fix round 1: a Claude worker loads only the user's settings sources
    /// (`--setting-sources user`), under which a project's `.claude/agents/*.md` does not
    /// load and `--agent <project agent>` exits 1 ("not found"; probed on claude 2.1.341,
    /// `cli-facts-setting-sources-scope.md`). So only the user's agents are offered: a
    /// project agent, even one sharing a user agent's name, is never on the list.
    #[test]
    fn discover_offers_only_user_agents_never_a_projects() {
        let base = std::env::temp_dir().join(format!("mezkaa_test_subagents_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (home, root) = (base.join("home"), base.join("root"));
        write(&home, "a.md", "---\nname: a\ndescription: user a\nmodel: opus\n---\nbody");
        write(&home, "z.md", "---\nname: z\ndescription: user z\n---\nbody");
        write(&home, "noname.md", "---\ndescription: no name\n---\nbody");
        write(&home, "plain.md", "no frontmatter");
        write(&root, "a.md", "---\nname: a\ndescription: project a\n---\nbody");
        write(&root, "only-project.md", "---\nname: only-project\ndescription: project only\n---\nbody");
        let got = discover(&home);
        let names: Vec<_> = got.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["a", "z"], "the project's own agents are not offered");
        assert_eq!(got[0].description, "user a", "a project agent never takes a user agent's place");
        assert_eq!(got[0].engine, "claude");
        assert!(got.iter().all(|s| s.source.contains("home")), "{got:?}");
        let _ = std::fs::remove_dir_all(&base);
    }
}
