//! Trello StorySource adapter: fetch cards from a board list and map them to
//! local Markdown stories. This module holds the pure mapping + dedup logic
//! (unit-tested here); HTTP and keychain plumbing are added in later tasks.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::board::State;
use crate::config::{BoardColumn, BoardConfig};
use crate::engine::KillHandle;
use crate::import_registry::{ImportRegistry, TrelloImportEvent};
use crate::stories;
use tauri::Emitter;

enum WriteOutcome {
    Wrote,
    Skipped,
    /// The write itself failed; the error was recorded in `errors`. Distinct from
    /// `Skipped` so callers can preserve the original counting (a write error
    /// increments neither `imported` nor `skipped` — only `errors`).
    Errored,
}

/// Write one imported story: skip if the card is already imported (by card_id)
/// or the sanitized filename already belongs to a different card; otherwise
/// write, disambiguating a per-board `idShort` collision with the shortLink.
fn write_imported_story(
    stories_dir: &str,
    card_short_link: &str,
    story_id: &str,
    card_name: &str,
    contents: &str,
    known: &HashSet<String>,
    errors: &mut Vec<String>,
) -> WriteOutcome {
    if known.contains(card_short_link) {
        return WriteOutcome::Skipped;
    }
    let sanitize = |s: &str| -> String {
        s.chars()
            .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
            .collect()
    };
    let mut file = Path::new(stories_dir).join(format!("{}.md", sanitize(story_id)));
    if file.exists() {
        // This card is new (it passed the card_id dedup above), but its filename
        // collides: `story_id` comes from the project's counter, yet a file the
        // counter does not count (one without a story's frontmatter, or whose id
        // differs from its name) can already own that name. Disambiguate with the
        // globally-unique shortLink so the new card is imported instead of
        // silently dropped.
        let uniq = Path::new(stories_dir)
            .join(format!("{}.md", sanitize(&format!("{story_id}-{card_short_link}"))));
        if uniq.exists() {
            // Even the disambiguated name exists → nothing genuinely new to write.
            return WriteOutcome::Skipped;
        }
        file = uniq;
    }
    match fs::write(&file, contents) {
        Ok(()) => WriteOutcome::Wrote,
        Err(e) => {
            errors.push(format!("{card_name}: {e}"));
            WriteOutcome::Errored
        }
    }
}

#[derive(Deserialize, Debug, Clone, Default)]
pub struct TrelloLabel {
    #[serde(default)]
    pub name: String,
    /// Trello colour name (`green`, `blue`, …); `null` for a colourless label.
    #[serde(default)]
    pub color: Option<String>,
}

/// The story label for a Trello label: its trimmed name, or `color:<color>` for
/// an unnamed coloured label, or `None` for an unnamed colourless one.
pub fn label_entry(l: &TrelloLabel) -> Option<String> {
    let name = l.name.trim();
    if !name.is_empty() {
        return Some(name.to_string());
    }
    label_color(l).map(|c| format!("color:{c}"))
}

/// A label's colour, treating an empty string like no colour.
fn label_color(l: &TrelloLabel) -> Option<&str> {
    l.color.as_deref().map(str::trim).filter(|c| !c.is_empty())
}

/// Overwrite `fm.labels` (card order) and `fm.label_colors` from the card's
/// labels, so a story mirrors its card's current labels and their colours.
pub fn apply_card_labels(fm: &mut stories::Frontmatter, card: &TrelloCard) {
    fm.labels.clear();
    fm.label_colors.clear();
    for l in &card.labels {
        let Some(entry) = label_entry(l) else { continue };
        if let Some(c) = label_color(l) {
            fm.label_colors.insert(entry.clone(), c.to_string());
        }
        fm.labels.push(entry);
    }
}

#[derive(Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct TrelloCheckItem {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub state: String, // "complete" | "incomplete"
}

#[derive(Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct TrelloChecklist {
    #[serde(default)]
    pub check_items: Vec<TrelloCheckItem>,
}

#[derive(Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct TrelloAttachment {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub name: String,
}

#[derive(Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct TrelloCard {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub desc: String,
    #[serde(default)]
    pub id_short: i64,
    #[serde(default)]
    pub short_link: String,
    #[serde(default)]
    pub short_url: String,
    #[serde(default)]
    pub labels: Vec<TrelloLabel>,
    #[serde(default)]
    pub checklists: Vec<TrelloChecklist>,
    #[serde(default)]
    pub attachments: Vec<TrelloAttachment>,
    /// The id of the list the card sits in.
    #[serde(default)]
    pub id_list: String,
}

/// Double-quote a YAML scalar, escaping `\` and `"`. Keeps card names with
/// colons/quotes valid in frontmatter.
pub(crate) fn yaml_scalar(s: &str) -> String {
    let escaped = s.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

fn infer_type(labels: &[String]) -> Option<String> {
    for l in labels {
        match l.to_ascii_lowercase().as_str() {
            "bug" | "chore" | "refactor" | "api" | "ui" | "feature" => return Some(l.to_ascii_lowercase()),
            _ => {}
        }
    }
    None
}

fn infer_priority(labels: &[String]) -> Option<String> {
    for l in labels {
        let u = l.to_ascii_uppercase();
        if ["P0", "P1", "P2", "P3"].contains(&u.as_str()) {
            return Some(u);
        }
    }
    None
}

/// The state of the card's list; a list that is not a column is Backlog.
fn state_of_card(card: &TrelloCard, columns: &[BoardColumn]) -> State {
    columns
        .iter()
        .find(|c| c.id == card.id_list)
        .map(|c| State::from_key(&c.state))
        .unwrap_or(State::Backlog)
}

/// Map one Trello card to its full Markdown, with the given story id, the status of
/// `state` and `column: <list id>` (left out when the card has no list). Pure, no I/O.
pub fn card_to_story(card: &TrelloCard, component: &str, id: &str, state: State) -> String {
    // Type/priority come from label names only (never a `color:` key).
    let names: Vec<String> = card
        .labels
        .iter()
        .map(|l| l.name.trim().to_string())
        .filter(|n| !n.is_empty())
        .collect();
    let story_type = infer_type(&names).unwrap_or_else(|| "feature".into());
    let priority = infer_priority(&names).unwrap_or_else(|| "P2".into());
    let mut label_fm = stories::Frontmatter::default();
    apply_card_labels(&mut label_fm, card);
    let labels = label_fm.labels;

    let mut fm = String::new();
    fm.push_str("---\n");
    fm.push_str(&format!("id: {id}\n"));
    fm.push_str(&format!("title: {}\n", yaml_scalar(card.name.trim())));
    fm.push_str(&format!("type: {story_type}\n"));
    fm.push_str(&format!("component: [{}]\n", yaml_scalar(component)));
    fm.push_str(&format!("priority: {priority}\n"));
    fm.push_str(&format!("status: {}\n", state.status()));
    if !card.id_list.is_empty() {
        fm.push_str(&format!("column: {}\n", yaml_scalar(&card.id_list)));
    }
    if !labels.is_empty() {
        let joined = labels.iter().map(|l| yaml_scalar(l)).collect::<Vec<_>>().join(", ");
        fm.push_str(&format!("labels: [{joined}]\n"));
    }
    if !label_fm.label_colors.is_empty() {
        fm.push_str("label_colors:\n");
        for (label, color) in &label_fm.label_colors {
            fm.push_str(&format!("  {}: {}\n", yaml_scalar(label), yaml_scalar(color)));
        }
    }
    fm.push_str("source:\n");
    fm.push_str("  platform: trello\n");
    fm.push_str(&format!("  card_id: {}\n", yaml_scalar(&card.short_link)));
    if !card.short_url.is_empty() {
        fm.push_str(&format!("  url: {}\n", yaml_scalar(&card.short_url)));
    }
    fm.push_str("---\n\n");

    let mut body = String::new();
    if !card.desc.trim().is_empty() {
        body.push_str(card.desc.trim());
        body.push_str("\n\n");
    }
    let mut ac = String::new();
    for cl in &card.checklists {
        for it in &cl.check_items {
            let mark = if it.state == "complete" { "x" } else { " " };
            ac.push_str(&format!("- [{mark}] {}\n", it.name.trim()));
        }
    }
    if !ac.is_empty() {
        body.push_str("## Acceptance Criteria\n");
        body.push_str(&ac);
    }

    format!("{fm}{}\n", body.trim_end())
}

/// Card ids (`source.card_id`) already present as local stories in `stories_dir`.
/// Used to skip re-importing a card. A missing/unreadable dir yields an empty set.
pub fn existing_card_ids(stories_dir: &str) -> HashSet<String> {
    let mut set = HashSet::new();
    if let Ok(stories) = stories::parse_stories(stories_dir.to_string()) {
        for s in stories {
            if let Some(src) = s.frontmatter.source {
                if !src.card_id.is_empty() {
                    set.insert(src.card_id);
                }
            }
        }
    }
    set
}

const ACCT_KEY: &str = "trello.key";
const ACCT_TOKEN: &str = "trello.token";

fn entry(account: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new(crate::uitest::KEYRING_SERVICE, account).map_err(|e| format!("keychain error: {e}"))
}

/// Store the Trello API key + token in the OS keychain.
pub fn store_creds(key: &str, token: &str) -> Result<(), String> {
    entry(ACCT_KEY)?.set_password(key).map_err(|e| format!("keychain write failed: {e}"))?;
    entry(ACCT_TOKEN)?.set_password(token).map_err(|e| format!("keychain write failed: {e}"))?;
    Ok(())
}

/// Load `(key, token)` from the keychain, or `None` if not connected.
pub fn load_creds() -> Result<Option<(String, String)>, String> {
    let key = match entry(ACCT_KEY)?.get_password() {
        Ok(k) => k,
        Err(keyring::Error::NoEntry) => return Ok(None),
        Err(e) => return Err(format!("keychain read failed: {e}")),
    };
    let token = match entry(ACCT_TOKEN)?.get_password() {
        Ok(t) => t,
        Err(keyring::Error::NoEntry) => return Ok(None),
        Err(e) => return Err(format!("keychain read failed: {e}")),
    };
    Ok(Some((key, token)))
}

/// Remove both keychain entries. Missing entries are not an error.
pub fn clear_creds() -> Result<(), String> {
    for acct in [ACCT_KEY, ACCT_TOKEN] {
        match entry(acct)?.delete_password() {
            Ok(()) | Err(keyring::Error::NoEntry) => {}
            Err(e) => return Err(format!("keychain delete failed: {e}")),
        }
    }
    Ok(())
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct TrelloNamed {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
}

/// A board plus its resolved workspace (organization) display name, so the UI can
/// group boards and tell same-named boards in different workspaces apart. `workspace`
/// is filled in by `boards()` (not returned by Trello directly).
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct TrelloBoard {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub id_organization: Option<String>,
    #[serde(default)]
    pub workspace: String,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct TrelloOrg {
    #[serde(default)]
    id: String,
    #[serde(default)]
    display_name: String,
}

#[derive(Deserialize, Default)]
struct TrelloMember {
    #[serde(default, rename = "fullName")]
    full_name: String,
}

/// GET `https://api.trello.com/1/{path}` with auth query params, decode JSON.
/// `path` may already contain a `?` query; auth is appended with the right sep.
fn get_json<T: DeserializeOwned>(path: &str, key: &str, token: &str) -> Result<T, String> {
    let sep = if path.contains('?') { '&' } else { '?' };
    let url = format!("https://api.trello.com/1/{path}{sep}key={key}&token={token}");
    match ureq::get(&url).call() {
        Ok(resp) => resp.into_json::<T>().map_err(|e| format!("Trello response parse error: {e}")),
        Err(ureq::Error::Status(401, _)) => Err("Invalid Trello key or token".into()),
        Err(ureq::Error::Status(429, _)) => Err("Trello rate limit reached — try again shortly".into()),
        Err(ureq::Error::Status(code, _)) => Err(format!("Trello API error (HTTP {code})")),
        Err(ureq::Error::Transport(t)) => Err(format!("network error reaching Trello: {}", t.kind())),
    }
}

/// Validate creds and return the member's display name (`GET /members/me`).
pub fn member_name(key: &str, token: &str) -> Result<String, String> {
    let me: TrelloMember = get_json("members/me?fields=fullName", key, token)?;
    Ok(if me.full_name.is_empty() { "Trello user".into() } else { me.full_name })
}

pub fn boards(key: &str, token: &str) -> Result<Vec<TrelloBoard>, String> {
    let mut boards: Vec<TrelloBoard> =
        // filter=open excludes archived/closed boards (the API default `all` returns
        // them, and they come back workspace-stripped — surfacing as phantom entries).
        get_json("members/me/boards?filter=open&fields=name,idOrganization", key, token)?;
    let orgs: Vec<TrelloOrg> = get_json("members/me/organizations?fields=displayName", key, token)?;
    for b in &mut boards {
        b.workspace = match &b.id_organization {
            Some(org_id) if !org_id.is_empty() => orgs
                .iter()
                .find(|o| &o.id == org_id)
                .map(|o| o.display_name.clone())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "Other workspace".into()),
            _ => "Personal".into(),
        };
    }
    Ok(boards)
}

pub fn lists(board_id: &str, key: &str, token: &str) -> Result<Vec<TrelloNamed>, String> {
    get_json(&format!("boards/{board_id}/lists?fields=name"), key, token)
}

pub fn cards(list_id: &str, key: &str, token: &str) -> Result<Vec<TrelloCard>, String> {
    // `checklists=all` embeds checklists; `attachments=true` + `attachment_fields`
    // embed link attachments (where Figma URLs usually live); `fields` limits the rest.
    get_json(
        &format!("lists/{list_id}/cards?checklists=all&attachments=true&attachment_fields=name,url&fields=name,desc,idShort,shortLink,shortUrl,labels,idList"),
        key,
        token,
    )
}

#[derive(Serialize)]
pub struct ConnectResult {
    pub member: String,
}

#[derive(Serialize)]
pub struct TrelloStatus {
    pub connected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub member: Option<String>,
}

#[derive(Serialize)]
pub struct ImportStarted {
    pub import_id: String,
}

fn creds_or_err() -> Result<(String, String), String> {
    load_creds()?.ok_or_else(|| "Not connected to Trello".to_string())
}

#[tauri::command]
pub fn trello_connect(key: String, token: String) -> Result<ConnectResult, String> {
    let member = member_name(&key, &token)?; // validates before storing
    store_creds(&key, &token)?;
    Ok(ConnectResult { member })
}

#[tauri::command]
pub fn trello_status() -> Result<TrelloStatus, String> {
    match load_creds()? {
        Some((key, token)) => {
            // Report connected without failing on a network hiccup; member is best-effort.
            let member = member_name(&key, &token).ok();
            Ok(TrelloStatus { connected: true, member })
        }
        None => Ok(TrelloStatus { connected: false, member: None }),
    }
}

#[tauri::command]
pub fn trello_disconnect() -> Result<(), String> {
    clear_creds()
}

#[tauri::command]
pub fn trello_boards() -> Result<Vec<TrelloBoard>, String> {
    let (key, token) = creds_or_err()?;
    boards(&key, &token)
}

/// One list of a board with Mezkaa's guess of the state its name suggests.
#[derive(Clone, Debug, Serialize)]
pub struct TrelloListGuess {
    pub id: String,
    pub name: String,
    /// A `State` key.
    pub state: String,
}

#[tauri::command]
pub fn trello_lists(board_id: String) -> Result<Vec<TrelloListGuess>, String> {
    let (key, token) = creds_or_err()?;
    Ok(lists(&board_id, &key, &token)?
        .into_iter()
        .map(|l| TrelloListGuess { state: crate::board::guess_state(&l.name).key().to_string(), id: l.id, name: l.name })
        .collect())
}

/// One list of the board as the screen shows it.
#[derive(Clone, Debug, Deserialize)]
pub struct ImportColumn {
    pub id: String,
    pub name: String,
    pub state: String,
}

/// The board to save: one column per entry, in order, the state normalised through `State::from_key`.
pub fn board_from_import(board_id: &str, board_name: &str, columns: &[ImportColumn]) -> Result<BoardConfig, String> {
    if board_id.trim().is_empty() {
        return Err("Pick a board.".to_string());
    }
    if columns.is_empty() {
        return Err("This board has no lists.".to_string());
    }
    Ok(BoardConfig {
        source: "trello".to_string(),
        source_board_id: board_id.trim().to_string(),
        source_board: board_name.trim().to_string(),
        columns: columns
            .iter()
            .map(|c| BoardColumn { id: c.id.clone(), name: c.name.clone(), state: State::from_key(&c.state).key().to_string() })
            .collect(),
    })
}

/// Load the component's config, set its `board` and `story_source.kind = "markdown"`, save.
/// The config must exist (its load error is returned as is); nothing is written on an error.
fn save_board(root: &Path, board: &BoardConfig) -> Result<(), String> {
    let mut cfg = crate::config::load(root)?;
    cfg.board = Some(board.clone());
    cfg.story_source.kind = "markdown".to_string();
    crate::config::save(root, &cfg)
}

/// The cards of every list in `list_ids`, in that order, through `fetch` (one call per list).
/// A list that fails stops the whole read: Err("Trello list {id}: {error}").
/// A card whose `short_link` was already seen in an earlier list is left out.
/// Err("Pick at least one Trello list to import") when `list_ids` has no non-blank id.
fn cards_of_lists(
    list_ids: &[String],
    fetch: &dyn Fn(&str) -> Result<Vec<TrelloCard>, String>,
) -> Result<Vec<TrelloCard>, String> {
    let ids: Vec<&str> = list_ids.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
    if ids.is_empty() {
        return Err("Pick at least one Trello list to import".to_string());
    }
    let mut seen: HashSet<String> = HashSet::new();
    let mut seen_lists: HashSet<&str> = HashSet::new();
    let mut out = Vec::new();
    for id in ids {
        if !seen_lists.insert(id) {
            continue;
        }
        let list = fetch(id).map_err(|e| format!("Trello list {id}: {e}"))?;
        for c in list {
            if c.short_link.is_empty() || seen.insert(c.short_link.clone()) {
                out.push(c);
            }
        }
    }
    Ok(out)
}

/// Static inputs the per-card loop needs beyond the cards themselves.
pub struct ImportCtx<'a> {
    pub stories_dir: &'a str,
    pub component: &'a str,
    pub cwd: &'a Path,
    /// Resolved Intake engine, or `None` ⇒ no engine (mechanical + flag).
    pub intake_engine: Option<&'a crate::roles::RoleBinding>,
    /// The board's columns: a card's list gives its state.
    pub columns: &'a [BoardColumn],
}

/// Run the import over `cards`, emitting a `TrelloImportEvent` snapshot at the
/// start and after each card, and a terminal `done`/`cancelled` event. Pure over
/// its callbacks so it is unit-tested without Tauri/engines:
/// - `is_cancelled` — checked before each card and again after the engine call.
/// - `register_kill` — passed as the engine child's `on_spawn` so a supervisor
///   can force-kill the in-flight enhancement.
/// - `emit` — receives each snapshot (production wiring both stores it in the
///   registry and `app.emit`s it).
///
/// A cancel discovered *after* the engine call breaks BEFORE writing, so the
/// interrupted card produces no file. Per-card parse/render errors are recorded
/// and skipped; they never abort the batch.
#[allow(clippy::too_many_arguments)]
pub fn run_import_loop(
    import_id: &str,
    cards: &[TrelloCard],
    ctx: &ImportCtx,
    runner: &dyn crate::engine::EngineRunner,
    known: &HashSet<String>,
    next_id: &mut dyn FnMut() -> Result<String, String>,
    is_cancelled: &dyn Fn() -> bool,
    register_kill: &mut dyn FnMut(KillHandle),
    emit: &mut dyn FnMut(&TrelloImportEvent),
) -> TrelloImportEvent {
    let mut ev = TrelloImportEvent::new(import_id, cards.len() as u32);
    emit(&ev); // initial snapshot so the bar appears at 0/total immediately

    for card in cards {
        if is_cancelled() {
            ev.kind = "cancelled".into();
            ev.current_card = None;
            emit(&ev);
            return ev;
        }
        ev.current_card = Some(card.name.clone());
        ev.kind = "progress".into();

        // Dedup before any costly work.
        if known.contains(&card.short_link) {
            ev.skipped += 1;
            ev.processed += 1;
            ev.current_card = None;
            emit(&ev);
            continue;
        }

        // Name the card before the engine runs: an enhancement can take
        // minutes, and until it ends no other snapshot is sent.
        if ctx.intake_engine.is_some() {
            emit(&ev);
        }

        let state = state_of_card(card, ctx.columns);
        // The id from the project's counter, taken only for a card that is new.
        let story_id = match next_id() {
            Ok(id) => id,
            Err(e) => {
                ev.errors.push(format!("{}: {e}", card.name));
                ev.processed += 1;
                ev.current_card = None;
                emit(&ev);
                continue;
            }
        };
        let mechanical = card_to_story(card, ctx.component, &story_id, state);
        let links = crate::intake::extract_links(&card.desc, &card.attachments);

        let (mut fm, body, mut extra_reason, enhanced_ok) = match ctx.intake_engine {
            None => match stories::parse_story_str(&mechanical) {
                Ok(ps) => (ps.frontmatter, ps.body, Some("enhancement-unavailable".to_string()), false),
                Err(e) => {
                    ev.errors.push(format!("{}: {e}", card.name));
                    ev.processed += 1;
                    ev.current_card = None;
                    emit(&ev);
                    continue;
                }
            },
            Some(bind) => match crate::intake::enhance_card(
                runner, &bind.engine, &bind.model, ctx.cwd, card, &links, ctx.component, register_kill,
            ) {
                crate::intake::EnhanceOutcome::Enhanced(ps) => (ps.frontmatter, ps.body, None, true),
                crate::intake::EnhanceOutcome::Fallback(reason) => {
                    // A cancel that killed the child lands here as a failure — do
                    // NOT write a fallback for a cancelled card.
                    if is_cancelled() {
                        ev.kind = "cancelled".into();
                        ev.current_card = None;
                        emit(&ev);
                        return ev;
                    }
                    match stories::parse_story_str(&mechanical) {
                        Ok(ps) => (ps.frontmatter, ps.body, Some(reason), false),
                        Err(e) => {
                            ev.errors.push(format!("{}: {e}", card.name));
                            ev.processed += 1;
                            ev.current_card = None;
                            emit(&ev);
                            continue;
                        }
                    }
                }
            },
        };

        // Field integrity: code owns id / component / source.
        fm.id = story_id.clone();
        fm.component = vec![ctx.component.to_string()];
        // Design links are the user's alone: an engine's frontmatter never carries them.
        if let Some(d) = fm.design.as_mut() {
            d.links.clear();
        }
        fm.source = Some(stories::StorySource {
            platform: "trello".into(),
            card_id: card.short_link.clone(),
            url: if card.short_url.is_empty() { None } else { Some(card.short_url.clone()) },
        });

        let mut flags = crate::intake::red_flags(&fm, &body);
        if let Some(r) = extra_reason.take() {
            if !flags.contains(&r) {
                flags.push(r);
            }
        }
        // Red flags block a story only in Ready; any other state keeps its own status.
        let is_blocked = state == State::Ready && !flags.is_empty();
        fm.status = Some(if is_blocked { "blocked".into() } else { state.status().into() });
        fm.blocked_reasons = if is_blocked { flags } else { Vec::new() };
        fm.column = if card.id_list.is_empty() { None } else { Some(card.id_list.clone()) };

        let contents = match stories::render_story(&fm, &body) {
            Ok(c) => c,
            Err(e) => {
                ev.errors.push(format!("{}: {e}", card.name));
                ev.processed += 1;
                ev.current_card = None;
                emit(&ev);
                continue;
            }
        };

        match write_imported_story(ctx.stories_dir, &card.short_link, &story_id, &card.name, &contents, known, &mut ev.errors) {
            WriteOutcome::Wrote => {
                ev.imported += 1;
                if enhanced_ok { ev.enhanced += 1; } else { ev.fell_back += 1; }
                if is_blocked { ev.flagged += 1; }
            }
            WriteOutcome::Skipped => ev.skipped += 1,
            WriteOutcome::Errored => {}
        }
        ev.processed += 1;
        ev.current_card = None;
        emit(&ev);
    }

    ev.kind = "done".into();
    ev.current_card = None;
    emit(&ev);
    ev
}

/// Save the component's board, then import the cards of the ticked lists into its stories
/// dir on a background thread. Returns an `import_id`; progress streams on the
/// `trello-import-progress` channel and is queryable via `get_import_status`.
///
/// Order, and where each step can fail (nothing is written before the save):
/// a UI test copy refusing an enhancing import (`uitest::refuse_run`);
/// credentials; the component's project (`db::group_of_component`), whose counter
/// (`crate::reserve_id`) gives each new card's id on the thread; `board_from_import`; the cards of `list_ids` (none ticked: no fetch);
/// the component's config load; the stories dir; the Intake engine; the import slot;
/// then the save of `board` and `story_source.kind = "markdown"`; then the thread.
/// A failing save frees the slot. The thread never ends with an `error` event.
/// The app-wide working line's guard is taken right after the test copy's refusal and held
/// by the thread, so any refusal above drops it at once.
/// Run off the main thread (`async`, on Tauri's runtime), so the window, the working line
/// included, repaints during the card fetch.
#[tauri::command(async)]
#[allow(clippy::too_many_arguments)]
pub fn trello_import(
    board_id: String,
    board_name: String,
    columns: Vec<ImportColumn>,
    list_ids: Vec<String>,
    component_path: String,
    component: String,
    enhance: bool,
    app: tauri::AppHandle,
) -> Result<ImportStarted, String> {
    // No import starts while an update installs, with or without enhance.
    crate::update_gate::refuse()?;
    // The Intake engine runs only when enhancing; a UI test copy refuses that.
    if enhance {
        crate::uitest::refuse_run()?;
    }
    use tauri::Manager;
    // The line shows from here (the card fetch below included) until the thread ends.
    let busy_guard = crate::busy(&app, crate::busy::BusyKind::Trello, Some(&crate::chat_turn::folder_name(component_path.trim())));

    let (key, token) = creds_or_err()?;
    let group_id = {
        let db = app.state::<crate::db::Db>();
        let conn = db.0.lock().map_err(|e| e.to_string())?;
        crate::db::group_of_component(&conn, component_path.trim())?
    }
    .ok_or_else(|| "This component is not in a project; add it to one first.".to_string())?;
    // A pending key rename refuses (project keys spec §4.4): the import creates tickets.
    crate::keys_pending_for(&app, component_path.trim())?;
    let board = board_from_import(&board_id, &board_name, &columns)?;
    let ticked: Vec<String> = list_ids.into_iter().filter(|id| !id.trim().is_empty()).collect();
    let cards = if ticked.is_empty() {
        Vec::new()
    } else {
        cards_of_lists(&ticked, &|id| cards(id, &key, &token))?
    };

    let root = Path::new(component_path.trim());
    let cfg = crate::config::load(root)?;
    let stories_dir = crate::config::stories_path(root).display().to_string();
    fs::create_dir_all(&stories_dir).map_err(|e| format!("cannot create stories dir: {e}"))?;

    // Resolve the Intake engine once (None ⇒ mechanical + flag when enhancing).
    let intake_engine = if enhance {
        let db = app.state::<crate::db::Db>();
        let conn = db.0.lock().map_err(|e| e.to_string())?;
        let global = crate::engine_roles::load(&conn)?;
        // The installed engines the roles name, as the brief and a run use (not live-probed:
        // a probe would hold up the import; the Intake call falls back to the plain story).
        let available = crate::installed_role_engines(&global, &cfg.orchestrator, &crate::engine::available_engines());
        let r = crate::engine_roles::resolve_orchestrator_munazir(&global, &cfg.orchestrator, &available);
        crate::roles::intake_from_roles(&r)
    } else {
        None
    };

    let registry = app.state::<ImportRegistry>().clone_handle();
    let import_id = registry.start(cards.len() as u32)?;
    if let Err(e) = save_board(root, &board) {
        registry.finish(&import_id);
        return Err(e);
    }
    // --- background thread: run the loop, stream + store snapshots ---
    let app_thread = app.clone();
    let id_thread = import_id.clone();
    std::thread::spawn(move || {
        let _busy = busy_guard;
        let reg = app_thread.state::<ImportRegistry>().clone_handle();
        let stories_dir = stories_dir; // moved in
        let component = component;
        let cpath = component_path.clone();
        let known = existing_card_ids(&stories_dir);
        let app_ids = app_thread.clone();
        let mut next_id = move || crate::reserve_id(&app_ids, group_id);
        let runner = crate::engine::CliRunner;

        // emit sink: store the snapshot in the registry AND stream it to the UI.
        let reg_emit = reg.clone_handle();
        let app_emit = app_thread.clone();
        let mut emit = move |ev: &TrelloImportEvent| {
            reg_emit.publish(ev.clone());
            let _ = app_emit.emit("trello-import-progress", ev.clone());
        };

        let reg_cancel = reg.clone_handle();
        let id_cancel = id_thread.clone();
        let is_cancelled = move || reg_cancel.is_cancelled(&id_cancel);

        let reg_kill = reg.clone_handle();
        let id_kill = id_thread.clone();
        let mut register_kill = move |kh: crate::engine::KillHandle| reg_kill.set_kill(&id_kill, kh);

        if enhance {
            let ctx = ImportCtx {
                stories_dir: &stories_dir,
                component: &component,
                cwd: Path::new(&cpath),
                intake_engine: intake_engine.as_ref(),
                columns: &board.columns,
            };
            let _ = run_import_loop(
                &id_thread, &cards, &ctx, &runner, &known, &mut next_id,
                &is_cancelled, &mut register_kill, &mut emit,
            );
        } else {
            // Toggle-off: the mechanical mapping, written verbatim, with progress events.
            run_mechanical_import(
                &id_thread, &cards, &board.columns, &stories_dir, &component, &known, &mut next_id,
                &is_cancelled, &mut emit,
            );
        }

        reg.finish(&id_thread);
    });

    Ok(ImportStarted { import_id })
}

/// Toggle-off import: the pre-async mechanical path, now emitting progress. Uses
/// `card_to_story` + verbatim write so output is identical to before.
#[allow(clippy::too_many_arguments)]
fn run_mechanical_import(
    import_id: &str,
    cards: &[TrelloCard],
    columns: &[BoardColumn],
    stories_dir: &str,
    component: &str,
    known: &HashSet<String>,
    next_id: &mut dyn FnMut() -> Result<String, String>,
    is_cancelled: &dyn Fn() -> bool,
    emit: &mut dyn FnMut(&TrelloImportEvent),
) {
    let mut ev = TrelloImportEvent::new(import_id, cards.len() as u32);
    emit(&ev);
    for card in cards {
        if is_cancelled() {
            ev.kind = "cancelled".into();
            emit(&ev);
            return;
        }
        if known.contains(&card.short_link) {
            ev.skipped += 1;
            ev.processed += 1;
            ev.kind = "progress".into();
            emit(&ev);
            continue;
        }
        let id = match next_id() {
            Ok(id) => id,
            Err(e) => {
                ev.errors.push(format!("{}: {e}", card.name));
                ev.processed += 1;
                ev.kind = "progress".into();
                emit(&ev);
                continue;
            }
        };
        let contents = card_to_story(card, component, &id, state_of_card(card, columns));
        match write_imported_story(stories_dir, &card.short_link, &id, &card.name, &contents, known, &mut ev.errors) {
            WriteOutcome::Wrote => ev.imported += 1,
            WriteOutcome::Skipped => ev.skipped += 1,
            WriteOutcome::Errored => {}
        }
        ev.processed += 1;
        ev.kind = "progress".into();
        emit(&ev);
    }
    ev.kind = "done".into();
    emit(&ev);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::State;
    use crate::config::BoardColumn;

    fn link_card(link: &str) -> TrelloCard {
        TrelloCard { short_link: link.into(), ..Default::default() }
    }

    #[test]
    fn cards_of_lists_concatenates_in_order_and_dedupes() {
        let fetch = |id: &str| -> Result<Vec<TrelloCard>, String> {
            Ok(match id {
                "l1" => vec![link_card("a"), link_card("b")],
                _ => vec![link_card("b"), link_card("c")],
            })
        };
        let got = cards_of_lists(&["l1".into(), "l2".into()], &fetch).unwrap();
        let links: Vec<&str> = got.iter().map(|c| c.short_link.as_str()).collect();
        assert_eq!(links, ["a", "b", "c"]);
    }

    #[test]
    fn cards_of_lists_fetches_a_repeated_list_id_once() {
        let calls = std::cell::RefCell::new(Vec::new());
        let fetch = |id: &str| -> Result<Vec<TrelloCard>, String> {
            calls.borrow_mut().push(id.to_string());
            Ok(vec![link_card(id)])
        };
        cards_of_lists(&["l1".into(), " l1 ".into(), "l2".into()], &fetch).unwrap();
        assert_eq!(*calls.borrow(), ["l1", "l2"]);
    }

    #[test]
    fn cards_of_lists_a_failing_list_stops_and_names_it() {
        let calls = std::cell::RefCell::new(Vec::new());
        let fetch = |id: &str| -> Result<Vec<TrelloCard>, String> {
            calls.borrow_mut().push(id.to_string());
            if id == "l2" { Err("boom".into()) } else { Ok(vec![link_card("a")]) }
        };
        let err = cards_of_lists(&["l1".into(), "l2".into()], &fetch).unwrap_err();
        assert!(err.contains("l2") && err.contains("boom"), "{err}");
        assert_eq!(*calls.borrow(), ["l1", "l2"]);
    }

    #[test]
    fn cards_of_lists_needs_a_non_blank_id() {
        let calls = std::cell::Cell::new(0);
        let fetch = |_: &str| -> Result<Vec<TrelloCard>, String> {
            calls.set(calls.get() + 1);
            Ok(vec![])
        };
        for ids in [vec![], vec!["  ".to_string()]] {
            let err = cards_of_lists(&ids, &fetch).unwrap_err();
            assert_eq!(err, "Pick at least one Trello list to import");
        }
        assert_eq!(calls.get(), 0);
    }

    fn card(name: &str, desc: &str) -> TrelloCard {
        TrelloCard {
            id: "raw".into(),
            name: name.into(),
            desc: desc.into(),
            id_short: 42,
            short_link: "abc123".into(),
            short_url: "https://trello.com/c/abc123".into(),
            ..Default::default()
        }
    }

    #[test]
    fn maps_basic_card_to_story() {
        let md = card_to_story(&card("Build screen", "Some desc"), "lumen-cmp", "STORY-42", State::Ready);
        assert!(md.contains("id: STORY-42\n"));
        assert!(!md.contains("column:"), "a card with no list has no column line");
        assert!(md.contains("title: \"Build screen\"\n"));
        assert!(md.contains("component: [\"lumen-cmp\"]\n"));
        assert!(md.contains("status: ready\n"));
        assert!(md.contains("type: feature\n"));
        assert!(md.contains("priority: P2\n"));
        assert!(md.contains("card_id: \"abc123\""));
        assert!(md.contains("Some desc"));
    }

    #[test]
    fn labels_drive_type_and_priority_and_checklists_become_criteria() {
        let mut c = card("Fix crash", "");
        c.labels = vec![TrelloLabel { name: "bug".into(), color: None }, TrelloLabel { name: "P1".into(), color: None }];
        c.checklists = vec![TrelloChecklist {
            check_items: vec![
                TrelloCheckItem { name: "done item".into(), state: "complete".into() },
                TrelloCheckItem { name: "todo item".into(), state: "incomplete".into() },
            ],
        }];
        let md = card_to_story(&c, "cmp", "STORY-42", State::Ready);
        assert!(md.contains("type: bug\n"));
        assert!(md.contains("priority: P1\n"));
        assert!(md.contains("labels: [\"bug\", \"P1\"]\n"));
        assert!(md.contains("## Acceptance Criteria\n"));
        assert!(md.contains("- [x] done item\n"));
        assert!(md.contains("- [ ] todo item\n"));
    }

    #[test]
    fn unnamed_labels_become_color_keys_and_colors_are_recorded() {
        let mut c = TrelloCard::default();
        c.id_short = 7;
        c.short_link = "abc".into();
        c.name = "Card".into();
        c.labels = vec![
            TrelloLabel { name: "Destinations".into(), color: Some("blue".into()) },
            TrelloLabel { name: "".into(), color: Some("green".into()) },
            TrelloLabel { name: "".into(), color: None },
        ];
        let md = card_to_story(&c, "cmp", "STORY-7", State::Ready);
        let s = crate::stories::parse_story_str(&md).unwrap();
        assert_eq!(s.frontmatter.labels, vec!["Destinations", "color:green"]);
        assert_eq!(s.frontmatter.label_colors.get("Destinations").map(String::as_str), Some("blue"));
        assert_eq!(s.frontmatter.label_colors.get("color:green").map(String::as_str), Some("green"));
    }

    #[test]
    fn apply_card_labels_overwrites_labels_and_colors() {
        let mut fm = crate::stories::Frontmatter::default();
        fm.labels = vec!["old".into()];
        let mut c = TrelloCard::default();
        c.labels = vec![TrelloLabel { name: "postponed".into(), color: Some("red".into()) }];
        apply_card_labels(&mut fm, &c);
        assert_eq!(fm.labels, vec!["postponed"]);
        assert_eq!(fm.label_colors.get("postponed").map(String::as_str), Some("red"));
    }

    #[test]
    fn title_with_colon_is_quoted_and_parses() {
        let md = card_to_story(&card("Screen: list view", ""), "cmp", "STORY-42", State::Ready);
        assert!(md.contains("title: \"Screen: list view\"\n"));
    }

    // No `tempfile` crate in this project — use a homegrown temp dir like the
    // other test modules (stories.rs `temp_dir`, config.rs `tmp`).
    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("mezkaa_trello_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn existing_card_ids_collects_source_ids() {
        let dir = temp_dir("dedup");
        std::fs::write(
            dir.join("x.md"),
            "---\nid: STORY-1\ntitle: T\nsource:\n  platform: trello\n  card_id: keepme\n---\nb\n",
        )
        .unwrap();
        let set = existing_card_ids(&dir.display().to_string());
        assert!(set.contains("keepme"));
        assert_eq!(set.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn card_deserializes_attachments() {
        let json = r#"{"name":"C","desc":"","idShort":5,"shortLink":"abc","shortUrl":"u",
            "attachments":[{"name":"Figma","url":"https://figma.com/file/xyz"}]}"#;
        let card: TrelloCard = serde_json::from_str(json).unwrap();
        assert_eq!(card.attachments.len(), 1);
        assert_eq!(card.attachments[0].url, "https://figma.com/file/xyz");
    }

    use crate::engine::{EngineRunner, KillHandle};
    use crate::import_registry::TrelloImportEvent;
    use std::cell::RefCell;

    // A runner whose behavior per call is scripted; records nothing but the output.
    struct SeqRunner {
        outputs: RefCell<Vec<Result<String, String>>>,
        // If set, invoked on each run (lets a test flip a cancel flag mid-card).
        hook: RefCell<Option<Box<dyn FnMut()>>>,
    }
    impl SeqRunner {
        fn new(outputs: Vec<Result<String, String>>) -> Self {
            SeqRunner { outputs: RefCell::new(outputs), hook: RefCell::new(None) }
        }
    }
    impl EngineRunner for SeqRunner {
        fn run(
            &self,
            _e: &str, _m: &str, _c: &std::path::Path, _p: &str, _b: bool,
            _on_line: &mut dyn FnMut(&str),
            on_spawn: &mut dyn FnMut(KillHandle),
        ) -> Result<String, String> {
            on_spawn(std::sync::Arc::new(std::sync::Mutex::new(None)));
            if let Some(h) = self.hook.borrow_mut().as_mut() { h(); }
            let mut outs = self.outputs.borrow_mut();
            if outs.is_empty() { Err("no more".into()) } else { outs.remove(0) }
        }
    }

    // `temp_dir(tag) -> PathBuf` already exists in this test module (creates the dir).
    // `run_import_loop` wants `stories_dir: &str`, so pass `dir.to_str().unwrap()`.
    fn ctx_enhanced<'a>(dir: &'a str, bind: &'a crate::roles::RoleBinding) -> ImportCtx<'a> {
        ImportCtx { stories_dir: dir, component: "cmp", cwd: std::path::Path::new("/tmp"), intake_engine: Some(bind), columns: &[] }
    }

    fn good_story(id: &str) -> String {
        format!("---\nid: {id}\ntitle: T\ntype: feature\n---\n## Requirements\n1. do it\n")
    }

    // `RoleBinding::new` is private to the roles module; its fields are `pub`, so
    // construct via the struct literal (as roles.rs's own tests do).
    fn bind_claude() -> crate::roles::RoleBinding {
        crate::roles::RoleBinding { engine: "claude".into(), model: String::new() }
    }

    fn sample(name: &str) -> TrelloCard {
        TrelloCard {
            name: name.into(),
            desc: "show items".into(),
            short_link: format!("sl-{}", name.replace(' ', "-")),
            short_url: String::new(),
            ..Default::default()
        }
    }

    #[test]
    fn import_drops_engine_design_links() {
        let dir = temp_dir("drop_links");
        let ds = dir.to_str().unwrap();
        let bind = bind_claude();
        let story = "---\nid: X\ntitle: T\ntype: ui\ndesign:\n  figma_file: F\n  links:\n    - url: https://x.io\n---\n## Requirements\n1. do it\n";
        let runner = SeqRunner::new(vec![Ok(story.to_string())]);
        let ev = run_import_loop(
            "i", &[sample("Card A")], &ctx_enhanced(ds, &bind), &runner, &HashSet::new(), &mut ids_from(1),
            &|| false, &mut |_| {}, &mut |_| {},
        );
        assert_eq!(ev.imported, 1);
        let got = crate::stories::parse_stories(ds.to_string()).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let d = got[0].frontmatter.design.as_ref().unwrap();
        assert_eq!(d.figma_file.as_deref(), Some("F"));
        assert!(d.links.is_empty());
    }

    #[test]
    fn loop_happy_path_emits_progress_per_card_and_done() {
        let dir = temp_dir("loop_happy");
        let ds = dir.to_str().unwrap();
        let bind = bind_claude();
        let runner = SeqRunner::new(vec![Ok(good_story("A")), Ok(good_story("B"))]);
        let cards = vec![sample("Card A"), sample("Card B")];
        let known = HashSet::new();
        let events: RefCell<Vec<TrelloImportEvent>> = RefCell::new(Vec::new());
        let final_ev = run_import_loop(
            "import-1", &cards, &ctx_enhanced(ds, &bind), &runner, &known, &mut ids_from(1),
            &|| false, &mut |_| {}, &mut |e| events.borrow_mut().push(e.clone()),
        );
        assert_eq!(final_ev.kind, "done");
        assert_eq!(final_ev.processed, 2);
        assert_eq!(final_ev.imported, 2);
        assert_eq!(final_ev.enhanced, 2);
        // start event (processed 0) + one per card
        let evs = events.borrow();
        assert_eq!(evs.first().unwrap().processed, 0);
        assert_eq!(evs.last().unwrap().kind, "done");
    }

    // An enhancement can take minutes. The card being worked on is named
    // before the engine runs, so the screen does not sit at "0 of N" in silence.
    #[test]
    fn loop_names_the_card_before_enhancing_it() {
        let dir = temp_dir("loop_names_card");
        let ds = dir.to_str().unwrap();
        let bind = bind_claude();
        let runner = SeqRunner::new(vec![Ok(good_story("A")), Ok(good_story("B"))]);
        let cards = vec![sample("Card A"), sample("Card B")];
        let known = HashSet::new();
        let events: RefCell<Vec<TrelloImportEvent>> = RefCell::new(Vec::new());
        run_import_loop(
            "import-1", &cards, &ctx_enhanced(ds, &bind), &runner, &known, &mut ids_from(1),
            &|| false, &mut |_| {}, &mut |e| events.borrow_mut().push(e.clone()),
        );
        let evs = events.borrow();
        let seen: Vec<(u32, Option<&str>)> = evs.iter().map(|e| (e.processed, e.current_card.as_deref())).collect();
        let a = seen.iter().position(|s| *s == (0, Some("Card A"))).expect("Card A named at 0 processed");
        let a_done = seen.iter().position(|s| *s == (1, None)).expect("Card A counted");
        let b = seen.iter().position(|s| *s == (1, Some("Card B"))).expect("Card B named at 1 processed");
        assert!(a < a_done && a_done < b, "order: {seen:?}");
        assert_eq!(evs.last().unwrap().current_card, None);
    }

    // A card already imported costs nothing, so it is counted without being named.
    #[test]
    fn loop_does_not_name_a_card_it_skips() {
        let dir = temp_dir("loop_skip_unnamed");
        let ds = dir.to_str().unwrap();
        let bind = bind_claude();
        let runner = SeqRunner::new(vec![]);
        let cards = vec![sample("Card A")];
        let known: HashSet<String> = [cards[0].short_link.clone()].into_iter().collect();
        let events: RefCell<Vec<TrelloImportEvent>> = RefCell::new(Vec::new());
        run_import_loop(
            "import-1", &cards, &ctx_enhanced(ds, &bind), &runner, &known, &mut ids_from(1),
            &|| false, &mut |_| {}, &mut |e| events.borrow_mut().push(e.clone()),
        );
        assert!(events.borrow().iter().all(|e| e.current_card.is_none()));
    }

    #[test]
    fn loop_cancel_between_cards_stops_without_touching_rest() {
        let dir = temp_dir("loop_cancel_between");
        let ds = dir.to_str().unwrap();
        let bind = bind_claude();
        let runner = SeqRunner::new(vec![Ok(good_story("A")), Ok(good_story("B"))]);
        let cards = vec![sample("Card A"), sample("Card B")];
        let known = HashSet::new();
        // Cancelled becomes true after the first card is processed. `done_one` is a
        // Cell shared (by shared ref) between the emit sink and the cancel check.
        let done_one = std::cell::Cell::new(false);
        let final_ev = run_import_loop(
            "import-1", &cards, &ctx_enhanced(ds, &bind), &runner, &known, &mut ids_from(1),
            &|| done_one.get(), &mut |_| {},
            &mut |e| { if e.kind == "progress" && e.processed == 1 { done_one.set(true); } },
        );
        assert_eq!(final_ev.kind, "cancelled");
        assert_eq!(final_ev.processed, 1);
    }

    #[test]
    fn loop_cancel_mid_card_writes_no_fallback() {
        use std::rc::Rc;
        let dir = temp_dir("loop_cancel_mid");
        let ds = dir.to_str().unwrap();
        let bind = bind_claude();
        // The card's engine call fails (as a killed child would) while a cancel is
        // in effect → must NOT write a mechanical fallback. An `Rc<Cell<bool>>` is
        // shared between the runner's hook (flips it) and the cancel check.
        let runner = SeqRunner::new(vec![Err("killed".into()), Err("killed".into())]);
        let cancel = Rc::new(std::cell::Cell::new(false));
        {
            let c = cancel.clone();
            *runner.hook.borrow_mut() = Some(Box::new(move || c.set(true)));
        }
        let cards = vec![sample("Card A")];
        let known = HashSet::new();
        let cancel_check = cancel.clone();
        let final_ev = run_import_loop(
            "import-1", &cards, &ctx_enhanced(ds, &bind), &runner, &known, &mut ids_from(1),
            &|| cancel_check.get(), &mut |_| {}, &mut |_| {},
        );
        assert_eq!(final_ev.kind, "cancelled");
        assert_eq!(final_ev.imported, 0);
        assert_eq!(final_ev.fell_back, 0);
        // No story file written for the interrupted card.
        assert_eq!(std::fs::read_dir(&dir).map(|d| d.count()).unwrap_or(0), 0);
    }

    #[test]
    fn loop_all_known_cards_are_skipped_without_engine_calls() {
        let dir = temp_dir("loop_all_known");
        let ds = dir.to_str().unwrap();
        let bind = bind_claude();
        // The runner has no scripted output (returns Err if ever called); dedup must
        // skip BEFORE any engine call, so the card is skipped, not fallen-back.
        let runner = SeqRunner::new(vec![]);
        let c = sample("Card A");
        let mut known = HashSet::new();
        known.insert(c.short_link.clone());
        let cards = vec![c];
        let final_ev = run_import_loop(
            "import-1", &cards, &ctx_enhanced(ds, &bind), &runner, &known, &mut ids_from(1),
            &|| false, &mut |_| {}, &mut |_| {},
        );
        assert_eq!(final_ev.kind, "done");
        assert_eq!(final_ev.skipped, 1);
        assert_eq!(final_ev.imported, 0);
    }

    #[test]
    fn loop_bad_card_does_not_abort_batch_and_records_error() {
        let dir = temp_dir("loop_bad_card");
        let ds = dir.to_str().unwrap();
        // No engine configured (`intake_engine: None`) so the loop parses the
        // *mechanical* text directly (see `run_import_loop`'s `None` arm). A
        // whitespace-only card name trims to an empty title, which
        // `parse_story_str` rejects with "missing required field: title" —
        // that `Err` is the exact arm that pushes into `ev.errors` and
        // `continue`s. The runner is never invoked on this path, so it needs
        // no scripted output.
        let runner = SeqRunner::new(vec![]);
        let mut bad = card("   ", "irrelevant");
        bad.id_short = 1;
        bad.short_link = "sl-bad".into();
        let mut good = card("Card Two", "show items");
        good.id_short = 2;
        good.short_link = "sl-good".into();
        let cards = vec![bad, good];
        let known = HashSet::new();
        let ctx = ImportCtx {
            stories_dir: ds,
            component: "cmp",
            cwd: std::path::Path::new("/tmp"),
            intake_engine: None,
            columns: &[],
        };
        let final_ev = run_import_loop(
            "import-1", &cards, &ctx, &runner, &known, &mut ids_from(1),
            &|| false, &mut |_| {}, &mut |_| {},
        );

        // The loop ran to completion (no panic, no early abort) despite card 1
        // failing to parse.
        assert_eq!(final_ev.kind, "done");
        assert_eq!(final_ev.processed, 2);

        // Card 1's failure was recorded as an error, not silently dropped or
        // treated as a skip/cancel.
        assert_eq!(final_ev.errors.len(), 1, "exactly one card should have failed: {:?}", final_ev.errors);
        assert!(
            final_ev.errors[0].contains("missing required field: title"),
            "unexpected error: {}",
            final_ev.errors[0]
        );

        // Card 2 was still processed and written despite card 1's failure.
        assert_eq!(final_ev.imported, 1, "card 2 must still be imported after card 1 fails");
        let entries: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
        assert_eq!(entries.len(), 1, "only card 2's story file should exist on disk");
        let contents = std::fs::read_to_string(entries[0].as_ref().unwrap().path()).unwrap();
        assert!(contents.contains("id: TIDE-2\n"), "written file should be card 2's story (card 1 took TIDE-1): {contents}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- board import ----

    fn col(id: &str, state: &str) -> BoardColumn {
        BoardColumn { id: id.into(), name: id.into(), state: state.into() }
    }

    fn six_columns() -> Vec<BoardColumn> {
        vec![
            col("l-backlog", "backlog"),
            col("l-ready", "ready"),
            col("l-prog", "in_progress"),
            col("l-review", "in_review"),
            col("l-test", "testing"),
            col("l-done", "done"),
        ]
    }

    fn card_in(list: &str, name: &str, id_short: i64) -> TrelloCard {
        TrelloCard {
            name: name.into(),
            desc: "show items".into(),
            short_link: format!("sl-{name}"),
            id_short,
            id_list: list.into(),
            ..Default::default()
        }
    }

    /// Run the loop with no engine and read every story written, by card name.
    fn import_plain(cards: &[TrelloCard], columns: &[BoardColumn], next_id: &mut dyn FnMut() -> Result<String, String>, tag: &str)
        -> std::collections::BTreeMap<String, crate::stories::ParsedStory> {
        let dir = temp_dir(tag);
        let ds = dir.to_str().unwrap();
        let ctx = ImportCtx { stories_dir: ds, component: "cmp", cwd: std::path::Path::new("/tmp"), intake_engine: None, columns };
        let ev = run_import_loop(
            "i", cards, &ctx, &SeqRunner::new(vec![]), &HashSet::new(), next_id,
            &|| false, &mut |_| {}, &mut |_| {},
        );
        assert_eq!(ev.kind, "done");
        let out = crate::stories::parse_stories(ds.to_string()).unwrap().into_iter().map(|s| (s.frontmatter.title.clone(), s)).collect();
        let _ = std::fs::remove_dir_all(&dir);
        out
    }

    /// The project's counter as these tests see it: `TIDE-<first>`, then one up per call.
    fn ids_from(first: u32) -> impl FnMut() -> Result<String, String> {
        let mut n = first;
        move || {
            let id = crate::keys::format_id("TIDE", n);
            n += 1;
            Ok(id)
        }
    }

    #[test]
    fn board_from_import_keeps_the_order_and_normalises_states() {
        let cols = vec![
            ImportColumn { id: "a".into(), name: "A".into(), state: "ready".into() },
            ImportColumn { id: "b".into(), name: "B".into(), state: " Testing ".into() },
            ImportColumn { id: "c".into(), name: "C".into(), state: "nonsense".into() },
        ];
        let b = board_from_import("b1", "Tidepool", &cols).unwrap();
        assert_eq!((b.source.as_str(), b.source_board_id.as_str(), b.source_board.as_str()), ("trello", "b1", "Tidepool"));
        let got: Vec<(&str, &str, &str)> = b.columns.iter().map(|c| (c.id.as_str(), c.name.as_str(), c.state.as_str())).collect();
        assert_eq!(got, [("a", "A", "ready"), ("b", "B", "testing"), ("c", "C", "backlog")]);
        assert_eq!(board_from_import("b1", "Tidepool", &[]), Err("This board has no lists.".to_string()));
        assert_eq!(board_from_import("  ", "Tidepool", &cols), Err("Pick a board.".to_string()));
    }

    #[test]
    fn an_imported_card_gets_its_lists_status_and_column() {
        let cards = vec![
            card_in("l-backlog", "c1", 1), card_in("l-ready", "c2", 2), card_in("l-prog", "c3", 3),
            card_in("l-review", "c4", 4), card_in("l-test", "c5", 5), card_in("l-done", "c6", 6),
            card_in("l-gone", "c7", 7),
        ];
        // The enhanced path (an engine returns a clean story), then the plain path for the
        // states that a missing engine does not flag.
        let dir = temp_dir("status_col");
        let ds = dir.to_str().unwrap();
        let bind = bind_claude();
        let columns = six_columns();
        let ctx = ImportCtx { stories_dir: ds, component: "cmp", cwd: std::path::Path::new("/tmp"), intake_engine: Some(&bind), columns: &columns };
        let runner = SeqRunner::new((1..=7).map(|i| Ok(format!("---\nid: X\ntitle: c{i}\ntype: feature\n---\n## Requirements\n1. do it\n"))).collect());
        let ev = run_import_loop("i", &cards, &ctx, &runner, &HashSet::new(), &mut ids_from(1), &|| false, &mut |_| {}, &mut |_| {});
        assert_eq!(ev.imported, 7);
        let got: std::collections::BTreeMap<String, crate::stories::ParsedStory> = crate::stories::parse_stories(ds.to_string())
            .unwrap().into_iter().map(|s| (s.frontmatter.title.clone(), s)).collect();
        let _ = std::fs::remove_dir_all(&dir);
        let want = [
            ("c1", "backlog", "l-backlog"), ("c2", "ready", "l-ready"), ("c3", "in_progress", "l-prog"),
            ("c4", "in_review", "l-review"), ("c5", "ready_for_test", "l-test"), ("c6", "done", "l-done"),
            ("c7", "backlog", "l-gone"),
        ];
        for (name, status, column) in want {
            let s = &got[name].frontmatter;
            assert_eq!(s.status.as_deref(), Some(status), "{name}");
            assert_eq!(s.column.as_deref(), Some(column), "{name}");
        }
    }

    #[test]
    fn a_flagged_card_is_blocked_only_in_a_ready_list() {
        // A card with an empty description has red flags.
        let mut ready = card_in("l-ready", "flag-ready", 1);
        ready.desc = String::new();
        let mut backlog = card_in("l-backlog", "flag-backlog", 2);
        backlog.desc = String::new();
        let got = import_plain(&[ready, backlog], &six_columns(), &mut ids_from(1), "flagged");
        let r = &got["flag-ready"].frontmatter;
        assert_eq!(r.status.as_deref(), Some("blocked"));
        assert!(!r.blocked_reasons.is_empty());
        let b = &got["flag-backlog"].frontmatter;
        assert_eq!(b.status.as_deref(), Some("backlog"));
        assert!(b.blocked_reasons.is_empty(), "{:?}", b.blocked_reasons);
    }

    #[test]
    fn trello_import_uses_project_key() {
        // The card's own number (idShort) plays no part: each new card takes the counter's next id.
        let cards = vec![card_in("l-ready", "five", 5), card_in("l-ready", "six", 6), card_in("l-done", "one", 1)];
        let asked = std::cell::Cell::new(0);
        let mut ids = ids_from(12);
        let mut next_id = || {
            asked.set(asked.get() + 1);
            ids()
        };
        let got = import_plain(&cards, &six_columns(), &mut next_id, "project_key");
        assert_eq!(got["five"].frontmatter.id, "TIDE-12");
        assert_eq!(got["six"].frontmatter.id, "TIDE-13");
        assert_eq!(got["one"].frontmatter.id, "TIDE-14");
        assert_eq!(asked.get(), 3);
    }

    #[test]
    fn a_failing_counter_is_an_error_for_that_card_only() {
        let dir = temp_dir("counter_fails");
        let ds = dir.to_str().unwrap();
        let ctx = ImportCtx { stories_dir: ds, component: "cmp", cwd: std::path::Path::new("/tmp"), intake_engine: None, columns: &[] };
        let mut first = true;
        let mut next_id = || -> Result<String, String> {
            if std::mem::take(&mut first) { Err("database is locked".into()) } else { Ok("TIDE-4".into()) }
        };
        let cards = [card_in("l-ready", "a", 1), card_in("l-ready", "b", 2)];
        let ev = run_import_loop("i", &cards, &ctx, &SeqRunner::new(vec![]), &HashSet::new(), &mut next_id, &|| false, &mut |_| {}, &mut |_| {});
        assert_eq!((ev.kind.as_str(), ev.processed, ev.imported), ("done", 2, 1));
        assert_eq!(ev.errors, ["a: database is locked"]);
        let ids: Vec<String> = crate::stories::parse_stories(ds.to_string()).unwrap().into_iter().map(|s| s.frontmatter.id).collect();
        assert_eq!(ids, ["TIDE-4"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_card_already_imported_is_skipped_and_its_story_unchanged() {
        let dir = temp_dir("skip_bytes");
        let file = dir.join("STORY-9.md");
        let original = "---\nid: STORY-9\ntitle: Old\nsource:\n  platform: trello\n  card_id: sl-c\n---\nhand edited\n";
        std::fs::write(&file, original).unwrap();
        let known = existing_card_ids(dir.to_str().unwrap());
        let ctx = ImportCtx { stories_dir: dir.to_str().unwrap(), component: "cmp", cwd: std::path::Path::new("/tmp"), intake_engine: None, columns: &[] };
        let asked = std::cell::Cell::new(0);
        let mut next_id = || -> Result<String, String> {
            asked.set(asked.get() + 1);
            Ok("TIDE-10".into())
        };
        let ev = run_import_loop("i", &[card_in("l-ready", "c", 9)], &ctx, &SeqRunner::new(vec![]), &known, &mut next_id, &|| false, &mut |_| {}, &mut |_| {});
        assert_eq!((ev.skipped, ev.imported), (1, 0));
        assert_eq!(asked.get(), 0, "a card already imported takes no number");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_mechanical_import_also_sets_status_column_and_unique_ids() {
        let dir = temp_dir("mech");
        let ds = dir.to_str().unwrap();
        let mut last = None;
        run_mechanical_import("i", &[card_in("l-done", "m", 1)], &six_columns(), ds, "cmp", &HashSet::new(), &mut ids_from(2), &|| false, &mut |e| last = Some(e.clone()));
        assert_eq!(last.unwrap().imported, 1);
        let s = crate::stories::parse_stories(ds.to_string()).unwrap().remove(0);
        assert_eq!(s.frontmatter.id, "TIDE-2");
        assert_eq!(s.frontmatter.status.as_deref(), Some("done"));
        assert_eq!(s.frontmatter.column.as_deref(), Some("l-done"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn card_deserializes_its_list_id() {
        let c: TrelloCard = serde_json::from_str(r#"{"name":"C","idList":"l9"}"#).unwrap();
        assert_eq!(c.id_list, "l9");
        let c: TrelloCard = serde_json::from_str(r#"{"name":"C"}"#).unwrap();
        assert_eq!(c.id_list, "");
    }

    #[test]
    fn save_board_sets_board_and_markdown_and_keeps_the_rest() {
        let root = temp_dir("save_board");
        let mut cfg = crate::config::scaffold(&root).unwrap();
        cfg.story_source.kind = "trello".into();
        cfg.name = "keep-me".into();
        crate::config::save(&root, &cfg).unwrap();
        let board = board_from_import("b1", "Tidepool", &[ImportColumn { id: "a".into(), name: "A".into(), state: "done".into() }]).unwrap();
        save_board(&root, &board).unwrap();
        let back = crate::config::load(&root).unwrap();
        assert_eq!(back.board, Some(board));
        assert_eq!(back.story_source.kind, "markdown");
        assert_eq!(back.name, "keep-me");
        // No config file: the error is returned and nothing is created.
        let none = temp_dir("save_board_none");
        assert!(save_board(&none, &back.board.clone().unwrap()).is_err());
        assert!(!none.join(".mezkaa").exists());
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&none);
    }
}
