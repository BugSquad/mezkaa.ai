//! SQLite persistence: project group registry + app_state key/value, the chats, and the list of sent Telegram alerts (`telegram_alerts`: a reference, what it answers, the message id; no token, chat id or text), and the feedback on a feature's PR (`feedback_points`, `feedback_shots`, `feedback_rounds`, `feedback_checks`; read and written by `feedback_store.rs`).
//! This DB is a cache/index — the in-repo `.mezkaa/config.toml` is the source
//! of truth for component config. Timestamps use SQLite's `CURRENT_TIMESTAMP`.

use rusqlite::{params, Connection};
use serde::Serialize;
use std::path::Path;
use std::sync::Mutex;

/// Tauri managed state wrapping the single shared connection.
pub struct Db(pub Mutex<Connection>);

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct ProjectGroupSummary {
    pub id: i64,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub last_opened_at: Option<String>,
    pub component_count: i64,
}

/// Add `column` to `table` if it is not already present. Idempotent — used to
/// evolve a schema created by an earlier release. `table`/`column`/`decl` are
/// internal constants (no user input), so string interpolation is safe here.
fn add_column_if_missing(
    conn: &Connection,
    table: &str,
    column: &str,
    decl: &str,
) -> Result<(), String> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(|e| e.to_string())?;
    let existing: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(1))
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .collect();
    if !existing.iter().any(|c| c == column) {
        conn.execute(&format!("ALTER TABLE {table} ADD COLUMN {column} {decl}"), [])
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// The database's file name in the app data folder.
pub const DB_FILE: &str = "mezkaa.db";

/// Create tables if absent and set the schema version.
pub fn migrate(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS project_groups (
            id INTEGER PRIMARY KEY,
            name TEXT NOT NULL,
            type TEXT NOT NULL DEFAULT 'coding',
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            last_opened_at TEXT
        );
        CREATE TABLE IF NOT EXISTS project_group_components (
            group_id INTEGER NOT NULL,
            path TEXT NOT NULL,
            position INTEGER NOT NULL,
            PRIMARY KEY (group_id, path)
        );
        CREATE TABLE IF NOT EXISTS app_state (
            key TEXT PRIMARY KEY,
            value TEXT
        );
        CREATE TABLE IF NOT EXISTS chat_sessions (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            group_id INTEGER,
            group_name TEXT NOT NULL DEFAULT '',
            title TEXT NOT NULL,
            archived INTEGER NOT NULL DEFAULT 0,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS chat_messages (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            chat_id INTEGER NOT NULL,
            role TEXT NOT NULL,
            text TEXT NOT NULL DEFAULT '',
            engine TEXT NOT NULL DEFAULT '',
            state TEXT NOT NULL,
            error TEXT,
            actions TEXT NOT NULL DEFAULT '[]',
            created_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS idea_sessions (
            chat_id INTEGER PRIMARY KEY,
            started_at INTEGER NOT NULL,
            ended_at INTEGER,
            state TEXT NOT NULL DEFAULT '{}',
            brief TEXT,
            brief_after INTEGER,
            group_id INTEGER,
            card_closed INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS project_numbers (group_id INTEGER PRIMARY KEY, last_n INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS chat_story_numbers (component_path TEXT PRIMARY KEY, last_n INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS telegram_alerts (
            ref TEXT PRIMARY KEY,
            group_id INTEGER NOT NULL,
            notice_id TEXT NOT NULL,
            story TEXT NOT NULL,
            kind TEXT NOT NULL,
            message_id INTEGER,
            sent_ms INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS feedback_points (
            id TEXT PRIMARY KEY,
            group_id INTEGER NOT NULL,
            slug TEXT NOT NULL,
            component TEXT NOT NULL,
            source TEXT NOT NULL,
            gh_id TEXT,
            parts TEXT NOT NULL DEFAULT '[]',
            author TEXT NOT NULL DEFAULT '',
            bot INTEGER NOT NULL DEFAULT 0,
            text TEXT NOT NULL DEFAULT '',
            context TEXT,
            path TEXT,
            line INTEGER,
            url TEXT,
            created_ms INTEGER NOT NULL,
            ticked INTEGER NOT NULL DEFAULT 0,
            state TEXT NOT NULL,
            round INTEGER,
            reported INTEGER
        );
        CREATE INDEX IF NOT EXISTS idx_feedback_points_feature ON feedback_points(group_id, slug);
        CREATE TABLE IF NOT EXISTS feedback_shots (
            id TEXT PRIMARY KEY,
            point_id TEXT,
            group_id INTEGER NOT NULL,
            file TEXT NOT NULL,
            name TEXT NOT NULL DEFAULT '',
            bytes INTEGER NOT NULL,
            added_ms INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS feedback_rounds (
            group_id INTEGER NOT NULL,
            slug TEXT NOT NULL,
            n INTEGER NOT NULL,
            ticket TEXT NOT NULL,
            ticket_file TEXT NOT NULL,
            sent_ms INTEGER NOT NULL,
            waiting INTEGER NOT NULL DEFAULT 0,
            not_started TEXT,
            ended TEXT,
            summaries TEXT NOT NULL DEFAULT '[]',
            PRIMARY KEY (group_id, slug, n)
        );
        CREATE TABLE IF NOT EXISTS feedback_checks (
            group_id INTEGER NOT NULL,
            slug TEXT NOT NULL,
            component TEXT NOT NULL,
            checked_ms INTEGER NOT NULL,
            ok INTEGER NOT NULL,
            error TEXT,
            state TEXT,
            left_out INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (group_id, slug, component)
        );
        -- Runs on every open, so a database already at version 3 gains it too.
        CREATE INDEX IF NOT EXISTS idx_chat_messages_chat ON chat_messages(chat_id);
        PRAGMA user_version = 3;",
    )
    .map_err(|e| e.to_string())?;

    // Back-compat: a project_groups table created by an earlier release lacks
    // the `type` column; CREATE TABLE IF NOT EXISTS won't add it. Existing rows
    // default to 'coding'.
    add_column_if_missing(conn, "project_groups", "type", "TEXT NOT NULL DEFAULT 'coding'")?;
    // An idea_sessions table made before "Not yet" was stored lacks the flag.
    add_column_if_missing(conn, "idea_sessions", "card_closed", "INTEGER NOT NULL DEFAULT 0")?;
    // Spec §15.2: a paused idea session, and the messages stored while paused.
    add_column_if_missing(conn, "idea_sessions", "paused_at", "INTEGER")?;
    add_column_if_missing(conn, "chat_messages", "idea_off", "INTEGER NOT NULL DEFAULT 0")?;
    // The project's key (`TIDE`), derived once from its name and then kept.
    add_column_if_missing(conn, "project_groups", "key", "TEXT NOT NULL DEFAULT ''")?;
    Ok(())
}

/// The project's stored key. When none is stored yet it is derived from the
/// name, stored and returned; it is never derived again.
pub fn project_key(conn: &Connection, group_id: i64) -> Result<String, String> {
    let (name, key): (String, String) = conn
        .query_row("SELECT name, key FROM project_groups WHERE id = ?1", params![group_id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .map_err(|e| e.to_string())?;
    if !key.is_empty() {
        return Ok(key);
    }
    let key = crate::keys::project_key(&name);
    conn.execute("UPDATE project_groups SET key = ?1 WHERE id = ?2", params![key, group_id])
        .map_err(|e| e.to_string())?;
    Ok(key)
}

/// Reserves `k` consecutive numbers: the first is `max(last_n, highest_in_use) + 1`
/// and `last_n` moves to the last, in one transaction.
pub fn reserve_numbers(conn: &Connection, group_id: i64, highest_in_use: u32, k: u32) -> Result<u32, String> {
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    let stored: i64 = match tx.query_row(
        "SELECT last_n FROM project_numbers WHERE group_id = ?1",
        params![group_id],
        |r| r.get(0),
    ) {
        Ok(n) => n,
        Err(rusqlite::Error::QueryReturnedNoRows) => 0,
        Err(e) => return Err(e.to_string()),
    };
    let first = stored.max(i64::from(highest_in_use)) + 1;
    tx.execute(
        "INSERT INTO project_numbers (group_id, last_n) VALUES (?1, ?2)
         ON CONFLICT(group_id) DO UPDATE SET last_n = excluded.last_n",
        params![group_id, first - 1 + i64::from(k)],
    )
    .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    u32::try_from(first).map_err(|e| e.to_string())
}

/// The project a component path belongs to: the oldest one holding it (a component shared by
/// two projects belongs to the first); `None` when no project holds it.
pub fn group_of_component(conn: &Connection, path: &str) -> Result<Option<i64>, String> {
    match conn.query_row(
        "SELECT group_id FROM project_group_components WHERE path = ?1 ORDER BY group_id LIMIT 1",
        params![path],
        |r| r.get(0),
    ) {
        Ok(id) => Ok(Some(id)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// The highest number the retired per-component chat counter (`chat_story_numbers`) ever
/// handed out for any of `paths`; 0 when none. It is only read: a `STORY-n` it issued may
/// be gone from disk yet still named in timeline events, notices, answers and PR records.
pub fn retired_chat_number(conn: &Connection, paths: &[String]) -> Result<u32, String> {
    let mut stmt = conn
        .prepare("SELECT last_n FROM chat_story_numbers WHERE component_path = ?1")
        .map_err(|e| e.to_string())?;
    let mut high: i64 = 0;
    for p in paths {
        let rows = stmt.query_map(params![p], |r| r.get::<_, i64>(0)).map_err(|e| e.to_string())?;
        for n in rows {
            high = high.max(n.map_err(|e| e.to_string())?);
        }
    }
    Ok(u32::try_from(high.max(0)).unwrap_or(u32::MAX))
}

/// Open a connection at `path` and migrate it.
pub fn open(path: &Path) -> Result<Connection, String> {
    let conn = Connection::open(path).map_err(|e| e.to_string())?;
    migrate(&conn)?;
    Ok(conn)
}

fn row_to_group(row: &rusqlite::Row) -> rusqlite::Result<ProjectGroupSummary> {
    Ok(ProjectGroupSummary {
        id: row.get(0)?,
        name: row.get(1)?,
        kind: row.get(2)?,
        last_opened_at: row.get(3)?,
        component_count: row.get(4)?,
    })
}

const GROUP_SELECT: &str = "SELECT g.id, g.name, g.type, g.last_opened_at,
        (SELECT COUNT(*) FROM project_group_components c WHERE c.group_id = g.id)
     FROM project_groups g";

/// Insert a group (with its project type) and its ordered component paths
/// inside one transaction. Any failure rolls the whole insert back.
pub fn insert_group(
    conn: &Connection,
    name: &str,
    kind: &str,
    paths: &[String],
) -> Result<ProjectGroupSummary, String> {
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    tx.execute(
        "INSERT INTO project_groups (name, type) VALUES (?1, ?2)",
        params![name, kind],
    )
    .map_err(|e| e.to_string())?;
    let id = tx.last_insert_rowid();
    for (i, p) in paths.iter().enumerate() {
        tx.execute(
            "INSERT INTO project_group_components (group_id, path, position) VALUES (?1, ?2, ?3)",
            params![id, p, i as i64],
        )
        .map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    get_group(conn, id)
}

/// All groups, most-recently-opened first (never-opened sort last by id).
pub fn list_groups(conn: &Connection) -> Result<Vec<ProjectGroupSummary>, String> {
    let sql = format!(
        "{GROUP_SELECT} ORDER BY g.last_opened_at IS NULL, g.last_opened_at DESC, g.id DESC"
    );
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let rows = stmt.query_map([], row_to_group).map_err(|e| e.to_string())?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(|e| e.to_string())
}

pub fn get_group(conn: &Connection, id: i64) -> Result<ProjectGroupSummary, String> {
    let sql = format!("{GROUP_SELECT} WHERE g.id = ?1");
    conn.query_row(&sql, params![id], row_to_group)
        .map_err(|e| format!("project group {id} not found: {e}"))
}

/// Component paths for a group, in stored order.
pub fn group_component_paths(conn: &Connection, id: i64) -> Result<Vec<String>, String> {
    let mut stmt = conn
        .prepare("SELECT path FROM project_group_components WHERE group_id = ?1 ORDER BY position")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(params![id], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(|e| e.to_string())
}

pub fn mark_group_opened(conn: &Connection, id: i64) -> Result<(), String> {
    conn.execute(
        "UPDATE project_groups SET last_opened_at = CURRENT_TIMESTAMP WHERE id = ?1",
        params![id],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Remove a group and its component rows in one transaction. When the saved
/// selection (`active_group_id`) points at this group, it and
/// `active_component_path` are reset to `""`; another group's selection is left
/// alone. Never touches any component's `.mezkaa/`.
pub fn remove_group(conn: &Connection, id: i64) -> Result<(), String> {
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    tx.execute(
        "UPDATE chat_sessions SET archived = 1, group_id = NULL,
             group_name = COALESCE((SELECT name FROM project_groups WHERE id = ?1), group_name)
         WHERE group_id = ?1",
        params![id],
    )
    .map_err(|e| e.to_string())?;
    tx.execute("DELETE FROM project_group_components WHERE group_id = ?1", params![id])
        .map_err(|e| e.to_string())?;
    tx.execute("DELETE FROM project_groups WHERE id = ?1", params![id])
        .map_err(|e| e.to_string())?;
    if get_app_state(&tx, "active_group_id")?.as_deref() == Some(id.to_string().as_str()) {
        set_app_state(&tx, "active_group_id", "")?;
        set_app_state(&tx, "active_component_path", "")?;
    }
    tx.commit().map_err(|e| e.to_string())
}

pub fn get_app_state(conn: &Connection, key: &str) -> Result<Option<String>, String> {
    conn.query_row(
        "SELECT value FROM app_state WHERE key = ?1",
        params![key],
        |r| r.get::<_, String>(0),
    )
    .map(Some)
    .or_else(|e| match e {
        rusqlite::Error::QueryReturnedNoRows => Ok(None),
        other => Err(other.to_string()),
    })
}

pub fn set_app_state(conn: &Connection, key: &str, value: &str) -> Result<(), String> {
    conn.execute(
        "INSERT INTO app_state (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// The DB's current timestamp string (SQLite `CURRENT_TIMESTAMP`, UTC).
pub fn current_timestamp(conn: &Connection) -> Result<String, String> {
    conn.query_row("SELECT CURRENT_TIMESTAMP", [], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())
}

/// The Mac's own wall time, `YYYY-MM-DD HH:MM:SS`, for text a person reads
/// (a brief's footer). Stored times that are compared stay UTC (`current_timestamp`).
pub fn current_local_timestamp(conn: &Connection) -> Result<String, String> {
    conn.query_row("SELECT datetime('now','localtime')", [], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())
}

/// One sent alert in Mezkaa's own list: the reference a button carries, and
/// what it answers. No token, no chat id, no message text.
#[derive(Debug, Clone, PartialEq)]
pub struct AlertRow {
    pub r#ref: String,
    pub group_id: i64,
    pub notice_id: String,
    pub story: String,
    pub kind: String,
    pub message_id: Option<i64>,
    pub sent_ms: u64,
}

const ALERTS_KEPT: i64 = 500;

/// Adds a row, then keeps the latest 500 by `sent_ms`, in one transaction.
pub fn add_alert(conn: &Connection, row: &AlertRow) -> Result<(), String> {
    let e = |e: rusqlite::Error| e.to_string();
    conn.execute_batch("BEGIN IMMEDIATE").map_err(e)?;
    let run = || -> Result<(), String> {
        conn.execute(
            "INSERT OR REPLACE INTO telegram_alerts (ref, group_id, notice_id, story, kind, message_id, sent_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![row.r#ref, row.group_id, row.notice_id, row.story, row.kind, row.message_id, row.sent_ms as i64],
        )
        .map_err(e)?;
        conn.execute(
            "DELETE FROM telegram_alerts WHERE ref NOT IN
             (SELECT ref FROM telegram_alerts ORDER BY sent_ms DESC, rowid DESC LIMIT ?1)",
            [ALERTS_KEPT],
        )
        .map_err(e)?;
        Ok(())
    };
    match run() {
        Ok(()) => conn.execute_batch("COMMIT").map_err(e),
        Err(err) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(err)
        }
    }
}

pub fn set_alert_message(conn: &Connection, r: &str, message_id: i64) -> Result<(), String> {
    conn.execute("UPDATE telegram_alerts SET message_id = ?2 WHERE ref = ?1", rusqlite::params![r, message_id])
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn alert_where(conn: &Connection, clause: &str, keys: &[rusqlite::types::Value]) -> Result<Option<AlertRow>, String> {
    use rusqlite::OptionalExtension;
    conn.query_row(
        &format!("SELECT ref, group_id, notice_id, story, kind, message_id, sent_ms FROM telegram_alerts WHERE {clause}"),
        rusqlite::params_from_iter(keys),
        |r| {
            Ok(AlertRow {
                r#ref: r.get(0)?,
                group_id: r.get(1)?,
                notice_id: r.get(2)?,
                story: r.get(3)?,
                kind: r.get(4)?,
                message_id: r.get(5)?,
                sent_ms: r.get::<_, i64>(6)? as u64,
            })
        },
    )
    .optional()
    .map_err(|e| e.to_string())
}

pub fn alert_by_ref(conn: &Connection, r: &str) -> Result<Option<AlertRow>, String> {
    alert_where(conn, "ref = ?1", &[r.to_string().into()])
}

pub fn alert_by_message(conn: &Connection, message_id: i64) -> Result<Option<AlertRow>, String> {
    alert_where(conn, "message_id = ?1", &[message_id.into()])
}

/// The latest sent alert of a notice: the message an answer's later lines
/// reply to.
pub fn alert_by_notice(conn: &Connection, group_id: i64, notice_id: &str) -> Result<Option<AlertRow>, String> {
    alert_where(
        conn,
        "group_id = ?1 AND notice_id = ?2 ORDER BY sent_ms DESC, rowid DESC LIMIT 1",
        &[group_id.into(), notice_id.to_string().into()],
    )
}

/// Disconnect forgets every sent alert.
pub fn clear_alerts(conn: &Connection) -> Result<(), String> {
    conn.execute("DELETE FROM telegram_alerts", []).map(|_| ()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a person reads (a brief's "Generated … on"): the Mac's own time,
    /// `YYYY-MM-DD HH:MM:SS`, the same value SQLite gives for 'localtime'.
    #[test]
    fn local_timestamp_is_the_local_wall_time() {
        let c = Connection::open_in_memory().unwrap();
        let ts = current_local_timestamp(&c).unwrap();
        assert_eq!(ts.len(), 19, "{ts}");
        let expect: String = c.query_row("SELECT datetime('now','localtime')", [], |r| r.get(0)).unwrap();
        // Same minute (the two reads may straddle a second).
        assert_eq!(&ts[..16], &expect[..16]);
    }

    fn mem() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        migrate(&c).unwrap();
        c
    }

    #[test]
    fn key_is_stored_once() {
        let c = mem();
        c.execute("INSERT INTO project_groups (name) VALUES ('Tidepool')", []).unwrap();
        let id = c.last_insert_rowid();
        assert_eq!(project_key(&c, id).unwrap(), "TIDE");
        c.execute("UPDATE project_groups SET name = 'Other' WHERE id = ?1", params![id]).unwrap();
        assert_eq!(project_key(&c, id).unwrap(), "TIDE");
    }

    #[test]
    fn group_of_component_is_the_oldest_holder() {
        let c = mem();
        let a = insert_group(&c, "A", "web", &["/x".into(), "/shared".into()]).unwrap().id;
        insert_group(&c, "B", "web", &["/shared".into()]).unwrap();
        assert_eq!(group_of_component(&c, "/x").unwrap(), Some(a));
        assert_eq!(group_of_component(&c, "/shared").unwrap(), Some(a));
        assert_eq!(group_of_component(&c, "/none").unwrap(), None);
    }

    #[test]
    fn reserve_takes_max_and_advances() {
        let c = mem();
        c.execute("INSERT INTO project_numbers (group_id, last_n) VALUES (1, 5)", []).unwrap();
        assert_eq!(reserve_numbers(&c, 1, 9, 3).unwrap(), 10);
        assert_eq!(reserve_numbers(&c, 1, 0, 1).unwrap(), 13);
    }

    /// `rekey_at_launch` sets the counter with `reserve_numbers(.., n, 0)`: it returns the next
    /// free number and leaves `last_n` at `max(stored, n)`, with or without a row.
    #[test]
    fn reserve_zero_sets_the_counter_without_a_row_or_with_one() {
        let c = mem();
        let last = |c: &Connection| -> Option<i64> {
            c.query_row("SELECT last_n FROM project_numbers WHERE group_id = 1", [], |r| r.get(0)).ok()
        };
        assert_eq!(last(&c), None);
        assert_eq!(reserve_numbers(&c, 1, 7, 0).unwrap(), 8, "no row: returns the next number");
        assert_eq!(last(&c), Some(7), "and stores the highest in use, taking none");
        assert_eq!(reserve_numbers(&c, 1, 3, 0).unwrap(), 8, "never lowers the counter");
        assert_eq!(last(&c), Some(7));
        assert_eq!(reserve_numbers(&c, 1, 0, 0).unwrap(), 8);
        assert_eq!(last(&c), Some(7));
        let d = mem();
        assert_eq!(reserve_numbers(&d, 1, 0, 0).unwrap(), 1, "nothing in use: 1, counter 0");
        assert_eq!(last(&d), Some(0));
    }

    #[test]
    fn migrate_creates_tables_and_sets_version() {
        let c = mem();
        let count: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table'
                 AND name IN ('project_groups','project_group_components','app_state')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 3);
        let v: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(v, 3);
    }

    #[test]
    fn migrate_twice_is_harmless() {
        let c = Connection::open_in_memory().unwrap();
        migrate(&c).unwrap();
        c.execute("INSERT INTO idea_sessions (chat_id, started_at) VALUES (1, 5)", []).unwrap();
        migrate(&c).unwrap();
        let n: i64 = c.query_row("SELECT COUNT(*) FROM idea_sessions", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
    }

    /// A store made before pausing existed gains `paused_at` and `idea_off`;
    /// its rows read as not paused and not marked.
    #[test]
    fn an_older_store_gains_the_pause_columns() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE chat_messages (id INTEGER PRIMARY KEY AUTOINCREMENT, chat_id INTEGER NOT NULL, role TEXT NOT NULL,
                 text TEXT NOT NULL DEFAULT '', engine TEXT NOT NULL DEFAULT '', state TEXT NOT NULL, error TEXT,
                 actions TEXT NOT NULL DEFAULT '[]', created_at INTEGER NOT NULL);
             CREATE TABLE idea_sessions (chat_id INTEGER PRIMARY KEY, started_at INTEGER NOT NULL, ended_at INTEGER,
                 state TEXT NOT NULL DEFAULT '{}', brief TEXT, brief_after INTEGER, group_id INTEGER);
             INSERT INTO chat_messages (chat_id, role, state, created_at) VALUES (1, 'user', 'complete', 1);
             INSERT INTO idea_sessions (chat_id, started_at) VALUES (1, 1);",
        )
        .unwrap();
        migrate(&c).unwrap();
        let off: i64 = c.query_row("SELECT idea_off FROM chat_messages", [], |r| r.get(0)).unwrap();
        let paused: Option<i64> = c.query_row("SELECT paused_at FROM idea_sessions", [], |r| r.get(0)).unwrap();
        assert_eq!((off, paused), (0, None));
    }

    #[test]
    fn migrate_is_idempotent() {
        let c = mem();
        assert!(migrate(&c).is_ok());
    }

    fn has_chat_index(c: &Connection) -> bool {
        c.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='idx_chat_messages_chat'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
            == 1
    }

    /// A database this branch already took to version 3 before the index
    /// existed gains it on the next open, and stays at version 3.
    #[test]
    fn migrate_adds_the_chat_index_to_a_version_3_database() {
        let c = mem();
        assert!(has_chat_index(&c));
        c.execute_batch("DROP INDEX idx_chat_messages_chat;").unwrap();
        assert!(!has_chat_index(&c));
        let v: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(v, 3);
        migrate(&c).unwrap();
        assert!(has_chat_index(&c));
        let v: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(v, 3);
    }

    #[test]
    fn insert_list_get_paths_remove() {
        let c = mem();
        let paths = vec!["/a/api".to_string(), "/b/cmp".to_string()];
        let g = insert_group(&c, "Lumen", "coding", &paths).unwrap();
        assert_eq!(g.name, "Lumen");
        assert_eq!(g.kind, "coding");
        assert_eq!(g.component_count, 2);

        let all = list_groups(&c).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(get_group(&c, g.id).unwrap().component_count, 2);
        assert_eq!(group_component_paths(&c, g.id).unwrap(), paths);

        remove_group(&c, g.id).unwrap();
        assert!(list_groups(&c).unwrap().is_empty());
        assert!(group_component_paths(&c, g.id).unwrap().is_empty());
    }

    #[test]
    fn mark_opened_orders_list() {
        let c = mem();
        let a = insert_group(&c, "A", "coding", &["/a".to_string()]).unwrap();
        let b = insert_group(&c, "B", "coding", &["/b".to_string()]).unwrap();
        mark_group_opened(&c, a.id).unwrap();
        mark_group_opened(&c, b.id).unwrap();
        assert_eq!(list_groups(&c).unwrap()[0].id, b.id);
        assert!(get_group(&c, b.id).unwrap().last_opened_at.is_some());
    }

    #[test]
    fn stores_and_returns_type() {
        let c = mem();
        let g = insert_group(&c, "Novel", "content creating", &["/m".to_string()]).unwrap();
        assert_eq!(g.kind, "content creating");
        assert_eq!(get_group(&c, g.id).unwrap().kind, "content creating");
        assert_eq!(list_groups(&c).unwrap()[0].kind, "content creating");
    }

    #[test]
    fn missing_type_defaults_to_coding() {
        let c = mem();
        c.execute("INSERT INTO project_groups (name) VALUES ('X')", []).unwrap();
        let id = c.last_insert_rowid();
        assert_eq!(get_group(&c, id).unwrap().kind, "coding");
    }

    #[test]
    fn get_missing_group_errors() {
        let c = mem();
        assert!(get_group(&c, 999).is_err());
    }

    #[test]
    fn app_state_round_trips() {
        let c = mem();
        assert_eq!(get_app_state(&c, "k").unwrap(), None);
        set_app_state(&c, "k", "v1").unwrap();
        assert_eq!(get_app_state(&c, "k").unwrap().as_deref(), Some("v1"));
        set_app_state(&c, "k", "v2").unwrap();
        assert_eq!(get_app_state(&c, "k").unwrap().as_deref(), Some("v2"));
    }

    #[test]
    fn migrate_adds_type_to_preexisting_table() {
        // Simulate the OLD schema: project_groups WITHOUT the `type` column.
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE project_groups (
                id INTEGER PRIMARY KEY,
                name TEXT NOT NULL,
                created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
                last_opened_at TEXT
            );
            CREATE TABLE project_group_components (
                group_id INTEGER NOT NULL,
                path TEXT NOT NULL,
                position INTEGER NOT NULL,
                PRIMARY KEY (group_id, path)
            );
            CREATE TABLE app_state (key TEXT PRIMARY KEY, value TEXT);",
        )
        .unwrap();
        c.execute("INSERT INTO project_groups (name) VALUES ('Old')", []).unwrap();
        let id = c.last_insert_rowid();

        // migrate must add the column (defaulting existing rows to 'coding')
        // so GROUP_SELECT (which references g.type) succeeds.
        migrate(&c).unwrap();
        assert_eq!(get_group(&c, id).unwrap().kind, "coding");
        assert_eq!(list_groups(&c).unwrap().len(), 1);
    }

    #[test]
    fn migrate_type_column_is_idempotent() {
        // Fresh schema already has `type`; running migrate again must not error.
        let c = mem();
        assert!(migrate(&c).is_ok());
        assert!(migrate(&c).is_ok());
    }

    #[test]
    fn current_timestamp_returns_a_string() {
        let c = mem();
        let ts = current_timestamp(&c).unwrap();
        assert!(ts.len() >= 19, "looks like 'YYYY-MM-DD HH:MM:SS'");
    }

    #[test]
    fn remove_group_archives_its_chats() {
        let c = mem();
        let g = insert_group(&c, "Proj", "coding", &[]).unwrap();
        let mine = crate::chat_store::create_chat(&c, Some(g.id), 1).unwrap();
        let all = crate::chat_store::create_chat(&c, None, 1).unwrap();
        remove_group(&c, g.id).unwrap();
        let m = crate::chat_store::get_chat(&c, mine.id).unwrap();
        assert_eq!(m.group_id, None);
        assert!(m.archived);
        assert_eq!(m.group_name, "Proj");
        let a = crate::chat_store::get_chat(&c, all.id).unwrap();
        assert!(!a.archived);
        assert_eq!(a.group_id, None);
    }

    #[test]
    fn remove_group_clears_a_saved_selection_that_points_at_it() {
        let c = mem();
        let g = insert_group(&c, "Lumen", "coding", &["/a/api".to_string(), "/b/cmp".to_string()]).unwrap();
        set_app_state(&c, "active_group_id", &g.id.to_string()).unwrap();
        set_app_state(&c, "active_component_path", "/b/cmp").unwrap();
        remove_group(&c, g.id).unwrap();
        assert_eq!(get_app_state(&c, "active_group_id").unwrap().as_deref(), Some(""));
        assert_eq!(get_app_state(&c, "active_component_path").unwrap().as_deref(), Some(""));
    }

    #[test]
    fn remove_group_keeps_another_groups_saved_selection() {
        let c = mem();
        // Both projects contain /shared; Kept is the selected one.
        let gone = insert_group(&c, "Old", "coding", &["/shared".to_string(), "/old".to_string()]).unwrap();
        let kept = insert_group(&c, "Kept", "coding", &["/shared".to_string()]).unwrap();
        set_app_state(&c, "active_group_id", &kept.id.to_string()).unwrap();
        set_app_state(&c, "active_component_path", "/shared").unwrap();
        remove_group(&c, gone.id).unwrap();
        assert_eq!(get_app_state(&c, "active_group_id").unwrap(), Some(kept.id.to_string()));
        assert_eq!(get_app_state(&c, "active_component_path").unwrap().as_deref(), Some("/shared"));
        assert_eq!(list_groups(&c).unwrap().len(), 1);
    }

    #[test]
    fn remove_group_without_a_saved_selection_saves_none() {
        let c = mem();
        let g = insert_group(&c, "Solo", "coding", &["/solo".to_string()]).unwrap();
        remove_group(&c, g.id).unwrap();
        assert_eq!(get_app_state(&c, "active_group_id").unwrap(), None);
        assert_eq!(get_app_state(&c, "active_component_path").unwrap(), None);
    }

    fn row(r: &str, group: i64, msg: Option<i64>, sent: u64) -> AlertRow {
        AlertRow { r#ref: r.into(), group_id: group, notice_id: format!("n-{r}"), story: "S-1".into(), kind: "parked".into(), message_id: msg, sent_ms: sent }
    }

    #[test]
    fn alerts_round_trip_by_ref_and_by_message() {
        let c = mem();
        add_alert(&c, &row("r1", 3, None, 10)).unwrap();
        assert_eq!(alert_by_ref(&c, "r1").unwrap(), Some(row("r1", 3, None, 10)));
        assert_eq!(alert_by_ref(&c, "nope").unwrap(), None);
        assert_eq!(alert_by_message(&c, 99).unwrap(), None);
        set_alert_message(&c, "r1", 99).unwrap();
        assert_eq!(alert_by_message(&c, 99).unwrap(), Some(row("r1", 3, Some(99), 10)));
        add_alert(&c, &row("r2", 3, Some(100), 11)).unwrap();
        assert_eq!(alert_by_message(&c, 100).unwrap().unwrap().r#ref, "r2");
        assert_eq!(alert_by_notice(&c, 3, "n-r2").unwrap().unwrap().r#ref, "r2");
        assert_eq!(alert_by_notice(&c, 4, "n-r2").unwrap(), None, "another project's notice");
        clear_alerts(&c).unwrap();
        assert_eq!(alert_by_ref(&c, "r1").unwrap(), None);
        assert_eq!(alert_by_notice(&c, 3, "n-r2").unwrap(), None);
        assert_eq!(alert_by_message(&c, 100).unwrap(), None);
    }

    #[test]
    fn only_the_latest_500_are_kept() {
        let c = mem();
        for i in 0..502u64 {
            add_alert(&c, &row(&format!("r{i}"), 1, None, i)).unwrap();
        }
        let n: i64 = c.query_row("SELECT COUNT(*) FROM telegram_alerts", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 500);
        assert_eq!(alert_by_ref(&c, "r0").unwrap(), None);
        assert_eq!(alert_by_ref(&c, "r1").unwrap(), None);
        assert!(alert_by_ref(&c, "r2").unwrap().is_some());
        assert!(alert_by_ref(&c, "r501").unwrap().is_some());
    }
}
