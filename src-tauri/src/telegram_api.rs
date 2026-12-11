//! The small Telegram Bot API client: getMe, getUpdates, sendMessage (with one
//! row of inline buttons and an optional reply), sendChatAction,
//! answerCallbackQuery and editMessageReplyMarkup over HTTPS, behind the `Tg` trait so callers test against fakes.
//! Limits: no webhooks, no media, no parse_mode (text goes out plain, with
//! `code`/`pre` entities only). The bot token is part of the request URL, so no
//! error value or log line of this module carries a URL or a token.

use serde_json::{json, Value};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq)]
pub enum TgError {
    Network,
    BadToken,
    Blocked,
    Conflict,
    Flood(u64),
    Refused { code: i64, description: String },
}

impl std::fmt::Display for TgError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TgError::Network => write!(f, "Could not reach Telegram"),
            TgError::BadToken => write!(f, "Telegram did not accept the bot token"),
            TgError::Blocked => write!(f, "The chat blocked the bot"),
            TgError::Conflict => write!(f, "Another program is using this bot"),
            TgError::Flood(n) => write!(f, "Telegram asks to wait {n} seconds"),
            TgError::Refused { code, description } => {
                write!(f, "Telegram refused the request ({code}): {description}")
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BotInfo {
    pub id: i64,
    pub username: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct InMessage {
    pub chat_id: i64,
    pub chat_type: String,
    pub from_id: Option<i64>,
    pub first_name: String,
    pub username: Option<String>,
    pub date: i64,
    pub text: Option<String>,
    pub message_id: i64,
    /// The message this one replies to, when it is a reply.
    pub reply_to: Option<i64>,
}

/// A press on an inline button. `chat_id` and `message_id` are `None` when
/// Telegram sent no message with the query.
#[derive(Debug, Clone, PartialEq)]
pub struct Tap {
    pub id: String,
    pub from_id: i64,
    pub chat_id: Option<i64>,
    pub message_id: Option<i64>,
    pub data: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Update {
    pub update_id: i64,
    pub message: Option<InMessage>,
    pub tap: Option<Tap>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EntityKind {
    Code,
    Pre,
}

/// Offset and length are in UTF-16 code units, as Telegram counts them.
#[derive(Debug, Clone, PartialEq)]
pub struct Entity {
    pub kind: EntityKind,
    pub offset: usize,
    pub length: usize,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct OutText {
    pub text: String,
    pub entities: Vec<Entity>,
    /// One row of inline buttons; empty means no keyboard.
    pub buttons: Vec<Button>,
    pub reply_to: Option<i64>,
}

/// An inline button. `data` must be 1 to 64 bytes or the button is left out.
#[derive(Debug, Clone, PartialEq)]
pub struct Button {
    pub text: String,
    pub data: String,
}

/// What a successful send reports: the new message's id (`None` when absent or
/// 0) and the entities Telegram found.
#[derive(Debug, Clone, PartialEq)]
pub struct Sent {
    pub message_id: Option<i64>,
    pub found: Vec<Found>,
}

impl OutText {
    pub fn plain(text: &str) -> OutText {
        OutText { text: text.to_string(), ..Default::default() }
    }
}

/// An entity Telegram reports on the sent message.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub kind: String,
    pub offset: usize,
    pub length: usize,
}

pub trait Tg: Send + Sync {
    fn get_me(&self, token: &str) -> Result<BotInfo, TgError>;
    fn get_updates(&self, token: &str, offset: Option<i64>, timeout_secs: u64) -> Result<Vec<Update>, TgError>;
    fn send_message(&self, token: &str, chat_id: i64, msg: &OutText) -> Result<Sent, TgError>;
    fn send_typing(&self, token: &str, chat_id: i64) -> Result<(), TgError>;
    /// answerCallbackQuery with no text.
    fn answer_tap(&self, token: &str, tap_id: &str) -> Result<(), TgError>;
    /// editMessageReplyMarkup with an empty keyboard; "not modified" is Ok.
    fn clear_buttons(&self, token: &str, chat_id: i64, message_id: i64) -> Result<(), TgError>;
}

pub(crate) fn classify(status: u16, body: &str) -> TgError {
    match status {
        401 => TgError::BadToken,
        403 => TgError::Blocked,
        409 => TgError::Conflict,
        429 => {
            let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let n = v["parameters"]["retry_after"].as_u64().unwrap_or(5);
            TgError::Flood(n)
        }
        _ => {
            let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let code = v["error_code"].as_i64().unwrap_or(status as i64);
            let description: String =
                v["description"].as_str().unwrap_or("").chars().take(200).collect();
            TgError::Refused { code, description }
        }
    }
}

/// The parsed body when it is JSON with `ok: true`, else the matching error.
fn ok_body(body: &str) -> Result<Value, TgError> {
    match serde_json::from_str::<Value>(body) {
        Ok(v) if v["ok"] == json!(true) => Ok(v),
        _ => Err(classify(200, body)),
    }
}

fn read_message(m: &Value) -> Option<InMessage> {
    let chat = m.get("chat")?;
    let from = m.get("from");
    Some(InMessage {
        chat_id: chat.get("id")?.as_i64()?,
        chat_type: chat.get("type")?.as_str()?.to_string(),
        from_id: from.and_then(|f| f.get("id")).and_then(|x| x.as_i64()),
        first_name: from
            .and_then(|f| f.get("first_name"))
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
        username: from.and_then(|f| f.get("username")).and_then(|x| x.as_str()).map(str::to_string),
        date: m.get("date")?.as_i64()?,
        text: m.get("text").and_then(|x| x.as_str()).map(str::to_string),
        message_id: m.get("message_id").and_then(|x| x.as_i64()).unwrap_or(0),
        reply_to: m
            .get("reply_to_message")
            .and_then(|r| r.get("message_id"))
            .and_then(|x| x.as_i64()),
    })
}

fn read_tap(q: &Value) -> Option<Tap> {
    let m = q.get("message");
    Some(Tap {
        id: q.get("id")?.as_str()?.to_string(),
        from_id: q.get("from")?.get("id")?.as_i64()?,
        chat_id: m.and_then(|m| m.get("chat")).and_then(|c| c.get("id")).and_then(|x| x.as_i64()),
        message_id: m.and_then(|m| m.get("message_id")).and_then(|x| x.as_i64()),
        data: q.get("data").and_then(|x| x.as_str()).map(str::to_string),
    })
}

pub(crate) fn parse_updates(body: &str) -> Result<Vec<Update>, TgError> {
    let v = ok_body(body)?;
    let mut out = Vec::new();
    for el in v["result"].as_array().into_iter().flatten() {
        if let Some(update_id) = el.get("update_id").and_then(|x| x.as_i64()) {
            out.push(Update {
                update_id,
                message: el.get("message").and_then(read_message),
                tap: el.get("callback_query").and_then(read_tap),
            });
        }
    }
    Ok(out)
}

pub(crate) fn parse_me(body: &str) -> Result<BotInfo, TgError> {
    let v = ok_body(body)?;
    let r = &v["result"];
    match (r["id"].as_i64(), r["username"].as_str()) {
        (Some(id), Some(u)) => Ok(BotInfo { id, username: u.to_string() }),
        _ => Err(TgError::Refused { code: 200, description: "unexpected getMe answer".into() }),
    }
}

pub(crate) fn parse_sent(body: &str) -> Sent {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let message_id = v["result"]["message_id"].as_i64().filter(|n| *n != 0);
    let found = v["result"]["entities"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            Some(Found {
                kind: e.get("type")?.as_str()?.to_string(),
                offset: e.get("offset")?.as_u64()? as usize,
                length: e.get("length")?.as_u64()? as usize,
            })
        })
        .collect();
    Sent { message_id, found }
}

/// editMessageReplyMarkup answers 400 "message is not modified" when the
/// buttons are already gone; that is the result we wanted.
fn cleared(r: Result<String, TgError>) -> Result<(), TgError> {
    match r {
        Ok(_) => Ok(()),
        Err(TgError::Refused { code: 400, description }) if description.contains("message is not modified") => Ok(()),
        Err(e) => Err(e),
    }
}

pub(crate) fn send_body(chat_id: i64, msg: &OutText) -> Value {
    let mut v = json!({
        "chat_id": chat_id,
        "text": msg.text,
        "link_preview_options": {"is_disabled": true},
    });
    if !msg.entities.is_empty() {
        let es: Vec<Value> = msg
            .entities
            .iter()
            .map(|e| {
                let t = match e.kind {
                    EntityKind::Code => "code",
                    EntityKind::Pre => "pre",
                };
                json!({"type": t, "offset": e.offset, "length": e.length})
            })
            .collect();
        v["entities"] = Value::Array(es);
    }
    let row: Vec<Value> = msg
        .buttons
        .iter()
        .filter(|b| !b.data.is_empty() && b.data.len() <= 64)
        .map(|b| json!({"text": b.text, "callback_data": b.data}))
        .collect();
    if !row.is_empty() {
        v["reply_markup"] = json!({"inline_keyboard": [row]});
    }
    if let Some(id) = msg.reply_to {
        v["reply_parameters"] = json!({"message_id": id, "allow_sending_without_reply": true});
    }
    v
}

pub(crate) fn updates_body(offset: Option<i64>, timeout_secs: u64) -> Value {
    let mut v = json!({"timeout": timeout_secs, "allowed_updates": ["message", "callback_query"], "limit": 100});
    if let Some(o) = offset {
        v["offset"] = json!(o);
    }
    v
}

pub struct RealTg {
    base: String,
}

impl RealTg {
    pub fn new() -> RealTg {
        RealTg::at("https://api.telegram.org")
    }

    pub fn at(base: &str) -> RealTg {
        RealTg { base: base.trim_end_matches('/').to_string() }
    }

    /// POST a JSON body to `method`; returns the raw 200 body. The URL never
    /// leaves this function: every failure is mapped to a `TgError` first.
    fn call(&self, token: &str, method: &str, body: &Value, read_secs: u64) -> Result<String, TgError> {
        let url = format!("{}/bot{}/{}", self.base, token, method);
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .timeout_read(Duration::from_secs(read_secs))
            .build();
        match agent.post(&url).send_json(body) {
            Ok(resp) => resp.into_string().map_err(|_| TgError::Network),
            Err(ureq::Error::Status(code, resp)) => {
                let text = resp.into_string().unwrap_or_default();
                Err(classify(code, &text))
            }
            Err(ureq::Error::Transport(_)) => Err(TgError::Network),
        }
    }
}

impl Default for RealTg {
    fn default() -> Self {
        RealTg::new()
    }
}

impl Tg for RealTg {
    fn get_me(&self, token: &str) -> Result<BotInfo, TgError> {
        parse_me(&self.call(token, "getMe", &json!({}), 20)?)
    }

    fn get_updates(&self, token: &str, offset: Option<i64>, timeout_secs: u64) -> Result<Vec<Update>, TgError> {
        let body = self.call(token, "getUpdates", &updates_body(offset, timeout_secs), timeout_secs + 10)?;
        parse_updates(&body)
    }

    fn send_message(&self, token: &str, chat_id: i64, msg: &OutText) -> Result<Sent, TgError> {
        let body = self.call(token, "sendMessage", &send_body(chat_id, msg), 20)?;
        ok_body(&body)?;
        Ok(parse_sent(&body))
    }

    fn answer_tap(&self, token: &str, tap_id: &str) -> Result<(), TgError> {
        let body = self.call(token, "answerCallbackQuery", &json!({"callback_query_id": tap_id}), 20)?;
        ok_body(&body).map(|_| ())
    }

    fn clear_buttons(&self, token: &str, chat_id: i64, message_id: i64) -> Result<(), TgError> {
        let body = json!({"chat_id": chat_id, "message_id": message_id, "reply_markup": {"inline_keyboard": []}});
        cleared(self.call(token, "editMessageReplyMarkup", &body, 20).and_then(|b| ok_body(&b).map(|_| b)))
    }

    fn send_typing(&self, token: &str, chat_id: i64) -> Result<(), TgError> {
        let body = self.call(token, "sendChatAction", &json!({"chat_id": chat_id, "action": "typing"}), 20)?;
        ok_body(&body).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn classify_maps_each_status() {
        assert_eq!(classify(401, ""), TgError::BadToken);
        assert_eq!(classify(403, ""), TgError::Blocked);
        assert_eq!(classify(409, ""), TgError::Conflict);
        assert_eq!(classify(429, r#"{"parameters":{"retry_after":17}}"#), TgError::Flood(17));
        assert_eq!(classify(429, "{}"), TgError::Flood(5));
        assert_eq!(
            classify(400, r#"{"ok":false,"error_code":400,"description":"Bad Request: message is too long"}"#),
            TgError::Refused { code: 400, description: "Bad Request: message is too long".into() }
        );
        assert_eq!(classify(500, "<html>"), TgError::Refused { code: 500, description: String::new() });
    }

    #[test]
    fn send_body_has_no_parse_mode_and_no_previews() {
        let v = send_body(5, &OutText::plain("hi"));
        assert_eq!(v["link_preview_options"]["is_disabled"], json!(true));
        assert_eq!(v["chat_id"], json!(5));
        assert_eq!(v["text"], json!("hi"));
        assert!(v.get("parse_mode").is_none());
        assert!(v.get("entities").is_none());
        let m = OutText { text: "abc code".into(), entities: vec![Entity { kind: EntityKind::Code, offset: 3, length: 4 }], ..Default::default() };
        let v = send_body(5, &m);
        assert_eq!(v["entities"], json!([{"type":"code","offset":3,"length":4}]));
        assert!(v.get("parse_mode").is_none());
    }

    #[test]
    fn updates_body_keeps_its_other_fields() {
        let v = updates_body(None, 30);
        assert_eq!(v["timeout"], json!(30));
        assert_eq!(v["limit"], json!(100));
        assert!(v.get("offset").is_none());
        assert_eq!(updates_body(Some(12), 0)["offset"], json!(12));
    }

    #[test]
    fn parse_updates_reads_a_private_text_message() {
        let body = r#"{"ok":true,"result":[{"update_id":4,"message":{"message_id":1,"date":99,"chat":{"id":3,"type":"private"},"from":{"id":8,"first_name":"Sam","username":"sam"},"text":"/start abc"}}]}"#;
        let u = parse_updates(body).unwrap();
        assert_eq!(u.len(), 1);
        assert_eq!(u[0].update_id, 4);
        let m = u[0].message.clone().unwrap();
        assert_eq!(m.chat_id, 3);
        assert_eq!(m.chat_type, "private");
        assert_eq!(m.from_id, Some(8));
        assert_eq!(m.first_name, "Sam");
        assert_eq!(m.username.as_deref(), Some("sam"));
        assert_eq!(m.date, 99);
        assert_eq!(m.text.as_deref(), Some("/start abc"));
    }

    #[test]
    fn an_update_that_cannot_be_read_still_carries_its_id() {
        let body = r#"{"ok":true,"result":[{"update_id":7,"edited_message":{}},{"update_id":8,"message":{"chat":"oops"}},{"update_id":9,"message":{"message_id":1,"date":5,"chat":{"id":3,"type":"private"},"from":{"id":3,"first_name":"S"},"photo":[]}}]}"#;
        let u = parse_updates(body).unwrap();
        assert_eq!(u.iter().map(|x| x.update_id).collect::<Vec<_>>(), vec![7, 8, 9]);
        assert!(u[0].message.is_none());
        assert!(u[1].message.is_none());
        assert_eq!(u[2].message.as_ref().unwrap().text, None);
    }

    #[test]
    fn parse_sent_lists_what_telegram_found() {
        let body = r#"{"ok":true,"result":{"message_id":1,"entities":[{"type":"url","offset":0,"length":5},{"type":"code","offset":6,"length":2}]}}"#;
        let f = parse_sent(body).found;
        assert_eq!(f, vec![
            Found { kind: "url".into(), offset: 0, length: 5 },
            Found { kind: "code".into(), offset: 6, length: 2 },
        ]);
        assert!(parse_sent(r#"{"ok":true,"result":{"message_id":1}}"#).found.is_empty());
    }

    fn btn(t: &str, d: &str) -> Button {
        Button { text: t.into(), data: d.into() }
    }

    #[test]
    fn a_send_with_buttons_carries_one_row() {
        let m = OutText { buttons: vec![btn("Try again", "a:1"), btn("Skip", "a:2"), btn("Bad", ""), btn("Long", &"x".repeat(65)), btn("Edge", &"y".repeat(64))], ..OutText::plain("hi") };
        let v = send_body(5, &m);
        assert_eq!(
            v["reply_markup"],
            json!({"inline_keyboard": [[
                {"text":"Try again","callback_data":"a:1"},
                {"text":"Skip","callback_data":"a:2"},
                {"text":"Edge","callback_data":"y".repeat(64)}
            ]]})
        );
        let only_bad = OutText { buttons: vec![btn("Bad", "")], ..OutText::plain("hi") };
        assert!(send_body(5, &only_bad).get("reply_markup").is_none());
    }

    #[test]
    fn a_send_without_buttons_has_no_reply_markup() {
        let v = send_body(5, &OutText::plain("hi"));
        assert!(v.get("reply_markup").is_none());
        assert!(v.get("reply_parameters").is_none());
    }

    #[test]
    fn a_reply_carries_reply_parameters() {
        let m = OutText { reply_to: Some(42), ..OutText::plain("hi") };
        assert_eq!(send_body(5, &m)["reply_parameters"], json!({"message_id": 42, "allow_sending_without_reply": true}));
    }

    #[test]
    fn the_sent_message_id_is_read_and_zero_is_none() {
        assert_eq!(parse_sent(r#"{"ok":true,"result":{"message_id":77}}"#).message_id, Some(77));
        assert_eq!(parse_sent(r#"{"ok":true,"result":{"message_id":0}}"#).message_id, None);
        assert_eq!(parse_sent(r#"{"ok":true,"result":{}}"#).message_id, None);
    }

    #[test]
    fn a_tap_is_read_with_its_chat_and_message() {
        let body = r#"{"ok":true,"result":[
          {"update_id":1,"callback_query":{"id":"q1","from":{"id":8,"first_name":"S"},"message":{"message_id":9,"date":5,"chat":{"id":3,"type":"private"}},"data":"a:1"}},
          {"update_id":2,"callback_query":{"id":"q2","from":{"id":8},"message":{"message_id":10,"date":0,"chat":{"id":3,"type":"private"}},"data":"a:2"}},
          {"update_id":3,"callback_query":{"id":"q3","from":{"id":8}}},
          {"update_id":4,"callback_query":{"id":5}}
        ]}"#;
        let u = parse_updates(body).unwrap();
        assert_eq!(u.iter().map(|x| x.update_id).collect::<Vec<_>>(), vec![1, 2, 3, 4]);
        assert_eq!(
            u[0].tap,
            Some(Tap { id: "q1".into(), from_id: 8, chat_id: Some(3), message_id: Some(9), data: Some("a:1".into()) })
        );
        let t = u[1].tap.clone().unwrap();
        assert_eq!((t.chat_id, t.message_id, t.data.as_deref()), (Some(3), Some(10), Some("a:2")));
        let t = u[2].tap.clone().unwrap();
        assert_eq!((t.chat_id, t.message_id, t.data), (None, None, None));
        assert!(u[3].tap.is_none());
        assert!(u[0].message.is_none());
    }

    #[test]
    fn a_message_reply_gives_the_replied_id() {
        let body = r#"{"ok":true,"result":[{"update_id":4,"message":{"message_id":12,"date":99,"chat":{"id":3,"type":"private"},"from":{"id":8,"first_name":"Sam"},"text":"ok","reply_to_message":{"message_id":7,"date":1,"chat":{"id":3,"type":"private"}}}},
          {"update_id":5,"message":{"message_id":13,"date":99,"chat":{"id":3,"type":"private"},"text":"x"}}]}"#;
        let u = parse_updates(body).unwrap();
        let m = u[0].message.clone().unwrap();
        assert_eq!((m.message_id, m.reply_to), (12, Some(7)));
        assert_eq!(u[1].message.clone().unwrap().reply_to, None);
    }

    #[test]
    fn updates_ask_for_messages_and_taps() {
        assert_eq!(updates_body(None, 30)["allowed_updates"], json!(["message", "callback_query"]));
    }

    #[test]
    fn not_modified_is_ok() {
        let nm = classify(400, r#"{"ok":false,"error_code":400,"description":"Bad Request: message is not modified: specified new message content and reply markup are exactly the same"}"#);
        assert_eq!(cleared(Err(nm)), Ok(()));
        assert_eq!(cleared(Ok(String::new())), Ok(()));
        let other = classify(400, r#"{"ok":false,"error_code":400,"description":"Bad Request: message to edit not found"}"#);
        assert!(cleared(Err(other)).is_err());
        assert_eq!(cleared(Err(TgError::Network)), Err(TgError::Network));
    }

    #[test]
    fn the_new_calls_errors_carry_no_url() {
        let tg = RealTg::at("http://127.0.0.1:1");
        let errs = [
            tg.answer_tap("SECRETTOKEN", "q").unwrap_err(),
            tg.clear_buttons("SECRETTOKEN", 1, 2).unwrap_err(),
            tg.send_message("SECRETTOKEN", 1, &OutText::plain("x")).unwrap_err(),
        ];
        for e in errs {
            assert_eq!(e, TgError::Network);
            let s = format!("{e:?} {e}");
            assert!(!s.contains("SECRETTOKEN") && !s.contains("127.0.0.1"));
        }
    }

    #[test]
    fn a_transport_error_does_not_carry_the_url() {
        let e = RealTg::at("http://127.0.0.1:1").get_me("SECRETTOKEN").unwrap_err();
        assert_eq!(e, TgError::Network);
        let s = format!("{e:?} {e}");
        assert!(!s.contains("SECRETTOKEN") && !s.contains("127.0.0.1"));
    }

    #[test]
    fn no_error_text_carries_a_url() {
        let all = [
            TgError::Network, TgError::BadToken, TgError::Blocked, TgError::Conflict,
            TgError::Flood(3), TgError::Refused { code: 400, description: "x".into() },
        ];
        for e in all {
            let s = format!("{e:?} {e}");
            assert!(!s.contains("http") && !s.contains("/bot"), "{s}");
        }
    }
}
