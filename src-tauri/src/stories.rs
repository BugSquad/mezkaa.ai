//! Markdown StorySource: parse story files (YAML frontmatter + Markdown body)
//! into structured `ParsedStory` values for the Control Room.
//!
//! A "story" is any `.md` file beginning with a `---` frontmatter block, per
//! `docs/templates/story-template.md`. Files without frontmatter are ignored
//! (they aren't stories); files whose frontmatter fails to parse are returned
//! with `error` set, so problems surface in the UI instead of vanishing.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// Coerce a YAML scalar into a `String`. Story authors routinely write
/// `id: 42` or `title: 2024` unquoted; without this, serde refuses the
/// integer and a perfectly valid story becomes a parse-error card.
fn de_scalar_string<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde_yaml::Value;
    Ok(match Value::deserialize(deserializer)? {
        Value::String(s) => s,
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => String::new(),
        other => {
            return Err(serde::de::Error::custom(format!(
                "expected a scalar (string/number/bool), got {other:?}"
            )))
        }
    })
}

/// Accept `component: cmp` (scalar) or `component: [go, cmp]` (sequence), so a
/// story can target one or several component repos (Stage 2 multi-repo work).
fn de_string_or_seq<'de, D>(d: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde_yaml::Value;
    Ok(match Value::deserialize(d)? {
        Value::String(s) if !s.trim().is_empty() => vec![s],
        Value::String(_) | Value::Null => vec![],
        Value::Sequence(seq) => seq
            .into_iter()
            .filter_map(|v| match v {
                Value::String(s) => Some(s),
                _ => None,
            })
            .filter(|s| !s.trim().is_empty())
            .collect(),
        _ => vec![],
    })
}

#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Frame {
    pub name: String,
    #[serde(default)]
    pub node: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
}

#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Design {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub figma_file: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frames: Vec<Frame>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme_ref: Option<String>,
    /// Design links (any tool's web URL) the user attached to the ticket.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<DesignLink>,
}

/// One design link on a ticket: an `https://` URL and an optional short label.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct DesignLink {
    pub url: String,
    #[serde(default)]
    pub label: String,
}

pub const LINKS_MAX: usize = 20;
pub const LINK_URL_MAX: usize = 2000;
pub const LINK_LABEL_MAX: usize = 60;

#[derive(Serialize, Deserialize, Default)]
pub struct Qc {
    #[serde(default)]
    pub route: Option<String>,
    #[serde(default)]
    pub nav_flow: Option<String>,
    #[serde(default)]
    pub test_env: Option<String>,
    #[serde(default)]
    pub states_to_capture: Vec<String>,
    /// Milliseconds to wait after launch before screenshotting, so a splash /
    /// transition can settle and the target screen composes. Defaults when unset.
    #[serde(default)]
    pub capture_delay_ms: Option<u64>,
    /// When true, skip build/install/launch (and the settle wait) and screenshot
    /// whatever screen is already on the device. Use when the operator has the
    /// target screen open — avoids a reinstall force-stopping it and cold-starting
    /// back through the splash.
    #[serde(default)]
    pub skip_launch: Option<bool>,
}

#[derive(Serialize, Deserialize, Default, Clone)]
pub struct References {
    #[serde(default)]
    pub api: Vec<String>,
    #[serde(default)]
    pub db: Vec<String>,
    #[serde(default)]
    pub assets: Vec<String>,
    #[serde(default)]
    pub conventions: Vec<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct StorySource {
    #[serde(default)]
    pub platform: String,
    #[serde(default)]
    pub card_id: String,
    #[serde(default)]
    pub url: Option<String>,
}

/// Machine-readable frontmatter. Only `id` and `title` are required; everything
/// else is optional so partially-authored stories still load.
#[derive(Serialize, Deserialize, Default)]
pub struct Frontmatter {
    #[serde(default, deserialize_with = "de_scalar_string")]
    pub id: String,
    #[serde(default, deserialize_with = "de_scalar_string")]
    pub title: String,
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub story_type: Option<String>,
    #[serde(default, deserialize_with = "de_string_or_seq", skip_serializing_if = "Vec::is_empty")]
    pub component: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimate: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    /// Label → Trello colour name (e.g. `blue`), kept so stories can later be
    /// grouped into features and tinted by their card's label colours.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub label_colors: std::collections::BTreeMap<String, String>,
    /// The feature this story belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feature: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub design: Option<Design>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qc: Option<Qc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub references: Option<References>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deliverables: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<StorySource>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_reasons: Vec<String>,
    /// Why autopilot parked the story at `needs_human`; cleared on any other status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parked_reason: Option<String>,
    /// For a phase written by a split: the id of the parent story it came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split_from: Option<String>,
    /// The board column (the tracker's list id) the story was imported into.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<String>,
    /// The round of a feedback ticket (`feedback.rs`); a plan never splits one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feedback_round: Option<u32>,
    /// The roadmap feature (`f-<n>`) a roadmap ticket was approved from (`roadmap_approve`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roadmap_feature: Option<String>,
}

impl Frontmatter {
    /// Normalized list of target component repos, scalar or sequence alike.
    pub fn components(&self) -> Vec<String> {
        self.component.clone()
    }
}

#[derive(Serialize)]
pub struct ParsedStory {
    #[serde(flatten)]
    pub frontmatter: Frontmatter,
    pub body: String,
    pub file: String,
    /// `None` when the story parsed and passed basic validation.
    pub error: Option<String>,
}

/// Split a `---`-delimited frontmatter block from the Markdown body.
/// Returns `None` when there is no leading `---` block (i.e. not a story).
fn split_frontmatter(content: &str) -> Option<(String, String)> {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content); // strip BOM
    let mut lines = content.lines();
    // Tolerate incidental indentation/whitespace around the fence (`trim`, not
    // just `trim_end`) so a stray leading space doesn't classify a real story
    // as "not a story" and silently drop it.
    if lines.next()?.trim() != "---" {
        return None;
    }
    let mut fm = String::new();
    let mut body = String::new();
    let mut in_body = false;
    let mut closed = false;
    for line in lines {
        if !in_body && line.trim() == "---" {
            in_body = true;
            closed = true;
            continue;
        }
        if in_body {
            body.push_str(line);
            body.push('\n');
        } else {
            fm.push_str(line);
            fm.push('\n');
        }
    }
    if !closed {
        return None;
    }
    Some((fm, body.trim_start_matches('\n').trim_end().to_string()))
}

/// Build an error placeholder story keyed by the filename, so a problem file
/// shows up as a red card in the UI instead of silently vanishing.
fn error_story(path: &Path, file: String, body: String, error: String) -> ParsedStory {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "(unknown)".to_string());
    ParsedStory {
        frontmatter: Frontmatter {
            id: stem.clone(),
            title: stem,
            ..Default::default()
        },
        body,
        file,
        error: Some(error),
    }
}

fn parse_one(path: &Path) -> Option<ParsedStory> {
    let file = path.display().to_string();
    let content = match fs::read_to_string(path) {
        Ok(c) => c,
        // A `.md` that can't be read (non-UTF-8, permissions) is still a file the
        // user expected to load — surface it rather than dropping it on the floor.
        Err(e) => return Some(error_story(path, file, String::new(), format!("cannot read file: {e}"))),
    };
    let (fm_text, body) = split_frontmatter(&content)?; // not a story → skip

    match serde_yaml::from_str::<Frontmatter>(&fm_text) {
        Ok(fm) => {
            let error = if fm.id.trim().is_empty() {
                Some("missing required field: id".to_string())
            } else if fm.title.trim().is_empty() {
                Some("missing required field: title".to_string())
            } else {
                None
            };
            Some(ParsedStory {
                frontmatter: fm,
                body,
                file,
                error,
            })
        }
        // Frontmatter present but invalid — surface it with the filename as id.
        Err(e) => Some(error_story(path, file, body, format!("YAML error: {e}"))),
    }
}

/// Recursively collect `.md` files, skipping hidden and build/dependency dirs.
fn collect_md(dir: &Path, out: &mut Vec<PathBuf>, depth: usize) {
    if depth > 8 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if path.is_dir() {
            if name.starts_with('.')
                || matches!(name.as_str(), "node_modules" | "target" | "build" | "dist")
            {
                continue;
            }
            collect_md(&path, out, depth + 1);
        } else if path
            .extension()
            .and_then(|x| x.to_str())
            .map(|x| x.eq_ignore_ascii_case("md") || x.eq_ignore_ascii_case("markdown"))
            .unwrap_or(false)
        {
            out.push(path);
        }
    }
}

/// Parse every story (frontmatter-bearing `.md`) under `dir`, sorted by id.
#[tauri::command]
pub fn parse_stories(dir: String) -> Result<Vec<ParsedStory>, String> {
    // Trim whitespace/newlines — pasted paths often carry an invisible trailing
    // space or newline that makes the scan target a different/empty path.
    let dir = dir.trim().to_string();
    let root = Path::new(&dir);
    if !root.exists() {
        return Err(format!("path does not exist: {dir}"));
    }
    if !root.is_dir() {
        return Err(format!("not a directory: {dir}"));
    }
    // Surface an unreadable root instead of silently returning zero stories.
    fs::read_dir(root).map_err(|e| format!("cannot read directory {dir}: {e}"))?;

    let mut paths = Vec::new();
    collect_md(root, &mut paths, 0);
    paths.sort();

    let mut stories: Vec<ParsedStory> = paths.iter().filter_map(|p| parse_one(p)).collect();
    stories.sort_by(|a, b| crate::keys::cmp_ids(&a.frontmatter.id, &b.frontmatter.id));

    Ok(stories)
}

/// The full story-authoring template (frontmatter contract + body sections).
/// Embedded from an in-repo copy so scaffolding works in a standalone `mezkaa`
/// checkout — the canonical template lives at the workspace root, outside this
/// repo, so `include_str!` across that boundary would break a standalone build.
/// Keep `src-tauri/templates/story-template.md` in sync with
/// `docs/templates/story-template.md` at the workspace root.
pub(crate) const STORY_TEMPLATE: &str = include_str!("../templates/story-template.md");

/// Create a new story file `<dir>/<id>.md` from the authoring template. Creates
/// `dir` if needed, refuses to overwrite an existing file, and substitutes the
/// caller's id plus a non-empty placeholder title (the template ships with
/// `id: STORY-000` and `title: ""`, and `parse_one` rejects an empty title, so
/// a raw copy would render as a parse-error card until edited). Returns the path.
///
/// The id must be the project's form, `<key>-<n>` (`n` from 1, unpadded), and its number
/// must not be held by any id in `in_use` (the project's tickets and roadmap features,
/// `STORY-<n>` included), nor be at or below `retired` (the retired chat counter's value); otherwise nothing is written.
pub fn scaffold_story(dir: &str, id: &str, key: &str, in_use: &[String], retired: u32) -> Result<String, String> {
    let id = id.trim();
    if id.is_empty() {
        return Err("story id must not be empty".into());
    }
    let n = crate::keys::number_of(id, key)
        .filter(|&n| n >= 1 && crate::keys::format_id(key, n) == id)
        .ok_or_else(|| format!("\"{id}\" is not a key of this project: use {key}-<number>, such as {key}-12."))?;
    if n <= retired || in_use.iter().any(|u| crate::keys::number_of(u, key) == Some(n)) {
        return Err(format!("{id} is already used by a ticket or roadmap feature of this project."));
    }
    // Keep the filename filesystem-safe; the id itself stays intact in the body.
    let safe: String = id
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect();
    let root = Path::new(dir.trim());
    fs::create_dir_all(root).map_err(|e| format!("cannot create stories dir: {e}"))?;
    let file = root.join(format!("{safe}.md"));
    if file.exists() {
        return Err(format!("a story file already exists: {}", file.display()));
    }
    // Substitute the placeholder id and give a valid non-empty title so the new
    // story parses immediately. `replacen(.., 1)` targets only the frontmatter
    // occurrence, leaving example ids/quotes in the guiding comments untouched.
    let contents = STORY_TEMPLATE
        .replacen("STORY-000", id, 1)
        .replacen("title: \"\"", "title: \"New Story\"", 1)
        // A new ticket starts in Backlog; the template itself stays `ready`.
        .replacen("status: ready", "status: backlog", 1);
    fs::write(&file, contents).map_err(|e| format!("cannot write story: {e}"))?;
    Ok(file.to_string_lossy().to_string())
}

/// Rewrite the frontmatter `status:` line to `new_status`, preserving the body
/// and all other frontmatter. Inserts a `status:` line before the closing fence
/// if none exists. Operates on the canonical story file (what the Kanban reads).
#[allow(dead_code)]
pub fn set_story_status(path: &Path, new_status: &str) -> Result<(), String> {
    set_frontmatter_line(path, "status", Some(&format!("status: {new_status}")))?;
    // A park reason only describes a story that is still parked.
    if new_status != "needs_human" {
        set_frontmatter_line(path, "parked_reason", None)?;
    }
    Ok(())
}

/// Park a story for a human: `needs_human` status plus the reason, saved in the
/// story file so it survives an app restart and shows on the board.
pub fn set_story_parked(path: &Path, reason: &str) -> Result<(), String> {
    set_story_status(path, "needs_human")?;
    // A JSON string is a valid YAML double-quoted scalar: quotes, colons and
    // newlines in the reason can't break the frontmatter.
    let quoted = serde_json::to_string(reason).map_err(|e| e.to_string())?;
    set_frontmatter_line(path, "parked_reason", Some(&format!("parked_reason: {quoted}")))
}

/// Set one frontmatter line in place: replace the first `key:` line with `line`
/// (keeping its indentation), insert `line` before the closing fence when the
/// key is absent, or remove the key's line when `line` is `None`. The BOM, the
/// body, all other frontmatter and the trailing newline are preserved.
pub fn set_frontmatter_line(path: &Path, key: &str, line: Option<&str>) -> Result<(), String> {
    let content = fs::read_to_string(path).map_err(|e| format!("cannot read story: {e}"))?;
    let had_bom = content.starts_with('\u{feff}');
    let stripped = content.strip_prefix('\u{feff}').unwrap_or(&content);
    let mut lines: Vec<String> = stripped.lines().map(|l| l.to_string()).collect();
    if lines.first().map(|l| l.trim()) != Some("---") {
        return Err("story has no frontmatter".into());
    }
    // Index of the closing fence (first `---` after line 0).
    let close = lines
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, l)| l.trim() == "---")
        .map(|(i, _)| i)
        .ok_or("unterminated frontmatter")?;
    let prefix = format!("{key}:");
    let existing = (1..close).find(|&i| lines[i].trim_start().starts_with(&prefix));
    match (existing, line) {
        (Some(i), Some(new_line)) => {
            let indent_len = lines[i].len() - lines[i].trim_start().len();
            lines[i] = format!("{}{new_line}", &lines[i][..indent_len]);
        }
        (Some(i), None) => {
            lines.remove(i);
        }
        (None, Some(new_line)) => lines.insert(close, new_line.to_string()),
        (None, None) => {}
    }
    let mut out = lines.join("\n");
    if content.ends_with('\n') {
        out.push('\n');
    }
    if had_bom {
        out.insert(0, '\u{feff}');
    }
    fs::write(path, out).map_err(|e| format!("cannot write story: {e}"))
}

/// Ensure no two stories share an id (required for the project-wide Judge graph
/// and cross-component `depends_on`). Ignores error-cards (they key off filename).
#[allow(dead_code)]
pub fn validate_unique_ids(stories: &[ParsedStory]) -> Result<(), String> {
    use std::collections::HashMap;
    let mut seen: HashMap<&str, usize> = HashMap::new();
    for s in stories.iter().filter(|s| s.error.is_none()) {
        *seen.entry(s.frontmatter.id.as_str()).or_insert(0) += 1;
    }
    let dups: Vec<&str> = seen.iter().filter(|(_, n)| **n > 1).map(|(id, _)| *id).collect();
    if dups.is_empty() {
        Ok(())
    } else {
        Err(format!("duplicate story ids across the project: {}", dups.join(", ")))
    }
}

/// Does the story carry a design: a Figma file that is not blank, or at least
/// one frame? The one test the Start's warning, the run's MCP reach and the
/// card run share.
pub fn has_design(fm: &Frontmatter) -> bool {
    fm.design.as_ref().is_some_and(|d| {
        d.figma_file.as_deref().is_some_and(|f| !f.trim().is_empty())
            || !d.frames.is_empty()
            || !d.links.is_empty()
    })
}

fn is_line_break(c: char) -> bool {
    c.is_control() || c == '\u{2028}' || c == '\u{2029}'
}

/// The host of an `https://`-style URL (no userinfo, port or `www.`), lowercase.
fn url_host(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit('@').next().unwrap_or("");
    let host = authority.split(':').next().unwrap_or("").to_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host).to_string();
    if host.is_empty() { None } else { Some(host) }
}

/// Check one link and return it cleaned (trimmed URL, one-line label without
/// control characters), or a refusal in words.
pub fn check_design_link(l: &DesignLink) -> Result<DesignLink, String> {
    let url = l.url.trim();
    if url.chars().count() > LINK_URL_MAX {
        return Err(format!("A link can be at most {LINK_URL_MAX} characters."));
    }
    if url.chars().any(|c| c.is_whitespace() || is_line_break(c)) {
        return Err("A link can't hold spaces or line breaks.".into());
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return Err("A link must start with https://.".into());
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let valid_host = !authority.is_empty()
        && !authority.contains('@')
        && authority.split(':').next().is_some_and(|h| {
            !h.is_empty()
                && !h.starts_with('.')
                && h.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
        })
        && authority.split(':').skip(1).all(|p| p.chars().all(|c| c.is_ascii_digit()))
        && authority.matches(':').count() <= 1;
    if !valid_host {
        return Err("A link needs a web address after https://.".into());
    }
    if l.label.contains(['\n', '\r', '\u{2028}', '\u{2029}']) {
        return Err("A label must be one line.".into());
    }
    let label: String = l.label.chars().filter(|c| !is_line_break(*c)).collect();
    let label = label.trim().to_string();
    if label.chars().count() > LINK_LABEL_MAX {
        return Err(format!("A label can be at most {LINK_LABEL_MAX} characters."));
    }
    Ok(DesignLink { url: url.to_string(), label })
}

/// Check a ticket's links: each one, the count and duplicate URLs.
pub fn check_design_links(ls: &[DesignLink]) -> Result<Vec<DesignLink>, String> {
    if ls.len() > LINKS_MAX {
        return Err(format!("A ticket can have at most {LINKS_MAX} links."));
    }
    let mut out: Vec<DesignLink> = Vec::new();
    for l in ls {
        let c = check_design_link(l)?;
        if out.iter().any(|o| o.url == c.url) {
            return Err("The same link is listed twice.".into());
        }
        out.push(c);
    }
    Ok(out)
}

/// The design tool a link's host belongs to; "Design" when it is none we know.
pub fn design_tool(url: &str) -> &'static str {
    match url_host(url.trim()).as_deref() {
        Some("figma.com") => "Figma",
        Some("penpot.app") | Some("design.penpot.app") => "Penpot",
        Some("zeplin.io") | Some("app.zeplin.io") => "Zeplin",
        Some("sketch.com") => "Sketch",
        Some("framer.com") => "Framer",
        Some("stitch.withgoogle.com") => "Stitch",
        _ => "Design",
    }
}

fn indent_of(l: &str) -> usize {
    l.len() - l.trim_start().len()
}

fn is_content(l: &str) -> bool {
    let t = l.trim();
    !t.is_empty() && !t.starts_with('#')
}

/// The last indented content line of the block at line `d` (`d` when empty), searched below `limit`.
fn design_block_end(lines: &[String], d: usize, limit: usize) -> usize {
    let mut end = d;
    for (i, l) in lines.iter().enumerate().take(limit).skip(d + 1) {
        if is_content(l) && indent_of(l) > 0 {
            end = i;
        } else if is_content(l) {
            break;
        }
    }
    end
}

/// Rewrite only `design.links` in a story file's frontmatter text; every other
/// line, the body, the BOM and the trailing newline stay as they are. The file
/// is read back and the old text restored if the links do not read back equal.
pub fn set_design_links(path: &Path, links: &[DesignLink]) -> Result<(), String> {
    let links = check_design_links(links)?;
    let content = fs::read_to_string(path).map_err(|e| format!("cannot read story: {e}"))?;
    let had_bom = content.starts_with('\u{feff}');
    let stripped = content.strip_prefix('\u{feff}').unwrap_or(&content);
    let mut lines: Vec<String> = stripped.lines().map(|l| l.to_string()).collect();
    if lines.first().map(|l| l.trim()) != Some("---") {
        return Err("story has no frontmatter".into());
    }
    let close = (1..lines.len())
        .find(|&i| lines[i].trim() == "---")
        .ok_or("unterminated frontmatter")?;
    let design = (1..close).find(|&i| lines[i].starts_with("design:"));

    let block = |ind: &str| -> Vec<String> {
        if links.is_empty() {
            return Vec::new();
        }
        let q = |s: &str| serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into());
        let mut v = vec![format!("{ind}links:")];
        for l in &links {
            v.push(format!("{ind}  - url: {}", q(&l.url)));
            if !l.label.is_empty() {
                v.push(format!("{ind}    label: {}", q(&l.label)));
            }
        }
        v
    };

    match design {
        None => {
            if !links.is_empty() {
                let mut add = vec!["design:".to_string()];
                add.extend(block("  "));
                for (k, l) in add.into_iter().enumerate() {
                    lines.insert(close + k, l);
                }
            }
        }
        Some(d) => {
            let inline = lines[d]["design:".len()..].split('#').next().unwrap_or("").trim().to_string();
            if !inline.is_empty() && !matches!(inline.as_str(), "{}" | "null" | "~") {
                return Err("This ticket's design is written in a form Mezkaa will not rewrite.".into());
            }
            if !inline.is_empty() {
                lines[d] = "design:".into();
            }
            // The block: the indented lines after `design:`, up to the last content line.
            let end = design_block_end(&lines, d, close);
            let child = (d + 1..=end)
                .find(|&i| is_content(&lines[i]))
                .map(|i| indent_of(&lines[i]))
                .unwrap_or(2);
            let ind = " ".repeat(child);
            let found = (d + 1..=end).find(|&i| {
                indent_of(&lines[i]) == child && lines[i].trim_start().starts_with("links:")
            });
            let new = block(&ind);
            match found {
                Some(s) => {
                    let mut last = s;
                    for (i, l) in lines.iter().enumerate().take(end + 1).skip(s + 1) {
                        if is_content(l)
                            && (indent_of(l) > child
                                || (indent_of(l) == child && l.trim_start().starts_with("- ")))
                        {
                            last = i;
                        } else if is_content(l) {
                            break;
                        }
                    }
                    lines.splice(s..=last, new);
                }
                None => {
                    for (k, l) in new.into_iter().enumerate() {
                        lines.insert(d + 1 + k, l);
                    }
                }
            }
            // A design block left with nothing in it goes away with its links.
            if links.is_empty() {
                let end2 = design_block_end(&lines, d, lines.len());
                if found.is_some() && end2 == d {
                    lines.remove(d);
                }
            }
        }
    }
    let mut out = lines.join("\n");
    if content.ends_with('\n') {
        out.push('\n');
    }
    if had_bom {
        out.insert(0, '\u{feff}');
    }
    fs::write(path, &out).map_err(|e| format!("cannot write story: {e}"))?;
    let back = parse_story_file(path).ok().map(|s| s.frontmatter.design.map(|d| d.links).unwrap_or_default());
    if back.as_ref() != Some(&links) {
        let _ = fs::write(path, &content);
        return Err("The links could not be saved; the ticket is unchanged.".into());
    }
    Ok(())
}

/// Parse a single story file, returning an error for non-stories (no frontmatter)
/// or stories that fail validation (missing id/title, bad YAML).
pub fn parse_story_file(path: &Path) -> Result<ParsedStory, String> {
    match parse_one(path) {
        Some(s) if s.error.is_none() => Ok(s),
        Some(s) => Err(s.error.unwrap_or_else(|| "invalid story".into())),
        None => Err(format!("not a story (no frontmatter): {}", path.display())),
    }
}

/// Parse a story from an in-memory string (the engine's enhancement output),
/// mirroring `parse_one`'s validation. `file` is left empty. Errors if there is
/// no frontmatter, the YAML is invalid, or `id`/`title` are missing.
#[allow(dead_code)]
pub fn parse_story_str(content: &str) -> Result<ParsedStory, String> {
    let (fm_text, body) = split_frontmatter(content).ok_or("no frontmatter")?;
    let fm: Frontmatter =
        serde_yaml::from_str(&fm_text).map_err(|e| format!("YAML error: {e}"))?;
    if fm.id.trim().is_empty() {
        return Err("missing required field: id".into());
    }
    if fm.title.trim().is_empty() {
        return Err("missing required field: title".into());
    }
    Ok(ParsedStory { frontmatter: fm, body, file: String::new(), error: None })
}

/// Render a story back to `---`-fenced frontmatter + body. Used by the import
/// path to write a story whose code-owned fields (id/source/component/status)
/// have been re-asserted. `skip_serializing_if` keeps empty/None fields out.
#[allow(dead_code)]
pub fn render_story(fm: &Frontmatter, body: &str) -> Result<String, String> {
    let yaml = serde_yaml::to_string(fm).map_err(|e| format!("cannot render story: {e}"))?;
    Ok(format!("---\n{yaml}---\n\n{}\n", body.trim_end()))
}

/// Scan a body for the `## Acceptance Criteria` items. Returns, per item, the
/// index of its line (in `split_inclusive('\n')` order) and its text. Stops at
/// the next `#` heading; blank lines and HTML comments are skipped.
fn criteria_items(body: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut inside = false;
    let mut in_comment = false;
    for (idx, line) in body.split_inclusive('\n').enumerate() {
        let t = line.trim();
        if in_comment {
            if t.contains("-->") {
                in_comment = false;
            }
            continue;
        }
        if t.starts_with("<!--") {
            if !t.contains("-->") {
                in_comment = true;
            }
            continue;
        }
        if t.starts_with('#') {
            inside = t.trim_start_matches('#').trim().eq_ignore_ascii_case("acceptance criteria")
                && t.starts_with("##")
                && !t.starts_with("###");
            continue;
        }
        if !inside {
            continue;
        }
        if let Some(item) = t.strip_prefix('-').or_else(|| t.strip_prefix('*')) {
            let item = item.trim();
            let item = item
                .strip_prefix("[ ]")
                .or_else(|| item.strip_prefix("[x]"))
                .or_else(|| item.strip_prefix("[X]"))
                .unwrap_or(item)
                .trim();
            if !item.is_empty() {
                out.push((idx, item.to_string()));
            }
        }
    }
    out
}

/// The acceptance criteria of a story body: the `- [ ]` / `- [x]` / `-` items
/// under the `## Acceptance Criteria` heading, in order, without the bullet.
pub fn acceptance_criteria(body: &str) -> Vec<String> {
    criteria_items(body).into_iter().map(|(_, t)| t).collect()
}

/// Replace the items under `## Acceptance Criteria` with `items`, keeping the
/// rest of the body byte-for-byte. An item that already exists keeps its
/// original line; a new one is written as `- [ ] <item>`. The new items go
/// where the first old one stood. A body without criteria is returned as is.
pub fn with_acceptance_criteria(body: &str, items: &[String]) -> String {
    let found = criteria_items(body);
    let Some(&(first, _)) = found.first() else {
        return body.to_string();
    };
    let lines: Vec<&str> = body.split_inclusive('\n').collect();
    let mut out = String::with_capacity(body.len());
    for (idx, line) in lines.iter().enumerate() {
        if !found.iter().any(|(i, _)| *i == idx) {
            out.push_str(line);
            continue;
        }
        if idx != first {
            continue; // old items are dropped; the first one's slot holds the new list
        }
        let newline = line.ends_with('\n');
        for (n, item) in items.iter().enumerate() {
            match found.iter().find(|(_, t)| t == item) {
                Some((i, _)) => out.push_str(lines[*i].trim_end_matches('\n')),
                None => {
                    out.push_str("- [ ] ");
                    out.push_str(item);
                }
            }
            if newline || n + 1 < items.len() {
                out.push('\n');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acceptance_criteria_lists_items_under_the_heading_in_order() {
        let body = "# T\n\n## Acceptance Criteria\n<!-- Testable. -->\n- [ ] Given a, then b.\n- [x] Second\n- plain\n\n## Out of Scope\n- not this\n";
        assert_eq!(acceptance_criteria(body), vec!["Given a, then b.", "Second", "plain"]);
        assert!(acceptance_criteria("# T\nno criteria").is_empty());
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mezkaa_test_{tag}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parses_valid_story_and_skips_non_stories() {
        let dir = temp_dir("valid");
        fs::write(
            dir.join("a.md"),
            "---\nid: STORY-1\ntitle: Hello\ncomponent: app\nlabels: [x, y]\n---\n# Body\nhi\n",
        )
        .unwrap();
        // a plain markdown file with no frontmatter must be ignored
        fs::write(dir.join("README.md"), "# Just docs\nno frontmatter here\n").unwrap();

        let stories = parse_stories(dir.display().to_string()).unwrap();
        assert_eq!(stories.len(), 1, "only the frontmatter file is a story");
        let s = &stories[0];
        assert_eq!(s.frontmatter.id, "STORY-1");
        assert_eq!(s.frontmatter.title, "Hello");
        assert_eq!(s.frontmatter.labels, vec!["x", "y"]);
        assert!(s.error.is_none());
        assert!(s.body.contains("hi"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn flags_missing_required_fields() {
        let dir = temp_dir("invalid");
        fs::write(dir.join("b.md"), "---\nid: STORY-2\ntitle: \"\"\n---\nbody\n").unwrap();

        let stories = parse_stories(dir.display().to_string()).unwrap();
        assert_eq!(stories.len(), 1);
        assert_eq!(stories[0].error.as_deref(), Some("missing required field: title"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn coerces_unquoted_numeric_id_and_title() {
        let dir = temp_dir("numeric");
        fs::write(dir.join("c.md"), "---\nid: 42\ntitle: 2024\n---\nbody\n").unwrap();

        let stories = parse_stories(dir.display().to_string()).unwrap();
        assert_eq!(stories.len(), 1);
        assert!(stories[0].error.is_none(), "numeric scalars should coerce, not error");
        assert_eq!(stories[0].frontmatter.id, "42");
        assert_eq!(stories[0].frontmatter.title, "2024");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn collects_uppercase_and_markdown_extensions() {
        let dir = temp_dir("ext");
        fs::write(dir.join("d.MD"), "---\nid: UP\ntitle: Upper\n---\nx\n").unwrap();
        fs::write(dir.join("e.markdown"), "---\nid: MK\ntitle: Markdown\n---\nx\n").unwrap();

        let stories = parse_stories(dir.display().to_string()).unwrap();
        assert_eq!(stories.len(), 2, ".MD and .markdown must both be collected");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tolerates_indented_frontmatter_fence() {
        let dir = temp_dir("indented");
        fs::write(dir.join("f.md"), "  ---\nid: IND\ntitle: Indented\n  ---\nbody\n").unwrap();

        let stories = parse_stories(dir.display().to_string()).unwrap();
        assert_eq!(stories.len(), 1, "a leading-space fence is still a story");
        assert_eq!(stories[0].frontmatter.id, "IND");
        assert!(stories[0].error.is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_status_replaces_existing_and_preserves_body() {
        let dir = temp_dir("setstatus");
        let f = dir.join("s.md");
        fs::write(&f, "---\nid: S1\ntitle: Hi\nstatus: ready\n---\n# Body\nkeep me\n").unwrap();
        set_story_status(&f, "in_progress").unwrap();
        let out = fs::read_to_string(&f).unwrap();
        assert!(out.contains("status: in_progress"));
        assert!(!out.contains("status: ready"));
        assert!(out.contains("id: S1"));
        assert!(out.contains("keep me"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_status_inserts_when_missing() {
        let dir = temp_dir("setmissing");
        let f = dir.join("s.md");
        fs::write(&f, "---\nid: S2\ntitle: Hi\n---\nbody\n").unwrap();
        set_story_status(&f, "in_review").unwrap();
        let stories = parse_stories(dir.display().to_string()).unwrap();
        assert_eq!(stories[0].frontmatter.status.as_deref(), Some("in_review"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_status_errors_without_frontmatter() {
        let dir = temp_dir("setnofm");
        let f = dir.join("plain.md");
        fs::write(&f, "# just markdown\n").unwrap();
        assert!(set_story_status(&f, "done").is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_status_preserves_bom() {
        let dir = temp_dir("setbom");
        let f = dir.join("s.md");
        fs::write(&f, "\u{feff}---\nid: S1\ntitle: Hi\nstatus: ready\n---\nbody\n").unwrap();
        set_story_status(&f, "in_progress").unwrap();
        let out = fs::read_to_string(&f).unwrap();
        assert!(out.starts_with('\u{feff}'), "BOM preserved on rewrite");
        assert!(out.contains("status: in_progress"));
        assert!(out.contains("id: S1"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_story_file_ok_and_errs() {
        let dir = temp_dir("parsefile");
        let good = dir.join("g.md");
        fs::write(&good, "---\nid: G1\ntitle: Good\n---\nbody\n").unwrap();
        assert_eq!(parse_story_file(&good).unwrap().frontmatter.id, "G1");
        let bad = dir.join("b.md");
        fs::write(&bad, "# no frontmatter\n").unwrap();
        assert!(parse_story_file(&bad).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn component_accepts_scalar_or_list() {
        let dir = temp_dir("comp");
        std::fs::write(dir.join("a.md"), "---\nid: A\ntitle: T\ncomponent: cmp\n---\nx\n").unwrap();
        std::fs::write(dir.join("b.md"), "---\nid: B\ntitle: T\ncomponent: [go, cmp]\n---\nx\n").unwrap();
        let stories = parse_stories(dir.display().to_string()).unwrap();
        let a = stories.iter().find(|s| s.frontmatter.id == "A").unwrap();
        let b = stories.iter().find(|s| s.frontmatter.id == "B").unwrap();
        assert_eq!(a.frontmatter.components(), vec!["cmp"]);
        assert_eq!(b.frontmatter.components(), vec!["go", "cmp"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_source_provenance_block() {
        let dir = temp_dir("source");
        fs::write(
            dir.join("s.md"),
            "---\nid: STORY-7\ntitle: T\nstatus: ready\nsource:\n  platform: trello\n  card_id: abc123\n  url: https://trello.com/c/abc123\n---\nbody\n",
        )
        .unwrap();
        let stories = parse_stories(dir.display().to_string()).unwrap();
        let s = &stories[0];
        assert_eq!(s.error, None);
        let src = s.frontmatter.source.as_ref().expect("source present");
        assert_eq!(src.platform, "trello");
        assert_eq!(src.card_id, "abc123");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_unique_ids_flags_collisions() {
        let dir = temp_dir("uniq");
        std::fs::write(dir.join("a.md"), "---\nid: DUP\ntitle: A\n---\nx\n").unwrap();
        std::fs::write(dir.join("b.md"), "---\nid: DUP\ntitle: B\n---\nx\n").unwrap();
        std::fs::write(dir.join("c.md"), "---\nid: OK\ntitle: C\n---\nx\n").unwrap();
        let stories = parse_stories(dir.display().to_string()).unwrap();
        let err = validate_unique_ids(&stories).unwrap_err();
        assert!(err.contains("DUP"), "names the duplicate id");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_story_str_reads_blocked_reasons_and_rejects_missing_id() {
        let ok = parse_story_str(
            "---\nid: STORY-1\ntitle: T\nstatus: blocked\nblocked_reasons: [ui-story-missing-figma]\n---\nbody\n",
        )
        .unwrap();
        assert_eq!(ok.frontmatter.status.as_deref(), Some("blocked"));
        assert_eq!(ok.frontmatter.blocked_reasons, vec!["ui-story-missing-figma"]);
        assert!(parse_story_str("---\ntitle: no id\n---\nb\n").is_err());
        assert!(parse_story_str("no frontmatter here").is_err());
    }

    #[test]
    fn frontmatter_reads_feature_and_label_colors() {
        let s = parse_story_str("---\nid: S1\ntitle: T\nfeature: \"Destinations\"\nlabels: [destinations, \"color:green\"]\nlabel_colors:\n  destinations: blue\n  \"color:green\": green\n---\nbody\n").unwrap();
        assert_eq!(s.frontmatter.feature.as_deref(), Some("Destinations"));
        assert_eq!(s.frontmatter.label_colors.get("destinations").map(String::as_str), Some("blue"));
        assert_eq!(s.frontmatter.label_colors.get("color:green").map(String::as_str), Some("green"));
    }

    fn dl(url: &str, label: &str) -> DesignLink {
        DesignLink { url: url.into(), label: label.into() }
    }

    #[test]
    fn check_design_link_accepts_https_and_cleans_label() {
        let c = check_design_link(&dl("  https://www.figma.com/design/A?node-id=1-2 ", "Main\u{0007} list")).unwrap();
        assert_eq!(c.url, "https://www.figma.com/design/A?node-id=1-2");
        assert_eq!(c.label, "Main list");
    }

    #[test]
    fn check_design_link_refuses() {
        let long = format!("https://a.io/{}", "x".repeat(1988));
        assert_eq!(long.chars().count(), 2001);
        assert!(check_design_link(&dl(&long[..2000], "")).is_ok());
        for u in ["http://x.com", "https://", "https://a b.com", "ftp://x", long.as_str()] {
            assert!(check_design_link(&dl(u, "")).is_err(), "{u}");
        }
        assert!(check_design_link(&dl("https://x.io", &"l".repeat(61))).is_err());
        assert!(check_design_link(&dl("https://x.io", &"l".repeat(60))).is_ok());
        assert!(check_design_link(&dl("https://x.io", "a\n## Requirements")).is_err());
        assert!(check_design_link(&dl("https://x.io/a\u{2028}b", "")).is_err());
    }

    #[test]
    fn check_design_links_caps_and_dedupes() {
        let many: Vec<DesignLink> = (0..21).map(|i| dl(&format!("https://x.io/{i}"), "")).collect();
        assert!(check_design_links(&many).is_err());
        assert_eq!(check_design_links(&many[..20]).unwrap().len(), 20);
        assert!(check_design_links(&[dl("https://x.io", ""), dl("https://x.io", "b")]).is_err());
    }

    #[test]
    fn design_tool_names_hosts() {
        for (u, t) in [
            ("https://figma.com/x", "Figma"),
            ("https://WWW.Figma.com/x", "Figma"),
            ("https://penpot.app/x", "Penpot"),
            ("https://design.penpot.app/x", "Penpot"),
            ("https://zeplin.io/x", "Zeplin"),
            ("https://app.zeplin.io/x", "Zeplin"),
            ("https://sketch.com/x", "Sketch"),
            ("https://framer.com/x", "Framer"),
            ("https://stitch.withgoogle.com/x", "Stitch"),
            ("https://example.com", "Design"),
            ("https://evilfigma.com", "Design"),
            ("https://figma.com.evil.io/x", "Design"),
            ("https://figma.com@evil.io/x", "Design"),
        ] {
            assert_eq!(design_tool(u), t, "{u}");
        }
    }

    #[test]
    fn has_design_counts_links() {
        let p = parse_story_str("---\nid: A\ntitle: T\ndesign: {links: [{url: https://x.io}]}\n---\nb\n").unwrap();
        assert!(has_design(&p.frontmatter));
        let p = parse_story_str("---\nid: A\ntitle: T\ndesign: {}\n---\nb\n").unwrap();
        assert!(!has_design(&p.frontmatter));
    }

    #[test]
    fn set_design_links_keeps_every_other_byte() {
        let d = temp_dir("dlinks");
        let p = d.join("s.md");
        let orig = "\u{feff}---\nid: S1\ntitle: T\n# keep me\ndesign:\n  # inner note\n  figma_file: \"F\"\n  frames:\n    - name: A\n      node: n1\n    - name: B\n  theme_ref: t.json\nlabels: [a]\n---\n# Body\n\ntext\n";
        fs::write(&p, orig).unwrap();
        let ls = vec![dl("https://x.io/a", "One"), dl("https://y.io/b?c=\"d\"", "")];
        set_design_links(&p, &ls).unwrap();
        let t = fs::read_to_string(&p).unwrap();
        let back = parse_story_file(&p).unwrap().frontmatter.design.unwrap();
        assert_eq!(back.links, ls);
        assert_eq!(back.figma_file.as_deref(), Some("F"));
        assert_eq!(back.frames.len(), 2);
        let mut rest: Vec<&str> = t.lines().collect();
        rest.retain(|l| !l.contains("links:") && !l.contains("- url:") && !l.contains("label:"));
        assert_eq!(rest.join("\n") + "\n", orig);
        // Replace, then clear.
        set_design_links(&p, &ls[..1]).unwrap();
        assert_eq!(parse_story_file(&p).unwrap().frontmatter.design.unwrap().links, ls[..1]);
        set_design_links(&p, &[]).unwrap();
        assert_eq!(fs::read_to_string(&p).unwrap(), orig);
    }

    #[test]
    fn set_design_links_between_other_design_keys_and_hostile_label() {
        let d = temp_dir("dlinks2");
        let p = d.join("s.md");
        let orig = "---\nid: S1\ntitle: T\ndesign:\n  figma_file: F\n  links:\n    - url: https://old.io\n  theme_ref: t\n---\nbody";
        fs::write(&p, orig).unwrap();
        set_design_links(&p, &[dl("https://new.io", "he said \"hi\": ok # x")]).unwrap();
        let t = fs::read_to_string(&p).unwrap();
        assert!(!t.ends_with('\n') && t.contains("theme_ref: t\n---\nbody"));
        assert!(!t.contains("old.io"));
        let l = parse_story_file(&p).unwrap().frontmatter.design.unwrap();
        assert_eq!(l.links[0].label, "he said \"hi\": ok # x");
        assert_eq!(l.theme_ref.as_deref(), Some("t"));
    }

    #[test]
    fn set_design_links_on_a_story_with_no_design_block() {
        let d = temp_dir("dlinks3");
        let p = d.join("s.md");
        let orig = "---\nid: S1\ntitle: T\n---\nbody\n";
        fs::write(&p, orig).unwrap();
        set_design_links(&p, &[]).unwrap();
        assert_eq!(fs::read_to_string(&p).unwrap(), orig);
        set_design_links(&p, &[dl("https://x.io", "")]).unwrap();
        assert_eq!(fs::read_to_string(&p).unwrap(), "---\nid: S1\ntitle: T\ndesign:\n  links:\n    - url: \"https://x.io\"\n---\nbody\n");
        set_design_links(&p, &[]).unwrap();
        assert_eq!(fs::read_to_string(&p).unwrap(), orig);
    }

    #[test]
    fn set_design_links_refuses_bad_links_and_leaves_the_file() {
        let d = temp_dir("dlinks4");
        let p = d.join("s.md");
        let orig = "---\nid: S1\ntitle: T\ndesign: {figma_file: F}\n---\nbody\n";
        fs::write(&p, orig).unwrap();
        assert!(set_design_links(&p, &[dl("http://x.io", "")]).is_err());
        assert!(set_design_links(&p, &[dl("https://x.io", "")]).is_err()); // flow form is not rewritten
        assert_eq!(fs::read_to_string(&p).unwrap(), orig);
    }

    #[test]
    fn set_frontmatter_line_inserts_replaces_and_removes() {
        let d = temp_dir("fmline");
        let p = d.join("s.md");
        std::fs::write(&p, "---\nid: S1\ntitle: T\n---\nbody\n").unwrap();
        set_frontmatter_line(&p, "feature", Some("feature: \"Trips\"")).unwrap();
        assert!(std::fs::read_to_string(&p).unwrap().contains("feature: \"Trips\"\n---\nbody\n"));
        set_frontmatter_line(&p, "feature", Some("feature: \"Stations\"")).unwrap();
        let t = std::fs::read_to_string(&p).unwrap();
        assert!(t.contains("feature: \"Stations\"") && !t.contains("Trips"));
        set_frontmatter_line(&p, "feature", None).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "---\nid: S1\ntitle: T\n---\nbody\n");
    }

    #[test]
    fn set_story_status_keeps_feedback_round() {
        let d = temp_dir("fbround");
        let p = d.join("s.md");
        std::fs::write(&p, "---\nid: S1\ntitle: T\nstatus: ready\nfeedback_round: 3\n---\nbody\n").unwrap();
        assert_eq!(parse_story_file(&p).unwrap().frontmatter.feedback_round, Some(3));
        set_story_status(&p, "in_review").unwrap();
        set_story_parked(&p, "why").unwrap();
        set_story_status(&p, "ready").unwrap();
        let s = parse_story_file(&p).unwrap();
        assert_eq!(s.frontmatter.feedback_round, Some(3));
        assert_eq!(s.frontmatter.status.as_deref(), Some("ready"));
        // Other stories carry none, and none is written for them.
        let plain = render_story(&Frontmatter { id: "A".into(), title: "T".into(), ..Default::default() }, "b").unwrap();
        assert!(!plain.contains("feedback_round"));
        assert_eq!(StoryLoopProbe::round("---\nid: X\ntitle: T\n---\nb\n"), None);
        assert_eq!(StoryLoopProbe::round("---\nid: X\ntitle: T\nfeedback_round: 2\n---\nb\n"), Some(2));
    }

    #[test]
    fn set_story_status_keeps_roadmap_feature() {
        let d = temp_dir("rmfeature");
        let p = d.join("s.md");
        std::fs::write(&p, "---\nid: S1\ntitle: T\nstatus: ready\nroadmap_feature: f-4\n---\nbody\n").unwrap();
        assert_eq!(parse_story_file(&p).unwrap().frontmatter.roadmap_feature.as_deref(), Some("f-4"));
        set_story_status(&p, "in_review").unwrap();
        set_story_parked(&p, "why").unwrap();
        set_story_status(&p, "ready").unwrap();
        let s = parse_story_file(&p).unwrap();
        assert_eq!(s.frontmatter.roadmap_feature.as_deref(), Some("f-4"));
        assert_eq!(s.frontmatter.status.as_deref(), Some("ready"));
    }

    #[test]
    fn render_story_keeps_roadmap_feature() {
        let fm = Frontmatter { id: "A".into(), title: "T".into(), roadmap_feature: Some("f-2".into()), ..Default::default() };
        let text = render_story(&fm, "b").unwrap();
        assert!(text.contains("roadmap_feature: f-2"));
        assert_eq!(parse_story_str(&text).unwrap().frontmatter.roadmap_feature.as_deref(), Some("f-2"));
        let plain = render_story(&Frontmatter { id: "A".into(), title: "T".into(), ..Default::default() }, "b").unwrap();
        assert!(!plain.contains("roadmap_feature"));
    }

    /// `StoryLoop::from_parsed` on a text.
    struct StoryLoopProbe;
    impl StoryLoopProbe {
        fn round(text: &str) -> Option<u32> {
            crate::orchestrator::StoryLoop::from_parsed(&parse_story_str(text).unwrap(), 0).feedback_round
        }
    }

    #[test]
    fn parked_reason_is_saved_and_cleared_when_the_story_moves_on() {
        let d = temp_dir("parked");
        let p = d.join("s.md");
        std::fs::write(&p, "---\nid: S1\ntitle: T\nstatus: in_progress\n---\nbody\n").unwrap();
        let reason = "review/checks still failing: \"x\" after 6 rounds\nsee log";
        set_story_parked(&p, reason).unwrap();
        let s = parse_story_file(&p).unwrap();
        assert_eq!(s.frontmatter.status.as_deref(), Some("needs_human"));
        assert_eq!(s.frontmatter.parked_reason.as_deref(), Some(reason), "quotes and newlines survive");
        set_story_status(&p, "ready").unwrap();
        let s = parse_story_file(&p).unwrap();
        assert_eq!(s.frontmatter.parked_reason, None);
        assert_eq!(s.body.trim(), "body");
    }

    #[test]
    fn render_story_round_trips_and_omits_empty_fields() {
        let mut fm = Frontmatter::default();
        fm.id = "STORY-9".into();
        fm.title = "Hello".into();
        fm.status = Some("ready".into());
        let out = render_story(&fm, "the body").unwrap();
        assert!(out.starts_with("---\n"));
        assert!(out.contains("id: STORY-9"));
        assert!(out.contains("the body"));
        assert!(!out.contains("null"), "None fields must be skipped, not emitted as null");
        assert!(!out.contains("platform"), "absent optional must not appear");
        let back = parse_story_str(&out).unwrap();
        assert_eq!(back.frontmatter.id, "STORY-9");
        assert_eq!(back.frontmatter.title, "Hello");
    }

    #[test]
    fn column_line_round_trips() {
        let with = parse_story_str("---\nid: S-1\ntitle: T\ncolumn: \"60c2\"\n---\n\nbody\n").unwrap();
        assert_eq!(with.frontmatter.column.as_deref(), Some("60c2"));
        let out = render_story(&with.frontmatter, "body").unwrap();
        assert!(out.contains("column: '60c2'") || out.contains("column: \"60c2\"") || out.contains("column: 60c2"), "{out}");
        assert_eq!(parse_story_str(&out).unwrap().frontmatter.column.as_deref(), Some("60c2"));

        let without = parse_story_str("---\nid: S-2\ntitle: T\n---\n\nbody\n").unwrap();
        assert_eq!(without.frontmatter.column, None);
        assert!(!render_story(&without.frontmatter, "body").unwrap().contains("column:"));
    }
}

#[cfg(test)]
mod scaffold_tests {
    use super::*;

    fn tmp(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("mezkaa_story_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn scaffold_creates_file_with_id_and_returns_path() {
        let dir = tmp("create");
        let out = scaffold_story(&dir.to_string_lossy(), "TIDE-7", "TIDE", &[], 0).unwrap();
        assert!(out.ends_with("TIDE-7.md"), "path was {out}");
        let body = std::fs::read_to_string(&out).unwrap();
        assert!(body.contains("id: TIDE-7"));
        assert!(body.contains("status: backlog"));
        assert!(body.starts_with("---"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scaffold_starts_a_new_story_in_backlog() {
        let dir = tmp("backlog");
        let out = scaffold_story(&dir.to_string_lossy(), "TIDE-3", "TIDE", &[], 0).unwrap();
        let parsed = parse_story_file(Path::new(&out)).unwrap();
        assert_eq!(parsed.frontmatter.status.as_deref(), Some("backlog"));
        assert_eq!(parsed.frontmatter.id, "TIDE-3");
        assert_eq!(parsed.frontmatter.title, "New Story");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scaffold_rejects_blank_id() {
        let dir = tmp("blank");
        assert!(scaffold_story(&dir.to_string_lossy(), "   ", "TIDE", &[], 0).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scaffold_refuses_to_overwrite_existing() {
        let dir = tmp("dup");
        let d = dir.to_string_lossy().to_string();
        scaffold_story(&d, "TIDE-1", "TIDE", &[], 0).unwrap();
        let err = scaffold_story(&d, "TIDE-1", "TIDE", &[], 0).unwrap_err();
        assert!(err.contains("already exists"), "err was {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scaffold_refuses_taken_or_foreign_id() {
        let dir = tmp("taken_foreign");
        let d = dir.to_string_lossy().to_string();
        let used = vec!["TIDE-3".to_string(), "STORY-5".to_string(), "TIDE-7-P1".to_string(), "f-9".to_string()];
        let foreign = |id: &str| format!("\"{id}\" is not a key of this project: use TIDE-<number>, such as TIDE-12.");
        for id in ["STORY-8", "BUG-8", "TIDE-08", "tide-8", "TIDE-0", "TIDE-", "TIDE-8-P1", "TIDE8"] {
            assert_eq!(scaffold_story(&d, id, "TIDE", &used, 0), Err(foreign(id)), "{id}");
        }
        for id in ["TIDE-3", "TIDE-5"] {
            assert_eq!(
                scaffold_story(&d, id, "TIDE", &used, 0),
                Err(format!("{id} is already used by a ticket or roadmap feature of this project.")),
                "{id}"
            );
        }
        assert!(!dir.exists(), "a refusal writes nothing");
        // A phase's number is its parent's, not its own; a feature id of the old form holds none.
        assert!(scaffold_story(&d, "TIDE-9", "TIDE", &used, 0).unwrap().ends_with("TIDE-9.md"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scaffold_refuses_a_number_the_retired_chat_counter_used() {
        let dir = tmp("retired");
        let d = dir.to_string_lossy().to_string();
        for id in ["TIDE-1", "TIDE-4"] {
            assert_eq!(
                scaffold_story(&d, id, "TIDE", &[], 4),
                Err(format!("{id} is already used by a ticket or roadmap feature of this project.")),
                "{id}"
            );
        }
        assert!(!dir.exists(), "a refusal writes nothing");
        assert!(scaffold_story(&d, "TIDE-5", "TIDE", &[], 4).unwrap().ends_with("TIDE-5.md"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tickets_sort_numerically() {
        let dir = tmp("sort_numeric");
        std::fs::create_dir_all(&dir).unwrap();
        for id in ["TIDE-10", "TIDE-2-P1", "TIDE-9", "TIDE-2"] {
            std::fs::write(dir.join(format!("{id}.md")), format!("---\nid: {id}\ntitle: T\n---\nbody\n")).unwrap();
        }
        let ids: Vec<String> = parse_stories(dir.to_string_lossy().to_string()).unwrap().into_iter().map(|s| s.frontmatter.id).collect();
        assert_eq!(ids, ["TIDE-2", "TIDE-2-P1", "TIDE-9", "TIDE-10"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Regression: a freshly-scaffolded story must parse as a valid card, not a
    // parse-error (the starter's `title` must be non-empty, since parse_one
    // rejects an empty title as a missing required field).
    #[test]
    fn scaffolded_story_parses_without_error() {
        let dir = tmp("parse");
        let d = dir.to_string_lossy().to_string();
        scaffold_story(&d, "TIDE-42", "TIDE", &[], 0).unwrap();
        let stories = parse_stories(d).unwrap();
        assert_eq!(stories.len(), 1);
        assert!(
            stories[0].error.is_none(),
            "scaffolded story should be valid, got: {:?}",
            stories[0].error
        );
        assert!(!stories[0].frontmatter.title.trim().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
