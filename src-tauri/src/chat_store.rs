//! Storage for chats with Mohawer: chat sessions and their messages. Plain
//! SQLite reads and writes only. (Ticket ids come from the project's counter,
//! `crate::reserve_ids`; the old `chat_story_numbers` table is no longer used.)
//! Timestamps are unix seconds passed in as `now`; this module never reads the
//! clock, runs an engine, or touches story files.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::idea::{IdeaMode, IdeaState};

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Chat {
    pub id: i64,
    pub group_id: Option<i64>,
    pub group_name: String,
    pub title: String,
    pub archived: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ChatError {
    pub kind: String,
    pub message: String,
    pub resets_at: Option<u64>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Undo {
    Move { before: String, after: String },
    Create { written: String },
    Edit { before: String, after: String },
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct ActionResult {
    pub kind: String, // "move" | "create" | "edit" | "web_lookup" | "refused" | "unreadable" | "too_many"
    pub ok: bool,
    pub line: String, // the card's sentence
    pub story_id: String,
    pub story_file: String,
    pub component_path: String,
    pub undo: Option<Undo>,
    /// Undone; on a `web_lookup` card: used (looked up), with the note [`LOOKED_UP`].
    pub undone: bool,
    pub note: Option<String>, // why an Undo was refused, an unreadable block's text, or LOOKED_UP
}

/// The note of a `web_lookup` card the user tapped (it is then `undone`): it runs once.
pub const LOOKED_UP: &str = "Looked up";

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Message {
    pub id: i64,
    pub chat_id: i64,
    pub role: String, // "user" | "mohawer" | "mezkaa" (ROLE_NOTE)
    pub text: String,
    pub engine: String,
    pub state: String, // "complete" | "streaming" | "stopped" | "failed"
    pub error: Option<ChatError>,
    pub actions: Vec<ActionResult>,
    pub created_at: i64,
    /// Stored while the chat's idea session was paused (spec §15.2): ordinary
    /// chat, left out of the brainstorm and of idea turns' history.
    #[serde(default)]
    pub idea_off: bool,
}

pub const NEW_CHAT_TITLE: &str = "New chat";

fn e(err: rusqlite::Error) -> String {
    err.to_string()
}

/// First non-empty line, whitespace runs collapsed, cut to 40 chars plus `…`.
pub fn title_from(text: &str) -> String {
    let line = text.lines().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).find(|l| !l.is_empty());
    match line {
        None => NEW_CHAT_TITLE.to_string(),
        Some(l) if l.chars().count() > 40 => format!("{}…", l.chars().take(40).collect::<String>()),
        Some(l) => l,
    }
}

const CHAT_SELECT: &str = "SELECT c.id, c.group_id,
        COALESCE((SELECT g.name FROM project_groups g WHERE g.id = c.group_id), c.group_name),
        c.title, c.archived, c.created_at, c.updated_at
     FROM chat_sessions c";

fn row_to_chat(r: &rusqlite::Row) -> rusqlite::Result<Chat> {
    Ok(Chat {
        id: r.get(0)?,
        group_id: r.get(1)?,
        group_name: r.get(2)?,
        title: r.get(3)?,
        archived: r.get::<_, i64>(4)? != 0,
        created_at: r.get(5)?,
        updated_at: r.get(6)?,
    })
}

pub fn create_chat(conn: &Connection, group_id: Option<i64>, now: i64) -> Result<Chat, String> {
    let name = match group_id {
        None => String::new(),
        Some(g) => conn
            .query_row("SELECT name FROM project_groups WHERE id = ?1", params![g], |r| r.get::<_, String>(0))
            .optional()
            .map_err(e)?
            .ok_or_else(|| format!("project {g} not found"))?,
    };
    conn.execute(
        "INSERT INTO chat_sessions (group_id, group_name, title, archived, created_at, updated_at)
         VALUES (?1, ?2, ?3, 0, ?4, ?4)",
        params![group_id, name, NEW_CHAT_TITLE, now],
    )
    .map_err(e)?;
    get_chat(conn, conn.last_insert_rowid())
}

pub fn list_chats(conn: &Connection) -> Result<Vec<Chat>, String> {
    let sql = format!("{CHAT_SELECT} ORDER BY c.updated_at DESC, c.id DESC");
    let mut stmt = conn.prepare(&sql).map_err(e)?;
    let rows = stmt.query_map([], row_to_chat).map_err(e)?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(e)
}

pub fn get_chat(conn: &Connection, id: i64) -> Result<Chat, String> {
    let sql = format!("{CHAT_SELECT} WHERE c.id = ?1");
    conn.query_row(&sql, params![id], row_to_chat)
        .map_err(|err| format!("chat {id} not found: {err}"))
}

pub fn rename_chat(conn: &Connection, id: i64, title: &str) -> Result<Chat, String> {
    let t = title.trim();
    if t.is_empty() {
        return Err("A chat title cannot be empty.".into());
    }
    if t.chars().count() > 80 {
        return Err("A chat title is at most 80 characters.".into());
    }
    get_chat(conn, id)?;
    conn.execute("UPDATE chat_sessions SET title = ?1 WHERE id = ?2", params![t, id]).map_err(e)?;
    get_chat(conn, id)
}

pub fn set_archived(conn: &Connection, id: i64, archived: bool) -> Result<Chat, String> {
    get_chat(conn, id)?;
    conn.execute("UPDATE chat_sessions SET archived = ?1 WHERE id = ?2", params![archived as i64, id])
        .map_err(e)?;
    get_chat(conn, id)
}

pub fn delete_chat(conn: &Connection, id: i64) -> Result<(), String> {
    let tx = conn.unchecked_transaction().map_err(e)?;
    tx.execute("DELETE FROM chat_messages WHERE chat_id = ?1", params![id]).map_err(e)?;
    tx.execute("DELETE FROM idea_sessions WHERE chat_id = ?1", params![id]).map_err(e)?;
    tx.execute("DELETE FROM chat_sessions WHERE id = ?1", params![id]).map_err(e)?;
    tx.commit().map_err(e)
}

const MSG_SELECT: &str =
    "SELECT id, chat_id, role, text, engine, state, error, actions, created_at, idea_off FROM chat_messages";

fn row_to_message(r: &rusqlite::Row) -> rusqlite::Result<Message> {
    let error: Option<String> = r.get(6)?;
    let actions: String = r.get(7)?;
    Ok(Message {
        id: r.get(0)?,
        chat_id: r.get(1)?,
        role: r.get(2)?,
        text: r.get(3)?,
        engine: r.get(4)?,
        state: r.get(5)?,
        error: error.and_then(|s| serde_json::from_str(&s).ok()),
        actions: serde_json::from_str(&actions).unwrap_or_default(),
        created_at: r.get(8)?,
        idea_off: r.get::<_, i64>(9)? != 0,
    })
}

/// Stores a message. It is marked `idea_off` when the chat's idea session is
/// paused at this moment, in the same statement, so no path can forget it.
pub fn add_message(
    conn: &Connection,
    chat_id: i64,
    role: &str,
    text: &str,
    engine: &str,
    state: &str,
    now: i64,
) -> Result<Message, String> {
    let chat = get_chat(conn, chat_id)?;
    let tx = conn.unchecked_transaction().map_err(e)?;
    tx.execute(
        "INSERT INTO chat_messages (chat_id, role, text, engine, state, created_at, idea_off)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, EXISTS (SELECT 1 FROM idea_sessions
             WHERE chat_id = ?1 AND ended_at IS NULL AND paused_at IS NOT NULL))",
        params![chat_id, role, text, engine, state, now],
    )
    .map_err(e)?;
    let id = tx.last_insert_rowid();
    tx.execute("UPDATE chat_sessions SET updated_at = ?1 WHERE id = ?2", params![now, chat_id]).map_err(e)?;
    // A keyword is not what the chat is about: the next message names it.
    if role == "user" && chat.title == NEW_CHAT_TITLE && crate::idea::keyword(text).is_none() {
        tx.execute(
            "UPDATE chat_sessions SET title = ?1 WHERE id = ?2",
            params![title_from(text), chat_id],
        )
        .map_err(e)?;
    }
    tx.commit().map_err(e)?;
    get_message(conn, id)
}

pub fn finish_message(
    conn: &Connection,
    id: i64,
    text: &str,
    state: &str,
    error: Option<&ChatError>,
    actions: &[ActionResult],
) -> Result<Message, String> {
    let err_json = match error {
        Some(x) => Some(serde_json::to_string(x).map_err(|er| er.to_string())?),
        None => None,
    };
    let actions_json = serde_json::to_string(actions).map_err(|er| er.to_string())?;
    conn.execute(
        "UPDATE chat_messages SET text = ?1, state = ?2, error = ?3, actions = ?4 WHERE id = ?5",
        params![text, state, err_json, actions_json, id],
    )
    .map_err(e)?;
    get_message(conn, id)
}

pub fn set_actions(conn: &Connection, id: i64, actions: &[ActionResult]) -> Result<Message, String> {
    let json = serde_json::to_string(actions).map_err(|er| er.to_string())?;
    conn.execute("UPDATE chat_messages SET actions = ?1 WHERE id = ?2", params![json, id]).map_err(e)?;
    get_message(conn, id)
}

pub fn get_message(conn: &Connection, id: i64) -> Result<Message, String> {
    let sql = format!("{MSG_SELECT} WHERE id = ?1");
    conn.query_row(&sql, params![id], row_to_message)
        .map_err(|err| format!("message {id} not found: {err}"))
}

pub fn delete_message(conn: &Connection, id: i64) -> Result<(), String> {
    conn.execute("DELETE FROM chat_messages WHERE id = ?1", params![id]).map_err(e)?;
    Ok(())
}

pub fn messages(conn: &Connection, chat_id: i64) -> Result<Vec<Message>, String> {
    let sql = format!("{MSG_SELECT} WHERE chat_id = ?1 ORDER BY id");
    let mut stmt = conn.prepare(&sql).map_err(e)?;
    let rows = stmt.query_map(params![chat_id], row_to_message).map_err(e)?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(e)
}

/// The error of a reply cut off by the app closing: stored by
/// [`fail_interrupted`] at launch, and by a turn that ends because the app is
/// quitting (`chat_turn`).
pub fn interrupted_error() -> ChatError {
    ChatError {
        kind: "interrupted".into(),
        message: "Mezkaa was closed before the reply finished.".into(),
        resets_at: None,
    }
}

/// Marks every message still `streaming` as failed (the app closed mid-reply).
pub fn fail_interrupted(conn: &Connection) -> Result<usize, String> {
    let err = interrupted_error();
    let json = serde_json::to_string(&err).map_err(|er| er.to_string())?;
    conn.execute(
        "UPDATE chat_messages SET state = 'failed', error = ?1 WHERE state = 'streaming'",
        params![json],
    )
    .map_err(e)
}

/// The role of a line Mezkaa itself writes into a chat (not Mohawer, not the
/// user). It is shown in the chat and never sent to an engine as history.
pub const ROLE_NOTE: &str = "mezkaa";

/// Add a note from Mezkaa. It never retitles a chat.
pub fn add_note(conn: &Connection, chat_id: i64, text: &str, now: i64) -> Result<Message, String> {
    add_message(conn, chat_id, ROLE_NOTE, text, "", "complete", now)
}

/// The streaming reply row `id` ends as Mezkaa's note `text` (complete, no
/// engine, no error, no action), keeping its id so the UI's bubble is the one
/// that ends.
pub fn note_in_place(conn: &Connection, id: i64, text: &str) -> Result<Message, String> {
    let n = conn
        .execute(
            "UPDATE chat_messages SET role = ?1, text = ?2, engine = '', state = 'complete', error = NULL, actions = '[]' WHERE id = ?3",
            params![ROLE_NOTE, text, id],
        )
        .map_err(e)?;
    if n == 0 {
        return Err(format!("message {id} not found"));
    }
    get_message(conn, id)
}

/// Move a chat into a project (the one made from it), keeping its messages.
pub fn move_chat(conn: &Connection, chat_id: i64, group_id: i64, group_name: &str) -> Result<Chat, String> {
    get_chat(conn, chat_id)?;
    conn.execute(
        "UPDATE chat_sessions SET group_id = ?1, group_name = ?2 WHERE id = ?3",
        params![group_id, group_name, chat_id],
    )
    .map_err(e)?;
    get_chat(conn, chat_id)
}

/// A chat's idea session: Mohawer helping the user turn an idea into a project.
#[derive(Clone, Debug, PartialEq)]
pub struct IdeaSession {
    pub chat_id: i64,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub state: IdeaState,
    pub brief: Option<Value>,
    /// Id of the chat's last message when the brief was held.
    pub brief_after: Option<i64>,
    /// The project made from the chat; `None` until saved.
    pub group_id: Option<i64>,
    /// When `$project-pause` paused it; `None` while on (spec §15.2).
    pub paused_at: Option<i64>,
}

impl IdeaSession {
    /// In idea mode: neither ended nor paused.
    pub fn active(&self) -> bool {
        self.ended_at.is_none() && self.paused_at.is_none()
    }
    /// Paused, so `$project-start` resumes it.
    pub fn paused(&self) -> bool {
        self.ended_at.is_none() && self.paused_at.is_some()
    }
    pub fn mode(&self) -> IdeaMode {
        if self.active() {
            IdeaMode::Active
        } else if self.paused() {
            IdeaMode::Paused
        } else {
            IdeaMode::Off
        }
    }
}

pub fn idea_get(conn: &Connection, chat_id: i64) -> Result<Option<IdeaSession>, String> {
    conn.query_row(
        "SELECT chat_id, started_at, ended_at, state, brief, brief_after, group_id, paused_at
         FROM idea_sessions WHERE chat_id = ?1",
        params![chat_id],
        |r| {
            let state: String = r.get(3)?;
            let brief: Option<String> = r.get(4)?;
            Ok(IdeaSession {
                chat_id: r.get(0)?,
                started_at: r.get(1)?,
                ended_at: r.get(2)?,
                state: serde_json::from_str(&state).unwrap_or_default(),
                brief: brief.and_then(|b| serde_json::from_str(&b).ok()),
                brief_after: r.get(5)?,
                group_id: r.get(6)?,
                paused_at: r.get(7)?,
            })
        },
    )
    .optional()
    .map_err(e)
}

/// In idea mode: a session neither ended nor paused. The app reads
/// [`idea_mode`]; this stays for the tests' checks.
#[cfg(test)]
pub fn idea_active(conn: &Connection, chat_id: i64) -> Result<bool, String> {
    Ok(idea_get(conn, chat_id)?.is_some_and(|s| s.active()))
}

/// The chat's idea mode: off (no session, or ended), active or paused.
pub fn idea_mode(conn: &Connection, chat_id: i64) -> Result<IdeaMode, String> {
    Ok(idea_get(conn, chat_id)?.map_or(IdeaMode::Off, |s| s.mode()))
}

/// Start (or restart) a chat's idea session with an empty state. A paused
/// session is never started over: it is resumed ([`idea_resume`]).
pub fn idea_start(conn: &Connection, chat_id: i64, now: i64) -> Result<IdeaSession, String> {
    get_chat(conn, chat_id)?;
    if idea_get(conn, chat_id)?.is_some_and(|s| s.paused()) {
        return Err(format!("the idea session of chat {chat_id} is paused"));
    }
    conn.execute(
        "INSERT OR REPLACE INTO idea_sessions (chat_id, started_at, state) VALUES (?1, ?2, '{}')",
        params![chat_id, now],
    )
    .map_err(e)?;
    idea_get(conn, chat_id)?.ok_or_else(|| "idea session not found".to_string())
}

fn idea_touch(conn: &Connection, sql: &str, p: impl rusqlite::Params, chat_id: i64) -> Result<(), String> {
    let n = conn.execute(sql, p).map_err(e)?;
    if n == 0 {
        return Err(format!("no idea session for chat {chat_id}"));
    }
    Ok(())
}

pub fn idea_set_state(conn: &Connection, chat_id: i64, state: &IdeaState) -> Result<(), String> {
    let json = serde_json::to_string(state).map_err(|x| x.to_string())?;
    idea_touch(conn, "UPDATE idea_sessions SET state = ?1 WHERE chat_id = ?2", params![json, chat_id], chat_id)
}

/// Hold the brief for the user's message `after_message`; the save card is
/// open again (a "Not yet" before is undone).
pub fn idea_hold_brief(conn: &Connection, chat_id: i64, brief: &Value, after_message: i64) -> Result<(), String> {
    idea_touch(
        conn,
        "UPDATE idea_sessions SET brief = ?1, brief_after = ?2, card_closed = 0 WHERE chat_id = ?3",
        params![brief.to_string(), after_message, chat_id],
        chat_id,
    )
}

pub fn idea_drop_brief(conn: &Connection, chat_id: i64) -> Result<(), String> {
    idea_touch(
        conn,
        "UPDATE idea_sessions SET brief = NULL, brief_after = NULL WHERE chat_id = ?1",
        params![chat_id],
        chat_id,
    )
}

pub fn idea_end(conn: &Connection, chat_id: i64, now: i64) -> Result<(), String> {
    idea_touch(
        conn,
        "UPDATE idea_sessions SET ended_at = ?1, brief = NULL, brief_after = NULL WHERE chat_id = ?2",
        params![now, chat_id],
        chat_id,
    )
}

/// `$project-pause` (spec §15.2): an active session pauses at once; the stops
/// and `now` are kept, a held brief is dropped.
pub fn idea_pause(conn: &Connection, chat_id: i64, now: i64) -> Result<(), String> {
    idea_touch(
        conn,
        "UPDATE idea_sessions SET paused_at = ?1, brief = NULL, brief_after = NULL
         WHERE chat_id = ?2 AND ended_at IS NULL AND paused_at IS NULL",
        params![now, chat_id],
        chat_id,
    )
}

/// `$project-start` on a paused session: idea mode is on again with the stops
/// as they were (never `idea_start`'s fresh state).
pub fn idea_resume(conn: &Connection, chat_id: i64) -> Result<IdeaSession, String> {
    idea_touch(
        conn,
        "UPDATE idea_sessions SET paused_at = NULL WHERE chat_id = ?1 AND ended_at IS NULL AND paused_at IS NOT NULL",
        params![chat_id],
        chat_id,
    )?;
    idea_get(conn, chat_id)?.ok_or_else(|| "idea session not found".to_string())
}

/// "Not yet": the save card closes; the brief stays held.
pub fn idea_close_card(conn: &Connection, chat_id: i64) -> Result<(), String> {
    idea_touch(conn, "UPDATE idea_sessions SET card_closed = 1 WHERE chat_id = ?1", params![chat_id], chat_id)
}

/// True after "Not yet" until the brief is held again.
pub fn idea_card_closed(conn: &Connection, chat_id: i64) -> Result<bool, String> {
    conn.query_row("SELECT card_closed FROM idea_sessions WHERE chat_id = ?1", params![chat_id], |r| r.get::<_, i64>(0))
        .optional()
        .map_err(e)
        .map(|v| v.unwrap_or(0) != 0)
}

/// Record the project made from the chat.
pub fn idea_set_group(conn: &Connection, chat_id: i64, group_id: i64) -> Result<(), String> {
    idea_touch(conn, "UPDATE idea_sessions SET group_id = ?1 WHERE chat_id = ?2", params![group_id, chat_id], chat_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;
    use rusqlite::Connection;

    fn mem() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        db::migrate(&c).unwrap();
        c
    }

    #[test]
    fn title_from_takes_first_line_and_cuts() {
        assert_eq!(title_from("\n  Why is   STORY-12 parked?\nmore"), "Why is STORY-12 parked?");
        let long = "a".repeat(60);
        let t = title_from(&long);
        assert_eq!(t, format!("{}…", "a".repeat(40)));
        assert_eq!(title_from("  "), "New chat");
    }

    #[test]
    fn create_list_orders_by_activity() {
        let c = mem();
        let a = create_chat(&c, None, 10).unwrap();
        let b = create_chat(&c, None, 20).unwrap();
        assert_eq!(list_chats(&c).unwrap()[0].id, b.id);
        add_message(&c, a.id, "user", "hi", "claude", "complete", 30).unwrap();
        let l = list_chats(&c).unwrap();
        assert_eq!(l[0].id, a.id);
        assert_eq!(l[0].updated_at, 30);
        assert!(create_chat(&c, Some(999), 1).is_err());
    }

    #[test]
    fn first_user_message_names_the_chat() {
        let c = mem();
        let a = create_chat(&c, None, 1).unwrap();
        add_message(&c, a.id, "user", "Status?", "claude", "complete", 2).unwrap();
        assert_eq!(get_chat(&c, a.id).unwrap().title, "Status?");
        add_message(&c, a.id, "user", "Other", "claude", "complete", 3).unwrap();
        assert_eq!(get_chat(&c, a.id).unwrap().title, "Status?");
        let b = create_chat(&c, None, 1).unwrap();
        rename_chat(&c, b.id, "Mine").unwrap();
        add_message(&c, b.id, "user", "Later", "claude", "complete", 2).unwrap();
        assert_eq!(get_chat(&c, b.id).unwrap().title, "Mine");
    }

    #[test]
    fn rename_rejects_empty_and_long() {
        let c = mem();
        let a = create_chat(&c, None, 1).unwrap();
        assert!(rename_chat(&c, a.id, "   ").is_err());
        assert!(rename_chat(&c, a.id, &"x".repeat(81)).is_err());
        assert_eq!(rename_chat(&c, a.id, "  ok  ").unwrap().title, "ok");
        assert!(rename_chat(&c, a.id, &"x".repeat(80)).is_ok());
    }

    #[test]
    fn undo_edit_round_trips_through_json() {
        let u = Undo::Edit { before: "a\n".into(), after: "b\n".into() };
        let json = serde_json::to_string(&u).unwrap();
        assert_eq!(json, r#"{"kind":"edit","before":"a\n","after":"b\n"}"#);
        assert_eq!(serde_json::from_str::<Undo>(&json).unwrap(), u);
    }

    #[test]
    fn archive_round_trip() {
        let c = mem();
        let a = create_chat(&c, None, 1).unwrap();
        assert!(set_archived(&c, a.id, true).unwrap().archived);
        assert!(!set_archived(&c, a.id, false).unwrap().archived);
    }

    #[test]
    fn finish_message_stores_error_and_actions() {
        let c = mem();
        let a = create_chat(&c, None, 1).unwrap();
        let m = add_message(&c, a.id, "mohawer", "", "claude", "streaming", 2).unwrap();
        let err = ChatError { kind: "limit".into(), message: "m".into(), resets_at: Some(5) };
        let act = ActionResult {
            kind: "move".into(),
            ok: true,
            line: "Moved".into(),
            story_id: "STORY-1".into(),
            undo: Some(Undo::Move { before: "a".into(), after: "b".into() }),
            ..Default::default()
        };
        let f = finish_message(&c, m.id, "done", "failed", Some(&err), std::slice::from_ref(&act)).unwrap();
        assert_eq!(f.text, "done");
        assert_eq!(f.state, "failed");
        assert_eq!(f.error, Some(err));
        assert_eq!(f.actions, vec![act.clone()]);
        let mut undone = act;
        undone.undone = true;
        let s = set_actions(&c, m.id, &[undone.clone()]).unwrap();
        assert_eq!(s.actions, vec![undone]);
        assert_eq!(get_message(&c, m.id).unwrap().id, m.id);
        delete_message(&c, m.id).unwrap();
        assert!(get_message(&c, m.id).is_err());
    }

    #[test]
    fn delete_chat_removes_its_messages_only() {
        let c = mem();
        let a = create_chat(&c, None, 1).unwrap();
        let b = create_chat(&c, None, 1).unwrap();
        add_message(&c, a.id, "user", "x", "", "complete", 2).unwrap();
        add_message(&c, b.id, "user", "y", "", "complete", 2).unwrap();
        delete_chat(&c, a.id).unwrap();
        assert!(get_chat(&c, a.id).is_err());
        assert!(messages(&c, a.id).unwrap().is_empty());
        assert_eq!(messages(&c, b.id).unwrap().len(), 1);
    }

    #[test]
    fn fail_interrupted_marks_streaming_rows() {
        let c = mem();
        let a = create_chat(&c, None, 1).unwrap();
        let s = add_message(&c, a.id, "mohawer", "par", "claude", "streaming", 2).unwrap();
        let d = add_message(&c, a.id, "mohawer", "ok", "claude", "complete", 3).unwrap();
        assert_eq!(fail_interrupted(&c).unwrap(), 1);
        let s = get_message(&c, s.id).unwrap();
        assert_eq!(s.state, "failed");
        assert_eq!(s.error.unwrap().kind, "interrupted");
        assert_eq!(get_message(&c, d.id).unwrap().state, "complete");
    }

    #[test]
    fn corrupt_action_json_reads_as_empty() {
        let c = mem();
        let a = create_chat(&c, None, 1).unwrap();
        let m = add_message(&c, a.id, "mohawer", "t", "", "complete", 2).unwrap();
        c.execute("UPDATE chat_messages SET actions = 'nope', error = '{bad' WHERE id = ?1", [m.id]).unwrap();
        let r = get_message(&c, m.id).unwrap();
        assert!(r.actions.is_empty());
        assert!(r.error.is_none());
    }

    #[test]
    fn idea_session_round_trip() {
        let c = mem();
        let a = create_chat(&c, None, 1).unwrap();
        assert!(idea_get(&c, a.id).unwrap().is_none());
        assert!(!idea_active(&c, a.id).unwrap());
        idea_start(&c, a.id, 5).unwrap();
        assert!(idea_active(&c, a.id).unwrap());
        let st = IdeaState { now: Some("users".into()), ..Default::default() };
        idea_set_state(&c, a.id, &st).unwrap();
        idea_hold_brief(&c, a.id, &serde_json::json!({"k": 1}), 7).unwrap();
        let s = idea_get(&c, a.id).unwrap().unwrap();
        assert_eq!(s.state, st);
        assert_eq!(s.started_at, 5);
        assert_eq!(s.brief_after, Some(7));
        idea_set_group(&c, a.id, 3).unwrap();
        assert_eq!(idea_get(&c, a.id).unwrap().unwrap().group_id, Some(3));
        idea_end(&c, a.id, 9).unwrap();
        assert!(!idea_active(&c, a.id).unwrap());
        let s = idea_get(&c, a.id).unwrap().unwrap();
        assert_eq!(s.ended_at, Some(9));
        assert!(s.brief.is_none());
    }

    #[test]
    fn unreadable_state_reads_as_default() {
        let c = mem();
        let a = create_chat(&c, None, 1).unwrap();
        idea_start(&c, a.id, 5).unwrap();
        c.execute("UPDATE idea_sessions SET state = 'junk'", []).unwrap();
        assert_eq!(idea_get(&c, a.id).unwrap().unwrap().state, IdeaState::default());
    }

    #[test]
    fn held_brief_is_dropped() {
        let c = mem();
        let a = create_chat(&c, None, 1).unwrap();
        idea_start(&c, a.id, 5).unwrap();
        idea_hold_brief(&c, a.id, &serde_json::json!({"a": "b"}), 2).unwrap();
        assert!(idea_get(&c, a.id).unwrap().unwrap().brief.is_some());
        idea_drop_brief(&c, a.id).unwrap();
        assert!(idea_get(&c, a.id).unwrap().unwrap().brief.is_none());
    }

    /// "Not yet" closes the save card and keeps the brief; holding the brief
    /// again (`$project-end` with nothing new said) opens it again.
    #[test]
    fn not_yet_closes_the_card_until_the_brief_is_held_again() {
        let c = mem();
        let a = create_chat(&c, None, 1).unwrap();
        assert!(idea_close_card(&c, a.id).is_err(), "no session");
        idea_start(&c, a.id, 5).unwrap();
        idea_hold_brief(&c, a.id, &serde_json::json!({"a": "b"}), 2).unwrap();
        assert!(!idea_card_closed(&c, a.id).unwrap());
        idea_close_card(&c, a.id).unwrap();
        assert!(idea_card_closed(&c, a.id).unwrap());
        assert!(idea_get(&c, a.id).unwrap().unwrap().brief.is_some(), "the brief stays held");
        idea_hold_brief(&c, a.id, &serde_json::json!({"a": "b"}), 3).unwrap();
        assert!(!idea_card_closed(&c, a.id).unwrap());
        // A restarted session starts with the card not closed.
        idea_close_card(&c, a.id).unwrap();
        idea_start(&c, a.id, 9).unwrap();
        assert!(!idea_card_closed(&c, a.id).unwrap());
    }

    /// Spec §15.2: a pause keeps the stops and `now`, drops a held brief, and
    /// leaves the chat out of idea mode; only an active session pauses.
    #[test]
    fn pause_keeps_the_stops_and_drops_the_brief() {
        let c = mem();
        let a = create_chat(&c, None, 1).unwrap();
        assert!(idea_pause(&c, a.id, 2).is_err(), "no session");
        idea_start(&c, a.id, 5).unwrap();
        let mut st = IdeaState::default();
        st.stops.insert("problem".into(), crate::idea::StopState::Settled);
        st.now = Some("stack".into());
        idea_set_state(&c, a.id, &st).unwrap();
        idea_hold_brief(&c, a.id, &serde_json::json!({"a": "b"}), 2).unwrap();
        idea_pause(&c, a.id, 8).unwrap();
        let s = idea_get(&c, a.id).unwrap().unwrap();
        assert_eq!(s.state, st, "stops and now kept");
        assert!(s.brief.is_none() && s.brief_after.is_none(), "the held brief is dropped");
        assert_eq!((s.paused_at, s.ended_at), (Some(8), None));
        assert!(s.paused() && !s.active());
        assert!(!idea_active(&c, a.id).unwrap(), "a paused chat is not in idea mode");
        assert!(idea_pause(&c, a.id, 9).is_err(), "already paused");
        // An ended session does not pause.
        let b = create_chat(&c, None, 1).unwrap();
        idea_start(&c, b.id, 5).unwrap();
        idea_end(&c, b.id, 6).unwrap();
        assert!(idea_pause(&c, b.id, 7).is_err());
    }

    /// Spec §15.2: `$project-start` on a paused chat resumes the same session;
    /// `idea_start` (which starts over) refuses a paused one.
    #[test]
    fn start_on_a_paused_chat_resumes_with_the_same_stops() {
        let c = mem();
        let a = create_chat(&c, None, 1).unwrap();
        assert!(idea_resume(&c, a.id).is_err(), "no session");
        idea_start(&c, a.id, 5).unwrap();
        assert!(idea_resume(&c, a.id).is_err(), "not paused");
        let mut st = IdeaState::default();
        st.stops.insert("stack".into(), crate::idea::StopState::AgreedCall);
        st.now = Some("storage".into());
        idea_set_state(&c, a.id, &st).unwrap();
        idea_pause(&c, a.id, 8).unwrap();
        assert!(idea_start(&c, a.id, 9).is_err(), "a paused session is never started over");
        let s = idea_resume(&c, a.id).unwrap();
        assert_eq!((s.state, s.started_at, s.paused_at), (st, 5, None));
        assert!(idea_active(&c, a.id).unwrap());
    }

    /// A message stored while the chat's session is paused carries the mark;
    /// before the session, while active and after the resume it does not.
    #[test]
    fn messages_stored_while_paused_are_marked() {
        let c = mem();
        let a = create_chat(&c, None, 1).unwrap();
        let before = add_message(&c, a.id, "user", "an idea", "", "complete", 2).unwrap();
        idea_start(&c, a.id, 3).unwrap();
        let on = add_message(&c, a.id, "user", "for photos", "", "complete", 4).unwrap();
        idea_pause(&c, a.id, 5).unwrap();
        let off = add_message(&c, a.id, "user", "what's the weather", "", "complete", 6).unwrap();
        let off_reply = add_message(&c, a.id, "mohawer", "", "claude", "streaming", 6).unwrap();
        idea_resume(&c, a.id).unwrap();
        let back = add_message(&c, a.id, "mohawer", "Welcome back", "claude", "complete", 7).unwrap();
        let marks: Vec<bool> = [before, on, off, off_reply, back].iter().map(|m| get_message(&c, m.id).unwrap().idea_off).collect();
        assert_eq!(marks, vec![false, false, true, true, false]);
        assert!(messages(&c, a.id).unwrap()[2].idea_off);
        // Another chat is not marked by this one's pause.
        let b = create_chat(&c, None, 1).unwrap();
        idea_pause(&c, a.id, 8).ok();
        assert!(!add_message(&c, b.id, "user", "x", "", "complete", 9).unwrap().idea_off);
    }

    #[test]
    fn move_chat_sets_group() {
        let c = mem();
        c.execute("INSERT INTO project_groups (id, name) VALUES (4, 'Proj')", []).unwrap();
        let a = create_chat(&c, None, 1).unwrap();
        add_message(&c, a.id, "user", "hi", "claude", "complete", 2).unwrap();
        let m = move_chat(&c, a.id, 4, "Proj").unwrap();
        assert_eq!(m.group_id, Some(4));
        assert_eq!(m.group_name, "Proj");
        assert_eq!(messages(&c, a.id).unwrap().len(), 1);
    }

    #[test]
    fn a_note_does_not_retitle_the_chat() {
        let c = mem();
        let a = create_chat(&c, None, 1).unwrap();
        let n = add_note(&c, a.id, "Saved", 2).unwrap();
        assert_eq!(n.role, ROLE_NOTE);
        assert_eq!(n.state, "complete");
        assert_eq!(get_chat(&c, a.id).unwrap().title, NEW_CHAT_TITLE);
    }

    /// Ledger m13: a keyword is not what a chat is about; the next message names it.
    #[test]
    fn keyword_rows_never_retitle_a_new_chat() {
        let c = mem();
        let a = create_chat(&c, None, 1).unwrap();
        add_message(&c, a.id, "user", " $Project-Start ", "", "complete", 2).unwrap();
        add_message(&c, a.id, "user", "$project-end", "", "complete", 3).unwrap();
        assert_eq!(get_chat(&c, a.id).unwrap().title, NEW_CHAT_TITLE);
        add_message(&c, a.id, "user", "A disk inspector", "", "complete", 4).unwrap();
        assert_eq!(get_chat(&c, a.id).unwrap().title, "A disk inspector");
    }

    /// The writing run's streaming reply row ends as Mezkaa's note, keeping its id.
    #[test]
    fn a_reply_row_becomes_a_note_in_place() {
        let c = mem();
        let a = create_chat(&c, None, 1).unwrap();
        let r = add_message(&c, a.id, "mohawer", "", "claude", "streaming", 2).unwrap();
        let n = note_in_place(&c, r.id, "The brief is written.").unwrap();
        assert_eq!((n.id, n.role.as_str(), n.text.as_str(), n.state.as_str(), n.engine.as_str()), (r.id, ROLE_NOTE, "The brief is written.", "complete", ""));
        assert!(n.error.is_none() && n.actions.is_empty());
        assert!(note_in_place(&c, 999, "x").is_err(), "a row that is gone");
    }
}
