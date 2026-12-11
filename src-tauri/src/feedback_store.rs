//! The store of the feedback on a feature's PR: the tables `feedback_points`,
//! `feedback_shots`, `feedback_rounds` and `feedback_checks` (created by
//! `db::migrate`) and the screenshot files. Functions that take only a
//! `Connection` never touch the disk; `stage_bytes`, `stage_path` and
//! `prune_staged` do, and only inside the folder they are handed (the app's data
//! directory, never a project). A picture is accepted by its first bytes and its
//! size, never by its name, and is stored under an id Mezkaa made: its row
//! first, then its file created new in a folder made when missing, so a
//! repeated id never overwrites or removes another shot's file. A shot is
//! attached only to a new typed point of its own project, once. A round is
//! stored only with points that are all still `New` (`store_round`); otherwise
//! nothing of it is written; a round whose ticket file could not be created is
//! taken back whole (`take_back_round`). Send numbers a round's shots in one
//! run across its points (`name_shots`), and shots are read back by that
//! number, so `shot-10` follows `shot-9`. No GitHub text is interpreted here:
//! it is stored as data.

use crate::feedback::{Merge, Point, PointState, Source, SHOTS_PER_POINT, SHOT_MAX_BYTES};
use rusqlite::{params, Connection, OptionalExtension, Row};
use std::io::Read;
use std::path::Path;

#[derive(Clone, Debug, PartialEq)]
pub struct Shot {
    pub id: String,
    pub point_id: Option<String>,
    pub group_id: i64,
    /// Absolute path of the stored file.
    pub file: String,
    /// `shot-1.png` as shown; empty until the shot is attached.
    pub name: String,
    pub bytes: u64,
    pub added_ms: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RoundRow {
    pub group_id: i64,
    pub slug: String,
    pub n: u32,
    pub ticket: String,
    pub ticket_file: String,
    pub sent_ms: u64,
    pub waiting: bool,
    pub not_started: Option<String>,
    /// in_pr | dropped | not_delivered
    pub ended: Option<String>,
    /// (component, comment link or id)
    pub summaries: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CheckRow {
    pub group_id: i64,
    pub slug: String,
    pub component: String,
    pub checked_ms: u64,
    pub ok: bool,
    pub error: Option<String>,
    pub state: Option<String>,
    pub left_out: usize,
}

fn e(err: rusqlite::Error) -> String {
    err.to_string()
}

fn source_name(s: Source) -> &'static str {
    match s {
        Source::App => "app",
        Source::Comment => "comment",
        Source::Review => "review",
        Source::Thread => "thread",
    }
}

fn source_of(s: &str) -> Result<Source, String> {
    match s {
        "app" => Ok(Source::App),
        "comment" => Ok(Source::Comment),
        "review" => Ok(Source::Review),
        "thread" => Ok(Source::Thread),
        other => Err(format!("unknown point source: {other}")),
    }
}

fn state_name(s: PointState) -> &'static str {
    match s {
        PointState::New => "new",
        PointState::Ignored => "ignored",
        PointState::Sent => "sent",
    }
}

fn state_of(s: &str) -> Result<PointState, String> {
    match s {
        "new" => Ok(PointState::New),
        "ignored" => Ok(PointState::Ignored),
        "sent" => Ok(PointState::Sent),
        other => Err(format!("unknown point state: {other}")),
    }
}

const POINT_COLS: &str = "id, group_id, slug, component, source, gh_id, parts, author, bot, text, context, path, line, url, created_ms, ticked, state, round, reported";

fn row_to_point(r: &Row) -> rusqlite::Result<Result<Point, String>> {
    let parts: String = r.get(6)?;
    let source: String = r.get(4)?;
    let state: String = r.get(16)?;
    let built = (|| -> rusqlite::Result<Point> {
        Ok(Point {
            id: r.get(0)?,
            group_id: r.get(1)?,
            slug: r.get(2)?,
            component: r.get(3)?,
            source: Source::App,
            gh_id: r.get(5)?,
            parts: Vec::new(),
            author: r.get(7)?,
            bot: r.get::<_, i64>(8)? != 0,
            text: r.get(9)?,
            context: r.get(10)?,
            path: r.get(11)?,
            line: r.get::<_, Option<i64>>(12)?.map(|n| n as u32),
            url: r.get(13)?,
            created_ms: r.get::<_, i64>(14)? as u64,
            ticked: r.get::<_, i64>(15)? != 0,
            state: PointState::New,
            round: r.get::<_, Option<i64>>(17)?.map(|n| n as u32),
            reported: r.get::<_, Option<i64>>(18)?.map(|n| n as u32),
        })
    })()?;
    Ok((|| {
        let mut p = built;
        p.source = source_of(&source)?;
        p.state = state_of(&state)?;
        p.parts = serde_json::from_str(&parts).map_err(|e| e.to_string())?;
        Ok(p)
    })())
}

fn collect_points(conn: &Connection, sql: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Vec<Point>, String> {
    let mut st = conn.prepare(sql).map_err(e)?;
    let rows = st.query_map(args, row_to_point).map_err(e)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(e)??);
    }
    Ok(out)
}

/// Every point of a feature (every state), in the order they were added.
pub fn points(conn: &Connection, group_id: i64, slug: &str) -> Result<Vec<Point>, String> {
    collect_points(
        conn,
        &format!("SELECT {POINT_COLS} FROM feedback_points WHERE group_id = ?1 AND slug = ?2 ORDER BY rowid"),
        &[&group_id, &slug],
    )
}

fn insert_point(conn: &Connection, p: &Point) -> Result<(), String> {
    let parts = serde_json::to_string(&p.parts).map_err(|e| e.to_string())?;
    conn.execute(
        &format!("INSERT INTO feedback_points ({POINT_COLS}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19)"),
        params![
            p.id, p.group_id, p.slug, p.component, source_name(p.source), p.gh_id, parts, p.author,
            p.bot as i64, p.text, p.context, p.path, p.line.map(|n| n as i64), p.url, p.created_ms as i64,
            p.ticked as i64, state_name(p.state), p.round.map(|n| n as i64), p.reported.map(|n| n as i64),
        ],
    )
    .map(|_| ())
    .map_err(e)
}

pub fn add_point(conn: &Connection, p: &Point) -> Result<(), String> {
    insert_point(conn, p)
}

/// Edits the text of a `New` App point. `false` when there is no such point.
pub fn set_text(conn: &Connection, id: &str, text: &str) -> Result<bool, String> {
    conn.execute("UPDATE feedback_points SET text = ?2 WHERE id = ?1 AND source = 'app' AND state = 'new'", params![id, text])
        .map(|n| n > 0)
        .map_err(e)
}

/// Deletes a `New` App point and its shots' rows; hands back the shots so the
/// caller can remove their files. Any other point is an error.
pub fn delete_point(conn: &Connection, id: &str) -> Result<Vec<Shot>, String> {
    let tx = conn.unchecked_transaction().map_err(e)?;
    let ok: Option<i64> = tx
        .query_row("SELECT 1 FROM feedback_points WHERE id = ?1 AND source = 'app' AND state = 'new'", [id], |r| r.get(0))
        .optional()
        .map_err(e)?;
    if ok.is_none() {
        return Err("Only a new point added here can be deleted.".to_string());
    }
    let shots = shots_of(&tx, &[id.to_string()])?;
    tx.execute("DELETE FROM feedback_shots WHERE point_id = ?1", [id]).map_err(e)?;
    tx.execute("DELETE FROM feedback_points WHERE id = ?1", [id]).map_err(e)?;
    tx.commit().map_err(e)?;
    Ok(shots)
}

/// Ticks or unticks a `New` point.
pub fn set_tick(conn: &Connection, id: &str, ticked: bool) -> Result<bool, String> {
    conn.execute("UPDATE feedback_points SET ticked = ?2 WHERE id = ?1 AND state = 'new'", params![id, ticked as i64])
        .map(|n| n > 0)
        .map_err(e)
}

/// A GitHub point goes `New` <-> `Ignored`; an ignored point is not ticked.
pub fn set_ignored(conn: &Connection, id: &str, ignored: bool) -> Result<bool, String> {
    let sql = if ignored {
        "UPDATE feedback_points SET state = 'ignored', ticked = 0 WHERE id = ?1 AND source <> 'app' AND state = 'new'"
    } else {
        "UPDATE feedback_points SET state = 'new' WHERE id = ?1 AND source <> 'app' AND state = 'ignored'"
    };
    conn.execute(sql, [id]).map(|n| n > 0).map_err(e)
}

/// Applies a merge in one transaction. An update changes the text and parts
/// only (a tick and a state stay); a `Sent` point is never updated or removed.
pub fn apply_merge(conn: &Connection, m: &Merge) -> Result<(), String> {
    let tx = conn.unchecked_transaction().map_err(e)?;
    for p in &m.add {
        insert_point(&tx, p)?;
    }
    for u in &m.update {
        let parts = serde_json::to_string(&u.parts).map_err(|e| e.to_string())?;
        tx.execute(
            "UPDATE feedback_points SET text = ?2, parts = ?3 WHERE id = ?1 AND state <> 'sent'",
            params![u.id, u.text, parts],
        )
        .map_err(e)?;
    }
    for id in &m.remove {
        tx.execute("DELETE FROM feedback_points WHERE id = ?1 AND state <> 'sent'", [id]).map_err(e)?;
    }
    tx.commit().map_err(e)
}

const ROUND_COLS: &str = "group_id, slug, n, ticket, ticket_file, sent_ms, waiting, not_started, ended, summaries";

fn row_to_round(r: &Row) -> rusqlite::Result<Result<RoundRow, String>> {
    let summaries: String = r.get(9)?;
    let row = RoundRow {
        group_id: r.get(0)?,
        slug: r.get(1)?,
        n: r.get::<_, i64>(2)? as u32,
        ticket: r.get(3)?,
        ticket_file: r.get(4)?,
        sent_ms: r.get::<_, i64>(5)? as u64,
        waiting: r.get::<_, i64>(6)? != 0,
        not_started: r.get(7)?,
        ended: r.get(8)?,
        summaries: Vec::new(),
    };
    Ok(serde_json::from_str(&summaries).map(|s| RoundRow { summaries: s, ..row }).map_err(|e| e.to_string()))
}

fn collect_rounds(conn: &Connection, sql: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Vec<RoundRow>, String> {
    let mut st = conn.prepare(sql).map_err(e)?;
    let rows = st.query_map(args, row_to_round).map_err(e)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(e)??);
    }
    Ok(out)
}

/// The rounds of a feature, oldest first.
pub fn rounds(conn: &Connection, group_id: i64, slug: &str) -> Result<Vec<RoundRow>, String> {
    collect_rounds(
        conn,
        &format!("SELECT {ROUND_COLS} FROM feedback_rounds WHERE group_id = ?1 AND slug = ?2 ORDER BY n"),
        &[&group_id, &slug],
    )
}

/// Every round not yet ended, oldest first.
pub fn open_rounds(conn: &Connection) -> Result<Vec<RoundRow>, String> {
    collect_rounds(
        conn,
        &format!("SELECT {ROUND_COLS} FROM feedback_rounds WHERE ended IS NULL ORDER BY sent_ms, group_id, slug, n"),
        &[],
    )
}

/// Stores a round and marks its points, in one transaction; refused when the
/// feature already has a round that has not ended, other than one the caller
/// worked out to be in the PR (`in_pr`, round numbers: finished, its summary
/// still owed). Each id given must name a
/// `New` point of the feature and is changed exactly once (a `Sent` point is
/// never relabelled, a missing or repeated id is not skipped): otherwise the
/// whole round is refused and nothing is written.
pub fn store_round(conn: &Connection, r: &RoundRow, sent: &[String], ignored: &[String], in_pr: &[u32]) -> Result<(), String> {
    // Dropped without `commit` on every early return: rolled back.
    let tx = conn.unchecked_transaction().map_err(e)?;
    let open: Vec<i64> = {
        let mut st = tx
            .prepare("SELECT n FROM feedback_rounds WHERE group_id = ?1 AND slug = ?2 AND ended IS NULL")
            .map_err(e)?;
        let rows = st.query_map(params![r.group_id, r.slug], |row| row.get(0)).map_err(e)?;
        rows.collect::<Result<_, _>>().map_err(e)?
    };
    if open.iter().any(|n| !in_pr.iter().any(|f| i64::from(*f) == *n)) {
        return Err("This feature already has a feedback round in progress.".to_string());
    }
    let summaries = serde_json::to_string(&r.summaries).map_err(|e| e.to_string())?;
    tx.execute(
        &format!("INSERT INTO feedback_rounds ({ROUND_COLS}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)"),
        params![r.group_id, r.slug, r.n as i64, r.ticket, r.ticket_file, r.sent_ms as i64, r.waiting as i64, r.not_started, r.ended, summaries],
    )
    .map_err(e)?;
    let once = |n: usize, id: &str| {
        if n == 1 {
            Ok(())
        } else {
            Err(format!("The point {id} is no longer new, so the round was not stored."))
        }
    };
    for id in sent {
        let n = tx
            .execute(
                "UPDATE feedback_points SET state = 'sent', round = ?2
                 WHERE id = ?1 AND group_id = ?3 AND slug = ?4 AND state = 'new'",
                params![id, r.n as i64, r.group_id, r.slug],
            )
            .map_err(e)?;
        once(n, id)?;
    }
    for id in ignored {
        let n = tx
            .execute(
                "UPDATE feedback_points SET state = 'ignored', ticked = 0
                 WHERE id = ?1 AND group_id = ?2 AND slug = ?3 AND state = 'new'",
                params![id, r.group_id, r.slug],
            )
            .map_err(e)?;
        once(n, id)?;
    }
    tx.commit().map_err(e)
}

/// Undoes `store_round` for a round whose ticket file could not be created,
/// in one transaction: the row removed, its sent points `New` again (ticks
/// kept), the points it ignored `New` again. Nothing else is touched.
pub fn take_back_round(conn: &Connection, r: &RoundRow, sent: &[String], ignored: &[String]) -> Result<(), String> {
    let tx = conn.unchecked_transaction().map_err(e)?;
    tx.execute(
        "DELETE FROM feedback_rounds WHERE group_id = ?1 AND slug = ?2 AND n = ?3",
        params![r.group_id, r.slug, r.n as i64],
    )
    .map_err(e)?;
    for id in sent {
        tx.execute(
            "UPDATE feedback_points SET state = 'new', round = NULL
             WHERE id = ?1 AND group_id = ?2 AND slug = ?3 AND state = 'sent' AND round = ?4",
            params![id, r.group_id, r.slug, r.n as i64],
        )
        .map_err(e)?;
    }
    for id in ignored {
        tx.execute(
            "UPDATE feedback_points SET state = 'new' WHERE id = ?1 AND group_id = ?2 AND slug = ?3 AND state = 'ignored'",
            params![id, r.group_id, r.slug],
        )
        .map_err(e)?;
    }
    tx.commit().map_err(e)
}

/// Renames shots, `(shot id, name)`, in one transaction: every id must be a
/// stored shot, or nothing is renamed. Send numbers a round's shots in one
/// run across its points with it, so no two in a ticket share a name.
pub fn name_shots(conn: &Connection, names: &[(String, String)]) -> Result<(), String> {
    let tx = conn.unchecked_transaction().map_err(e)?;
    for (id, name) in names {
        let n = tx.execute("UPDATE feedback_shots SET name = ?2 WHERE id = ?1", params![id, name]).map_err(e)?;
        if n != 1 {
            return Err("A screenshot of the round is no longer there.".into());
        }
    }
    tx.commit().map_err(e)
}

/// The number in a shot's name `shot-<n>.<ext>`; 0 for any other name.
fn shot_number(name: &str) -> usize {
    name.strip_prefix("shot-").and_then(|r| r.split('.').next()).and_then(|n| n.parse().ok()).unwrap_or(0)
}

/// SQL ordering shots by the number in their name (`shot-10` after `shot-9`).
const BY_NUMBER: &str = "CAST(substr(s.name, 6) AS INTEGER), s.rowid";

/// Sets whether a round waits for the current run and why it did not start,
/// on a round that has not ended (nothing else of it).
pub fn set_round_start(conn: &Connection, group_id: i64, slug: &str, n: u32, waiting: bool, not_started: Option<&str>) -> Result<(), String> {
    conn.execute(
        "UPDATE feedback_rounds SET waiting = ?4, not_started = ?5
         WHERE group_id = ?1 AND slug = ?2 AND n = ?3 AND ended IS NULL",
        params![group_id, slug, n as i64, waiting as i64, not_started],
    )
    .map(|_| ())
    .map_err(e)
}

/// The project a point belongs to, if the point exists.
pub fn point_group(conn: &Connection, id: &str) -> Result<Option<i64>, String> {
    conn.query_row("SELECT group_id FROM feedback_points WHERE id = ?1", [id], |r| r.get(0)).optional().map_err(e)
}

/// Rewrites a round's mutable fields (not its key, ticket or sent time).
pub fn update_round(conn: &Connection, r: &RoundRow) -> Result<(), String> {
    let summaries = serde_json::to_string(&r.summaries).map_err(|e| e.to_string())?;
    conn.execute(
        "UPDATE feedback_rounds SET waiting = ?4, not_started = ?5, ended = ?6, summaries = ?7
         WHERE group_id = ?1 AND slug = ?2 AND n = ?3",
        params![r.group_id, r.slug, r.n as i64, r.waiting as i64, r.not_started, r.ended, summaries],
    )
    .map(|_| ())
    .map_err(e)
}

/// A dropped round: its `Sent` points are `New` again, unticked.
pub fn reopen_points(conn: &Connection, group_id: i64, slug: &str, n: u32) -> Result<(), String> {
    conn.execute(
        "UPDATE feedback_points SET state = 'new', ticked = 0, round = NULL
         WHERE group_id = ?1 AND slug = ?2 AND round = ?3 AND state = 'sent'",
        params![group_id, slug, n as i64],
    )
    .map(|_| ())
    .map_err(e)
}

/// Records that the points were reported on in round `n`'s summary.
pub fn mark_reported(conn: &Connection, ids: &[String], n: u32) -> Result<(), String> {
    let tx = conn.unchecked_transaction().map_err(e)?;
    for id in ids {
        tx.execute("UPDATE feedback_points SET reported = ?2 WHERE id = ?1", params![id, n as i64]).map_err(e)?;
    }
    tx.commit().map_err(e)
}

/// Stores (replaces) the last check of one component of a feature.
pub fn save_check(conn: &Connection, c: &CheckRow) -> Result<(), String> {
    conn.execute(
        "INSERT OR REPLACE INTO feedback_checks (group_id, slug, component, checked_ms, ok, error, state, left_out)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        params![c.group_id, c.slug, c.component, c.checked_ms as i64, c.ok as i64, c.error, c.state, c.left_out as i64],
    )
    .map(|_| ())
    .map_err(e)
}

pub fn checks(conn: &Connection, group_id: i64) -> Result<Vec<CheckRow>, String> {
    let mut st = conn
        .prepare("SELECT group_id, slug, component, checked_ms, ok, error, state, left_out FROM feedback_checks WHERE group_id = ?1 ORDER BY slug, component")
        .map_err(e)?;
    let rows = st
        .query_map([group_id], |r| {
            Ok(CheckRow {
                group_id: r.get(0)?,
                slug: r.get(1)?,
                component: r.get(2)?,
                checked_ms: r.get::<_, i64>(3)? as u64,
                ok: r.get::<_, i64>(4)? != 0,
                error: r.get(5)?,
                state: r.get(6)?,
                left_out: r.get::<_, i64>(7)? as usize,
            })
        })
        .map_err(e)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(e)
}

const SHOT_COLS: &str = "id, point_id, group_id, file, name, bytes, added_ms";

fn row_to_shot(r: &Row) -> rusqlite::Result<Shot> {
    Ok(Shot {
        id: r.get(0)?,
        point_id: r.get(1)?,
        group_id: r.get(2)?,
        file: r.get(3)?,
        name: r.get(4)?,
        bytes: r.get::<_, i64>(5)? as u64,
        added_ms: r.get::<_, i64>(6)? as u64,
    })
}

/// The shots of the given points, by point (in the order given) and then by
/// the number in their name.
pub fn shots_of(conn: &Connection, point_ids: &[String]) -> Result<Vec<Shot>, String> {
    let mut out = Vec::new();
    for id in point_ids {
        let mut st = conn
            .prepare(&format!("SELECT {SHOT_COLS} FROM feedback_shots s WHERE s.point_id = ?1 ORDER BY {BY_NUMBER}"))
            .map_err(e)?;
        let rows = st.query_map([id], row_to_shot).map_err(e)?;
        for r in rows {
            out.push(r.map_err(e)?);
        }
    }
    Ok(out)
}

/// The shots of the points of the round whose ticket is `ticket`, in the
/// order of the number Send gave them (`shot-1`, `shot-2`, ... across the
/// round's points); ties by point (App points first, then `created_ms`).
pub fn shots_for_ticket(conn: &Connection, group_id: i64, ticket: &str) -> Result<Vec<Shot>, String> {
    let mut st = conn
        .prepare(
            "SELECT s.id, s.point_id, s.group_id, s.file, s.name, s.bytes, s.added_ms
             FROM feedback_rounds r
             JOIN feedback_points p ON p.group_id = r.group_id AND p.slug = r.slug AND p.round = r.n
             JOIN feedback_shots s ON s.point_id = p.id
             WHERE r.group_id = ?1 AND r.ticket = ?2
             ORDER BY CAST(substr(s.name, 6) AS INTEGER), (p.source <> 'app'), p.created_ms, p.rowid, s.rowid",
        )
        .map_err(e)?;
    let rows = st.query_map(params![group_id, ticket], row_to_shot).map_err(e)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(e)
}

/// `jpg` or `png`, by the stored file's extension.
pub(crate) fn ext_of(file: &str) -> &str {
    if file.ends_with(".jpg") {
        "jpg"
    } else {
        "png"
    }
}

/// Attaches staged shots to a point and gives each its name, numbered within
/// the point after the highest number it already holds (a taken-back round
/// may have renumbered its shots, so a count alone could repeat one). Only to a point that exists and is a `New` App point; only shots
/// still unattached and of the point's project; a repeated id counts once.
/// Refused when the point would hold more than `SHOTS_PER_POINT`. A refusal
/// changes nothing.
pub fn attach_shots(conn: &Connection, point_id: &str, shot_ids: &[String]) -> Result<(), String> {
    let mut ids: Vec<&String> = Vec::new();
    for sid in shot_ids {
        if !ids.contains(&sid) {
            ids.push(sid);
        }
    }
    let tx = conn.unchecked_transaction().map_err(e)?;
    let group: Option<i64> = tx
        .query_row(
            "SELECT group_id FROM feedback_points WHERE id = ?1 AND source = 'app' AND state = 'new'",
            [point_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(e)?;
    let group = group.ok_or_else(|| "Screenshots can be added only to a new point added here.".to_string())?;
    let held: Vec<String> = {
        let mut st = tx.prepare("SELECT name FROM feedback_shots WHERE point_id = ?1").map_err(e)?;
        let rows = st.query_map([point_id], |r| r.get(0)).map_err(e)?;
        rows.collect::<Result<_, _>>().map_err(e)?
    };
    let have = held.len();
    let top = held.iter().map(|n| shot_number(n)).max().unwrap_or(0).max(have);
    if have + ids.len() > SHOTS_PER_POINT {
        return Err(format!("A point can have at most {SHOTS_PER_POINT} screenshots."));
    }
    for (i, sid) in ids.iter().enumerate() {
        let file: Option<String> = tx
            .query_row(
                "SELECT file FROM feedback_shots WHERE id = ?1 AND point_id IS NULL AND group_id = ?2",
                params![sid, group],
                |r| r.get(0),
            )
            .optional()
            .map_err(e)?;
        let file = file.ok_or_else(|| "That screenshot is no longer there.".to_string())?;
        let name = format!("shot-{}.{}", top + i + 1, ext_of(&file));
        tx.execute(
            "UPDATE feedback_shots SET point_id = ?2, name = ?3 WHERE id = ?1 AND point_id IS NULL",
            params![sid, point_id, name],
        )
        .map_err(e)?;
    }
    tx.commit().map_err(e)
}

const PNG_MAGIC: [u8; 8] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];

/// `png` or `jpg` by the first bytes; anything else is `None`.
pub fn image_kind(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(&PNG_MAGIC) {
        Some("png")
    } else if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpg")
    } else {
        None
    }
}

const NOT_A_PICTURE: &str = "Only PNG and JPEG pictures can be added.";
pub(crate) const TOO_BIG: &str = "A screenshot can be at most 5 MB.";

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The row first (a repeated id is refused there, before any file is
/// touched), then the file, created new (an existing file is never
/// overwritten), then the commit. A file is removed only by the call that
/// created it. The folder is made when missing.
fn store_shot(conn: &Connection, dir: &Path, group_id: i64, data: &[u8], kind: &str, new_id: &str, now_ms: u64) -> Result<Shot, String> {
    let failed = |err: &dyn std::fmt::Display| format!("Could not store the screenshot: {err}");
    std::fs::create_dir_all(dir).map_err(|err| failed(&err))?;
    let file = dir.join(format!("{new_id}.{kind}"));
    let shot = Shot {
        id: new_id.to_string(),
        point_id: None,
        group_id,
        file: file.to_string_lossy().into_owned(),
        name: String::new(),
        bytes: data.len() as u64,
        added_ms: now_ms,
    };
    let tx = conn.unchecked_transaction().map_err(e)?;
    tx.execute(
        "INSERT INTO feedback_shots (id, point_id, group_id, file, name, bytes, added_ms) VALUES (?1, NULL, ?2, ?3, '', ?4, ?5)",
        params![shot.id, group_id, shot.file, shot.bytes as i64, now_ms as i64],
    )
    .map_err(|err| failed(&err))?;
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&file).map_err(|err| failed(&err))?;
    let written = std::io::Write::write_all(&mut f, data).and_then(|_| f.sync_all());
    drop(f);
    if let Err(err) = written.map_err(|err| failed(&err)).and_then(|_| tx.commit().map_err(e)) {
        let _ = std::fs::remove_file(&file);
        return Err(err);
    }
    Ok(shot)
}

/// Stores a picture given as bytes (a paste) as `<dir>/<new_id>.<png|jpg>`, unattached.
pub fn stage_bytes(conn: &Connection, dir: &Path, group_id: i64, data: &[u8], new_id: &str, now_ms: u64) -> Result<Shot, String> {
    if !valid_id(new_id) {
        return Err("Invalid screenshot id.".to_string());
    }
    if data.len() as u64 > SHOT_MAX_BYTES {
        return Err(TOO_BIG.to_string());
    }
    let kind = image_kind(data).ok_or_else(|| NOT_A_PICTURE.to_string())?;
    store_shot(conn, dir, group_id, data, kind, new_id, now_ms)
}

/// Copies a picture from a path the user chose. The size (from the metadata) and
/// the first bytes are checked before the rest is read; a folder, a symlink to a
/// folder or a missing file is refused. The user's file name is not kept.
pub fn stage_path(conn: &Connection, dir: &Path, group_id: i64, from: &Path, new_id: &str, now_ms: u64) -> Result<Shot, String> {
    if !valid_id(new_id) {
        return Err("Invalid screenshot id.".to_string());
    }
    let meta = std::fs::metadata(from).map_err(|_| "That file could not be read.".to_string())?;
    if !meta.is_file() {
        return Err("That is not a file.".to_string());
    }
    if meta.len() > SHOT_MAX_BYTES {
        return Err(TOO_BIG.to_string());
    }
    let mut f = std::fs::File::open(from).map_err(|_| "That file could not be read.".to_string())?;
    let mut head = [0u8; 8];
    let mut got = 0;
    while got < head.len() {
        match f.read(&mut head[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(_) => return Err("That file could not be read.".to_string()),
        }
    }
    let kind = image_kind(&head[..got]).ok_or_else(|| NOT_A_PICTURE.to_string())?;
    let mut data = head[..got].to_vec();
    // Bounded again in case the file grew since the metadata was read.
    f.take(SHOT_MAX_BYTES + 1 - got as u64)
        .read_to_end(&mut data)
        .map_err(|_| "That file could not be read.".to_string())?;
    if data.len() as u64 > SHOT_MAX_BYTES {
        return Err(TOO_BIG.to_string());
    }
    store_shot(conn, dir, group_id, &data, kind, new_id, now_ms)
}

/// Removes the shots nobody attached that were added before `older_than_ms`:
/// their rows and their files. Returns how many.
pub fn prune_staged(conn: &Connection, older_than_ms: u64) -> Result<usize, String> {
    let mut st = conn
        .prepare("SELECT id, file FROM feedback_shots WHERE point_id IS NULL AND added_ms < ?1")
        .map_err(e)?;
    let found: Vec<(String, String)> = st
        .query_map([older_than_ms as i64], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(e)?
        .collect::<Result<_, _>>()
        .map_err(e)?;
    drop(st);
    for (id, file) in &found {
        let _ = std::fs::remove_file(file);
        conn.execute("DELETE FROM feedback_shots WHERE id = ?1", [id]).map_err(e)?;
    }
    Ok(found.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feedback::{Merge, Point, PointState, Source};
    use rusqlite::Connection;
    use std::path::{Path, PathBuf};

    fn mem() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        crate::db::migrate(&c).unwrap();
        c
    }
    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mezkaa-fbstore-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }
    fn pt(id: &str, source: Source) -> Point {
        Point {
            id: id.into(), group_id: 1, slug: "feat".into(), component: "web".into(), source,
            gh_id: if source == Source::App { None } else { Some(format!("g-{id}")) },
            parts: vec![], author: "bob".into(), bot: false, text: "text".into(), context: None,
            path: None, line: None, url: None, created_ms: 10, ticked: false,
            state: PointState::New, round: None, reported: None,
        }
    }
    fn round(n: u32, ticket: &str) -> RoundRow {
        RoundRow {
            group_id: 1, slug: "feat".into(), n, ticket: ticket.into(), ticket_file: format!("/x/{ticket}.md"),
            sent_ms: 5, waiting: false, not_started: None, ended: None, summaries: vec![],
        }
    }
    const PNG: [u8; 12] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3, 4];
    const JPG: [u8; 6] = [0xFF, 0xD8, 0xFF, 0xE0, 0, 0];

    #[test]
    fn points_round_trip_every_field() {
        let c = mem();
        let p = Point {
            id: "a".into(), group_id: 1, slug: "feat".into(), component: "web".into(), source: Source::Thread,
            gh_id: Some("t1:c".into()), parts: vec!["x".into(), "y".into()], author: "ann".into(), bot: true,
            text: "hi \"there\"\nline".into(), context: Some("ctx".into()), path: Some("a.rs".into()),
            line: Some(7), url: Some("https://x/1".into()), created_ms: 99, ticked: true,
            state: PointState::Sent, round: Some(2), reported: Some(1),
        };
        add_point(&c, &p).unwrap();
        add_point(&c, &Point { slug: "other".into(), ..pt("b", Source::App) }).unwrap();
        assert_eq!(points(&c, 1, "feat").unwrap(), vec![p]);
        assert!(points(&c, 2, "feat").unwrap().is_empty());
    }

    #[test]
    fn apply_merge_adds_updates_and_removes_in_one_go() {
        let c = mem();
        add_point(&c, &pt("k1", Source::Comment)).unwrap();
        add_point(&c, &pt("k2", Source::Comment)).unwrap();
        let mut sent = pt("k3", Source::Comment);
        sent.state = PointState::Sent;
        add_point(&c, &sent).unwrap();
        let mut u = pt("k1", Source::Comment);
        u.text = "edited".into();
        u.parts = vec!["p".into()];
        let m = Merge { add: vec![pt("n1", Source::Review)], update: vec![u], remove: vec!["k2".into(), "k3".into()], left_out: 0 };
        apply_merge(&c, &m).unwrap();
        let ids: Vec<String> = points(&c, 1, "feat").unwrap().into_iter().map(|p| p.id).collect();
        assert_eq!(ids.len(), 3);
        assert!(ids.contains(&"k1".to_string()) && ids.contains(&"n1".to_string()) && ids.contains(&"k3".to_string()));
        let k1 = points(&c, 1, "feat").unwrap().into_iter().find(|p| p.id == "k1").unwrap();
        assert_eq!((k1.text.as_str(), k1.parts), ("edited", vec!["p".to_string()]));
    }

    #[test]
    fn a_tick_is_kept_across_an_update() {
        let c = mem();
        add_point(&c, &pt("k", Source::Comment)).unwrap();
        assert!(set_tick(&c, "k", true).unwrap());
        let mut u = pt("k", Source::Comment);
        u.text = "new text".into();
        apply_merge(&c, &Merge { update: vec![u], ..Default::default() }).unwrap();
        let k = &points(&c, 1, "feat").unwrap()[0];
        assert!(k.ticked);
        assert_eq!(k.text, "new text");
    }

    #[test]
    fn only_a_new_app_point_is_edited_or_deleted() {
        let c = mem();
        add_point(&c, &pt("app", Source::App)).unwrap();
        add_point(&c, &pt("gh", Source::Comment)).unwrap();
        let mut sent = pt("sent", Source::App);
        sent.state = PointState::Sent;
        add_point(&c, &sent).unwrap();
        assert!(set_text(&c, "app", "changed").unwrap());
        assert!(!set_text(&c, "gh", "changed").unwrap());
        assert!(!set_text(&c, "sent", "changed").unwrap());
        assert!(!set_text(&c, "missing", "changed").unwrap());
        assert!(delete_point(&c, "gh").is_err());
        assert!(delete_point(&c, "sent").is_err());
        assert!(delete_point(&c, "app").unwrap().is_empty());
        let left: Vec<String> = points(&c, 1, "feat").unwrap().into_iter().map(|p| p.id).collect();
        assert_eq!(left.len(), 2);
        assert!(!left.contains(&"app".to_string()));
        // a tick applies to New points only
        assert!(set_tick(&c, "gh", true).unwrap());
        assert!(!set_tick(&c, "sent", true).unwrap());
    }

    #[test]
    fn ignoring_and_restoring_a_github_point() {
        let c = mem();
        add_point(&c, &pt("gh", Source::Comment)).unwrap();
        add_point(&c, &pt("app", Source::App)).unwrap();
        set_tick(&c, "gh", true).unwrap();
        assert!(set_ignored(&c, "gh", true).unwrap());
        let p = points(&c, 1, "feat").unwrap().into_iter().find(|p| p.id == "gh").unwrap();
        assert_eq!(p.state, PointState::Ignored);
        assert!(!p.ticked);
        assert!(!set_ignored(&c, "gh", true).unwrap());
        assert!(set_ignored(&c, "gh", false).unwrap());
        let p = points(&c, 1, "feat").unwrap().into_iter().find(|p| p.id == "gh").unwrap();
        assert_eq!(p.state, PointState::New);
        assert!(!set_ignored(&c, "app", true).unwrap());
    }

    #[test]
    fn a_second_open_round_is_refused() {
        let c = mem();
        store_round(&c, &round(1, "t1"), &[], &[], &[]).unwrap();
        assert!(store_round(&c, &round(2, "t2"), &[], &[], &[]).is_err());
        assert_eq!(rounds(&c, 1, "feat").unwrap().len(), 1);
        let mut r = round(1, "t1");
        r.ended = Some("in_pr".into());
        update_round(&c, &r).unwrap();
        store_round(&c, &round(2, "t2"), &[], &[], &[]).unwrap();
        assert_eq!(rounds(&c, 1, "feat").unwrap().len(), 2);
        // another feature is not blocked
        let mut other = round(1, "t9");
        other.slug = "other".into();
        store_round(&c, &other, &[], &[], &[]).unwrap();
    }

    #[test]
    fn a_round_in_the_pr_does_not_hold_the_next_one_back() {
        let c = mem();
        store_round(&c, &round(1, "t1"), &[], &[], &[]).unwrap();
        // Round 1 is open (its summary owed) and named in the PR: round 2 is taken.
        store_round(&c, &round(2, "t2"), &[], &[], &[1]).unwrap();
        assert_eq!(rounds(&c, 1, "feat").unwrap().iter().filter(|r| r.ended.is_none()).count(), 2);
        // Round 2 is not in the PR: round 3 is refused, whatever else is named.
        assert!(store_round(&c, &round(3, "t3"), &[], &[], &[1]).is_err());
        assert!(store_round(&c, &round(3, "t3"), &[], &[], &[1, 7]).is_err());
        store_round(&c, &round(3, "t3"), &[], &[], &[1, 2]).unwrap();
    }

    #[test]
    fn store_round_marks_sent_and_ignored() {
        let c = mem();
        for id in ["a", "b", "c"] {
            add_point(&c, &pt(id, Source::Comment)).unwrap();
        }
        let mut r = round(1, "t1");
        r.summaries = vec![("web".into(), "https://x/c1".into())];
        r.not_started = Some("busy".into());
        r.waiting = true;
        store_round(&c, &r, &["a".into()], &["b".into()], &[]).unwrap();
        let ps = points(&c, 1, "feat").unwrap();
        let get = |id: &str| ps.iter().find(|p| p.id == id).unwrap().clone();
        assert_eq!((get("a").state, get("a").round), (PointState::Sent, Some(1)));
        assert_eq!((get("b").state, get("b").round), (PointState::Ignored, None));
        assert_eq!(get("c").state, PointState::New);
        assert_eq!(rounds(&c, 1, "feat").unwrap(), vec![r.clone()]);
        assert_eq!(open_rounds(&c).unwrap(), vec![r.clone()]);
        let mut done = r.clone();
        done.ended = Some("dropped".into());
        update_round(&c, &done).unwrap();
        assert!(open_rounds(&c).unwrap().is_empty());
        assert_eq!(rounds(&c, 1, "feat").unwrap(), vec![done]);
        mark_reported(&c, &["a".into()], 1).unwrap();
        assert_eq!(points(&c, 1, "feat").unwrap().into_iter().find(|p| p.id == "a").unwrap().reported, Some(1));
    }

    #[test]
    fn a_dropped_round_gives_its_points_back_unticked() {
        let c = mem();
        add_point(&c, &pt("a", Source::Comment)).unwrap();
        add_point(&c, &pt("b", Source::Comment)).unwrap();
        set_tick(&c, "a", true).unwrap();
        store_round(&c, &round(1, "t1"), &["a".into()], &[], &[]).unwrap();
        reopen_points(&c, 1, "feat", 1).unwrap();
        let ps = points(&c, 1, "feat").unwrap();
        for p in ps {
            assert_eq!((p.state, p.ticked, p.round), (PointState::New, false, None));
        }
    }

    #[test]
    fn a_png_and_a_jpeg_are_accepted_by_content() {
        let c = mem();
        let dir = tmp("kinds");
        assert_eq!(image_kind(&PNG), Some("png"));
        assert_eq!(image_kind(&JPG), Some("jpg"));
        assert_eq!(image_kind(b"%PDF-1.4"), None);
        assert_eq!(image_kind(&[]), None);
        let a = stage_bytes(&c, &dir, 1, &PNG, "id1", 100).unwrap();
        let b = stage_bytes(&c, &dir, 1, &JPG, "id2", 100).unwrap();
        assert_eq!(a.file, dir.join("id1.png").to_string_lossy());
        assert_eq!(b.file, dir.join("id2.jpg").to_string_lossy());
        assert_eq!((a.bytes, a.added_ms, a.point_id.clone()), (12, 100, None));
        assert_eq!(std::fs::read(&a.file).unwrap(), PNG.to_vec());
        let src = dir.join("pic.bin");
        std::fs::write(&src, PNG).unwrap();
        let s = stage_path(&c, &dir, 1, &src, "id3", 100).unwrap();
        assert!(s.file.ends_with("id3.png"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_pdf_named_png_is_refused() {
        let c = mem();
        let dir = tmp("pdf");
        let src = dir.join("fake.png");
        std::fs::write(&src, b"%PDF-1.4 not a picture").unwrap();
        assert_eq!(stage_path(&c, &dir, 1, &src, "i", 1).unwrap_err(), "Only PNG and JPEG pictures can be added.");
        assert_eq!(stage_bytes(&c, &dir, 1, b"%PDF-1.4", "i", 1).unwrap_err(), "Only PNG and JPEG pictures can be added.");
        assert!(!dir.join("i.png").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_over_5_mb_is_refused_before_it_is_read() {
        let c = mem();
        let dir = tmp("big");
        let src = dir.join("big.png");
        // A sparse file: big by metadata, never read in full.
        let f = std::fs::File::create(&src).unwrap();
        f.set_len(40 * 1024 * 1024).unwrap();
        // Its content is not a picture either; the size is what is reported.
        assert_eq!(stage_path(&c, &dir, 1, &src, "i", 1).unwrap_err(), "A screenshot can be at most 5 MB.");
        let mut big = PNG.to_vec();
        big.resize(5 * 1024 * 1024 + 1, 0);
        assert_eq!(stage_bytes(&c, &dir, 1, &big, "j", 1).unwrap_err(), "A screenshot can be at most 5 MB.");
        let mut ok = PNG.to_vec();
        ok.resize(5 * 1024 * 1024, 0);
        stage_bytes(&c, &dir, 1, &ok, "k", 1).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_folder_is_refused() {
        let c = mem();
        let dir = tmp("folder");
        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        assert!(stage_path(&c, &dir, 1, &sub, "i", 1).is_err());
        #[cfg(unix)]
        {
            let link = dir.join("link");
            std::os::unix::fs::symlink(&sub, &link).unwrap();
            assert!(stage_path(&c, &dir, 1, &link, "i", 1).is_err());
        }
        assert!(stage_path(&c, &dir, 1, Path::new("/no/such/file.png"), "i", 1).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_stored_name_never_holds_the_users_file_name() {
        let c = mem();
        let dir = tmp("name");
        let src = dir.join("secret-name.png");
        std::fs::write(&src, PNG).unwrap();
        let s = stage_path(&c, &dir, 1, &src, "abc123", 1).unwrap();
        assert!(!s.file.contains("secret"));
        assert_eq!(Path::new(&s.file).parent().unwrap(), dir.as_path());
        assert_eq!(Path::new(&s.file).file_name().unwrap(), "abc123.png");
        // an id that could climb out of the folder is refused
        assert!(stage_bytes(&c, &dir, 1, &PNG, "../evil", 1).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_fourth_shot_is_refused() {
        let c = mem();
        let dir = tmp("four");
        add_point(&c, &pt("p", Source::App)).unwrap();
        let mut ids = vec![];
        for i in 0..4 {
            let bytes: &[u8] = if i == 1 { &JPG } else { &PNG };
            ids.push(stage_bytes(&c, &dir, 1, bytes, &format!("s{i}"), 1).unwrap().id);
        }
        assert!(attach_shots(&c, "p", &ids).is_err());
        attach_shots(&c, "p", &ids[..3]).unwrap();
        let names: Vec<String> = shots_of(&c, &["p".to_string()]).unwrap().into_iter().map(|s| s.name).collect();
        assert_eq!(names, vec!["shot-1.png", "shot-2.jpg", "shot-3.png"]);
        assert!(attach_shots(&c, "p", &ids[3..]).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deleting_a_point_hands_back_its_shots() {
        let c = mem();
        let dir = tmp("del");
        add_point(&c, &pt("p", Source::App)).unwrap();
        let s = stage_bytes(&c, &dir, 1, &PNG, "s0", 1).unwrap();
        attach_shots(&c, "p", &[s.id.clone()]).unwrap();
        let back = delete_point(&c, "p").unwrap();
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].file, s.file);
        assert!(shots_of(&c, &["p".to_string()]).unwrap().is_empty());
        assert!(Path::new(&s.file).exists(), "the caller removes the files");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shots_for_a_ticket_follow_the_rounds_points() {
        let c = mem();
        let dir = tmp("ticket");
        let mut gh = pt("gh", Source::Comment);
        gh.created_ms = 1;
        let mut app2 = pt("app2", Source::App);
        app2.created_ms = 8;
        let mut app1 = pt("app1", Source::App);
        app1.created_ms = 3;
        for p in [&gh, &app2, &app1, &pt("outside", Source::App)] {
            add_point(&c, p).unwrap();
        }
        // Only a typed point carries shots; the GitHub point of the round has none.
        for (i, pid) in ["app2", "app1", "outside"].iter().enumerate() {
            let s = stage_bytes(&c, &dir, 1, &PNG, &format!("s{i}"), 1).unwrap();
            attach_shots(&c, pid, &[s.id]).unwrap();
        }
        store_round(&c, &round(1, "T-1"), &["gh".into(), "app2".into(), "app1".into()], &[], &[]).unwrap();
        let files: Vec<String> = shots_for_ticket(&c, 1, "T-1").unwrap().into_iter().map(|s| s.file).collect();
        let want: Vec<String> = ["s1", "s0"].iter().map(|n| dir.join(format!("{n}.png")).to_string_lossy().into()).collect();
        assert_eq!(files, want);
        assert!(shots_for_ticket(&c, 1, "nope").unwrap().is_empty());
        assert!(shots_for_ticket(&c, 2, "T-1").unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn staged_shots_nobody_attached_are_pruned() {
        let c = mem();
        let dir = tmp("prune");
        add_point(&c, &pt("p", Source::App)).unwrap();
        let old = stage_bytes(&c, &dir, 1, &PNG, "old", 100).unwrap();
        let fresh = stage_bytes(&c, &dir, 1, &PNG, "fresh", 900).unwrap();
        let kept = stage_bytes(&c, &dir, 1, &PNG, "kept", 100).unwrap();
        attach_shots(&c, "p", &[kept.id.clone()]).unwrap();
        assert_eq!(prune_staged(&c, 500).unwrap(), 1);
        assert!(!Path::new(&old.file).exists());
        assert!(Path::new(&fresh.file).exists());
        assert!(Path::new(&kept.file).exists());
        assert_eq!(shots_of(&c, &["p".to_string()]).unwrap().len(), 1);
        assert_eq!(prune_staged(&c, 500).unwrap(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn checks_are_replaced_per_component() {
        let c = mem();
        let mk = |comp: &str, ok: bool| CheckRow {
            group_id: 1, slug: "feat".into(), component: comp.into(), checked_ms: 5, ok,
            error: if ok { None } else { Some("boom".into()) }, state: Some("open".into()), left_out: 2,
        };
        save_check(&c, &mk("web", false)).unwrap();
        save_check(&c, &mk("api", true)).unwrap();
        save_check(&c, &mk("web", true)).unwrap();
        let mut got = checks(&c, 1).unwrap();
        got.sort_by(|a, b| a.component.cmp(&b.component));
        assert_eq!(got, vec![mk("api", true), mk("web", true)]);
        assert!(checks(&c, 2).unwrap().is_empty());
    }

    #[test]
    fn a_missing_shot_folder_is_made() {
        let c = mem();
        let base = tmp("made");
        let dir = base.join("feedback");
        assert!(!dir.exists());
        let s = stage_bytes(&c, &dir, 1, &PNG, "s1", 1).unwrap();
        assert_eq!(std::fs::read(&s.file).unwrap(), PNG.to_vec());
        let src = base.join("pic.bin");
        std::fs::write(&src, JPG).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        stage_path(&c, &dir, 1, &src, "s2", 1).unwrap();
        assert!(dir.join("s2.jpg").is_file());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_repeated_shot_id_never_overwrites_or_removes_another_file() {
        let c = mem();
        let dir = tmp("repeat");
        let first = stage_bytes(&c, &dir, 1, &PNG, "same", 1).unwrap();
        // The same id again: refused, and the first shot's file and row stay.
        assert!(stage_bytes(&c, &dir, 1, &PNG[..9], "same", 2).is_err());
        assert_eq!(std::fs::read(&first.file).unwrap(), PNG.to_vec());
        assert_eq!(c.query_row("SELECT COUNT(*) FROM feedback_shots", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        // A file already at the name (no row): never overwritten, never removed.
        std::fs::write(dir.join("stray.png"), b"keep me").unwrap();
        assert!(stage_bytes(&c, &dir, 1, &PNG, "stray", 3).is_err());
        assert_eq!(std::fs::read(dir.join("stray.png")).unwrap(), b"keep me");
        assert_eq!(c.query_row("SELECT COUNT(*) FROM feedback_shots WHERE id = 'stray'", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shots_attach_only_to_a_new_app_point_unattached_and_of_its_project() {
        let c = mem();
        let dir = tmp("attach");
        add_point(&c, &pt("app", Source::App)).unwrap();
        add_point(&c, &pt("app2", Source::App)).unwrap();
        add_point(&c, &pt("gh", Source::Comment)).unwrap();
        let mut sent = pt("sent", Source::App);
        sent.state = PointState::Sent;
        add_point(&c, &sent).unwrap();
        let s = |id: &str, g: i64| stage_bytes(&c, &dir, g, &PNG, id, 1).unwrap().id;
        let (a, b, other) = (s("a", 1), s("b", 1), s("other", 2));
        // Not a New App point, or no point at all.
        for pid in ["gh", "sent", "missing"] {
            assert!(attach_shots(&c, pid, std::slice::from_ref(&a)).is_err(), "{pid}");
        }
        // Another project's shot.
        assert!(attach_shots(&c, "app", std::slice::from_ref(&other)).is_err());
        // A repeated id counts once (and is named once).
        attach_shots(&c, "app", &[a.clone(), a.clone()]).unwrap();
        assert_eq!(shots_of(&c, &["app".to_string()]).unwrap().iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["shot-1.png"]);
        // A shot already attached is not moved to another point.
        assert!(attach_shots(&c, "app2", std::slice::from_ref(&a)).is_err());
        assert_eq!(shots_of(&c, &["app".to_string()]).unwrap().len(), 1);
        // A refused attach changes nothing.
        assert!(attach_shots(&c, "app2", &[b.clone(), other.clone()]).is_err());
        assert!(shots_of(&c, &["app2".to_string()]).unwrap().is_empty());
        attach_shots(&c, "app2", &[b]).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn store_round_takes_only_new_points_and_rolls_back_otherwise() {
        let c = mem();
        for id in ["a", "b"] {
            add_point(&c, &pt(id, Source::Comment)).unwrap();
        }
        let mut sent = pt("s", Source::Comment);
        sent.state = PointState::Sent;
        sent.round = Some(1);
        add_point(&c, &sent).unwrap();
        let before = points(&c, 1, "feat").unwrap();
        // A sent point given again, a missing id, a repeated id, an ignored id also sent.
        for (s, i) in [
            (vec!["a".to_string(), "s".to_string()], vec![]),
            (vec!["a".to_string(), "nope".to_string()], vec![]),
            (vec!["a".to_string(), "a".to_string()], vec![]),
            (vec!["a".to_string()], vec!["a".to_string()]),
            (vec!["a".to_string()], vec!["s".to_string()]),
        ] {
            assert!(store_round(&c, &round(2, "t2"), &s, &i, &[]).is_err(), "{s:?} {i:?}");
            assert_eq!(points(&c, 1, "feat").unwrap(), before, "{s:?} {i:?}");
            assert!(rounds(&c, 1, "feat").unwrap().is_empty());
        }
        store_round(&c, &round(2, "t2"), &["a".into()], &["b".into()], &[]).unwrap();
        let s = points(&c, 1, "feat").unwrap().into_iter().find(|p| p.id == "s").unwrap();
        assert_eq!(s.round, Some(1), "a sent point keeps its round");
    }

    #[test]
    fn a_round_is_taken_back_whole() {
        let c = mem();
        add_point(&c, &Point { ticked: true, ..pt("a", Source::App) }).unwrap();
        add_point(&c, &pt("b", Source::Comment)).unwrap();
        add_point(&c, &pt("c", Source::Comment)).unwrap();
        let before = points(&c, 1, "feat").unwrap();
        let r = round(1, "t1");
        store_round(&c, &r, &["a".into()], &["b".into()], &[]).unwrap();
        take_back_round(&c, &r, &["a".into()], &["b".into()]).unwrap();
        assert_eq!(points(&c, 1, "feat").unwrap(), before, "every point as it was, ticks included");
        assert!(rounds(&c, 1, "feat").unwrap().is_empty());
        // A point ignored by hand (not by this round) stays ignored.
        set_ignored(&c, "c", true).unwrap();
        store_round(&c, &r, &["a".into()], &[], &[]).unwrap();
        take_back_round(&c, &r, &["a".into()], &[]).unwrap();
        assert_eq!(points(&c, 1, "feat").unwrap().into_iter().find(|p| p.id == "c").unwrap().state, PointState::Ignored);
    }

    #[test]
    fn a_rounds_shots_are_named_once_and_sort_by_number() {
        let c = mem();
        let dir = tmp("numbered");
        let mut want = Vec::new();
        let mut renames = Vec::new();
        for (pi, p) in ["p1", "p2", "p3", "p4"].iter().enumerate() {
            add_point(&c, &Point { created_ms: pi as u64, ..pt(p, Source::App) }).unwrap();
            let mut ids = Vec::new();
            for k in 0..3 {
                let bytes: &[u8] = if k == 1 { &JPG } else { &PNG };
                ids.push(stage_bytes(&c, &dir, 1, bytes, &format!("{p}s{k}"), 1).unwrap().id);
            }
            attach_shots(&c, p, &ids).unwrap();
            for (k, id) in ids.iter().enumerate() {
                let n = pi * 3 + k + 1;
                let name = format!("shot-{n}.{}", if k == 1 { "jpg" } else { "png" });
                renames.push((id.clone(), name.clone()));
                want.push(name);
            }
        }
        name_shots(&c, &renames).unwrap();
        store_round(&c, &round(1, "T-1"), &["p1".into(), "p2".into(), "p3".into(), "p4".into()], &[], &[]).unwrap();
        let got: Vec<String> = shots_for_ticket(&c, 1, "T-1").unwrap().into_iter().map(|s| s.name).collect();
        assert_eq!(got, want, "shot-10 comes after shot-9");
        // Within a point too: by number.
        name_shots(&c, &[("p4s0".into(), "shot-10.png".into()), ("p4s1".into(), "shot-9.jpg".into())]).unwrap();
        let p4: Vec<String> = shots_of(&c, &["p4".to_string()]).unwrap().into_iter().map(|s| s.name).collect();
        assert_eq!(p4, ["shot-9.jpg", "shot-10.png", "shot-12.png"]);
        // A rename of a shot that is not there renames nothing.
        assert!(name_shots(&c, &[("p1s0".into(), "x.png".into()), ("nope".into(), "y.png".into())]).is_err());
        assert_eq!(shots_of(&c, &["p1".to_string()]).unwrap()[0].name, "shot-1.png");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn attach_after_a_taken_back_round_gives_no_duplicate_name() {
        let c = mem();
        let dir = tmp("renumber");
        add_point(&c, &pt("p", Source::App)).unwrap();
        let a = stage_bytes(&c, &dir, 1, &PNG, "a", 1).unwrap().id;
        let b = stage_bytes(&c, &dir, 1, &PNG, "b", 1).unwrap().id;
        attach_shots(&c, "p", &[a.clone(), b.clone()]).unwrap();
        // A round numbered them shot-2 and shot-3 across its points, then was taken back.
        name_shots(&c, &[(a, "shot-2.png".into()), (b, "shot-3.png".into())]).unwrap();
        let n = stage_bytes(&c, &dir, 1, &JPG, "n", 1).unwrap().id;
        attach_shots(&c, "p", &[n]).unwrap();
        let names: Vec<String> = shots_of(&c, &["p".to_string()]).unwrap().into_iter().map(|s| s.name).collect();
        assert_eq!(names, ["shot-2.png", "shot-3.png", "shot-4.jpg"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn migrate_twice_is_harmless() {
        let c = mem();
        add_point(&c, &pt("a", Source::App)).unwrap();
        crate::db::migrate(&c).unwrap();
        assert_eq!(points(&c, 1, "feat").unwrap().len(), 1);
        for t in ["feedback_points", "feedback_shots", "feedback_rounds", "feedback_checks"] {
            let n: i64 = c
                .query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1", [t], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 1, "{t}");
        }
    }
}
