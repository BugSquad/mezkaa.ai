//! Reads one chat engine run's raw stdout lines (claude `stream-json` with
//! partial messages, codex `exec --json`, agy `--output-format stream-json`) and turns them into chat pieces: a
//! status line, a piece of reply text, the end of the reply. It also keeps what
//! the turn's end needs: whether claude said it is not signed in, and a failed
//! result's text, which is never reply text. Pure: no process, no clock, no
//! file access; the engine run itself is `engine::run_chat_engine`.

use serde_json::Value;
use std::path::{Path, PathBuf};

fn str_at<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

fn status(s: &str) -> Piece {
    Piece::Status(s.to_string())
}

/// One thing a chat run says, in arrival order.
#[derive(Debug, Clone, PartialEq)]
pub enum Piece {
    /// What the engine is doing now ("Thinking…", "Reading `a.swift`…").
    Status(String),
    /// More reply text, appended to what came before.
    Token(String),
    /// The engine reported the end of its reply; `ok` when it succeeded.
    End { ok: bool },
}

/// Which stream shape a [`Reader`] reads. An engine that cannot chat
/// reads as `Other`: every line gives nothing.
enum Kind {
    Claude,
    Codex,
    Agy,
    Other,
}

/// The longest status line taken from an earlier codex message, in characters.
const STATUS_CHARS: usize = 80;
/// The longest error text kept from a failed claude `result`, in characters.
const ERROR_CHARS: usize = 300;

/// Turns one run's raw lines into [`Piece`]s. One `Reader` per run.
pub struct Reader {
    kind: Kind,
    /// Read paths under it are shown relative to it.
    cwd: PathBuf,
    /// Every token so far, joined.
    text: String,
    /// Whether a token was produced.
    any_token: bool,
    /// Whether the current claude message has produced text yet.
    message_has_text: bool,
    /// Codex: the last agent message, which becomes the reply at turn end.
    held: Option<String>,
    ended_ok: bool,
    /// Claude: an `assistant` line said `"error":"authentication_failed"`.
    auth_failed: bool,
    /// Claude: a failed `result`'s text, one line, cut to [`ERROR_CHARS`].
    error_text: Option<String>,
}

impl Reader {
    pub fn new(engine: &str, cwd: &Path) -> Reader {
        let kind = match engine {
            "claude" => Kind::Claude,
            "codex" => Kind::Codex,
            "agy" => Kind::Agy,
            _ => Kind::Other,
        };
        Reader {
            kind,
            cwd: cwd.to_path_buf(),
            text: String::new(),
            any_token: false,
            message_has_text: false,
            held: None,
            ended_ok: false,
            auth_failed: false,
            error_text: None,
        }
    }

    /// The pieces one raw stdout line gives, in order. A line that is not a
    /// JSON object, or not a shape listed for the engine, gives none.
    pub fn line(&mut self, raw: &str) -> Vec<Piece> {
        let Ok(v) = serde_json::from_str::<Value>(raw.trim()) else { return Vec::new() };
        if !v.is_object() {
            return Vec::new();
        }
        let mut out = Vec::new();
        match self.kind {
            Kind::Claude => self.claude(&v, &mut out),
            Kind::Codex => self.codex(raw, &v, &mut out),
            Kind::Agy => self.agy(&v, &mut out),
            Kind::Other => {}
        }
        for p in &out {
            match p {
                Piece::Token(t) => {
                    self.text.push_str(t);
                    self.any_token = true;
                }
                Piece::End { ok: true } => self.ended_ok = true,
                _ => {}
            }
        }
        out
    }

    fn claude(&mut self, v: &Value, out: &mut Vec<Piece>) {
        match str_at(v, "type") {
            Some("system") if str_at(v, "subtype") == Some("init") => out.push(status("Thinking…")),
            Some("stream_event") => {
                let Some(event) = v.get("event") else { return };
                match str_at(event, "type") {
                    Some("message_start") => self.message_has_text = false,
                    Some("content_block_delta") => {
                        let Some(delta) = event.get("delta") else { return };
                        if str_at(delta, "type") != Some("text_delta") {
                            return;
                        }
                        let Some(text) = str_at(delta, "text").filter(|t| !t.is_empty()) else { return };
                        if !self.message_has_text && !self.text.is_empty() {
                            out.push(Piece::Token("\n\n".into()));
                        }
                        self.message_has_text = true;
                        out.push(Piece::Token(text.to_string()));
                    }
                    _ => {}
                }
            }
            // A signed-out claude writes its error as a synthetic assistant
            // message; it is neither reply text nor work to show.
            Some("assistant") if str_at(v, "error") == Some("authentication_failed") => self.auth_failed = true,
            Some("assistant") => {
                let Some(content) = v.get("message").and_then(|m| m.get("content")).and_then(Value::as_array) else {
                    return;
                };
                for item in content.iter().filter(|i| str_at(i, "type") == Some("tool_use")) {
                    out.push(self.tool_status(item));
                }
            }
            Some("result") => {
                let ok = str_at(v, "subtype") == Some("success")
                    && v.get("is_error").and_then(Value::as_bool) == Some(false);
                let text = str_at(v, "result").filter(|t| !t.is_empty());
                match text {
                    // Only a successful result's text is ever reply text.
                    Some(t) if ok && !self.any_token => out.push(Piece::Token(t.to_string())),
                    Some(t) if !ok && !t.trim().is_empty() => {
                        let line = t.split_whitespace().collect::<Vec<_>>().join(" ");
                        self.error_text = Some(line.chars().take(ERROR_CHARS).collect());
                    }
                    _ => {}
                }
                out.push(Piece::End { ok });
            }
            _ => {}
        }
    }

    /// The status line for one claude `tool_use` item. A Read, Glob or Grep
    /// call without its path or pattern reads as plain work.
    fn tool_status(&self, item: &Value) -> Piece {
        let input = item.get("input");
        let field = |k: &str| input.and_then(|i| str_at(i, k));
        match (str_at(item, "name"), field("file_path"), field("pattern")) {
            (Some("Read"), Some(path), _) => status(&format!("Reading `{}`…", self.shown_path(path))),
            (Some("Glob"), _, Some(pattern)) => status(&format!("Looking for `{pattern}`…")),
            (Some("Grep"), _, Some(pattern)) => status(&format!("Searching for `{pattern}`…")),
            _ => status("Working…"),
        }
    }

    /// `path` relative to the cwd when it lies under it (whole components
    /// only), else as given.
    fn shown_path(&self, path: &str) -> String {
        match Path::new(path).strip_prefix(&self.cwd) {
            Ok(rel) if !rel.as_os_str().is_empty() => rel.display().to_string(),
            _ => path.to_string(),
        }
    }

    fn codex(&mut self, raw: &str, v: &Value, out: &mut Vec<Piece>) {
        match str_at(v, "type") {
            Some("thread.started") => out.push(status("Thinking…")),
            Some("item.completed") => {
                let Some(item) = v.get("item") else { return };
                if str_at(item, "type") != Some("agent_message") {
                    return;
                }
                let Some(text) = str_at(item, "text") else { return };
                if let Some(held) = self.held.take() {
                    let first: String = held.lines().next().unwrap_or("").chars().take(STATUS_CHARS).collect();
                    if !first.trim().is_empty() {
                        out.push(Piece::Status(first));
                    }
                }
                self.held = Some(text.to_string());
            }
            Some("turn.completed") => {
                if let Some(held) = self.held.take().filter(|t| !t.is_empty()) {
                    out.push(Piece::Token(held));
                }
                out.push(Piece::End { ok: true });
            }
            Some("turn.failed") => out.push(Piece::End { ok: false }),
            // A reconnect report is a top-level error too, but codex goes on
            // after it; `engine.rs` kills a run that only reconnects.
            Some("error") if !crate::engine::is_codex_reconnect(raw) => out.push(Piece::End { ok: false }),
            _ => {}
        }
    }

    /// `agy -p --output-format stream-json`: every `agent_response` `text_delta` is appended as
    /// it comes (a step's closing `"\n"` too, so the text matches `result.response`); a tool step
    /// that becomes `ACTIVE` is a status; `result` ends the reply. An `ERROR` result's `error` is
    /// the error text and never a token.
    fn agy(&mut self, v: &Value, out: &mut Vec<Piece>) {
        match str_at(v, "event") {
            Some("init") => out.push(status("Thinking…")),
            Some("step_update") => {
                let Some(u) = v.get("step_update") else { return };
                match str_at(u, "step_type") {
                    Some("agent_response") => {
                        if let Some(t) = str_at(u, "text_delta").filter(|t| !t.is_empty()) {
                            out.push(Piece::Token(t.to_string()));
                        }
                    }
                    Some("tool") if str_at(u, "state") == Some("ACTIVE") => out.push(self.agy_tool_status(u)),
                    _ => {}
                }
            }
            Some("result") => {
                let Some(r) = v.get("result") else { return };
                let response = str_at(r, "response").unwrap_or("");
                let ok = str_at(r, "status") == Some("SUCCESS") && !response.is_empty();
                if ok && !self.any_token {
                    out.push(Piece::Token(response.to_string()));
                }
                if str_at(r, "status") == Some("ERROR") {
                    if let Some(e) = str_at(r, "error").filter(|e| !e.trim().is_empty()) {
                        let line = e.split_whitespace().collect::<Vec<_>>().join(" ");
                        self.error_text = Some(line.chars().take(ERROR_CHARS).collect());
                    }
                }
                out.push(Piece::End { ok });
            }
            _ => {}
        }
    }

    fn agy_tool_status(&self, u: &Value) -> Piece {
        let info = u.get("tool_info");
        let name = str_at(u, "tool_name").or_else(|| info.and_then(|i| str_at(i, "name")));
        let path = info.and_then(|i| i.get("parameters")).and_then(|p| str_at(p, "Path"));
        match (name, path) {
            (Some("read_file"), Some(path)) => status(&format!("Reading `{}`…", self.shown_path(path))),
            (Some("search_web"), _) => status("Searching the web…"),
            _ => status("Working…"),
        }
    }

    /// Every [`Piece::Token`] so far, joined.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Whether an `End { ok: true }` was produced.
    pub fn ended_ok(&self) -> bool {
        self.ended_ok
    }

    /// Whether claude reported that it is not signed in.
    pub fn auth_failed(&self) -> bool {
        self.auth_failed
    }

    /// A failed claude result's text (one line, at most 300 characters), for
    /// the error card; it is never reply text.
    pub fn error_text(&self) -> Option<&str> {
        self.error_text.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLAUDE_TEXT: &str = include_str!("../tests/fixtures/chat_claude_text.jsonl");
    const CLAUDE_TOOLS: &str = include_str!("../tests/fixtures/chat_claude_tools.jsonl");
    const CODEX: &str = include_str!("../tests/fixtures/chat_codex.jsonl");
    const CLAUDE_SIGNED_OUT: &str = include_str!("../tests/fixtures/chat_claude_signed_out.jsonl");

    fn feed(r: &mut Reader, lines: &str) -> Vec<Piece> {
        lines.lines().flat_map(|l| r.line(l)).collect()
    }

    fn status(s: &str) -> Piece {
        Piece::Status(s.to_string())
    }

    fn token(s: &str) -> Piece {
        Piece::Token(s.to_string())
    }

    fn message_start() -> &'static str {
        r#"{"type":"stream_event","event":{"type":"message_start","message":{"id":"x","content":[]}},"session_id":"x"}"#
    }

    fn text_delta(t: &str) -> String {
        serde_json::json!({
            "type": "stream_event",
            "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": t}},
            "session_id": "x"
        })
        .to_string()
    }

    fn read_call(path: &str) -> String {
        serde_json::json!({
            "type": "assistant",
            "message": {"id": "x", "role": "assistant", "content": [
                {"type": "tool_use", "id": "x", "name": "Read", "input": {"file_path": path}}
            ]}
        })
        .to_string()
    }

    fn result(subtype: &str, is_error: bool, text: &str) -> String {
        serde_json::json!({"type": "result", "subtype": subtype, "is_error": is_error, "result": text}).to_string()
    }

    #[test]
    fn claude_text_stream_gives_status_tokens_end() {
        let mut r = Reader::new("claude", Path::new("/proj/a"));
        let pieces = feed(&mut r, CLAUDE_TEXT);
        assert_eq!(
            pieces,
            vec![status("Thinking…"), token("The "), token("sea "), token("is wide."), Piece::End { ok: true }]
        );
        assert_eq!(r.text(), "The sea is wide.");
        assert!(r.ended_ok());
    }

    #[test]
    fn claude_tool_calls_become_status_lines() {
        let mut r = Reader::new("claude", Path::new("/proj/a"));
        let pieces = feed(&mut r, CLAUDE_TOOLS);
        let at = |p: &Piece| pieces.iter().position(|x| x == p).unwrap_or_else(|| panic!("{p:?} missing: {pieces:?}"));
        let read = at(&status("Reading `Sources/ExportView.swift`…"));
        let grep = at(&status("Searching for `export`…"));
        let reply = at(&token("It exports CSV."));
        assert!(read < grep && grep < reply, "{pieces:?}");
        assert_eq!(r.text(), "It exports CSV.");
        assert!(r.ended_ok());
    }

    #[test]
    fn claude_path_outside_cwd_stays_absolute() {
        let mut r = Reader::new("claude", Path::new("/proj/a"));
        assert_eq!(r.line(&read_call("/proj/b/Other.swift")), vec![status("Reading `/proj/b/Other.swift`…")]);
        // A sibling whose name only starts with the cwd's is outside it too.
        assert_eq!(r.line(&read_call("/proj/ab/X.swift")), vec![status("Reading `/proj/ab/X.swift`…")]);
    }

    #[test]
    fn claude_glob_and_other_tools_have_their_own_status() {
        let mut r = Reader::new("claude", Path::new("/proj/a"));
        let call = |name: &str, input: serde_json::Value| {
            serde_json::json!({"type": "assistant", "message": {"content": [
                {"type": "tool_use", "id": "x", "name": name, "input": input}
            ]}})
            .to_string()
        };
        assert_eq!(r.line(&call("Glob", serde_json::json!({"pattern": "**/*.swift"}))), vec![status("Looking for `**/*.swift`…")]);
        assert_eq!(r.line(&call("Bash", serde_json::json!({"command": "ls"}))), vec![status("Working…")]);
    }

    #[test]
    fn claude_second_message_text_is_separated() {
        let mut r = Reader::new("claude", Path::new("/proj/a"));
        let lines = [
            message_start().to_string(),
            text_delta("First."),
            read_call("/proj/a/x.txt"),
            message_start().to_string(),
            text_delta("Second."),
            result("success", false, "Second."),
        ];
        let pieces: Vec<Piece> = lines.iter().flat_map(|l| r.line(l)).collect();
        assert_eq!(r.text(), "First.\n\nSecond.");
        assert!(pieces.contains(&token("\n\n")), "{pieces:?}");
        // The separator goes once per message, not before every delta.
        let mut again = Reader::new("claude", Path::new("/proj/a"));
        for l in [message_start().to_string(), text_delta("A"), text_delta("B")] {
            again.line(&l);
        }
        assert_eq!(again.text(), "AB");
    }

    #[test]
    fn claude_result_text_used_when_no_deltas() {
        let mut r = Reader::new("claude", Path::new("/proj/a"));
        let pieces = r.line(&result("success", false, "Only the result."));
        assert_eq!(pieces, vec![token("Only the result."), Piece::End { ok: true }]);
        assert_eq!(r.text(), "Only the result.");
        assert!(r.ended_ok());
        // With deltas already seen, the result's text is not repeated.
        let mut streamed = Reader::new("claude", Path::new("/proj/a"));
        streamed.line(&text_delta("Hi."));
        assert_eq!(streamed.line(&result("success", false, "Hi.")), vec![Piece::End { ok: true }]);
        assert_eq!(streamed.text(), "Hi.");
    }

    #[test]
    fn claude_error_result_ends_not_ok() {
        let mut r = Reader::new("claude", Path::new("/proj/a"));
        r.line(&text_delta("Partial"));
        assert_eq!(r.line(&result("success", true, "boom")), vec![Piece::End { ok: false }]);
        assert!(!r.ended_ok());
        let mut sub = Reader::new("claude", Path::new("/proj/a"));
        sub.line(&text_delta("Partial"));
        assert_eq!(sub.line(&result("error_during_execution", false, "")), vec![Piece::End { ok: false }]);
        assert!(!sub.ended_ok());
    }

    /// Measured 2026-11-20 (claude 2.1.328, signed out): exit 1, no partials,
    /// a synthetic `assistant` line flagged `authentication_failed` and a
    /// failed `result`. None of its text is reply text.
    #[test]
    fn claude_signed_out_gives_no_reply_text() {
        let mut r = Reader::new("claude", Path::new("/work"));
        let pieces = feed(&mut r, CLAUDE_SIGNED_OUT);
        assert!(!pieces.iter().any(|p| matches!(p, Piece::Token(_))), "{pieces:?}");
        assert_eq!(pieces.last(), Some(&Piece::End { ok: false }));
        assert!(r.auth_failed());
        assert_eq!(r.text(), "");
        assert!(!r.ended_ok());
        assert_eq!(r.error_text(), Some("Not logged in · Please run /login"));
    }

    #[test]
    fn claude_auth_failed_assistant_line_gives_nothing() {
        let mut r = Reader::new("claude", Path::new("/proj/a"));
        let line = serde_json::json!({
            "type": "assistant",
            "message": {"content": [
                {"type": "text", "text": "Not logged in"},
                {"type": "tool_use", "id": "x", "name": "Read", "input": {"file_path": "/proj/a/x"}}
            ]},
            "error": "authentication_failed",
            "is_api_error_message": true
        })
        .to_string();
        assert_eq!(r.line(&line), vec![]);
        assert!(r.auth_failed());
        // An ordinary assistant line does not set it.
        let mut plain = Reader::new("claude", Path::new("/proj/a"));
        plain.line(&read_call("/proj/a/x"));
        assert!(!plain.auth_failed());
    }

    #[test]
    fn claude_failed_result_text_is_kept_as_error_not_reply() {
        let mut r = Reader::new("claude", Path::new("/proj/a"));
        assert_eq!(r.line(&result("success", true, "API Error: 529\nOverloaded")), vec![Piece::End { ok: false }]);
        assert_eq!(r.text(), "");
        assert_eq!(r.error_text(), Some("API Error: 529 Overloaded"));
        let mut sub = Reader::new("claude", Path::new("/proj/a"));
        assert_eq!(sub.line(&result("error_during_execution", false, "went wrong")), vec![Piece::End { ok: false }]);
        assert_eq!(sub.error_text(), Some("went wrong"));
        // Cut to 300 characters.
        let mut long = Reader::new("claude", Path::new("/proj/a"));
        long.line(&result("success", true, &"é".repeat(400)));
        assert_eq!(long.error_text().map(|t| t.chars().count()), Some(300));
        // A successful result keeps no error text.
        let mut ok = Reader::new("claude", Path::new("/proj/a"));
        ok.line(&result("success", false, "Fine."));
        assert_eq!(ok.error_text(), None);
        assert!(!ok.auth_failed());
    }

    #[test]
    fn claude_noise_lines_give_nothing() {
        let mut r = Reader::new("claude", Path::new("/proj/a"));
        for l in CLAUDE_TOOLS.lines().filter(|l| l.contains("\"user\"") || l.contains("input_json_delta")) {
            assert_eq!(r.line(l), vec![], "{l}");
        }
        let sig = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"s"}}}"#;
        assert_eq!(r.line(sig), vec![]);
        assert_eq!(r.text(), "");
    }

    #[test]
    fn codex_last_message_is_the_reply() {
        let mut r = Reader::new("codex", Path::new("/proj/a"));
        let pieces = feed(&mut r, CODEX);
        assert_eq!(
            pieces,
            vec![status("Thinking…"), status("I'll check the export code."), token("It exports CSV."), Piece::End { ok: true }]
        );
        assert_eq!(r.text(), "It exports CSV.");
        assert!(r.ended_ok());
    }

    #[test]
    fn codex_status_is_cut_to_80_characters() {
        let mut r = Reader::new("codex", Path::new("/proj/a"));
        let long = "é".repeat(100);
        let msg = |t: &str| {
            serde_json::json!({"type": "item.completed", "item": {"id": "x", "type": "agent_message", "text": t}}).to_string()
        };
        assert_eq!(r.line(&msg(&long)), vec![]);
        assert_eq!(r.line(&msg("done")), vec![status(&"é".repeat(80))]);
    }

    #[test]
    fn codex_failure_ends_not_ok() {
        for line in [r#"{"type":"turn.failed","error":{"message":"x"}}"#, r#"{"type":"error","message":"bad request"}"#] {
            let mut r = Reader::new("codex", Path::new("/proj/a"));
            assert_eq!(r.line(line), vec![Piece::End { ok: false }], "{line}");
            assert!(!r.ended_ok());
        }
    }

    /// Deviation from the brief, see the task report: a reconnect report is a
    /// top-level `error` too, but codex keeps going after it (`engine.rs`
    /// watches those streaks), so it does not end the reply.
    #[test]
    fn codex_reconnect_report_does_not_end_the_reply() {
        let mut r = Reader::new("codex", Path::new("/proj/a"));
        let waiting = r#"{"type": "error", "message": "Reconnecting... waiting for network (Connection failed: error sending request)"}"#;
        assert_eq!(r.line(waiting), vec![]);
    }

    #[test]
    fn garbage_lines_are_ignored() {
        for engine in ["claude", "codex"] {
            let mut r = Reader::new(engine, Path::new("/proj/a"));
            for l in ["not json", "", "{", "[]", "42", r#"{"type":5}"#, r#"{"type":"result"}"#] {
                let _ = r.line(l);
            }
            assert_eq!(r.line("not json"), vec![]);
            assert_eq!(r.line(""), vec![]);
            assert_eq!(r.line("{"), vec![]);
            assert_eq!(r.text(), "");
            assert!(!r.ended_ok());
        }
    }

    const AGY_SUCCESS: &str = include_str!("../tests/fixtures/agy/success.jsonl");
    const AGY_TOOL_ERROR: &str = include_str!("../tests/fixtures/agy/tool_error.jsonl");
    const AGY_PRINT_TIMEOUT: &str = include_str!("../tests/fixtures/agy/print_timeout.jsonl");

    #[test]
    fn agy_chat_reply_streams_and_ends() {
        let mut r = Reader::new("agy", Path::new("/work/wt"));
        let pieces = feed(&mut r, AGY_SUCCESS);
        let tokens: Vec<&Piece> = pieces.iter().filter(|p| matches!(p, Piece::Token(_))).collect();
        assert_eq!(
            tokens,
            vec![&token("ALPHA: I wil"), &token("l read it."), &token("\n"), &token("BETA: done."), &token("\n")]
        );
        assert_eq!(pieces.last(), Some(&Piece::End { ok: true }));
        assert_eq!(r.text(), "ALPHA: I will read it.\nBETA: done.\n");
        assert!(r.ended_ok());
        assert_eq!(r.error_text(), None);
    }

    #[test]
    fn agy_chat_error_is_not_reply_text() {
        let mut r = Reader::new("agy", Path::new("/work/wt"));
        let pieces = feed(&mut r, r#"{"event":"result","result":{"conversation_id":"c","status":"ERROR","response":"partial words","error":"invalid --model \"x\"","finished_reason":"error"}}"#);
        assert_eq!(pieces, vec![Piece::End { ok: false }]);
        assert_eq!(r.text(), "");
        assert_eq!(r.error_text(), Some("invalid --model \"x\""));
        assert!(!r.ended_ok());
        // A print timeout after streamed text ends not ok and keeps the error apart from the text.
        let mut t = Reader::new("agy", Path::new("/work/wt"));
        let pieces = feed(&mut t, AGY_PRINT_TIMEOUT);
        assert_eq!(pieces.last(), Some(&Piece::End { ok: false }));
        assert_eq!(t.text(), "Working on");
        assert!(t.error_text().unwrap().starts_with("print timeout"));
        // An empty successful reply is not a good end.
        let mut e = Reader::new("agy", Path::new("/work/wt"));
        let pieces = feed(&mut e, r#"{"event":"result","result":{"status":"SUCCESS","response":""}}"#);
        assert_eq!(pieces, vec![Piece::End { ok: false }]);
    }

    #[test]
    fn agy_chat_status_for_read_file_is_relative() {
        let mut r = Reader::new("agy", Path::new("/work/wt"));
        let pieces = feed(&mut r, AGY_SUCCESS);
        assert!(pieces.contains(&status("Reading `src/a.rs`…")), "{pieces:?}");
        // DONE of the same tool step adds no second status.
        assert_eq!(pieces.iter().filter(|p| matches!(p, Piece::Status(s) if s.starts_with("Reading"))).count(), 1);
        let mut w = Reader::new("agy", Path::new("/work/wt"));
        let web = feed(&mut w, r#"{"event":"step_update","step_update":{"state":"ACTIVE","step_type":"tool","tool_name":"search_web","tool_info":{"name":"search_web","parameters":{"query":"q"}}}}"#);
        assert_eq!(web, vec![status("Searching the web…")]);
        let other = feed(&mut w, r#"{"event":"step_update","step_update":{"state":"ACTIVE","step_type":"tool","tool_name":"run_command","tool_info":{"name":"run_command","parameters":{"CommandLine":"ls"}}}}"#);
        assert_eq!(other, vec![status("Working…")]);
        // A tool error is never a token.
        let mut t = Reader::new("agy", Path::new("/work/wt"));
        let pieces = feed(&mut t, AGY_TOOL_ERROR);
        assert_eq!(t.text(), "I could not read it.\n");
        assert!(!pieces.iter().any(|p| matches!(p, Piece::Token(s) if s.contains("Permission denied"))));
    }
}
