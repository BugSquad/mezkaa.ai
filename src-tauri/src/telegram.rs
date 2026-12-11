//! Telegram, pure rules:
//! - reading updates and pairing: who may be read, what a text asks for, the
//!   pasted token, the pairing code and link, the phone's project;
//! - what Mezkaa says: the alert (with its late variant), status, projects and
//!   Mohawer's reply as texts, cut and split to Telegram's limits, and the
//!   link check of a sent alert;
//! - the buttons of an alert, what a button's data says (`tap_data`,
//!   `parse_tap`) and how a tap and a reply are read;
//! - the outgoing queue;
//! - the sender's and the poller's decisions (after a send, after a poll, the
//!   backoff and the update offset).
//!
//! No I/O, no clock (the time is a parameter), no network, no `AppHandle`; the
//! threads that use it live in `telegram_run.rs`.

use crate::chat_prompt::ProjectStatus;
use crate::chat_store::Message;
use crate::delivery::is_project_pr_url;
use crate::telegram_api::{Button, Entity, EntityKind, Found, InMessage, OutText, Tap, TgError, Update};
use crate::timeline::{notice_kind, Notification};

/// A message older than this (seconds) is not acted on.
pub const STALE_SECS: i64 = 120;
/// How long a pairing code stays valid (seconds).
pub const CODE_TTL_SECS: i64 = 600;

#[derive(Debug, Clone, PartialEq)]
pub struct Pairing {
    pub chat_id: i64,
    pub user_id: i64,
    pub first_name: String,
    pub username: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Waiting {
    pub code: String,
    pub expires_at: i64,
}

#[derive(Debug, PartialEq)]
pub enum Ask {
    Status,
    Projects,
    Project(String),
    New,
    Help,
    Question(String),
    NotText,
}

#[derive(Debug, PartialEq)]
pub enum Read {
    Pair(Pairing),
    Ask(Ask),
    /// A press on one of Mezkaa's buttons, from the paired account.
    Tap { tap_id: String, r#ref: String, code: TapCode },
    /// A text reply to the message `message_id`; the caller decides whether
    /// that message is a parked alert.
    ReplyTo { message_id: i64, text: String },
    Stale,
    Drop,
}

pub fn read_message(m: &InMessage, pairing: Option<&Pairing>, waiting: Option<&Waiting>, now: i64) -> Read {
    if let Some(p) = pairing {
        if m.chat_type != "private" || m.chat_id != p.chat_id || m.from_id != Some(p.user_id) {
            return Read::Drop;
        }
        if now - m.date > STALE_SECS {
            return Read::Stale;
        }
        return match (&m.text, m.reply_to) {
            (None, _) => Read::Ask(Ask::NotText),
            (Some(t), Some(message_id)) => Read::ReplyTo { message_id, text: t.clone() },
            (Some(t), None) => Read::Ask(parse_ask(t)),
        };
    }
    if let (true, Some(user_id), Some(w), Some(text)) =
        (m.chat_type == "private", m.from_id, waiting, m.text.as_deref())
    {
        if now < w.expires_at && text == format!("/start {}", w.code) {
            return Read::Pair(Pairing {
                chat_id: m.chat_id,
                user_id,
                first_name: m.first_name.clone(),
                username: m.username.clone(),
            });
        }
    }
    Read::Drop
}

/// A tap is read only from the paired sender in the paired chat; there is no
/// age rule. Anything else is ignored like a stranger's message.
pub fn read_tap(pairing: Option<&Pairing>, t: &Tap) -> Read {
    let Some(p) = pairing else { return Read::Drop };
    if t.from_id != p.user_id || t.chat_id != Some(p.chat_id) {
        return Read::Drop;
    }
    match t.data.as_deref().and_then(parse_tap) {
        Some((r, code)) => Read::Tap { tap_id: t.id.clone(), r#ref: r, code },
        None => Read::Drop,
    }
}

pub fn parse_ask(text: &str) -> Ask {
    let trimmed = text.trim();
    let body = trimmed.strip_prefix('/').unwrap_or(trimmed);
    let lower = body.to_lowercase();
    match lower.as_str() {
        "" | "help" | "start" => return Ask::Help,
        "status" | "status?" => return Ask::Status,
        "project" | "projects" => return Ask::Projects,
        "new" => return Ask::New,
        _ => {}
    }
    if lower.starts_with("start ") || lower.starts_with("start\t") || lower.starts_with("start\n") {
        return Ask::Help;
    }
    if lower.starts_with("project") {
        let rest = &body["project".len()..];
        if rest.starts_with(char::is_whitespace) && !rest.trim().is_empty() {
            return Ask::Project(rest.trim().to_string());
        }
    }
    Ask::Question(trimmed.to_string())
}

pub fn clean_token(pasted: &str) -> Result<String, String> {
    let bad = || "Telegram did not accept this token".to_string();
    let t = pasted.trim();
    let t = match t.get(..3) {
        Some(h) if h.eq_ignore_ascii_case("bot") => &t[3..],
        _ => t,
    };
    let (id, secret) = t.split_once(':').ok_or_else(bad)?;
    let ok = !id.is_empty()
        && id.chars().all(|c| c.is_ascii_digit())
        && secret.len() >= 30
        && secret.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if ok { Ok(t.to_string()) } else { Err(bad()) }
}

/// base64url without padding: 24 bytes give exactly 32 characters.
pub fn code_from(bytes: &[u8; 24]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(32);
    for c in bytes.chunks(3) {
        let n = ((c[0] as u32) << 16) | ((c[1] as u32) << 8) | c[2] as u32;
        for shift in [18, 12, 6, 0] {
            out.push(ABC[((n >> shift) & 63) as usize] as char);
        }
    }
    out
}

/// A random reference for one sent alert: 12 bytes make 16 base64url
/// characters. It says nothing about the notice.
pub fn new_ref(random: &[u8; 12]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(16);
    for c in random.chunks(3) {
        let n = ((c[0] as u32) << 16) | ((c[1] as u32) << 8) | c[2] as u32;
        for shift in [18, 12, 6, 0] {
            out.push(ABC[((n >> shift) & 63) as usize] as char);
        }
    }
    out
}

/// What a button can say. `Engine(i)` is the index into the notice's `engines`.
#[derive(Debug, Clone, PartialEq)]
pub enum TapCode {
    Retry,
    Allow,
    Engine(usize),
    NoteYes,
    NoteAsk,
    Again,
    /// "Try again" under a refused Start's line: what waits for the
    /// project is carried out (`answer_run::retry_start`). It carries the
    /// reference of the alert whose notice was answered.
    Pump,
}

/// The data of a button: "a:<ref>:<code>", at most 64 bytes for a 16-character reference.
pub fn tap_data(r: &str, c: &TapCode) -> String {
    let code = match c {
        TapCode::Retry => "r".to_string(),
        TapCode::Allow => "w".to_string(),
        TapCode::Engine(i) => format!("e{i}"),
        TapCode::NoteYes => "n".to_string(),
        TapCode::NoteAsk => "m".to_string(),
        TapCode::Again => "s".to_string(),
        TapCode::Pump => "p".to_string(),
    };
    format!("a:{r}:{code}")
}

/// Exactly what `tap_data` can produce with a 16-character reference; anything else is `None`.
pub fn parse_tap(data: &str) -> Option<(String, TapCode)> {
    let rest = data.strip_prefix("a:")?;
    let (r, code) = rest.split_once(':')?;
    if r.len() != 16 || !r.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return None;
    }
    let c = match code {
        "r" => TapCode::Retry,
        "w" => TapCode::Allow,
        "n" => TapCode::NoteYes,
        "m" => TapCode::NoteAsk,
        "s" => TapCode::Again,
        "p" => TapCode::Pump,
        _ => {
            let d = code.strip_prefix('e')?;
            match d.as_bytes() {
                [b @ b'0'..=b'9'] => TapCode::Engine((b - b'0') as usize),
                _ => return None,
            }
        }
    };
    Some((r.to_string(), c))
}

pub fn pair_link(bot_username: &str, code: &str) -> String {
    format!("https://t.me/{bot_username}?start={code}")
}

#[derive(Debug, PartialEq)]
pub enum Pick {
    One(i64),
    None,
    Many,
}

pub fn match_project(projects: &[(i64, String)], query: &str) -> Pick {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Pick::None;
    }
    if let Some((id, _)) = projects.iter().find(|(_, n)| n.to_lowercase() == q) {
        return Pick::One(*id);
    }
    let hits: Vec<i64> =
        projects.iter().filter(|(_, n)| n.to_lowercase().starts_with(&q)).map(|(id, _)| *id).collect();
    match hits.as_slice() {
        [] => Pick::None,
        [one] => Pick::One(*one),
        _ => Pick::Many,
    }
}

pub fn phone_project(
    projects: &[(i64, String)],
    stored: Option<i64>,
    running: Option<i64>,
    last_selected: Option<i64>,
) -> Option<i64> {
    let has = |id: &i64| projects.iter().any(|(p, _)| p == id);
    [stored, running, last_selected]
        .into_iter()
        .flatten()
        .find(has)
        .or_else(|| projects.first().map(|(id, _)| *id))
}

// ---- What Mezkaa says ----

/// The most UTF-16 units Telegram takes in one message.
pub const MSG_MAX: usize = 4096;
/// How many messages one answer may become.
pub const ANSWER_PARTS: usize = 4;

const REASON_MAX: usize = 600;
const TRIED_MAX: usize = 300;
const TODO_MAX: usize = 300;
const HEAD_MAX: usize = 200;
/// The longest "Allow once" path an alert names whole (with every other
/// part at its longest, the alert still fits `MSG_MAX`).
const PATH_MAX: usize = 300;
const LATE_MS: u64 = 120_000;
const NO_PROJECTS: &str = "There is no project in Mezkaa yet.";
const CHART_LINE: &str = "(a chart: open this chat in Mezkaa)";
const POINTER: &str = "… the rest is in Mezkaa's chat.";

/// Length in UTF-16 code units, as Telegram counts.
pub fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

/// `s` cut to `max` characters plus `…` when longer.
fn cut_chars(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

/// Text under construction, with its entities counted in UTF-16 units.
#[derive(Default)]
struct Builder {
    out: OutText,
    units: usize,
}

impl Builder {
    fn plain(&mut self, s: &str) {
        self.out.text.push_str(s);
        self.units += utf16_len(s);
    }
    fn entity(&mut self, kind: EntityKind, s: &str) {
        let length = utf16_len(s);
        if length > 0 {
            self.out.entities.push(Entity { kind, offset: self.units, length });
        }
        self.plain(s);
    }
}

fn mark_for(kind: &str) -> Option<&'static str> {
    match kind {
        "parked" | "run_stopped" | "pr_failed" => Some("🔴"),
        "engines_login" | "machine_paused" | "red_base" => Some("🟠"),
        "pr_ready" => Some("🟢"),
        "pr_comments" => Some("💬"),
        "run_finished" => Some("⚪"),
        "roadmap_understanding" | "roadmap_ready" | "roadmap_tickets" => Some("🗺"),
        "roadmap_stopped" => Some("🔴"),
        _ => None,
    }
}

/// The PR link `alert` puts on its last line: only for `pr_ready` and
/// `pr_comments`, and only when it is a PR of one of the project's repositories.
pub fn alert_link(n: &Notification, slugs: &[String]) -> Option<String> {
    if !matches!(notice_kind(n), "pr_ready" | "pr_comments") {
        return None;
    }
    n.url.as_ref().filter(|u| is_project_pr_url(u, slugs)).cloned()
}

/// The line under a parked alert that offers answers.
pub const REPLY_HINT: &str = "Reply to this message to try again with a note.";
const NOTE_QUOTE_MAX: usize = 200;

/// The engine's name as the user sees it: Antigravity for `agy`, else the id capitalised.
fn capitalised(s: &str) -> String {
    let known = crate::roles::engine_label(s);
    if known != s {
        return known.to_string();
    }
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// The buttons of a parked alert, in order, from what its notice offers
/// (`answers::offered`); empty when it offers nothing. Only the first ten
/// engines get a button, the most `parse_tap` reads.
pub fn alert_buttons(n: &Notification, r: &str) -> Vec<Button> {
    use crate::answers::{offered, Kind};
    let mut out = Vec::new();
    let mut engine = 0;
    for k in offered(n) {
        let (text, code) = match k {
            Kind::Retry => ("Try again".to_string(), TapCode::Retry),
            Kind::Allow => ("Allow once".to_string(), TapCode::Allow),
            Kind::Engine(name) => {
                if engine >= 10 {
                    continue;
                }
                engine += 1;
                (format!("Use {}", capitalised(&name)), TapCode::Engine(engine - 1))
            }
        };
        out.push(Button { text, data: tap_data(r, &code) });
    }
    out
}

pub fn again_button(r: &str) -> Button {
    Button { text: "Start again".into(), data: tap_data(r, &TapCode::Again) }
}

/// The one button of a refused Start's line ("… is Ready, but the run did
/// not start: …") told to the phone: `r` is the reference of the alert whose
/// notice the answer answered, so the tap passes the same gate as the alert's.
pub fn start_button(r: &str) -> Button {
    Button { text: "Try again".into(), data: tap_data(r, &TapCode::Pump) }
}

/// How much of a parked notice's reason and title Mohawer's question quotes.
const ASK_REASON_MAX: usize = 200;
const ASK_TITLE_MAX: usize = 120;

/// `s` on one line (whitespace runs become one space), cut to `max` characters with "…".
fn one_line_cut(s: &str, max: usize) -> String {
    cut_chars(&s.split_whitespace().collect::<Vec<_>>().join(" "), max)
}

/// What "Ask Mohawer instead" asks: the alert's ticket named before the
/// user's text, `About <id> "<title>" (parked: <reason>): <text>`, the title
/// and the reason each on one line, cut to 120 and 200 characters; with no
/// notice, the text alone.
pub fn mohawer_question(n: Option<&Notification>, text: &str) -> String {
    let Some(n) = n else { return text.to_string() };
    let title = one_line_cut(&n.title, ASK_TITLE_MAX);
    format!("About {} \"{title}\" (parked: {}): {text}", n.story, one_line_cut(&n.reason, ASK_REASON_MAX))
}

/// The offer after a reply to a parked alert: quote the note, ask what to do.
pub fn note_offer(story: &str, text: &str, r: &str) -> OutText {
    let mut b = Builder::default();
    b.plain("Try ");
    b.entity(EntityKind::Code, story);
    b.plain(" again with this note?\n\n");
    b.entity(EntityKind::Code, &cut_chars(text, NOTE_QUOTE_MAX));
    b.out.buttons = vec![
        Button { text: "Try again with this note".into(), data: tap_data(r, &TapCode::NoteYes) },
        Button { text: "Ask Mohawer instead".into(), data: tap_data(r, &TapCode::NoteAsk) },
    ];
    b.out
}

/// The alert for a notice. Every piece of text that came from outside Mezkaa
/// sits inside a `Code` entity so Telegram does not turn it into a link.
///
/// With a reference `r` (of the row in the list of sent alerts) a parked
/// alert gets its buttons and the reply hint (and, with "Allow once" among
/// them, a line naming its path), or the line naming the tickets it waits
/// for; a stopped run gets "Start again".
pub fn alert(
    project: &str,
    n: &Notification,
    slugs: &[String],
    now_ms: u64,
    hhmm: &dyn Fn(u64) -> String,
    r: Option<&str>,
) -> OutText {
    let kind = notice_kind(n);
    let parked = kind == "parked";
    let mut b = Builder::default();
    if let Some(mark) = mark_for(kind) {
        b.plain(mark);
        b.plain(" ");
    }
    let head = if parked { format!("{project} · {} parked", n.story) } else { format!("{project} · {}", n.title) };
    b.entity(EntityKind::Code, &cut_chars(&head, HEAD_MAX));
    if parked && !n.title.is_empty() {
        b.plain("\n");
        b.entity(EntityKind::Code, &cut_chars(&n.title, HEAD_MAX));
    }
    let mut blank_done = false;
    if !n.reason.is_empty() {
        b.plain("\n");
        if now_ms.saturating_sub(n.ts_ms) > LATE_MS {
            b.plain(&format!("{} · ", hhmm(n.ts_ms / 1000)));
        }
        b.entity(EntityKind::Code, &cut_chars(&n.reason, REASON_MAX));
    }
    if !n.tried.is_empty() {
        b.plain("\n\nTried: ");
        b.entity(EntityKind::Code, &cut_chars(&n.tried.join(" · "), TRIED_MAX));
        blank_done = true;
    }
    if let Some(todo) = n.options.first().filter(|o| !o.is_empty()) {
        b.plain(if blank_done { "\n" } else { "\n\n" });
        b.plain(&format!("To do: {}", cut_chars(todo, TODO_MAX)));
    }
    if let Some(url) = alert_link(n, slugs) {
        b.plain("\n");
        b.plain(&url);
    }
    if let Some(r) = r {
        if parked {
            if !n.waits_for.is_empty() {
                b.plain("\n\nAnswer ");
                b.entity(EntityKind::Code, &cut_chars(&n.waits_for.join(", "), HEAD_MAX));
                b.plain(" first.");
            } else {
                let buttons = alert_buttons(n, r);
                if !buttons.is_empty() {
                    // The path "Allow once" would allow, on its own line: the
                    // reason that names it may be cut.
                    let allow = tap_data(r, &TapCode::Allow);
                    if let Some(p) = n.allow_path.as_deref().filter(|_| buttons.iter().any(|x| x.data == allow)) {
                        b.plain("\n\nAllow once: ");
                        b.entity(EntityKind::Code, &cut_chars(p, PATH_MAX));
                    }
                    b.plain("\n\n");
                    b.plain(REPLY_HINT);
                    b.out.buttons = buttons;
                }
            }
        } else if kind == "run_stopped" && n.answered.is_none() {
            b.out.buttons = vec![again_button(r)];
        }
    }
    b.out
}

/// A notice's alert as it waits in the queue: the on-time text, and the late
/// one (with the notice's time) that `Outgoing::at` picks when it is sent
/// more than `LATE_MS` after the notice.
pub fn alert_out(
    project: &str,
    n: &Notification,
    slugs: &[String],
    hhmm: &dyn Fn(u64) -> String,
    r: Option<&str>,
) -> Outgoing {
    Outgoing {
        msg: alert(project, n, slugs, n.ts_ms, hhmm, r),
        is_alert: true,
        allowed_url: alert_link(n, slugs),
        late: Some((n.ts_ms, alert(project, n, slugs, n.ts_ms.saturating_add(LATE_MS + 1), hhmm, r))),
    }
}

/// What an alert looks like when every pattern Telegram might link is inert.
pub fn inert_sample(project: &str) -> OutText {
    let n = Notification {
        id: "sample".into(),
        ts_ms: 0,
        story: "SAMPLE-1".into(),
        title: "Link-safety sample".into(),
        reason: "https://example.com www.example.com t.me/x main.rs @name #tag /cmd a@b.co".into(),
        tried: vec!["https://example.org".into()],
        options: vec!["Nothing to do: this is a test.".into()],
        read: false,
        report: None,
        kind: "parked".into(),
        feature: None,
        url: None,
        session: None,
        allow_path: None,
        engines: vec![],
        waits_for: vec![],
        answered: None,
        unfinished: vec![],
    };
    alert(project, &n, &[], 0, &|_| String::new(), None)
}

/// The projects, the phone's first.
fn phone_first(projects: &[ProjectStatus], phone: Option<i64>) -> Vec<&ProjectStatus> {
    let mut v: Vec<&ProjectStatus> = projects.iter().filter(|p| Some(p.id) == phone).collect();
    v.extend(projects.iter().filter(|p| Some(p.id) != phone));
    v
}

pub fn status_text(projects: &[ProjectStatus], phone: Option<i64>) -> OutText {
    if projects.is_empty() {
        return OutText::plain(NO_PROJECTS);
    }
    let blocks: Vec<String> = phone_first(projects, phone)
        .into_iter()
        .map(|p| {
            let words = match p.mode.as_str() {
                "preparing" => "starting".to_string(),
                "running" => {
                    let mut parts = Vec::new();
                    if p.running > 0 {
                        parts.push(format!("{} working", p.running));
                    }
                    if p.queued > 0 {
                        parts.push(format!("{} queued", p.queued));
                    }
                    if parts.is_empty() { "running".to_string() } else { format!("running · {}", parts.join(", ")) }
                }
                "halting" => format!("stopping · {} still working", p.running),
                _ => match p.last_end.as_deref() {
                    Some("drained") => "idle · last run finished".to_string(),
                    Some("stopped") => "idle · stopped by you".to_string(),
                    _ => "idle".to_string(),
                },
            };
            let needs = match p.needs.len() {
                0 => "0 need you".to_string(),
                n => format!("{n} needs you"),
            };
            let mut s = format!("{} · {words}\n  {needs} · {} of {} done", p.name, p.done, p.total);
            for t in p.needs.iter().take(3) {
                s.push_str(&format!("\n  · {t}"));
            }
            if p.needs.len() > 3 {
                s.push_str(&format!("\n  and {} more", p.needs.len() - 3));
            }
            s
        })
        .collect();
    OutText::plain(&blocks.join("\n\n"))
}

pub fn projects_text(projects: &[(i64, String)], phone: Option<i64>) -> OutText {
    if projects.is_empty() {
        return OutText::plain(NO_PROJECTS);
    }
    let lines: Vec<String> = projects
        .iter()
        .map(|(id, name)| format!("{}{name}", if Some(*id) == phone { "→ " } else { "  " }))
        .collect();
    OutText::plain(&format!("{}\n\nSend: project <name>", lines.join("\n")))
}

// ---- Mohawer's reply as phone text ----

#[derive(Debug, Clone, PartialEq)]
enum Block {
    Para(String),
    Pre(String),
}

/// `**x**` and `__x__` pairs lose their markers; an unpaired marker stays.
fn strip_pairs(s: &str, marker: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(a) = rest.find(marker) {
        let after = &rest[a + marker.len()..];
        match after.find(marker) {
            Some(b) => {
                out.push_str(&rest[..a]);
                out.push_str(&after[..b]);
                rest = &after[b + marker.len()..];
            }
            None => break,
        }
    }
    out.push_str(rest);
    out
}

/// `[text](url)` becomes `text (url)`.
fn flatten_links(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(open) = rest.find('[') {
        let tail = &rest[open + 1..];
        let link = tail.find("](").and_then(|close| {
            let text = &tail[..close];
            let after = &tail[close + 2..];
            let end = after.find(')')?;
            (!text.contains(['[', ']', '\n'])).then(|| (text, &after[..end], &after[end + 1..]))
        });
        match link {
            Some((text, url, next)) => {
                out.push_str(&rest[..open]);
                out.push_str(&format!("{text} ({url})"));
                rest = next;
            }
            None => {
                out.push_str(&rest[..open + 1]);
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    out
}

fn plain_line(line: &str) -> String {
    let t = line.trim_start_matches('#');
    let hashes = line.len() - t.len();
    let body = if (1..=6).contains(&hashes) && (t.is_empty() || t.starts_with(' ')) { t.trim_start() } else { line };
    flatten_links(&strip_pairs(&strip_pairs(body, "**"), "__"))
}

fn flush_para(group: &mut Vec<String>, blocks: &mut Vec<Block>) {
    if !group.is_empty() {
        blocks.push(Block::Para(group.join("\n")));
        group.clear();
    }
}

fn blocks_of(text: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut group: Vec<String> = Vec::new();
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        let trimmed = line.trim_start();
        if let Some(info) = trimmed.strip_prefix("```").or_else(|| trimmed.strip_prefix("~~~")) {
            flush_para(&mut group, &mut blocks);
            let word = info.split_whitespace().next().unwrap_or("").to_lowercase();
            let mut body = Vec::new();
            for l in lines.by_ref() {
                if l.trim_start().starts_with("```") || l.trim_start().starts_with("~~~") {
                    break;
                }
                body.push(l);
            }
            if word == "chart" || word == "mermaid" {
                blocks.push(Block::Para(CHART_LINE.to_string()));
            } else if !body.is_empty() {
                blocks.push(Block::Pre(body.join("\n")));
            }
        } else if trimmed.starts_with('|') {
            flush_para(&mut group, &mut blocks);
            let mut rows = vec![line];
            while let Some(next) = lines.peek().filter(|l| l.trim_start().starts_with('|')) {
                rows.push(next);
                lines.next();
            }
            blocks.push(Block::Pre(rows.join("\n")));
        } else if line.trim().is_empty() {
            flush_para(&mut group, &mut blocks);
        } else {
            group.push(plain_line(line));
        }
    }
    flush_para(&mut group, &mut blocks);
    blocks
}

/// The next piece of `text` that fits `limit` UTF-16 units: whole lines, or
/// when the first line alone is too long, that line cut at the limit (never
/// inside a pair). Returns the piece and what is left.
fn take_chunk(text: &str, limit: usize) -> (&str, &str) {
    let mut end = 0;
    let mut used = 0;
    let mut pos = 0;
    let mut taken = false;
    for line in text.split('\n') {
        let len = utf16_len(line);
        let need = if taken { used + 1 + len } else { len };
        if need > limit {
            break;
        }
        used = need;
        end = pos + line.len();
        pos = end + 1;
        taken = true;
    }
    if taken {
        return (&text[..end], text.get(end + 1..).unwrap_or(""));
    }
    let mut units = 0;
    let mut cut = 0;
    for (i, c) in text.char_indices() {
        if units + c.len_utf16() > limit && cut > 0 {
            break;
        }
        units += c.len_utf16();
        cut = i + c.len_utf8();
    }
    (&text[..cut], &text[cut..])
}

struct Packer {
    parts: Vec<OutText>,
    cur: Builder,
    reserve: usize,
    max_parts: Option<usize>,
    dropped: bool,
    /// The current message holds only the project prefix, which must share
    /// its message with the start of the answer.
    lead: bool,
}

impl Packer {
    fn limit(&self) -> usize {
        match self.max_parts {
            Some(m) if self.parts.len() + 1 == m => MSG_MAX - self.reserve,
            _ => MSG_MAX,
        }
    }
    /// Closes the current message because more must follow; false when the
    /// part budget is used up.
    fn flush(&mut self) -> bool {
        if self.cur.units > 0 {
            self.parts.push(std::mem::take(&mut self.cur).out);
            self.cur.units = 0;
        }
        if self.max_parts.is_some_and(|m| self.parts.len() >= m) {
            self.dropped = true;
            return false;
        }
        true
    }
    fn append(&mut self, block: &Block, text: &str) {
        if self.cur.units > 0 {
            self.cur.plain("\n\n");
        }
        match block {
            Block::Para(_) => self.cur.plain(text),
            Block::Pre(_) => self.cur.entity(EntityKind::Pre, text),
        }
    }
    fn add(&mut self, block: &Block) {
        let text = match block {
            Block::Para(t) | Block::Pre(t) => t.as_str(),
        };
        if text.is_empty() {
            return;
        }
        let lead = std::mem::take(&mut self.lead);
        let sep = if self.cur.units > 0 { 2 } else { 0 };
        if self.cur.units + sep + utf16_len(text) <= self.limit() {
            self.append(block, text);
            return;
        }
        if !lead && !self.flush() {
            return;
        }
        let mut rest = text;
        while !rest.is_empty() {
            let used = if self.cur.units > 0 { self.cur.units + 2 } else { 0 };
            let (chunk, left) = take_chunk(rest, self.limit().saturating_sub(used));
            self.append(block, chunk);
            rest = left;
            if !rest.is_empty() && !self.flush() {
                return;
            }
        }
    }
}

fn pack(blocks: &[Block], max_parts: Option<usize>, prefixed: bool) -> (Vec<OutText>, bool) {
    let reserve = if max_parts.is_some() { utf16_len(POINTER) + 2 } else { 0 };
    let mut p = Packer { parts: Vec::new(), cur: Builder::default(), reserve, max_parts, dropped: false, lead: false };
    for (i, b) in blocks.iter().enumerate() {
        p.add(b);
        p.lead = prefixed && i == 0;
        if p.dropped {
            break;
        }
    }
    if p.cur.units > 0 {
        p.parts.push(p.cur.out);
    }
    (p.parts, p.dropped)
}

/// Mohawer's reply as the messages to send: at most `ANSWER_PARTS`, each at
/// most `MSG_MAX` UTF-16 units.
pub fn reply_texts(m: &Message, project_prefix: Option<&str>, hhmm: &dyn Fn(u64) -> String) -> Vec<OutText> {
    let mut blocks = match m.state.as_str() {
        "failed" => {
            let msg = m.error.as_ref().map_or("", |e| e.message.as_str());
            let msg = if msg.trim().is_empty() {
                "Mohawer could not answer.".to_string()
            } else {
                match m.error.as_ref().filter(|e| e.kind == "usage_limit").and_then(|e| e.resets_at) {
                    // as `errorText` in `src/chat/cards.ts`
                    Some(at) => {
                        let body = msg.trim_end().strip_suffix('.').unwrap_or(msg);
                        format!("{body} until {}.", hhmm(at))
                    }
                    None => msg.to_string(),
                }
            };
            vec![Block::Para(msg)]
        }
        "stopped" => vec![Block::Para("Stopped.".to_string())],
        _ => {
            let mut b = blocks_of(&m.text);
            b.extend(m.actions.iter().map(|a| Block::Para(a.line.clone())));
            b
        }
    };
    blocks.retain(|b| match b {
        Block::Para(t) | Block::Pre(t) => !t.trim().is_empty(),
    });
    if blocks.is_empty() {
        blocks.push(Block::Para("Mohawer had nothing to say.".to_string()));
    }
    let prefixed = project_prefix.is_some();
    if let Some(name) = project_prefix {
        blocks.insert(0, Block::Para(format!("{name}:")));
    }
    let (parts, _) = pack(&blocks, None, prefixed);
    if parts.len() <= ANSWER_PARTS {
        return parts;
    }
    let (mut parts, dropped) = pack(&blocks, Some(ANSWER_PARTS), prefixed);
    if dropped {
        if let Some(last) = parts.last_mut() {
            last.text.push_str("\n\n");
            last.text.push_str(POINTER);
        }
    }
    parts
}

/// The kinds Telegram linked that Mezkaa did not intend.
pub fn linked(found: &[Found], sent: &OutText, allowed_url: Option<&str>) -> Vec<String> {
    const PLAIN: [&str; 10] = [
        "bold",
        "italic",
        "underline",
        "strikethrough",
        "spoiler",
        "blockquote",
        "expandable_blockquote",
        "code",
        "pre",
        "custom_emoji",
    ];
    let units: Vec<u16> = sent.text.encode_utf16().collect();
    let mut allowed_left = allowed_url.is_some();
    let mut out = Vec::new();
    for f in found {
        if PLAIN.contains(&f.kind.as_str()) {
            continue;
        }
        if allowed_left && f.kind == "url" {
            let text = f
                .offset
                .checked_add(f.length)
                .and_then(|end| units.get(f.offset..end))
                .map(String::from_utf16_lossy);
            if text.as_deref() == allowed_url {
                allowed_left = false;
                continue;
            }
        }
        out.push(f.kind.clone());
    }
    out
}

// ---- The queue and what the two threads decide (Task 4) ----

/// The most messages waiting to be sent; at this size the oldest is dropped.
pub const QUEUE_MAX: usize = 200;
/// Seconds between two sends.
pub const SEND_GAP_SECS: u64 = 1;
/// The first wait after a network failure (seconds); it doubles to `BACKOFF_MAX`.
pub const BACKOFF_FIRST: u64 = 5;
pub const BACKOFF_MAX: u64 = 60;
/// The wait after a 409, when another program polls the same bot (seconds).
pub const CONFLICT_SECS: u64 = 30;
/// The long poll's timeout (seconds).
pub const POLL_SECS: u64 = 25;
/// How many server refusals (5xx) of the same message before it is dropped.
pub const SERVER_TRIES: u32 = 5;

pub const LINE_TRYING: &str = "Could not reach Telegram. Trying again.";
pub const LINE_CONFLICT: &str = "Another program is using this bot.";
pub const LINE_TOKEN: &str = "Telegram no longer accepts the token. Connect again.";
pub const LINE_BLOCKED: &str = "You blocked the bot in Telegram. Unblock it, then send a test message.";
pub const LINE_LINKED: &str = "An alert's text became a link on the phone. Please report this.";

/// One message waiting to be sent. Only an alert is checked for links, and
/// only its checked PR link (`allowed_url`) may come back as one.
#[derive(Debug, Clone, PartialEq)]
pub struct Outgoing {
    pub msg: OutText,
    pub is_alert: bool,
    pub allowed_url: Option<String>,
    /// An alert's notice time (ms) and its text with that time shown, sent
    /// instead of `msg` when the alert leaves late; `None` for anything else.
    pub late: Option<(u64, OutText)>,
}

impl Outgoing {
    /// The message as it is sent at `now_ms`: the late text when the notice
    /// is more than `LATE_MS` old, else as queued.
    pub fn at(&self, now_ms: u64) -> Outgoing {
        let mut o = self.clone();
        if let Some((ts_ms, late)) = &self.late {
            if now_ms.saturating_sub(*ts_ms) > LATE_MS {
                o.msg = late.clone();
            }
        }
        o
    }
}

/// The messages waiting to be sent, oldest first, at most `QUEUE_MAX`.
#[derive(Debug, Default)]
pub struct Queue {
    items: std::collections::VecDeque<Outgoing>,
    /// How many messages ever left the front (sent, dropped or cleared): the
    /// front's position, so a sender can tell its message is still the front.
    head: u64,
}

impl Queue {
    pub fn new() -> Queue {
        Queue::default()
    }

    pub fn push(&mut self, m: Outgoing) {
        if self.items.len() >= QUEUE_MAX {
            self.pop();
        }
        self.items.push_back(m);
    }

    pub fn front(&self) -> Option<&Outgoing> {
        self.items.front()
    }

    pub fn pop(&mut self) {
        if self.items.pop_front().is_some() {
            self.head += 1;
        }
    }

    pub fn clear(&mut self) {
        self.head += self.items.len() as u64;
        self.items.clear();
    }

    // Only the tests count the queue; production reads `is_empty` and `head_id`.
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The front's position: it changes whenever a message leaves the front.
    pub fn head_id(&self) -> u64 {
        self.head
    }

    // Only the tests read the queued texts.
    #[cfg(test)]
    pub fn texts(&self) -> Vec<String> {
        self.items.iter().map(|o| o.msg.text.clone()).collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SendNext {
    Sent,
    RetryIn(u64),
    WaitFor(u64),
    StopBadToken,
    StopBlocked,
    DropOne,
}

/// What the sender does after one `sendMessage`. A network failure keeps the
/// message at the head and waits `backoff_secs`; so does Telegram's own
/// trouble (a 5xx), which is no refusal of this message.
pub fn after_send(r: &Result<Vec<Found>, TgError>, backoff_secs: u64) -> SendNext {
    match r {
        Ok(_) => SendNext::Sent,
        Err(TgError::Network | TgError::Conflict) => SendNext::RetryIn(backoff_secs),
        Err(TgError::Flood(n)) => SendNext::WaitFor(*n),
        Err(TgError::BadToken) => SendNext::StopBadToken,
        Err(TgError::Blocked) => SendNext::StopBlocked,
        Err(TgError::Refused { code, .. }) if *code >= 500 => SendNext::RetryIn(backoff_secs),
        Err(TgError::Refused { .. }) => SendNext::DropOne,
    }
}

/// The wait after `secs`: 0 → 5, then doubling to 60.
pub fn next_backoff(secs: u64) -> u64 {
    secs.saturating_mul(2).clamp(BACKOFF_FIRST, BACKOFF_MAX)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PollNext {
    Go,
    RetryIn(u64),
    Stop,
}

/// What the poller does after a failed `getUpdates`, and the trouble line it
/// shows (`None` leaves the line as it is).
pub fn after_poll(e: &TgError, backoff_secs: u64) -> (PollNext, Option<&'static str>) {
    match e {
        TgError::Network => (PollNext::RetryIn(backoff_secs), Some(LINE_TRYING)),
        TgError::Conflict => (PollNext::RetryIn(CONFLICT_SECS), Some(LINE_CONFLICT)),
        TgError::BadToken => (PollNext::Stop, Some(LINE_TOKEN)),
        TgError::Flood(n) => (PollNext::RetryIn(*n), None),
        TgError::Blocked | TgError::Refused { .. } => (PollNext::RetryIn(backoff_secs), None),
    }
}

/// What the poller does after a `getUpdates` that worked: an answer with no
/// update that came back in under a second (a long poll that was not held,
/// say by a proxy) waits a second, so the poller never loops hot.
pub fn after_ok_poll(updates: usize, elapsed_ms: u64) -> PollNext {
    if updates == 0 && elapsed_ms < 1000 {
        PollNext::RetryIn(1)
    } else {
        PollNext::Go
    }
}

/// The next `getUpdates` offset: one above the highest `update_id` read, so
/// every update read is confirmed, acted on or not.
pub fn next_offset(current: Option<i64>, updates: &[Update]) -> Option<i64> {
    match updates.iter().map(|u| u.update_id.saturating_add(1)).max() {
        Some(m) => Some(current.map_or(m, |c| c.max(m))),
        None => current,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(chat_id: i64, chat_type: &str, from: Option<i64>, date: i64, text: Option<&str>) -> InMessage {
        InMessage {
            chat_id,
            chat_type: chat_type.to_string(),
            from_id: from,
            first_name: "Sam".to_string(),
            username: Some("sam_k".to_string()),
            date,
            text: text.map(str::to_string),
            message_id: 0,
            reply_to: None,
        }
    }
    fn paired() -> Pairing {
        Pairing { chat_id: 7, user_id: 7, first_name: "Sam".into(), username: Some("sam_k".into()) }
    }
    fn waiting() -> Waiting {
        Waiting { code: "CODE".into(), expires_at: 1000 }
    }

    #[test]
    fn before_pairing_only_the_exact_code_pairs() {
        let w = waiting();
        let ok = msg(7, "private", Some(7), 900, Some("/start CODE"));
        assert_eq!(
            read_message(&ok, None, Some(&w), 900),
            Read::Pair(Pairing { chat_id: 7, user_id: 7, first_name: "Sam".into(), username: Some("sam_k".into()) })
        );
        for m in [
            msg(7, "private", Some(7), 900, Some("/start WRONG")),
            msg(7, "private", Some(7), 900, Some("/start")),
            msg(7, "private", Some(7), 900, Some("status")),
            msg(7, "group", Some(7), 900, Some("/start CODE")),
        ] {
            assert_eq!(read_message(&m, None, Some(&w), 900), Read::Drop);
        }
        assert_eq!(read_message(&ok, None, Some(&w), 1000), Read::Drop);
        assert_eq!(read_message(&ok, None, None, 900), Read::Drop);
    }

    #[test]
    fn after_pairing_strangers_and_groups_are_dropped() {
        let p = paired();
        for m in [
            msg(8, "private", Some(7), 100, Some("status")),
            msg(7, "private", Some(8), 100, Some("status")),
            msg(7, "private", None, 100, Some("status")),
            msg(7, "supergroup", Some(7), 100, Some("status")),
            msg(8, "private", Some(8), 100, Some("/start NEWCODE")),
        ] {
            assert_eq!(read_message(&m, Some(&p), Some(&waiting()), 100), Read::Drop);
        }
    }

    #[test]
    fn a_start_with_a_code_from_the_paired_user_is_help() {
        let m = msg(7, "private", Some(7), 100, Some("/start CODE"));
        assert_eq!(read_message(&m, Some(&paired()), Some(&waiting()), 100), Read::Ask(Ask::Help));
    }

    #[test]
    fn a_message_older_than_two_minutes_is_stale() {
        let p = paired();
        let old = msg(7, "private", Some(7), 1000 - 121, Some("status"));
        assert_eq!(read_message(&old, Some(&p), None, 1000), Read::Stale);
        let edge = msg(7, "private", Some(7), 1000 - 120, Some("status"));
        assert_eq!(read_message(&edge, Some(&p), None, 1000), Read::Ask(Ask::Status));
    }

    #[test]
    fn a_message_with_no_text_is_not_text() {
        let m = msg(7, "private", Some(7), 100, None);
        assert_eq!(read_message(&m, Some(&paired()), None, 100), Read::Ask(Ask::NotText));
    }

    #[test]
    fn parse_ask_table() {
        for t in ["status", "Status?", "/status", " /STATUS "] {
            assert_eq!(parse_ask(t), Ask::Status, "{t}");
        }
        assert_eq!(parse_ask("status of 913?"), Ask::Question("status of 913?".into()));
        assert_eq!(parse_ask("project"), Ask::Projects);
        assert_eq!(parse_ask("/projects"), Ask::Projects);
        assert_eq!(parse_ask("project tide"), Ask::Project("tide".into()));
        assert_eq!(parse_ask("new"), Ask::New);
        assert_eq!(parse_ask("new idea for the sidebar"), Ask::Question("new idea for the sidebar".into()));
        for t in ["/help", "start", "/start abc", ""] {
            assert_eq!(parse_ask(t), Ask::Help, "{t}");
        }
        assert_eq!(parse_ask("/why is 913 parked"), Ask::Question("/why is 913 parked".into()));
    }

    #[test]
    fn a_pasted_token_is_trimmed_and_shape_checked() {
        let bare = "123456:ABCdef_ghi-JKLmnopqrstuvwxyz012345";
        assert_eq!(clean_token(&format!(" {bare}\n")), Ok(bare.to_string()));
        assert_eq!(clean_token(&format!("bot{bare}")), Ok(bare.to_string()));
        for bad in ["", "hello", "123:short", "abc:ABCdef_ghi-JKLmnopqrstuvwxyz012345"] {
            assert_eq!(clean_token(bad), Err("Telegram did not accept this token".to_string()), "{bad}");
        }
    }

    #[test]
    fn a_code_is_32_safe_characters() {
        let mut mixed = [0u8; 24];
        for (i, b) in mixed.iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(37).wrapping_add(11);
        }
        let arrays = [[0u8; 24], [0xFFu8; 24], mixed];
        let mut seen = Vec::new();
        for a in &arrays {
            let c = code_from(a);
            assert_eq!(c.len(), 32);
            assert!(c.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-'), "{c}");
            assert!(!seen.contains(&c));
            seen.push(c);
        }
    }

    #[test]
    fn known_code_vectors() {
        assert_eq!(code_from(&[0u8; 24]), "A".repeat(32));
        assert_eq!(code_from(&[0xFF; 24]), "_".repeat(32));
    }

    #[test]
    fn near_miss_pairing_texts_are_dropped() {
        let w = waiting();
        for t in ["/start CODE ", " /start CODE", "/START CODE", "/start  CODE", "/start code"] {
            let m = msg(7, "private", Some(7), 900, Some(t));
            assert_eq!(read_message(&m, None, Some(&w), 900), Read::Drop, "{t:?}");
        }
    }

    #[test]
    fn pair_link_shape() {
        assert_eq!(pair_link("mezkaa_bot", "abc"), "https://t.me/mezkaa_bot?start=abc");
    }

    fn projects() -> Vec<(i64, String)> {
        vec![(1, "Tidepool".into()), (2, "Tidepool 2".into()), (3, "Lumen".into())]
    }

    #[test]
    fn match_project_table() {
        assert_eq!(match_project(&projects(), "tidepool"), Pick::One(1));
        assert_eq!(match_project(&projects()[1..], "tid"), Pick::One(2));
        assert_eq!(match_project(&projects(), "t"), Pick::Many);
        assert_eq!(match_project(&projects(), "x"), Pick::None);
        assert_eq!(match_project(&projects(), ""), Pick::None);
    }

    #[test]
    fn phone_project_falls_through() {
        let p = projects();
        assert_eq!(phone_project(&p, Some(3), Some(2), Some(1)), Some(3));
        assert_eq!(phone_project(&p, Some(99), Some(2), Some(1)), Some(2));
        assert_eq!(phone_project(&p, None, Some(99), Some(3)), Some(3));
        assert_eq!(phone_project(&p, None, None, Some(99)), Some(1));
        assert_eq!(phone_project(&[], Some(1), Some(1), Some(1)), None);
    }

    // ---- Task 3: what Mezkaa says ----

    use crate::chat_prompt::ProjectStatus;
    use crate::chat_store::{ActionResult, ChatError, Message};
    use crate::telegram_api::{Entity, EntityKind, Found, OutText};
    use crate::timeline::Notification;

    fn note(kind: &str, story: &str, title: &str, reason: &str, tried: &[&str], options: &[&str]) -> Notification {
        Notification {
            id: "n1".into(),
            ts_ms: 1_000_000,
            story: story.into(),
            title: title.into(),
            reason: reason.into(),
            tried: tried.iter().map(|s| s.to_string()).collect(),
            options: options.iter().map(|s| s.to_string()).collect(),
            read: false,
            report: None,
            kind: kind.into(),
            feature: None,
            url: None,
            session: None,
            allow_path: None,
            engines: vec![],
            waits_for: vec![],
            answered: None,
            unfinished: vec![],
        }
    }
    fn u16slice(t: &str, off: usize, len: usize) -> String {
        let u: Vec<u16> = t.encode_utf16().collect();
        String::from_utf16(&u[off..off + len]).unwrap()
    }
    fn slices(o: &OutText, kind: EntityKind) -> Vec<String> {
        o.entities.iter().filter(|e| e.kind == kind).map(|e| u16slice(&o.text, e.offset, e.length)).collect()
    }
    fn hh(_: u64) -> String {
        "02:51".to_string()
    }
    fn alert_now(n: &Notification) -> OutText {
        alert("Tidepool", n, &[], n.ts_ms, &hh, None)
    }

    #[test]
    fn alert_for_a_parked_ticket() {
        let n = note(
            "parked",
            "STORY-913",
            "Sidebar sizes",
            "Checks still failing after 2 fix rounds",
            &["2 fix rounds", "Orchestrator repair"],
            &["See what is still failing above, then edit the story or fix the check"],
        );
        let a = alert_now(&n);
        assert_eq!(
            a.text,
            "🔴 Tidepool · STORY-913 parked\nSidebar sizes\nChecks still failing after 2 fix rounds\n\nTried: 2 fix rounds · Orchestrator repair\nTo do: See what is still failing above, then edit the story or fix the check"
        );
        assert_eq!(a.entities.len(), 4);
        assert!(a.entities.iter().all(|e| e.kind == EntityKind::Code));
        assert_eq!(
            slices(&a, EntityKind::Code),
            vec![
                "Tidepool · STORY-913 parked",
                "Sidebar sizes",
                "Checks still failing after 2 fix rounds",
                "2 fix rounds · Orchestrator repair"
            ]
        );
    }

    #[test]
    fn entity_offsets_count_utf16_units() {
        let reason = "caf\u{e9} 😀 done";
        let n = note("parked", "S-1", "حجم الشريط", reason, &[], &[]);
        let a = alert_now(&n);
        assert_eq!(a.entities.len(), 3);
        let e = &a.entities[2];
        assert_eq!(u16slice(&a.text, e.offset, e.length), reason);
        assert_eq!(e.length, utf16_len(reason));
        assert_ne!(e.length, reason.chars().count());
        assert_eq!(u16slice(&a.text, a.entities[1].offset, a.entities[1].length), "حجم الشريط");
    }

    #[test]
    fn alert_marks_by_kind() {
        for (kind, mark) in [
            ("parked", "🔴"),
            ("run_stopped", "🔴"),
            ("pr_failed", "🔴"),
            ("engines_login", "🟠"),
            ("machine_paused", "🟠"),
            ("red_base", "🟠"),
            ("pr_ready", "🟢"),
            ("run_finished", "⚪"),
        ] {
            let n = note(kind, if kind == "parked" { "S-1" } else { "" }, "T", "r", &[], &[]);
            assert!(alert_now(&n).text.starts_with(&format!("{mark} Tidepool · ")), "{kind}");
        }
        let n = note("news", "", "T", "r", &[], &[]);
        assert!(alert_now(&n).text.starts_with("Tidepool · T"));
    }

    #[test]
    fn alert_leaves_out_empty_parts() {
        let n = note("run_finished", "", "Done", "All fine", &[], &[]);
        let a = alert_now(&n);
        assert_eq!(a.text, "⚪ Tidepool · Done\nAll fine");
        assert!(!a.text.contains("Tried:") && !a.text.contains("To do:") && !a.text.ends_with('\n'));
        let n = note("run_finished", "", "Done", "", &[], &[]);
        assert_eq!(alert_now(&n).text, "⚪ Tidepool · Done");
    }

    #[test]
    fn alert_cuts_long_parts() {
        let long = "é".repeat(700);
        let n = note("run_finished", "", "T", &long, &[&long], &[&long]);
        let a = alert_now(&n);
        let lines: Vec<&str> = a.text.lines().collect();
        assert_eq!(lines[1], format!("{}…", "é".repeat(600)));
        assert_eq!(lines[3], format!("Tried: {}…", "é".repeat(300)));
        assert_eq!(lines[4], format!("To do: {}…", "é".repeat(300)));
        let reason = slices(&a, EntityKind::Code)[1].clone();
        assert_eq!(reason.chars().count(), 601);
    }

    #[test]
    fn a_late_alert_shows_its_time() {
        let n = note("run_finished", "", "Done", "All fine", &[], &[]);
        let late = alert("Tidepool", &n, &[], n.ts_ms + 120_001, &hh, None);
        assert_eq!(late.text.lines().nth(1).unwrap(), "02:51 · All fine");
        assert_eq!(slices(&late, EntityKind::Code)[1], "All fine");
        let on_time = alert("Tidepool", &n, &[], n.ts_ms + 120_000, &hh, None);
        assert_eq!(on_time.text.lines().nth(1).unwrap(), "All fine");
    }

    fn pr(url: &str, kind: &str) -> Notification {
        let mut n = note(kind, if kind == "parked" { "S-1" } else { "" }, "PR ready", "Ready", &[], &[]);
        n.url = Some(url.into());
        n
    }
    const PR_URL: &str = "https://github.com/BugSquad/tidepool/pull/3";

    #[test]
    fn a_pr_link_is_added_only_when_it_is_the_projects() {
        let mine = vec!["BugSquad/tidepool".to_string()];
        let other = vec!["other/repo".to_string()];
        let n = pr(PR_URL, "pr_ready");
        let a = alert("Tidepool", &n, &mine, n.ts_ms, &hh, None);
        assert!(a.text.ends_with(&format!("\n{PR_URL}")));
        assert_eq!(a.text.lines().last().unwrap(), PR_URL);
        assert!(!alert("Tidepool", &n, &other, n.ts_ms, &hh, None).text.contains(PR_URL));
        let p = pr(PR_URL, "parked");
        assert!(!alert("Tidepool", &p, &mine, p.ts_ms, &hh, None).text.contains(PR_URL));
    }

    #[test]
    fn alert_link_matches_the_alerts_last_line() {
        let mine = vec!["BugSquad/tidepool".to_string()];
        let other = vec!["other/repo".to_string()];
        let n = pr(PR_URL, "pr_ready");
        assert_eq!(alert_link(&n, &mine), Some(PR_URL.to_string()));
        assert_eq!(alert_link(&n, &other), None);
        assert_eq!(alert_link(&pr(PR_URL, "parked"), &mine), None);
    }

    fn comments(reason: &str) -> Notification {
        let mut n = note("pr_comments", "", "2 new comments: Sort by size", reason, &[], &[]);
        n.feature = Some("Sort by size".into());
        n.url = Some(PR_URL.into());
        n
    }

    #[test]
    fn a_comments_alert_has_its_mark_its_link_and_no_buttons() {
        let mine = vec!["BugSquad/tidepool".to_string()];
        let n = comments("ann: the arrow points the wrong way\nbob: why");
        // Even handed a reference, a comments alert gets no button and no reply hint.
        for r in [None, Some("RRRRRRRRRRRRRRR1")] {
            let a = alert("Tidepool", &n, &mine, n.ts_ms, &hh, r);
            assert!(a.text.starts_with("💬 Tidepool · 2 new comments: Sort by size\n"), "{}", a.text);
            assert_eq!(a.text.lines().last().unwrap(), PR_URL);
            assert!(a.buttons.is_empty(), "{r:?}");
            assert!(!a.text.contains("To do:") && !a.text.contains(REPLY_HINT));
        }
        assert_eq!(alert_link(&n, &mine), Some(PR_URL.to_string()));
        assert_eq!(alert_out("Tidepool", &n, &mine, &hh, None).allowed_url.as_deref(), Some(PR_URL));
        // A link into another repo is never added.
        let other = vec!["other/repo".to_string()];
        assert_eq!(alert_link(&n, &other), None);
        assert!(!alert("Tidepool", &n, &other, n.ts_ms, &hh, None).text.contains(PR_URL));
    }

    #[test]
    fn a_comments_alert_keeps_authors_and_text_inside_code() {
        let mine = vec!["BugSquad/tidepool".to_string()];
        let reason = "evil[bot]: see https://evil.example/x and @owner #12\nann: ok";
        let n = comments(reason);
        let a = alert("Tidepool", &n, &mine, n.ts_ms, &hh, None);
        let code = slices(&a, EntityKind::Code);
        assert_eq!(code, vec!["Tidepool · 2 new comments: Sort by size".to_string(), reason.to_string()]);
        // Outside the code entities only the mark, the separators and the checked link remain.
        let mut plain = a.text.clone();
        for c in &code {
            plain = plain.replacen(c.as_str(), "", 1);
        }
        assert_eq!(plain, format!("💬 \n\n{PR_URL}"));
    }

    #[test]
    fn a_roadmap_alert_has_its_mark_and_no_link() {
        let mine = vec!["BugSquad/tidepool".to_string()];
        let reason = "Mezkaa studied the project. See https://evil.example/x";
        for (kind, mark, title) in [
            ("roadmap_understanding", "🗺", "Roadmap: check what Mezkaa understood"),
            ("roadmap_ready", "🗺", "Roadmap ready: 2 features"),
            ("roadmap_tickets", "🗺", "Tickets written for 2 features"),
            ("roadmap_stopped", "🔴", "Roadmap stopped: Draft: took longer than 20 minutes"),
        ] {
            let mut n = note(kind, "", title, reason, &[], &[]);
            // Even with a link of the project's own repository, a roadmap alert carries none.
            n.url = Some(PR_URL.into());
            for r in [None, Some("RRRRRRRRRRRRRRR1")] {
                let a = alert("Tidepool", &n, &mine, n.ts_ms, &hh, r);
                assert!(a.text.starts_with(&format!("{mark} Tidepool · {title}\n")), "{kind}: {}", a.text);
                assert!(a.buttons.is_empty(), "{kind} {r:?}");
                assert!(!a.text.contains(PR_URL) && !a.text.contains(REPLY_HINT) && !a.text.contains("To do:"), "{kind}");
                assert_eq!(slices(&a, EntityKind::Code), vec![format!("Tidepool · {title}"), reason.to_string()], "{kind}");
            }
            assert_eq!(alert_link(&n, &mine), None, "{kind}");
            assert_eq!(alert_out("Tidepool", &n, &mine, &hh, None).allowed_url, None, "{kind}");
        }
    }

    fn st(id: i64, name: &str, mode: &str, run: usize, q: usize, last: Option<&str>, needs: &[&str], d: usize, t: usize) -> ProjectStatus {
        ProjectStatus {
            id,
            name: name.into(),
            mode: mode.into(),
            running: run,
            queued: q,
            last_end: last.map(str::to_string),
            needs: needs.iter().map(|s| s.to_string()).collect(),
            done: d,
            total: t,
        }
    }

    #[test]
    fn status_text_table() {
        let a = st(1, "Tidepool", "running", 1, 2, None, &["STORY-913 parked", "PR failed"], 3, 8);
        let b = st(2, "Lumen", "stopped", 0, 0, Some("drained"), &[], 5, 5);
        let t = status_text(&[a.clone(), b.clone()], Some(1));
        assert_eq!(
            t.text,
            "Tidepool · running · 1 working, 2 queued\n  2 needs you · 3 of 8 done\n  · STORY-913 parked\n  · PR failed\n\nLumen · idle · last run finished\n  0 need you · 5 of 5 done"
        );
        assert!(t.entities.is_empty());
        // the phone's project first
        let t = status_text(&[a.clone(), b.clone()], Some(2));
        assert!(t.text.starts_with("Lumen · idle"));
        // four needs
        let c = st(3, "X", "preparing", 0, 0, None, &["a", "b", "c", "d"], 0, 1);
        assert_eq!(status_text(&[c], None).text, "X · starting\n  4 needs you · 0 of 1 done\n  · a\n  · b\n  · c\n  and 1 more");
        // run words
        let w = |mode, run, q, last: Option<&str>| status_text(&[st(1, "P", mode, run, q, last, &[], 0, 0)], None).text.lines().next().unwrap().to_string();
        assert_eq!(w("running", 0, 0, None), "P · running");
        assert_eq!(w("running", 2, 0, None), "P · running · 2 working");
        assert_eq!(w("running", 0, 3, None), "P · running · 3 queued");
        assert_eq!(w("halting", 2, 0, None), "P · stopping · 2 still working");
        assert_eq!(w("stopped", 0, 0, Some("stopped")), "P · idle · stopped by you");
        assert_eq!(w("stopped", 0, 0, Some("budget")), "P · idle");
        assert_eq!(w("stopped", 0, 0, None), "P · idle");
        assert_eq!(status_text(&[], None).text, "There is no project in Mezkaa yet.");
    }

    #[test]
    fn projects_text_marks_the_phones_project() {
        let p = vec![(1, "Tidepool".to_string()), (2, "Lumen".to_string())];
        assert_eq!(projects_text(&p, Some(2)).text, "  Tidepool\n→ Lumen\n\nSend: project <name>");
        assert_eq!(projects_text(&p, None).text, "  Tidepool\n  Lumen\n\nSend: project <name>");
        assert_eq!(projects_text(&[], None).text, "There is no project in Mezkaa yet.");
    }

    fn reply(text: &str, state: &str) -> Message {
        Message {
            id: 1,
            chat_id: 1,
            role: "mohawer".into(),
            text: text.into(),
            engine: "claude".into(),
            state: state.into(),
            error: None,
            actions: vec![],
            created_at: 0,
            idea_off: false,
        }
    }

    #[test]
    fn reply_text_plain_markdown() {
        let m = reply(
            "## Where it stands\n\nThe **sidebar** is __done__; see [the PR](https://x.test/1).\n\n- one\n- two *kept* and _kept_",
            "complete",
        );
        let r = reply_texts(&m, None, &hh);
        assert_eq!(r.len(), 1);
        assert_eq!(
            r[0].text,
            "Where it stands\n\nThe sidebar is done; see the PR (https://x.test/1).\n\n- one\n- two *kept* and _kept_"
        );
        assert!(r[0].entities.is_empty());
    }

    #[test]
    fn reply_text_blocks() {
        let m = reply(
            "Intro\n\n```rust\nfn a() {}\nfn b() {}\n```\n\n```chart\n{}\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\nEnd",
            "complete",
        );
        let r = reply_texts(&m, None, &hh);
        assert_eq!(r.len(), 1);
        let o = &r[0];
        assert_eq!(
            o.text,
            "Intro\n\nfn a() {}\nfn b() {}\n\n(a chart: open this chat in Mezkaa)\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\nEnd"
        );
        assert!(!o.text.contains("```"));
        assert_eq!(slices(o, EntityKind::Pre), vec!["fn a() {}\nfn b() {}", "| a | b |\n|---|---|\n| 1 | 2 |"]);
    }

    #[test]
    fn reply_text_states() {
        let mut m = reply("", "failed");
        m.error = Some(ChatError { kind: "limit".into(), message: "Claude is at its limit.".into(), resets_at: Some(5) });
        assert_eq!(reply_texts(&m, None, &hh), vec![OutText::plain("Claude is at its limit.")]);
        m.error = None;
        assert_eq!(reply_texts(&m, None, &hh), vec![OutText::plain("Mohawer could not answer.")]);
        let s = reply("partial", "stopped");
        assert_eq!(reply_texts(&s, None, &hh), vec![OutText::plain("Stopped.")]);
        let mut c = reply("Done.", "complete");
        c.actions = vec![
            ActionResult { line: "Moved 913 to Doing".into(), ..Default::default() },
            ActionResult { line: "Created 914".into(), ..Default::default() },
        ];
        assert_eq!(reply_texts(&c, None, &hh)[0].text, "Done.\n\nMoved 913 to Doing\n\nCreated 914");
        assert_eq!(reply_texts(&c, Some("Tidepool"), &hh)[0].text.lines().next().unwrap(), "Tidepool:");
        assert_eq!(reply_texts(&reply("", "complete"), None, &hh)[0].text, "Mohawer had nothing to say.");
    }

    /// As `errorText` in `src/chat/cards.ts`: a usage limit with a reset time
    /// names it; anything else is the stored message.
    #[test]
    fn a_usage_limit_names_its_reset_time() {
        let failed = |kind: &str, message: &str, resets_at: Option<u64>| {
            let mut m = reply("", "failed");
            m.error = Some(ChatError { kind: kind.into(), message: message.into(), resets_at });
            m
        };
        let clock = |secs: u64| format!("t{secs}");
        let with_time = failed("usage_limit", "Mohawer has hit its usage limit.", Some(5));
        assert_eq!(reply_texts(&with_time, None, &clock), vec![OutText::plain("Mohawer has hit its usage limit until t5.")]);
        let no_time = failed("usage_limit", "Mohawer has hit its usage limit.", None);
        assert_eq!(reply_texts(&no_time, None, &clock), vec![OutText::plain("Mohawer has hit its usage limit.")]);
        let other = failed("timeout", "Mohawer did not answer in time.", Some(5));
        assert_eq!(reply_texts(&other, None, &clock), vec![OutText::plain("Mohawer did not answer in time.")]);
    }

    fn all_text(parts: &[OutText]) -> String {
        parts.iter().map(|p| p.text.clone()).collect::<Vec<_>>().join("\n\n")
    }

    #[test]
    fn a_part_is_never_longer_than_4096_utf16_units() {
        let paras: Vec<String> = (0..45).map(|i| format!("{i:02}{}", "😀 word ".repeat(28))).collect();
        let m = reply(&paras.join("\n\n"), "complete");
        let parts = reply_texts(&m, None, &hh);
        assert!(parts.len() > 1 && parts.len() <= ANSWER_PARTS);
        for p in &parts {
            assert!(utf16_len(&p.text) <= MSG_MAX);
        }
        let joined = all_text(&parts);
        // 45 paragraphs of ~230 units fit in 4 parts: every paragraph is there
        for p in &paras {
            assert!(joined.contains(p.as_str()), "{}", &p[..2]);
        }
    }

    #[test]
    fn a_single_long_line_and_a_long_block_are_cut() {
        let line = "😀".repeat(5000); // 10 000 characters, 10 000 units
        let parts = reply_texts(&reply(&line, "complete"), None, &hh);
        assert!(parts.len() >= 3);
        for p in &parts {
            assert!(utf16_len(&p.text) <= MSG_MAX);
            assert!(p.text.chars().all(|c| c == '😀'));
        }
        let code: Vec<String> = (0..1500).map(|i| format!("l{i}")).collect();
        let m = reply(&format!("```text\n{}\n```", code.join("\n")), "complete");
        let parts = reply_texts(&m, None, &hh);
        assert!(parts.len() >= 2);
        for p in &parts {
            assert!(utf16_len(&p.text) <= MSG_MAX);
            assert_eq!(p.entities.len(), 1);
            let e = &p.entities[0];
            assert_eq!(e.kind, EntityKind::Pre);
            assert_eq!(e.offset + e.length, utf16_len(&p.text));
        }
        assert!(parts.last().unwrap().text.ends_with("l1499"));
    }

    #[test]
    fn a_fifth_part_becomes_the_pointer() {
        let paras: Vec<String> = (0..150).map(|_| "x".repeat(200)).collect();
        let parts = reply_texts(&reply(&paras.join("\n\n"), "complete"), None, &hh);
        assert_eq!(parts.len(), ANSWER_PARTS);
        let last = parts.last().unwrap();
        assert!(last.text.ends_with("… the rest is in Mezkaa's chat."));
        for p in &parts {
            assert!(utf16_len(&p.text) <= MSG_MAX);
        }
    }

    fn found(kind: &str, off: usize, len: usize) -> Found {
        Found { kind: kind.into(), offset: off, length: len }
    }

    #[test]
    fn linked_reports_what_was_not_meant() {
        let sent = OutText { text: "see https://a.test/1 and https://b.test".into(), ..Default::default() };
        let allowed = "https://a.test/1";
        let off = 4;
        let only = [found("url", off, allowed.len()), found("code", 0, 3), found("pre", 0, 3), found("bold", 0, 2)];
        assert!(linked(&only, &sent, Some(allowed)).is_empty());
        let more = [
            found("url", off, allowed.len()),
            found("url", 25, 14),
            found("mention", 0, 1),
            found("bot_command", 0, 1),
            found("code", 0, 3),
            found("new_kind", 0, 1),
        ];
        assert_eq!(linked(&more, &sent, Some(allowed)), vec!["url", "mention", "bot_command", "new_kind"]);
        assert_eq!(linked(&only, &sent, None), vec!["url"]);
        // a prefix of the allowed link is not the allowed link
        assert_eq!(linked(&[found("url", off, 10)], &sent, Some(allowed)), vec!["url"]);
        // an absurd offset is reported and does not overflow
        assert_eq!(linked(&[found("url", usize::MAX, 5)], &sent, Some(allowed)), vec!["url"]);
    }

    #[test]
    fn the_inert_sample_wraps_every_pattern() {
        let a = inert_sample("Tidepool");
        let code = slices(&a, EntityKind::Code);
        for pat in ["https://example.com", "www.example.com", "t.me/x", "main.rs", "@name", "#tag", "/cmd", "a@b.co", "https://example.org"] {
            let hit = code.iter().any(|c| c.contains(pat));
            assert!(hit, "{pat}");
            // every occurrence of the pattern lies inside some entity
            let u: Vec<u16> = a.text.encode_utf16().collect();
            let p: Vec<u16> = pat.encode_utf16().collect();
            for i in 0..=u.len() - p.len() {
                if u[i..i + p.len()] == p[..] {
                    assert!(a.entities.iter().any(|e: &Entity| e.offset <= i && i + p.len() <= e.offset + e.length), "{pat}@{i}");
                }
            }
        }
    }

    #[test]
    fn a_reply_that_packs_to_nothing_still_says_something() {
        for t in ["#", "## ", "\n\n \n", "###"] {
            let r = reply_texts(&reply(t, "complete"), None, &hh);
            assert_eq!(r, vec![OutText::plain("Mohawer had nothing to say.")], "{t:?}");
        }
        let r = reply_texts(&reply("##", "complete"), Some("Tidepool"), &hh);
        assert_eq!(r[0].text, "Tidepool:\n\nMohawer had nothing to say.");
    }

    #[test]
    fn a_failed_reply_with_an_empty_error_says_could_not_answer() {
        for msg in ["", "  \n "] {
            let mut m = reply("", "failed");
            m.error = Some(ChatError { kind: "x".into(), message: msg.into(), resets_at: None });
            assert_eq!(reply_texts(&m, None, &hh), vec![OutText::plain("Mohawer could not answer.")], "{msg:?}");
        }
    }

    #[test]
    fn the_prefix_never_travels_alone() {
        let line = "x".repeat(10_000);
        let parts = reply_texts(&reply(&line, "complete"), Some("Tidepool"), &hh);
        assert!(parts[0].text.starts_with("Tidepool:\n"));
        assert!(parts[0].text.contains("xxx"));
        for p in &parts {
            assert!(utf16_len(&p.text) <= MSG_MAX);
        }
        let code: Vec<String> = (0..1500).map(|i| format!("{}{i}", "c".repeat(30))).collect();
        let m = reply(&format!("```\n{}\n```", code.join("\n")), "complete");
        let parts = reply_texts(&m, Some("Tidepool"), &hh);
        assert!(parts[0].text.starts_with("Tidepool:\n"));
        assert_eq!(parts[0].entities.len(), 1);
    }

    #[test]
    fn alert_cuts_a_long_header() {
        let long = "é".repeat(500);
        let n = note("run_finished", "", &long, "r", &[], &[]);
        let a = alert_now(&n);
        let head = slices(&a, EntityKind::Code)[0].clone();
        assert_eq!(head.chars().count(), 201);
        assert!(head.starts_with("Tidepool · ") && head.ends_with('…'));
        let n = note("parked", "S-1", &long, "r", &[], &[]);
        let a = alert_now(&n);
        let sl = slices(&a, EntityKind::Code);
        assert_eq!(sl[0], "Tidepool · S-1 parked");
        assert_eq!(sl[1], format!("{}…", "é".repeat(200)));
        let big = "😀".repeat(700);
        let n = note("parked", &big, &big, &big, &[&big], &[&big]);
        let a = alert_now(&n);
        assert!(utf16_len(&a.text) <= MSG_MAX, "{}", utf16_len(&a.text));
        assert_eq!(slices(&a, EntityKind::Code)[0].chars().count(), 201);
        // the late text, the longer one, holds the limit too
        let (_, late) = alert_out("Tidepool", &n, &[], &hh, None).late.unwrap();
        assert!(late.text.contains("02:51 · "));
        assert!(utf16_len(&late.text) <= MSG_MAX, "{}", utf16_len(&late.text));
    }

    #[test]
    fn a_cut_never_splits_a_utf16_pair() {
        let line = format!("a{}", "😀".repeat(3000));
        let parts = reply_texts(&reply(&line, "complete"), None, &hh);
        assert!(parts.len() >= 2);
        for p in &parts {
            assert!(utf16_len(&p.text) <= MSG_MAX);
            let u: Vec<u16> = p.text.encode_utf16().collect();
            assert_eq!(String::from_utf16(&u).unwrap(), p.text);
        }
        let joined: String = parts.iter().map(|p| p.text.as_str()).collect();
        assert_eq!(joined, line);
    }

    #[test]
    fn a_long_block_that_reaches_the_cap_ends_with_the_pointer() {
        let code: Vec<String> = (0..6000).map(|i| format!("l{i}")).collect();
        let parts = reply_texts(&reply(&format!("```text\n{}\n```", code.join("\n")), "complete"), None, &hh);
        assert_eq!(parts.len(), ANSWER_PARTS);
        for p in &parts {
            assert!(utf16_len(&p.text) <= MSG_MAX);
            assert_eq!(p.entities.len(), 1);
        }
        for p in &parts[..3] {
            let e = &p.entities[0];
            assert_eq!(e.offset + e.length, utf16_len(&p.text));
        }
        let last = &parts[3];
        assert!(last.text.ends_with("… the rest is in Mezkaa's chat."));
        let e = &last.entities[0];
        assert!(e.offset + e.length < utf16_len(&last.text));
        assert_eq!(
            u16slice(&last.text, e.offset + e.length, utf16_len(&last.text) - e.offset - e.length),
            "\n\n… the rest is in Mezkaa's chat."
        );
    }

    // ---- Task 4: the queue and the two pure decisions ----

    use crate::telegram_api::{TgError, Update};

    fn out(i: usize) -> Outgoing {
        Outgoing { msg: OutText::plain(&format!("m{i}")), is_alert: false, allowed_url: None, late: None }
    }

    #[test]
    fn the_queue_drops_its_oldest_at_200() {
        let mut q = Queue::new();
        assert_eq!(q.len(), 0);
        assert!(q.front().is_none());
        for i in 0..200 {
            q.push(out(i));
        }
        assert_eq!(q.len(), 200);
        assert_eq!(q.front(), Some(&out(0)));
        q.push(out(200));
        assert_eq!(q.len(), 200);
        assert_eq!(q.front(), Some(&out(1)), "the oldest went");
        q.pop();
        assert_eq!(q.front(), Some(&out(2)));
        assert_eq!(q.len(), 199);
        q.clear();
        assert_eq!(q.len(), 0);
        q.pop(); // popping an empty queue is harmless
        assert_eq!(q.len(), 0);
    }

    /// The front's position counts every message that ever left the queue, so
    /// a sender can tell whether the message it sent is still the front.
    #[test]
    fn the_head_id_moves_with_every_message_that_leaves() {
        let mut q = Queue::new();
        q.push(out(0));
        let h = q.head_id();
        q.push(out(1));
        assert_eq!(q.head_id(), h, "a push behind the front keeps the head");
        q.pop();
        assert_eq!(q.head_id(), h + 1);
        for i in 0..200 {
            q.push(out(i));
        }
        assert_eq!(q.head_id(), h + 2, "the push at 200 dropped one");
        q.clear();
        assert_eq!(q.head_id(), h + 202);
    }

    #[test]
    fn after_send_table() {
        let b = 10;
        assert_eq!(after_send(&Ok(vec![]), b), SendNext::Sent);
        assert_eq!(after_send(&Err(TgError::Network), b), SendNext::RetryIn(10));
        assert_eq!(after_send(&Err(TgError::Conflict), b), SendNext::RetryIn(10));
        assert_eq!(after_send(&Err(TgError::Flood(17)), b), SendNext::WaitFor(17));
        assert_eq!(after_send(&Err(TgError::BadToken), b), SendNext::StopBadToken);
        assert_eq!(after_send(&Err(TgError::Blocked), b), SendNext::StopBlocked);
        let refused = |code| TgError::Refused { code, description: "Bad Request".into() };
        assert_eq!(after_send(&Err(refused(400)), b), SendNext::DropOne);
        // Telegram's own trouble is not a refusal of this message
        assert_eq!(after_send(&Err(refused(502)), b), SendNext::RetryIn(10));
    }

    #[test]
    fn backoff_doubles_to_sixty() {
        let mut s = 0;
        let mut seen = Vec::new();
        for _ in 0..6 {
            s = next_backoff(s);
            seen.push(s);
        }
        assert_eq!(seen, vec![5, 10, 20, 40, 60, 60]);
        assert_eq!(BACKOFF_FIRST, 5);
    }

    #[test]
    fn after_poll_table() {
        let b = 20;
        assert_eq!(
            after_poll(&TgError::Network, b),
            (PollNext::RetryIn(20), Some("Could not reach Telegram. Trying again."))
        );
        assert_eq!(after_poll(&TgError::Conflict, b), (PollNext::RetryIn(30), Some("Another program is using this bot.")));
        assert_eq!(
            after_poll(&TgError::BadToken, b),
            (PollNext::Stop, Some("Telegram no longer accepts the token. Connect again."))
        );
        assert_eq!(after_poll(&TgError::Flood(9), b), (PollNext::RetryIn(9), None));
        assert_eq!(after_poll(&TgError::Blocked, b), (PollNext::RetryIn(20), None));
        assert_eq!(
            after_poll(&TgError::Refused { code: 400, description: "x".into() }, b),
            (PollNext::RetryIn(20), None)
        );
    }

    #[test]
    fn the_offset_moves_past_every_update_read() {
        let u = |id| Update { update_id: id, message: None, tap: None };
        assert_eq!(next_offset(None, &[u(7), u(9), u(8)]), Some(10));
        assert_eq!(next_offset(Some(4), &[]), Some(4));
        assert_eq!(next_offset(None, &[]), None);
        assert_eq!(next_offset(Some(7), &[u(7)]), Some(8));
    }

    #[test]
    fn the_binding_lines() {
        assert_eq!(LINE_TRYING, "Could not reach Telegram. Trying again.");
        assert_eq!(LINE_CONFLICT, "Another program is using this bot.");
        assert_eq!(LINE_TOKEN, "Telegram no longer accepts the token. Connect again.");
        assert_eq!(LINE_BLOCKED, "You blocked the bot in Telegram. Unblock it, then send a test message.");
        assert_eq!(LINE_LINKED, "An alert's text became a link on the phone. Please report this.");
        assert_eq!((QUEUE_MAX, CONFLICT_SECS, POLL_SECS, SEND_GAP_SECS, BACKOFF_MAX), (200, 30, 25, 1, 60));
    }

    // ---- Task 11: buttons, taps, replies ----

    use crate::answers::Answered;

    const REF: &str = "AbCd-_0123456789";

    fn all_codes() -> Vec<TapCode> {
        let mut v = vec![TapCode::Retry, TapCode::Allow, TapCode::NoteYes, TapCode::NoteAsk, TapCode::Again, TapCode::Pump];
        v.extend((0..10).map(TapCode::Engine));
        v
    }

    // ---- fix round 2, task C ----

    #[test]
    fn the_retry_of_a_refused_start_is_its_own_code() {
        assert_eq!(tap_data(REF, &TapCode::Pump), format!("a:{REF}:p"));
        assert_eq!(parse_tap(&format!("a:{REF}:p")), Some((REF.to_string(), TapCode::Pump)));
        let b = start_button(REF);
        assert_eq!((b.text.as_str(), b.data.as_str()), ("Try again", format!("a:{REF}:p").as_str()));
        assert!(b.data.len() <= 64);
    }

    #[test]
    fn mohawers_question_names_the_alerts_ticket() {
        let n = note("parked", "STORY-932", "Scan the disk", "Checks failed:\n  build   broke\n", &[], &[]);
        assert_eq!(
            mohawer_question(Some(&n), "why did it fail?"),
            "About STORY-932 \"Scan the disk\" (parked: Checks failed: build broke): why did it fail?"
        );
        // The reason on one line, cut to 200 characters.
        let long = note("parked", "STORY-932", "Scan the disk", &format!("{}\n{}", "a".repeat(150), "b".repeat(150)), &[], &[]);
        let q = mohawer_question(Some(&long), "and?");
        let reason = format!("{} {}…", "a".repeat(150), "b".repeat(49));
        assert_eq!(q, format!("About STORY-932 \"Scan the disk\" (parked: {reason}): and?"));
        // No notice: the typed text alone.
        assert_eq!(mohawer_question(None, "why did it fail?"), "why did it fail?");
    }

    #[test]
    fn mohawers_question_puts_the_title_on_one_line_cut_at_120() {
        let n = note("parked", "S-1", "Scan\n  the   disk", "r", &[], &[]);
        assert_eq!(mohawer_question(Some(&n), "q"), "About S-1 \"Scan the disk\" (parked: r): q");
        let long = note("parked", "S-1", &format!("{}\n{}", "t".repeat(100), "u".repeat(100)), "r", &[], &[]);
        let title = format!("{} {}…", "t".repeat(100), "u".repeat(19));
        assert_eq!(mohawer_question(Some(&long), "q"), format!("About S-1 \"{title}\" (parked: r): q"));
    }

    #[test]
    fn tap_data_round_trips_and_fits_64_bytes() {
        assert_eq!(tap_data(REF, &TapCode::Retry), format!("a:{REF}:r"));
        assert_eq!(tap_data(REF, &TapCode::Allow), format!("a:{REF}:w"));
        assert_eq!(tap_data(REF, &TapCode::Engine(0)), format!("a:{REF}:e0"));
        assert_eq!(tap_data(REF, &TapCode::Engine(1)), format!("a:{REF}:e1"));
        assert_eq!(tap_data(REF, &TapCode::NoteYes), format!("a:{REF}:n"));
        assert_eq!(tap_data(REF, &TapCode::NoteAsk), format!("a:{REF}:m"));
        assert_eq!(tap_data(REF, &TapCode::Again), format!("a:{REF}:s"));
        for c in all_codes() {
            let d = tap_data(REF, &c);
            assert!(d.len() <= 64 && !d.is_empty());
            assert_eq!(parse_tap(&d), Some((REF.to_string(), c)));
        }
    }

    #[test]
    fn a_new_reference_is_16_url_safe_characters() {
        assert_eq!(new_ref(&[0; 12]), "A".repeat(16));
        assert_eq!(new_ref(&[0xFF; 12]), "_".repeat(16));
        let r = new_ref(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
        assert_eq!(r.len(), 16);
        assert!(r.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
    }

    #[test]
    fn garbage_is_not_a_tap() {
        let ok = format!("a:{REF}:r");
        assert!(parse_tap(&ok).is_some());
        let r15 = &REF[..15];
        let r17 = format!("{REF}x");
        for bad in [
            String::new(),
            "a:".to_string(),
            format!("a:{REF}"),
            format!("a:{REF}:"),
            format!("a:{REF}:r:x"),
            format!("a:{REF}:rr"),
            format!("a:{r15}:r"),
            format!("a:{r17}:r"),
            format!("a:{REF}:e10"),
            format!("a:{REF}:e-1"),
            format!("a:{REF}:e"),
            format!("a:{REF}:x"),
            format!("a:{REF}:R"),
            format!("b:{REF}:r"),
            format!("A:{REF}:r"),
            format!("a:{}:r", "é".repeat(8)),
            format!("a:{}:r", "AbCd-_012345678+"),
            format!("a:{REF}:é"),
            format!(" a:{REF}:r"),
        ] {
            assert_eq!(parse_tap(&bad), None, "{bad:?}");
        }
    }

    fn parked(story: &str) -> Notification {
        let mut n = note("parked", story, "Sidebar", "Checks failed", &[], &[]);
        n.allow_path = Some("/x/y".into());
        n.engines = vec!["codex".into()];
        n
    }

    fn labels(b: &[Button]) -> Vec<&str> {
        b.iter().map(|x| x.text.as_str()).collect()
    }

    #[test]
    fn a_parked_alert_has_its_buttons_and_the_hint() {
        let n = parked("S-1");
        let a = alert("Tidepool", &n, &[], n.ts_ms, &hh, Some(REF));
        assert_eq!(labels(&a.buttons), vec!["Try again", "Allow once", "Use Codex"]);
        assert_eq!(a.buttons[0].data, format!("a:{REF}:r"));
        assert_eq!(a.buttons[1].data, format!("a:{REF}:w"));
        assert_eq!(a.buttons[2].data, format!("a:{REF}:e0"));
        assert!(a.text.ends_with("\n\nReply to this message to try again with a note."));
        assert_eq!(REPLY_HINT, "Reply to this message to try again with a note.");
        assert!(slices(&a, EntityKind::Code).iter().all(|c| !c.contains("Reply to this")));
        let b = alert_buttons(&n, REF);
        assert_eq!(b, a.buttons);
        let mut two = n.clone();
        two.allow_path = None;
        two.engines = vec!["claude".into(), "agy".into()];
        assert_eq!(labels(&alert_buttons(&two, REF)), vec!["Try again", "Use Claude", "Use Antigravity"]);
        assert_eq!(alert_buttons(&two, REF)[2].data, format!("a:{REF}:e1"));
        // an answered notice offers nothing and carries no hint
        let mut done = n.clone();
        done.answered = Some(Answered { kind: crate::answers::Kind::Retry, note: None, ts_ms: 1, from: crate::answers::Source::App });
        let a = alert("Tidepool", &done, &[], done.ts_ms, &hh, Some(REF));
        assert!(a.buttons.is_empty() && !a.text.contains("Reply to this"));
    }

    /// Spec §6.3: on Telegram the button reads "Allow once"; the alert names
    /// the path on a line of its own, inside a `code` entity (the project's
    /// own text: never tappable), so a long reason cannot cut it out.
    #[test]
    fn an_alert_that_offers_allow_once_names_its_path() {
        let mut n = parked("S-1");
        n.allow_path = Some("~/Library/Caches/x".into());
        n.reason = "é".repeat(5000);
        let a = alert("Tidepool", &n, &[], n.ts_ms, &hh, Some(REF));
        assert!(a.text.contains("\n\nAllow once: ~/Library/Caches/x\n\n"), "{}", a.text);
        assert!(slices(&a, EntityKind::Code).contains(&"~/Library/Caches/x".to_string()));
        assert!(a.text.ends_with(REPLY_HINT));
        // An emoji in the path: the entity still covers it exactly.
        let mut e = parked("S-1");
        e.allow_path = Some("/Users/t/.cache/😀/x".into());
        let a = alert("Tidepool", &e, &[], e.ts_ms, &hh, Some(REF));
        assert_eq!(slices(&a, EntityKind::Code).last().unwrap(), "/Users/t/.cache/😀/x");
        // No "Allow once" offered (no path, or a ticket that waits): no line.
        let mut none = parked("S-1");
        none.allow_path = None;
        assert!(!alert("Tidepool", &none, &[], none.ts_ms, &hh, Some(REF)).text.contains("Allow once"));
        let mut w = parked("S-1");
        w.waits_for = vec!["S-0".into()];
        assert!(!alert("Tidepool", &w, &[], w.ts_ms, &hh, Some(REF)).text.contains("Allow once"));
        // Every part at its longest, the path too: within Telegram's limit, the late text as well.
        let big = "😀".repeat(5000);
        let mut b = parked(&big);
        b.title = big.clone();
        b.reason = big.clone();
        b.tried = vec![big.clone()];
        b.options = vec![big.clone()];
        b.allow_path = Some(big);
        let o = alert_out("Tidepool", &b, &[], &hh, Some(REF));
        assert!(utf16_len(&o.msg.text) <= MSG_MAX, "{}", utf16_len(&o.msg.text));
        assert!(utf16_len(&o.late.unwrap().1.text) <= MSG_MAX);
    }

    #[test]
    fn a_waiting_alert_has_no_buttons_and_names_the_ticket() {
        let mut n = parked("S-2");
        n.waits_for = vec!["S-0".into(), "S-1".into()];
        let a = alert("Tidepool", &n, &[], n.ts_ms, &hh, Some(REF));
        assert!(a.buttons.is_empty());
        assert!(a.text.ends_with("\n\nAnswer S-0, S-1 first."), "{}", a.text);
        assert!(!a.text.contains("Reply to this"));
        assert_eq!(slices(&a, EntityKind::Code).last().unwrap(), "S-0, S-1");
    }

    #[test]
    fn a_run_stopped_alert_has_start_again() {
        let n = note("run_stopped", "", "Run stopped", "Budget", &[], &[]);
        let a = alert("Tidepool", &n, &[], n.ts_ms, &hh, Some(REF));
        assert_eq!(a.buttons, vec![again_button(REF)]);
        assert_eq!(again_button(REF), Button { text: "Start again".into(), data: format!("a:{REF}:s") });
        assert!(!a.text.contains("Reply to this"));
        let mut done = n.clone();
        done.answered = Some(Answered { kind: crate::answers::Kind::Retry, note: None, ts_ms: 1, from: crate::answers::Source::App });
        assert!(alert("Tidepool", &done, &[], done.ts_ms, &hh, Some(REF)).buttons.is_empty());
        let other = note("pr_ready", "", "PR", "r", &[], &[]);
        assert!(alert("Tidepool", &other, &[], other.ts_ms, &hh, Some(REF)).buttons.is_empty());
    }

    #[test]
    fn an_alert_without_a_reference_has_no_buttons() {
        for n in [parked("S-1"), note("run_stopped", "", "T", "r", &[], &[])] {
            let a = alert("Tidepool", &n, &[], n.ts_ms, &hh, None);
            assert!(a.buttons.is_empty());
            assert!(!a.text.contains("Reply to this") && !a.text.contains("Answer"));
        }
        let mut w = parked("S-2");
        w.waits_for = vec!["S-0".into()];
        assert!(!alert("Tidepool", &w, &[], w.ts_ms, &hh, None).text.contains("first."));
    }

    #[test]
    fn the_late_alert_has_the_same_buttons() {
        let n = parked("S-1");
        let o = alert_out("Tidepool", &n, &[], &hh, Some(REF));
        let (_, late) = o.late.clone().unwrap();
        assert!(late.text.contains("02:51 · "));
        assert_eq!(late.buttons, o.msg.buttons);
        assert_eq!(o.msg.buttons.len(), 3);
        assert!(late.text.ends_with(REPLY_HINT));
        let big = "😀".repeat(700);
        let mut b = parked(&big);
        b.title = big.clone();
        b.reason = big.clone();
        b.tried = vec![big.clone()];
        b.options = vec![big];
        let o = alert_out("Tidepool", &b, &[], &hh, Some(REF));
        assert!(utf16_len(&o.msg.text) <= MSG_MAX);
        assert!(utf16_len(&o.late.unwrap().1.text) <= MSG_MAX);
    }

    fn tap(from: Option<i64>, chat: Option<i64>, data: Option<&str>) -> Tap {
        Tap { id: "q1".into(), from_id: from.unwrap_or(7), chat_id: chat, message_id: Some(5), data: data.map(str::to_string) }
    }

    #[test]
    fn a_tap_from_another_account_or_chat_is_ignored() {
        let p = paired();
        let d = format!("a:{REF}:r");
        assert_eq!(
            read_tap(Some(&p), &tap(Some(7), Some(7), Some(&d))),
            Read::Tap { tap_id: "q1".into(), r#ref: REF.into(), code: TapCode::Retry }
        );
        for t in [
            tap(Some(8), Some(7), Some(&d)),
            tap(Some(7), Some(8), Some(&d)),
            tap(Some(7), None, Some(&d)),
            tap(Some(7), Some(7), None),
            tap(Some(7), Some(7), Some("garbage")),
        ] {
            assert_eq!(read_tap(Some(&p), &t), Read::Drop);
        }
        assert_eq!(read_tap(None, &tap(Some(7), Some(7), Some(&d))), Read::Drop);
    }

    #[test]
    fn a_reply_is_read_as_a_reply_and_keeps_the_age_rule() {
        let p = paired();
        let mut m = msg(7, "private", Some(7), 1000, Some("try with the new key"));
        m.reply_to = Some(42);
        assert_eq!(
            read_message(&m, Some(&p), None, 1000),
            Read::ReplyTo { message_id: 42, text: "try with the new key".into() }
        );
        m.date = 1000 - 121;
        assert_eq!(read_message(&m, Some(&p), None, 1000), Read::Stale);
        m.date = 1000;
        m.from_id = Some(8);
        assert_eq!(read_message(&m, Some(&p), None, 1000), Read::Drop);
        // a reply with no text stays "not text"; a plain text is still an ask
        let mut nt = msg(7, "private", Some(7), 1000, None);
        nt.reply_to = Some(42);
        assert_eq!(read_message(&nt, Some(&p), None, 1000), Read::Ask(Ask::NotText));
        let plain = msg(7, "private", Some(7), 1000, Some("status"));
        assert_eq!(read_message(&plain, Some(&p), None, 1000), Read::Ask(Ask::Status));
    }

    #[test]
    fn the_note_offer_quotes_200_characters() {
        let o = note_offer("S-1", "use the new key", REF);
        assert_eq!(o.text, "Try S-1 again with this note?\n\nuse the new key");
        assert_eq!(slices(&o, EntityKind::Code), vec!["S-1", "use the new key"]);
        assert_eq!(labels(&o.buttons), vec!["Try again with this note", "Ask Mohawer instead"]);
        assert_eq!(o.buttons[0].data, format!("a:{REF}:n"));
        assert_eq!(o.buttons[1].data, format!("a:{REF}:m"));
        let long = "é".repeat(250);
        let o = note_offer("S-1", &long, REF);
        let quoted = slices(&o, EntityKind::Code)[1].clone();
        assert_eq!(quoted, format!("{}…", "é".repeat(200)));
        let exact = note_offer("S-1", &"x".repeat(200), REF);
        assert_eq!(slices(&exact, EntityKind::Code)[1], "x".repeat(200));
    }

    /// An emoji (two UTF-16 units) and Arabic text before and inside the
    /// entities: every `code` entity still covers exactly its text.
    #[test]
    fn entities_hold_with_an_emoji_and_arabic_text() {
        let mut n = parked("S-😀");
        n.title = "عنوان 😀 title".into();
        n.waits_for = vec!["مهمة-😀".into(), "S-1".into()];
        let a = alert("منارة 😀", &n, &[], n.ts_ms, &hh, Some(REF));
        let code = slices(&a, EntityKind::Code);
        assert_eq!(code[0], "منارة 😀 · S-😀 parked");
        assert_eq!(code[1], "عنوان 😀 title");
        assert_eq!(code.last().unwrap(), "مهمة-😀, S-1", "the waiting ticket's id line");
        assert!(a.text.ends_with("\n\nAnswer مهمة-😀, S-1 first."), "{}", a.text);
        let o = note_offer("S-😀", "استخدم المفتاح 😀 الجديد", REF);
        assert_eq!(slices(&o, EntityKind::Code), vec!["S-😀", "استخدم المفتاح 😀 الجديد"]);
        // cut at 200 characters, not 200 UTF-16 units or bytes
        let long = "😀ع".repeat(150);
        let o = note_offer("مهمة-1", &long, REF);
        assert_eq!(slices(&o, EntityKind::Code), vec!["مهمة-1".to_string(), format!("{}…", "😀ع".repeat(100))]);
    }
}
