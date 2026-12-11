//! Creating a project from a held idea brief (spec §7.3): the folder checks,
//! made before anything is written, then the folder, the repository, its one
//! first commit, `origin`, the config and the idea files, and the store's
//! side (the project registered, the chat moved, idea mode ended, one note).
//! Only Mezkaa's code writes here, only in the folder the user picked. The
//! one network call is the push of the first commit this save made, to the
//! project's github.com origin (spec §15.3, `delivery::push_first_commit`),
//! after the project is registered, with no lock held, never in the UI test
//! copy. Git and that push run through injected runners (`git::run_git` and
//! `delivery::push_first_commit` in production) so tests need no network.

use crate::chat_store::{self, IdeaSession};
use crate::config::{self, Checks, Engines, ProjectConfig};
use crate::idea_brief::{self, Brief};
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const FOLDER_NOT_EMPTY: &str = "This folder already has files. To bring an existing project into Mezkaa, use New Project.";
pub const FOLDER_IN_REPO: &str = "This folder is inside another git repository ({top}). Pick a folder of its own.";
pub const FOLDER_EXISTS: &str = "A folder named {name} already exists there.";
pub const READY: &str = "{name} is ready at {path}. Open its Roadmap and press Generate.";
pub const NEEDS_CHECKS: &str = "Before a build can run: add check commands in {name}'s Config.";
pub const NEEDS_ORIGIN: &str = "Before a build can run: add a GitHub repository as origin and push {branch} to it.";
pub const NEEDS_PUSH: &str = "Before a build can run: push {branch} to origin (git push -u origin {branch}).";
pub const PUSHED: &str = "Pushed {branch} to {repo}.";
pub const PUSH_FAILED: &str = "The push did not go through: {reason}";
pub const NO_BRIEF: &str = "There is no brief to save. Type $project-end first.";
pub const NAME_EMPTY: &str = "project name must not be empty";
pub const NO_IDENTITY: &str =
    "Set your git name and email first: git config --global user.name \"…\" and user.email \"…\"";
pub const PICK_FOLDER: &str = "Pick a folder first.";
pub const NOT_GITHUB: &str = "The GitHub repository must be a github.com URL, such as https://github.com/owner/repo.";

/// The files a folder may hold and still count as empty (`README*` and
/// `LICENSE*` by prefix).
pub const STARTER: &[&str] = &[".git", ".gitignore", ".gitattributes", "README", "LICENSE", ".DS_Store"];

/// A runner for `git <args>` in a folder: trimmed stdout, or stderr as `Err`.
pub type Git<'a> = &'a dyn Fn(&Path, &[String]) -> Result<String, String>;

/// The first-commit push `(root, url, branch)`: `delivery::push_first_commit`
/// in production, a fake in tests.
pub type Push<'a> = &'a dyn Fn(&Path, &str, &str) -> Result<(), String>;

/// A folder name from the project's name: letters and digits of any script,
/// `-`, `_` and `.` kept; a run of whitespace becomes one `-`; anything else
/// (`/`, `:`, control characters…) dropped; `-` and `.` trimmed from both
/// ends; `new-project` when nothing is left.
pub fn folder_name(name: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for c in name.chars() {
        if c.is_whitespace() {
            gap = true;
            continue;
        }
        if c.is_alphanumeric() || matches!(c, '-' | '_' | '.') {
            if gap && !out.is_empty() {
                out.push('-');
            }
            gap = false;
            out.push(c);
        }
    }
    let out = out.trim_matches(|c| c == '-' || c == '.');
    if out.is_empty() {
        "new-project".to_string()
    } else {
        out.to_string()
    }
}

/// True for a file a folder may hold and still count as empty.
pub fn is_starter(file_name: &str) -> bool {
    STARTER.iter().any(|s| match *s {
        "README" | "LICENSE" => file_name.starts_with(s),
        _ => file_name == *s,
    })
}

/// Where the project goes: a new folder under `parent`, or a folder the user has.
#[derive(Clone, Debug, PartialEq)]
pub enum Pick {
    New { parent: PathBuf },
    Existing { folder: PathBuf },
}

/// What the checks found: the folder (canonical) and what it needs.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub folder: PathBuf,
    pub create_folder: bool,
    pub is_repo: bool,
    pub has_commits: bool,
    pub origin: Option<String>,
}

/// The save card as the user confirmed it.
#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
pub struct Save {
    pub name: String,
    pub checks: Vec<String>,
    pub github: Option<String>,
}

/// The card's choice as a [`Pick`]: `kind` is `"new"` (a parent folder) or
/// `"existing"`. `test_parent` (the UI test copy's fixed folder) wins over
/// both: there the folder is always a new one under it.
pub fn pick_from(kind: &str, folder: Option<String>, test_parent: Option<PathBuf>) -> Result<Pick, String> {
    if let Some(parent) = test_parent {
        return Ok(Pick::New { parent });
    }
    let folder = folder.filter(|f| !f.trim().is_empty()).map(PathBuf::from);
    match (kind, folder) {
        ("new", Some(parent)) => Ok(Pick::New { parent }),
        ("existing", Some(folder)) => Ok(Pick::Existing { folder }),
        ("new" | "existing", None) => Err(PICK_FOLDER.to_string()),
        _ => Err(format!("Unknown folder choice: {kind}")),
    }
}

fn args(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

/// The git top level `dir` is inside, canonical; `None` outside any repository.
fn top_level(dir: &Path, git: Git) -> Option<PathBuf> {
    let top = git(dir, &args(&["rev-parse", "--show-toplevel"])).ok()?;
    let top = top.trim();
    if top.is_empty() {
        return None;
    }
    Some(Path::new(top).canonicalize().unwrap_or_else(|_| PathBuf::from(top)))
}

fn in_repo(top: &Path) -> String {
    FOLDER_IN_REPO.replace("{top}", &top.display().to_string())
}

/// `dir` canonical, and a folder.
fn folder_at(dir: &Path) -> Result<PathBuf, String> {
    let c = dir.canonicalize().map_err(|e| format!("The folder {} cannot be used: {e}", dir.display()))?;
    if !c.is_dir() {
        return Err(format!("{} is not a folder.", dir.display()));
    }
    Ok(c)
}

/// Every check of spec §7.3, before anything is written: a name; a new
/// folder that does not exist yet; a picked folder holding only starter
/// files; neither inside another repository (a picked folder that is itself
/// a repository's root is used as it is). Writes nothing. With the real git;
/// [`save_from_chat`] takes its runner and calls [`check_with`].
#[allow(dead_code)] // the plain entry; the app goes through `save_from_chat`
pub fn check(pick: &Pick, name: &str) -> Result<Plan, String> {
    check_with(pick, name, &crate::git::run_git)
}

pub fn check_with(pick: &Pick, name: &str, git: Git) -> Result<Plan, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(NAME_EMPTY.to_string());
    }
    match pick {
        Pick::New { parent } => {
            let parent = folder_at(parent)?;
            let fname = folder_name(name);
            let folder = parent.join(&fname);
            if std::fs::symlink_metadata(&folder).is_ok() {
                return Err(FOLDER_EXISTS.replace("{name}", &fname));
            }
            if let Some(top) = top_level(&parent, git) {
                return Err(in_repo(&top));
            }
            Ok(Plan { folder, create_folder: true, is_repo: false, has_commits: false, origin: None })
        }
        Pick::Existing { folder } => {
            let folder = folder_at(folder)?;
            let is_repo = match top_level(&folder, git) {
                Some(top) if top == folder => true,
                Some(top) => return Err(in_repo(&top)),
                None => false,
            };
            let entries = std::fs::read_dir(&folder).map_err(|e| format!("The folder {} cannot be read: {e}", folder.display()))?;
            for entry in entries {
                let entry = entry.map_err(|e| format!("The folder {} cannot be read: {e}", folder.display()))?;
                if !is_starter(&entry.file_name().to_string_lossy()) {
                    return Err(FOLDER_NOT_EMPTY.to_string());
                }
            }
            let has_commits = is_repo && git(&folder, &args(&["rev-parse", "--verify", "-q", "HEAD"])).is_ok();
            let origin = if is_repo {
                git(&folder, &args(&["remote", "get-url", "origin"])).ok().filter(|u| !u.trim().is_empty())
            } else {
                None
            };
            Ok(Plan { folder, create_folder: false, is_repo, has_commits, origin })
        }
    }
}

/// Spec §7.3 steps 1-5 in order, after the URL and the config were checked:
/// the folder (only for a new one), `git init` (not a repository yet),
/// `.mezkaa/` excluded locally, the first commit "Start {name}" (no commit
/// yet; a `.gitignore` holding `.DS_Store` when none exists), `origin` (a
/// github.com URL given and no origin yet), then the config, `.mezkaa/stories/`
/// and `.mezkaa/idea/`. On any failure a folder Mezkaa created is removed;
/// in a picked folder only what this call made (`.git` when it was no
/// repository, its `.gitignore`, `.mezkaa/`) is removed. With the real git; [`save_from_chat`] calls [`create_with`].
#[allow(dead_code)] // the plain entry; the app goes through `save_from_chat`
pub fn create(plan: &Plan, save: &Save, brief: &Brief, conversation_md: &str, engines: Vec<String>, date: &str) -> Result<(), String> {
    create_with(plan, save, brief, conversation_md, engines, date, &crate::git::run_git)
}

pub fn create_with(
    plan: &Plan,
    save: &Save,
    brief: &Brief,
    conversation_md: &str,
    engines: Vec<String>,
    date: &str,
    git: Git,
) -> Result<(), String> {
    let name = save.name.trim();
    // Checked before anything is written.
    // Trimmed, and the same URL `github_origin` gives the first push.
    let url = match save.github.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
        Some(u) if plan.origin.is_none() => Some(github_url(u)?),
        _ => None,
    };
    let cfg = project_config(name, &save.checks, engines);
    config::validate(&cfg).map_err(|issues| issues.join("; "))?;
    if plan.create_folder {
        std::fs::create_dir(&plan.folder).map_err(|e| format!("The folder {} cannot be created: {e}", plan.folder.display()))?;
    }
    // What a picked folder had before, so a failure removes only what this call made.
    let had = |entry: &str| std::fs::symlink_metadata(plan.folder.join(entry)).is_ok();
    let (had_git, had_ignore, had_mezkaa) = (had(".git"), had(".gitignore"), had(".mezkaa"));
    let made = write_project(plan, name, url.as_deref(), &cfg, brief, conversation_md, date, git);
    if made.is_err() {
        if plan.create_folder {
            let _ = std::fs::remove_dir_all(&plan.folder);
        } else {
            // `.git` only when the folder was no repository and had none (its
            // `.mezkaa/` exclude line goes with it); never anything it had.
            if !plan.is_repo && !had_git {
                remove_made(&plan.folder.join(".git"));
            }
            if !had_ignore {
                remove_made(&plan.folder.join(".gitignore"));
            }
            if !had_mezkaa {
                remove_made(&plan.folder.join(".mezkaa"));
            }
        }
    }
    made
}

/// Removes `path` (a folder with its contents, or a file or link itself),
/// best effort; nothing when it is not there.
fn remove_made(path: &Path) {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => {
            let _ = std::fs::remove_dir_all(path);
        }
        Ok(_) => {
            let _ = std::fs::remove_file(path);
        }
        Err(_) => {}
    }
}

/// `url`, trimmed, when it parses as a github.com repository by the push
/// gate's rule: the URL `origin` gets and the first commit is pushed to.
fn github_url(url: &str) -> Result<String, String> {
    match crate::delivery::parse_remote(url) {
        Ok((host, _)) if host.eq_ignore_ascii_case("github.com") => Ok(url.trim().to_string()),
        Ok(_) => Err(NOT_GITHUB.to_string()),
        Err(e) => Err(format!("{NOT_GITHUB} ({e})")),
    }
}

/// The project's github.com `origin` after the save: the one it had (kept as
/// it is, so it counts only when it parses as github.com by the push gate's
/// rule), else the URL the user typed (already checked by [`github_url`]),
/// trimmed. A non-github.com origin is none: pre-flight refuses it, so the
/// ready note asks for one, and nothing is pushed to it.
fn github_origin(had: Option<&str>, typed: Option<&str>) -> Option<String> {
    match had {
        Some(o) => github_url(o.trim()).ok(),
        None => typed.map(str::trim).filter(|u| !u.is_empty()).and_then(|u| github_url(u).ok()),
    }
}

/// The wizard's config for a new "coding" component (`rowToConfig`), without
/// platform, runner or UI driver: the name, the trimmed non-empty check
/// commands and the engines.
fn project_config(name: &str, checks: &[String], engines: Vec<String>) -> ProjectConfig {
    ProjectConfig {
        name: name.to_string(),
        engines: Engines { enabled: engines },
        checks: Checks {
            commands: checks.iter().map(|c| c.trim()).filter(|c| !c.is_empty()).map(str::to_string).collect(),
            ..Checks::default()
        },
        ..ProjectConfig::default()
    }
}

/// A commit's failure in words: a missing identity says how to set it.
fn commit_failure(e: String) -> String {
    if e.contains("identity") || e.contains("user.email") || e.contains("user.name") {
        NO_IDENTITY.to_string()
    } else {
        format!("The first commit failed: {e}")
    }
}

#[allow(clippy::too_many_arguments)]
fn write_project(
    plan: &Plan,
    name: &str,
    url: Option<&str>,
    cfg: &ProjectConfig,
    brief: &Brief,
    conversation_md: &str,
    date: &str,
    git: Git,
) -> Result<(), String> {
    let root = plan.folder.as_path();
    if !plan.is_repo {
        git(root, &args(&["init", "-q"])).map_err(|e| format!("git init failed: {e}"))?;
    }
    if root.join(".git").is_dir() {
        let _ = std::fs::create_dir_all(root.join(".git").join("info"));
    }
    crate::git::exclude_locally(root, ".mezkaa/");
    if !plan.has_commits {
        let ignore = root.join(".gitignore");
        if std::fs::symlink_metadata(&ignore).is_err() {
            std::fs::write(&ignore, ".DS_Store\n").map_err(|e| format!("The .gitignore cannot be written: {e}"))?;
        }
        git(root, &args(&["add", "-A"])).map_err(|e| format!("git add failed: {e}"))?;
        git(root, &args(&["commit", "-q", "-m", &format!("Start {name}")])).map_err(commit_failure)?;
    }
    if let Some(url) = url {
        git(root, &args(&["remote", "add", "origin", url])).map_err(|e| format!("Adding origin failed: {e}"))?;
    }
    config::save(root, cfg)?;
    std::fs::create_dir_all(config::stories_path(root)).map_err(|e| format!("cannot create stories dir: {e}"))?;
    let dir = root.join(".mezkaa").join("idea");
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let named = Brief { name: name.to_string(), ..brief.clone() };
    for (file, text) in idea_brief::files(&named, conversation_md, date) {
        std::fs::write(dir.join(file), text).map_err(|e| format!("cannot write {file}: {e}"))?;
    }
    Ok(())
}

/// What became of the push of the first commit (spec §15.3).
#[derive(Clone, Debug, PartialEq)]
pub enum FirstPush {
    /// Not asked: no first commit made here, no github.com origin, no branch
    /// name, or the UI test copy.
    NotTried,
    /// Pushed to `repo` (`owner/name`).
    Pushed { repo: String },
    /// The push failed or was refused; `reason` on one line.
    Failed { reason: String },
}

/// Pushes the first commit when this save made it (`made_first_commit`), a
/// github.com `url` and the checked-out `branch` are known and `allowed`
/// (`uitest::refuse_github` in production) is `Ok`; otherwise asks nothing.
fn first_push(root: &Path, url: Option<&str>, branch: Option<&str>, made_first_commit: bool, allowed: Result<(), String>, push: Push) -> FirstPush {
    let (Some(url), Some(branch)) = (url, branch) else {
        return FirstPush::NotTried;
    };
    if !made_first_commit || allowed.is_err() {
        return FirstPush::NotTried;
    }
    match push(root, url, branch) {
        Ok(()) => FirstPush::Pushed { repo: crate::delivery::repo_slug(url).unwrap_or_else(|| "origin".to_string()) },
        Err(e) => FirstPush::Failed { reason: one_line(&e) },
    }
}

/// The longest push reason the note shows, in characters.
const REASON_CAP: usize = 300;

/// A git error as one line for the note: blank and `hint:` lines dropped,
/// the rest joined by "; " with runs of whitespace made one space, any URL's
/// user part (`scheme://user:secret@`) removed, capped at [`REASON_CAP`].
fn one_line(e: &str) -> String {
    let parts: Vec<String> = e
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.to_ascii_lowercase().starts_with("hint:"))
        .map(|l| l.split_whitespace().map(without_userinfo).collect::<Vec<_>>().join(" "))
        .collect();
    let text = if parts.is_empty() { "git gave no reason".to_string() } else { parts.join("; ") };
    if text.chars().count() > REASON_CAP {
        format!("{}…", text.chars().take(REASON_CAP).collect::<String>())
    } else {
        text
    }
}

/// `word` with a URL's `user[:secret]@` part removed.
fn without_userinfo(word: &str) -> String {
    let Some(at) = word.find("://") else {
        return word.to_string();
    };
    let rest = &word[at + 3..];
    let host_end = rest.find('/').unwrap_or(rest.len());
    match rest[..host_end].rfind('@') {
        Some(u) => format!("{}{}", &word[..at + 3], &rest[u + 1..]),
        None => word.to_string(),
    }
}

/// The chat's note once the project exists: [`READY`], then what a build
/// still needs. Pre-flight reads the base from origin: with no github.com
/// origin, [`NEEDS_ORIGIN`]; with one, [`NEEDS_PUSH`] when this save made the
/// base's first commit. It is written before the push is tried, so a quit
/// during the push still leaves it; [`push_note`] follows the push. A
/// repository that had commits and an origin is taken as pushed (no network
/// call).
pub fn ready_lines(name: &str, path: &Path, has_checks: bool, has_origin: bool, made_first_commit: bool, branch: &str) -> Vec<String> {
    let mut out = vec![READY.replace("{name}", name).replace("{path}", &path.display().to_string())];
    if !has_checks {
        out.push(NEEDS_CHECKS.replace("{name}", name));
    }
    if !has_origin {
        out.push(NEEDS_ORIGIN.replace("{branch}", branch));
    } else if made_first_commit {
        out.push(NEEDS_PUSH.replace("{branch}", branch));
    }
    out
}

/// The second note, after a push was tried: [`PUSHED`], or [`PUSH_FAILED`]
/// with the one-line reason. `None` when no push was tried.
pub fn push_note(pushed: &FirstPush, branch: &str) -> Option<String> {
    match pushed {
        FirstPush::NotTried => None,
        FirstPush::Pushed { repo } => Some(PUSHED.replace("{branch}", branch).replace("{repo}", repo)),
        FirstPush::Failed { reason } => Some(PUSH_FAILED.replace("{reason}", reason)),
    }
}

/// One save at a time in the whole app, so a second press cannot pass the
/// checks while the first is still writing. Lock order: `SAVING`, then `Db`.
static SAVING: Mutex<()> = Mutex::new(());

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// What the chat shows of its idea session (`idea_get`): the track, the save
/// card while a brief is held, idea mode is on and "Not yet" did not close
/// it, and the project made from the chat once saved.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct IdeaView {
    /// In idea mode (the track shows); false when ended or paused.
    pub active: bool,
    /// Paused (spec §15.2): `$project-start` picks up where it stopped.
    pub paused: bool,
    pub state: crate::idea::IdeaState,
    pub card: Option<crate::idea::SaveCardView>,
    pub created_group: Option<i64>,
    /// The UI test copy's folder for the save card (`uitest::idea_folder_shown`):
    /// there the card skips the native picker. `None` in a normal build.
    pub test_folder: Option<String>,
}

pub fn view(s: &IdeaSession, card_closed: bool, test_folder: Option<String>) -> IdeaView {
    let active = s.active();
    let card = if active && !card_closed {
        s.brief.as_ref().and_then(idea_brief::held).map(|b| idea_brief::card(&b))
    } else {
        None
    };
    IdeaView { active, paused: s.paused(), state: s.state.clone(), card, created_group: s.group_id, test_folder }
}

/// What a save made: the project's id and the chat's idea session after it.
#[derive(Clone, Debug)]
pub struct Saved {
    pub group_id: i64,
    pub session: IdeaSession,
}

/// The save card's "Create"/"Use": the chat's held brief made into a
/// project. Refused ([`NO_BRIEF`]) unless the chat is in idea mode with a
/// brief held. Then [`check`], [`create`], the project registered (one
/// "coding" component, the folder), the chat moved under it, idea mode ended
/// (the brief removed) and the note of [`ready_lines`]; then, with no lock
/// held, the push of the first commit ([`first_push`] through `push`, spec
/// §15.3) and, when it was tried, a second note ([`push_note`]). `Db` is
/// held only for the short store calls, never while git or the push runs; `SAVING` is let go before the push, since a second
/// press then finds no brief. A failure before the project is registered
/// changes nothing in the store: the brief stays held and the chat in idea
/// mode. Quitting during the push leaves the project registered with its
/// ready note (push line included); nothing retries the push at launch.
#[allow(clippy::too_many_arguments)]
pub fn save_from_chat(
    db: &Mutex<Connection>,
    chat_id: i64,
    pick: &Pick,
    save: &Save,
    engines: Vec<String>,
    now: i64,
    git: Git,
    push: Push,
) -> Result<Saved, String> {
    let one = lock(&SAVING);
    let (brief, msgs) = {
        let conn = lock(db);
        let brief = chat_store::idea_get(&conn, chat_id)?
            .filter(|s| s.active())
            .and_then(|s| s.brief)
            .and_then(|raw| idea_brief::held(&raw))
            .ok_or_else(|| NO_BRIEF.to_string())?;
        (brief, chat_store::messages(&conn, chat_id)?)
    };
    let conversation = idea_brief::conversation(&msgs);
    let plan = check_with(pick, &save.name, git)?;
    create_with(&plan, save, &brief, &conversation, engines, &idea_brief::utc_date(now), git)?;
    let name = save.name.trim();
    let has_checks = save.checks.iter().any(|c| !c.trim().is_empty());
    let origin = github_origin(plan.origin.as_deref(), save.github.as_deref());
    let made_first_commit = !plan.has_commits;
    // The branch checked out after the save, read before `Db` is taken.
    let head = git(&plan.folder, &args(&["rev-parse", "--abbrev-ref", "HEAD"]))
        .ok()
        .filter(|b| !b.trim().is_empty() && b != "HEAD");
    let branch = head.clone().unwrap_or_else(|| "your base branch".to_string());
    let group = {
        let conn = lock(db);
        let group = crate::db::insert_group(&conn, name, "coding", &[plan.folder.display().to_string()])?;
        chat_store::idea_set_group(&conn, chat_id, group.id)?;
        chat_store::move_chat(&conn, chat_id, group.id, &group.name)?;
        chat_store::idea_end(&conn, chat_id, now)?;
        // Before the push: a quit while it runs still leaves this note.
        let lines = ready_lines(name, &plan.folder, has_checks, origin.is_some(), made_first_commit, &branch);
        chat_store::add_note(&conn, chat_id, &lines.join("\n\n"), now)?;
        group
    };
    drop(one);
    let pushed = first_push(&plan.folder, origin.as_deref(), head.as_deref(), made_first_commit, crate::uitest::refuse_github(), push);
    let conn = lock(db);
    if let Some(note) = push_note(&pushed, &branch) {
        chat_store::add_note(&conn, chat_id, &note, now)?;
    }
    let session = chat_store::idea_get(&conn, chat_id)?.ok_or_else(|| "idea session not found".to_string())?;
    Ok(Saved { group_id: group.id, session })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;
    use crate::git::run_git;
    use crate::idea_brief::BriefRead;

    /// A fresh, empty temp folder (canonical) for one test.
    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mezkaa_idea_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.canonicalize().unwrap()
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    /// `run_git` with a per-call identity, so a test never needs the user's.
    fn id_git(cwd: &Path, args: &[String]) -> Result<String, String> {
        let mut a = s(&["-c", "user.name=Test", "-c", "user.email=t@t.dev"]);
        a.extend_from_slice(args);
        run_git(cwd, &a)
    }

    /// A repo with one commit (a README), identity set per repo.
    fn repo(d: &Path) {
        for a in [s(&["init", "-q"]), s(&["config", "user.email", "t@t.dev"]), s(&["config", "user.name", "Test"])] {
            run_git(d, &a).unwrap();
        }
        std::fs::write(d.join("README.md"), "seed\n").unwrap();
        run_git(d, &s(&["add", "-A"])).unwrap();
        run_git(d, &s(&["commit", "-q", "-m", "seed"])).unwrap();
    }

    fn brief() -> Brief {
        let stops: Vec<String> = crate::idea::STOPS.iter().map(|(k, _)| format!("\"{k}\": \"About {k}.\"")).collect();
        let answer = format!(
            "```mezkaa-brief\n{{\"name\": \"Tidepool\", \"pitch\": \"Disk.\", \"stops\": {{{}}}, \"calls\": [\"stack\"], \"checks\": [\"swift build\"], \"open_questions\": [], \"gaps\": []}}\n```\n",
            stops.join(", ")
        );
        let BriefRead::Ok(b) = idea_brief::read_brief(&answer).unwrap() else { panic!("gaps") };
        b
    }

    /// The push for a save that must push nothing.
    fn never_push(_: &Path, _: &str, _: &str) -> Result<(), String> {
        panic!("nothing may be pushed here")
    }

    fn save(name: &str, checks: &[&str], github: Option<&str>) -> Save {
        Save { name: name.into(), checks: s(checks), github: github.map(str::to_string) }
    }

    #[test]
    fn folder_name_keeps_any_script_and_falls_back() {
        assert_eq!(folder_name("منارة Pro"), "منارة-Pro");
        assert_eq!(folder_name("!!!"), "new-project");
        assert_eq!(folder_name("  My   App: v2/beta "), "My-App-v2beta");
        assert_eq!(folder_name("..hidden."), "hidden");
        assert_eq!(folder_name(".."), "new-project");
        assert_eq!(folder_name("a_b.c-d"), "a_b.c-d");
        assert_eq!(folder_name("tab\there\u{7}"), "tab-here");
    }

    #[test]
    fn starter_names_match_by_name_or_prefix() {
        for n in [".git", ".gitignore", ".gitattributes", "README", "README.md", "LICENSE", "LICENSE-MIT", ".DS_Store"] {
            assert!(is_starter(n), "{n}");
        }
        for n in ["main.swift", ".mezkaa", "readme.md", "src", ".github", "Package.swift"] {
            assert!(!is_starter(n), "{n}");
        }
    }

    #[test]
    fn existing_folder_with_code_is_refused() {
        let d = tmp("code");
        std::fs::write(d.join("README.md"), "x").unwrap();
        std::fs::write(d.join("main.swift"), "print(1)").unwrap();
        let e = check_with(&Pick::Existing { folder: d.clone() }, "Tidepool", &id_git).unwrap_err();
        assert_eq!(e, FOLDER_NOT_EMPTY);
        // A folder of code inside a sub-folder counts too.
        std::fs::remove_file(d.join("main.swift")).unwrap();
        std::fs::create_dir(d.join("src")).unwrap();
        assert_eq!(check_with(&Pick::Existing { folder: d.clone() }, "Tidepool", &id_git).unwrap_err(), FOLDER_NOT_EMPTY);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn starter_only_folder_is_accepted() {
        let d = tmp("starter");
        for f in ["README.md", "LICENSE", ".gitignore", ".gitattributes", ".DS_Store"] {
            std::fs::write(d.join(f), "x").unwrap();
        }
        let p = check_with(&Pick::Existing { folder: d.clone() }, " Tidepool ", &id_git).unwrap();
        assert_eq!(p, Plan { folder: d.clone(), create_folder: false, is_repo: false, has_commits: false, origin: None });
        // An empty repository of its own is used as it is.
        run_git(&d, &s(&["init", "-q"])).unwrap();
        let p = check_with(&Pick::Existing { folder: d.clone() }, "Tidepool", &id_git).unwrap();
        assert!(p.is_repo && !p.has_commits && p.origin.is_none(), "{p:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn empty_name_is_refused() {
        let d = tmp("noname");
        assert_eq!(check_with(&Pick::New { parent: d.clone() }, "  ", &id_git).unwrap_err(), NAME_EMPTY);
        assert_eq!(check_with(&Pick::Existing { folder: d.clone() }, "", &id_git).unwrap_err(), NAME_EMPTY);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn folder_inside_a_repo_is_refused() {
        let d = tmp("inrepo");
        repo(&d);
        std::fs::create_dir(d.join("sub")).unwrap();
        let want = FOLDER_IN_REPO.replace("{top}", &d.display().to_string());
        assert_eq!(check_with(&Pick::Existing { folder: d.join("sub") }, "Tidepool", &id_git).unwrap_err(), want);
        // A new folder under a folder of a repository would be inside it too.
        assert_eq!(check_with(&Pick::New { parent: d.join("sub") }, "Tidepool", &id_git).unwrap_err(), want);
        assert_eq!(check_with(&Pick::New { parent: d.clone() }, "Tidepool", &id_git).unwrap_err(), want);
        // The repository's own root is fine.
        let p = check_with(&Pick::Existing { folder: d.clone() }, "Tidepool", &id_git).unwrap_err();
        assert_eq!(p, FOLDER_NOT_EMPTY, "sub/ is not a starter file");
        std::fs::remove_dir(d.join("sub")).unwrap();
        let p = check_with(&Pick::Existing { folder: d.clone() }, "Tidepool", &id_git).unwrap();
        assert!(p.is_repo && p.has_commits && !p.create_folder, "{p:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn new_folder_that_exists_is_refused() {
        let d = tmp("exists");
        std::fs::create_dir(d.join("Tidepool-App")).unwrap();
        let e = check_with(&Pick::New { parent: d.clone() }, "Tidepool App", &id_git).unwrap_err();
        assert_eq!(e, "A folder named Tidepool-App already exists there.");
        // A file of that name counts as well.
        std::fs::write(d.join("Other"), "x").unwrap();
        assert_eq!(check_with(&Pick::New { parent: d.clone() }, "Other", &id_git).unwrap_err(), "A folder named Other already exists there.");
        let p = check_with(&Pick::New { parent: d.clone() }, "Fresh", &id_git).unwrap();
        assert_eq!(p, Plan { folder: d.join("Fresh"), create_folder: true, is_repo: false, has_commits: false, origin: None });
        assert!(!d.join("Fresh").exists(), "checking writes nothing");
        let _ = std::fs::remove_dir_all(&d);
    }

    fn log(d: &Path) -> Vec<String> {
        run_git(d, &s(&["log", "--format=%s"])).unwrap().lines().map(str::to_string).collect()
    }

    #[test]
    fn new_folder_gets_repo_commit_and_brief() {
        let d = tmp("newproj");
        let plan = check_with(&Pick::New { parent: d.clone() }, "Tidepool App", &id_git).unwrap();
        let sv = save(" Tidepool App ", &[" swift build ", "", "  ", "swift test"], None);
        create_with(&plan, &sv, &brief(), "### You — 2026-12-07 10:08\n\nHi.", s(&["claude", "codex"]), "2026-12-07", &id_git).unwrap();
        let f = d.join("Tidepool-App");
        assert_eq!(log(&f), vec!["Start Tidepool App".to_string()], "one first commit");
        assert_eq!(std::fs::read_to_string(f.join(".gitignore")).unwrap(), ".DS_Store\n");
        let committed = run_git(&f, &s(&["ls-files"])).unwrap();
        assert_eq!(committed, ".gitignore", "only the starter files are committed");
        let exclude = std::fs::read_to_string(f.join(".git/info/exclude")).unwrap();
        assert!(exclude.lines().any(|l| l == ".mezkaa/"), "{exclude}");
        assert_eq!(run_git(&f, &s(&["status", "--porcelain"])).unwrap(), "", ".mezkaa/ stays out of git");
        let mut idea: Vec<String> = std::fs::read_dir(f.join(".mezkaa/idea"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        idea.sort();
        assert_eq!(idea, s(&["brainstorm.md", "idea.md", "open-questions.md", "scope.md", "stack.md", "users-and-flows.md"]));
        let idea_md = std::fs::read_to_string(f.join(".mezkaa/idea/idea.md")).unwrap();
        assert!(idea_md.contains("# Tidepool App\n"), "the confirmed name: {idea_md}");
        assert!(f.join(".mezkaa/stories").is_dir());
        let cfg = config::load(&f).unwrap();
        assert_eq!(cfg.name, "Tidepool App");
        assert_eq!(cfg.checks.commands, s(&["swift build", "swift test"]));
        assert_eq!(cfg.checks.timeout_mins, 20);
        assert_eq!(cfg.engines.enabled, s(&["claude", "codex"]));
        assert_eq!((cfg.platform.clone(), cfg.runner.clone(), cfg.ui_driver.clone()), (None, None, None));
        assert_eq!(cfg.delivery.style, "per_story_pr");
        assert_eq!(cfg.orchestration.max_parallel, 2);
        assert_eq!(cfg.story_source.kind, "markdown");
        assert_eq!(cfg.git.base_branch, None);
        assert!(run_git(&f, &s(&["remote"])).unwrap().is_empty(), "no origin without a URL");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_given_url_becomes_origin_of_a_repo_without_one() {
        let d = tmp("origin");
        std::fs::write(d.join(".gitignore"), "build/\n").unwrap();
        let plan = check_with(&Pick::Existing { folder: d.clone() }, "Tidepool", &id_git).unwrap();
        create_with(&plan, &save("Tidepool", &[], Some(" https://github.com/me/tidepool ")), &brief(), "", s(&["claude"]), "2026-12-07", &id_git)
            .unwrap();
        assert_eq!(crate::git::remote_url(&d).unwrap(), "https://github.com/me/tidepool");
        assert_eq!(std::fs::read_to_string(d.join(".gitignore")).unwrap(), "build/\n", "an existing .gitignore is kept");
        assert_eq!(log(&d), vec!["Start Tidepool".to_string()]);
        assert!(config::load(&d).unwrap().checks.commands.is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn existing_repo_with_origin_is_kept_as_is() {
        let d = tmp("keep");
        repo(&d);
        run_git(&d, &s(&["remote", "add", "origin", "https://github.com/a/b.git"])).unwrap();
        let head = run_git(&d, &s(&["rev-parse", "HEAD"])).unwrap();
        let plan = check_with(&Pick::Existing { folder: d.clone() }, "Tidepool", &id_git).unwrap();
        assert_eq!(plan.origin.as_deref(), Some("https://github.com/a/b.git"));
        assert!(plan.has_commits);
        create_with(&plan, &save("Tidepool", &["swift build"], Some("https://github.com/c/d")), &brief(), "", s(&["claude"]), "2026-12-07", &id_git)
            .unwrap();
        assert_eq!(run_git(&d, &s(&["rev-parse", "HEAD"])).unwrap(), head, "no new commit");
        assert_eq!(crate::git::remote_url(&d).unwrap(), "https://github.com/a/b.git", "origin unchanged");
        assert!(!d.join(".gitignore").exists(), "a repository with commits gets no .gitignore");
        assert!(d.join(".mezkaa/idea/stack.md").is_file());
        assert_eq!(run_git(&d, &s(&["status", "--porcelain"])).unwrap(), "");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn non_github_url_is_refused_before_writing() {
        let d = tmp("notgh");
        for url in ["https://gitlab.com/a/b", "not a url", "/local/path", "https://github.com/a"] {
            let plan = check_with(&Pick::New { parent: d.clone() }, "Tidepool", &id_git).unwrap();
            let e = create_with(&plan, &save("Tidepool", &[], Some(url)), &brief(), "", s(&["claude"]), "2026-12-07", &id_git).unwrap_err();
            assert!(e.starts_with(NOT_GITHUB), "{url}: {e}");
            assert!(!d.join("Tidepool").exists(), "{url}: nothing written");
        }
        // An empty field is no URL.
        let plan = check_with(&Pick::New { parent: d.clone() }, "Tidepool", &id_git).unwrap();
        create_with(&plan, &save("Tidepool", &[], Some("  ")), &brief(), "", s(&["claude"]), "2026-12-07", &id_git).unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A failed step leaves nothing half-made: a folder Mezkaa created is
    /// removed; a folder the user picked keeps what it had.
    #[test]
    fn commit_failure_removes_only_a_folder_mezkaa_made() {
        let no_identity = |cwd: &Path, args: &[String]| -> Result<String, String> {
            if args.first().map(String::as_str) == Some("commit") {
                return Err("Author identity unknown\n\n*** Please tell me who you are.\n\n  git config --global user.email \"you@example.com\"".into());
            }
            run_git(cwd, args)
        };
        let d = tmp("noident");
        let plan = check_with(&Pick::New { parent: d.clone() }, "Tidepool", &id_git).unwrap();
        let e = create_with(&plan, &save("Tidepool", &[], None), &brief(), "", s(&["claude"]), "2026-12-07", &no_identity).unwrap_err();
        assert_eq!(e, NO_IDENTITY);
        assert!(!d.join("Tidepool").exists(), "the folder Mezkaa made is removed");
        let mine = d.join("mine");
        std::fs::create_dir(&mine).unwrap();
        std::fs::write(mine.join("README.md"), "mine\n").unwrap();
        let plan = check_with(&Pick::Existing { folder: mine.clone() }, "Tidepool", &id_git).unwrap();
        let e = create_with(&plan, &save("Tidepool", &[], None), &brief(), "", s(&["claude"]), "2026-12-07", &no_identity).unwrap_err();
        assert_eq!(e, NO_IDENTITY);
        assert_eq!(std::fs::read_to_string(mine.join("README.md")).unwrap(), "mine\n", "the user's folder is kept");
        assert!(!mine.join(".mezkaa").exists(), "no config before the commit");
        // Another commit failure keeps git's own words.
        let other = |cwd: &Path, args: &[String]| -> Result<String, String> {
            if args.first().map(String::as_str) == Some("commit") {
                return Err("disk full".into());
            }
            run_git(cwd, args)
        };
        let plan = check_with(&Pick::New { parent: d.clone() }, "Other", &id_git).unwrap();
        let e = create_with(&plan, &save("Other", &[], None), &brief(), "", s(&["claude"]), "2026-12-07", &other).unwrap_err();
        assert!(e.contains("disk full"), "{e}");
        assert!(!d.join("Other").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    fn entries(d: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    /// Spec §7.3 "nothing is half-made": a picked folder that was not a
    /// repository loses the `.git` (and with it the `.mezkaa/` exclude line)
    /// and the `.gitignore` this save made when its first commit fails; what
    /// the folder had before stays exactly as it was.
    #[test]
    fn a_failed_first_commit_leaves_a_picked_folder_as_it_was() {
        let no_identity = |cwd: &Path, args: &[String]| -> Result<String, String> {
            if args.first().map(String::as_str) == Some("commit") {
                return Err("Author identity unknown".into());
            }
            run_git(cwd, args)
        };
        let d = tmp("asitwas");
        // An empty non-repository folder.
        let empty = d.join("empty");
        std::fs::create_dir(&empty).unwrap();
        let plan = check_with(&Pick::Existing { folder: empty.clone() }, "Tidepool", &id_git).unwrap();
        assert!(!plan.is_repo);
        assert_eq!(create_with(&plan, &save("Tidepool", &[], None), &brief(), "", s(&["claude"]), "2026-12-07", &no_identity).unwrap_err(), NO_IDENTITY);
        assert_eq!(entries(&empty), Vec::<String>::new(), "the empty folder is empty again");
        // A non-repository folder with starter files, its own .gitignore among them.
        let starters = d.join("starters");
        std::fs::create_dir(&starters).unwrap();
        std::fs::write(starters.join("README.md"), "mine\n").unwrap();
        std::fs::write(starters.join(".gitignore"), "build/\n").unwrap();
        let plan = check_with(&Pick::Existing { folder: starters.clone() }, "Tidepool", &id_git).unwrap();
        assert!(create_with(&plan, &save("Tidepool", &[], None), &brief(), "", s(&["claude"]), "2026-12-07", &no_identity).is_err());
        assert_eq!(entries(&starters), s(&[".gitignore", "README.md"]));
        assert_eq!(std::fs::read_to_string(starters.join(".gitignore")).unwrap(), "build/\n", "the user's .gitignore is kept");
        // An empty repository: its .git is the user's and stays; the .gitignore this save wrote goes.
        let bare = d.join("emptyrepo");
        std::fs::create_dir(&bare).unwrap();
        run_git(&bare, &s(&["init", "-q"])).unwrap();
        let plan = check_with(&Pick::Existing { folder: bare.clone() }, "Tidepool", &id_git).unwrap();
        assert!(plan.is_repo && !plan.has_commits);
        assert!(create_with(&plan, &save("Tidepool", &[], None), &brief(), "", s(&["claude"]), "2026-12-07", &no_identity).is_err());
        assert_eq!(entries(&bare), s(&[".git"]));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Mn3: an origin that is not github.com counts as none, so the ready
    /// note asks for a GitHub repository (pre-flight would refuse it).
    #[test]
    fn only_a_github_origin_counts_as_one() {
        let o = |had: Option<&str>, typed: Option<&str>| github_origin(had, typed);
        assert_eq!(o(Some("https://github.com/a/b.git"), None).as_deref(), Some("https://github.com/a/b.git"));
        assert_eq!(o(Some(" git@github.com:a/b.git "), Some("https://github.com/c/d")).as_deref(), Some("git@github.com:a/b.git"));
        assert_eq!(o(Some("https://gitlab.com/a/b.git"), None), None);
        assert_eq!(o(Some("https://gitlab.com/a/b.git"), Some("https://github.com/c/d")), None, "a kept origin wins");
        assert_eq!(o(Some("/srv/repos/b.git"), None), None);
        assert_eq!(o(Some("https://tok@github.com/a/b.git"), None), None, "an origin carrying a token is none");
        assert_eq!(o(None, Some(" https://github.com/c/d ")).as_deref(), Some("https://github.com/c/d"));
        assert_eq!(o(None, Some("  ")), None);
        assert_eq!(o(None, None), None);
    }

    /// The note of a save into a repository whose origin is not github.com
    /// asks for a GitHub origin.
    #[test]
    fn a_non_github_origin_gets_the_origin_line() {
        let d = tmp("gitlab");
        run_git(&d, &s(&["init", "-q"])).unwrap();
        run_git(&d, &s(&["remote", "add", "origin", "https://gitlab.com/a/b.git"])).unwrap();
        let (db, chat) = db_with_brief();
        save_from_chat(&db, chat, &Pick::Existing { folder: d.clone() }, &save("Tidepool", &["swift build"], None), s(&["claude"]), 5, &id_git, &never_push).unwrap();
        let c = db.lock().unwrap();
        let note = chat_store::messages(&c, chat).unwrap().last().unwrap().text.clone();
        assert!(note.contains("Before a build can run: add a GitHub repository as origin"), "{note}");
        drop(c);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn ready_lines_name_what_is_missing() {
        let p = Path::new("/Users/me/Tidepool");
        // A repository that had commits and an origin: assumed pushed, no network call.
        assert_eq!(
            ready_lines("Tidepool", p, true, true, false, "main"),
            s(&["Tidepool is ready at /Users/me/Tidepool. Open its Roadmap and press Generate."])
        );
        for made in [false, true] {
            assert_eq!(
                ready_lines("Tidepool", p, false, false, made, "main"),
                s(&[
                    "Tidepool is ready at /Users/me/Tidepool. Open its Roadmap and press Generate.",
                    "Before a build can run: add check commands in Tidepool's Config.",
                    "Before a build can run: add a GitHub repository as origin and push main to it.",
                ])
            );
        }
        assert_eq!(ready_lines("Tidepool", p, true, false, false, "trunk").len(), 2);
        assert_eq!(ready_lines("Tidepool", p, false, true, false, "main")[1], "Before a build can run: add check commands in Tidepool's Config.");
    }

    /// Mezkaa made the base's first commit and an origin is set, but the push
    /// was not tried (the UI test copy): the user pushes it, named by its branch.
    #[test]
    fn ready_lines_ask_to_push_a_new_base() {
        let p = Path::new("/Users/me/Tidepool");
        assert_eq!(
            ready_lines("Tidepool", p, true, true, true, "trunk"),
            s(&[
                "Tidepool is ready at /Users/me/Tidepool. Open its Roadmap and press Generate.",
                "Before a build can run: push trunk to origin (git push -u origin trunk).",
            ])
        );
        let lines = ready_lines("Tidepool", p, false, true, true, "main");
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[2], "Before a build can run: push main to origin (git push -u origin main).");
        assert_eq!(NEEDS_PUSH, "Before a build can run: push {branch} to origin (git push -u origin {branch}).");
    }

    /// Spec §15.3: after the push, a second note says what became of it.
    #[test]
    fn the_push_note_says_what_became_of_the_push() {
        assert_eq!(push_note(&FirstPush::NotTried, "main"), None);
        assert_eq!(push_note(&FirstPush::Pushed { repo: "me/tidepool".into() }, "trunk").as_deref(), Some("Pushed trunk to me/tidepool."));
        assert_eq!(
            push_note(&FirstPush::Failed { reason: "remote: Repository not found.".into() }, "main").as_deref(),
            Some("The push did not go through: remote: Repository not found.")
        );
    }

    /// A fake push that records each call and gives `answer`, checking that
    /// `Db` is free while it runs.
    fn recording_push<'a>(
        db: &'a Mutex<Connection>,
        calls: &'a Mutex<Vec<(PathBuf, String, String)>>,
        answer: Result<(), String>,
    ) -> impl Fn(&Path, &str, &str) -> Result<(), String> + 'a {
        move |root: &Path, url: &str, branch: &str| {
            assert!(db.try_lock().is_ok(), "Db is held across the push");
            calls.lock().unwrap().push((root.to_path_buf(), url.to_string(), branch.to_string()));
            answer.clone()
        }
    }

    fn last_note(db: &Mutex<Connection>, chat: i64) -> String {
        let c = db.lock().unwrap();
        chat_store::messages(&c, chat).unwrap().last().unwrap().text.clone()
    }

    /// Spec §15.3: the save that made the first commit pushes it once, to the
    /// typed URL, on the branch checked out, after the project is registered
    /// and with `Db` free; the note says so and names the branch.
    #[cfg(not(feature = "uitest"))] // the test copy never pushes
    #[test]
    fn save_pushes_the_first_commit_when_it_made_it() {
        let d = tmp("pushnote");
        let (db, chat) = db_with_brief();
        let calls = Mutex::new(Vec::new());
        let folder = d.join("Tidepool");
        let ready = |branch: &str| {
            format!(
                "Tidepool is ready at {}. Open its Roadmap and press Generate.\n\n\
                 Before a build can run: push {branch} to origin (git push -u origin {branch}).",
                folder.display()
            )
        };
        let registered = |root: &Path, url: &str, branch: &str| {
            let c = db.try_lock().expect("Db is held across the push");
            assert_eq!(db::list_groups(&c).unwrap().len(), 1, "the project is registered before the push");
            // A quit during the push still leaves the ready note, push line included.
            let before = chat_store::messages(&c, chat).unwrap();
            assert_eq!(before.last().map(|m| (m.role.as_str(), m.text.clone())), Some((chat_store::ROLE_NOTE, ready(branch))));
            drop(c);
            recording_push(&db, &calls, Ok(()))(root, url, branch)
        };
        let saved = save_from_chat(&db, chat, &Pick::New { parent: d.clone() }, &save("Tidepool", &["swift build"], Some(" https://github.com/me/tidepool ")), s(&["claude"]), 5, &id_git, &registered).unwrap();
        let branch = run_git(&folder, &s(&["rev-parse", "--abbrev-ref", "HEAD"])).unwrap();
        assert_eq!(*calls.lock().unwrap(), vec![(folder.clone(), "https://github.com/me/tidepool".to_string(), branch.clone())], "pushed once");
        // The origin is the very URL the push went to (trimmed).
        assert_eq!(crate::git::remote_url(&folder).unwrap(), calls.lock().unwrap()[0].1);
        let c = db.lock().unwrap();
        let notes: Vec<String> = chat_store::messages(&c, chat).unwrap().into_iter().filter(|m| m.role == chat_store::ROLE_NOTE).map(|m| m.text).collect();
        assert_eq!(notes, vec![ready(&branch), format!("Pushed {branch} to me/tidepool.")]);
        drop(c);
        assert!(saved.group_id > 0);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// An empty repository that already had a github.com origin: the first
    /// commit made here goes to that origin.
    #[cfg(not(feature = "uitest"))] // the test copy never pushes
    #[test]
    fn save_pushes_the_first_commit_to_an_origin_it_already_had() {
        let d = tmp("pushhad");
        run_git(&d, &s(&["init", "-q"])).unwrap();
        run_git(&d, &s(&["remote", "add", "origin", "git@github.com:me/tidepool.git"])).unwrap();
        let (db, chat) = db_with_brief();
        let calls = Mutex::new(Vec::new());
        let push = recording_push(&db, &calls, Ok(()));
        save_from_chat(&db, chat, &Pick::Existing { folder: d.clone() }, &save("Tidepool", &["swift build"], None), s(&["claude"]), 5, &id_git, &push).unwrap();
        let calls = calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].1, "git@github.com:me/tidepool.git");
        assert!(last_note(&db, chat).ends_with("to me/tidepool."), "{}", last_note(&db, chat));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A repository with history and a github.com origin: no commit is made,
    /// so nothing is pushed and the note asks for nothing.
    #[test]
    fn save_does_not_push_an_existing_history() {
        let d = tmp("pushhist");
        repo(&d);
        run_git(&d, &s(&["remote", "add", "origin", "https://github.com/a/b.git"])).unwrap();
        let (db, chat) = db_with_brief();
        save_from_chat(&db, chat, &Pick::Existing { folder: d.clone() }, &save("Tidepool", &["swift build"], None), s(&["claude"]), 5, &id_git, &never_push).unwrap();
        assert_eq!(last_note(&db, chat), format!("Tidepool is ready at {}. Open its Roadmap and press Generate.", d.display()));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A refused or failed push keeps the push line, with the reason on one
    /// line and no URL credentials; the project stays saved.
    #[cfg(not(feature = "uitest"))] // the test copy never pushes
    #[test]
    fn a_failed_push_keeps_the_push_line_with_its_reason() {
        let d = tmp("pushfail");
        let (db, chat) = db_with_brief();
        let calls = Mutex::new(Vec::new());
        let why = "To https://x-token:s3cret@github.com/me/tidepool\n ! [rejected]        main -> main (fetch first)\n\
                   error: failed to push some refs to 'https://github.com/me/tidepool'\nhint: Updates were rejected because the remote contains work\n";
        let push = recording_push(&db, &calls, Err(why.to_string()));
        let saved = save_from_chat(&db, chat, &Pick::New { parent: d.clone() }, &save("Tidepool", &["swift build"], Some("https://github.com/me/tidepool")), s(&["claude"]), 5, &id_git, &push).unwrap();
        assert_eq!(calls.lock().unwrap().len(), 1);
        let folder = d.join("Tidepool");
        let branch = run_git(&folder, &s(&["rev-parse", "--abbrev-ref", "HEAD"])).unwrap();
        let c = db.lock().unwrap();
        let notes: Vec<String> = chat_store::messages(&c, chat).unwrap().into_iter().filter(|m| m.role == chat_store::ROLE_NOTE).map(|m| m.text).collect();
        drop(c);
        assert_eq!(
            notes,
            vec![
                format!(
                    "Tidepool is ready at {}. Open its Roadmap and press Generate.\n\n\
                     Before a build can run: push {branch} to origin (git push -u origin {branch}).",
                    folder.display()
                ),
                "The push did not go through: To https://github.com/me/tidepool; ! [rejected] main -> main (fetch first); \
                 error: failed to push some refs to 'https://github.com/me/tidepool'"
                    .to_string(),
            ]
        );
        let c = db.lock().unwrap();
        assert_eq!(db::list_groups(&c).unwrap().len(), 1, "the project stays saved");
        assert_eq!(chat_store::get_chat(&c, chat).unwrap().group_id, Some(saved.group_id));
        drop(c);
        // A long reason is capped; an empty one still says something.
        assert_eq!(one_line(&"x".repeat(400)).chars().count(), REASON_CAP + 1);
        assert_eq!(one_line("\n  \nhint: only a hint\n"), "git gave no reason");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The UI test copy never pushes (`uitest::refuse_github` is the gate the
    /// save hands to [`first_push`]); the note then keeps the push line.
    #[test]
    fn the_test_copy_never_pushes() {
        let calls = Mutex::new(Vec::new());
        let db = Mutex::new(Connection::open_in_memory().unwrap());
        let push = recording_push(&db, &calls, Ok(()));
        let refused = Err(crate::uitest::GITHUB_REFUSED.to_string());
        let p = Path::new("/nowhere");
        assert_eq!(first_push(p, Some("https://github.com/me/m"), Some("main"), true, refused, &push), FirstPush::NotTried);
        assert!(calls.lock().unwrap().is_empty());
        assert_eq!(
            ready_lines("M", p, true, true, true, "main")[1],
            "Before a build can run: push main to origin (git push -u origin main)."
        );
        // Nothing is asked without a first commit, a URL or a branch either.
        assert_eq!(first_push(p, Some("https://github.com/me/m"), Some("main"), false, Ok(()), &push), FirstPush::NotTried);
        assert_eq!(first_push(p, None, Some("main"), true, Ok(()), &push), FirstPush::NotTried);
        assert_eq!(first_push(p, Some("https://github.com/me/m"), None, true, Ok(()), &push), FirstPush::NotTried);
        assert!(calls.lock().unwrap().is_empty());
        // The save hands the test copy's gate to the push.
        let src = include_str!("idea_project.rs");
        let at = src.find("pub fn save_from_chat(").unwrap();
        let body = &src[at..at + src[at..].find("\n}\n").unwrap()];
        assert!(body.contains("first_push(") && body.contains("crate::uitest::refuse_github(), push)"), "{body}");
        // And the whole save, in this build: a push only outside the test copy.
        let d = tmp("pushuitest");
        let (db, chat) = db_with_brief();
        let calls = Mutex::new(Vec::new());
        let push = recording_push(&db, &calls, Ok(()));
        save_from_chat(&db, chat, &Pick::New { parent: d.clone() }, &save("M", &[], Some("https://github.com/me/m")), s(&["claude"]), 5, &id_git, &push).unwrap();
        assert_eq!(calls.lock().unwrap().len(), usize::from(!cfg!(feature = "uitest")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_test_copy_folder_wins_over_the_pick() {
        let t = PathBuf::from("/tmp/uitest-idea");
        assert_eq!(pick_from("existing", Some("/x".into()), Some(t.clone())).unwrap(), Pick::New { parent: t.clone() });
        assert_eq!(pick_from("new", None, Some(t.clone())).unwrap(), Pick::New { parent: t });
        assert_eq!(pick_from("new", Some("/p".into()), None).unwrap(), Pick::New { parent: "/p".into() });
        assert_eq!(pick_from("existing", Some("/f".into()), None).unwrap(), Pick::Existing { folder: "/f".into() });
        assert_eq!(pick_from("new", None, None).unwrap_err(), PICK_FOLDER);
        assert_eq!(pick_from("existing", Some("  ".into()), None).unwrap_err(), PICK_FOLDER);
        assert!(pick_from("other", Some("/f".into()), None).is_err());
    }

    #[test]
    fn the_view_shows_the_card_only_while_a_brief_waits() {
        let held = IdeaSession {
            chat_id: 1,
            started_at: 1,
            ended_at: None,
            state: Default::default(),
            brief: Some(serde_json::to_value(brief()).unwrap()),
            brief_after: Some(4),
            group_id: None,
            paused_at: None,
        };
        let v = view(&held, false, None);
        assert!(v.active);
        assert_eq!(v.test_folder, None);
        assert_eq!(view(&held, false, Some("/t".into())).test_folder.as_deref(), Some("/t"));
        assert_eq!(v.card, Some(idea_brief::card(&brief())));
        assert_eq!(v.created_group, None);
        assert_eq!(view(&held, true, None).card, None, "Not yet closed it");
        let unreadable = IdeaSession { brief: Some(serde_json::json!({"name": 3})), ..held.clone() };
        assert_eq!(view(&unreadable, false, None).card, None);
        // Spec §15.2: a paused session shows no track and no card, and says it is paused.
        let paused = view(&IdeaSession { paused_at: Some(8), ..held.clone() }, false, None);
        assert!(!paused.active && paused.paused && paused.card.is_none(), "{paused:?}");
        assert!(!v.paused);
        let saved = IdeaSession { ended_at: Some(9), brief: None, group_id: Some(7), ..held };
        let v = view(&saved, false, None);
        assert!(!v.active);
        assert_eq!((v.card, v.created_group), (None, Some(7)));
    }

    // ---- the store's side ----

    fn db_with_brief() -> (Mutex<Connection>, i64) {
        let c = Connection::open_in_memory().unwrap();
        db::migrate(&c).unwrap();
        let chat = chat_store::create_chat(&c, None, 1).unwrap();
        chat_store::add_message(&c, chat.id, "user", "A disk app.", "", "complete", 2).unwrap();
        chat_store::idea_start(&c, chat.id, 3).unwrap();
        let raw = serde_json::to_value(brief()).unwrap();
        chat_store::idea_hold_brief(&c, chat.id, &raw, 1).unwrap();
        (Mutex::new(c), chat.id)
    }

    /// A git runner that proves the `Db` lock is free whenever git runs.
    fn free_db_git(db: &Mutex<Connection>) -> impl Fn(&Path, &[String]) -> Result<String, String> + '_ {
        move |cwd: &Path, args: &[String]| {
            assert!(db.try_lock().is_ok(), "Db is held across git {args:?}");
            id_git(cwd, args)
        }
    }

    #[test]
    fn a_save_registers_the_project_and_moves_the_chat() {
        let d = tmp("savechat");
        let (db, chat) = db_with_brief();
        let git = free_db_git(&db);
        let saved = save_from_chat(&db, chat, &Pick::New { parent: d.clone() }, &save("Tidepool", &[], None), s(&["claude", "codex"]), 1_796_637_900, &git, &never_push).unwrap();
        let c = db.lock().unwrap();
        let g = db::get_group(&c, saved.group_id).unwrap();
        assert_eq!((g.name.as_str(), g.kind.as_str()), ("Tidepool", "coding"));
        let folder = d.join("Tidepool");
        assert_eq!(db::group_component_paths(&c, saved.group_id).unwrap(), vec![folder.display().to_string()]);
        let chat_row = chat_store::get_chat(&c, chat).unwrap();
        assert_eq!((chat_row.group_id, chat_row.group_name.as_str()), (Some(saved.group_id), "Tidepool"));
        let sess = chat_store::idea_get(&c, chat).unwrap().unwrap();
        assert_eq!(sess.ended_at, Some(1_796_637_900), "idea mode ended");
        assert_eq!(sess.brief, None, "the held brief is removed");
        assert_eq!(sess.group_id, Some(saved.group_id));
        assert_eq!(saved.session, sess);
        let msgs = chat_store::messages(&c, chat).unwrap();
        let note = msgs.last().unwrap();
        assert_eq!(note.role, chat_store::ROLE_NOTE);
        assert_eq!(
            note.text,
            format!(
                "Tidepool is ready at {}. Open its Roadmap and press Generate.\n\n\
                 Before a build can run: add check commands in Tidepool's Config.\n\n\
                 Before a build can run: add a GitHub repository as origin and push {} to it.",
                folder.display(),
                run_git(&folder, &s(&["rev-parse", "--abbrev-ref", "HEAD"])).unwrap()
            )
        );
        assert_eq!(msgs.iter().filter(|m| m.role == chat_store::ROLE_NOTE).count(), 1, "one note");
        let bs = std::fs::read_to_string(folder.join(".mezkaa/idea/brainstorm.md")).unwrap();
        assert!(bs.contains("A disk app."), "the conversation from the store: {bs}");
        assert!(std::fs::read_to_string(folder.join(".mezkaa/idea/idea.md")).unwrap().starts_with("_Written by Mezkaa from the brainstorm of 2026-12-07._"));
        drop(c);
        // A second save finds no brief.
        let e = save_from_chat(&db, chat, &Pick::New { parent: d.clone() }, &save("Again", &[], None), s(&["claude"]), 9, &git, &never_push).unwrap_err();
        assert_eq!(e, NO_BRIEF);
        assert!(!d.join("Again").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Two presses at once: one project; the other finds the brief gone.
    #[test]
    fn two_saves_at_once_make_one_project() {
        let d = tmp("twice");
        let (db, chat) = db_with_brief();
        let results: Vec<Result<Saved, String>> = std::thread::scope(|sc| {
            let a = sc.spawn(|| save_from_chat(&db, chat, &Pick::New { parent: d.clone() }, &save("One", &[], None), s(&["claude"]), 5, &id_git, &never_push));
            let b = sc.spawn(|| save_from_chat(&db, chat, &Pick::New { parent: d.clone() }, &save("Two", &[], None), s(&["claude"]), 5, &id_git, &never_push));
            vec![a.join().unwrap(), b.join().unwrap()]
        });
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1, "{results:?}");
        assert!(results.iter().any(|r| r.as_ref().err().map(String::as_str) == Some(NO_BRIEF)));
        assert_eq!(db::list_groups(&db.lock().unwrap()).unwrap().len(), 1);
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1, "one folder made");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_failed_save_keeps_the_brief_and_idea_mode() {
        let d = tmp("savefail");
        std::fs::create_dir(d.join("Tidepool")).unwrap();
        let (db, chat) = db_with_brief();
        let git = free_db_git(&db);
        let e = save_from_chat(&db, chat, &Pick::New { parent: d.clone() }, &save("Tidepool", &[], None), s(&["claude"]), 5, &git, &never_push).unwrap_err();
        assert_eq!(e, "A folder named Tidepool already exists there.");
        let c = db.lock().unwrap();
        let sess = chat_store::idea_get(&c, chat).unwrap().unwrap();
        assert!(sess.ended_at.is_none() && sess.brief.is_some() && sess.group_id.is_none(), "{sess:?}");
        assert!(db::list_groups(&c).unwrap().is_empty(), "no project registered");
        assert_eq!(chat_store::get_chat(&c, chat).unwrap().group_id, None);
        assert!(chat_store::messages(&c, chat).unwrap().iter().all(|m| m.role != chat_store::ROLE_NOTE));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_save_without_a_held_brief_is_refused() {
        let d = tmp("nobrief");
        let c = Connection::open_in_memory().unwrap();
        db::migrate(&c).unwrap();
        let chat = chat_store::create_chat(&c, None, 1).unwrap().id;
        let db = Mutex::new(c);
        let pick = Pick::New { parent: d.clone() };
        assert_eq!(save_from_chat(&db, chat, &pick, &save("M", &[], None), s(&["claude"]), 5, &id_git, &never_push).unwrap_err(), NO_BRIEF);
        chat_store::idea_start(&db.lock().unwrap(), chat, 3).unwrap();
        assert_eq!(save_from_chat(&db, chat, &pick, &save("M", &[], None), s(&["claude"]), 5, &id_git, &never_push).unwrap_err(), NO_BRIEF);
        assert!(!d.join("M").exists());
        let _ = std::fs::remove_dir_all(&d);
    }
}
